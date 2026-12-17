//! When to pre-warm the model's prompt cache for a voice session.
//!
//! The provider's prompt cache lives five minutes from its last read. A voice
//! turn after a longer pause pays the whole prefix again (live 2026-12-17: the
//! first turn took 7.2 s to the first token against 3.3 to 4.4 s warm). One
//! zero-output request that writes the same prefix, sent while the owner is
//! still speaking or as the socket connects, moves that cost off the turn.
//!
//! The gate is deliberately conservative: it fires only when the cache is likely
//! cold, at most once per window, never while a turn is running, and never twice
//! at once. Every decision is logged by the caller.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long the provider keeps a cache entry after its last read.
pub const CACHE_TTL: Duration = Duration::from_secs(300);

/// A cache read or write younger than this is still live with a margin for the
/// pre-warm itself and clock skew. Past it, the next turn is probably cold.
pub const LIKELY_COLD_AFTER: Duration = Duration::from_secs(270);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Run,
    SkipRecentRequest,
    SkipInFlight,
    SkipTurnActive,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::SkipRecentRequest => "skip_cache_warm",
            Self::SkipInFlight => "skip_in_flight",
            Self::SkipTurnActive => "skip_turn_active",
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct SessionGate {
    /// The last time a voice request or a pre-warm touched the cache.
    last_cache_touch: Option<Instant>,
    in_flight: bool,
}

impl SessionGate {
    pub fn decide(&self, now: Instant, turn_active: bool) -> Decision {
        if turn_active {
            return Decision::SkipTurnActive;
        }
        if self.in_flight {
            return Decision::SkipInFlight;
        }
        match self.last_cache_touch {
            Some(at) if now.saturating_duration_since(at) < LIKELY_COLD_AFTER => {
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
    pub fn finish(&mut self, now: Instant, success: bool) {
        self.in_flight = false;
        if success {
            self.last_cache_touch = Some(now);
        }
    }
}

fn gates() -> &'static Mutex<HashMap<String, SessionGate>> {
    static GATES: OnceLock<Mutex<HashMap<String, SessionGate>>> = OnceLock::new();
    GATES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Decide for `session_id` and, on `Run`, mark the pre-warm in flight.
pub fn try_begin(session_id: &str, now: Instant, turn_active: bool) -> Decision {
    let mut map = gates().lock().unwrap_or_else(|e| e.into_inner());
    let gate = map.entry(session_id.to_string()).or_default();
    let decision = gate.decide(now, turn_active);
    if decision == Decision::Run {
        gate.begin();
    }
    decision
}

pub fn finish(session_id: &str, now: Instant, success: bool) {
    let mut map = gates().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(session_id.to_string())
        .or_default()
        .finish(now, success);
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
        gate.finish(now, true);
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
        gate.finish(t0, false);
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
            try_begin("prewarm-test-a", now, false),
            Decision::SkipRecentRequest
        );
        assert_eq!(try_begin("prewarm-test-b", now, false), Decision::Run);
        // b is now in flight until it finishes.
        assert_eq!(
            try_begin("prewarm-test-b", now, false),
            Decision::SkipInFlight
        );
        finish("prewarm-test-b", now, true);
    }
}
