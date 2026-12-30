//! Decision Inbox — the daemon's single channel for human/policy decisions.
//!
//! Every consequential goal-state change (and every Tier-1/Tier-2 action in
//! general) is gated on a row in the `decisions` table being answered by an
//! authorized actor. Answering mints a [`DecisionProof`] — a non-Copy,
//! non-Clone token with a private constructor (the SafeBrain compile-time
//! pattern, PR #277) that the goal-transition guard demands before executing
//! gated effects. No code outside this module can fabricate one.
//!
//! Every decision lifecycle event is appended to `decision_audit`, an
//! append-only (DB-trigger-enforced) hash-chained log.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Row, Sqlite};
use uuid::Uuid;

/// Maximum length of a decision headline (amendment A1).
pub const MAX_HEADLINE_CHARS: usize = 80;

/// Actors allowed to answer decisions (S5 attribution).
pub const ACTOR_JESSE: &str = "jesse";
pub const ACTOR_HENRY: &str = "henry-policy";
pub const ACTOR_SYSTEM: &str = "system";

/// Attribution for a `roadmap_create` choice decision that was answered
/// automatically because the calling session is an unattended
/// `GooseMode::Auto` launch, not a human (harness R1 repair,
/// HARNESS_LOOP_LOG.md "Lane M2 report" Defect 1). The coding-harness
/// recipe's own contract says "in unattended/auto mode, the operator's
/// launch is approval to call `create_roadmap` immediately" — but no human
/// exists in a headless session to answer the Decision Inbox item the
/// approval gate requires, so `create_roadmap` could never succeed there.
///
/// This actor is deliberately NOT in [`VALID_ACTORS`]: it must never be
/// usable through the general [`answer_decision`]/[`answer_decision_as_session`]
/// family (the chat `answer_decisions` tool, an HTTP principal, etc), only
/// through the single-purpose [`auto_approve_roadmap_launch`] below, which is
/// itself scoped to `roadmap_create` choice decisions only. The consumer of
/// this attribution (`materialize_roadmap_transaction_with_budget` in
/// `orchestrator.rs`) accepts it only when the session calling
/// `create_roadmap` is *itself* running `GooseMode::Auto` at that moment —
/// so a decision auto-answered inside one Auto session can never be replayed
/// or presented for consumption by an interactive Approve/Chat session.
pub const ACTOR_AUTO_LAUNCH: &str = "auto-mode-launch";

/// Attribution for a reservation/spend-authorization `choice` gate answered
/// automatically by an unattended headless `HeadlessDispatchPolicy` run
/// (harness R2 repair, Lane D1, from Lane F8 forensics 2026-09-10: fx01
/// stalled behind exactly this gate with no auto-answer path). Distinct from
/// [`ACTOR_AUTO_LAUNCH`] on purpose — a spend authorization is a materially
/// different kind of unattended decision than "launch the roadmap I already
/// approved by starting this session" (it moves real dollars, is answered
/// only after a fresh, self-contained budget check inside
/// [`auto_approve_reservation_gate`], and needs its own line in an audit
/// trail rather than being folded into the launch actor's).
///
/// Deliberately NOT in [`VALID_ACTORS`], same reasoning as
/// [`ACTOR_AUTO_LAUNCH`]: usable only through
/// [`auto_approve_reservation_gate`] or the bounded orchestrator escalation
/// policy, never through the general
/// [`answer_decision`]/[`answer_decision_as_session`] family.
pub const ACTOR_HEADLESS_POLICY: &str = "headless_policy";

/// Attribution for the audit-only `decision_audit` rows `orchestrator.rs`'s
/// `maybe_salvage_committed_work` writes for every outcome (attempted,
/// landed, or any skipped/refused/failed reason) — Lane R22c: an
/// offline analysis could not tell a salvage attempt happened at all when it
/// correctly declined (the breadcrumb was card metadata only, never the
/// audit log). Same shape as [`ACTOR_HEADLESS_POLICY`]: no real
/// `decisions.id` exists at most of these call sites, so a synthetic,
/// goal-scoped decision id stands in; this actor never answers a decision
/// through [`answer_decision`]/[`answer_decision_as_session`], only writes
/// audit rows directly, so it is deliberately NOT in [`VALID_ACTORS`].
pub const ACTOR_SALVAGE_POLICY: &str = "salvage_policy";

const VALID_ACTORS: &[&str] = &[ACTOR_JESSE, ACTOR_HENRY, ACTOR_SYSTEM];
// `edit` = approve-with-edits: an acceptance that ALSO carries a revised draft
// in `answer_input` (the original lives in `payload.draft`). The delta is
// captured as Brain training by `decision_inbox::learn` (edit-as-training).
const VALID_ANSWERS: &[&str] = &["approve", "reject", "choice", "input", "edit"];
const OUTBOX_ELIGIBLE_KINDS: &[&str] = &[
    "approve_review",
    "unblock",
    "choice",
    "risk_gate",
    "enrichment_proposal",
    "project_intel_proposal",
    "file_to_project",
    "automation_proposal",
    "model_upgrade",
    "config_change_proposal",
    "person_merge_proposal",
    "person_delete_proposal",
    "council_action",
    // D5: an approved regression writes a permagent-eval task, and that arm
    // lives in `decisions_effects::apply_decision_effect` — the route only
    // reaches it for outbox-eligible kinds.
    "regression_proposal",
];

/// Payload marker for the review-fail → debugger-dispatch proposal (a `choice`
/// decision filed by the verification gate; its effect arm keys on this).
pub const PROPOSAL_DEBUG_DISPATCH: &str = "debug_dispatch";

/// Payload marker for the verification approval ladder's Tier-2 card: a
/// model-authored `command_exit_zero` check whose command the gate refused to
/// run unattended. Filed as a `choice` so the three answers the user actually
/// has — approve once, approve and allowlist, deny — are the three options.
pub const PROPOSAL_CHECK_APPROVAL: &str = "check_approval";

/// Payload marker for a roadmap proposal. Unlike a model-supplied hash,
/// creation also requires this choice decision to be answered by the user.
pub const PROPOSAL_ROADMAP_CREATE: &str = "roadmap_create";

/// Option ids on a [`PROPOSAL_CHECK_APPROVAL`] choice. The effect arm keys on
/// these exact strings, so they are constants rather than literals scattered
/// across the filer and the applier.
pub const CHECK_APPROVAL_ONCE: &str = "approve-once";
pub const CHECK_APPROVAL_ALLOWLIST: &str = "approve-and-allowlist";
pub const CHECK_APPROVAL_DENY: &str = "deny";

/// Return the stable outbox claim key for a durable decision effect.
pub fn effect_outbox_claim_key(decision_id: &str, kind: &str) -> Option<String> {
    OUTBOX_ELIGIBLE_KINDS
        .contains(&kind)
        .then(|| format!("decision:{}:{}", decision_id, kind))
}

/// Atomically claim an inline effect. A false result means the drain worker
/// won the race and owns application.
pub async fn claim_effect_outbox(pool: &Pool<Sqlite>, claim_key: &str) -> Result<bool, String> {
    let result = sqlx::query(
        "UPDATE effect_outbox SET status = 'running',
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE claim_key = ? AND status = 'pending'",
    )
    .bind(claim_key)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() == 1)
}

/// Mark an inline decision effect as successfully applied.
pub async fn mark_effect_outbox_applied(
    pool: &Pool<Sqlite>,
    claim_key: &str,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE effect_outbox
         SET status = 'applied', last_error = NULL, attempts = attempts + 1,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE claim_key = ?",
    )
    .bind(claim_key)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Mark an inline decision effect as failed, preserving its error for retry.
pub async fn mark_effect_outbox_failed(
    pool: &Pool<Sqlite>,
    claim_key: &str,
    error: &str,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE effect_outbox
         SET status = CASE WHEN attempts + 1 >= max_attempts THEN 'dead' ELSE 'pending' END,
             last_error = ?, attempts = attempts + 1,
             next_attempt_at = strftime(
                 '%Y-%m-%dT%H:%M:%fZ', 'now',
                 '+' || MIN(3600, (1 << MIN(attempts, 12))) || ' seconds'
             ),
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE claim_key = ?",
    )
    .bind(error)
    .bind(claim_key)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ── Inbox-service process flag ──────────────────────────────────────────────

/// Whether THIS process serves the Decision Inbox answer path (the daemon's
/// `routes/decisions.rs` over the process-wide `AgentManager`).
///
/// Filing a `tool_approval` decision is only honest when answering it can
/// reach the parked waiter — and the answer path resolves agents through the
/// AgentManager of the process that serves the routes. A CLI session, an
/// example binary, or any other out-of-process population parks in a process
/// the answer path can never reach; a card filed from there is undeliverable
/// by construction (a zombie the user can "answer" to no effect). Those
/// populations keep their own answer surface (e.g. the CLI terminal prompt)
/// and must not file.
static PROCESS_SERVES_INBOX: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Mark this process as the one serving the Decision Inbox answer path.
/// Called exactly once by the daemon at `AppState` assembly (goose-server),
/// right where the decision routes and the shared `AgentManager` are wired.
///
/// Process-wide and irreversible. NEVER call this from `permagent` lib unit
/// tests: they share one test binary, and flipping the flag would poison the
/// flag-unset assertions (the CLI-population tests). Integration test binaries
/// (`tests/*.rs`) each get their own process and may set it freely.
pub fn mark_process_serves_inbox() {
    PROCESS_SERVES_INBOX.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// See [`mark_process_serves_inbox`]. Gates `tool_approval` decision filing.
pub fn process_serves_inbox() -> bool {
    PROCESS_SERVES_INBOX.load(std::sync::atomic::Ordering::Relaxed)
}

// ── Typed payloads (S2) ─────────────────────────────────────────────────────

/// Payload for `kind='approve_review'` — a goal finished work and awaits
/// approval to move Review → Complete.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveReviewPayload {
    /// sha256 of the evidence bundle shown to the approver.
    #[serde(default)]
    pub evidence_digest: Option<String>,
    /// Paths the worker's diff touched.
    #[serde(default)]
    pub diff_paths: Vec<String>,
    /// Result of the completion check, if one ran.
    #[serde(default)]
    pub completion_check: Option<String>,
    /// The coordinator session dispatching this goal under a headless Auto
    /// policy with landing switched on (harness loop, Lane V2 — the user's
    /// ruling, HARNESS_LOOP_LOG.md "JESSE RULING (2026-09-08 23:55): Tier-1
    /// landing → option 3"). Stamped only by `orchestrator::handle_goal_completion`
    /// when it files this decision under a headless auto-land policy; binds
    /// an eventual `ACTOR_AUTO_LAUNCH` answer to the exact session it was
    /// minted for, reusing R2's `RoadmapApprovalPayload::minting_session_id`
    /// binding rather than forking it. `#[serde(default)]` keeps every
    /// pre-existing `approve_review` payload (minted before this field
    /// existed) parseable; a human's `ACTOR_JESSE`/`ACTOR_HENRY` answer never
    /// reads this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minting_session_id: Option<String>,
}

/// Why a goal is blocked (`kind='unblock'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnblockReason {
    TokenBudget,
    AttemptCap,
    WallclockCap,
    #[default]
    Stuck,
    RefinementBudget,
}

/// The specific cause behind an [`UnblockReason`], recorded by the producer
/// that parked the goal (Decision Inbox redesign D2). `reason` says which
/// budget or guard tripped; `cause` says what actually happened, so the inbox
/// can explain it in plain language without parsing the technical `detail`.
/// Optional on the wire: every row minted before this field existed still
/// parses, and the read-time classifier falls back to `detail` for those.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnblockCause {
    /// One attempt hit the worker's own per-attempt time bound.
    AttemptTimeout,
    /// The goal's total wall-clock budget (anchored at `first_dispatched_at`)
    /// is spent, or too little of it is left for another attempt.
    WallBudget,
    /// A human rejected the work in review until the attempts ran out.
    ReviewRejected,
    /// The finished work was not allowed to land automatically.
    AutoLandRefused,
    /// The worker tried to commit something that looks like a secret.
    CredentialBlocked,
    /// The runaway-loop guard stopped a worker repeating itself.
    RunawayLoop,
    /// Review was held repeatedly because the work could not be verified.
    HeldRepeatedly,
    /// An independent reviewer did not confirm the work.
    ReviewerNotConfirmed,
    /// Finished work could not be merged onto the trunk automatically.
    MergeConflict,
    /// A spending limit or spend authorization stopped the goal.
    SpendBlocked,
    /// The goal stalled with no further progress after a gate.
    Stalled,
    /// The zero-progress circuit breaker stopped the goal: consecutive
    /// attempts changed nothing, and no stronger worker tier was left to try.
    NoProgress,
}

/// What the salvage-before-park pass found (D2), copied from the goal's
/// `salvage_receipt` when the park it explains carries that receipt's note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SalvageFacts {
    /// The receipt's stable outcome slug (e.g. `salvage_skipped_no_commits`).
    pub outcome: String,
    /// Commits past the dispatch baseline that have not landed, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits_past_baseline: Option<u64>,
    /// The worker's uncommitted changes were NOT checkpointed because the
    /// credential guard flagged them: they are still sitting in the kept
    /// worktree for a human. A park with this set never made "no changes",
    /// whatever `commits_past_baseline` says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncommitted_work_quarantined: bool,
}

/// Payload for `kind='unblock'` — a goal exhausted its budget and is parked.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnblockPayload {
    pub reason: UnblockReason,
    #[serde(default)]
    pub spent: Option<u64>,
    #[serde(default)]
    pub cap: Option<u64>,
    /// D2: the specific cause, when the producer knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<UnblockCause>,
    /// D2: structured salvage outcome, when a salvage pass ran before the park.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salvage: Option<SalvageFacts>,
}

/// The unblock wire contract accepts either the unchanged goal payload or the
/// scheduler payload. Keeping goal constructors intact avoids changing callers
/// that are unrelated to scheduler intervention.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UnblockContract {
    ScheduledJob(Box<ScheduledJobUnblockPayload>),
    Goal(UnblockPayload),
}

pub const AUTOMATION_RESUME_SCHEDULE: &str = "automation_resume_schedule";
pub const CONSECUTIVE_FAILURE_LIMIT: &str = "consecutive_failure_limit";
pub const AUTO_PAUSE_BODY: &str = "Scheduled runs are paused. Review the last error and failed runs, then resume when the cause is fixed. Resuming waits for the next scheduled run, or for Run Now if the job's only time has passed.";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum UnblockTarget {
    ScheduledJob { job_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduledJobUnblockPayload {
    pub target: UnblockTarget,
    pub reason: String,
    pub pause_episode_id: String,
    pub failure_count: u32,
    pub threshold: u32,
    pub last_error: String,
    pub failed_runs: Vec<crate::scheduler::FailedScheduleRun>,
    pub action_class: String,
    pub answers: Vec<ChoiceOption>,
    pub automation_label: String,
}

impl ScheduledJobUnblockPayload {
    pub fn validate(&self) -> Result<(), String> {
        let UnblockTarget::ScheduledJob { job_id } = &self.target;
        if job_id.is_empty()
            || self.pause_episode_id.is_empty()
            || self.reason != CONSECUTIVE_FAILURE_LIMIT
            || self.threshold != 3
            || self.failure_count < self.threshold
            || self.failed_runs.len() != 3
            || self.action_class != AUTOMATION_RESUME_SCHEDULE
            || self.answers.len() != 2
            || self.answers[0].id != "approve"
            || self.answers[0].label != "Resume schedule"
            || self.answers[1].id != "reject"
            || self.answers[1].label != "Keep paused"
            || self.automation_label != "Open automation"
        {
            return Err("invalid scheduled-job unblock contract".to_string());
        }
        Ok(())
    }
}

/// One selectable option in a `choice` decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChoiceOption {
    pub id: String,
    pub label: String,
}

/// Payload for `kind='choice'` — pick one of 2..=8 options.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChoicePayload {
    pub question: String,
    pub options: Vec<ChoiceOption>,
    #[serde(default)]
    pub default: Option<String>,
    /// Machine-readable marker linking this choice to a coded effect arm
    /// (e.g. [`PROPOSAL_DEBUG_DISPATCH`]). None for pure-record choices,
    /// whose answer is the whole outcome. Skipped when absent so existing
    /// choice payloads stay byte-identical on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    /// The command a [`PROPOSAL_CHECK_APPROVAL`] card is asking about. Typed
    /// rather than smuggled through `question`, so the effect arm never has to
    /// re-parse prose to learn what it is authorising. `#[serde(default)]` +
    /// skip-when-absent keeps every pre-existing choice payload parsing and
    /// byte-identical on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_approval: Option<CheckApprovalPayload>,
    /// The exact roadmap content a human is approving, when this choice is a
    /// roadmap creation gate. Kept optional so existing choice decisions stay
    /// wire-compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roadmap_approval: Option<RoadmapApprovalPayload>,
    /// R2 (harness loop, Lane D1): set only by
    /// `cost_router::budget::reservation_gate_decision_request`. Typed
    /// rather than smuggled through `detail`'s prose (same reasoning as
    /// [`CheckApprovalPayload`]'s own doc comment) — the headless
    /// auto-answer path (`auto_approve_reservation_gate`) needs the real
    /// settlement numbers to decide whether the request is still within
    /// budget, not a sentence written for a human to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_gate: Option<ReservationGatePayload>,
}

/// The settlement evidence behind one reservation/spend-authorization gate:
/// what was already settled, what is currently held by in-flight calls, what
/// this specific call is asking to reserve, and the GATE-band ceiling that
/// firing this decision crossed. `scope` is kept as a plain string
/// (`"task"`/`"session"`, [`crate::cost_router::budget::BudgetScope::word`]'s
/// output) rather than that enum type directly, so this module never has to
/// import a type from `cost_router` just to describe one field — `decisions`
/// stays the lower layer `cost_router::budget` already depends on.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReservationGatePayload {
    pub scope: String,
    pub settled_usd: f64,
    pub held_usd: f64,
    pub requested_usd: f64,
    pub ceiling_usd: f64,
    /// I1 (harness loop, 2026-09-10, from M10's forensics): the session that
    /// hit this gate directly, WITHOUT going through a goal card — set only
    /// for the coordinator's own provider calls (`goal_id(&session.
    /// extension_data)` is `None` for those; a dispatched worker's gate
    /// always carries a `goal_id` instead and leaves this `None`). Lets
    /// [`find_open_reservation_gate_decision_for_session`] dedupe a
    /// goal-less gate decision the same way [`find_open_decision_for_goal`]
    /// dedupes a goal-scoped one. `#[serde(default)]` + skip-when-absent
    /// keeps every pre-existing reservation-gate payload wire-compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requesting_session_id: Option<String>,
}

/// The Tier-2 card's subject: one command the approval ladder refused to run.
///
/// Everything here is a snapshot taken at filing time and shown to the
/// approver. The effect arm re-derives what it needs and never trusts a
/// snapshot to authorise a mutation — the same second-look contract
/// [`RepoTarget`] follows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckApprovalPayload {
    /// The exact command the check would have run. This is the thing being
    /// approved; it is shown verbatim.
    pub command: String,
    /// The directory it would have run in.
    pub cwd: String,
    /// The first token, when the lexer found one — what
    /// [`CHECK_APPROVAL_ALLOWLIST`] would add to the project allowlist. Absent
    /// for a command that could not be lexed, in which case allowlisting is not
    /// offered at all: there is nothing safe to add.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_token: Option<String>,
    /// Why the gate refused, in plain words.
    pub reason: String,
    /// The deny category that fired, if the refusal was a deny rather than
    /// unearned privilege.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<String>,
    /// The tier the classifier assigned.
    pub tier: String,
    /// Which project's ladder this decision updates.
    pub project_id: String,
    /// The `skills.id` this card is about, when it was filed by `skill_run`
    /// rather than a goal's completion check. Together with [`inputs_hash`]
    /// this is the exact (skill, inputs) pair the card names — the X-skill
    /// DAG's "bound to the exact (skill id, inputs hash)" requirement.
    /// `#[serde(default)]` + skip-when-absent keeps every pre-existing
    /// check_approval payload (filed by a goal's completion-check gate)
    /// parsing and byte-identical on the wire.
    ///
    /// [`inputs_hash`]: CheckApprovalPayload::inputs_hash
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// sha256 of the canonical `inputs` JSON `skill_run` was called with.
    /// Present iff `skill_id` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs_hash: Option<String>,
    /// Binds an approval to the skill manifest (including its verification
    /// commands), execution directory, project, inputs and calling session.
    /// Older, unbound skill approvals cannot authorize a new execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_action_digest: Option<String>,
    /// The session that minted this card, when it was filed by `skill_run`.
    /// Neither a human grant nor an auto-launch may cross sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minting_session_id: Option<String>,
}

pub(crate) fn valid_skill_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The exact roadmap content a human is being asked to approve. The hash is
/// compared with both the project proposal record and `create_roadmap`'s
/// parsed goals before any cards are created.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoadmapApprovalPayload {
    pub proposal_hash: String,
    /// The id of the session that minted this proposal (the session
    /// `decompose_roadmap` was called from). R2 repair (harness loop, Lane
    /// G3 finding 3): recorded unconditionally so an `ACTOR_AUTO_LAUNCH`
    /// answer can be bound to the exact session that minted it, not merely
    /// to "some session in `GooseMode::Auto`" — a second, unrelated Auto
    /// session in the same project must not be able to consume a proof it
    /// never asked for. `ACTOR_JESSE` answers ignore this field entirely: a
    /// human approval is not scoped to the decomposing session. `#[serde(default)]`
    /// keeps every pre-existing payload (minted before this field existed)
    /// parseable, with the effect that an old auto-launch proof is treated
    /// as unbound to any session and can never satisfy the new check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minting_session_id: Option<String>,
    /// The planner + worker routing receipt (D2, 2026-09-09 ruling): who
    /// planned this roadmap, why, and which model each other role currently
    /// routes to. Purely informational — no code path reads it back to
    /// authorise anything, so it rides on the same `#[serde(default)]` +
    /// skip-when-absent discipline as `minting_session_id` above. Harness
    /// loop Lane Z6 repair (M7 P0): `orchestrator.rs`'s roadmap-creation
    /// receipt (Lane Z3, D2) has embedded `planner`/`workers` in this exact
    /// object since `e88d23fd`, but this struct never declared them —
    /// `deny_unknown_fields` rejected every such payload as `kind='malformed'`
    /// before any goal card could be created, on 10/10 M7 fixtures. Adding
    /// them here (rather than dropping them from the call site) keeps the
    /// receipt on the record a human approver actually reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner: Option<PlannerReceipt>,
    /// Comma-separated `role=provider/model` routing for the non-planner
    /// workflow roles, same receipt and same reasoning as `planner` above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<String>,
}

/// Who planned a roadmap and why — the `planner` field of
/// [`RoadmapApprovalPayload`]. Mirrors the shape `orchestrator.rs`'s
/// roadmap-creation receipt builds; kept a plain `{model, reason}` struct
/// (not a reuse of `cost_router::PlannerReason`) so this wire type has no
/// dependency on `cost_router`'s internals and stays stable if that enum's
/// variants change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannerReceipt {
    pub model: String,
    pub reason: String,
}

/// The concrete repo object a Steward git-health `risk_gate` targets
/// (`action_class` `repo_worktree_reap` / `repo_branch_delete`). Carried in the
/// payload so the effect arm can RE-VERIFY every safety predicate against this
/// exact target at apply time (the second-look contract) — the approval
/// authorises the intent, never a stale snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoTarget {
    /// Absolute path of the primary repository.
    pub repo_path: String,
    /// Absolute path of the worktree to remove (worktree_reap only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// Branch name (branch_delete target; optional context for worktree_reap —
    /// goal worktrees are detached and carry none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Human-readable evidence lines recorded at proposal time (branch, sha,
    /// merged-via, age) — shown to the approver, never trusted at apply time.
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// `risk_gate` action classes for the Financier's exit notices. Advisory is
/// Tier 1 (agent policy or the user may answer); urgent escalates to Tier 2,
/// user-only — a 55-day breakdown or a 25% drawdown is not something a policy
/// should be able to wave through on the user's behalf. Seeded in
/// `spectral_schema` and reconciled by `migrate_v52_to_v53`.
pub const SELL_NOTICE_ADVISORY: &str = "finance_sell_notice";
pub const SELL_NOTICE_URGENT: &str = "finance_sell_notice_urgent";

/// The indicator readings behind an exit notice, F0 §5.4's `evidence` block.
///
/// Every field is `Option` for the same reason the buy-side block is: absent
/// means "not computable from the history that came back", never zero and
/// never a shortened window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct SellNoticeEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dch_lo20: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dch_hi20: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dch_lo55: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sma50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sma100: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sma200: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atr20: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atr_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chandelier: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chan_pos_252: Option<f64>,
    /// Reported as CONTEXT only. Volume plays no part in any exit trigger
    /// (F0 §5.3) — there is no credible evidence for volume-divergence exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rvol: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dollar_volume_20d: Option<f64>,
}

/// Payload sub-type for a Financier exit notice, carried on `kind='risk_gate'`.
///
/// A sub-typed payload on an existing kind rather than a new `decisions.kind`:
/// a new top-level kind costs a templated SQLite table rebuild (the `kind`
/// CHECK constraint) plus registrations in the validator allowlist, the
/// payload-match arm, `answer_allowed_for_kind` and `OUTBOX_ELIGIBLE_KINDS`,
/// where a discriminant field on `RiskGatePayload` costs one optional field
/// and keeps every pre-existing payload byte-identical on the wire.
/// [`RepoTarget`] set that precedent; this follows it.
///
/// **It proposes. It never trades.** No code path connects the decision
/// effect-apply layer to Picker's trade journal or to any order placement, and
/// nothing here adds one. An approve records that the user agreed with the
/// rule; the selling, if any, is theirs to do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SellNoticePayload {
    pub symbol: String,
    /// Stable key for the rule that fired — the dedupe axis, so one holding
    /// can carry a chandelier notice and a 55-day-breakdown notice at once
    /// without either re-filing itself daily.
    pub trigger: String,
    /// `"advisory"` or `"urgent"`.
    pub urgency: String,
    pub trigger_date: String,
    pub trigger_close: f64,
    /// The exact inequality with BOTH numbers substituted, e.g.
    /// `"close 3.41 < dch_lo(20) 3.55 AND close 3.41 < sma(100) 3.88, 2nd
    /// consecutive close"`. A rule is auditable only if its own numbers are in
    /// it.
    pub rule_fired: String,
    /// The price at which this signal would be void.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidation_level: Option<f64>,
    /// What that level IS, in words — the levels differ per trigger.
    pub invalidation_note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_to_invalidation_pct: Option<f64>,
    pub entry_date: String,
    pub entry_price: f64,
    pub shares: i64,
    pub unrealized_pnl_pct: f64,
    pub unrealized_pnl_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_held: Option<i64>,
    #[serde(default)]
    pub evidence: SellNoticeEvidence,
    /// The case AGAINST acting, always present. Without it the reader only
    /// ever sees the case for selling, which is not a decision aid.
    #[serde(default)]
    pub counter_evidence: Vec<String>,
    /// Why no probability is attached.
    pub caveat: String,
}

/// The standing caveat on every exit notice. One constant so it cannot drift
/// into a softer phrasing on some path.
pub const SELL_NOTICE_CAVEAT: &str = "This is a rule firing, not a forecast. No probability is \
     attached because the engine is not calibrated. It is a proposal, never an order — nothing \
     in Permagent can place a trade.";

/// Payload for `kind='risk_gate'` — permission to perform a risky action class.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskGatePayload {
    pub action_class: String,
    pub description: String,
    pub requested_by: String,
    /// Steward git-health target (repo_worktree_reap / repo_branch_delete).
    /// `#[serde(default)]` + skip-when-absent keeps every pre-existing
    /// risk_gate payload parsing and byte-identical on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_target: Option<RepoTarget>,
    /// The Financier's exit notice (`finance_sell_notice*`). Same
    /// default-and-skip discipline as `repo_target`, for the same reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sell_notice: Option<SellNoticePayload>,
}

/// Where the owner finishes a proposal after approval. Both inbox answer
/// paths expose the same durable handoff.
pub const AUTOMATION_DRAFT_APPROVED: &str =
    "Draft ready in Automate. Review the task and choose a schedule to create the automation.";

/// Payload for `kind='automation_proposal'` — the Initiative layer (#360) noticed
/// a repeated command and proposes saving it as an automation. Answered
/// approve/reject; a reject records a recognition bounce so it is never
/// re-pitched (the anti-nag guarantee, carried onto the Decision Inbox surface).
/// Provenance is deterministic: the normalized command and how often it recurred.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationProposalPayload {
    pub normalized_command: String,
    pub occurrence_count: u64,
    #[serde(default)]
    pub exemplars: Vec<String>,
    /// The agent-drafted proposal text shown to the user, carried so an
    /// approve-with-edits (`answer='edit'`) can diff it against the user's
    /// revision (edit-as-training, `decision_inbox::learn`). Optional: the
    /// anti-nag flywheel and plain approve/reject never read it.
    #[serde(default)]
    pub draft: Option<String>,
}

/// Returns editable setup text for a safe, owner-approved proposal. Check the
/// entire original draft as well as edits so historical credential-bearing
/// observations cannot enter a new surface.
pub fn automation_setup_task(
    payload: &AutomationProposalPayload,
    title: &str,
    detail: &str,
    answer: &str,
    revision: Option<&str>,
) -> Option<String> {
    let sources = [
        Some(title),
        Some(detail),
        Some(payload.normalized_command.as_str()),
        payload.draft.as_deref(),
        revision,
    ];
    if sources
        .into_iter()
        .flatten()
        .chain(payload.exemplars.iter().map(String::as_str))
        .any(|value| crate::steward::secret_scan::scan_content(value).is_some())
    {
        return None;
    }
    match answer {
        "edit" => revision
            .filter(|task| is_actionable_setup_task(task))
            .map(str::trim)
            .map(str::to_string),
        // The original producer stored its model explanation in both fields.
        "approve" => payload
            .draft
            .as_deref()
            .filter(|task| task.trim() != detail.trim() && is_actionable_setup_task(task))
            .map(str::trim)
            .map(str::to_string)
            .or_else(|| crate::initiative::emit::setup_task_from_exemplars(&payload.exemplars)),
        _ => None,
    }
}

fn is_actionable_setup_task(task: &str) -> bool {
    let task = task.trim().to_ascii_lowercase();
    !task.is_empty()
        && !task.contains("<arg>")
        && ![
            "i noticed",
            "you've run",
            "would you like",
            "want me to",
            "approve this",
            "save it as a recipe",
        ]
        .iter()
        .any(|phrase| task.contains(phrase))
}

pub fn automation_approval_effect(decision: &Decision) -> &'static str {
    let safe = serde_json::from_value::<AutomationProposalPayload>(decision.payload.clone())
        .ok()
        .is_some_and(|payload| {
            automation_setup_task(
                &payload,
                &decision.headline,
                &decision.detail,
                decision.answer.as_deref().unwrap_or_default(),
                decision.answer_input.as_deref(),
            )
            .is_some()
        });
    if safe {
        AUTOMATION_DRAFT_APPROVED
    } else {
        "Approval recorded. The proposal could not be prepared as an automation draft."
    }
}

/// Payload for `kind='person_merge_proposal'` — the agent's `merge_people`
/// tool files one of these instead of merging. Merging is destructive and
/// irreversible from the agent's side, so a person approves it.
///
/// Ids, not names: the card is answered later, and a name can be renamed
/// between the proposal and the approval. `preview` is the human-readable
/// consequence the tool computed at file time; the effect re-derives the real
/// numbers when it runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PersonMergeProposalPayload {
    /// The person who keeps their id.
    pub survivor_uuid: String,
    pub survivor_name: String,
    /// The person absorbed and then deleted.
    pub duplicate_uuid: String,
    pub duplicate_name: String,
    /// What the merge was expected to move, in plain language.
    #[serde(default)]
    pub preview: String,
}

/// Payload for `kind='person_delete_proposal'` — the agent's `delete_person`
/// tool files one of these. Same reasoning as the merge card.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PersonDeleteProposalPayload {
    pub entity_uuid: String,
    pub display_name: String,
    /// Why the agent thinks this person should go — shown on the card.
    #[serde(default)]
    pub reason: String,
}

/// Reject a merge proposal that names the same person twice or has a blank id:
/// a malformed destructive card should never sit in the inbox looking answerable.
fn validate_person_merge_payload(p: &PersonMergeProposalPayload) -> Result<(), String> {
    if p.survivor_uuid.trim().is_empty() || p.duplicate_uuid.trim().is_empty() {
        return Err("person_merge_proposal requires both person ids".to_string());
    }
    if p.survivor_uuid.trim() == p.duplicate_uuid.trim() {
        return Err("person_merge_proposal names the same person twice".to_string());
    }
    Ok(())
}

fn validate_person_delete_payload(p: &PersonDeleteProposalPayload) -> Result<(), String> {
    if p.entity_uuid.trim().is_empty() {
        return Err("person_delete_proposal requires an entity_uuid".to_string());
    }
    Ok(())
}

/// One proposed field in an `enrichment_proposal` (#495 slice 4). The
/// `source_url` is REQUIRED — verifiability is the point of bounding the
/// Enricher to structured fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedEnrichmentField {
    /// Must be one of [`crate::people::ENRICHABLE_FIELD_NAMES`].
    pub field_name: String,
    pub value: String,
    /// The page where the value was verified.
    pub source_url: String,
}

/// Payload for `kind='enrichment_proposal'` — the Enricher (#495 slice 4)
/// researched a person and proposes structured field values. Review-gated
/// (Approach B): the approve effect writes each field to the person's graph
/// entity via `set_entity_field` with `FieldSource::Enriched`; a reject
/// records and writes nothing. Manual-provenance fields are never overwritten
/// (enforced in Spectral's store, re-checked at apply time).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrichmentProposalPayload {
    /// Display name at proposal time (for the human reading the inbox).
    pub person_name: String,
    /// Bare 64-hex Spectral `EntityId` of the person's graph node — the write
    /// target, resolved at proposal time so the approve path never re-resolves.
    pub graph_entity_id: String,
    /// Directory row key (`people.entity_uuid`), when known.
    #[serde(default)]
    pub entity_uuid: Option<String>,
    pub fields: Vec<ProposedEnrichmentField>,
}

/// Payload for `kind='council_action'` — a weekly-report recommendation.
/// Approve files a board card on the named project; reject dismisses.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CouncilActionPayload {
    pub session_id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// Present when the Council proposed one approved-as-a-unit execution DAG.
    /// Legacy weekly recommendations omit it and keep filing one standard card.
    #[serde(default)]
    pub plan: Option<crate::council::plan::CouncilProposal>,
}

/// One cited ecosystem or competitive-intelligence finding proposed for a
/// project. `kind` is bounded to competitor, partner, or adjacent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedIntelItem {
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub note: Option<String>,
    pub source_url: String,
}

/// Review-gated findings from a `research_project_intel` pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectIntelProposalPayload {
    pub project_id: String,
    pub project_name: String,
    pub items: Vec<ProposedIntelItem>,
}

/// A review-gated proposal to switch the active inference model (#934). The
/// agent proposes; nothing changes until the user approves, then the effect
/// sets the model config to `model_id`. The target must already be installed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelUpgradePayload {
    /// The model id to switch the active inference model to.
    pub model_id: String,
    /// Why it is better than the current choice (more compact, faster, more
    /// accurate…) — shown on the Decision Inbox card.
    pub why_better: String,
    /// The model that was active when the proposal was made (for the card).
    #[serde(default)]
    pub current_model: Option<String>,
}

/// Payload for `kind='config_change_proposal'` — the agent proposing a change
/// to a SENSITIVE setting it may never write itself (autonomy, sovereignty,
/// budget ceilings, provider/model). Filed by `configure_propose`; approval
/// applies the write server-side, rejection writes nothing.
///
/// `key_class` is stored alongside `key` on purpose. The apply path
/// re-validates that the key really belongs to that class before writing, so a
/// payload that was mutated after filing cannot smuggle a key from a class the
/// user did not see on the card — the approval authorises what the card said.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigChangeProposalPayload {
    /// One of `configure_app::PROPOSAL_CLASSES` ids.
    pub key_class: String,
    /// The config key the approval will write.
    pub key: String,
    /// The value the approval will write.
    pub value: serde_json::Value,
    /// The value at proposal time, for the card. Display only.
    #[serde(default)]
    pub current_value: Option<String>,
    /// Why the user should approve it.
    pub rationale: String,
}

/// A capability the agent found itself missing while trying to do what the user
/// asked — surfaced as a request rather than acted on.
///
/// The motivating case: asked for the weather, the agent tried a search API, four
/// government URLs, `weather.com`, DuckDuckGo and `curl` over several minutes,
/// while the answer sat on the user's own dashboard. It had no tool to read it.
/// The useful output of that struggle is not a lesson telling it to try harder —
/// it is "I lack a tool for this, here is the evidence, should I have one?".
///
/// Deliberately evidence-first. `attempts` are the concrete things that were
/// tried and failed; without them this is an agent asking for capabilities on a
/// hunch, which is the phantom-guardrail failure mode (fabricating a problem to
/// look diligent about solving it).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityGapPayload {
    /// What the user was trying to get done, in their terms.
    pub user_goal: String,
    /// The capability that would have made it one step instead of many.
    pub missing_capability: String,
    /// What was actually tried, in order, and how each failed. The evidence.
    pub attempts: Vec<String>,
    /// Session the struggle happened in, so the transcript stays reachable.
    #[serde(default)]
    pub session_id: Option<String>,
    /// An existing tool that nearly covers it, if any — often the answer is
    /// "extend that one" rather than "build a new one".
    #[serde(default)]
    pub nearest_existing_tool: Option<String>,
}

/// A proposed regression test, distilled from a confirmed incident.
///
/// The durable artifact of the learning loop. Audits of a production agent
/// runtime measured **0% ex-ante prevention but 87% regression blocking** —
/// they encode the past rather than predicting novel failure. So the primary
/// output of a failure is not a lesson telling the agent to try harder; it is a
/// test that fails if the same thing happens again.
///
/// Materialises as a `permagent-eval` task: a declarative `task.yaml` plus a
/// deterministic `oracle/` grader. Chosen over generating Rust because the eval
/// harness overlays the oracle PRISTINE over the finished workspace, so the
/// agent cannot weaken the grader it is being judged by — the anti-gaming
/// property is already built and must not be bypassed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegressionProposalPayload {
    /// Task id; also the directory name. Strictly slug-shaped — see
    /// [`is_safe_task_id`]. This value reaches the filesystem on approval.
    pub task_id: String,
    pub title: String,
    /// The objective handed to the harness as the run prompt.
    pub prompt: String,
    /// Oracle command as an argv vector. Exit 0 = solved.
    pub test: Vec<String>,
    /// Filename of the grader written into `oracle/`.
    pub oracle_filename: String,
    /// The grader's source. Deterministic; must exit non-zero on the failure.
    pub oracle_source: String,
    /// The incident this regression pins.
    pub incident_id: String,
    #[serde(default)]
    pub category: Option<String>,
}

/// A task id becomes a directory name on approval, so it is restricted to a
/// strict slug. Anything permitting `.`, `/` or absolute paths would turn an
/// approved proposal into arbitrary filesystem write — the decision gate
/// authorises the CONTENT, it must not also have to police the PATH.
pub fn is_safe_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

/// Same discipline for the oracle filename: a bare filename, never a path.
pub fn is_safe_oracle_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.contains('/')
        && !name.contains('\\')
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

fn validate_regression_proposal_payload(p: &RegressionProposalPayload) -> Result<(), String> {
    if !is_safe_task_id(&p.task_id) {
        return Err(
            "regression_proposal task_id must be a lowercase slug ([a-z0-9-], no leading or \
             trailing dash) — it becomes a directory name"
                .to_string(),
        );
    }
    if !is_safe_oracle_filename(&p.oracle_filename) {
        return Err(
            "regression_proposal oracle_filename must be a bare filename, not a path".to_string(),
        );
    }
    if p.title.trim().is_empty() || p.prompt.trim().is_empty() {
        return Err("regression_proposal requires a non-empty title and prompt".to_string());
    }
    if p.test.is_empty() || p.test.iter().all(|t| t.trim().is_empty()) {
        return Err("regression_proposal requires a non-empty test argv".to_string());
    }
    if p.oracle_source.trim().is_empty() {
        return Err(
            "regression_proposal requires oracle_source — a grader that exits non-zero on the \
             failure being pinned"
                .to_string(),
        );
    }
    // A regression with no incident behind it is an invented test, not a
    // learned one. Same grounding rule as `incidents`.
    if p.incident_id.trim().is_empty() {
        return Err("regression_proposal must cite the incident_id it pins".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod regression_payload_tests {
    use super::*;

    #[test]
    fn task_id_slug_rejects_anything_that_could_escape_the_tasks_dir() {
        assert!(is_safe_task_id("weather-card-read"));
        assert!(is_safe_task_id("fix-median-2"));
        // Path traversal, absolute paths, and hidden files are the whole point.
        assert!(!is_safe_task_id("../../etc/passwd"));
        assert!(!is_safe_task_id("a/b"));
        assert!(!is_safe_task_id("/abs"));
        assert!(!is_safe_task_id(".hidden"));
        assert!(!is_safe_task_id("has.dot"));
        assert!(!is_safe_task_id("UPPER"));
        assert!(!is_safe_task_id(""));
        assert!(!is_safe_task_id("-leading"));
        assert!(!is_safe_task_id("trailing-"));
    }

    #[test]
    fn oracle_filename_must_be_a_bare_filename() {
        assert!(is_safe_oracle_filename("check.py"));
        assert!(is_safe_oracle_filename("grade_it.sh"));
        assert!(!is_safe_oracle_filename("../check.py"));
        assert!(!is_safe_oracle_filename("oracle/check.py"));
        assert!(!is_safe_oracle_filename(".bashrc"));
        assert!(!is_safe_oracle_filename(""));
    }

    fn valid() -> RegressionProposalPayload {
        RegressionProposalPayload {
            task_id: "weather-card-read".into(),
            title: "Reads the dashboard weather card".into(),
            prompt: "Tell me the weather.".into(),
            test: vec!["python3".into(), "check.py".into()],
            oracle_filename: "check.py".into(),
            oracle_source: "import sys\nsys.exit(0)\n".into(),
            incident_id: "inc-123".into(),
            category: None,
        }
    }

    #[test]
    fn a_valid_regression_proposal_passes() {
        assert!(validate_regression_proposal_payload(&valid()).is_ok());
    }

    #[test]
    fn a_regression_with_no_incident_is_an_invented_test_not_a_learned_one() {
        let mut p = valid();
        p.incident_id = "  ".into();
        assert!(validate_regression_proposal_payload(&p).is_err());
    }

    #[test]
    fn a_regression_without_a_grader_is_refused() {
        let mut p = valid();
        p.oracle_source = "".into();
        assert!(validate_regression_proposal_payload(&p).is_err());
        let mut p2 = valid();
        p2.test = vec![];
        assert!(validate_regression_proposal_payload(&p2).is_err());
    }

    #[test]
    fn an_unsafe_task_id_is_refused_at_the_payload_boundary() {
        let mut p = valid();
        p.task_id = "../escape".into();
        assert!(validate_regression_proposal_payload(&p).is_err());
    }
}

fn validate_capability_gap_payload(p: &CapabilityGapPayload) -> Result<(), String> {
    if p.user_goal.trim().is_empty() {
        return Err("capability_gap requires a non-empty user_goal".to_string());
    }
    if p.missing_capability.trim().is_empty() {
        return Err("capability_gap requires a non-empty missing_capability".to_string());
    }
    // Evidence, not vibes: a request with nothing tried is a guess.
    if p.attempts.iter().all(|a| a.trim().is_empty()) {
        return Err(
            "capability_gap requires at least one concrete attempt that failed".to_string(),
        );
    }
    Ok(())
}

/// Validate a `config_change_proposal` at file time.
///
/// Delegates the class/key/shape check to `configure_app` rather than
/// duplicating the allowlist: the tool that files the card, this gate, and the
/// effect that applies it must agree on exactly one table, or a card can be
/// filed that the approval then refuses to honour.
fn validate_config_change_payload(p: &ConfigChangeProposalPayload) -> Result<(), String> {
    if p.rationale.trim().is_empty() {
        return Err("config_change_proposal requires a non-empty rationale".to_string());
    }
    crate::agents::platform_extensions::configure_app::validate_proposed_change(
        &p.key_class,
        &p.key,
        &p.value,
    )
}

fn validate_model_upgrade_payload(p: &ModelUpgradePayload) -> Result<(), String> {
    if p.model_id.trim().is_empty() {
        return Err("model_upgrade requires a non-empty model_id".to_string());
    }
    if p.why_better.trim().is_empty() {
        return Err("model_upgrade requires a non-empty why_better".to_string());
    }
    Ok(())
}

fn is_safe_http_url(url: &str) -> bool {
    let normalized = url.trim().to_ascii_lowercase();
    normalized.starts_with("http://") || normalized.starts_with("https://")
}

fn validate_project_intel_payload(p: &ProjectIntelProposalPayload) -> Result<(), String> {
    if p.items.is_empty() {
        return Err("project_intel_proposal requires at least one item".to_string());
    }
    for item in &p.items {
        if !matches!(item.kind.as_str(), "competitor" | "partner" | "adjacent") {
            return Err(format!(
                "intel kind '{}' is invalid (allowed: competitor, partner, adjacent)",
                item.kind
            ));
        }
        if item.name.trim().is_empty() {
            return Err("intel item has an empty name".to_string());
        }
        if !is_safe_http_url(&item.source_url) {
            return Err(format!(
                "intel item '{}' has an invalid source_url (http/https required)",
                item.name
            ));
        }
    }
    Ok(())
}

/// Structural checks beyond serde for an enrichment proposal: at least one
/// field, every field name on the enrichable allowlist, non-empty values and
/// source URLs, and a well-formed 64-hex graph entity id. Failing any of
/// these stores the request as `kind='malformed'` — never coerced (S2).
fn validate_enrichment_payload(p: &EnrichmentProposalPayload) -> Result<(), String> {
    if p.fields.is_empty() {
        return Err("enrichment_proposal requires at least one field".to_string());
    }
    if p.graph_entity_id.len() != 64 || !p.graph_entity_id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "graph_entity_id must be a bare 64-hex EntityId, got '{}'",
            p.graph_entity_id
        ));
    }
    for f in &p.fields {
        if !crate::people::ENRICHABLE_FIELD_NAMES.contains(&f.field_name.as_str()) {
            return Err(format!(
                "field '{}' is not enrichable (allowed: {})",
                f.field_name,
                crate::people::ENRICHABLE_FIELD_NAMES.join(", ")
            ));
        }
        if f.value.trim().is_empty() {
            return Err(format!("field '{}' has an empty value", f.field_name));
        }
        if !is_safe_http_url(&f.source_url) {
            return Err(format!(
                "field '{}' has an invalid source_url (http/https required)",
                f.field_name
            ));
        }
    }
    Ok(())
}

/// Payload for `kind='file_to_project'` — the `file_to_project` platform tool
/// proposes filing content the user is looking at (an email open in the
/// embedded browser, pasted text) onto a project. Review-gated: the approve
/// effect creates a project note through the ONE composed note path
/// ([`crate::project_notes::create_note_indexed`] — durable row, Brain-indexed,
/// Librarian-enriched) and adds the named people to the project ADDRESS-LESS
/// (display name only — email/phone can never ride this payload); a reject
/// records and persists nothing. This decision IS the explicit per-item
/// override of the "browser reads are never persisted" guarantee: content
/// only ever persists through this user-approved seam.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileToProjectPayload {
    /// Resolved project row id — the write target, resolved at proposal time
    /// so the approve path never re-resolves a fuzzy name.
    pub project_id: String,
    /// Project display name at proposal time (for the human reading the inbox).
    pub project_name: String,
    /// Optional note title.
    #[serde(default)]
    pub title: Option<String>,
    /// The full text to file as the note body.
    pub body: String,
    /// Where the content came from, in plain words (e.g. "email open in the
    /// embedded browser"). Provenance for the human reviewing the proposal.
    pub content_origin: String,
    /// Display names of people to add to the project, ADDRESS-LESS. There is
    /// deliberately no field for email/phone — the enrichment hard-forbid on
    /// proposing contact addresses has no exception here.
    #[serde(default)]
    pub people: Vec<String>,
}

/// Structural checks beyond serde for a file_to_project proposal: a non-empty
/// resolved project id/name and body, and non-empty person names. Failing any
/// of these stores the request as `kind='malformed'` — never coerced (S2).
fn validate_file_to_project_payload(p: &FileToProjectPayload) -> Result<(), String> {
    if p.project_id.trim().is_empty() {
        return Err("file_to_project requires a resolved project_id".to_string());
    }
    if p.project_name.trim().is_empty() {
        return Err("file_to_project requires the project's display name".to_string());
    }
    if p.body.trim().is_empty() {
        return Err("file_to_project requires a non-empty body".to_string());
    }
    if p.content_origin.trim().is_empty() {
        return Err(
            "file_to_project requires content_origin (where the content came from)".to_string(),
        );
    }
    for name in &p.people {
        if name.trim().is_empty() {
            return Err(
                "file_to_project people entries must be non-empty display names".to_string(),
            );
        }
    }
    Ok(())
}

/// Payload for `kind='tool_approval'` — an agent turn parked on a needs-approval
/// tool call (GOOSE_MODE `approve`/`smart_approve`). The park lives either on a
/// `ToolConfirmationRouter` oneshot (core tool loop) or inside an
/// ActionRequired-routing provider's own pending map (claude-code / ACP
/// subprocess `can_use_tool` parks). Answering this decision approve/reject
/// delivers the confirmation back to that exact parked await through
/// `Agent::handle_confirmation` — provider first, router fallback — (see
/// `crates/goose-server/src/routes/decisions.rs::deliver_tool_confirmation`),
/// so approve runs the tool and reject skips it. `session_id` + `request_id`
/// are the routing keys: `session_id` selects the per-session Agent, `request_id`
/// is the key the parked waiter registered.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolApprovalPayload {
    /// The chat session whose turn is parked awaiting this confirmation.
    pub session_id: String,
    /// The tool-call request id the `ToolConfirmationRouter` is keyed on.
    pub request_id: String,
    /// Tool the assistant wants to run (e.g. `developer__shell`).
    pub tool_name: String,
    /// Arguments the tool was called with, shown to the approver.
    #[serde(default)]
    pub arguments: serde_json::Value,
    /// Optional note from tool inspection (e.g. a prompt-injection finding).
    #[serde(default)]
    pub security_message: Option<String>,
    /// The process whose turn waits: see [`crate::approval_card`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_process: Option<crate::approval_card::WaitingProcess>,
}

/// Structural checks beyond serde for a tool approval: every routing identity
/// must be present and non-empty. A card without any one of these values cannot
/// reach the parked waiter when answered, so it is stored as malformed.
fn validate_tool_approval_payload(p: &ToolApprovalPayload) -> Result<(), String> {
    for (name, value) in [
        ("session_id", &p.session_id),
        ("request_id", &p.request_id),
        ("tool_name", &p.tool_name),
    ] {
        if value.trim().is_empty() {
            return Err(format!("tool_approval requires a non-empty '{name}'"));
        }
    }
    Ok(())
}

/// Payload for `kind='session_gate'` (S3, #429) — a supervised terminal
/// Claude Code session (epic #399) is BLOCKED on a `can_use_tool` permission
/// gate. Filed by the S2 gate parser's bridge
/// (`agents::platform_extensions::terminal_supervision::bridge_report_to_inbox`)
/// when a `control_request`/`can_use_tool` line is observed in the session's
/// PTY output.
///
/// Routing keys: `target_session_id` (the supervised loop session, `sup-<uuid>`)
/// plus `request_id` (the gate's id INSIDE that session — claude numbers them
/// per-session, so it is NOT globally unique; always match on the pair).
/// `pty_session_id` is the S5 relay address (`write_to_pty`); S5's effect arm
/// consumes it. Until S5 lands, answering this decision records the ruling and
/// returns the exact `control_response` NDJSON line to type into the session's
/// visible terminal tab (the S1/S2 escape hatch) — see
/// [`session_gate_relay_line`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionGatePayload {
    /// Plain-language restatement of what the session is asking.
    pub question: String,
    /// The supervised session id (`sup-<uuid>`) the gate belongs to.
    pub target_session_id: String,
    /// The Tauri PTY id (`pty-<uuid>`) — the S5 relay address. Absent when the
    /// gate was parsed before the tee attached the PTY (first-chunk race).
    #[serde(default)]
    pub pty_session_id: Option<String>,
    /// The gate's `control_request` id — the key a `control_response` must echo.
    pub request_id: String,
    /// Tool the session wants to run (e.g. `Write`, `Bash`).
    pub tool_name: String,
    /// The tool's input object, verbatim from the gate line. S4 classifies it;
    /// an `allow` answer must echo it back as `updatedInput`.
    #[serde(default)]
    pub input: serde_json::Value,
    /// The gate's tool-use id, echoed back in an `allow` (`toolUseID`).
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// The answers the gate accepts. Fixed vocabulary today: `allow` / `deny`
    /// (the `can_use_tool` protocol's two behaviors).
    pub options: Vec<String>,
}

/// Structural checks beyond serde for a session gate: non-empty routing keys
/// and 2..=8 non-empty options (mirrors `choice`). Failing any of these stores
/// the request as `kind='malformed'` — never coerced (S2).
fn validate_session_gate_payload(p: &SessionGatePayload) -> Result<(), String> {
    for (name, value) in [
        ("question", &p.question),
        ("target_session_id", &p.target_session_id),
        ("request_id", &p.request_id),
        ("tool_name", &p.tool_name),
    ] {
        if value.trim().is_empty() {
            return Err(format!("session_gate requires a non-empty '{name}'"));
        }
    }
    if !(2..=8).contains(&p.options.len()) {
        return Err(format!(
            "session_gate requires 2..=8 options, got {}",
            p.options.len()
        ));
    }
    if p.options.iter().any(|o| o.trim().is_empty()) {
        return Err("session_gate options must be non-empty".to_string());
    }
    Ok(())
}

/// The exact `control_response` NDJSON line that answers this gate on the
/// session's stdin — the wire shape the in-repo protocol implementation
/// (`providers/claude_code.rs`: `ControlResponse` + `PermissionResponse`)
/// already sends in production:
///
/// - allow: `{"type":"control_response","response":{"subtype":"success",
///   "request_id":…,"response":{"behavior":"allow","updatedInput":{…},
///   "toolUseID":…}}}`
/// - deny:  same envelope with `{"behavior":"deny","message":…}`.
///
/// Until S5's relay lands, this line is surfaced to the operator to type into
/// the session's visible terminal tab (whose PTY forwards stdin to the CLI —
/// the S1 `cat '<file>' -` pipeline). S5 will write the same line through
/// `write_to_pty` instead.
pub fn session_gate_relay_line(payload: &SessionGatePayload, allow: bool) -> String {
    let response = if allow {
        serde_json::json!({
            "behavior": "allow",
            // The protocol echoes the (possibly edited) input back; we echo it
            // verbatim — nothing here edits tool input.
            "updatedInput": if payload.input.is_object() {
                payload.input.clone()
            } else {
                serde_json::Value::Object(serde_json::Map::new())
            },
            "toolUseID": payload.tool_use_id.clone().unwrap_or_default(),
        })
    } else {
        serde_json::json!({
            "behavior": "deny",
            "message": "Denied from the Decision Inbox",
        })
    };
    serde_json::json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": payload.request_id,
            "response": response,
        },
    })
    .to_string()
}

// ── Decision rows ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct Decision {
    pub id: String,
    pub kind: String,
    pub goal_id: Option<String>,
    pub project_id: Option<String>,
    pub tier: i64,
    pub headline: String,
    pub detail: String,
    pub payload: serde_json::Value,
    pub rank: Option<f64>,
    pub status: String,
    pub answer: Option<String>,
    pub answer_note: Option<String>,
    pub answer_choice_id: Option<String>,
    pub answer_input: Option<String>,
    pub acted_by: Option<String>,
    pub created_at: String,
    pub resolved_at: Option<String>,
    /// A verdict a channel that cannot authenticate has PROPOSED (D29).
    /// The decision is still `open` and still unanswered; this only says what
    /// the user said out loud, so the confirm surface can offer it in one tap.
    /// Expired stagings never surface — this is `None` past the TTL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_answer: Option<StagedAnswer>,
}

fn row_to_decision(r: &sqlx::sqlite::SqliteRow) -> Decision {
    let payload_str: String = r.get("payload_json");
    // `try_get`, not `get`: several joins select an explicit column list that
    // predates this field, and a missing column must read as "nothing staged"
    // rather than panic.
    let staged_answer = r
        .try_get::<Option<String>, _>("staged_answer_json")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<StagedAnswer>(&s).ok())
        .filter(|s| !s.is_expired());
    Decision {
        id: r.get("id"),
        kind: r.get("kind"),
        goal_id: r.get("goal_id"),
        project_id: r.get("project_id"),
        tier: r.get("tier"),
        headline: r.get("headline"),
        detail: r.get("detail"),
        payload: serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null),
        rank: r.get("rank"),
        status: r.get("status"),
        answer: r.get("answer"),
        answer_note: r.get("answer_note"),
        answer_choice_id: r.get("answer_choice_id"),
        answer_input: r.get("answer_input"),
        acted_by: r.get("acted_by"),
        created_at: r.get("created_at"),
        resolved_at: r.get("resolved_at"),
        staged_answer,
    }
}

const DECISION_COLUMNS: &str = "id, kind, goal_id, project_id, tier, headline, detail, \
     payload_json, rank, status, answer, answer_note, answer_choice_id, answer_input, \
     acted_by, created_at, resolved_at, staged_answer_json";

// ── Staged answers: voice proposes, a tap commits (D29) ─────────────────────
//
// NIST SP 800-63B-4 §3.2.3.2: "Biometric comparison based on voice SHALL NOT
// be used", and §3.2.3: a biometric may never stand alone as an authenticator.
// A spoken verdict therefore cannot BE an answer at any tier — not even the
// lowest, and not even with a voiceprint enrolled. What it can be is a
// proposal: the utterance is staged against the still-open decision, and the
// answer happens only when someone taps Commit on an unlocked device (the
// possession factor the standard does endorse).
//
// This is enforcement, not prompt guidance: the voice route calls
// [`stage_answer`], which cannot resolve a decision, instead of the answer
// path, which is the only thing that can.

/// How long a staged verdict stays offerable. Stale staging must not lie in
/// wait: a "yes" said half an hour ago is no longer evidence of present
/// intent, so it stops being one-tap committable and the row is swept.
pub const STAGED_ANSWER_TTL_SECS: i64 = 30 * 60;

/// A verdict proposed on a channel that cannot authenticate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StagedAnswer {
    /// `approve` or `reject` — the verdict the user said.
    pub answer: String,
    /// Anything said alongside the verdict, verbatim.
    pub note: Option<String>,
    /// When it was said (RFC3339, UTC), for the TTL and the "2m ago" label.
    pub staged_at: String,
    /// The channel that carried the proposal, e.g. `"voice"`. Never an
    /// authority claim — it names who could not authenticate.
    pub staged_via: String,
}

impl StagedAnswer {
    /// Seconds since the verdict was spoken. `None` when `staged_at` is
    /// unparseable — an unreadable timestamp is treated as expired below
    /// rather than as freshly staged.
    pub fn age_secs(&self) -> Option<i64> {
        chrono::DateTime::parse_from_rfc3339(&self.staged_at)
            .ok()
            .map(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds())
    }

    /// Past the TTL (or unreadable) — must not be offered for commit.
    pub fn is_expired(&self) -> bool {
        match self.age_secs() {
            Some(age) => age >= STAGED_ANSWER_TTL_SECS,
            None => true,
        }
    }
}

/// Stage a proposed verdict against an OPEN decision, leaving it open.
///
/// Deliberately does no tier gating, because it grants no authority: nothing
/// here can resolve a decision, run an effect, or append an audit row. The
/// checks that remain are the ones that stop a proposal being un-committable
/// later — the decision must exist, be open, and accept this verdict.
pub async fn stage_answer(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    answer: &str,
    note: Option<String>,
    staged_via: &str,
) -> Result<StagedAnswer, AnswerError> {
    if !matches!(answer, "approve" | "reject") {
        return Err(AnswerError::Invalid(format!(
            "only a bare approve/reject verdict can be staged, got '{}'",
            answer
        )));
    }
    let decision = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;
    if decision.status != "open" {
        return Err(AnswerError::AlreadyResolved(decision.status));
    }
    if !answer_allowed_for_kind(&decision.kind, answer) {
        return Err(AnswerError::Invalid(format!(
            "answer '{}' is not supported for decision kind '{}'",
            answer, decision.kind
        )));
    }

    let staged = StagedAnswer {
        answer: answer.to_string(),
        note,
        staged_at: now_timestamp(),
        staged_via: staged_via.to_string(),
    };
    let json = serde_json::to_string(&staged)
        .map_err(|e| AnswerError::Db(format!("staged answer unserializable: {e}")))?;

    // `WHERE status = 'open'` so a decision answered between the read above and
    // this write keeps its resolution and gains no ghost staging.
    let result =
        sqlx::query("UPDATE decisions SET staged_answer_json = ? WHERE id = ? AND status = 'open'")
            .bind(&json)
            .bind(decision_id)
            .execute(pool)
            .await
            .map_err(|e| AnswerError::Db(e.to_string()))?;
    if result.rows_affected() == 0 {
        return Err(AnswerError::AlreadyResolved("answered".to_string()));
    }

    crate::events::emit(crate::events::decision_staged(
        decision_id,
        &decision.kind,
        answer,
        staged_via,
        decision.tier,
    ));

    Ok(staged)
}

/// Read the live staged verdict for a decision, if one is still offerable.
/// Expired stagings read as `None` (and are swept by
/// [`expire_stale_staged_answers`]).
pub async fn staged_answer(
    pool: &Pool<Sqlite>,
    decision_id: &str,
) -> Result<Option<StagedAnswer>, String> {
    Ok(get_decision(pool, decision_id)
        .await?
        .and_then(|d| d.staged_answer))
}

/// Discard a staged verdict. The user's "no, I didn't mean that" — and the
/// same call the commit path uses to clear staging it has consumed.
pub async fn clear_staged_answer(pool: &Pool<Sqlite>, decision_id: &str) -> Result<bool, String> {
    let result = sqlx::query(
        "UPDATE decisions SET staged_answer_json = NULL \
         WHERE id = ? AND staged_answer_json IS NOT NULL",
    )
    .bind(decision_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() > 0)
}

/// Sweep staged verdicts past the TTL. Returns how many were dropped.
///
/// The read path already refuses to surface an expired staging, so this is
/// hygiene rather than the guarantee — but it is what keeps a month-old "yes"
/// from sitting in the row at all.
pub async fn expire_stale_staged_answers(pool: &Pool<Sqlite>) -> Result<u64, String> {
    let cutoff = (chrono::Utc::now() - chrono::Duration::seconds(STAGED_ANSWER_TTL_SECS))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    // Read before writing: the inbox GET calls this every time, and an
    // autocommitted UPDATE that matches nothing still takes the write lock.
    let any_expired: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM decisions \
         WHERE staged_answer_json IS NOT NULL \
           AND (json_extract(staged_answer_json, '$.staged_at') IS NULL \
                OR json_extract(staged_answer_json, '$.staged_at') <= ?) \
         LIMIT 1",
    )
    .bind(&cutoff)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    if any_expired.is_none() {
        return Ok(0);
    }
    let result = sqlx::query(
        "UPDATE decisions SET staged_answer_json = NULL \
         WHERE staged_answer_json IS NOT NULL \
           AND (json_extract(staged_answer_json, '$.staged_at') IS NULL \
                OR json_extract(staged_answer_json, '$.staged_at') <= ?)",
    )
    .bind(&cutoff)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected())
}

/// Request to create a decision. `headline` and `detail` are both REQUIRED
/// (amendment A1): `headline` is a plain-language outcome statement
/// (<= 80 chars, no technical identifiers); `detail` carries the technical
/// content. Requests missing either, or whose payload fails its kind's typed
/// schema, are stored as `kind='malformed'` — never coerced (S2).
#[derive(Debug, Clone, Default)]
pub struct NewDecision {
    pub kind: String,
    pub goal_id: Option<String>,
    pub project_id: Option<String>,
    pub headline: Option<String>,
    pub detail: Option<String>,
    pub payload: serde_json::Value,
    pub rank: Option<f64>,
    /// Explicit risk_policy action_class override. If absent, derived from kind.
    pub action_class: Option<String>,
}

/// Resolve the risk_policy action class for a decision request.
fn resolve_action_class(req: &NewDecision) -> String {
    if let Some(ref class) = req.action_class {
        return class.clone();
    }
    match req.kind.as_str() {
        "approve_review" => "goal_approve_standard".to_string(),
        "unblock" if req.payload["reason"] == CONSECUTIVE_FAILURE_LIMIT => {
            AUTOMATION_RESUME_SCHEDULE.to_string()
        }
        "unblock" => "goal_retry_within_budget".to_string(),
        "risk_gate" => req
            .payload
            .get("action_class")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        // No seeded class for bare choices → resolves fail-closed to Tier 2.
        other => other.to_string(),
    }
}

/// Look up the tier for an action class. Unknown classes are Tier 2 (fail-closed).
pub async fn tier_for_action_class(pool: &Pool<Sqlite>, action_class: &str) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT tier FROM risk_policy WHERE action_class = ?")
        .bind(action_class)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or(2)
}

/// Validate a NewDecision. Returns Err(reason) when the request must be
/// stored as malformed.
fn validate_new_decision(req: &NewDecision) -> Result<(), String> {
    if ![
        "approve_review",
        "unblock",
        "choice",
        "risk_gate",
        "automation_proposal",
        "enrichment_proposal",
        "project_intel_proposal",
        "file_to_project",
        "model_upgrade",
        "config_change_proposal",
        "tool_approval",
        "session_gate",
        "capability_gap",
        "regression_proposal",
        "person_merge_proposal",
        "person_delete_proposal",
        "council_action",
    ]
    .contains(&req.kind.as_str())
    {
        return Err(format!("unknown decision kind '{}'", req.kind));
    }
    let headline = req.headline.as_deref().map(str::trim).unwrap_or("");
    if headline.is_empty() {
        return Err("missing required field 'headline'".to_string());
    }
    if headline.chars().count() > MAX_HEADLINE_CHARS {
        return Err(format!(
            "headline exceeds {} characters",
            MAX_HEADLINE_CHARS
        ));
    }
    let detail = req.detail.as_deref().map(str::trim).unwrap_or("");
    if detail.is_empty() {
        return Err("missing required field 'detail'".to_string());
    }
    // Typed payload validation (deny_unknown_fields) — never coerced.
    let payload_result: Result<(), String> = match req.kind.as_str() {
        "approve_review" => serde_json::from_value::<ApproveReviewPayload>(req.payload.clone())
            .map(|_| ())
            .map_err(|e| e.to_string()),
        "unblock" => serde_json::from_value::<UnblockContract>(req.payload.clone())
            .map_err(|e| e.to_string())
            .and_then(|p| match p {
                UnblockContract::ScheduledJob(p) => p.validate(),
                UnblockContract::Goal(_) => Ok(()),
            }),
        "choice" => match serde_json::from_value::<ChoicePayload>(req.payload.clone()) {
            Ok(p) if (2..=8).contains(&p.options.len()) => Ok(()),
            Ok(p) => Err(format!(
                "choice requires 2..=8 options, got {}",
                p.options.len()
            )),
            Err(e) => Err(e.to_string()),
        },
        "risk_gate" => serde_json::from_value::<RiskGatePayload>(req.payload.clone())
            .map(|_| ())
            .map_err(|e| e.to_string()),
        "automation_proposal" => {
            serde_json::from_value::<AutomationProposalPayload>(req.payload.clone())
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        "enrichment_proposal" => {
            match serde_json::from_value::<EnrichmentProposalPayload>(req.payload.clone()) {
                Ok(p) => validate_enrichment_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "person_merge_proposal" => {
            match serde_json::from_value::<PersonMergeProposalPayload>(req.payload.clone()) {
                Ok(p) => validate_person_merge_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "person_delete_proposal" => {
            match serde_json::from_value::<PersonDeleteProposalPayload>(req.payload.clone()) {
                Ok(p) => validate_person_delete_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "council_action" => {
            match serde_json::from_value::<CouncilActionPayload>(req.payload.clone()) {
                Ok(p) if !p.title.trim().is_empty() && !p.session_id.trim().is_empty() => {
                    if let Some(plan) = &p.plan {
                        let report = crate::council::plan::validate(
                            plan,
                            &crate::council::plan::configured_worker_capabilities(),
                        );
                        if !report.is_valid() {
                            return Err(format!("council DAG is invalid: {:?}", report.errors));
                        }
                    }
                    Ok(())
                }
                Ok(_) => Err("council_action requires title and session_id".to_string()),
                Err(e) => Err(e.to_string()),
            }
        }
        "project_intel_proposal" => {
            match serde_json::from_value::<ProjectIntelProposalPayload>(req.payload.clone()) {
                Ok(p) => validate_project_intel_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "file_to_project" => {
            match serde_json::from_value::<FileToProjectPayload>(req.payload.clone()) {
                Ok(p) => validate_file_to_project_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "model_upgrade" => {
            match serde_json::from_value::<ModelUpgradePayload>(req.payload.clone()) {
                Ok(p) => validate_model_upgrade_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "config_change_proposal" => {
            match serde_json::from_value::<ConfigChangeProposalPayload>(req.payload.clone()) {
                Ok(p) => validate_config_change_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "tool_approval" => {
            match serde_json::from_value::<ToolApprovalPayload>(req.payload.clone()) {
                Ok(p) => validate_tool_approval_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "session_gate" => match serde_json::from_value::<SessionGatePayload>(req.payload.clone()) {
            Ok(p) => validate_session_gate_payload(&p),
            Err(e) => Err(e.to_string()),
        },
        "capability_gap" => {
            match serde_json::from_value::<CapabilityGapPayload>(req.payload.clone()) {
                Ok(p) => validate_capability_gap_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        "regression_proposal" => {
            match serde_json::from_value::<RegressionProposalPayload>(req.payload.clone()) {
                Ok(p) => validate_regression_proposal_payload(&p),
                Err(e) => Err(e.to_string()),
            }
        }
        _ => unreachable!("kind validated above"),
    };
    payload_result.map_err(|e| format!("payload failed schema for kind '{}': {}", req.kind, e))
}

/// Trim a headline to [`MAX_HEADLINE_CHARS`]. Public so callers that build a
/// headline from user- or goal-supplied text can fit it before
/// [`create_decision`] refuses it outright.
pub fn truncate_for_headline(s: &str) -> String {
    truncate_headline(s)
}

fn truncate_headline(s: &str) -> String {
    if s.chars().count() <= MAX_HEADLINE_CHARS {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(MAX_HEADLINE_CHARS - 1).collect();
        format!("{}…", truncated)
    }
}

/// Create a decision. Validation failures produce a `kind='malformed'` row
/// (Tier 2, fail-closed) carrying the original request — never coerced.
pub async fn create_decision(pool: &Pool<Sqlite>, req: NewDecision) -> Result<Decision, String> {
    create_decision_with_id(pool, Uuid::now_v7().to_string(), req).await
}

/// [`create_decision`] under an id of the caller's choice, who can then close
/// the decision even if this fails after the insert. A v7 UUID.
pub(crate) async fn create_decision_with_id(
    pool: &Pool<Sqlite>,
    id: String,
    req: NewDecision,
) -> Result<Decision, String> {
    let (kind, tier, headline, detail, payload_json) = match validate_new_decision(&req) {
        Ok(()) => {
            let action_class = resolve_action_class(&req);
            let tier = tier_for_action_class(pool, &action_class).await;
            (
                req.kind.clone(),
                tier,
                req.headline.clone().unwrap_or_default().trim().to_string(),
                req.detail.clone().unwrap_or_default().trim().to_string(),
                serde_json::to_string(&req.payload).map_err(|e| e.to_string())?,
            )
        }
        Err(error) => {
            let malformed_payload = serde_json::json!({
                "original_kind": req.kind,
                "raw": req.payload,
                "error": error,
            });
            let headline = req
                .headline
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(truncate_headline)
                .unwrap_or_else(|| "A malformed decision request needs review".to_string());
            let detail = format!(
                "Rejected decision request (kind '{}'): {}. Original detail: {}",
                req.kind,
                error,
                req.detail.as_deref().unwrap_or("(missing)")
            );
            (
                "malformed".to_string(),
                2, // fail closed: only the user can resolve malformed requests
                headline,
                detail,
                serde_json::to_string(&malformed_payload).map_err(|e| e.to_string())?,
            )
        }
    };

    // Only reference goals that exist (FK is best-effort; avoid insert failure).
    let goal_id = match req.goal_id {
        Some(gid) => {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM cards WHERE id = ?)")
                    .bind(&gid)
                    .fetch_one(pool)
                    .await
                    .map_err(|e| e.to_string())?;
            exists.then_some(gid)
        }
        None => None,
    };

    let created_at = now_timestamp();

    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query(
        "INSERT INTO decisions (id, kind, goal_id, project_id, tier, headline, detail, \
         payload_json, rank, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&kind)
    .bind(&goal_id)
    .bind(&req.project_id)
    .bind(tier)
    .bind(&headline)
    .bind(&detail)
    .bind(&payload_json)
    .bind(req.rank)
    .bind(&created_at)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;

    append_audit_tx(
        &mut tx,
        &id,
        goal_id.as_deref(),
        ACTOR_SYSTEM,
        tier,
        "created",
        None,
    )
    .await?;

    tx.commit().await.map_err(|e| e.to_string())?;

    // Live event for the Decision Inbox consumer (event-driven, not 15s poll).
    crate::events::emit(crate::events::decision_created(&id, &kind, tier));

    // Feed the Brain: a decision was asked. Malformed requests are the
    // system's own validation noise, not a fact worth recalling. Goal
    // headlines are title-free (D1), so the memory names the goal itself.
    if kind != "malformed" {
        let content = if headline.is_empty() {
            format!("A '{}' decision was asked.", kind)
        } else {
            let goal_title = goal_title_of(pool, goal_id.as_deref()).await;
            format!(
                "Decision asked ({}): {}",
                kind,
                headline_with_goal(&headline, goal_title.as_deref())
            )
        };
        crate::brain_feed::feed(
            pool,
            crate::brain_feed::FeedSource::DecisionAsked,
            crate::brain_feed::feed_key("decision", &id, "asked"),
            None,
            content,
        )
        .await;
    }

    get_decision(pool, &id)
        .await?
        .ok_or_else(|| "Failed to read created decision".to_string())
}

/// Native state transitions can create a validated decision under their own
/// exact-attempt transaction. Validation, policy tier and audit remain native;
/// the caller emits the event only after committing the combined mutation.
pub(crate) async fn create_validated_decision_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    req: NewDecision,
) -> Result<(String, i64), String> {
    validate_new_decision(&req)?;
    let tier = sqlx::query_scalar::<_, i64>("SELECT tier FROM risk_policy WHERE action_class=?")
        .bind(resolve_action_class(&req))
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| e.to_string())?
        .unwrap_or(2);
    let id = Uuid::now_v7().to_string();
    sqlx::query("INSERT INTO decisions (id,kind,goal_id,project_id,tier,headline,detail,payload_json,rank,created_at) VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(&id).bind(&req.kind).bind(&req.goal_id).bind(&req.project_id).bind(tier)
        .bind(req.headline.as_deref().unwrap_or("").trim()).bind(req.detail.as_deref().unwrap_or("").trim())
        .bind(serde_json::to_string(&req.payload).map_err(|e|e.to_string())?).bind(req.rank).bind(now_timestamp())
        .execute(&mut **tx).await.map_err(|e|e.to_string())?;
    append_audit_tx(
        tx,
        &id,
        req.goal_id.as_deref(),
        ACTOR_SYSTEM,
        tier,
        "created",
        None,
    )
    .await?;
    Ok((id, tier))
}

fn schedule_pause_payload(
    job: &crate::scheduler::ScheduledJob,
    episode: &crate::scheduler::SchedulePauseEpisode,
) -> Result<String, String> {
    let payload = ScheduledJobUnblockPayload {
        target: UnblockTarget::ScheduledJob {
            job_id: job.id.clone(),
        },
        reason: CONSECUTIVE_FAILURE_LIMIT.to_string(),
        pause_episode_id: episode.id.clone(),
        failure_count: episode.failure_count,
        threshold: 3,
        last_error: episode.last_error.clone(),
        failed_runs: episode.failed_runs.clone(),
        action_class: AUTOMATION_RESUME_SCHEDULE.to_string(),
        answers: vec![
            ChoiceOption {
                id: "approve".to_string(),
                label: "Resume schedule".to_string(),
            },
            ChoiceOption {
                id: "reject".to_string(),
                label: "Keep paused".to_string(),
            },
        ],
        automation_label: "Open automation".to_string(),
    };
    payload.validate()?;
    serde_json::to_string(&payload).map_err(|e| e.to_string())
}

/// A row without a matching decision is PENDING: recoverable pause intent,
/// never permission to deliver an inbox item before the schedule file commits.
pub(crate) async fn stage_schedule_pause(
    pool: &Pool<Sqlite>,
    job: &crate::scheduler::ScheduledJob,
) -> Result<(), String> {
    let Some(episode) = &job.pause_episode else {
        return Ok(());
    };
    let payload_json = schedule_pause_payload(job, episode)?;
    sqlx::query("INSERT OR IGNORE INTO schedule_pause_episodes
        (job_id, pause_episode_id, decision_id, payload_json, headline, job_json) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(&job.id).bind(&episode.id).bind(&episode.decision_id).bind(payload_json).bind(&episode.headline)
        .bind(serde_json::to_string(job).map_err(|e| e.to_string())?)
        .execute(pool).await.map_err(|e| e.to_string())?;
    Ok(())
}

/// Materialize delivery only from a successfully persisted schedule snapshot.
pub async fn reconcile_schedule_pause(
    pool: &Pool<Sqlite>,
    job: &crate::scheduler::ScheduledJob,
) -> Result<(), String> {
    let Some(episode) = &job.pause_episode else {
        return Ok(());
    };
    let payload_json = schedule_pause_payload(job, episode)?;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT decision_id FROM schedule_pause_episodes WHERE job_id = ? AND pause_episode_id = ?
         AND EXISTS (SELECT 1 FROM decisions WHERE id = decision_id)",
    )
    .bind(&job.id)
    .bind(&episode.id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if existing.is_some() {
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(());
    }
    // Legacy escalation has no typed job target. Match its exact producer
    // prefix and only its open, goal-less AttemptCap rows; never a goal retry.
    let prefix = format!("Scheduled job '{}' failed after exhausting ", job.id);
    let prior: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM decisions WHERE kind = 'unblock' AND status = 'open'
         AND goal_id IS NULL AND json_extract(payload_json, '$.reason') = 'attempt_cap'
         AND instr(detail, ?) = 1 ORDER BY created_at, id",
    )
    .bind(prefix)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let id = prior
        .first()
        .cloned()
        .unwrap_or_else(|| episode.decision_id.clone());
    if !prior.is_empty() {
        sqlx::query("UPDATE decisions SET headline = ?, detail = ?, payload_json = ?, tier = 2 WHERE id = ?")
            .bind(&episode.headline).bind(AUTO_PAUSE_BODY).bind(&payload_json).bind(&id)
            .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    } else {
        sqlx::query("INSERT INTO decisions (id, kind, project_id, tier, headline, detail, payload_json, created_at)
                     VALUES (?, 'unblock', ?, 2, ?, ?, ?, ?)")
            .bind(&id).bind(crate::projects::PERSONAL_PROJECT_ID).bind(&episode.headline)
            .bind(AUTO_PAUSE_BODY).bind(&payload_json).bind(now_timestamp())
            .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    }
    for duplicate in prior.iter().skip(1) {
        sqlx::query("UPDATE decisions SET status = 'superseded', resolved_at = ?, staged_answer_json = NULL WHERE id = ? AND status = 'open'")
            .bind(now_timestamp()).bind(duplicate).execute(&mut *tx).await.map_err(|e| e.to_string())?;
        append_audit_tx(
            &mut tx,
            duplicate,
            None,
            ACTOR_SYSTEM,
            2,
            "superseded",
            None,
        )
        .await?;
    }
    append_audit_tx(&mut tx, &id, None, ACTOR_SYSTEM, 2, "auto_paused", None).await?;
    sqlx::query("INSERT INTO schedule_pause_episodes
        (job_id, pause_episode_id, decision_id, payload_json, headline, job_json) VALUES (?, ?, ?, ?, ?, ?)
        ON CONFLICT(job_id, pause_episode_id) DO UPDATE SET decision_id = excluded.decision_id,
        payload_json = excluded.payload_json, headline = excluded.headline, job_json = excluded.job_json")
        .bind(&job.id).bind(&episode.id).bind(&id).bind(&payload_json).bind(&episode.headline)
        .bind(serde_json::to_string(job).map_err(|e| e.to_string())?)
        .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    // The journal indexes evidence instead of duplicating its body. Commit
    // this history pointer with the decision so an event-bus crash cannot lose it.
    sqlx::query(
        "INSERT OR IGNORE INTO activity_journal
        (id, ts, kind, actor, title, detail, ref_kind, ref_id)
        VALUES (?, ?, 'automation_job_auto_paused', 'system', ?, ?, 'decision', ?)",
    )
    .bind(format!("schedule-pause-activity:{}:{}", job.id, episode.id))
    .bind(now_timestamp())
    .bind(&episode.headline)
    .bind(
        serde_json::json!({"job_id": job.id, "pause_episode_id": episode.id, "decision_id": id})
            .to_string(),
    )
    .bind(&id)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    crate::events::activity::automation_job_auto_paused(&job.id, &episode.id, &id);
    crate::events::emit(schedule_pause_event(&job.id, &episode.id, &id));
    Ok(())
}

pub fn schedule_pause_event(
    job: &str,
    episode: &str,
    decision: &str,
) -> crate::events::PermagentEvent {
    let mut event = crate::events::decision_created(decision, "unblock", 2);
    // Stable identity is shared by live delivery and restart reconciliation.
    event.id = format!("schedule-pause:{job}:{episode}");
    event.payload["reason"] = serde_json::json!(CONSECUTIVE_FAILURE_LIMIT);
    event.payload["job_id"] = serde_json::json!(job);
    event.payload["pause_episode_id"] = serde_json::json!(episode);
    event
}

/// Only called after the scheduler has durably written the answer effect (or
/// for a keep-paused acknowledgement). Audit and resolution commit together.
pub async fn resolve_schedule_pause(
    pool: &Pool<Sqlite>,
    job: &str,
    episode: &str,
    effect: &serde_json::Value,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let row: (String, String, String, String) = sqlx::query_as(
        "SELECT decision_id, answer, actor, principal FROM schedule_pause_episodes
         WHERE job_id = ? AND pause_episode_id = ? AND answer IS NOT NULL",
    )
    .bind(job)
    .bind(episode)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let changed = sqlx::query(
        "UPDATE schedule_pause_episodes SET effect_json = ?, resolved_at = ?
        WHERE job_id = ? AND pause_episode_id = ? AND resolved_at IS NULL",
    )
    .bind(effect.to_string())
    .bind(now_timestamp())
    .bind(job)
    .bind(episode)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?
    .rows_affected();
    if changed > 0 {
        sqlx::query(
            "UPDATE decisions SET status = 'answered', answer = ?, acted_by = ?, resolved_at = ?,
            staged_answer_json = NULL WHERE id = ?",
        )
        .bind(&row.1)
        .bind(&row.2)
        .bind(now_timestamp())
        .bind(&row.0)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        append_audit_tx_with_principal(
            &mut tx,
            &row.0,
            None,
            &row.2,
            2,
            &row.1,
            None,
            Some(&row.3),
        )
        .await?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    if changed > 0 {
        crate::events::emit(crate::events::decision_resolved(
            &row.0, "unblock", &row.1, &row.2, 2,
        ));
    }
    Ok(())
}

pub async fn get_decision(pool: &Pool<Sqlite>, id: &str) -> Result<Option<Decision>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions WHERE id = ?",
        DECISION_COLUMNS
    )))
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_decision))
}

/// Find an open decision of `kind` for a goal, to avoid duplicates.
pub async fn find_open_decision_for_goal(
    pool: &Pool<Sqlite>,
    goal_id: &str,
    kind: &str,
) -> Result<Option<Decision>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions WHERE goal_id = ? AND kind = ? AND status = 'open' \
         ORDER BY created_at DESC LIMIT 1",
        DECISION_COLUMNS
    )))
    .bind(goal_id)
    .bind(kind)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_decision))
}

/// List every open decision of `kind` for a goal, newest first.
pub async fn list_open_decisions_for_goal(
    pool: &Pool<Sqlite>,
    goal_id: &str,
    kind: &str,
) -> Result<Vec<Decision>, String> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions WHERE goal_id = ? AND kind = ? AND status = 'open' \
         ORDER BY created_at DESC, id DESC",
        DECISION_COLUMNS
    )))
    .bind(goal_id)
    .bind(kind)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(row_to_decision).collect())
}

/// Find an open [`PROPOSAL_CHECK_APPROVAL`] decision filed by `skill_run` for
/// the exact action, to avoid filing a duplicate card every time
/// a caller retries a still-parked skill. Skill-run decisions carry no
/// `goal_id` (unlike a goal's completion-check gate), so the dedupe key lives
/// in the payload instead of the `goal_id` column [`find_open_decision_for_goal`]
/// uses.
pub async fn find_open_decision_for_skill(
    pool: &Pool<Sqlite>,
    skill_id: &str,
    inputs_hash: &str,
    action_digest: &str,
) -> Result<Option<Decision>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions \
         WHERE kind = 'choice' AND status = 'open' \
           AND json_extract(payload_json, '$.proposal') = ? \
           AND json_extract(payload_json, '$.check_approval.skill_id') = ? \
           AND json_extract(payload_json, '$.check_approval.inputs_hash') = ? \
           AND json_extract(payload_json, '$.check_approval.skill_action_digest') = ? \
         ORDER BY created_at DESC LIMIT 1",
        DECISION_COLUMNS
    )))
    .bind(PROPOSAL_CHECK_APPROVAL)
    .bind(skill_id)
    .bind(inputs_hash)
    .bind(action_digest)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_decision))
}

/// I1 (harness loop, 2026-09-10, from M10's forensics): find an open
/// reservation-gate `choice` decision for a session that has no `goal_id` —
/// the coordinator's own provider calls, never a dispatched worker's (those
/// always carry a real `goal_id` and dedupe through
/// [`find_open_decision_for_goal`] instead). Same "avoid filing a duplicate
/// card every time a caller retries" purpose as
/// [`find_open_decision_for_skill`], keyed on
/// [`ReservationGatePayload::requesting_session_id`] since a goal-less
/// decision has no `goal_id` column value to match on.
pub async fn find_open_reservation_gate_decision_for_session(
    pool: &Pool<Sqlite>,
    session_id: &str,
) -> Result<Option<Decision>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions \
         WHERE kind = 'choice' AND status = 'open' AND goal_id IS NULL \
           AND json_extract(payload_json, '$.reservation_gate.requesting_session_id') = ? \
         ORDER BY created_at DESC LIMIT 1",
        DECISION_COLUMNS
    )))
    .bind(session_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_decision))
}

/// Mark every open decision for a goal as `superseded` (#490). Used when a goal
/// is cancelled: any pending approve_review / unblock item is moot, so it leaves
/// the inbox rather than lingering against a terminal goal. Returns the number
/// of decisions superseded.
pub async fn supersede_open_decisions_for_goal(
    pool: &Pool<Sqlite>,
    goal_id: &str,
) -> Result<u64, String> {
    let res = sqlx::query(
        "UPDATE decisions SET status = 'superseded' WHERE goal_id = ? AND status = 'open'",
    )
    .bind(goal_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(res.rows_affected())
}

/// Close a single OPEN decision as `superseded`: it was resolved through
/// another channel, so the inbox card is moot. Used when the legacy
/// `/action-required/tool-confirmation` prompt answers a request that also has
/// a mirrored `tool_approval` inbox card — leaving that card open would be a
/// zombie whose later answer could do nothing.
///
/// `superseded` (not `answered`) because nobody answered it HERE: the tier
/// gate in [`answer_decision`] rightly refuses a system-actor answer on a
/// Tier-2 row, and `expired` would claim a timeout that never happened. The
/// honest `note` lands in `answer_note` and in a hash-chained audit row
/// (`acted_by='system'`, outcome `superseded: <note>`), so history shows what
/// really resolved it.
///
/// Returns `Ok(false)` when the decision was not open (already answered,
/// expired, superseded, or unknown) — a benign no-op for racing resolvers.
pub async fn supersede_decision(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    note: &str,
) -> Result<bool, String> {
    let decision = match get_decision(pool, decision_id).await? {
        Some(d) => d,
        None => return Ok(false),
    };

    // BEGIN IMMEDIATE for the same reason as `record_effect_outcome`:
    // append_audit_tx reads the audit-chain head before its INSERT, and that
    // read→write upgrade hits an un-retryable BUSY if a concurrent writer
    // commits in between.
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;

    // Atomic open → superseded: zero rows means someone resolved it first.
    let res = sqlx::query(
        "UPDATE decisions SET status = 'superseded', answer_note = ?, resolved_at = ? \
         WHERE id = ? AND status = 'open'",
    )
    .bind(note)
    .bind(now_timestamp())
    .bind(decision_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if res.rows_affected() == 0 {
        // Dropping the tx rolls back (nothing was written).
        return Ok(false);
    }

    append_audit_tx(
        &mut tx,
        decision_id,
        decision.goal_id.as_deref(),
        ACTOR_SYSTEM,
        decision.tier,
        &format!("superseded: {}", note),
        None,
    )
    .await?;

    tx.commit().await.map_err(|e| e.to_string())?;

    // Same live signal an answer emits — the card leaves the inbox now, not on
    // the next poll. Consumers key on the event type (refresh), not the answer.
    crate::events::emit(crate::events::decision_resolved(
        decision_id,
        &decision.kind,
        "superseded",
        ACTOR_SYSTEM,
        decision.tier,
    ));

    Ok(true)
}

/// Find the open `tool_approval` decision whose payload carries `request_id`
/// (the `ToolConfirmationRouter` key), if any. Lets the legacy per-tool
/// prompt locate the mirrored inbox card it is about to make moot.
pub async fn find_open_tool_approval_by_request_id(
    pool: &Pool<Sqlite>,
    request_id: &str,
) -> Result<Option<Decision>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions \
         WHERE kind = 'tool_approval' AND status = 'open' \
           AND json_extract(payload_json, '$.request_id') = ? \
         ORDER BY created_at DESC LIMIT 1",
        DECISION_COLUMNS
    )))
    .bind(request_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_decision))
}

/// Find the open `session_gate` decision for a gate, addressed by the
/// (`target_session_id`, `request_id`) PAIR — claude numbers gate request ids
/// per-session (`perm_1`, `perm_2`, …), so `request_id` alone can collide
/// across concurrent supervised sessions. Used by the S3 bridge both to
/// dedupe filing (a re-observed gate line must not double-escalate) and to
/// locate the card to supersede when the gate resolves outside the inbox
/// (hand-typed answer, session end).
pub async fn find_open_session_gate(
    pool: &Pool<Sqlite>,
    target_session_id: &str,
    request_id: &str,
) -> Result<Option<Decision>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions \
         WHERE kind = 'session_gate' AND status = 'open' \
           AND json_extract(payload_json, '$.target_session_id') = ? \
           AND json_extract(payload_json, '$.request_id') = ? \
         ORDER BY created_at DESC LIMIT 1",
        DECISION_COLUMNS
    )))
    .bind(target_session_id)
    .bind(request_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_decision))
}

/// Find the open Financier exit notice for one holding and one rule, if any.
///
/// The dedupe axis is the PAIR. Keying on the symbol alone would mean a lot
/// that broke its 20-day channel on Monday could never also raise a 55-day
/// breakdown on Thursday; keying on the rule alone would collapse two
/// different holdings into one card. Both cadences that can file — the 15:30
/// close scan and the 6-hour sweep — check this first, so the sweep is a
/// silent no-op on anything the close scan already raised rather than a second
/// opinion arriving hours later.
pub async fn find_open_sell_notice(
    pool: &Pool<Sqlite>,
    symbol: &str,
    trigger: &str,
) -> Result<Option<Decision>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions \
         WHERE kind = 'risk_gate' AND status = 'open' \
           AND json_extract(payload_json, '$.sell_notice.symbol') = ? \
           AND json_extract(payload_json, '$.sell_notice.trigger') = ? \
         ORDER BY created_at DESC LIMIT 1",
        DECISION_COLUMNS
    )))
    .bind(symbol)
    .bind(trigger)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_decision))
}

// ── Inbox queries (Lane L4 contract) ────────────────────────────────────────

/// Summary envelope returned beside the open-decision list.
#[derive(Debug, Clone, Serialize)]
pub struct InboxSummary {
    pub total_pending: i64,
    /// Legacy: every resolved decision, all time, any actor. Kept for older
    /// UIs; the modal reads [`Self::handled`] instead (D3).
    pub handled_count: i64,
    /// D3: decisions the agent (not the user) resolved inside a stated window.
    pub handled: HandledWindow,
    pub goals_in_flight: i64,
    /// Goals flagged `needs_human_attention` — parked FOR the user. Until
    /// wave 1 this flag only ever HID a goal from the active lists (the
    /// inverted-flag bug): raised to get attention, rendered nowhere.
    pub goals_needing_attention: i64,
    pub oldest_pending_at: Option<String>,
}

/// D3: how many decisions the agent resolved on its own since `since`.
///
/// "The agent" is every answering actor except the user (`jesse`): Henry's
/// policy, the system, and the unattended launch/headless policies. Only
/// `answered` rows count — a superseded or expired card was not handled by
/// anyone. Any tier. `since` is an RFC 3339 UTC timestamp, the same format
/// as `resolved_at`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HandledWindow {
    pub count: i64,
    pub since: String,
}

/// How far back the inbox's "handled" count looks when nothing narrower is
/// known. The daemon does not record when the user last opened the inbox:
/// `GET /api/decisions` is polled every 15 s by several surfaces, so it cannot
/// stand in for "the user looked", and the modal has no open-specific call.
pub const HANDLED_WINDOW_HOURS: i64 = 24;

/// The start of the handled window: the later of the user's last inbox view
/// (when one is known) and `now - HANDLED_WINDOW_HOURS`.
pub fn handled_window_start(
    now: chrono::DateTime<chrono::Utc>,
    last_view: Option<chrono::DateTime<chrono::Utc>>,
) -> chrono::DateTime<chrono::Utc> {
    let floor = now - chrono::Duration::hours(HANDLED_WINDOW_HOURS);
    match last_view {
        Some(v) if v > floor && v <= now => v,
        _ => floor,
    }
}

/// Count agent-resolved decisions since `since` (see [`HandledWindow`]).
pub async fn handled_since(
    pool: &Pool<Sqlite>,
    since: chrono::DateTime<chrono::Utc>,
) -> Result<HandledWindow, String> {
    let since = since.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM decisions \
         WHERE status = 'answered' AND acted_by IS NOT NULL AND acted_by != ? \
           AND resolved_at >= ?",
    )
    .bind(ACTOR_JESSE)
    .bind(&since)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(HandledWindow { count, since })
}

/// A goal parked with `needs_human_attention` — surfaced as its own Inbox
/// bucket. The flag means "a human must look at this"; hiding it from the
/// active lists is correct only if somewhere ELSE shows it. This is that
/// somewhere.
#[derive(Debug, Clone, Serialize)]
pub struct AttentionGoal {
    pub id: String,
    pub title: String,
    pub project_id: Option<String>,
    pub state_binding: String,
    /// Free-text reason recorded when the goal was parked, when present
    /// (`$.attention_reason`, else `$.parked_reason`).
    pub reason: Option<String>,
    pub updated_at: String,
}

/// List goals currently flagged `needs_human_attention` (unarchived, any
/// state), newest first.
pub async fn list_attention_goals(pool: &Pool<Sqlite>) -> Result<Vec<AttentionGoal>, String> {
    let rows = sqlx::query(
        "SELECT c.id, c.title, c.project_id, bc.state_binding, c.updated_at, \
                COALESCE(json_extract(c.metadata_json, '$.attention_reason'), \
                         json_extract(c.metadata_json, '$.parked_reason')) AS reason \
         FROM cards c JOIN board_columns bc ON c.column_id = bc.id \
         WHERE c.card_type = 'goal' AND c.archived_at IS NULL \
           AND COALESCE(json_extract(c.metadata_json, '$.needs_human_attention'), 0) = 1 \
         ORDER BY c.updated_at DESC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    Ok(rows
        .iter()
        .map(|r| AttentionGoal {
            id: r.get("id"),
            title: r.get("title"),
            project_id: r.get("project_id"),
            state_binding: r.get("state_binding"),
            reason: r.get("reason"),
            updated_at: r.get("updated_at"),
        })
        .collect())
}

/// An open inbox item, ranked, with the goal title joined in.
#[derive(Debug, Clone, Serialize)]
pub struct OpenDecisionItem {
    #[serde(flatten)]
    pub decision: Decision,
    /// The goal's full, untruncated title (the headline never carries it).
    pub goal_title: Option<String>,
    /// `summary`, `effects`, `reject_ends_goal`, `technical` for the inbox modal.
    #[serde(flatten)]
    pub presentation: DecisionPresentation,
}

pub async fn list_open_decisions(pool: &Pool<Sqlite>) -> Result<Vec<OpenDecisionItem>, String> {
    let rows = sqlx::query(
        "SELECT d.id, d.kind, d.goal_id, d.project_id, d.tier, d.headline, d.detail, \
                d.payload_json, d.rank, d.status, d.answer, d.answer_note, \
                d.answer_choice_id, d.answer_input, d.acted_by, d.created_at, d.resolved_at, \
                d.staged_answer_json, c.title AS goal_title, \
                gc.state_binding AS goal_state_binding, \
                CASE WHEN d.kind = 'approve_review' THEN c.metadata_json END AS review_metadata \
         FROM decisions d LEFT JOIN cards c ON d.goal_id = c.id \
         LEFT JOIN board_columns gc ON c.column_id = gc.id \
         WHERE d.status = 'open' \
         ORDER BY d.rank DESC NULLS LAST, d.created_at ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    // The rows are every open decision, so they also say which goals have more
    // than one open unblock.
    let mut open_unblocks = std::collections::HashMap::<String, usize>::new();
    let mut decisions = Vec::with_capacity(rows.len());
    for r in &rows {
        let decision = row_to_decision(r);
        if let (true, Some(goal_id)) = (decision.kind == "unblock", &decision.goal_id) {
            *open_unblocks.entry(goal_id.clone()).or_default() += 1;
        }
        decisions.push(decision);
    }

    let mut items = Vec::with_capacity(rows.len());
    for (r, decision) in rows.iter().zip(decisions) {
        let goal_state = r
            .try_get::<Option<String>, _>("goal_state_binding")
            .ok()
            .flatten();
        // Approving any open unblock wakes a goal that sits in a parked state.
        let goal_parked = decision
            .goal_id
            .as_ref()
            .map(|_| crate::decisions_effects::goal_state_is_parked(goal_state.as_deref()));
        let mut presentation = present_decision_for_goal(&decision, goal_parked);
        let open = decision.goal_id.as_ref().and_then(|g| open_unblocks.get(g));
        let security_goal = r
            .try_get::<Option<String>, _>("review_metadata")
            .ok()
            .flatten()
            .and_then(|metadata| serde_json::from_str::<serde_json::Value>(&metadata).ok())
            .is_some_and(|metadata| crate::security_autopatch::is_security_goal(&metadata));
        let ends_goal = crate::decisions_effects::reject_ends_goal_in(
            &decision.kind,
            &decision.payload,
            goal_state.as_deref(),
            open.is_some_and(|count| *count > 1),
            security_goal,
        );
        if ends_goal && security_goal {
            presentation.effects.insert(
                "reject".to_string(),
                crate::decisions_effects::DECLINE_FIX_EFFECT.to_string(),
            );
        }
        if goal_parked == Some(true) && !ends_goal {
            // The goal waits on another open unblock, so a reject of this one
            // is only recorded, as for a goal that is not parked.
            presentation.effects.extend(
                crate::decisions_effects::answer_effects_for_goal(
                    &decision.kind,
                    &decision.payload,
                    Some(false),
                )
                .remove_entry("reject"),
            );
        }
        presentation.reject_ends_goal = Some(ends_goal);
        items.push(OpenDecisionItem {
            presentation,
            goal_title: r.get("goal_title"),
            decision,
        });
    }
    Ok(items)
}

pub async fn inbox_summary(pool: &Pool<Sqlite>) -> Result<InboxSummary, String> {
    let total_pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM decisions WHERE status = 'open'")
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
    let handled_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM decisions WHERE status != 'open'")
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
    // #464/#515: ONE definition of "in flight" everywhere. This must match
    // `cards::list_active_goals` (the `/api/goals/active` source the dashboard
    // uses): ACTIVE_BINDINGS states, parked (needs_human_attention) and
    // archived excluded. It previously counted only `in_progress` without the
    // parked filter — a different number than the list right next to it.
    let placeholders = vec!["?"; crate::goal_state::GoalState::ACTIVE_BINDINGS.len()].join(", ");
    let goals_sql = format!(
        "SELECT COUNT(*) FROM cards c JOIN board_columns bc ON c.column_id = bc.id \
         WHERE c.card_type = 'goal' AND c.archived_at IS NULL \
           AND bc.state_binding IN ({}) \
           AND COALESCE(json_extract(c.metadata_json, '$.needs_human_attention'), 0) = 0",
        placeholders
    );
    // `placeholders` is just N repetitions of the literal "?" (N = the fixed
    // ACTIVE_BINDINGS array length) joined by ", " — no external data reaches
    // the SQL text; each binding is still a real bound value below.
    let mut goals_q = sqlx::query_scalar(sqlx::AssertSqlSafe(goals_sql));
    for b in crate::goal_state::GoalState::ACTIVE_BINDINGS {
        goals_q = goals_q.bind(*b);
    }
    let goals_in_flight: i64 = goals_q.fetch_one(pool).await.map_err(|e| e.to_string())?;
    let goals_needing_attention: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cards c \
         WHERE c.card_type = 'goal' AND c.archived_at IS NULL \
           AND COALESCE(json_extract(c.metadata_json, '$.needs_human_attention'), 0) = 1",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    let oldest_pending_at: Option<String> =
        sqlx::query_scalar("SELECT MIN(created_at) FROM decisions WHERE status = 'open'")
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;

    let handled = handled_since(pool, handled_window_start(chrono::Utc::now(), None)).await?;

    Ok(InboxSummary {
        total_pending,
        handled_count,
        handled,
        goals_in_flight,
        goals_needing_attention,
        oldest_pending_at,
    })
}

/// A resolved decision joined with its audit rows (history endpoint).
#[derive(Debug, Clone, Serialize)]
pub struct HistoryItem {
    pub seq: i64,
    pub outcome: String,
    pub audit_acted_by: String,
    pub audit_created_at: String,
    #[serde(flatten)]
    pub decision: Decision,
    /// The goal's full title, when the decision is about a goal.
    pub goal_title: Option<String>,
    #[serde(flatten)]
    pub presentation: DecisionPresentation,
}

/// Resolved decisions joined with audit rows, cursor-paginated on audit.seq
/// (descending; pass `before` = the smallest seq from the previous page).
pub async fn decision_history(
    pool: &Pool<Sqlite>,
    limit: i64,
    before: Option<i64>,
) -> Result<Vec<HistoryItem>, String> {
    let limit = limit.clamp(1, 200);
    let before = before.unwrap_or(i64::MAX);
    let rows = sqlx::query(
        "SELECT a.seq, a.outcome, a.acted_by AS audit_acted_by, \
                a.created_at AS audit_created_at, \
                d.id, d.kind, d.goal_id, d.project_id, d.tier, d.headline, d.detail, \
                d.payload_json, d.rank, d.status, d.answer, d.answer_note, \
                d.answer_choice_id, d.answer_input, d.acted_by, d.created_at, d.resolved_at, \
                c.title AS goal_title \
         FROM decision_audit a JOIN decisions d ON a.decision_id = d.id \
         LEFT JOIN cards c ON d.goal_id = c.id \
         WHERE d.status != 'open' AND a.seq < ? \
         ORDER BY a.seq DESC LIMIT ?",
    )
    .bind(before)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    Ok(rows
        .iter()
        .map(|r| {
            let decision = row_to_decision(r);
            HistoryItem {
                seq: r.get("seq"),
                outcome: r.get("outcome"),
                audit_acted_by: r.get("audit_acted_by"),
                audit_created_at: r.get("audit_created_at"),
                goal_title: r.get("goal_title"),
                presentation: present_decision(&decision),
                decision,
            }
        })
        .collect())
}

// ── Inbox presentation: summary, effects, technical (modal redesign) ────────

/// The raw, technical side of a decision, for the modal's collapsed
/// "Technical details". Never rendered as the body.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DecisionTechnical {
    /// The daemon's verbatim `detail`.
    pub detail: String,
    pub decision_id: String,
    pub kind: String,
    pub tier: i64,
    pub goal_id: Option<String>,
    pub project_id: Option<String>,
    /// The last error the producer recorded, when one can be found.
    pub last_error: Option<String>,
}

/// Additive, read-only fields the inbox modal renders. Flattened into every
/// list and history item, so older UIs simply ignore them.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DecisionPresentation {
    /// Plain-language cause, at most two sentences, no IDs. `None` when the
    /// kind has nothing clearer to say than its headline.
    pub summary: Option<String>,
    /// Allowed answer id → one sentence saying what that answer does. Built
    /// by `decisions_effects::answer_effects`, next to the effect arms.
    pub effects: std::collections::BTreeMap<String, String>,
    /// Whether `reject` cancels the decision's goal for good, which for the
    /// review of a security fix declines the fix
    /// (`decisions_effects::reject_ends_goal`). `None` when the goal's state
    /// was not read, which only the list of open decisions does.
    pub reject_ends_goal: Option<bool>,
    pub technical: DecisionTechnical,
}

/// Build the modal's presentation fields for one decision row, without
/// reading its goal's state (see [`present_decision_for_goal`]).
pub fn present_decision(decision: &Decision) -> DecisionPresentation {
    present_decision_for_goal(decision, None)
}

/// [`present_decision`] for a caller that read the goal's current state:
/// `goal_parked` says whether the decision's goal is paused on it right now.
/// What an unblock's answers do depends on that — rejecting one cancels only a
/// goal that is paused on it (D8) — so the effect sentences follow it. `None`
/// keeps [`crate::decisions_effects::answer_effects`]'s default reading.
pub fn present_decision_for_goal(
    decision: &Decision,
    goal_parked: Option<bool>,
) -> DecisionPresentation {
    let effects = match (decision.goal_id.is_some(), goal_parked) {
        (true, Some(parked)) => crate::decisions_effects::answer_effects_for_goal(
            &decision.kind,
            &decision.payload,
            Some(parked),
        ),
        (has_goal, _) => {
            crate::decisions_effects::answer_effects(&decision.kind, &decision.payload, has_goal)
        }
    };
    DecisionPresentation {
        summary: summarize_decision(
            &decision.kind,
            &decision.payload,
            decision.goal_id.is_some(),
            &decision.headline,
            &decision.detail,
        ),
        effects,
        reject_ends_goal: None,
        technical: DecisionTechnical {
            detail: decision.detail.clone(),
            decision_id: decision.id.clone(),
            kind: decision.kind.clone(),
            tier: decision.tier,
            goal_id: decision.goal_id.clone(),
            project_id: decision.project_id.clone(),
            last_error: last_error_of(&decision.payload, &decision.detail),
        },
    }
}

/// A decision's headline with the goal it is about, for every consumer that
/// carries the headline ALONE — a Brain memory, a spoken read-back, a chat
/// summary line, a digest. D1 made goal park and review headlines title-free
/// ("Goal ran out of time and needs your direction") because the inbox joins
/// the full title in as `goal_title`; anything without that join must add it
/// back, or every park of one kind reads identically and no memory of the
/// user's answer can be tied to the goal it was about. Unchanged when there is
/// no title or the headline already names it (legacy headlines quoted it).
pub fn headline_with_goal(headline: &str, goal_title: Option<&str>) -> String {
    match goal_title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) if !headline.contains(title) => format!("{headline} (goal: {title})"),
        _ => headline.to_string(),
    }
}

/// The title of the goal card a decision is about. Best-effort: a missing
/// card or a failed read is `None`, and the caller keeps the bare headline.
pub async fn goal_title_of(pool: &Pool<Sqlite>, goal_id: Option<&str>) -> Option<String> {
    let goal_id = goal_id?;
    crate::cards::get_card(pool, goal_id)
        .await
        .ok()
        .flatten()
        .map(|card| card.title)
}

/// [`headline_with_goal`] for a decision row, reading its goal's title.
pub async fn decision_subject(pool: &Pool<Sqlite>, decision: &Decision) -> String {
    let title = goal_title_of(pool, decision.goal_id.as_deref()).await;
    headline_with_goal(&decision.headline, title.as_deref())
}

/// The recorded last error: a scheduled job's `payload.last_error`, else the
/// text after the `Last error: ` marker `exhaust_and_park` writes into
/// `detail`.
fn last_error_of(payload: &serde_json::Value, detail: &str) -> Option<String> {
    if let Some(e) = payload.get("last_error").and_then(|v| v.as_str()) {
        let e = e.trim();
        if !e.is_empty() {
            return Some(e.to_string());
        }
    }
    detail
        .split_once("Last error: ")
        .map(|(_, rest)| rest.trim().to_string())
        .filter(|e| !e.is_empty() && e != "(none recorded)")
}

/// "4 min", "45 seconds", "1 h 5 min".
fn plain_duration(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs} seconds");
    }
    let mins = (secs + 30) / 60;
    if mins < 60 {
        return format!("{mins} min");
    }
    let (h, m) = (mins / 60, mins % 60);
    if m == 0 {
        format!("{h} h")
    } else {
        format!("{h} h {m} min")
    }
}

/// "950", "120k", "1.5M".
fn plain_count(n: u64) -> String {
    if n >= 1_000_000 {
        let tenths = (n + 50_000) / 100_000;
        if tenths.is_multiple_of(10) {
            format!("{}M", tenths / 10)
        } else {
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    } else if n >= 1_000 {
        format!("{}k", (n + 500) / 1_000)
    } else {
        n.to_string()
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The leading `N` of an `N commit(s) …` salvage note.
fn leading_commit_count(text: &str) -> Option<u64> {
    let idx = text.find(" commit(s)")?;
    let digits: String = text
        .get(..idx)?
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

/// The salvage receipt outcome for a branch whose commits are already on the
/// project's trunk (`orchestrator::maybe_salvage_committed_work`).
const SALVAGE_ALREADY_LANDED: &str = "salvage_skipped_already_landed";
/// The salvage receipt outcome for a goal with no recorded dispatch baseline:
/// salvage could not measure anything, so nothing may be claimed about it.
const SALVAGE_NO_BASELINE: &str = "salvage_skipped_no_baseline";

/// One sentence on what salvage found, from the structured payload (D2) or,
/// for rows minted before it existed, the salvage note inside `detail`.
///
/// "It made no changes worth keeping" is said only when salvage actually
/// measured zero commits and nothing was held back: a branch already on the
/// trunk DID land its work, a missing baseline means nothing was measured, and
/// uncommitted changes the credential guard quarantined are real work still
/// sitting in the kept worktree.
fn salvage_sentence(payload: &serde_json::Value, detail: &str) -> Option<String> {
    let (outcome, commits, quarantined) = match payload.get("salvage") {
        Some(s) => (
            s.get("outcome")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            s.get("commits_past_baseline").and_then(|v| v.as_u64()),
            s.get("uncommitted_work_quarantined")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        ),
        None => {
            let lower = detail.to_ascii_lowercase();
            if !lower.contains("salvage") {
                return None;
            }
            let outcome = if lower.contains("salvage verify failed")
                || lower.contains("did not report a genuine")
            {
                "salvage_verify_failed"
            } else if lower.contains("nothing left to land") {
                SALVAGE_ALREADY_LANDED
            } else if lower.contains("no dispatch baseline recorded") {
                SALVAGE_NO_BASELINE
            } else {
                ""
            };
            let commits = if lower.contains("no commits past the dispatch baseline") {
                Some(0)
            } else {
                lower
                    .split("salvage:")
                    .nth(1)
                    .and_then(leading_commit_count)
            };
            let quarantined = lower
                .contains(&crate::goal_transition::QUARANTINED_WORK_MARKER.to_ascii_lowercase());
            (outcome.to_string(), commits, quarantined)
        }
    };
    if outcome.contains("verify_failed") || outcome.contains("verify_timed_out") {
        return Some("Its changes did not pass their checks.".to_string());
    }
    if quarantined {
        return Some(
            "It left unsaved changes that looked like they held a password or key; they are \
             kept for you to check."
                .to_string(),
        );
    }
    if outcome == SALVAGE_ALREADY_LANDED {
        return Some("Its changes have already landed.".to_string());
    }
    if outcome == SALVAGE_NO_BASELINE {
        return None;
    }
    match commits {
        Some(0) => Some("It made no changes worth keeping.".to_string()),
        Some(n) => Some(format!(
            "It left {} that {} not landed yet.",
            plural(n, "saved change", "saved changes"),
            if n == 1 { "has" } else { "have" }
        )),
        None => None,
    }
}

/// Resolve an unblock's specific cause: the structured `payload.cause` when
/// the producer recorded one, else a keyword read of the legacy headline and
/// detail. `None` = a plain stuck goal with no more specific story.
fn unblock_cause(
    payload: &serde_json::Value,
    reason: &str,
    headline: &str,
    detail: &str,
) -> Option<UnblockCause> {
    if let Some(cause) = payload
        .get("cause")
        .and_then(|c| serde_json::from_value::<UnblockCause>(c.clone()).ok())
    {
        return Some(cause);
    }
    let text = format!("{headline}\n{detail}").to_ascii_lowercase();
    if reason == "wallclock_cap" {
        // A park the run imposed from outside (a shutdown, a stall, the run's
        // own time limit) is not the goal running out of time at all. No
        // `UnblockCause` describes it; `summarize_decision` explains it from
        // the same last-error prefix.
        return match crate::goal_transition::TimeoutPark::in_text(&text) {
            Some(crate::goal_transition::TimeoutPark::AttemptBound) => {
                Some(UnblockCause::AttemptTimeout)
            }
            Some(_) => None,
            None => Some(UnblockCause::WallBudget),
        };
    }
    if reason != "stuck" {
        return None;
    }
    let cause = if text.contains("runaway-loop guard") || text.contains("stuck in a loop") {
        UnblockCause::RunawayLoop
    } else if text.contains("blocked from committing a credential")
        || text.contains("credential guard")
    {
        UnblockCause::CredentialBlocked
    } else if text.contains("held repeatedly") || text.contains("held twice") {
        UnblockCause::HeldRepeatedly
    } else if text.contains("not confirmed by its reviewer") {
        UnblockCause::ReviewerNotConfirmed
    } else if text.contains("could not be fast-forwarded") || text.contains("could not land") {
        UnblockCause::MergeConflict
    } else if text.contains("spend authorization") {
        UnblockCause::SpendBlocked
    } else if text.contains("stalled after a headless gate") {
        UnblockCause::Stalled
    } else if text.contains("auto-land") || text.contains("auto land") {
        UnblockCause::AutoLandRefused
    } else {
        return None;
    };
    Some(cause)
}

/// `orchestrator::headless_escalate_policy`'s park reason: a headless worker
/// escalated a question no policy may answer for the user.
const HEADLESS_ESCALATION_PARK_NOTE: &str = "escalated without a headless-resolvable option";
/// The hold path's park reason when the goal's worktree could not be inspected
/// twice running (`orchestrator`'s done-hold; its caller says "The goal is not
/// done").
const UNINSPECTABLE_WORKTREE_PARK_NOTE: &str = "could not inspect the goal worktree";

/// The first sentence for a wall-clock park the run imposed from outside (a
/// shutdown, a stall, the run's own time limit). The goal never ran out of its
/// own time, so no "Ran out of time" sentence may describe it — least of all
/// "each attempt gets 0 seconds", which is what the shutdown sweep's `secs = 0`
/// used to read as.
fn stopped_by_run_sentence(headline: &str, detail: &str) -> String {
    use crate::goal_transition::TimeoutPark;
    let text = format!("{headline}\n{detail}").to_ascii_lowercase();
    match TimeoutPark::in_text(&text) {
        Some(TimeoutPark::Shutdown) => {
            "Paused because the run shut down while it was still working."
        }
        Some(TimeoutPark::Stalled) => "Paused because the run found its worker stalled.",
        Some(TimeoutPark::RunTimeLimit) => {
            "Paused because the run reached its own time limit while it was still working."
        }
        Some(TimeoutPark::AttemptBound) | None => "Paused before it could finish.",
    }
    .to_string()
}

/// How an `approve_review` headline begins when the attempt under review did
/// not end with its worker declaring it done
/// (`dispatch_brief::unfinished_review_wording`).
pub const UNFINISHED_REVIEW_HEADLINE_PREFIX: &str = "Review unfinished work:";

/// The plain-language cause for a decision (the modal's ④). A small
/// classifier over `kind` + `payload`, falling back to the legacy `detail`
/// text for rows minted before the structured fields existed. At most two
/// sentences, no IDs, no jargon. `None` when there is nothing clearer to say
/// than the headline.
pub fn summarize_decision(
    kind: &str,
    payload: &serde_json::Value,
    has_goal: bool,
    headline: &str,
    detail: &str,
) -> Option<String> {
    let join = |first: String, second: Option<String>| match second {
        Some(s) => format!("{first} {s}"),
        None => first,
    };
    match kind {
        "unblock" => {
            if payload["reason"] == CONSECUTIVE_FAILURE_LIMIT {
                let n = payload["failure_count"].as_u64().unwrap_or(3);
                return Some(format!(
                    "This scheduled job failed {n} times in a row, so its runs are paused."
                ));
            }
            // Worker escalations (`decision_inbox::sink`) stamp their kind.
            if detail.contains("escalate_kind: credential") {
                return Some(
                    "The worker needs a password, key or sign-in it doesn't have, so it \
                     stopped to ask you."
                        .to_string(),
                );
            }
            if detail.contains("escalate_kind: information") {
                return Some(
                    "The worker stopped to ask you a question before going further.".to_string(),
                );
            }
            let reason = payload["reason"].as_str().unwrap_or("stuck");
            let spent = payload["spent"].as_u64();
            let cap = payload["cap"].as_u64();
            if !has_goal {
                if reason == "attempt_cap" && detail.starts_with("Scheduled job") {
                    return Some(match spent {
                        Some(n) => format!(
                            "A scheduled job kept failing and used all {} of its retries.",
                            n
                        ),
                        None => {
                            "A scheduled job kept failing and used all its retries.".to_string()
                        }
                    });
                }
                return None;
            }
            let salvage = salvage_sentence(payload, detail);
            let cause = unblock_cause(payload, reason, headline, detail);
            let lower_detail = detail.to_ascii_lowercase();
            let first = match (reason, cause) {
                // `park_refused_goal`'s non-landing parks carry no cause: the
                // work is not finished, so never say it is. Rows the shared
                // rail minted before it took a cause were all stamped
                // `auto_land_refused`, so the park's own reason wins over that
                // stamp.
                ("stuck", None | Some(UnblockCause::AutoLandRefused))
                    if lower_detail.contains(HEADLESS_ESCALATION_PARK_NOTE) =>
                {
                    "The worker asked something only you can answer, so the goal is paused."
                        .to_string()
                }
                ("stuck", None | Some(UnblockCause::AutoLandRefused))
                    if lower_detail.contains(UNINSPECTABLE_WORKTREE_PARK_NOTE) =>
                {
                    "Its work couldn't be checked, so the goal was paused before it was done."
                        .to_string()
                }
                // `handle_goal_timeout`'s SIGTERM sweep used to record its
                // `secs = 0` as a per-attempt cap: never "each attempt
                // gets 0 seconds".
                (_, Some(UnblockCause::AttemptTimeout)) if cap == Some(0) => {
                    "Paused because the run stopped this attempt before it finished.".to_string()
                }
                (_, Some(UnblockCause::AttemptTimeout)) => match cap {
                    Some(c) => format!(
                        "Ran out of time: each attempt gets {}, and this one used all of it.",
                        plain_duration(c)
                    ),
                    None => "Ran out of time: this attempt used all the time it had.".to_string(),
                },
                (_, Some(UnblockCause::WallBudget)) => match (spent, cap) {
                    (Some(s), Some(c)) if s < c => format!(
                        "Ran out of time: this goal has {} in total, and too little is left \
                         for another attempt.",
                        plain_duration(c)
                    ),
                    (_, Some(c)) => format!(
                        "Ran out of time: this goal has {} in total, and it has used all of it.",
                        plain_duration(c)
                    ),
                    _ => "Ran out of time: this goal has used its whole time budget.".to_string(),
                },
                (_, Some(UnblockCause::ReviewRejected)) => match cap {
                    Some(c) => format!(
                        "The work was sent back in review until it used all {}.",
                        plural(c, "attempt", "attempts")
                    ),
                    None => {
                        "The work was sent back in review until it ran out of attempts.".to_string()
                    }
                },
                (_, Some(UnblockCause::AutoLandRefused)) => {
                    "The work is finished, but it wasn't allowed to land on its own.".to_string()
                }
                (_, Some(UnblockCause::CredentialBlocked)) => {
                    "The worker tried to commit something that looks like a password or key, \
                     so it was stopped."
                        .to_string()
                }
                (_, Some(UnblockCause::RunawayLoop)) => {
                    return Some(
                        "The worker kept repeating the same steps, so it was stopped. Its work \
                         so far is kept."
                            .to_string(),
                    )
                }
                (_, Some(UnblockCause::HeldRepeatedly)) => {
                    "The work was held back more than once because it couldn't be verified."
                        .to_string()
                }
                (_, Some(UnblockCause::ReviewerNotConfirmed)) => {
                    "An independent reviewer didn't confirm the work, so it was not landed."
                        .to_string()
                }
                (_, Some(UnblockCause::MergeConflict)) => {
                    return Some(
                        "The finished work couldn't be merged automatically. It needs a manual \
                         merge or rebase."
                            .to_string(),
                    )
                }
                (_, Some(UnblockCause::SpendBlocked)) => {
                    "A spending limit stopped this goal before it could continue.".to_string()
                }
                (_, Some(UnblockCause::Stalled)) => {
                    "The goal stopped making progress after a spending check.".to_string()
                }
                (_, Some(UnblockCause::NoProgress)) => {
                    "Two attempts in a row changed nothing, so it was stopped before spending more."
                        .to_string()
                }
                ("attempt_cap", None) => match cap {
                    Some(c) => format!(
                        "Used all {} without finishing.",
                        plural(c, "attempt", "attempts")
                    ),
                    None => "Used all its attempts without finishing.".to_string(),
                },
                ("token_budget", None) => match cap {
                    Some(c) => format!(
                        "Ran out of budget: it used its whole allowance of {} tokens.",
                        plain_count(c)
                    ),
                    None => "Ran out of its token budget.".to_string(),
                },
                ("refinement_budget", None) => match cap {
                    Some(c) => format!(
                        "Its checks kept failing: it was sent back to fix them {}, which is \
                         the limit.",
                        plural(c, "time", "times")
                    ),
                    None => {
                        "Its checks kept failing, and it reached the limit on retries.".to_string()
                    }
                },
                // `unblock_cause` leaves a wall-clock park uncaused only when
                // the run stopped the goal from outside.
                ("wallclock_cap", None) => stopped_by_run_sentence(headline, detail),
                _ => {
                    "The goal got stuck and paused so you can decide what happens next.".to_string()
                }
            };
            Some(join(first, salvage))
        }
        // A review of an attempt that stopped before its worker declared it
        // done (`dispatch_brief::unfinished_review_wording`) must not be
        // summarised as finished.
        "approve_review" if headline.starts_with(UNFINISHED_REVIEW_HEADLINE_PREFIX) => Some(
            "The worker stopped before saying this was done, so it is waiting for review as \
             unfinished work."
                .to_string(),
        ),
        "approve_review" if headline == crate::security_autopatch::SHIP_HEADLINE => {
            Some("Security fix ready — tests pass, independent review approved. Ship?".to_string())
        }
        "approve_review" => Some("The work is finished and waiting for your review.".to_string()),
        // No persona name in these: the agent's name is per-user
        // (`PrimaryPersona::display_name()`), and the sentences read fine
        // without one.
        "malformed" => {
            Some("This request was filed incorrectly, so it can't be acted on.".to_string())
        }
        "capability_gap" => Some(
            "There was no tool for this, so this asks whether one should be added.".to_string(),
        ),
        "regression_proposal" => Some(
            "This would turn a past failure into a test, so it gets caught if it happens again."
                .to_string(),
        ),
        "tool_approval" => Some("A tool call is waiting for your permission to run.".to_string()),
        "session_gate" => {
            Some("A terminal session paused at a step that needs your permission.".to_string())
        }
        _ => None,
    }
}

// ── Answering ───────────────────────────────────────────────────────────────

/// Proof that a specific decision was answered by an authorized actor.
///
/// Non-Copy, non-Clone, private fields, private constructor: the ONLY way to
/// obtain one is [`answer_decision`] succeeding against a real `decisions`
/// row. Consumed by value by the goal-transition guard, so each answer
/// authorizes at most one gated effect.
#[derive(Debug)]
pub struct DecisionProof {
    decision_id: String,
    kind: String,
    goal_id: Option<String>,
    tier: i64,
    answer: String,
    acted_by: String,
    /// Harness loop, Lane V2: `approve_review`'s `minting_session_id`
    /// (`ApproveReviewPayload`), read straight off the raw payload rather
    /// than a full typed deserialize — mirrors how the roadmap-approval
    /// binding (Lane R2) reads its own `minting_session_id` from
    /// `payload_json` rather than trusting a second strict parse. `None` for
    /// every decision kind that doesn't carry this field, and for every
    /// `approve_review` payload minted before this field existed.
    minting_session_id: Option<String>,
}

impl DecisionProof {
    /// Reconstitute the capability for a durable effect from its answered row.
    ///
    /// Kept crate-private so callers outside `permagent` still cannot mint a
    /// proof. The outbox drain is the only retry path that needs this.
    pub(crate) fn from_answered_row(decision: &Decision) -> Option<Self> {
        if decision.status != "answered" {
            return None;
        }
        Some(Self {
            decision_id: decision.id.clone(),
            kind: decision.kind.clone(),
            goal_id: decision.goal_id.clone(),
            tier: decision.tier,
            answer: decision.answer.clone()?,
            acted_by: decision.acted_by.clone()?,
            minting_session_id: decision
                .payload
                .get("minting_session_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        })
    }

    pub fn decision_id(&self) -> &str {
        &self.decision_id
    }
    pub fn kind(&self) -> &str {
        &self.kind
    }
    pub fn goal_id(&self) -> Option<&str> {
        self.goal_id.as_deref()
    }
    pub fn tier(&self) -> i64 {
        self.tier
    }
    pub fn answer(&self) -> &str {
        &self.answer
    }
    pub fn acted_by(&self) -> &str {
        &self.acted_by
    }
    pub fn minting_session_id(&self) -> Option<&str> {
        self.minting_session_id.as_deref()
    }
}

/// The `choice_id` stored with a `reject` when the user agreed that it cancels
/// the goal, or declines the security fix, for good. The reject arms do neither
/// without it, however late they run. Whoever answers for the user sets it, only
/// after asking them and only where `decisions_effects::reject_ends_goal`
/// holds; never copy it from a request. Stored rows carry this value, so it
/// must not change.
pub const END_GOAL_CONSENT: &str = "end_goal";

/// The answer body for a decision.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DecisionAnswer {
    pub answer: String,
    pub note: Option<String>,
    pub choice_id: Option<String>,
    pub input_text: Option<String>,
}

/// Errors from answering a decision, discriminated for HTTP status mapping.
#[derive(Debug)]
pub enum AnswerError {
    /// Decision id does not exist (404).
    NotFound,
    /// Decision is not open (409); carries the current status.
    AlreadyResolved(String),
    /// Actor is not authorized for this tier (403).
    Forbidden(String),
    /// The answering session is the subject of the decision — it did, or is
    /// doing, the very work this decision judges (403). Separation of duties
    /// (D30): no session approves its own work, whatever tier it holds.
    SelfReference(String),
    /// Request is invalid (400).
    Invalid(String),
    /// Database failure (500).
    Db(String),
}

/// Answers that have a real consumer for each decision kind. This is checked
/// before the open → answered transaction so an unsupported shape remains
/// retryable instead of closing a card whose effect cannot be delivered.
fn answer_allowed_for_kind(kind: &str, answer: &str) -> bool {
    match kind {
        "approve_review"
        | "risk_gate"
        | "enrichment_proposal"
        | "project_intel_proposal"
        | "file_to_project"
        | "model_upgrade"
        | "config_change_proposal"
        | "tool_approval"
        | "session_gate"
        | "person_merge_proposal"
        | "person_delete_proposal"
        | "council_action"
        | "malformed" => matches!(answer, "approve" | "reject"),
        "unblock" => matches!(answer, "approve" | "reject" | "input"),
        "choice" => matches!(answer, "choice" | "reject"),
        "automation_proposal" => matches!(answer, "approve" | "reject" | "edit"),
        // D5: `regression_proposal` approve writes the eval task and reject is
        // an explicit no-write arm (decisions_effects). `capability_gap` has no
        // effect arm at all: both answers are records the user can use to
        // close the card, and `decisions_effects::answer_effects` says so.
        "regression_proposal" | "capability_gap" => matches!(answer, "approve" | "reject"),
        _ => false,
    }
}

/// The answers the HTTP answer route accepts for this decision. Mirrors
/// [`answer_allowed_for_kind`] plus the scheduled-job carve-out: a
/// scheduled-job `unblock` is routed to `scheduler::scheduled_job_resume`,
/// which takes only approve/reject. The inbox's `effects` map is keyed on
/// exactly this list.
pub fn allowed_answers(kind: &str, payload: &serde_json::Value) -> Vec<&'static str> {
    if kind == "unblock" && payload["reason"] == CONSECUTIVE_FAILURE_LIMIT {
        return vec!["approve", "reject"];
    }
    VALID_ANSWERS
        .iter()
        .copied()
        .filter(|a| answer_allowed_for_kind(kind, a))
        .collect()
}

impl std::fmt::Display for AnswerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "Decision not found"),
            Self::AlreadyResolved(s) => write!(f, "Decision already resolved (status: {})", s),
            Self::Forbidden(s) => write!(f, "Forbidden: {}", s),
            Self::SelfReference(s) => write!(f, "Forbidden (self-reference): {}", s),
            Self::Invalid(s) => write!(f, "Invalid: {}", s),
            Self::Db(s) => write!(f, "Database error: {}", s),
        }
    }
}

/// Answer an open decision: tier gate → atomic open→answered flip (409 on
/// race) → audit append → mint [`DecisionProof`].
///
/// Actor attribution (S5): HTTP = 'jesse', Henry in-process = 'henry-policy',
/// timers = 'system'. Tier 2 requires 'jesse'; Tier 1 requires 'jesse' or
/// 'henry-policy'.
pub async fn answer_decision(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    answer: &DecisionAnswer,
    acted_by: &str,
) -> Result<(Decision, DecisionProof), AnswerError> {
    answer_decision_inner(pool, decision_id, answer, acted_by, None, None).await
}

/// Answer a decision while durably recording the authenticated HTTP principal.
///
/// `acted_by` remains the policy actor used by tier gating; `principal` is the
/// master credential label or paired-device id used only for audit attribution.
pub async fn answer_decision_with_principal(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    answer: &DecisionAnswer,
    acted_by: &str,
    principal: &str,
) -> Result<(Decision, DecisionProof), AnswerError> {
    answer_decision_inner(pool, decision_id, answer, acted_by, Some(principal), None).await
}

/// Answer a decision on behalf of a named in-process session.
///
/// Identical to [`answer_decision_with_principal`] except that the answering
/// session is declared, which arms the separation-of-duties check: a session
/// may not answer a decision that judges its own work (D30). Every in-process
/// caller — the chat `answer_decisions` tool above all — should use this rather
/// than the anonymous variants, so the block has something to compare against.
pub async fn answer_decision_as_session(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    answer: &DecisionAnswer,
    acted_by: &str,
    principal: &str,
    answering_session_id: &str,
) -> Result<(Decision, DecisionProof), AnswerError> {
    answer_decision_inner(
        pool,
        decision_id,
        answer,
        acted_by,
        Some(principal),
        Some(answering_session_id),
    )
    .await
}

/// Auto-answer a JUST-CREATED `roadmap_create` choice decision on behalf of
/// an unattended `GooseMode::Auto` launch (harness R1 repair). Deliberately a
/// separate, narrower code path from [`answer_decision_as_session`] and the
/// rest of the `answer_decision*` family — it does not touch [`VALID_ACTORS`]
/// or the tier gate those share, so [`ACTOR_AUTO_LAUNCH`] remains permanently
/// unusable through the general answer path (the chat `answer_decisions`
/// tool, any HTTP principal). This function:
///   - only accepts a `choice` decision whose payload names
///     [`PROPOSAL_ROADMAP_CREATE`] and offers an `approve-roadmap` option;
///   - only accepts a decision that is still `open` (no re-answering);
///   - always answers `choice` / `approve-roadmap`, always attributes to
///     [`ACTOR_AUTO_LAUNCH`] — there is no caller-supplied answer or actor to
///     forge.
///
/// The caller (`handle_decompose_roadmap` in `orchestrator.rs`) must check
/// the calling session's `GooseMode` is `Auto` before calling this at all;
/// `create_roadmap`'s consumer independently re-checks that the session
/// *presenting* an `ACTOR_AUTO_LAUNCH`-answered decision for consumption is
/// itself running `GooseMode::Auto` at that moment, so an auto-launch answer
/// minted in one Auto session can never be replayed by, or handed to, an
/// interactive Approve/Chat session.
pub async fn auto_approve_roadmap_launch(
    pool: &Pool<Sqlite>,
    decision_id: &str,
) -> Result<(Decision, DecisionProof), AnswerError> {
    let decision = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;
    if decision.status != "open" {
        return Err(AnswerError::AlreadyResolved(decision.status));
    }
    if decision.kind != "choice" {
        return Err(AnswerError::Invalid(
            "auto-launch approval only applies to 'choice' decisions".to_string(),
        ));
    }
    let payload: ChoicePayload = serde_json::from_value(decision.payload.clone())
        .map_err(|e| AnswerError::Db(format!("stored choice payload unreadable: {}", e)))?;
    if payload.proposal.as_deref() != Some(PROPOSAL_ROADMAP_CREATE) {
        return Err(AnswerError::Invalid(
            "auto-launch approval only applies to roadmap_create proposals".to_string(),
        ));
    }
    if !payload.options.iter().any(|o| o.id == "approve-roadmap") {
        return Err(AnswerError::Invalid(
            "decision does not offer an 'approve-roadmap' option".to_string(),
        ));
    }

    let resolved_at = now_timestamp();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    // Atomic open -> answered, same shape as answer_decision_inner's update:
    // zero rows affected means we lost a race (e.g. a human answered first).
    let result = sqlx::query(
        "UPDATE decisions SET status = 'answered', answer = 'choice', answer_note = ?, \
         answer_choice_id = 'approve-roadmap', answer_input = NULL, acted_by = ?, resolved_at = ?, \
         staged_answer_json = NULL \
         WHERE id = ? AND status = 'open'",
    )
    .bind("Pre-approved: unattended auto-mode launch")
    .bind(ACTOR_AUTO_LAUNCH)
    .bind(&resolved_at)
    .bind(decision_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| AnswerError::Db(e.to_string()))?;
    if result.rows_affected() == 0 {
        return Err(AnswerError::AlreadyResolved("answered".to_string()));
    }

    append_audit_tx_with_principal(
        &mut tx,
        decision_id,
        decision.goal_id.as_deref(),
        ACTOR_AUTO_LAUNCH,
        decision.tier,
        "choice",
        decision
            .payload
            .get("evidence_digest")
            .and_then(|v| v.as_str()),
        None,
    )
    .await
    .map_err(AnswerError::Db)?;

    if let Some(claim_key) = effect_outbox_claim_key(decision_id, &decision.kind) {
        sqlx::query(
            "INSERT OR IGNORE INTO effect_outbox
             (id, claim_key, kind, decision_id, payload_json, status)
             VALUES (?, ?, ?, ?, '{}', 'pending')",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(claim_key)
        .bind(&decision.kind)
        .bind(decision_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;
    }

    tx.commit()
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    crate::events::emit(crate::events::decision_resolved(
        decision_id,
        &decision.kind,
        "choice",
        ACTOR_AUTO_LAUNCH,
        decision.tier,
    ));

    let updated = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;

    let proof = DecisionProof {
        decision_id: decision_id.to_string(),
        kind: decision.kind.clone(),
        goal_id: decision.goal_id.clone(),
        tier: decision.tier,
        answer: "choice".to_string(),
        acted_by: ACTOR_AUTO_LAUNCH.to_string(),
        // Not carried at this level for the roadmap-approval proof: R2's
        // minting-session binding is enforced separately, from the raw
        // `roadmap_approval.minting_session_id` payload field
        // (`orchestrator::materialize_roadmap_transaction_with_budget`), not
        // through `DecisionProof`. Lane V2 reuses that binding for landing
        // via this field instead, so it stays `None` here.
        minting_session_id: None,
    };

    Ok((updated, proof))
}

/// Auto-answer a JUST-CREATED reservation/spend-authorization `choice` gate
/// on behalf of an unattended headless `HeadlessDispatchPolicy` run (harness
/// R2 repair, Lane D1, from Lane F8 forensics 2026-09-10 — fx01 stalled
/// behind exactly this decision, `cost_router::budget::reservation_gate_decision_request`,
/// with no auto-answer path at all: only `roadmap_create` and
/// `approve_review` had one). Same single-use, session-attributed shape as
/// [`auto_approve_roadmap_launch`]/[`auto_approve_headless_goal_review`], but
/// narrower still — this is the one `choice` shape allowed to auto-answer
/// with anything other than a hardcoded literal, because the correct answer
/// depends on real dollar arithmetic, not merely on the decision's kind.
///
/// Scope, in order (never a generic "answer everything"):
///   - only a `choice` decision that is still `open`;
///   - only when its payload carries [`ReservationGatePayload`] — set
///     EXCLUSIVELY by `reservation_gate_decision_request`, so an unrelated
///     `choice` decision that happens to reuse the same three option ids can
///     never match this path;
///   - only when the payload offers a `to_completion` option;
///   - only when the SAME settled + held + requested total the gate itself
///     was built from is still under the run's own HARD ceiling for that
///     scope, read fresh from [`crate::cost_router::budget::load_budget_config`]
///     — never a caller-supplied number, so nothing upstream of this
///     function can talk it into answering past budget. `NeedsGate` (the
///     origin of every decision this function will ever see) only ever
///     fires strictly BETWEEN the softer GATE threshold and the HARD one —
///     a total at or past HARD is `Refused`, a different, non-`choice`
///     failure this function never sees — so this really is "still within
///     the run's remaining authorized budget", not a rubber stamp.
///
/// Always answers `choice` / [`crate::cost_router::budget::GATE_OPTION_TO_COMPLETION`]
/// ("lift the gate for this run") — never `increment` (raises a ceiling) or
/// `stop` (halts work): both are decisions only a human should make.
/// Attributes to [`ACTOR_HEADLESS_POLICY`] — a distinct actor from
/// [`ACTOR_AUTO_LAUNCH`], also excluded from [`VALID_ACTORS`] — so a spend
/// authorization auto-answer is never confused with, or reachable through
/// the same forgery-proof path as, a launch/review auto-answer in the audit
/// trail.
pub async fn auto_approve_reservation_gate(
    pool: &Pool<Sqlite>,
    decision_id: &str,
) -> Result<(Decision, DecisionProof), AnswerError> {
    let decision = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;
    if decision.status != "open" {
        return Err(AnswerError::AlreadyResolved(decision.status));
    }
    if decision.kind != "choice" {
        return Err(AnswerError::Invalid(
            "reservation-gate auto-answer only applies to 'choice' decisions".to_string(),
        ));
    }
    let payload: ChoicePayload = serde_json::from_value(decision.payload.clone())
        .map_err(|e| AnswerError::Db(format!("stored choice payload unreadable: {}", e)))?;
    let Some(gate) = payload.reservation_gate.as_ref() else {
        return Err(AnswerError::Invalid(
            "reservation-gate auto-answer only applies to decisions carrying a \
             reservation_gate payload"
                .to_string(),
        ));
    };
    if !payload
        .options
        .iter()
        .any(|o| o.id == crate::cost_router::budget::GATE_OPTION_TO_COMPLETION)
    {
        return Err(AnswerError::Invalid(
            "decision does not offer a 'to_completion' option".to_string(),
        ));
    }

    let cfg = crate::cost_router::budget::load_budget_config();
    let hard = match gate.scope.as_str() {
        "task" => cfg.task.hard,
        "session" => cfg.session.hard,
        other => {
            return Err(AnswerError::Invalid(format!(
                "reservation-gate payload has an unrecognised scope '{other}'"
            )));
        }
    };
    let projected_total = gate.settled_usd + gate.held_usd + gate.requested_usd;
    if !(projected_total.is_finite() && projected_total < hard) {
        return Err(AnswerError::Invalid(format!(
            "reservation-gate auto-answer refused: settled ${:.2} + held ${:.2} + requested \
             ${:.2} = ${:.2} would reach or exceed the ${:.2} {} hard ceiling",
            gate.settled_usd, gate.held_usd, gate.requested_usd, projected_total, hard, gate.scope
        )));
    }

    let resolved_at = now_timestamp();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    // Atomic open -> answered, same shape as `auto_approve_roadmap_launch`'s
    // update: zero rows affected means we lost a race (e.g. a human answered
    // first).
    let result = sqlx::query(
        "UPDATE decisions SET status = 'answered', answer = 'choice', answer_note = ?, \
         answer_choice_id = ?, answer_input = NULL, acted_by = ?, resolved_at = ?, \
         staged_answer_json = NULL \
         WHERE id = ? AND status = 'open'",
    )
    .bind(format!(
        "Auto-answered by headless policy: settled ${:.2} + held ${:.2} + requested ${:.2} \
         is within the ${:.2} {} hard ceiling",
        gate.settled_usd, gate.held_usd, gate.requested_usd, hard, gate.scope
    ))
    .bind(crate::cost_router::budget::GATE_OPTION_TO_COMPLETION)
    .bind(ACTOR_HEADLESS_POLICY)
    .bind(&resolved_at)
    .bind(decision_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| AnswerError::Db(e.to_string()))?;
    if result.rows_affected() == 0 {
        return Err(AnswerError::AlreadyResolved("answered".to_string()));
    }

    append_audit_tx_with_principal(
        &mut tx,
        decision_id,
        decision.goal_id.as_deref(),
        ACTOR_HEADLESS_POLICY,
        decision.tier,
        "choice",
        None,
        None,
    )
    .await
    .map_err(AnswerError::Db)?;

    if let Some(claim_key) = effect_outbox_claim_key(decision_id, &decision.kind) {
        sqlx::query(
            "INSERT OR IGNORE INTO effect_outbox
             (id, claim_key, kind, decision_id, payload_json, status)
             VALUES (?, ?, ?, ?, '{}', 'pending')",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(claim_key)
        .bind(&decision.kind)
        .bind(decision_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;
    }

    tx.commit()
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    crate::events::emit(crate::events::decision_resolved(
        decision_id,
        &decision.kind,
        "choice",
        ACTOR_HEADLESS_POLICY,
        decision.tier,
    ));

    let updated = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;

    let proof = DecisionProof {
        decision_id: decision_id.to_string(),
        kind: decision.kind.clone(),
        goal_id: decision.goal_id.clone(),
        tier: decision.tier,
        answer: "choice".to_string(),
        acted_by: ACTOR_HEADLESS_POLICY.to_string(),
        minting_session_id: None,
    };

    Ok((updated, proof))
}

/// Auto-answer a JUST-CREATED `approve_review` decision on behalf of an
/// unattended headless Auto goal completion (harness loop, Lane V / V1) —
/// the landing counterpart to [`auto_approve_roadmap_launch`] above, same
/// [`ACTOR_AUTO_LAUNCH`] pattern and the same reasons for being a separate,
/// narrower path rather than a fork of [`answer_decision_inner`]: it does not
/// touch [`VALID_ACTORS`] or the tier gate, so `ACTOR_AUTO_LAUNCH` stays
/// permanently unusable through the general answer path (the chat
/// `answer_decisions` tool, any HTTP principal).
///
/// This function only answers the decision — it does NOT decide whether the
/// goal deserves to land. That judgement belongs entirely to the caller
/// (`orchestrator.rs`'s `auto_land_headless_goal`, which records the basis
/// accepted by its landing policy on the card), and it is re-checked
/// independently once the caller applies the effect this decision authorises:
/// `decisions_effects::apply_decision_effect`'s `approve_review` arm reads
/// `approve_review_verification_status` itself (G4) before it will call
/// `goal_landing::land`. A bug in the caller's judgement can make this
/// function answer a decision it should not have; it can never, by itself,
/// make anything land.
///
/// Accepts only a still-`open` `approve_review` decision belonging to the
/// exact `goal_id` given — a decision for a different goal, a decision of
/// any other kind, or one already resolved (by a human, or a prior call), is
/// rejected rather than answered.
pub async fn auto_approve_headless_goal_review(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    goal_id: &str,
) -> Result<(Decision, DecisionProof), AnswerError> {
    let decision = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;
    if decision.status != "open" {
        return Err(AnswerError::AlreadyResolved(decision.status));
    }
    if decision.kind != "approve_review" {
        return Err(AnswerError::Invalid(
            "headless auto-land only applies to approve_review decisions".to_string(),
        ));
    }
    if decision.goal_id.as_deref() != Some(goal_id) {
        return Err(AnswerError::Invalid(
            "decision does not belong to the given goal".to_string(),
        ));
    }

    let resolved_at = now_timestamp();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    // Atomic open -> answered, same shape as answer_decision_inner's update:
    // zero rows affected means we lost a race (e.g. a human answered first).
    let result = sqlx::query(
        "UPDATE decisions SET status = 'answered', answer = 'approve', answer_note = ?, \
         answer_choice_id = NULL, answer_input = NULL, acted_by = ?, resolved_at = ?, \
         staged_answer_json = NULL \
         WHERE id = ? AND status = 'open'",
    )
    .bind("Auto-approved by unattended headless landing policy")
    .bind(ACTOR_AUTO_LAUNCH)
    .bind(&resolved_at)
    .bind(decision_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| AnswerError::Db(e.to_string()))?;
    if result.rows_affected() == 0 {
        return Err(AnswerError::AlreadyResolved("answered".to_string()));
    }

    append_audit_tx_with_principal(
        &mut tx,
        decision_id,
        decision.goal_id.as_deref(),
        ACTOR_AUTO_LAUNCH,
        decision.tier,
        "approve",
        decision
            .payload
            .get("evidence_digest")
            .and_then(|v| v.as_str()),
        None,
    )
    .await
    .map_err(AnswerError::Db)?;

    if let Some(claim_key) = effect_outbox_claim_key(decision_id, &decision.kind) {
        sqlx::query(
            "INSERT OR IGNORE INTO effect_outbox
             (id, claim_key, kind, decision_id, payload_json, status)
             VALUES (?, ?, ?, ?, '{}', 'pending')",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(claim_key)
        .bind(&decision.kind)
        .bind(decision_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;
    }

    tx.commit()
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    crate::events::emit(crate::events::decision_resolved(
        decision_id,
        &decision.kind,
        "approve",
        ACTOR_AUTO_LAUNCH,
        decision.tier,
    ));

    let updated = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;

    let proof = DecisionProof {
        decision_id: decision_id.to_string(),
        kind: decision.kind.clone(),
        goal_id: decision.goal_id.clone(),
        tier: decision.tier,
        answer: "approve".to_string(),
        acted_by: ACTOR_AUTO_LAUNCH.to_string(),
        // Lane V2: carry whatever `orchestrator::handle_goal_completion`
        // stamped into this decision's payload at creation time (the
        // coordinator session dispatching under a headless auto-land
        // policy), the same way `DecisionProof::from_answered_row` reads it
        // — `goal_transition::check_proof`'s Tier-1 arm compares this against
        // the caller's own `calling_session_id` before ever accepting
        // `ACTOR_AUTO_LAUNCH`.
        minting_session_id: updated
            .payload
            .get("minting_session_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
    };

    Ok((updated, proof))
}

/// Auto-answer a JUST-CREATED [`PROPOSAL_CHECK_APPROVAL`] card on behalf of an
/// unattended `GooseMode::Auto` `skill_run` call (X-skill DAG, S3), gated by
/// the caller behind an explicit policy switch that defaults OFF
/// (`skill_run::HEADLESS_SKILL_RUN_ENV`) — same `ACTOR_AUTO_LAUNCH` pattern as
/// [`auto_approve_roadmap_launch`] and [`auto_approve_headless_goal_review`]
/// above, and the same reasons for being a separate, narrower path rather than
/// a fork of [`answer_decision_inner`]: it does not touch [`VALID_ACTORS`] or
/// the tier gate those share, so `ACTOR_AUTO_LAUNCH` remains permanently
/// unusable through the general answer path.
///
/// Three checks beyond "still open": the decision must be a `choice` naming
/// [`PROPOSAL_CHECK_APPROVAL`], its `check_approval.minting_session_id` must
/// equal `session_id` — a decision `skill_run` opened in one session can never
/// be auto-consumed by another, whether that is a forged call, a replay, or
/// simply a second unattended session in the same project (the same binding
/// [`RoadmapApprovalPayload::minting_session_id`] enforces) — and the card
/// must actually offer [`CHECK_APPROVAL_ONCE`]. The answer is always
/// "approve once": an unattended session can spend a single-use grant on the
/// exact command it already showed the card, never widen the project
/// allowlist — that stays a human-only act, same as everywhere else in this
/// ladder.
///
/// Deliberately does **not** enqueue the generic `check_approval` effect
/// (unlike the two functions above): `skill_run` consumes the returned
/// [`DecisionProof`] by executing the command directly in the same call, so
/// there is nothing left for the async effect drain to apply — enqueuing it
/// anyway would only leave a redundant, never-spent `grant_once` sitting in
/// the project's ladder state.
pub async fn auto_approve_skill_run(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    session_id: &str,
) -> Result<(Decision, DecisionProof), AnswerError> {
    let decision = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;
    if decision.status != "open" {
        return Err(AnswerError::AlreadyResolved(decision.status));
    }
    if decision.kind != "choice" {
        return Err(AnswerError::Invalid(
            "auto-launch approval only applies to 'choice' decisions".to_string(),
        ));
    }
    let payload: ChoicePayload = serde_json::from_value(decision.payload.clone())
        .map_err(|e| AnswerError::Db(format!("stored choice payload unreadable: {}", e)))?;
    if payload.proposal.as_deref() != Some(PROPOSAL_CHECK_APPROVAL) {
        return Err(AnswerError::Invalid(
            "auto-launch skill approval only applies to check_approval proposals".to_string(),
        ));
    }
    let Some(subject) = payload.check_approval.as_ref() else {
        return Err(AnswerError::Invalid(
            "check_approval decision carries no subject to approve".to_string(),
        ));
    };
    if subject.minting_session_id.as_deref() != Some(session_id) {
        return Err(AnswerError::Forbidden(
            "this card was opened by a different session — an unattended approval cannot cross \
             sessions"
                .to_string(),
        ));
    }
    if !payload.options.iter().any(|o| o.id == CHECK_APPROVAL_ONCE) {
        return Err(AnswerError::Invalid(
            "decision does not offer an approve-once option".to_string(),
        ));
    }

    let resolved_at = now_timestamp();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    // Atomic open -> answered, same shape as the other auto-launch answers:
    // zero rows affected means we lost a race (e.g. a human answered first),
    // or this exact proof is being replayed against an already-resolved card.
    let result = sqlx::query(
        "UPDATE decisions SET status = 'answered', answer = 'choice', answer_note = ?, \
         answer_choice_id = ?, answer_input = NULL, acted_by = ?, resolved_at = ?, \
         staged_answer_json = NULL \
         WHERE id = ? AND status = 'open'",
    )
    .bind("Pre-approved: unattended auto-mode skill_run")
    .bind(CHECK_APPROVAL_ONCE)
    .bind(ACTOR_AUTO_LAUNCH)
    .bind(&resolved_at)
    .bind(decision_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| AnswerError::Db(e.to_string()))?;
    if result.rows_affected() == 0 {
        return Err(AnswerError::AlreadyResolved("answered".to_string()));
    }

    append_audit_tx_with_principal(
        &mut tx,
        decision_id,
        decision.goal_id.as_deref(),
        ACTOR_AUTO_LAUNCH,
        decision.tier,
        "choice",
        subject
            .skill_action_digest
            .as_deref()
            .filter(|d| valid_skill_digest(d)),
        None,
    )
    .await
    .map_err(AnswerError::Db)?;

    tx.commit()
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    crate::events::emit(crate::events::decision_resolved(
        decision_id,
        &decision.kind,
        "choice",
        ACTOR_AUTO_LAUNCH,
        decision.tier,
    ));

    let updated = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;

    let proof = DecisionProof {
        decision_id: decision_id.to_string(),
        kind: decision.kind.clone(),
        goal_id: decision.goal_id.clone(),
        tier: decision.tier,
        answer: "choice".to_string(),
        acted_by: ACTOR_AUTO_LAUNCH.to_string(),
        // The exact session this proof was already checked against above
        // (`subject.minting_session_id == Some(session_id)`) — `skill_run`
        // consumes this proof directly in the same call, so there is no
        // second call site that needs to re-derive it from the raw payload
        // the way `from_answered_row` does.
        minting_session_id: Some(session_id.to_string()),
    };

    Ok((updated, proof))
}

/// Does `haystack` mention `needle` anywhere as a string, key, or substring of
/// a string? Decision payloads are free-form JSON — a session id can appear as
/// `worker_session_id`, inside a `run_id`, or embedded in a rendered evidence
/// blob — so the scan is deliberately structural rather than key-specific.
fn json_mentions(haystack: &serde_json::Value, needle: &str) -> bool {
    match haystack {
        serde_json::Value::String(s) => s.contains(needle),
        serde_json::Value::Array(items) => items.iter().any(|v| json_mentions(v, needle)),
        serde_json::Value::Object(map) => map
            .iter()
            .any(|(k, v)| k.contains(needle) || json_mentions(v, needle)),
        _ => false,
    }
}

/// Session ids that have done the work on a goal card — the current
/// `worker_session_id` plus every past attempt in `worker_session_ids`.
///
/// Read from `cards.metadata_json`, the same linkage `recognition.rs` and
/// `goal_transition::goal_spent_tokens` use.
async fn goal_worker_session_ids(pool: &Pool<Sqlite>, goal_id: &str) -> Vec<String> {
    let Ok(Some(meta_json)) =
        sqlx::query_scalar::<_, String>("SELECT metadata_json FROM cards WHERE id = ?")
            .bind(goal_id)
            .fetch_optional(pool)
            .await
    else {
        return Vec::new();
    };
    let Ok(meta) = serde_json::from_str::<serde_json::Value>(&meta_json) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = meta
        .get("worker_session_ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if let Some(sid) = meta.get("worker_session_id").and_then(|v| v.as_str()) {
        if !ids.iter().any(|i| i == sid) {
            ids.push(sid.to_string());
        }
    }
    ids
}

/// Separation of duties: may `answering_session_id` answer `decision`?
///
/// Returns the reason it may not, or `None` when the answer is clean. Two
/// independent tests, either of which disqualifies:
///
/// 1. The decision hangs off a goal card whose worker session — now or on any
///    past attempt — IS the answering session. This is the literal
///    self-approval case: a goal worker approving the review of its own goal.
/// 2. The decision's stored payload mentions the answering session id at all.
///    Anything the payload names as the subject of the decision is work the
///    answering session has a stake in.
///
/// The capability gate in `inbox_tools` should already have kept every worker
/// session away from this function; this is the second, unconditional layer,
/// and it applies to sessions that DO hold the capability.
pub async fn self_reference_conflict(
    pool: &Pool<Sqlite>,
    decision: &Decision,
    answering_session_id: &str,
) -> Option<String> {
    if answering_session_id.is_empty() {
        return None;
    }
    if let Some(goal_id) = decision.goal_id.as_deref() {
        let workers = goal_worker_session_ids(pool, goal_id).await;
        if workers.iter().any(|w| w == answering_session_id) {
            return Some(format!(
                "session {answering_session_id} did the work on goal {goal_id}; \
                 it cannot answer a decision that judges that work"
            ));
        }
    }
    if json_mentions(&decision.payload, answering_session_id) {
        return Some(format!(
            "decision {} names session {answering_session_id} as its subject; \
             a session cannot answer a decision about itself",
            decision.id
        ));
    }
    None
}

/// Shared answer authority gate. Scheduler effects use this before recording
/// intent, while ordinary answers use it before resolving the decision.
pub(crate) async fn check_answer_authority(
    pool: &Pool<Sqlite>,
    decision: &Decision,
    acted_by: &str,
    principal: Option<&str>,
) -> Result<(), AnswerError> {
    if !VALID_ACTORS.contains(&acted_by) {
        return Err(AnswerError::Invalid(format!(
            "unknown actor '{}'",
            acted_by
        )));
    }
    let scheduled =
        decision.kind == "unblock" && decision.payload["reason"] == CONSECUTIVE_FAILURE_LIMIT;
    let tier = if scheduled {
        decision
            .tier
            .max(tier_for_action_class(pool, AUTOMATION_RESUME_SCHEDULE).await)
            .max(2)
    } else {
        decision.tier
    };
    match tier {
        tier if tier >= 2 && acted_by != ACTOR_JESSE => {
            return Err(AnswerError::Forbidden(format!(
                "Tier-2 decisions require acted_by='jesse' (got '{}')",
                acted_by
            )));
        }
        1 if acted_by != ACTOR_JESSE && acted_by != ACTOR_HENRY => {
            return Err(AnswerError::Forbidden(format!(
                "Tier-1 decisions require acted_by 'jesse' or 'henry-policy' (got '{}')",
                acted_by
            )));
        }
        _ => {}
    }

    if scheduled && principal.is_none_or(str::is_empty) {
        return Err(AnswerError::Forbidden(
            "authenticated scheduler answer required".to_string(),
        ));
    }
    Ok(())
}

/// Record refused scheduler authority or target binding without consuming the
/// decision or touching another episode's answer.
pub(crate) async fn audit_schedule_refusal(
    pool: &Pool<Sqlite>,
    decision: &Decision,
    acted_by: &str,
    principal: &str,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    append_audit_tx_with_principal(
        &mut tx,
        &decision.id,
        decision.goal_id.as_deref(),
        acted_by,
        decision.tier,
        "refused",
        None,
        Some(principal),
    )
    .await?;
    tx.commit().await.map_err(|e| e.to_string())
}

async fn answer_decision_inner(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    answer: &DecisionAnswer,
    acted_by: &str,
    principal: Option<&str>,
    answering_session_id: Option<&str>,
) -> Result<(Decision, DecisionProof), AnswerError> {
    if !VALID_ANSWERS.contains(&answer.answer.as_str()) {
        return Err(AnswerError::Invalid(format!(
            "answer must be one of approve|reject|choice|input|edit, got '{}'",
            answer.answer
        )));
    }

    let decision = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;

    if decision.status != "open" {
        return Err(AnswerError::AlreadyResolved(decision.status));
    }

    check_answer_authority(pool, &decision, acted_by, principal).await?;

    if decision.kind == "unblock" && decision.payload["reason"] == CONSECUTIVE_FAILURE_LIMIT {
        return Err(AnswerError::Forbidden(
            "scheduled-job answers require scheduled_job_resume".to_string(),
        ));
    }

    // Separation of duties (D30). Runs for every declared answering session,
    // whatever its tier authority: the reviewer is never the reviewed.
    if let Some(session_id) = answering_session_id {
        if let Some(reason) = self_reference_conflict(pool, &decision, session_id).await {
            tracing::warn!(
                decision_id,
                answering_session_id = session_id,
                acted_by,
                reason = %reason,
                "refused a self-referential decision answer"
            );
            return Err(AnswerError::SelfReference(reason));
        }
    }

    // Kind/answer compatibility. Keep this before opening the write
    // transaction: incompatible answers must leave the decision open.
    if !answer_allowed_for_kind(&decision.kind, &answer.answer) {
        return Err(AnswerError::Invalid(format!(
            "answer '{}' is not supported for decision kind '{}'",
            answer.answer, decision.kind
        )));
    }

    match answer.answer.as_str() {
        "choice" => {
            let choice_id = answer.choice_id.as_deref().ok_or_else(|| {
                AnswerError::Invalid("choice answer requires choice_id".to_string())
            })?;
            let payload: ChoicePayload = serde_json::from_value(decision.payload.clone())
                .map_err(|e| AnswerError::Db(format!("stored choice payload unreadable: {}", e)))?;
            if !payload.options.iter().any(|o| o.id == choice_id) {
                return Err(AnswerError::Invalid(format!(
                    "choice_id '{}' is not one of the offered options",
                    choice_id
                )));
            }
        }
        "input" => {
            if answer.input_text.as_deref().unwrap_or("").is_empty() {
                return Err(AnswerError::Invalid(
                    "answer 'input' requires input_text".to_string(),
                ));
            }
        }
        // approve-with-edits carries the revised draft in input_text.
        "edit" if answer.input_text.as_deref().unwrap_or("").is_empty() => {
            return Err(AnswerError::Invalid(
                "answer 'edit' requires input_text (the revised draft)".to_string(),
            ));
        }
        _ => {}
    }

    let resolved_at = now_timestamp();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    // Atomic open → answered: zero rows affected means we lost a race.
    // `staged_answer_json = NULL`: a proposal is consumed by the commit, and a
    // resolved decision must never carry one (nothing would ever clear it).
    let result = sqlx::query(
        "UPDATE decisions SET status = 'answered', answer = ?, answer_note = ?, \
         answer_choice_id = ?, answer_input = ?, acted_by = ?, resolved_at = ?, \
         staged_answer_json = NULL \
         WHERE id = ? AND status = 'open'",
    )
    .bind(&answer.answer)
    .bind(&answer.note)
    .bind(&answer.choice_id)
    .bind(&answer.input_text)
    .bind(acted_by)
    .bind(&resolved_at)
    .bind(decision_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| AnswerError::Db(e.to_string()))?;

    if result.rows_affected() == 0 {
        return Err(AnswerError::AlreadyResolved("answered".to_string()));
    }

    append_audit_tx_with_principal(
        &mut tx,
        decision_id,
        decision.goal_id.as_deref(),
        acted_by,
        decision.tier,
        &answer.answer,
        if decision.kind == "choice"
            && decision.payload["proposal"] == PROPOSAL_CHECK_APPROVAL
            && answer.answer == "choice"
            && answer.choice_id.as_deref() == Some(CHECK_APPROVAL_ONCE)
            && decision.payload["check_approval"]["skill_id"].is_string()
        {
            decision.payload["check_approval"]["skill_action_digest"]
                .as_str()
                .filter(|d| valid_skill_digest(d))
        } else {
            decision
                .payload
                .get("evidence_digest")
                .and_then(|v| v.as_str())
        },
        principal,
    )
    .await
    .map_err(AnswerError::Db)?;

    if let Some(claim_key) = effect_outbox_claim_key(decision_id, &decision.kind) {
        sqlx::query(
            "INSERT OR IGNORE INTO effect_outbox
             (id, claim_key, kind, decision_id, payload_json, status)
             VALUES (?, ?, ?, ?, '{}', 'pending')",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(claim_key)
        .bind(&decision.kind)
        .bind(decision_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;
    }

    tx.commit()
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;

    // Live event for the Decision Inbox consumer (the card leaves the board).
    crate::events::emit(crate::events::decision_resolved(
        decision_id,
        &decision.kind,
        &answer.answer,
        acted_by,
        decision.tier,
    ));

    let updated = get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
        .ok_or(AnswerError::NotFound)?;

    let proof = DecisionProof {
        decision_id: decision_id.to_string(),
        kind: decision.kind.clone(),
        goal_id: decision.goal_id.clone(),
        tier: decision.tier,
        answer: answer.answer.clone(),
        acted_by: acted_by.to_string(),
        // The general answer path can never produce `ACTOR_AUTO_LAUNCH`
        // (`VALID_ACTORS` excludes it), so `check_proof`'s minting-session
        // binding never consults this for a proof minted here — populated
        // for consistency with `from_answered_row` regardless.
        minting_session_id: updated
            .payload
            .get("minting_session_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
    };

    Ok((updated, proof))
}

/// Option A: answer the owner's OPEN native `approve_review` as `jesse`,
/// inside the transaction that lands the reviewed candidate
/// (`decisions_effects::land_owner_reviewed_candidate`). The owner tapped
/// Approve earlier (`principal` is that request's credential, kept on the
/// review job); the decision stayed open while the independent review ran,
/// and is consumed only if the landing commits. A rolled-back landing leaves
/// it open.
///
/// The audit row is appended in the same transaction. The effect outbox row
/// is inserted already `applied`: the landing in this transaction IS the
/// effect, so the drain never replays it. Only the native owner review job
/// calls this, after claiming its still-running job row.
pub(crate) async fn answer_open_decision_for_owner_review_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    decision_id: &str,
    goal_id: &str,
    note: Option<&str>,
    principal: &str,
) -> Result<(Decision, DecisionProof), String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM decisions WHERE id = ?",
        DECISION_COLUMNS
    )))
    .bind(decision_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| e.to_string())?
    .ok_or_else(|| format!("decision '{decision_id}' no longer exists"))?;
    let mut decision = row_to_decision(&row);
    if decision.status != "open" {
        return Err(format!(
            "the approval is no longer open (it is {})",
            decision.status
        ));
    }
    if decision.kind != "approve_review" || decision.goal_id.as_deref() != Some(goal_id) {
        return Err("the review job does not belong to this goal's approval".to_string());
    }
    let resolved_at = now_timestamp();
    let answered = sqlx::query(
        "UPDATE decisions SET status = 'answered', answer = 'approve', answer_note = ?, \
         answer_choice_id = NULL, answer_input = NULL, acted_by = ?, resolved_at = ?, \
         staged_answer_json = NULL \
         WHERE id = ? AND status = 'open'",
    )
    .bind(note)
    .bind(ACTOR_JESSE)
    .bind(&resolved_at)
    .bind(decision_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    if answered.rows_affected() != 1 {
        return Err("the approval was answered by someone else first".to_string());
    }
    append_audit_tx_with_principal(
        tx,
        decision_id,
        decision.goal_id.as_deref(),
        ACTOR_JESSE,
        decision.tier,
        "approve",
        decision
            .payload
            .get("evidence_digest")
            .and_then(|v| v.as_str()),
        Some(principal),
    )
    .await?;
    if let Some(claim_key) = effect_outbox_claim_key(decision_id, &decision.kind) {
        sqlx::query(
            "INSERT OR IGNORE INTO effect_outbox
             (id, claim_key, kind, decision_id, payload_json, status, attempts)
             VALUES (?, ?, ?, ?, '{}', 'applied', 1)",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(claim_key)
        .bind(&decision.kind)
        .bind(decision_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| e.to_string())?;
    }
    decision.status = "answered".to_string();
    decision.answer = Some("approve".to_string());
    decision.answer_note = note.map(str::to_string);
    decision.answer_choice_id = None;
    decision.answer_input = None;
    decision.acted_by = Some(ACTOR_JESSE.to_string());
    decision.resolved_at = Some(resolved_at);
    decision.staged_answer = None;
    let proof = DecisionProof {
        decision_id: decision_id.to_string(),
        kind: decision.kind.clone(),
        goal_id: decision.goal_id.clone(),
        tier: decision.tier,
        answer: "approve".to_string(),
        acted_by: ACTOR_JESSE.to_string(),
        minting_session_id: decision
            .payload
            .get("minting_session_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
    };
    Ok((decision, proof))
}

// ── Audit hash chain (S3) ───────────────────────────────────────────────────

/// Compute the hash of one audit row. Pure, and the only public entry point to
/// the chain hash: the writer (`append_audit_tx_with_principal`), the verifier
/// (`verify_audit_chain`) and every fixture go through here so the algorithm
/// cannot drift between them.
///
/// Two variants are live forever, because the log is append-only and rows
/// written before principal attribution landed can never be rewritten: rows with
/// no principal hash 8 fields, rows carrying one hash 9 (the principal folded in
/// after `evidence_digest`). NULLs hash as empty strings; the genesis row's
/// prev_hash is the empty string.
///
/// One positional argument per hashed audit column, in chain order — a struct
/// would obscure the field order the hash depends on.
#[allow(clippy::too_many_arguments)]
pub fn compute_audit_row_hash(
    prev_hash: &str,
    decision_id: &str,
    goal_id: &str,
    acted_by: &str,
    tier: i64,
    outcome: &str,
    evidence_digest: &str,
    principal: Option<&str>,
    created_at: &str,
) -> String {
    match principal {
        Some(principal) => compute_attributed_audit_row_hash(
            prev_hash,
            decision_id,
            goal_id,
            acted_by,
            tier,
            outcome,
            evidence_digest,
            principal,
            created_at,
        ),
        None => compute_unattributed_audit_row_hash(
            prev_hash,
            decision_id,
            goal_id,
            acted_by,
            tier,
            outcome,
            evidence_digest,
            created_at,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_unattributed_audit_row_hash(
    prev_hash: &str,
    decision_id: &str,
    goal_id: &str,
    acted_by: &str,
    tier: i64,
    outcome: &str,
    evidence_digest: &str,
    created_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"|");
    hasher.update(decision_id.as_bytes());
    hasher.update(b"|");
    hasher.update(goal_id.as_bytes());
    hasher.update(b"|");
    hasher.update(acted_by.as_bytes());
    hasher.update(b"|");
    hasher.update(tier.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(outcome.as_bytes());
    hasher.update(b"|");
    hasher.update(evidence_digest.as_bytes());
    hasher.update(b"|");
    hasher.update(created_at.as_bytes());
    hex::encode(hasher.finalize())
}

#[allow(clippy::too_many_arguments)]
fn compute_attributed_audit_row_hash(
    prev_hash: &str,
    decision_id: &str,
    goal_id: &str,
    acted_by: &str,
    tier: i64,
    outcome: &str,
    evidence_digest: &str,
    principal: &str,
    created_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"|");
    hasher.update(decision_id.as_bytes());
    hasher.update(b"|");
    hasher.update(goal_id.as_bytes());
    hasher.update(b"|");
    hasher.update(acted_by.as_bytes());
    hasher.update(b"|");
    hasher.update(tier.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(outcome.as_bytes());
    hasher.update(b"|");
    hasher.update(evidence_digest.as_bytes());
    hasher.update(b"|");
    hasher.update(principal.as_bytes());
    hasher.update(b"|");
    hasher.update(created_at.as_bytes());
    hex::encode(hasher.finalize())
}

fn now_timestamp() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// Append a hash-chained audit row inside an existing transaction.
///
/// Crate-internal: only the decisions module and the goal-transition guard
/// may write audit rows.
pub(crate) async fn append_audit_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    decision_id: &str,
    goal_id: Option<&str>,
    acted_by: &str,
    tier: i64,
    outcome: &str,
    evidence_digest: Option<&str>,
) -> Result<(), String> {
    append_audit_tx_with_principal(
        tx,
        decision_id,
        goal_id,
        acted_by,
        tier,
        outcome,
        evidence_digest,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn append_audit_tx_with_principal(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    decision_id: &str,
    goal_id: Option<&str>,
    acted_by: &str,
    tier: i64,
    outcome: &str,
    evidence_digest: Option<&str>,
    principal: Option<&str>,
) -> Result<(), String> {
    let prev_hash: Option<String> =
        sqlx::query_scalar("SELECT row_hash FROM decision_audit ORDER BY seq DESC LIMIT 1")
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| e.to_string())?;

    let created_at = now_timestamp();
    let row_hash = compute_audit_row_hash(
        prev_hash.as_deref().unwrap_or(""),
        decision_id,
        goal_id.unwrap_or(""),
        acted_by,
        tier,
        outcome,
        evidence_digest.unwrap_or(""),
        principal,
        &created_at,
    );

    sqlx::query(
        "INSERT INTO decision_audit (decision_id, goal_id, acted_by, tier, outcome, \
         evidence_digest, principal, prev_hash, row_hash, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(decision_id)
    .bind(goal_id)
    .bind(acted_by)
    .bind(tier)
    .bind(outcome)
    .bind(evidence_digest)
    .bind(principal)
    .bind(&prev_hash)
    .bind(&row_hash)
    .bind(&created_at)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;

    Ok(())
}

/// Record a post-answer effect outcome (success detail or failure) as an
/// audit row chained to the decision.
pub async fn record_effect_outcome(
    pool: &Pool<Sqlite>,
    decision: &Decision,
    outcome: &str,
) -> Result<(), String> {
    // BEGIN IMMEDIATE: append_audit_tx reads the audit-chain head before its
    // INSERT, so this write-back would hit an un-retryable BUSY lock-upgrade if a
    // concurrent writer commits in between; take the write lock up front.
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    append_audit_tx(
        &mut tx,
        &decision.id,
        decision.goal_id.as_deref(),
        decision.acted_by.as_deref().unwrap_or(ACTOR_SYSTEM),
        decision.tier,
        outcome,
        None,
    )
    .await?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(())
}

/// Result of walking the audit hash chain.
#[derive(Debug, Clone, Serialize)]
pub struct AuditChainReport {
    pub total_rows: u64,
    pub intact: bool,
    /// seq of the first broken row, if any.
    pub break_seq: Option<i64>,
    pub detail: String,
}

/// Walk `decision_audit` in seq order verifying prev_hash linkage and
/// recomputing each row_hash. Reports the first break point.
pub async fn verify_audit_chain(pool: &Pool<Sqlite>) -> Result<AuditChainReport, String> {
    let rows = sqlx::query(
        "SELECT seq, decision_id, goal_id, acted_by, tier, outcome, evidence_digest, principal, \
         prev_hash, row_hash, created_at FROM decision_audit ORDER BY seq ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    let mut expected_prev = String::new();
    for r in &rows {
        let seq: i64 = r.get("seq");
        let prev_hash: Option<String> = r.get("prev_hash");
        let row_hash: String = r.get("row_hash");
        let goal_id: Option<String> = r.get("goal_id");
        let evidence: Option<String> = r.get("evidence_digest");
        let principal: Option<String> = r.get("principal");

        let stored_prev = prev_hash.unwrap_or_default();
        if stored_prev != expected_prev {
            return Ok(AuditChainReport {
                total_rows: rows.len() as u64,
                intact: false,
                break_seq: Some(seq),
                detail: format!(
                    "prev_hash linkage broken at seq {} (expected '{}', stored '{}')",
                    seq, expected_prev, stored_prev
                ),
            });
        }

        let recomputed = compute_audit_row_hash(
            &stored_prev,
            r.get::<String, _>("decision_id").as_str(),
            goal_id.as_deref().unwrap_or(""),
            r.get::<String, _>("acted_by").as_str(),
            r.get::<i64, _>("tier"),
            r.get::<String, _>("outcome").as_str(),
            evidence.as_deref().unwrap_or(""),
            principal.as_deref(),
            r.get::<String, _>("created_at").as_str(),
        );
        if recomputed != row_hash {
            return Ok(AuditChainReport {
                total_rows: rows.len() as u64,
                intact: false,
                break_seq: Some(seq),
                detail: format!(
                    "row_hash mismatch at seq {} (row contents do not match stored hash)",
                    seq
                ),
            });
        }
        expected_prev = row_hash;
    }

    Ok(AuditChainReport {
        total_rows: rows.len() as u64,
        intact: true,
        break_seq: None,
        detail: format!("{} audit row(s), chain intact", rows.len()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::PERSONAL_PROJECT_ID;

    async fn test_pool() -> Pool<Sqlite> {
        use crate::session::spectral_schema::init_spectral_db;
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_spectral_db(&pool).await.unwrap();
        pool
    }

    fn valid_unblock() -> NewDecision {
        NewDecision {
            kind: "unblock".to_string(),
            project_id: Some(PERSONAL_PROJECT_ID.to_string()),
            headline: Some("A goal is stuck and needs your direction".to_string()),
            detail: Some("attempt_cap reached: 3/3 attempts spent".to_string()),
            payload: serde_json::json!({"reason": "attempt_cap", "spent": 3, "cap": 3}),
            ..Default::default()
        }
    }

    // ── S2: typed payloads, malformed fallback ──

    #[tokio::test]
    async fn valid_decision_created_with_tier_from_policy() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_unblock()).await.unwrap();
        assert_eq!(d.kind, "unblock");
        assert_eq!(d.tier, 1, "goal_retry_within_budget seeds at tier 1");
        assert_eq!(d.status, "open");
    }

    #[tokio::test]
    async fn malformed_payload_becomes_malformed_row_never_coerced() {
        let pool = test_pool().await;
        let mut req = valid_unblock();
        // unknown field violates deny_unknown_fields
        req.payload = serde_json::json!({"reason": "attempt_cap", "bogus_field": true});
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed");
        assert_eq!(d.tier, 2, "malformed rows are tier-2 fail-closed");
        assert_eq!(
            d.payload.get("original_kind").and_then(|v| v.as_str()),
            Some("unblock")
        );
        assert!(d.payload.get("error").is_some());
        assert!(d.payload.get("raw").is_some());
    }

    // ── Z6 (harness loop M7 P0): RoadmapApprovalPayload back-compat ──
    //
    // Direct struct-level pins, independent of the orchestrator's own
    // builder-function test (`orchestrator::tests::
    // roadmap_approval_payload_from_the_real_builder_is_not_malformed`,
    // which exercises the exact call site through `create_decision`). These
    // two confirm the schema itself, at both ends: an old payload minted
    // before `planner`/`workers` existed must still parse, and it must not
    // silently gain the new fields as `Some(..)` out of nowhere.

    #[test]
    fn roadmap_approval_payload_without_receipt_still_parses() {
        // The exact shape every payload had before Z3's D2 receipt landed —
        // and the exact shape this file's own `roadmap_choice_decision` test
        // helper (below) has hand-written since before this bug existed,
        // which is *why* that helper never caught it.
        let v = serde_json::json!({"proposal_hash": "deadbeef"});
        let payload: RoadmapApprovalPayload = serde_json::from_value(v)
            .expect("a pre-Z3 roadmap_approval payload must still deserialize");
        assert_eq!(payload.proposal_hash, "deadbeef");
        assert!(payload.minting_session_id.is_none());
        assert!(payload.planner.is_none());
        assert!(payload.workers.is_none());
    }

    #[test]
    fn roadmap_approval_payload_with_receipt_round_trips() {
        let v = serde_json::json!({
            "proposal_hash": "deadbeef",
            "minting_session_id": "sess-1",
            "planner": {"model": "zai/glm-4.7", "reason": "only candidate"},
            "workers": "code_edit=zai/glm-4.7"
        });
        let payload: RoadmapApprovalPayload =
            serde_json::from_value(v).expect("the current call site's shape must deserialize");
        assert_eq!(payload.proposal_hash, "deadbeef");
        assert_eq!(payload.minting_session_id.as_deref(), Some("sess-1"));
        let planner = payload.planner.expect("planner must be present");
        assert_eq!(planner.model, "zai/glm-4.7");
        assert_eq!(planner.reason, "only candidate");
        assert_eq!(payload.workers.as_deref(), Some("code_edit=zai/glm-4.7"));
    }

    fn valid_file_to_project() -> NewDecision {
        NewDecision {
            kind: "file_to_project".to_string(),
            project_id: None,
            headline: Some("File an email to \"Acme\"".to_string()),
            detail: Some("Source: email open in the embedded browser".to_string()),
            payload: serde_json::json!({
                "project_id": "proj-1",
                "project_name": "Acme",
                "title": "Email from Dana",
                "body": "Hi — can we move the call to Thursday?",
                "content_origin": "email open in the embedded browser",
                "people": ["Dana Example"]
            }),
            ..Default::default()
        }
    }

    /// The file_to_project kind is accepted with a typed payload and, with no
    /// seeded risk_policy class, resolves fail-closed to Tier 2.
    #[tokio::test]
    async fn file_to_project_created_at_tier2_fail_closed() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_file_to_project())
            .await
            .unwrap();
        assert_eq!(d.kind, "file_to_project");
        assert_eq!(
            d.tier, 2,
            "unseeded action class must fail closed to Tier 2"
        );
        assert_eq!(d.status, "open");
        assert_eq!(
            d.payload
                .get("people")
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(1)
        );
    }

    /// Structural failures (empty body, empty person name) and payload fields
    /// beyond the schema (e.g. a smuggled email address field) are stored as
    /// malformed — never coerced. The payload cannot carry addresses at all:
    /// deny_unknown_fields rejects any such field outright.
    #[tokio::test]
    async fn file_to_project_bad_payloads_are_malformed() {
        let pool = test_pool().await;

        let mut req = valid_file_to_project();
        req.payload["body"] = serde_json::json!("   ");
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed");

        let mut req = valid_file_to_project();
        req.payload["people"] = serde_json::json!(["  "]);
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed");

        let mut req = valid_file_to_project();
        req.payload["email"] = serde_json::json!("dana@example.com");
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(
            d.kind, "malformed",
            "address-shaped fields must be rejected"
        );
        assert_eq!(
            d.payload.get("original_kind").and_then(|v| v.as_str()),
            Some("file_to_project")
        );
    }

    fn valid_tool_approval() -> NewDecision {
        NewDecision {
            kind: "tool_approval".to_string(),
            headline: Some("Approve tool call: developer__shell".to_string()),
            detail: Some("The assistant wants to run 'developer__shell'".to_string()),
            payload: serde_json::json!({
                "session_id": "sess-1",
                "request_id": "req-1",
                "tool_name": "developer__shell",
                "arguments": {"command": "ls -la"},
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn tool_approval_created_at_tier2_fail_closed() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_tool_approval()).await.unwrap();
        assert_eq!(d.kind, "tool_approval");
        // No seeded risk_policy class for tool_approval → fail-closed to Tier 2,
        // so only 'jesse' (the human) can answer it — never henry-policy/system.
        assert_eq!(d.tier, 2);
        assert_eq!(d.status, "open");
        // Routing keys round-trip through the stored payload.
        assert_eq!(
            d.payload.get("request_id").and_then(|v| v.as_str()),
            Some("req-1")
        );
        assert_eq!(
            d.payload.get("session_id").and_then(|v| v.as_str()),
            Some("sess-1")
        );
    }

    #[tokio::test]
    async fn tool_approval_missing_routing_keys_is_malformed() {
        let pool = test_pool().await;
        let mut req = valid_tool_approval();
        // Missing request_id + tool_name violates the typed payload schema.
        req.payload = serde_json::json!({"session_id": "sess-1"});
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed");
        assert_eq!(d.tier, 2);
        assert_eq!(
            d.payload.get("original_kind").and_then(|v| v.as_str()),
            Some("tool_approval")
        );
    }

    #[tokio::test]
    async fn tool_approval_empty_routing_identities_are_malformed() {
        for field in ["session_id", "request_id", "tool_name"] {
            let pool = test_pool().await;
            let mut req = valid_tool_approval();
            req.payload[field] = serde_json::json!(" \t");
            let d = create_decision(&pool, req).await.unwrap();
            assert_eq!(d.kind, "malformed", "{field} must be non-empty");
            assert_eq!(
                d.payload.get("original_kind").and_then(|v| v.as_str()),
                Some("tool_approval")
            );
            assert!(
                d.payload
                    .get("error")
                    .and_then(|v| v.as_str())
                    .is_some_and(|error| error.contains(field)),
                "malformed reason must identify {field}: {:?}",
                d.payload.get("error")
            );
        }
    }

    // ── Supersede (single decision, legacy-prompt desync fix) ──

    fn tool_approval_with_request_id(request_id: &str) -> NewDecision {
        let mut req = valid_tool_approval();
        req.payload = serde_json::json!({
            "session_id": "sess-1",
            "request_id": request_id,
            "tool_name": "developer__shell",
            "arguments": {"command": "ls -la"},
        });
        req
    }

    /// The legacy-prompt path: an open tool_approval closes as `superseded`
    /// (never `answered` — nobody answered it here) with the honest note on the
    /// row AND on a hash-chained audit row, so it leaves the inbox and still
    /// shows up in history with what really resolved it.
    #[tokio::test]
    async fn supersede_decision_closes_open_row_with_audited_note() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_tool_approval()).await.unwrap();

        let note = "answered via the legacy per-tool prompt";
        assert!(supersede_decision(&pool, &d.id, note).await.unwrap());

        let after = get_decision(&pool, &d.id).await.unwrap().unwrap();
        assert_eq!(after.status, "superseded");
        assert_eq!(after.answer, None, "superseded is not an answer");
        assert_eq!(after.acted_by, None, "no human/policy actor answered it");
        assert_eq!(after.answer_note.as_deref(), Some(note));
        assert!(after.resolved_at.is_some());

        // Audit row: system actor, outcome carries the note.
        let (acted_by, outcome): (String, String) = sqlx::query_as(
            "SELECT acted_by, outcome FROM decision_audit WHERE decision_id = ? \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(&d.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(acted_by, ACTOR_SYSTEM);
        assert_eq!(outcome, format!("superseded: {}", note));

        // It left the open inbox.
        assert!(list_open_decisions(&pool)
            .await
            .unwrap()
            .iter()
            .all(|i| i.decision.id != d.id));

        // And it can no longer be answered — the zombie card is dead for real.
        let err = answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            ACTOR_JESSE,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, AnswerError::AlreadyResolved(ref s) if s == "superseded"),
            "expected AlreadyResolved(superseded), got {:?}",
            err
        );
    }

    /// Racing resolvers: superseding a non-open or unknown decision is a benign
    /// no-op that writes no audit row.
    #[tokio::test]
    async fn supersede_decision_is_noop_when_not_open() {
        let pool = test_pool().await;

        // Unknown id.
        assert!(!supersede_decision(&pool, "no-such-id", "note")
            .await
            .unwrap());

        // Already answered via the inbox (inbox-first, legacy-second).
        let d = create_decision(&pool, valid_tool_approval()).await.unwrap();
        answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            ACTOR_JESSE,
        )
        .await
        .unwrap();
        let audit_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_audit")
            .fetch_one(&pool)
            .await
            .unwrap();

        assert!(!supersede_decision(&pool, &d.id, "note").await.unwrap());

        let after = get_decision(&pool, &d.id).await.unwrap().unwrap();
        assert_eq!(after.status, "answered", "answered row must be untouched");
        assert_eq!(after.answer.as_deref(), Some("approve"));
        let audit_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_audit")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(audit_before, audit_after, "no-op must not write audit rows");
    }

    /// Superseded decisions stay visible in history via their audit row (the
    /// history query joins decision_audit; a status flip alone would vanish).
    #[tokio::test]
    async fn superseded_decision_appears_in_history() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_tool_approval()).await.unwrap();
        supersede_decision(&pool, &d.id, "answered via the legacy per-tool prompt")
            .await
            .unwrap();

        let items = decision_history(&pool, 50, None).await.unwrap();
        let item = items
            .iter()
            .find(|i| i.decision.id == d.id)
            .expect("superseded decision must appear in history");
        assert_eq!(item.audit_acted_by, ACTOR_SYSTEM);
        assert!(item.outcome.starts_with("superseded:"), "{}", item.outcome);
    }

    #[tokio::test]
    async fn find_open_tool_approval_by_request_id_matches_open_only() {
        let pool = test_pool().await;
        let d1 = create_decision(&pool, tool_approval_with_request_id("req-A"))
            .await
            .unwrap();
        let d2 = create_decision(&pool, tool_approval_with_request_id("req-B"))
            .await
            .unwrap();

        let found = find_open_tool_approval_by_request_id(&pool, "req-A")
            .await
            .unwrap()
            .expect("open req-A must be found");
        assert_eq!(found.id, d1.id);

        // Unknown request_id → none.
        assert!(find_open_tool_approval_by_request_id(&pool, "req-Z")
            .await
            .unwrap()
            .is_none());

        // Once superseded it is no longer a candidate; req-B is untouched.
        supersede_decision(&pool, &d1.id, "answered via the legacy per-tool prompt")
            .await
            .unwrap();
        assert!(find_open_tool_approval_by_request_id(&pool, "req-A")
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            find_open_tool_approval_by_request_id(&pool, "req-B")
                .await
                .unwrap()
                .unwrap()
                .id,
            d2.id
        );
    }

    #[tokio::test]
    async fn missing_headline_or_detail_is_malformed() {
        let pool = test_pool().await;

        let mut no_headline = valid_unblock();
        no_headline.headline = None;
        let d = create_decision(&pool, no_headline).await.unwrap();
        assert_eq!(d.kind, "malformed");

        let mut no_detail = valid_unblock();
        no_detail.detail = Some("   ".to_string());
        let d = create_decision(&pool, no_detail).await.unwrap();
        assert_eq!(d.kind, "malformed");
    }

    #[tokio::test]
    async fn headline_over_80_chars_is_malformed() {
        let pool = test_pool().await;
        let mut req = valid_unblock();
        req.headline = Some("x".repeat(81));
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed");
    }

    #[tokio::test]
    async fn choice_option_count_enforced() {
        let pool = test_pool().await;
        let req = NewDecision {
            kind: "choice".to_string(),
            headline: Some("Pick a direction for the project".to_string()),
            detail: Some("technical context".to_string()),
            payload: serde_json::json!({
                "question": "Which?",
                "options": [{"id": "a", "label": "Only one"}]
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed");
    }

    #[tokio::test]
    async fn automation_proposal_is_valid_and_user_only() {
        let pool = test_pool().await;
        let req = NewDecision {
            kind: "automation_proposal".to_string(),
            project_id: Some(PERSONAL_PROJECT_ID.to_string()),
            headline: Some("Automate your morning git sync?".to_string()),
            detail: Some("You've run `git status && git pull` 3 times.".to_string()),
            payload: serde_json::json!({
                "normalized_command": "git status && git pull",
                "occurrence_count": 3,
                "exemplars": ["git status && git pull"]
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(
            d.kind, "automation_proposal",
            "a real proposal, not coerced"
        );
        assert_eq!(d.tier, 2, "no seeded class → user-only (fail-closed)");
        assert_eq!(d.status, "open");
        assert_eq!(
            d.payload["normalized_command"],
            serde_json::json!("git status && git pull")
        );
    }

    #[tokio::test]
    async fn automation_proposal_rejects_unknown_payload_fields() {
        let pool = test_pool().await;
        let req = NewDecision {
            kind: "automation_proposal".to_string(),
            headline: Some("Automate something?".to_string()),
            detail: Some("detail".to_string()),
            payload: serde_json::json!({
                "normalized_command": "ls",
                "occurrence_count": 3,
                "bogus": true
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed", "deny_unknown_fields holds");
    }

    #[tokio::test]
    async fn unknown_action_class_fails_closed_to_tier_2() {
        let pool = test_pool().await;
        let req = NewDecision {
            kind: "risk_gate".to_string(),
            headline: Some("Something unusual wants permission".to_string()),
            detail: Some("technical".to_string()),
            payload: serde_json::json!({
                "action_class": "never_seeded_class",
                "description": "?",
                "requested_by": "test"
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "risk_gate");
        assert_eq!(d.tier, 2, "unknown action_class must fail closed");
    }

    // ── Steward git-health repo_target (RiskGatePayload compatibility) ──

    #[test]
    fn risk_gate_payload_without_repo_target_still_parses() {
        // Every pre-existing risk_gate payload must keep parsing unchanged.
        let old = serde_json::json!({
            "action_class": "merge_to_main",
            "description": "merge it",
            "requested_by": "henry"
        });
        let p: RiskGatePayload = serde_json::from_value(old).unwrap();
        assert!(p.repo_target.is_none());
        // And it re-serializes without the field — byte-identical wire shape.
        let out = serde_json::to_value(&p).unwrap();
        assert!(out.get("repo_target").is_none());
    }

    #[test]
    fn risk_gate_payload_with_repo_target_round_trips() {
        let full = serde_json::json!({
            "action_class": "repo_worktree_reap",
            "description": "remove a merged, clean worktree",
            "requested_by": "steward",
            "repo_target": {
                "repo_path": "/tmp/proj",
                "worktree_path": "/tmp/wt/one",
                "branch": "feature/done",
                "evidence": ["merged via gh pr list", "clean tree"]
            }
        });
        let p: RiskGatePayload = serde_json::from_value(full.clone()).unwrap();
        let t = p.repo_target.as_ref().expect("repo_target parsed");
        assert_eq!(t.repo_path, "/tmp/proj");
        assert_eq!(t.worktree_path.as_deref(), Some("/tmp/wt/one"));
        assert_eq!(t.branch.as_deref(), Some("feature/done"));
        assert_eq!(t.evidence.len(), 2);
        assert_eq!(serde_json::to_value(&p).unwrap(), full);
    }

    #[test]
    fn repo_target_denies_unknown_fields() {
        let bad = serde_json::json!({
            "action_class": "repo_branch_delete",
            "description": "?",
            "requested_by": "steward",
            "repo_target": { "repo_path": "/tmp/proj", "force": true }
        });
        assert!(serde_json::from_value::<RiskGatePayload>(bad).is_err());
    }

    // ── Enrichment proposals (#495 slice 4) ──

    fn enrichment_fields(fields: serde_json::Value) -> NewDecision {
        NewDecision {
            kind: "enrichment_proposal".to_string(),
            headline: Some("Approve enriched details for Jane Doe".to_string()),
            detail: Some("linkedin: … (source: …)".to_string()),
            payload: serde_json::json!({
                "person_name": "Jane Doe",
                "graph_entity_id": "ab".repeat(32),
                "entity_uuid": "0197-fake",
                "fields": fields,
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn enrichment_proposal_is_valid_and_user_only() {
        let pool = test_pool().await;
        let req = enrichment_fields(serde_json::json!([
            {
                "field_name": "linkedin",
                "value": "https://www.linkedin.com/in/janedoe",
                "source_url": "https://www.linkedin.com/in/janedoe"
            },
            {
                "field_name": "company",
                "value": "Acme Corp",
                "source_url": "https://acme.example/about"
            }
        ]));
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(
            d.kind, "enrichment_proposal",
            "a real proposal, not coerced"
        );
        assert_eq!(d.tier, 2, "no seeded class → user-only (fail-closed)");
        assert_eq!(d.status, "open");
        assert_eq!(
            d.payload["fields"][1]["value"],
            serde_json::json!("Acme Corp")
        );
    }

    #[tokio::test]
    async fn enrichment_proposal_rejects_manual_only_field() {
        let pool = test_pool().await;
        // email is manual-only — OFF LIMITS to enrichment by ruling.
        let req = enrichment_fields(serde_json::json!([
            {
                "field_name": "email",
                "value": "jane@example.com",
                "source_url": "https://acme.example/team"
            }
        ]));
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed", "manual-only field must be rejected");
    }

    #[tokio::test]
    async fn enrichment_proposal_rejects_empty_fields_and_missing_source() {
        let pool = test_pool().await;
        let empty = enrichment_fields(serde_json::json!([]));
        let d = create_decision(&pool, empty).await.unwrap();
        assert_eq!(d.kind, "malformed", "zero fields is not a proposal");

        let no_source = enrichment_fields(serde_json::json!([
            { "field_name": "job_title", "value": "CTO", "source_url": "  " }
        ]));
        let d = create_decision(&pool, no_source).await.unwrap();
        assert_eq!(d.kind, "malformed", "source_url is required per field");
    }

    #[tokio::test]
    async fn enrichment_proposal_rejects_non_http_source_urls() {
        let pool = test_pool().await;
        for source_url in [
            "javascript:alert(1)",
            "data:text/html,unsafe",
            "file:///tmp/source",
            "example.com/source",
        ] {
            let req = enrichment_fields(serde_json::json!([
                { "field_name": "company", "value": "Acme", "source_url": source_url }
            ]));
            let d = create_decision(&pool, req).await.unwrap();
            assert_eq!(d.kind, "malformed", "{source_url} must be rejected");
        }

        let req = enrichment_fields(serde_json::json!([
            { "field_name": "company", "value": "Acme", "source_url": "https://acme.example" }
        ]));
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "enrichment_proposal");
    }

    #[tokio::test]
    async fn enrichment_proposal_rejects_bad_entity_id_and_unknown_payload_fields() {
        let pool = test_pool().await;
        let mut bad_id = enrichment_fields(serde_json::json!([
            { "field_name": "company", "value": "Acme", "source_url": "https://a.example" }
        ]));
        bad_id.payload["graph_entity_id"] = serde_json::json!("not-hex");
        let d = create_decision(&pool, bad_id).await.unwrap();
        assert_eq!(d.kind, "malformed", "graph_entity_id must be 64-hex");

        let mut extra = enrichment_fields(serde_json::json!([
            { "field_name": "company", "value": "Acme", "source_url": "https://a.example" }
        ]));
        extra.payload["bogus"] = serde_json::json!(true);
        let d = create_decision(&pool, extra).await.unwrap();
        assert_eq!(d.kind, "malformed", "deny_unknown_fields holds");
    }

    fn project_intel(items: serde_json::Value) -> NewDecision {
        NewDecision {
            kind: "project_intel_proposal".to_string(),
            headline: Some("Approve intelligence for Acme".to_string()),
            detail: Some("Competitor: Rival (source: https://rival.example)".to_string()),
            payload: serde_json::json!({
                "project_id": "project-1",
                "project_name": "Acme",
                "items": items,
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn project_intel_payload_validation() {
        let pool = test_pool().await;
        for invalid in [
            serde_json::json!([]),
            serde_json::json!([{"kind":"competitor","name":"","source_url":"https://x.example"}]),
            serde_json::json!([{"kind":"partner","name":"Partner","source_url":" "}]),
            serde_json::json!([{"kind":"customer","name":"Buyer","source_url":"https://x.example"}]),
        ] {
            let d = create_decision(&pool, project_intel(invalid))
                .await
                .unwrap();
            assert_eq!(d.kind, "malformed");
        }

        let d = create_decision(
            &pool,
            project_intel(serde_json::json!([
                {"kind":"competitor","name":"Rival","note":"Adjacent product","source_url":"https://rival.example"},
                {"kind":"partner","name":"Ally","source_url":"https://ally.example"}
            ])),
        )
        .await
        .unwrap();
        assert_eq!(d.kind, "project_intel_proposal");
        assert_eq!(d.tier, 2);
    }

    #[tokio::test]
    async fn project_intel_rejects_non_http_source_urls() {
        let pool = test_pool().await;
        for source_url in [
            "javascript:alert(1)",
            "data:text/html,unsafe",
            "file:///tmp/source",
            "example.com/source",
        ] {
            let items = serde_json::json!([
                { "kind": "competitor", "name": "Rival", "source_url": source_url }
            ]);
            let d = create_decision(&pool, project_intel(items)).await.unwrap();
            assert_eq!(d.kind, "malformed", "{source_url} must be rejected");
        }

        let items = serde_json::json!([
            { "kind": "competitor", "name": "Rival", "source_url": "https://rival.example" }
        ]);
        let d = create_decision(&pool, project_intel(items)).await.unwrap();
        assert_eq!(d.kind, "project_intel_proposal");
    }

    // ── S5: tier gates on answering ──

    #[tokio::test]
    async fn tier2_requires_jesse() {
        let pool = test_pool().await;
        let req = NewDecision {
            kind: "risk_gate".to_string(),
            headline: Some("Permission to delete saved work".to_string()),
            detail: Some("user_data_deletion of goal X".to_string()),
            payload: serde_json::json!({
                "action_class": "user_data_deletion",
                "description": "delete goal",
                "requested_by": "test"
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.tier, 2);

        let ans = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_HENRY)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnswerError::Forbidden(_)),
            "henry-policy must not answer tier-2: {:?}",
            err
        );
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_SYSTEM)
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::Forbidden(_)));

        // The user can.
        let (answered, proof) = answer_decision(&pool, &d.id, &ans, ACTOR_JESSE)
            .await
            .unwrap();
        assert_eq!(answered.status, "answered");
        assert_eq!(proof.acted_by(), ACTOR_JESSE);
        assert_eq!(proof.tier(), 2);
    }

    // ── R1: auto-mode launch roadmap approval (harness loop) ──

    fn roadmap_choice_decision(project_id: &str, hash: &str) -> NewDecision {
        NewDecision {
            kind: "choice".to_string(),
            project_id: Some(project_id.to_string()),
            headline: Some("Approve this roadmap?".to_string()),
            detail: Some("Approve exact roadmap".to_string()),
            payload: serde_json::json!({
                "question": "Create this exact roadmap?",
                "options": [
                    {"id": "approve-roadmap", "label": "Approve and begin"},
                    {"id": "reject-roadmap", "label": "Reject"}
                ],
                "proposal": PROPOSAL_ROADMAP_CREATE,
                "roadmap_approval": {"proposal_hash": hash}
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn auto_approve_roadmap_launch_answers_a_pending_proposal_unattended() {
        let pool = test_pool().await;
        let d = create_decision(
            &pool,
            roadmap_choice_decision(PERSONAL_PROJECT_ID, "deadbeef"),
        )
        .await
        .unwrap();
        assert_eq!(d.status, "open");
        assert!(
            d.acted_by.is_none(),
            "no one has answered this decision yet"
        );

        let (answered, proof) = auto_approve_roadmap_launch(&pool, &d.id).await.unwrap();
        assert_eq!(answered.status, "answered");
        assert_eq!(answered.answer.as_deref(), Some("choice"));
        assert_eq!(
            answered.answer_choice_id.as_deref(),
            Some("approve-roadmap")
        );
        assert_eq!(
            answered.acted_by.as_deref(),
            Some(ACTOR_AUTO_LAUNCH),
            "auto-launch approval must attribute to the auto-launch actor, never a human"
        );
        assert_eq!(proof.acted_by(), ACTOR_AUTO_LAUNCH);
        assert_eq!(proof.answer(), "choice");
    }

    #[tokio::test]
    async fn auto_approve_roadmap_launch_is_scoped_to_roadmap_create_choices_only() {
        let pool = test_pool().await;
        // Not a 'choice' decision at all.
        let d = create_decision(&pool, valid_unblock()).await.unwrap();
        let err = auto_approve_roadmap_launch(&pool, &d.id).await.unwrap_err();
        assert!(matches!(err, AnswerError::Invalid(_)));

        // A 'choice' decision that isn't a roadmap_create proposal.
        let other_choice = NewDecision {
            kind: "choice".to_string(),
            project_id: Some(PERSONAL_PROJECT_ID.to_string()),
            headline: Some("Pick a color".to_string()),
            detail: Some("Just a plain choice".to_string()),
            payload: serde_json::json!({
                "question": "Which color?",
                "options": [
                    {"id": "red", "label": "Red"},
                    {"id": "blue", "label": "Blue"}
                ]
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, other_choice).await.unwrap();
        let err = auto_approve_roadmap_launch(&pool, &d.id).await.unwrap_err();
        assert!(matches!(err, AnswerError::Invalid(_)));
    }

    #[tokio::test]
    async fn auto_approve_roadmap_launch_cannot_answer_an_already_resolved_decision() {
        let pool = test_pool().await;
        let d = create_decision(
            &pool,
            roadmap_choice_decision(PERSONAL_PROJECT_ID, "deadbeef"),
        )
        .await
        .unwrap();
        auto_approve_roadmap_launch(&pool, &d.id).await.unwrap();
        let err = auto_approve_roadmap_launch(&pool, &d.id).await.unwrap_err();
        assert!(matches!(err, AnswerError::AlreadyResolved(_)));
    }

    /// Defense in depth: ACTOR_AUTO_LAUNCH must remain permanently unusable
    /// through the general answer path (the chat `answer_decisions` tool, any
    /// HTTP principal) -- only `auto_approve_roadmap_launch` may mint it.
    #[tokio::test]
    async fn actor_auto_launch_is_rejected_by_the_general_answer_path() {
        let pool = test_pool().await;
        let d = create_decision(
            &pool,
            roadmap_choice_decision(PERSONAL_PROJECT_ID, "deadbeef"),
        )
        .await
        .unwrap();
        let ans = DecisionAnswer {
            answer: "choice".to_string(),
            choice_id: Some("approve-roadmap".to_string()),
            ..Default::default()
        };
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_AUTO_LAUNCH)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnswerError::Invalid(_)),
            "ACTOR_AUTO_LAUNCH must not be a valid actor for the general answer path: {:?}",
            err
        );
    }

    // ── R2: headless auto-answer for the reservation/spend-authorization
    // gate (harness loop, Lane D1, from Lane F8 forensics) ──

    fn reservation_gate_choice_decision(
        scope: &str,
        settled_usd: f64,
        held_usd: f64,
        requested_usd: f64,
        ceiling_usd: f64,
    ) -> NewDecision {
        NewDecision {
            kind: "choice".to_string(),
            project_id: Some(PERSONAL_PROJECT_ID.to_string()),
            headline: Some(format!("{scope} budget authorization needs approval")),
            detail: Some("Provider authorization is paused".to_string()),
            payload: serde_json::json!({
                "question": "Approve this provider authorization?",
                "options": [
                    {"id": "increment", "label": "Add to the budget and continue"},
                    {"id": "to_completion", "label": "Continue to completion"},
                    {"id": "stop", "label": "Stop now and keep all changes"}
                ],
                "default": "stop",
                "reservation_gate": {
                    "scope": scope,
                    "settled_usd": settled_usd,
                    "held_usd": held_usd,
                    "requested_usd": requested_usd,
                    "ceiling_usd": ceiling_usd,
                }
            }),
            ..Default::default()
        }
    }

    /// R2 (harness loop, Lane D1, from Lane F8 forensics 2026-09-10): fx01
    /// stalled behind exactly this decision shape forever — no auto-answer
    /// path existed at all before this fix. Settled $0.09 + held $0.29 +
    /// requested $0.29 = $0.67, well under the default $10 task hard
    /// ceiling ([`crate::cost_router::budget::BudgetConfig::default`]) — a
    /// genuinely affordable request must be answered `to_completion`
    /// headlessly, never left open. Pre-fix, `auto_approve_reservation_gate`
    /// does not exist and this test fails to compile.
    #[tokio::test]
    async fn auto_approve_reservation_gate_answers_to_completion_within_budget() {
        let pool = test_pool().await;
        let d = create_decision(
            &pool,
            reservation_gate_choice_decision("task", 0.09, 0.29, 0.29, 5.0),
        )
        .await
        .unwrap();
        assert_eq!(d.status, "open");
        assert!(
            d.acted_by.is_none(),
            "no one has answered this decision yet"
        );

        let (answered, proof) = auto_approve_reservation_gate(&pool, &d.id).await.unwrap();
        assert_eq!(answered.status, "answered");
        assert_eq!(answered.answer.as_deref(), Some("choice"));
        assert_eq!(
            answered.answer_choice_id.as_deref(),
            Some(crate::cost_router::budget::GATE_OPTION_TO_COMPLETION),
            "an affordable request must lift the gate, never 'stop' or 'increment'"
        );
        assert_eq!(
            answered.acted_by.as_deref(),
            Some(ACTOR_HEADLESS_POLICY),
            "must attribute to the headless-policy actor, never a human or the launch actor"
        );
        assert_eq!(proof.acted_by(), ACTOR_HEADLESS_POLICY);
        assert_eq!(proof.answer(), "choice");
    }

    /// The other half of R2's pinning test: a request that would reach or
    /// exceed the run's own hard ceiling must NOT be auto-answered — the
    /// decision stays open for a human, exactly as before this fix. Settled
    /// $9.50 + held $0.30 + requested $0.30 = $10.10, at/over the default
    /// $10 task hard ceiling.
    #[tokio::test]
    async fn auto_approve_reservation_gate_refuses_when_it_would_exceed_budget() {
        let pool = test_pool().await;
        let d = create_decision(
            &pool,
            reservation_gate_choice_decision("task", 9.50, 0.30, 0.30, 5.0),
        )
        .await
        .unwrap();

        let err = auto_approve_reservation_gate(&pool, &d.id)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnswerError::Invalid(_)),
            "must refuse rather than auto-answer past the hard ceiling: {:?}",
            err
        );

        let still_open = get_decision(&pool, &d.id).await.unwrap().unwrap();
        assert_eq!(
            still_open.status, "open",
            "a refused auto-answer must never mutate the decision"
        );
    }

    /// Shape-scoping (never a generic "answer everything"): a `choice`
    /// decision that reuses the exact same three option ids but carries no
    /// `reservation_gate` payload — e.g. the historical settled-spend gate
    /// ([`crate::cost_router::budget::gate_choice_payload`]), or an
    /// unrelated hand-authored choice — must be rejected, not answered.
    #[tokio::test]
    async fn auto_approve_reservation_gate_is_scoped_to_the_reservation_gate_payload_only() {
        let pool = test_pool().await;
        let other_choice = NewDecision {
            kind: "choice".to_string(),
            project_id: Some(PERSONAL_PROJECT_ID.to_string()),
            headline: Some("session budget authorization needs approval".to_string()),
            detail: Some("looks the part, but carries no reservation_gate payload".to_string()),
            payload: serde_json::json!({
                "question": "Approve?",
                "options": [
                    {"id": "increment", "label": "Add to the budget and continue"},
                    {"id": "to_completion", "label": "Continue to completion"},
                    {"id": "stop", "label": "Stop now and keep all changes"}
                ],
                "default": "stop"
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, other_choice).await.unwrap();
        let err = auto_approve_reservation_gate(&pool, &d.id)
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::Invalid(_)));

        // Not a 'choice' decision at all.
        let d2 = create_decision(&pool, valid_unblock()).await.unwrap();
        let err2 = auto_approve_reservation_gate(&pool, &d2.id)
            .await
            .unwrap_err();
        assert!(matches!(err2, AnswerError::Invalid(_)));
    }

    /// Defense in depth, same as `actor_auto_launch_is_rejected_by_the_general_answer_path`:
    /// [`ACTOR_HEADLESS_POLICY`] must remain permanently unusable through the
    /// general answer path.
    #[tokio::test]
    async fn actor_headless_policy_is_rejected_by_the_general_answer_path() {
        let pool = test_pool().await;
        let d = create_decision(
            &pool,
            reservation_gate_choice_decision("task", 0.09, 0.29, 0.29, 5.0),
        )
        .await
        .unwrap();
        let ans = DecisionAnswer {
            answer: "choice".to_string(),
            choice_id: Some(crate::cost_router::budget::GATE_OPTION_TO_COMPLETION.to_string()),
            ..Default::default()
        };
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_HEADLESS_POLICY)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnswerError::Invalid(_)),
            "ACTOR_HEADLESS_POLICY must not be a valid actor for the general answer path: {:?}",
            err
        );
    }

    /// A real goal card in Review (`create_decision`'s `goal_id` FK is
    /// best-effort — it silently drops any `goal_id` that names no existing
    /// card, per its own doc comment — so a fabricated id would never
    /// actually round-trip onto the decision) plus the matching
    /// `approve_review` decision request. Returns (`request`, `goal_id`).
    async fn approve_review_decision_for_real_goal(pool: &Pool<Sqlite>) -> (NewDecision, String) {
        crate::cards::seed_goal_columns(pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let col = crate::cards::get_goal_column(pool, PERSONAL_PROJECT_ID, "review")
            .await
            .unwrap()
            .unwrap();
        let card = crate::cards::create_card(
            pool,
            crate::cards::CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: "V1 auto-land test goal".to_string(),
                description: Some("test".to_string()),
                card_type: Some("goal".to_string()),
                column_id: Some(col.id.clone()),
                created_by: None,
                metadata_json: Some(serde_json::json!({})),
            },
        )
        .await
        .unwrap();
        let goal_id = card.id.clone();
        (
            NewDecision {
                kind: "approve_review".to_string(),
                goal_id: Some(goal_id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Review the finished work on the test goal".to_string()),
                detail: Some("evidence: the worker's own verify tool call passed".to_string()),
                payload: serde_json::json!({}),
                ..Default::default()
            },
            goal_id,
        )
    }

    /// Harness loop, Lane V (V1) — the landing counterpart to
    /// `auto_approve_roadmap_launch_answers_a_pending_proposal_unattended`
    /// above: a freshly-filed `approve_review` decision can be answered with
    /// no human ever touching the Decision Inbox.
    #[tokio::test]
    async fn auto_approve_headless_goal_review_answers_a_pending_review_unattended() {
        let pool = test_pool().await;
        let (req, goal_id) = approve_review_decision_for_real_goal(&pool).await;
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.status, "open");
        assert!(
            d.acted_by.is_none(),
            "no one has answered this decision yet"
        );

        let (answered, proof) = auto_approve_headless_goal_review(&pool, &d.id, &goal_id)
            .await
            .unwrap();
        assert_eq!(answered.status, "answered");
        assert_eq!(answered.answer.as_deref(), Some("approve"));
        assert_eq!(
            answered.acted_by.as_deref(),
            Some(ACTOR_AUTO_LAUNCH),
            "auto-land approval must attribute to the auto-launch actor, never a human"
        );
        assert_eq!(proof.acted_by(), ACTOR_AUTO_LAUNCH);
        assert_eq!(proof.answer(), "approve");
    }

    #[tokio::test]
    async fn auto_approve_headless_goal_review_is_scoped_to_approve_review_decisions_for_the_given_goal(
    ) {
        let pool = test_pool().await;
        // Not an 'approve_review' decision at all.
        let d = create_decision(&pool, valid_unblock()).await.unwrap();
        let err = auto_approve_headless_goal_review(&pool, &d.id, "goal-1")
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::Invalid(_)));

        // An 'approve_review' decision, but for a DIFFERENT goal than the one
        // the caller claims to be landing — must never be answerable by
        // naming the wrong goal.
        let (req, goal_id) = approve_review_decision_for_real_goal(&pool).await;
        let d = create_decision(&pool, req).await.unwrap();
        let err = auto_approve_headless_goal_review(&pool, &d.id, "some-other-goal-id")
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::Invalid(_)));
        let unchanged = get_decision(&pool, &d.id).await.unwrap().unwrap();
        assert_eq!(
            unchanged.status, "open",
            "a mismatched goal_id must never answer the decision"
        );
        // The genuinely matching goal_id still works — proves the rejection
        // above was the mismatch, not something else about the fixture.
        auto_approve_headless_goal_review(&pool, &d.id, &goal_id)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn auto_approve_headless_goal_review_cannot_answer_an_already_resolved_decision() {
        let pool = test_pool().await;
        let (req, goal_id) = approve_review_decision_for_real_goal(&pool).await;
        let d = create_decision(&pool, req).await.unwrap();
        auto_approve_headless_goal_review(&pool, &d.id, &goal_id)
            .await
            .unwrap();
        let err = auto_approve_headless_goal_review(&pool, &d.id, &goal_id)
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::AlreadyResolved(_)));
    }

    /// Defense in depth, mirroring
    /// `actor_auto_launch_is_rejected_by_the_general_answer_path` for the
    /// `approve_review` kind specifically: `ACTOR_AUTO_LAUNCH` stays
    /// permanently unusable through the general answer path regardless of
    /// which decision kind is targeted.
    #[tokio::test]
    async fn actor_auto_launch_is_rejected_by_the_general_answer_path_for_approve_review() {
        let pool = test_pool().await;
        let (req, _goal_id) = approve_review_decision_for_real_goal(&pool).await;
        let d = create_decision(&pool, req).await.unwrap();
        let ans = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_AUTO_LAUNCH)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnswerError::Invalid(_)),
            "ACTOR_AUTO_LAUNCH must not be a valid actor for the general answer path: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn tier1_allows_henry_but_not_system() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_unblock()).await.unwrap();
        assert_eq!(d.tier, 1);

        let ans = DecisionAnswer {
            answer: "reject".to_string(),
            ..Default::default()
        };
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_SYSTEM)
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::Forbidden(_)));

        let (answered, proof) = answer_decision(&pool, &d.id, &ans, ACTOR_HENRY)
            .await
            .unwrap();
        assert_eq!(answered.acted_by.as_deref(), Some(ACTOR_HENRY));
        assert_eq!(proof.answer(), "reject");
    }

    #[tokio::test]
    async fn answering_twice_is_already_resolved() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_unblock()).await.unwrap();
        let ans = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        answer_decision(&pool, &d.id, &ans, ACTOR_JESSE)
            .await
            .unwrap();
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_JESSE)
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::AlreadyResolved(_)));
    }

    #[tokio::test]
    async fn answered_row_is_the_only_source_of_a_retry_proof() {
        let pool = test_pool().await;
        let decision = create_decision(&pool, valid_unblock()).await.unwrap();
        let (answered, _) = answer_decision(
            &pool,
            &decision.id,
            &DecisionAnswer {
                answer: "reject".to_string(),
                ..Default::default()
            },
            ACTOR_JESSE,
        )
        .await
        .unwrap();
        assert!(DecisionProof::from_answered_row(&answered).is_some());

        for status in ["open", "superseded", "expired", "malformed"] {
            let mut row = answered.clone();
            row.status = status.to_string();
            assert!(
                DecisionProof::from_answered_row(&row).is_none(),
                "{status} must not mint a proof"
            );
        }
    }

    #[tokio::test]
    async fn answering_eligible_decision_enqueues_effect_once() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_unblock()).await.unwrap();
        let ans = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        answer_decision(&pool, &d.id, &ans, ACTOR_JESSE)
            .await
            .unwrap();

        let claim_key = format!("decision:{}:unblock", d.id);
        let row: (String, String, String, String, i64) = sqlx::query_as(
            "SELECT claim_key, kind, payload_json, status, attempts
             FROM effect_outbox WHERE decision_id = ?",
        )
        .bind(&d.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            row,
            (
                claim_key.clone(),
                "unblock".to_string(),
                "{}".to_string(),
                "pending".to_string(),
                0,
            )
        );

        sqlx::query(
            "INSERT OR IGNORE INTO effect_outbox
             (id, claim_key, kind, decision_id, payload_json, status)
             VALUES (?, ?, 'unblock', ?, '{}', 'pending')",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(&claim_key)
        .bind(&d.id)
        .execute(&pool)
        .await
        .unwrap();
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM effect_outbox WHERE claim_key = ?")
                .bind(claim_key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 1, "claim-key replay must remain a silent no-op");
    }

    #[tokio::test]
    async fn effect_outbox_claim_has_exactly_one_winner() {
        let pool = test_pool().await;
        let decision = create_decision(&pool, valid_unblock()).await.unwrap();
        answer_decision(
            &pool,
            &decision.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            ACTOR_JESSE,
        )
        .await
        .unwrap();
        let key = effect_outbox_claim_key(&decision.id, &decision.kind).unwrap();
        assert!(claim_effect_outbox(&pool, &key).await.unwrap());
        assert!(
            !claim_effect_outbox(&pool, &key).await.unwrap(),
            "inline and worker claims cannot both win"
        );
    }

    #[tokio::test]
    async fn failed_inline_effect_is_rescheduled_then_dead_lettered() {
        let pool = test_pool().await;
        let decision = create_decision(&pool, valid_unblock()).await.unwrap();
        answer_decision(
            &pool,
            &decision.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            ACTOR_JESSE,
        )
        .await
        .unwrap();
        let key = effect_outbox_claim_key(&decision.id, &decision.kind).unwrap();
        mark_effect_outbox_failed(&pool, &key, "transient")
            .await
            .unwrap();
        let row: (String, i64, String) = sqlx::query_as(
            "SELECT status, attempts, last_error FROM effect_outbox WHERE claim_key = ?",
        )
        .bind(&key)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row, ("pending".to_string(), 1, "transient".to_string()));

        sqlx::query("UPDATE effect_outbox SET attempts = max_attempts - 1 WHERE claim_key = ?")
            .bind(&key)
            .execute(&pool)
            .await
            .unwrap();
        mark_effect_outbox_failed(&pool, &key, "terminal")
            .await
            .unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM effect_outbox WHERE claim_key = ?")
                .bind(&key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "dead");
    }

    #[tokio::test]
    async fn ephemeral_decision_kinds_do_not_enqueue_effects() {
        for req in [
            valid_tool_approval(),
            valid_session_gate("supervisor-1", "request-1"),
        ] {
            let pool = test_pool().await;
            let d = create_decision(&pool, req).await.unwrap();
            answer_decision(
                &pool,
                &d.id,
                &DecisionAnswer {
                    answer: "approve".to_string(),
                    ..Default::default()
                },
                ACTOR_JESSE,
            )
            .await
            .unwrap();

            let count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM effect_outbox WHERE decision_id = ?")
                    .bind(&d.id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(count, 0, "{} must not enqueue an outbox row", d.kind);
        }
    }

    #[tokio::test]
    async fn choice_answer_validates_option_id() {
        let pool = test_pool().await;
        let req = NewDecision {
            kind: "choice".to_string(),
            headline: Some("Pick the colour for the new room".to_string()),
            detail: Some("technical context".to_string()),
            payload: serde_json::json!({
                "question": "Which colour?",
                "options": [
                    {"id": "red", "label": "Red"},
                    {"id": "blue", "label": "Blue"}
                ]
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, req).await.unwrap();

        let bad = DecisionAnswer {
            answer: "choice".to_string(),
            choice_id: Some("green".to_string()),
            ..Default::default()
        };
        let err = answer_decision(&pool, &d.id, &bad, ACTOR_JESSE)
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::Invalid(_)));

        let good = DecisionAnswer {
            answer: "choice".to_string(),
            choice_id: Some("blue".to_string()),
            ..Default::default()
        };
        let (answered, _proof) = answer_decision(&pool, &d.id, &good, ACTOR_JESSE)
            .await
            .unwrap();
        assert_eq!(answered.answer_choice_id.as_deref(), Some("blue"));
    }

    #[tokio::test]
    async fn choice_can_still_be_rejected_without_selecting_an_option() {
        let pool = test_pool().await;
        let d = create_decision(
            &pool,
            NewDecision {
                kind: "choice".to_string(),
                headline: Some("Pick the colour for the new room".to_string()),
                detail: Some("technical context".to_string()),
                payload: serde_json::json!({
                    "question": "Which colour?",
                    "options": [
                        {"id": "red", "label": "Red"},
                        {"id": "blue", "label": "Blue"}
                    ]
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let (answered, _) = answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "reject".to_string(),
                ..Default::default()
            },
            ACTOR_JESSE,
        )
        .await
        .unwrap();
        assert_eq!(answered.answer.as_deref(), Some("reject"));
        assert_eq!(answered.answer_choice_id, None);
    }

    #[tokio::test]
    async fn incompatible_answers_leave_binary_decisions_open() {
        for (req, answer) in [
            (valid_tool_approval(), "input"),
            (valid_file_to_project(), "edit"),
        ] {
            let pool = test_pool().await;
            let d = create_decision(&pool, req).await.unwrap();
            let err = answer_decision(
                &pool,
                &d.id,
                &DecisionAnswer {
                    answer: answer.to_string(),
                    input_text: Some("unsupported content".to_string()),
                    ..Default::default()
                },
                ACTOR_JESSE,
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, AnswerError::Invalid(_)),
                "{answer} must be rejected for {}: {err:?}",
                d.kind
            );

            let unchanged = get_decision(&pool, &d.id).await.unwrap().unwrap();
            assert_eq!(unchanged.status, "open");
            assert_eq!(unchanged.answer, None);
            assert_eq!(unchanged.resolved_at, None);
            let audit_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM decision_audit WHERE decision_id = ?")
                    .bind(&d.id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(audit_count, 1, "only the creation audit should exist");
        }
    }

    #[tokio::test]
    async fn real_non_binary_answer_shapes_remain_supported() {
        let pool = test_pool().await;
        let unblock = create_decision(&pool, valid_unblock()).await.unwrap();
        let (answered, _) = answer_decision(
            &pool,
            &unblock.id,
            &DecisionAnswer {
                answer: "input".to_string(),
                input_text: Some("Try again with a smaller scope".to_string()),
                ..Default::default()
            },
            ACTOR_JESSE,
        )
        .await
        .unwrap();
        assert_eq!(answered.answer.as_deref(), Some("input"));

        let proposal = create_decision(&pool, draft_proposal()).await.unwrap();
        let (answered, _) = answer_decision(
            &pool,
            &proposal.id,
            &DecisionAnswer {
                answer: "edit".to_string(),
                input_text: Some("git pull --rebase".to_string()),
                ..Default::default()
            },
            ACTOR_JESSE,
        )
        .await
        .unwrap();
        assert_eq!(answered.answer.as_deref(), Some("edit"));
    }

    // ── approve-with-edits (edit-as-training) ──

    fn draft_proposal() -> NewDecision {
        NewDecision {
            kind: "automation_proposal".to_string(),
            project_id: Some(PERSONAL_PROJECT_ID.to_string()),
            headline: Some("Automate your morning git sync?".to_string()),
            detail: Some("You've run `git status && git pull` 3 times.".to_string()),
            payload: serde_json::json!({
                "normalized_command": "git status && git pull",
                "occurrence_count": 3,
                "exemplars": ["git status && git pull"],
                "draft": "git status && git pull",
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn draft_field_is_accepted_not_coerced_to_malformed() {
        let pool = test_pool().await;
        let d = create_decision(&pool, draft_proposal()).await.unwrap();
        assert_eq!(
            d.kind, "automation_proposal",
            "payload.draft must not trip deny_unknown_fields"
        );
        assert_eq!(
            d.payload["draft"],
            serde_json::json!("git status && git pull")
        );
    }

    #[tokio::test]
    async fn edit_answer_stores_revised_input_and_is_accepted() {
        let pool = test_pool().await;
        let d = create_decision(&pool, draft_proposal()).await.unwrap();

        let ans = DecisionAnswer {
            answer: "edit".to_string(),
            input_text: Some("git status && git pull --rebase".to_string()),
            ..Default::default()
        };
        let (answered, proof) = answer_decision(&pool, &d.id, &ans, ACTOR_JESSE)
            .await
            .unwrap();
        assert_eq!(answered.status, "answered");
        assert_eq!(answered.answer.as_deref(), Some("edit"));
        assert_eq!(
            answered.answer_input.as_deref(),
            Some("git status && git pull --rebase"),
            "the revised draft is stored in answer_input"
        );
        // The original draft is untouched in the payload — the delta is diffable.
        assert_eq!(
            answered.payload["draft"],
            serde_json::json!("git status && git pull")
        );
        assert_eq!(proof.answer(), "edit");
    }

    #[tokio::test]
    async fn edit_answer_requires_input_text() {
        let pool = test_pool().await;
        let d = create_decision(&pool, draft_proposal()).await.unwrap();
        // An edit with no revision has nothing to accept or learn.
        let ans = DecisionAnswer {
            answer: "edit".to_string(),
            ..Default::default()
        };
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_JESSE)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnswerError::Invalid(_)),
            "edit without input_text must be Invalid: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn edit_answer_rejected_on_choice_kind() {
        let pool = test_pool().await;
        let req = NewDecision {
            kind: "choice".to_string(),
            headline: Some("Pick a colour for the new room".to_string()),
            detail: Some("technical context".to_string()),
            payload: serde_json::json!({
                "question": "Which colour?",
                "options": [
                    {"id": "red", "label": "Red"},
                    {"id": "blue", "label": "Blue"}
                ]
            }),
            ..Default::default()
        };
        let d = create_decision(&pool, req).await.unwrap();
        // You pick a choice; you don't edit it.
        let ans = DecisionAnswer {
            answer: "edit".to_string(),
            input_text: Some("purple".to_string()),
            ..Default::default()
        };
        let err = answer_decision(&pool, &d.id, &ans, ACTOR_JESSE)
            .await
            .unwrap_err();
        assert!(matches!(err, AnswerError::Invalid(_)));
    }

    // ── S3: audit hash chain ──

    #[tokio::test]
    async fn audit_chain_verifies_and_detects_tampering() {
        let pool = test_pool().await;

        // Generate several audit rows: 2 creates + 2 answers.
        let d1 = create_decision(&pool, valid_unblock()).await.unwrap();
        let d2 = create_decision(&pool, valid_unblock()).await.unwrap();
        let ans = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        answer_decision(&pool, &d1.id, &ans, ACTOR_JESSE)
            .await
            .unwrap();
        answer_decision(&pool, &d2.id, &ans, ACTOR_HENRY)
            .await
            .unwrap();

        let report = verify_audit_chain(&pool).await.unwrap();
        assert!(report.intact, "fresh chain must verify: {}", report.detail);
        assert_eq!(report.total_rows, 4);

        // Forge a row with a fabricated hash (INSERT is allowed; UPDATE/DELETE
        // are blocked by triggers). The chain walk must detect it.
        sqlx::query(
            "INSERT INTO decision_audit (decision_id, goal_id, acted_by, tier, outcome, \
             prev_hash, row_hash, created_at) VALUES (?, NULL, 'jesse', 2, 'approve', \
             'forged-prev', 'forged-hash', '2026-06-11T00:00:00.000Z')",
        )
        .bind(&d1.id)
        .execute(&pool)
        .await
        .unwrap();

        let report = verify_audit_chain(&pool).await.unwrap();
        assert!(!report.intact, "forged row must break the chain");
        assert!(report.break_seq.is_some());
    }

    #[tokio::test]
    async fn audit_rows_are_append_only() {
        let pool = test_pool().await;
        create_decision(&pool, valid_unblock()).await.unwrap();

        let upd = sqlx::query("UPDATE decision_audit SET outcome = 'tampered' WHERE seq = 1")
            .execute(&pool)
            .await;
        assert!(upd.is_err(), "UPDATE on decision_audit must be blocked");

        let del = sqlx::query("DELETE FROM decision_audit WHERE seq = 1")
            .execute(&pool)
            .await;
        assert!(del.is_err(), "DELETE on decision_audit must be blocked");
    }

    // ── Inbox queries ──

    #[tokio::test]
    async fn inbox_lists_open_ranked_and_summarizes() {
        let pool = test_pool().await;
        let mut low = valid_unblock();
        low.rank = Some(0.1);
        let mut high = valid_unblock();
        high.rank = Some(0.9);
        let low = create_decision(&pool, low).await.unwrap();
        let high = create_decision(&pool, high).await.unwrap();

        let ans = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        answer_decision(&pool, &low.id, &ans, ACTOR_JESSE)
            .await
            .unwrap();

        let open = list_open_decisions(&pool).await.unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].decision.id, high.id);

        let summary = inbox_summary(&pool).await.unwrap();
        assert_eq!(summary.total_pending, 1);
        assert_eq!(summary.handled_count, 1);
        assert!(summary.oldest_pending_at.is_some());

        let history = decision_history(&pool, 50, None).await.unwrap();
        assert!(
            history.iter().any(|h| h.decision.id == low.id),
            "resolved decision must appear in history"
        );
    }

    // ── session_gate (S3, #429) ──

    fn session_gate_payload_json(session: &str, request: &str) -> serde_json::Value {
        serde_json::json!({
            "question": "Allow the session to run Write?",
            "target_session_id": session,
            "pty_session_id": "pty-1",
            "request_id": request,
            "tool_name": "Write",
            "input": {"path": "foo.txt", "content": "hello"},
            "tool_use_id": "tu_1",
            "options": ["allow", "deny"],
        })
    }

    fn valid_session_gate(session: &str, request: &str) -> NewDecision {
        NewDecision {
            kind: "session_gate".to_string(),
            headline: Some("A terminal session is waiting for permission".to_string()),
            detail: Some("Write {\"path\":\"foo.txt\"}".to_string()),
            payload: session_gate_payload_json(session, request),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn session_gate_created_at_tier2_fail_closed() {
        let pool = test_pool().await;
        let d = create_decision(&pool, valid_session_gate("sup-a", "perm_1"))
            .await
            .unwrap();
        assert_eq!(d.kind, "session_gate");
        // No seeded risk_policy class for 'session_gate' (S4 adds the
        // tool→action_class mapping) → fail-closed to Tier 2, human-only.
        assert_eq!(d.tier, 2);
        assert_eq!(d.payload["request_id"], "perm_1");
        assert_eq!(d.payload["target_session_id"], "sup-a");
    }

    #[tokio::test]
    async fn session_gate_missing_routing_keys_is_malformed() {
        let pool = test_pool().await;
        let mut req = valid_session_gate("sup-a", "perm_1");
        req.payload = serde_json::json!({
            "question": "Allow?",
            "tool_name": "Write",
            "options": ["allow", "deny"],
        });
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed");
        assert_eq!(
            d.payload.get("original_kind").and_then(|v| v.as_str()),
            Some("session_gate")
        );
    }

    #[tokio::test]
    async fn session_gate_with_too_few_options_is_malformed() {
        let pool = test_pool().await;
        let mut req = valid_session_gate("sup-a", "perm_1");
        req.payload["options"] = serde_json::json!(["allow"]);
        let d = create_decision(&pool, req).await.unwrap();
        assert_eq!(d.kind, "malformed");
    }

    /// The finder must match on the (session, request) PAIR: claude's gate ids
    /// are per-session (`perm_1`, `perm_2`, …), so two concurrent sessions can
    /// both be blocked on a `perm_1`.
    #[tokio::test]
    async fn find_open_session_gate_matches_on_session_and_request_pair() {
        let pool = test_pool().await;
        let a = create_decision(&pool, valid_session_gate("sup-a", "perm_1"))
            .await
            .unwrap();
        let b = create_decision(&pool, valid_session_gate("sup-b", "perm_1"))
            .await
            .unwrap();

        let found = find_open_session_gate(&pool, "sup-a", "perm_1")
            .await
            .unwrap()
            .expect("open gate for sup-a must be found");
        assert_eq!(found.id, a.id);
        let found_b = find_open_session_gate(&pool, "sup-b", "perm_1")
            .await
            .unwrap()
            .expect("open gate for sup-b must be found");
        assert_eq!(found_b.id, b.id);
        assert!(find_open_session_gate(&pool, "sup-c", "perm_1")
            .await
            .unwrap()
            .is_none());

        // Superseding closes it for the finder (open-only contract).
        assert!(supersede_decision(&pool, &a.id, "answered in the terminal")
            .await
            .unwrap());
        assert!(find_open_session_gate(&pool, "sup-a", "perm_1")
            .await
            .unwrap()
            .is_none());
    }

    /// The relay line must match the wire shape the in-repo protocol
    /// implementation (`providers/claude_code.rs`) sends in production.
    #[test]
    fn session_gate_relay_line_matches_protocol_wire_shape() {
        let payload: SessionGatePayload =
            serde_json::from_value(session_gate_payload_json("sup-a", "perm_1")).unwrap();

        let allow: serde_json::Value =
            serde_json::from_str(&session_gate_relay_line(&payload, true)).unwrap();
        assert_eq!(allow["type"], "control_response");
        assert_eq!(allow["response"]["subtype"], "success");
        assert_eq!(allow["response"]["request_id"], "perm_1");
        assert_eq!(allow["response"]["response"]["behavior"], "allow");
        assert_eq!(
            allow["response"]["response"]["updatedInput"],
            serde_json::json!({"path": "foo.txt", "content": "hello"})
        );
        assert_eq!(allow["response"]["response"]["toolUseID"], "tu_1");

        let deny: serde_json::Value =
            serde_json::from_str(&session_gate_relay_line(&payload, false)).unwrap();
        assert_eq!(deny["response"]["request_id"], "perm_1");
        assert_eq!(deny["response"]["response"]["behavior"], "deny");
        assert!(deny["response"]["response"]["message"]
            .as_str()
            .unwrap()
            .contains("Denied"));

        // A non-object input must degrade to an empty updatedInput object,
        // never a type error on the session's stdin.
        let mut odd = payload.clone();
        odd.input = serde_json::json!("not-an-object");
        let allow_odd: serde_json::Value =
            serde_json::from_str(&session_gate_relay_line(&odd, true)).unwrap();
        assert!(allow_odd["response"]["response"]["updatedInput"].is_object());
    }

    // ── D30: separation of duties — the reviewer is never the reviewed ──

    /// A goal card in `review`, with `worker_session_id` naming the session
    /// that did the work — the linkage `recognition.rs` reads.
    async fn goal_worked_by(pool: &Pool<Sqlite>, worker_session_id: &str) -> crate::cards::Card {
        crate::cards::seed_goal_columns(pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let col = crate::cards::get_goal_column(pool, PERSONAL_PROJECT_ID, "review")
            .await
            .unwrap()
            .unwrap();
        crate::cards::create_card(
            pool,
            crate::cards::CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: "Self-approval test goal".to_string(),
                description: Some("test".to_string()),
                card_type: Some("goal".to_string()),
                column_id: Some(col.id.clone()),
                created_by: None,
                metadata_json: Some(serde_json::json!({
                    "goal_state": "review",
                    "attempt_count": 1,
                    "worker_session_id": worker_session_id,
                    "worker_session_ids": ["an-earlier-attempt", worker_session_id],
                })),
            },
        )
        .await
        .unwrap()
    }

    async fn review_of(pool: &Pool<Sqlite>, goal_id: &str) -> Decision {
        create_decision(
            pool,
            NewDecision {
                kind: "approve_review".to_string(),
                goal_id: Some(goal_id.to_string()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Goal finished — approve the work?".to_string()),
                detail: Some("The worker reports done.".to_string()),
                payload: serde_json::json!({"diff_paths": ["src/lib.rs"]}),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    fn approve() -> DecisionAnswer {
        DecisionAnswer {
            answer: "approve".to_string(),
            note: None,
            choice_id: None,
            input_text: None,
        }
    }

    #[tokio::test]
    async fn goal_worker_cannot_approve_the_review_of_its_own_goal() {
        let pool = test_pool().await;
        let card = goal_worked_by(&pool, "sess-worker").await;
        let d = review_of(&pool, &card.id).await;
        assert_eq!(d.tier, 1, "goal_approve_standard seeds at tier 1");

        let err = answer_decision_as_session(
            &pool,
            &d.id,
            &approve(),
            ACTOR_HENRY,
            "henry-chat",
            "sess-worker",
        )
        .await
        .expect_err("a goal worker must not approve its own goal's review");
        assert!(
            matches!(err, AnswerError::SelfReference(_)),
            "expected SelfReference, got {err:?}"
        );

        let still = get_decision(&pool, &d.id).await.unwrap().unwrap();
        assert_eq!(still.status, "open", "a refused answer leaves it open");
    }

    #[tokio::test]
    async fn a_past_attempts_worker_session_is_also_blocked() {
        let pool = test_pool().await;
        let card = goal_worked_by(&pool, "sess-worker").await;
        let d = review_of(&pool, &card.id).await;

        let err = answer_decision_as_session(
            &pool,
            &d.id,
            &approve(),
            ACTOR_HENRY,
            "henry-chat",
            "an-earlier-attempt",
        )
        .await
        .expect_err("an earlier attempt's worker judged the same work");
        assert!(matches!(err, AnswerError::SelfReference(_)));
    }

    #[tokio::test]
    async fn a_session_that_did_not_do_the_work_may_answer() {
        let pool = test_pool().await;
        let card = goal_worked_by(&pool, "sess-worker").await;
        let d = review_of(&pool, &card.id).await;

        let (answered, _proof) = answer_decision_as_session(
            &pool,
            &d.id,
            &approve(),
            ACTOR_HENRY,
            "henry-chat",
            "sess-chat-with-jesse",
        )
        .await
        .expect("an uninvolved session still holds its normal tier authority");
        assert_eq!(answered.status, "answered");
        assert_eq!(answered.acted_by.as_deref(), Some(ACTOR_HENRY));
    }

    #[tokio::test]
    async fn a_payload_naming_the_answering_session_is_refused() {
        let pool = test_pool().await;
        // The goal card names a DIFFERENT worker, so only the payload scan can
        // catch this one.
        let card = goal_worked_by(&pool, "someone-else").await;
        let d = create_decision(
            &pool,
            NewDecision {
                kind: "approve_review".to_string(),
                goal_id: Some(card.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Goal finished — approve the work?".to_string()),
                detail: Some("The worker reports done.".to_string()),
                payload: serde_json::json!({
                    "completion_check": "proof of work from session sess-subject",
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(d.tier, 1, "sanity: still the tier the chat ceiling allows");

        let err = answer_decision_as_session(
            &pool,
            &d.id,
            &approve(),
            ACTOR_HENRY,
            "henry-chat",
            "sess-subject",
        )
        .await
        .expect_err("the payload names the answering session as the subject");
        assert!(matches!(err, AnswerError::SelfReference(_)));
    }

    #[tokio::test]
    async fn the_anonymous_answer_paths_are_untouched() {
        // The HTTP/voice routes answer as jesse with no in-process session.
        // The self-reference block must not change them: it arms only when a
        // caller declares which session is answering.
        let pool = test_pool().await;
        let card = goal_worked_by(&pool, "sess-worker").await;
        let d = review_of(&pool, &card.id).await;

        let (answered, _proof) = answer_decision(&pool, &d.id, &approve(), ACTOR_JESSE)
            .await
            .expect("jesse's own hand is never self-referential");
        assert_eq!(answered.status, "answered");
    }

    // ── D29: voice proposes, a tap commits ──

    /// A Tier-2 decision, i.e. the tier the spoken path used to be able to
    /// clear outright.
    async fn tier2_risk_gate(pool: &Pool<Sqlite>) -> Decision {
        create_decision(
            pool,
            NewDecision {
                kind: "risk_gate".to_string(),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Allow a shell command to run".to_string()),
                detail: Some("cc_shell: rm -rf ./build".to_string()),
                payload: serde_json::json!({
                    "action_class": "cc_shell",
                    "summary": "remove the build directory",
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn staging_leaves_the_decision_open_and_unanswered() {
        let pool = test_pool().await;
        let d = tier2_risk_gate(&pool).await;
        assert_eq!(
            d.tier, 2,
            "sanity: cc_shell is the tier voice must not clear"
        );

        let staged = stage_answer(&pool, &d.id, "approve", None, "voice")
            .await
            .expect("a proposal is always allowed — it grants nothing");
        assert_eq!(staged.answer, "approve");
        assert_eq!(staged.staged_via, "voice");

        let after = get_decision(&pool, &d.id).await.unwrap().unwrap();
        assert_eq!(after.status, "open", "staging must not resolve anything");
        assert!(after.answer.is_none());
        assert!(after.acted_by.is_none());
        assert_eq!(
            after.staged_answer.as_ref().map(|s| s.answer.as_str()),
            Some("approve")
        );

        // And nothing was written to the authority record.
        let audit_answers: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM decision_audit WHERE decision_id = ? AND outcome != 'created'",
        )
        .bind(&d.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(audit_answers, 0, "a proposal is not an audited act");

        // No effect was queued either.
        let outbox: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM effect_outbox WHERE decision_id = ?")
                .bind(&d.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(outbox, 0);
    }

    #[tokio::test]
    async fn the_tap_commits_the_staged_verdict_as_jesse_not_as_voice() {
        let pool = test_pool().await;
        let d = tier2_risk_gate(&pool).await;
        stage_answer(&pool, &d.id, "approve", None, "voice")
            .await
            .unwrap();

        // The confirm surface answers through the ordinary path, under the
        // tapping device's own credential.
        let (answered, _proof) = answer_decision_with_principal(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            ACTOR_JESSE,
            "master",
        )
        .await
        .expect("the tap is the authentication");
        assert_eq!(answered.status, "answered");
        assert_eq!(answered.acted_by.as_deref(), Some("jesse"));
        assert!(
            answered.staged_answer.is_none(),
            "the commit consumes the proposal"
        );

        let (acted_by, principal): (String, Option<String>) = sqlx::query_as(
            "SELECT acted_by, principal FROM decision_audit \
             WHERE decision_id = ? AND outcome = 'approve'",
        )
        .bind(&d.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(acted_by, "jesse");
        assert_eq!(
            principal.as_deref(),
            Some("master"),
            "the audit names the credential that committed, never 'voice'"
        );
    }

    #[tokio::test]
    async fn a_staged_verdict_expires_and_stops_being_offered() {
        let pool = test_pool().await;
        let d = tier2_risk_gate(&pool).await;
        stage_answer(&pool, &d.id, "reject", None, "voice")
            .await
            .unwrap();

        // Age it past the TTL in place — the same row the sweep and the read
        // path both see.
        let stale = serde_json::json!({
            "answer": "reject",
            "note": null,
            "staged_at": (chrono::Utc::now()
                - chrono::Duration::seconds(STAGED_ANSWER_TTL_SECS + 60))
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string(),
            "staged_via": "voice",
        })
        .to_string();
        sqlx::query("UPDATE decisions SET staged_answer_json = ? WHERE id = ?")
            .bind(&stale)
            .bind(&d.id)
            .execute(&pool)
            .await
            .unwrap();

        assert!(
            staged_answer(&pool, &d.id).await.unwrap().is_none(),
            "an expired proposal is never offered for commit"
        );
        assert_eq!(expire_stale_staged_answers(&pool).await.unwrap(), 1);
        assert!(
            staged_answer(&pool, &d.id).await.unwrap().is_none(),
            "and the sweep clears the row"
        );

        // A fresh one survives the same sweep.
        stage_answer(&pool, &d.id, "reject", None, "voice")
            .await
            .unwrap();
        assert_eq!(expire_stale_staged_answers(&pool).await.unwrap(), 0);
        assert!(staged_answer(&pool, &d.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn discarding_a_staged_verdict_clears_it() {
        let pool = test_pool().await;
        let d = tier2_risk_gate(&pool).await;
        stage_answer(&pool, &d.id, "approve", None, "voice")
            .await
            .unwrap();
        assert!(clear_staged_answer(&pool, &d.id).await.unwrap());
        assert!(staged_answer(&pool, &d.id).await.unwrap().is_none());
        assert!(
            !clear_staged_answer(&pool, &d.id).await.unwrap(),
            "discarding twice is a no-op, not an error"
        );
        let after = get_decision(&pool, &d.id).await.unwrap().unwrap();
        assert_eq!(
            after.status, "open",
            "discard leaves the decision to answer"
        );
    }

    #[tokio::test]
    async fn staging_refuses_a_resolved_decision_and_a_non_verdict() {
        let pool = test_pool().await;
        let d = tier2_risk_gate(&pool).await;
        assert!(matches!(
            stage_answer(&pool, &d.id, "choice", None, "voice")
                .await
                .expect_err("only a bare verdict can be staged"),
            AnswerError::Invalid(_)
        ));

        answer_decision(&pool, &d.id, &approve(), ACTOR_JESSE)
            .await
            .unwrap();
        assert!(matches!(
            stage_answer(&pool, &d.id, "approve", None, "voice")
                .await
                .expect_err("an answered decision takes no proposals"),
            AnswerError::AlreadyResolved(_)
        ));
    }

    // ── Decision Inbox modal redesign: summary / effects / handled / D5 / D6 ──

    fn summary(payload: serde_json::Value, headline: &str, detail: &str) -> String {
        summarize_decision("unblock", &payload, true, headline, detail)
            .expect("a goal unblock always has a summary")
    }

    fn assert_plain(s: &str) {
        assert!(s.ends_with('.'), "{s}");
        let sentences = s.matches(". ").count() + 1;
        assert!(sentences <= 2, "at most two sentences: {s}");
        assert!(!s.contains("goal-"), "no ids: {s}");
        assert!(!s.contains('"'), "no quoted titles: {s}");
    }

    #[test]
    fn summary_classifier_covers_every_park_reason() {
        let cases: Vec<(serde_json::Value, &str, &str, &str)> = vec![
            // Per-attempt wallclock, legacy row (no cause): read from detail.
            (
                serde_json::json!({"reason": "wallclock_cap", "spent": 240, "cap": 240}),
                "\"Instrument event detail pages\" is out of budget and needs your direction",
                "Goal goal-1 parked: wallclock cap exhausted (240s elapsed of 240s). Last \
                 error: worker exceeded its time bound; salvage: no commits past the dispatch \
                 baseline — nothing to salvage",
                "Ran out of time: each attempt gets 4 min, and this one used all of it. It \
                 made no changes worth keeping.",
            ),
            // Whole-goal wall budget.
            (
                serde_json::json!({"reason": "wallclock_cap", "spent": 7200, "cap": 3600,
                                   "cause": "wall_budget"}),
                "Goal ran out of time and needs your direction",
                "Goal goal-1 parked: wallclock cap exhausted. Last error: worker crashed",
                "Ran out of time: this goal has 1 h in total, and it has used all of it.",
            ),
            // Wall budget too small for another attempt.
            (
                serde_json::json!({"reason": "wallclock_cap", "spent": 3000, "cap": 3600,
                                   "cause": "wall_budget"}),
                "Goal ran out of time and needs your direction",
                "x",
                "Ran out of time: this goal has 1 h in total, and too little is left for \
                 another attempt.",
            ),
            (
                serde_json::json!({"reason": "attempt_cap", "spent": 3, "cap": 3}),
                "h",
                "Goal goal-1 parked: attempt cap exhausted (3/3 attempts). Last error: boom",
                "Used all 3 attempts without finishing.",
            ),
            (
                serde_json::json!({"reason": "attempt_cap", "spent": 3, "cap": 3,
                                   "cause": "review_rejected"}),
                "h",
                "d",
                "The work was sent back in review until it used all 3 attempts.",
            ),
            (
                serde_json::json!({"reason": "token_budget", "spent": 120000, "cap": 100000}),
                "h",
                "d",
                "Ran out of budget: it used its whole allowance of 100k tokens.",
            ),
            (
                serde_json::json!({"reason": "refinement_budget", "spent": 3, "cap": 3}),
                "h",
                "d",
                "Its checks kept failing: it was sent back to fix them 3 times, which is the \
                 limit.",
            ),
            // Verify failure found by salvage (structured).
            (
                serde_json::json!({"reason": "attempt_cap", "spent": 3, "cap": 3,
                    "salvage": {"outcome": "salvage_verify_failed", "commits_past_baseline": 2}}),
                "h",
                "d",
                "Used all 3 attempts without finishing. Its changes did not pass their checks.",
            ),
            // Unlanded commits (legacy detail).
            (
                serde_json::json!({"reason": "attempt_cap", "spent": 3, "cap": 3}),
                "h",
                "Last error: x; salvage: 2 commit(s) past baseline, but no wall budget remains",
                "Used all 3 attempts without finishing. It left 2 saved changes that have not \
                 landed yet.",
            ),
            // Escalations (worker asked).
            (
                serde_json::json!({"reason": "stuck"}),
                "Which database should I use?",
                "Which database should I use?\nescalate_kind: information",
                "The worker stopped to ask you a question before going further.",
            ),
            (
                serde_json::json!({"reason": "stuck"}),
                "Needs an API key",
                "Needs a key\nescalate_kind: credential",
                "The worker needs a password, key or sign-in it doesn't have, so it stopped to \
                 ask you.",
            ),
            // Legacy stuck rows, classified from their headline/detail.
            (
                serde_json::json!({"reason": "stuck"}),
                "\"Build it\" looks stuck in a loop and needs your direction",
                "The runaway-loop guard stopped this goal's worker: repeated edits.",
                "The worker kept repeating the same steps, so it was stopped. Its work so far \
                 is kept.",
            ),
            (
                serde_json::json!({"reason": "stuck"}),
                "\"Build it\" was held repeatedly and needs your direction",
                "held repeatedly with no verify",
                "The work was held back more than once because it couldn't be verified.",
            ),
            (
                serde_json::json!({"reason": "stuck", "cause": "credential_blocked"}),
                "h",
                "d",
                "The worker tried to commit something that looks like a password or key, so it \
                 was stopped.",
            ),
            (
                serde_json::json!({"reason": "stuck"}),
                "Goal work could not land and needs a manual merge or rebase",
                "finished on branch, but it could not be fast-forwarded onto trunk",
                "The finished work couldn't be merged automatically. It needs a manual merge or \
                 rebase.",
            ),
            (
                serde_json::json!({"reason": "stuck"}),
                "Something odd",
                "no recognisable marker",
                "The goal got stuck and paused so you can decide what happens next.",
            ),
        ];
        for (payload, headline, detail, expected) in cases {
            let got = summary(payload.clone(), headline, detail);
            assert_eq!(got, expected, "payload {payload}");
            assert_plain(&got);
        }

        // A scheduled job pause, and a goal-less scheduler escalation.
        assert_eq!(
            summarize_decision(
                "unblock",
                &serde_json::json!({"reason": CONSECUTIVE_FAILURE_LIMIT, "failure_count": 3}),
                false,
                "h",
                "d",
            )
            .as_deref(),
            Some("This scheduled job failed 3 times in a row, so its runs are paused.")
        );
        assert_eq!(
            summarize_decision(
                "unblock",
                &serde_json::json!({"reason": "attempt_cap", "spent": 5, "cap": 5}),
                false,
                "h",
                "Scheduled job 'x' failed after exhausting 5 of 5 retries.",
            )
            .as_deref(),
            Some("A scheduled job kept failing and used all 5 of its retries.")
        );
        // Kinds with nothing clearer than their headline say nothing.
        assert_eq!(
            summarize_decision("choice", &serde_json::json!({}), true, "h", "d"),
            None
        );
    }

    /// D4: every kind's `effects` map is keyed on exactly the answers the
    /// answer route accepts for it — no button without a sentence, no sentence
    /// for an answer the route refuses.
    #[test]
    fn effects_map_matches_allowed_answers_for_every_kind() {
        let variants: Vec<(&str, serde_json::Value, bool)> = vec![
            ("approve_review", serde_json::json!({}), true),
            (
                "unblock",
                serde_json::json!({"reason": "attempt_cap"}),
                true,
            ),
            (
                "unblock",
                serde_json::json!({"reason": "wallclock_cap"}),
                true,
            ),
            (
                "unblock",
                serde_json::json!({"reason": "attempt_cap"}),
                false,
            ),
            (
                "unblock",
                serde_json::json!({"reason": CONSECUTIVE_FAILURE_LIMIT}),
                false,
            ),
            (
                "choice",
                serde_json::json!({"proposal": PROPOSAL_CHECK_APPROVAL}),
                false,
            ),
            (
                "choice",
                serde_json::json!({"proposal": PROPOSAL_DEBUG_DISPATCH}),
                true,
            ),
            (
                "choice",
                serde_json::json!({"proposal": PROPOSAL_ROADMAP_CREATE}),
                false,
            ),
            ("choice", serde_json::json!({}), true),
            ("choice", serde_json::json!({}), false),
            (
                "risk_gate",
                serde_json::json!({"action_class": "user_data_deletion"}),
                true,
            ),
            (
                "risk_gate",
                serde_json::json!({"action_class": "other"}),
                false,
            ),
            (
                "automation_proposal",
                serde_json::json!({"normalized_command": "ls"}),
                false,
            ),
            ("enrichment_proposal", serde_json::json!({}), false),
            ("project_intel_proposal", serde_json::json!({}), false),
            ("file_to_project", serde_json::json!({}), false),
            ("model_upgrade", serde_json::json!({}), false),
            ("config_change_proposal", serde_json::json!({}), false),
            ("tool_approval", serde_json::json!({}), false),
            ("session_gate", serde_json::json!({}), false),
            ("capability_gap", serde_json::json!({}), false),
            ("regression_proposal", serde_json::json!({}), false),
            ("person_merge_proposal", serde_json::json!({}), false),
            ("person_delete_proposal", serde_json::json!({}), false),
            ("council_action", serde_json::json!({}), false),
            ("malformed", serde_json::json!({}), false),
        ];
        for (kind, payload, has_goal) in variants {
            let effects = crate::decisions_effects::answer_effects(kind, &payload, has_goal);
            let mut keys: Vec<&str> = effects.keys().map(String::as_str).collect();
            let mut allowed = allowed_answers(kind, &payload);
            keys.sort_unstable();
            allowed.sort_unstable();
            assert_eq!(keys, allowed, "kind {kind} payload {payload}");
            for (answer, sentence) in &effects {
                assert!(
                    !sentence.is_empty() && sentence.ends_with('.'),
                    "{kind}/{answer}: {sentence}"
                );
            }
        }
        let goal_unblock = crate::decisions_effects::answer_effects(
            "unblock",
            &serde_json::json!({"reason": "wallclock_cap"}),
            true,
        );
        assert_eq!(
            goal_unblock["approve"],
            "Wakes the goal with a fresh time budget and more attempts."
        );
        assert!(goal_unblock["reject"].starts_with("Cancels this goal"));
        let automation = crate::decisions_effects::answer_effects(
            "automation_proposal",
            &serde_json::json!({}),
            false,
        );
        assert_eq!(
            automation["approve"],
            "Makes the draft available for setup in Automate."
        );
        let gate =
            crate::decisions_effects::answer_effects("session_gate", &serde_json::json!({}), false);
        for (answer, ruling) in [("approve", "yes"), ("reject", "no")] {
            assert_eq!(
                gate[answer],
                format!(
                    "Records your {ruling}. The session keeps waiting until you answer it in its \
                     terminal tab."
                )
            );
        }
    }

    /// D6: a scheduled-job unblock offers only what `scheduled_job_resume`
    /// takes; the general (non-HTTP) answer path still refuses it outright.
    #[test]
    fn scheduled_job_unblock_answers_are_resume_or_keep_paused() {
        let payload = serde_json::json!({"reason": CONSECUTIVE_FAILURE_LIMIT});
        assert_eq!(
            allowed_answers("unblock", &payload),
            vec!["approve", "reject"]
        );
        assert_eq!(
            allowed_answers("unblock", &serde_json::json!({"reason": "stuck"})),
            vec!["approve", "reject", "input"]
        );
    }

    // ── Inbox fix group: summaries, effects and headlines that told the
    // user something false ──

    /// Salvage outcomes that are not "no changes": a branch already on the
    /// trunk DID land, a missing baseline measured nothing, and quarantined
    /// uncommitted work is real work kept for the user — structured payloads
    /// and legacy detail alike.
    #[test]
    fn salvage_never_calls_landed_unmeasured_or_held_back_work_no_changes() {
        let timeout = "Ran out of time: each attempt gets 4 min, and this one used all of it.";
        let base = |salvage: serde_json::Value| {
            serde_json::json!({"reason": "wallclock_cap", "spent": 240, "cap": 240,
                               "cause": "attempt_timeout", "salvage": salvage})
        };
        let legacy = serde_json::json!({"reason": "wallclock_cap", "spent": 240, "cap": 240});
        let legacy_detail = |salvage: &str| {
            format!(
                "Goal goal-1 parked: wallclock cap exhausted (240s elapsed of 240s). Last \
                 error: worker exceeded its time bound; salvage: {salvage}"
            )
        };
        let landed = "3 commit(s) past the rolling redispatch baseline, but the branch tip is \
                      already an ancestor of the project's trunk — nothing left to land";
        let quarantined = "no commits past the dispatch baseline — nothing to salvage; \
                           uncommitted changes NOT checkpointed — the credential guard flagged \
                           them (.env); left uncommitted in /tmp/wt, worktree kept for a human";
        let kept = "It left unsaved changes that looked like they held a password or key; they \
                    are kept for you to check.";
        let cases: Vec<(serde_json::Value, String, String)> = vec![
            (
                base(
                    serde_json::json!({"outcome": "salvage_skipped_already_landed",
                                        "commits_past_baseline": 0}),
                ),
                "d".to_string(),
                format!("{timeout} Its changes have already landed."),
            ),
            (
                legacy.clone(),
                legacy_detail(landed),
                format!("{timeout} Its changes have already landed."),
            ),
            (
                base(serde_json::json!({"outcome": "salvage_skipped_no_baseline"})),
                "d".to_string(),
                timeout.to_string(),
            ),
            (
                legacy.clone(),
                legacy_detail("no dispatch baseline recorded — nothing to salvage"),
                timeout.to_string(),
            ),
            (
                base(serde_json::json!({"outcome": "salvage_skipped_no_commits",
                                        "commits_past_baseline": 0,
                                        "uncommitted_work_quarantined": true})),
                "d".to_string(),
                format!("{timeout} {kept}"),
            ),
            (
                legacy,
                legacy_detail(quarantined),
                format!("{timeout} {kept}"),
            ),
        ];
        for (payload, detail, expected) in cases {
            let got = summary(payload.clone(), "h", &detail);
            assert_eq!(got, expected, "payload {payload} detail {detail}");
            assert_plain(&got);
        }
        // A genuine zero-commit park still says so.
        assert!(summary(
            base(serde_json::json!({"outcome": "salvage_skipped_no_commits",
                                    "commits_past_baseline": 0})),
            "h",
            "d"
        )
        .ends_with("It made no changes worth keeping."));
    }

    /// A wall-clock park the run imposed from outside (shutdown, stall, the
    /// run's own limit) is never "each attempt gets 0 seconds". Legacy rows
    /// the shutdown sweep stamped `attempt_timeout` with a 0 cap included.
    #[test]
    fn run_imposed_parks_are_never_explained_as_a_per_attempt_timeout() {
        let wall = serde_json::json!({"reason": "wallclock_cap", "spent": 0, "cap": 0});
        let detail = |prefix: &str| {
            format!(
                "Goal goal-1 parked: wallclock cap exhausted (0s elapsed of 0s). Last error: \
                 {prefix}; salvage: no dispatch baseline recorded — nothing to salvage"
            )
        };
        for (park, expected) in [
            (
                crate::goal_transition::TimeoutPark::Shutdown,
                "Paused because the run shut down while it was still working.",
            ),
            (
                crate::goal_transition::TimeoutPark::Stalled,
                "Paused because the run found its worker stalled.",
            ),
            (
                crate::goal_transition::TimeoutPark::RunTimeLimit,
                "Paused because the run reached its own time limit while it was still working.",
            ),
        ] {
            let got = summary(wall.clone(), "h", &detail(park.error_prefix()));
            assert_eq!(got, expected, "{park:?}");
            assert_plain(&got);
        }
        let legacy_shutdown = serde_json::json!({"reason": "wallclock_cap", "spent": 0, "cap": 0,
                                                 "cause": "attempt_timeout"});
        let got = summary(legacy_shutdown, "h", "d");
        assert!(!got.contains("each attempt gets"), "{got}");
    }

    /// `park_refused_goal` rows minted before it took a cause were all stamped
    /// `auto_land_refused`; an escalation or uninspectable-worktree park must
    /// still never read "The work is finished".
    #[test]
    fn a_non_landing_park_never_reads_as_finished_work() {
        let stamped = serde_json::json!({"reason": "stuck", "cause": "auto_land_refused"});
        assert_eq!(
            summary(
                stamped.clone(),
                "Goal is blocked and needs your direction",
                "Goal goal-1 parked: escalated without a headless-resolvable option \
                 (human-only choice, retry cap, or open unblock)",
            ),
            "The worker asked something only you can answer, so the goal is paused."
        );
        assert_eq!(
            summary(
                stamped.clone(),
                "Goal is blocked and needs your direction",
                "Goal goal-1 parked: could not inspect the goal worktree: gone; commit and \
                 declare done again",
            ),
            "Its work couldn't be checked, so the goal was paused before it was done."
        );
        assert_eq!(
            summary(
                stamped,
                "Goal is blocked",
                "Goal goal-1 parked: rebase re-verify failed"
            ),
            "The work is finished, but it wasn't allowed to land on its own."
        );
    }

    /// The agent's name is per-user: these summaries name no persona (the
    /// repo-wide `identity_name_guard` scan failed on the old literals).
    #[test]
    fn summaries_name_no_persona() {
        let cases = [
            (
                "malformed",
                "This request was filed incorrectly, so it can't be acted on.",
            ),
            (
                "capability_gap",
                "There was no tool for this, so this asks whether one should be added.",
            ),
            (
                "regression_proposal",
                "This would turn a past failure into a test, so it gets caught if it happens \
                 again.",
            ),
        ];
        for (kind, expected) in cases {
            assert_eq!(
                summarize_decision(kind, &serde_json::json!({}), false, "h", "d").as_deref(),
                Some(expected),
                "{kind}"
            );
        }
    }

    /// An unblock's answers only move a goal paused on it. For a running
    /// goal's unblock (a worker's question) the copy is record-only; for a
    /// merge-conflict unblock (filed after the goal completed) it promises no
    /// wake and no cancel; a token-budget park's approve says it grants tokens.
    #[test]
    fn unblock_effects_follow_what_the_arms_do() {
        let stuck = serde_json::json!({"reason": "stuck"});
        let running =
            crate::decisions_effects::answer_effects_for_goal("unblock", &stuck, Some(false));
        let parked =
            crate::decisions_effects::answer_effects_for_goal("unblock", &stuck, Some(true));
        assert!(
            running["reject"].contains("not cancelled"),
            "{}",
            running["reject"]
        );
        assert!(
            !running["approve"].contains("Wakes"),
            "{}",
            running["approve"]
        );
        assert!(parked["reject"].starts_with("Cancels this goal"));
        assert!(parked["approve"].starts_with("Wakes the goal"));

        let merge = serde_json::json!({"reason": "stuck", "cause": "merge_conflict"});
        let effects = crate::decisions_effects::answer_effects("unblock", &merge, true);
        assert!(
            effects["approve"].contains("Nothing is merged"),
            "{}",
            effects["approve"]
        );
        assert!(
            !effects["reject"].contains("Cancels"),
            "{}",
            effects["reject"]
        );

        let tokens = serde_json::json!({"reason": "token_budget"});
        let effects = crate::decisions_effects::answer_effects("unblock", &tokens, true);
        assert_eq!(
            effects["approve"],
            "Wakes the goal with a fresh token allowance and more attempts."
        );

        // Every variant is keyed on exactly the answers the route accepts.
        for (payload, parked) in [
            (&stuck, Some(false)),
            (&stuck, Some(true)),
            (&merge, Some(false)),
            (&tokens, Some(true)),
        ] {
            let effects =
                crate::decisions_effects::answer_effects_for_goal("unblock", payload, parked);
            let mut keys: Vec<&str> = effects.keys().map(String::as_str).collect();
            let mut allowed = allowed_answers("unblock", payload);
            keys.sort_unstable();
            allowed.sort_unstable();
            assert_eq!(keys, allowed, "payload {payload} parked {parked:?}");
        }
    }

    async fn goal_card_in(pool: &Pool<Sqlite>, state: &str, title: &str) -> crate::cards::Card {
        crate::cards::seed_goal_columns(pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let col = crate::cards::get_goal_column(pool, PERSONAL_PROJECT_ID, state)
            .await
            .unwrap()
            .unwrap();
        crate::cards::create_card(
            pool,
            crate::cards::CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: title.to_string(),
                description: None,
                card_type: Some("goal".to_string()),
                column_id: Some(col.id.clone()),
                created_by: None,
                metadata_json: Some(serde_json::json!({"goal_state": state})),
            },
        )
        .await
        .unwrap()
    }

    /// The inbox reads each goal's state, so a running goal's unblock is
    /// shown with record-only copy while a parked goal's says Reject cancels.
    #[tokio::test]
    async fn open_unblocks_are_presented_for_their_goals_current_state() {
        let pool = test_pool().await;
        let running = goal_card_in(&pool, "in_progress", "Fix login retry").await;
        let parked = goal_card_in(&pool, "failed", "Add CSV export").await;
        for goal in [&running, &parked] {
            create_decision(
                &pool,
                NewDecision {
                    goal_id: Some(goal.id.clone()),
                    ..valid_unblock()
                },
            )
            .await
            .unwrap();
        }
        let items = list_open_decisions(&pool).await.unwrap();
        let reject_for = |goal_id: &str| {
            items
                .iter()
                .find(|i| i.decision.goal_id.as_deref() == Some(goal_id))
                .map(|i| i.presentation.effects["reject"].clone())
                .unwrap()
        };
        assert!(reject_for(running.id.as_str()).contains("not cancelled"));
        assert!(reject_for(parked.id.as_str()).starts_with("Cancels this goal"));
    }

    fn unblock_of(goal: &crate::cards::Card) -> NewDecision {
        NewDecision {
            goal_id: Some(goal.id.clone()),
            ..valid_unblock()
        }
    }

    /// `decisions_effects::reject_ends_goal`, before the answer is stored and
    /// after: the reject arm asks it once more when the answer is in.
    #[tokio::test]
    async fn a_reject_ends_only_a_goal_that_is_parked_on_that_decision() {
        use crate::decisions_effects::reject_ends_goal;
        let pool = test_pool().await;
        let reject = DecisionAnswer {
            answer: "reject".to_string(),
            ..Default::default()
        };

        let mut cases = Vec::new();
        for (state, ends) in [
            ("failed", true),
            ("triage", true),
            ("in_progress", false),
            ("complete", false),
            ("cancelled", false),
        ] {
            let goal = goal_card_in(&pool, state, state).await;
            cases.push((state, unblock_of(&goal), ends));
        }
        cases.push(("no goal", valid_unblock(), false));
        let reviewed = goal_card_in(&pool, "failed", "a parked goal's review").await;
        cases.push((
            "another kind",
            NewDecision {
                kind: "approve_review".to_string(),
                payload: serde_json::json!({}),
                ..unblock_of(&reviewed)
            },
            false,
        ));
        for (case, new, ends) in cases {
            let kind = new.kind.clone();
            let open = create_decision(&pool, new).await.unwrap();
            assert_eq!(open.kind, kind, "{case}");
            assert_eq!(
                reject_ends_goal(&pool, &open).await.unwrap(),
                ends,
                "{case}"
            );
            let (answered, _) = answer_decision(&pool, &open.id, &reject, ACTOR_JESSE)
                .await
                .unwrap();
            assert_eq!(answered.status, "answered", "{case}");
            assert_eq!(
                reject_ends_goal(&pool, &answered).await.unwrap(),
                ends,
                "{case}, answered"
            );
        }

        // Two open unblocks: the goal waits on the one that is not answered,
        // whichever was filed first.
        for newest_first in [false, true] {
            let goal = goal_card_in(&pool, "failed", "two questions").await;
            let mut both = Vec::new();
            for _ in 0..2 {
                both.push(create_decision(&pool, unblock_of(&goal)).await.unwrap());
            }
            if newest_first {
                both.reverse();
            }
            let (asked, other) = (&both[0], &both[1]);
            assert!(!reject_ends_goal(&pool, asked).await.unwrap());
            let (answered, _) = answer_decision(&pool, &asked.id, &reject, ACTOR_JESSE)
                .await
                .unwrap();
            assert!(!reject_ends_goal(&pool, &answered).await.unwrap());
            assert!(reject_ends_goal(&pool, other).await.unwrap());
        }

        // A scheduled job's unblock is the scheduler's, even with a goal id.
        let goal = goal_card_in(&pool, "failed", "not the job's").await;
        sqlx::query(
            "INSERT INTO decisions(id, kind, goal_id, tier, headline, detail, payload_json) \
             VALUES ('job', 'unblock', ?, 2, 'pause', 'fixture', ?)",
        )
        .bind(&goal.id)
        .bind(serde_json::json!({"reason": CONSECUTIVE_FAILURE_LIMIT}).to_string())
        .execute(&pool)
        .await
        .unwrap();
        let mut job = get_decision(&pool, "job").await.unwrap().unwrap();
        assert!(!reject_ends_goal(&pool, &job).await.unwrap());
        job.status = "answered".to_string();
        assert!(!reject_ends_goal(&pool, &job).await.unwrap());
    }

    /// Clients read `reject_ends_goal` from the list; the sentence for
    /// `reject` says the same.
    #[tokio::test]
    async fn the_open_list_says_which_reject_ends_its_goal() {
        let pool = test_pool().await;
        let running = goal_card_in(&pool, "in_progress", "Fix login retry").await;
        let parked = goal_card_in(&pool, "failed", "Add CSV export").await;
        let twice = goal_card_in(&pool, "failed", "Two questions").await;
        let mut expected = std::collections::HashMap::new();
        for (goal, ends) in [
            (&running, false),
            (&parked, true),
            (&twice, false),
            (&twice, false),
        ] {
            let d = create_decision(&pool, unblock_of(goal)).await.unwrap();
            expected.insert(d.id, ends);
        }
        // An open question of another kind is nothing a parked goal waits on.
        let review = NewDecision {
            kind: "approve_review".to_string(),
            payload: serde_json::json!({}),
            ..unblock_of(&parked)
        };
        let review = create_decision(&pool, review).await.unwrap();
        assert_eq!(review.kind, "approve_review");
        expected.insert(review.id, false);
        let items = list_open_decisions(&pool).await.unwrap();
        assert_eq!(items.len(), 5);
        for item in &items {
            let read = crate::decisions_effects::reject_ends_goal(&pool, &item.decision).await;
            assert_eq!(item.presentation.reject_ends_goal, Some(read.unwrap()));
        }
        for item in serde_json::to_value(&items).unwrap().as_array().unwrap() {
            let ends = expected[item["id"].as_str().unwrap()];
            assert_eq!(item["reject_ends_goal"], serde_json::json!(ends), "{item}");
            let sentence = item["effects"]["reject"].as_str().unwrap();
            assert_eq!(sentence.starts_with("Cancels this goal"), ends, "{item}");
            assert!(item["effects"]["approve"].is_string(), "{item}");
        }
        // Nothing read the goal here, so nothing is claimed about it.
        assert_eq!(present_decision(&items[0].decision).reject_ends_goal, None);
    }

    /// A security fix is never reworked, so a reject of its review declines it
    /// for good. Every other review is sent back, in the words it always had.
    #[tokio::test]
    async fn a_reject_of_a_security_fixs_review_ends_it_and_the_list_says_so() {
        const SENT_BACK: &str = "Sends the work back for another attempt, with your note as the \
                                 reason. If it has no attempts left, the goal is paused for you \
                                 instead.";
        const DECLINED: &str = "Declines this security fix for good. It won't be offered again. \
                                The branch stays on your Mac.";
        let pool = test_pool().await;
        let by_tag = serde_json::json!({"tags": ["security_fix"]});
        let by_record = serde_json::json!({"security_fix": {"short_id": "abcd1234"}});
        let mut expected = std::collections::HashMap::new();
        for (state, metadata, sentence) in [
            ("review", serde_json::json!({}), SENT_BACK),
            ("review", serde_json::json!({"tags": ["other"]}), SENT_BACK),
            ("review", by_tag.clone(), DECLINED),
            ("review", by_record, DECLINED),
            // The goal left Review: the answer is only recorded.
            ("in_progress", by_tag.clone(), SENT_BACK),
            ("complete", by_tag.clone(), SENT_BACK),
        ] {
            let goal = goal_card_in(&pool, state, "Escape the title").await;
            sqlx::query("UPDATE cards SET metadata_json = ? WHERE id = ?")
                .bind(metadata.to_string())
                .bind(&goal.id)
                .execute(&pool)
                .await
                .unwrap();
            let review = NewDecision {
                kind: "approve_review".to_string(),
                payload: serde_json::json!({}),
                ..unblock_of(&goal)
            };
            let review = create_decision(&pool, review).await.unwrap();
            assert_eq!(review.kind, "approve_review", "{state} {metadata}");
            expected.insert(review.id, (format!("{state} {metadata}"), sentence));
        }
        // An unblock of a security goal cancels it like any other goal.
        let parked = goal_card_in(&pool, "failed", "Escape the title").await;
        sqlx::query("UPDATE cards SET metadata_json = ? WHERE id = ?")
            .bind(by_tag.to_string())
            .bind(&parked.id)
            .execute(&pool)
            .await
            .unwrap();
        let unblock = create_decision(&pool, unblock_of(&parked)).await.unwrap();

        let items = list_open_decisions(&pool).await.unwrap();
        assert_eq!(items.len(), expected.len() + 1);
        for item in &items {
            let ends = crate::decisions_effects::reject_ends_goal(&pool, &item.decision)
                .await
                .unwrap();
            assert_eq!(item.presentation.reject_ends_goal, Some(ends));
            let said = item.presentation.effects["reject"].as_str();
            if item.decision.id == unblock.id {
                assert!(ends);
                assert!(said.starts_with("Cancels this goal"), "{said}");
                continue;
            }
            let (case, sentence) = &expected[&item.decision.id];
            assert_eq!(said, *sentence, "{case}");
            assert_eq!(ends, *sentence == DECLINED, "{case}");
        }
    }

    /// Goal headlines are title-free (D1); every consumer that carries the
    /// headline alone — here the Brain's "a decision was asked" memory — must
    /// name the goal, or every park of one kind reads identically.
    #[tokio::test]
    async fn a_goal_decision_memory_names_its_goal() {
        let pool = test_pool().await;
        let goal = goal_card_in(&pool, "failed", "Rotate the staging key").await;
        let d = create_decision(
            &pool,
            NewDecision {
                goal_id: Some(goal.id.clone()),
                headline: Some("Goal ran out of time and needs your direction".to_string()),
                ..valid_unblock()
            },
        )
        .await
        .unwrap();
        let content: String =
            sqlx::query_scalar("SELECT content FROM brain_feed_outbox WHERE memory_key = ?")
                .bind(crate::brain_feed::feed_key("decision", &d.id, "asked"))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(content.contains("Rotate the staging key"), "{content}");
        assert_eq!(
            decision_subject(&pool, &d).await,
            "Goal ran out of time and needs your direction (goal: Rotate the staging key)"
        );
        assert_eq!(
            headline_with_goal(
                "Approve \"Rotate the staging key\"",
                Some("Rotate the staging key")
            ),
            "Approve \"Rotate the staging key\"",
            "a headline that already names the goal is left alone"
        );
    }

    #[test]
    fn handled_window_is_the_later_of_last_view_and_a_day_ago() {
        let now = chrono::Utc::now();
        let day_ago = now - chrono::Duration::hours(HANDLED_WINDOW_HOURS);
        assert_eq!(handled_window_start(now, None), day_ago);
        let recent = now - chrono::Duration::hours(2);
        assert_eq!(handled_window_start(now, Some(recent)), recent);
        let old = now - chrono::Duration::hours(72);
        assert_eq!(handled_window_start(now, Some(old)), day_ago);
        // A view "in the future" (clock skew) never empties the window.
        let future = now + chrono::Duration::hours(1);
        assert_eq!(handled_window_start(now, Some(future)), day_ago);
    }

    /// D3: `handled.count` is agent-resolved only, answered only, windowed.
    #[tokio::test]
    async fn handled_counts_only_agent_answers_inside_the_window() {
        let pool = test_pool().await;
        let approve = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        let by_henry = create_decision(&pool, valid_unblock()).await.unwrap();
        answer_decision(&pool, &by_henry.id, &approve, ACTOR_HENRY)
            .await
            .unwrap();
        let by_jesse = create_decision(&pool, valid_unblock()).await.unwrap();
        answer_decision(&pool, &by_jesse.id, &approve, ACTOR_JESSE)
            .await
            .unwrap();
        let old_henry = create_decision(&pool, valid_unblock()).await.unwrap();
        answer_decision(&pool, &old_henry.id, &approve, ACTOR_HENRY)
            .await
            .unwrap();
        sqlx::query("UPDATE decisions SET resolved_at = '2020-01-01T00:00:00.000Z' WHERE id = ?")
            .bind(&old_henry.id)
            .execute(&pool)
            .await
            .unwrap();
        let superseded = create_decision(&pool, valid_unblock()).await.unwrap();
        supersede_decision(&pool, &superseded.id, "moot")
            .await
            .unwrap();
        let _open = create_decision(&pool, valid_unblock()).await.unwrap();

        let summary = inbox_summary(&pool).await.unwrap();
        assert_eq!(summary.handled.count, 1, "only Henry's in-window answer");
        assert_eq!(
            summary.handled_count, 4,
            "legacy all-time count is unchanged"
        );
        let since = chrono::DateTime::parse_from_rfc3339(&summary.handled.since).unwrap();
        let age = chrono::Utc::now() - since.with_timezone(&chrono::Utc);
        assert!((age - chrono::Duration::hours(24)).num_seconds().abs() < 60);

        let later = handled_since(&pool, chrono::Utc::now() + chrono::Duration::minutes(1))
            .await
            .unwrap();
        assert_eq!(later.count, 0);
    }

    /// D5: `regression_proposal` and `capability_gap` are answerable with the
    /// answers their effect arms handle; anything else still leaves them open.
    #[tokio::test]
    async fn regression_and_capability_proposals_are_answerable() {
        let pool = test_pool().await;
        let gap = create_decision(
            &pool,
            NewDecision {
                kind: "capability_gap".to_string(),
                headline: Some("I had no tool to read the weather card".to_string()),
                detail: Some("tried search, curl".to_string()),
                payload: serde_json::json!({
                    "user_goal": "Know the weather",
                    "missing_capability": "read the dashboard weather card",
                    "attempts": ["web search failed"]
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(gap.kind, "capability_gap");
        let input = DecisionAnswer {
            answer: "input".to_string(),
            input_text: Some("x".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            answer_decision(&pool, &gap.id, &input, ACTOR_JESSE).await,
            Err(AnswerError::Invalid(_))
        ));
        let reject = DecisionAnswer {
            answer: "reject".to_string(),
            ..Default::default()
        };
        answer_decision(&pool, &gap.id, &reject, ACTOR_JESSE)
            .await
            .expect("capability_gap reject is a record the user can close the card with");

        let regression = create_decision(
            &pool,
            NewDecision {
                kind: "regression_proposal".to_string(),
                headline: Some("Pin the weather-card failure as a test".to_string()),
                detail: Some("incident inc-123".to_string()),
                payload: serde_json::json!({
                    "task_id": "weather-card-read",
                    "title": "Reads the dashboard weather card",
                    "prompt": "Tell me the weather.",
                    "test": ["python3", "check.py"],
                    "oracle_filename": "check.py",
                    "oracle_source": "import sys\nsys.exit(0)\n",
                    "incident_id": "inc-123"
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(regression.kind, "regression_proposal");
        assert!(effect_outbox_claim_key(&regression.id, "regression_proposal").is_some());
        let (answered, proof) = answer_decision(&pool, &regression.id, &reject, ACTOR_JESSE)
            .await
            .unwrap();
        let (effect, _) = crate::decisions_effects::apply_decision_effect(
            &pool,
            &answered,
            proof,
            "regression_proposal",
        )
        .await
        .unwrap();
        assert_eq!(
            effect.as_deref(),
            Some("regression proposal declined; nothing was written")
        );
    }
}
