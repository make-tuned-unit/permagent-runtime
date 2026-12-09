//! The Forecaster's collection pass.
//!
//! Reads approved series out of the registry, asks each one's source for the
//! window it does not already have, and appends what comes back. It never
//! approves a series, never invents a subject, and never calls a model — this
//! pass is HTTP and arithmetic, in the same spirit as `growth_sweep`.
//!
//! **Cadence is a knob, and its default is weekly.** Direction does not move on
//! a one-day scale, and weekly halves the row count. The loop still ticks
//! hourly so that a machine asleep on Sunday night collects on Monday rather
//! than skipping the week — the schedule is "at least this often", not "only
//! then". Sunday after 22:00 local is the *preferred* window, which is what
//! pulls a fresh install onto Sunday night and keeps it there.
//!
//! **A dead collector is recorded, not swallowed.** `store::mark_collected`
//! stores the error on the series, because a collector that silently stopped
//! reads exactly like a market that stopped moving, and those are different
//! answers.

use crate::state::AppState;
use chrono::{Datelike, Timelike};
use permagent::agent_health::{classify_error, ErrorClass, Outcome as HealthOutcome};
use permagent::forecaster::collect::{self, Fetcher};
use permagent::forecaster::store;
use permagent::forecaster::{CollectionCadence, Knobs, SourceKind};
use std::sync::Arc;
use std::time::Duration;

/// Let boot settle. Nothing here is due more often than once a day, and the
/// first pass of a fresh install may make hundreds of backfill requests.
const STARTUP_DELAY: Duration = Duration::from_secs(600);

/// Check hourly, collect when due. The tick is not the cadence.
const TICK: Duration = Duration::from_secs(3600);

/// The window a weekly pass prefers to land in: Sunday, 22:00 local onward.
const PREFERRED_WEEKDAY: chrono::Weekday = chrono::Weekday::Sun;
const PREFERRED_HOUR: u32 = 22;

pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        loop {
            run_once(&state).await;
            tokio::time::sleep(TICK).await;
        }
    });
}

async fn run_once(state: &AppState) {
    let pool = match state.session_manager().pool_clone().await {
        Ok(pool) => pool,
        Err(e) => {
            tracing::debug!(target: "permagentd::forecaster", "collection pass skipped: {e}");
            return;
        }
    };
    let knobs = Knobs::load();
    let fetcher = match collect::HttpFetcher::new() {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(target: "permagentd::forecaster", "no HTTP client: {e}");
            permagent::agent_health::record(
                &pool,
                FORECASTER_AGENT_ID,
                HealthOutcome::Failed {
                    class: ErrorClass::Unreachable,
                },
            )
            .await;
            return;
        }
    };
    let remote_cfg = permagent::forecaster::remote::RemoteConfig::load();
    tick(&pool, &fetcher, &knobs, chrono::Local::now(), || {
        forecast_due(&pool, &remote_cfg, chrono::Utc::now())
    })
    .await;
}

/// One pass: collect what is due, forecast what is now long enough, and write
/// ONE health record for the tick. Two records in one tick (collection
/// `Produced`, then forecast `Failed`) made the streak swing between 0 and 1 and
/// never reach "failing", so a dead model host read healthy behind collected
/// data. The forecast, the deliverable, takes precedence ([`tick_outcome`]).
///
/// `forecast_step` is a parameter so a test can drive the real tick with a model
/// host that is down.
pub async fn tick<F, Fut>(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    fetcher: &dyn Fetcher,
    knobs: &Knobs,
    now: chrono::DateTime<chrono::Local>,
    forecast_step: F,
) -> Option<HealthOutcome>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ForecastReport>,
{
    let report = collect_due(pool, fetcher, knobs, now).await;
    let collection = collection_outcome(&report);
    if report.considered == 0 {
        // Most passes find nothing due. A log line per tick would bury the
        // ones that actually collected something.
        return record_tick(pool, None, collection).await;
    }
    if report.collected > 0 {
        tracing::info!(
            target: "permagentd::forecaster",
            considered = report.considered,
            collected = report.collected,
            points = report.points_added,
            "market collection pass"
        );
    }
    for error in &report.errors {
        tracing::warn!(target: "permagentd::forecaster", "collection error: {error}");
    }

    // Forecast whatever is now long enough. Separate from collection so a
    // failing collector cannot stop an existing series being forecast, and a
    // down model host cannot stop collection.
    let f = forecast_step().await;
    if f.forecast > 0 || !f.errors.is_empty() {
        tracing::info!(
            target: "permagentd::forecaster",
            forecast = f.forecast,
            refused = f.refused,
            model_host = f.model_host_used,
            methods = ?f.method_mix,
            "market forecasting pass"
        );
    }
    record_tick(pool, forecast_outcome(f.forecast, &f.errors), collection).await
}

async fn record_tick(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    forecast: Option<HealthOutcome>,
    collection: Option<HealthOutcome>,
) -> Option<HealthOutcome> {
    let outcome = tick_outcome(forecast, collection);
    if let Some(outcome) = &outcome {
        permagent::agent_health::record(pool, FORECASTER_AGENT_ID, outcome.clone()).await;
    }
    outcome
}

/// The one outcome a tick records: a forecast failure dominates, then a
/// forecast produced, then whatever collection did.
fn tick_outcome(
    forecast: Option<HealthOutcome>,
    collection: Option<HealthOutcome>,
) -> Option<HealthOutcome> {
    forecast.or(collection)
}

const FORECASTER_AGENT_ID: &str = "forecaster";

/// How the forecasting step ended. `None` when nothing was due and nothing
/// failed. Errors with no forecast produced are a failure (a refused series, a
/// model host that is down).
fn forecast_outcome(forecast: usize, errors: &[String]) -> Option<HealthOutcome> {
    if forecast > 0 {
        Some(HealthOutcome::Produced {
            artifact: "forecasts",
        })
    } else {
        errors.first().map(|first| HealthOutcome::Failed {
            class: classify_error(first),
        })
    }
}

/// How a collection pass ended, for the agent-health record. `None` when there
/// are no approved series at all: nothing was asked of the Forecaster, so the
/// honest state is "never run", not a pass or a failure. A pass where every
/// due series failed is a failure; one where all series were fresh is idle.
fn collection_outcome(report: &CollectionReport) -> Option<HealthOutcome> {
    if report.considered == 0 && report.errors.is_empty() {
        return None;
    }
    if report.collected > 0 {
        return Some(HealthOutcome::Produced {
            artifact: "market data",
        });
    }
    match report.errors.first() {
        Some(first) => Some(HealthOutcome::Failed {
            class: match classify_error(first) {
                ErrorClass::Other => ErrorClass::NothingCollected,
                class => class,
            },
        }),
        None => Some(HealthOutcome::NothingDue),
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct CollectionReport {
    pub considered: usize,
    pub collected: usize,
    pub points_added: usize,
    pub skipped_not_due: usize,
    pub errors: Vec<String>,
}

/// Is this series due, given the knob and the clock?
///
/// Split out and pure so the schedule is testable without waiting a week.
pub fn is_due(
    cadence: CollectionCadence,
    last_collected_at: Option<&str>,
    now: chrono::DateTime<chrono::Local>,
) -> bool {
    let Some(last) = last_collected_at
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&chrono::Local))
    else {
        // Never collected: due now. A bind that waits a week to show its
        // backfill looks broken.
        return true;
    };
    let elapsed = now - last;
    match cadence {
        CollectionCadence::Daily => elapsed >= chrono::Duration::hours(20),
        CollectionCadence::Weekly => {
            if elapsed >= chrono::Duration::days(7) {
                return true;
            }
            // Pull the schedule onto Sunday night and hold it there, without
            // ever letting a series go more than eight days stale.
            elapsed >= chrono::Duration::days(6)
                && now.weekday() == PREFERRED_WEEKDAY
                && now.hour() >= PREFERRED_HOUR
        }
    }
}

/// Collect every active series that is due. Exposed for tests, which drive it
/// with a fixture fetcher and a fixed clock.
pub async fn collect_due(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    fetcher: &dyn Fetcher,
    knobs: &Knobs,
    now: chrono::DateTime<chrono::Local>,
) -> CollectionReport {
    let mut report = CollectionReport::default();
    let series = match store::active_series(pool).await {
        Ok(s) => s,
        Err(e) => {
            report.errors.push(format!("read registry: {e}"));
            return report;
        }
    };
    report.considered = series.len();
    let today = now.date_naive();
    let collected_at = now.with_timezone(&chrono::Utc);
    for s in series {
        if !is_due(knobs.cadence, s.last_collected_at.as_deref(), now) {
            report.skipped_not_due += 1;
            continue;
        }
        // Equity closes stay a read-time dependency unless the user says
        // otherwise: `market_data.rs` already documents that endpoint as
        // unsupported, and writing months of it here would make it durable.
        if s.source_kind == SourceKind::EquityClose && !knobs.persist_equity_closes {
            report.skipped_not_due += 1;
            continue;
        }
        let last_ts = match store::load_points(pool, &s.id).await {
            Ok(points) => points.last().map(|p| p.ts.clone()),
            Err(e) => {
                report.errors.push(format!("{}: {e}", s.label));
                continue;
            }
        };
        let (since, until) = collect::incremental_window(last_ts.as_deref(), today);
        let outcome =
            collect::collect(fetcher, s.source_kind, &s.subject, s.cadence, since, until).await;
        match outcome {
            Ok(got) => match store::append_points(pool, &s.id, &got.points).await {
                Ok(n) => {
                    report.collected += 1;
                    report.points_added += n;
                    let _ = store::mark_collected(pool, &s.id, None, collected_at).await;
                }
                Err(e) => {
                    report.errors.push(format!("{}: {e}", s.label));
                    let _ = store::mark_collected(pool, &s.id, Some(&e), collected_at).await;
                }
            },
            Err(e) => {
                let msg = e.to_string();
                report.errors.push(format!("{}: {msg}", s.label));
                // Recorded on the row, so `forecaster_series` and the Market
                // card can say "collector stale" with the reason attached.
                let _ = store::mark_collected(pool, &s.id, Some(&msg), collected_at).await;
            }
        }
    }
    report
}

/// The weekly forecasting pass: score every forecastable series, offer TimesFM
/// as a candidate where the host is up, and record the winner with its method.
///
/// The model runs on another machine. If it is unreachable, hung, or not
/// installed, every series here is served by the Rust baseline and **labelled**
/// as the baseline — it is never run locally instead. That is the whole point
/// of putting it on the M1: a degraded model host must degrade honestly, not
/// migrate its load onto the machine the decision exists to protect.
pub async fn forecast_due(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    remote_cfg: &permagent::forecaster::remote::RemoteConfig,
    now: chrono::DateTime<chrono::Utc>,
) -> ForecastReport {
    use permagent::forecaster::{backtest, forecast, remote, store};

    let mut report = ForecastReport::default();
    let series = match store::active_series(pool).await {
        Ok(s) => s,
        Err(e) => {
            report.errors.push(format!("read registry: {e}"));
            return report;
        }
    };

    // Gather the forecastable series and their values first, so the remote call
    // is ONE batch rather than one round trip per series.
    let mut work: Vec<(permagent::forecaster::Series, Vec<f64>, usize)> = Vec::new();
    for s in series {
        // A previous collection may be ready after a restart or a failed forecast.
        // Only repeat the work when a newer collection has arrived.
        let current = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM forecaster_forecasts
             WHERE series_id = ? AND julianday(made_at) >= julianday(?))",
        )
        .bind(&s.id)
        .bind(&s.last_collected_at)
        .fetch_one(pool)
        .await;
        match current {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => {
                report.errors.push(format!("{}: {error}", s.label));
                continue;
            }
        }
        let points = match store::load_points(pool, &s.id).await {
            Ok(points) => points,
            Err(error) => {
                report.errors.push(format!("{}: {error}", s.label));
                continue;
            }
        };
        if !matches!(
            store::verdict_for(&s, points.len(), now),
            store::Verdict::Forecastable
        ) {
            report.refused += 1;
            continue;
        }
        let horizon = s.cadence.default_horizon();
        work.push((s, points.into_iter().map(|p| p.value).collect(), horizon));
    }
    if work.is_empty() {
        return report;
    }

    // One request per fold per series, plus one for the final forecast. The
    // fold origins come from `backtest::fold_origins`, so the model is scored
    // on exactly the folds the local methods are.
    let mut reqs = Vec::new();
    for (s, y, horizon) in &work {
        let m = s.cadence.seasonal_period();
        let min_train = forecast::min_train_for(y.len(), *horizon, m);
        for (i, origin) in backtest::fold_origins(y.len(), *horizon, min_train)
            .into_iter()
            .enumerate()
        {
            reqs.push(remote::SeriesRequest {
                series_id: format!("{}#fold{i}", s.id),
                values: y[..origin].iter().map(|v| *v as f32).collect(),
                horizon: *horizon,
            });
        }
        reqs.push(remote::SeriesRequest {
            series_id: format!("{}#final", s.id),
            values: y.iter().map(|v| *v as f32).collect(),
            horizon: *horizon,
        });
    }

    let remote_answers = match remote::forecast_batch(remote_cfg, &reqs).await {
        Ok(v) => {
            report.model_host_used = true;
            v.into_iter()
                .map(|f| (f.series_id.clone(), f))
                .collect::<std::collections::HashMap<_, _>>()
        }
        Err(e) => {
            // Ordinary and loggable, never an error path: the baseline serves.
            tracing::info!(
                target: "permagentd::forecaster",
                "TimesFM host not serving ({e}); every forecast this pass is the labelled baseline"
            );
            report.model_host_detail = Some(e.to_string());
            Default::default()
        }
    };

    for (s, y, horizon) in &work {
        let m = s.cadence.seasonal_period();
        let min_train = forecast::min_train_for(y.len(), *horizon, m);
        let origins = backtest::fold_origins(y.len(), *horizon, min_train);
        let candidate = remote_answers
            .get(&format!("{}#final", s.id))
            .and_then(|final_f| {
                let mut folds = Vec::with_capacity(origins.len());
                for i in 0..origins.len() {
                    folds.push(
                        remote_answers
                            .get(&format!("{}#fold{i}", s.id))?
                            .point
                            .clone(),
                    );
                }
                Some(forecast::RemoteCandidate {
                    fold_forecasts: folds,
                    final_forecast: final_f.point.clone(),
                    final_p10: final_f.p10.clone(),
                    final_p90: final_f.p90.clone(),
                })
            });
        let non_negative = s.source_kind != permagent::forecaster::SourceKind::EquityClose;
        match forecast::choose_and_forecast_with(
            &s.id,
            y,
            *horizon,
            s.cadence,
            non_negative,
            now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            candidate,
        ) {
            Ok(f) => {
                *report
                    .method_mix
                    .entry(f.method.as_str().to_string())
                    .or_insert(0) += 1;
                if let Err(e) = forecast::record(pool, &f).await {
                    report.errors.push(format!("{}: {e}", s.label));
                } else {
                    report.forecast += 1;
                }
            }
            Err(refusal) => {
                report.refused += 1;
                tracing::debug!(
                    target: "permagentd::forecaster",
                    "{}: {refusal}", s.label
                );
            }
        }
    }
    report
}

#[derive(Debug, Default, PartialEq)]
pub struct ForecastReport {
    pub forecast: usize,
    pub refused: usize,
    /// Whether the model host actually answered this pass. A week of baselines
    /// with this false is a degraded week, not a week of agreement.
    pub model_host_used: bool,
    pub model_host_detail: Option<String>,
    pub method_mix: std::collections::BTreeMap<String, usize>,
    pub errors: Vec<String>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_forecast_step_that_only_errored_is_a_failure_and_a_forecast_is_the_artifact() {
        assert_eq!(forecast_outcome(0, &[]), None);
        assert_eq!(
            forecast_outcome(3, &["x: refused".into()]),
            Some(HealthOutcome::Produced {
                artifact: "forecasts"
            })
        );
        assert_eq!(
            forecast_outcome(0, &["model host unreachable: connection refused".into()]),
            Some(HealthOutcome::Failed {
                class: ErrorClass::Unreachable
            })
        );
        assert_eq!(
            forecast_outcome(0, &["series 1: too short".into()]),
            Some(HealthOutcome::Failed {
                class: ErrorClass::Other
            })
        );
    }

    async fn approved_npm_series(pool: &Pool<Sqlite>, knobs: &Knobs) {
        let approved = store::bind(
            pool,
            knobs,
            store::BindRequest::new("p1", SourceKind::Npm, "vitest").cadence(Some(Cadence::Daily)),
        )
        .await
        .unwrap();
        store::set_status(pool, &approved.id, SeriesStatus::Active)
            .await
            .unwrap();
    }

    fn fixture_for(
        now: chrono::DateTime<chrono::Local>,
        later: chrono::DateTime<chrono::Local>,
    ) -> FixtureFetcher {
        let mut bodies = Vec::new();
        for (last, today) in [
            (None, now.date_naive()),
            (Some("2026-08-23"), later.date_naive()),
        ] {
            let (since, until) = collect::incremental_window(last, today);
            for req in
                collect::plan(SourceKind::Npm, "vitest", Cadence::Daily, since, until).unwrap()
            {
                bodies.push((req.url, NPM_BODY.to_string()));
            }
        }
        FixtureFetcher::new(bodies)
    }

    /// R1, the dead model host: every tick collects (a Produced) and then the
    /// forecast fails. Two records per tick made the streak swing 0, 1, 0, 1 and
    /// never reach "failing". One record per tick, the forecast failure first,
    /// lets it climb.
    #[tokio::test]
    async fn a_dead_model_host_behind_collected_data_reads_failing_after_two_ticks() {
        use permagent::agent_health as health;
        let pool = pool().await;
        let knobs = Knobs::default();
        approved_npm_series(&pool, &knobs).await;
        let now = at(2026, 8, 24, 9);
        let later = now + chrono::Duration::days(8);
        let fetcher = fixture_for(now, later);
        let down = || async {
            ForecastReport {
                errors: vec!["model host unreachable: connection refused".to_string()],
                ..Default::default()
            }
        };

        let first = tick(&pool, &fetcher, &knobs, now, down).await;
        assert!(
            matches!(first, Some(HealthOutcome::Failed { .. })),
            "{first:?}"
        );
        let second = tick(&pool, &fetcher, &knobs, later, down).await;
        assert!(
            matches!(second, Some(HealthOutcome::Failed { .. })),
            "{second:?}"
        );

        let rows = health::load_all(&pool).await;
        let row = &rows[FORECASTER_AGENT_ID];
        assert_eq!(
            row.consecutive_failures, 2,
            "the collection Produced must not reset it"
        );
        assert!(row.last_success_at.is_none());
        let view = health::build_view(
            FORECASTER_AGENT_ID,
            row,
            health::LiveFacts {
                enabled: Some(true),
                paused: false,
            },
            chrono::Utc::now(),
        );
        assert_eq!(view.state, health::HealthState::Failing);
    }

    #[tokio::test]
    async fn a_healthy_tick_records_one_produced_and_an_empty_registry_records_nothing() {
        use permagent::agent_health as health;
        let knobs = Knobs::default();
        let now = at(2026, 8, 24, 9);
        let later = now + chrono::Duration::days(8);

        // No approved series: the real tick writes no record at all (the roster
        // derives "off: no series approved" from the registry instead).
        let empty = pool().await;
        let fetcher = fixture_for(now, later);
        let none = tick(&empty, &fetcher, &knobs, now, || async {
            ForecastReport::default()
        })
        .await;
        assert_eq!(none, None);
        assert!(health::load_all(&empty).await.is_empty());

        // A series collected and forecast: one Produced, forecasts.
        let pool = pool().await;
        approved_npm_series(&pool, &knobs).await;
        let ok = tick(&pool, &fetcher, &knobs, now, || async {
            ForecastReport {
                forecast: 1,
                ..Default::default()
            }
        })
        .await;
        assert_eq!(
            ok,
            Some(HealthOutcome::Produced {
                artifact: "forecasts"
            })
        );
        let rows = health::load_all(&pool).await;
        assert_eq!(
            rows[FORECASTER_AGENT_ID].last_artifact.as_deref(),
            Some("forecasts")
        );
    }

    #[tokio::test]
    async fn fresh_unforecast_collection_is_delivered_once_without_refetching() {
        use permagent::forecaster::remote::RemoteConfig;
        let pool = pool().await;
        let knobs = Knobs::default();
        approved_npm_series(&pool, &knobs).await;
        let series = store::active_series(&pool).await.unwrap().remove(0);
        let now = at(2026, 11, 20, 10);
        let points = (0..200)
            .map(|i| store::Point {
                ts: (now.date_naive() - chrono::Duration::days(200 - i)).to_string(),
                value: 10.0 + (i % 7) as f64,
            })
            .collect::<Vec<_>>();
        store::append_points(&pool, &series.id, &points)
            .await
            .unwrap();
        store::mark_collected(&pool, &series.id, None, now.to_utc())
            .await
            .unwrap();
        let remote = RemoteConfig {
            enabled: false,
            ..Default::default()
        };
        let fetcher = FixtureFetcher::new([]);
        for minute in [1, 2] {
            let t = now + chrono::Duration::minutes(minute);
            let result = tick(&pool, &fetcher, &knobs, t, || {
                forecast_due(&pool, &remote, t.to_utc())
            })
            .await;
            if minute == 1 {
                assert_eq!(
                    result,
                    Some(HealthOutcome::Produced {
                        artifact: "forecasts"
                    })
                );
            } else {
                assert_eq!(result, Some(HealthOutcome::NothingDue));
            }
        }
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM forecaster_forecasts WHERE series_id = ?")
                .bind(&series.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn no_approved_series_records_nothing_so_the_forecaster_reads_never_run() {
        assert_eq!(collection_outcome(&CollectionReport::default()), None);
    }

    #[test]
    fn a_pass_is_produced_idle_or_failed_by_what_it_collected() {
        let fresh = CollectionReport {
            considered: 4,
            skipped_not_due: 4,
            ..Default::default()
        };
        assert_eq!(collection_outcome(&fresh), Some(HealthOutcome::NothingDue));
        let got = CollectionReport {
            considered: 4,
            collected: 2,
            points_added: 30,
            errors: vec!["x: timed out".into()],
            ..Default::default()
        };
        assert!(matches!(
            collection_outcome(&got),
            Some(HealthOutcome::Produced { .. })
        ));
        let dead = CollectionReport {
            considered: 4,
            errors: vec!["a: parse error".into(), "b: parse error".into()],
            ..Default::default()
        };
        assert_eq!(
            collection_outcome(&dead),
            Some(HealthOutcome::Failed {
                class: ErrorClass::NothingCollected
            })
        );
    }

    use super::*;
    use chrono::TimeZone;
    use permagent::forecaster::collect::FixtureFetcher;
    use permagent::forecaster::series::SeriesStatus;
    use permagent::forecaster::Cadence;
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

    fn at(y: i32, m: u32, d: u32, h: u32) -> chrono::DateTime<chrono::Local> {
        chrono::Local.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap()
    }

    const NPM_BODY: &str = r#"{"package":"vitest","downloads":[
        {"downloads":1200,"day":"2026-08-22"},{"downloads":1310,"day":"2026-08-23"}]}"#;

    #[test]
    fn a_never_collected_series_is_due_immediately() {
        assert!(is_due(CollectionCadence::Weekly, None, at(2026, 8, 24, 9)));
        assert!(is_due(CollectionCadence::Daily, None, at(2026, 8, 24, 9)));
    }

    #[test]
    fn weekly_prefers_sunday_night_but_never_slips_past_eight_days() {
        // 2026-08-23 is a Sunday.
        let sunday_night = at(2026, 8, 23, 22);
        let six_days_ago = (sunday_night - chrono::Duration::days(6)).to_rfc3339();
        assert!(
            is_due(CollectionCadence::Weekly, Some(&six_days_ago), sunday_night),
            "six days old on a Sunday night: collect, and the schedule settles here"
        );
        // The same six-day-old series on a Tuesday morning is not yet due.
        let tuesday = at(2026, 8, 25, 9);
        let six_days_before_tuesday = (tuesday - chrono::Duration::days(6)).to_rfc3339();
        assert!(!is_due(
            CollectionCadence::Weekly,
            Some(&six_days_before_tuesday),
            tuesday
        ));
        // But a full week always fires, whatever day it is — a daemon asleep on
        // Sunday collects on Monday rather than skipping the week.
        let eight_days = (tuesday - chrono::Duration::days(8)).to_rfc3339();
        assert!(is_due(
            CollectionCadence::Weekly,
            Some(&eight_days),
            tuesday
        ));
    }

    #[test]
    fn daily_fires_once_a_day() {
        let now = at(2026, 8, 24, 9);
        let recent = (now - chrono::Duration::hours(3)).to_rfc3339();
        assert!(!is_due(CollectionCadence::Daily, Some(&recent), now));
        let yesterday = (now - chrono::Duration::hours(21)).to_rfc3339();
        assert!(is_due(CollectionCadence::Daily, Some(&yesterday), now));
    }

    #[tokio::test]
    async fn a_pass_collects_only_approved_series_and_records_the_points() {
        let pool = pool().await;
        let knobs = Knobs::default();
        let approved = store::bind(
            &pool,
            &knobs,
            store::BindRequest::new("p1", SourceKind::Npm, "vitest").cadence(Some(Cadence::Daily)),
        )
        .await
        .unwrap();
        store::set_status(&pool, &approved.id, SeriesStatus::Active)
            .await
            .unwrap();
        // A second series left un-approved must not be collected at all.
        store::bind(
            &pool,
            &knobs,
            store::BindRequest::new("p1", SourceKind::Npm, "vite"),
        )
        .await
        .unwrap();

        let now = at(2026, 8, 24, 9);
        let later = now + chrono::Duration::days(8);

        // Two recorded bodies: the first pass backfills from nothing, the
        // second asks a NARROWER, overlapping window anchored on the last
        // stored point. They are different URLs — a fixture that only covered
        // the first would prove nothing about the incremental pass.
        let mut bodies = Vec::new();
        for (last, today) in [
            (None, now.date_naive()),
            (Some("2026-08-23"), later.date_naive()),
        ] {
            let (since, until) = collect::incremental_window(last, today);
            for req in
                collect::plan(SourceKind::Npm, "vitest", Cadence::Daily, since, until).unwrap()
            {
                bodies.push((req.url, NPM_BODY.to_string()));
            }
        }
        let fetcher = FixtureFetcher::new(bodies);

        let report = collect_due(&pool, &fetcher, &knobs, now).await;
        assert_eq!(
            report.considered, 1,
            "the unapproved series is not even considered"
        );
        assert_eq!(report.collected, 1);
        assert_eq!(report.points_added, 2);
        assert!(report.errors.is_empty(), "{:?}", report.errors);

        // Same day again: weekly cadence, so nothing is due and nothing is
        // fetched. The tick is not the cadence.
        let report = collect_due(&pool, &fetcher, &knobs, now).await;
        assert_eq!(report.collected, 0);
        assert_eq!(report.skipped_not_due, 1);

        // Eight days on it IS due, and re-collecting the overlap adds nothing.
        let report = collect_due(&pool, &fetcher, &knobs, later).await;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.collected, 1);
        assert_eq!(report.points_added, 0, "re-collection is a no-op");
        assert_eq!(
            store::load_points(&pool, &approved.id).await.unwrap().len(),
            2,
            "the series did not double"
        );
    }

    #[tokio::test]
    async fn a_failed_collector_is_recorded_on_the_series_not_swallowed() {
        let pool = pool().await;
        let knobs = Knobs::default();
        let s = store::bind(
            &pool,
            &knobs,
            store::BindRequest::new("p1", SourceKind::Npm, "vitest").cadence(Some(Cadence::Daily)),
        )
        .await
        .unwrap();
        store::set_status(&pool, &s.id, SeriesStatus::Active)
            .await
            .unwrap();

        // No fixtures: every request fails.
        let fetcher = FixtureFetcher::new([]);
        let report = collect_due(&pool, &fetcher, &knobs, at(2026, 8, 24, 9)).await;
        assert_eq!(report.collected, 0);
        assert_eq!(report.errors.len(), 1);

        let summary = &store::summarize(&pool, Some("p1"), chrono::Utc::now())
            .await
            .unwrap()[0];
        assert!(
            summary.last_error.is_some(),
            "a dead collector must be visible, not silent"
        );
    }

    #[tokio::test]
    async fn equity_closes_are_not_persisted_unless_the_knob_says_so() {
        let pool = pool().await;
        let knobs = Knobs::default();
        let s = store::bind(
            &pool,
            &knobs,
            store::BindRequest::new("p1", SourceKind::EquityClose, "WE"),
        )
        .await
        .unwrap();
        store::set_status(&pool, &s.id, SeriesStatus::Active)
            .await
            .unwrap();
        let fetcher = FixtureFetcher::new([]);
        let report = collect_due(&pool, &fetcher, &knobs, at(2026, 8, 24, 9)).await;
        assert_eq!(report.collected, 0);
        assert_eq!(report.skipped_not_due, 1);
        assert!(
            report.errors.is_empty(),
            "skipping by policy is not an error: {:?}",
            report.errors
        );
    }
}
