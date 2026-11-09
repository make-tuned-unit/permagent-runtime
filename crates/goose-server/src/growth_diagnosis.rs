//! The queries behind Grow's deterministic diagnosis (investigation §8 step 6).
//!
//! Everything here gathers; nothing here judges. The judging — the playbook's
//! gate, bottleneck rules, sizing and power floors — is
//! `permagent::growth::diagnosis`, pure and tested on fixtures. This module
//! fills its input from `analytics_events` over two 28-day windows (the last
//! 28 days and the 28 before), reusing the shared aggregations where they fit:
//! `app_views::analytics_summary` for the bot split and the daily series,
//! `analytics_attribution::rollup_traffic_sources` for first-touch source,
//! and `analytics_funnel::compute` for every funnel, so Grow and the Analytics
//! lens cannot disagree about what a session, a source or a funnel step is.
//!
//! It also resolves the site's goal (`growth::goal`): inferred from the event
//! names and the repo's `permagent.event(...)` calls, written to the project's
//! metadata, and never overwriting an owner's choice.
//!
//! Every query is best-effort. A diagnosis that cannot read one table says
//! less; it never fails the review that asked for it.

use crate::routes::analytics_attribution as attribution;
use crate::routes::analytics_funnel as funnel;
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use permagent::app_views::{self, AnalyticsWindow};
use permagent::growth::diagnosis::{
    self, Diagnosis, DiagnosisInput, EntryRow, EventRow, FunnelRow, FunnelStepRow, GoalRef,
    PeriodTotals, SegmentRow, UserActivity,
};
use permagent::growth::goal::{self, GrowthGoal};
use permagent::projects::{self, Project, UpdateProject};
use sqlx::{Pool, Sqlite};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The two windows a diagnosis compares: `[start, end)` and
/// `[prior_start, start)`, each [`diagnosis::WINDOW_DAYS`] long.
#[derive(Debug, Clone, Copy)]
pub struct Windows {
    pub end: DateTime<Utc>,
    pub start: DateTime<Utc>,
    pub prior_start: DateTime<Utc>,
}

impl Windows {
    pub fn ending(end: DateTime<Utc>) -> Self {
        let span = Duration::days(diagnosis::WINDOW_DAYS);
        Windows {
            end,
            start: end - span,
            prior_start: end - span - span,
        }
    }
}

/// A `created_at` bound. Stored timestamps are RFC3339 (`…Z` from collect,
/// `…Z` or `…+00:00` from drained relays), so an ISO bound in the same shape
/// compares correctly as text — and keeps the `(project_id, created_at)`
/// index usable, which `julianday()` on the column would not.
pub fn bound(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn parse_at(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|t| t.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|n| n.and_utc())
        })
}

/// One period's session totals. A session is a `session_id` with at least one
/// human pageview — the same unit the Analytics lens and the measured
/// `sessions` / `bounce_rate` targets use.
async fn period_totals(
    pool: &Pool<Sqlite>,
    project_id: &str,
    from: &str,
    to: &str,
    goal: Option<&str>,
) -> PeriodTotals {
    let row: Option<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT count(*), coalesce(sum(views), 0), coalesce(sum(views = 1), 0),
                coalesce(sum(converted), 0)
           FROM (SELECT session_id,
                        sum(kind = 'pageview') AS views,
                        coalesce(max(kind = 'event' AND name = ?4), 0) AS converted
                   FROM analytics_events
                  WHERE project_id = ?1 AND is_bot = 0
                    AND session_id IS NOT NULL AND session_id <> ''
                    AND created_at >= ?2 AND created_at < ?3
                  GROUP BY session_id
                 HAVING views > 0)",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(goal)
    .fetch_optional(pool)
    .await
    .unwrap_or(None);
    let (sessions, pageviews, bounced, converted) = row.unwrap_or((0, 0, 0, 0));
    PeriodTotals {
        sessions,
        pageviews,
        bounced,
        converted,
    }
}

/// Sessions grouped by a property of their FIRST pageview — the landing page,
/// or the country. `group` is one of the fixed expressions below, never input.
async fn first_touch_groups(
    pool: &Pool<Sqlite>,
    project_id: &str,
    from: &str,
    to: &str,
    goal: Option<&str>,
    group: &'static str,
    limit: u32,
) -> Vec<(String, i64, i64, i64)> {
    let sql = format!(
        "SELECT {group} AS grp, count(*), coalesce(sum(s.views = 1), 0),
                coalesce(sum(s.converted), 0)
           FROM (SELECT *, row_number() OVER (PARTITION BY session_id ORDER BY created_at, id)
                        AS rn
                   FROM analytics_events
                  WHERE project_id = ?1 AND is_bot = 0 AND kind = 'pageview'
                    AND session_id IS NOT NULL AND session_id <> ''
                    AND created_at >= ?2 AND created_at < ?3) e
           JOIN (SELECT session_id,
                        sum(kind = 'pageview') AS views,
                        coalesce(max(kind = 'event' AND name = ?4), 0) AS converted
                   FROM analytics_events
                  WHERE project_id = ?1 AND is_bot = 0
                    AND session_id IS NOT NULL AND session_id <> ''
                    AND created_at >= ?2 AND created_at < ?3
                  GROUP BY session_id) s ON s.session_id = e.session_id
          WHERE e.rn = 1 AND {group} <> ''
          GROUP BY grp
          ORDER BY count(*) DESC, grp ASC
          LIMIT {limit}"
    );
    // `group` is a `'static` literal chosen by the callers below and `limit`
    // is a number; every value is bound.
    sqlx::query_as::<_, (String, i64, i64, i64)>(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(from)
        .bind(to)
        .bind(goal)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
}

/// Custom events in a window: distinct sessions and firings. A sessionless
/// row falls back to its visitor hash so relays without session ids are not
/// invisible to goal inference.
pub async fn event_volumes(
    pool: &Pool<Sqlite>,
    project_id: &str,
    from: &str,
    to: &str,
) -> Vec<EventRow> {
    sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT name, count(DISTINCT coalesce(nullif(session_id, ''), visitor_hash)), count(*)
           FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event'
            AND name IS NOT NULL AND name <> ''
            AND created_at >= ?2 AND created_at < ?3
          GROUP BY name
          ORDER BY 2 DESC, name ASC
          LIMIT 200",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|(name, sessions, count)| EventRow {
        name,
        sessions,
        count,
    })
    .collect()
}

/// One detected funnel, computed by the same sequencer the Funnels panel uses
/// (ordered, one count per session, time between steps).
async fn compute_funnel(
    pool: &Pool<Sqlite>,
    project_id: &str,
    from: &str,
    to: &str,
    detected: &diagnosis::DetectedFunnel,
) -> FunnelRow {
    let placeholders = (0..detected.steps.len())
        .map(|i| format!("?{}", i + 4))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT session_id, name, created_at FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event'
            AND session_id IS NOT NULL AND session_id <> ''
            AND created_at >= ?2 AND created_at < ?3
            AND name IN ({placeholders})"
    );
    // Only numbered placeholders are interpolated; the step names are bound.
    let mut query = sqlx::query_as::<_, (String, String, String)>(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(from)
        .bind(to);
    for step in &detected.steps {
        query = query.bind(step.as_str());
    }
    let rows = query.fetch_all(pool).await.unwrap_or_default();
    let steps: Vec<funnel::Step> = detected
        .steps
        .iter()
        .map(|value| funnel::Step::Event {
            value: value.clone(),
        })
        .collect();
    let touches: Vec<funnel::Touch> = rows
        .into_iter()
        .filter_map(|(session_id, name, created_at)| {
            let step_index = detected.steps.iter().position(|s| *s == name)?;
            let at_ms = parse_at(&created_at).map(|t| t.timestamp_millis());
            Some(funnel::Touch {
                identity: session_id,
                step_index,
                at: created_at,
                at_ms,
                value: None,
            })
        })
        .collect();
    let computed = funnel::compute(
        &steps,
        &touches,
        funnel::Excluded::default(),
        funnel::Identity::Session,
    );
    FunnelRow {
        name: detected.name.clone(),
        steps: computed
            .steps
            .into_iter()
            .map(|s| FunnelStepRow {
                label: s.label,
                sessions: s.sessions as i64,
                median_seconds_from_prev: s.median_seconds_from_prev,
            })
            .collect(),
    }
}

/// Identified users: how many ever, how many in the window, and each new
/// user's weekly activity across the 8 weeks read. `user_id` is the site's
/// own identity on its events; `visitor_hash` rotates daily and is never used
/// for this (playbook D.4).
async fn identity(
    pool: &Pool<Sqlite>,
    project_id: &str,
    windows: &Windows,
) -> (i64, i64, Vec<UserActivity>) {
    let ever: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT CAST(json_extract(properties, '$.user_id') AS TEXT))
           FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0
            AND json_extract(properties, '$.user_id') IS NOT NULL",
    )
    .bind(project_id)
    .fetch_one(pool)
    .await
    .unwrap_or(0);
    if ever == 0 {
        return (0, 0, Vec::new());
    }
    let in_window: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT CAST(json_extract(properties, '$.user_id') AS TEXT))
           FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0
            AND json_extract(properties, '$.user_id') IS NOT NULL
            AND created_at >= ?2 AND created_at < ?3",
    )
    .bind(project_id)
    .bind(bound(windows.start))
    .bind(bound(windows.end))
    .fetch_one(pool)
    .await
    .unwrap_or(0);

    let week_of = |t: DateTime<Utc>| -> i64 {
        (t - windows.prior_start)
            .num_seconds()
            .div_euclid(7 * 86_400)
    };
    let first_seen: Vec<(String, String)> = sqlx::query_as(
        "SELECT CAST(json_extract(properties, '$.user_id') AS TEXT) AS uid, min(created_at)
           FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0
            AND json_extract(properties, '$.user_id') IS NOT NULL
          GROUP BY uid",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let activity: Vec<(String, String)> = sqlx::query_as(
        "SELECT CAST(json_extract(properties, '$.user_id') AS TEXT) AS uid, min(created_at)
           FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0
            AND json_extract(properties, '$.user_id') IS NOT NULL
            AND created_at >= ?2 AND created_at < ?3
          GROUP BY uid, date(created_at)",
    )
    .bind(project_id)
    .bind(bound(windows.prior_start))
    .bind(bound(windows.end))
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let mut users: BTreeMap<String, UserActivity> = BTreeMap::new();
    for (uid, at) in first_seen {
        if let Some(t) = parse_at(&at) {
            users.insert(
                uid,
                UserActivity {
                    first_week: week_of(t),
                    active_weeks: BTreeSet::new(),
                },
            );
        }
    }
    for (uid, at) in activity {
        if let (Some(user), Some(t)) = (users.get_mut(&uid), parse_at(&at)) {
            user.active_weeks.insert(week_of(t));
        }
    }
    (ever, in_window, users.into_values().collect())
}

/// Does `analytics_events` have a column? Device class arrives with snippet
/// v3 (phase 5); until then the diagnosis says it is not collected.
async fn has_column(pool: &Pool<Sqlite>, column: &str) -> bool {
    sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM pragma_table_info('analytics_events') WHERE name = ?1",
    )
    .bind(column)
    .fetch_one(pool)
    .await
    .map(|n| n > 0)
    .unwrap_or(false)
}

/// The repo's `permagent.event(...)` names, read off the async runtime.
async fn code_events(project: &Project) -> BTreeSet<String> {
    let Some(root) = project.root_path.clone().filter(|r| !r.is_empty()) else {
        return BTreeSet::new();
    };
    tokio::task::spawn_blocking(move || goal::scan_code_events(std::path::Path::new(&root)))
        .await
        .unwrap_or_default()
}

/// Write the goal into the project's metadata bag, preserving every other key.
/// Re-reads the project first: the bag is shared with the drain's cursor and
/// the actions cache.
pub async fn write_goal(
    pool: &Pool<Sqlite>,
    project_id: &str,
    goal: &GrowthGoal,
) -> Result<(), String> {
    let project = projects::get_project(pool, project_id)
        .await?
        .ok_or_else(|| "unknown project".to_string())?;
    let mut metadata = if project.metadata_json.is_object() {
        project.metadata_json.clone()
    } else {
        serde_json::json!({})
    };
    if let Some(obj) = metadata.as_object_mut() {
        obj.insert(
            goal::METADATA_KEY.to_string(),
            serde_json::to_value(goal).map_err(|e| e.to_string())?,
        );
    }
    projects::update_project(
        pool,
        project_id,
        UpdateProject {
            metadata_json: Some(metadata),
            ..Default::default()
        },
    )
    .await
    .map(|_| ())
}

fn volumes(events: &[EventRow]) -> Vec<(String, i64)> {
    events
        .iter()
        .map(|e| (e.name.clone(), e.sessions))
        .collect()
}

/// The goal this diagnosis measures against. An owner's choice is kept as it
/// is; otherwise the goal is (re-)inferred from this window's events and the
/// repo, and stored.
pub async fn resolve_goal(
    pool: &Pool<Sqlite>,
    project: &Project,
    events: &[EventRow],
    code: &BTreeSet<String>,
    now: DateTime<Utc>,
) -> GrowthGoal {
    if let Some(existing) = GrowthGoal::from_metadata(&project.metadata_json) {
        if existing.is_owner() {
            return existing;
        }
    }
    let inferred = goal::infer(&volumes(events), code, &now.to_rfc3339());
    if let Err(e) = write_goal(pool, &project.id, &inferred).await {
        tracing::warn!(target: "permagentd::growth", "could not store the inferred goal: {e}");
    }
    inferred
}

/// Infer the goal now and store it, replacing an owner's choice — what
/// "use the inferred goal" means in the panel.
pub async fn reinfer_goal(
    pool: &Pool<Sqlite>,
    project: &Project,
    now: DateTime<Utc>,
) -> Result<GrowthGoal, String> {
    let windows = Windows::ending(now);
    let events = event_volumes(
        pool,
        &project.id,
        &bound(windows.start),
        &bound(windows.end),
    )
    .await;
    let code = code_events(project).await;
    let inferred = goal::infer(&volumes(&events), &code, &now.to_rfc3339());
    write_goal(pool, &project.id, &inferred).await?;
    Ok(inferred)
}

/// Gather everything one diagnosis reads.
pub async fn gather(pool: &Pool<Sqlite>, project: &Project, end: DateTime<Utc>) -> DiagnosisInput {
    let windows = Windows::ending(end);
    let (start, stop, prior) = (
        bound(windows.start),
        bound(windows.end),
        bound(windows.prior_start),
    );
    let project_id = project.id.as_str();

    let events = event_volumes(pool, project_id, &start, &stop).await;
    let code = code_events(project).await;
    let resolved = resolve_goal(pool, project, &events, &code, end).await;
    let goal_event = resolved.event.clone();
    let goal_ref = goal_event.as_ref().map(|event| GoalRef {
        event: event.clone(),
        source: resolved.source.clone(),
        confidence: resolved.confidence.clone(),
        kind: goal::kind_of(event),
    });
    let goal_name = goal_event.as_deref();

    let current = period_totals(pool, project_id, &start, &stop, goal_name).await;
    let prior_totals = period_totals(pool, project_id, &prior, &start, goal_name).await;

    // The shared aggregation: bot split and the daily series, same filter
    // the Analytics lens shows.
    let shared =
        app_views::analytics_summary(pool, project_id, AnalyticsWindow::days(28), false, 10)
            .await
            .ok();
    let (human_events, bot_events, daily_pageviews) = match &shared {
        Some(s) => (
            s.human_events,
            s.bot_events,
            s.daily.iter().map(|d| d.pageviews).collect::<Vec<i64>>(),
        ),
        None => (0, 0, Vec::new()),
    };

    let newest: Option<String> = sqlx::query_scalar(
        "SELECT max(created_at) FROM analytics_events WHERE project_id = ?1 AND is_bot = 0",
    )
    .bind(project_id)
    .fetch_one(pool)
    .await
    .unwrap_or(None);
    let hours_since_last_event = newest.as_deref().map(|raw| {
        parse_at(raw)
            .map(|t| ((end - t).num_minutes() as f64 / 60.0).max(0.0))
            // A newest event whose timestamp does not parse is still proof
            // collection is alive; it is never read as "stale".
            .unwrap_or(0.0)
    });

    // Landing pages, both periods.
    let current_entries =
        first_touch_groups(pool, project_id, &start, &stop, goal_name, "e.path", 30).await;
    let prior_entries: HashMap<String, (i64, i64)> =
        first_touch_groups(pool, project_id, &prior, &start, goal_name, "e.path", 200)
            .await
            .into_iter()
            .map(|(path, entries, bounced, _)| (path, (entries, bounced)))
            .collect();
    let entries = current_entries
        .into_iter()
        .map(|(path, entries, bounced, converted)| {
            let (prior_entries, prior_bounced) =
                prior_entries.get(&path).copied().unwrap_or((0, 0));
            EntryRow {
                path,
                entries,
                bounced,
                converted,
                prior_entries,
                prior_bounced,
            }
        })
        .collect();

    let segments = |rows: Vec<(String, i64, i64, i64)>| -> Vec<SegmentRow> {
        rows.into_iter()
            .map(|(key, sessions, bounced, converted)| SegmentRow {
                key,
                sessions,
                bounced,
                converted,
            })
            .collect()
    };
    let countries = segments(
        first_touch_groups(
            pool,
            project_id,
            &start,
            &stop,
            goal_name,
            "coalesce(e.country, '')",
            20,
        )
        .await,
    );
    let devices = if has_column(pool, "device").await {
        Some(segments(
            first_touch_groups(
                pool,
                project_id,
                &start,
                &stop,
                goal_name,
                "coalesce(e.device, '')",
                5,
            )
            .await,
        ))
    } else {
        None
    };

    // First-touch source quality: the same attribution the Traffic sources
    // widget uses, joined to each session's bounce and conversion.
    let traffic = attribution::rollup_traffic_sources(pool, project_id, "-28 days", false).await;
    let sessions: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT session_id, sum(kind = 'pageview') AS views,
                coalesce(max(kind = 'event' AND name = ?4), 0)
           FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0
            AND session_id IS NOT NULL AND session_id <> ''
            AND created_at >= ?2 AND created_at < ?3
          GROUP BY session_id
         HAVING views > 0",
    )
    .bind(project_id)
    .bind(&start)
    .bind(&stop)
    .bind(goal_name)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut by_source: BTreeMap<String, SegmentRow> = BTreeMap::new();
    let mut direct_sessions = 0i64;
    for (session_id, views, converted) in sessions {
        let label = traffic
            .by_session
            .get(&session_id)
            .map(|a| a.label())
            .unwrap_or_else(|| "direct / none".to_string());
        if label == "direct / none" {
            direct_sessions += 1;
        }
        let row = by_source
            .entry(label.clone())
            .or_insert_with(|| SegmentRow {
                key: label,
                ..Default::default()
            });
        row.sessions += 1;
        row.bounced += i64::from(views == 1);
        row.converted += converted.min(1);
    }

    let detected = diagnosis::detect_funnels(&events, goal_name);
    let mut funnels = Vec::with_capacity(detected.len());
    for f in &detected {
        funnels.push(compute_funnel(pool, project_id, &start, &stop, f).await);
    }

    let (identified_users_ever, identified_users, users) =
        identity(pool, project_id, &windows).await;

    DiagnosisInput {
        window_start: start.clone(),
        window_end: stop.clone(),
        prior_start: prior.clone(),
        data_through: newest,
        hours_since_last_event,
        current,
        prior: prior_totals,
        human_events,
        bot_events,
        daily_pageviews,
        goal: goal_ref,
        entries,
        sources: by_source.into_values().collect(),
        direct_sessions,
        countries,
        devices,
        events,
        funnels,
        identified_users_ever,
        identified_users,
        users,
        code_events: code.into_iter().collect(),
    }
}

/// Gather and diagnose.
pub async fn diagnose(pool: &Pool<Sqlite>, project: &Project, end: DateTime<Utc>) -> Diagnosis {
    diagnosis::diagnose(&gather(pool, project, end).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::growth::diagnosis::Bucket;
    use permagent::projects::CreateProject;
    use permagent::session::spectral_schema::init_spectral_db;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> Pool<Sqlite> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_spectral_db(&pool).await.unwrap();
        pool
    }

    async fn project(pool: &Pool<Sqlite>) -> Project {
        projects::create_project(
            pool,
            CreateProject {
                name: "GetLadle".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    struct Row<'a> {
        kind: &'a str,
        path: &'a str,
        name: Option<&'a str>,
        session: &'a str,
        days_ago: f64,
        user: Option<&'a str>,
        country: Option<&'a str>,
        bot: bool,
    }

    fn pv<'a>(session: &'a str, path: &'a str, days_ago: f64) -> Row<'a> {
        Row {
            kind: "pageview",
            path,
            name: None,
            session,
            days_ago,
            user: None,
            country: Some("CA"),
            bot: false,
        }
    }

    fn event<'a>(session: &'a str, name: &'a str, days_ago: f64) -> Row<'a> {
        Row {
            kind: "event",
            path: "/",
            name: Some(name),
            session,
            days_ago,
            user: None,
            country: Some("CA"),
            bot: false,
        }
    }

    async fn insert(pool: &Pool<Sqlite>, project_id: &str, now: DateTime<Utc>, rows: &[Row<'_>]) {
        for r in rows {
            let at = now - Duration::milliseconds((r.days_ago * 86_400_000.0) as i64);
            let properties = r
                .user
                .map(|u| serde_json::json!({ "user_id": u }).to_string());
            sqlx::query(
                "INSERT INTO analytics_events
                    (project_id, kind, path, name, session_id, visitor_hash, created_at,
                     is_bot, properties, country)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .bind(project_id)
            .bind(r.kind)
            .bind(r.path)
            .bind(r.name)
            .bind(r.session)
            .bind(format!("v-{}", r.session))
            .bind(bound(at))
            .bind(i64::from(r.bot))
            .bind(properties)
            .bind(r.country)
            .execute(pool)
            .await
            .unwrap();
        }
    }

    /// The windows: 28 days, then the 28 before, end-exclusive.
    #[test]
    fn the_windows_are_two_equal_whole_weeks_periods() {
        let end = DateTime::parse_from_rfc3339("2026-11-09T14:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let w = Windows::ending(end);
        assert_eq!(bound(w.start), "2026-10-12T14:00:00.000Z");
        assert_eq!(bound(w.prior_start), "2026-09-14T14:00:00.000Z");
        assert_eq!((w.end - w.start).num_days(), 28);
        assert_eq!((w.start - w.prior_start).num_days(), 28);
        assert!(parse_at("2026-11-09T14:00:00+00:00").is_some());
        assert!(parse_at("2026-11-09 14:00:00").is_some());
        assert!(parse_at("garbage").is_none());
    }

    /// Over seeded tables: totals per period, the inferred goal and its
    /// conversions, landing pages, a funnel through the shared sequencer, a
    /// paired failure, country segments, and no device (not collected).
    #[tokio::test]
    async fn gather_reads_both_periods_the_goal_entries_funnels_and_failures() {
        let pool = pool().await;
        let project = project(&pool).await;
        let now = Utc::now();
        let mut rows = Vec::new();
        let ids: Vec<String> = (0..40).map(|i| format!("s{i}")).collect();
        for (i, id) in ids.iter().enumerate() {
            // Current window: 40 sessions. Even sessions see two pages.
            rows.push(pv(id, if i % 4 == 0 { "/blog/post" } else { "/" }, 3.0));
            if i % 2 == 0 {
                rows.push(pv(id, "/signup", 2.99));
            }
            if i < 20 {
                rows.push(event(id, "signup_view", 2.98));
            }
            if i < 8 {
                rows.push(event(id, "signup_complete", 2.97));
            }
        }
        rows.push(event("s1", "receipt_scan_failed", 2.0));
        rows.push(event("s2", "receipt_scan_failed", 2.0));
        rows.push(event("s3", "receipt_scan_failed", 2.0));
        rows.push(event("s4", "receipt_scan_succeeded", 2.0));
        // Prior window: 10 single-page sessions, one conversion.
        let prior_ids: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
        for id in &prior_ids {
            rows.push(pv(id, "/", 40.0));
        }
        rows.push(event("p0", "signup_complete", 39.9));
        // A bot row and a row outside both windows are never counted.
        rows.push(Row {
            bot: true,
            ..pv("bot1", "/", 1.0)
        });
        rows.push(pv("old", "/", 80.0));
        insert(&pool, &project.id, now, &rows).await;

        let input = gather(&pool, &project, now).await;
        assert_eq!(input.current.sessions, 40);
        assert_eq!(input.current.bounced, 20, "odd sessions saw one page");
        assert_eq!(input.prior.sessions, 10);
        assert_eq!(input.prior.bounced, 10);

        let goal = input.goal.as_ref().expect("signup_complete is inferred");
        assert_eq!(goal.event, "signup_complete");
        assert_eq!(goal.source, goal::SOURCE_INFERRED);
        assert_eq!(input.current.converted, 8);
        assert_eq!(input.prior.converted, 1);
        // …and stored on the project.
        let stored = projects::get_project(&pool, &project.id)
            .await
            .unwrap()
            .unwrap();
        let stored = GrowthGoal::from_metadata(&stored.metadata_json).unwrap();
        assert_eq!(stored.event.as_deref(), Some("signup_complete"));

        let home = input.entries.iter().find(|e| e.path == "/").unwrap();
        assert_eq!(home.entries, 30);
        assert_eq!(home.prior_entries, 10);
        assert!(input
            .entries
            .iter()
            .any(|e| e.path == "/blog/post" && e.entries == 10));

        let signup = input.funnels.iter().find(|f| f.name == "signup").unwrap();
        assert_eq!(signup.steps[0].sessions, 20);
        assert_eq!(signup.steps[1].sessions, 8);

        assert_eq!(input.countries[0].key, "CA");
        assert_eq!(input.countries[0].sessions, 40);
        assert!(input.devices.is_none(), "device class is not collected yet");
        assert!(input.hours_since_last_event.unwrap() < 72.0);
        assert!(input.bot_events >= 1);
        assert_eq!(input.identified_users_ever, 0);

        let d = diagnosis::diagnose(&input);
        assert!(
            d.finding("D-FAIL-receipt-scan-failed").is_some(),
            "{:?}",
            d.findings
        );
        assert!(d.finding("D-GATE-identity").is_some());
        assert!(d.finding("D-GATE-device").is_some());
        assert_eq!(d.goal.conversions, 8);
        assert_eq!(
            d.bottleneck.bucket,
            Some(Bucket::Traffic),
            "40 sessions is too few"
        );
    }

    /// `user_id` cohorts: users first seen in the window form weekly cohorts;
    /// a user first seen before the 8 weeks is not a new cohort member.
    #[tokio::test]
    async fn identified_users_form_weekly_cohorts_from_their_first_sighting() {
        let pool = pool().await;
        let project = project(&pool).await;
        let now = Utc::now();
        let with_user = |session: &'static str, user: &'static str, days_ago: f64| Row {
            user: Some(user),
            ..event(session, "core_action", days_ago)
        };
        insert(
            &pool,
            &project.id,
            now,
            &[
                // u1: first seen 50 days ago (week 0), back the next week.
                with_user("a", "u1", 50.0),
                with_user("b", "u1", 43.0),
                // u2: first seen 50 days ago, never back.
                with_user("c", "u2", 50.0),
                // u3: first seen 100 days ago: an existing user, not a cohort member.
                with_user("d", "u3", 100.0),
                with_user("e", "u3", 10.0),
            ],
        )
        .await;
        let windows = Windows::ending(now);
        let (ever, in_window, users) = identity(&pool, &project.id, &windows).await;
        assert_eq!(ever, 3);
        assert_eq!(in_window, 1, "only u3 was active in the last 28 days");
        let cohorts = diagnosis::cohorts(&users, 7);
        assert_eq!(cohorts.len(), 1);
        assert_eq!(cohorts[0].size, 2);
        assert_eq!(cohorts[0].retained[0], 1);
    }

    /// An owner's goal is never overwritten by inference, and re-inferring is
    /// how the owner hands the choice back.
    #[tokio::test]
    async fn an_owner_goal_survives_inference_until_handed_back() {
        let pool = pool().await;
        let project = project(&pool).await;
        let now = Utc::now();
        insert(
            &pool,
            &project.id,
            now,
            &[event("s1", "order_completed", 1.0)],
        )
        .await;
        let owner = GrowthGoal {
            event: Some("lead_submitted".into()),
            source: goal::SOURCE_OWNER.into(),
            confidence: goal::CONFIDENCE_HIGH.into(),
            alternatives: Vec::new(),
            inferred_at: now.to_rfc3339(),
        };
        write_goal(&pool, &project.id, &owner).await.unwrap();
        let project = projects::get_project(&pool, &project.id)
            .await
            .unwrap()
            .unwrap();
        let input = gather(&pool, &project, now).await;
        assert_eq!(input.goal.unwrap().event, "lead_submitted");

        let back = reinfer_goal(&pool, &project, now).await.unwrap();
        assert_eq!(back.event.as_deref(), Some("order_completed"));
        assert_eq!(back.source, goal::SOURCE_INFERRED);
    }

    /// No events at all: the diagnosis says collection has not started and
    /// names measurement, with no goal and no invented figures.
    #[tokio::test]
    async fn an_empty_project_is_a_measurement_finding_not_an_error() {
        let pool = pool().await;
        let project = project(&pool).await;
        let d = diagnose(&pool, &project, Utc::now()).await;
        assert_eq!(d.sessions, 0);
        assert!(d.goal.event.is_none());
        assert!(d.finding("D-GATE-collection").is_some());
        assert_eq!(d.bottleneck.bucket, Some(Bucket::Measurement));
    }
}
