//! Optional process-shared spend authorization for benchmark/evaluation runs.
//!
//! Unlike the session ledger, this database is deliberately shared by every
//! task subprocess. A SQLite `BEGIN IMMEDIATE` transaction serializes holds,
//! retry extensions, and settlement across those processes. Configuration is
//! frozen per aggregate scope; changing a ceiling while the scope is active is
//! an operational error.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use thiserror::Error;

pub const DB_ENV: &str = "PERMAGENT_SPEND_GOVERNOR_DB";
pub const SCOPE_ENV: &str = "PERMAGENT_SPEND_SCOPE";
pub const RUN_ID_ENV: &str = "PERMAGENT_SPEND_RUN_ID";
pub const RUN_CEILING_ENV: &str = "PERMAGENT_SPEND_RUN_CEILING_USD";
pub const AGGREGATE_CEILING_ENV: &str = "PERMAGENT_SPEND_AGGREGATE_CEILING_USD";
pub const PROVIDER_CEILINGS_ENV: &str = "PERMAGENT_SPEND_PROVIDER_CEILINGS_JSON";

const INITIALIZE_BUSY_RETRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);
const INITIALIZE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);
/// Per-connection SQLite busy wait for ordinary hold/settle operations.
const OPERATION_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Total window over which a hold/settle/stop operation keeps retrying
/// transient SQLITE_BUSY/LOCKED. Only after this window is a busy error
/// surfaced, and callers must still never latch it as a terminal run stop.
const OPERATION_BUSY_RETRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(300);
/// How long a dispatch-time reserve/extend waits for OUTSTANDING HOLDS to
/// settle when only those holds (not settled spend) block it. Holds are
/// worst-case reservations; they shrink to actual cost as in-flight calls
/// finish, so this is a transient condition, never a terminal stop.
const HOLD_WAIT_WINDOW: std::time::Duration = std::time::Duration::from_secs(180);
/// A live `held` row not touched (reserve/extend) for this long belongs to a
/// call that cannot still be in flight (crashed or killed owner, or a task
/// that ended without finalizing). It is expired so it stops consuming the
/// ceiling. An `unknown` row is never expired: it records a possibly-billed
/// call. A late settlement can still revive an expired row.
const HOLD_LEASE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendGovernorConfig {
    pub db_path: PathBuf,
    pub scope_id: String,
    pub run_id: String,
    pub run_ceiling_usd: Option<f64>,
    pub aggregate_ceiling_usd: Option<f64>,
    /// Provider-keyed ceilings. Lookup keys are normalized through the same
    /// canonical provider aliases used by model pricing, while invocation and
    /// ledger provider strings remain unchanged. If this is the only ceiling
    /// class configured, calls for unlisted providers fail closed.
    pub provider_ceilings_usd: BTreeMap<String, f64>,
}

#[derive(Debug, Error)]
pub enum SpendGovernorError {
    #[error("shared spend governor is configured but invalid: {0}")]
    Invalid(String),
    #[error("shared spend governor operational stop: {0}")]
    Stop(String),
    #[error("shared spend governor storage error: {0}")]
    Storage(#[from] rusqlite::Error),
    /// Settled spend plus this request fits the ceiling, but outstanding
    /// worst-case holds of in-flight calls do not leave room yet. Transient:
    /// the single request is refused (after a bounded wait on dispatch paths)
    /// and it must NEVER be latched as a terminal run stop.
    #[error("shared spend governor holds pending (no room until in-flight calls settle): {0}")]
    HoldsPending(String),
    /// This one request's hold alone is larger than a whole ceiling, so it can
    /// never be served — but nothing was spent. Refuse this call only; never
    /// latch a run stop. (r44-parity-c, 2026-10-31: a reviewer escalation to a
    /// $50/M-output model held $1.77 against a $1.50 run ceiling after $0.06 of
    /// real spend and terminally stopped the run.)
    #[error("shared spend governor refused an oversized request: {0}")]
    RequestExceedsCeiling(String),
    /// A dispatch inside [`optional_call`] would exceed a ceiling. Nothing was
    /// spent; refuse this call only and never latch a run stop.
    #[error("shared spend governor refused an optional call (this call only; the run is not stopped): {0}")]
    OptionalCallRefused(String),
}

impl SpendGovernorError {
    /// Refuses only the current request; never a terminal run stop.
    pub fn is_request_only_refusal(&self) -> bool {
        matches!(
            self,
            Self::HoldsPending(_) | Self::RequestExceedsCeiling(_) | Self::OptionalCallRefused(_)
        )
    }
}

tokio::task_local! {
    /// Set by [`optional_call`] for the provider calls it wraps.
    static OPTIONAL_CALL: ();
}

/// Marks a governor refusal of an optional call in the error text the refusal
/// travels as, so the caller can treat that call's model as unservable (see
/// [`is_optional_call_refusal`]).
pub const OPTIONAL_CALL_REFUSED_MARKER: &str = "SPEND_GOVERNOR_OPTIONAL_CALL_REFUSED:";

/// Run `call` as a call the run can do without (the independent review
/// gate's reviewer). A ceiling refusal of a dispatch reservation or retry
/// extension it makes refuses that call only
/// ([`SpendGovernorError::OptionalCallRefused`]) instead of latching the run's
/// terminal stop. Ceilings are enforced exactly as before: the refused call is
/// never made.
///
/// Why (r54, 2026-11-11): each Opus review escalation held ~$0.75 against the
/// $1.50 Anthropic ceiling and settled at ~$0.09. After $0.75 of settled
/// reviews the next review's hold did not fit, and that refusal was latched as
/// the run's terminal stop, so the worker's DeepSeek calls were refused too and
/// the arm ended after 20 of 30 tasks with $2.55 of its $4 unspent. A refused
/// reviewer is just unservable: the review ladder skips it and withholds a
/// change no reviewer approved.
pub fn optional_call<F: std::future::Future>(
    call: F,
) -> impl std::future::Future<Output = F::Output> {
    OPTIONAL_CALL.scope((), call)
}

/// Whether the current task is running inside [`optional_call`].
pub fn in_optional_call() -> bool {
    OPTIONAL_CALL.try_with(|_| ()).is_ok()
}

/// Whether `text` (a failed call's error text) is a governor refusal of an
/// optional call: the call was not made and the run was not stopped.
pub fn is_optional_call_refusal(text: &str) -> bool {
    text.contains(OPTIONAL_CALL_REFUSED_MARKER)
}

/// What a refused reservation or retry extension does to the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Library probe: no wait for holds, a holds-only refusal is a plain
    /// `Stop`, and nothing is latched.
    Probe,
    /// A dispatch the run needs: wait for holds; a ceiling `Stop` is latched
    /// as the run's terminal stop in the transaction that observed it.
    StopsRun,
    /// A dispatch inside [`optional_call`]: wait for holds like any dispatch,
    /// but a ceiling `Stop` becomes `OptionalCallRefused` and nothing is
    /// latched.
    RefusesCallOnly,
}

impl Refusal {
    /// The dispatch mode of the calling task. Async callers must read it on
    /// their own task: the blocking pool cannot see the task-local.
    fn for_dispatch() -> Self {
        if in_optional_call() {
            Self::RefusesCallOnly
        } else {
            Self::StopsRun
        }
    }

    fn is_dispatch(self) -> bool {
        self != Self::Probe
    }

    fn stops_run(self) -> bool {
        self == Self::StopsRun
    }

    /// An optional call's ceiling `Stop` refuses that call only.
    fn for_this_call(self, error: SpendGovernorError) -> SpendGovernorError {
        match error {
            SpendGovernorError::Stop(reason) if self == Self::RefusesCallOnly => {
                SpendGovernorError::OptionalCallRefused(reason)
            }
            other => other,
        }
    }
}

/// Whether `provider` may be chosen for a paid call under this process's
/// configured provider ceilings: true when no provider-ceiling map is set,
/// else only for providers the map names. Lets routing (e.g. reviewer
/// escalation) skip providers a run never budgeted for.
pub fn provider_is_budgeted(provider: &str) -> bool {
    let ceilings = env_visible()
        .then(|| std::env::var(PROVIDER_CEILINGS_ENV).ok())
        .flatten();
    provider_is_budgeted_with(ceilings.as_deref(), provider)
}

/// Whether this process's governor reads the `PERMAGENT_SPEND_*` variables.
/// Always in the binary and in integration tests; in unit tests only inside an
/// [`EnvScopeForTest`].
fn env_visible() -> bool {
    #[cfg(test)]
    {
        ENV_SCOPE_FOR_TEST.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}

#[cfg(test)]
thread_local! {
    static ENV_SCOPE_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test-only: let the governor on THIS thread read the `PERMAGENT_SPEND_*`
/// variables (set under `env_lock`) until the guard drops. Outside such a
/// scope a unit test's governor is off, as with the variables unset.
///
/// Why: the variables are process-wide, and `env_lock` only serializes the
/// tests that take it. Every other test running at the same time opened the
/// configuring test's governor through the production seams (each provider
/// retry loop, reservation, settlement and audit stop reads it from the
/// environment), so it held against that run's cap, settled into it, or
/// terminally stopped it, and was itself refused by it. Seen 2026-11-09 on
/// the Mac mini: `transport_rejections_release_durable_holds_...`'s refused
/// retry stopped `shared_governor_paid_settlement_consumes_cap_...`'s run
/// ("provider retry authorization refused after 2 physical attempt(s)") and
/// then failed its own settlement ("settlement has no matching live shared
/// hold"); another paid fixture's hold filled the same run's cap ("held
/// $0.3729, requested $0.3729").
///
/// Thread-local, like `acceptance_landing::ModeGuard`: use it in a
/// current-thread runtime test, whose spawned tasks run on the same thread.
#[cfg(test)]
#[must_use = "the governor stops reading the environment when the guard is dropped"]
pub(crate) struct EnvScopeForTest(bool);

#[cfg(test)]
impl EnvScopeForTest {
    pub(crate) fn enter() -> Self {
        Self(ENV_SCOPE_FOR_TEST.with(|scope| scope.replace(true)))
    }
}

#[cfg(test)]
impl Drop for EnvScopeForTest {
    fn drop(&mut self) {
        let _ = ENV_SCOPE_FOR_TEST.try_with(|scope| scope.set(self.0));
    }
}

pub fn provider_is_budgeted_with(ceilings_json: Option<&str>, provider: &str) -> bool {
    let Some(json) = ceilings_json.map(str::trim).filter(|j| !j.is_empty()) else {
        return true;
    };
    let Ok(map) = serde_json::from_str::<BTreeMap<String, f64>>(json) else {
        return true;
    };
    if map.is_empty() {
        return true;
    }
    let Ok(identity) = normalize_provider_identity(provider) else {
        return false;
    };
    map.keys()
        .any(|k| normalize_provider_identity(k).is_ok_and(|n| n == identity))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GovernorState {
    Held,
    Settled,
    Unknown,
    Released,
}

impl GovernorState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::Settled => "settled",
            Self::Unknown => "unknown",
            Self::Released => "released",
        }
    }
}

impl SpendGovernorConfig {
    /// `Ok(None)` means default-off. Once any governor variable is present,
    /// missing or malformed companion values are an error (fail closed).
    pub fn from_env() -> Result<Option<Self>, SpendGovernorError> {
        let names = [
            DB_ENV,
            SCOPE_ENV,
            RUN_ID_ENV,
            RUN_CEILING_ENV,
            AGGREGATE_CEILING_ENV,
            PROVIDER_CEILINGS_ENV,
        ];
        if !env_visible() || !names.iter().any(|name| std::env::var_os(name).is_some()) {
            return Ok(None);
        }
        Self::from_values(
            std::env::var(DB_ENV).ok(),
            std::env::var(SCOPE_ENV).ok(),
            std::env::var(RUN_ID_ENV).ok(),
            std::env::var(RUN_CEILING_ENV).ok(),
            std::env::var(AGGREGATE_CEILING_ENV).ok(),
            std::env::var(PROVIDER_CEILINGS_ENV).ok(),
        )
    }

    fn from_values(
        db: Option<String>,
        scope: Option<String>,
        run: Option<String>,
        run_limit: Option<String>,
        aggregate_limit: Option<String>,
        provider_limits: Option<String>,
    ) -> Result<Option<Self>, SpendGovernorError> {
        if [
            &db,
            &scope,
            &run,
            &run_limit,
            &aggregate_limit,
            &provider_limits,
        ]
        .iter()
        .all(|value| value.is_none())
        {
            return Ok(None);
        }
        let required = |value: Option<String>, key: &str| {
            value
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| SpendGovernorError::Invalid(format!("{key} is required")))
        };
        let mut config = Self {
            db_path: PathBuf::from(required(db, DB_ENV)?),
            scope_id: required(scope, SCOPE_ENV)?,
            run_id: required(run, RUN_ID_ENV)?,
            run_ceiling_usd: parse_limit_value(run_limit, RUN_CEILING_ENV)?,
            aggregate_ceiling_usd: parse_limit_value(aggregate_limit, AGGREGATE_CEILING_ENV)?,
            provider_ceilings_usd: match provider_limits {
                Some(value) => serde_json::from_str(&value).map_err(|error| {
                    SpendGovernorError::Invalid(format!("{PROVIDER_CEILINGS_ENV}: {error}"))
                })?,
                None => BTreeMap::new(),
            },
        };
        config.validate()?;
        config.provider_ceilings_usd = normalize_provider_ceilings(&config.provider_ceilings_usd)?;
        Ok(Some(config))
    }

    pub fn validate(&self) -> Result<(), SpendGovernorError> {
        if self.db_path.as_os_str().is_empty()
            || self.scope_id.trim().is_empty()
            || self.run_id.trim().is_empty()
        {
            return Err(SpendGovernorError::Invalid(
                "database path, scope id, and run id must be non-empty".into(),
            ));
        }
        if !self.db_path.is_absolute() || self.db_path == *":memory:" {
            return Err(SpendGovernorError::Invalid(
                "database path must be an absolute persistent filesystem path".into(),
            ));
        }
        if self.run_ceiling_usd.is_none()
            && self.aggregate_ceiling_usd.is_none()
            && self.provider_ceilings_usd.is_empty()
        {
            return Err(SpendGovernorError::Invalid(
                "at least one run, aggregate, or provider ceiling is required".into(),
            ));
        }
        for (name, value) in [
            ("run ceiling", self.run_ceiling_usd),
            ("aggregate ceiling", self.aggregate_ceiling_usd),
        ] {
            if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                return Err(SpendGovernorError::Invalid(format!(
                    "{name} must be finite and non-negative"
                )));
            }
        }
        for (provider, limit) in &self.provider_ceilings_usd {
            if provider.trim().is_empty() || !limit.is_finite() || *limit < 0.0 {
                return Err(SpendGovernorError::Invalid(
                    "provider ceilings require non-empty names and finite non-negative values"
                        .into(),
                ));
            }
        }
        normalize_provider_ceilings(&self.provider_ceilings_usd)?;
        Ok(())
    }
}

/// Normalize only the provider identity used for ceiling lookup. The
/// canonical name builder contains explicit aliases between Goose provider
/// ids and the corresponding model/billing identities; it is deliberately
/// not applied to invocation rows, routing, or logs.
fn normalize_provider_identity(provider: &str) -> Result<String, SpendGovernorError> {
    let trimmed = provider.trim();
    if trimmed.is_empty() {
        return Err(SpendGovernorError::Invalid(
            "provider ceiling identity cannot be empty".into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    Ok(crate::providers::canonical::map_provider_name(&lower).to_ascii_lowercase())
}

fn normalize_provider_ceilings(
    ceilings: &BTreeMap<String, f64>,
) -> Result<BTreeMap<String, f64>, SpendGovernorError> {
    let mut normalized = BTreeMap::new();
    for (provider, ceiling) in ceilings {
        let identity = normalize_provider_identity(provider)?;
        if normalized.insert(identity.clone(), *ceiling).is_some() {
            return Err(SpendGovernorError::Invalid(format!(
                "provider ceiling keys collide after identity normalization at {identity:?}"
            )));
        }
    }
    Ok(normalized)
}

fn parse_limit_value(raw: Option<String>, key: &str) -> Result<Option<f64>, SpendGovernorError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let value: f64 = raw
        .parse()
        .map_err(|_| SpendGovernorError::Invalid(format!("{key} is not a number")))?;
    if !value.is_finite() || value < 0.0 {
        return Err(SpendGovernorError::Invalid(format!(
            "{key} must be finite and non-negative"
        )));
    }
    Ok(Some(value))
}

#[derive(Debug, Clone)]
pub struct SpendGovernor {
    config: SpendGovernorConfig,
    busy_timeout: std::time::Duration,
    busy_retry_window: std::time::Duration,
    hold_wait_window: std::time::Duration,
    hold_lease: std::time::Duration,
    /// Set (only on the clone an async wrapper runs on the blocking pool) when
    /// the awaiting future was dropped: stop waiting, release a new hold.
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl SpendGovernor {
    pub fn new(mut config: SpendGovernorConfig) -> Result<Self, SpendGovernorError> {
        config.validate()?;
        config.provider_ceilings_usd = normalize_provider_ceilings(&config.provider_ceilings_usd)?;
        if let Some(parent) = config
            .db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                SpendGovernorError::Invalid(format!("cannot create database directory: {e}"))
            })?;
        }
        let governor = Self {
            config,
            busy_timeout: OPERATION_BUSY_TIMEOUT,
            busy_retry_window: OPERATION_BUSY_RETRY_WINDOW,
            hold_wait_window: HOLD_WAIT_WINDOW,
            hold_lease: HOLD_LEASE,
            cancel: None,
        };
        governor.initialize_with_retry()?;
        Ok(governor)
    }

    fn open(&self) -> Result<Connection, SpendGovernorError> {
        let connection = Connection::open(&self.config.db_path)?;
        connection.busy_timeout(self.busy_timeout)?;
        // `synchronous` is connection-local, so set it for every connection;
        // WAL mode itself persists and is configured only during initialization.
        connection.execute_batch("PRAGMA synchronous=FULL;")?;
        Ok(connection)
    }

    /// Run one governor operation, retrying transient SQLite busy/locked
    /// errors with bounded exponential backoff. Every operation is a single
    /// atomic transaction (or an idempotent statement), so a busy failure
    /// means nothing was committed and a retry is safe. A non-busy error, or a
    /// busy error that outlives the retry window, is returned unchanged.
    fn retry_busy<T>(
        &self,
        mut operation: impl FnMut() -> Result<T, SpendGovernorError>,
    ) -> Result<T, SpendGovernorError> {
        let started = std::time::Instant::now();
        let mut delay = std::time::Duration::from_millis(50);
        loop {
            match operation() {
                Err(SpendGovernorError::Storage(error))
                    if is_sqlite_busy(&error) && started.elapsed() < self.busy_retry_window =>
                {
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(std::time::Duration::from_secs(2));
                }
                result => return result,
            }
        }
    }

    /// Initialize WAL and the durable schema with bounded retries for
    /// transient SQLite lock contention. Separate evaluator processes can all
    /// arrive on a new database at once; one process may briefly hold the
    /// schema/WAL lock while the others set up the same idempotent schema.
    /// Non-lock errors and an exhausted retry window remain fail-closed.
    fn initialize_with_retry(&self) -> Result<(), SpendGovernorError> {
        let started = std::time::Instant::now();
        let mut delay = std::time::Duration::from_millis(20);
        loop {
            let result = (|| {
                let mut connection = Connection::open(&self.config.db_path)?;
                connection.busy_timeout(INITIALIZE_BUSY_TIMEOUT)?;
                connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
                self.initialize(&mut connection)
            })();
            match result {
                Err(SpendGovernorError::Storage(error)) if is_sqlite_busy(&error) => {
                    if started.elapsed() >= INITIALIZE_BUSY_RETRY_WINDOW {
                        return Err(SpendGovernorError::Storage(error));
                    }
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(std::time::Duration::from_millis(200));
                }
                result => return result,
            }
        }
    }

    fn initialize(&self, connection: &mut Connection) -> Result<(), SpendGovernorError> {
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS spend_governor_scopes (
                 scope_id TEXT PRIMARY KEY,
                 aggregate_ceiling REAL,
                 provider_ceilings_json TEXT NOT NULL,
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS spend_governor_runs (
                 scope_id TEXT NOT NULL,
                 run_id TEXT NOT NULL,
                 run_ceiling REAL,
                 created_at TEXT NOT NULL,
                 PRIMARY KEY(scope_id, run_id),
                 FOREIGN KEY(scope_id) REFERENCES spend_governor_scopes(scope_id)
             );
             CREATE TABLE IF NOT EXISTS spend_governor_invocations (
                 invocation_id TEXT PRIMARY KEY,
                 scope_id TEXT NOT NULL,
                 run_id TEXT NOT NULL,
                 provider TEXT NOT NULL,
                 provider_identity TEXT NOT NULL DEFAULT '',
                 model TEXT NOT NULL,
                 held_usd REAL NOT NULL,
                 per_attempt_usd REAL NOT NULL,
                 settled_usd REAL,
                 state TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 FOREIGN KEY(scope_id) REFERENCES spend_governor_scopes(scope_id)
             );
             CREATE TABLE IF NOT EXISTS spend_governor_run_stops (
                 scope_id TEXT NOT NULL,
                 run_id TEXT NOT NULL,
                 reason TEXT NOT NULL,
                 stopped_at TEXT NOT NULL,
                 PRIMARY KEY(scope_id, run_id),
                 FOREIGN KEY(scope_id) REFERENCES spend_governor_scopes(scope_id)
             );
             CREATE INDEX IF NOT EXISTS spend_governor_scope_run
                 ON spend_governor_invocations(scope_id, run_id, state);
             ",
        )?;
        let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let has_provider_identity = {
            let mut statement =
                migration.prepare("PRAGMA table_info(spend_governor_invocations)")?;
            let columns = statement.query_map([], |row| row.get::<_, String>(1))?;
            columns
                .collect::<Result<Vec<_>, _>>()?
                .iter()
                .any(|column| column == "provider_identity")
        };
        if !has_provider_identity {
            migration.execute_batch(
                "ALTER TABLE spend_governor_invocations
                 ADD COLUMN provider_identity TEXT NOT NULL DEFAULT '';",
            )?;
        }
        migration.execute_batch(
            "CREATE INDEX IF NOT EXISTS spend_governor_provider_identity
             ON spend_governor_invocations(scope_id, provider_identity, state);",
        )?;
        let missing_provider_ids: Vec<(String, String)> = {
            let mut statement = migration.prepare(
                "SELECT invocation_id,provider FROM spend_governor_invocations
                 WHERE provider_identity=''",
            )?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for (invocation_id, provider) in missing_provider_ids {
            let identity = normalize_provider_identity(&provider)?;
            migration.execute(
                "UPDATE spend_governor_invocations SET provider_identity=?1
                 WHERE invocation_id=?2 AND provider_identity=''",
                params![identity, invocation_id],
            )?;
        }
        migration.commit()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let provider_json = serde_json::to_string(&self.config.provider_ceilings_usd)
            .map_err(|e| SpendGovernorError::Invalid(e.to_string()))?;
        let existing: Option<(Option<f64>, String)> = tx
            .query_row(
                "SELECT aggregate_ceiling, provider_ceilings_json
                 FROM spend_governor_scopes WHERE scope_id = ?1",
                [&self.config.scope_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match existing {
            Some((aggregate, providers))
                if aggregate == self.config.aggregate_ceiling_usd && providers == provider_json => {
            }
            Some(_) => {
                return Err(SpendGovernorError::Invalid(format!(
                    "scope {:?} already has different immutable aggregate/provider ceilings",
                    self.config.scope_id
                )));
            }
            None => {
                tx.execute(
                    "INSERT INTO spend_governor_scopes
                     (scope_id, aggregate_ceiling, provider_ceilings_json, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        self.config.scope_id,
                        self.config.aggregate_ceiling_usd,
                        provider_json,
                        chrono::Utc::now().to_rfc3339()
                    ],
                )?;
            }
        }
        let existing_run: Option<Option<f64>> = tx
            .query_row(
                "SELECT run_ceiling FROM spend_governor_runs WHERE scope_id=?1 AND run_id=?2",
                params![self.config.scope_id, self.config.run_id],
                |row| row.get(0),
            )
            .optional()?;
        match existing_run {
            Some(run) if run == self.config.run_ceiling_usd => {}
            Some(_) => {
                return Err(SpendGovernorError::Invalid(format!(
                    "run {:?} already has a different immutable ceiling",
                    self.config.run_id
                )));
            }
            None => {
                tx.execute(
                    "INSERT INTO spend_governor_runs(scope_id,run_id,run_ceiling,created_at) VALUES (?1,?2,?3,?4)",
                    params![self.config.scope_id,self.config.run_id,self.config.run_ceiling_usd,chrono::Utc::now().to_rfc3339()],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn spent_and_held(
        &self,
        tx: &rusqlite::Transaction<'_>,
        where_sql: &str,
        value: &str,
    ) -> Result<(f64, f64), SpendGovernorError> {
        let sql = format!(
            "SELECT COALESCE(SUM(CASE WHEN state='settled' THEN settled_usd ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN state IN ('held','unknown') THEN held_usd ELSE 0 END),0)
             FROM spend_governor_invocations WHERE scope_id=?1 AND {where_sql}=?2"
        );
        Ok(
            tx.query_row(&sql, params![self.config.scope_id, value], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?,
        )
    }

    fn ensure_run_active_in_transaction(
        &self,
        tx: &rusqlite::Transaction<'_>,
    ) -> Result<(), SpendGovernorError> {
        let stopped: Option<String> = tx
            .query_row(
                "SELECT reason FROM spend_governor_run_stops WHERE scope_id=?1 AND run_id=?2",
                params![self.config.scope_id, self.config.run_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(reason) = stopped {
            return Err(SpendGovernorError::Stop(format!(
                "run is terminally stopped: {reason}"
            )));
        }
        Ok(())
    }

    /// Permanently stop new authorizations for this run. The first reason is
    /// durable and immutable; later stop signals cannot overwrite it. Existing
    /// reservations remain settleable so observed cost is never discarded.
    pub fn stop_run(&self, reason: &str) -> Result<(), SpendGovernorError> {
        if reason.trim().is_empty() {
            return Err(SpendGovernorError::Invalid(
                "run stop requires a non-empty reason".into(),
            ));
        }
        self.retry_busy(|| {
            let mut connection = self.open()?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            self.latch_run_stop_in_transaction(&tx, reason.trim())?;
            tx.commit()?;
            Ok(())
        })
    }

    fn latch_run_stop_in_transaction(
        &self,
        tx: &rusqlite::Transaction<'_>,
        reason: &str,
    ) -> Result<(), SpendGovernorError> {
        tx.execute(
            "INSERT INTO spend_governor_run_stops(scope_id,run_id,reason,stopped_at)
             VALUES (?1,?2,?3,?4) ON CONFLICT(scope_id,run_id) DO NOTHING",
            params![
                self.config.scope_id,
                self.config.run_id,
                reason,
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    fn persist_retry_stop_and_return(
        &self,
        tx: rusqlite::Transaction<'_>,
        error: SpendGovernorError,
    ) -> Result<(), SpendGovernorError> {
        let reason = format!("provider retry extension refused: {error}");
        self.latch_run_stop_in_transaction(&tx, &reason)?;
        tx.commit()?;
        Err(error)
    }

    /// Refuse any later dispatch in this run once a typed operational stop
    /// has been latched, even if the next planned call is free or below caps.
    pub fn ensure_run_active(&self) -> Result<(), SpendGovernorError> {
        self.retry_busy(|| self.ensure_run_active_once())
    }

    fn ensure_run_active_once(&self) -> Result<(), SpendGovernorError> {
        let connection = self.open()?;
        let stopped: Option<String> = connection
            .query_row(
                "SELECT reason FROM spend_governor_run_stops WHERE scope_id=?1 AND run_id=?2",
                params![self.config.scope_id, self.config.run_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(reason) = stopped {
            return Err(SpendGovernorError::Stop(format!(
                "run is terminally stopped: {reason}"
            )));
        }
        Ok(())
    }

    /// Capacity check. A request that would exceed a ceiling on SETTLED spend
    /// alone is a genuine `Stop`. One that fits settled spend but not the
    /// outstanding holds is `HoldsPending` (transient). `own_hold` is the
    /// requesting invocation's own live hold (extensions): it can never settle
    /// before the call it belongs to, so it counts as committed, not waitable. A genuine overflow in
    /// any scope wins over a holds-only overflow in another.
    fn ensure_capacity(
        &self,
        tx: &rusqlite::Transaction<'_>,
        run_id: &str,
        provider: &str,
        additional: f64,
        own_hold: f64,
    ) -> Result<(), SpendGovernorError> {
        let mut pending: Option<SpendGovernorError> = None;
        let mut check = |name: &str, spent: f64, held: f64, add: f64, limit: f64| {
            let total = spent + held + add;
            let message = format!(
                "{name} ceiling ${limit:.4} would be exceeded (settled ${spent:.4}, held ${held:.4}, requested ${add:.4})"
            );
            // A fresh request (no hold of its own yet) larger than the whole
            // ceiling; retry extensions keep their latching semantics.
            if total.is_finite() && own_hold == 0.0 && add > limit + f64::EPSILON {
                Err(SpendGovernorError::RequestExceedsCeiling(message))
            } else if !total.is_finite() || spent + own_hold + add > limit + f64::EPSILON {
                Err(SpendGovernorError::Stop(message))
            } else {
                if total > limit + f64::EPSILON && pending.is_none() {
                    pending = Some(SpendGovernorError::HoldsPending(message));
                }
                Ok(())
            }
        };
        let run_limit: Option<f64> = tx.query_row(
            "SELECT run_ceiling FROM spend_governor_runs WHERE scope_id=?1 AND run_id=?2",
            params![self.config.scope_id, run_id],
            |r| r.get(0),
        )?;
        if let Some(limit) = run_limit {
            let (spent, held) = self.spent_and_held(tx, "run_id", run_id)?;
            check("run", spent, held, additional, limit)?;
        }
        if let Some(limit) = self.config.aggregate_ceiling_usd {
            let (spent, held) = self.spent_and_held(tx, "scope_id", &self.config.scope_id)?;
            check("aggregate", spent, held, additional, limit)?;
        }
        if !self.config.provider_ceilings_usd.is_empty() {
            let identity = normalize_provider_identity(provider)?;
            match self.config.provider_ceilings_usd.get(&identity) {
                Some(limit) => {
                    let (spent, held) = self.spent_and_held(tx, "provider_identity", &identity)?;
                    check("provider", spent, held, additional, *limit)?;
                }
                None if self.config.run_ceiling_usd.is_none()
                    && self.config.aggregate_ceiling_usd.is_none() =>
                {
                    return Err(SpendGovernorError::Stop(format!(
                        "provider {provider:?} has no configured provider ceiling; provider ceilings are the only active scope"
                    )));
                }
                None => {}
            }
        }
        match pending {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// `ensure_capacity`, but a holds-only refusal first expires leaked holds
    /// (lease elapsed, see `HOLD_LEASE`) and re-checks once.
    fn ensure_capacity_expiring_stale(
        &self,
        tx: &rusqlite::Transaction<'_>,
        run_id: &str,
        provider: &str,
        additional: f64,
        own_hold: f64,
    ) -> Result<(), SpendGovernorError> {
        match self.ensure_capacity(tx, run_id, provider, additional, own_hold) {
            Err(SpendGovernorError::HoldsPending(message)) => {
                let lease = chrono::Duration::from_std(self.hold_lease)
                    .unwrap_or_else(|_| chrono::Duration::hours(1));
                let cutoff = (chrono::Utc::now() - lease).to_rfc3339();
                let expired = tx.execute(
                    "UPDATE spend_governor_invocations SET state='expired', updated_at=?1
                     WHERE scope_id=?2 AND state='held' AND updated_at < ?3",
                    params![
                        chrono::Utc::now().to_rfc3339(),
                        self.config.scope_id,
                        cutoff
                    ],
                )?;
                if expired == 0 {
                    return Err(SpendGovernorError::HoldsPending(message));
                }
                tracing::warn!(
                    expired,
                    "expired leaked shared spend holds older than the lease"
                );
                self.ensure_capacity(tx, run_id, provider, additional, own_hold)
            }
            other => other,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Run a (possibly long-waiting) governor call on tokio's blocking pool so
    /// no async worker thread sleeps (works on current_thread runtimes; no
    /// `block_in_place`). If the awaiting future is dropped, the waiting loop
    /// stops and a hold granted after cancellation is released (`undo_release`
    /// = the invocation id to release). The blocking task itself cannot be
    /// aborted, but it ends within one backoff step (<= 2 s).
    async fn run_blocking<T: Send + 'static>(
        &self,
        undo_release: Option<String>,
        operation: impl FnOnce(&SpendGovernor) -> Result<T, SpendGovernorError> + Send + 'static,
    ) -> Result<T, SpendGovernorError> {
        struct CancelOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>, bool);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                if self.1 {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut guard = CancelOnDrop(flag.clone(), true);
        let mut governor = self.clone();
        governor.cancel = Some(flag);
        let joined = tokio::task::spawn_blocking(move || {
            let result = operation(&governor);
            if result.is_ok() && governor.is_cancelled() {
                if let Some(id) = undo_release {
                    let _ = governor.finalize(&id, GovernorState::Released, None);
                }
            }
            result
        })
        .await;
        guard.1 = false;
        joined.map_err(|error| {
            SpendGovernorError::Invalid(format!("governor blocking task failed: {error}"))
        })?
    }

    /// Async form of [`Self::reserve_for_dispatch`] for async call sites.
    pub async fn reserve_for_dispatch_async(
        &self,
        invocation_id: &str,
        provider: &str,
        model: &str,
        amount_usd: f64,
        attempts: u32,
    ) -> Result<(), SpendGovernorError> {
        let (id, provider, model) = (
            invocation_id.to_string(),
            provider.to_string(),
            model.to_string(),
        );
        let undo = Some(id.clone());
        let refusal = Refusal::for_dispatch();
        self.run_blocking(undo, move |g| {
            g.reserve_inner(&id, &provider, &model, amount_usd, attempts, refusal)
        })
        .await
    }

    /// Async form of [`Self::extend_for_dispatch`].
    pub async fn extend_for_dispatch_async(
        &self,
        invocation_id: &str,
        additional_attempts: u32,
    ) -> Result<(), SpendGovernorError> {
        let id = invocation_id.to_string();
        let refusal = Refusal::for_dispatch();
        self.run_blocking(None, move |g| {
            g.extend_inner(&id, additional_attempts, refusal)
        })
        .await
    }

    /// True when some in-flight (`held`) reservation could still settle and
    /// free headroom, so waiting is worthwhile. `unknown` holds never settle.
    fn has_live_holds(&self, except_invocation: &str) -> Result<bool, SpendGovernorError> {
        let connection = self.open()?;
        let count: i64 = connection.query_row(
            "SELECT COUNT(*) FROM spend_governor_invocations WHERE scope_id=?1 AND state='held' AND invocation_id != ?2",
            params![self.config.scope_id, except_invocation],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    /// Wait (bounded, outside any transaction) for holds-only refusals from
    /// `operation` to clear. Never latches. Returns the final result.
    fn wait_for_holds<T>(
        &self,
        own_invocation: &str,
        mut operation: impl FnMut() -> Result<T, SpendGovernorError>,
    ) -> Result<T, SpendGovernorError> {
        let started = std::time::Instant::now();
        let mut delay = std::time::Duration::from_millis(100);
        loop {
            match operation() {
                Err(SpendGovernorError::HoldsPending(message)) => {
                    let can_wait = !self.is_cancelled()
                        && started.elapsed() < self.hold_wait_window
                        && self
                            .retry_busy(|| self.has_live_holds(own_invocation))
                            .unwrap_or(false);
                    if !can_wait {
                        return Err(SpendGovernorError::HoldsPending(message));
                    }
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(std::time::Duration::from_secs(2));
                }
                result => return result,
            }
        }
    }

    pub fn reserve(
        &self,
        invocation_id: &str,
        provider: &str,
        model: &str,
        amount_usd: f64,
        attempts: u32,
    ) -> Result<(), SpendGovernorError> {
        self.reserve_inner(
            invocation_id,
            provider,
            model,
            amount_usd,
            attempts,
            Refusal::Probe,
        )
    }

    /// Reserve a provider call at the dispatch boundary. A cap refusal is
    /// persisted as the run's terminal stop in the same immediate transaction
    /// that observed the ceiling, so a concurrent cheaper dispatch cannot
    /// slip in before a separate stop write. Inside [`optional_call`] it
    /// refuses that call only.
    pub fn reserve_for_dispatch(
        &self,
        invocation_id: &str,
        provider: &str,
        model: &str,
        amount_usd: f64,
        attempts: u32,
    ) -> Result<(), SpendGovernorError> {
        self.reserve_inner(
            invocation_id,
            provider,
            model,
            amount_usd,
            attempts,
            Refusal::for_dispatch(),
        )
    }

    fn reserve_inner(
        &self,
        invocation_id: &str,
        provider: &str,
        model: &str,
        amount_usd: f64,
        attempts: u32,
        refusal: Refusal,
    ) -> Result<(), SpendGovernorError> {
        let attempt = || {
            self.retry_busy(|| {
                self.reserve_once(
                    invocation_id,
                    provider,
                    model,
                    amount_usd,
                    attempts,
                    refusal,
                )
            })
        };
        if refusal.is_dispatch() {
            // Dispatch: wait for holds to settle; a holds-only refusal is
            // surfaced as non-latching `HoldsPending`.
            self.wait_for_holds(invocation_id, attempt)
        } else {
            // Library probe: no waiting; keep the historical `Stop` refusal.
            attempt().map_err(holds_pending_as_stop)
        }
    }

    fn reserve_once(
        &self,
        invocation_id: &str,
        provider: &str,
        model: &str,
        amount_usd: f64,
        attempts: u32,
        refusal: Refusal,
    ) -> Result<(), SpendGovernorError> {
        if invocation_id.trim().is_empty()
            || provider.trim().is_empty()
            || model.trim().is_empty()
            || !amount_usd.is_finite()
            || amount_usd <= 0.0
            || attempts == 0
        {
            return Err(SpendGovernorError::Invalid(
                "reservation identity and positive finite bound are required".into(),
            ));
        }
        let mut connection = self.open()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.ensure_run_active_in_transaction(&tx)?;
        let expected_per_attempt = amount_usd / f64::from(attempts);
        let existing: Option<(String, String, String, String, f64, f64, String)> = tx.query_row(
            "SELECT scope_id, run_id, provider, model, held_usd, per_attempt_usd, state FROM spend_governor_invocations WHERE invocation_id=?1",
            [invocation_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
        ).optional()?;
        if let Some((scope, run, old_provider, old_model, held, per_attempt, state)) = existing {
            if scope != self.config.scope_id
                || run != self.config.run_id
                || old_provider != provider
                || old_model != model
                || (held - amount_usd).abs() > f64::EPSILON
                || (per_attempt - expected_per_attempt).abs() > f64::EPSILON
                || state != "held"
            {
                return Err(SpendGovernorError::Stop(
                    "invocation id cannot be reused with different or settled spend evidence"
                        .into(),
                ));
            }
            tx.commit()?;
            return Ok(());
        }
        if let Err(error) =
            self.ensure_capacity_expiring_stale(&tx, &self.config.run_id, provider, amount_usd, 0.0)
        {
            // Only a genuine (settled-spend) overflow latches, and only for a
            // call the run needs. A holds-only refusal (`HoldsPending`) is
            // transient and never latched.
            let error = refusal.for_this_call(error);
            if refusal.stops_run() {
                if let SpendGovernorError::Stop(reason) = &error {
                    self.latch_run_stop_in_transaction(&tx, reason)?;
                    tx.commit()?;
                }
            }
            return Err(error);
        }
        tx.execute(
            "INSERT INTO spend_governor_invocations
             (invocation_id,scope_id,run_id,provider,provider_identity,model,held_usd,per_attempt_usd,settled_usd,state,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,NULL,'held',?9)",
            params![invocation_id,self.config.scope_id,self.config.run_id,provider,normalize_provider_identity(provider)?,model,amount_usd,expected_per_attempt,chrono::Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn extend(
        &self,
        invocation_id: &str,
        additional_attempts: u32,
    ) -> Result<(), SpendGovernorError> {
        self.extend_inner(invocation_id, additional_attempts, Refusal::Probe)
    }

    /// Retry authorization variant for a live provider adapter. A ceiling
    /// refusal and the terminal run latch commit atomically. Inside
    /// [`optional_call`] a refusal refuses that call only.
    pub fn extend_for_dispatch(
        &self,
        invocation_id: &str,
        additional_attempts: u32,
    ) -> Result<(), SpendGovernorError> {
        self.extend_inner(invocation_id, additional_attempts, Refusal::for_dispatch())
    }

    fn extend_inner(
        &self,
        invocation_id: &str,
        additional_attempts: u32,
        refusal: Refusal,
    ) -> Result<(), SpendGovernorError> {
        let attempt =
            || self.retry_busy(|| self.extend_once(invocation_id, additional_attempts, refusal));
        if refusal.is_dispatch() {
            self.wait_for_holds(invocation_id, attempt)
        } else {
            attempt().map_err(holds_pending_as_stop)
        }
    }

    fn extend_once(
        &self,
        invocation_id: &str,
        additional_attempts: u32,
        refusal: Refusal,
    ) -> Result<(), SpendGovernorError> {
        if additional_attempts == 0 {
            let error =
                SpendGovernorError::Invalid("retry extension attempts must be positive".into());
            if refusal.stops_run() {
                self.stop_run(&format!("provider retry extension refused: {error}"))?;
            }
            return Err(error);
        }
        let mut connection = self.open()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.ensure_run_active_in_transaction(&tx)?;
        let invocation: Option<(String,String,f64,f64,String)> = tx.query_row(
            "SELECT run_id,provider,held_usd,per_attempt_usd,state FROM spend_governor_invocations WHERE invocation_id=?1 AND scope_id=?2",
            params![invocation_id,self.config.scope_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))
        ).optional()?;
        let Some((run_id, provider, held, per_attempt, state)) = invocation else {
            let error = SpendGovernorError::Stop("retry has no shared spend hold".into());
            if refusal.stops_run() {
                return self.persist_retry_stop_and_return(tx, error);
            }
            return Err(error);
        };
        if run_id != self.config.run_id || state != "held" {
            let error =
                SpendGovernorError::Stop("retry hold is not live in this configured run".into());
            if refusal.stops_run() {
                return self.persist_retry_stop_and_return(tx, error);
            }
            return Err(error);
        }
        let additional_usd = per_attempt * f64::from(additional_attempts);
        if !additional_usd.is_finite() || additional_usd <= 0.0 {
            let error = SpendGovernorError::Invalid("retry extension arithmetic is invalid".into());
            if refusal.stops_run() {
                return self.persist_retry_stop_and_return(tx, error);
            }
            return Err(error);
        }
        if let Err(error) =
            self.ensure_capacity_expiring_stale(&tx, &run_id, &provider, additional_usd, held)
        {
            // Holds-only refusal: dropping `tx` rolls back; nothing is latched.
            let error = refusal.for_this_call(error);
            if refusal.stops_run() && matches!(error, SpendGovernorError::Stop(_)) {
                return self.persist_retry_stop_and_return(tx, error);
            }
            return Err(error);
        }
        tx.execute("UPDATE spend_governor_invocations SET held_usd=?1,updated_at=?2 WHERE invocation_id=?3",
            params![held+additional_usd,chrono::Utc::now().to_rfc3339(),invocation_id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn finalize(
        &self,
        invocation_id: &str,
        state: GovernorState,
        actual_usd: Option<f64>,
    ) -> Result<(), SpendGovernorError> {
        self.retry_busy(|| self.finalize_once(invocation_id, state, actual_usd))
    }

    fn finalize_once(
        &self,
        invocation_id: &str,
        state: GovernorState,
        actual_usd: Option<f64>,
    ) -> Result<(), SpendGovernorError> {
        if state == GovernorState::Held {
            return Err(SpendGovernorError::Invalid(
                "finalization cannot restore a terminal invocation to held".into(),
            ));
        }
        if state == GovernorState::Settled && actual_usd.is_none_or(|v| !v.is_finite() || v < 0.0) {
            return Err(SpendGovernorError::Invalid(
                "settlement requires finite non-negative authoritative cost".into(),
            ));
        }
        if state == GovernorState::Unknown && actual_usd.is_some_and(|v| !v.is_finite() || v < 0.0)
        {
            return Err(SpendGovernorError::Invalid(
                "uncertain settlement evidence must be finite and non-negative".into(),
            ));
        }
        let connection = self.open()?;
        let changed = connection.execute(
            "UPDATE spend_governor_invocations
             SET state=?1,
                 settled_usd=CASE WHEN ?1='settled' THEN ?2 ELSE NULL END,
                 held_usd=CASE WHEN ?1='unknown' AND ?2 IS NOT NULL THEN MAX(held_usd,?2) ELSE held_usd END,
                 updated_at=?3
             WHERE invocation_id=?4 AND scope_id=?5
               AND (state='held' OR (?1='unknown' AND state='unknown')
                    OR (?1 IN ('settled','unknown') AND state='expired'))
               AND (?1 != 'released' OR state='held') AND run_id=?6",
            params![state.as_str(),actual_usd,chrono::Utc::now().to_rfc3339(),invocation_id,self.config.scope_id,self.config.run_id],
        )?;
        if changed == 0 {
            let old: Option<(String, Option<f64>, String)> = connection.query_row(
                "SELECT state,settled_usd,run_id FROM spend_governor_invocations WHERE invocation_id=?1 AND scope_id=?2",
                params![invocation_id,self.config.scope_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
            ).optional()?;
            match old {
                Some((old_state, old_cost, run_id))
                    if run_id == self.config.run_id && old_state == state.as_str() =>
                {
                    if state == GovernorState::Settled {
                        let new_cost = actual_usd.expect("settlement validated");
                        let old_cost = old_cost.unwrap_or(0.0);
                        if (old_cost - new_cost).abs() > f64::EPSILON {
                            connection.execute(
                                "UPDATE spend_governor_invocations
                                 SET settled_usd=MAX(COALESCE(settled_usd,0),?1),
                                     held_usd=MAX(held_usd,MAX(COALESCE(settled_usd,0),?1)),
                                     updated_at=?2
                                 WHERE invocation_id=?3 AND scope_id=?4 AND run_id=?5 AND state='settled'",
                                params![new_cost,chrono::Utc::now().to_rfc3339(),invocation_id,self.config.scope_id,self.config.run_id],
                            )?;
                        }
                    } else if state == GovernorState::Unknown {
                        if let Some(known_cost) = actual_usd {
                            connection.execute(
                                "UPDATE spend_governor_invocations
                                 SET held_usd=MAX(held_usd,?1),updated_at=?2
                                 WHERE invocation_id=?3 AND scope_id=?4 AND run_id=?5 AND state='unknown'",
                                params![known_cost,chrono::Utc::now().to_rfc3339(),invocation_id,self.config.scope_id,self.config.run_id],
                            )?;
                        }
                    }
                }
                _ => {
                    return Err(SpendGovernorError::Stop(
                        "settlement has no matching live shared hold".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn config(&self) -> &SpendGovernorConfig {
        &self.config
    }
}

impl SpendGovernorError {
    /// True for any storage failure (busy, locked, I/O). These describe the
    /// governor's own infrastructure, not a spend decision, so callers must
    /// refuse the single request but never latch a terminal run stop.
    pub fn is_storage(&self) -> bool {
        matches!(self, Self::Storage(_))
    }
}

/// Non-dispatch (probe) callers keep the historical single `Stop` refusal.
fn holds_pending_as_stop(error: SpendGovernorError) -> SpendGovernorError {
    match error {
        SpendGovernorError::HoldsPending(message) => SpendGovernorError::Stop(message),
        other => other,
    }
}

fn is_sqlite_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

pub fn open_from_env() -> Result<Option<SpendGovernor>, SpendGovernorError> {
    SpendGovernorConfig::from_env()?
        .map(SpendGovernor::new)
        .transpose()
}

pub fn stop_run_from_env(reason: &str) -> Result<(), SpendGovernorError> {
    if let Some(governor) = open_from_env()? {
        governor.stop_run(reason)?;
    }
    Ok(())
}

pub fn ensure_run_active_from_env() -> Result<(), SpendGovernorError> {
    if let Some(governor) = open_from_env()? {
        governor.ensure_run_active()?;
    }
    Ok(())
}

pub fn extend_from_env(
    invocation_id: &str,
    additional_attempts: u32,
) -> Result<(), SpendGovernorError> {
    if let Some(governor) = open_from_env()? {
        governor.extend_for_dispatch(invocation_id, additional_attempts)?;
    }
    Ok(())
}

/// Async form of [`extend_from_env`] (waits on the blocking pool).
pub async fn extend_from_env_async(
    invocation_id: &str,
    additional_attempts: u32,
) -> Result<(), SpendGovernorError> {
    if let Some(governor) = open_from_env()? {
        governor
            .extend_for_dispatch_async(invocation_id, additional_attempts)
            .await?;
    }
    Ok(())
}

pub fn finalize_from_env(
    invocation_id: &str,
    state: GovernorState,
    actual_usd: Option<f64>,
) -> Result<(), SpendGovernorError> {
    if let Some(governor) = open_from_env()? {
        governor.finalize(invocation_id, state, actual_usd)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_is_budgeted_only_for_named_providers_when_a_map_is_set() {
        let map = Some(r#"{"custom_deepseek": 10.0, "minimax": 2.0}"#);
        assert!(provider_is_budgeted_with(map, "minimax"));
        assert!(provider_is_budgeted_with(map, "MiniMax"));
        assert!(!provider_is_budgeted_with(map, "anthropic"));
        assert!(provider_is_budgeted_with(None, "anthropic"));
        assert!(provider_is_budgeted_with(Some("  "), "anthropic"));
        assert!(provider_is_budgeted_with(Some("{}"), "anthropic"));
    }

    #[test]
    fn oversized_request_is_a_request_only_refusal() {
        assert!(SpendGovernorError::RequestExceedsCeiling("x".into()).is_request_only_refusal());
        assert!(SpendGovernorError::HoldsPending("x".into()).is_request_only_refusal());
        assert!(SpendGovernorError::OptionalCallRefused("x".into()).is_request_only_refusal());
        assert!(!SpendGovernorError::Stop("x".into()).is_request_only_refusal());
    }
    use std::path::Path;
    use std::process::{Child, Command, ExitStatus};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    const PROCESS_TEST_MODE: &str = "PERMAGENT_GOVERNOR_PROCESS_TEST_MODE";
    const PROCESS_TEST_DB: &str = "PERMAGENT_GOVERNOR_PROCESS_TEST_DB";
    const PROCESS_TEST_CAP: &str = "PERMAGENT_GOVERNOR_PROCESS_TEST_CAP";
    const PROCESS_TEST_READY: &str = "PERMAGENT_GOVERNOR_PROCESS_TEST_READY";
    const PROCESS_TEST_START: &str = "PERMAGENT_GOVERNOR_PROCESS_TEST_START";
    const PROCESS_TEST_RESULT: &str = "PERMAGENT_GOVERNOR_PROCESS_TEST_RESULT";

    fn config(path: &Path, run: &str, run_cap: f64, aggregate: f64) -> SpendGovernorConfig {
        SpendGovernorConfig {
            db_path: path.to_path_buf(),
            scope_id: "shared-test".into(),
            run_id: run.into(),
            run_ceiling_usd: Some(run_cap),
            aggregate_ceiling_usd: Some(aggregate),
            provider_ceilings_usd: BTreeMap::from([("openai".into(), aggregate)]),
        }
    }

    fn provider_only_config(path: &Path, ceilings: BTreeMap<String, f64>) -> SpendGovernorConfig {
        SpendGovernorConfig {
            db_path: path.to_path_buf(),
            scope_id: "provider-only-test".into(),
            run_id: "run".into(),
            run_ceiling_usd: None,
            aggregate_ceiling_usd: None,
            provider_ceilings_usd: ceilings,
        }
    }

    #[test]
    fn default_off_and_invalid_configuration_are_purely_testable() {
        assert!(
            SpendGovernorConfig::from_values(None, None, None, None, None, None)
                .unwrap()
                .is_none()
        );
        assert!(SpendGovernorConfig::from_values(
            Some("db.sqlite".into()),
            Some("scope".into()),
            Some("run".into()),
            Some("NaN".into()),
            None,
            None,
        )
        .is_err());
        assert!(SpendGovernor::new(SpendGovernorConfig {
            db_path: PathBuf::from("relative.sqlite3"),
            scope_id: "scope".into(),
            run_id: "run".into(),
            run_ceiling_usd: Some(1.0),
            aggregate_ceiling_usd: None,
            provider_ceilings_usd: BTreeMap::new(),
        })
        .is_err());
        assert!(SpendGovernorConfig::from_values(
            Some("db.sqlite".into()),
            Some("scope".into()),
            Some("run".into()),
            None,
            None,
            None,
        )
        .is_err());
    }

    #[test]
    fn ordinary_connections_use_full_synchronous_durability() {
        let dir = tempfile::tempdir().unwrap();
        let governor = SpendGovernor::new(config(
            &dir.path().join("governor.sqlite3"),
            "run-1",
            1.0,
            1.0,
        ))
        .unwrap();
        let connection = governor.open().unwrap();
        let synchronous: i32 = connection
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .unwrap();
        assert_eq!(synchronous, 2, "SQLite FULL synchronous level is 2");
    }

    #[test]
    fn concurrent_connections_in_threads_are_arbitrated_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        let config = config(&path, "run-1", 1.0, 1.0);
        // Initialize the shared scope before coordinating workers. If one of
        // several concurrent `new()` calls fails, peers would remain parked
        // at the barrier and obscure the underlying error as a hung test.
        // Clones still open independent SQLite connections for each reserve,
        // which is the atomic-arbitration behavior this exercises.
        let governor = SpendGovernor::new(config).unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let workers: Vec<_> = (0..2)
            .map(|n| {
                let barrier = Arc::clone(&barrier);
                let governor = governor.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    governor.reserve(&format!("call-{n}"), "openai", "gpt-test", 0.60, 1)
                })
            })
            .collect();
        barrier.wait();
        let outcomes: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            outcomes
                .iter()
                .filter(|result| matches!(result, Err(SpendGovernorError::Stop(_))))
                .count(),
            1
        );
    }

    #[test]
    fn separate_os_process_reserves_are_arbitrated_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("process-race.sqlite3");
        let shared = config(&path, "run-1", 0.60, 0.60);
        // Pre-create the scope so this test measures concurrent reserve
        // arbitration, rather than the separately tested fresh-schema race.
        SpendGovernor::new(shared.clone()).unwrap();

        let start = dir.path().join("start");
        let mut children = Vec::new();
        let mut ready_paths = Vec::new();
        let mut result_paths = Vec::new();
        for index in 0..2 {
            let ready = dir.path().join(format!("ready-{index}"));
            let result = dir.path().join(format!("result-{index}"));
            let child = spawn_process_helper("race", &path, &ready, &start, &result, 0.60);
            children.push(ChildGuard(child));
            ready_paths.push(ready);
            result_paths.push(result);
        }

        let deadline = Instant::now() + Duration::from_secs(15);
        for (index, child) in children.iter_mut().enumerate() {
            wait_for_file(
                &ready_paths[index],
                child,
                deadline,
                "race child did not reach the start barrier",
            );
        }
        std::fs::write(&start, b"go").unwrap();

        let mut outcomes = Vec::new();
        for (index, child) in children.iter_mut().enumerate() {
            let status = wait_for_exit(
                child,
                deadline,
                "reserve child did not exit before the deadline",
            );
            assert!(status.success(), "reserve child {index} failed: {status}");
            outcomes.push(std::fs::read_to_string(&result_paths[index]).unwrap());
        }
        assert_eq!(
            outcomes
                .iter()
                .filter(|value| value.as_str() == "granted")
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|value| value.starts_with("stop:"))
                .count(),
            1
        );
    }

    #[test]
    fn killed_os_process_retains_unsettled_hold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("process-crash.sqlite3");
        let shared = config(&path, "run-1", 1.0, 1.0);
        SpendGovernor::new(shared.clone()).unwrap();
        let ready = dir.path().join("reserved-ready");
        let start = dir.path().join("unused-start");
        let result = dir.path().join("unused-result");
        let mut child = ChildGuard(spawn_process_helper(
            "reserve_then_wait",
            &path,
            &ready,
            &start,
            &result,
            1.0,
        ));

        wait_for_file(
            &ready,
            &mut child,
            Instant::now() + Duration::from_secs(15),
            "child did not durably create its reservation",
        );
        // Abruptly terminate after the reserve transaction, before any finish,
        // release, or unknown transition can run. A held row is conservative
        // crash evidence and must continue to consume capacity after restart.
        child.0.kill().unwrap();
        let status = child.0.wait().unwrap();
        assert!(!status.success(), "the child should have been killed");

        let restarted = SpendGovernor::new(shared).unwrap();
        let (state, held): (String, f64) = restarted
            .open()
            .unwrap()
            .query_row(
                "SELECT state,held_usd FROM spend_governor_invocations WHERE invocation_id='process-reserved'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "held");
        assert_eq!(held, 0.70);
        assert!(matches!(
            restarted.reserve("after-crash", "openai", "gpt-test", 0.31, 1),
            Err(SpendGovernorError::Stop(_))
        ));
    }

    /// Invoked only by the two parent integration tests above. Environment is
    /// passed to the child process explicitly, so these tests never mutate the
    /// test runner's environment or use a process-local connection as a proxy.
    #[test]
    #[ignore = "spawned explicitly by OS-process spend-governor tests"]
    fn os_process_child_helper() {
        let Ok(mode) = std::env::var(PROCESS_TEST_MODE) else {
            panic!("this ignored helper must only be started by its parent test");
        };
        let db = PathBuf::from(std::env::var_os(PROCESS_TEST_DB).expect("child db path"));
        let cap: f64 = std::env::var(PROCESS_TEST_CAP)
            .expect("child cap")
            .parse()
            .expect("valid child cap");
        let ready = PathBuf::from(std::env::var_os(PROCESS_TEST_READY).expect("ready path"));
        let start = PathBuf::from(std::env::var_os(PROCESS_TEST_START).expect("start path"));
        let result = PathBuf::from(std::env::var_os(PROCESS_TEST_RESULT).expect("result path"));
        let governor = SpendGovernor::new(config(&db, "run-1", cap, cap)).unwrap();

        match mode.as_str() {
            "race" => {
                std::fs::write(&ready, b"ready").unwrap();
                wait_for_marker_only(&start, Duration::from_secs(15));
                let outcome = match governor.reserve(
                    &format!("process-{}", ready.file_name().unwrap().to_string_lossy()),
                    "openai",
                    "gpt-test",
                    0.40,
                    1,
                ) {
                    Ok(()) => "granted".to_string(),
                    Err(SpendGovernorError::Stop(reason)) => format!("stop:{reason}"),
                    Err(error) => panic!("reserve failed unexpectedly: {error}"),
                };
                std::fs::write(result, outcome).unwrap();
            }
            "reserve_then_wait" => {
                governor
                    .reserve("process-reserved", "openai", "gpt-test", 0.70, 1)
                    .unwrap();
                std::fs::write(ready, b"reserved").unwrap();
                // Parent kills this process after observing the durable row.
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            other => panic!("unknown child test mode: {other}"),
        }
    }

    struct ChildGuard(Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    fn spawn_process_helper(
        mode: &str,
        db: &Path,
        ready: &Path,
        start: &Path,
        result: &Path,
        cap: f64,
    ) -> Child {
        Command::new(std::env::current_exe().expect("test executable path"))
            .args([
                "--exact",
                "cost_router::spend_governor::tests::os_process_child_helper",
                "--ignored",
                "--nocapture",
            ])
            .env(PROCESS_TEST_MODE, mode)
            .env(PROCESS_TEST_DB, db)
            .env(PROCESS_TEST_CAP, cap.to_string())
            .env(PROCESS_TEST_READY, ready)
            .env(PROCESS_TEST_START, start)
            .env(PROCESS_TEST_RESULT, result)
            .spawn()
            .expect("spawn OS-process helper")
    }

    fn wait_for_file(path: &Path, child: &mut ChildGuard, deadline: Instant, message: &str) {
        loop {
            if path.exists() {
                return;
            }
            if let Some(status) = child.0.try_wait().expect("poll child status") {
                panic!("{message}; child exited early with {status}");
            }
            assert!(Instant::now() < deadline, "{message}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_exit(child: &mut ChildGuard, deadline: Instant, message: &str) -> ExitStatus {
        loop {
            if let Some(status) = child.0.try_wait().expect("poll child status") {
                return status;
            }
            assert!(Instant::now() < deadline, "{message}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_marker_only(path: &Path, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while !path.exists() {
            assert!(
                Instant::now() < deadline,
                "timed out at child-process barrier"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn concurrent_fresh_initialization_retries_sqlite_lock_contention() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh-governor.sqlite3");
        let config = config(&path, "run-1", 1.0, 1.0);
        let workers_count = 8;
        let start = Arc::new(Barrier::new(workers_count + 1));
        let workers: Vec<_> = (0..workers_count)
            .map(|_| {
                let start = Arc::clone(&start);
                let config = config.clone();
                std::thread::spawn(move || {
                    // The barrier coordinates only the start. Every result is
                    // joined below, so a failed initializer cannot strand a
                    // peer waiting for successful initialization.
                    start.wait();
                    SpendGovernor::new(config)
                })
            })
            .collect();
        start.wait();
        let outcomes: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().expect("initializer worker panicked"))
            .collect();
        for outcome in outcomes {
            outcome.expect("bounded initialization retry should resolve fresh-db lock contention");
        }
    }

    /// Hold a SQLite write lock on `path` and release it after `hold`.
    fn hold_write_lock(path: &Path, hold: Duration) -> std::thread::JoinHandle<()> {
        let connection = Connection::open(path).unwrap();
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(hold);
            connection.execute_batch("COMMIT").unwrap();
        })
    }

    #[test]
    fn hold_retries_through_a_brief_write_lock_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy-governor.sqlite3");
        let mut governor = SpendGovernor::new(config(&path, "run-1", 1.0, 1.0)).unwrap();
        // Short per-connection wait so the retry loop, not busy_timeout, is
        // what rides out the 200 ms lock.
        governor.busy_timeout = Duration::from_millis(20);
        governor.busy_retry_window = Duration::from_secs(10);
        let holder = hold_write_lock(&path, Duration::from_millis(200));
        governor
            .reserve_for_dispatch("busy-1", "openai", "gpt-4o", 0.1, 1)
            .expect("transient write lock must be retried, not refused");
        holder.join().unwrap();
        governor
            .ensure_run_active()
            .expect("a busy period must never latch a terminal run stop");
        governor
            .finalize("busy-1", GovernorState::Settled, Some(0.05))
            .unwrap();
    }

    #[test]
    fn busy_errors_never_terminally_stop_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy-exhausted-governor.sqlite3");
        let mut governor = SpendGovernor::new(config(&path, "run-1", 1.0, 1.0)).unwrap();
        governor.busy_timeout = Duration::from_millis(10);
        governor.busy_retry_window = Duration::from_millis(100);
        let holder = hold_write_lock(&path, Duration::from_millis(600));
        let error = governor
            .reserve_for_dispatch("busy-2", "openai", "gpt-4o", 0.1, 1)
            .expect_err("an exhausted retry window still fails closed");
        assert!(
            error.is_storage(),
            "busy must stay a storage error: {error}"
        );
        holder.join().unwrap();
        // Nothing was latched by the busy failure: the run is still active and
        // the same invocation can be authorized once the lock clears.
        let stops: i64 = Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM spend_governor_run_stops WHERE reason LIKE '%locked%' OR reason LIKE '%busy%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            stops, 0,
            "busy/locked text must never be a persisted stop reason"
        );
        governor.busy_retry_window = Duration::from_secs(5);
        governor
            .reserve_for_dispatch("busy-2", "openai", "gpt-4o", 0.1, 1)
            .expect("authorization succeeds after the lock clears");
    }

    #[test]
    fn provider_ceiling_aliases_share_one_cap_but_keep_routing_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        let governor = SpendGovernor::new(provider_only_config(
            &path,
            BTreeMap::from([("x-ai".into(), 0.5), ("OpenAI".into(), 0.4)]),
        ))
        .unwrap();

        governor
            .reserve("xai-call", "xai", "gpt-test", 0.4, 1)
            .unwrap();
        assert!(matches!(
            governor.reserve("xai-alias-call", "x-ai", "gpt-test", 0.2, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        governor
            .reserve("openai-call", "openai", "gpt-test", 0.3, 1)
            .unwrap();

        let connection = Connection::open(&path).unwrap();
        let (provider, identity): (String, String) = connection
            .query_row(
                "SELECT provider,provider_identity FROM spend_governor_invocations
                 WHERE invocation_id='xai-call'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(provider, "xai");
        assert_eq!(identity, "x-ai");
    }

    #[test]
    fn provider_only_ceilings_reject_unlisted_and_colliding_alias_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        let governor = SpendGovernor::new(provider_only_config(
            &path,
            BTreeMap::from([("openai".into(), 0.5)]),
        ))
        .unwrap();
        assert!(matches!(
            governor.reserve("unlisted", "anthropic", "claude", 0.1, 1),
            Err(SpendGovernorError::Stop(_))
        ));

        let collision = provider_only_config(
            &dir.path().join("collision.sqlite3"),
            BTreeMap::from([("xai".into(), 0.5), ("x-ai".into(), 0.7)]),
        );
        assert!(matches!(
            SpendGovernor::new(collision),
            Err(SpendGovernorError::Invalid(_))
        ));
    }

    #[test]
    fn restart_settlement_and_unknown_holds_preserve_the_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        let first = SpendGovernor::new(config(&path, "run-1", 1.0, 1.5)).unwrap();
        first
            .reserve("settled-call", "openai", "gpt-test", 0.40, 1)
            .unwrap();
        first
            .finalize("settled-call", GovernorState::Settled, Some(0.25))
            .unwrap();
        first
            .reserve("uncertain-call", "openai", "gpt-test", 0.60, 1)
            .unwrap();
        first
            .finalize("uncertain-call", GovernorState::Unknown, None)
            .unwrap();

        let restarted = SpendGovernor::new(config(&path, "run-1", 1.0, 1.5)).unwrap();
        assert!(matches!(
            restarted.reserve("next-call", "openai", "gpt-test", 0.66, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        assert!(matches!(
            restarted.finalize("uncertain-call", GovernorState::Released, None),
            Err(SpendGovernorError::Stop(_))
        ));
        assert!(matches!(
            restarted.finalize("uncertain-call", GovernorState::Settled, Some(0.35)),
            Err(SpendGovernorError::Stop(_))
        ));
        let wrong_run = SpendGovernor::new(config(&path, "run-2", 1.0, 1.5)).unwrap();
        assert!(matches!(
            wrong_run.finalize("uncertain-call", GovernorState::Settled, Some(0.35)),
            Err(SpendGovernorError::Stop(_))
        ));
    }

    #[test]
    fn a_fresh_request_larger_than_the_run_ceiling_is_refused_without_stopping_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        let governor = SpendGovernor::new(config(&path, "run-big", 0.7, 1.0)).unwrap();
        assert!(matches!(
            governor.reserve("big", "anthropic", "claude-test", 0.9, 1),
            Err(SpendGovernorError::RequestExceedsCeiling(_))
        ));
        governor.ensure_run_active().unwrap();
        governor
            .reserve("small", "openai", "gpt-test", 0.2, 1)
            .unwrap();
    }

    /// r54 (2026-11-11), with that run's numbers: inside `optional_call` (a
    /// reviewer) a dispatch hold or retry extension over the Anthropic ceiling
    /// is refused alone, holds nothing and stops nothing, so the worker's next
    /// DeepSeek call goes through. The worker's own overflow still latches the
    /// terminal stop.
    #[test]
    fn an_optional_dispatch_over_a_provider_ceiling_refuses_that_call_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("optional-provider.sqlite3");
        let governor = SpendGovernor::new(provider_only_config(
            &path,
            BTreeMap::from([("anthropic".into(), 1.5), ("deepseek".into(), 2.0)]),
        ))
        .unwrap();
        governor
            .reserve_for_dispatch("opus-1", "anthropic", "claude-opus-5-5", 0.7541, 1)
            .unwrap();
        governor
            .finalize("opus-1", GovernorState::Settled, Some(0.7486))
            .unwrap();

        let refused = OPTIONAL_CALL.sync_scope((), || {
            governor.reserve_for_dispatch("opus-2", "anthropic", "claude-opus-5-5", 0.7541, 1)
        });
        assert!(
            matches!(&refused, Err(SpendGovernorError::OptionalCallRefused(message))
                if message.contains("provider ceiling $1.5000")),
            "{refused:?}"
        );
        governor
            .ensure_run_active()
            .expect("an optional call's refusal must not stop the run");
        let held: i64 = governor
            .open()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM spend_governor_invocations WHERE invocation_id='opus-2'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(held, 0, "a refused call holds nothing");
        governor
            .reserve_for_dispatch("worker-next", "deepseek", "deepseek-chat", 0.2, 1)
            .unwrap();

        // An optional call's retry extension over the ceiling: refused alone.
        let extension = OPTIONAL_CALL.sync_scope((), || {
            governor.reserve_for_dispatch("opus-small", "anthropic", "claude-opus-5-5", 0.5, 1)?;
            governor.extend_for_dispatch("opus-small", 1)
        });
        assert!(
            matches!(extension, Err(SpendGovernorError::OptionalCallRefused(_))),
            "{extension:?}"
        );
        governor.ensure_run_active().unwrap();

        // Outside `optional_call` the same overflow is a terminal stop.
        assert!(matches!(
            governor.reserve_for_dispatch("worker-over", "anthropic", "claude-opus-5-5", 0.7541, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        assert!(governor.ensure_run_active().is_err());
        assert!(matches!(
            governor.reserve_for_dispatch("worker-after", "deepseek", "deepseek-chat", 0.01, 1),
            Err(SpendGovernorError::Stop(_))
        ));
    }

    /// r54: the run and aggregate ceilings refuse an optional call alone too.
    #[test]
    fn an_optional_dispatch_over_a_run_or_aggregate_ceiling_refuses_that_call_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("optional-run.sqlite3");
        let governor = SpendGovernor::new(config(&path, "run-optional", 0.3, 1.0)).unwrap();
        governor
            .reserve_for_dispatch("spent", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        governor
            .finalize("spent", GovernorState::Settled, Some(0.2))
            .unwrap();
        let run_refusal = OPTIONAL_CALL.sync_scope((), || {
            governor.reserve_for_dispatch("review", "openai", "gpt-test", 0.15, 1)
        });
        assert!(
            matches!(&run_refusal, Err(SpendGovernorError::OptionalCallRefused(message))
                if message.starts_with("run ceiling")),
            "{run_refusal:?}"
        );
        governor.ensure_run_active().unwrap();
        governor
            .reserve_for_dispatch("worker", "openai", "gpt-test", 0.05, 1)
            .unwrap();

        // Another run's settled spend fills the shared aggregate ceiling.
        let other = SpendGovernor::new(config(&path, "run-other", 1.0, 1.0)).unwrap();
        other
            .reserve_for_dispatch("other-spent", "openai", "gpt-test", 0.7, 1)
            .unwrap();
        other
            .finalize("other-spent", GovernorState::Settled, Some(0.7))
            .unwrap();
        let aggregate_refusal = OPTIONAL_CALL.sync_scope((), || {
            other.reserve_for_dispatch("other-review", "openai", "gpt-test", 0.15, 1)
        });
        assert!(
            matches!(&aggregate_refusal, Err(SpendGovernorError::OptionalCallRefused(message))
                if message.starts_with("aggregate ceiling")),
            "{aggregate_refusal:?}"
        );
        other.ensure_run_active().unwrap();
        governor.ensure_run_active().unwrap();
    }

    /// r54: the async dispatch paths (the production ones) read the
    /// `optional_call` scope on the calling task, before the blocking pool.
    #[tokio::test(flavor = "current_thread")]
    async fn the_async_dispatch_paths_honour_the_optional_call_scope() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("optional-async.sqlite3");
        let governor = SpendGovernor::new(config(&path, "run-optional-async", 0.3, 1.0)).unwrap();
        governor
            .reserve_for_dispatch("spent", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        governor
            .finalize("spent", GovernorState::Settled, Some(0.2))
            .unwrap();
        let reserve = governor.reserve_for_dispatch_async("review", "openai", "gpt-test", 0.15, 1);
        let refused = optional_call(reserve).await;
        assert!(
            matches!(refused, Err(SpendGovernorError::OptionalCallRefused(_))),
            "{refused:?}"
        );
        let extension = optional_call(async {
            governor
                .reserve_for_dispatch_async("review-small", "openai", "gpt-test", 0.06, 1)
                .await?;
            governor.extend_for_dispatch_async("review-small", 1).await
        })
        .await;
        assert!(
            matches!(extension, Err(SpendGovernorError::OptionalCallRefused(_))),
            "{extension:?}"
        );
        assert!(!in_optional_call());
        governor.ensure_run_active().unwrap();
    }

    #[test]
    fn retry_extension_and_immutable_scope_config_are_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        // The initial $0.40 hold covers two $0.20 attempts. One $0.20 retry
        // extension leaves $0.60 held; a second would raise it to $0.80,
        // above the $0.70 run ceiling.
        let governor = SpendGovernor::new(config(&path, "run-1", 0.7, 1.0)).unwrap();
        governor
            .reserve("retry", "openai", "gpt-test", 0.4, 2)
            .unwrap();
        assert!(matches!(
            governor.reserve("retry", "openai", "gpt-other", 0.4, 2),
            Err(SpendGovernorError::Stop(_))
        ));
        assert!(matches!(
            governor.reserve("retry", "openai", "gpt-test", 0.4, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        governor.extend("retry", 1).unwrap();
        assert!(matches!(
            governor.extend("retry", 1),
            Err(SpendGovernorError::Stop(_))
        ));
        assert!(matches!(
            governor.reserve("retry", "openai", "gpt-test", 0.4, 2),
            Err(SpendGovernorError::Stop(_))
        ));
        let changed_scope = SpendGovernorConfig {
            aggregate_ceiling_usd: Some(2.0),
            ..config(&path, "run-2", 1.0, 2.0)
        };
        assert!(matches!(
            SpendGovernor::new(changed_scope),
            Err(SpendGovernorError::Invalid(_))
        ));
        // A different run can pin its own immutable run ceiling under the same
        // aggregate scope without changing the provider/aggregate policy.
        SpendGovernor::new(config(&path, "run-2", 0.5, 1.0)).unwrap();
        assert!(matches!(
            SpendGovernor::new(config(&path, "run-2", 0.6, 1.0)),
            Err(SpendGovernorError::Invalid(_))
        ));
    }

    #[test]
    fn actual_cost_above_bound_is_retained_and_blocks_later_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        let governor = SpendGovernor::new(config(&path, "run-1", 0.5, 1.0)).unwrap();
        governor
            .reserve("overrun", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        governor
            .finalize("overrun", GovernorState::Settled, Some(0.6))
            .unwrap();
        // A duplicate settlement with conflicting authoritative evidence is
        // reconciled upward; it can never erase a previously observed charge.
        governor
            .finalize("overrun", GovernorState::Settled, Some(0.4))
            .unwrap();
        let settled: f64 = Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT settled_usd FROM spend_governor_invocations WHERE invocation_id='overrun'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(settled, 0.6);
        assert!(matches!(
            governor.reserve("next", "openai", "gpt-test", 0.1, 1),
            Err(SpendGovernorError::Stop(_))
        ));
    }

    #[test]
    fn successful_response_after_ambiguous_retry_keeps_conservative_hold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        let governor = SpendGovernor::new(config(&path, "run-1", 0.8, 1.0)).unwrap();
        governor
            .reserve("retried", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        // The final response has known usage, but the preceding timeout may
        // also have been billed. Keep an unknown hold and at least the known
        // final-attempt cost until reconciliation rather than freeing it.
        governor
            .finalize("retried", GovernorState::Unknown, Some(0.3))
            .unwrap();
        assert!(matches!(
            governor.reserve("next", "openai", "gpt-test", 0.51, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        let (state, held): (String, f64) = Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT state,held_usd FROM spend_governor_invocations WHERE invocation_id='retried'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "unknown");
        assert_eq!(held, 0.3);
    }

    #[test]
    fn terminal_run_stop_survives_restart_blocks_new_work_and_allows_settlement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stopped-run.sqlite3");
        let first = SpendGovernor::new(config(&path, "run-1", 1.0, 2.0)).unwrap();
        first
            .reserve("in-flight", "openai", "gpt-test", 0.4, 1)
            .unwrap();
        first.stop_run("shared aggregate ceiling reached").unwrap();
        // The first operational reason is immutable within a run.
        first.stop_run("later stop reason").unwrap();

        assert!(matches!(
            first.ensure_run_active(),
            Err(SpendGovernorError::Stop(message))
                if message.contains("shared aggregate ceiling reached")
                    && !message.contains("later stop reason")
        ));
        assert!(matches!(
            first.reserve("after-stop", "openai", "gpt-test", 0.01, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        assert!(matches!(
            first.extend("in-flight", 1),
            Err(SpendGovernorError::Stop(_))
        ));

        let restarted = SpendGovernor::new(config(&path, "run-1", 1.0, 2.0)).unwrap();
        assert!(matches!(
            restarted.ensure_run_active(),
            Err(SpendGovernorError::Stop(message))
                if message.contains("shared aggregate ceiling reached")
        ));
        // Settlement of already-authorized work remains legal and visible.
        restarted
            .finalize("in-flight", GovernorState::Settled, Some(0.3))
            .unwrap();
        let settled: f64 = restarted
            .open()
            .unwrap()
            .query_row(
                "SELECT settled_usd FROM spend_governor_invocations WHERE invocation_id='in-flight'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(settled, 0.3);

        // A terminal marker belongs to one (scope, run), not every run in the
        // aggregate scope. This run may proceed under its own immutable cap.
        let next_run = SpendGovernor::new(config(&path, "run-2", 0.5, 2.0)).unwrap();
        next_run.ensure_run_active().unwrap();
        next_run
            .reserve("new-run-call", "openai", "gpt-test", 0.1, 1)
            .unwrap();
    }

    #[test]
    fn adapter_retry_extension_refusal_latches_run_but_library_probe_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retry-stop.sqlite3");
        let direct = SpendGovernor::new(config(&path, "run-direct", 0.3, 1.0)).unwrap();
        direct
            .reserve("direct-probe", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        assert!(matches!(
            direct.extend("direct-probe", 1),
            Err(SpendGovernorError::Stop(_))
        ));
        direct
            .reserve("direct-after-probe", "openai", "gpt-test", 0.05, 1)
            .unwrap();

        let adapter = SpendGovernor::new(config(&path, "run-adapter", 0.3, 1.0)).unwrap();
        adapter
            .reserve("adapter-retry", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        assert!(matches!(
            adapter.extend_for_dispatch("adapter-retry", 1),
            Err(SpendGovernorError::Stop(_))
        ));
        assert!(matches!(
            adapter.ensure_run_active(),
            Err(SpendGovernorError::Stop(message))
                if message.contains("provider retry extension refused")
        ));
        assert!(matches!(
            adapter.reserve("adapter-followup", "openai", "gpt-test", 0.01, 1),
            Err(SpendGovernorError::Stop(_))
        ));
    }

    #[test]
    fn dispatch_reserve_atomically_latches_settled_overflow_but_probe_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dispatch-reserve-stop.sqlite3");

        let probe = SpendGovernor::new(config(&path, "run-probe", 0.3, 1.0)).unwrap();
        probe
            .reserve("probe-held", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        assert!(matches!(
            probe.reserve("probe-too-large", "openai", "gpt-test", 0.15, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        // Semantic probing remains non-latching; this lower request fits the
        // actual uncommitted headroom.
        probe
            .reserve("probe-after-refusal", "openai", "gpt-test", 0.05, 1)
            .unwrap();

        let dispatch = SpendGovernor::new(config(&path, "run-dispatch", 0.3, 1.0)).unwrap();
        dispatch
            .reserve("dispatch-held", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        // The real SETTLED spend is $0.20, so a $0.15 request genuinely
        // exceeds the $0.30 ceiling and latches the run in the same
        // transaction that observed it.
        dispatch
            .finalize("dispatch-held", GovernorState::Settled, Some(0.2))
            .unwrap();
        assert!(matches!(
            dispatch.reserve_for_dispatch("dispatch-too-large", "openai", "gpt-test", 0.15, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        // Although this smaller request would fit the old arithmetic headroom,
        // the failed physical-dispatch authorization has already stopped the
        // run.
        assert!(matches!(
            dispatch.reserve_for_dispatch(
                "dispatch-cheaper-followup",
                "openai",
                "gpt-test",
                0.01,
                1
            ),
            Err(SpendGovernorError::Stop(_))
        ));
    }

    #[test]
    fn holds_only_overflow_never_latches_and_succeeds_once_a_hold_settles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("holds-only.sqlite3");
        let mut governor = SpendGovernor::new(config(&path, "run-holds", 0.3, 1.0)).unwrap();
        governor.hold_wait_window = Duration::from_millis(200);
        governor
            .reserve_for_dispatch("in-flight", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        // Nothing settled: only the in-flight worst-case hold blocks $0.15.
        // After the bounded wait the single request is refused WITHOUT a latch.
        assert!(matches!(
            governor.reserve_for_dispatch("blocked", "openai", "gpt-test", 0.15, 1),
            Err(SpendGovernorError::HoldsPending(_))
        ));
        governor
            .ensure_run_active()
            .expect("a holds-only refusal must not latch a terminal stop");
        // Smaller work still goes through while the hold is outstanding.
        governor
            .reserve_for_dispatch("small", "openai", "gpt-test", 0.05, 1)
            .unwrap();

        // The in-flight call finishes cheaply; its unused worst case frees up.
        let waiter = {
            let governor = governor.clone();
            std::thread::spawn(move || {
                let mut governor = governor;
                governor.hold_wait_window = Duration::from_secs(10);
                governor.reserve_for_dispatch("waits", "openai", "gpt-test", 0.15, 1)
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        governor
            .finalize("in-flight", GovernorState::Settled, Some(0.01))
            .unwrap();
        waiter
            .join()
            .unwrap()
            .expect("request fits once the outstanding hold settles");
        governor.ensure_run_active().unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn async_dispatch_reserve_waits_without_blocking_the_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("async-wait.sqlite3");
        let mut governor = SpendGovernor::new(config(&path, "run-async", 0.3, 1.0)).unwrap();
        governor.hold_wait_window = Duration::from_secs(20);
        governor
            .reserve_for_dispatch("in-flight", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        let waiting = governor.reserve_for_dispatch_async("waits", "openai", "gpt-test", 0.15, 1);
        // On a single-threaded runtime this task can only make progress if the
        // wait is off the async thread: it settles the hold the request needs.
        let settle = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            governor
                .finalize("in-flight", GovernorState::Settled, Some(0.01))
                .unwrap();
        };
        let (reserved, ()) = tokio::join!(waiting, settle);
        reserved.expect("fits once the in-flight hold settles");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_async_reserve_leaves_no_dangling_hold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("async-cancel.sqlite3");
        let mut governor = SpendGovernor::new(config(&path, "run-cancel", 0.3, 1.0)).unwrap();
        governor.hold_wait_window = Duration::from_secs(20);
        governor
            .reserve_for_dispatch("in-flight", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        let waiting =
            governor.reserve_for_dispatch_async("cancelled", "openai", "gpt-test", 0.15, 1);
        let _ = tokio::time::timeout(Duration::from_millis(250), waiting).await; // dropped
        governor
            .finalize("in-flight", GovernorState::Settled, Some(0.01))
            .unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await; // let the blocking task exit
        let live: i64 = governor
            .open()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM spend_governor_invocations WHERE invocation_id='cancelled' AND state='held'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(live, 0, "a cancelled reserve must not leave a live hold");
    }

    #[test]
    fn settled_overflow_on_the_aggregate_ceiling_still_latches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settled-wins.sqlite3");
        // The aggregate ceiling is genuinely over on settled spend.
        let mut cfg = config(&path, "run-mixed", 0.5, 0.3);
        cfg.provider_ceilings_usd = BTreeMap::from([("openai".into(), 10.0)]);
        let mut governor = SpendGovernor::new(cfg).unwrap();
        governor.hold_wait_window = Duration::from_millis(50);
        governor
            .reserve_for_dispatch("a", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        governor
            .finalize("a", GovernorState::Settled, Some(0.2))
            .unwrap();
        assert!(matches!(
            governor.reserve_for_dispatch("b", "openai", "gpt-test", 0.15, 1),
            Err(SpendGovernorError::Stop(_))
        ));
        assert!(governor.ensure_run_active().is_err());
    }

    #[test]
    fn a_leaked_hold_past_its_lease_is_expired_and_a_late_settlement_still_counts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.sqlite3");
        let mut governor = SpendGovernor::new(config(&path, "run-lease", 0.3, 1.0)).unwrap();
        governor.hold_wait_window = Duration::from_millis(50);
        governor
            .reserve_for_dispatch("owner-died", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        // Within the lease the hold keeps consuming capacity (crash evidence).
        assert!(matches!(
            governor.reserve_for_dispatch("early", "openai", "gpt-test", 0.15, 1),
            Err(SpendGovernorError::HoldsPending(_))
        ));
        // Lease elapsed: its owner is gone, so the hold stops blocking.
        governor.hold_lease = Duration::from_millis(0);
        std::thread::sleep(Duration::from_millis(5));
        governor
            .reserve_for_dispatch("after-lease", "openai", "gpt-test", 0.15, 1)
            .unwrap();
        let state: String = governor
            .open()
            .unwrap()
            .query_row(
                "SELECT state FROM spend_governor_invocations WHERE invocation_id='owner-died'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "expired");
        // If the call did in fact complete, its cost is still recorded.
        governor
            .finalize("owner-died", GovernorState::Settled, Some(0.1))
            .unwrap();
    }

    #[test]
    fn concurrent_conflicting_settlements_keep_the_greatest_actual_cost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("governor.sqlite3");
        let governor = SpendGovernor::new(config(&path, "run-1", 1.0, 1.0)).unwrap();
        governor
            .reserve("duplicate", "openai", "gpt-test", 0.2, 1)
            .unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let workers: Vec<_> = [0.4, 0.7]
            .into_iter()
            .map(|cost| {
                let governor = governor.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    governor.finalize("duplicate", GovernorState::Settled, Some(cost))
                })
            })
            .collect();
        barrier.wait();
        for worker in workers {
            worker.join().unwrap().unwrap();
        }
        let settled: f64 = Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT settled_usd FROM spend_governor_invocations WHERE invocation_id='duplicate'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(settled, 0.7);
    }
}
