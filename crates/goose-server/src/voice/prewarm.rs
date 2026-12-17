//! When to pre-warm the model's prompt cache for a voice session.
//!
//! The provider's prompt cache lives five minutes from its last read. A voice
//! turn after a longer pause pays the whole prefix again (live 2026-12-17: the
//! first turn took 7.2 s to the first token against 3.3 to 4.4 s warm). One
//! zero-output request that writes the same prefix, sent while the owner is
//! still speaking or as the socket connects, moves that cost off the turn.
//!
//! The gate is deliberately conservative: it fires only when the cache is likely
//! cold, at most once per window, never while a turn is running, never twice at
//! once, and not again for a minute after a skip (budget, no voice route).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long the provider keeps a cache entry after its last read.
pub const CACHE_TTL: Duration = Duration::from_secs(300);

/// A cache read or write younger than this is still live with a margin for the
/// pre-warm itself and clock skew. Past it, the next turn is probably cold.
pub const LIKELY_COLD_AFTER: Duration = Duration::from_secs(270);

/// The same margin for the one-hour cache TTL (`CLAUDE_CACHE_TTL=1h`).
pub const LIKELY_COLD_AFTER_ONE_HOUR: Duration = Duration::from_secs(55 * 60);

/// After a skipped prewarm (budget closed, no voice route), do not try again
/// for this long: the answer will not have changed.
pub const SKIP_BACKOFF: Duration = Duration::from_secs(60);

/// The prompt carries an hour-granular date line, so a prewarm written this
/// close to the top of the hour is a different prefix from the turn that
/// follows it.
const HOUR_EDGE_SECS: u32 = 20;

/// True when the cache TTL is configured to one hour.
pub fn one_hour_ttl() -> bool {
    let configured = std::env::var("CLAUDE_CACHE_TTL").ok().or_else(|| {
        permagent::config::Config::global()
            .get_param::<String>("cache_ttl")
            .ok()
    });
    matches!(
        configured.map(|s| s.trim().to_lowercase()).as_deref(),
        Some("1h" | "1hr" | "1hour" | "hour" | "extended" | "long")
    )
}

/// Seconds into the current local hour.
pub fn seconds_into_local_hour() -> u32 {
    use chrono::Timelike;
    let now = chrono::Local::now();
    now.minute() * 60 + now.second()
}

/// Whether a prewarm sent now would land across the hourly date-line change.
pub fn crosses_the_hour(seconds_into_hour: u32) -> bool {
    seconds_into_hour + HOUR_EDGE_SECS >= 3600
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Run,
    SkipRecentRequest,
    SkipInFlight,
    SkipTurnActive,
    SkipBackoff,
    SkipHourEdge,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::SkipRecentRequest => "skip_cache_warm",
            Self::SkipInFlight => "skip_in_flight",
            Self::SkipTurnActive => "skip_turn_active",
            Self::SkipBackoff => "skip_backoff",
            Self::SkipHourEdge => "skip_hour_edge",
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct SessionGate {
    /// The last time a voice request or a pre-warm touched the cache.
    last_cache_touch: Option<Instant>,
    /// The last prewarm that sent nothing (budget closed, no voice route).
    last_skip: Option<Instant>,
    in_flight: bool,
}

impl SessionGate {
    pub fn decide(&self, now: Instant, turn_active: bool) -> Decision {
        self.decide_with(now, turn_active, false, 0)
    }

    /// `decide` for a cache TTL of one hour or five minutes and a clock
    /// position (seconds into the local hour).
    pub fn decide_with(
        &self,
        now: Instant,
        turn_active: bool,
        one_hour: bool,
        seconds_into_hour: u32,
    ) -> Decision {
        if turn_active {
            return Decision::SkipTurnActive;
        }
        if self.in_flight {
            return Decision::SkipInFlight;
        }
        if crosses_the_hour(seconds_into_hour) {
            return Decision::SkipHourEdge;
        }
        if matches!(self.last_skip, Some(at) if now.saturating_duration_since(at) < SKIP_BACKOFF) {
            return Decision::SkipBackoff;
        }
        let cold_after = if one_hour {
            LIKELY_COLD_AFTER_ONE_HOUR
        } else {
            LIKELY_COLD_AFTER
        };
        match self.last_cache_touch {
            Some(at) if now.saturating_duration_since(at) < cold_after => {
                Decision::SkipRecentRequest
            }
            _ => Decision::Run,
        }
    }

    /// A real voice request went out: the cache is warm from here.
    pub fn note_request(&mut self, now: Instant) {
        self.last_cache_touch = Some(now);
    }

    pub fn begin(&mut self) {
        self.in_flight = true;
    }

    /// A pre-warm ended. Only a successful one counts as a cache touch, so a
    /// failure (offline, rate limited) is retried at the next trigger.
    pub fn finish(&mut self, now: Instant, success: bool, skipped: bool) {
        self.in_flight = false;
        if success {
            self.last_cache_touch = Some(now);
        } else if skipped {
            self.last_skip = Some(now);
        }
    }
}

fn gates() -> &'static Mutex<HashMap<String, SessionGate>> {
    static GATES: OnceLock<Mutex<HashMap<String, SessionGate>>> = OnceLock::new();
    GATES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Gates idle this long are dropped so the map does not grow without bound.
const GATE_IDLE_LIMIT: Duration = Duration::from_secs(2 * 3600);

fn prune(map: &mut HashMap<String, SessionGate>, now: Instant) {
    if map.len() < 32 {
        return;
    }
    map.retain(|_, gate| {
        gate.in_flight
            || [gate.last_cache_touch, gate.last_skip]
                .into_iter()
                .flatten()
                .any(|at| now.saturating_duration_since(at) < GATE_IDLE_LIMIT)
    });
}

/// Decide for `session_id` and, on `Run`, mark the pre-warm in flight.
pub fn try_begin(session_id: &str, now: Instant, turn_active: bool) -> Decision {
    try_begin_with(
        session_id,
        now,
        turn_active,
        one_hour_ttl(),
        seconds_into_local_hour(),
    )
}

pub fn try_begin_with(
    session_id: &str,
    now: Instant,
    turn_active: bool,
    one_hour: bool,
    seconds_into_hour: u32,
) -> Decision {
    let mut map = gates().lock().unwrap_or_else(|e| e.into_inner());
    prune(&mut map, now);
    let gate = map.entry(session_id.to_string()).or_default();
    let decision = gate.decide_with(now, turn_active, one_hour, seconds_into_hour);
    if decision == Decision::Run {
        gate.begin();
    }
    decision
}

pub fn finish(session_id: &str, now: Instant, success: bool, skipped: bool) {
    let mut map = gates().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(session_id.to_string())
        .or_default()
        .finish(now, success, skipped);
}

pub fn note_request(session_id: &str, now: Instant) {
    let mut map = gates().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(session_id.to_string())
        .or_default()
        .note_request(now);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_with_no_voice_request_is_cold_and_runs_once() {
        let now = Instant::now();
        let mut gate = SessionGate::default();
        assert_eq!(gate.decide(now, false), Decision::Run);
        gate.begin();
        // A second trigger while the first is running does nothing.
        assert_eq!(gate.decide(now, false), Decision::SkipInFlight);
        gate.finish(now, true, false);
        assert_eq!(
            gate.decide(now + Duration::from_secs(5), false),
            Decision::SkipRecentRequest
        );
    }

    #[test]
    fn a_request_in_the_last_five_minutes_means_no_prewarm() {
        let t0 = Instant::now();
        let mut gate = SessionGate::default();
        gate.note_request(t0);
        assert_eq!(
            gate.decide(t0 + Duration::from_secs(120), false),
            Decision::SkipRecentRequest
        );
        assert_eq!(
            gate.decide(t0 + LIKELY_COLD_AFTER - Duration::from_secs(1), false),
            Decision::SkipRecentRequest
        );
        assert_eq!(gate.decide(t0 + LIKELY_COLD_AFTER, false), Decision::Run);
        assert!(LIKELY_COLD_AFTER < CACHE_TTL);
    }

    #[test]
    fn a_running_turn_blocks_the_prewarm() {
        let gate = SessionGate::default();
        assert_eq!(gate.decide(Instant::now(), true), Decision::SkipTurnActive);
    }

    #[test]
    fn a_failed_prewarm_is_retried_at_the_next_trigger() {
        let t0 = Instant::now();
        let mut gate = SessionGate::default();
        gate.begin();
        gate.finish(t0, false, false);
        assert_eq!(
            gate.decide(t0 + Duration::from_secs(1), false),
            Decision::Run
        );
    }

    #[test]
    fn gates_are_per_session() {
        let now = Instant::now();
        note_request("prewarm-test-a", now);
        assert_eq!(
            try_begin_with("prewarm-test-a", now, false, false, 0),
            Decision::SkipRecentRequest
        );
        assert_eq!(
            try_begin_with("prewarm-test-b", now, false, false, 0),
            Decision::Run
        );
        // b is now in flight until it finishes.
        assert_eq!(
            try_begin_with("prewarm-test-b", now, false, false, 0),
            Decision::SkipInFlight
        );
        finish("prewarm-test-b", now, true, false);
    }

    #[test]
    fn a_skip_backs_off_for_a_minute() {
        let t0 = Instant::now();
        let mut gate = SessionGate::default();
        gate.begin();
        gate.finish(t0, false, true);
        assert_eq!(
            gate.decide(t0 + Duration::from_secs(10), false),
            Decision::SkipBackoff
        );
        assert_eq!(gate.decide(t0 + SKIP_BACKOFF, false), Decision::Run);
    }

    #[test]
    fn a_one_hour_cache_is_cold_after_fifty_five_minutes_not_four() {
        let t0 = Instant::now();
        let mut gate = SessionGate::default();
        gate.note_request(t0);
        let later = t0 + Duration::from_secs(10 * 60);
        assert_eq!(gate.decide_with(later, false, false, 0), Decision::Run);
        assert_eq!(
            gate.decide_with(later, false, true, 0),
            Decision::SkipRecentRequest
        );
        assert_eq!(
            gate.decide_with(t0 + LIKELY_COLD_AFTER_ONE_HOUR, false, true, 0),
            Decision::Run
        );
    }

    #[test]
    fn no_prewarm_in_the_last_seconds_of_the_hour() {
        let gate = SessionGate::default();
        let now = Instant::now();
        assert_eq!(
            gate.decide_with(now, false, false, 3590),
            Decision::SkipHourEdge
        );
        assert_eq!(gate.decide_with(now, false, false, 3500), Decision::Run);
        assert!(crosses_the_hour(3599));
        assert!(!crosses_the_hour(0));
    }

    #[test]
    fn idle_gates_are_pruned() {
        let t0 = Instant::now();
        let mut map: HashMap<String, SessionGate> = HashMap::new();
        for i in 0..40 {
            let mut gate = SessionGate::default();
            gate.note_request(t0);
            map.insert(format!("s{i}"), gate);
        }
        prune(&mut map, t0 + GATE_IDLE_LIMIT + Duration::from_secs(1));
        assert!(map.is_empty());
    }
}
