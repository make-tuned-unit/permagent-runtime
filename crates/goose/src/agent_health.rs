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
/// The meeting pump's transcription calls. Separate from dictation: one
/// successful push-to-talk must not hide a pump that fails on every chunk.
pub const MEETING_TRANSCRIPTION_ID: &str = "meeting_transcription";
/// The Watcher's two loops record under their own ids; the roster row
/// `watcher` shows the WORSE of the two (see [`worse_of`]).
pub const WATCHER_INSIGHTS_ID: &str = "watcher_insights";
pub const WATCHER_NUDGES_ID: &str = "watcher_nudges";
pub const MEETING_WRITEUPS_ID: &str = "meeting_writeups";
pub const BRIEFINGS_ID: &str = "briefings";

/// `(id, display name)` of the non-worker pipelines shown beside the roster.
pub const PIPELINES: &[(&str, &str)] = &[
    (TRANSCRIPTION_ID, "Dictation"),
    (MEETING_TRANSCRIPTION_ID, "Meeting transcription"),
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
    DockerUnavailable,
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
            ErrorClass::DockerUnavailable => "docker_unavailable",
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
            ErrorClass::DockerUnavailable => {
                "Docker is unavailable on the scan host. Check the date of the last Guard report."
            }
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
    ErrorClass::DockerUnavailable,
    ErrorClass::PartialSave,
    ErrorClass::SourceUnreadable,
    ErrorClass::TranscriptionFailed,
    ErrorClass::Storage,
    ErrorClass::AutoPaused,
    ErrorClass::UnreadBacklog,
    ErrorClass::Other,
];

/// `needle` in `haystack`, not as part of a longer number or word: a port or id
/// like `:40130` must not read as an HTTP 401.
fn contains_word(haystack: &str, needle: &str) -> bool {
    let numeric = needle.chars().all(|c| c.is_ascii_digit());
    let bytes = haystack.as_bytes();
    haystack.match_indices(needle).any(|(i, _)| {
        if !numeric {
            return true;
        }
        let before = i.checked_sub(1).and_then(|j| bytes.get(j));
        let after = bytes.get(i + needle.len());
        !before.is_some_and(u8::is_ascii_alphanumeric)
            && !after.is_some_and(u8::is_ascii_alphanumeric)
    })
}

/// Map raw error text to a class and DROP the text. Keyword based and
/// deliberately coarse: the point is a safe, stable word, not a diagnosis.
pub fn classify_error(raw: &str) -> ErrorClass {
    let t = raw.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| contains_word(&t, n));
    if has(&[
        "docker is not running",
        "docker daemon is not running",
        "docker info failed",
        "colima is not running",
    ]) {
        ErrorClass::DockerUnavailable
    } else if has(&[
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
    /// due). Proves NOTHING: it does not clear a failure streak, does not count
    /// as "ever worked", and only keeps an agent from reading `late` for the
    /// few agents whose empty check cannot hide a failure
    /// ([`checked_counts_for_liveness`]). It is stored in its own column.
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
    /// A clean pass: the agent used its dependency and found nothing worth
    /// producing. Proves the agent works.
    pub last_idle_at: Option<String>,
    /// A `NothingDue` check: the run ended before it needed anything.
    pub last_checked_at: Option<String>,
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
        "watcher" | "watcher_insights" | "watcher_nudges" => Some((3 * DAY, "every few days")),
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

/// Agents whose `NothingDue` check cannot hide a failure, so a ticking no-op
/// keeps them from reading `late`: the Playbook with no answered decisions, the
/// Forecaster with every series still fresh, the Guard with nothing scannable.
pub fn checked_counts_for_liveness(agent_id: &str) -> bool {
    matches!(agent_id, "playbook" | "forecaster" | "strix")
}

/// What `derive_state_ctx` needs beyond the row and the live facts.
#[derive(Debug, Clone, Copy, Default)]
pub struct DeriveCtx {
    pub cadence_secs: Option<i64>,
    /// When health tracking began on this install. A cadence agent with no
    /// record at all after two cadences of tracking is `late`, not "never run"
    /// forever: an agent that died before the table existed must still alert.
    pub tracking_started: Option<DateTime<Utc>>,
    /// See [`checked_counts_for_liveness`].
    pub checked_counts: bool,
}

/// The one derivation. Pure: the clock, the live facts and the cadence are all
/// arguments, so every state is testable without a database.
pub fn derive_state(
    row: &HealthRow,
    live: LiveFacts,
    cadence_secs: Option<i64>,
    now: DateTime<Utc>,
) -> HealthState {
    derive_state_ctx(
        row,
        live,
        &DeriveCtx {
            cadence_secs,
            ..Default::default()
        },
        now,
    )
}

pub fn derive_state_ctx(
    row: &HealthRow,
    live: LiveFacts,
    ctx: &DeriveCtx,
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
    let checked = parse_ts(&row.last_checked_at);
    let ever_worked = success.is_some() || idle.is_some();
    let attempted = row.last_attempt_at.is_some() || ever_worked || checked.is_some();
    let failing = row.consecutive_failures >= FAILING_AFTER
        || (row.consecutive_failures >= 1 && !ever_worked);
    if failing {
        return HealthState::Failing;
    }
    let liveness = success
        .max(idle)
        .max(if ctx.checked_counts { checked } else { None });
    if let Some(secs) = ctx.cadence_secs {
        let limit = Duration::seconds(secs * LATE_AFTER_CADENCES);
        match liveness {
            Some(last) if now - last > limit => return HealthState::Late,
            None if ctx.tracking_started.is_some_and(|t| now - t > limit) => {
                return HealthState::Late;
            }
            _ => {}
        }
    }
    if !attempted && row.consecutive_failures == 0 {
        return HealthState::NeverRun;
    }
    if !ever_worked && !(ctx.checked_counts && checked.is_some()) {
        // Attempted but never produced or passed cleanly, and not (yet) failing.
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
    /// What the last success produced ("hints", "feature hint offered"), so a
    /// line can say "Last offered a hint" instead of "Last worked".
    pub last_artifact: Option<String>,
    /// Why a `disabled` agent is off when it is not a plain switch: "not set
    /// up", "not connected", "sovereign mode". `None` is a plain "Off".
    pub off_reason: Option<String>,
}

/// Facts for a view that are not in the stored row.
#[derive(Debug, Clone, Default)]
pub struct ViewExtras {
    pub tracking_started: Option<DateTime<Utc>>,
    pub off_reason: Option<&'static str>,
}

pub fn build_view(
    agent_id: &str,
    row: &HealthRow,
    live: LiveFacts,
    now: DateTime<Utc>,
) -> HealthView {
    build_view_with(agent_id, row, live, &ViewExtras::default(), now)
}

pub fn build_view_with(
    agent_id: &str,
    row: &HealthRow,
    live: LiveFacts,
    extras: &ViewExtras,
    now: DateTime<Utc>,
) -> HealthView {
    build_view_with_cadence(agent_id, row, live, extras, expected_cadence(agent_id), now)
}

/// Build a view using the actual cadence for a worker with a runtime schedule.
pub fn build_view_with_cadence(
    agent_id: &str,
    row: &HealthRow,
    live: LiveFacts,
    extras: &ViewExtras,
    cadence: Option<(i64, &str)>,
    now: DateTime<Utc>,
) -> HealthView {
    let class = row
        .last_error_class
        .as_deref()
        .and_then(ErrorClass::from_stored);
    let state = derive_state_ctx(
        row,
        live,
        &DeriveCtx {
            cadence_secs: cadence.map(|c| c.0),
            tracking_started: extras.tracking_started,
            checked_counts: checked_counts_for_liveness(agent_id),
        },
        now,
    );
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
        last_artifact: row.last_artifact.clone(),
        off_reason: if state == HealthState::Disabled {
            extras.off_reason.map(str::to_string)
        } else {
            None
        },
    }
}

/// The worse of two views, for a roster row fed by two loops (the Watcher).
/// Failing beats paused beats late beats "no result yet" beats healthy beats
/// off. Ties keep `a`.
pub fn worse_of(a: HealthView, b: HealthView) -> HealthView {
    fn rank(s: HealthState) -> u8 {
        match s {
            HealthState::Failing => 5,
            HealthState::Paused => 4,
            HealthState::Late => 3,
            HealthState::NeverRun => 2,
            HealthState::Healthy => 1,
            HealthState::Disabled => 0,
        }
    }
    if rank(b.state) > rank(a.state) {
        b
    } else {
        a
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
    // "Stopped N days ago" counts from when it stopped being read (the last
    // read plus the grace week), not from the oldest unread row, which can
    // predate a read by months.
    row.failing_since = Some(
        parse_ts(&row.last_success_at)
            .map_or(oldest, |read| read + stale)
            .to_rfc3339(),
    );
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
    /// Jobs that are NOT paused but have failed [`FAILING_AFTER`] fires in a
    /// row. One healthy job's success clears the agent row's streak, so a job
    /// that keeps failing is surfaced from live job state instead. A held job
    /// does not keep failing: it fires no more, and would count until deleted.
    pub failing_jobs: usize,
    pub max_active_failures: u32,
    pub failing_class: Option<ErrorClass>,
}

pub fn scheduler_rollup(jobs: &[crate::scheduler::ScheduledJob]) -> SchedulerRollup {
    let mut out = SchedulerRollup::default();
    let mut success: Option<DateTime<Utc>> = None;
    let mut run: Option<DateTime<Utc>> = None;
    let mut since: Option<DateTime<Utc>> = None;
    for job in jobs {
        success = success.max(job.last_success);
        run = run.max(job.last_run);
        if !job.paused && !job.held && job.consecutive_failures >= FAILING_AFTER {
            out.failing_jobs += 1;
            out.max_active_failures = out.max_active_failures.max(job.consecutive_failures);
            out.failing_class = job
                .last_error
                .as_deref()
                .map(classify_error)
                .or(out.failing_class);
        }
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
            last_checked_at      TEXT,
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
            sent_at     TEXT NOT NULL,
            pending     INTEGER NOT NULL DEFAULT 0,
            title       TEXT,
            body        TEXT,
            subject     TEXT,
            resurfaced_on TEXT
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS agent_health_meta (
            key   TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;
    // Tables created by an earlier daemon (the first v64 build) have the older
    // shapes: add what they lack. `CREATE TABLE IF NOT EXISTS` alone would leave
    // `load_all` and `mark_sent` failing silently on such a database. The
    // duplicate-column error on a table that already has the column is the
    // expected no-op.
    for stmt in [
        "ALTER TABLE agent_health ADD COLUMN last_checked_at TEXT",
        "ALTER TABLE agent_health_notice ADD COLUMN pending INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE agent_health_notice ADD COLUMN title TEXT",
        "ALTER TABLE agent_health_notice ADD COLUMN body TEXT",
        "ALTER TABLE agent_health_notice ADD COLUMN subject TEXT",
        "ALTER TABLE agent_health_notice ADD COLUMN resurfaced_on TEXT",
    ] {
        let _ = sqlx::query(stmt).execute(pool).await;
    }
    // Stamped once, the first time the table exists: the start of tracking.
    sqlx::query(
        "INSERT OR IGNORE INTO agent_health_meta (key, value) VALUES ('tracking_started_at', ?)",
    )
    .bind(Utc::now().to_rfc3339())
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
    let result =
        match &outcome {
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
            Outcome::NothingDue => sqlx::query(
                "INSERT INTO agent_health (agent_id, last_attempt_at, last_checked_at, updated_at)
                 VALUES (?1, ?2, ?2, ?2)
                 ON CONFLICT(agent_id) DO UPDATE SET
                    last_attempt_at = ?2, last_checked_at = ?2, updated_at = ?2",
            )
            .bind(agent_id)
            .bind(&ts)
            .execute(pool)
            .await,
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

static GLOBAL_RECORDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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

/// When health tracking began on this install.
pub async fn tracking_started_at(pool: &Pool<Sqlite>) -> Option<DateTime<Utc>> {
    sqlx::query_scalar::<_, String>(
        "SELECT value FROM agent_health_meta WHERE key = 'tracking_started_at'",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .and_then(|v| DateTime::parse_from_rfc3339(&v).ok())
    .map(|d| d.with_timezone(&Utc))
}

/// Note that an agent's switch is on (`true`) or off (`false`). Turning it on
/// stamps `enabled_at:<id>` once; turning it off clears the stamp, so enabling
/// it again starts a fresh baseline. An agent enabled long after tracking began
/// must not read `late` for the schedule it was never on.
pub async fn stamp_enabled(pool: &Pool<Sqlite>, agent_id: &str, enabled: bool) {
    let key = format!("enabled_at:{agent_id}");
    let result = if enabled {
        sqlx::query("INSERT OR IGNORE INTO agent_health_meta (key, value) VALUES (?, ?)")
            .bind(&key)
            .bind(Utc::now().to_rfc3339())
            .execute(pool)
            .await
    } else {
        sqlx::query("DELETE FROM agent_health_meta WHERE key = ?")
            .bind(&key)
            .execute(pool)
            .await
    };
    if let Err(e) = result {
        tracing::debug!(target: "agent_health", agent = agent_id, "enable stamp dropped: {e}");
    }
}

/// Bring the `enabled_at` stamps in line with the switches that are on NOW, and
/// return how many writes that took. It READS the stamps first and writes only a
/// stamp that actually changes (set when newly on, cleared when newly off):
/// SQLite takes the write lock even for a no-op insert, and this runs on every
/// roster read, detail read and hourly sweep, so an unconditional write could
/// stall a page load behind another writer for the whole busy timeout.
pub async fn sync_enabled(pool: &Pool<Sqlite>, desired: &[(&str, bool)]) -> usize {
    let stamped = enabled_since(pool).await;
    let mut writes = 0;
    for (id, on) in desired {
        if *on != stamped.contains_key(*id) {
            stamp_enabled(pool, id, *on).await;
            writes += 1;
        }
    }
    writes
}

/// `enabled_at` per agent id.
pub async fn enabled_since(pool: &Pool<Sqlite>) -> HashMap<String, DateTime<Utc>> {
    sqlx::query("SELECT key, value FROM agent_health_meta WHERE key LIKE 'enabled_at:%'")
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| {
            let key: String = r.get("key");
            let value: String = r.get("value");
            let at = DateTime::parse_from_rfc3339(&value)
                .ok()?
                .with_timezone(&Utc);
            Some((key.strip_prefix("enabled_at:")?.to_string(), at))
        })
        .collect()
}

pub async fn load_all(pool: &Pool<Sqlite>) -> HashMap<String, HealthRow> {
    let rows = sqlx::query(
        "SELECT agent_id, last_attempt_at, last_success_at, last_idle_at, last_checked_at, last_artifact,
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
                    last_checked_at: r.get("last_checked_at"),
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
        format!(
            "{}:{}:{}",
            self.agent_id,
            self.state.as_str(),
            self.class_key
        )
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

impl Notice {
    /// The agent the notice links to. A WORKER is preferred over a pipeline
    /// (pipelines sort first alphabetically and are not agent pages), falling
    /// back to the first item.
    pub fn subject(&self) -> &str {
        self.items
            .iter()
            .find(|i| !PIPELINES.iter().any(|(id, _)| *id == i.agent_id))
            .or_else(|| self.items.first())
            .map_or("", |i| i.agent_id.as_str())
    }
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
pub async fn should_send(pool: &Pool<Sqlite>, notice: Option<&Notice>, local_day: &str) -> bool {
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

/// Record that a notice is going out AND keep it pending until a client
/// acknowledges it. Returns whether the mark PERSISTED: when it did not, the
/// caller must not deliver, or an unrecordable notice would be re-sent on every
/// tick. A nudge is a transient event: with the app closed it is
/// seen by nobody, so the notice stays pending and is re-surfaced (at most once
/// a local day, see [`plan_tick`]) until [`ack_pending`].
pub async fn mark_sent(pool: &Pool<Sqlite>, notice: &Notice, local_day: &str) -> bool {
    sqlx::query(
        "INSERT INTO agent_health_notice
            (id, signature, sent_on, sent_at, pending, title, body, subject, resurfaced_on)
         VALUES (1, ?1, ?2, ?3, 1, ?4, ?5, ?6, ?2)
         ON CONFLICT(id) DO UPDATE SET
            signature = ?1, sent_on = ?2, sent_at = ?3, pending = 1,
            title = ?4, body = ?5, subject = ?6, resurfaced_on = ?2",
    )
    .bind(&notice.signature)
    .bind(local_day)
    .bind(Utc::now().to_rfc3339())
    .bind(&notice.title)
    .bind(&notice.body)
    .bind(notice.subject())
    .execute(pool)
    .await
    .map_err(|e| tracing::warn!(target: "agent_health", "notice mark failed: {e}"))
    .is_ok()
}

/// A sent notice no client has acknowledged yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingNotice {
    pub title: String,
    pub body: String,
    /// Agent (or pipeline) id the notice links to.
    pub subject: String,
}

pub async fn pending_notice(pool: &Pool<Sqlite>) -> Option<PendingNotice> {
    let r = sqlx::query(
        "SELECT title, body, subject FROM agent_health_notice WHERE id = 1 AND pending = 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    Some(PendingNotice {
        title: r.get::<Option<String>, _>("title").unwrap_or_default(),
        body: r.get::<Option<String>, _>("body").unwrap_or_default(),
        subject: r.get::<Option<String>, _>("subject").unwrap_or_default(),
    })
}

/// A client showed the notice and the owner acted on it.
pub async fn ack_pending(pool: &Pool<Sqlite>) {
    let _ = sqlx::query("UPDATE agent_health_notice SET pending = 0 WHERE id = 1")
        .execute(pool)
        .await;
}

/// What one tick of the notice loop should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickAction {
    /// New content: store it pending, then deliver.
    Send(Notice),
    /// Nothing new, but the last notice is still unacknowledged and has not
    /// been re-surfaced today: deliver it again.
    Resurface(PendingNotice),
    Idle,
}

/// The whole decision, over the database: quiet hours, once-a-day dedupe of NEW
/// content, durable re-surfacing of an unacknowledged notice, and clearing a
/// pending notice once every agent has recovered.
pub async fn plan_tick(
    pool: &Pool<Sqlite>,
    notice: Option<Notice>,
    local_hour: u32,
    local_day: &str,
) -> TickAction {
    let Some(notice) = notice else {
        ack_pending(pool).await;
        should_send(pool, None, local_day).await; // shrinks the stored set
        return TickAction::Idle;
    };
    // Quiet hours hold a notice, they do not consume it.
    if !within_waking_hours(local_hour) {
        return TickAction::Idle;
    }
    if should_send(pool, Some(&notice), local_day).await {
        return TickAction::Send(notice);
    }
    let resurfaced_on: Option<String> = sqlx::query_scalar(
        "SELECT resurfaced_on FROM agent_health_notice WHERE id = 1 AND pending = 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if resurfaced_on.is_none() {
        return TickAction::Idle; // nothing pending
    }
    // Pending and not new: keep its text in step with reality (an agent that
    // recovered since is dropped), then re-surface at most once a day.
    refresh_pending(pool, &notice).await;
    if resurfaced_on.is_some_and(|d| d != local_day) {
        return TickAction::Resurface(PendingNotice {
            title: notice.title.clone(),
            body: notice.body.clone(),
            subject: notice.subject().to_string(),
        });
    }
    TickAction::Idle
}

pub async fn mark_resurfaced(pool: &Pool<Sqlite>, local_day: &str) -> bool {
    sqlx::query("UPDATE agent_health_notice SET resurfaced_on = ? WHERE id = 1")
        .bind(local_day)
        .execute(pool)
        .await
        .is_ok()
}

/// Rewrite the pending notice's text from the CURRENT notice, so what a client
/// fetches on launch (and what a re-surface says) never names an agent that has
/// since recovered.
async fn refresh_pending(pool: &Pool<Sqlite>, notice: &Notice) {
    let _ = sqlx::query(
        "UPDATE agent_health_notice SET title = ?, body = ?, subject = ? WHERE id = 1 AND pending = 1",
    )
    .bind(&notice.title)
    .bind(&notice.body)
    .bind(notice.subject())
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
        assert_eq!(
            classify_error("Docker is not running on the configured host"),
            ErrorClass::DockerUnavailable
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
        assert!(rows["forecaster"].last_checked_at.is_some());
        assert!(
            rows["forecaster"].last_idle_at.is_none(),
            "a check is not a clean pass"
        );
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
    fn a_job_failing_but_not_yet_paused_is_surfaced_from_live_job_state() {
        // H2: another job's success clears the agent row's streak.
        let flaky = ScheduledJob {
            id: "flaky".into(),
            consecutive_failures: 2,
            last_error: Some("provider returned 503".into()),
            ..Default::default()
        };
        let fine = ScheduledJob {
            id: "fine".into(),
            ..Default::default()
        };
        let held = ScheduledJob {
            held: true,
            ..flaky.clone()
        };
        let roll = scheduler_rollup(&[fine, flaky]);
        assert_eq!(roll.failing_jobs, 1);
        assert_eq!(roll.max_active_failures, 2);
        assert_eq!(roll.failing_class, Some(ErrorClass::ProviderError));
        assert_eq!(scheduler_rollup(&[held]), SchedulerRollup::default());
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
            last_artifact: None,
            off_reason: None,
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
        assert_eq!(
            view.last_error_label.as_deref(),
            Some("briefings are piling up unread")
        );

        let mut read_lately = row_ok(2);
        overlay_briefing_backlog(&mut read_lately, Some(now - Duration::days(20)), now);
        assert_eq!(read_lately.consecutive_failures, 0);
    }

    // ── review fixes (2026-11-25) ───────────────────────────────────────────

    #[test]
    fn a_nothing_due_check_is_not_liveness_and_is_not_ever_worked() {
        // H1: a ticking no-op used to keep a dead agent from reading late and to
        // give a never-worked agent the "one blip" grace.
        let row = HealthRow {
            last_attempt_at: Some(NOW.to_string()),
            last_checked_at: Some(NOW.to_string()),
            ..Default::default()
        };
        // An agent whose empty check can hide a failure never reads healthy from it.
        assert_eq!(derive_state(&row, ON, WEEK, at(NOW)), HealthState::NeverRun);
        // ...and one failure is failing, not a blip, because it never worked.
        let failed_once = HealthRow {
            consecutive_failures: 1,
            ..row.clone()
        };
        assert_eq!(
            derive_state(&failed_once, ON, WEEK, at(NOW)),
            HealthState::Failing
        );
        // A check does not rescue an agent that produced long ago.
        let stale = HealthRow {
            last_checked_at: Some(NOW.to_string()),
            ..row_ok(30)
        };
        assert_eq!(derive_state(&stale, ON, WEEK, at(NOW)), HealthState::Late);
        // The three agents whose empty check cannot hide a failure may use it.
        let ctx = DeriveCtx {
            cadence_secs: WEEK,
            checked_counts: true,
            ..Default::default()
        };
        assert_eq!(
            derive_state_ctx(&stale, ON, &ctx, at(NOW)),
            HealthState::Healthy
        );
        assert!(checked_counts_for_liveness("playbook"));
        assert!(!checked_counts_for_liveness("watcher_nudges"));
    }

    #[test]
    fn a_cadence_agent_with_no_record_after_two_cadences_of_tracking_is_late_not_never_run() {
        // H3: an agent that died before the table existed must still alert.
        let ctx = |started: &str| DeriveCtx {
            cadence_secs: Some(86_400),
            tracking_started: Some(at(started)),
            ..Default::default()
        };
        let empty = HealthRow::default();
        assert_eq!(
            derive_state_ctx(&empty, ON, &ctx("2026-11-24T00:00:00Z"), at(NOW)),
            HealthState::NeverRun,
            "tracking only just began"
        );
        assert_eq!(
            derive_state_ctx(&empty, ON, &ctx("2026-11-20T00:00:00Z"), at(NOW)),
            HealthState::Late
        );
        // An event-driven agent has no cadence to miss.
        let none = DeriveCtx {
            tracking_started: Some(at("2026-01-01T00:00:00Z")),
            ..Default::default()
        };
        assert_eq!(
            derive_state_ctx(&empty, ON, &none, at(NOW)),
            HealthState::NeverRun
        );
        // Late is in the notice; never-run is not.
        let late = build_view_with(
            "librarian",
            &empty,
            ON,
            &ViewExtras {
                tracking_started: Some(at("2026-11-01T00:00:00Z")),
                off_reason: None,
            },
            at(NOW),
        );
        assert_eq!(late.state, HealthState::Late);
        assert!(notice_item("librarian", "Librarian", &late).is_some());
    }

    #[tokio::test]
    async fn tracking_start_is_stamped_once_and_survives_a_second_apply() {
        let pool = pool().await;
        let first = tracking_started_at(&pool).await.unwrap();
        apply_schema(&pool).await.unwrap();
        assert_eq!(tracking_started_at(&pool).await.unwrap(), first);
    }

    #[test]
    fn a_disabled_view_carries_why_it_is_off_and_an_enabled_one_does_not() {
        let off = LiveFacts {
            enabled: Some(false),
            paused: false,
        };
        let extras = ViewExtras {
            tracking_started: None,
            off_reason: Some("sovereign mode"),
        };
        let v = build_view_with("strix", &HealthRow::default(), off, &extras, at(NOW));
        assert_eq!(v.state, HealthState::Disabled);
        assert_eq!(v.off_reason.as_deref(), Some("sovereign mode"));
        let on = build_view_with("strix", &row_ok(1), ON, &extras, at(NOW));
        assert_eq!(on.off_reason, None);
    }

    #[test]
    fn the_watcher_row_shows_the_worse_of_its_two_loops() {
        let healthy = build_view("watcher_insights", &row_ok(1), ON, at(NOW));
        let failing = build_view(
            "watcher_nudges",
            &HealthRow {
                last_attempt_at: Some(NOW.to_string()),
                consecutive_failures: 3,
                last_error_class: Some("unreachable".into()),
                ..row_ok(52)
            },
            ON,
            at(NOW),
        );
        assert_eq!(failing.state, HealthState::Failing);
        let row = worse_of(healthy.clone(), failing.clone());
        assert_eq!(
            row.state,
            HealthState::Failing,
            "insights placing a note must not hide dead nudges"
        );
        assert_eq!(worse_of(failing, healthy).state, HealthState::Failing);
    }

    #[test]
    fn status_codes_match_as_words_not_as_substrings() {
        assert_eq!(classify_error("listen on :40130 failed"), ErrorClass::Other);
        assert_eq!(
            classify_error("gmail returned 401 Unauthorized"),
            ErrorClass::AuthExpired
        );
        assert_eq!(classify_error("http 401"), ErrorClass::AuthExpired);
        assert_eq!(classify_error("id 4010-aa"), ErrorClass::Other);
    }

    #[test]
    fn a_briefing_backlog_counts_from_the_last_read_not_the_oldest_unread_row() {
        let now = at(NOW);
        let mut row = HealthRow {
            last_success_at: Some((now - Duration::days(12)).to_rfc3339()),
            ..Default::default()
        };
        overlay_briefing_backlog(&mut row, Some(now - Duration::days(111)), now);
        let view = build_view(BRIEFINGS_ID, &row, ON, now);
        assert_eq!(view.state, HealthState::Failing);
        // read 12 days ago + 7 grace days = it stopped being read 5 days ago.
        assert_eq!(
            row.failing_since.as_deref(),
            Some((now - Duration::days(5)).to_rfc3339().as_str())
        );
    }

    #[test]
    fn the_notice_links_to_a_worker_before_a_pipeline() {
        // B1: "briefings" sorts before every worker id and used to be the link.
        let items = vec![
            notice_item(
                "briefings",
                "Briefings",
                &view_with(HealthState::Failing, Some("x"), 3),
            )
            .unwrap(),
            notice_item(
                "council",
                "Council",
                &view_with(HealthState::Failing, Some("y"), 3),
            )
            .unwrap(),
        ];
        let n = build_notice(items).unwrap();
        assert_eq!(n.items[0].agent_id, "briefings");
        assert_eq!(n.subject(), "council");
        let only = build_notice(vec![notice_item(
            "briefings",
            "Briefings",
            &view_with(HealthState::Failing, Some("x"), 3),
        )
        .unwrap()])
        .unwrap();
        assert_eq!(only.subject(), "briefings");
    }

    fn one_notice() -> Notice {
        build_notice(vec![notice_item(
            "council",
            "Council",
            &view_with(HealthState::Failing, Some("refused: over budget"), 3),
        )
        .unwrap()])
        .unwrap()
    }

    /// B2: with no client connected the notice used to be marked sent on emit,
    /// lost, and then suppressed by dedupe forever.
    #[tokio::test]
    async fn an_unacknowledged_notice_stays_pending_and_resurfaces_once_a_day() {
        let pool = pool().await;
        let n = one_notice();

        // 03:00 local: quiet hours hold it, nothing is stored.
        assert_eq!(
            plan_tick(&pool, Some(n.clone()), 3, "2026-11-24").await,
            TickAction::Idle
        );
        assert!(pending_notice(&pool).await.is_none());

        // 09:00: new content, send.
        assert_eq!(
            plan_tick(&pool, Some(n.clone()), 9, "2026-11-24").await,
            TickAction::Send(n.clone())
        );
        mark_sent(&pool, &n, "2026-11-24").await;
        let p = pending_notice(&pool)
            .await
            .expect("pending until a client acknowledges");
        assert_eq!(p.subject, "council");
        assert!(p.body.contains("refused: over budget"));

        // Same day, 10:00: nothing more.
        assert_eq!(
            plan_tick(&pool, Some(n.clone()), 10, "2026-11-24").await,
            TickAction::Idle
        );

        // The app was closed all day: next day the same notice is re-surfaced,
        // not suppressed as "already announced".
        assert_eq!(
            plan_tick(&pool, Some(n.clone()), 9, "2026-11-25").await,
            TickAction::Resurface(p.clone())
        );
        mark_resurfaced(&pool, "2026-11-25").await;
        assert_eq!(
            plan_tick(&pool, Some(n.clone()), 11, "2026-11-25").await,
            TickAction::Idle
        );

        // A client acknowledges: no more re-surfacing for the unchanged set.
        ack_pending(&pool).await;
        assert!(pending_notice(&pool).await.is_none());
        assert_eq!(
            plan_tick(&pool, Some(n), 9, "2026-11-26").await,
            TickAction::Idle
        );
    }

    #[tokio::test]
    async fn a_pending_notice_clears_itself_when_every_agent_has_recovered() {
        let pool = pool().await;
        let n = one_notice();
        mark_sent(&pool, &n, "2026-11-24").await;
        assert!(pending_notice(&pool).await.is_some());
        assert_eq!(
            plan_tick(&pool, None, 9, "2026-11-25").await,
            TickAction::Idle
        );
        assert!(pending_notice(&pool).await.is_none());
    }

    /// R4: turning an agent on stamps `enabled_at` once; turning it off clears
    /// the stamp so the next enable starts a fresh baseline.
    #[tokio::test]
    async fn enabling_an_agent_stamps_a_baseline_once_and_disabling_clears_it() {
        let pool = pool().await;
        assert!(enabled_since(&pool).await.is_empty());
        stamp_enabled(&pool, "librarian", true).await;
        let first = enabled_since(&pool).await["librarian"];
        stamp_enabled(&pool, "librarian", true).await;
        assert_eq!(
            enabled_since(&pool).await["librarian"],
            first,
            "stamped once"
        );
        stamp_enabled(&pool, "librarian", false).await;
        assert!(!enabled_since(&pool).await.contains_key("librarian"));
        stamp_enabled(&pool, "librarian", true).await;
        assert!(
            enabled_since(&pool).await.contains_key("librarian"),
            "a fresh baseline"
        );
    }

    /// R5: a database created by the first v64 build has the older table
    /// shapes. `apply_schema` must bring them forward, or `load_all` and
    /// `mark_sent` fail silently.
    /// A read with unchanged switches performs ZERO writes. Counted on a single
    /// connection with SQLite's own `total_changes()`.
    #[tokio::test]
    async fn syncing_unchanged_switches_writes_nothing() {
        let pool = pool().await;
        let changes = |pool: Pool<Sqlite>| async move {
            sqlx::query_scalar::<_, i64>("SELECT total_changes()")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let desired = [("librarian", true), ("council", false), ("concierge", true)];
        assert_eq!(sync_enabled(&pool, &desired).await, 2, "two newly on");
        let after_first = changes(pool.clone()).await;

        for _ in 0..5 {
            assert_eq!(sync_enabled(&pool, &desired).await, 0);
        }
        assert_eq!(
            changes(pool.clone()).await,
            after_first,
            "no row was touched"
        );

        // A real change writes exactly that change.
        let flipped = [
            ("librarian", false),
            ("council", false),
            ("concierge", true),
        ];
        assert_eq!(sync_enabled(&pool, &flipped).await, 1);
        assert!(!enabled_since(&pool).await.contains_key("librarian"));
    }

    #[tokio::test]
    async fn an_older_table_shape_is_brought_forward_and_then_works() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE agent_health (
                agent_id TEXT PRIMARY KEY NOT NULL, last_attempt_at TEXT, last_success_at TEXT,
                last_idle_at TEXT, last_artifact TEXT, last_error_class TEXT, last_error_at TEXT,
                failing_since TEXT, consecutive_failures INTEGER NOT NULL DEFAULT 0,
                paused_at TEXT, paused_reason TEXT, updated_at TEXT NOT NULL)",
            "CREATE TABLE agent_health_notice (
                id INTEGER PRIMARY KEY CHECK (id = 1), signature TEXT NOT NULL,
                sent_on TEXT NOT NULL, sent_at TEXT NOT NULL)",
        ] {
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        // The old shape cannot record a check or hold a pending notice.
        record(&pool, "playbook", Outcome::NothingDue).await;
        assert!(
            load_all(&pool).await.is_empty(),
            "the old shape drops the write"
        );

        apply_schema(&pool).await.unwrap();
        apply_schema(&pool).await.unwrap(); // idempotent

        record(&pool, "playbook", Outcome::NothingDue).await;
        assert!(load_all(&pool).await["playbook"].last_checked_at.is_some());
        let n = one_notice();
        assert!(mark_sent(&pool, &n, "2026-11-24").await);
        assert!(pending_notice(&pool).await.is_some());
    }

    #[tokio::test]
    async fn a_mark_that_cannot_persist_says_so() {
        let pool = pool().await;
        sqlx::query("DROP TABLE agent_health_notice")
            .execute(&pool)
            .await
            .unwrap();
        assert!(!mark_sent(&pool, &one_notice(), "2026-11-24").await);
    }

    /// R8: a re-surfaced notice is rebuilt from the CURRENT state. An agent that
    /// recovered since is gone from it, and from what a client fetches on launch.
    #[tokio::test]
    async fn a_resurfaced_notice_drops_an_agent_that_recovered() {
        let pool = pool().await;
        let council = notice_item(
            "council",
            "Council",
            &view_with(HealthState::Failing, Some("refused: over budget"), 3),
        )
        .unwrap();
        let strix = notice_item(
            "strix",
            "Guard",
            &view_with(HealthState::Failing, Some("the scan did not finish"), 2),
        )
        .unwrap();
        let both = build_notice(vec![council.clone(), strix]).unwrap();
        assert!(mark_sent(&pool, &both, "2026-11-24").await);
        assert!(pending_notice(&pool).await.unwrap().body.contains("Guard"));

        // The Guard recovers; the owner never opened the app.
        let only_council = build_notice(vec![council]).unwrap();
        let action = plan_tick(&pool, Some(only_council), 9, "2026-11-25").await;
        let TickAction::Resurface(p) = action else {
            panic!("expected a re-surface, got {action:?}");
        };
        assert_eq!(p.title, "Council stopped working");
        assert!(!p.body.contains("Guard"), "{}", p.body);
        let stored = pending_notice(&pool).await.unwrap();
        assert!(
            !stored.body.contains("Guard"),
            "the launch fetch must not name it either"
        );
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
