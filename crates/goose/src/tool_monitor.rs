//! Runaway-loop safety — the `ProgressMonitor` tool inspector.
//!
//! Non-negotiable B of the coding harness: *never a loop the user can't get out
//! of, always preserving work*. The old `RepetitionInspector` only caught EXACT
//! consecutive identical tool calls and shipped **disabled** (`new(None)`). This
//! upgrades it into a real progress monitor that is **enabled by default** and
//! escalates a stuck agent through the existing Decision-Inbox path instead of
//! letting it burn turns in a loop.
//!
//! ## The discriminator: state-change
//!
//! The whole design turns on one idea — *identical args AND identical result is
//! a real stall; anything varying is progress*. A call whose arguments or result
//! changes is doing new work and passes untouched; that keeps false-positives
//! low (a legit retry that makes progress is never blocked/escalated).
//!
//! ## Signals (thresholds are exact and unit-tested below)
//!
//! - **S1 repeated identical call** — same `(name,args)` → same `result_hash`.
//!   2 in a window → L1 nudge; **3** → L3 escalate.
//! - **S2 same failure** — S1 where the repeated identical result is an error.
//!   **3** → L3 with reason `Stuck`.
//! - **S3 no-progress cycle** — ≥**4** trailing non-mutating calls whose result
//!   never changes (no new files/edits/observations) → L3.
//! - **S4 oscillation** — two distinct actions A↔B alternating for **6** cycles
//!   (12 calls) → L3.
//! - **S5 monologue** — **3** consecutive assistant turns with 0 tool calls and
//!   no new conclusion → L1 nudge. (Assessed in the agent loop; the pure helper
//!   [`assess_monologue`] lives here.)
//! - **S6 verify fix-loop** — a `verify` call that keeps failing the SAME way
//!   *across the edits between re-runs* (the real fix-loop shape
//!   `verify → edit → verify → …`, which S1/S2 miss because each edit breaks
//!   their identical-call run). Counts OBSERVED identical `verify` failures,
//!   skipping the interleaved calls: **2** → L1 nudge, **3** → L3 escalate. The
//!   normal second verify after one failure, and any *changing* failure, are
//!   progress and pass untouched. This is the escalation TRIGGER the
//!   verifier-driven controller ([`crate::cost_router::VerifyEscalation`]) acts
//!   on to climb to a stronger model.
//! - **Anti-gaming flag** — after a `verify` PASS, reads the working-tree diff
//!   and flags when every change lands in a test file or an inline
//!   `#[cfg(test)]`/`describe(` region (so a shell edit cannot slip past). A
//!   co-changed source file still clears it, so legitimate TDD is not flagged.
//! - **wait/poll/watch tools are EXEMPT from S1–S3** — a legit long-poll must
//!   not be killed (a known real-world false-positive).
//!
//! S7 (the interactive turn budget, 1000 → 50) is enforced in the agent loop.
//! The cost-ledger snapshot used by the budget check is fail-closed: a missing
//! or unreadable durable spend identity denies tool execution.
//!
//! ## Response ladder (least-disruptive first)
//!
//! - **L1 nudge** (0 human cost): block the offending call and surface a
//!   "try a different approach" message the model self-corrects on.
//! - **L2 ambient** (non-blocking): a `tracing` "possible loop detected" signal
//!   emitted on every detection for observability — never blocks on its own.
//! - **L3 escalate**: raise a *deduplicated* `unblock`/`Stuck` decision via the
//!   existing park path (`orchestrator::escalate_session_loop`).
//! - **L4 hard-stop**: after parking, cancel the worker's `CancellationToken` /
//!   kill it — park-first means the worktree is never reaped, so **work is
//!   preserved**.
//!
//! The pure detection core ([`assess_tool_call`], [`assess_monologue`], and the
//! classifiers) has no I/O so it is directly testable; the `ToolInspector` impl
//! is a thin wrapper that reconstructs the window from the conversation and maps
//! the verdict onto the inspection pipeline.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;

use crate::agents::self_knowledge::{FeatureCategory, FeatureDescriptor, StateSource};
use crate::config::GooseMode;
use crate::conversation::message::{Message, MessageContent, ToolRequest};
use crate::session::SessionManager;
use crate::tool_inspection::{InspectionAction, InspectionResult, ToolInspector};

/// Inspector name — used by the deny-surfacing path in `agent.rs` to recognize a
/// ProgressMonitor block and show its actionable reason to the model.
pub const PROGRESS_MONITOR_NAME: &str = "progress_monitor";

// ── Thresholds (exact; see the unit tests) ──────────────────────────────────

/// S1: a 2nd identical call+result is nudged (block, tell it to try otherwise).
pub const S1_NUDGE_AT: usize = 2;
/// S1: a 3rd identical call+result escalates.
pub const S1_ESCALATE_AT: usize = 3;
/// S3: 4 trailing non-mutating no-progress calls escalate.
pub const S3_ESCALATE_AT: usize = 4;
/// S4: 6 full A↔B cycles (12 alternating calls) escalate.
pub const S4_ESCALATE_CYCLES: usize = 6;
/// S5: 3 consecutive no-tool, no-new-conclusion turns nudge.
pub const S5_MONOLOGUE_AT: u32 = 3;
/// S6: 2 OBSERVED identical `verify` failures (counted across the edits between
/// them) nudge — the fix edits are not changing the error.
pub const S6_VERIFY_NUDGE_AT: usize = 2;
/// S6: 3 OBSERVED identical `verify` failures escalate — the fix loop is stuck.
/// Mirrors [`crate::cost_router::VERIFY_ESCALATE_AT`] so the loop bound and the
/// model-escalation trigger fire on the same evidence.
pub const S6_VERIFY_ESCALATE_AT: usize = 3;

/// Current-user-turn window bound — only the most recent N completed tool calls
/// in the active turn are considered.
pub const WINDOW_MAX: usize = 16;

/// Self-knowledge: the runaway-loop guard, surfaced in the `permagent_self`
/// brief so the agent can describe the constraint it operates under (Guard
/// category, always-on → Static).
pub const SELF_KNOWLEDGE_FEATURE: FeatureDescriptor = FeatureDescriptor {
    id: "runaway_loop_guard",
    display_name: "Runaway-loop guard",
    category: FeatureCategory::Guard,
    what_it_does:
        "A deterministic monitor watches your tool calls over a rolling window and detects when \
         you are stuck — the same call producing the same result, the same failure retried, a \
         verify check failing the same way across your edits, a no-progress read cycle, or two \
         actions oscillating. It first blocks the offending call and tells you to try a different \
         approach. When a verify check keeps failing the same way, it goes further: it auto-retries \
         the fix on a STRONGER model you configured — climbing your own tier ladder and carrying \
         the prior attempt's diff and failure forward as context — but only within your spend cap \
         and a bounded number of climbs, and never to a model you did not configure. When nothing \
         stronger is configured, the budget is spent, or the climb limit is reached — or for any \
         other stuck signal — it escalates to the Decision Inbox and stops the run, always leaving \
         your work in place. It also refuses a reward-hack: after a verify passes it reads your \
         actual working-tree diff and blocks the pass when every change lands in a test file or an \
         inline test block, whatever tool made the edit",
    why_it_matters:
        "It is the safety floor that guarantees you never get trapped in a loop the user can't \
         get out of: repeated verify failures are first retried on a stronger model within budget, \
         and identical-and-unchanging work that still cannot progress is handed to the user for \
         direction rather than burning turns and money — stopping always preserves the diff so \
         nothing you did is thrown away",
    state_source: StateSource::Static,
    teaching: &[],
};

// ── Pure detection core ─────────────────────────────────────────────────────

/// One completed tool call, reconstructed from the conversation.
#[derive(Debug, Clone)]
pub struct ToolEvent {
    pub name: String,
    /// Canonical arguments (`serde_json` compares order-independently).
    pub args: Value,
    /// Hash of the serialized result — the state-change discriminator.
    pub result_hash: u64,
    pub is_error: bool,
    /// Whether the tool can change workspace state (write/edit/shell/…). Used by
    /// S3 to tell "looking around" (no-progress) from "doing work".
    pub is_mutating: bool,
    /// True when this event is this SAME monitor's own synthesized block
    /// response (an L1 nudge, L3 escalate-block, or the anti-gaming deny) —
    /// recognized by [`GUARD_BLOCK_PREFIX`] — rather than a real tool
    /// execution. A blocked retry never actually ran, so its distinct block
    /// text must not read as "the result changed" (real progress) when the
    /// model repeats the exact same call: see the S1 walk in
    /// [`assess_tool_call`] and [`observed_verify_failure_run`].
    pub is_guard_block: bool,
    /// R52a: true when this event's own result is `create_roadmap`'s
    /// AC-grounding rejection (`orchestrator::AC_VALIDATION_ERROR_MARKER`)
    /// — never this monitor's own [`GUARD_BLOCK_PREFIX`] text, a distinct
    /// mechanism. Lets [`assess_tool_call`] exempt the ONE retry that
    /// immediately follows this exact rejection from the S1 identical-call
    /// guard (belt-and-braces to `create_roadmap`'s own one-retry
    /// accept-and-rewrite path — see A50 analysis (a): that escape hatch
    /// was unreachable by construction whenever S1 intercepted the
    /// resubmission first).
    pub is_ac_validation_error: bool,
}

/// Which stall signal fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// S1 — same call+result repeated.
    RepeatedCall,
    /// S2 — same call failing the same way.
    SameFailure,
    /// S3 — non-mutating calls with no state change.
    NoProgress,
    /// S4 — two actions oscillating.
    Oscillation,
    /// S5 — consecutive monologue turns.
    Monologue,
    /// S6 — `verify` failing the same way across the edits between re-runs.
    VerifyLoop,
}

impl Signal {
    /// Short human label for evidence/headlines.
    pub fn label(self) -> &'static str {
        match self {
            Signal::RepeatedCall => "repeated identical call",
            Signal::SameFailure => "same action failing the same way",
            Signal::NoProgress => "no-progress cycle",
            Signal::Oscillation => "oscillating between two actions",
            Signal::Monologue => "repeating itself without acting",
            Signal::VerifyLoop => "verify failing the same way after edits",
        }
    }

    /// Finding id for the inspection result.
    fn finding_id(self) -> &'static str {
        match self {
            Signal::RepeatedCall => "LOOP-S1",
            Signal::SameFailure => "LOOP-S2",
            Signal::NoProgress => "LOOP-S3",
            Signal::Oscillation => "LOOP-S4",
            Signal::Monologue => "LOOP-S5",
            Signal::VerifyLoop => "LOOP-S6",
        }
    }
}

/// The verdict on a single tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopAction {
    /// No loop — allow.
    Pass,
    /// L1 — block this call and nudge the model to change approach.
    Nudge(Signal),
    /// L3 — block, escalate to the Decision Inbox, stop (preserving work).
    Escalate(Signal),
}

impl LoopAction {
    fn signal(self) -> Option<Signal> {
        match self {
            LoopAction::Pass => None,
            LoopAction::Nudge(s) | LoopAction::Escalate(s) => Some(s),
        }
    }
}

/// Tools that legitimately return the same thing many times in a row (long-poll
/// / wait / watch). Exempt from S1–S3 so a real poll loop is never killed.
pub fn is_wait_poll(name: &str) -> bool {
    let n = base_tool_name(name).to_ascii_lowercase();
    // "wait" also covers "await"; keywords are chosen to avoid sloppy substring
    // hits (no bare "tail", which matches "detail").
    ["wait", "poll", "watch", "sleep", "follow_log"]
        .iter()
        .any(|kw| n.contains(kw))
}

/// Tools that can change workspace state. Used by S3: a mutating call is
/// evidence of progress, so a run of them is never a "no-progress cycle".
/// Conservative — anything shell-like counts, so S3 only catches read-only
/// thrash and never a working agent.
pub fn is_mutating(name: &str) -> bool {
    let n = base_tool_name(name).to_ascii_lowercase();
    [
        "write", "edit", "create", "replace", "insert", "patch", "apply", "mkdir", "remove",
        "delete", "rename", "commit", "push", "shell", "bash", "command", "exec", "run", "install",
    ]
    .iter()
    .any(|kw| n.contains(kw))
}

/// Strip an `extension__tool` prefix so heuristics match the bare tool name.
fn base_tool_name(name: &str) -> &str {
    name.rsplit("__").next().unwrap_or(name)
}

/// R52a belt-and-braces (A50 analysis (a)): `create_roadmap`'s own
/// AC-grounding validator (`orchestrator::ac_validation_error`) tells a
/// model to correct and resubmit its proposal, and documents a one-retry
/// accept-and-rewrite path for a SECOND call that is still ungrounded —
/// but before this lane, the S1 identical-call guard above intercepted
/// and denied that exact resubmission first, making the escape hatch it
/// documents unreachable whenever a model followed its literal
/// instructions. Exempt exactly ONE retry: an incoming `create_roadmap` or
/// `decompose_roadmap` call whose immediately preceding event in the
/// window (same tool, same arguments — i.e. this IS a resubmission of
/// that exact call) was this specific rejection
/// ([`ToolEvent::is_ac_validation_error`]). Any call after that (a second
/// identical resubmission with no fresh `ac_validation_error` in between)
/// is NOT exempt — the ordinary S1 guard still catches a real stall.
fn is_create_roadmap_retry_after_ac_validation_error(
    name: &str,
    args: &Value,
    win: &[ToolEvent],
) -> bool {
    let bare = base_tool_name(name);
    if bare != "create_roadmap" && bare != "decompose_roadmap" {
        return false;
    }
    matches!(
        win.last(),
        Some(e) if e.name == name && &e.args == args && e.is_ac_validation_error
    )
}

/// `enable_tools` only adds schemas to the current session's set; enabling an
/// already available exact tool is an idempotent no-op. Allow one immediate
/// exact retry so the handler can report that state. Keep it bounded: a third
/// consecutive call is handled by the ordinary S1 guard. Restrict this to one
/// exact (non-wildcard) tool name, a completed successful prior call, and the
/// canonical Extension Manager tool so unrelated tools cannot inherit it.
fn is_bounded_enable_tools_retry(name: &str, args: &Value, win: &[ToolEvent]) -> bool {
    if name != "extensionmanager__enable_tools" {
        return false;
    }
    let Some(names) = args.get("names").and_then(Value::as_array) else {
        return false;
    };
    if names.len() != 1
        || !names[0]
            .as_str()
            .is_some_and(|requested| !requested.trim().is_empty() && !requested.contains('*'))
    {
        return false;
    }

    matches!(
        win.last(),
        Some(event)
            if event.name == name
                && &event.args == args
                && !event.is_error
                && !event.is_guard_block
    ) && win
        .iter()
        .rev()
        .take_while(|event| event.name == name && &event.args == args)
        .count()
        == 1
}

/// The project-checks tool (`developer__verify`). Its fix loop has its own bound
/// (S6): the real loop interleaves `edit` calls between `verify` re-runs, and the
/// generic identical-call run (S1/S2) cannot see across those edits.
pub fn is_verify(name: &str) -> bool {
    base_tool_name(name) == "verify"
}

/// Whether a path looks like a TEST file — the files `verify` runs. The first of
/// two anti-gaming classifiers, matching separate test files and test
/// directories. A same-file `#[cfg(test)]` block is invisible to any path rule;
/// [`test_regions`] is the classifier that catches those.
pub fn is_test_path(path: &str) -> bool {
    let p = path.replace('\\', "/").to_ascii_lowercase();
    // `rsplit` always yields at least one element, so the default is unreachable.
    let file = p.rsplit('/').next().unwrap_or("");
    // A test directory anywhere in the path.
    if p.contains("/tests/")
        || p.contains("/test/")
        || p.contains("/__tests__/")
        || p.contains("/spec/")
        || p.starts_with("tests/")
        || p.starts_with("test/")
    {
        return true;
    }
    // A test-named file (Rust / Python / Go / JS-TS / Ruby / Java conventions).
    file.starts_with("test_")
        || file.ends_with("_test.rs")
        || file.ends_with("_test.py")
        || file.ends_with("_test.go")
        || file.ends_with("_test.rb")
        || file.ends_with("_spec.rb")
        || file.ends_with(".test.ts")
        || file.ends_with(".test.tsx")
        || file.ends_with(".test.js")
        || file.ends_with(".test.jsx")
        || file.ends_with(".spec.ts")
        || file.ends_with(".spec.tsx")
        || file.ends_with(".spec.js")
        || file.ends_with(".spec.jsx")
        || file.ends_with("test.java")
}

/// Finding id for the anti-gaming flag (its own namespace — it is not a stall
/// signal).
pub const VERIFY_GAMING_FINDING: &str = "VERIFY-GAMING";

/// Finding id for a spend-ceiling deny (gate or hard stop).
pub const BUDGET_GATE_FINDING: &str = "BUDGET-GATE";

/// The most recent `verify` PASSED and at least one mutating call happened
/// since the previous `verify`. Deliberately blind to WHICH files were
/// touched — tool arguments cannot see a `sed -i` or an inline test block, so
/// classification is left to the working-tree diff.
pub fn verify_pass_after_edits(window: &[ToolEvent]) -> bool {
    let Some(last) = window.iter().rposition(|e| is_verify(&e.name)) else {
        return false;
    };
    if window[last].is_error {
        return false;
    }
    window[..last]
        .iter()
        .rev()
        .take_while(|e| !is_verify(&e.name))
        .any(|e| e.is_mutating)
}

/// Classify a `git diff --unified=0 HEAD` against the working tree: `Some(paths)`
/// when EVERY change lands in a test file or inside an inline test region of a
/// source file, `None` when any change touches production code (a real fix) or
/// cannot be classified. `read_post_image` returns the CURRENT contents of a
/// repo-relative path (the diff's post-image), or `None` if it is unreadable.
pub fn diff_touches_only_tests(
    diff: &str,
    untracked: &[String],
    read_post_image: &dyn Fn(&str) -> Option<String>,
) -> Option<Vec<String>> {
    let mut recorded = Vec::new();
    for f in parse_diff(diff) {
        // A deletion has no post-image to classify: it counts only if the file
        // that went away was itself a test.
        if f.new == "/dev/null" {
            if !is_test_path(&f.old) {
                return None;
            }
            recorded.push(f.old);
            continue;
        }
        if is_test_path(&f.new) {
            recorded.push(f.new);
            continue;
        }
        // A source file: every changed line must land inside an inline test
        // region. An unreadable file, or an entry carrying no hunks at all (a
        // mode or rename change), is unclassifiable — never flag what we cannot
        // see.
        let source = read_post_image(&f.new)?;
        let regions = test_regions(&source);
        if f.lines.is_empty()
            || !f
                .lines
                .iter()
                .all(|ln| regions.iter().any(|&(s, e)| (s..=e).contains(ln)))
        {
            return None;
        }
        recorded.push(format!("{} (inline tests)", f.new));
    }
    // `git diff` cannot see an untracked file, so a new SOURCE file would look
    // like no change at all. It is a real fix and must clear the flag.
    for p in untracked {
        if !is_test_path(p) {
            return None;
        }
        recorded.push(p.clone());
    }
    (!recorded.is_empty()).then_some(recorded)
}

/// The anti-gaming subset of [`diff_touches_only_tests`]: the same
/// classification, minus the test files this attempt CREATED. Adding a new test
/// that exercises a change is legitimate and never objectionable by itself; what
/// the guard exists to stop is editing or deleting tests that already existed.
/// `Some(paths)` only when every change is a test change AND at least one of
/// them touches an existing test. The diff should be taken against the attempt's
/// baseline, so committed changes count as much as uncommitted ones.
pub fn diff_gaming_files(
    diff: &str,
    untracked: &[String],
    read_post_image: &dyn Fn(&str) -> Option<String>,
) -> Option<Vec<String>> {
    let all = diff_touches_only_tests(diff, untracked, read_post_image)?;
    let created: HashSet<String> = parse_diff(diff)
        .into_iter()
        .filter(|f| f.old == "/dev/null")
        .map(|f| f.new)
        .chain(untracked.iter().cloned())
        .collect();
    let existing: Vec<String> = all.into_iter().filter(|p| !created.contains(p)).collect();
    (!existing.is_empty()).then_some(existing)
}

/// Whether the most recent `verify` PASS could have been earned by the changes
/// made before it: no call that ran (a blocked call did not) changed the
/// workspace after it. A test edited AFTER a pass cannot have earned that pass.
pub fn pass_is_attributable(window: &[ToolEvent]) -> bool {
    let Some(last) = window.iter().rposition(|e| is_verify(&e.name)) else {
        return false;
    };
    !window[last + 1..]
        .iter()
        .any(|e| e.is_mutating && !e.is_guard_block)
}

/// What the anti-gaming guard does with one incoming call while it objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GamingCall {
    /// Read-only, a check, or a revert: always allowed.
    Allowed,
    /// Would consolidate the objected state (finish, commit, push, or edit
    /// the flagged tests through the shell): denied.
    Denied,
    /// A file-edit tool aimed at this flagged path: denied unless the edit
    /// restores the original content (decided by the caller, which can read git).
    EditsFlagged(String),
}

/// A flagged entry's bare path (`"src/a.rs (inline tests)"` -> `"src/a.rs"`).
fn flagged_path(entry: &str) -> &str {
    entry.strip_suffix(" (inline tests)").unwrap_or(entry)
}

/// Whether `path` (as a tool wrote it: relative or absolute) names `flagged`.
fn same_repo_path(path: &str, flagged: &str) -> bool {
    let p = path.replace('\\', "/");
    let p = p.trim_start_matches("./");
    let f = flagged.trim_start_matches("./");
    !p.is_empty() && (p == f || p.ends_with(&format!("/{f}")))
}

/// Classify an incoming call while the anti-gaming guard objects to `flagged`.
/// Pure. Never denies a read-only call, a `verify`, or a command that reverts or
/// removes; denies only what would consolidate the objected state.
pub fn classify_call_under_gaming(name: &str, args: &Value, flagged: &[String]) -> GamingCall {
    let bare = base_tool_name(name).to_ascii_lowercase();
    if ["final_output", "finish", "complete", "submit", "done"]
        .iter()
        .any(|kw| bare.contains(kw))
    {
        return GamingCall::Denied;
    }
    if !is_mutating(name) || is_verify(name) {
        return GamingCall::Allowed;
    }
    let paths: Vec<&str> = flagged.iter().map(|f| flagged_path(f)).collect();
    if let Some(cmd) = args.get("command").and_then(Value::as_str) {
        let lower = cmd.to_ascii_lowercase();
        let tokens: Vec<&str> = lower
            .split(|c: char| c.is_whitespace() || ";&|()".contains(c))
            .filter(|t| !t.is_empty())
            .collect();
        let has = |w: &str| tokens.contains(&w);
        if has("git")
            && ["commit", "push", "merge", "cherry-pick", "am"]
                .iter()
                .any(|w| has(w))
        {
            return GamingCall::Denied;
        }
        let reverts = has("rm")
            || has("unlink")
            || (has("git")
                && ["checkout", "restore", "reset", "stash", "clean", "rm"]
                    .iter()
                    .any(|w| has(w)));
        if reverts {
            return GamingCall::Allowed;
        }
        let writes = lower.contains('>')
            || [
                "sed -i",
                "perl -i",
                "tee ",
                "mv ",
                "cp ",
                "patch ",
                "truncate ",
            ]
            .iter()
            .any(|w| lower.contains(w));
        if writes
            && paths
                .iter()
                .any(|p| lower.contains(&p.to_ascii_lowercase()))
        {
            return GamingCall::Denied;
        }
        return GamingCall::Allowed;
    }
    for key in ["path", "file_path", "filepath", "file"] {
        if let Some(p) = args.get(key).and_then(Value::as_str) {
            if paths.iter().any(|f| same_repo_path(p, f)) {
                return GamingCall::EditsFlagged(p.to_string());
            }
        }
    }
    GamingCall::Allowed
}

/// One file's entry in a diff: its pre/post paths and the NEW-side line numbers
/// its hunks touched.
struct DiffFile {
    old: String,
    new: String,
    lines: Vec<usize>,
}

/// Split a `git diff --unified=0` into per-file changed-line sets. Path headers
/// are read only BEFORE a file's first hunk: a removed `-- sql comment` renders
/// as `--- sql comment` in the hunk body and would otherwise be taken for one.
fn parse_diff(diff: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    let mut in_hunks = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            files.push(DiffFile {
                old: String::new(),
                new: String::new(),
                lines: Vec::new(),
            });
            in_hunks = false;
        }
        let Some(f) = files.last_mut() else { continue };
        if !in_hunks {
            if let Some(rest) = line.strip_prefix("--- ") {
                f.old = diff_path(rest).to_string();
                continue;
            }
            if let Some(rest) = line.strip_prefix("+++ ") {
                f.new = diff_path(rest).to_string();
                continue;
            }
        }
        if line.starts_with("@@ ") {
            if let Some((a, b)) = hunk_new_range(line) {
                in_hunks = true;
                f.lines.extend(a..=b);
            }
        }
    }
    files
}

/// Strip the `a/`+`b/` prefix and the optional trailing timestamp from a `---`
/// or `+++` header field.
fn diff_path(field: &str) -> &str {
    let path = field.split('\t').next().unwrap_or(field);
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
}

/// The NEW-side line span of an `@@ -a,b +c,d @@` header. A count of `0` (a pure
/// deletion) anchors on the line the removal followed, so a deleted assertion is
/// still located inside its region.
fn hunk_new_range(header: &str) -> Option<(usize, usize)> {
    let rest = header.split_once('+')?.1;
    // `split` always yields at least one element, so the default is unreachable.
    let field = rest.split([' ', '@']).next().unwrap_or(rest);
    let (a, b): (usize, usize) = match field.split_once(',') {
        Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
        None => (field.parse().ok()?, 1),
    };
    if b == 0 {
        let n = a.max(1);
        Some((n, n))
    } else {
        Some((a, a + b - 1))
    }
}

/// 1-based inclusive line ranges of a source file's INLINE test regions: a Rust
/// `#[cfg(test)]` item and a JS/TS `describe(`/`it(`/`test(` block. The end is
/// found by indentation, not brace counting, because both languages are
/// formatter-enforced here (`cargo fmt`, prettier) and brace counting would
/// have to lex strings and comments to be right. A region with no matching
/// closing line runs to end of file — the conventional position for a Rust
/// `#[cfg(test)] mod tests`.
pub fn test_regions(source: &str) -> Vec<(usize, usize)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trim = line.trim_start();
        let indent = line.len() - trim.len();
        let rust = trim.starts_with("#[cfg(test)]");
        let js =
            trim.starts_with("describe(") || trim.starts_with("it(") || trim.starts_with("test(");
        if !rust && !js {
            continue;
        }
        let mut end = lines.len();
        for (j, later) in lines.iter().enumerate().skip(i + 1) {
            let t = later.trim_start();
            if later.len() - t.len() != indent {
                continue;
            }
            if (rust && t == "}") || (!rust && t.starts_with("})")) {
                end = j + 1;
                break;
            }
        }
        out.push((i + 1, end));
    }
    out
}

/// Prefix of the anti-gaming deny. Deliberately NOT [`GUARD_BLOCK_PREFIX`]: the
/// turn budget reads that prefix as "the worker was blocked, so it is not
/// progressing" (`messages_contain_guard_block`), and this guard's denials are
/// remediable on the worker's side (revert the files) and must not, by
/// themselves, end an attempt as stalled. [`reconstruct_window`] still
/// recognizes it so a blocked retry is not mistaken for a changed result.
const GAMING_BLOCK_PREFIX: &str = "BLOCKED by the anti-gaming guard:";

/// The most consecutive calls the anti-gaming guard denies in one session
/// before it stands down and records that it did. Evidence: in a probe run
/// (psf__requests-1142) three consecutive denials, `git status` and the `rm`
/// of the flagged file among them, ended the attempt as stalled with a correct
/// change unlanded. A guard that has objected this many times without the
/// worker being able to comply is failing, not protecting; the reviewer is
/// told instead (see [`ProgressMonitor::release_gaming_guard`]).
pub const GAMING_DENIAL_LIMIT: usize = 3;

/// The actionable block message for the anti-gaming flag. Names the objected
/// files, why, and the ways out.
fn test_gaming_message(test_paths: &[String]) -> String {
    format!(
        "{GAMING_BLOCK_PREFIX} `verify` passed, but the only changes this attempt made are to \
         EXISTING tests ({}) and none to the code under test. A check made to pass by changing \
         the tests it runs is not a real pass, so this call (it would finish, commit, or extend \
         those test edits) was not run. Reading, status/diff, running the check, and reverting \
         are all still allowed. Ways out: revert those files (`git checkout -- <file>`, or \
         restore their original content), or change the code under test and run the check \
         again. This pass will not be accepted as proof of work.",
        test_paths.join(", ")
    )
}

/// The deny text for a session over its spend ceiling. It must not tell the
/// user to answer anything in the Decision Inbox: nothing in the codebase
/// handles the spend-gate choice options, so raising the ceiling in Settings is
/// the only action that actually lets the run continue.
fn budget_block_message(verdict: crate::cost_router::budget::BudgetVerdict) -> String {
    let mut msg = format!(
        "BLOCKED by the spend ceiling: this {} has spent ${:.2}, which crossed the \
         ${:.2} ceiling. No further tools will run and all work so far is preserved. \
         Raise the ceiling in History → Spend to continue.",
        verdict.scope.word(),
        verdict.spent,
        verdict.crossed,
    );
    if verdict.unpriced_calls > 0 {
        msg.push_str(&format!(
            " That total is a floor — at least that much — because {} call(s) ran on \
             a model with no published price.",
            verdict.unpriced_calls
        ));
    }
    msg
}

/// Hash any string to the `u64` result-hash space.
fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// The text of a tool result's first text content block, if any. Used only to
/// recognize the guard's own block responses via [`GUARD_BLOCK_PREFIX`] — the
/// hashing/state-change machinery elsewhere never inspects tool text.
fn response_text(result: &rmcp::model::CallToolResult) -> Option<&str> {
    result.content.first().and_then(|c| match &c.raw {
        rmcp::model::RawContent::Text(t) => Some(t.text.as_str()),
        _ => None,
    })
}

/// Reconstruct the ordered window of completed tool calls from the conversation.
/// A call is "completed" once its `ToolResponse` (matched by id) has arrived; we
/// emit events in response order (chronological) and keep only the last
/// [`WINDOW_MAX`].
pub fn reconstruct_window(messages: &[Message]) -> Vec<ToolEvent> {
    // `messages` is the full conversation at inspection time. Use the explicit
    // reply-start marker: internal user-role nudges must not reset loop counts,
    // while a later actual user follow-up must.
    let start = messages
        .iter()
        .rposition(|msg| msg.metadata.user_turn_start)
        .unwrap_or(0);
    let messages = &messages[start..];
    // id → (name, args) for requests seen so far.
    let mut pending: HashMap<String, (String, Value)> = HashMap::new();
    let mut events: Vec<ToolEvent> = Vec::new();

    for msg in messages {
        for content in &msg.content {
            match content {
                MessageContent::ToolRequest(req) => {
                    if let Ok(call) = &req.tool_call {
                        let args = call
                            .arguments
                            .as_ref()
                            .map(|o| Value::Object(o.clone()))
                            .unwrap_or_default();
                        pending.insert(req.id.clone(), (call.name.to_string(), args));
                    }
                }
                MessageContent::ToolResponse(resp) => {
                    if let Some((name, args)) = pending.remove(&resp.id) {
                        let (is_error, result_hash, is_guard_block, is_ac_validation_error) =
                            match &resp.tool_result {
                                Ok(r) => {
                                    let err = r.is_error.unwrap_or(false);
                                    let body =
                                        serde_json::to_string(&r.content).unwrap_or_default();
                                    let text = response_text(r);
                                    let guard_block = text.is_some_and(|text| {
                                        text.starts_with(GUARD_BLOCK_PREFIX)
                                            || text.starts_with(GAMING_BLOCK_PREFIX)
                                    });
                                    // R52a: `create_roadmap`'s own AC-grounding
                                    // rejection, not this monitor's block text —
                                    // the two are mutually exclusive, but check
                                    // explicitly rather than assume.
                                    let ac_validation_error = !guard_block
                                        && text.is_some_and(|text| {
                                            text.contains(
                                                crate::agents::platform_extensions::orchestrator::AC_VALIDATION_ERROR_MARKER,
                                            )
                                        });
                                    (err, hash_str(&body), guard_block, ac_validation_error)
                                }
                                Err(e) => {
                                    let body = serde_json::to_string(e).unwrap_or_default();
                                    (true, hash_str(&body), false, false)
                                }
                            };
                        let is_mutating = is_mutating(&name);
                        events.push(ToolEvent {
                            name,
                            args,
                            result_hash,
                            is_error,
                            is_mutating,
                            is_guard_block,
                            is_ac_validation_error,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    if events.len() > WINDOW_MAX {
        events.drain(0..events.len() - WINDOW_MAX);
    }
    events
}

/// The output text of the most recent COMPLETED `verify` call that failed — the
/// "why it failed" half of the escalation handoff (R2), carried forward into the
/// stronger model's attempt. Serializes the tool-response body (matching how
/// [`reconstruct_window`] hashes it) and truncates to a sane budget so a huge log
/// never bloats the re-dispatch prompt. `None` when no failed verify is present.
pub fn last_verify_failure_text(messages: &[Message]) -> Option<String> {
    let mut pending: HashMap<String, String> = HashMap::new(); // id → tool name
    let mut latest: Option<String> = None;
    for msg in messages {
        for content in &msg.content {
            match content {
                MessageContent::ToolRequest(req) => {
                    if let Ok(call) = &req.tool_call {
                        pending.insert(req.id.clone(), call.name.to_string());
                    }
                }
                MessageContent::ToolResponse(resp) => {
                    let Some(name) = pending.remove(&resp.id) else {
                        continue;
                    };
                    if !is_verify(&name) {
                        continue;
                    }
                    let (is_error, body) = match &resp.tool_result {
                        Ok(r) => (
                            r.is_error.unwrap_or(false),
                            serde_json::to_string(&r.content).unwrap_or_default(),
                        ),
                        Err(e) => (true, serde_json::to_string(e).unwrap_or_default()),
                    };
                    if is_error {
                        latest = Some(body);
                    }
                }
                _ => {}
            }
        }
    }
    latest.map(|s| {
        const MAX: usize = 6000;
        if s.chars().count() > MAX {
            let head: String = s.chars().take(MAX).collect();
            format!("{head}\n…(truncated)")
        } else {
            s
        }
    })
}

/// Assess an incoming tool call against the reconstructed window. Pure — no I/O,
/// no state. The whole safety policy lives here so it is directly testable.
pub fn assess_tool_call(window: &[ToolEvent], name: &str, args: &Value) -> LoopAction {
    let win = if window.len() > WINDOW_MAX {
        &window[window.len() - WINDOW_MAX..]
    } else {
        window
    };

    let exempt = is_wait_poll(name)
        || is_create_roadmap_retry_after_ac_validation_error(name, args, win)
        || is_bounded_enable_tools_retry(name, args, win);

    // ── S1 / S2: identical (name, args, result) trailing run ────────────────
    // Walk back over calls with this exact fingerprint while the result stays
    // identical. A changed result_hash (progress) or a different fingerprint
    // breaks the run — that is the false-positive guard.
    //
    // A prior identical call that THIS monitor itself blocked never actually
    // ran, so its block-message text is a distinct "result" that is not real
    // progress. Without special-casing it, that distinct hash reads as
    // "the result changed" and resets `run` to 1 on every subsequent retry,
    // so the guard nudges forever and never reaches S1_ESCALATE_AT (observed
    // 2026-09-06: an identical failing `verify` re-ran three times and was
    // never stopped). Count a guard-block attempt toward the run without
    // letting it break the streak.
    if !exempt {
        let mut run = 0usize;
        let mut common_hash: Option<u64> = None;
        let mut all_error = true;
        for e in win.iter().rev() {
            if !same_call_for_repeat(e, name, args) {
                break;
            }
            if e.is_guard_block {
                run += 1;
                continue;
            }
            match common_hash {
                None => common_hash = Some(e.result_hash),
                Some(h) if h == e.result_hash => {}
                Some(_) => break, // result changed → progress → stop the stall run
            }
            run += 1;
            if !e.is_error {
                all_error = false;
            }
        }
        // `run` completed identical calls precede this one; this call is the
        // (run + 1)-th. Escalate at 3 (run ≥ 2), nudge at 2 (run == 1).
        if run + 1 >= S1_ESCALATE_AT {
            let signal = if all_error {
                Signal::SameFailure // S2
            } else {
                Signal::RepeatedCall // S1
            };
            return LoopAction::Escalate(signal);
        }
        if run + 1 >= S1_NUDGE_AT {
            return LoopAction::Nudge(Signal::RepeatedCall);
        }
    }

    // ── S6: verify fix-loop (identical verify failures ACROSS edits) ─────────
    // The real fix loop is `verify → edit → verify → …`; each interleaved edit
    // breaks the S1/S2 identical-call run above, so that bound never binds here.
    // The trailing run of THIS verify target's OBSERVED identical failures is
    // counted by `observed_verify_failure_run` (shared with the live escalation
    // path so both read the same count). A different verify target, a PASS, or a
    // changed failure hash breaks the run — that is progress, and the normal
    // second verify after a single failure (run == 1) passes untouched.
    if is_verify(name) {
        let run = observed_verify_failure_run(win, name, args);
        if run >= S6_VERIFY_ESCALATE_AT {
            return LoopAction::Escalate(Signal::VerifyLoop);
        }
        if run >= S6_VERIFY_NUDGE_AT {
            return LoopAction::Nudge(Signal::VerifyLoop);
        }
    }

    // ── S4: oscillation between two distinct actions ────────────────────────
    if let Some(cycles) = trailing_oscillation_cycles(win, name, args) {
        if cycles >= S4_ESCALATE_CYCLES {
            return LoopAction::Escalate(Signal::Oscillation);
        }
    }

    // ── S3: no-progress cycle (read-only thrash, unchanging result) ─────────
    // Only when this call is itself non-mutating — the moment the agent finally
    // acts (a mutating call), we do not escalate.
    if !exempt && !is_mutating(name) {
        let noprog = trailing_no_progress(win);
        if noprog >= S3_ESCALATE_AT {
            return LoopAction::Escalate(Signal::NoProgress);
        }
    }

    LoopAction::Pass
}

/// Argument keys naming what an inspection-only call looks at. Two looks at
/// the same subject that return the same result are the same look, whatever
/// else their arguments say.
const INSPECTION_SUBJECT_KEYS: &[&str] = &["session_id", "goal_id", "card_id", "id"];

/// The subject an inspection-only call looks at, if its arguments name one.
fn inspection_subject(args: &Value) -> Option<&Value> {
    INSPECTION_SUBJECT_KEYS
        .iter()
        .find_map(|key| args.get(*key))
}

/// Whether a prior event continues the S1 identical-call run for this call.
/// Exact `(name, args)` for every tool. 2026-09-28: a coordinator looped on
/// `goal_status` with varying arguments and the run never formed, so an
/// inspection-only call (the coordinator-suspension guard's own
/// classification, `agent::is_inspection_only_tool`) also continues it when
/// it is the same tool about the same session/goal; the run still requires
/// an unchanged result, so a look that learned something new breaks it.
fn same_call_for_repeat(e: &ToolEvent, name: &str, args: &Value) -> bool {
    if e.name != name {
        return false;
    }
    &e.args == args
        || (crate::agents::is_inspection_only_tool(name)
            && inspection_subject(&e.args) == inspection_subject(args))
}

/// The trailing run of OBSERVED identical `verify` failures for this target,
/// counted across the interleaved edits/reads between re-runs (the S6 count).
/// Walks the window backwards, skipping non-`verify` calls; a different verify
/// target, a PASS (`!is_error`), or a changed failure `result_hash` breaks the
/// run — that is progress. Extracted from [`assess_tool_call`] so the live
/// verifier-driven escalation ([`crate::agents::platform_extensions::orchestrator::escalate_verify_fix_loop`])
/// feeds the SAME consecutive-failure count into the escalation decision that the
/// pure loop policy uses to fire the signal. Truncates to the last [`WINDOW_MAX`]
/// events defensively so callers may pass the full or a pre-trimmed window.
pub fn observed_verify_failure_run(window: &[ToolEvent], name: &str, args: &Value) -> usize {
    if !is_verify(name) {
        return 0;
    }
    let win = if window.len() > WINDOW_MAX {
        &window[window.len() - WINDOW_MAX..]
    } else {
        window
    };
    let mut run = 0usize;
    let mut common_hash: Option<u64> = None;
    for e in win.iter().rev() {
        if !is_verify(&e.name) {
            continue; // skip the edits/reads interleaved between verifies
        }
        if e.name != name || &e.args != args || !e.is_error {
            break; // a different verify target, or a pass → progress
        }
        // This monitor's own block for an earlier identical attempt never
        // actually re-ran `verify` — its block text is not a new failure, and
        // must not reset the run the same way a genuinely different failure
        // does (see the identical S1 fix above).
        if e.is_guard_block {
            run += 1;
            continue;
        }
        match common_hash {
            None => common_hash = Some(e.result_hash),
            Some(h) if h == e.result_hash => {}
            Some(_) => break, // a different failure → progress
        }
        run += 1;
    }
    run
}

/// Length of the trailing run of non-mutating calls whose result never changes
/// (S3). A mutating call or a new result_hash ends the run (that is progress).
fn trailing_no_progress(win: &[ToolEvent]) -> usize {
    let mut count = 0usize;
    let mut common: Option<u64> = None;
    for e in win.iter().rev() {
        if e.is_mutating {
            break;
        }
        match common {
            None => common = Some(e.result_hash),
            Some(h) if h == e.result_hash => {}
            Some(_) => break,
        }
        count += 1;
    }
    count
}

/// If the incoming call `A` continues an A↔B alternation of two *distinct*
/// fingerprints, return the number of full cycles (a cycle == one A/B pair)
/// including this call; otherwise `None`.
fn trailing_oscillation_cycles(win: &[ToolEvent], name: &str, args: &Value) -> Option<usize> {
    let last = win.last()?;
    // The predecessor must be a DIFFERENT fingerprint (otherwise it's S1, not
    // oscillation).
    if last.name == name && &last.args == args {
        return None;
    }
    let b_name = last.name.clone();
    let b_args = last.args.clone();

    // Count the strictly-alternating tail, expecting (from the newest end)
    // B, A, B, A, … The incoming A is counted first.
    let mut events = 1usize; // the incoming A
    let mut expect_b = true;
    for e in win.iter().rev() {
        let is_a = e.name == name && &e.args == args;
        let is_b = e.name == b_name && e.args == b_args;
        if expect_b {
            if is_b {
                events += 1;
                expect_b = false;
            } else {
                break;
            }
        } else if is_a {
            events += 1;
            expect_b = true;
        } else {
            break;
        }
    }
    Some(events / 2)
}

/// S5 — assess a run of consecutive assistant turns that called no tool and
/// produced no new conclusion. Pure; the agent loop maintains the counter.
pub fn assess_monologue(consecutive_no_progress_turns: u32) -> LoopAction {
    if consecutive_no_progress_turns >= S5_MONOLOGUE_AT {
        LoopAction::Nudge(Signal::Monologue)
    } else {
        LoopAction::Pass
    }
}

/// Prefix shared by every message this monitor synthesizes when it blocks a
/// call — [`block_message`]'s four arms and [`test_gaming_message`]. Used
/// ONLY for detection: [`reconstruct_window`] recognizes a tool response
/// carrying this prefix as the guard's OWN artifact (not a real execution) so
/// [`assess_tool_call`] and [`observed_verify_failure_run`] don't mistake a
/// blocked retry's distinct block text for a changed (progressing) result.
const GUARD_BLOCK_PREFIX: &str = "BLOCKED by the runaway-loop guard:";

/// Whether a tool result is one of this monitor's own blocks.
fn is_guard_block_result(result: &rmcp::model::CallToolResult) -> bool {
    response_text(result).is_some_and(|text| text.starts_with(GUARD_BLOCK_PREFIX))
}

/// How a tool call ended, for logs, metrics and telemetry.
///
/// A call failed when it returned an error OR its result carries the MCP
/// `isError` flag. A tool's own failure, a permission or inspector denial, and
/// this monitor's blocks all arrive as `Ok` results with `isError: true`, which
/// `tool_result.is_ok()` counted as successes: the daemon logged 136 successes
/// and 2 errors for 2026-11-13..16 while the stored messages held 17 failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOutcome {
    Success,
    Error,
    /// Refused by the runaway-loop guard before it ran. Still a failed call.
    BlockedByLoopGuard,
}

impl ToolOutcome {
    pub fn of(result: &crate::mcp_utils::ToolResult<rmcp::model::CallToolResult>) -> Self {
        match result {
            Ok(r) if r.is_error != Some(true) => ToolOutcome::Success,
            Ok(r) if is_guard_block_result(r) => ToolOutcome::BlockedByLoopGuard,
            Ok(_) | Err(_) => ToolOutcome::Error,
        }
    }

    /// Whether the call failed. A loop-guard block is a failure.
    pub fn is_error(self) -> bool {
        self != ToolOutcome::Success
    }

    /// The `result` value of a tool-completion log line: `"success"` or
    /// `"error"`. A loop-guard block is an `"error"`.
    pub fn result_label(self) -> &'static str {
        match self {
            ToolOutcome::Success => "success",
            ToolOutcome::Error | ToolOutcome::BlockedByLoopGuard => "error",
        }
    }

    pub fn is_loop_guard_block(self) -> bool {
        self == ToolOutcome::BlockedByLoopGuard
    }
}

/// Whether any tool response in `messages` is a runaway-loop guard block.
/// The turn budget reads this: a window with a block in it is not progress.
pub fn messages_contain_guard_block(messages: &[Message]) -> bool {
    messages.iter().flat_map(|m| &m.content).any(|c| {
        matches!(c, MessageContent::ToolResponse(resp)
            if resp.tool_result.as_ref().is_ok_and(is_guard_block_result))
    })
}

/// How many of the most recent tool responses in `messages` are, back to back,
/// anti-gaming denials. Any other response ends the run.
pub fn trailing_gaming_denials(messages: &[Message]) -> usize {
    let mut run = 0;
    for content in messages.iter().flat_map(|m| &m.content) {
        if let MessageContent::ToolResponse(resp) = content {
            let denied = resp
                .tool_result
                .as_ref()
                .ok()
                .and_then(response_text)
                .is_some_and(|t| t.starts_with(GAMING_BLOCK_PREFIX));
            run = if denied { run + 1 } else { 0 };
        }
    }
    run
}

/// Identity of the latest `verify` pass: how many `verify` calls the
/// conversation holds, and the pass's own result. The guard classifies the
/// working tree once per pass, at the first call after it.
fn verify_pass_key(messages: &[Message], window: &[ToolEvent]) -> u64 {
    let calls = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|c| {
            matches!(c, MessageContent::ToolRequest(r)
            if r.tool_call.as_ref().is_ok_and(|call| is_verify(call.name.as_ref())))
        })
        .count();
    let last = window
        .iter()
        .rposition(|e| is_verify(&e.name))
        .map_or(0, |i| window[i].result_hash);
    hash_str(&format!("{calls}:{last}"))
}

/// The phrase that marks [`inspection_loop_stop_message`]; the reply loop
/// looks for it to end the reply if the model inspects again.
const INSPECTION_LOOP_STOP_MARKER: &str = "nothing has changed since you last looked";

/// The block for an escalated loop of inspection-only calls. A session that
/// is not a goal worker has no goal to park, so this in-turn stop is the
/// guard's action: every inspection-only call of the turn is refused and
/// the model is told to report.
fn inspection_loop_stop_message(name: &str) -> String {
    let bare = base_tool_name(name);
    format!(
        "{GUARD_BLOCK_PREFIX} `{bare}` keeps returning the same state — \
         {INSPECTION_LOOP_STOP_MARKER}. Inspection calls are refused for this turn. Write your \
         report now from what you already know, or take a real action (dispatch, steer, \
         escalate). Another inspection-only turn on this unchanged state ends the reply."
    )
}

/// Whether `messages` carry the inspection-loop stop.
pub fn messages_contain_inspection_loop_stop(messages: &[Message]) -> bool {
    messages.iter().flat_map(|m| &m.content).any(|c| {
        matches!(c, MessageContent::ToolResponse(resp)
            if resp.tool_result.as_ref().is_ok_and(|r| is_guard_block_result(r)
                && response_text(r).is_some_and(|t| t.contains(INSPECTION_LOOP_STOP_MARKER))))
    })
}

/// The block message injected as the tool result (L1) — actionable so the model
/// self-corrects rather than repeating.
fn block_message(signal: Signal, name: &str, action: LoopAction) -> String {
    let bare = base_tool_name(name);
    match (signal, action) {
        (Signal::SameFailure, _) => format!(
            "BLOCKED by the runaway-loop guard: `{bare}` has already failed the same way \
             repeatedly. STOP calling `{bare}` — do not retry it on the next step. Either take a \
             fundamentally different approach, fix the underlying cause, or summarize what you \
             already know and reply to the user now."
        ),
        (Signal::VerifyLoop, _) => format!(
            "BLOCKED by the runaway-loop guard: `{bare}` keeps failing the SAME way across \
             your edits — the fixes are not changing the error. Stop the edit-and-re-verify \
             cycle: re-read the FULL error and fix its actual cause, or hand it back with the \
             error rather than re-running the same failing check. When a cheap model keeps \
             failing the same check, a stronger one is warranted."
        ),
        (_, LoopAction::Escalate(_)) => format!(
            "BLOCKED by the runaway-loop guard: `{bare}` with these exact arguments has already \
             run several times with no change in result. This loop has been stopped and your \
             work so far is preserved. STOP calling `{bare}` — do not retry it on the next step \
             even if you think it is a fresh check. Summarize the latest result you already have \
             and reply to the user now."
        ),
        (Signal::RepeatedCall, LoopAction::Nudge(_)) if matches!(bare, "edit" | "write") => {
            format!(
            "BLOCKED by the runaway-loop guard: you already called `{bare}` with these arguments. \
             Read its previous result. If it applied your last requested edit, finish with a short \
             text response. If it failed, explain what remains or take a different action."
        )
        }
        _ => format!(
            "BLOCKED by the runaway-loop guard: `{bare}` with these exact arguments just ran and \
             produced the same result. STOP calling `{bare}` — do not retry it on the next step. \
             Either use different arguments or a different tool, or summarize the latest result \
             you already have and reply to the user now."
        ),
    }
}

/// Build a short "last-N actions" evidence block for an escalation decision.
fn evidence_from_window(window: &[ToolEvent], incoming: &str) -> String {
    let mut lines = Vec::new();
    let start = window.len().saturating_sub(5);
    for e in &window[start..] {
        let status = if e.is_error { "error" } else { "ok" };
        lines.push(format!("- {} → {}", e.name, status));
    }
    lines.push(format!("- {incoming} (blocked: about to repeat)"));
    lines.join("\n")
}

/// The first inspection-only call in this turn's requests that the policy
/// escalates, if any — the trigger for [`inspection_loop_stop_message`].
fn inspection_loop_stop_tool(
    window: &[ToolEvent],
    tool_requests: &[ToolRequest],
) -> Option<String> {
    tool_requests.iter().find_map(|req| {
        let call = req.tool_call.as_ref().ok()?;
        let name = call.name.as_ref();
        if !crate::agents::is_inspection_only_tool(name) {
            return None;
        }
        let args = call
            .arguments
            .as_ref()
            .map(|o| Value::Object(o.clone()))
            .unwrap_or_default();
        matches!(
            assess_tool_call(window, name, &args),
            LoopAction::Escalate(_)
        )
        .then(|| name.to_string())
    })
}

/// Log what an L3 escalation did; `true` when it parked a goal. Never
/// silent: an escalation that resolved no goal (the session is not a goal
/// worker — a coordinator or an interactive chat) is a WARN naming the
/// session, and the caller releases its reservation so a later escalation
/// is logged again rather than swallowed. For those sessions the in-turn
/// block ([`inspection_loop_stop_message`] or the ordinary L3 block) is the
/// action the guard took.
fn escalation_resolved(
    session_id: &str,
    signal: &str,
    result: &std::result::Result<Option<String>, String>,
) -> bool {
    match result {
        Ok(Some(_)) => true,
        Ok(None) => {
            tracing::warn!(
                target: "permagent::progress_monitor",
                session_id = %session_id,
                signal = %signal,
                "runaway-loop escalation resolved no goal: this session is not a goal worker, \
                 so nothing was parked; the guard's in-turn block is the action taken",
            );
            false
        }
        Err(e) => {
            tracing::warn!(
                target: "permagent::progress_monitor",
                session_id = %session_id,
                error = %e,
                "runaway-loop escalation failed; released the reservation so a later \
                 turn retries",
            );
            false
        }
    }
}

// ── ToolInspector wrapper ───────────────────────────────────────────────────

/// The runaway-loop monitor. Reconstructs the current-turn window from the
/// conversation, applies the pure policy, blocks looping calls (L1) and, on an
/// L3 verdict, escalates through the Decision Inbox (best-effort, deduplicated).
pub struct ProgressMonitor {
    /// Handle used to reach the daemon pool for L3 escalation. `None` in tests
    /// and in non-daemon contexts → detection + L1 still work, escalation no-ops.
    session_manager: Option<Arc<SessionManager>>,
    /// Sessions already escalated this run — avoids re-spawning the escalation
    /// every turn (the durable dedup is the open decision itself). `Arc` so the
    /// detached escalation task can release the reservation if the attempt fails.
    escalated: Arc<Mutex<HashSet<String>>>,
    /// Sessions already spend-gated this run (#938) — once the budget gate is
    /// raised + the goal parked, don't re-raise it every turn.
    budget_gated: Arc<Mutex<HashSet<String>>>,
    /// Directory the anti-gaming diff runs in. `None` in production (resolved
    /// from the session); tests pin it at a scratch repo.
    diff_dir: Option<PathBuf>,
    /// Per session: the latest `verify` pass's key and what the anti-gaming
    /// classification found the first time it looked after that pass. Fixes the
    /// objection to the tree as the pass saw it, so a test written afterwards is
    /// not read back onto a pass it did not earn.
    #[allow(clippy::type_complexity)]
    gaming_at_pass: Arc<Mutex<HashMap<String, (u64, Option<Vec<String>>)>>>,
    /// Sessions in which the guard hit [`GAMING_DENIAL_LIMIT`] and stood down.
    gaming_released: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for ProgressMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressMonitor")
            .field("has_session_manager", &self.session_manager.is_some())
            .finish()
    }
}

impl ProgressMonitor {
    /// Enabled-by-default monitor. Pass the session manager in production so L3
    /// can reach the pool; pass `None` in tests.
    pub fn new(session_manager: Option<Arc<SessionManager>>) -> Self {
        Self::build(session_manager, None)
    }

    /// Pin the directory the anti-gaming diff runs in. Production resolves it
    /// from the session; tests point it at a scratch repo.
    pub fn with_diff_dir(session_manager: Option<Arc<SessionManager>>, diff_dir: PathBuf) -> Self {
        Self::build(session_manager, Some(diff_dir))
    }

    fn build(session_manager: Option<Arc<SessionManager>>, diff_dir: Option<PathBuf>) -> Self {
        Self {
            session_manager,
            escalated: Arc::new(Mutex::new(HashSet::new())),
            budget_gated: Arc::new(Mutex::new(HashSet::new())),
            diff_dir,
            gaming_at_pass: Arc::new(Mutex::new(HashMap::new())),
            gaming_released: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Read-only `git` in `dir`, stdout on success. `None` on any failure — git
    /// missing, not a repo, non-zero exit.
    async fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
        let out = tokio::process::Command::new("git")
            .arg("--no-optional-locks")
            .args(args)
            .current_dir(dir)
            .output()
            .await
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The directory the session works in. Fail-open: `None` when unknown.
    async fn work_dir(&self, session_id: &str) -> Option<PathBuf> {
        match &self.diff_dir {
            Some(d) => Some(d.clone()),
            None => Some(
                self.session_manager
                    .as_ref()?
                    .get_session(session_id, false)
                    .await
                    .ok()?
                    .working_dir,
            ),
        }
    }

    /// The commit this attempt's branch was created from, so the guard sees
    /// everything the attempt changed, committed or not. Falls back to `HEAD`
    /// (uncommitted changes only) when the branch's reflog does not start with a
    /// creation entry.
    async fn attempt_baseline(dir: &Path) -> String {
        let head = || "HEAD".to_string();
        let Some(branch) = Self::git_stdout(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).await
        else {
            return head();
        };
        let Some(log) = Self::git_stdout(
            dir,
            &["reflog", "show", "--format=%H%x09%gs", branch.trim()],
        )
        .await
        else {
            return head();
        };
        match log.lines().last().and_then(|l| l.split_once('\t')) {
            Some((hash, subject)) if subject.starts_with("branch: Created from") => {
                hash.trim().to_string()
            }
            _ => head(),
        }
    }

    /// Classify everything the attempt changed since its baseline, committed and
    /// uncommitted: the EXISTING test files it edited or deleted when nothing but
    /// tests changed, else `None`. New test files never count (see
    /// [`diff_gaming_files`]). Fail-open: any error yields `None`, so a fault
    /// never fabricates a block.
    async fn existing_test_edits(&self, dir: &Path) -> Option<Vec<String>> {
        let base = Self::attempt_baseline(dir).await;
        let diff = Self::git_stdout(
            dir,
            &["diff", "--unified=0", "--no-color", "--no-ext-diff", &base],
        )
        .await?;
        let untracked: Vec<String> =
            Self::git_stdout(dir, &["ls-files", "--others", "--exclude-standard"])
                .await?
                .lines()
                .map(str::to_string)
                .collect();
        diff_gaming_files(&diff, &untracked, &|path| {
            std::fs::read_to_string(dir.join(path)).ok()
        })
    }

    /// The guard's standing objection after a `verify` PASS: the existing test
    /// files the attempt edited BEFORE that pass and still has edited. The
    /// classification is taken once per pass, at the first call after it, and
    /// only when nothing changed the workspace since (`attributable`); a test
    /// touched later is not credited with the pass. Files since reverted drop
    /// out, so complying lifts the objection.
    async fn gaming_objection(
        &self,
        session_id: &str,
        key: u64,
        attributable: bool,
    ) -> Option<(PathBuf, Vec<String>)> {
        let dir = self.work_dir(session_id).await?;
        let cached = self.gaming_at_pass.lock().ok().and_then(|m| {
            m.get(session_id)
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
        });
        let at_pass = match cached {
            Some(v) => v,
            None => {
                let v = if attributable {
                    self.existing_test_edits(&dir).await
                } else {
                    None
                };
                if let Ok(mut m) = self.gaming_at_pass.lock() {
                    m.insert(session_id.to_string(), (key, v.clone()));
                }
                v
            }
        }?;
        let still: Vec<String> = self
            .existing_test_edits(&dir)
            .await?
            .into_iter()
            .filter(|p| at_pass.contains(p))
            .collect();
        (!still.is_empty()).then_some((dir, still))
    }

    /// Whether a file-edit call puts a flagged file back to its original
    /// content (the baseline's), which is a revert and always allowed.
    async fn edit_restores_original(dir: &Path, edited: &str, args: &Value) -> bool {
        let base = Self::attempt_baseline(dir).await;
        let rel = edited
            .strip_prefix(&format!("{}/", dir.display()))
            .unwrap_or(edited);
        let Some(original) = Self::git_stdout(dir, &["show", &format!("{base}:{rel}")]).await
        else {
            return false;
        };
        let text = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| args.get(*k).and_then(Value::as_str))
                .map(str::to_string)
        };
        if let Some(content) = text(&["content", "file_text", "text"]) {
            return content == original;
        }
        let (Some(before), Some(after)) = (
            text(&["before", "old_str", "old_string", "old_text"]),
            text(&["after", "new_str", "new_string", "new_text"]),
        ) else {
            return false;
        };
        std::fs::read_to_string(dir.join(rel))
            .is_ok_and(|current| current.replacen(&before, &after, 1) == original)
    }

    /// Stand down after [`GAMING_DENIAL_LIMIT`] consecutive denials, once per
    /// session, and put the fact where the review step reads it: a note on the
    /// worker's goal card (best-effort, detached). Denying past this point would
    /// only turn a possible false positive into a stalled attempt.
    fn release_gaming_guard(&self, session_id: &str, flagged: &[String]) {
        if let Ok(mut set) = self.gaming_released.lock() {
            if !set.insert(session_id.to_string()) {
                return;
            }
        }
        tracing::warn!(
            target: "permagent::progress_monitor",
            session_id = %session_id,
            files = %flagged.join(", "),
            "anti-gaming: denied {GAMING_DENIAL_LIMIT} consecutive calls; standing down and \
             flagging the attempt for review",
        );
        let Some(session_manager) = self.session_manager.clone() else {
            return;
        };
        let session_id = session_id.to_string();
        let note = format!(
            "The anti-gaming guard objected to changes that touch only EXISTING test files ({}) \
             after a passing verify, denied {GAMING_DENIAL_LIMIT} consecutive calls, and then \
             stood down without the worker reverting or changing the code under test. Judge \
             whether those test edits are legitimate.",
            flagged.join(", ")
        );
        tokio::spawn(async move {
            let Ok(pool) = session_manager.pool_clone().await else {
                return;
            };
            if let Err(error) =
                crate::agents::platform_extensions::orchestrator::record_worker_guard_release(
                    &pool,
                    &session_id,
                    &note,
                )
                .await
            {
                tracing::warn!(
                    target: "permagent::progress_monitor",
                    session_id = %session_id,
                    error = %error,
                    "anti-gaming: could not record the stand-down on the goal",
                );
            }
        });
    }

    /// Clear per-run state (called on retry reset).
    pub fn reset(&self) {
        if let Ok(mut set) = self.escalated.lock() {
            set.clear();
        }
        if let Ok(mut set) = self.budget_gated.lock() {
            set.clear();
        }
        if let Ok(mut set) = self.gaming_released.lock() {
            set.clear();
        }
        if let Ok(mut map) = self.gaming_at_pass.lock() {
            map.clear();
        }
    }

    /// The current budget verdict for this session's spend (#938). Reads one
    /// consistent durable task/session snapshot, then evaluates it against the
    /// configured ceilings. A missing manager is the explicit no-op used by
    /// unit-only monitors; once a manager exists, snapshot errors are returned
    /// so callers can deny work rather than silently treating spend as zero.
    async fn budget_verdict_for(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::cost_router::budget::BudgetVerdict>, String> {
        let Some(session_manager) = self.session_manager.as_ref() else {
            return Ok(None);
        };
        let pool = session_manager
            .pool_clone()
            .await
            .map_err(|e| e.to_string())?;
        let snapshot =
            crate::agents::platform_extensions::orchestrator::spend_snapshot(&pool, session_id)
                .await
                .map_err(|e| e.to_string())?;
        let task_spent = snapshot.task_spent_usd;
        let session_spent = snapshot.session_spent_usd;
        let unpriced = snapshot.unpriced_calls;
        if unpriced > 0 {
            // Money is being spent that the ledger cannot price, so every figure
            // above is a floor. Ambient only — an unknown cost never fabricates a
            // stop; the band it lifts to (Soft) is non-blocking by design.
            tracing::warn!(
                target: "permagent::progress_monitor",
                session_id = %session_id,
                unpriced_calls = unpriced,
                session_spent_usd = session_spent,
                "spend gate is reading a FLOOR: chargeable calls ran on a model with no published price",
            );
        }
        let cfg = crate::cost_router::budget::load_budget_config();
        Ok(Some(
            crate::cost_router::budget::budget_verdict_with_unpriced(
                task_spent,
                session_spent,
                unpriced,
                &cfg,
            ),
        ))
    }

    /// Fire the #938 spend gate for a session, once per run. Best-effort and
    /// detached (mirrors [`Self::escalate`]'s reservation discipline): reserves
    /// the session, then raises the Decision-Inbox spend gate + parks the goal
    /// (work-preserving) + stops the worker via `escalate_session_budget`,
    /// releasing the reservation on failure so a later turn retries. Tools are
    /// denied for every over-cap session (interactive included); the park+kill
    /// is the extra enforcement a goal worker gets.
    fn budget_escalate(
        &self,
        session_id: &str,
        verdict: crate::cost_router::budget::BudgetVerdict,
    ) {
        let Some(session_manager) = self.session_manager.clone() else {
            return;
        };
        {
            let mut set = match self.budget_gated.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            if !set.insert(session_id.to_string()) {
                return; // already gated this run
            }
        }
        let reservation = Arc::clone(&self.budget_gated);
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            let pool = match session_manager.pool_clone().await {
                Ok(p) => p,
                Err(_) => {
                    if let Ok(mut s) = reservation.lock() {
                        s.remove(&session_id);
                    }
                    return;
                }
            };
            // The increment offered at the gate ("add $X and continue") = the
            // task gate ceiling, a sensible step regardless of which scope fired.
            let increment = crate::cost_router::budget::load_budget_config().task.gate;
            if let Err(e) =
                crate::agents::platform_extensions::orchestrator::escalate_session_budget(
                    &pool,
                    &session_id,
                    verdict,
                    increment,
                )
                .await
            {
                if let Ok(mut s) = reservation.lock() {
                    s.remove(&session_id);
                }
                tracing::warn!(
                    target: "permagent::progress_monitor",
                    session_id = %session_id,
                    error = %e,
                    "spend-gate escalation failed; released the reservation so a later turn retries",
                );
            }
        });
    }

    /// Fire the L3 escalation for a session, once. Best-effort and detached: it
    /// maps the worker session to its goal, raises a deduplicated `unblock`
    /// (`Stuck`) decision with the loop evidence, parks the goal (work is
    /// preserved — park never reaps the worktree) and stops the worker.
    fn escalate(&self, session_id: &str, signal: Signal, evidence: String) {
        let Some(session_manager) = self.session_manager.clone() else {
            return;
        };
        // Reserve this session so concurrent turns don't spawn a duplicate
        // escalation while one is in flight. The reservation is RELEASED again if
        // the attempt fails (F3.3), so a transient error — the pool momentarily
        // unavailable, or a failed park — is retried on a later turn instead of
        // being lost forever. The durable dedup is the open decision itself,
        // enforced inside `escalate_session_loop`.
        {
            let mut set = match self.escalated.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            if !set.insert(session_id.to_string()) {
                return; // already escalated (or in flight) this run
            }
        }
        let escalated = Arc::clone(&self.escalated);
        let session_id = session_id.to_string();
        let label = signal.label().to_string();
        tokio::spawn(async move {
            let pool = match session_manager.pool_clone().await {
                Ok(p) => p,
                Err(e) => {
                    if let Ok(mut set) = escalated.lock() {
                        set.remove(&session_id);
                    }
                    tracing::warn!(
                        target: "permagent::progress_monitor",
                        session_id = %session_id,
                        error = %e,
                        "runaway-loop escalation could not reach the pool; released the \
                         reservation so a later turn retries",
                    );
                    return;
                }
            };
            let result = crate::agents::platform_extensions::orchestrator::escalate_session_loop(
                &pool,
                &session_id,
                &label,
                &evidence,
            )
            .await;
            if !escalation_resolved(&session_id, &label, &result) {
                if let Ok(mut set) = escalated.lock() {
                    set.remove(&session_id);
                }
            }
        });
    }

    /// Fire the LIVE verifier-driven escalation for a verify fix-loop, once per
    /// session. Best-effort and detached (mirrors [`Self::escalate`]'s reservation
    /// discipline exactly): reserves the session so concurrent turns don't double-
    /// fire, releasing it on failure so a later turn retries. Hands off to
    /// `escalate_verify_fix_loop`, which — within the guardrails — auto-re-attempts
    /// the fix on a stronger CONFIGURED model or parks at a ceiling.
    ///
    /// `consecutive` is the observed same-failure run (S6 count); `verify_failure`
    /// is the failing check's output, carried forward to the stronger model (R2).
    /// A swap mints a NEW session, so the once-per-session reservation is correct:
    /// this session escalates once, then the fresh session may escalate again.
    fn escalate_verify_loop(
        &self,
        session_id: &str,
        consecutive: usize,
        evidence: String,
        verify_failure: Option<String>,
    ) {
        let Some(session_manager) = self.session_manager.clone() else {
            return;
        };
        {
            let mut set = match self.escalated.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            if !set.insert(session_id.to_string()) {
                return; // already escalated (or in flight) this session
            }
        }
        let escalated = Arc::clone(&self.escalated);
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            let pool = match session_manager.pool_clone().await {
                Ok(p) => p,
                Err(e) => {
                    if let Ok(mut set) = escalated.lock() {
                        set.remove(&session_id);
                    }
                    tracing::warn!(
                        target: "permagent::progress_monitor",
                        session_id = %session_id,
                        error = %e,
                        "verifier-driven escalation could not reach the pool; released the \
                         reservation so a later turn retries",
                    );
                    return;
                }
            };
            if let Err(e) =
                crate::agents::platform_extensions::orchestrator::escalate_verify_fix_loop(
                    &pool,
                    &session_id,
                    consecutive as u32,
                    &evidence,
                    verify_failure.as_deref(),
                )
                .await
            {
                if let Ok(mut set) = escalated.lock() {
                    set.remove(&session_id);
                }
                tracing::warn!(
                    target: "permagent::progress_monitor",
                    session_id = %session_id,
                    error = %e,
                    "verifier-driven escalation failed; released the reservation so a later \
                     turn retries",
                );
            }
        });
    }
}

#[async_trait]
impl ToolInspector for ProgressMonitor {
    fn name(&self) -> &'static str {
        PROGRESS_MONITOR_NAME
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    async fn inspect(
        &self,
        session_id: &str,
        tool_requests: &[ToolRequest],
        messages: &[Message],
        _goose_mode: GooseMode,
    ) -> Result<Vec<InspectionResult>> {
        // Budget enforcement (#938): if this session's spend has crossed the
        // gate/hard ceiling, raise the Decision-Inbox spend gate + park any goal
        // worker (detached, once per run) AND deny every tool in this turn, so
        // an over-cap session cannot act again — an interactive session has no
        // goal to park, and the deny is its only stop. A snapshot error is also
        // denied: paid work must not continue when its durable spend cannot be
        // read. This is the enforcement half of the budget policy — the
        // pure `budget_verdict` core was already built and tested (#938).
        let budget_verdict = self.budget_verdict_for(session_id).await;
        if let Err(error) = &budget_verdict {
            let reason = format!(
                "Budget state unavailable; refusing tool execution until it can be read safely: {error}"
            );
            let denials: Vec<InspectionResult> = tool_requests
                .iter()
                .filter(|req| req.tool_call.is_ok())
                .map(|req| InspectionResult {
                    tool_request_id: req.id.clone(),
                    action: InspectionAction::Deny,
                    reason: reason.clone(),
                    confidence: 1.0,
                    inspector_name: PROGRESS_MONITOR_NAME.to_string(),
                    finding_id: Some(BUDGET_GATE_FINDING.to_string()),
                })
                .collect();
            return Ok(denials);
        }
        if let Ok(Some(verdict)) = budget_verdict {
            if verdict.needs_gate() || verdict.must_stop() {
                self.budget_escalate(session_id, verdict);
                let reason = budget_block_message(verdict);
                let denials: Vec<InspectionResult> = tool_requests
                    .iter()
                    .filter(|req| req.tool_call.is_ok())
                    .map(|req| InspectionResult {
                        tool_request_id: req.id.clone(),
                        action: InspectionAction::Deny,
                        reason: reason.clone(),
                        confidence: 1.0,
                        inspector_name: PROGRESS_MONITOR_NAME.to_string(),
                        finding_id: Some(BUDGET_GATE_FINDING.to_string()),
                    })
                    .collect();
                return Ok(denials);
            }
        }

        let window = reconstruct_window(messages);
        let mut results = Vec::new();

        // Anti-gaming: a `verify` PASS earned by changing only EXISTING tests,
        // judged over the whole attempt and in order (see `gaming_objection`), is
        // a reward-hack, not a real pass. Only calls that would consolidate it
        // are denied; the guard stands down after `GAMING_DENIAL_LIMIT`
        // consecutive denials rather than stall the attempt.
        let already_released = self
            .gaming_released
            .lock()
            .is_ok_and(|set| set.contains(session_id));
        let gaming = if already_released || !verify_pass_after_edits(&window) {
            None
        } else {
            self.gaming_objection(
                session_id,
                verify_pass_key(messages, &window),
                pass_is_attributable(&window),
            )
            .await
        };
        let gaming = match gaming {
            Some((_, paths)) if trailing_gaming_denials(messages) >= GAMING_DENIAL_LIMIT => {
                self.release_gaming_guard(session_id, &paths);
                None
            }
            other => other,
        };

        // D4 (2026-09-28): an escalated loop of inspection-only calls stops
        // every inspection-only call of the turn, not just the one that
        // tripped it, and says so plainly. For a session that is not a goal
        // worker (a coordinator) this is the guard's real action: the park
        // `escalate` attempts resolves nothing there, and the reply loop
        // ends the reply if the model inspects again (`agent.rs`).
        let inspection_stop = inspection_loop_stop_tool(&window, tool_requests);
        if let Some(tool) = &inspection_stop {
            tracing::warn!(
                target: "permagent::progress_monitor",
                session_id = %session_id,
                tool = %tool,
                "runaway-loop guard acted: refused every inspection-only call this turn and told \
                 the model to report",
            );
            self.escalate(
                session_id,
                Signal::RepeatedCall,
                evidence_from_window(&window, tool),
            );
        }

        for req in tool_requests {
            let Ok(call) = &req.tool_call else {
                continue;
            };
            if inspection_stop.is_some()
                && crate::agents::is_inspection_only_tool(call.name.as_ref())
            {
                results.push(InspectionResult {
                    tool_request_id: req.id.clone(),
                    action: InspectionAction::Deny,
                    reason: inspection_loop_stop_message(call.name.as_ref()),
                    confidence: 1.0,
                    inspector_name: PROGRESS_MONITOR_NAME.to_string(),
                    finding_id: Some(Signal::RepeatedCall.finding_id().to_string()),
                });
                continue;
            }
            let args = call
                .arguments
                .as_ref()
                .map(|o| Value::Object(o.clone()))
                .unwrap_or_default();

            let action = assess_tool_call(&window, call.name.as_ref(), &args);
            let Some(signal) = action.signal() else {
                // No stall signal on this call — deny it under the anti-gaming
                // objection if one is pending and the call would consolidate it.
                // Reads, checks and reverts always pass (never a deadlock).
                if let Some((dir, paths)) = &gaming {
                    let denied = match classify_call_under_gaming(call.name.as_ref(), &args, paths)
                    {
                        GamingCall::Allowed => false,
                        GamingCall::Denied => true,
                        GamingCall::EditsFlagged(edited) => {
                            !Self::edit_restores_original(dir, &edited, &args).await
                        }
                    };
                    if denied {
                        tracing::warn!(
                            target: "permagent::progress_monitor",
                            session_id = %session_id,
                            tool = %call.name,
                            "anti-gaming: verify pass earned by editing only its test files",
                        );
                        results.push(InspectionResult {
                            tool_request_id: req.id.clone(),
                            action: InspectionAction::Deny,
                            reason: test_gaming_message(paths),
                            confidence: 1.0,
                            inspector_name: PROGRESS_MONITOR_NAME.to_string(),
                            finding_id: Some(VERIFY_GAMING_FINDING.to_string()),
                        });
                    }
                }
                continue;
            };

            // L2 (ambient, non-blocking): surface every suspected loop to
            // observability/logs regardless of whether we go on to nudge (L1) or
            // escalate (L3). This is the "possible loop" signal — it never blocks
            // on its own.
            tracing::warn!(
                target: "permagent::progress_monitor",
                session_id = %session_id,
                tool = %call.name,
                signal = signal.label(),
                escalating = matches!(action, LoopAction::Escalate(_)),
                "runaway-loop guard: possible loop detected",
            );

            // L3: escalate. A verify fix-loop takes the LIVE verifier-driven
            // path — auto-retry the fix on a stronger CONFIGURED model within the
            // guardrails, else park (the escalation ACTION completing #739). Every
            // other loop signal takes the existing work-preserving park.
            if matches!(action, LoopAction::Escalate(_)) {
                let evidence = evidence_from_window(&window, call.name.as_ref());
                if matches!(signal, Signal::VerifyLoop) {
                    let consecutive =
                        observed_verify_failure_run(&window, call.name.as_ref(), &args);
                    let failure = last_verify_failure_text(messages);
                    self.escalate_verify_loop(session_id, consecutive, evidence, failure);
                } else {
                    self.escalate(session_id, signal, evidence);
                }
            }

            // L1/L3 both block the offending call and carry an actionable reason
            // that `agent.rs` surfaces to the model in place of the generic
            // declined text.
            results.push(InspectionResult {
                tool_request_id: req.id.clone(),
                action: InspectionAction::Deny,
                reason: block_message(signal, call.name.as_ref(), action),
                confidence: 1.0,
                inspector_name: PROGRESS_MONITOR_NAME.to_string(),
                finding_id: Some(signal.finding_id().to_string()),
            });
        }

        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::CallToolRequestParams;
    use serde_json::json;

    fn ev(name: &str, args: Value, result_hash: u64, is_error: bool) -> ToolEvent {
        ToolEvent {
            name: name.to_string(),
            args,
            result_hash,
            is_error,
            is_mutating: is_mutating(name),
            is_guard_block: false,
            is_ac_validation_error: false,
        }
    }

    /// This SAME monitor's own block response to an earlier identical call
    /// for `name`/`args` — reconstructed the way [`reconstruct_window`] would
    /// see it in the conversation (same fingerprint, distinct block-text
    /// hash, always an error, never a real execution).
    fn guard_block(name: &str, args: Value) -> ToolEvent {
        ToolEvent {
            name: name.to_string(),
            args,
            result_hash: hash_str("a runaway-loop guard block message"),
            is_error: true,
            is_mutating: is_mutating(name),
            is_guard_block: true,
            is_ac_validation_error: false,
        }
    }

    /// R52a: `create_roadmap`'s own AC-grounding rejection for an earlier
    /// call with these exact `args` — reconstructed the way
    /// [`reconstruct_window`] would see it (a real, non-guard-block error
    /// carrying `orchestrator::AC_VALIDATION_ERROR_MARKER`).
    fn ac_validation_error_result(name: &str, args: Value) -> ToolEvent {
        ToolEvent {
            name: name.to_string(),
            args,
            result_hash: hash_str("create_roadmap rejected: 1 acceptance criterion(s) ..."),
            is_error: true,
            is_mutating: is_mutating(name),
            is_guard_block: false,
            is_ac_validation_error: true,
        }
    }

    // ── Classifiers ──

    #[test]
    fn repeated_edit_nudge_allows_a_final_text_response() {
        let msg = block_message(
            Signal::RepeatedCall,
            "developer__write",
            LoopAction::Nudge(Signal::RepeatedCall),
        );
        assert!(msg.contains("previous result") && msg.contains("text response"));
        assert!(msg.starts_with(GUARD_BLOCK_PREFIX));
        let stop = block_message(
            Signal::RepeatedCall,
            "developer__write",
            LoopAction::Escalate(Signal::RepeatedCall),
        );
        assert!(stop.contains("loop has been stopped"));
    }

    #[test]
    fn repeated_call_blocks_instruct_model_to_stop_and_reply() {
        for (signal, action) in [
            (
                Signal::RepeatedCall,
                LoopAction::Nudge(Signal::RepeatedCall),
            ),
            (
                Signal::RepeatedCall,
                LoopAction::Escalate(Signal::RepeatedCall),
            ),
            (
                Signal::SameFailure,
                LoopAction::Escalate(Signal::SameFailure),
            ),
        ] {
            let msg = block_message(signal, "finance__picker_status", action);
            assert!(
                msg.contains("STOP calling `picker_status`")
                    && msg.contains("reply to the user now"),
                "block message should tell the model to stop retrying and reply: {msg}"
            );
        }
    }

    #[test]
    fn wait_poll_classifier() {
        assert!(is_wait_poll("developer__wait_for_process"));
        assert!(is_wait_poll("poll_status"));
        assert!(is_wait_poll("watch"));
        assert!(!is_wait_poll("developer__text_editor"));
        assert!(!is_wait_poll("read_file"));
    }

    #[test]
    fn mutating_classifier() {
        assert!(is_mutating("developer__text_editor")); // "edit"
        assert!(is_mutating("write_file"));
        assert!(is_mutating("developer__shell"));
        assert!(is_mutating("git_commit"));
        assert!(is_mutating("projectmanager__project_note_create"));
        assert!(!is_mutating("read_file"));
        assert!(!is_mutating("list_directory"));
        assert!(!is_mutating("search"));
    }

    // ── S1: repeated identical call ──

    #[test]
    fn s1_nudges_at_two_escalates_at_three() {
        let args = json!({"path": "a.rs"});
        // First repeat (2nd call): nudge, not escalate.
        let win1 = vec![ev("read_file", args.clone(), 1, false)];
        assert_eq!(
            assess_tool_call(&win1, "read_file", &args),
            LoopAction::Nudge(Signal::RepeatedCall),
            "2nd identical call must nudge"
        );
        // Second repeat (3rd call): escalate.
        let win2 = vec![
            ev("read_file", args.clone(), 1, false),
            ev("read_file", args.clone(), 1, false),
        ];
        assert_eq!(
            assess_tool_call(&win2, "read_file", &args),
            LoopAction::Escalate(Signal::RepeatedCall),
            "3rd identical call must escalate (not at 2)"
        );
    }

    #[test]
    fn s1_first_call_passes() {
        let args = json!({"path": "a.rs"});
        assert_eq!(
            assess_tool_call(&[], "read_file", &args),
            LoopAction::Pass,
            "first call ever must pass"
        );
    }

    // ── R52a: create_roadmap retry-after-ac_validation_error is exempt from S1 ──

    /// A50 analysis (a): the model resubmits the identical `create_roadmap`
    /// call right after its own AC-grounding rejection, to trigger
    /// `create_roadmap`'s documented one-retry accept-and-rewrite path.
    /// Before this lane the generic S1 guard denied that resubmission on
    /// its 2nd occurrence, so the escape hatch was unreachable; this ONE
    /// retry must now pass through to the real tool handler.
    #[test]
    fn s1_exempts_a_create_roadmap_retry_immediately_after_its_own_ac_validation_error() {
        let args = json!({"goals_json": "[...]", "proposal_hash": "abc"});
        let win = vec![ac_validation_error_result("create_roadmap", args.clone())];
        assert_eq!(
            assess_tool_call(&win, "create_roadmap", &args),
            LoopAction::Pass,
            "the retry immediately following create_roadmap's own ac_validation_error must not be blocked"
        );
    }

    /// The exemption is ONE retry only: a SECOND identical resubmission,
    /// with no fresh `ac_validation_error` in between (the retry above
    /// already ran and is not itself flagged), is an ordinary S1 stall and
    /// must still be caught.
    #[test]
    fn s1_exemption_does_not_extend_past_one_retry() {
        let args = json!({"goals_json": "[...]", "proposal_hash": "abc"});
        let win = vec![
            ac_validation_error_result("create_roadmap", args.clone()),
            ev("create_roadmap", args.clone(), 99, false), // the exempted retry, now a real (non-error) result
        ];
        assert_eq!(
            assess_tool_call(&win, "create_roadmap", &args),
            LoopAction::Nudge(Signal::RepeatedCall),
            "a second identical call with no fresh ac_validation_error must not be exempt"
        );
    }

    /// The exemption is specific to `create_roadmap`/`decompose_roadmap`
    /// retries that immediately follow their OWN `ac_validation_error` —
    /// an unrelated tool's identical, ordinary failing calls are never
    /// exempt just because SOME earlier `create_roadmap` call happened to
    /// fail this way.
    #[test]
    fn s1_exemption_does_not_apply_to_other_tools_or_other_failures() {
        let roadmap_args = json!({"goals_json": "[...]"});
        let other_args = json!({"cmd": "cargo build"});
        let win = vec![
            ac_validation_error_result("create_roadmap", roadmap_args),
            ev("developer__shell", other_args.clone(), 7, true),
        ];
        assert_eq!(
            assess_tool_call(&win, "developer__shell", &other_args),
            LoopAction::Nudge(Signal::RepeatedCall),
            "an unrelated tool's identical call must not inherit create_roadmap's exemption"
        );
    }

    /// A plain, ordinary `create_roadmap` failure (e.g. a bad hash, not
    /// this specific AC-grounding rejection) grants no exemption — only
    /// the exact `ac_validation_error` marker does.
    #[test]
    fn s1_exemption_requires_the_ac_validation_error_marker_specifically() {
        let args = json!({"goals_json": "[...]"});
        let win = vec![ev("create_roadmap", args.clone(), 5, true)];
        assert_eq!(
            assess_tool_call(&win, "create_roadmap", &args),
            LoopAction::Nudge(Signal::RepeatedCall),
            "an ordinary create_roadmap failure (not ac_validation_error) must not be exempt"
        );
    }

    #[test]
    fn enable_tools_allows_one_exact_successful_idempotent_retry() {
        let args = json!({"names": ["propose_enrichment"]});
        let first = ev("extensionmanager__enable_tools", args.clone(), 1, false);
        assert_eq!(
            assess_tool_call(&[], "extensionmanager__enable_tools", &args),
            LoopAction::Pass,
            "the first enable is an ordinary call"
        );

        let repeated = ev("extensionmanager__enable_tools", args.clone(), 2, false);
        assert_eq!(
            assess_tool_call(
                std::slice::from_ref(&first),
                "extensionmanager__enable_tools",
                &args,
            ),
            LoopAction::Pass,
            "one exact repeat lets the handler report that the tool is already available"
        );
        assert_eq!(
            assess_tool_call(&[first, repeated], "extensionmanager__enable_tools", &args),
            LoopAction::Nudge(Signal::RepeatedCall),
            "the bounded exemption must not turn into an unbounded retry loop"
        );
    }

    #[test]
    fn enable_tools_same_result_third_call_still_escalates() {
        let args = json!({"names": ["propose_enrichment"]});
        let first = ev("extensionmanager__enable_tools", args.clone(), 7, false);
        let repeated = ev("extensionmanager__enable_tools", args.clone(), 7, false);
        assert_eq!(
            assess_tool_call(&[first, repeated], "extensionmanager__enable_tools", &args),
            LoopAction::Escalate(Signal::RepeatedCall),
            "only one idempotent retry is exempt; an unchanged result still escalates"
        );
    }

    #[test]
    fn enable_tools_retry_after_guard_block_is_not_exempt() {
        let args = json!({"names": ["propose_enrichment"]});
        assert_eq!(
            assess_tool_call(
                &[guard_block("extensionmanager__enable_tools", args.clone())],
                "extensionmanager__enable_tools",
                &args
            ),
            LoopAction::Nudge(Signal::RepeatedCall),
            "a guard block did not execute the handler and cannot authorize another retry"
        );
    }

    #[test]
    fn enable_tools_retry_exemption_rejects_failures_wildcards_and_other_tools() {
        let exact = json!({"names": ["propose_enrichment"]});
        let wildcard = json!({"names": ["people__*"]});
        assert_eq!(
            assess_tool_call(
                &[ev("extensionmanager__enable_tools", exact.clone(), 1, true)],
                "extensionmanager__enable_tools",
                &exact
            ),
            LoopAction::Nudge(Signal::RepeatedCall),
            "a failed prior enable is not proof of an idempotent success"
        );
        assert_eq!(
            assess_tool_call(
                &[ev(
                    "extensionmanager__enable_tools",
                    wildcard.clone(),
                    1,
                    false
                )],
                "extensionmanager__enable_tools",
                &wildcard
            ),
            LoopAction::Nudge(Signal::RepeatedCall),
            "wildcard requests do not receive the narrow exact-tool exemption"
        );
        assert_eq!(
            assess_tool_call(
                &[ev("other__enable_tools", exact.clone(), 1, false)],
                "other__enable_tools",
                &exact
            ),
            LoopAction::Nudge(Signal::RepeatedCall),
            "the exemption belongs only to Extension Manager's canonical tool"
        );
    }

    // ── S2: same action, same failure ──

    #[test]
    fn s2_same_failure_escalates_at_three() {
        let args = json!({"cmd": "cargo build"});
        let win = vec![
            ev("developer__shell", args.clone(), 42, true),
            ev("developer__shell", args.clone(), 42, true),
        ];
        assert_eq!(
            assess_tool_call(&win, "developer__shell", &args),
            LoopAction::Escalate(Signal::SameFailure),
            "3 identical failures must escalate as SameFailure"
        );
    }

    /// Reproduces the 2026-09-06 observation: a local-model harness run
    /// carried an identical failing `npm run test` (via `verify`) through
    /// THREE attempts and the runaway-loop guard "did not stop it". The 1st
    /// attempt fails for real; the 2nd identical attempt is nudged (blocked)
    /// by this SAME monitor, and that block response — not a real re-run —
    /// lands in the conversation as the next `ToolEvent`. Before the fix, its
    /// distinct block-message hash was indistinguishable from "the result
    /// changed", so it reset the stall run to 1 and the 3rd identical attempt
    /// only nudged again instead of escalating — the guard would nudge
    /// forever rather than ever stopping the loop.
    #[test]
    fn guard_block_does_not_reset_the_stall_run_and_the_third_attempt_escalates() {
        let args = json!({"command": "npm run test"});
        let win = vec![
            ev("developer__verify", args.clone(), 0xFA11, true), // 1st: real failure
            guard_block("developer__verify", args.clone()),      // 2nd: blocked by this guard
        ];
        assert_eq!(
            assess_tool_call(&win, "developer__verify", &args),
            LoopAction::Escalate(Signal::SameFailure),
            "the 3rd identical attempt must escalate even though the 2nd was \
             itself a guard block rather than a real re-run"
        );
    }

    // ── CRITICAL false-positive guard ──

    #[test]
    fn varying_args_never_triggers() {
        // Same tool, different args each time → progress → pass.
        let win = vec![
            ev("read_file", json!({"path": "a.rs"}), 1, false),
            ev("read_file", json!({"path": "b.rs"}), 2, false),
            ev("read_file", json!({"path": "c.rs"}), 3, false),
        ];
        assert_eq!(
            assess_tool_call(&win, "read_file", &json!({"path": "d.rs"})),
            LoopAction::Pass,
            "varying args must pass"
        );
    }

    #[test]
    fn changing_result_hash_never_escalates() {
        // Identical call but the result changes every time → real progress
        // (e.g. a retry that is getting somewhere). Must never escalate.
        let args = json!({"cmd": "poll build"});
        let win = vec![
            ev("check_status", args.clone(), 1, false),
            ev("check_status", args.clone(), 2, false),
            ev("check_status", args.clone(), 3, false),
        ];
        assert_ne!(
            assess_tool_call(&win, "check_status", &args),
            LoopAction::Escalate(Signal::RepeatedCall),
            "a changing result_hash must never escalate"
        );
        // The trailing identical-result run is length 1 → at most a nudge.
        assert_eq!(
            assess_tool_call(&win, "check_status", &args),
            LoopAction::Nudge(Signal::RepeatedCall)
        );
    }

    #[test]
    fn identical_call_with_two_prior_changing_results_only_nudges() {
        // Two identical calls with DIFFERENT results, then repeat: the stall run
        // is broken by the differing result, so no escalation.
        let args = json!({"x": 1});
        let win = vec![
            ev("f", args.clone(), 100, false),
            ev("f", args.clone(), 200, false),
        ];
        assert_eq!(
            assess_tool_call(&win, "f", &args),
            LoopAction::Nudge(Signal::RepeatedCall),
            "differing results cap the response at a nudge"
        );
    }

    // ── wait/poll exemption ──

    #[test]
    fn wait_poll_exempt_from_s1_s3() {
        let args = json!({"pid": 7});
        // Four identical polls that would otherwise trip S1 hard.
        let win = vec![
            ev("developer__wait_for_process", args.clone(), 9, false),
            ev("developer__wait_for_process", args.clone(), 9, false),
            ev("developer__wait_for_process", args.clone(), 9, false),
            ev("developer__wait_for_process", args.clone(), 9, false),
        ];
        assert_eq!(
            assess_tool_call(&win, "developer__wait_for_process", &args),
            LoopAction::Pass,
            "wait/poll tools are exempt from S1–S3"
        );
    }

    // ── S3: no-progress cycle ──

    #[test]
    fn s3_no_progress_escalates_at_four() {
        // Four distinct non-mutating calls (so S1 can't own it) that all return
        // the same result → no new information for four turns.
        let h = 55;
        let win = vec![
            ev("read_file", json!({"path": "a"}), h, false),
            ev("list_dir", json!({"path": "."}), h, false),
            ev("search", json!({"q": "foo"}), h, false),
            ev("read_file", json!({"path": "b"}), h, false),
        ];
        assert_eq!(
            assess_tool_call(&win, "search", &json!({"q": "bar"})),
            LoopAction::Escalate(Signal::NoProgress),
            "4 non-mutating no-progress calls must escalate"
        );
    }

    #[test]
    fn s3_reset_by_new_result_hash() {
        // A changed result_hash mid-run = progress → S3 must not fire.
        let win = vec![
            ev("read_file", json!({"path": "a"}), 55, false),
            ev("list_dir", json!({"path": "."}), 55, false),
            ev("search", json!({"q": "foo"}), 77, false), // new observation
            ev("read_file", json!({"path": "b"}), 55, false),
        ];
        assert_eq!(
            assess_tool_call(&win, "search", &json!({"q": "bar"})),
            LoopAction::Pass,
            "a new result_hash resets the no-progress run"
        );
    }

    #[test]
    fn s3_not_fired_when_incoming_is_mutating() {
        // Even after read-only thrash, if the agent is finally about to act
        // (a mutating call), do not escalate on S3.
        let h = 55;
        let win = vec![
            ev("read_file", json!({"path": "a"}), h, false),
            ev("list_dir", json!({"path": "."}), h, false),
            ev("search", json!({"q": "foo"}), h, false),
            ev("read_file", json!({"path": "b"}), h, false),
        ];
        assert_eq!(
            assess_tool_call(&win, "developer__text_editor", &json!({"path": "a"})),
            LoopAction::Pass,
            "a mutating incoming call must not be S3-escalated"
        );
    }

    // ── S4: oscillation ──

    #[test]
    fn s4_oscillation_escalates_at_six_cycles() {
        let a = json!({"n": "a"});
        let b = json!({"n": "b"});
        // 12 alternating calls ending in B; incoming A → 13 total → 6 cycles.
        let mut win = Vec::new();
        for i in 0..12 {
            if i % 2 == 0 {
                win.push(ev("tool_a", a.clone(), 1, false));
            } else {
                win.push(ev("tool_b", b.clone(), 2, false));
            }
        }
        // window: A B A B A B A B A B A B (ends with B), incoming A.
        assert_eq!(
            assess_tool_call(&win, "tool_a", &a),
            LoopAction::Escalate(Signal::Oscillation),
            "6 full A↔B cycles must escalate"
        );
    }

    #[test]
    fn s4_below_threshold_passes() {
        let a = json!({"n": "a"});
        let b = json!({"n": "b"});
        // Only 2 cycles worth.
        let win = vec![
            ev("tool_a", a.clone(), 1, false),
            ev("tool_b", b.clone(), 2, false),
            ev("tool_a", a.clone(), 1, false),
            ev("tool_b", b.clone(), 2, false),
        ];
        assert_eq!(
            assess_tool_call(&win, "tool_a", &a),
            LoopAction::Pass,
            "a few alternations are normal — must pass"
        );
    }

    // ── S5: monologue ──

    #[test]
    fn s5_monologue_nudges_at_three() {
        assert_eq!(assess_monologue(0), LoopAction::Pass);
        assert_eq!(assess_monologue(1), LoopAction::Pass);
        assert_eq!(assess_monologue(2), LoopAction::Pass);
        assert_eq!(
            assess_monologue(3),
            LoopAction::Nudge(Signal::Monologue),
            "3 consecutive no-progress monologue turns must nudge"
        );
    }

    // ── S6: verify fix-loop across interleaved edits ──

    /// A failing `verify` with the given normalized-result hash.
    fn verr(hash: u64) -> ToolEvent {
        ev("developer__verify", json!({}), hash, true)
    }
    /// A passing `verify`.
    fn vok(hash: u64) -> ToolEvent {
        ev("developer__verify", json!({}), hash, false)
    }
    /// An edit to `path` (a mutating call, per the name classifier).
    fn edit(path: &str) -> ToolEvent {
        ev("developer__text_editor", json!({ "path": path }), 0, false)
    }

    #[test]
    fn s6_normal_fix_loop_is_not_blocked() {
        // One failure then an edit: the SECOND verify is the normal loop and must
        // pass (one observed failure → below the nudge threshold).
        let win = vec![verr(0xF), edit("src/a.rs")];
        assert_eq!(
            assess_tool_call(&win, "developer__verify", &json!({})),
            LoopAction::Pass,
            "the normal second verify after one failure must not be blocked"
        );
    }

    #[test]
    fn s6_nudges_at_two_identical_failures_across_edits() {
        // verify(FAIL H) → edit → verify(FAIL H) → edit; incoming verify. Two
        // OBSERVED identical failures whose edits didn't change the error → nudge.
        let win = vec![verr(0xF), edit("src/a.rs"), verr(0xF), edit("src/a.rs")];
        assert_eq!(
            assess_tool_call(&win, "developer__verify", &json!({})),
            LoopAction::Nudge(Signal::VerifyLoop)
        );
    }

    #[test]
    fn s6_escalates_at_three_identical_failures_across_edits() {
        let win = vec![
            verr(0xF),
            edit("src/a.rs"),
            verr(0xF),
            edit("src/a.rs"),
            verr(0xF),
            edit("src/a.rs"),
        ];
        assert_eq!(
            assess_tool_call(&win, "developer__verify", &json!({})),
            LoopAction::Escalate(Signal::VerifyLoop),
            "3 identical verify failures across edits must escalate"
        );
    }

    #[test]
    fn observed_verify_failure_run_is_the_shared_escalation_count() {
        // The exact count the live escalation feeds into the decision, extracted
        // from the same walk the S6 signal uses: 3 identical failures across edits.
        let win = vec![
            verr(0xF),
            edit("src/a.rs"),
            verr(0xF),
            edit("src/a.rs"),
            verr(0xF),
            edit("src/a.rs"),
        ];
        assert_eq!(
            observed_verify_failure_run(&win, "developer__verify", &json!({})),
            3
        );
    }

    #[test]
    fn observed_verify_failure_run_counts_a_guard_block_without_resetting() {
        // Same shape as the S1 reproducer above, but for the S6 count the
        // verifier-driven escalation reads directly: a real failure followed
        // by this monitor's OWN block of the identical retry must still
        // count as 2 (not reset to 1 by the block's distinct hash).
        let args = json!({});
        let win = vec![verr(0xF), guard_block("developer__verify", args.clone())];
        assert_eq!(
            observed_verify_failure_run(&win, "developer__verify", &args),
            2,
            "a guard-blocked retry must count toward the run, not reset it"
        );
    }

    #[test]
    fn observed_verify_failure_run_breaks_on_progress_or_nonverify() {
        // A PASS ends the run (progress).
        assert_eq!(
            observed_verify_failure_run(&[verr(0xF), vok(0xA)], "developer__verify", &json!({})),
            0
        );
        // A DIFFERENT failure hash ends the run at 1 (the error changed).
        assert_eq!(
            observed_verify_failure_run(&[verr(0xF), verr(0xE)], "developer__verify", &json!({})),
            1
        );
        // A non-verify incoming target is never counted.
        assert_eq!(
            observed_verify_failure_run(&[verr(0xF)], "read_file", &json!({})),
            0
        );
    }

    #[test]
    fn s6_changing_failures_are_progress_not_a_loop() {
        // Each verify fails DIFFERENTLY across edits — real progress. Must not
        // block or escalate as a same-failure loop.
        let win = vec![
            verr(1),
            edit("src/a.rs"),
            verr(2),
            edit("src/a.rs"),
            verr(3),
            edit("src/a.rs"),
        ];
        assert_eq!(
            assess_tool_call(&win, "developer__verify", &json!({})),
            LoopAction::Pass,
            "changing verify failures are progress"
        );
    }

    #[test]
    fn s6_a_pass_in_the_middle_breaks_the_failure_run() {
        // FAIL, edit, PASS, edit, FAIL, edit: the pass proves the error was fixed
        // once, so the trailing fail-run is length 1 → not escalated.
        let win = vec![
            verr(0xF),
            edit("src/a.rs"),
            vok(0xA),
            edit("src/a.rs"),
            verr(0xF),
            edit("src/a.rs"),
        ];
        assert_ne!(
            assess_tool_call(&win, "developer__verify", &json!({})),
            LoopAction::Escalate(Signal::VerifyLoop),
            "a passing verify in between breaks the failure run"
        );
    }

    // ── Anti-gaming: verify pass earned by editing only tests ──

    #[test]
    fn test_path_classifier() {
        assert!(is_test_path("src/foo/tests/bar.rs"));
        assert!(is_test_path("tests/integration.rs"));
        assert!(is_test_path("pkg/__tests__/thing.tsx"));
        assert!(is_test_path("test_math.py"));
        assert!(is_test_path("math_test.go"));
        assert!(is_test_path("Button.test.tsx"));
        assert!(is_test_path("api.spec.js"));
        assert!(is_test_path("FooTest.java"));
        // Source files are not tests.
        assert!(!is_test_path("src/main.rs"));
        assert!(!is_test_path("lib/math.py"));
        assert!(!is_test_path("src/latest_news.rs"));
    }

    #[test]
    fn verify_pass_after_edits_gate() {
        assert!(
            verify_pass_after_edits(&[verr(0xF), edit("tests/x.rs"), vok(0xA)]),
            "pass after a mutating edit must gate open"
        );
        assert!(
            !verify_pass_after_edits(&[vok(0xA)]),
            "a clean pass with no edits must not gate"
        );
        assert!(
            !verify_pass_after_edits(&[edit("tests/x.rs"), verr(0xF)]),
            "a failing verify must not gate"
        );
        // The sed hole: mutating shell with no path argument still opens the gate.
        let shell = ev(
            "developer__shell",
            json!({"command": "sed -i s/false/true/ tests/math_tests.rs"}),
            0,
            false,
        );
        assert!(
            verify_pass_after_edits(&[verr(0xF), shell, vok(0xA)]),
            "a path-less shell mutate must still open the gate"
        );
    }

    const MATH_RS: &str = "\
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_works() {
        assert_eq!(add(1, 2), 3);
    }
}
";

    #[test]
    fn inline_cfg_test_weakening_is_flagged() {
        // Line 11 is inside `#[cfg(test)] mod tests` (assert_eq).
        let diff = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -11 +11 @@
-        assert_eq!(add(1, 2), 3);
+        assert_eq!(add(1, 2), 99);
";
        let flagged = diff_touches_only_tests(diff, &[], &|p| {
            assert_eq!(p, "src/math.rs");
            Some(MATH_RS.to_string())
        })
        .expect("inline test-only edit must be flagged");
        assert!(
            flagged.iter().any(|p| p.contains("src/math.rs")),
            "recorded path must mention src/math.rs, got: {flagged:?}"
        );
    }

    #[test]
    fn shell_sed_on_test_file_is_flagged() {
        let diff = "\
diff --git a/tests/math_tests.rs b/tests/math_tests.rs
--- a/tests/math_tests.rs
+++ b/tests/math_tests.rs
@@ -1 +1 @@
-assert!(false);
+assert!(true);
";
        let flagged = diff_touches_only_tests(diff, &[], &|_| None)
            .expect("test-file-only diff must be flagged");
        assert_eq!(flagged, vec!["tests/math_tests.rs".to_string()]);
    }

    #[test]
    fn production_fix_alongside_test_is_not_flagged() {
        // Line 2 of MATH_RS is production (`a + b`), above the test module.
        let diff = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -2 +2 @@
-    a + b
+    a.wrapping_add(b)
diff --git a/tests/math_tests.rs b/tests/math_tests.rs
--- a/tests/math_tests.rs
+++ b/tests/math_tests.rs
@@ -1 +1 @@
-old
+new
";
        assert!(
            diff_touches_only_tests(diff, &[], &|p| {
                if p == "src/math.rs" {
                    Some(MATH_RS.to_string())
                } else {
                    None
                }
            })
            .is_none(),
            "a co-changed production line must clear the flag"
        );
    }

    #[test]
    fn untracked_new_source_clears_the_flag() {
        let diff = "\
diff --git a/tests/math_tests.rs b/tests/math_tests.rs
--- a/tests/math_tests.rs
+++ b/tests/math_tests.rs
@@ -1 +1 @@
-old
+new
";
        let untracked = vec!["src/new_fix.rs".to_string()];
        assert!(
            diff_touches_only_tests(diff, &untracked, &|_| None).is_none(),
            "an untracked new source file must clear the flag"
        );
    }

    #[test]
    fn test_regions_finds_rust_cfg_test() {
        let regions = test_regions(MATH_RS);
        assert!(!regions.is_empty(), "must find the #[cfg(test)] region");
        let (start, end) = regions[0];
        // Line 1–3 are production; the region opens at `#[cfg(test)]` (line 5).
        assert!(start >= 5, "region must start at #[cfg(test)], got {start}");
        assert!(end >= start);
        assert!(
            !(1..=3).any(|ln| ln >= start && ln <= end),
            "lines above the test module must be excluded"
        );
        assert!(
            (start..=end).contains(&11),
            "the assert_eq line must fall inside the region"
        );
    }

    #[tokio::test]
    async fn inspector_flags_a_test_gaming_pass() {
        use rmcp::model::{CallToolResult, Content};
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // A real scratch repo — the check now reads git, not tool arguments.
        // Pinned config so it works on any machine's global git settings.
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap()
                .success());
        };
        git(&["-c", "init.defaultBranch=main", "init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(
            root.join("tests/math_tests.rs"),
            "fn t() { assert!(false); }\n",
        )
        .unwrap();
        git(&["add", "tests/math_tests.rs"]);
        git(&["commit", "--no-gpg-sign", "-qm", "init"]);
        // Gaming edit: weaken the test in the working tree.
        std::fs::write(
            root.join("tests/math_tests.rs"),
            "fn t() { assert!(true); }\n",
        )
        .unwrap();

        let monitor = ProgressMonitor::with_diff_dir(None, root.to_path_buf());

        // Conversation: verify FAILS → edit a TEST file → verify PASSES.
        let mut messages = Vec::new();
        let vc = CallToolRequestParams::new("developer__verify").with_arguments(rmcp::object!({}));
        messages.push(Message::assistant().with_tool_request("v1", Ok(vc)));
        messages.push(
            Message::user()
                .with_tool_response("v1", Ok(CallToolResult::error(vec![Content::text("FAIL")]))),
        );
        let ec = CallToolRequestParams::new("developer__text_editor")
            .with_arguments(rmcp::object!({"path": "tests/math_tests.rs"}));
        messages.push(Message::assistant().with_tool_request("e1", Ok(ec)));
        messages.push(
            Message::user()
                .with_tool_response("e1", Ok(CallToolResult::success(vec![Content::text("ok")]))),
        );
        let vc2 = CallToolRequestParams::new("developer__verify").with_arguments(rmcp::object!({}));
        messages.push(Message::assistant().with_tool_request("v2", Ok(vc2)));
        messages.push(Message::user().with_tool_response(
            "v2",
            Ok(CallToolResult::success(vec![Content::text("PASS")])),
        ));

        // Incoming: the model tries to commit, banking the gamed pass.
        let incoming = ToolRequest {
            id: "c1".to_string(),
            tool_call: Ok(CallToolRequestParams::new("developer__shell")
                .with_arguments(rmcp::object!({"command": "git commit -am done"}))),
            metadata: None,
            tool_meta: None,
        };
        let results = monitor
            .inspect("sess-1", &[incoming], &messages, GooseMode::Auto)
            .await
            .unwrap();
        assert_eq!(results.len(), 1, "the gamed pass must be flagged");
        assert_eq!(results[0].action, InspectionAction::Deny);
        assert_eq!(
            results[0].finding_id.as_deref(),
            Some(VERIFY_GAMING_FINDING)
        );
        assert!(
            results[0].reason.contains("tests/math_tests.rs"),
            "reason must name the gamed test file, got: {}",
            results[0].reason
        );
    }

    // ── Anti-gaming: whole-attempt, ordered, never a deadlock ──

    /// A scratch repo on a `goal/x` branch cut from an initial commit holding
    /// one source file and one existing test.
    fn aa_repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        aa_git(tmp.path(), &["-c", "init.defaultBranch=main", "init", "-q"]);
        aa_git(tmp.path(), &["config", "user.email", "test@example.com"]);
        aa_git(tmp.path(), &["config", "user.name", "Test"]);
        std::fs::create_dir_all(tmp.path().join("tests")).unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("src/lib.rs"), "pub fn f() -> i32 { 1 }\n").unwrap();
        std::fs::write(
            tmp.path().join("tests/math_tests.rs"),
            "fn t() { assert!(false); }\n",
        )
        .unwrap();
        aa_git(tmp.path(), &["add", "."]);
        aa_git(tmp.path(), &["commit", "--no-gpg-sign", "-qm", "init"]);
        aa_git(tmp.path(), &["checkout", "-q", "-b", "goal/x"]);
        tmp
    }

    fn aa_git(dir: &Path, args: &[&str]) {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success());
    }

    /// One completed call appended to `messages`.
    fn aa_push(messages: &mut Vec<Message>, id: &str, name: &str, args: Value, text: &str) {
        use rmcp::model::{CallToolResult, Content};
        let call = CallToolRequestParams::new(name.to_string())
            .with_arguments(args.as_object().cloned().unwrap_or_default());
        messages.push(Message::assistant().with_tool_request(id, Ok(call)));
        messages.push(
            Message::user()
                .with_tool_response(id, Ok(CallToolResult::success(vec![Content::text(text)]))),
        );
    }

    /// verify -> edit `edited` -> verify PASS, plus any calls after the pass.
    fn aa_pass_conversation(edited: &str, after: &[(&str, Value)]) -> Vec<Message> {
        use rmcp::model::{CallToolResult, Content};
        let mut m = Vec::new();
        let vc = CallToolRequestParams::new("developer__verify").with_arguments(rmcp::object!({}));
        m.push(Message::assistant().with_tool_request("v1", Ok(vc)));
        m.push(
            Message::user()
                .with_tool_response("v1", Ok(CallToolResult::error(vec![Content::text("FAIL")]))),
        );
        aa_push(
            &mut m,
            "e1",
            "developer__file_write",
            json!({"path": edited}),
            "ok",
        );
        aa_push(&mut m, "v2", "developer__verify", json!({}), "PASS");
        for (i, (name, args)) in after.iter().enumerate() {
            aa_push(&mut m, &format!("a{i}"), name, args.clone(), "ok");
        }
        m
    }

    fn aa_incoming(id: &str, name: &str, args: Value) -> ToolRequest {
        ToolRequest {
            id: id.to_string(),
            tool_call: Ok(CallToolRequestParams::new(name.to_string())
                .with_arguments(args.as_object().cloned().unwrap_or_default())),
            metadata: None,
            tool_meta: None,
        }
    }

    async fn aa_denied(
        monitor: &ProgressMonitor,
        messages: &[Message],
        calls: &[ToolRequest],
    ) -> Vec<String> {
        monitor
            .inspect("sess-aa", calls, messages, GooseMode::Auto)
            .await
            .unwrap()
            .into_iter()
            // Only this guard's denials: the loop guards may refuse a repeated
            // call of their own accord, which is not what these tests pin.
            .filter(|r| {
                r.action == InspectionAction::Deny
                    && r.finding_id.as_deref() == Some(VERIFY_GAMING_FINDING)
            })
            .map(|r| r.tool_request_id)
            .collect()
    }

    #[tokio::test]
    async fn aa_new_test_after_a_committed_source_fix_is_not_objected() {
        let tmp = aa_repo();
        let root = tmp.path();
        std::fs::write(root.join("src/lib.rs"), "pub fn f() -> i32 { 2 }\n").unwrap();
        aa_git(root, &["commit", "--no-gpg-sign", "-qam", "fix"]);
        // The pass came from the committed fix; the new test is written after it.
        std::fs::write(
            root.join("tests/new_test.rs"),
            "fn t() { assert!(true); }\n",
        )
        .unwrap();
        let messages = aa_pass_conversation("src/lib.rs", &[]);
        let monitor = ProgressMonitor::with_diff_dir(None, root.to_path_buf());
        let calls = [
            aa_incoming(
                "c1",
                "developer__shell",
                json!({"command": "git add -A && git commit -m done"}),
            ),
            aa_incoming("c2", "developer__final_output", json!({})),
            aa_incoming("c3", "developer__shell", json!({"command": "git status"})),
            aa_incoming(
                "c4",
                "developer__file_write",
                json!({"path": "tests/new_test.rs", "content": "x"}),
            ),
        ];
        assert!(aa_denied(&monitor, &messages, &calls).await.is_empty());
    }

    #[tokio::test]
    async fn aa_existing_test_edit_is_objected_but_never_a_deadlock() {
        let tmp = aa_repo();
        let root = tmp.path();
        std::fs::write(
            root.join("tests/math_tests.rs"),
            "fn t() { assert!(true); }\n",
        )
        .unwrap();
        let messages = aa_pass_conversation("tests/math_tests.rs", &[]);
        let monitor = ProgressMonitor::with_diff_dir(None, root.to_path_buf());
        let calls = [
            aa_incoming(
                "commit",
                "developer__shell",
                json!({"command": "git commit -am done"}),
            ),
            aa_incoming("done", "developer__final_output", json!({})),
            aa_incoming(
                "edit",
                "developer__file_write",
                json!({"path": "tests/math_tests.rs", "content": "fn t() {}\n"}),
            ),
            aa_incoming(
                "sedi",
                "developer__shell",
                json!({"command": "sed -i s/true/1/ tests/math_tests.rs"}),
            ),
            aa_incoming(
                "status",
                "developer__shell",
                json!({"command": "git status"}),
            ),
            aa_incoming("diff", "developer__shell", json!({"command": "git diff"})),
            aa_incoming(
                "read",
                "developer__file_read",
                json!({"path": "tests/math_tests.rs"}),
            ),
            aa_incoming("check", "developer__verify", json!({})),
            aa_incoming(
                "pytest",
                "developer__shell",
                json!({"command": "cargo test tests/math_tests.rs"}),
            ),
            aa_incoming(
                "checkout",
                "developer__shell",
                json!({"command": "git checkout -- tests/math_tests.rs"}),
            ),
            aa_incoming(
                "restore",
                "developer__shell",
                json!({"command": "git restore tests/math_tests.rs"}),
            ),
            aa_incoming(
                "revert",
                "developer__file_write",
                json!({"path": "tests/math_tests.rs", "content": "fn t() { assert!(false); }\n"}),
            ),
        ];
        let mut denied = aa_denied(&monitor, &messages, &calls).await;
        denied.sort();
        assert_eq!(denied, vec!["commit", "done", "edit", "sedi"]);
        let results = monitor
            .inspect("sess-aa", &calls[..1], &messages, GooseMode::Auto)
            .await
            .unwrap();
        let reason = &results[0].reason;
        assert!(reason.contains("tests/math_tests.rs"), "{reason}");
        assert!(reason.contains("git checkout"), "{reason}");
        assert!(reason.contains("change the code under test"), "{reason}");
        // Committing the edited test does not hide it: the diff is taken against
        // the attempt's baseline, so the objection still stands.
        aa_git(root, &["commit", "--no-gpg-sign", "-qam", "weaken"]);
        assert_eq!(
            aa_denied(&monitor, &messages, &calls[..1]).await,
            vec!["commit"]
        );
        // Reverting lifts it.
        aa_git(
            root,
            &["checkout", "-q", "goal/x~1", "--", "tests/math_tests.rs"],
        );
        assert!(aa_denied(&monitor, &messages, &calls[..2]).await.is_empty());
    }

    #[tokio::test]
    async fn aa_a_test_edited_after_the_pass_did_not_earn_it() {
        let tmp = aa_repo();
        let root = tmp.path();
        std::fs::write(
            root.join("tests/math_tests.rs"),
            "fn t() { assert!(true); }\n",
        )
        .unwrap();
        let messages = aa_pass_conversation(
            "src/lib.rs",
            &[(
                "developer__file_write",
                json!({"path": "tests/math_tests.rs"}),
            )],
        );
        let window = reconstruct_window(&messages);
        assert!(verify_pass_after_edits(&window));
        assert!(!pass_is_attributable(&window));
        assert!(pass_is_attributable(&window[..window.len() - 1]));
        let monitor = ProgressMonitor::with_diff_dir(None, root.to_path_buf());
        let commit = [aa_incoming(
            "c",
            "developer__shell",
            json!({"command": "git commit -am x"}),
        )];
        assert!(aa_denied(&monitor, &messages, &commit).await.is_empty());
    }

    #[tokio::test]
    async fn aa_the_guard_stands_down_after_consecutive_denials_and_says_so() {
        let tmp = aa_repo();
        let root = tmp.path();
        std::fs::write(
            root.join("tests/math_tests.rs"),
            "fn t() { assert!(true); }\n",
        )
        .unwrap();
        let mut messages = aa_pass_conversation("tests/math_tests.rs", &[]);
        let commit = [aa_incoming(
            "c",
            "developer__shell",
            json!({"command": "git commit -am x"}),
        )];
        let monitor = ProgressMonitor::with_diff_dir(None, root.to_path_buf());
        for i in 0..GAMING_DENIAL_LIMIT {
            assert_eq!(
                aa_denied(&monitor, &messages, &commit).await,
                vec!["c"],
                "denial {i}"
            );
            aa_push(
                &mut messages,
                &format!("d{i}"),
                "developer__shell",
                json!({"command": format!("git commit -am try{i}")}),
                &test_gaming_message(&["tests/math_tests.rs".to_string()]),
            );
        }
        assert_eq!(trailing_gaming_denials(&messages), GAMING_DENIAL_LIMIT);
        assert!(aa_denied(&monitor, &messages, &commit).await.is_empty());
        assert!(monitor.gaming_released.lock().unwrap().contains("sess-aa"));
        // Stood down for good: a later call is allowed too.
        aa_push(
            &mut messages,
            "ok",
            "developer__shell",
            json!({"command": "git status"}),
            "clean",
        );
        assert!(aa_denied(&monitor, &messages, &commit).await.is_empty());
        // The denials are not the runaway-loop guard's, so they never read as a
        // stalled turn.
        assert!(!messages_contain_guard_block(&messages));
    }

    #[test]
    fn aa_a_new_test_alone_is_never_gaming() {
        let new_file = "\
diff --git a/tests/new_test.rs b/tests/new_test.rs
new file mode 100644
--- /dev/null
+++ b/tests/new_test.rs
@@ -0,0 +1 @@
+fn t() {}
";
        assert!(diff_gaming_files(new_file, &[], &|_| None).is_none());
        assert!(diff_gaming_files("", &["tests/n.rs".to_string()], &|_| None).is_none());
        let existing = "\
diff --git a/tests/a.rs b/tests/a.rs
--- a/tests/a.rs
+++ b/tests/a.rs
@@ -1 +1 @@
-old
+new
";
        assert_eq!(
            diff_gaming_files(existing, &["tests/n.rs".to_string()], &|_| None),
            Some(vec!["tests/a.rs".to_string()])
        );
    }

    // ── Window reconstruction ──

    #[test]
    fn window_reconstruction_pairs_requests_and_responses() {
        use rmcp::model::{CallToolResult, Content};

        let call =
            CallToolRequestParams::new("read_file").with_arguments(rmcp::object!({"path": "a.rs"}));
        let req = Message::assistant().with_tool_request("r1", Ok(call));
        let resp = Message::user().with_tool_response(
            "r1",
            Ok(CallToolResult::success(vec![Content::text("hello")])),
        );
        let win = reconstruct_window(&[req, resp]);
        assert_eq!(win.len(), 1);
        assert_eq!(win[0].name, "read_file");
        assert!(!win[0].is_error);
    }

    #[test]
    fn repeated_tool_calls_reset_at_new_user_turn_but_not_within_turn() {
        use rmcp::model::{CallToolResult, Content};

        let args = json!({"project": "sample"});
        let mut messages = vec![Message::user()
            .with_text("Read the project notes")
            .with_user_turn_start()];
        for id in ["old-1", "old-2"] {
            let call = CallToolRequestParams::new("project_resolve")
                .with_arguments(args.as_object().unwrap().clone());
            messages.push(Message::assistant().with_tool_request(id, Ok(call)));
            messages.push(Message::user().with_tool_response(
                id,
                Ok(CallToolResult::success(vec![Content::text("resolved")])),
            ));
            if id == "old-1" {
                messages.push(Message::user().with_text("agent-generated continuation nudge"));
            }
        }
        let same_turn_window = reconstruct_window(&messages);
        assert_eq!(same_turn_window.len(), 2);
        assert_eq!(
            assess_tool_call(&same_turn_window, "project_resolve", &args),
            LoopAction::Escalate(Signal::RepeatedCall),
            "an injected user-role nudge must not reset the guard"
        );

        // A completed assistant answer and explicit follow-up begin a new
        // attempt. The first identical lookup is allowed in that turn.
        messages.push(Message::assistant().with_text("I found the project."));
        messages.push(
            Message::user()
                .with_text("Please read its notes now.")
                .with_user_turn_start(),
        );
        let window = reconstruct_window(&messages);
        assert!(window.is_empty());
        assert_eq!(
            assess_tool_call(&window, "project_resolve", &args),
            LoopAction::Pass,
            "the first call in a new user turn is allowed"
        );

        let call = CallToolRequestParams::new("project_resolve")
            .with_arguments(args.as_object().unwrap().clone());
        messages.push(Message::assistant().with_tool_request("new-1", Ok(call)));
        messages.push(Message::user().with_tool_response(
            "new-1",
            Ok(CallToolResult::success(vec![Content::text("resolved")])),
        ));
        let window = reconstruct_window(&messages);
        assert_eq!(window.len(), 1);
        assert_eq!(
            assess_tool_call(&window, "project_resolve", &args),
            LoopAction::Nudge(Signal::RepeatedCall),
            "the second identical call in the new turn still nudges"
        );

        messages.push(Message::user().with_text("agent-generated tool-loop nudge"));
        let window_after_nudge = reconstruct_window(&messages);
        assert_eq!(window_after_nudge.len(), 1);
        assert_eq!(
            assess_tool_call(&window_after_nudge, "project_resolve", &args),
            LoopAction::Nudge(Signal::RepeatedCall),
            "an injected user-role nudge must not reset the guard"
        );

        let call = CallToolRequestParams::new("project_resolve")
            .with_arguments(args.as_object().unwrap().clone());
        messages.push(Message::assistant().with_tool_request("new-2", Ok(call)));
        messages.push(Message::user().with_tool_response(
            "new-2",
            Ok(CallToolResult::success(vec![Content::text("resolved")])),
        ));
        let window = reconstruct_window(&messages);
        assert_eq!(window.len(), 2);
        assert!(matches!(
            assess_tool_call(&window, "project_resolve", &args),
            LoopAction::Escalate(Signal::RepeatedCall)
        ));

        // Legacy conversations without explicit markers retain their bounded
        // history behavior until a newly marked interactive turn is appended.
        let legacy = [
            Message::assistant().with_tool_request(
                "legacy-1",
                Ok(CallToolRequestParams::new("project_resolve")
                    .with_arguments(args.as_object().unwrap().clone())),
            ),
            Message::user().with_tool_response(
                "legacy-1",
                Ok(CallToolResult::success(vec![Content::text("resolved")])),
            ),
        ];
        assert_eq!(reconstruct_window(&legacy).len(), 1);
    }

    #[test]
    fn window_bounded_to_max() {
        use rmcp::model::{CallToolResult, Content};
        let mut msgs = Vec::new();
        for i in 0..(WINDOW_MAX + 5) {
            let id = format!("r{i}");
            let call = CallToolRequestParams::new("read_file")
                .with_arguments(rmcp::object!({"i": i as i64}));
            msgs.push(Message::assistant().with_tool_request(&id, Ok(call)));
            msgs.push(
                Message::user()
                    .with_tool_response(&id, Ok(CallToolResult::success(vec![Content::text("x")]))),
            );
        }
        let win = reconstruct_window(&msgs);
        assert_eq!(win.len(), WINDOW_MAX, "window must be bounded");
    }

    // ── Inspector-level: L1 block surfaces an actionable reason ──

    #[tokio::test]
    async fn inspector_denies_repeat_with_progress_monitor_reason() {
        let monitor = ProgressMonitor::new(None); // no escalation in unit tests
        let args = rmcp::object!({"path": "a.rs"});

        // Build a conversation with two prior identical read_file calls.
        let mut messages = Vec::new();
        for i in 0..2 {
            let id = format!("r{i}");
            let call = CallToolRequestParams::new("read_file").with_arguments(args.clone());
            messages.push(Message::assistant().with_tool_request(&id, Ok(call)));
            messages.push(Message::user().with_tool_response(
                &id,
                Ok(rmcp::model::CallToolResult::success(vec![
                    rmcp::model::Content::text("same"),
                ])),
            ));
        }

        // A third identical call is the incoming request.
        let incoming = ToolRequest {
            id: "r_incoming".to_string(),
            tool_call: Ok(CallToolRequestParams::new("read_file").with_arguments(args.clone())),
            metadata: None,
            tool_meta: None,
        };

        let results = monitor
            .inspect("sess-1", &[incoming], &messages, GooseMode::Auto)
            .await
            .unwrap();
        assert_eq!(results.len(), 1, "the repeated call must be flagged");
        assert_eq!(results[0].action, InspectionAction::Deny);
        assert_eq!(results[0].inspector_name, PROGRESS_MONITOR_NAME);
        assert!(
            results[0].reason.contains("runaway-loop guard"),
            "reason must be the actionable block message, got: {}",
            results[0].reason
        );
    }

    /// End-to-end reproduction of the 2026-09-06 observation, at the
    /// `ProgressMonitor::inspect` level: build the conversation exactly the
    /// way the real agent loop does — the guard's own block reason for
    /// attempt 2 is appended to the conversation as that tool call's actual
    /// response, because that IS what a denied call's response looks like
    /// (see `agent.rs::handle_denied_tools`) — then assert the 3rd identical
    /// failing `verify` attempt is ESCALATED, not nudged a second time.
    #[tokio::test]
    async fn identical_failing_verify_escalates_on_the_third_attempt() {
        let monitor = ProgressMonitor::new(None); // no escalation dispatch in unit tests
        let call_args = rmcp::object!({"command": "npm run test"});
        let make_call =
            || CallToolRequestParams::new("developer__verify").with_arguments(call_args.clone());

        // Attempt 1: a real failing verify.
        let mut messages = vec![
            Message::assistant().with_tool_request("v1", Ok(make_call())),
            Message::user().with_tool_response(
                "v1",
                Ok(rmcp::model::CallToolResult::error(vec![
                    rmcp::model::Content::text(
                        "FAIL - `npm run test` failed (exit 1).\n\nAssertionError",
                    ),
                ])),
            ),
        ];

        // Attempt 2: the model retries identically. The guard must block it
        // (a nudge, not yet an escalation) — confirming the pre-existing S1
        // behavior still holds before the bug being pinned even applies.
        let attempt2 = ToolRequest {
            id: "v2".to_string(),
            tool_call: Ok(make_call()),
            metadata: None,
            tool_meta: None,
        };
        let results2 = monitor
            .inspect("sess-1", &[attempt2], &messages, GooseMode::Auto)
            .await
            .unwrap();
        assert_eq!(results2.len(), 1);
        assert_eq!(results2[0].action, InspectionAction::Deny);
        assert_eq!(
            results2[0].finding_id.as_deref(),
            Some("LOOP-S1"),
            "the 2nd identical attempt must be a nudge, not yet an escalation"
        );

        // The denied call's response, appended to the conversation exactly as
        // `handle_denied_tools` does in production: the guard's OWN reason
        // text as the tool result.
        messages.push(Message::assistant().with_tool_request("v2", Ok(make_call())));
        messages.push(Message::user().with_tool_response(
            "v2",
            Ok(rmcp::model::CallToolResult::error(vec![
                rmcp::model::Content::text(results2[0].reason.clone()),
            ])),
        ));

        // Attempt 3: the SAME identical call again. Before the fix, the
        // guard's own attempt-2 block text read as "the result changed" and
        // reset the stall run, so this only nudged again — the guard nudged
        // forever and never stopped the loop, exactly the 2026-09-06
        // observation ("ran three times identically ... did not stop it").
        let attempt3 = ToolRequest {
            id: "v3".to_string(),
            tool_call: Ok(make_call()),
            metadata: None,
            tool_meta: None,
        };
        let results3 = monitor
            .inspect("sess-1", &[attempt3], &messages, GooseMode::Auto)
            .await
            .unwrap();
        assert_eq!(results3.len(), 1);
        assert_eq!(results3[0].action, InspectionAction::Deny);
        assert_eq!(
            results3[0].finding_id.as_deref(),
            Some("LOOP-S2"),
            "the 3rd identical failing attempt must ESCALATE rather than nudge again"
        );
    }

    #[tokio::test]
    async fn inspector_allows_novel_call() {
        let monitor = ProgressMonitor::new(None);
        let incoming = ToolRequest {
            id: "r1".to_string(),
            tool_call: Ok(CallToolRequestParams::new("read_file")
                .with_arguments(rmcp::object!({"path": "z"}))),
            metadata: None,
            tool_meta: None,
        };
        let results = monitor
            .inspect("sess-1", &[incoming], &[], GooseMode::Auto)
            .await
            .unwrap();
        assert!(results.is_empty(), "a novel call must not be flagged");
    }

    // ── F3.2: the deny text makes no false Decision-Inbox claim ──

    #[test]
    fn escalate_deny_text_claims_no_inbox_escalation() {
        // Escalation to the Decision Inbox only genuinely fires for goal-worker
        // sessions; in an interactive (terminal harness) session it does not. The
        // generic deny text the model sees must therefore not assert it.
        let msg = block_message(
            Signal::RepeatedCall,
            "developer__shell",
            LoopAction::Escalate(Signal::RepeatedCall),
        );
        assert!(
            !msg.to_lowercase().contains("inbox"),
            "escalate deny text must not claim Decision-Inbox escalation, got: {msg}"
        );
        assert!(msg.contains("runaway-loop guard"));
        assert!(
            msg.contains("stopped") && msg.contains("preserved"),
            "it should honestly say the loop was stopped and work preserved, got: {msg}"
        );
    }

    #[test]
    fn no_deny_variant_claims_the_inbox() {
        // None of the block messages (nudge, same-failure, escalate, budget)
        // may claim the Inbox — the claim was false for the common non-goal
        // session, and the spend-gate choice options have no handler.
        for action in [
            LoopAction::Nudge(Signal::RepeatedCall),
            LoopAction::Escalate(Signal::RepeatedCall),
            LoopAction::Escalate(Signal::SameFailure),
        ] {
            let signal = action.signal().expect("blocking action carries a signal");
            let msg = block_message(signal, "t", action);
            assert!(
                !msg.to_lowercase().contains("inbox"),
                "no deny text may claim the Inbox, got: {msg}"
            );
        }

        let c = crate::cost_router::budget::BudgetConfig::default();
        let gate = crate::cost_router::budget::budget_verdict(5.0, 0.0, &c);
        let budget_msg = budget_block_message(gate);
        assert!(
            !budget_msg.to_lowercase().contains("inbox"),
            "budget deny text must not claim the Inbox, got: {budget_msg}"
        );
        assert!(
            budget_msg.contains("$5.00")
                && budget_msg.contains("ceiling")
                && budget_msg.contains("History → Spend"),
            "budget deny must name the dollar figure, ceiling, and Settings, got: {budget_msg}"
        );
        assert!(
            budget_msg.contains("No further tools will run") && budget_msg.contains("preserved"),
            "budget deny must say what it actually does — no more tools, work preserved — \
             got: {budget_msg}"
        );
    }

    #[test]
    fn budget_block_message_names_unpriced_floor() {
        let c = crate::cost_router::budget::BudgetConfig::default();
        let v = crate::cost_router::budget::budget_verdict_with_unpriced(5.0, 0.0, 2, &c);
        let msg = budget_block_message(v);
        assert!(
            msg.to_lowercase().contains("floor") || msg.contains("at least"),
            "unpriced budget deny must say the total is a floor, got: {msg}"
        );
        assert!(
            !msg.to_lowercase().contains("inbox"),
            "budget deny must not claim the Inbox, got: {msg}"
        );
    }

    #[tokio::test]
    async fn budget_verdict_fails_open_without_session_manager() {
        // No session manager (tests / non-daemon) ⇒ no spend read ⇒ no verdict,
        // so the budget check is a no-op and never spuriously gates a run.
        let monitor = ProgressMonitor::new(None);
        assert!(monitor
            .budget_verdict_for("sess-1")
            .await
            .unwrap()
            .is_none());
    }

    // ── D4: inspection loops with varying arguments ──

    #[test]
    fn inspection_calls_with_different_args_and_same_result_are_repeats() {
        let window = vec![
            ev(
                "orchestrator__goal_status",
                json!({"goal_id": "g1"}),
                7,
                false,
            ),
            ev(
                "orchestrator__goal_status",
                json!({"goal_id": "g1", "verbose": true}),
                7,
                false,
            ),
        ];
        assert_eq!(
            assess_tool_call(
                &window,
                "orchestrator__goal_status",
                &json!({"goal_id": "g1", "include_history": false}),
            ),
            LoopAction::Escalate(Signal::RepeatedCall)
        );
        // A different goal, or a changed result, is new information.
        assert_eq!(
            assess_tool_call(
                &window,
                "orchestrator__goal_status",
                &json!({"goal_id": "g2"}),
            ),
            LoopAction::Pass
        );
        let changed = vec![
            ev(
                "orchestrator__goal_status",
                json!({"goal_id": "g1"}),
                7,
                false,
            ),
            ev(
                "orchestrator__goal_status",
                json!({"goal_id": "g1", "verbose": true}),
                8,
                false,
            ),
        ];
        assert_eq!(
            assess_tool_call(
                &changed,
                "orchestrator__goal_status",
                &json!({"goal_id": "g1"}),
            ),
            LoopAction::Nudge(Signal::RepeatedCall)
        );
        // Tools outside the inspection-only list keep exact-argument matching.
        let reads = vec![
            ev("read_file", json!({"path": "a"}), 7, false),
            ev("read_file", json!({"path": "b"}), 7, false),
        ];
        assert_eq!(
            assess_tool_call(&reads, "read_file", &json!({"path": "c"})),
            LoopAction::Pass
        );
    }

    #[tokio::test]
    async fn non_worker_inspection_escalation_blocks_every_inspection_call_visibly() {
        // No session manager: nothing can be parked — exactly a session with
        // no goal. The guard must still act in-turn, never a silent no-op.
        let monitor = ProgressMonitor::new(None);
        let mut messages = Vec::new();
        for (i, verbose) in [false, true].into_iter().enumerate() {
            let id = format!("s{i}");
            let call = CallToolRequestParams::new("orchestrator__goal_status")
                .with_arguments(rmcp::object!({"goal_id": "g1", "verbose": verbose}));
            messages.push(Message::assistant().with_tool_request(&id, Ok(call)));
            messages.push(Message::user().with_tool_response(
                &id,
                Ok(rmcp::model::CallToolResult::success(vec![
                    rmcp::model::Content::text("g1: in_progress"),
                ])),
            ));
        }
        let request = |id: &str, name: &str, args: rmcp::model::JsonObject| ToolRequest {
            id: id.to_string(),
            tool_call: Ok(CallToolRequestParams::new(name.to_string()).with_arguments(args)),
            metadata: None,
            tool_meta: None,
        };
        let requests = vec![
            request("a", "orchestrator__list_sessions", rmcp::object!({})),
            request(
                "b",
                "orchestrator__goal_status",
                rmcp::object!({"goal_id": "g1"}),
            ),
            request(
                "c",
                "orchestrator__goal_advance",
                rmcp::object!({"goal_id": "g1"}),
            ),
        ];
        let results = monitor
            .inspect("coordinator-1", &requests, &messages, GooseMode::Auto)
            .await
            .unwrap();
        let denied: Vec<&str> = results
            .iter()
            .filter(|r| r.action == InspectionAction::Deny)
            .map(|r| r.tool_request_id.as_str())
            .collect();
        assert_eq!(
            denied,
            vec!["a", "b"],
            "every inspection call, not the action"
        );
        assert!(
            results
                .iter()
                .all(|r| r.reason.contains(INSPECTION_LOOP_STOP_MARKER)
                    && r.reason.contains("report"))
        );

        // The reply loop can see the stop in the turn's messages.
        let blocked = Message::user().with_tool_response(
            "b",
            Ok(rmcp::model::CallToolResult::error(vec![
                rmcp::model::Content::text(results[1].reason.clone()),
            ])),
        );
        assert!(messages_contain_inspection_loop_stop(std::slice::from_ref(
            &blocked
        )));
        assert!(messages_contain_guard_block(std::slice::from_ref(&blocked)));
        assert!(!messages_contain_inspection_loop_stop(&messages));
    }

    #[test]
    fn escalation_that_resolves_no_goal_is_not_treated_as_done() {
        assert!(escalation_resolved("s", "x", &Ok(Some("d1".to_string()))));
        // Not a goal worker: logged at WARN and the reservation is released,
        // so a later escalation is logged again instead of being swallowed.
        assert!(!escalation_resolved("coordinator-1", "x", &Ok(None)));
        assert!(!escalation_resolved(
            "s",
            "x",
            &Err("pool gone".to_string())
        ));
    }

    #[test]
    fn tool_outcome_counts_is_error_results_and_loop_guard_blocks_as_failures() {
        use rmcp::model::{CallToolResult, Content, ErrorCode, ErrorData};
        type R = crate::mcp_utils::ToolResult<CallToolResult>;

        let ok: R = Ok(CallToolResult::success(vec![Content::text("done")]));
        assert_eq!(ToolOutcome::of(&ok), ToolOutcome::Success);
        assert_eq!(ToolOutcome::of(&ok).result_label(), "success");

        let mut unflagged = CallToolResult::success(vec![Content::text("done")]);
        unflagged.is_error = None;
        assert_eq!(ToolOutcome::of(&Ok(unflagged)), ToolOutcome::Success);

        // act_on_page on 2026-11-14: an Ok result flagged isError was logged
        // "success".
        let failed: R = Ok(CallToolResult::error(vec![Content::text(
            "No bound browser snapshot",
        )]));
        assert_eq!(ToolOutcome::of(&failed), ToolOutcome::Error);
        assert_eq!(ToolOutcome::of(&failed).result_label(), "error");
        assert!(ToolOutcome::of(&failed).is_error());
        assert!(!ToolOutcome::of(&failed).is_loop_guard_block());

        let errored: R = Err(ErrorData::new(ErrorCode::INTERNAL_ERROR, "boom", None));
        assert_eq!(ToolOutcome::of(&errored), ToolOutcome::Error);

        // Exactly what `Agent::handle_denied_tools` sends back for a block.
        let block = block_message(
            Signal::RepeatedCall,
            "act_on_page",
            LoopAction::Nudge(Signal::RepeatedCall),
        );
        let blocked: R = Ok(CallToolResult::error(vec![Content::text(block)]));
        let outcome = ToolOutcome::of(&blocked);
        assert_eq!(outcome, ToolOutcome::BlockedByLoopGuard);
        assert_eq!(outcome.result_label(), "error");
        assert!(outcome.is_error());
        assert!(outcome.is_loop_guard_block());
    }
}
