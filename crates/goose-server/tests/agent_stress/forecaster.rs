//! Stress scenarios: forecaster. The fetcher is the in-tree `FixtureFetcher`
//! (no HTTP); the model host is an `ssh` shim; the clock is injected.
//!
//! Seam used: `forecaster_sweep::run_pass` (extracted from `run_once`, same
//! logic, real fetcher/config/clocks passed by `run_once`).

use chrono::{TimeZone, Utc};
use permagent::forecaster::collect::{self, FixtureFetcher};
use permagent::forecaster::remote::RemoteConfig;
use permagent::forecaster::series::{Series, SeriesStatus};
use permagent::forecaster::store::{self, BindRequest, Point, Verdict};
use permagent::forecaster::{Cadence, Knobs, SourceKind};
use permagent_daemon::forecaster_sweep::{collect_due, forecast_due, run_pass};
use permagent_stress::{scenario, Spec};
use sqlx::{Pool, Sqlite};

async fn pool() -> Pool<Sqlite> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .unwrap();
    permagent::session::spectral_schema::init_spectral_db(&pool)
        .await
        .unwrap();
    pool
}

fn now_local() -> chrono::DateTime<chrono::Local> {
    chrono::Local.with_ymd_and_hms(2026, 8, 24, 9, 0, 0).unwrap()
}

fn now_utc() -> chrono::DateTime<Utc> {
    now_local().with_timezone(&Utc)
}

fn points(n: usize) -> Vec<Point> {
    let start = chrono::NaiveDate::from_ymd_opt(2026, 8, 23).unwrap() - chrono::Duration::days(n as i64 - 1);
    (0..n)
        .map(|i| Point {
            ts: (start + chrono::Duration::days(i as i64)).format("%Y-%m-%d").to_string(),
            value: 100.0 + 10.0 * ((i % 7) as f64) + 0.1 * i as f64,
        })
        .collect()
}

/// An approved daily series with `n` stored points, collected "just now".
async fn active_series(pool: &Pool<Sqlite>, kind: SourceKind, subject: &str, n: usize) -> Series {
    let s = store::bind(
        pool,
        &Knobs::default(),
        BindRequest::new("p1", kind, subject).cadence(Some(Cadence::Daily)),
    )
    .await
    .unwrap();
    store::set_status(pool, &s.id, SeriesStatus::Active).await.unwrap();
    store::append_points(pool, &s.id, &points(n)).await.unwrap();
    store::mark_collected(pool, &s.id, None, now_utc()).await.unwrap();
    store::get(pool, &s.id).await.unwrap().unwrap()
}

async fn forecasts(pool: &Pool<Sqlite>, id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT method FROM forecaster_forecasts WHERE series_id = ?")
        .bind(id)
        .fetch_all(pool)
        .await
        .unwrap()
}

fn no_host() -> RemoteConfig {
    RemoteConfig { enabled: false, ..RemoteConfig::default() }
}

const NPM_BODY: &str = r#"{"package":"vitest","downloads":[
    {"downloads":1200,"day":"2026-08-22"},{"downloads":1310,"day":"2026-08-23"}]}"#;

fn npm_fixture(subject: &str) -> FixtureFetcher {
    let (since, until) = collect::incremental_window(None, now_local().date_naive());
    let bodies: Vec<(String, String)> = collect::plan(SourceKind::Npm, subject, Cadence::Daily, since, until)
        .unwrap()
        .into_iter()
        .map(|r| (r.url, NPM_BODY.to_string()))
        .collect();
    FixtureFetcher::new(bodies)
}

#[test]
#[ignore = "known-broken: goose-server/src/forecaster_sweep.rs:66 (run_pass returns early when nothing was collected, so an existing long-enough series is never forecast)"]
fn r5_a_long_series_with_nothing_due_is_still_forecast_on_the_tick() {
    scenario!(Spec::new("forecaster", 5, 120), |_sb| async move {
        // Precondition on a twin database: this series IS forecastable, and a
        // direct forecast_due produces a labelled forecast.
        let twin = pool().await;
        let t = active_series(&twin, SourceKind::Npm, "vitest", 200).await;
        let pts = store::load_points(&twin, &t.id).await.unwrap();
        assert_eq!(pts.len(), 200);
        assert_eq!(store::verdict_for(&t, pts.len(), now_utc()), Verdict::Forecastable);
        let direct = forecast_due(&twin, &no_host(), now_utc()).await;
        assert_eq!(direct.forecast, 1, "precondition: forecast_due forecasts it: {:?}", direct.errors);

        // The scenario: same state, but through the tick. Nothing is due.
        let pool = pool().await;
        let s = active_series(&pool, SourceKind::Npm, "vitest", 200).await;
        let due = collect_due(&pool, &FixtureFetcher::new([]), &Knobs::default(), now_local()).await;
        assert_eq!((due.collected, due.skipped_not_due, due.errors.len()), (0, 1, 0), "precondition: nothing due");
        run_pass(&pool, &FixtureFetcher::new([]), &Knobs::default(), &no_host(), now_local(), now_utc()).await;
        let made = forecasts(&pool, &s.id).await;
        assert!(!made.is_empty(), "the tick produced no forecast for a series with 200 points and a fresh collector");
    });
}

#[test]
fn r1_backfill_collects_the_fixture_points_and_leaves_no_error() {
    scenario!(Spec::new("forecaster", 20, 120), |_sb| async move {
        let pool = pool().await;
        let s = store::bind(&pool, &Knobs::default(), BindRequest::new("p1", SourceKind::Npm, "vitest").cadence(Some(Cadence::Daily)))
            .await
            .unwrap();
        store::set_status(&pool, &s.id, SeriesStatus::Active).await.unwrap();
        let r = collect_due(&pool, &npm_fixture("vitest"), &Knobs::default(), now_local()).await;
        assert_eq!((r.considered, r.collected, r.points_added), (1, 1, 2), "{:?}", r.errors);
        let got = store::get(&pool, &s.id).await.unwrap().unwrap();
        assert_eq!(got.status, SeriesStatus::Active);
        assert!(got.last_error.is_none());
        assert!(got.last_collected_at.is_some());
    });
}

#[test]
fn r2_one_failing_collector_does_not_stop_the_others_and_is_recorded() {
    scenario!(Spec::new("forecaster", 10, 120), |_sb| async move {
        let pool = pool().await;
        let mut ids = Vec::new();
        for subject in ["vitest", "vite", "esbuild", "rollup", "webpack"] {
            let s = store::bind(&pool, &Knobs::default(), BindRequest::new("p1", SourceKind::Npm, subject).cadence(Some(Cadence::Daily)))
                .await
                .unwrap();
            store::set_status(&pool, &s.id, SeriesStatus::Active).await.unwrap();
            ids.push((subject, s.id));
        }
        // Fixtures for four of the five; "webpack" has none, so it fails.
        let mut bodies = Vec::new();
        for subject in ["vitest", "vite", "esbuild", "rollup"] {
            let (since, until) = collect::incremental_window(None, now_local().date_naive());
            for r in collect::plan(SourceKind::Npm, subject, Cadence::Daily, since, until).unwrap() {
                bodies.push((r.url, NPM_BODY.to_string()));
            }
        }
        let r = collect_due(&pool, &FixtureFetcher::new(bodies), &Knobs::default(), now_local()).await;
        assert_eq!((r.collected, r.errors.len()), (4, 1), "{:?}", r.errors);
        for (subject, id) in &ids {
            let s = store::get(&pool, id).await.unwrap().unwrap();
            if *subject == "webpack" {
                assert!(s.last_error.is_some(), "the dead collector is recorded on the row");
            } else {
                assert!(s.last_error.is_none(), "{subject}");
                assert_eq!(store::load_points(&pool, id).await.unwrap().len(), 2);
            }
        }
    });
}

#[test]
fn r3_the_minimum_history_boundary_refuses_then_forecasts_naming_the_method() {
    scenario!(Spec::new("forecaster", 10, 120), |_sb| async move {
        let min = Cadence::Daily.min_points();
        for (n, should) in [(min - 1, false), (min, true), (min + 1, true)] {
            let pool = pool().await;
            let s = active_series(&pool, SourceKind::Npm, "vitest", n).await;
            let rep = forecast_due(&pool, &no_host(), now_utc()).await;
            let made = forecasts(&pool, &s.id).await;
            if should {
                assert_eq!(rep.forecast, 1, "n={n}: {:?}", rep.errors);
                assert_eq!(made.len(), 1);
                assert!(!made[0].is_empty(), "the stored forecast names its method");
            } else {
                assert_eq!((rep.forecast, rep.refused), (0, 1), "n={n}");
                assert!(made.is_empty(), "n={n}: a forecast was stored below the minimum history");
            }
        }
    });
}

#[test]
fn r4_a_down_or_lying_model_host_degrades_to_a_labelled_baseline() {
    scenario!(Spec::new("forecaster", 3, 180), |sb| async move {
        // Each variant is an `ssh` shim behaviour; the shim also logs the call.
        let variants: [(&str, &str); 4] = [
            ("down", "exit 255"),
            ("garbage", "cat >/dev/null; echo 'NaN NaN not json'"),
            ("empty_array", "cat >/dev/null; echo '[]'"),
            ("nan_values", "cat >/dev/null; echo '[{\"series_id\":\"x#final\",\"point\":[NaN],\"p10\":[],\"p90\":[]}]'"),
        ];
        for (name, body) in variants {
            sb.script_shim("ssh", body);
            let pool = pool().await;
            let s = active_series(&pool, SourceKind::Npm, "vitest", 200).await;
            let cfg = RemoteConfig { enabled: true, ssh_target: "stress@127.0.0.1".into(), ..RemoteConfig::default() };
            let rep = forecast_due(&pool, &cfg, now_utc()).await;
            assert_eq!(rep.forecast, 1, "{name}: {:?}", rep.errors);
            assert!(!rep.model_host_used || name == "nan_values" || name == "empty_array", "{name}: a dead host is not 'used'");
            let made = forecasts(&pool, &s.id).await;
            assert_eq!(made.len(), 1, "{name}");
            assert_ne!(made[0], "timesfm-2.5-200m", "{name}: the baseline must not be labelled as the model");
            let stored: Vec<String> = sqlx::query_scalar("SELECT point_json FROM forecaster_forecasts WHERE series_id = ?")
                .bind(&s.id)
                .fetch_all(&pool)
                .await
                .unwrap();
            assert!(!stored[0].to_lowercase().contains("nan"), "{name}: NaN stored: {}", stored[0]);
        }
    });
}

#[test]
fn r6_malformed_empty_html_and_huge_upstream_bodies_error_not_empty_series() {
    scenario!(Spec::new("forecaster", 10, 120), |_sb| async move {
        for (name, body) in [
            ("empty", String::new()),
            ("html", "<html><body>429 Too Many Requests</body></html>".to_string()),
            ("wrong_shape", "{\"package\":\"vitest\",\"downloads\":\"lots\"}".to_string()),
            ("huge", format!("{{\"package\":\"vitest\",\"downloads\":[{}]}}", "{\"downloads\":1,\"day\":\"2026-08-22\"},".repeat(200_000) + "{\"downloads\":1,\"day\":\"2026-08-23\"}")),
        ] {
            let pool = pool().await;
            let s = store::bind(&pool, &Knobs::default(), BindRequest::new("p1", SourceKind::Npm, "vitest").cadence(Some(Cadence::Daily)))
                .await
                .unwrap();
            store::set_status(&pool, &s.id, SeriesStatus::Active).await.unwrap();
            let (since, until) = collect::incremental_window(None, now_local().date_naive());
            let bodies: Vec<(String, String)> = collect::plan(SourceKind::Npm, "vitest", Cadence::Daily, since, until)
                .unwrap()
                .into_iter()
                .map(|r| (r.url, body.clone()))
                .collect();
            let r = collect_due(&pool, &FixtureFetcher::new(bodies), &Knobs::default(), now_local()).await;
            let got = store::get(&pool, &s.id).await.unwrap().unwrap();
            let pts = store::load_points(&pool, &s.id).await.unwrap();
            if name == "huge" {
                // Must not panic; either points arrive or an error is recorded.
                assert!(!pts.is_empty() || got.last_error.is_some(), "huge: neither points nor an error");
            } else {
                assert_eq!(r.collected, 0, "{name}: a bad body counted as a collection");
                assert!(got.last_error.is_some(), "{name}: the failure must be recorded on the series");
                assert!(pts.is_empty(), "{name}: bad body stored points");
            }
        }
    });
}

#[test]
fn r9_unapproved_and_dismissed_series_are_never_collected() {
    scenario!(Spec::new("forecaster", 20, 120), |_sb| async move {
        let pool = pool().await;
        let proposed = store::bind(&pool, &Knobs::default(), BindRequest::new("p1", SourceKind::Npm, "vitest").cadence(Some(Cadence::Daily)))
            .await
            .unwrap();
        let dismissed = store::bind(&pool, &Knobs::default(), BindRequest::new("p1", SourceKind::Npm, "vite").cadence(Some(Cadence::Daily)))
            .await
            .unwrap();
        store::set_status(&pool, &dismissed.id, SeriesStatus::Dismissed).await.unwrap();
        let mut bodies = Vec::new();
        for subject in ["vitest", "vite"] {
            let (since, until) = collect::incremental_window(None, now_local().date_naive());
            for r in collect::plan(SourceKind::Npm, subject, Cadence::Daily, since, until).unwrap() {
                bodies.push((r.url, NPM_BODY.to_string()));
            }
        }
        let r = collect_due(&pool, &FixtureFetcher::new(bodies), &Knobs::default(), now_local()).await;
        assert_eq!((r.considered, r.collected), (0, 0));
        for id in [&proposed.id, &dismissed.id] {
            assert!(store::load_points(&pool, id).await.unwrap().is_empty());
        }
    });
}

#[test]
fn r10_the_same_points_and_method_forecast_identically() {
    scenario!(Spec::new("forecaster", 20, 120), |_sb| async move {
        let mut seen: Vec<(String, String)> = Vec::new();
        for _ in 0..3 {
            let pool = pool().await;
            let s = active_series(&pool, SourceKind::Npm, "vitest", 200).await;
            forecast_due(&pool, &no_host(), now_utc()).await;
            let row: (String, String) = sqlx::query_as("SELECT method, point_json FROM forecaster_forecasts WHERE series_id = ?")
                .bind(&s.id)
                .fetch_one(&pool)
                .await
                .unwrap();
            seen.push(row);
        }
        assert!(seen.windows(2).all(|w| w[0] == w[1]), "forecast is not deterministic: {seen:?}");
    });
}
