//! Option A: the owner's Approve of a NATIVE goal runs the independent
//! cross-family review of the protected candidate, and the goal lands only on
//! an explicit APPROVE.
//!
//! A native goal can land only with an in-memory `NativeReviewBinding` minted
//! by an Approved independent review of the exact candidate. The daemon never
//! ran that reviewer, so every owner Approve of a native goal was refused. Here
//! the owner's authenticated HTTP Approve (and nothing else) starts a durable
//! review job:
//!
//! ```text
//! open approve_review (native goal, durable verifier pass)
//!   owner HTTP Approve ──► pending ──► running
//!     second Approve while pending/running ──► the same job (no second review, no second hold)
//!     Reject (any channel) ──► cancelled (the reject effect also sends the work back)
//!     goal leaves Review / decision no longer open ──► cancelled
//!     candidate changed (head, attempt, trunk, contract) ──► failed
//!     time limit + grace ──► failed (timeout)
//!     restart / no heartbeat ──► interrupted (never re-run automatically)
//!     REQUEST_CHANGES ──► not_approved     UNCERTAIN / partial ──► uncertain
//!     unreachable / budget / refused ──► failed
//!     APPROVE + binding ──► ONE transaction: job approved, decision answered
//!                           (jesse, the tap's principal), outbox row applied,
//!                           Review → Complete, fast-forward to the reviewed head
//! ```
//!
//! The decision is NOT consumed while the review runs: it is answered only
//! inside the transaction that lands the reviewed commit, so every outcome
//! but a landing leaves it open (with the reason on the card), and no outbox
//! row exists to be replayed. The landing authority itself (the binding) is
//! never persisted: a job interrupted by a restart cannot land; the owner
//! approves again and a new review runs.
//!
//! Owner only: [`request`] is called solely by the daemon's authenticated
//! HTTP answer route. The chat relay, henry-policy, auto-launch and schedulers
//! never reach it, and the `approve_review` effect keeps refusing native
//! approvals as a backstop.

use crate::agents::platform_extensions::orchestrator;
use crate::decisions::{self, Decision, DecisionProof};
use crate::goal_candidates::{self, ContributorEvidence, LineageResolution};
use sqlx::{Pool, Row, Sqlite, Transaction};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Job states, as clients see them.
pub const STATE_PENDING: &str = "pending";
pub const STATE_RUNNING: &str = "running";
pub const STATE_APPROVED: &str = "approved";
pub const STATE_NOT_APPROVED: &str = "not_approved";
pub const STATE_UNCERTAIN: &str = "uncertain";
pub const STATE_FAILED: &str = "failed";
pub const STATE_CANCELLED: &str = "cancelled";
pub const STATE_INTERRUPTED: &str = "interrupted";

/// `outcome` of a job the owner's Reject cancelled.
pub const OUTCOME_OWNER_REJECTED: &str = "owner_rejected";

/// Reviews one candidate head may get (not_approved, uncertain or failed;
/// interrupted and cancelled jobs do not count). After the third, the card
/// says to send the work back instead.
pub const MAX_REVIEWS_PER_CANDIDATE: i64 = 3;

/// Card-note source for every reason this module records.
pub const NOTE_SOURCE: &str = "native_owner_review";

/// A lineage with an attempt accounted before dispatch marking (legacy
/// coverage) has no complete contributor evidence, and history cannot be
/// backfilled; a send-back builds on that attempt, so only a new goal helps.
pub const LEGACY_CANDIDATE: &str = "this goal's work (or earlier work it builds on) predates \
     review support, so it cannot be independently reviewed; sending it back does not help \
     (new work builds on the old attempt). Create a new goal for this work so it starts again \
     from trunk"; send it back to re-run";

/// Refusal once a candidate head has had [`MAX_REVIEWS_PER_CANDIDATE`].
pub const REVIEW_CAP_REACHED: &str = "this commit has already been reviewed 3 times without an \
     approval; send the work back to the worker instead of reviewing it again";

/// Why a job stopped when its process went away.
pub const RESTART_REASON: &str = "the independent review stopped reporting progress (the app \
     restarted or the review task ended); nothing was landed. Approve again to run a new review.";

/// What the clients show next to Cancel / Send back.
pub const SPEND_NOT_REFUNDED: &str =
    "cancelling stops further reviewer calls; spend already made is not refunded";

/// Past the review's own time limit, how long the job waits for it to stop.
const RUN_GRACE: Duration = Duration::from_secs(120);
/// How often a running job proves it is alive and re-checks it is wanted.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(15);

/// Identity of this process, stamped on every job it creates or runs.
fn boot_id() -> &'static str {
    static BOOT: OnceLock<String> = OnceLock::new();
    BOOT.get_or_init(|| uuid::Uuid::now_v7().to_string())
}

/// The review's time limit: the existing reviewer gate total budget
/// (`PERMAGENT_REVIEWER_GATE_TOTAL_BUDGET_SECS`, default 600 s), never the
/// worker's remaining wall clock.
pub fn review_time_limit() -> Duration {
    use crate::agents::platform_extensions::orchestrator::{
        DEFAULT_REVIEWER_GATE_TOTAL_BUDGET_SECS, PERMAGENT_REVIEWER_GATE_TOTAL_BUDGET_SECS_ENV,
    };
    let secs = std::env::var(PERMAGENT_REVIEWER_GATE_TOTAL_BUDGET_SECS_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_REVIEWER_GATE_TOTAL_BUDGET_SECS);
    Duration::from_secs(secs)
}

/// What the owner's review hands the reviewer gate (`GoalReviewTarget`).
#[derive(Debug)]
pub(crate) struct OwnerReviewControls {
    /// The review's whole time budget across every reviewer call.
    pub(crate) total_budget: Duration,
    reviewer_session: Mutex<Option<String>>,
}

impl OwnerReviewControls {
    pub(crate) fn new(total_budget: Duration) -> Self {
        Self {
            total_budget,
            reviewer_session: Mutex::new(None),
        }
    }

    /// The reviewer's child session, whose ledger rows are this job's spend.
    pub(crate) fn note_reviewer_session(&self, session_id: &str) {
        if let Ok(mut slot) = self.reviewer_session.lock() {
            *slot = Some(session_id.to_string());
        }
    }

    pub(crate) fn reviewer_session(&self) -> Option<String> {
        self.reviewer_session.lock().ok().and_then(|slot| slot.clone())
    }
}

/// Additive schema, created with the native execution journal.
pub(crate) async fn apply_schema(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS native_owner_review_jobs (
            job_id TEXT PRIMARY KEY,
            decision_id TEXT NOT NULL,
            goal_id TEXT NOT NULL,
            attempt_id TEXT NOT NULL,
            candidate_head TEXT NOT NULL,
            trunk_head TEXT NOT NULL,
            contract_sha256 TEXT NOT NULL,
            worktree_path TEXT NOT NULL,
            requested_by TEXT NOT NULL CHECK (requested_by = 'jesse'),
            requested_principal TEXT NOT NULL,
            requested_note TEXT,
            state TEXT NOT NULL CHECK (state IN ('pending','running','approved',
                'not_approved','uncertain','failed','cancelled','interrupted')),
            outcome TEXT,
            reason TEXT,
            findings_json TEXT NOT NULL DEFAULT '[]',
            record_json TEXT,
            reviewer_session_id TEXT,
            boot_id TEXT NOT NULL,
            time_limit_secs INTEGER NOT NULL,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
            started_at TEXT,
            heartbeat_at TEXT,
            finished_at TEXT
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS native_owner_review_one_active
         ON native_owner_review_jobs(goal_id) WHERE state IN ('pending','running')",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS native_owner_review_by_decision
         ON native_owner_review_jobs(decision_id, created_at)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// One durable review job.
#[derive(Debug, Clone)]
pub struct OwnerReviewJob {
    pub job_id: String,
    pub decision_id: String,
    pub goal_id: String,
    pub attempt_id: String,
    pub candidate_head: String,
    pub trunk_head: String,
    pub contract_sha256: String,
    pub requested_principal: String,
    pub requested_note: Option<String>,
    pub state: String,
    pub outcome: Option<String>,
    pub reason: Option<String>,
    pub findings: Vec<String>,
    pub reviewer_session_id: Option<String>,
    pub time_limit_secs: i64,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// Seconds from start to finish (or to now while running).
    pub elapsed_secs: Option<i64>,
}

fn job_from_row(row: &sqlx::sqlite::SqliteRow) -> OwnerReviewJob {
    let findings: String = row.try_get("findings_json").unwrap_or_default();
    OwnerReviewJob {
        job_id: row.get("job_id"),
        decision_id: row.get("decision_id"),
        goal_id: row.get("goal_id"),
        attempt_id: row.get("attempt_id"),
        candidate_head: row.get("candidate_head"),
        trunk_head: row.get("trunk_head"),
        contract_sha256: row.get("contract_sha256"),
        requested_principal: row.get("requested_principal"),
        requested_note: row.get("requested_note"),
        state: row.get("state"),
        outcome: row.get("outcome"),
        reason: row.get("reason"),
        findings: serde_json::from_str(&findings).unwrap_or_default(),
        reviewer_session_id: row.get("reviewer_session_id"),
        time_limit_secs: row.get("time_limit_secs"),
        created_at: row.get("created_at"),
        started_at: row.get("started_at"),
        finished_at: row.get("finished_at"),
        elapsed_secs: row.get("elapsed_secs"),
    }
}

/// Every job read goes through one column list.
const JOB_SELECT: &str = "SELECT job_id, decision_id, goal_id, attempt_id, candidate_head, \
     trunk_head, contract_sha256, requested_principal, requested_note, state, outcome, reason, \
     findings_json, reviewer_session_id, time_limit_secs, created_at, started_at, finished_at, \
     CASE WHEN started_at IS NULL THEN NULL ELSE CAST((julianday(COALESCE(finished_at, \
     strftime('%Y-%m-%dT%H:%M:%fZ','now'))) - julianday(started_at)) * 86400 AS INTEGER) END \
     AS elapsed_secs FROM native_owner_review_jobs";

/// A job by id.
pub async fn load_job(
    pool: &Pool<Sqlite>,
    job_id: &str,
) -> Result<Option<OwnerReviewJob>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{JOB_SELECT} WHERE job_id = ?")))
        .bind(job_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(job_from_row))
}

/// The goal's pending or running job, if any.
pub async fn active_job_for_goal(
    pool: &Pool<Sqlite>,
    goal_id: &str,
) -> Result<Option<OwnerReviewJob>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{JOB_SELECT} WHERE goal_id = ? AND state IN ('pending','running')"
    )))
    .bind(goal_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(job_from_row))
}

/// The newest job for a decision (what a reloaded client restores).
pub async fn latest_job_for_decision(
    pool: &Pool<Sqlite>,
    decision_id: &str,
) -> Result<Option<OwnerReviewJob>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{JOB_SELECT} WHERE decision_id = ? ORDER BY created_at DESC, job_id DESC LIMIT 1"
    )))
    .bind(decision_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(job_from_row))
}

/// Reviews of one candidate head that ran to an outcome without landing.
/// An interrupted or cancelled job, or one whose candidate had already
/// changed, is not counted: a restart never locks a commit out.
async fn finished_reviews_of(
    pool: &Pool<Sqlite>,
    goal_id: &str,
    candidate_head: &str,
) -> Result<i64, String> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM native_owner_review_jobs
         WHERE goal_id = ? AND candidate_head = ? AND state IN ('not_approved','uncertain','failed')
           AND COALESCE(outcome, '') <> 'candidate_changed'",
    )
    .bind(goal_id)
    .bind(candidate_head)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())
}

/// What a client shows for a job: the API contract of the answer route, the
/// decisions list and `GET /api/decisions/{id}/review`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerReviewView {
    pub job_id: String,
    pub decision_id: String,
    pub goal_id: String,
    /// `pending|running|approved|not_approved|uncertain|failed|cancelled|interrupted`.
    pub state: String,
    /// Machine detail: `approved`, `request_changes`, `uncertain`,
    /// `unreachable`, `budget`, `diff_too_large`, `refused`, `timeout`,
    /// `candidate_changed`, `verification_changed`, `landing_refused`,
    /// `owner_rejected`, `abandoned`, `restart`.
    pub outcome: Option<String>,
    /// Why it did not land, in words; `None` while running and when approved.
    pub reason: Option<String>,
    /// The reviewer's supported findings (a send-back hands them over).
    pub findings: Vec<String>,
    pub candidate_head: String,
    pub trunk_head: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub elapsed_secs: Option<i64>,
    /// The review's time budget (an upper bound, not an estimate).
    pub time_limit_secs: i64,
    /// `provider/model` of the reviewer being asked now (running only).
    pub current_reviewer: Option<String>,
    /// Settled reviewer spend so far, USD.
    pub spent_usd: f64,
    /// Reviewer holds still open (released or settled when calls finish), USD.
    pub held_usd: f64,
    /// Finished reviews of this candidate head, and the cap.
    pub reviews_of_this_commit: i64,
    pub max_reviews_per_commit: i64,
    /// Whether a new owner Approve may start another review of this commit.
    pub can_review_again: bool,
    /// [`SPEND_NOT_REFUNDED`].
    pub cancel_note: &'static str,
}

/// The client view of `job`, with its live spend and reviewer.
pub async fn view(pool: &Pool<Sqlite>, job: &OwnerReviewJob) -> Result<OwnerReviewView, String> {
    let (spent_usd, held_usd) = match job.reviewer_session_id.as_deref() {
        Some(session) => {
            let spent: f64 = sqlx::query_scalar(
                "SELECT CAST(COALESCE(SUM(cost_usd), 0.0) AS REAL) FROM cost_ledger
                 WHERE session_id = ?",
            )
            .bind(session)
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
            let held: f64 = sqlx::query_scalar(
                "SELECT CAST(COALESCE(SUM(amount_usd), 0.0) AS REAL) FROM cost_reservations
                 WHERE session_id = ? AND state IN ('pending', 'unknown')",
            )
            .bind(session)
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
            (spent, held)
        }
        None => (0.0, 0.0),
    };
    let reviews = finished_reviews_of(pool, &job.goal_id, &job.candidate_head).await?;
    let running = job.state == STATE_RUNNING;
    let current_reviewer = running
        .then(|| orchestrator::goal_review_in_flight(&job.goal_id))
        .flatten()
        .map(|status| status.reviewer);
    let finished_without_landing = matches!(
        job.state.as_str(),
        STATE_NOT_APPROVED | STATE_UNCERTAIN | STATE_FAILED | STATE_CANCELLED | STATE_INTERRUPTED
    );
    Ok(OwnerReviewView {
        job_id: job.job_id.clone(),
        decision_id: job.decision_id.clone(),
        goal_id: job.goal_id.clone(),
        state: job.state.clone(),
        outcome: job.outcome.clone(),
        reason: job.reason.clone(),
        findings: job.findings.clone(),
        candidate_head: job.candidate_head.clone(),
        trunk_head: job.trunk_head.clone(),
        created_at: job.created_at.clone(),
        started_at: job.started_at.clone(),
        finished_at: job.finished_at.clone(),
        elapsed_secs: job.elapsed_secs,
        time_limit_secs: job.time_limit_secs,
        current_reviewer,
        spent_usd,
        held_usd,
        reviews_of_this_commit: reviews,
        max_reviews_per_commit: MAX_REVIEWS_PER_CANDIDATE,
        can_review_again: finished_without_landing && reviews < MAX_REVIEWS_PER_CANDIDATE,
        cancel_note: SPEND_NOT_REFUNDED,
    })
}

fn emit_changed(job: &OwnerReviewJob, state: &str) {
    crate::events::emit(crate::events::decision_review_changed(
        &job.decision_id,
        &job.goal_id,
        &job.job_id,
        state,
    ));
}

/// What the owner's Approve did.
#[derive(Debug)]
pub enum RequestOutcome {
    /// A new job was created; the caller starts it with [`spawn`].
    Started(OwnerReviewJob),
    /// A review of this goal is already pending or running: nothing new
    /// starts and no new hold is placed.
    AlreadyRunning(OwnerReviewJob),
    /// No review can run; the decision stays open and the reason is on the
    /// card.
    Refused(String),
}

/// Pure: the owner-facing refusal for contributor evidence that is Unknown.
pub(crate) fn evidence_refusal(reason: &str) -> String {
    if reason.starts_with(goal_candidates::DISPATCH_COVERAGE_INCOMPLETE)
        || reason.starts_with(goal_candidates::LEGACY_COVERAGE)
    {
        LEGACY_CANDIDATE.to_string()
    } else if reason.starts_with(goal_candidates::WORKER_FAMILY_UNKNOWN) {
        reason.to_string()
    } else {
        format!("cannot pick an independent reviewer: {reason}")
    }
}

async fn refuse_on_card(
    pool: &Pool<Sqlite>,
    goal_id: &str,
    decision_id: &str,
    reason: String,
) -> RequestOutcome {
    goal_candidates::record_owner_review_required(pool, goal_id, NOTE_SOURCE, decision_id, &reason)
        .await;
    RequestOutcome::Refused(reason)
}

/// The owner's Approve of a native goal's open `approve_review`: start the
/// independent review of its protected candidate, or say why not. Call it
/// ONLY from the authenticated owner HTTP answer route, after the durable
/// verifier pass was checked; `principal` is that request's credential.
pub async fn request(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    principal: &str,
    note: Option<&str>,
) -> Result<RequestOutcome, String> {
    let decision = decisions::get_decision(pool, decision_id)
        .await?
        .ok_or_else(|| format!("decision '{decision_id}' not found"))?;
    if decision.status != "open" {
        return Ok(RequestOutcome::Refused(format!(
            "the approval is no longer open (it is {})",
            decision.status
        )));
    }
    let Some(goal_id) = decision.goal_id.clone().filter(|_| decision.kind == "approve_review")
    else {
        return Ok(RequestOutcome::Refused(
            "only a goal's approve_review starts an independent review".to_string(),
        ));
    };
    if !goal_candidates::has_native_binding(pool, &goal_id)
        .await
        .map_err(|e| e.to_string())?
    {
        return Ok(RequestOutcome::Refused(
            "this goal has no native execution binding".to_string(),
        ));
    }
    if let Some(job) = active_job_for_goal(pool, &goal_id).await? {
        return Ok(RequestOutcome::AlreadyRunning(job));
    }
    let lineage = match goal_candidates::resolve_candidate(pool, &goal_id)
        .await
        .map_err(|e| e.to_string())?
    {
        LineageResolution::Verified(lineage) => lineage,
        LineageResolution::NoGit => {
            let reason = "this goal has no Git candidate to review".to_string();
            return Ok(refuse_on_card(pool, &goal_id, decision_id, reason).await);
        }
        LineageResolution::Unverifiable(reason) => {
            let reason = format!("the candidate cannot be reviewed: {reason}");
            return Ok(refuse_on_card(pool, &goal_id, decision_id, reason).await);
        }
    };
    if let ContributorEvidence::Unknown(reason) =
        goal_candidates::contributor_evidence(pool, &lineage)
            .await
            .map_err(|e| e.to_string())?
    {
        let reason = evidence_refusal(&reason);
        return Ok(refuse_on_card(pool, &goal_id, decision_id, reason).await);
    }
    if finished_reviews_of(pool, &goal_id, &lineage.candidate.head).await?
        >= MAX_REVIEWS_PER_CANDIDATE
    {
        let reason = REVIEW_CAP_REACHED.to_string();
        return Ok(refuse_on_card(pool, &goal_id, decision_id, reason).await);
    }
    let contract_sha256 = contract_digest(pool, &goal_id).await?;
    let job_id = uuid::Uuid::now_v7().to_string();
    let worktree = lineage.candidate.worktree.to_string_lossy().into_owned();
    let inserted = sqlx::query(
        "INSERT INTO native_owner_review_jobs
         (job_id, decision_id, goal_id, attempt_id, candidate_head, trunk_head,
          contract_sha256, worktree_path, requested_by, requested_principal,
          requested_note, state, boot_id, time_limit_secs)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'jesse', ?, ?, 'pending', ?, ?)",
    )
    .bind(&job_id)
    .bind(decision_id)
    .bind(&goal_id)
    .bind(&lineage.candidate.attempt_id)
    .bind(&lineage.candidate.head)
    .bind(&lineage.candidate.trunk_head)
    .bind(&contract_sha256)
    .bind(&worktree)
    .bind(principal)
    .bind(note)
    .bind(boot_id())
    .bind(i64::try_from(review_time_limit().as_secs()).unwrap_or(i64::MAX))
    .execute(pool)
    .await;
    if let Err(error) = inserted {
        // Two taps racing: the one-active-job index lets exactly one in.
        if let Some(job) = active_job_for_goal(pool, &goal_id).await? {
            return Ok(RequestOutcome::AlreadyRunning(job));
        }
        return Err(error.to_string());
    }
    let job = load_job(pool, &job_id)
        .await?
        .ok_or_else(|| "the review job vanished after it was created".to_string())?;
    emit_changed(&job, STATE_PENDING);
    Ok(RequestOutcome::Started(job))
}

/// The frozen contract's digest, pinned by the job.
async fn contract_digest(pool: &Pool<Sqlite>, goal_id: &str) -> Result<String, String> {
    sqlx::query_scalar("SELECT contract_sha256 FROM goal_execution_bindings WHERE goal_id = ?")
        .bind(goal_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "the goal's execution binding disappeared".to_string())
}

/// Whether `goal_id` is a native goal (`authority='native'`), whose owner
/// Approve starts an independent review.
pub async fn is_native_goal(pool: &Pool<Sqlite>, goal_id: &str) -> Result<bool, String> {
    goal_candidates::has_native_binding(pool, goal_id)
        .await
        .map_err(|e| e.to_string())
}

/// Start a job created by [`request`] in the background.
pub fn spawn(pool: Pool<Sqlite>, job_id: String) {
    tokio::spawn(async move {
        if let Err(error) = run_job(&pool, &job_id).await {
            tracing::warn!(job_id = %job_id, %error, "native owner review job failed to run");
        }
    });
}

/// End a running job (never one already ended, e.g. by a cancel), record the
/// reason on the card and tell the clients. Nothing is landed here.
async fn finish(
    pool: &Pool<Sqlite>,
    job: &OwnerReviewJob,
    state: &str,
    outcome: &str,
    reason: &str,
    findings: &[String],
    record: Option<&serde_json::Value>,
) -> Result<(), String> {
    let findings_json = serde_json::to_string(findings).unwrap_or_else(|_| "[]".to_string());
    let record_json = record.map(serde_json::Value::to_string);
    let changed = sqlx::query(
        "UPDATE native_owner_review_jobs
         SET state = ?, outcome = ?, reason = ?, findings_json = ?,
             record_json = COALESCE(?, record_json),
             finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE job_id = ? AND state = 'running'",
    )
    .bind(state)
    .bind(outcome)
    .bind(reason)
    .bind(&findings_json)
    .bind(record_json)
    .bind(&job.job_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?
    .rows_affected();
    if changed == 1 {
        let note = format!("independent review {state}: {reason}");
        goal_candidates::record_owner_review_required(
            pool,
            &job.goal_id,
            NOTE_SOURCE,
            &job.decision_id,
            &note,
        )
        .await;
        emit_changed(job, state);
    }
    Ok(())
}

async fn heartbeat(pool: &Pool<Sqlite>, job_id: &str, reviewer_session: Option<String>) {
    let beat = sqlx::query(
        "UPDATE native_owner_review_jobs
         SET heartbeat_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
             reviewer_session_id = COALESCE(?, reviewer_session_id)
         WHERE job_id = ? AND state = 'running'",
    )
    .bind(reviewer_session)
    .bind(job_id)
    .execute(pool)
    .await;
    if let Err(error) = beat {
        tracing::warn!(job_id, %error, "native owner review heartbeat failed");
    }
}

/// Why a running job is no longer wanted, if it is not.
async fn abandon_reason(pool: &Pool<Sqlite>, job: &OwnerReviewJob) -> Option<String> {
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM native_owner_review_jobs WHERE job_id = ?")
            .bind(&job.job_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    if state.as_deref() != Some(STATE_RUNNING) {
        return Some("the review job was ended".to_string());
    }
    match decisions::get_decision(pool, &job.decision_id).await {
        Ok(Some(decision)) if decision.status == "open" => {}
        Ok(_) => return Some("the approval is no longer open".to_string()),
        Err(_) => return None,
    }
    let goal_state: Option<String> = sqlx::query_scalar(
        "SELECT bc.state_binding FROM cards c JOIN board_columns bc ON bc.id = c.column_id
         WHERE c.id = ?",
    )
    .bind(&job.goal_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if goal_state.as_deref() != Some("review") {
        return Some("the goal left Review while it was being reviewed".to_string());
    }
    None
}

/// The candidate the job pinned, still exactly as pinned.
async fn pinned_lineage(
    pool: &Pool<Sqlite>,
    job: &OwnerReviewJob,
) -> Result<goal_candidates::CandidateLineage, String> {
    let lineage = match goal_candidates::resolve_candidate(pool, &job.goal_id)
        .await
        .map_err(|e| e.to_string())?
    {
        LineageResolution::Verified(lineage) => lineage,
        LineageResolution::NoGit => return Err("the goal no longer has a Git candidate".into()),
        LineageResolution::Unverifiable(reason) => {
            return Err(format!("the candidate can no longer be verified: {reason}"))
        }
    };
    if lineage.candidate.head != job.candidate_head
        || lineage.candidate.attempt_id != job.attempt_id
        || lineage.candidate.trunk_head != job.trunk_head
    {
        return Err(format!(
            "the candidate changed after the approval (approved {}, now {}); nothing was landed",
            job.candidate_head, lineage.candidate.head
        ));
    }
    if contract_digest(pool, &job.goal_id).await? != job.contract_sha256 {
        return Err("the goal's original contract changed after the approval".to_string());
    }
    Ok(lineage)
}

/// Test-only: answer the owner review without a model, on this task.
#[cfg(test)]
pub(crate) type OwnerReviewStub = std::sync::Arc<
    dyn Fn(
            goal_candidates::CandidateLineage,
        ) -> futures::future::BoxFuture<'static, orchestrator::OwnerReviewRun>
        + Send
        + Sync,
>;

#[cfg(test)]
tokio::task_local! {
    pub(crate) static OWNER_REVIEW_STUB: OwnerReviewStub;
}

/// The independent review of the pinned candidate.
fn review_candidate<'a>(
    pool: &'a Pool<Sqlite>,
    goal_id: &'a str,
    lineage: &'a goal_candidates::CandidateLineage,
    controls: &'a OwnerReviewControls,
) -> futures::future::BoxFuture<'a, orchestrator::OwnerReviewRun> {
    #[cfg(test)]
    {
        if let Ok(stub) = OWNER_REVIEW_STUB.try_with(|stub| stub.clone()) {
            return stub(lineage.clone());
        }
    }
    Box::pin(orchestrator::review_native_candidate_for_owner(
        pool, goal_id, lineage, controls,
    ))
}

/// Pure: the job state a finished, non-approving review ends in.
fn state_for_outcome(outcome: &str) -> &'static str {
    match outcome {
        "request_changes" => STATE_NOT_APPROVED,
        "uncertain" => STATE_UNCERTAIN,
        _ => STATE_FAILED,
    }
}

/// Run one job: claim it, review the pinned candidate under the time limit,
/// and land only on an explicit APPROVE. Every other end leaves the decision
/// open with the reason on the card.
pub async fn run_job(pool: &Pool<Sqlite>, job_id: &str) -> Result<(), String> {
    let claimed = sqlx::query(
        "UPDATE native_owner_review_jobs
         SET state = 'running', boot_id = ?,
             started_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
             heartbeat_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE job_id = ? AND state = 'pending' AND requested_by = 'jesse'",
    )
    .bind(boot_id())
    .bind(job_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?
    .rows_affected();
    if claimed != 1 {
        return Ok(());
    }
    let job = load_job(pool, job_id)
        .await?
        .ok_or_else(|| "the review job vanished after it was claimed".to_string())?;
    emit_changed(&job, STATE_RUNNING);
    let lineage = match pinned_lineage(pool, &job).await {
        Ok(lineage) => lineage,
        Err(reason) => {
            return finish(pool, &job, STATE_FAILED, "candidate_changed", &reason, &[], None).await
        }
    };
    let time_limit = Duration::from_secs(u64::try_from(job.time_limit_secs).unwrap_or(0));
    let controls = OwnerReviewControls::new(time_limit);
    let review = review_candidate(pool, &job.goal_id, &lineage, &controls);
    tokio::pin!(review);
    let deadline = tokio::time::sleep(time_limit + RUN_GRACE);
    tokio::pin!(deadline);
    let mut beat = tokio::time::interval(HEARTBEAT_EVERY);
    beat.tick().await;
    let mut abandoned: Option<String> = None;
    let run = loop {
        tokio::select! {
            run = &mut review => break Some(run),
            _ = &mut deadline => break None,
            _ = beat.tick() => {
                heartbeat(pool, &job.job_id, controls.reviewer_session()).await;
                if abandoned.is_none() {
                    if let Some(why) = abandon_reason(pool, &job).await {
                        orchestrator::cancel_goal_review_in_flight(&job.goal_id);
                        abandoned = Some(why);
                    }
                }
            }
        }
    };
    heartbeat(pool, &job.job_id, controls.reviewer_session()).await;
    let Some(run) = run else {
        orchestrator::cancel_goal_review_in_flight(&job.goal_id);
        let reason = format!(
            "the independent review did not finish within {} s; nothing was landed",
            time_limit.as_secs()
        );
        return finish(pool, &job, STATE_FAILED, "timeout", &reason, &[], None).await;
    };
    if let Some(reason) = abandoned {
        let reason = format!("{reason}; nothing was landed");
        return finish(
            pool,
            &job,
            STATE_CANCELLED,
            "abandoned",
            &reason,
            &run.findings,
            Some(&run.record),
        )
        .await;
    }
    let Some(binding) = run.approved.as_ref() else {
        let reason = if run.reason.is_empty() {
            "the reviewer did not approve".to_string()
        } else {
            run.reason.clone()
        };
        return finish(
            pool,
            &job,
            state_for_outcome(run.outcome),
            run.outcome,
            &reason,
            &run.findings,
            Some(&run.record),
        )
        .await;
    };
    land(pool, &job, binding, &run.record).await
}

/// Land an APPROVED review: the verifier pass must still hold, and the
/// landing transaction answers the decision and claims the job.
async fn land(
    pool: &Pool<Sqlite>,
    job: &OwnerReviewJob,
    binding: &goal_candidates::NativeReviewBinding,
    record: &serde_json::Value,
) -> Result<(), String> {
    match crate::decisions_effects::approve_review_verification_status(pool, &job.goal_id).await {
        Ok(status) if status == "pass" => {}
        Ok(status) => {
            let reason = format!(
                "the reviewer approved, but verification is now {status}; nothing was landed"
            );
            return finish(
                pool,
                job,
                STATE_FAILED,
                "verification_changed",
                &reason,
                &[],
                Some(record),
            )
            .await;
        }
        Err(error) => {
            let reason =
                format!("the reviewer approved, but verification could not be read: {error}");
            return finish(
                pool,
                job,
                STATE_FAILED,
                "verification_changed",
                &reason,
                &[],
                Some(record),
            )
            .await;
        }
    }
    let claim = LandingClaim {
        job_id: job.job_id.clone(),
        decision_id: job.decision_id.clone(),
        goal_id: job.goal_id.clone(),
        candidate_head: job.candidate_head.clone(),
        principal: job.requested_principal.clone(),
        note: job.requested_note.clone(),
    };
    match crate::decisions_effects::land_owner_reviewed_candidate(pool, &claim, binding).await {
        Ok(_) => {
            // The landing transaction already moved the job to `approved`.
            let saved = sqlx::query(
                "UPDATE native_owner_review_jobs SET record_json = ? WHERE job_id = ?",
            )
            .bind(record.to_string())
            .bind(&job.job_id)
            .execute(pool)
            .await;
            if let Err(error) = saved {
                tracing::warn!(job_id = %job.job_id, %error, "could not save the review record");
            }
            emit_changed(job, STATE_APPROVED);
            Ok(())
        }
        Err(error) => {
            let reason = format!("the reviewer approved, but landing was refused: {error}");
            finish(
                pool,
                job,
                STATE_FAILED,
                "landing_refused",
                &reason,
                &[],
                Some(record),
            )
            .await
        }
    }
}

/// What the landing transaction needs to consume the owner's open approval.
#[derive(Debug, Clone)]
pub(crate) struct LandingClaim {
    pub(crate) job_id: String,
    pub(crate) decision_id: String,
    pub(crate) goal_id: String,
    pub(crate) candidate_head: String,
    pub(crate) principal: String,
    pub(crate) note: Option<String>,
}

/// Inside the native landing transaction: claim the still-running job for
/// exactly this decision, goal and candidate head, then answer the owner's
/// open approval as `jesse`. Any mismatch fails the whole transaction.
pub(crate) async fn claim_landing_tx(
    tx: &mut Transaction<'_, Sqlite>,
    claim: &LandingClaim,
) -> Result<(Decision, DecisionProof), String> {
    let claimed = sqlx::query(
        "UPDATE native_owner_review_jobs
         SET state = 'approved', outcome = 'approved', reason = NULL,
             finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE job_id = ? AND decision_id = ? AND goal_id = ? AND candidate_head = ?
           AND state = 'running' AND requested_by = 'jesse'",
    )
    .bind(&claim.job_id)
    .bind(&claim.decision_id)
    .bind(&claim.goal_id)
    .bind(&claim.candidate_head)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?
    .rows_affected();
    if claimed != 1 {
        return Err(
            "the independent review job is no longer running (cancelled, interrupted or \
             already finished)"
                .to_string(),
        );
    }
    decisions::answer_open_decision_for_owner_review_tx(
        tx,
        &claim.decision_id,
        &claim.goal_id,
        claim.note.as_deref(),
        &claim.principal,
    )
    .await
}

/// Cancel the goal's pending or running job (the owner sent the work back).
/// The in-flight reviewer call is dropped; spend already made is not
/// refunded. `Ok(true)` when a job was cancelled.
pub async fn cancel_active(
    pool: &Pool<Sqlite>,
    goal_id: &str,
    outcome: &str,
    reason: &str,
) -> Result<bool, String> {
    let Some(job) = active_job_for_goal(pool, goal_id).await? else {
        return Ok(false);
    };
    let changed = sqlx::query(
        "UPDATE native_owner_review_jobs
         SET state = 'cancelled', outcome = ?, reason = ?,
             finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE job_id = ? AND state IN ('pending', 'running')",
    )
    .bind(outcome)
    .bind(reason)
    .bind(&job.job_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?
    .rows_affected();
    if changed != 1 {
        return Ok(false);
    }
    orchestrator::cancel_goal_review_in_flight(goal_id);
    emit_changed(&job, STATE_CANCELLED);
    Ok(true)
}

/// Boot and maintenance sweep: a pending or running job created or run by
/// another process, or silent for 90 s, is `interrupted`. It is never re-run
/// automatically; the decision is still open, so the owner may approve again.
pub async fn recover(pool: &Pool<Sqlite>) -> Result<u64, String> {
    let rows = sqlx::query(
        "SELECT job_id FROM native_owner_review_jobs
         WHERE state IN ('pending', 'running')
           AND (boot_id <> ? OR COALESCE(heartbeat_at, created_at)
                < strftime('%Y-%m-%dT%H:%M:%fZ','now','-90 seconds'))",
    )
    .bind(boot_id())
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut interrupted = 0;
    for row in rows {
        let job_id: String = row.get("job_id");
        let changed = sqlx::query(
            "UPDATE native_owner_review_jobs
             SET state = 'interrupted', outcome = 'restart', reason = ?,
                 finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE job_id = ? AND state IN ('pending', 'running')",
        )
        .bind(RESTART_REASON)
        .bind(&job_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?
        .rows_affected();
        if changed != 1 {
            continue;
        }
        interrupted += 1;
        if let Some(job) = load_job(pool, &job_id).await? {
            goal_candidates::record_owner_review_required(
                pool,
                &job.goal_id,
                NOTE_SOURCE,
                &job.decision_id,
                RESTART_REASON,
            )
            .await;
            emit_changed(&job, STATE_INTERRUPTED);
        }
    }
    Ok(interrupted)
}

#[cfg(test)]
#[path = "native_owner_review_tests.rs"]
mod tests;
