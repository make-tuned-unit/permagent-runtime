//! Shared request pacing for every session in this process, keyed by
//! provider + model, learned from the provider's own rate-limit signals.
//!
//! B0 run 2026-09-29 (sphinx-10323): the coordinator and three goal workers
//! shared one API key and one tokens-per-minute limit. Each session backed off
//! on its own, blind to the others, and 49 of the coordinator's 71 provider
//! attempts were refused; worker 3 lost 16 of 41. Every request also reserved
//! a large output cap, which the provider counts against the limit at
//! admission, so a handful of concurrent requests was enough to exhaust it.
//!
//! This pacer is **off** for a provider + model until the first rate-limit
//! refusal for it arrives. From then on every request on that key, from any
//! session in the process, is admitted against one rolling one-minute window:
//!
//! - the budget is learned from the refusal itself — the limit the provider
//!   names (`x-ratelimit-limit-tokens`, `anthropic-ratelimit-tokens-limit`,
//!   "Limit 200000" in the message, …; header names are matched by their
//!   parts, never by vendor), less a safety margin; with no limit named, the
//!   load this process had put on the key when it was refused stands in;
//! - a `retry-after` the provider asked for holds every session on the key
//!   until it passes, instead of each session retrying into the same wall;
//! - `remaining` tokens, when named, account for load this process did not
//!   send (another process on the same key);
//! - each admitted request is charged its estimated input plus its output cap
//!   (what the provider reserves at admission); a completed call's charge is
//!   then lowered to what it ACTUALLY consumed, and the ratio of actual to
//!   estimated input refines the estimate for the next request;
//! - when capacity is scarce, a worker's call goes before a coordinator's: a
//!   coordinator waits while a worker is queued, and may use only part of the
//!   budget while workers are active on the key;
//! - after [`RELAX_AFTER`] without a refusal, the key relaxes back to off.
//!
//! The opt-in OpenAI pacer (`openai_pacing`, `PERMAGENT_OPENAI_TPM_BUDGET`) is
//! unchanged and still applies inside the OpenAI adapter when configured.
//! `PERMAGENT_SHARED_PACING=0` turns this one off.

use super::errors::ProviderError;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::sync::{Mutex, Notify};
use tokio::time::Instant;

/// The provider's accounting window.
pub const WINDOW: Duration = Duration::from_secs(60);
/// A key with no refusal for this long goes back to unpaced.
pub const RELAX_AFTER: Duration = Duration::from_secs(120);
/// Fraction of a learned limit this process aims to use.
const TARGET_UTILIZATION: f64 = 0.9;
/// Fraction of the budget a coordinator may use while workers are active on
/// the same key, so its inspection calls cannot starve them.
const COORDINATOR_SHARE_WHEN_CONTENDED: f64 = 0.75;
/// Wait assumed after a refusal that named no retry period.
const DEFAULT_REFUSAL_WAIT: Duration = Duration::from_secs(1);
/// Longest single hold a provider hint may impose on the key.
const MAX_REFUSAL_WAIT: Duration = Duration::from_secs(120);
/// Weight of the newest observation in the input-estimate correction.
const RATIO_WEIGHT: f64 = 0.3;
/// Bounds on the input-estimate correction.
const RATIO_BOUNDS: (f64, f64) = (0.25, 4.0);
/// Re-check interval for a queued coordinator (a worker admission or a
/// settlement wakes it sooner).
const PRIORITY_POLL: Duration = Duration::from_millis(250);

const OFF_SWITCH_KEY: &str = "PERMAGENT_SHARED_PACING";

/// Who is asking. Under pressure [`CallPriority::Worker`] goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPriority {
    /// A dispatched worker, or any ordinary session doing the work itself.
    Worker,
    /// A coordinator whose calls mostly inspect and steer.
    Coordinator,
}

/// What a rate-limit refusal told us, read from the error the provider
/// adapter produced (the in-band event's JSON with its headers, the retry
/// delay, and the message text).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RateLimitSignal {
    pub limit_tokens: Option<u64>,
    pub remaining_tokens: Option<u64>,
    pub reset_tokens: Option<Duration>,
    pub retry_after: Option<Duration>,
    pub used_tokens: Option<u64>,
    pub requested_tokens: Option<u64>,
}

impl RateLimitSignal {
    /// `Some` only for a rate-limit refusal.
    pub fn from_error(err: &ProviderError) -> Option<Self> {
        let ProviderError::RateLimitExceeded {
            details,
            retry_delay,
        } = err
        else {
            return None;
        };
        let mut signal = RateLimitSignal {
            retry_after: *retry_delay,
            ..Default::default()
        };
        let event = details
            .find('{')
            .and_then(|start| details.get(start..))
            .and_then(|json| {
                serde_json::Deserializer::from_str(json)
                    .into_iter::<serde_json::Value>()
                    .next()
                    .and_then(Result::ok)
            });
        let mut message = details.clone();
        if let Some(event) = event.as_ref() {
            if let Some(headers) = event.get("headers").and_then(|h| h.as_object()) {
                for (name, value) in headers {
                    let text = value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string());
                    signal.apply_header(name, &text);
                }
            }
            if let Some(text) = event.get("message").and_then(|m| m.as_str()) {
                message = text.to_string();
            }
        }
        signal.apply_message(&message);
        Some(signal)
    }

    /// One response header, classified by its parts: a `tokens` part plus
    /// `limit` / `remaining` / `reset`; `retry-after(-ms)` on its own.
    pub fn apply_header(&mut self, name: &str, value: &str) {
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if name == "retry-after-ms" {
            if let Ok(ms) = value.parse::<f64>() {
                if ms.is_finite() && ms >= 0.0 {
                    self.retry_after = Some(Duration::from_millis(ms as u64));
                }
            }
            return;
        }
        if name == "retry-after" {
            if self.retry_after.is_none() {
                if let Ok(secs) = value.parse::<f64>() {
                    if secs.is_finite() && secs >= 0.0 {
                        self.retry_after = Some(Duration::from_millis((secs * 1000.0) as u64));
                    }
                }
            }
            return;
        }
        let parts: Vec<&str> = name.split(['-', '_']).collect();
        if !parts.iter().any(|p| p.starts_with("token")) {
            return;
        }
        if parts.contains(&"remaining") {
            self.remaining_tokens = value.parse().ok().or(self.remaining_tokens);
        } else if parts.contains(&"reset") {
            self.reset_tokens = parse_reset(value).or(self.reset_tokens);
        } else if parts.contains(&"limit") {
            self.limit_tokens = value.parse().ok().or(self.limit_tokens);
        }
    }

    /// "Limit 200000, Used 175160, Requested 41120" and similar.
    pub fn apply_message(&mut self, message: &str) {
        let lower = message.to_ascii_lowercase();
        // The first occurrence of `word` followed by a number ("Rate limit
        // reached …" comes before "Limit 200000").
        let number_after = |word: &str| -> Option<u64> {
            lower.match_indices(word).find_map(|(at, _)| {
                let digits: String = lower
                    .get(at + word.len()..)?
                    .trim_start_matches([' ', ':', '='])
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '_')
                    .filter(char::is_ascii_digit)
                    .collect();
                digits.parse().ok()
            })
        };
        if self.limit_tokens.is_none() {
            self.limit_tokens = number_after("limit ");
        }
        if self.used_tokens.is_none() {
            self.used_tokens = number_after("used ");
        }
        if self.requested_tokens.is_none() {
            self.requested_tokens = number_after("requested ");
        }
        if self.retry_after.is_none() {
            self.retry_after = super::errors::retry_delay_from_message(message);
        }
    }
}

/// "52.547s", "120ms", "1m2s", a bare number of seconds, or an RFC 3339
/// instant (time until it).
fn parse_reset(value: &str) -> Option<Duration> {
    if let Ok(secs) = value.parse::<f64>() {
        return (secs.is_finite() && secs >= 0.0)
            .then(|| Duration::from_millis((secs * 1000.0) as u64));
    }
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(value) {
        let delta = at.with_timezone(&chrono::Utc) - chrono::Utc::now();
        return Some(delta.to_std().unwrap_or_default());
    }
    super::errors::retry_delay_from_message(&format!("try again in {value}"))
}

#[derive(Debug, Clone)]
struct Entry {
    id: u64,
    at: Instant,
    charge: u64,
}

/// Outcome of one admission check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    Granted(u64),
    WaitUntil(Instant),
}

/// One provider + model's pacing state. Pure: every method takes `now`.
#[derive(Debug, Clone)]
pub(crate) struct Lane {
    engaged: bool,
    last_refusal: Option<Instant>,
    limit_tokens: Option<u64>,
    learned_budget: Option<u64>,
    blocked_until: Option<Instant>,
    entries: VecDeque<Entry>,
    next_id: u64,
    input_ratio: f64,
    waiting_workers: usize,
    last_worker_admit: Option<Instant>,
}

impl Default for Lane {
    fn default() -> Self {
        Self {
            engaged: false,
            last_refusal: None,
            limit_tokens: None,
            learned_budget: None,
            blocked_until: None,
            entries: VecDeque::new(),
            next_id: 0,
            input_ratio: 1.0,
            waiting_workers: 0,
            last_worker_admit: None,
        }
    }
}

impl Lane {
    fn expire(&mut self, now: Instant) {
        while self
            .entries
            .front()
            .is_some_and(|e| now.saturating_duration_since(e.at) >= WINDOW)
        {
            self.entries.pop_front();
        }
    }

    fn used(&self) -> u64 {
        self.entries.iter().map(|e| e.charge).sum()
    }

    /// Whether pacing is on for this key right now.
    pub(crate) fn is_engaged(&self) -> bool {
        self.engaged
    }

    /// The input estimate corrected by what completed calls actually used.
    pub(crate) fn refined_charge(&self, estimated_input: u64, output_cap: u64) -> u64 {
        ((estimated_input as f64) * self.input_ratio).round() as u64 + output_cap
    }

    /// The budget this process paces to, once engaged.
    pub(crate) fn budget(&self) -> Option<u64> {
        self.limit_tokens
            .map(|limit| ((limit as f64) * TARGET_UTILIZATION) as u64)
            .or(self.learned_budget)
            .map(|b| b.max(1))
    }

    /// A refusal arrived: engage, learn the budget, hold the key for the
    /// period the provider asked for.
    pub(crate) fn observe_refusal(&mut self, signal: &RateLimitSignal, now: Instant) {
        self.expire(now);
        let ours = self.used();
        self.engaged = true;
        self.last_refusal = Some(now);
        if let Some(limit) = signal.limit_tokens.filter(|l| *l > 0) {
            self.limit_tokens = Some(limit);
            // Load on the key this process did not send (another process on
            // the same key) — counted for one window.
            if let Some(remaining) = signal.remaining_tokens {
                let foreign = limit.saturating_sub(remaining).saturating_sub(ours);
                if foreign > 0 {
                    self.next_id += 1;
                    self.entries.push_back(Entry {
                        id: self.next_id,
                        at: now,
                        charge: foreign,
                    });
                }
            }
        } else if self.limit_tokens.is_none() {
            // No limit named, but the provider said how much was in use when
            // it refused: that load is the ceiling. With neither, only the
            // retry-after hold below applies — a budget guessed from this
            // process's own partial view could throttle far below the limit.
            if let Some(used) = signal.used_tokens.filter(|u| *u > 0) {
                let learned = (((used as f64) * TARGET_UTILIZATION) as u64).max(1);
                self.learned_budget = Some(self.learned_budget.map_or(learned, |b| b.min(learned)));
            }
        }
        let wait = signal
            .retry_after
            .unwrap_or(DEFAULT_REFUSAL_WAIT)
            .min(MAX_REFUSAL_WAIT);
        let until = now + wait;
        self.blocked_until = Some(self.blocked_until.map_or(until, |b| b.max(until)));
    }

    /// Admit a request of `charge` tokens for `priority`, or say when to ask
    /// again.
    pub(crate) fn admission(
        &mut self,
        charge: u64,
        priority: CallPriority,
        now: Instant,
    ) -> Admission {
        self.expire(now);
        if self.engaged
            && self
                .last_refusal
                .is_some_and(|at| now.saturating_duration_since(at) >= RELAX_AFTER)
        {
            // Quiet for long enough: back to unpaced.
            self.engaged = false;
            self.blocked_until = None;
        }
        if self.engaged {
            if let Some(until) = self.blocked_until.filter(|until| *until > now) {
                return Admission::WaitUntil(until);
            }
            if priority == CallPriority::Coordinator && self.waiting_workers > 0 {
                return Admission::WaitUntil(now + PRIORITY_POLL);
            }
            if let Some(budget) = self.budget() {
                let workers_active = self
                    .last_worker_admit
                    .is_some_and(|at| now.saturating_duration_since(at) < WINDOW);
                let cap = if priority == CallPriority::Coordinator && workers_active {
                    ((budget as f64) * COORDINATOR_SHARE_WHEN_CONTENDED) as u64
                } else {
                    budget
                };
                let used = self.used();
                // A request larger than the whole budget still goes, alone.
                let fits = used.saturating_add(charge) <= cap || used == 0;
                if !fits {
                    let mut freed = used;
                    let mut at = now + WINDOW;
                    for entry in &self.entries {
                        freed = freed.saturating_sub(entry.charge);
                        at = entry.at + WINDOW;
                        if freed.saturating_add(charge) <= cap || freed == 0 {
                            break;
                        }
                    }
                    return Admission::WaitUntil(at.max(now + Duration::from_millis(1)));
                }
            }
        }
        self.next_id += 1;
        let id = self.next_id;
        self.entries.push_back(Entry {
            id,
            at: now,
            charge,
        });
        if priority == CallPriority::Worker {
            self.last_worker_admit = Some(now);
        }
        Admission::Granted(id)
    }

    /// A completed call reported what it actually consumed: lower its charge
    /// to that, and refine the input estimate.
    pub(crate) fn settle(
        &mut self,
        id: u64,
        estimated_input: u64,
        actual_input: Option<u64>,
        actual_output: Option<u64>,
    ) {
        if let (Some(input), true) = (actual_input, estimated_input > 0) {
            let observed =
                (input as f64 / estimated_input as f64).clamp(RATIO_BOUNDS.0, RATIO_BOUNDS.1);
            self.input_ratio = (self.input_ratio * (1.0 - RATIO_WEIGHT) + observed * RATIO_WEIGHT)
                .clamp(RATIO_BOUNDS.0, RATIO_BOUNDS.1);
        }
        if let (Some(input), Some(output)) = (actual_input, actual_output) {
            let actual = input.saturating_add(output);
            if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
                entry.charge = entry.charge.min(actual);
            }
        }
    }

    /// How long the key is held by a provider-requested wait.
    pub(crate) fn held_for(&self, now: Instant) -> Option<Duration> {
        self.blocked_until
            .filter(|until| self.engaged && *until > now)
            .map(|until| until - now)
    }
}

#[derive(Default)]
struct LaneHandle {
    lane: Mutex<Lane>,
    changed: Notify,
}

type LaneKey = (String, String);

static LANES: LazyLock<std::sync::Mutex<HashMap<LaneKey, Arc<LaneHandle>>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn enabled() -> bool {
    !matches!(
        std::env::var(OFF_SWITCH_KEY)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "false" | "off" | "no"
    )
}

fn handle(provider: &str, model: &str) -> Arc<LaneHandle> {
    let key = (provider.to_ascii_lowercase(), model.to_ascii_lowercase());
    let mut lanes = LANES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(lanes.entry(key).or_default())
}

/// An admitted request. [`PaceTicket::settle`] reports what it consumed; a
/// ticket dropped without settling keeps its full charge for the window.
pub struct PaceTicket {
    handle: Option<Arc<LaneHandle>>,
    id: u64,
    estimated_input: u64,
    /// How long admission waited.
    pub waited: Duration,
}

impl PaceTicket {
    fn unpaced() -> Self {
        Self {
            handle: None,
            id: 0,
            estimated_input: 0,
            waited: Duration::ZERO,
        }
    }

    pub async fn settle(self, actual_input: Option<u64>, actual_output: Option<u64>) {
        if let Some(handle) = self.handle.as_ref() {
            handle.lane.lock().await.settle(
                self.id,
                self.estimated_input,
                actual_input,
                actual_output,
            );
            handle.changed.notify_waiters();
        }
    }
}

/// Admit one request on `provider` + `model`. Returns at once while the key
/// is unpaced; otherwise waits for room. Cancel-safe: dropping the future
/// reserves nothing.
pub async fn admit(
    provider: &str,
    model: &str,
    estimated_input: Option<u64>,
    output_cap: Option<u64>,
    priority: CallPriority,
) -> PaceTicket {
    if !enabled() {
        return PaceTicket::unpaced();
    }
    let handle = handle(provider, model);
    let estimated_input = estimated_input.unwrap_or(0);
    let started = Instant::now();
    let mut queued_as_worker = false;
    let result = loop {
        let changed = handle.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let deadline = {
            let mut lane = handle.lane.lock().await;
            let charge = lane.refined_charge(estimated_input, output_cap.unwrap_or(0));
            match lane.admission(charge, priority, Instant::now()) {
                Admission::Granted(id) => {
                    if queued_as_worker {
                        lane.waiting_workers = lane.waiting_workers.saturating_sub(1);
                    }
                    break id;
                }
                Admission::WaitUntil(at) => {
                    if priority == CallPriority::Worker && !queued_as_worker {
                        queued_as_worker = true;
                        lane.waiting_workers += 1;
                    }
                    at
                }
            }
        };
        let guard = WaitingWorkerGuard {
            handle: &handle,
            active: queued_as_worker,
        };
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {},
            _ = &mut changed => {},
        }
        std::mem::forget(guard);
    };
    let waited = started.elapsed();
    if waited > Duration::from_millis(50) {
        tracing::info!(
            target: "permagent::cost_router",
            provider,
            model,
            waited_ms = waited.as_millis() as u64,
            ?priority,
            "shared pacer held a request for the provider's rate limit"
        );
    }
    handle.changed.notify_waiters();
    PaceTicket {
        handle: Some(handle),
        id: result,
        estimated_input,
        waited,
    }
}

/// Undoes a worker's place in the queue if its admission future is dropped
/// while waiting (cancellation). Forgotten on every normal loop pass.
struct WaitingWorkerGuard<'a> {
    handle: &'a Arc<LaneHandle>,
    active: bool,
}

impl Drop for WaitingWorkerGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Ok(mut lane) = self.handle.lane.try_lock() {
            lane.waiting_workers = lane.waiting_workers.saturating_sub(1);
        } else {
            let handle = Arc::clone(self.handle);
            tokio::spawn(async move {
                let mut lane = handle.lane.lock().await;
                lane.waiting_workers = lane.waiting_workers.saturating_sub(1);
            });
        }
        self.handle.changed.notify_waiters();
    }
}

/// Feed a provider error to the key's pacer. Returns the signal when it was a
/// rate-limit refusal.
pub async fn observe_error(
    provider: &str,
    model: &str,
    err: &ProviderError,
) -> Option<RateLimitSignal> {
    let signal = RateLimitSignal::from_error(err)?;
    if enabled() {
        let handle = handle(provider, model);
        handle
            .lane
            .lock()
            .await
            .observe_refusal(&signal, Instant::now());
        handle.changed.notify_waiters();
    }
    Some(signal)
}

/// Whether `provider` + `model` is being paced (a refusal arrived within
/// [`RELAX_AFTER`]). Lets a caller skip sizing a request while it is not.
pub async fn is_engaged(provider: &str, model: &str) -> bool {
    enabled() && handle(provider, model).lane.lock().await.is_engaged()
}

/// How long `provider` + `model` is held by a provider-requested wait, if at
/// all.
pub async fn held_for(provider: &str, model: &str) -> Option<Duration> {
    if !enabled() {
        return None;
    }
    handle(provider, model)
        .lane
        .lock()
        .await
        .held_for(Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_band(headers: serde_json::Value, message: &str) -> ProviderError {
        ProviderError::RateLimitExceeded {
            details: format!(
                "in-band stream event: Responses API error: {}",
                serde_json::json!({
                    "type": "tokens",
                    "code": "rate_limit_exceeded",
                    "headers": headers,
                    "message": message,
                })
            ),
            retry_delay: Some(Duration::from_millis(4884)),
        }
    }

    /// The refusal the B0 run logged, read generically.
    #[test]
    fn rate_limit_signal_reads_headers_and_message_without_vendor_names() {
        let err = in_band(
            serde_json::json!({
                "retry-after": "5",
                "retry-after-ms": "4884",
                "x-ratelimit-limit-requests": "500",
                "x-ratelimit-limit-tokens": "200000",
                "x-ratelimit-remaining-requests": "499",
                "x-ratelimit-remaining-tokens": "24840",
                "x-ratelimit-reset-requests": "120ms",
                "x-ratelimit-reset-tokens": "52.547s",
            }),
            "Rate limit reached on tokens per min (TPM): Limit 200000, Used 175160, \
             Requested 41120. Please try again in 4.884s.",
        );
        let signal = RateLimitSignal::from_error(&err).expect("a rate limit");
        assert_eq!(signal.limit_tokens, Some(200_000));
        assert_eq!(signal.remaining_tokens, Some(24_840));
        assert_eq!(signal.reset_tokens, Some(Duration::from_millis(52_547)));
        assert_eq!(signal.retry_after, Some(Duration::from_millis(4884)));
        assert_eq!(signal.used_tokens, Some(175_160));
        assert_eq!(signal.requested_tokens, Some(41_120));

        // Another provider's naming, same parts.
        let mut other = RateLimitSignal::default();
        other.apply_header("anthropic-ratelimit-tokens-limit", "80000");
        other.apply_header("anthropic-ratelimit-tokens-remaining", "100");
        other.apply_header("anthropic-ratelimit-requests-limit", "50");
        assert_eq!(other.limit_tokens, Some(80_000));
        assert_eq!(other.remaining_tokens, Some(100));

        assert!(RateLimitSignal::from_error(&ProviderError::ServerError("x".into())).is_none());
    }

    /// Off before any signal: nothing waits, however much is sent.
    #[test]
    fn pacer_is_off_before_any_signal() {
        let mut lane = Lane::default();
        let now = Instant::now();
        for _ in 0..50 {
            assert!(matches!(
                lane.admission(100_000, CallPriority::Coordinator, now),
                Admission::Granted(_)
            ));
        }
        assert!(!lane.is_engaged());
        assert_eq!(lane.budget(), None);
    }

    /// After one refusal: held for the asked wait, then paced to the learned
    /// limit, then relaxed once refusals stop.
    #[test]
    fn pacer_paces_after_a_signal_and_relaxes_after_quiet() {
        let mut lane = Lane::default();
        let start = Instant::now();
        let signal = RateLimitSignal {
            limit_tokens: Some(100_000),
            retry_after: Some(Duration::from_secs(5)),
            ..Default::default()
        };
        lane.observe_refusal(&signal, start);
        assert!(lane.is_engaged());
        assert_eq!(lane.budget(), Some(90_000));
        // Held until the provider's retry-after.
        assert_eq!(
            lane.admission(10_000, CallPriority::Worker, start),
            Admission::WaitUntil(start + Duration::from_secs(5))
        );
        let t = start + Duration::from_secs(5);
        assert!(matches!(
            lane.admission(60_000, CallPriority::Worker, t),
            Admission::Granted(_)
        ));
        // 60k + 40k > 90k: waits until the first request leaves the window.
        assert_eq!(
            lane.admission(40_000, CallPriority::Worker, t),
            Admission::WaitUntil(t + WINDOW)
        );
        assert!(matches!(
            lane.admission(20_000, CallPriority::Worker, t),
            Admission::Granted(_)
        ));
        // Quiet for RELAX_AFTER: unpaced again.
        let later = start + RELAX_AFTER;
        assert!(matches!(
            lane.admission(500_000, CallPriority::Coordinator, later),
            Admission::Granted(_)
        ));
        assert!(!lane.is_engaged());
    }

    /// With no limit named, the load the provider said it refused at becomes
    /// the budget; with no numbers at all only the retry-after hold applies.
    #[test]
    fn pacer_learns_a_budget_from_the_refused_load_when_no_limit_is_named() {
        let mut lane = Lane::default();
        let now = Instant::now();
        lane.observe_refusal(
            &RateLimitSignal {
                used_tokens: Some(100_000),
                retry_after: Some(Duration::ZERO),
                ..Default::default()
            },
            now,
        );
        assert_eq!(lane.budget(), Some(90_000));

        let mut bare = Lane::default();
        bare.observe_refusal(
            &RateLimitSignal {
                retry_after: Some(Duration::from_secs(2)),
                ..Default::default()
            },
            now,
        );
        assert!(bare.is_engaged());
        assert_eq!(bare.budget(), None, "no budget guessed from nothing");
        assert_eq!(
            bare.admission(1_000_000, CallPriority::Worker, now),
            Admission::WaitUntil(now + Duration::from_secs(2))
        );
        assert!(matches!(
            bare.admission(
                1_000_000,
                CallPriority::Worker,
                now + Duration::from_secs(2)
            ),
            Admission::Granted(_)
        ));
    }

    /// Scarce capacity: a queued worker is served before a coordinator.
    #[test]
    fn pacer_serves_workers_before_the_coordinator_when_scarce() {
        let mut lane = Lane::default();
        let start = Instant::now();
        lane.observe_refusal(
            &RateLimitSignal {
                limit_tokens: Some(100_000),
                retry_after: Some(Duration::ZERO),
                ..Default::default()
            },
            start,
        );
        assert!(matches!(
            lane.admission(80_000, CallPriority::Worker, start),
            Admission::Granted(_)
        ));
        // A worker queues for room.
        assert!(matches!(
            lane.admission(40_000, CallPriority::Worker, start),
            Admission::WaitUntil(_)
        ));
        lane.waiting_workers = 1;
        // Room frees up: the coordinator still waits while the worker is queued…
        let later = start + WINDOW;
        assert!(matches!(
            lane.admission(10_000, CallPriority::Coordinator, later),
            Admission::WaitUntil(_)
        ));
        // …and the worker gets it.
        assert!(matches!(
            lane.admission(40_000, CallPriority::Worker, later),
            Admission::Granted(_)
        ));
        lane.waiting_workers = 0;
        // With workers active, a coordinator may use only its share (67.5k
        // of 90k): 40k used + 30k would pass for a worker, not for it.
        assert!(matches!(
            lane.admission(30_000, CallPriority::Coordinator, later),
            Admission::WaitUntil(_)
        ));
        assert!(matches!(
            lane.admission(20_000, CallPriority::Coordinator, later),
            Admission::Granted(_)
        ));
    }

    /// A completed call's actual usage lowers its charge and refines the
    /// estimate of the next request's input.
    #[test]
    fn pacer_refines_its_estimate_from_actual_usage() {
        let mut lane = Lane::default();
        let now = Instant::now();
        assert_eq!(lane.refined_charge(10_000, 25_000), 35_000);
        let Admission::Granted(id) = lane.admission(35_000, CallPriority::Worker, now) else {
            panic!("unpaced lane admits");
        };
        // The request really used 5k input (half the estimate) and 1k output.
        lane.settle(id, 10_000, Some(5_000), Some(1_000));
        assert_eq!(lane.used(), 6_000, "charge lowered to actual consumption");
        assert!(
            lane.refined_charge(10_000, 25_000) < 35_000,
            "the next input estimate is corrected downward"
        );
        // The output cap itself is never changed.
        assert!(lane.refined_charge(0, 25_000) == 25_000);
    }

    #[tokio::test]
    async fn shared_lanes_are_keyed_by_provider_and_model() {
        let a = handle("Fixture-Provider", "Model-A");
        let b = handle("fixture-provider", "model-a");
        let c = handle("fixture-provider", "model-b");
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!Arc::ptr_eq(&a, &c));
        // Unpaced: admission is immediate.
        let ticket = admit(
            "fixture-provider-unpaced",
            "m",
            Some(1_000),
            Some(1_000),
            CallPriority::Coordinator,
        )
        .await;
        assert!(ticket.waited < Duration::from_secs(1));
        ticket.settle(Some(10), Some(10)).await;
    }
}
