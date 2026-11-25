//! Agent health: can the owner SEE that a background agent stopped working?
//!
//! The failure this exists to end: the Council was refused every week for
//! three weeks, the Playbook's model went missing (161 failures), the Librarian
//! was switched off, four scheduled jobs auto-paused, the Watcher skipped
//! silently, and nothing told the owner. Each of those was a `tracing` line.
//!
//! Visibility only. Nothing here changes what an agent does. The rules:
//!
//! 1. **Four outcomes, not two** ([`Outcome`]). `Produced` is a run that made
//!    its artifact. `CleanPass` is a run that used its dependency and found
//!    nothing worth producing (it clears a failure streak). `NothingDue` is a
//!    run that ended before it needed anything (it clears nothing). `Failed`
//!    is everything else, INCLUDING a skip caused by a missing dependency (a
//!    missing model is a failure, not "nothing due").
//! 2. **Recording is infallible and adds no control flow.** [`record`] returns
//!    `()`; a missing table or a locked database is logged at debug and
//!    dropped. A call site never needs `?` or a new early return.
//! 3. **`disabled` and `paused` are derived at read time**, from the agent's
//!    switch and the scheduler's live job state. They are never written, so a
//!    switched-off loop that ticks every minute writes no rows.
//! 4. **The error class is a closed enum.** Raw error text can carry tokens and
//!    paths; it is mapped to an [`ErrorClass`] and the text is dropped.
//! 5. **A new table starts empty**, so durable sources that already exist (the
//!    scheduler's job state, the Council's session table, the Guard's project
//!    metadata) seed `last_success_at` through [`seed_last_success`].

use crate::session::SessionManager;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sqlx::{Pool, Row, Sqlite};
use std::collections::HashMap;

// ── ids ──────────────────────────────────────────────────────────────────────

/// Pipelines that are not roster workers but fail the same way.
pub const TRANSCRIPTION_ID: &str = "transcription";
pub const MEETING_WRITEUPS_ID: &str = "meeting_writeups";
pub const BRIEFINGS_ID: &str = "briefings";

/// `(id, display name)` of the non-worker pipelines shown beside the roster.
pub const PIPELINES: &[(&str, &str)] = &[
    (TRANSCRIPTION_ID, "Transcription"),
    (MEETING_WRITEUPS_ID, "Meeting write-ups"),
    (BRIEFINGS_ID, "Briefings"),
];

/// Failures in a row before an agent that has worked before reads `failing`.
/// One blip after a success is not news; an agent that has NEVER worked is
/// failing on its first failure.
pub const FAILING_AFTER: u32 = 2;

/// An agent is `late` once its newest success (or clean idle pass) is older
/// than this many cadences.
pub const LATE_AFTER_CADENCES: i64 = 2;

// ── error classes ────────────────────────────────────────────────────────────

/// Why a run failed, in a closed vocabulary. Never carries free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    Refused,
    OverBudget,
    AwaitingApproval,
    ModelMissing,
    ModelUnavailable,
    ProviderError,
    AuthExpired,
    Unreachable,
    Timeout,
    RateLimited,
    NotConfigured,
    NothingCollected,
    ScanFailed,
    PartialSave,
    SourceUnreadable,
    TranscriptionFailed,
    Storage,
    AutoPaused,
    UnreadBacklog,
    Other,
}

impl ErrorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorClass::Refused => "refused",
            ErrorClass::OverBudget => "over_budget",
            ErrorClass::AwaitingApproval => "awaiting_approval",
            ErrorClass::ModelMissing => "model_missing",
            ErrorClass::ModelUnavailable => "model_unavailable",
            ErrorClass::ProviderError => "provider_error",
            ErrorClass::AuthExpired => "auth_expired",
            ErrorClass::Unreachable => "unreachable",
            ErrorClass::Timeout => "timeout",
            ErrorClass::RateLimited => "rate_limited",
            ErrorClass::NotConfigured => "not_configured",
            ErrorClass::NothingCollected => "nothing_collected",
            ErrorClass::ScanFailed => "scan_failed",
            ErrorClass::PartialSave => "partial_save",
            ErrorClass::SourceUnreadable => "source_unreadable",
            ErrorClass::TranscriptionFailed => "transcription_failed",
            ErrorClass::Storage => "storage",
            ErrorClass::AutoPaused => "auto_paused",
            ErrorClass::UnreadBacklog => "unread_backlog",
            ErrorClass::Other => "other",
        }
    }

    /// The plain words a status line shows after the dash.
    pub fn label(self) -> &'static str {
        match self {
            ErrorClass::Refused => "refused",
            ErrorClass::OverBudget => "refused: over budget",
            ErrorClass::AwaitingApproval => "waiting on your approval",
            ErrorClass::ModelMissing => "its model is missing",
            ErrorClass::ModelUnavailable => "no model available",
            ErrorClass::ProviderError => "the model provider failed",
            ErrorClass::AuthExpired => "sign-in expired",
            ErrorClass::Unreachable => "service unreachable",
            ErrorClass::Timeout => "timed out",
            ErrorClass::RateLimited => "rate limited",
            ErrorClass::NotConfigured => "not set up",
            ErrorClass::NothingCollected => "collected nothing",
            ErrorClass::ScanFailed => "the scan did not finish",
            ErrorClass::PartialSave => "results were not saved",
            ErrorClass::SourceUnreadable => "could not read its source",
            ErrorClass::TranscriptionFailed => "could not transcribe",
            ErrorClass::Storage => "storage error",
            ErrorClass::AutoPaused => "paused after repeated failures",
            ErrorClass::UnreadBacklog => "briefings are piling up unread",
            ErrorClass::Other => "failed",
        }
    }

    pub fn from_stored(s: &str) -> Option<ErrorClass> {
        ALL_CLASSES.iter().copied().find(|c| c.as_str() == s)
    }
}

const ALL_CLASSES: &[ErrorClass] = &[
    ErrorClass::Refused,
    ErrorClass::OverBudget,
    ErrorClass::AwaitingApproval,
    ErrorClass::ModelMissing,
    ErrorClass::ModelUnavailable,
    ErrorClass::ProviderError,
    ErrorClass::AuthExpired,
    ErrorClass::Unreachable,
    ErrorClass::Timeout,
    ErrorClass::RateLimited,
    ErrorClass::NotConfigured,
    ErrorClass::NothingCollected,
    ErrorClass::ScanFailed,
    ErrorClass::PartialSave,
    ErrorClass::SourceUnreadable,
    ErrorClass::TranscriptionFailed,
    ErrorClass::Storage,
    ErrorClass::AutoPaused,
    ErrorClass::UnreadBacklog,
    ErrorClass::Other,
];

/// Map raw error text to a class and DROP the text. Keyword based and
/// deliberately coarse: the point is a safe, stable word, not a diagnosis.
pub fn classify_error(raw: &str) -> ErrorClass {
    let t = raw.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| t.contains(n));
    if has(&[
        "ceiling",
        "over budget",
        "exceeds the budget",
        "budget exceeded",
    ]) {
        ErrorClass::OverBudget
    } else if has(&[
        "approval required",
        "approval_required",
        "awaiting approval",
    ]) {
        ErrorClass::AwaitingApproval
    } else if has(&["rate limit", "rate_limit", "429", "too many requests"]) {
        ErrorClass::RateLimited
    } else if has(&[
        "unauthor",
        "401",
        "403",
        "token expired",
        "expired token",
        "invalid_grant",
    ]) {
        ErrorClass::AuthExpired
    } else if has(&["timed out", "timeout", "deadline"]) {
        ErrorClass::Timeout
    } else if has(&[
        "connection refused",
        "connect error",
        "unreachable",
        "dns",
        "connection reset",
    ]) {
        ErrorClass::Unreachable
    } else if t.contains("model")
        && has(&[
            "not found",
            "missing",
            "unknown model",
            "no such",
            "not installed",
            "pull",
        ])
    {
        ErrorClass::ModelMissing
    } else if has(&[
        "no model",
        "no provider",
        "no distiller",
        "provider unavailable",
    ]) {
        ErrorClass::ModelUnavailable
    } else if has(&["not configured", "not set up", "no api key", "missing key"]) {
        ErrorClass::NotConfigured
    } else if has(&["database", "sqlite", "disk", "no space", "locked"]) {
        ErrorClass::Storage
    } else if has(&["refus"]) {
        ErrorClass::Refused
    } else if has(&[
        "provider",
        "completion",
        "upstream",
        "5xx",
        "500",
        "502",
        "503",
    ]) {
        ErrorClass::ProviderError
    } else {
        ErrorClass::Other
    }
}

// ── outcome ──────────────────────────────────────────────────────────────────

/// How one pass of an agent ended. See the module docs, rule 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The run made its artifact. `artifact` is a short fixed noun phrase
    /// ("hints", "scan report", "pick"), never content.
    Produced { artifact: &'static str },
    /// The run ended before it needed its dependency (no work waiting, nothing
    /// due). Does NOT clear a failure streak: it never exercised whatever was
    /// failing, so it proves nothing about recovery.
    NothingDue,
    /// The run did exercise its dependency (read the inbox, called the model,
    /// opened the database) and found nothing worth producing. Proves the
    /// agent works, so it clears a failure streak, but is not a success: no
    /// artifact, `last_success_at` is untouched.
    CleanPass,
    /// The run failed, or was skipped because something it needs is missing.
    Failed { class: ErrorClass },
}

impl Outcome {
    pub fn failed_from(raw: &str) -> Outcome {
        Outcome::Failed {
            class: classify_error(raw),
        }
    }
}

// ── state ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Healthy,
    Late,
    Failing,
    Disabled,
    Paused,
    NeverRun,
}

impl HealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            HealthState::Healthy => "healthy",
            HealthState::Late => "late",
            HealthState::Failing => "failing",
            HealthState::Disabled => "disabled",
            HealthState::Paused => "paused",
            HealthState::NeverRun => "never_run",
        }
    }

    /// States the owner should be told about unprompted.
    pub fn needs_attention(self) -> bool {
        matches!(
            self,
            HealthState::Failing | HealthState::Late | HealthState::Paused
        )
    }
}

/// One agent's stored record. Every timestamp is RFC 3339.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HealthRow {
    pub last_attempt_at: Option<String>,
    pub last_success_at: Option<String>,
    pub last_idle_at: Option<String>,
    pub last_artifact: Option<String>,
    pub last_error_class: Option<String>,
    pub last_error_at: Option<String>,
    pub failing_since: Option<String>,
    pub consecutive_failures: u32,
    pub paused_at: Option<String>,
    pub paused_reason: Option<String>,
}

/// What the live system says about an agent right now, supplied by the caller
/// (the switch is config, the pause is scheduler state; neither is stored).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveFacts {
    /// `Some(false)` is a switch that is off. `None` is "no switch".
    pub enabled: Option<bool>,
    /// The agent's work is held (scheduler jobs auto-paused).
    pub paused: bool,
}

/// How often an agent is expected to work: `(seconds, plain label)`.
/// `None` means event driven, with no fixed schedule to be late against.
pub fn expected_cadence(agent_id: &str) -> Option<(i64, &'static str)> {
    const DAY: i64 = 86_400;
    match agent_id {
        "librarian" => Some((DAY, "nightly")),
        "git_steward" => Some((DAY, "daily")),
        "growth_measurement" => Some((DAY, "daily")),
        "playbook" => Some((DAY, "daily")),
        "concierge" => Some((DAY, "daily")),
        "strix" => Some((DAY, "daily")),
        "watcher" => Some((3 * DAY, "every few days")),
        "financier" => Some((4 * DAY, "each trading day")),
        "forecaster" => Some((7 * DAY, "weekly")),
        "council" => Some((7 * DAY, "weekly")),
        // scheduler (per-job schedules), initiative, onboarding_coach,
        // transcription, meeting_writeups and briefings are driven by events.
        _ => None,
    }
}

fn parse_ts(s: &Option<String>) -> Option<DateTime<Utc>> {
    s.as_deref()
        .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
        .map(|d| d.with_timezone(&Utc))
}

/// The one derivation. Pure: the clock, the live facts and the cadence are all
/// arguments, so every state is testable without a database.
pub fn derive_state(
    row: &HealthRow,
    live: LiveFacts,
    cadence_secs: Option<i64>,
    now: DateTime<Utc>,
) -> HealthState {
    if live.enabled == Some(false) {
        return HealthState::Disabled;
    }
    if live.paused {
        return HealthState::Paused;
    }
    let success = parse_ts(&row.last_success_at);
    let idle = parse_ts(&row.last_idle_at);
    let attempted = row.last_attempt_at.is_some() || success.is_some() || idle.is_some();
    let ever_worked = success.is_some() || idle.is_some();
    if !attempted && row.consecutive_failures == 0 {
        return HealthState::NeverRun;
    }
    let failing = row.consecutive_failures >= FAILING_AFTER
        || (row.consecutive_failures >= 1 && !ever_worked);
    if failing {
        return HealthState::Failing;
    }
    if let (Some(secs), Some(last)) = (cadence_secs, success.max(idle)) {
        if now - last > Duration::seconds(secs * LATE_AFTER_CADENCES) {
            return HealthState::Late;
        }
    }
    if !ever_worked {
        // Attempted, never a success or a clean pass, and not (yet) failing.
        return HealthState::NeverRun;
    }
    HealthState::Healthy
}

/// What the roster API and the notice read. Serialised flat onto a roster row.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HealthView {
    #[serde(rename = "health_state")]
    pub state: HealthState,
    pub last_success_at: Option<String>,
    pub last_attempt_at: Option<String>,
    /// Closed vocabulary, see [`ErrorClass`]. Never raw error text.
    pub last_error_class: Option<String>,
    pub last_error_label: Option<String>,
    pub consecutive_failures: u32,
    /// When the current failure streak began ("Stopped 6 days ago").
    pub failing_since: Option<String>,
    pub paused_at: Option<String>,
    pub paused_reason: Option<String>,
    /// Plain label ("weekly"), or `None` for an event-driven agent.
    pub expected_cadence: Option<String>,
    pub expected_cadence_secs: Option<i64>,
}

pub fn build_view(
    agent_id: &str,
    row: &HealthRow,
    live: LiveFacts,
    now: DateTime<Utc>,
) -> HealthView {
    let cadence = expected_cadence(agent_id);
    let class = row
        .last_error_class
        .as_deref()
        .and_then(ErrorClass::from_stored);
    let state = derive_state(row, live, cadence.map(|c| c.0), now);
    HealthView {
        state,
        last_success_at: row.last_success_at.clone(),
        last_attempt_at: row.last_attempt_at.clone(),
        last_error_class: class.map(|c| c.as_str().to_string()),
        last_error_label: class.map(|c| c.label().to_string()),
        consecutive_failures: row.consecutive_failures,
        failing_since: row.failing_since.clone(),
        paused_at: if live.paused {
            row.paused_at.clone()
        } else {
            None
        },
        paused_reason: if live.paused {
            row.paused_reason.clone()
        } else {
            None
        },
        expected_cadence: cadence.map(|c| c.1.to_string()),
        expected_cadence_secs: cadence.map(|c| c.0),
    }
}

/// Fill `last_success_at` from a durable source that predates the table, so a
/// freshly migrated install does not read "never run" for an agent that worked
/// yesterday. Never overwrites a recorded success.
pub fn seed_last_success(row: &mut HealthRow, durable: Option<String>) {
    if row.last_success_at.is_none() {
        if let Some(ts) = durable {
            if row.last_attempt_at.is_none() {
                row.last_attempt_at = Some(ts.clone());
            }
            row.last_success_at = Some(ts);
        }
    }
}

/// Briefings are filed but not necessarily READ. When unread rows older than
/// [`BRIEFING_STALE_DAYS`] exist and nothing has been read in that long, the
/// pipeline is failing however many rows were filed: the owner is not hearing
/// from their agents. Overlays the stored row at read time; writes nothing.
pub const BRIEFING_STALE_DAYS: i64 = 7;

pub fn overlay_briefing_backlog(
    row: &mut HealthRow,
    oldest_unread: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) {
    let Some(oldest) = oldest_unread else {
        return;
    };
    let stale = Duration::days(BRIEFING_STALE_DAYS);
    if now - oldest <= stale {
        return;
    }
    if let Some(read) = parse_ts(&row.last_success_at) {
        if now - read <= stale {
            return;
        }
    }
    row.consecutive_failures = row.consecutive_failures.max(FAILING_AFTER);
    row.last_error_class = Some(ErrorClass::UnreadBacklog.as_str().to_string());
    row.failing_since.get_or_insert_with(|| oldest.to_rfc3339());
    if row.last_attempt_at.is_none() {
        row.last_attempt_at = Some(oldest.to_rfc3339());
    }
}

/// The scheduler's rollup from live job state: auto-pause is told apart from a
/// user pause by `pause_episode` (only the circuit breaker opens one).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchedulerRollup {
    pub last_success_at: Option<String>,
    pub last_run_at: Option<String>,
    pub auto_paused_jobs: usize,
    pub max_failures_before_pause: u32,
    /// When the newest auto-pause began: the last failed run recorded in its
    /// pause episode. Lets a pause that predates this table still show a date.
    pub paused_since: Option<String>,
}

pub fn scheduler_rollup(jobs: &[crate::scheduler::ScheduledJob]) -> SchedulerRollup {
    let mut out = SchedulerRollup::default();
    let mut success: Option<DateTime<Utc>> = None;
    let mut run: Option<DateTime<Utc>> = None;
    let mut since: Option<DateTime<Utc>> = None;
    for job in jobs {
        success = success.max(job.last_success);
        run = run.max(job.last_run);
        if job.paused && job.pause_episode.is_some() {
            out.auto_paused_jobs += 1;
            if let Some(ep) = &job.pause_episode {
                since = since.max(ep.failed_runs.iter().map(|r| r.timestamp).max());
            }
            out.max_failures_before_pause = out.max_failures_before_pause.max(
                job.consecutive_failures
                    .max(job.pause_episode.as_ref().map_or(0, |e| e.failure_count)),
            );
        }
    }
    out.last_success_at = success.map(|t| t.to_rfc3339());
    out.last_run_at = run.map(|t| t.to_rfc3339());
    out.paused_since = since.map(|t| t.to_rfc3339());
    out
}

// ── storage ──────────────────────────────────────────────────────────────────

/// `agent_health` (one row per agent id) and `agent_health_notice` (the
/// notice's persisted dedupe state). Additive and idempotent.
pub async fn apply_schema(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS agent_health (
            agent_id             TEXT PRIMARY KEY NOT NULL,
            last_attempt_at      TEXT,
            last_success_at      TEXT,
            last_idle_at         TEXT,
            last_artifact        TEXT,
            last_error_class     TEXT,
            last_error_at        TEXT,
            failing_since        TEXT,
            consecutive_failures INTEGER NOT NULL DEFAULT 0,
            paused_at            TEXT,
            paused_reason        TEXT,
            updated_at           TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS agent_health_notice (
            id          INTEGER PRIMARY KEY CHECK (id = 1),
            signature   TEXT NOT NULL,
            sent_on     TEXT NOT NULL,
            sent_at     TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Record one pass. Infallible by contract (module docs, rule 2).
pub async fn record(pool: &Pool<Sqlite>, agent_id: &str, outcome: Outcome) {
    record_at(pool, agent_id, outcome, Utc::now()).await
}

pub async fn record_at(pool: &Pool<Sqlite>, agent_id: &str, outcome: Outcome, now: DateTime<Utc>) {
    let ts = now.to_rfc3339();
    let result = match &outcome {
        Outcome::Produced { artifact } => {
            sqlx::query(
                "INSERT INTO agent_health
                    (agent_id, last_attempt_at, last_success_at, last_artifact,
                     consecutive_failures, updated_at)
                 VALUES (?1, ?2, ?2, ?3, 0, ?2)
                 ON CONFLICT(agent_id) DO UPDATE SET
                    last_attempt_at = ?2, last_success_at = ?2, last_artifact = ?3,
                    consecutive_failures = 0, failing_since = NULL,
                    last_error_class = NULL, last_error_at = NULL,
                    paused_at = NULL, paused_reason = NULL, updated_at = ?2",
            )
            .bind(agent_id)
            .bind(&ts)
            .bind(*artifact)
            .execute(pool)
            .await
        }
        Outcome::NothingDue => {
            sqlx::query(
                "INSERT INTO agent_health (agent_id, last_attempt_at, last_idle_at, updated_at)
                 VALUES (?1, ?2, ?2, ?2)
                 ON CONFLICT(agent_id) DO UPDATE SET
                    last_attempt_at = ?2, last_idle_at = ?2, updated_at = ?2",
            )
            .bind(agent_id)
            .bind(&ts)
            .execute(pool)
            .await
        }
        Outcome::CleanPass => {
            sqlx::query(
                "INSERT INTO agent_health (agent_id, last_attempt_at, last_idle_at, updated_at)
                 VALUES (?1, ?2, ?2, ?2)
                 ON CONFLICT(agent_id) DO UPDATE SET
                    last_attempt_at = ?2, last_idle_at = ?2,
                    consecutive_failures = 0, failing_since = NULL,
                    last_error_class = NULL, last_error_at = NULL,
                    paused_at = NULL, paused_reason = NULL, updated_at = ?2",
            )
            .bind(agent_id)
            .bind(&ts)
            .execute(pool)
            .await
        }
        Outcome::Failed { class } => {
            sqlx::query(
                "INSERT INTO agent_health
                    (agent_id, last_attempt_at, last_error_class, last_error_at,
                     failing_since, consecutive_failures, updated_at)
                 VALUES (?1, ?2, ?3, ?2, ?2, 1, ?2)
                 ON CONFLICT(agent_id) DO UPDATE SET
                    last_attempt_at = ?2, last_error_class = ?3, last_error_at = ?2,
                    failing_since = COALESCE(failing_since, ?2),
                    consecutive_failures = consecutive_failures + 1, updated_at = ?2",
            )
            .bind(agent_id)
            .bind(&ts)
            .bind(class.as_str())
            .execute(pool)
            .await
        }
    };
    if let Err(e) = result {
        tracing::debug!(target: "agent_health", agent = agent_id, "health record dropped: {e}");
    }
}

/// Note that the circuit breaker paused this agent's work. The pause itself is
/// derived from live state at read time; this only keeps the date and reason.
/// Called once, at the moment of a fresh pause, so a later pause overwrites the
/// date of an earlier one; a later success or clean pass clears it.
pub async fn record_paused(pool: &Pool<Sqlite>, agent_id: &str, reason: ErrorClass) {
    let ts = Utc::now().to_rfc3339();
    let result = sqlx::query(
        "INSERT INTO agent_health (agent_id, paused_at, paused_reason, updated_at)
         VALUES (?1, ?2, ?3, ?2)
         ON CONFLICT(agent_id) DO UPDATE SET
            paused_at = ?2, paused_reason = ?3, updated_at = ?2",
    )
    .bind(agent_id)
    .bind(&ts)
    .bind(reason.as_str())
    .execute(pool)
    .await;
    if let Err(e) = result {
        tracing::debug!(target: "agent_health", agent = agent_id, "pause record dropped: {e}");
    }
}

/// Forget a recorded pause (the owner resumed the work).
pub async fn clear_paused(pool: &Pool<Sqlite>, agent_id: &str) {
    let _ = sqlx::query(
        "UPDATE agent_health SET paused_at = NULL, paused_reason = NULL WHERE agent_id = ?",
    )
    .bind(agent_id)
    .execute(pool)
    .await;
}

static GLOBAL_RECORDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Switch on [`record_global`]. Off by default so a unit test that reaches a
/// call site without a pool in hand can never open the owner's real database;
/// the daemon turns it on once at startup.
pub fn enable_global_recording() {
    GLOBAL_RECORDING.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// [`record`] for a call site that has no pool in hand: resolves the process
/// database. Spawned, so a slow or absent database can never stall the caller.
/// A no-op until [`enable_global_recording`] has been called.
pub fn record_global(agent_id: &'static str, outcome: Outcome) {
    if !GLOBAL_RECORDING.load(std::sync::atomic::Ordering::Relaxed)
        || tokio::runtime::Handle::try_current().is_err()
    {
        return;
    }
    tokio::spawn(async move {
        if let Ok(pool) = SessionManager::instance().pool_clone().await {
            record(&pool, agent_id, outcome).await;
        }
    });
}

pub async fn load_all(pool: &Pool<Sqlite>) -> HashMap<String, HealthRow> {
    let rows = sqlx::query(
        "SELECT agent_id, last_attempt_at, last_success_at, last_idle_at, last_artifact,
                last_error_class, last_error_at, failing_since, consecutive_failures,
                paused_at, paused_reason
         FROM agent_health",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    rows.into_iter()
        .map(|r| {
            let id: String = r.get("agent_id");
            let failures: i64 = r.get("consecutive_failures");
            (
                id,
                HealthRow {
                    last_attempt_at: r.get("last_attempt_at"),
                    last_success_at: r.get("last_success_at"),
                    last_idle_at: r.get("last_idle_at"),
                    last_artifact: r.get("last_artifact"),
                    last_error_class: r.get("last_error_class"),
                    last_error_at: r.get("last_error_at"),
                    failing_since: r.get("failing_since"),
                    consecutive_failures: failures.max(0) as u32,
                    paused_at: r.get("paused_at"),
                    paused_reason: r.get("paused_reason"),
                },
            )
        })
        .collect()
}

// ── the daily notice ─────────────────────────────────────────────────────────

/// One agent in the notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeItem {
    pub agent_id: String,
    pub display_name: String,
    pub state: HealthState,
    pub reason: String,
    /// Identity of this agent's problem for dedupe: its error class, or empty.
    /// Never a count or an age, which change on every tick.
    pub class_key: String,
}

impl NoticeItem {
    /// `agent:state:class`. One key per agent problem.
    pub fn key(&self) -> String {
        format!("{}:{}:{}", self.agent_id, self.state.as_str(), self.class_key)
    }
}

/// The notice, ready to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    pub items: Vec<NoticeItem>,
    /// Sorted, `|`-joined [`NoticeItem::key`]s. Deliberately excludes counts,
    /// ages and the reason text, which change every tick.
    pub signature: String,
}

/// Local-time quiet hours: the same 08:00-22:00 window the Concierge and the
/// Watcher use for their own pings.
pub fn within_waking_hours(local_hour: u32) -> bool {
    (8..22).contains(&local_hour)
}

pub fn notice_item(agent_id: &str, display_name: &str, view: &HealthView) -> Option<NoticeItem> {
    if !view.state.needs_attention() {
        return None;
    }
    let reason = match view.state {
        HealthState::Paused => match view.consecutive_failures {
            0 => "paused".to_string(),
            n => format!("paused after {n} failures"),
        },
        HealthState::Late => match &view.expected_cadence {
            Some(c) => format!("has not worked on its {c} schedule"),
            None => "has not worked recently".to_string(),
        },
        _ => view
            .last_error_label
            .clone()
            .unwrap_or_else(|| "failing".to_string()),
    };
    Some(NoticeItem {
        agent_id: agent_id.to_string(),
        display_name: display_name.to_string(),
        state: view.state,
        reason,
        // Only a failing agent's problem is identified by its class; a pause or
        // a late agent is one problem however its last error varies.
        class_key: if view.state == HealthState::Failing {
            view.last_error_class.clone().unwrap_or_default()
        } else {
            String::new()
        },
    })
}

/// Build the notice from the current items. `None` when nothing needs
/// attention.
pub fn build_notice(mut items: Vec<NoticeItem>) -> Option<Notice> {
    if items.is_empty() {
        return None;
    }
    items.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    let signature = items
        .iter()
        .map(NoticeItem::key)
        .collect::<Vec<_>>()
        .join("|");
    let title = if items.len() == 1 {
        format!("{} stopped working", items[0].display_name)
    } else {
        format!("{} agents stopped working", items.len())
    };
    let body = items
        .iter()
        .map(|i| format!("{}: {}", i.display_name, i.reason))
        .collect::<Vec<_>>()
        .join("\n");
    Some(Notice {
        title,
        body,
        items,
        signature,
    })
}

/// Should this notice go out now? At most one per local day, and only when it
/// contains an agent problem that was not already announced (so an unchanged
/// set never repeats, and one agent recovering does not re-announce the
/// others). A set that only shrank is stored silently, so a recurrence later is
/// news again. `local_day` is `YYYY-MM-DD`.
pub async fn should_send(
    pool: &Pool<Sqlite>,
    notice: Option<&Notice>,
    local_day: &str,
) -> bool {
    let stored = sqlx::query("SELECT signature, sent_on FROM agent_health_notice WHERE id = 1")
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    let (sig, sent_on): (String, Option<String>) = match &stored {
        Some(r) => (r.get("signature"), Some(r.get("sent_on"))),
        None => (String::new(), None),
    };
    let known: std::collections::HashSet<&str> = sig.split('|').filter(|k| !k.is_empty()).collect();
    let current = notice.map(|n| n.signature.as_str()).unwrap_or("");
    let has_new = current
        .split('|')
        .filter(|k| !k.is_empty())
        .any(|k| !known.contains(k));
    if !has_new {
        // Nothing new. Keep the stored set in step with reality when it shrank.
        if sig != current && stored.is_some() {
            let _ = sqlx::query("UPDATE agent_health_notice SET signature = ? WHERE id = 1")
                .bind(current)
                .execute(pool)
                .await;
        }
        return false;
    }
    sent_on.as_deref() != Some(local_day)
}

pub async fn mark_sent(pool: &Pool<Sqlite>, notice: &Notice, local_day: &str) {
    let _ = sqlx::query(
        "INSERT INTO agent_health_notice (id, signature, sent_on, sent_at) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET signature = ?1, sent_on = ?2, sent_at = ?3",
    )
    .bind(&notice.signature)
    .bind(local_day)
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::{SchedulePauseEpisode, ScheduledJob};

    async fn pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        apply_schema(&pool).await.unwrap();
        pool
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    const NOW: &str = "2026-11-24T12:00:00Z";
    const WEEK: Option<i64> = Some(7 * 86_400);
    const ON: LiveFacts = LiveFacts {
        enabled: Some(true),
        paused: false,
    };

    fn row_ok(days_ago: i64) -> HealthRow {
        let t = (at(NOW) - Duration::days(days_ago)).to_rfc3339();
        HealthRow {
            last_attempt_at: Some(t.clone()),
            last_success_at: Some(t),
            ..Default::default()
        }
    }

    #[test]
    fn a_recent_success_is_healthy() {
        assert_eq!(
            derive_state(&row_ok(1), ON, WEEK, at(NOW)),
            HealthState::Healthy
        );
    }

    #[test]
    fn a_success_older_than_two_cadences_is_late_and_an_event_driven_agent_never_is() {
        assert_eq!(
            derive_state(&row_ok(15), ON, WEEK, at(NOW)),
            HealthState::Late
        );
        assert_eq!(
            derive_state(&row_ok(13), ON, WEEK, at(NOW)),
            HealthState::Healthy
        );
        assert_eq!(
            derive_state(&row_ok(400), ON, None, at(NOW)),
            HealthState::Healthy,
            "no cadence means nothing to be late against"
        );
    }

    #[test]
    fn repeated_failures_are_failing_but_one_blip_after_a_success_is_not() {
        let mut row = row_ok(1);
        row.consecutive_failures = 1;
        assert_eq!(derive_state(&row, ON, WEEK, at(NOW)), HealthState::Healthy);
        row.consecutive_failures = FAILING_AFTER;
        assert_eq!(derive_state(&row, ON, WEEK, at(NOW)), HealthState::Failing);
    }

    #[test]
    fn an_agent_that_never_worked_is_failing_on_its_first_failure() {
        let row = HealthRow {
            last_attempt_at: Some(NOW.to_string()),
            consecutive_failures: 1,
            ..Default::default()
        };
        assert_eq!(derive_state(&row, ON, WEEK, at(NOW)), HealthState::Failing);
    }

    #[test]
    fn disabled_and_paused_win_over_a_failing_record_and_disabled_wins_over_paused() {
        let mut row = row_ok(1);
        row.consecutive_failures = 9;
        let off = LiveFacts {
            enabled: Some(false),
            paused: false,
        };
        let held = LiveFacts {
            enabled: None,
            paused: true,
        };
        let both = LiveFacts {
            enabled: Some(false),
            paused: true,
        };
        assert_eq!(
            derive_state(&row, off, WEEK, at(NOW)),
            HealthState::Disabled
        );
        assert_eq!(derive_state(&row, held, WEEK, at(NOW)), HealthState::Paused);
        assert_eq!(
            derive_state(&row, both, WEEK, at(NOW)),
            HealthState::Disabled
        );
    }

    #[test]
    fn an_empty_record_is_never_run_and_so_is_an_agent_with_only_a_pause_note() {
        assert_eq!(
            derive_state(&HealthRow::default(), ON, WEEK, at(NOW)),
            HealthState::NeverRun
        );
        let only_pause_note = HealthRow {
            paused_at: Some(NOW.to_string()),
            ..Default::default()
        };
        assert_eq!(
            derive_state(&only_pause_note, ON, WEEK, at(NOW)),
            HealthState::NeverRun
        );
    }

    #[test]
    fn a_clean_idle_pass_counts_as_alive_for_lateness_but_not_as_a_success() {
        let row = HealthRow {
            last_attempt_at: Some(NOW.to_string()),
            last_idle_at: Some(NOW.to_string()),
            ..Default::default()
        };
        assert_eq!(derive_state(&row, ON, WEEK, at(NOW)), HealthState::Healthy);
        let view = build_view("council", &row, ON, at(NOW));
        assert_eq!(view.last_success_at, None, "idle is not an artifact");
    }

    #[test]
    fn raw_error_text_is_never_stored_only_its_class() {
        let secret = "request to https://x.example failed: Bearer sk-live-SECRET123 unauthorized";
        let class = classify_error(secret);
        assert_eq!(class, ErrorClass::AuthExpired);
        assert!(!class.label().contains("SECRET"));
        assert_eq!(
            classify_error("plan $101 exceeds the $6 ceiling"),
            ErrorClass::OverBudget
        );
        assert_eq!(
            classify_error("model qwen2.5-coder:7b not found, try pulling it"),
            ErrorClass::ModelMissing
        );
        assert_eq!(classify_error("???"), ErrorClass::Other);
        for c in ALL_CLASSES {
            assert_eq!(ErrorClass::from_stored(c.as_str()), Some(*c));
        }
    }

    #[tokio::test]
    async fn recording_a_streak_then_a_success_resets_it_and_keeps_the_failure_date() {
        let pool = pool().await;
        let t0 = at("2026-11-10T08:00:00Z");
        for i in 0..3 {
            record_at(
                &pool,
                "playbook",
                Outcome::Failed {
                    class: ErrorClass::ModelMissing,
                },
                t0 + Duration::hours(i),
            )
            .await;
        }
        let rows = load_all(&pool).await;
        let r = &rows["playbook"];
        assert_eq!(r.consecutive_failures, 3);
        assert_eq!(r.failing_since.as_deref(), Some(t0.to_rfc3339().as_str()));
        assert_eq!(r.last_error_class.as_deref(), Some("model_missing"));
        let view = build_view("playbook", r, ON, t0 + Duration::days(6));
        assert_eq!(view.state, HealthState::Failing);
        assert_eq!(
            view.last_error_label.as_deref(),
            Some("its model is missing")
        );

        record_at(
            &pool,
            "playbook",
            Outcome::Produced { artifact: "hints" },
            t0 + Duration::days(7),
        )
        .await;
        let rows = load_all(&pool).await;
        let r = &rows["playbook"];
        assert_eq!(r.consecutive_failures, 0);
        assert_eq!(r.failing_since, None);
        assert_eq!(r.last_error_class, None);
        assert_eq!(r.last_artifact.as_deref(), Some("hints"));
    }

    #[tokio::test]
    async fn a_nothing_due_pass_does_not_clear_a_failure_streak() {
        let pool = pool().await;
        let t0 = at("2026-11-10T08:00:00Z");
        for i in 0..2 {
            record_at(
                &pool,
                "forecaster",
                Outcome::Failed {
                    class: ErrorClass::NothingCollected,
                },
                t0 + Duration::hours(i),
            )
            .await;
        }
        record_at(
            &pool,
            "forecaster",
            Outcome::NothingDue,
            t0 + Duration::hours(5),
        )
        .await;
        let rows = load_all(&pool).await;
        assert_eq!(rows["forecaster"].consecutive_failures, 2);
        assert!(rows["forecaster"].last_idle_at.is_some());
    }

    #[tokio::test]
    async fn recording_into_a_database_without_the_table_is_dropped_not_a_panic() {
        let bare = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        record(&bare, "council", Outcome::NothingDue).await;
        assert!(load_all(&bare).await.is_empty());
    }

    #[tokio::test]
    async fn council_refusal_is_recorded_as_over_budget_and_reads_failing() {
        let pool = pool().await;
        let now = at(NOW);
        // The council sweep's classifier maps its refusal code to this outcome.
        for h in 0..3 {
            record_at(
                &pool,
                "council",
                Outcome::Failed {
                    class: ErrorClass::OverBudget,
                },
                now - Duration::hours(3 - h),
            )
            .await;
        }
        let rows = load_all(&pool).await;
        let view = build_view("council", &rows["council"], ON, now);
        assert_eq!(view.state, HealthState::Failing);
        assert_eq!(
            view.last_error_label.as_deref(),
            Some("refused: over budget")
        );
        assert_eq!(view.expected_cadence.as_deref(), Some("weekly"));
    }

    #[test]
    fn the_scheduler_rollup_tells_an_auto_pause_from_a_user_pause() {
        let user_paused = ScheduledJob {
            id: "a".into(),
            paused: true,
            ..Default::default()
        };
        let auto_paused = ScheduledJob {
            id: "b".into(),
            paused: true,
            consecutive_failures: 3,
            pause_episode: Some(SchedulePauseEpisode {
                id: "e".into(),
                decision_id: "d".into(),
                failed_runs: vec![],
                failure_count: 3,
                last_error: String::new(),
                headline: String::new(),
                effect: None,
            }),
            last_success: Some(at("2026-11-01T00:00:00Z")),
            ..Default::default()
        };
        let roll = scheduler_rollup(&[user_paused, auto_paused]);
        assert_eq!(roll.auto_paused_jobs, 1);
        assert_eq!(roll.max_failures_before_pause, 3);
        assert_eq!(
            roll.last_success_at.as_deref(),
            Some("2026-11-01T00:00:00+00:00")
        );
    }

    #[test]
    fn the_scheduler_auto_pause_reads_paused_with_its_date_and_reason() {
        let row = HealthRow {
            paused_at: Some("2026-11-12T10:00:00Z".into()),
            paused_reason: Some("auto_paused".into()),
            consecutive_failures: 3,
            ..row_ok(12)
        };
        let live = LiveFacts {
            enabled: None,
            paused: true,
        };
        let view = build_view("scheduler", &row, live, at(NOW));
        assert_eq!(view.state, HealthState::Paused);
        assert_eq!(view.paused_at.as_deref(), Some("2026-11-12T10:00:00Z"));
        // Once the owner resumes the jobs, the stale pause note is not shown.
        let resumed = build_view("scheduler", &row, ON, at(NOW));
        assert_eq!(resumed.paused_at, None);
    }

    #[test]
    fn librarian_disabled_is_derived_from_its_switch_and_writes_nothing() {
        let live = LiveFacts {
            enabled: Some(false),
            paused: false,
        };
        let view = build_view("librarian", &HealthRow::default(), live, at(NOW));
        assert_eq!(view.state, HealthState::Disabled);
    }

    #[test]
    fn concierge_enabled_with_no_record_reads_never_run() {
        let view = build_view("concierge", &HealthRow::default(), ON, at(NOW));
        assert_eq!(view.state, HealthState::NeverRun);
        assert_eq!(view.expected_cadence.as_deref(), Some("daily"));
    }

    #[test]
    fn a_durable_source_seeds_a_missing_success_but_never_overwrites_one() {
        let mut row = HealthRow::default();
        seed_last_success(&mut row, Some("2026-11-20T00:00:00Z".into()));
        assert_eq!(row.last_success_at.as_deref(), Some("2026-11-20T00:00:00Z"));
        seed_last_success(&mut row, Some("2026-01-01T00:00:00Z".into()));
        assert_eq!(row.last_success_at.as_deref(), Some("2026-11-20T00:00:00Z"));
    }

    fn view_with(state: HealthState, label: Option<&str>, failures: u32) -> HealthView {
        HealthView {
            state,
            last_success_at: None,
            last_attempt_at: None,
            last_error_class: None,
            last_error_label: label.map(str::to_string),
            consecutive_failures: failures,
            failing_since: None,
            paused_at: None,
            paused_reason: None,
            expected_cadence: Some("weekly".into()),
            expected_cadence_secs: WEEK,
        }
    }

    #[test]
    fn only_failing_late_and_paused_agents_make_the_notice() {
        let items: Vec<_> = [
            (
                "council",
                HealthState::Failing,
                Some("refused: over budget"),
                5,
            ),
            ("scheduler", HealthState::Paused, None, 3),
            ("forecaster", HealthState::Late, None, 0),
            ("librarian", HealthState::Disabled, None, 0),
            ("concierge", HealthState::NeverRun, None, 0),
            ("strix", HealthState::Healthy, None, 0),
        ]
        .into_iter()
        .filter_map(|(id, st, label, n)| notice_item(id, id, &view_with(st, label, n)))
        .collect();
        let notice = build_notice(items).unwrap();
        assert_eq!(notice.items.len(), 3);
        assert_eq!(notice.title, "3 agents stopped working");
        assert!(notice.body.contains("council: refused: over budget"));
        assert!(notice.body.contains("scheduler: paused after 3 failures"));
        assert!(build_notice(vec![]).is_none());
    }

    #[test]
    fn the_signature_ignores_counts_and_ages_so_an_hourly_retry_is_not_news() {
        let a = notice_item(
            "council",
            "Council",
            &view_with(HealthState::Failing, Some("refused"), 5),
        );
        let b = notice_item(
            "council",
            "Council",
            &view_with(HealthState::Failing, Some("refused"), 150),
        );
        assert_eq!(
            build_notice(vec![a.unwrap()]).unwrap().signature,
            build_notice(vec![b.unwrap()]).unwrap().signature
        );
    }

    #[tokio::test]
    async fn the_notice_sends_once_a_day_never_repeats_an_unchanged_state_and_rearms_when_clean() {
        let pool = pool().await;
        let council = notice_item(
            "council",
            "Council",
            &view_with(HealthState::Failing, Some("refused: over budget"), 3),
        )
        .unwrap();
        let n1 = build_notice(vec![council.clone()]).unwrap();

        assert!(
            should_send(&pool, Some(&n1), "2026-11-24").await,
            "first time"
        );
        mark_sent(&pool, &n1, "2026-11-24").await;
        assert!(
            !should_send(&pool, Some(&n1), "2026-11-24").await,
            "same day"
        );
        assert!(
            !should_send(&pool, Some(&n1), "2026-11-25").await,
            "next day, unchanged state: not news"
        );

        // A new agent breaks: that is news, but not twice in one day.
        let strix = notice_item(
            "strix",
            "Guard",
            &view_with(HealthState::Failing, Some("the scan did not finish"), 2),
        )
        .unwrap();
        let n2 = build_notice(vec![council.clone(), strix]).unwrap();
        assert!(
            !should_send(&pool, Some(&n2), "2026-11-24").await,
            "still the same day"
        );
        assert!(
            should_send(&pool, Some(&n2), "2026-11-25").await,
            "changed state, new day"
        );
        mark_sent(&pool, &n2, "2026-11-25").await;

        // One agent recovering must not re-announce the one still broken.
        let n_council_only = build_notice(vec![council.clone()]).unwrap();
        assert!(
            !should_send(&pool, Some(&n_council_only), "2026-11-26").await,
            "strix recovered; council is the same problem as before"
        );
        // ...but strix breaking AGAIN afterwards is news again.
        assert!(
            should_send(&pool, Some(&n2), "2026-11-27").await,
            "strix is a new problem relative to what is now stored"
        );
        // Everything recovers, then the council breaks again: news again.
        assert!(!should_send(&pool, None, "2026-11-26").await);
        assert!(should_send(&pool, Some(&n1), "2026-11-27").await);
    }

    #[test]
    fn unread_briefings_older_than_a_week_make_the_pipeline_fail_unless_something_was_read() {
        let now = at(NOW);
        let mut row = HealthRow::default();
        overlay_briefing_backlog(&mut row, Some(now - Duration::days(3)), now);
        assert_eq!(row.consecutive_failures, 0, "a fresh backlog is normal");

        overlay_briefing_backlog(&mut row, Some(now - Duration::days(20)), now);
        let view = build_view(BRIEFINGS_ID, &row, ON, now);
        assert_eq!(view.state, HealthState::Failing);
        assert_eq!(view.last_error_label.as_deref(), Some("briefings are piling up unread"));

        let mut read_lately = row_ok(2);
        overlay_briefing_backlog(&mut read_lately, Some(now - Duration::days(20)), now);
        assert_eq!(read_lately.consecutive_failures, 0);
    }

    #[test]
    fn quiet_hours_are_eight_to_ten() {
        assert!(!within_waking_hours(7));
        assert!(within_waking_hours(8));
        assert!(within_waking_hours(21));
        assert!(!within_waking_hours(22));
        assert!(!within_waking_hours(3));
    }
}
