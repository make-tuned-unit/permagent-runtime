//! Lane N (DAG X, ruling 16): best-of-2 ATTEMPTS of one goal, and the process
//! state they share. Not [`super::best_of_n_adapter`], which samples cheap
//! candidates inside a verify-fail loop behind `PERMAGENT_BEST_OF_N_ENABLED`.
//!
//! Switch: `PERMAGENT_BEST_OF=1|2`, default `1` (today's single attempt, byte
//! for byte: nothing here is consulted). With `2`, in `filters` mode and a
//! headless run, the first dispatch of a goal also starts a SECOND, independent
//! attempt of the same goal — the same brief, the same seed, a fresh worktree
//! and its own session, and no sight of the first attempt's transcript or tip.
//! Both tips enter the ordinary attempt-end path (the acceptance filter first),
//! the landing waits for both (or for one to be accepted outright), and
//! `plan_landing` breaks a tie between them with the selector
//! ([`permagent_eval::selector`]).
//!
//! The second attempt is a PARTNER of the goal, not a second goal: the card
//! keeps one claim, one execution receipt and one state, so every
//! one-worker-per-card assumption in the orchestrator keeps holding for the
//! primary. The partner's handles live here, in a registry keyed by card id,
//! beside the orchestrator's `GOAL_WORKERS`. Its end path is
//! `orchestrator::best_of_wiring`; the selector's wiring is in
//! `orchestrator::acceptance_wiring::plan_landing`.
//!
//! This module is the pure half plus the registry: the switch, the decision
//! whether a dispatch gets a partner, the partner registry, the accept
//! hand-off and the run's attempts / selector tally for the `acceptance`
//! receipt. Nothing here touches the database, git or a model.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;

pub use permagent_eval::selector::{parse_best_of, BEST_OF_ENV, BEST_OF_MAX};

use super::goal_engine::GoalKill;

/// Card metadata key recording the goal's partner attempt:
/// `{best_of, partner_session_id, primary_session_id, dispatched_at}`.
pub const BEST_OF_PARTNER_METADATA_KEY: &str = "best_of_partner";

/// Candidate-log key (on the partner's entry) marking it as the partner.
pub const BEST_OF_PARTNER_LOG_KEY: &str = "best_of_partner";

/// How long past its own time bound a waiter gives the partner before it
/// stops waiting (the partner's engine enforces the bound itself; this only
/// covers a join that never returns).
pub const PARTNER_WAIT_GRACE_SECS: u64 = 120;

#[cfg(test)]
thread_local! {
    static BEST_OF_OVERRIDE: std::cell::Cell<Option<u32>> =
        const { std::cell::Cell::new(None) };
}

/// Test-only: force the attempt count on this thread until the guard drops
/// (thread-local, like `acceptance_landing::ModeGuard`; use it in a
/// current-thread runtime test).
#[cfg(test)]
pub(crate) struct BestOfGuard(Option<u32>);

#[cfg(test)]
impl BestOfGuard {
    pub(crate) fn set(n: u32) -> Self {
        Self(BEST_OF_OVERRIDE.with(|cell| cell.replace(Some(n))))
    }
}

#[cfg(test)]
impl Drop for BestOfGuard {
    fn drop(&mut self) {
        BEST_OF_OVERRIDE.with(|cell| cell.set(self.0));
    }
}

/// The configured attempt count ([`BEST_OF_ENV`]): 1 or 2, default 1.
pub fn best_of() -> u32 {
    #[cfg(test)]
    {
        if let Some(n) = BEST_OF_OVERRIDE.with(|cell| cell.get()) {
            return n;
        }
    }
    match crate::config::Config::global().get_param::<Value>(BEST_OF_ENV) {
        Ok(Value::String(text)) => parse_best_of(Some(&text)),
        Ok(Value::Number(n)) => parse_best_of(Some(&n.to_string())),
        _ => 1,
    }
}

/// What the decision to start a partner reads.
#[derive(Debug, Clone, Copy)]
pub struct PartnerFacts {
    /// A headless run (a daemon session never gets a partner).
    pub headless: bool,
    /// `PERMAGENT_ACCEPTANCE_MODE=filters`; legacy mode is untouched.
    pub filters_mode: bool,
    pub best_of: u32,
    /// This is the goal's first attempt.
    pub first_attempt: bool,
    /// The attempt continues from an earlier worker's tip (a re-dispatch).
    pub continued_from_tip: bool,
    /// The attempt is the escalated final attempt, or the zero-progress
    /// breaker's escalation: it carries findings and is a different tier.
    pub escalated: bool,
    /// The goal already has a partner on record.
    pub already_has_partner: bool,
}

/// Pure: whether this dispatch also starts a partner attempt. Only the first,
/// fresh, same-tier attempt of a headless filters-mode goal: a re-dispatch
/// continues from a tip and carries the review's findings, so a second
/// attempt of it would not be independent.
pub fn wants_partner(facts: PartnerFacts) -> bool {
    facts.best_of >= 2
        && facts.headless
        && facts.filters_mode
        && facts.first_attempt
        && !facts.continued_from_tip
        && !facts.escalated
        && !facts.already_has_partner
}

// ── the partner registry ────────────────────────────────────────────────────

struct Partner {
    /// Known once the partner's session exists.
    session_id: Option<String>,
    kill: Option<GoalKill>,
    finished: tokio::sync::watch::Sender<bool>,
    max_wait: Duration,
}

static PARTNERS: LazyLock<Mutex<HashMap<String, Partner>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Which attempt a hand-off names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    /// The goal's own dispatch (the one the card's claim, receipt and
    /// `worker_session_id` name).
    Primary,
    /// The best-of partner.
    Partner,
}

static ACCEPTED: LazyLock<Mutex<HashMap<String, Attempt>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Mark a partner as coming for `card_id` BEFORE its (slow) spawn begins, so a
/// primary that ends first still knows to wait. `max_wait` is the partner's
/// own time bound.
pub fn reserve_partner(card_id: &str, max_wait: Duration) {
    let (finished, _) = tokio::sync::watch::channel(false);
    if let Ok(mut map) = PARTNERS.lock() {
        map.insert(
            card_id.to_string(),
            Partner {
                session_id: None,
                kill: None,
                finished,
                max_wait,
            },
        );
    }
    if let Ok(mut accepted) = ACCEPTED.lock() {
        accepted.remove(card_id);
    }
}

/// Record the partner's session and kill handle once it has spawned.
pub fn attach_partner(card_id: &str, session_id: &str, kill: GoalKill) {
    if let Ok(mut map) = PARTNERS.lock() {
        if let Some(partner) = map.get_mut(card_id) {
            partner.session_id = Some(session_id.to_string());
            partner.kill = Some(kill);
        }
    }
}

/// The partner ended (or never started): release anyone waiting for it.
pub fn finish_partner(card_id: &str) {
    if let Ok(mut map) = PARTNERS.lock() {
        if let Some(partner) = map.remove(card_id) {
            let _ = partner.finished.send(true);
        }
    }
}

/// Whether a partner is reserved or running for `card_id`.
pub fn partner_running(card_id: &str) -> bool {
    PARTNERS.lock().is_ok_and(|map| map.contains_key(card_id))
}

/// The running partner's session id, once it has spawned.
pub fn partner_session(card_id: &str) -> Option<String> {
    PARTNERS
        .lock()
        .ok()
        .and_then(|map| map.get(card_id).and_then(|p| p.session_id.clone()))
}

/// The goal card a running partner's session belongs to. The partner's
/// verification must bind to the goal like the primary's does
/// (`orchestrator::live_goal_worker_card_for_session`).
pub fn card_for_partner_session(session_id: &str) -> Option<String> {
    PARTNERS.lock().ok().and_then(|map| {
        map.iter()
            .find(|(_, p)| p.session_id.as_deref() == Some(session_id))
            .map(|(card, _)| card.clone())
    })
}

/// Stop the partner's worker (its process group, or its cancellation token).
/// The registry entry stays until the partner's own end path calls
/// [`finish_partner`]. Returns whether there was a handle to fire.
pub fn kill_partner(card_id: &str) -> bool {
    PARTNERS
        .lock()
        .is_ok_and(|map| match map.get(card_id).and_then(|p| p.kill.as_ref()) {
            Some(kill) => {
                kill.kill();
                true
            }
            None => false,
        })
}

/// How a wait for the partner ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartnerWait {
    /// There was no partner, or it has ended.
    Done,
    /// The wait ran out with the partner still running.
    TimedOut,
}

/// Wait for the goal's partner to end. Returns at once when there is none.
pub async fn wait_for_partner(card_id: &str) -> PartnerWait {
    let (mut rx, max_wait) = {
        let Ok(map) = PARTNERS.lock() else {
            return PartnerWait::Done;
        };
        match map.get(card_id) {
            Some(partner) => (partner.finished.subscribe(), partner.max_wait),
            None => return PartnerWait::Done,
        }
    };
    let limit = max_wait + Duration::from_secs(PARTNER_WAIT_GRACE_SECS);
    let wait = async {
        loop {
            if *rx.borrow() {
                return;
            }
            if rx.changed().await.is_err() {
                // The sender is gone: the partner ended.
                return;
            }
        }
    };
    match tokio::time::timeout(limit, wait).await {
        Ok(()) => PartnerWait::Done,
        Err(_) => PartnerWait::TimedOut,
    }
}

/// Record that `by` holds an outright acceptance for `card_id`: the other
/// attempt is being stopped and must not settle the goal.
pub fn mark_accepted(card_id: &str, by: Attempt) {
    if let Ok(mut accepted) = ACCEPTED.lock() {
        accepted.insert(card_id.to_string(), by);
    }
}

/// Who holds the goal's outright acceptance, if anyone.
pub fn accepted_by(card_id: &str) -> Option<Attempt> {
    ACCEPTED
        .lock()
        .ok()
        .and_then(|accepted| accepted.get(card_id).copied())
}

// ── the run's tally, for the `acceptance` receipt ───────────────────────────

static ATTEMPTS: AtomicU64 = AtomicU64::new(0);

static SELECTORS: LazyLock<Mutex<BTreeSet<String>>> = LazyLock::new(|| Mutex::new(BTreeSet::new()));

/// Count one worker attempt dispatched in this process (a partner included).
pub fn note_attempt() {
    ATTEMPTS.fetch_add(1, Ordering::Relaxed);
}

/// Count a selector rule that broke a tie in this process.
pub fn note_selector(rule: &str) {
    if let Ok(mut rules) = SELECTORS.lock() {
        rules.insert(rule.to_string());
    }
}

/// `best_of=<N> attempts=<K> selector=<rule[+rule]|none>`, the suffix of the
/// `acceptance` receipt line (`permagent_eval::harness_log::BestOfReceipt`).
pub fn receipt_suffix() -> String {
    let selector = SELECTORS
        .lock()
        .map(|rules| rules.iter().cloned().collect::<Vec<_>>().join("+"))
        .unwrap_or_default();
    format!(
        "best_of={} attempts={} selector={}",
        best_of(),
        ATTEMPTS.load(Ordering::Relaxed),
        if selector.is_empty() {
            "none"
        } else {
            selector.as_str()
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> PartnerFacts {
        PartnerFacts {
            headless: true,
            filters_mode: true,
            best_of: 2,
            first_attempt: true,
            continued_from_tip: false,
            escalated: false,
            already_has_partner: false,
        }
    }

    #[test]
    fn n1_only_a_fresh_first_headless_filters_attempt_gets_a_partner() {
        assert!(wants_partner(facts()));
        // BEST_OF=1 (today's behaviour) never does.
        assert!(!wants_partner(PartnerFacts {
            best_of: 1,
            ..facts()
        }));
        for off in [
            PartnerFacts {
                headless: false,
                ..facts()
            },
            PartnerFacts {
                filters_mode: false,
                ..facts()
            },
            PartnerFacts {
                first_attempt: false,
                ..facts()
            },
            PartnerFacts {
                continued_from_tip: true,
                ..facts()
            },
            PartnerFacts {
                escalated: true,
                ..facts()
            },
            PartnerFacts {
                already_has_partner: true,
                ..facts()
            },
        ] {
            assert!(!wants_partner(off), "{off:?}");
        }
    }

    #[test]
    #[serial_test::serial(headless_dispatch_policy, receipts_global_registry, routing_env)]
    fn n1_the_switch_defaults_to_one_and_the_guard_overrides_it() {
        assert_eq!(best_of(), 1);
        {
            let _guard = BestOfGuard::set(2);
            assert_eq!(best_of(), 2);
        }
        assert_eq!(best_of(), 1);
    }

    #[tokio::test]
    async fn n1_a_waiter_is_released_when_the_partner_finishes() {
        let card = "n1-wait-card";
        assert_eq!(wait_for_partner(card).await, PartnerWait::Done);
        reserve_partner(card, Duration::from_secs(5));
        assert!(partner_running(card));
        attach_partner(card, "n1-wait-session", GoalKill::None);
        assert_eq!(
            card_for_partner_session("n1-wait-session").as_deref(),
            Some(card)
        );
        let waiter = tokio::spawn(async move { wait_for_partner("n1-wait-card").await });
        tokio::task::yield_now().await;
        finish_partner(card);
        assert_eq!(waiter.await.unwrap(), PartnerWait::Done);
        assert!(!partner_running(card));
        assert_eq!(card_for_partner_session("n1-wait-session"), None);
    }

    #[test]
    fn n1_an_acceptance_is_remembered_until_a_new_partner_is_reserved() {
        let card = "n1-accept-card";
        assert_eq!(accepted_by(card), None);
        mark_accepted(card, Attempt::Partner);
        assert_eq!(accepted_by(card), Some(Attempt::Partner));
        reserve_partner(card, Duration::from_secs(1));
        assert_eq!(accepted_by(card), None);
        finish_partner(card);
    }

    #[test]
    fn n3_the_receipt_suffix_names_the_knob_the_attempts_and_the_selector() {
        let suffix = receipt_suffix();
        assert!(suffix.starts_with("best_of=1 attempts="), "{suffix}");
        assert!(suffix.contains(" selector="), "{suffix}");
        // It parses as the acceptance receipt's suffix.
        let parsed = permagent_eval::harness_log::scan(&format!(
            "receipt acceptance mode=filters pass=0 unverified=0 fail=0 {suffix}"
        ));
        assert!(parsed.acceptance.is_some(), "{suffix}");
        assert!(parsed.best_of.is_some(), "{suffix}");
    }
}
