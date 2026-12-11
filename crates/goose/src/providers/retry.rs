use super::errors::ProviderError;
use crate::providers::base::Provider;
use crate::providers::wait_status;
use async_trait::async_trait;
use std::future::Future;
use std::time::Duration;
use tokio::time::sleep;

pub const DEFAULT_MAX_RETRIES: usize = 3;
pub const DEFAULT_INITIAL_RETRY_INTERVAL_MS: u64 = 1000;
pub const DEFAULT_BACKOFF_MULTIPLIER: f64 = 2.0;
pub const DEFAULT_MAX_RETRY_INTERVAL_MS: u64 = 30_000;

/// Floor for a rate-limit backoff when the provider names no wait period.
///
/// Rate limits are quoted per minute, not per second. On 2026-08-25 a Z.AI
/// 429 (`code 1302`, "Rate limit reached for requests", no `Retry-After`) was
/// retried at 1 s, 2 s and 3 s — the whole budget spent inside five seconds,
/// well before the window it was waiting on could have rolled over — and then
/// handed to the user as a failure. Twenty seconds is a floor, not a guess at
/// the window; the provider's own `Retry-After` still wins when it sends one.
pub const RATE_LIMIT_MIN_RETRY_INTERVAL_MS: u64 = 20_000;

/// Attempts allowed for a rate limit specifically, so the floor above adds up
/// to more than a minute of patience (20 s + 25 s + 30 s + 30 s) rather than
/// giving up inside one quota window.
pub const RATE_LIMIT_MAX_RETRIES: usize = 4;

#[derive(Debug, Clone)]
pub struct RetryConfig {
    /// Maximum number of retry attempts
    pub(crate) max_retries: usize,
    /// Initial interval between retries in milliseconds
    pub(crate) initial_interval_ms: u64,
    /// Multiplier for backoff (exponential)
    pub(crate) backoff_multiplier: f64,
    /// Maximum interval between retries in milliseconds
    pub(crate) max_interval_ms: u64,
    /// When true, only retry on transient errors (ServerError, NetworkError,
    /// RateLimitExceeded). RequestFailed (4xx client errors) will not be retried.
    pub(crate) transient_only: bool,
    /// Floor for a rate-limit wait when the provider names no period of its
    /// own. Defaults to [`RATE_LIMIT_MIN_RETRY_INTERVAL_MS`].
    pub(crate) rate_limit_min_interval_ms: u64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            initial_interval_ms: DEFAULT_INITIAL_RETRY_INTERVAL_MS,
            backoff_multiplier: DEFAULT_BACKOFF_MULTIPLIER,
            max_interval_ms: DEFAULT_MAX_RETRY_INTERVAL_MS,
            transient_only: false,
            rate_limit_min_interval_ms: RATE_LIMIT_MIN_RETRY_INTERVAL_MS,
        }
    }
}

impl RetryConfig {
    pub fn new(
        max_retries: usize,
        initial_interval_ms: u64,
        backoff_multiplier: f64,
        max_interval_ms: u64,
    ) -> Self {
        Self {
            max_retries,
            initial_interval_ms,
            backoff_multiplier,
            max_interval_ms,
            transient_only: false,
            rate_limit_min_interval_ms: RATE_LIMIT_MIN_RETRY_INTERVAL_MS,
        }
    }

    /// Lower the rate-limit floor. Exists for tests and for a deployment that
    /// genuinely knows its provider's window is shorter; the default is the one
    /// to trust otherwise.
    pub fn with_rate_limit_floor_ms(mut self, ms: u64) -> Self {
        self.rate_limit_min_interval_ms = ms;
        self
    }

    /// Conservative upper envelope of physical requests one logical provider
    /// call may issue.  The ordinary retry budget is not enough by itself:
    /// rate-limit responses use the larger, quota-window-specific budget.
    /// Keeping this calculation here lets cost authorization cover the exact
    /// retry policy without exposing its fields to callers.
    pub fn max_physical_attempts(&self) -> u32 {
        self.max_retries
            .max(RATE_LIMIT_MAX_RETRIES)
            .saturating_add(1)
            .try_into()
            .unwrap_or(u32::MAX)
    }

    pub fn transient_only(mut self) -> Self {
        self.transient_only = true;
        self
    }

    pub fn max_retries(&self) -> usize {
        self.max_retries
    }

    /// Attempts allowed for one particular error.
    ///
    /// A rate limit is the one class where giving up early is strictly worse
    /// than waiting: the request is valid, the quota simply has not rolled over
    /// yet. Everything else keeps the configured budget.
    pub fn retries_for(&self, error: &ProviderError) -> usize {
        match error {
            ProviderError::RateLimitExceeded { .. } => {
                std::cmp::max(self.max_retries, RATE_LIMIT_MAX_RETRIES)
            }
            _ => self.max_retries,
        }
    }

    /// How long to wait before retrying this error.
    ///
    /// Order of authority: the provider's own `Retry-After` first, then the
    /// rate-limit floor, then ordinary exponential backoff.
    pub fn delay_for_error(&self, error: &ProviderError, attempt: usize) -> Duration {
        match error {
            // The provider told us. Nothing we compute beats that.
            ProviderError::RateLimitExceeded {
                retry_delay: Some(provider_delay),
                ..
            } => *provider_delay,
            ProviderError::RateLimitExceeded {
                retry_delay: None, ..
            } => std::cmp::max(
                self.delay_for_attempt(attempt),
                jittered(self.rate_limit_min_interval_ms),
            ),
            _ => self.delay_for_attempt(attempt),
        }
    }

    pub fn delay_for_attempt(&self, attempt: usize) -> Duration {
        if attempt == 0 {
            return Duration::from_millis(0);
        }

        let exponent = (attempt - 1) as u32;
        let base_delay_ms = (self.initial_interval_ms as f64
            * self.backoff_multiplier.powi(exponent as i32)) as u64;

        let capped_delay_ms = std::cmp::min(base_delay_ms, self.max_interval_ms);

        Duration::from_millis(jittered_ms(capped_delay_ms))
    }
}

/// ±20% so a fleet of clients released by the same rate-limit window does not
/// walk back into it in lockstep.
fn jittered_ms(base_ms: u64) -> u64 {
    let jitter_factor_to_avoid_thundering_herd = 0.8 + (rand::random::<f64>() * 0.4);
    (base_ms as f64 * jitter_factor_to_avoid_thundering_herd) as u64
}

fn jittered(base_ms: u64) -> Duration {
    Duration::from_millis(jittered_ms(base_ms))
}

/// The wait reason a UI should show for this error.
fn wait_reason(error: &ProviderError) -> wait_status::WaitReason {
    match error {
        ProviderError::RateLimitExceeded { .. } => wait_status::WaitReason::RateLimited,
        ProviderError::ServerError(_) => wait_status::WaitReason::ServerError,
        _ => wait_status::WaitReason::Transient,
    }
}

/// Announce a wait, sleep it out, then take the announcement down.
///
/// Clearing on the way out is the part that matters: a status line left behind
/// after the wait ended is a lie the user has no way to correct.
async fn announce_and_sleep(
    provider: &str,
    error: &ProviderError,
    delay: Duration,
    attempt: usize,
    max_attempts: usize,
) {
    wait_status::publish(wait_status::ProviderWait {
        provider: provider.to_string(),
        reason: wait_reason(error),
        started: std::time::Instant::now(),
        delay,
        attempt,
        max_attempts,
    });
    sleep(delay).await;
    wait_status::clear();
}

/// Is this network error a refused connection to a loopback endpoint?
///
/// Observed 2026-08-11: with no Ollama installed, a single background request
/// burned all ten retries against `localhost:11434` on exponential backoff —
/// minutes of wall-clock spent re-dialling a port that could not answer, and
/// ten identical WARN lines that drowned out the real ones.
///
/// A remote host can be down transiently and is worth retrying. "Connection
/// refused" from loopback means nothing is *listening on this machine*: no
/// amount of waiting starts a service that was never installed. Fail fast and
/// let the caller surface the real problem.
fn is_local_connection_refused(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    let looks_like_connect_failure = m.contains("could not connect")
        || m.contains("connection refused")
        || m.contains("tcp connect error");
    looks_like_connect_failure
        && (m.contains("localhost") || m.contains("127.0.0.1") || m.contains("[::1]"))
}

/// Should this error be retried at all?
///
/// The FIRST question is error class, not config: a permanent client error
/// (auth, billing, malformed request, missing model, oversized payload) fails
/// identically on every attempt, so retrying only buys dead wall-clock and
/// duplicate WARN lines. See [`ProviderError::is_permanent`] for the 2026-08-23
/// incident that made this explicit.
pub fn should_retry(error: &ProviderError, config: &RetryConfig) -> bool {
    if error.is_permanent() {
        return false;
    }
    match error {
        ProviderError::RateLimitExceeded { .. } | ProviderError::ServerError(_) => true,
        // Deterministic locally: retrying cannot make a missing local service appear.
        ProviderError::NetworkError(msg) => !is_local_connection_refused(msg),
        ProviderError::RequestFailed(_) => !config.transient_only,
        _ => false,
    }
}

/// Y7 (harness loop, from Lane A12's Q6): keep the failure's *class* but say,
/// in the message the user and the logs actually see, that we chose not to
/// retry because the call's cost reservation did not cover another physical
/// attempt.
///
/// The class is preserved on purpose. `is_permanent`, `is_stream_decode`,
/// `telemetry_type` and the agent's own recovery branches all match on the
/// variant, and a rate limit that went unretried is still a rate limit. The
/// note also carries the operational stop marker so later task/tool fallbacks
/// cannot evade an authorization refusal. An optional call (a reviewer, inside
/// `spend_governor::optional_call`) is refused alone: it carries the
/// optional-call marker and never stops the run (r54).
fn unauthorized_retry(
    error: ProviderError,
    authorized_attempts: u32,
    extension_reason: &str,
) -> ProviderError {
    let (marker, persistence_note) = if crate::cost_router::spend_governor::in_optional_call() {
        (
            crate::cost_router::spend_governor::OPTIONAL_CALL_REFUSED_MARKER,
            String::new(),
        )
    } else {
        let stop_reason = format!(
            "provider retry authorization refused after {authorized_attempts} physical attempt(s): {extension_reason}"
        );
        let persistence_note = crate::cost_router::spend_governor::stop_run_from_env(&stop_reason)
            .err()
            .map(|error| format!("; failed to persist shared run stop: {error}"))
            .unwrap_or_default();
        ("SPEND_GOVERNOR_STOP:", persistence_note)
    };
    let note = format!(
        " ({marker} not retried; this call's cost reservation authorizes \
         {authorized_attempts} physical attempt(s); raise {} to authorize more) \
         (reservation extension refused: {extension_reason}){persistence_note}",
        crate::cost_router::RESERVE_ATTEMPTS_ENV
    );
    match error {
        ProviderError::RateLimitExceeded {
            details,
            retry_delay,
        } => ProviderError::RateLimitExceeded {
            details: format!("{details}{note}"),
            retry_delay,
        },
        ProviderError::ServerError(message) => {
            ProviderError::ServerError(format!("{message}{note}"))
        }
        ProviderError::NetworkError(message) => {
            ProviderError::NetworkError(format!("{message}{note}"))
        }
        ProviderError::RequestFailed(message) => {
            ProviderError::RequestFailed(format!("{message}{note}"))
        }
        ProviderError::Authentication(message) => {
            ProviderError::Authentication(format!("{message}{note}"))
        }
        other => other,
    }
}

pub async fn retry_operation<F, Fut, T>(
    config: &RetryConfig,
    operation: F,
) -> Result<T, ProviderError>
where
    F: Fn() -> Fut + Send,
    Fut: Future<Output = Result<T, ProviderError>> + Send,
    T: Send,
{
    let mut attempts = 0;

    loop {
        match operation().await {
            Ok(result) => return Ok(result),
            Err(error) => {
                let budget = config.retries_for(&error);
                if should_retry(&error, config) && attempts < budget {
                    attempts += 1;
                    tracing::warn!(
                        "Request failed, retrying ({}/{}): {:?}",
                        attempts,
                        budget,
                        error
                    );

                    let delay = config.delay_for_error(&error, attempts);
                    announce_and_sleep("", &error, delay, attempts, budget).await;
                    continue;
                }
                return Err(error);
            }
        }
    }
}

/// Trait for retry functionality to keep Provider dyn-compatible.
///
/// All `Provider` implementors get this via the blanket impl below.
#[async_trait]
pub trait ProviderRetry {
    fn retry_config(&self) -> RetryConfig {
        RetryConfig::default()
    }

    async fn with_retry<F, Fut, T>(&self, operation: F) -> Result<T, ProviderError>
    where
        F: Fn() -> Fut + Send,
        Fut: Future<Output = Result<T, ProviderError>> + Send,
        T: Send,
    {
        self.with_retry_config(operation, self.retry_config()).await
    }

    async fn with_retry_config<F, Fut, T>(
        &self,
        operation: F,
        config: RetryConfig,
    ) -> Result<T, ProviderError>
    where
        F: Fn() -> Fut + Send,
        Fut: Future<Output = Result<T, ProviderError>> + Send,
        T: Send;
}

#[async_trait]
impl<P: Provider> ProviderRetry for P {
    fn retry_config(&self) -> RetryConfig {
        Provider::retry_config(self)
    }

    async fn with_retry_config<F, Fut, T>(
        &self,
        operation: F,
        config: RetryConfig,
    ) -> Result<T, ProviderError>
    where
        F: Fn() -> Fut + Send,
        Fut: Future<Output = Result<T, ProviderError>> + Send,
        T: Send,
    {
        let mut attempts = 0;
        // Auth refresh retries add physical requests without consuming the
        // transient retry counter, so keep the authorization ordinal separate.
        let mut physical_attempts = 0u32;
        let mut auth_retried = false;

        loop {
            crate::cost_router::authorized_attempts::record_transport_attempt();
            if let Err(error) =
                crate::cost_router::authorized_attempts::check_native_pretransport_gate().await
            {
                crate::cost_router::authorized_attempts::record_transport_failure(&error);
                return Err(error);
            }
            // A sibling worker can trip the shared run while this call waits
            // for backoff or credential refresh. Check again at the physical
            // attempt boundary, even if this attempt was already reserved.
            if let Err(error) = crate::cost_router::spend_governor::ensure_run_active_from_env() {
                // A storage failure (busy/locked) refuses this attempt without
                // the terminal-stop marker, so the runner does not treat it as
                // a latched run stop.
                let refusal = if error.is_storage() {
                    ProviderError::NotSent(format!(
                        "shared spend governor storage unavailable; request not sent: {error}"
                    ))
                } else {
                    ProviderError::NotSent(format!("SPEND_GOVERNOR_STOP: {error}"))
                };
                crate::cost_router::authorized_attempts::record_transport_failure(&refusal);
                return Err(refusal);
            }
            physical_attempts = physical_attempts.saturating_add(1);
            let attempt_ordinal =
                match crate::cost_router::authorized_attempts::begin_provider_attempt(
                    self.get_name(),
                )
                .await
                {
                    Ok(ordinal) => ordinal,
                    Err(reason) => {
                        let error = ProviderError::NotSent(format!(
                            "{reason}; provider dispatch not started"
                        ));
                        crate::cost_router::authorized_attempts::record_transport_failure(&error);
                        return Err(error);
                    }
                };
            let operation_result =
                crate::cost_router::authorized_attempts::with_active_provider_attempt(
                    attempt_ordinal,
                    operation(),
                )
                .await;
            if let Err(reason) = crate::cost_router::authorized_attempts::finish_provider_attempt(
                attempt_ordinal,
                operation_result.is_ok(),
            )
            .await
            {
                let error =
                    ProviderError::ExecutionError(format!("ambiguous physical attempt; {reason}"));
                crate::cost_router::authorized_attempts::record_transport_failure(&error);
                return Err(error);
            }
            return match operation_result {
                Ok(result) => {
                    crate::cost_router::authorized_attempts::record_transport_success();
                    Ok(result)
                }
                Err(error) => {
                    crate::cost_router::authorized_attempts::record_transport_failure(&error);
                    // Auth retry is separate from transient-error retries: we get
                    // at most 1 credential refresh, independent of max_retries.
                    if matches!(error, ProviderError::Authentication(_)) && !auth_retried {
                        auth_retried = true;
                        match self.refresh_credentials().await {
                            Ok(()) => {
                                let next_attempt = physical_attempts.saturating_add(1);
                                if let Err(reason) =
                                    crate::cost_router::authorized_attempts::authorize_attempt(
                                        next_attempt,
                                    )
                                    .await
                                {
                                    let authorized = crate::cost_router::authorized_attempts::authorized_attempts().unwrap_or_default();
                                    tracing::warn!(
                                        target: "permagent::cost_router::reservation",
                                        provider = %self.get_name(),
                                        authorized_attempts = authorized,
                                        extension_reason = %reason,
                                        attempts_made = physical_attempts,
                                        "auth-refresh retry refused: the cost reservation does not authorize another physical attempt"
                                    );
                                    return Err(unauthorized_retry(error, authorized, &reason));
                                }
                                tracing::warn!(
                                    "Credentials refreshed after auth error, retrying: {:?}",
                                    error
                                );
                                continue;
                            }
                            Err(refresh_err) => {
                                tracing::warn!(
                                    "Credential refresh failed, returning original auth error: {:?}",
                                    refresh_err
                                );
                            }
                        }
                    }

                    let budget = config.retries_for(&error);
                    if should_retry(&error, &config) && attempts < budget {
                        // Each physical retry needs a paid attempt. Extend the
                        // enclosing hold by one only when its count is exhausted;
                        // calls without a reservation keep the full retry budget.
                        let next_attempt = physical_attempts.saturating_add(1);
                        if let Err(reason) =
                            crate::cost_router::authorized_attempts::authorize_attempt(next_attempt)
                                .await
                        {
                            let authorized =
                                crate::cost_router::authorized_attempts().unwrap_or_default();
                            tracing::warn!(
                                target: "permagent::cost_router::reservation",
                                provider = %self.get_name(),
                                authorized_attempts = authorized,
                                extension_reason = %reason,
                                attempts_made = physical_attempts,
                                error = %error,
                                "physical retry refused: the cost reservation for this call does \
                                 not authorize another attempt"
                            );
                            return Err(unauthorized_retry(error, authorized, &reason));
                        }
                        attempts += 1;
                        tracing::warn!(
                            "Request failed, retrying ({}/{}): {:?}",
                            attempts,
                            budget,
                            error
                        );

                        let delay = config.delay_for_error(&error, attempts);

                        let skip_backoff = std::env::var("GOOSE_PROVIDER_SKIP_BACKOFF")
                            .unwrap_or_default()
                            .parse::<bool>()
                            .unwrap_or(false);

                        if skip_backoff {
                            tracing::info!("Skipping backoff due to GOOSE_PROVIDER_SKIP_BACKOFF");
                        } else {
                            tracing::info!("Backing off for {:?} before retry", delay);
                            announce_and_sleep(self.get_name(), &error, delay, attempts, budget)
                                .await;
                        }
                        continue;
                    }

                    Err(error)
                }
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate_limit(retry_delay: Option<Duration>) -> ProviderError {
        ProviderError::RateLimitExceeded {
            details: "Rate limit reached for requests".into(),
            retry_delay,
        }
    }

    /// The exact failure from 2026-08-25: Z.AI 429 with no `Retry-After`,
    /// retried at roughly 1 s, 2 s and 3 s and then given up on — the whole
    /// budget spent inside five seconds against a per-minute quota.
    #[test]
    fn a_rate_limit_with_no_provider_delay_waits_at_least_the_floor() {
        let config = RetryConfig::default();
        for attempt in 1..=RATE_LIMIT_MAX_RETRIES {
            let delay = config.delay_for_error(&rate_limit(None), attempt);
            assert!(
                delay
                    >= Duration::from_millis(
                        (RATE_LIMIT_MIN_RETRY_INTERVAL_MS as f64 * 0.8) as u64
                    ),
                "attempt {attempt} waited only {delay:?}"
            );
        }
    }

    /// Total patience for a rate limit must exceed a minute, so a per-minute
    /// quota has a chance to roll over before we hand the user a failure.
    #[test]
    fn the_rate_limit_budget_covers_more_than_one_quota_window() {
        let config = RetryConfig::default();
        let error = rate_limit(None);
        let budget = config.retries_for(&error);
        assert!(budget >= RATE_LIMIT_MAX_RETRIES, "budget was {budget}");

        // Worst case, with jitter at its lowest.
        let total: Duration = (1..=budget)
            .map(|attempt| config.delay_for_error(&error, attempt))
            .sum();
        assert!(
            total >= Duration::from_secs(60),
            "a rate limit gets only {total:?} of patience"
        );
    }

    /// The provider's own number wins outright — floor included. If Z.AI says
    /// two seconds, we wait two seconds, not twenty.
    #[test]
    fn a_provider_supplied_retry_after_wins_over_the_floor() {
        let config = RetryConfig::default();
        assert_eq!(
            config.delay_for_error(&rate_limit(Some(Duration::from_secs(2))), 1),
            Duration::from_secs(2)
        );
        assert_eq!(
            config.delay_for_error(&rate_limit(Some(Duration::from_secs(300))), 3),
            Duration::from_secs(300)
        );
    }

    /// The floor is for rate limits only. A 5xx keeps the fast schedule — the
    /// point of the change is patience with quotas, not slowness everywhere.
    #[test]
    fn other_errors_keep_the_ordinary_backoff() {
        let config = RetryConfig::default();
        let server_error = ProviderError::ServerError("502".into());
        assert_eq!(config.retries_for(&server_error), config.max_retries());
        let delay = config.delay_for_error(&server_error, 1);
        assert!(delay < Duration::from_secs(5), "got {delay:?}");
    }

    /// A retry loop that sleeps in silence is the bug the status slot exists to
    /// fix. Drives `retry_operation` against a fake 429 and checks that the
    /// wait is visible *while it happens* and gone afterwards.
    // `wait_status` is ONE process-global slot. This test polls it for an
    // announcement that lives 400 ms, and every other test that drives a
    // retry or a contended provider slot publishes and then CLEARS that same
    // slot -- a zero-delay retry does both within microseconds. Unserialized,
    // a neighbour's `clear()` inside the window can erase the announcement
    // before the first poll sees it: the test passes alone and failed once in
    // the full suite with "the wait was never announced". Every slot mutator
    // in the lib binary shares the `provider_wait_status` key.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(provider_wait_status)]
    async fn a_fake_429_is_announced_while_we_wait_and_cleared_after() {
        wait_status::clear();

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_for_op = calls.clone();

        // A real (short) wait rather than a paused clock: `tokio`'s time
        // pausing needs the `test-util` feature, which this crate does not
        // carry, and what is under test is the announcement, not its length.
        let config = RetryConfig::new(2, 20, 2.0, 100).with_rate_limit_floor_ms(400);

        let retrying = tokio::spawn(async move {
            retry_operation(&config, || {
                let calls = calls_for_op.clone();
                async move {
                    if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        Err(rate_limit(None))
                    } else {
                        Ok::<&str, ProviderError>("second attempt succeeded")
                    }
                }
            })
            .await
        });

        // Catch the wait in flight.
        let mut announced = None;
        for _ in 0..400 {
            if let Some(wait) = wait_status::current() {
                announced = Some(wait);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let announced = announced.expect("the wait was never announced");
        assert_eq!(announced.reason, wait_status::WaitReason::RateLimited);
        assert!(
            announced.status_line().contains("rate limit"),
            "{}",
            announced.status_line()
        );

        assert_eq!(retrying.await.unwrap().unwrap(), "second attempt succeeded");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            wait_status::current().is_none(),
            "the status line outlived the wait"
        );
    }

    /// A `RequestFailed` with no recognisable permanent marker stays retryable
    /// under the default config — that is what `transient_only` exists to turn
    /// off. (Before 2026-08-24 this test used a "Bad request (400)" message;
    /// that case is now classified permanent, which is the point of the fix.)
    #[test]
    fn physical_attempt_audit_stops_are_terminal() {
        let config = RetryConfig::default();
        let before_dispatch =
            ProviderError::NotSent("SPEND_GOVERNOR_STOP: physical-attempt audit failure".into());
        let after_dispatch = ProviderError::ExecutionError(
            "ambiguous physical attempt; SPEND_GOVERNOR_STOP: physical-attempt audit failure"
                .into(),
        );
        assert!(!should_retry(&before_dispatch, &config));
        assert!(!should_retry(&after_dispatch, &config));
        let converted: ProviderError =
            anyhow::anyhow!("SPEND_GOVERNOR_STOP: physical-attempt response update failed").into();
        assert!(matches!(converted, ProviderError::ExecutionError(_)));
        assert!(!should_retry(&converted, &config));
    }

    #[test]
    fn stream_decode_is_retried_as_a_network_error() {
        let config = RetryConfig::default();
        let error = ProviderError::stream_decode("error decoding response body");
        assert!(should_retry(&error, &config));
        assert!(!error.is_permanent());
    }

    #[test]
    fn default_config_retries_unclassified_request_failed() {
        let config = RetryConfig::default();
        let error = ProviderError::RequestFailed("Request failed with status 502".into());
        assert!(should_retry(&error, &config));
    }

    #[test]
    fn transient_only_skips_request_failed() {
        let config = RetryConfig::default().transient_only();
        let error = ProviderError::RequestFailed("Request failed with status 502".into());
        assert!(!should_retry(&error, &config));
    }

    #[test]
    fn transient_only_still_retries_server_error() {
        let config = RetryConfig::default().transient_only();
        assert!(should_retry(
            &ProviderError::ServerError("500 internal".into()),
            &config
        ));
    }

    #[test]
    fn transient_only_still_retries_network_error() {
        let config = RetryConfig::default().transient_only();
        assert!(should_retry(
            &ProviderError::NetworkError("connection refused".into()),
            &config
        ));
    }

    #[test]
    fn transient_only_still_retries_rate_limit() {
        let config = RetryConfig::default().transient_only();
        assert!(should_retry(
            &ProviderError::RateLimitExceeded {
                details: "too many requests".into(),
                retry_delay: None,
            },
            &config
        ));
    }

    #[test]
    fn never_retries_auth_errors() {
        let config = RetryConfig::default();
        assert!(!should_retry(
            &ProviderError::Authentication("invalid key".into()),
            &config
        ));
    }

    /// Regression (2026-08-11): with no Ollama installed, one background
    /// request burned all ten retries on exponential backoff against a port
    /// nothing was listening on. This is the exact message that did it.
    #[test]
    fn local_connection_refused_is_not_retried() {
        let config = RetryConfig::default();
        for msg in [
            "Could not connect to localhost:11434 — check your network connection and try again.",
            "Connection refused (os error 61) to 127.0.0.1:11434",
            "tcp connect error: [::1]:8080",
        ] {
            assert!(
                !should_retry(&ProviderError::NetworkError(msg.into()), &config),
                "must fail fast: {msg}"
            );
        }
    }

    /// The 2026-08-23 incident, as a table. Every row is a real status/error-type
    /// pair a provider sends; the boolean is whether the retry layer may try again.
    /// PERMANENT rows cost ~8s of dead wall-clock per turn before this fix.
    #[test]
    fn retry_decision_table() {
        let config = RetryConfig::default();
        let cases: Vec<(&str, ProviderError, bool)> = vec![
            // ── PERMANENT — must never retry ──────────────────────────────
            (
                "anthropic 400 invalid_request_error: credit balance too low",
                ProviderError::CreditsExhausted {
                    details: "Your credit balance is too low to access the Anthropic API. \
                              Please go to Plans & Billing to upgrade or purchase credits."
                        .into(),
                    top_up_url: None,
                },
                false,
            ),
            (
                "400 invalid_request_error, untyped",
                ProviderError::RequestFailed(
                    "Bad request (400): {\"type\":\"invalid_request_error\"}".into(),
                ),
                false,
            ),
            (
                "401 unauthorized",
                ProviderError::Authentication("Authentication failed. Status: 401".into()),
                false,
            ),
            (
                "403 forbidden",
                ProviderError::Authentication("Authentication failed. Status: 403".into()),
                false,
            ),
            (
                "402 payment required",
                ProviderError::CreditsExhausted {
                    details: "payment required".into(),
                    top_up_url: None,
                },
                false,
            ),
            (
                "404 model not found",
                ProviderError::RequestFailed("Resource not found (404): no such model".into()),
                false,
            ),
            (
                "404 endpoint not found",
                ProviderError::EndpointNotFound("models endpoint not found".into()),
                false,
            ),
            (
                "413 payload too large",
                ProviderError::ContextLengthExceeded("input length exceeds limit".into()),
                false,
            ),
            (
                "429 insufficient_quota is billing, not a rate limit",
                ProviderError::CreditsExhausted {
                    details: "insufficient_quota".into(),
                    top_up_url: None,
                },
                false,
            ),
            // ── TRANSIENT — must still retry ──────────────────────────────
            (
                "408 request timeout",
                ProviderError::RequestFailed("Request failed with status 408".into()),
                true,
            ),
            (
                "429 genuine rate limit",
                ProviderError::RateLimitExceeded {
                    details: "too many requests".into(),
                    retry_delay: None,
                },
                true,
            ),
            (
                "500 internal server error",
                ProviderError::ServerError("Server error (500)".into()),
                true,
            ),
            (
                "502 bad gateway",
                ProviderError::ServerError("Server error (502)".into()),
                true,
            ),
            (
                "503 service unavailable",
                ProviderError::ServerError("Server error (503)".into()),
                true,
            ),
            (
                "remote network timeout",
                ProviderError::NetworkError("Request timed out".into()),
                true,
            ),
        ];

        for (label, error, expected) in cases {
            assert_eq!(
                should_retry(&error, &config),
                expected,
                "retry decision wrong for: {label}"
            );
        }
    }

    /// The trap in classifying by message: OpenAI's ordinary 429 rate-limit body
    /// mentions payment and links to `/account/billing`. Matching on "billing"
    /// would turn a throttle — the single most retryable error there is — into a
    /// permanent failure that kills the turn.
    #[test]
    fn a_rate_limit_that_mentions_billing_is_still_retryable() {
        use crate::providers::errors::is_billing_message;
        let openai_429 = "Rate limit reached for gpt-4 in organization org-abc123 on requests \
                          per min (RPM): Limit 3, Used 3. Please try again in 20s. Please add a \
                          payment method to your account to increase your rate limit. Visit \
                          https://platform.openai.com/account/billing to add a payment method.";
        assert!(
            !is_billing_message(openai_429),
            "a throttle body that links to /account/billing must not read as out-of-credit"
        );
        assert!(should_retry(
            &ProviderError::RateLimitExceeded {
                details: openai_429.into(),
                retry_delay: None,
            },
            &RetryConfig::default()
        ));
    }

    /// The genuinely-terminal bodies, from three providers that each say it
    /// differently.
    #[test]
    fn real_billing_bodies_are_recognised() {
        use crate::providers::errors::is_billing_message;
        for body in [
            "Your credit balance is too low to access the Anthropic API. Please go to Plans & \
             Billing to upgrade or purchase credits.",
            "You exceeded your current quota, please check your plan and billing details.",
            "{\"code\":\"insufficient_quota\",\"message\":\"You have run out of credits\"}",
            "402 Payment Required",
            "Insufficient balance on your account.",
        ] {
            assert!(is_billing_message(body), "must read as billing: {body}");
        }
    }

    /// The exact production shape: the whole retry loop must make ZERO extra
    /// attempts on a billing rejection. Before the fix this ran 4 attempts
    /// (1 + 3 retries) with exponential backoff on every single turn.
    #[tokio::test]
    async fn billing_error_costs_zero_retries() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let attempts = AtomicUsize::new(0);
        let config = RetryConfig::default();

        let result: Result<(), ProviderError> = retry_operation(&config, || {
            attempts.fetch_add(1, Ordering::SeqCst);
            async {
                Err(ProviderError::CreditsExhausted {
                    details: "Your credit balance is too low to access the Anthropic API.".into(),
                    top_up_url: None,
                })
            }
        })
        .await;

        assert!(result.is_err());
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "a permanent billing error must be attempted exactly once"
        );
    }

    /// The user-facing sentence must never carry the provider payload: no JSON
    /// braces, no error-type token, no support URL. Session 20260823_4 read the
    /// raw body out loud over TTS.
    #[test]
    fn user_facing_summary_never_leaks_raw_api_error() {
        let raw = "{\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\
                   \"message\":\"Your credit balance is too low to access the Anthropic API. \
                   Please go to Plans & Billing to upgrade or purchase credits.\"}}";
        let err = ProviderError::CreditsExhausted {
            details: raw.to_string(),
            top_up_url: Some("https://console.anthropic.com/settings/billing".into()),
        };
        let summary = err.user_facing_summary();
        for leaked in [
            "invalid_request_error",
            "{",
            "}",
            "https://",
            "console.anthropic.com",
        ] {
            assert!(
                !summary.contains(leaked),
                "user-facing summary leaked {leaked:?}: {summary}"
            );
        }
        assert!(summary.len() < 160, "summary should be one short sentence");
    }

    /// A REMOTE host can be transiently down — that is what retries are for.
    /// This is the case that must not regress when fixing the local one.
    #[test]
    fn remote_network_errors_are_still_retried() {
        let config = RetryConfig::default();
        for msg in [
            "Could not connect to api.example.com — check your network connection and try again.",
            "Connection refused (os error 61) to 100.74.232.95:11434",
            "dns error: failed to lookup address",
        ] {
            assert!(
                should_retry(&ProviderError::NetworkError(msg.into()), &config),
                "must still retry: {msg}"
            );
        }
    }

    #[test]
    fn max_physical_attempts_covers_rate_limit_retry_envelope() {
        assert_eq!(RetryConfig::new(0, 1, 1.0, 1).max_physical_attempts(), 5);
        assert_eq!(RetryConfig::new(7, 1, 1.0, 1).max_physical_attempts(), 8);
    }

    /// Y7 fixture: the smallest thing the blanket `ProviderRetry` impl needs.
    /// `cost_tier` is left at its fail-closed default (`PaidApi`), which is
    /// the case that matters here.
    #[derive(Clone)]
    struct PaidTestProvider;

    #[async_trait::async_trait]
    impl crate::providers::base::Provider for PaidTestProvider {
        fn get_name(&self) -> &str {
            "test-paid"
        }

        fn get_model_config(&self) -> crate::model::ModelConfig {
            crate::model::ModelConfig::new("test-model").unwrap()
        }

        async fn stream(
            &self,
            _model_config: &crate::model::ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[crate::conversation::message::Message],
            _tools: &[rmcp::model::Tool],
        ) -> Result<crate::providers::base::MessageStream, ProviderError> {
            Err(ProviderError::NotImplemented("test fixture".into()))
        }
    }

    #[derive(Clone)]
    struct AuthRefreshTestProvider {
        refreshes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl crate::providers::base::Provider for AuthRefreshTestProvider {
        fn get_name(&self) -> &str {
            "test-auth-refresh"
        }

        fn get_model_config(&self) -> crate::model::ModelConfig {
            crate::model::ModelConfig::new("test-model").unwrap()
        }

        async fn stream(
            &self,
            _model_config: &crate::model::ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[crate::conversation::message::Message],
            _tools: &[rmcp::model::Tool],
        ) -> Result<crate::providers::base::MessageStream, ProviderError> {
            Err(ProviderError::NotImplemented("test fixture".into()))
        }

        async fn refresh_credentials(&self) -> Result<(), ProviderError> {
            self.refreshes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn auth_refresh_retry_is_refused_when_only_first_physical_attempt_is_reserved() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let provider = AuthRefreshTestProvider {
            refreshes: Arc::new(AtomicUsize::new(0)),
        };
        let refreshes = Arc::clone(&provider.refreshes);
        let attempts = Arc::new(AtomicUsize::new(0));
        let operation_attempts = Arc::clone(&attempts);
        let error = crate::cost_router::with_authorized_attempts(1, async move {
            provider
                .with_retry_config(
                    move || {
                        let operation_attempts = Arc::clone(&operation_attempts);
                        async move {
                            operation_attempts.fetch_add(1, Ordering::SeqCst);
                            Err::<(), ProviderError>(ProviderError::Authentication("401".into()))
                        }
                    },
                    RetryConfig::new(3, 0, 1.0, 0),
                )
                .await
                .unwrap_err()
        })
        .await;

        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "auth refresh must not dispatch an unreserved second request"
        );
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        assert!(
            matches!(error, ProviderError::Authentication(_)),
            "preserve auth error class: {error:?}"
        );
        assert!(error.to_string().contains("SPEND_GOVERNOR_STOP"));
    }

    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn auth_retry_is_included_before_transient_retry_authorization() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let provider = AuthRefreshTestProvider {
            refreshes: Arc::new(AtomicUsize::new(0)),
        };
        let attempts = Arc::new(AtomicUsize::new(0));
        let operation_attempts = Arc::clone(&attempts);
        let error = crate::cost_router::with_authorized_attempts(2, async move {
            provider
                .with_retry_config(
                    move || {
                        let operation_attempts = Arc::clone(&operation_attempts);
                        async move {
                            let ordinal = operation_attempts.fetch_add(1, Ordering::SeqCst);
                            match ordinal {
                                0 => Err::<(), ProviderError>(ProviderError::Authentication(
                                    "401".into(),
                                )),
                                _ => Err::<(), ProviderError>(ProviderError::ServerError(
                                    "503".into(),
                                )),
                            }
                        }
                    },
                    RetryConfig::new(3, 0, 1.0, 0),
                )
                .await
                .unwrap_err()
        })
        .await;

        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "the auth retry uses attempt 2; transient retry must request attempt 3"
        );
        assert!(
            matches!(error, ProviderError::ServerError(_)),
            "preserve transient error class: {error:?}"
        );
        assert!(error.to_string().contains("SPEND_GOVERNOR_STOP"));
    }

    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn auth_refresh_retry_remains_available_without_a_reservation() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let provider = AuthRefreshTestProvider {
            refreshes: Arc::new(AtomicUsize::new(0)),
        };
        let refreshes = Arc::clone(&provider.refreshes);
        let attempts = Arc::new(AtomicUsize::new(0));
        let operation_attempts = Arc::clone(&attempts);
        let result = crate::cost_router::with_authorized_attempts_opt(None, async move {
            provider
                .with_retry_config(
                    move || {
                        let operation_attempts = Arc::clone(&operation_attempts);
                        async move {
                            if operation_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                                Err(ProviderError::Authentication("401".into()))
                            } else {
                                Ok(())
                            }
                        }
                    },
                    RetryConfig::new(3, 0, 1.0, 0),
                )
                .await
        })
        .await;

        assert!(result.is_ok());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn retry_authorization_refusal_durably_stops_shared_run_without_extension_authorizer() {
        use crate::cost_router::spend_governor::{self, SpendGovernorConfig};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("retry-refusal.sqlite3");
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, Some(db.to_str().unwrap())),
            (spend_governor::SCOPE_ENV, Some("retry-refusal-scope")),
            (spend_governor::RUN_ID_ENV, Some("retry-refusal-run")),
            (spend_governor::RUN_CEILING_ENV, Some("1")),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
        ]);
        let _governor_env = crate::cost_router::spend_governor::EnvScopeForTest::enter();
        let governor =
            spend_governor::SpendGovernor::new(SpendGovernorConfig::from_env().unwrap().unwrap())
                .unwrap();
        let attempts = AtomicUsize::new(0);
        let error = crate::cost_router::with_authorized_attempts(1, async {
            PaidTestProvider
                .with_retry_config(
                    || async {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        Err::<(), ProviderError>(ProviderError::ServerError("503".into()))
                    },
                    RetryConfig::new(3, 0, 1.0, 0),
                )
                .await
                .unwrap_err()
        })
        .await;

        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(matches!(error, ProviderError::ServerError(_)));
        assert!(error.to_string().contains("SPEND_GOVERNOR_STOP"));
        let stopped = governor.ensure_run_active().unwrap_err();
        assert!(stopped.to_string().contains("retry authorization refused"));
    }

    /// r54 (2026-11-11): inside `spend_governor::optional_call` (a reviewer)
    /// the same refused retry ends that call only: the error carries the
    /// optional-call marker instead of the stop marker and no run stop is
    /// latched.
    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn an_optional_calls_refused_retry_does_not_stop_the_shared_run() {
        use crate::cost_router::spend_governor::{self, SpendGovernorConfig};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("optional-retry-refusal.sqlite3");
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, Some(db.to_str().unwrap())),
            (spend_governor::SCOPE_ENV, Some("optional-retry-scope")),
            (spend_governor::RUN_ID_ENV, Some("optional-retry-run")),
            (spend_governor::RUN_CEILING_ENV, Some("1")),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
        ]);
        let _governor_env = crate::cost_router::spend_governor::EnvScopeForTest::enter();
        let governor =
            spend_governor::SpendGovernor::new(SpendGovernorConfig::from_env().unwrap().unwrap())
                .unwrap();
        let attempts = AtomicUsize::new(0);
        let call = crate::cost_router::with_authorized_attempts(1, async {
            PaidTestProvider
                .with_retry_config(
                    || async {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        Err::<(), ProviderError>(ProviderError::ServerError("503".into()))
                    },
                    RetryConfig::new(3, 0, 1.0, 0),
                )
                .await
                .unwrap_err()
        });
        let error = spend_governor::optional_call(call).await;

        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(matches!(error, ProviderError::ServerError(_)));
        assert!(
            spend_governor::is_optional_call_refusal(&error.to_string()),
            "{error}"
        );
        assert!(
            !error.to_string().contains("SPEND_GOVERNOR_STOP"),
            "{error}"
        );
        governor
            .ensure_run_active()
            .expect("an optional call's refused retry must not stop the run");
    }

    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn durable_run_stop_prevents_an_already_authorized_physical_retry() {
        use crate::cost_router::spend_governor::{self, SpendGovernorConfig};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("stop.sqlite3");
        let db_text = db.to_str().unwrap();
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, Some(db_text)),
            (spend_governor::SCOPE_ENV, Some("retry-stop-scope")),
            (spend_governor::RUN_ID_ENV, Some("retry-stop-run")),
            (spend_governor::RUN_CEILING_ENV, Some("1")),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
        ]);
        let _governor_env = crate::cost_router::spend_governor::EnvScopeForTest::enter();
        let governor =
            spend_governor::SpendGovernor::new(SpendGovernorConfig::from_env().unwrap().unwrap())
                .unwrap();
        let attempts = AtomicUsize::new(0);
        let provider = PaidTestProvider;
        // The enclosing reservation still grants four attempts. A stop from
        // another worker must take precedence over that unused authorization.
        let error = crate::cost_router::with_authorized_attempts(4, async {
            provider
                .with_retry_config(
                    || async {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        governor
                            .stop_run("sibling worker reached the ceiling")
                            .unwrap();
                        Err::<(), ProviderError>(ProviderError::ServerError("503".into()))
                    },
                    RetryConfig::new(3, 0, 1.0, 0),
                )
                .await
                .unwrap_err()
        })
        .await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(matches!(error, ProviderError::NotSent(_)));
        assert!(error.to_string().contains("SPEND_GOVERNOR_STOP:"));
        assert!(error.to_string().contains("sibling worker"));
    }

    /// Count physical attempts made under `authorized` reserved attempts, with
    /// a retry policy that would otherwise make four (1 + 3 retries).
    async fn attempts_under_reservation(authorized: Option<u32>) -> (usize, ProviderError) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let attempts = Arc::new(AtomicUsize::new(0));
        let provider = PaidTestProvider;
        let config = RetryConfig::new(3, 0, 1.0, 0).with_rate_limit_floor_ms(0);
        let counter = Arc::clone(&attempts);
        let error = crate::cost_router::with_authorized_attempts_opt(authorized, async move {
            provider
                .with_retry_config(
                    || {
                        let counter = Arc::clone(&counter);
                        async move {
                            counter.fetch_add(1, Ordering::SeqCst);
                            Err::<(), ProviderError>(ProviderError::ServerError(
                                "upstream 503".into(),
                            ))
                        }
                    },
                    config,
                )
                .await
                .unwrap_err()
        })
        .await;
        (attempts.load(Ordering::SeqCst), error)
    }

    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn retry_extensions_grant_one_attempt_or_report_the_ceiling() {
        use crate::config::GooseMode;
        use crate::cost_router::authorized_attempts::{
            authorized_attempts, extension_calls, with_reservation_attempts,
        };
        use crate::cost_router::budget::{BudgetCeilings, BudgetConfig};
        use crate::session::{CostReservationOutcome, CostTier, SessionManager, SessionType};
        use std::sync::Arc;

        // One extra call, immediate ceiling refusal, and no extension while
        // the initial hold covers the retry policy's entire four-call budget.
        for (reserved, ceiling_attempts, physical, extensions) in
            [(1, 2.5, 2, 2), (1, 1.5, 1, 1), (4, 10.0, 4, 0)]
        {
            let temp = tempfile::tempdir().unwrap();
            let manager = Arc::new(SessionManager::new(temp.path().to_path_buf()));
            let session = manager
                .create_session(
                    temp.path().to_path_buf(),
                    "retry extension".into(),
                    SessionType::SubAgent,
                    GooseMode::Auto,
                )
                .await
                .unwrap();
            let task = manager.begin_budget_task(&session.id).await.unwrap();
            let model = crate::model::ModelConfig::new("glm-4.7")
                .unwrap()
                .with_context_limit(Some(204_800))
                .with_max_tokens(Some(131_072));
            let bound = crate::cost_router::plan_reservation_bound(
                "zai",
                "glm-4.7",
                CostTier::PaidApi,
                &model,
                reserved,
            )
            .unwrap()
            .unwrap();
            let ceiling = bound.amount_usd / f64::from(reserved) * ceiling_attempts;
            let limits = BudgetCeilings {
                soft: 0.0,
                gate: ceiling,
                hard: ceiling,
            };
            let config = BudgetConfig {
                task: limits,
                session: limits,
            };
            let outcome = manager
                .reserve_bounded_provider_invocation(
                    "retry",
                    &session.id,
                    Some(&task),
                    bound,
                    "2099-01-01T00:00:00Z",
                    &config,
                )
                .await
                .unwrap();
            assert!(matches!(outcome, CostReservationOutcome::Granted { .. }));
            with_reservation_attempts(manager, "retry".into(), Some(reserved), async {
                let (attempts, error) = attempts_under_reservation(None).await;
                assert_eq!(attempts, physical);
                assert_eq!(extension_calls(), extensions);
                assert_eq!(authorized_attempts(), Some(physical as u32));
                assert!(matches!(error, ProviderError::ServerError(_)));
                let message = error.to_string();
                if extensions > 0 {
                    assert!(message.contains("upstream 503"), "{message}");
                    assert!(message.contains("not retried"), "{message}");
                    assert!(message.contains("extension refused: Refused"), "{message}");
                    assert!(message.contains("ceiling_usd"), "{message}");
                } else {
                    assert!(!message.contains("not retried"), "{message}");
                }
            })
            .await;
        }
    }

    #[tokio::test]
    async fn native_pretransport_policy_is_rechecked_before_each_physical_retry() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let gate_calls = Arc::new(AtomicUsize::new(0));
        let operation_calls = Arc::new(AtomicUsize::new(0));
        let gate_counter = Arc::clone(&gate_calls);
        let provider = PaidTestProvider;
        let operation_counter = Arc::clone(&operation_calls);
        let gate: crate::cost_router::authorized_attempts::NativePretransportGate =
            Arc::new(move || {
                let n = gate_counter.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if n == 1 {
                        Err(ProviderError::NotSent(
                            "candidate changed before retry transport".into(),
                        ))
                    } else {
                        Ok(())
                    }
                })
            });
        let error = crate::cost_router::authorized_attempts::with_native_pretransport_gate(
            gate,
            provider.with_retry_config(
                move || {
                    let operation_counter = Arc::clone(&operation_counter);
                    async move {
                        operation_counter.fetch_add(1, Ordering::SeqCst);
                        Err::<(), ProviderError>(ProviderError::ServerError("503".into()))
                    }
                },
                RetryConfig::new(3, 0, 1.0, 0).with_rate_limit_floor_ms(0),
            ),
        )
        .await
        .unwrap_err();

        assert!(matches!(error, ProviderError::NotSent(_)));
        assert_eq!(gate_calls.load(Ordering::SeqCst), 2);
        assert_eq!(operation_calls.load(Ordering::SeqCst), 1);
    }

    /// Y7 (harness loop, from Lane A12's Q6): the reservation is an
    /// authorization, so a physical retry it does not cover must not happen —
    /// and the caller must be told that is why, in the error itself, not only
    /// in a log line.
    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn a_retry_beyond_the_reserved_attempts_is_refused_with_an_honest_error() {
        let (attempts, error) = attempts_under_reservation(Some(1)).await;
        assert_eq!(
            attempts, 1,
            "one reserved attempt authorizes exactly one physical request"
        );
        assert!(
            matches!(error, ProviderError::ServerError(_)),
            "the failure keeps its class: {error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("upstream 503"), "{message}");
        assert!(message.contains("not retried"), "{message}");
        assert!(
            message.contains("authorizes 1 physical attempt"),
            "{message}"
        );
        assert!(
            message.contains(crate::cost_router::RESERVE_ATTEMPTS_ENV),
            "the refusal names the knob that would authorize more: {message}"
        );
    }

    /// The reserved count — not the retry policy's budget — is the ceiling.
    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn the_reserved_count_bounds_the_retry_budget() {
        let (attempts, _) = attempts_under_reservation(Some(3)).await;
        assert_eq!(attempts, 3);
    }

    /// No reservation governs the call (local/free work, a provider's own
    /// auxiliary request): the retry policy keeps its whole budget, exactly as
    /// before Y7.
    #[tokio::test]
    #[serial_test::serial(provider_wait_status)]
    async fn an_unreserved_call_keeps_the_full_retry_budget() {
        let (attempts, error) = attempts_under_reservation(None).await;
        assert_eq!(attempts, 4, "1 initial attempt + 3 configured retries");
        assert!(
            !error.to_string().contains("not retried"),
            "nothing to refuse when no hold is at stake: {error}"
        );
    }
}
