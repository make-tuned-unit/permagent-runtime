//! Deterministic single-owner headless pipeline. The ordinary engine still owns
//! worker execution, checkpointing, process cleanup, budgets and landing.

use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PipelineMode {
    #[default]
    Default,
    SingleOwner,
}

impl PipelineMode {
    pub fn from_text(text: Option<&str>) -> Self {
        match text {
            Some("single_owner") => Self::SingleOwner,
            _ => Self::Default,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::SingleOwner => "single_owner",
        }
    }

    /// Lazy branches: the coordinator future is never even constructed in
    /// the experimental arm (including its planning/status/wake turns).
    pub async fn run<T, H, HF, C, CF>(self, host: H, coordinator: C) -> T
    where
        H: FnOnce() -> HF,
        HF: std::future::Future<Output = T>,
        C: FnOnce() -> CF,
        CF: std::future::Future<Output = T>,
    {
        match self {
            Self::SingleOwner => host().await,
            Self::Default => coordinator().await,
        }
    }
}

pub(super) const FAILURE_KEY: &str = "single_owner_execution_failure";

// Separate from the budget's attempt_count, which existing zero-progress
// accounting may forgive. Forgiveness must never mint another editing attempt.
pub(super) fn attempts(meta: &serde_json::Value) -> u64 {
    meta.get("single_owner_attempts")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(|| current_attempt_count(meta))
}

#[cfg(test)]
thread_local! {
    static MODE: std::cell::Cell<Option<PipelineMode>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn test_mode() -> Option<PipelineMode> {
    MODE.with(|mode| mode.get())
}

#[cfg(test)]
pub(super) struct ModeGuard(Option<PipelineMode>);

#[cfg(test)]
impl ModeGuard {
    pub(super) fn set(mode: PipelineMode) -> Self {
        Self(MODE.with(|cell| cell.replace(Some(mode))))
    }
}

#[cfg(test)]
impl Drop for ModeGuard {
    fn drop(&mut self) {
        MODE.with(|cell| cell.set(self.0));
    }
}

/// Only execution evidence may request the one additional editing attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    NoDiff,
    FailedChecks,
    /// User ruling 2026-10-19: the candidate is `Unverified` with no reviewer score,
    /// or scored below the bar. 2026-10-26 (harness measurement: four of five
    /// wrong fixes the frozen bench accepted were `unverified_reviewed`): this
    /// now earns the same single escalated retry as an execution failure, with
    /// the withheld reason in the brief, instead of parking at once. The
    /// headless dispatch policy and its budget still gate the re-dispatch, so
    /// an interactive session (no policy installed) parks exactly as before.
    UnverifiedNotLandable,
    /// User ruling 2026-11-08 (step 2 of the confident landing policy, Astra):
    /// the final reviewer requested changes with concrete findings. One repair
    /// round by the same worker, with the findings in its brief, then a fresh
    /// review. Not an escalation: it needs no escalation worker, and it uses
    /// the pipeline's one extra attempt.
    ReviewRequestedChanges,
}

impl Failure {
    fn key(self) -> &'static str {
        match self {
            Self::NoDiff => "no_candidate_diff",
            Self::FailedChecks => "failed_execution_checks",
            Self::UnverifiedNotLandable => "unverified_not_landable",
            Self::ReviewRequestedChanges => REVIEW_REPAIR_KIND,
        }
    }
}

/// The failure kind of the one review repair round.
pub(super) const REVIEW_REPAIR_KIND: &str = "review_requested_changes";

/// Set when the review repair round is requested, so it is never requested twice.
pub(super) const REVIEW_REPAIR_KEY: &str = "single_owner_review_repair";

/// Whether the one review repair round may still be requested: first attempt,
/// no repair requested yet, no escalated worker used.
pub(super) fn repair_available(meta: &serde_json::Value) -> bool {
    attempts(meta) == 1
        && meta
            .get(REVIEW_REPAIR_KEY)
            .is_none_or(serde_json::Value::is_null)
        && meta
            .get("worker_escalated")
            .is_none_or(serde_json::Value::is_null)
}

/// Trial 8, GS-1 (2026-11-10): whether a REQUEST_CHANGES on this goal's
/// candidate can no longer be answered with the review repair round. An
/// attempt ran and [`repair_available`] says no: the round was already
/// requested or used, this is a later attempt, or an escalated worker ran. The
/// review ladder then has the next reviewer adjudicate the findings instead of
/// withholding the change at once.
pub(super) fn review_repair_spent(meta: &serde_json::Value) -> bool {
    attempts(meta) >= 1 && !repair_available(meta)
}

/// `Some` while a requested review repair round waits for its dispatch.
pub(super) fn repair_reason(meta: &serde_json::Value) -> Option<&'static str> {
    if attempts(meta) != 1 {
        return None;
    }
    (meta
        .pointer("/single_owner_execution_failure/kind")?
        .as_str()?
        == REVIEW_REPAIR_KIND)
        .then_some(REVIEW_REPAIR_KIND)
}

/// Whether another single-owner dispatch is allowed: the initial worker, the
/// one review repair round, or the one execution-triggered escalation (which
/// needs an escalation worker).
pub(super) fn may_dispatch(meta: &serde_json::Value, escalation_worker_configured: bool) -> bool {
    attempts(meta) == 0
        || repair_reason(meta).is_some()
        || (escalation_reason(meta).is_some() && escalation_worker_configured)
}

/// Step 2: the single-owner failure for a withheld candidate. A final
/// REQUEST_CHANGES with concrete findings earns the review repair round (the
/// findings are the brief's facts); anything else stays
/// `UnverifiedNotLandable` with the withheld reason.
pub(super) fn withheld_failure(
    acceptance: &super::super::acceptance_landing::CandidateAcceptance,
    why: super::super::acceptance_landing::WithholdReason,
    meta: &serde_json::Value,
    reason: &str,
) -> (Failure, Vec<String>) {
    use super::super::acceptance_landing::{
        WithholdReason, REVIEW_SCORE_REQUEST_CHANGES, REVIEW_SCORE_UNCERTAIN,
    };
    // Step 2c (user ruling 2026-11-09): a final UNCERTAIN whose findings the
    // host checked and found supported is as concrete as a REQUEST_CHANGES.
    let concrete = match acceptance.score {
        Some(score) if score == REVIEW_SCORE_REQUEST_CHANGES => !acceptance.findings.is_empty(),
        Some(score) if score == REVIEW_SCORE_UNCERTAIN => {
            acceptance.findings_checked && !acceptance.findings.is_empty()
        }
        _ => false,
    };
    let request_changes =
        why == WithholdReason::ReviewedBelowBar && concrete && repair_available(meta);
    if request_changes {
        (
            Failure::ReviewRequestedChanges,
            acceptance
                .findings
                .iter()
                .map(|finding| format!("- {finding}"))
                .collect(),
        )
    } else {
        (Failure::UnverifiedNotLandable, vec![reason.to_string()])
    }
}

/// Whether this single-owner dispatch must run on the escalation worker: any
/// attempt after the first except the one review repair round, which reruns
/// the same worker with the review's findings (step 2). Trial 7, GS-1
/// (2026-11-10): the dispatch gate asked for the escalation worker on every
/// later attempt, so the repair round was refused ("could not be applied
/// within the existing allowance") in every run without one configured.
pub(super) fn needs_escalation_worker(meta: &serde_json::Value) -> bool {
    attempts(meta) > 0 && repair_reason(meta).is_none()
}

pub(super) fn escalation_reason(meta: &serde_json::Value) -> Option<&str> {
    if meta.get("worker_escalated").is_some_and(|v| !v.is_null()) || attempts(meta) != 1 {
        return None;
    }
    match meta
        .pointer("/single_owner_execution_failure/kind")?
        .as_str()?
    {
        "no_candidate_diff" => Some("no_candidate_diff"),
        "failed_execution_checks" => Some("failed_execution_checks"),
        "unverified_not_landable" => Some("unverified_not_landable"),
        _ => None,
    }
}

// ── One settlement per attempt (trial 6, GS-1, 2026-11-09) ─────────────────
//
// The settle of attempt `20261109_2` requested the review repair round and
// left the goal Ready. The redispatch did not start it, the drain went idle,
// and its end-of-drain park claimed the Ready goal because it held a tip
// (`handle_goal_timeout_for`, `RunTimeLimit`) and re-planned over the already
// judged tip (`settle_unlanded_tips` → `salvage_by_filter`): a second paid
// review of the same commit, whose withheld branch found the repair round
// already used and parked the goal. An attempt is now settled once.

/// The worker session whose attempt was settled (written when its settlement
/// starts). Its tip is never judged again in the single-owner pipeline; the
/// next attempt has its own session.
pub(super) const SETTLED_SESSION_KEY: &str = "single_owner_settled_session";

/// Whether `session`'s attempt was already settled.
pub(super) fn attempt_settled(meta: &serde_json::Value, session: &str) -> bool {
    !session.is_empty()
        && meta
            .get(SETTLED_SESSION_KEY)
            .and_then(serde_json::Value::as_str)
            == Some(session)
}

/// Whether the card's current attempt (its `worker_session_id`) was already
/// settled.
pub(super) fn current_attempt_settled(meta: &serde_json::Value) -> bool {
    meta.get("worker_session_id")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|session| attempt_settled(meta, session))
}

/// Cards whose single-owner settlement runs in this process right now.
static SETTLING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// RAII: `card_id`'s settlement runs while this lives. Two callers can never
/// both pass the per-attempt check before either has recorded it.
pub(super) struct SettleGuard(String);

impl SettleGuard {
    /// `None` when another settlement of the card is already running.
    pub(super) fn begin(card_id: &str) -> Option<Self> {
        let mut running = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
        running
            .insert(card_id.to_string())
            .then(|| Self(card_id.to_string()))
    }
}

impl Drop for SettleGuard {
    fn drop(&mut self) {
        let mut running = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
        running.remove(&self.0);
    }
}

/// Under the [`SettleGuard`]: claim the settlement of the card's current
/// attempt. `Ok(Some(session))` when this caller settles it (the marker is
/// written); `Ok(None)` when there is nothing to settle: the goal already left
/// the attempt (Ready, Failed, Complete, Cancelled, Triage), or this attempt
/// was settled before.
pub(super) async fn claim_settlement(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
) -> Result<Option<String>, String> {
    let state = goal_state_for_card(pool, card_id).await?;
    if !matches!(state, GoalState::InProgress | GoalState::Review) {
        tracing::info!(
            target: "permagentd::brain",
            goal_id = %card_id,
            state = ?state,
            "single_owner: the goal already left its attempt; not settling it again"
        );
        return Ok(None);
    }
    let card = cards::get_card(pool, card_id)
        .await?
        .ok_or("goal disappeared")?;
    let session = card
        .metadata_json
        .get("worker_session_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    if attempt_settled(&card.metadata_json, &session) {
        tracing::info!(
            target: "permagentd::brain",
            goal_id = %card_id,
            session = %session,
            "single_owner: this attempt was already settled; not settling it again"
        );
        return Ok(None);
    }
    if !session.is_empty() {
        let marker = session.clone();
        // A failed write only loses the protection against a later caller;
        // it never stops this settlement.
        if let Err(e) = persist_card_meta(pool, card_id, move |m| {
            m.insert(SETTLED_SESSION_KEY.to_string(), serde_json::json!(marker));
        })
        .await
        {
            tracing::warn!(
                target: "permagentd::brain",
                goal_id = %card_id,
                "single_owner: could not record the attempt's settlement marker: {e}"
            );
        }
    }
    Ok(Some(session))
}

/// After a settlement that failed without moving the goal: clear its marker,
/// so a later path may still settle the attempt. Best-effort.
pub(super) async fn release_settlement(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    session: &str,
) {
    if session.is_empty()
        || !matches!(
            goal_state_for_card(pool, card_id).await,
            Ok(GoalState::InProgress | GoalState::Review)
        )
    {
        return;
    }
    let owned = session.to_string();
    let _ = persist_card_meta(pool, card_id, move |m| {
        if m.get(SETTLED_SESSION_KEY)
            .and_then(serde_json::Value::as_str)
            == Some(owned.as_str())
        {
            m.remove(SETTLED_SESSION_KEY);
        }
    })
    .await;
}

/// The line a worker ends its final message with when every part of its goal
/// is already met in the code (`NO_CHANGE_NEEDED: <evidence>`).
pub(super) const NO_CHANGE_MARKER: &str = "NO_CHANGE_NEEDED";

/// The brief's no-change rule, in product runs only
/// ([`acceptance_wiring::no_change_verification_active`]). It follows the task
/// text, which stays first and byte-for-byte, and comes before any retry
/// section, so the brief's prefix is the same on every attempt. A benchmark
/// brief never carries it.
pub(super) const NO_CHANGE_BRIEF: &str = "\n\nIf, after investigating, you find that EVERY \
part of this goal is already met in the code, make no edits and no commits, and end your final \
message with exactly one line:\nNO_CHANGE_NEEDED: <evidence: for each part of the goal, the \
file:line that already meets it>\nAn independent reviewer checks that claim against the code \
before the goal is closed. If only some parts are met, implement the rest as usual and do not \
write that line. Never make an unrelated or cosmetic edit just to have a change to submit.";

/// Longest evidence text kept from a no-change claim.
pub(super) const NO_CHANGE_EVIDENCE_MAX_CHARS: usize = 2_000;

/// Most file:line citations of a no-change claim the reviewer is shown.
pub(super) const NO_CHANGE_MAX_CITATIONS: usize = 12;

/// Lines of context around a cited line in the reviewer's excerpt.
const NO_CHANGE_EXCERPT_CONTEXT: u32 = 6;

/// Most lines of one excerpt.
const NO_CHANGE_EXCERPT_MAX_LINES: u32 = 40;

/// Longest excerpt line kept.
const NO_CHANGE_EXCERPT_LINE_MAX_CHARS: usize = 300;

/// Longest cited range (lines) read as one excerpt.
const NO_CHANGE_CITATION_MAX_SPAN: u32 = 200;

/// A worker's `NO_CHANGE_NEEDED` claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NoChangeClaim {
    /// The text after the marker, with any lines that follow it, capped at
    /// [`NO_CHANGE_EVIDENCE_MAX_CHARS`]. Empty when the line cited nothing.
    pub evidence: String,
    /// The file:line citations in `evidence`, in order, without repeats, at
    /// most [`NO_CHANGE_MAX_CITATIONS`].
    pub citations: Vec<Citation>,
}

/// One `path:line` (or `path:start-end`) citation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Citation {
    pub path: String,
    pub start: u32,
    pub end: u32,
}

impl Citation {
    pub(super) fn label(&self) -> String {
        if self.end > self.start {
            format!("{}:{}-{}", self.path, self.start, self.end)
        } else {
            format!("{}:{}", self.path, self.start)
        }
    }
}

/// Characters a marker line may be decorated with (markdown emphasis, code,
/// quote and list marks).
fn is_decoration(c: char) -> bool {
    matches!(c, '*' | '`' | '_' | '>' | '#' | '-' | '•') || c.is_whitespace()
}

/// The evidence after a marker on one line, when the line is a marker line:
/// optional decoration, [`NO_CHANGE_MARKER`], optional decoration, a
/// separator (`:` or a dash), then the evidence. Pure.
fn marker_rest(line: &str) -> Option<&str> {
    let rest = line
        .trim_start_matches(is_decoration)
        .strip_prefix(NO_CHANGE_MARKER)?;
    let rest = rest.trim_start_matches(['*', '`', '_', ' ']);
    let mut chars = rest.chars();
    match chars.next() {
        Some(':' | '-' | '—' | '–') => {}
        None => return Some(""),
        Some(_) => return None,
    }
    Some(chars.as_str().trim_start_matches(is_decoration).trim_end())
}

/// Pure: the no-change claim in a worker's final message: the LAST line that
/// starts (after decoration) with `NO_CHANGE_NEEDED` and a separator. The
/// evidence is the rest of that line plus the lines after it (a worker may
/// list one citation per line), without closing code fences. `None` when no
/// line carries the marker.
pub(super) fn parse_no_change_claim(message: &str) -> Option<NoChangeClaim> {
    let lines: Vec<&str> = message.lines().collect();
    let (index, rest) = lines
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, line)| marker_rest(line).map(|rest| (i, rest)))?;
    let mut parts: Vec<&str> = vec![rest];
    parts.extend(
        lines
            .iter()
            .skip(index + 1)
            .map(|line| line.trim_end())
            .filter(|line| line.trim() != "```"),
    );
    let joined = parts.join("\n");
    let evidence: String = joined
        .trim()
        .trim_end_matches(|c: char| matches!(c, '*' | '`' | '_') || c.is_whitespace())
        .chars()
        .take(NO_CHANGE_EVIDENCE_MAX_CHARS)
        .collect();
    let citations = citations_in(&evidence);
    Some(NoChangeClaim {
        evidence,
        citations,
    })
}

/// Pure: the `path:line`, `path:start-end`, `path:line:col`, `path#Lline`
/// citations in `text`, in order, without repeats, at most
/// [`NO_CHANGE_MAX_CITATIONS`]. A path needs a `.` or a `/`; a URL is not one.
pub(super) fn citations_in(text: &str) -> Vec<Citation> {
    let mut out: Vec<Citation> = Vec::new();
    let tokens = text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | '`' | '*'
            )
    });
    for token in tokens {
        // Trailing sentence punctuation only: a leading `./` is part of the path.
        let token = token.trim_matches('|').trim_end_matches(['.', ':']);
        if token.contains("://") {
            continue;
        }
        let Some(citation) = citation_from_token(token) else {
            continue;
        };
        if !out.contains(&citation) {
            out.push(citation);
        }
        if out.len() >= NO_CHANGE_MAX_CITATIONS {
            break;
        }
    }
    out
}

/// One token as a citation, or `None`. Pure.
fn citation_from_token(token: &str) -> Option<Citation> {
    let (path, lines) = match token.split_once("#L") {
        Some((path, lines)) => (path, lines),
        None => {
            let (path, rest) = token.split_once(':')?;
            // `path:line:col` keeps the line.
            (path, rest.split(':').next().unwrap_or(rest))
        }
    };
    let path = path.trim();
    if path.is_empty() || !(path.contains('.') || path.contains('/')) {
        return None;
    }
    let number = |text: &str| -> Option<u32> {
        let text = text.trim().trim_start_matches('L');
        (!text.is_empty() && text.chars().all(|c| c.is_ascii_digit()))
            .then(|| text.parse::<u32>().ok())
            .flatten()
            .filter(|n| *n > 0)
    };
    let (start, end) = match lines.split_once(['-', '–']) {
        Some((from, to)) => {
            let start = number(from)?;
            let end = number(to).unwrap_or(start).max(start);
            (
                start,
                end.min(start.saturating_add(NO_CHANGE_CITATION_MAX_SPAN)),
            )
        }
        None => {
            let start = number(lines)?;
            (start, start)
        }
    };
    Some(Citation {
        path: path.to_string(),
        start,
        end,
    })
}

/// Pure: a cited path as a repository-relative path at the reviewed commit,
/// or `None` when it cannot be one (outside the worktree, `..`, empty). An
/// absolute path inside `worktree` is made relative to it.
pub(super) fn repo_relative_citation_path(
    path: &str,
    worktree: &std::path::Path,
) -> Option<String> {
    let candidate = std::path::Path::new(path);
    let relative = if candidate.is_absolute() {
        candidate.strip_prefix(worktree).ok()?.to_path_buf()
    } else {
        candidate.to_path_buf()
    };
    let mut parts: Vec<String> = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part.to_str()?.to_string()),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Pure: the reviewer's excerpt of one citation from the file's content at the
/// reviewed commit (`None`: the path does not exist there).
pub(super) fn citation_excerpt(citation: &Citation, content: Option<&str>) -> String {
    let label = citation.label();
    let Some(content) = content else {
        return format!("--- {label}: no such file at the reviewed commit");
    };
    let lines: Vec<&str> = content.lines().collect();
    let total = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    if citation.start > total {
        return format!("--- {label}: the file has only {total} line(s) at the reviewed commit");
    }
    let from = citation
        .start
        .saturating_sub(NO_CHANGE_EXCERPT_CONTEXT)
        .max(1);
    let to = citation
        .end
        .min(total)
        .saturating_add(NO_CHANGE_EXCERPT_CONTEXT)
        .min(total)
        .min(from.saturating_add(NO_CHANGE_EXCERPT_MAX_LINES - 1));
    let mut out = format!("--- {label} (lines {from}-{to} of {total})");
    for number in from..=to {
        let text = lines
            .get(usize::try_from(number - 1).unwrap_or(usize::MAX))
            .copied()
            .unwrap_or("");
        let text: String = if text.chars().count() > NO_CHANGE_EXCERPT_LINE_MAX_CHARS {
            let cut: String = text
                .chars()
                .take(NO_CHANGE_EXCERPT_LINE_MAX_CHARS)
                .collect();
            format!("{cut}…")
        } else {
            text.to_string()
        };
        out.push_str(&format!("\n{number:>5} | {text}"));
    }
    out
}

pub(super) fn brief(card: &cards::Card) -> String {
    let auto_land = headless_dispatch_policy_config().is_some_and(|c| c.auto_land);
    brief_with(
        card,
        acceptance_wiring::no_change_verification_active(auto_land),
    )
}

/// [`brief`] with the no-change rule's switch explicit.
pub(super) fn brief_with(card: &cards::Card, no_change_rule: bool) -> String {
    let issue =
        goal_task_contract_text(&card.metadata_json).unwrap_or_else(|| card.description.clone());
    let issue = if no_change_rule {
        format!("{issue}{NO_CHANGE_BRIEF}")
    } else {
        issue
    };
    let kind = card
        .metadata_json
        .pointer("/single_owner_execution_failure/kind")
        .and_then(serde_json::Value::as_str);
    match card
        .metadata_json
        .pointer("/single_owner_execution_failure/summary")
        .and_then(serde_json::Value::as_str)
    {
        Some(summary) if kind == Some(REVIEW_REPAIR_KIND) => format!(
            "{issue}\n\nThe independent review of your previous attempt did not approve it: it \
             found the problems below. Check each finding against the full files, not only the \
             diff. Fix every finding \
             that holds; if a finding is wrong, leave that code as it is and say why, with the \
             evidence, in your final message. Then verify and commit as before.\n\nReview \
             findings:\n{summary}"
        ),
        Some(summary) => format!("{issue}\n\nPrevious attempt execution evidence:\n{summary}"),
        None => issue,
    }
}

pub(super) fn execution_facts(
    acceptance: &super::super::acceptance_landing::CandidateAcceptance,
) -> Vec<String> {
    acceptance
        .facts
        .iter()
        .filter(|(_, status, _)| status == "fail")
        .map(|(check, _, reason)| format!("{check}: {reason}"))
        .collect()
}

/// Create one goal directly from the immutable launch contract; no planner or
/// coordinator model is involved. Dispatch uses the existing host claim.
pub async fn dispatch(
    session_manager: Arc<crate::session::SessionManager>,
    session_id: &str,
    prompt: &str,
) -> Result<(), String> {
    if pipeline_mode() != PipelineMode::SingleOwner {
        return Err("single-owner dispatch requires the single_owner pipeline".into());
    }
    let message = crate::conversation::message::Message::user().with_text(prompt);
    let prior = session_manager
        .get_session(session_id, false)
        .await
        .map_err(|e| e.to_string())?;
    if crate::session::budget_task_id(&prior.extension_data).is_none() {
        session_manager
            .begin_budget_task_with_contract(session_id, &message)
            .await
            .map_err(|e| e.to_string())?;
    }
    session_manager
        .add_message(session_id, &message)
        .await
        .map_err(|e| e.to_string())?;
    let session = session_manager
        .get_session(session_id, true)
        .await
        .map_err(|e| e.to_string())?;
    let contract = roadmap_task_contract(&session, prompt, true)?;
    let issue = contract
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or("original issue text is missing")?;
    let pool = session_manager
        .pool_clone()
        .await
        .map_err(|e| e.to_string())?;
    let (project, _) = resolve_decompose_project(&pool, Some(&session.working_dir), None).await?;
    let policy = current_headless_dispatch_policy(&session_manager)
        .await
        .ok_or("single-owner dispatch requires a headless dispatch policy")?;
    if let Some(root) = project.root_path.as_deref() {
        let _ =
            goal_engine::ensure_headless_git_baseline(std::path::Path::new(root), session_id).await;
    }
    let budget_task_id =
        durable_dispatch_budget_task_id(&session_manager, &serde_json::json!({}), Some(session_id))
            .await?;
    let card = cards::create_card(
        &pool,
        cards::CreateCard {
            project_id: project.id,
            title: "Resolve the original issue".into(),
            description: Some(issue.to_string()),
            card_type: Some("goal".into()),
            column_id: None,
            created_by: Some("henry".into()),
            metadata_json: Some(serde_json::json!({
                "pipeline_mode": "single_owner",
                "original_task_contract": contract,
                "created_by_session_id": session_id,
                "budget_task_id": budget_task_id,
                "attempt_count": 0,
                "depends_on": [],
                "expects_change": true,
            })),
        },
    )
    .await?;
    goal_transition::advance_goal_checked(
        &pool,
        &card.id,
        GoalAction::Ready,
        decisions::ACTOR_SYSTEM,
        None,
        TransitionEffects::default(),
    )
    .await
    .map_err(String::from)?;
    let context = PlatformExtensionContext {
        extension_manager: None,
        session: Some(Arc::new(session)),
        session_manager,
    };
    dispatch_goal_fn(&context, &ProbeCache::new(), &card.id, None, Some(&policy)).await?;
    Ok(())
}

pub(super) async fn fail_attempt(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    failure: Failure,
    facts: &[String],
) -> Result<(), String> {
    let configured = crate::cost_router::worker_escalation::escalation_worker().is_some();
    let room = acceptance_wiring::redispatch_room_diagnostic(pool, card).await;
    settle_failure_with_diagnostic(pool, card, failure, facts, configured, room).await
}

/// Keep the existing transition tests' boolean admission input.
#[cfg(test)]
pub(super) async fn settle_failure(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    failure: Failure,
    facts: &[String],
    configured: bool,
    room: bool,
) -> Result<(), String> {
    let room = if room {
        Ok(())
    } else {
        Err(acceptance_wiring::RedispatchRefusal {
            gate: "test_refusal",
            reason: "test supplied no redispatch room".to_string(),
        })
    };
    settle_failure_with_diagnostic(pool, card, failure, facts, configured, room).await
}

/// Record the room check independently from the other repair/escalation
/// eligibility checks. Passing this check alone does not grant a dispatch.
fn record_redispatch_room(
    evidence: &mut serde_json::Value,
    step: &mut super::super::step_journal::StepRecord,
    room: &Result<(), acceptance_wiring::RedispatchRefusal>,
) {
    let (gate, reason) = match room {
        Ok(()) => ("allowed", None),
        Err(refusal) => (refusal.gate, Some(refusal.reason.as_str())),
    };
    evidence["redispatch_room"] = serde_json::json!({
        "allowed": room.is_ok(), "gate": gate, "reason": reason,
    });
    step.outcome
        .reasons
        .insert("redispatch_gate".into(), gate.into());
    if let Some(reason) = reason {
        step.outcome
            .reasons
            .insert("redispatch_refusal".into(), reason.into());
    }
}

async fn settle_failure_with_diagnostic(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    failure: Failure,
    facts: &[String],
    configured: bool,
    room: Result<(), acceptance_wiring::RedispatchRefusal>,
) -> Result<(), String> {
    // These are filter facts, never a worker's prose; reviewer findings only
    // for the review repair round (concrete REQUEST_CHANGES findings) and for
    // a no-diff attempt whose `NO_CHANGE_NEEDED` claim the review did not
    // confirm (what the reviewer found missing).
    if facts.is_empty() {
        return Err(
            "single_owner: no execution failure was recorded; escalation is not justified".into(),
        );
    }
    let summary: String = facts.join("\n").chars().take(2400).collect();
    let mut evidence = serde_json::json!({"kind": failure.key(), "summary": summary});
    let mut meta = card.metadata_json.clone();
    meta[FAILURE_KEY] = evidence.clone();
    let repair = failure == Failure::ReviewRequestedChanges;
    let available = if repair {
        repair_available(&card.metadata_json) && room.is_ok()
    } else {
        escalation_reason(&meta).is_some() && configured && room.is_ok()
    };
    // G1: retain the admission gate separately from the failure kind so
    // analysts can distinguish token/wall/attempt/dispatch refusals.
    let mut step = super::super::step_journal::StepRecord::new(
        super::super::step_journal::StepType::Escalate,
        if available {
            super::super::step_journal::StepOutcome::Triggered
        } else {
            super::super::step_journal::StepOutcome::NotTriggered
        },
    )
    .with_goal(&card.id)
    .with_role("single_owner")
    .with_detail(failure.key());
    record_redispatch_room(&mut evidence, &mut step, &room);
    let mut patch = vec![(FAILURE_KEY, evidence.clone())];
    if repair && available {
        patch.push((REVIEW_REPAIR_KEY, serde_json::json!({"round": 1})));
    }
    super::super::step_journal::record(step);
    if available {
        let column = cards::get_column(pool, &card.column_id).await?;
        if column.as_ref().and_then(|c| c.state_binding.as_deref()) == Some("review") {
            return goal_transition::return_to_ready(
                pool,
                &card.id,
                decisions::ACTOR_HEADLESS_POLICY,
                &summary,
                None,
                serde_json::Map::from_iter(patch.into_iter().map(|(k, v)| (k.to_string(), v))),
            )
            .await
            .map_err(String::from);
        }
        goal_transition::requeue_goal_with_meta(
            pool,
            &card.id,
            decisions::ACTOR_SYSTEM,
            current_attempt_count(&meta),
            &summary,
            &patch,
            false,
        )
        .await
        .map_err(String::from)
    } else {
        cards::merge_card_metadata(
            pool,
            &card.id,
            serde_json::json!({FAILURE_KEY: evidence}),
            false,
        )
        .await?;
        goal_transition::park_goal(
            pool,
            &card.id,
            decisions::ACTOR_SYSTEM,
            &format!(
                "single_owner: no escalation remains or its budget/worker is unavailable; {summary}"
            ),
        )
        .await
        .map_err(String::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redispatch_diagnostic_retains_gate_and_reason_without_changing_outcome() {
        use crate::agents::platform_extensions::step_journal::{StepOutcome, StepRecord, StepType};
        for (gate, reason) in [
            (
                "attempt_cap_exhausted",
                "the goal budget is exhausted: attempt cap exhausted (2/2 attempts)",
            ),
            (
                "token_budget_exhausted",
                "the goal budget is exhausted: token budget exhausted (100/100 tokens)",
            ),
            (
                "wallclock_cap_exhausted",
                "the goal budget is exhausted: wallclock cap exhausted (60s elapsed of 60s)",
            ),
            (
                "continuation_wall_room",
                "30s of wall budget left, but another attempt needs about 120s",
            ),
            (
                "dispatch_allowance",
                "no dispatch would be left to spare after this one",
            ),
        ] {
            let room = Err(acceptance_wiring::RedispatchRefusal {
                gate,
                reason: reason.to_string(),
            });
            let mut evidence = serde_json::json!({
                "kind": REVIEW_REPAIR_KIND, "summary": "supported finding",
            });
            let mut step = StepRecord::new(StepType::Escalate, StepOutcome::NotTriggered)
                .with_detail(REVIEW_REPAIR_KIND);
            record_redispatch_room(&mut evidence, &mut step, &room);
            let serialized = serde_json::to_value(&step).unwrap();
            assert_eq!(serialized["outcome"]["redispatch_gate"], gate);
            assert_eq!(serialized["outcome"]["redispatch_refusal"], reason);
            assert_eq!(serialized["outcome"]["behavior"], "not_triggered");
            assert_eq!(serialized["outcome"]["behavior_detail"], REVIEW_REPAIR_KIND);
            assert_eq!(evidence["redispatch_room"]["allowed"], false);
            assert_eq!(evidence["redispatch_room"]["reason"], reason);
            assert_eq!(evidence["kind"], REVIEW_REPAIR_KIND);
            assert_eq!(evidence["summary"], "supported finding");
        }
        // Room alone does not decide eligibility: preserve either result
        // (e.g. a repair already spent stays not triggered despite room).
        for outcome in [StepOutcome::Triggered, StepOutcome::NotTriggered] {
            let mut evidence = serde_json::json!({"kind": REVIEW_REPAIR_KIND});
            let mut step = StepRecord::new(StepType::Escalate, outcome);
            let before = step.outcome.behavior;
            record_redispatch_room(&mut evidence, &mut step, &Ok(()));
            assert_eq!(step.outcome.behavior, before);
            assert_eq!(evidence["redispatch_room"]["allowed"], true);
            assert_eq!(evidence["redispatch_room"]["gate"], "allowed");
            assert!(evidence["redispatch_room"]["reason"].is_null());
            assert!(!step.outcome.reasons.contains_key("redispatch_refusal"));
        }
    }

    #[test]
    fn only_the_execution_escalation_needs_the_escalation_worker() {
        let initial = serde_json::json!({"single_owner_attempts": 0});
        assert!(!needs_escalation_worker(&initial));
        let repair = serde_json::json!({
            "single_owner_attempts": 1,
            FAILURE_KEY: {"kind": REVIEW_REPAIR_KIND, "summary": "- [SPEC] x"},
            REVIEW_REPAIR_KEY: {"round": 1},
        });
        assert!(
            !needs_escalation_worker(&repair),
            "the review repair round reruns the same worker"
        );
        assert!(may_dispatch(&repair, false));
        let escalation = serde_json::json!({
            "single_owner_attempts": 1,
            FAILURE_KEY: {"kind": "no_candidate_diff", "summary": "x"},
        });
        assert!(needs_escalation_worker(&escalation));
        let after_repair = serde_json::json!({
            "single_owner_attempts": 2,
            FAILURE_KEY: {"kind": REVIEW_REPAIR_KIND, "summary": "- [SPEC] x"},
            REVIEW_REPAIR_KEY: {"round": 1},
        });
        assert!(needs_escalation_worker(&after_repair));
        assert!(!may_dispatch(&after_repair, true), "one extra attempt only");
    }

    #[test]
    fn mode_requires_the_exact_opt_in() {
        assert_eq!(
            PipelineMode::from_text(Some("single_owner")),
            PipelineMode::SingleOwner
        );
        for text in [
            None,
            Some(""),
            Some("default"),
            Some("SINGLE_OWNER"),
            Some(" single_owner "),
        ] {
            assert_eq!(PipelineMode::from_text(text), PipelineMode::Default);
        }
    }

    #[tokio::test]
    async fn single_owner_never_invokes_coordinator() {
        let result = PipelineMode::SingleOwner
            .run(
                || async { 1 },
                || async {
                    panic!("coordinator LLM invoked");
                },
            )
            .await;
        assert_eq!(result, 1);
        assert_eq!(
            PipelineMode::Default
                .run(|| async { panic!("host invoked") }, || async { 2 })
                .await,
            2
        );
    }

    #[test]
    fn escalation_only_once_for_execution_failure() {
        for kind in [
            "no_candidate_diff",
            "failed_execution_checks",
            "unverified_not_landable",
        ] {
            let mut meta = serde_json::json!({"attempt_count": 1,
                FAILURE_KEY: {"kind": kind}});
            assert_eq!(escalation_reason(&meta), Some(kind));
            meta["worker_escalated"] = serde_json::json!({"session": "second"});
            assert_eq!(escalation_reason(&meta), None);
            meta["worker_escalated"] = serde_json::Value::Null;
            meta["attempt_count"] = serde_json::json!(2);
            assert_eq!(escalation_reason(&meta), None);
        }
        for kind in [
            "pass",
            "unverified",
            "low_score",
            "review_requested_changes",
        ] {
            assert_eq!(
                escalation_reason(&serde_json::json!({"attempt_count": 1,
                FAILURE_KEY: {"kind": kind}})),
                None
            );
        }
        assert_eq!(
            escalation_reason(&serde_json::json!({"attempt_count": 1})),
            None
        );
        assert_eq!(
            escalation_reason(&serde_json::json!({"attempt_count": 0,
            "single_owner_attempts": 1, FAILURE_KEY: {"kind": "no_candidate_diff"}})),
            Some("no_candidate_diff"),
            "a refunded budget count does not erase the first worker"
        );
        assert_eq!(
            escalation_reason(&serde_json::json!({"attempt_count": 1,
            "single_owner_attempts": 2, FAILURE_KEY: {"kind": "no_candidate_diff"}})),
            None
        );
    }

    // ── Step 2 (2026-11-08): the review repair round ─────────────────────

    #[test]
    fn only_a_concrete_request_for_changes_on_the_first_attempt_earns_the_repair_round() {
        use super::super::super::acceptance_landing::{CandidateAcceptance, WithholdReason};
        let first = serde_json::json!({"single_owner_attempts": 1});
        let rejected = CandidateAcceptance {
            score: Some(0.0),
            findings: vec!["[SPEC] the fourth post has no summary table".into()],
            ..Default::default()
        };
        let (failure, facts) = withheld_failure(
            &rejected,
            WithholdReason::ReviewedBelowBar,
            &first,
            "withheld",
        );
        assert_eq!(failure, Failure::ReviewRequestedChanges);
        assert_eq!(facts, vec!["- [SPEC] the fourth post has no summary table"]);

        // An UNCERTAIN's findings earn the round only when the host checked
        // them (step 2c); unchecked doubts do not.
        let uncertain = CandidateAcceptance {
            score: Some(0.5),
            ..rejected.clone()
        };
        let checked_uncertain = CandidateAcceptance {
            findings_checked: true,
            ..uncertain.clone()
        };
        let (failure, facts) = withheld_failure(
            &checked_uncertain,
            WithholdReason::ReviewedBelowBar,
            &first,
            "withheld",
        );
        assert_eq!(failure, Failure::ReviewRequestedChanges);
        assert_eq!(facts, vec!["- [SPEC] the fourth post has no summary table"]);
        let unchecked_but_flagged_empty = CandidateAcceptance {
            findings: vec![],
            ..checked_uncertain.clone()
        };
        assert_eq!(
            withheld_failure(
                &unchecked_but_flagged_empty,
                WithholdReason::ReviewedBelowBar,
                &first,
                "withheld"
            )
            .0,
            Failure::UnverifiedNotLandable
        );
        let no_findings = CandidateAcceptance {
            findings: vec![],
            ..rejected.clone()
        };
        let repaired =
            serde_json::json!({"single_owner_attempts": 1, REVIEW_REPAIR_KEY: {"round": 1}});
        let second = serde_json::json!({"single_owner_attempts": 2});
        for (acceptance, why, meta) in [
            (&uncertain, WithholdReason::ReviewedBelowBar, &first),
            (&no_findings, WithholdReason::ReviewedBelowBar, &first),
            (&rejected, WithholdReason::NotReviewed, &first),
            (&rejected, WithholdReason::ReviewedBelowBar, &repaired),
            (&rejected, WithholdReason::ReviewedBelowBar, &second),
        ] {
            let (failure, facts) = withheld_failure(acceptance, why, meta, "withheld");
            assert_eq!(failure, Failure::UnverifiedNotLandable, "{meta}");
            assert_eq!(facts, vec!["withheld"]);
        }
    }

    // ── No-change verification (2026-11-09) ──────────────────────────────

    fn labels(claim: &NoChangeClaim) -> Vec<String> {
        claim.citations.iter().map(Citation::label).collect()
    }

    #[test]
    fn the_no_change_marker_is_read_with_its_citations() {
        let message = "I checked the route, the page and the links.\n\n\
                       NO_CHANGE_NEEDED: the /compare route at src/App.tsx:42, the h1 at \
                       `src/pages/Compare.tsx:15-18`, the meta (src/Seo.tsx:L9); links in \
                       content/blog/a.md:120.";
        let claim = parse_no_change_claim(message).expect("claim");
        assert!(
            claim
                .evidence
                .starts_with("the /compare route at src/App.tsx:42"),
            "{}",
            claim.evidence
        );
        assert_eq!(
            labels(&claim),
            vec![
                "src/App.tsx:42",
                "src/pages/Compare.tsx:15-18",
                "src/Seo.tsx:9",
                "content/blog/a.md:120",
            ]
        );

        // Decorated, with the evidence on the lines that follow; the last
        // marker line wins over a quoted one earlier.
        let message = "The brief says to end with `NO_CHANGE_NEEDED: <evidence>`.\n\
                       **NO_CHANGE_NEEDED:** every part exists:\n\
                       - page: ./src/Compare.tsx:3\n\
                       - links: src/blog.ts#L10-L12, src/blog.ts#L10-L12\n\
                       ```";
        let claim = parse_no_change_claim(message).expect("claim");
        assert!(
            claim.evidence.starts_with("every part exists:"),
            "{claim:?}"
        );
        assert!(!claim.evidence.contains("```"), "{claim:?}");
        assert_eq!(
            labels(&claim),
            vec!["./src/Compare.tsx:3", "src/blog.ts:10-12"]
        );
        let dashed = parse_no_change_claim("- NO_CHANGE_NEEDED — ✓ src/a.rs:1 ✓").unwrap();
        assert_eq!(labels(&dashed), vec!["src/a.rs:1"]);
        let column = parse_no_change_claim("NO_CHANGE_NEEDED: src/a.ts:12:5").unwrap();
        assert_eq!(labels(&column), vec!["src/a.ts:12"]);
    }

    #[test]
    fn only_a_line_that_starts_with_the_marker_is_a_claim() {
        for message in [
            "",
            "Done. Files changed: src/a.rs:1",
            "I considered NO_CHANGE_NEEDED: but the links are missing",
            "NO_CHANGE_NEEDED_LATER: src/a.rs:1",
            "no_change_needed: src/a.rs:1",
        ] {
            assert_eq!(parse_no_change_claim(message), None, "{message}");
        }
        // A marker with no evidence, or none that cites a file:line.
        let bare = parse_no_change_claim("NO_CHANGE_NEEDED:").unwrap();
        assert!(bare.evidence.is_empty() && bare.citations.is_empty());
        let uncited = parse_no_change_claim(
            "NO_CHANGE_NEEDED: see https://example.com:443/x.html, localhost:3000, at 10:30, \
             and file:line",
        )
        .unwrap();
        assert!(uncited.citations.is_empty(), "{uncited:?}");
    }

    #[test]
    fn a_no_change_claim_is_capped_without_splitting_characters() {
        let long = format!("NO_CHANGE_NEEDED: src/a.rs:1 {}", "é✓".repeat(3_000));
        let claim = parse_no_change_claim(&long).unwrap();
        assert_eq!(claim.evidence.chars().count(), NO_CHANGE_EVIDENCE_MAX_CHARS);
        let many: String = (1..=40).map(|n| format!(" src/f{n}.rs:{n}")).collect();
        let claim = parse_no_change_claim(&format!("NO_CHANGE_NEEDED:{many}")).unwrap();
        assert_eq!(claim.citations.len(), NO_CHANGE_MAX_CITATIONS);
        // A huge range is clamped; a zero line is no citation.
        let wide = parse_no_change_claim("NO_CHANGE_NEEDED: a.rs:5-99999 b.rs:0").unwrap();
        assert_eq!(labels(&wide), vec!["a.rs:5-205"]);
    }

    #[test]
    fn cited_paths_stay_inside_the_repository() {
        let wt = std::path::Path::new("/work/.permagent-goal-worktrees/run-1");
        assert_eq!(
            repo_relative_citation_path("src/a.rs", wt).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(
            repo_relative_citation_path("./src/a.rs", wt).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(
            repo_relative_citation_path("/work/.permagent-goal-worktrees/run-1/src/a.rs", wt)
                .as_deref(),
            Some("src/a.rs")
        );
        for outside in ["/etc/passwd", "../x.rs", "src/../../x.rs", "", "."] {
            assert_eq!(repo_relative_citation_path(outside, wt), None, "{outside}");
        }
    }

    #[test]
    fn the_reviewer_excerpt_shows_the_cited_lines_from_the_commit() {
        let content: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let cite = |start, end| Citation {
            path: "src/a.rs".into(),
            start,
            end,
        };
        let excerpt = citation_excerpt(&cite(10, 10), Some(&content));
        assert!(
            excerpt.starts_with("--- src/a.rs:10 (lines 4-16 of 30)"),
            "{excerpt}"
        );
        assert!(excerpt.contains("\n   10 | line 10"), "{excerpt}");
        assert!(!excerpt.contains("line 17"), "{excerpt}");
        let edge = citation_excerpt(&cite(1, 2), Some(&content));
        assert!(edge.contains("(lines 1-8 of 30)"), "{edge}");
        assert!(citation_excerpt(&cite(31, 31), Some(&content)).contains("only 30 line(s)"));
        assert!(citation_excerpt(&cite(1, 1), None).contains("no such file"));
        let wide = citation_excerpt(&cite(1, 200), Some(&content));
        assert!(wide.contains("(lines 1-30 of 30)"), "{wide}");
        let long_line = format!("{}\n", "ü".repeat(1_000));
        let cut = citation_excerpt(&cite(1, 1), Some(&long_line));
        assert!(cut.ends_with('…'), "{cut}");
    }

    #[test]
    fn the_no_change_rule_follows_the_task_and_precedes_any_retry_section() {
        let mut card = cards::Card {
            id: "g".into(),
            project_id: "p".into(),
            card_type: "goal".into(),
            title: "t".into(),
            description: "Add a /compare page".into(),
            column_id: "c".into(),
            position: 0,
            created_by: "henry".into(),
            assigned_to: None,
            metadata_json: serde_json::json!({}),
            created_at: String::new(),
            updated_at: String::new(),
            archived_at: None,
        };
        assert_eq!(brief_with(&card, false), "Add a /compare page");
        let with_rule = brief_with(&card, true);
        assert_eq!(with_rule, format!("Add a /compare page{NO_CHANGE_BRIEF}"));
        assert!(NO_CHANGE_BRIEF.contains("NO_CHANGE_NEEDED: <evidence"));
        card.metadata_json[FAILURE_KEY] = serde_json::json!({
            "kind": "no_candidate_diff",
            "summary": "the reviewer did not confirm the goal is already met",
        });
        let retry = brief_with(&card, true);
        assert!(retry.starts_with(&with_rule), "{retry}");
        assert!(retry.ends_with("the reviewer did not confirm the goal is already met"));
    }

    #[test]
    fn the_review_repair_is_spent_once_requested_used_or_escalated_past() {
        // The first attempt still has its repair round.
        assert!(!review_repair_spent(
            &serde_json::json!({"single_owner_attempts": 1})
        ));
        // No attempt has run yet.
        assert!(!review_repair_spent(
            &serde_json::json!({"single_owner_attempts": 0})
        ));
        // Trial 8, GS-1: attempt 2 is the repair round itself.
        let repaired = serde_json::json!({
            "single_owner_attempts": 2,
            FAILURE_KEY: {"kind": REVIEW_REPAIR_KIND, "summary": "- [SPEC] x"},
            REVIEW_REPAIR_KEY: {"round": 1},
        });
        assert!(review_repair_spent(&repaired));
        // Requested but not yet dispatched.
        assert!(review_repair_spent(&serde_json::json!({
            "single_owner_attempts": 1,
            REVIEW_REPAIR_KEY: {"round": 1},
        })));
        // An execution escalation used the pipeline's one extra attempt.
        assert!(review_repair_spent(&serde_json::json!({
            "single_owner_attempts": 2,
            "worker_escalated": {"session": "second"},
        })));
    }

    #[test]
    fn a_pending_review_repair_may_dispatch_without_an_escalation_worker() {
        assert!(may_dispatch(
            &serde_json::json!({"single_owner_attempts": 0}),
            false
        ));
        let pending = serde_json::json!({
            "single_owner_attempts": 1,
            FAILURE_KEY: {"kind": REVIEW_REPAIR_KIND, "summary": "- [SPEC] x"},
            REVIEW_REPAIR_KEY: {"round": 1},
        });
        assert_eq!(repair_reason(&pending), Some(REVIEW_REPAIR_KIND));
        assert!(
            escalation_reason(&pending).is_none(),
            "the repair is not an escalation"
        );
        assert!(may_dispatch(&pending, false));
        let checks = serde_json::json!({
            "single_owner_attempts": 1,
            FAILURE_KEY: {"kind": "failed_execution_checks"},
        });
        assert!(
            !may_dispatch(&checks, false),
            "an escalation needs its worker"
        );
        assert!(may_dispatch(&checks, true));
        let done = serde_json::json!({
            "single_owner_attempts": 2,
            FAILURE_KEY: {"kind": REVIEW_REPAIR_KIND},
        });
        assert!(!may_dispatch(&done, true), "one extra attempt only");
    }
}
