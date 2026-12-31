//! Stress scenarios: librarian scheduling window (public seam
//! `routes::librarian::is_in_window_at`). The batch-loop scenarios live
//! in-crate (`crates/goose/src/stress_scenarios/librarian.rs`).

use chrono::{Local, TimeZone};
use permagent_daemon::routes::librarian::{is_in_window_at, LibrarianSchedule};
use permagent_stress::{scenario, Spec};

fn schedule(start: &str, minutes: u32) -> LibrarianSchedule {
    LibrarianSchedule {
        enabled: true,
        start_time: start.into(),
        duration_minutes: minutes,
        model: "stub".into(),
        run_if_launched_in_window: true,
        pruning_enabled: false,
    }
}

/// Precondition: windows that stay inside one calendar day behave.
#[test]
fn l5a_same_day_windows_match_the_clock() {
    scenario!(Spec::new("librarian", 20, 60), |_sb| async move {
        let at = |h, m| Local.with_ymd_and_hms(2026, 11, 24, h, m, 0).unwrap();
        let s = schedule("02:00", 240);
        assert!(!is_in_window_at(&s, at(1, 59)));
        assert!(is_in_window_at(&s, at(2, 0)));
        assert!(is_in_window_at(&s, at(5, 59)));
        assert!(!is_in_window_at(&s, at(6, 0)));
        let late = schedule("20:00", 180);
        assert!(is_in_window_at(&late, at(22, 30)));
    });
}

/// L5: a 22:00 + 240 min window must still be open at 00:30 the next day.
#[test]
#[ignore = "known-broken: routes/librarian/scheduling.rs:145-160 (is_in_window builds the start from today only, so a window that crosses midnight is false after 00:00)"]
fn l5_a_window_crossing_midnight_is_open_after_midnight() {
    scenario!(Spec::new("librarian", 5, 60), |_sb| async move {
        let s = schedule("22:00", 240);
        let before = Local.with_ymd_and_hms(2026, 11, 24, 23, 0, 0).unwrap();
        assert!(is_in_window_at(&s, before), "precondition: open at 23:00");
        let after = Local.with_ymd_and_hms(2026, 11, 25, 0, 30, 0).unwrap();
        assert!(is_in_window_at(&s, after), "the 22:00+240min window is closed at 00:30");
    });
}
