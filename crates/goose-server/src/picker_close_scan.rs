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
/// How long the scan waits for a scanner that is starting to bind its port.
/// `ensure_running` only waits a few seconds (it serves interactive calls);
/// a loaded Mac can take longer. This wait comes before the 45-minute scan
/// budget starts, not out of it.
const SCANNER_UP_BUDGET: Duration = Duration::from_secs(3 * 60);
const SCANNER_UP_POLL: Duration = Duration::from_secs(5);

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
            financier_close::none_pick(&day, format!("{} No pick invented.", with_full_stop(&e)), 0)
        }
        Ok(()) => {
            // A read error and a market-data outage are NOT "no name cleared
            // the gate": both used to collapse into an empty list and a clean
            // pass.
            match financier_close::surviving_candidates_report().await {
                Err(e) => {
                    health = scan_failure(&e);
                    financier_close::none_pick(
                        &day,
                        format!("{} No pick invented.", with_full_stop(&e)),
                        0,
                    )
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

/// `msg` ending in exactly one full stop (or other closing punctuation).
fn with_full_stop(msg: &str) -> String {
    let t = msg.trim_end();
    if t.ends_with(['.', '!', '?']) {
        t.to_string()
    } else {
        format!("{t}.")
    }
}

/// Error answers in a row that end the wait. A scanner warming up can return a
/// 5xx for a moment; the day's pick is not worth losing to one.
const ERROR_ANSWERS_TO_STOP: u32 = 3;
/// The longest the scan waits for another start of the scanner to finish.
const START_LOCK_WAIT: Duration = Duration::from_secs(12 * 60);

/// Poll `fetch` until the scanner is reachable, another service is found on
/// its address, or it has errored three times in a row, for at most `budget`.
/// Returns the final status and how long was waited. Never sleeps when the
/// first check already settles it.
async fn wait_until_reachable<F, Fut>(
    mut fetch: F,
    budget: Duration,
    poll: Duration,
) -> (picker::PickerStatus, Duration)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = picker::PickerStatus>,
{
    let started = tokio::time::Instant::now();
    let deadline = started + budget;
    let mut errors_in_a_row = 0u32;
    loop {
        let status = fetch().await;
        let now = tokio::time::Instant::now();
        if status.answered_status.is_some() {
            errors_in_a_row += 1;
        } else {
            errors_in_a_row = 0;
        }
        if status.reachable
            || status.foreign_service
            || errors_in_a_row >= ERROR_ANSWERS_TO_STOP
            || now >= deadline
        {
            return (status, now - started);
        }
        tokio::time::sleep(poll.min(deadline - now)).await;
    }
}

async fn start_and_wait() -> Result<(), String> {
    start_and_wait_with(
        || picker::ensure_running_outcome_within(START_LOCK_WAIT),
        picker::status,
        picker::start_scan,
        SCANNER_UP_BUDGET,
        SCANNER_UP_POLL,
        SCAN_BUDGET,
        SCAN_POLL,
    )
    .await
}

/// The whole start-and-wait sequence with its three scanner calls injected, so
/// the wiring can be tested without launchd, HTTP or a real scanner.
#[allow(clippy::too_many_arguments)]
async fn start_and_wait_with<E, EF, S, SF, T, TF>(
    ensure: E,
    mut status: S,
    start_scan: T,
    up_budget: Duration,
    up_poll: Duration,
    scan_budget: Duration,
    scan_poll: Duration,
) -> Result<(), String>
where
    E: FnOnce() -> EF,
    EF: std::future::Future<Output = picker::StartOutcome>,
    S: FnMut() -> SF,
    SF: std::future::Future<Output = picker::PickerStatus>,
    T: FnOnce() -> TF,
    TF: std::future::Future<Output = Result<String, String>>,
{
    use picker::StartOutcome;
    let logs = match ensure().await {
        StartOutcome::Failed(e) => return Err(e),
        StartOutcome::Running(_) => None,
        // A scanner launchd is still bringing up is the same wait as one it
        // was just asked to start.
        StartOutcome::Started { logs, .. } | StartOutcome::StillStarting { logs, .. } => logs,
    };
    let (first, waited) = wait_until_reachable(&mut status, up_budget, up_poll).await;
    if waited >= Duration::from_secs(1) {
        tracing::info!(
            target: "permagentd::finance",
            "close scan waited {}s for the scanner to come up",
            waited.as_secs()
        );
    }
    if !first.reachable {
        let said = first.detail.unwrap_or_default();
        if first.foreign_service || first.answered_status.is_some() {
            return Err(format!(
                "the scanner address answered but is not usable: {said}"
            ));
        }
        let logs = logs
            .map(|d| format!(" Its log folder is {}.", d.display()))
            .unwrap_or_default();
        let last = if said.is_empty() {
            String::new()
        } else {
            format!(" Last probe: {said}")
        };
        return Err(format!(
            "the scanner did not come up within {} minutes.{logs}{last}",
            up_budget.as_secs() / 60
        ));
    }
    if !first.scan_in_progress {
        start_scan().await?;
    }
    let deadline = tokio::time::Instant::now() + scan_budget;
    loop {
        let s = status().await;
        if s.reachable && !s.scan_in_progress {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("the scanner did not finish before the close window ended.".into());
        }
        tokio::time::sleep(scan_poll).await;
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

    fn up(reachable: bool) -> picker::PickerStatus {
        picker::PickerStatus {
            reachable,
            ..Default::default()
        }
    }

    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    const UP: Duration = Duration::from_secs(180);
    const POLL: Duration = Duration::from_secs(5);
    const SCAN: Duration = Duration::from_secs(45 * 60);

    /// Runs the wired sequence against fakes. `answers` is consumed one probe
    /// at a time; the last one repeats. Returns the result, how many scans
    /// were started and how many probes were made.
    async fn wired(
        outcome: picker::StartOutcome,
        answers: Vec<picker::PickerStatus>,
    ) -> (Result<(), String>, u32, usize) {
        let scans = Cell::new(0u32);
        let probes = Cell::new(0usize);
        let answers = RefCell::new(answers);
        let r = start_and_wait_with(
            || async { outcome },
            || {
                let i = probes.get();
                probes.set(i + 1);
                let a = answers.borrow();
                let s = a[i.min(a.len() - 1)].clone();
                async move { s }
            },
            || {
                scans.set(scans.get() + 1);
                async { Ok("scan started".to_string()) }
            },
            UP,
            POLL,
            SCAN,
            Duration::from_secs(20),
        )
        .await;
        (r, scans.get(), probes.get())
    }

    fn idle() -> picker::PickerStatus {
        up(true)
    }

    fn started() -> picker::StartOutcome {
        picker::StartOutcome::Started {
            message: "asked launchd".into(),
            logs: Some(PathBuf::from("/data/picker-logs")),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_scan_waits_for_a_slow_scanner_then_starts_exactly_one_scan() {
        let mut answers = vec![up(false); 5];
        answers.push(idle());
        let t0 = tokio::time::Instant::now();
        let (r, scans, _) = wired(started(), answers).await;
        assert_eq!(r, Ok(()));
        assert_eq!(scans, 1);
        assert_eq!(t0.elapsed(), Duration::from_secs(25));
    }

    #[tokio::test(start_paused = true)]
    async fn a_scanner_that_is_still_starting_is_waited_for() {
        let still = picker::StartOutcome::StillStarting {
            message: "still starting".into(),
            logs: None,
        };
        let (r, scans, _) = wired(still, vec![up(false), up(false), idle()]).await;
        assert_eq!(r, Ok(()));
        assert_eq!(scans, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_scanner_that_never_comes_up_gives_the_three_minute_error_and_no_scan() {
        let t0 = tokio::time::Instant::now();
        let (r, scans, _) = wired(started(), vec![up(false)]).await;
        let e = r.unwrap_err();
        assert!(
            e.starts_with("the scanner did not come up within 3 minutes."),
            "{e}"
        );
        assert!(e.contains("/data/picker-logs"), "{e}");
        assert_eq!(scans, 0);
        assert!(t0.elapsed() <= UP);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_start_is_reported_without_waiting() {
        let t0 = tokio::time::Instant::now();
        let (r, scans, probes) = wired(
            picker::StartOutcome::Failed("no checkout".into()),
            vec![idle()],
        )
        .await;
        assert_eq!(r, Err("no checkout".to_string()));
        assert_eq!((scans, probes), (0, 0));
        assert_eq!(t0.elapsed(), Duration::ZERO);
    }

    fn broken() -> picker::PickerStatus {
        picker::PickerStatus {
            answered_status: Some(500),
            detail: Some("scanner answered 500 Internal Server Error".into()),
            ..Default::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn three_error_answers_in_a_row_stop_the_wait_and_say_what_answered() {
        let t0 = tokio::time::Instant::now();
        let (r, scans, probes) = wired(started(), vec![up(false), broken()]).await;
        let e = r.unwrap_err();
        assert!(e.contains("answered 500"), "{e}");
        assert_eq!((scans, probes), (0, 4));
        assert_eq!(t0.elapsed(), POLL * 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_brief_error_while_warming_up_does_not_end_the_wait() {
        let answers = vec![broken(), broken(), up(false), broken(), broken(), idle()];
        let (r, scans, _) = wired(started(), answers).await;
        assert_eq!(r, Ok(()));
        assert_eq!(scans, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn another_service_on_the_address_stops_the_wait() {
        let foreign = picker::PickerStatus {
            foreign_service: true,
            detail: Some("answered, but it is not the finance scanner".into()),
            ..Default::default()
        };
        let (r, scans, probes) = wired(started(), vec![foreign]).await;
        assert!(r.unwrap_err().contains("not the finance scanner"));
        assert_eq!((scans, probes), (0, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_scan_already_in_progress_is_not_started_again() {
        let busy = picker::PickerStatus {
            reachable: true,
            scan_in_progress: true,
            ..Default::default()
        };
        let (r, scans, _) = wired(
            picker::StartOutcome::Running("up".into()),
            vec![busy, idle()],
        )
        .await;
        assert_eq!(r, Ok(()));
        assert_eq!(scans, 0);
    }

    #[test]
    fn a_stored_reason_always_ends_in_a_full_stop() {
        assert_eq!(with_full_stop("it broke"), "it broke.");
        assert_eq!(with_full_stop("it broke. "), "it broke.");
    }

    #[tokio::test(start_paused = true)]
    async fn scanner_wait_succeeds_after_a_few_polls() {
        let mut calls = 0u32;
        let (st, waited) = wait_until_reachable(
            || {
                calls += 1;
                let reachable = calls >= 4;
                async move { up(reachable) }
            },
            Duration::from_secs(180),
            Duration::from_secs(5),
        )
        .await;
        assert!(st.reachable);
        assert_eq!(calls, 4);
        assert_eq!(waited, Duration::from_secs(15));
    }

    #[tokio::test(start_paused = true)]
    async fn scanner_wait_gives_up_at_the_budget() {
        let mut calls = 0u32;
        let (st, waited) = wait_until_reachable(
            || {
                calls += 1;
                async { up(false) }
            },
            Duration::from_secs(180),
            Duration::from_secs(5),
        )
        .await;
        assert!(!st.reachable);
        assert_eq!(waited, Duration::from_secs(180));
        assert_eq!(calls, 37);
    }

    #[tokio::test(start_paused = true)]
    async fn scanner_wait_does_not_sleep_when_already_reachable() {
        let (st, waited) = wait_until_reachable(
            || async { up(true) },
            Duration::from_secs(180),
            Duration::from_secs(5),
        )
        .await;
        assert!(st.reachable);
        assert_eq!(waited, Duration::ZERO);
    }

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
