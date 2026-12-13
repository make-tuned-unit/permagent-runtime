//! Picker close scan — 15:30 America/New_York on cash-equity trading days.
//!
//! Start the user's scanner half an hour before the NYSE close. When the
//! scan finishes, The Financier asks Opus to name at most one surviving
//! pick for tomorrow — or none. Invented tickers are refused.
//!
//! The same pass also runs the exit check on open holdings. Both halves want
//! the same thing — the day's closing bars, once, on a trading day — and this
//! is where that already happens. The exit check ran on an unrelated six-hour
//! ticker before, which meant a notice tied to "the close" could be computed
//! at 04:00 on a Sunday. It still runs there as a safety net, but this is now
//! the primary cadence, and the shared ticker+rule dedupe keeps the two from
//! ever filing the same card twice.

use crate::state::AppState;
use permagent::agent_health::{ErrorClass, Outcome as HealthOutcome};
use permagent::financier_close::{self, DailyPick};
use permagent::overbought;
use permagent::picker;
use permagent::trading_calendar;
use std::sync::Arc;
use std::time::Duration;

const STARTUP_DELAY: Duration = Duration::from_secs(90);
const SCAN_POLL: Duration = Duration::from_secs(20);
const SCAN_BUDGET: Duration = Duration::from_secs(45 * 60);

pub fn spawn(state: Arc<AppState>) {
    tracing::info!(
        target: "permagentd::finance",
        "Picker close scan armed — 15:30 ET trading days, Opus judges, no invented picks"
    );
    tokio::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        loop {
            let now = chrono::Utc::now();
            if trading_calendar::should_scan(now) {
                if let Err(e) = run_once(&state).await {
                    tracing::warn!(target: "permagentd::finance", "close scan skipped: {e}");
                }
            }
            let wait = trading_calendar::sleep_until_next_window(chrono::Utc::now());
            let secs = wait.num_seconds().clamp(15, 30 * 60) as u64;
            tokio::time::sleep(Duration::from_secs(secs)).await;
        }
    });
}

/// The close scan requires an enabled Picker and a configured finance scanner.
/// Without both there is nothing to scan and nothing to judge,
/// and saying so ("no pick tomorrow, set picker_root…") on a profile that never
/// asked for Finance is noise: no desk announces, no none-pick row is written,
/// no notification goes out. The check runs before anything else — including the
/// database — so an unconfigured pass has no side effects at all.
async fn run_when_ready<F, Fut>(enabled: bool, configured: bool, body: F) -> Result<(), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    if !enabled {
        return Ok(());
    }
    if !configured {
        tracing::debug!(
            target: "permagentd::finance",
            "close scan not run: the finance scanner is not configured"
        );
        return Ok(());
    }
    body().await
}

/// A scanner that did not finish is a failure with a stable class, never the
/// scanner's own text.
fn scan_failure(raw: &str) -> HealthOutcome {
    match HealthOutcome::failed_from(raw) {
        HealthOutcome::Failed {
            class: ErrorClass::Other,
        } => HealthOutcome::Failed {
            class: ErrorClass::ScanFailed,
        },
        other => other,
    }
}

/// The judge ran and answered: the day's verdict row is the artifact, whether
/// it named a ticker or judged that none was good enough. (The judge failing
/// is handled above; an unjudged day is never recorded as a success.)
fn judged_outcome(pick: &financier_close::DailyPick) -> HealthOutcome {
    HealthOutcome::Produced {
        artifact: if pick.ticker.is_some() {
            "pick"
        } else {
            "no-pick verdict"
        },
    }
}

async fn run_once(state: &Arc<AppState>) -> Result<(), String> {
    run_when_ready(picker::is_enabled(), picker::is_configured(), || {
        run_scan_pass(state)
    })
    .await
}

async fn run_scan_pass(state: &Arc<AppState>) -> Result<(), String> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| e.to_string())?;
    financier_close::ensure_schema(&pool).await?;
    let day = trading_calendar::session_day(chrono::Utc::now());
    if financier_close::load_for_day(&pool, &day).await?.is_some() {
        return Ok(());
    }

    // The scan is the PICKER's work — its scanner, its universe, its 45-minute
    // budget — and it announced under `financier`, so the Financier's orb lit
    // for a desk it was only waiting on and the Picker's stayed dark through
    // the one thing it does all day (agent-QA D22, misattribution half).
    announce_scan("working");
    let started = start_and_wait().await;
    announce_scan(if started.is_ok() {
        "available"
    } else {
        "error"
    });

    // From here it IS the Financier: Opus reads the survivors, one pick or
    // none, then the exit check on open holdings.
    announce_judgement("working");
    let health: HealthOutcome;
    let pick = match started {
        Err(e) => {
            health = scan_failure(&e.to_string());
            financier_close::none_pick(&day, format!("{e} No pick invented."), 0)
        }
        Ok(()) => {
            // A read error and a market-data outage are NOT "no name cleared
            // the gate": both used to collapse into an empty list and a clean
            // pass.
            match financier_close::surviving_candidates_report().await {
                Err(e) => {
                    health = scan_failure(&e);
                    financier_close::none_pick(&day, format!("{e} No pick invented."), 0)
                }
                Ok((_, stats)) if stats.market_down() => {
                    health = HealthOutcome::Failed {
                        class: ErrorClass::Unreachable,
                    };
                    financier_close::none_pick(
                        &day,
                        "Market data could not be read for any scanner name. No pick for tomorrow.",
                        0,
                    )
                }
                Ok((candidates, _)) if candidates.is_empty() => {
                    // The scanner ran, prices were readable, and nothing cleared the gate.
                    health = HealthOutcome::CleanPass;
                    financier_close::none_pick(
                        &day,
                        "The scanner finished and no name cleared the loop gate. No pick for tomorrow.",
                        0,
                    )
                }
                Ok((candidates, _)) => {
                    match financier_close::judge_with_opus(&day, &candidates).await {
                        Ok(p) => {
                            health = judged_outcome(&p);
                            p
                        }
                        Err(e) => {
                            health = HealthOutcome::failed_from(&e);
                            financier_close::none_pick(&day, e, candidates.len())
                        }
                    }
                }
            }
        }
    };

    // Recorded whether or not the save succeeds: a failed save is a failure
    // too, and it used to return before anything was written.
    let saved = financier_close::save(&pool, &pick).await;
    let health = if saved.is_err() {
        HealthOutcome::Failed {
            class: ErrorClass::Storage,
        }
    } else {
        health
    };
    permagent::agent_health::record(&pool, "financier", health).await;
    saved?;
    emit_pick(&pick);

    // The sell side, on the same closing bars. A failure here must not lose
    // the day's pick, which is already saved: log it and finish.
    match overbought::file_sell_notices(&pool).await {
        Ok(filed) => {
            for message in &filed {
                tracing::info!(target: "permagentd::finance", "sell notice filed: {message}");
            }
        }
        Err(e) => {
            tracing::warn!(target: "permagentd::finance", "exit check skipped: {e}");
        }
    }

    announce_judgement("available");
    Ok(())
}

/// The Picker — the close-scan desk. Its own seat in the World keys off this
/// exact id; the display name matches the roster entry.
fn announce_scan(state: &str) {
    permagent::events::emit(permagent::events::agent_state_changed(
        "picker",
        "The Picker",
        state,
    ));
}

/// The Financier — reads the survivors, names at most one pick, files the
/// exit notices. Separate from the scan so neither desk takes credit for the
/// other's minutes.
fn announce_judgement(state: &str) {
    permagent::events::emit(permagent::events::agent_state_changed(
        "financier",
        "The Financier",
        state,
    ));
}

async fn start_and_wait() -> Result<(), String> {
    picker::ensure_running().await?;
    let status = picker::status().await;
    if !status.reachable {
        return Err(status
            .detail
            .unwrap_or_else(|| "the stock scanner is not running".into()));
    }
    if !status.scan_in_progress {
        picker::start_scan().await?;
    }
    let deadline = tokio::time::Instant::now() + SCAN_BUDGET;
    loop {
        let s = picker::status().await;
        if s.reachable && !s.scan_in_progress {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("the scanner did not finish before the close window ended.".into());
        }
        tokio::time::sleep(SCAN_POLL).await;
    }
}

fn emit_pick(pick: &DailyPick) {
    let (title, body) = financier_close::notify_copy(pick);
    tracing::info!(target: "permagentd::finance", "{title}: {body}");
    permagent::events::emit(permagent::events::proactive_nudge(
        "daily_pick",
        pick.ticker.as_deref().unwrap_or("none"),
        &body,
        1,
        &pick.as_of,
        None,
        None,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `unwrap_or_default()` on a read error and `continue` on every failed
    /// price request both used to end as an empty list, recorded as a clean
    /// pass. A total outage is now distinguishable from "nothing cleared the gate".
    #[test]
    fn a_total_market_data_outage_is_not_a_clean_pass() {
        use permagent::financier_close::SurvivorStats;
        assert!(SurvivorStats {
            asked: 5,
            market_failed: 5
        }
        .market_down());
        assert!(!SurvivorStats {
            asked: 5,
            market_failed: 4
        }
        .market_down());
        assert!(!SurvivorStats {
            asked: 0,
            market_failed: 0
        }
        .market_down());
        assert_eq!(
            scan_failure("top_picks: connection refused"),
            HealthOutcome::Failed {
                class: ErrorClass::Unreachable
            }
        );
    }

    #[test]
    fn a_judged_day_is_the_artifact_and_an_unfinished_scan_is_a_failure() {
        let named = financier_close::none_pick("2026-11-24", "x", 3);
        assert_eq!(
            judged_outcome(&named),
            HealthOutcome::Produced {
                artifact: "no-pick verdict"
            }
        );
        let picked = DailyPick {
            ticker: Some("ABC".into()),
            ..named
        };
        assert_eq!(
            judged_outcome(&picked),
            HealthOutcome::Produced { artifact: "pick" }
        );
        assert_eq!(
            scan_failure("scanner output was not valid json"),
            HealthOutcome::Failed {
                class: ErrorClass::ScanFailed
            }
        );
    }
    use std::sync::atomic::{AtomicBool, Ordering};

    /// F1 (native smoke 2026-10-12): a blank profile got a Financier
    /// notification ("no pick tomorrow… set picker_root… No pick invented.").
    /// Unconfigured means the pass never starts: the body (which announces,
    /// writes the none-pick and notifies) is not even entered, and nothing
    /// reaches the event bus.
    #[tokio::test]
    async fn an_unconfigured_scanner_skips_the_pass_without_announcing() {
        let mut bus = permagent::events::subscribe();
        let entered = AtomicBool::new(false);

        let result = run_when_ready(true, false, || async {
            entered.store(true, Ordering::SeqCst);
            announce_scan("working");
            Ok(())
        })
        .await;

        assert_eq!(result, Ok(()));
        assert!(!entered.load(Ordering::SeqCst), "the pass must not start");
        assert!(
            matches!(
                bus.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ),
            "an unconfigured scanner must emit nothing"
        );
    }

    #[tokio::test]
    async fn a_disabled_picker_skips_the_pass_even_with_a_scanner() {
        let result = run_when_ready(false, true, || async {
            panic!("a disabled Picker must not start a scan");
        })
        .await;
        assert_eq!(result, Ok(()));
    }

    #[tokio::test]
    async fn an_enabled_picker_with_a_configured_scanner_runs_the_pass() {
        let entered = AtomicBool::new(false);
        let result = run_when_ready(true, true, || async {
            entered.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
        assert_eq!(result, Ok(()));
        assert!(entered.load(Ordering::SeqCst));
    }

    /// D22: one pass, two desks. The scan belongs to the Picker and the
    /// judgement to the Financier, and before this every frame in the pass
    /// carried the Financier's id — so Picker work lit the wrong orb and the
    /// Picker's own seat never moved.
    #[tokio::test]
    async fn the_scan_and_the_judgement_announce_as_different_desks() {
        let mut bus = permagent::events::subscribe();
        announce_scan("working");
        announce_judgement("working");

        let mut events = Vec::new();
        for _ in 0..64 {
            match bus.try_recv() {
                Ok(event) => events.push(event),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                    panic!("the event bus closed before the announcements were read")
                }
            }
        }

        for (agent_id, name) in [("picker", "The Picker"), ("financier", "The Financier")] {
            let announced: Vec<_> = events
                .iter()
                .filter(|event| {
                    event.event_type == permagent::events::PermagentEventType::AgentStateChanged
                        && event.payload["agent_id"] == agent_id
                })
                .collect();
            assert_eq!(
                announced.len(),
                1,
                "{name} must announce exactly once; saw {events:?}"
            );
            assert_eq!(announced[0].payload["name"], name);
            assert_eq!(announced[0].payload["state"], "working");
        }
    }
}
