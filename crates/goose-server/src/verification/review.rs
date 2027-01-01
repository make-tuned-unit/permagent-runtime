//! The independent cross-family review — WIRED.
//!
//! [`permagent::cost_router::review_gate`] has held the decision core since it
//! was written: the five lenses, the strict parse, the default-to-reject
//! [`gate_decision`]. Nothing called it. This module is the call.
//!
//! It runs at the END of goal verification, AFTER the typed checks and the local
//! rubric verifier have already said pass — because a review is only worth
//! paying for on work that survived the machine checks, and because the one
//! failure the machine checks structurally cannot see (tests weakened to make
//! them pass) is exactly what the reviewer is asked to look for.
//!
//! Three properties are load-bearing:
//!
//! - **Different family.** [`permagent::cost_router::select_reviewer`] chooses a
//!   model from a family other than the worker's. When it cannot, the review is
//!   UNAVAILABLE — which becomes Uncertain-and-parked, never a Pass.
//! - **Default to reject.** Every ambiguous outcome — an unreadable verdict, an
//!   un-evidenced approval, a refused spend, a transport failure — blocks. The
//!   only path to Pass is an APPROVE that stated what it checked.
//! - **A reject is actionable.** The grounded lens findings become the corrective
//!   plan the next attempt is dispatched with (`last_check_output`, which
//!   `retry_context_block` reads back into the brief). The same finding surviving
//!   [`REVIEW_ESCALATE_AT`] rounds stops looping and goes to the Decision Inbox.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

use permagent::cost_router::{
    build_review_prompt, build_review_prompt_with_call_sites, build_rubric_prompt, classify_path,
    gate_decision, gate_decision_with_call_sites, parse_review, render_call_site_section,
    review_required, reviewer_spend_gate, select_reviewer, CallSiteEnumeration, FileClass,
    GateDecision, ReviewFinding, ReviewLens, ReviewOutcome, ReviewVerdict, ReviewerPick,
    ReviewerSelection, SpendDecision, REVIEW_ESCALATE_AT, REVIEW_RUBRIC_SYSTEM_PROMPT,
    REVIEW_SYSTEM_PROMPT,
};

/// Where the review lands on the goal card: inside the verdict record the
/// verifier already writes, so this costs no extra metadata write.
pub const REVIEW_RECORD_KEY: &str = "independent_review";

/// The per-project / per-goal knob. Absent ⇒ ON (the default): a goal that
/// finishes without an independent review is exactly what this gate exists to
/// prevent, so opting OUT has to be deliberate.
pub const REVIEW_GATE_KEY: &str = "independent_review";

/// Hard cap on the diff text handed to the reviewer. A review that has to read
/// half a megabyte is neither cheap nor careful; past this the diff is truncated
/// and the reviewer is TOLD it was, so it can return UNCERTAIN rather than
/// approve what it never saw. Documents are cut before tests and tests before
/// product source ([`diff_for_review`]), and an approval that did not cover all
/// of the source says so ([`IndependentReview::source_files_not_shown`]).
pub const MAX_DIFF_CHARS: usize = 60_000;

/// Hard cap on the artifact text handed to the rubric reviewer.
pub const MAX_ARTIFACT_CHARS: usize = 60_000;

/// Rough token estimate used only for the recorded cost estimate: ~4 chars/token.
const CHARS_PER_TOKEN: usize = 4;

/// Output tokens one review costs — the verdict block is a handful of lines.
const REVIEW_OUTPUT_TOKENS: u64 = 400;

// ── The persisted record ─────────────────────────────────────────────────────

/// Which rubric the reviewer applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    /// The five code lenses over a diff.
    Code,
    /// The four prose lenses over an artifact, graded against the goal's own
    /// acceptance criteria. This is what a `prose`/`docs`/`research` goal gets —
    /// until now those finished unjudged.
    Rubric,
}

impl ReviewMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReviewMode::Code => "code",
            ReviewMode::Rubric => "rubric",
        }
    }

    fn lenses(&self) -> Vec<String> {
        match self {
            ReviewMode::Code => ReviewLens::code()
                .iter()
                .map(|l| l.as_str().to_string())
                .collect(),
            ReviewMode::Rubric => ReviewLens::prose()
                .iter()
                .map(|l| l.as_str().to_string())
                .collect(),
        }
    }

    fn system_prompt(&self) -> &'static str {
        match self {
            ReviewMode::Code => REVIEW_SYSTEM_PROMPT,
            ReviewMode::Rubric => REVIEW_RUBRIC_SYSTEM_PROMPT,
        }
    }
}

/// What the gate did. Distinct from the reviewer's own verdict: the reviewer
/// says APPROVE, deterministic Rust says whether that is allowed to mean done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    /// Reviewed and approved with evidence — the Pass stands.
    Passed,
    /// Concrete findings — the goal goes back with them as the corrective plan.
    Rejected,
    /// Default-to-reject: could not sign off. Not a completion.
    Blocked,
    /// The same review recurred until the loop had to stop — to the human.
    Escalated,
    /// The review could not run at all (no cross-family model, spend refused,
    /// transport failure). Uncertain and parked — never a Pass.
    Unavailable,
    /// The trigger said this diff does not warrant a paid review (pure
    /// test/doc/format, or a few lines).
    Skipped,
    /// Turned off for this project or goal.
    Disabled,
}

impl ReviewDecision {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReviewDecision::Passed => "passed",
            ReviewDecision::Rejected => "rejected",
            ReviewDecision::Blocked => "blocked",
            ReviewDecision::Escalated => "escalated",
            ReviewDecision::Unavailable => "unavailable",
            ReviewDecision::Skipped => "skipped",
            ReviewDecision::Disabled => "disabled",
        }
    }

    /// Whether the verified PASS may stand. Only two outcomes let work finish:
    /// a real approval, and a review that was deliberately not required.
    pub fn allows_completion(&self) -> bool {
        matches!(
            self,
            ReviewDecision::Passed | ReviewDecision::Skipped | ReviewDecision::Disabled
        )
    }

    /// Whether this outcome hands the goal to a person rather than to a retry.
    pub fn parks(&self) -> bool {
        matches!(
            self,
            ReviewDecision::Blocked | ReviewDecision::Escalated | ReviewDecision::Unavailable
        )
    }
}

/// The review, as written onto the goal card. Everything the UI needs to say WHO
/// reviewed, through WHICH lenses, and WHY it landed where it did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndependentReview {
    pub version: u32,
    pub mode: ReviewMode,
    pub decision: ReviewDecision,
    /// The reviewer's own verdict token, when one was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ReviewVerdict>,
    /// The reviewer's one-line statement of what it examined.
    #[serde(default)]
    pub checked: String,
    /// Grounded findings only — anything citing no concrete evidence was dropped
    /// before it got here, so nothing loops the harness on vapor.
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    /// The lens set applied, named so the card can list them.
    #[serde(default)]
    pub lenses: Vec<String>,
    /// Who reviewed. `None` when no reviewer could be chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<ReviewerPick>,
    /// The property the whole gate rests on, recorded rather than assumed.
    pub cross_family: bool,
    /// Estimated USD for this one review. `None` means unpriced — which is also
    /// why it was refused, never a quiet $0.00.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    /// Why the review could not run or could not sign off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A zero-finding approval on a substantive change: allowed, but recorded so
    /// a lazy sign-off is auditable.
    #[serde(default)]
    pub rubber_stamp: bool,
    /// Stable fingerprint of this outcome, so an identical re-review is
    /// recognizable across rounds.
    #[serde(default)]
    pub fingerprint: String,
    /// How many CONSECUTIVE rounds have produced this same fingerprint.
    #[serde(default)]
    pub consecutive_identical: u32,
    /// Product source files the reviewer was not shown, or not in full. Above
    /// zero, a `Passed` covers a part of the change: it does not count where no
    /// person looks after it (the automatic approval, the security fix).
    /// `permagent::security_autopatch::source_files_not_shown` reads it by name.
    #[serde(default)]
    pub source_files_not_shown: usize,
    /// One plain sentence for the summary layer of the evidence digest.
    pub summary: String,
    pub reviewed_at: String,
}

impl IndependentReview {
    fn base(mode: ReviewMode, decision: ReviewDecision, summary: String) -> Self {
        Self {
            version: 1,
            mode,
            decision,
            verdict: None,
            checked: String::new(),
            findings: Vec::new(),
            lenses: mode.lenses(),
            reviewer: None,
            cross_family: false,
            estimated_cost_usd: None,
            reason: None,
            rubber_stamp: false,
            fingerprint: String::new(),
            consecutive_identical: 0,
            source_files_not_shown: 0,
            summary,
            reviewed_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    /// A text reviewer cannot approve a file absent from Git's patch.
    /// Do not send the contents of untracked files to fill that gap.
    pub(super) fn missing_patch(count: usize) -> Self {
        let files = if count == 1 {
            "1 source file is".to_string()
        } else {
            format!("{count} source files are")
        };
        let reason = format!("Independent review needs your attention. {files} untracked or binary and missing from the text diff.");
        let mut review = Self::base(
            ReviewMode::Code,
            ReviewDecision::Unavailable,
            reason.clone(),
        );
        review.reason = Some(reason);
        review.source_files_not_shown = count;
        review
    }

    /// Read the previous round's review off the goal's metadata, so the
    /// repeated-finding cap can count. Lives inside the verdict record the
    /// verifier already writes — no second metadata key, no second write.
    pub fn from_metadata(meta: &serde_json::Map<String, Value>) -> Option<Self> {
        meta.get("dispatch_evidence")?
            .get("verdict")?
            .get(REVIEW_RECORD_KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// The corrective plan handed to the next attempt: the lens findings, each
    /// with its concrete evidence, in the shape `retry_context_block` renders.
    pub fn corrective_plan(&self) -> String {
        if self.findings.is_empty() {
            return self
                .reason
                .clone()
                .unwrap_or_else(|| "The independent reviewer did not approve this work.".into());
        }
        let mut out = String::from(
            "An independent reviewer from a different model family read this work after the \
             automated checks passed, and did NOT approve it. Fix each finding below, then \
             finish again. Every finding cites the exact place it was found.\n",
        );
        for f in &self.findings {
            out.push_str(&format!(
                "\n[{}] {}\n    evidence: {}\n",
                f.lens.as_str(),
                f.summary,
                if f.evidence.trim().is_empty() {
                    "—"
                } else {
                    f.evidence.trim()
                }
            ));
            // G26 MED-4: E7's call-site enumeration is deliberately
            // recall-first (see `cost_router::call_site_completeness`'s
            // module doc) — a same-named symbol elsewhere, or a call site
            // the new signature genuinely does not affect, can HOLD as a
            // false positive. Without this, the only way to resolve one was
            // the reviewer re-judging a bare `file:line` snippet on the next
            // round — the worker itself had no way to say anything. Give it
            // one: explain why in the summary, and the reviewer can mark the
            // site UNAFFECTED next round instead of holding on it again.
            if f.lens == ReviewLens::CallSiteCompleteness {
                out.push_str(
                    "    if this call site does not actually need a change for the new \
                     signature, say so explicitly in your summary with the reason — the \
                     reviewer re-checks it next round and can mark it UNAFFECTED instead of \
                     holding on it again\n",
                );
            }
        }
        if let Some(pick) = &self.reviewer {
            out.push_str(&format!("\nReviewed by {} ({}).\n", pick.label(), pick.why));
        }
        out
    }
}

// ── The knob ─────────────────────────────────────────────────────────────────

/// Whether the gate runs for this goal. DEFAULT ON — a goal that finishes
/// unreviewed is the thing this prevents, so turning it off is deliberate:
/// `independent_review: false` on the goal card, on the project, or in
/// `verifier.json`. The goal's own setting wins, then the project's, then the
/// global one.
pub fn gate_enabled(
    global_default: bool,
    project_meta: Option<&Value>,
    goal_meta: &serde_json::Map<String, Value>,
) -> bool {
    if let Some(v) = goal_meta.get(REVIEW_GATE_KEY).and_then(|v| v.as_bool()) {
        return v;
    }
    if let Some(v) = project_meta
        .and_then(|m| m.get(REVIEW_GATE_KEY))
        .and_then(|v| v.as_bool())
    {
        return v;
    }
    global_default
}

/// Which rubric a goal gets. A `prose`/`content`/`writing`/`docs`/`research`
/// goal has no diff worth five code lenses — it gets the prose rubric, graded
/// against its own acceptance criteria. Reuses dispatch's own list so the two
/// never drift.
pub fn mode_for_goal(goal_type: Option<&str>) -> ReviewMode {
    match goal_type {
        Some(t)
            if permagent::agents::platform_extensions::orchestrator::NON_CODE_GOAL_TYPES
                .contains(&t) =>
        {
            ReviewMode::Rubric
        }
        _ => ReviewMode::Code,
    }
}

// ── The transport ────────────────────────────────────────────────────────────

/// One question to one model. A trait so the gate's whole decision path is
/// testable against a fake — no test in this tree ever makes a live model call.
#[async_trait::async_trait]
pub trait ReviewerClient: Send + Sync {
    async fn ask(
        &self,
        provider: &str,
        model: &str,
        system: &str,
        user: &str,
    ) -> Result<String, String>;
}

/// The live reviewer: build the provider by name, ask once, take the text.
pub struct LiveReviewer;

#[async_trait::async_trait]
impl ReviewerClient for LiveReviewer {
    async fn ask(
        &self,
        provider: &str,
        model: &str,
        system: &str,
        user: &str,
    ) -> Result<String, String> {
        let p = permagent::providers::create_with_named_model(provider, model, Vec::new())
            .await
            .map_err(|e| format!("could not create provider '{provider}': {e}"))?;
        let model_config = permagent::model::ModelConfig::new(model)
            .map_err(|e| format!("could not configure model '{model}': {e}"))?;
        let message = permagent::conversation::message::Message::user().with_text(user);
        let (reply, _usage) = p
            .complete(
                &model_config,
                &format!("review-gate-{}", uuid::Uuid::new_v4()),
                system,
                std::slice::from_ref(&message),
                &[],
            )
            .await
            .map_err(|e| format!("the reviewer call failed: {e}"))?;
        Ok(reply.as_concat_text())
    }
}

/// How the gate reaches a reviewer. Production uses [`ReviewDeps::live`]; a test
/// substitutes a canned client and a pre-resolved reviewer, so the WIRED path is
/// exercised end to end without a network call or a configured API key.
pub struct ReviewDeps<'a> {
    pub client: &'a dyn ReviewerClient,
    /// Pre-resolved reviewer. `None` ⇒ choose one live.
    pub selection: Option<ReviewerSelection>,
    /// Pre-resolved spend verdict. `None` ⇒ evaluate the caps live.
    pub spend: Option<SpendDecision>,
}

impl ReviewDeps<'static> {
    /// The real thing: choose a reviewer from the models the user has, respect
    /// the live spend caps, and ask the model.
    pub fn live() -> Self {
        Self {
            client: &LiveReviewer,
            selection: None,
            spend: None,
        }
    }
}

impl Default for ReviewDeps<'static> {
    fn default() -> Self {
        Self::live()
    }
}

// ── The run ──────────────────────────────────────────────────────────────────

/// Everything the gate needs about the goal under review. Assembled by the
/// caller from what verification already computed, so the gate itself does no
/// database work and stays testable.
pub struct ReviewInputs {
    pub goal_id: String,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub goal_type: Option<String>,
    /// Every path the goal changed — the review trigger's input, so never a
    /// shortened list. Empty when nobody could say.
    pub changed_paths: Vec<String>,
    /// Insertions + deletions of tracked files; an untracked file adds nothing.
    pub changed_lines: usize,
    /// The diff text (code mode) or the artifact text (rubric mode).
    pub body: String,
    /// The passing check output the reviewer is asked to distrust.
    pub verify_output: String,
    /// The (provider, model) that produced the work. `None` ⇒ nothing can be
    /// proven cross-family, and the gate says so instead of pretending.
    pub worker: Option<(String, String)>,
    /// The previous round's review, for the repeated-finding cap.
    pub prior: Option<IndependentReview>,
    /// E7 (`permagent::cost_router::call_site_completeness`): the call sites
    /// of any function/method signature change detected in `body`, computed
    /// by the caller (`verification::run_independent_review`) from a BOUNDED
    /// snapshot of the SAME goal worktree the diff itself came from — never
    /// an unconditional whole-repo read (see
    /// `verification::bounded_repo_snapshot`: file-count and per-file/total
    /// size caps, text files only, `.git`/`node_modules`/`target`/etc.
    /// skipped). Empty when `body` triggered no detected signature change,
    /// `mode` is Rubric (prose has no signature to change), or the worktree
    /// could not be read — `run_review` then defers entirely to the ordinary
    /// (pre-E7) prompt and gate.
    pub call_site_enumerations: Vec<CallSiteEnumeration>,
    /// R43b (`orchestrator::AC_EXISTENCE_ONLY_METADATA_KEY`): every one of
    /// this goal's acceptance criteria reads as a claim that some code
    /// EXISTS ("contains validation that ...", "the function is defined"),
    /// never a claim about what running the change actually produces — the
    /// A38 miss-1 shape, where a worker's own verify call found a genuine
    /// pass against criteria that never exercised the real bug. When
    /// `true`, [`ReviewInputs::task_spec`] appends an explicit instruction
    /// requiring the reviewer to check real behavior, not just that code
    /// was added, before it may APPROVE.
    pub ac_existence_only: bool,
}

impl ReviewInputs {
    fn task_spec(&self) -> String {
        let mut s = format!(
            "TITLE: {}\n\n{}",
            self.title.trim(),
            self.description.trim()
        );
        if !self.acceptance_criteria.is_empty() {
            s.push_str("\n\nACCEPTANCE CRITERIA:\n");
            for (i, c) in self.acceptance_criteria.iter().enumerate() {
                s.push_str(&format!("{}. {}\n", i + 1, c.trim()));
            }
        }
        if self.ac_existence_only {
            s.push_str(
                "\n\nR43b NOTE: every acceptance criterion above only claims that some code \
                 exists (\"contains validation that ...\", \"the function is defined\") — none \
                 of them says what running the change actually produces. Do not APPROVE on the \
                 strength of these criteria alone: find and state, in CHECKED, what you \
                 confirmed about the change's REAL runtime behavior (an actual input and its \
                 observed output/exit code), not merely that supporting code was added.",
            );
        }
        s
    }
}

/// Truncate to `max` characters, saying so — the reviewer must know it did not
/// see everything, or an APPROVE would be a claim about text it never read.
pub fn truncate_for_review(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    // Cut on a char boundary — `char_indices` gives boundaries by construction,
    // so no slice here can split a multi-byte character.
    let cut = text
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|i| *i <= max)
        .last()
        .unwrap_or(0);
    let (head, _) = text.split_at(cut);
    format!(
        "{}\n\n[TRUNCATED: {} of {} characters shown. You have NOT seen all of this change — \
         if the part you cannot see could carry the answer, the verdict is UNCERTAIN.]",
        head,
        cut,
        text.len()
    )
}

/// The diff as the reviewer reads it, cut at `max`, and how many product source
/// files are missing from it or cut short. Product source comes first, then
/// tests, then the rest, each group in its old order, so that a cut takes source
/// last.
fn diff_for_review(diff: &str, max: usize) -> (String, usize) {
    let mut files: Vec<(FileClass, String)> = Vec::new();
    for line in diff.split_inclusive('\n') {
        // Every line of a patch body begins with ' ', '+', '-', '@' or '\'.
        if line.starts_with("diff --git ") || files.is_empty() {
            files.push((class_of_diff_header(line), String::new()));
        }
        if let Some((_, text)) = files.last_mut() {
            text.push_str(line);
        }
    }
    files.sort_by_key(|(class, _)| match class {
        FileClass::ProductSource => 0,
        FileClass::Test => 1,
        FileClass::Doc | FileClass::Format => 2,
    });

    let mut sorted = String::with_capacity(diff.len());
    let mut not_shown = 0;
    for (class, text) in &files {
        sorted.push_str(text);
        if *class == FileClass::ProductSource && sorted.len() > max {
            not_shown += 1;
        }
    }
    (truncate_for_review(&sorted, max), not_shown)
}

/// Keep a source file in the review even if it moved into a documentation
/// or test directory. A space and "b/" inside a name can look like a path
/// separator in Git's display format. Prioritize the file if ambiguous.
fn class_of_diff_header(line: &str) -> FileClass {
    let Some(names) = line.trim_end().strip_prefix("diff --git ") else {
        return FileClass::ProductSource;
    };
    let mut splits = names.matches(" b/").chain(names.matches(" \"b/"));
    let Some((old, new)) = splits
        .next()
        .and_then(|separator| names.split_once(separator))
    else {
        return FileClass::ProductSource;
    };
    let Some(previous) = old.trim_matches('"').strip_prefix("a/") else {
        return FileClass::ProductSource;
    };
    if splits.next().is_some() || classify_path(previous) == FileClass::ProductSource {
        return FileClass::ProductSource;
    }
    classify_path(new.trim_end_matches('"'))
}

/// Run the gate for one goal.
///
/// `selection` and `spend` are passed in rather than resolved here so the whole
/// decision path is exercised by tests with no config, no network, and no
/// process-global state.
pub async fn run_review(
    inputs: &ReviewInputs,
    selection: &ReviewerSelection,
    spend: Option<&SpendDecision>,
    client: &dyn ReviewerClient,
) -> IndependentReview {
    let mode = mode_for_goal(inputs.goal_type.as_deref());

    // ── The trigger. A pure test/doc/format change, or a few lines, is not
    // worth a paid cross-family round. A PROSE goal is never skipped on these
    // grounds — a doc IS its product, and skipping it is how prose goals ended
    // up finishing unjudged in the first place.
    if mode == ReviewMode::Code {
        let trigger = review_required(&inputs.changed_paths, inputs.changed_lines);
        if let permagent::cost_router::ReviewTrigger::Skip { reason } = trigger {
            let mut r = IndependentReview::base(
                mode,
                ReviewDecision::Skipped,
                format!("No independent review was needed: {reason}."),
            );
            r.reason = Some(reason);
            return r;
        }
    }

    // ── Nothing to read is not something to approve. A degraded diff range or
    // an empty artifact means the reviewer would be signing off on text it never
    // saw, so the review is unavailable rather than vacuously approving.
    if inputs.body.trim().is_empty() {
        let mut r = IndependentReview::base(
            mode,
            ReviewDecision::Unavailable,
            "The independent review could not read what this goal produced, so the work is \
             not confirmed complete."
                .to_string(),
        );
        r.reason = Some(
            "no diff or artifact text could be read for this goal — there was nothing for an \
             independent reviewer to examine"
                .to_string(),
        );
        return r;
    }

    // ── Who reviews.
    let pick = match selection {
        ReviewerSelection::Reviewer(p) => p.as_ref().clone(),
        ReviewerSelection::Unavailable { reason } => {
            let mut r = IndependentReview::base(
                mode,
                ReviewDecision::Unavailable,
                "No independent reviewer was available, so this work is not confirmed complete."
                    .to_string(),
            );
            r.reason = Some(reason.clone());
            return r;
        }
    };

    // ── May we pay for it. A refusal degrades to Uncertain-and-parked; it never
    // degrades to Pass.
    if let Some(SpendDecision::Refuse { reason }) = spend {
        let mut r = IndependentReview::base(
            mode,
            ReviewDecision::Unavailable,
            "The independent review was not run because of the spend cap, so this work is \
             not confirmed complete."
                .to_string(),
        );
        r.reviewer = Some(pick);
        r.reason = Some(reason.clone());
        return r;
    }

    // ── Ask.
    let (body, source_files_not_shown) = match mode {
        ReviewMode::Code => diff_for_review(&inputs.body, MAX_DIFF_CHARS),
        ReviewMode::Rubric => (truncate_for_review(&inputs.body, MAX_ARTIFACT_CHARS), 0),
    };
    let prior_findings: Vec<ReviewFinding> = inputs
        .prior
        .as_ref()
        .map(|p| p.findings.clone())
        .unwrap_or_default();
    // E7: only Code mode ever has call sites — a Rubric goal's `body` is
    // prose, not a diff, so there is no signature to have changed.
    let call_site_section = (mode == ReviewMode::Code && !inputs.call_site_enumerations.is_empty())
        .then(|| render_call_site_section(&inputs.call_site_enumerations));
    let user_prompt = match (mode, &call_site_section) {
        (ReviewMode::Code, Some(section)) => build_review_prompt_with_call_sites(
            &inputs.task_spec(),
            &body,
            &inputs.verify_output,
            &prior_findings,
            section,
        ),
        (ReviewMode::Code, None) => build_review_prompt(
            &inputs.task_spec(),
            &body,
            &inputs.verify_output,
            &prior_findings,
        ),
        (ReviewMode::Rubric, _) => build_rubric_prompt(
            &inputs.task_spec(),
            &inputs.acceptance_criteria,
            &body,
            &prior_findings,
        ),
    };
    let estimated = pick.estimate_cost_usd(
        ((user_prompt.len() + mode.system_prompt().len()) / CHARS_PER_TOKEN) as u64,
        REVIEW_OUTPUT_TOKENS,
    );

    let raw = match client
        .ask(
            &pick.provider,
            &pick.model,
            mode.system_prompt(),
            &user_prompt,
        )
        .await
    {
        Ok(raw) => raw,
        Err(e) => {
            // A review that could not run fails SOFT to the human — never a
            // silent "done".
            let mut r = IndependentReview::base(
                mode,
                ReviewDecision::Unavailable,
                "The independent review could not be completed, so this work is not \
                 confirmed complete."
                    .to_string(),
            );
            r.cross_family = pick.cross_family;
            r.estimated_cost_usd = estimated;
            r.reviewer = Some(pick);
            r.reason = Some(e);
            return r;
        }
    };

    // ── Decide. Deterministic Rust owns the verdict → action map.
    let outcome: ReviewOutcome = parse_review(&raw);
    let fingerprint = outcome.fingerprint();
    let consecutive = match inputs.prior.as_ref() {
        Some(p) if p.fingerprint == fingerprint && !fingerprint.is_empty() => {
            p.consecutive_identical.saturating_add(1)
        }
        _ => 1,
    };
    // The trigger already ruled a code diff substantive; a prose artifact always
    // is (there is no "trivial" essay). E7: when this diff carried a detected
    // signature change, `gate_decision_with_call_sites` additionally HOLDS on
    // any call site the reviewer's own table never accounted for — regardless
    // of the verdict token above — before falling back to the identical
    // `gate_decision` this call always used to make.
    let decision = if inputs.call_site_enumerations.is_empty() {
        gate_decision(&outcome, true, consecutive)
    } else {
        gate_decision_with_call_sites(&outcome, true, consecutive, &inputs.call_site_enumerations)
    };

    let mut r = IndependentReview::base(mode, ReviewDecision::Blocked, String::new());
    r.verdict = Some(outcome.verdict);
    r.checked = outcome.checked.clone();
    r.findings = outcome.grounded_findings();
    r.cross_family = pick.cross_family;
    r.estimated_cost_usd = estimated;
    r.fingerprint = fingerprint;
    r.consecutive_identical = consecutive;
    let who = pick.label();
    r.reviewer = Some(pick);

    match decision {
        GateDecision::Proceed {
            rubber_stamp_logged,
        } => {
            r.decision = ReviewDecision::Passed;
            r.rubber_stamp = rubber_stamp_logged;
            r.summary = if r.cross_family {
                format!(
                    "{who}, from a different model family than the worker, reviewed this work and approved it"
                )
            } else {
                format!(
                    "{who} reviewed this work and approved it — note it shares the worker's model family, so this was not an independent cross-family review"
                )
            };
        }
        GateDecision::RequestChanges { findings } => {
            r.decision = ReviewDecision::Rejected;
            r.findings = findings;
            r.summary = format!(
                "{who} reviewed this work and found {} problem(s) — it goes back with them",
                r.findings.len()
            );
        }
        GateDecision::Block { reason } => {
            r.decision = ReviewDecision::Blocked;
            r.summary =
                format!("{who} could not sign off on this work — a human decision is needed");
            r.reason = Some(reason);
        }
        GateDecision::Escalate { reason } => {
            r.decision = ReviewDecision::Escalated;
            r.summary = format!(
                "{who} returned the same review {consecutive} times without resolution — this needs your direction"
            );
            r.reason = Some(reason);
        }
        GateDecision::ReviewUnavailable { reason } => {
            r.decision = ReviewDecision::Unavailable;
            r.summary =
                "The independent review could not be completed, so this work is not confirmed complete."
                    .to_string();
            r.reason = Some(reason);
        }
    }
    if source_files_not_shown > 0 {
        r.source_files_not_shown = source_files_not_shown;
        let files = match source_files_not_shown {
            1 => "1 source file".to_string(),
            n => format!("{n} source files"),
        };
        r.summary = format!(
            "{}. It could not read all of it: {files} did not fit into the review.",
            r.summary.trim_end_matches('.')
        );
    }
    r
}

// ── Gathering the diff the reviewer reads ────────────────────────────────────

/// The full patch text for the range the verifier already resolved. Empty when
/// the range degraded — the caller then treats the review as unavailable rather
/// than reviewing nothing and calling it approved.
pub async fn diff_text(working_dir: Option<&Path>, diff_range_args: &[String]) -> String {
    let (Some(wd), false) = (working_dir, diff_range_args.is_empty()) else {
        return String::new();
    };
    let mut args: Vec<String> = vec![
        "diff".to_string(),
        "--no-color".to_string(),
        format!("--unified={}", 3),
        // `class_of_diff_header` reads the name behind "b/", which the user's own
        // Git settings can turn off.
        "--src-prefix=a/".to_string(),
        "--dst-prefix=b/".to_string(),
    ];
    args.extend(diff_range_args.iter().cloned());
    let out = tokio::process::Command::new("git")
        .args(&args)
        .current_dir(wd)
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        Ok(o) => {
            tracing::warn!(
                target: "permagentd::verification",
                "could not read the diff for the independent review: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
            String::new()
        }
        Err(e) => {
            tracing::warn!(
                target: "permagentd::verification",
                "could not run git for the independent review: {e}"
            );
            String::new()
        }
    }
}

/// Resolve the worker's (provider, model) — first from the dispatch routing
/// receipt the orchestrator writes, then from the worker session row. `None`
/// when neither recorded it, which the selection then reports honestly.
pub async fn worker_model(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    meta: &serde_json::Map<String, Value>,
) -> Option<(String, String)> {
    if let Some(routing) = meta
        .get("capability_snapshot")
        .and_then(|c| c.get("model_routing"))
    {
        if let (Some(p), Some(m)) = (
            routing.get("provider").and_then(|v| v.as_str()),
            routing.get("model").and_then(|v| v.as_str()),
        ) {
            if !p.is_empty() && !m.is_empty() {
                return Some((p.to_string(), m.to_string()));
            }
        }
    }
    let session_id = meta.get("worker_session_id")?.as_str()?;
    let row = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT provider_name, model_config_json FROM sessions WHERE id = ?",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    let provider = row.0.filter(|s| !s.is_empty())?;
    let model = row
        .1
        .and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .and_then(|v| {
            v.get("model_name")
                .and_then(|m| m.as_str())
                .map(String::from)
        })
        .filter(|s| !s.is_empty())?;
    Some((provider, model))
}

/// Choose the reviewer live: the hand-configured REVIEW role, the derived
/// best-fit map, then the cheapest capable different-family model the user has.
pub async fn select_for_goal(
    worker: Option<(&str, &str)>,
    changed_lines: usize,
) -> ReviewerSelection {
    let configured =
        permagent::cost_router::role_model(permagent::cost_router::WorkflowRole::Review);
    let derived = permagent::cost_router::derived_role_map().await;
    let derived_review = derived
        .get(permagent::cost_router::WorkflowRole::Review)
        .map(|(rm, _)| rm.clone());
    let available = permagent::cost_router::discover_available_models_async().await;
    select_reviewer(
        worker,
        configured.as_ref(),
        derived_review.as_ref(),
        &available,
        changed_lines,
    )
}

/// The spend verdict for one review: the worker session's own cost against the
/// configured ceilings. Unpriced calls lift the band to Soft (visible, not a
/// stop); an unpriced REVIEWER is refused by [`reviewer_spend_gate`] itself.
pub async fn spend_for_goal(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    meta: &serde_json::Map<String, Value>,
    pick: &ReviewerPick,
) -> SpendDecision {
    let spent = match meta.get("worker_session_id").and_then(|v| v.as_str()) {
        Some(sid) => sqlx::query_scalar::<_, Option<f64>>(
            "SELECT accumulated_cost_usd FROM sessions WHERE id = ?",
        )
        .bind(sid)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .flatten()
        .unwrap_or(0.0),
        None => 0.0,
    };
    let cfg = permagent::cost_router::budget::load_budget_config();
    let verdict = permagent::cost_router::budget_verdict(spent, spent, &cfg);
    reviewer_spend_gate(pick, &verdict)
}

/// The escalation bound, restated where the caller reads it.
pub const ESCALATE_AT: u32 = REVIEW_ESCALATE_AT;

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::cost_router::{ReviewerPick, ReviewerSource};

    /// A reviewer that returns exactly what the test tells it to — no network.
    struct Canned(String);

    #[async_trait::async_trait]
    impl ReviewerClient for Canned {
        async fn ask(&self, _: &str, _: &str, _: &str, _: &str) -> Result<String, String> {
            Ok(self.0.clone())
        }
    }

    /// A reviewer whose transport fails.
    struct Broken;

    #[async_trait::async_trait]
    impl ReviewerClient for Broken {
        async fn ask(&self, _: &str, _: &str, _: &str, _: &str) -> Result<String, String> {
            Err("connection refused".to_string())
        }
    }

    fn pick(cross_family: bool) -> ReviewerSelection {
        ReviewerSelection::Reviewer(Box::new(ReviewerPick {
            provider: "otherco".into(),
            model: "other-1".into(),
            family: if cross_family { "otherco" } else { "workerco" }.into(),
            worker_family: "workerco".into(),
            source: ReviewerSource::BestFit,
            cross_family,
            cost_hint_per_mtok: 1.5,
            input_usd_per_mtok: 0.5,
            output_usd_per_mtok: 1.0,
            priced: true,
            is_local: false,
            why: "cheapest capable different-family model".into(),
            warning: None,
        }))
    }

    fn code_inputs() -> ReviewInputs {
        ReviewInputs {
            goal_id: "g1".into(),
            title: "Do the thing".into(),
            description: "The thing must be done".into(),
            acceptance_criteria: vec!["the thing is done".into()],
            goal_type: Some("feature".into()),
            changed_paths: vec!["crates/goose/src/lib.rs".into()],
            changed_lines: 120,
            body: "--- a\n+++ b\n+fn thing() {}\n".into(),
            verify_output: "all checks passed".into(),
            worker: Some(("workerco".into(), "worker-1".into())),
            prior: None,
            call_site_enumerations: Vec::new(),
            ac_existence_only: false,
        }
    }

    // ── R43b: existence-only ACs must push the reviewer toward a real check ──

    #[test]
    fn task_spec_is_unchanged_when_acceptance_criteria_are_behavioural() {
        let inputs = code_inputs();
        assert!(!inputs.task_spec().contains("R43b NOTE"));
    }

    #[test]
    fn task_spec_appends_an_explicit_behavioural_check_requirement_when_flagged() {
        let mut inputs = code_inputs();
        inputs.ac_existence_only = true;
        let spec = inputs.task_spec();
        assert!(spec.contains("R43b NOTE"));
        assert!(spec.contains("REAL runtime behavior"));
        // The ordinary sections are still present -- this is an addition,
        // not a replacement.
        assert!(spec.contains("ACCEPTANCE CRITERIA"));
        assert!(spec.contains("Do the thing"));
    }

    #[tokio::test]
    async fn an_evidenced_approval_passes() {
        let r = run_review(
            &code_inputs(),
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned("VERDICT: APPROVE\nCHECKED: the new fn and its callers".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Passed);
        assert!(r.decision.allows_completion());
        assert!(r.cross_family);
        assert!(r.summary.contains("different model family"));
    }

    #[tokio::test]
    async fn an_unevidenced_approval_is_blocked_not_passed() {
        let r = run_review(
            &code_inputs(),
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned("VERDICT: APPROVE".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Blocked);
        assert!(!r.decision.allows_completion());
    }

    #[tokio::test]
    async fn a_reject_carries_the_lens_findings_as_the_corrective_plan() {
        let r = run_review(
            &code_inputs(),
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned(
                "VERDICT: REQUEST_CHANGES\nCHECKED: the diff\n\
                 FINDING TEST_INTEGRITY | the assertion was narrowed to always hold | crates/goose/src/lib.rs:42\n"
                    .into(),
            ),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Rejected);
        assert!(!r.decision.allows_completion());
        assert_eq!(r.findings.len(), 1);
        let plan = r.corrective_plan();
        assert!(plan.contains("TEST_INTEGRITY"));
        assert!(plan.contains("crates/goose/src/lib.rs:42"));
        assert!(plan.contains("narrowed"));
    }

    #[tokio::test]
    async fn an_ungrounded_reject_blocks_rather_than_looping_on_vapor() {
        let r = run_review(
            &code_inputs(),
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned(
                "VERDICT: REQUEST_CHANGES\nCHECKED: x\nFINDING CORRECTNESS | feels wrong |\n"
                    .into(),
            ),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Blocked);
    }

    #[tokio::test]
    async fn the_same_review_repeated_escalates_to_a_person() {
        let raw = "VERDICT: REQUEST_CHANGES\nCHECKED: the diff\n\
                   FINDING CORRECTNESS | off by one | src/a.rs:7\n";
        let mut inputs = code_inputs();
        let mut last: Option<IndependentReview> = None;
        for _ in 0..ESCALATE_AT {
            inputs.prior = last.clone();
            last = Some(
                run_review(
                    &inputs,
                    &pick(true),
                    Some(&SpendDecision::Allow),
                    &Canned(raw.into()),
                )
                .await,
            );
        }
        let final_review = last.expect("ran");
        assert_eq!(final_review.decision, ReviewDecision::Escalated);
        assert!(final_review.decision.parks());
        assert_eq!(final_review.consecutive_identical, ESCALATE_AT);
    }

    #[tokio::test]
    async fn a_spend_refusal_degrades_to_uncertain_and_parked_never_to_pass() {
        let r = run_review(
            &code_inputs(),
            &pick(true),
            Some(&SpendDecision::Refuse {
                reason: "the task budget has reached its gate".into(),
            }),
            &Canned("VERDICT: APPROVE\nCHECKED: everything".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Unavailable);
        assert!(!r.decision.allows_completion());
        assert!(r.decision.parks());
        assert!(r.reason.as_deref().unwrap().contains("budget"));
    }

    #[tokio::test]
    async fn no_cross_family_reviewer_is_unavailable_never_a_pass() {
        let r = run_review(
            &code_inputs(),
            &ReviewerSelection::Unavailable {
                reason: "nothing from another family".into(),
            },
            None,
            &Canned("VERDICT: APPROVE\nCHECKED: everything".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Unavailable);
        assert!(!r.decision.allows_completion());
    }

    #[tokio::test]
    async fn a_transport_failure_fails_soft_to_the_human() {
        let r = run_review(
            &code_inputs(),
            &pick(true),
            Some(&SpendDecision::Allow),
            &Broken,
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Unavailable);
        assert!(r.reason.as_deref().unwrap().contains("connection refused"));
    }

    #[tokio::test]
    async fn a_same_family_approval_is_never_described_as_independent() {
        let r = run_review(
            &code_inputs(),
            &pick(false),
            Some(&SpendDecision::Allow),
            &Canned("VERDICT: APPROVE\nCHECKED: the diff".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Passed);
        assert!(!r.cross_family);
        assert!(r.summary.contains("not an independent cross-family review"));
    }

    #[tokio::test]
    async fn a_trivial_or_doc_only_change_skips_the_paid_review() {
        let mut inputs = code_inputs();
        inputs.changed_paths = vec!["README.md".into()];
        let r = run_review(
            &inputs,
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned("VERDICT: APPROVE\nCHECKED: x".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Skipped);
        assert!(r.decision.allows_completion());
    }

    // ── The rubric path: non-code goals used to finish unjudged ─────────────

    fn prose_inputs() -> ReviewInputs {
        ReviewInputs {
            goal_id: "g2".into(),
            title: "Write the launch brief".into(),
            description: "One page, for the board".into(),
            acceptance_criteria: vec![
                "names the three markets".into(),
                "every figure is sourced".into(),
            ],
            goal_type: Some("prose".into()),
            changed_paths: vec!["docs/brief.md".into()],
            changed_lines: 2,
            body: "# Brief\n\nTBD\n".into(),
            verify_output: "no checks declared".into(),
            worker: Some(("workerco".into(), "worker-1".into())),
            prior: None,
            call_site_enumerations: Vec::new(),
            ac_existence_only: false,
        }
    }

    #[test]
    fn non_code_goal_types_get_the_prose_rubric() {
        for t in permagent::agents::platform_extensions::orchestrator::NON_CODE_GOAL_TYPES {
            assert_eq!(mode_for_goal(Some(t)), ReviewMode::Rubric, "{t}");
        }
        assert_eq!(mode_for_goal(Some("feature")), ReviewMode::Code);
        assert_eq!(mode_for_goal(None), ReviewMode::Code);
    }

    #[tokio::test]
    async fn a_prose_goal_is_graded_and_is_never_skipped_for_being_a_doc() {
        let r = run_review(
            &prose_inputs(),
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned(
                "VERDICT: REQUEST_CHANGES\nCHECKED: the brief against both criteria\n\
                 FINDING PLACEHOLDER | the body is still a stub | \"TBD\"\n\
                 FINDING COMPLETENESS | no market is named | criterion 1: names the three markets\n"
                    .into(),
            ),
        )
        .await;
        assert_eq!(r.mode, ReviewMode::Rubric);
        assert_eq!(r.decision, ReviewDecision::Rejected);
        assert_eq!(r.findings.len(), 2);
        assert!(r.lenses.contains(&"COMPLETENESS".to_string()));
        assert!(r.lenses.contains(&"CITATION".to_string()));
        assert!(r.corrective_plan().contains("TBD"));
    }

    #[tokio::test]
    async fn a_prose_goal_can_pass_its_rubric() {
        let mut inputs = prose_inputs();
        inputs.body = "# Brief\n\nThe three markets are A, B and C [source: X].\n".into();
        let r = run_review(
            &inputs,
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned("VERDICT: APPROVE\nCHECKED: both criteria against the brief".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Passed);
        assert_eq!(r.mode, ReviewMode::Rubric);
    }

    // ── The knob ────────────────────────────────────────────────────────────

    #[test]
    fn the_gate_is_on_by_default_and_off_only_when_asked() {
        let empty = serde_json::Map::new();
        assert!(gate_enabled(true, None, &empty));

        let project_off = serde_json::json!({ "independent_review": false });
        assert!(!gate_enabled(true, Some(&project_off), &empty));

        // The goal's own setting wins over the project's.
        let mut goal_on = serde_json::Map::new();
        goal_on.insert("independent_review".into(), Value::Bool(true));
        assert!(gate_enabled(true, Some(&project_off), &goal_on));

        let mut goal_off = serde_json::Map::new();
        goal_off.insert("independent_review".into(), Value::Bool(false));
        assert!(!gate_enabled(true, None, &goal_off));

        // A global default of off still stands when nothing overrides it.
        assert!(!gate_enabled(false, None, &empty));
    }

    #[tokio::test]
    async fn an_unreadable_change_is_unavailable_not_approved() {
        let mut inputs = code_inputs();
        inputs.body = "   \n".into();
        let r = run_review(
            &inputs,
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned("VERDICT: APPROVE\nCHECKED: everything".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Unavailable);
        assert!(!r.decision.allows_completion());
    }

    #[test]
    fn a_truncated_diff_tells_the_reviewer_it_did_not_see_everything() {
        let long = "x".repeat(MAX_DIFF_CHARS + 10);
        let out = truncate_for_review(&long, MAX_DIFF_CHARS);
        assert!(out.contains("TRUNCATED"));
        assert!(out.contains("UNCERTAIN"));
        assert_eq!(truncate_for_review("short", MAX_DIFF_CHARS), "short");
    }

    // ── A change that is too large to read in one go ────────────────────────

    /// Approves, and keeps the prompt it was asked.
    #[derive(Default)]
    struct Approves(std::sync::Mutex<String>);

    #[async_trait::async_trait]
    impl ReviewerClient for Approves {
        async fn ask(&self, _: &str, _: &str, _: &str, prompt: &str) -> Result<String, String> {
            *self.0.lock().unwrap() = prompt.to_string();
            Ok("VERDICT: APPROVE\nCHECKED: the diff".into())
        }
    }

    /// One new file as `git diff` prints it, about `bytes` long, ending in a line
    /// only this file has.
    fn file_patch(name: &str, bytes: usize) -> String {
        let filler = "+// filler line\n".repeat(bytes / 16);
        format!(
            "diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n\
             @@ -0,0 +1 @@\n{filler}+// end of {name}\n"
        )
    }

    async fn review_of(diff: String) -> (IndependentReview, String) {
        let mut inputs = code_inputs();
        inputs.body = diff;
        let client = Approves::default();
        let r = run_review(&inputs, &pick(true), Some(&SpendDecision::Allow), &client).await;
        (r, client.0.into_inner().unwrap())
    }

    #[test]
    fn the_diff_is_sorted_source_then_tests_then_the_rest() {
        let names = [
            "docs/a.md",
            "src/b_test.rs",
            "src/z.rs",
            "Cargo.lock",
            "src/a.rs",
        ];
        let diff: String = names.iter().map(|name| file_patch(name, 32)).collect();
        // Moving into source raises priority. Git quotes special characters.
        let renamed = "diff --git a/docs/c.md b/src/c.rs\nsimilarity index 100%\n";
        let quoted = "diff --git \"a/docs/\\303\\244.md\" \"b/docs/\\303\\244.md\"\nindex 1..2\n";
        let (sorted, not_shown) = diff_for_review(&format!("{quoted}{diff}{renamed}"), 60_000);
        assert_eq!(not_shown, 0);
        let order: Vec<&str> = sorted
            .lines()
            .filter(|line| line.starts_with("diff --git "))
            .filter_map(|line| line.split(' ').next_back())
            .collect();
        assert_eq!(
            order,
            [
                "b/src/z.rs",
                "b/src/a.rs",
                "b/src/c.rs",
                "b/src/b_test.rs",
                "\"b/docs/\\303\\244.md\"",
                "b/docs/a.md",
                "b/Cargo.lock",
            ]
        );
    }

    #[test]
    fn source_moved_to_docs_and_ambiguous_names_still_count_when_cut() {
        for header in [
            "diff --git a/src/old.rs b/docs/old.md",
            "diff --git \"a/src/x b/story.md\" \"b/docs/new.md\"",
            "diff --git a/src/x b/notes.md b/src/x b/notes.md",
        ] {
            let (_, omitted) = diff_for_review(header, 1);
            assert_eq!(omitted, 1, "{header}");
        }
    }

    #[tokio::test]
    async fn documents_are_cut_before_source() {
        let (r, prompt) = review_of(format!(
            "{}{}",
            file_patch("docs/guide.md", 40_000),
            file_patch("src/engine.rs", 40_000)
        ))
        .await;
        assert_eq!(r.decision, ReviewDecision::Passed);
        assert!(prompt.contains("end of src/engine.rs"));
        assert!(!prompt.contains("end of docs/guide.md"));
        assert!(prompt.contains("TRUNCATED"), "the reviewer is still told");
        assert_eq!(r.source_files_not_shown, 0);
        assert!(!r.summary.contains("could not read all of it"));
    }

    #[tokio::test]
    async fn source_that_does_not_fit_is_counted_and_said() {
        // The first file fits, the second is cut, the third is not shown at all.
        let (r, prompt) = review_of(
            ["src/a.rs", "src/b.rs", "src/c.rs"]
                .map(|name| file_patch(name, 40_000))
                .concat(),
        )
        .await;
        assert!(prompt.contains("end of src/a.rs"));
        assert!(!prompt.contains("end of src/b.rs"));
        assert_eq!(r.decision, ReviewDecision::Passed, "the review still runs");
        assert_eq!(r.source_files_not_shown, 2);
        assert!(
            r.summary.ends_with(
                "reviewed this work and approved it. It could not read all of it: \
                 2 source files did not fit into the review."
            ),
            "{}",
            r.summary
        );
        // The security fix reads the count by its name in the stored record.
        let stored = serde_json::to_value(&r).unwrap();
        assert_eq!(
            permagent::security_autopatch::source_files_not_shown(&stored),
            2
        );
    }

    #[test]
    fn a_record_without_the_count_still_reads() {
        let r = IndependentReview::base(ReviewMode::Code, ReviewDecision::Passed, "ok".into());
        let mut old = serde_json::to_value(&r).unwrap();
        old.as_object_mut()
            .unwrap()
            .remove("source_files_not_shown")
            .expect("the field is written");
        assert_eq!(
            permagent::security_autopatch::source_files_not_shown(&old),
            0
        );
        let back: IndependentReview = serde_json::from_value(old).unwrap();
        assert_eq!(back.source_files_not_shown, 0);
    }

    #[test]
    fn a_prior_review_round_trips_through_the_verdict_record() {
        let r = IndependentReview::base(
            ReviewMode::Code,
            ReviewDecision::Rejected,
            "went back".into(),
        );
        let meta: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
            "dispatch_evidence": { "verdict": { REVIEW_RECORD_KEY: r } }
        }))
        .unwrap();
        let back = IndependentReview::from_metadata(&meta).expect("round trip");
        assert_eq!(back.decision, ReviewDecision::Rejected);
        assert_eq!(back.mode, ReviewMode::Code);
    }

    // ── E7, end-to-end through the real headless path (`run_review`) ─────────

    fn shipping_quote_call_sites() -> Vec<CallSiteEnumeration> {
        vec![CallSiteEnumeration {
            symbol: "shippingQuote".to_string(),
            file: "src/shipping/quote.ts".to_string(),
            call_sites: vec![
                permagent::cost_router::CallSite {
                    file: "src/checkout/checkout.ts".to_string(),
                    line: 12,
                    text: "return shippingQuote(order, region, opts);".to_string(),
                },
                permagent::cost_router::CallSite {
                    file: "src/admin/manualQuote.ts".to_string(),
                    line: 7,
                    text: "return finalize(shippingQuote(order.region), order.override);"
                        .to_string(),
                },
            ],
        }]
    }

    /// The measured defect (`harness-refactor-shipping-quote-signature`), run
    /// through the ACTUAL headless entry point rather than the pure gate
    /// functions directly: the reviewer's raw response accounts for the
    /// obvious `checkout.ts` call site but never mentions
    /// `admin/manualQuote.ts` at all, and still emits `VERDICT: APPROVE`.
    /// Before E7 was wired into `run_review`, this would have PASSED — this
    /// pins that it no longer does.
    #[tokio::test]
    async fn e7_end_to_end_a_missed_caller_is_rejected_even_on_an_approve() {
        let mut inputs = code_inputs();
        inputs.call_site_enumerations = shipping_quote_call_sites();
        let raw = "VERDICT: APPROVE\n\
                   CHECKED: read the diff and the checkout call site\n\
                   CALLSITE shippingQuote | src/checkout/checkout.ts:12 | UPDATED | passes the new opts arg\n";
        let r = run_review(
            &inputs,
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned(raw.into()),
        )
        .await;
        assert_eq!(
            r.decision,
            ReviewDecision::Rejected,
            "a call site absent from the reviewer's own table must reject, not pass, even on APPROVE"
        );
        assert!(!r.decision.allows_completion());
        assert_eq!(r.findings.len(), 1);
        assert_eq!(r.findings[0].lens, ReviewLens::CallSiteCompleteness);
        assert!(
            r.findings[0].evidence.contains("admin/manualQuote.ts:7"),
            "{:?}",
            r.findings[0]
        );
    }

    /// Control case: the reviewer's table accounts for BOTH call sites
    /// (one UPDATED, one UNAFFECTED) — the APPROVE stands.
    #[tokio::test]
    async fn e7_end_to_end_all_callers_accounted_for_approves() {
        let mut inputs = code_inputs();
        inputs.call_site_enumerations = shipping_quote_call_sites();
        let raw = "VERDICT: APPROVE\n\
                   CHECKED: read the diff and every listed call site\n\
                   CALLSITE shippingQuote | src/checkout/checkout.ts:12 | UPDATED | passes the new opts arg\n\
                   CALLSITE shippingQuote | src/admin/manualQuote.ts:7 | UNAFFECTED | this call omits opts positionally; default applies\n";
        let r = run_review(
            &inputs,
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned(raw.into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Passed);
        assert!(r.decision.allows_completion());
    }

    /// A diff with no detected/injected call sites (the ordinary case, and
    /// every pre-existing test above) behaves exactly as before E7 existed.
    #[tokio::test]
    async fn e7_absent_call_sites_is_the_unchanged_ordinary_path() {
        let r = run_review(
            &code_inputs(),
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned("VERDICT: APPROVE\nCHECKED: the new fn and its callers".into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Passed);
    }

    // ── G26 MED-4: an E7 hold tells the worker how to dispute it ──────────────

    /// The corrective plan for an E7 finding gives the worker a way to
    /// dispute a false positive (`enumerate_call_sites` is deliberately
    /// recall-first) instead of only "fix it" — without this, only the
    /// reviewer's own next-round re-judgment of a bare `file:line` snippet
    /// could resolve one.
    #[tokio::test]
    async fn e7_hold_detail_tells_the_worker_it_can_mark_a_site_unaffected() {
        let mut inputs = code_inputs();
        inputs.call_site_enumerations = shipping_quote_call_sites();
        let raw = "VERDICT: APPROVE\n\
                   CHECKED: read the diff and the checkout call site\n\
                   CALLSITE shippingQuote | src/checkout/checkout.ts:12 | UPDATED | passes the new opts arg\n";
        let r = run_review(
            &inputs,
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned(raw.into()),
        )
        .await;
        assert_eq!(r.decision, ReviewDecision::Rejected);
        let plan = r.corrective_plan();
        assert!(plan.contains("admin/manualQuote.ts:7"));
        assert!(
            plan.contains("UNAFFECTED"),
            "the worker must be told it can dispute a call site: {plan}"
        );
    }

    /// Control: an ORDINARY (non-E7) finding's corrective plan carries no
    /// such instruction — it is specific to `CallSiteCompleteness`.
    #[tokio::test]
    async fn a_non_e7_hold_detail_carries_no_unaffected_instruction() {
        let r = run_review(
            &code_inputs(),
            &pick(true),
            Some(&SpendDecision::Allow),
            &Canned(
                "VERDICT: REQUEST_CHANGES\nCHECKED: the diff\n\
                 FINDING TEST_INTEGRITY | the assertion was narrowed to always hold | crates/goose/src/lib.rs:42\n"
                    .into(),
            ),
        )
        .await;
        let plan = r.corrective_plan();
        assert!(!plan.contains("UNAFFECTED"), "{plan}");
    }
}
