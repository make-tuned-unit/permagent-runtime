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
    self, Diagnosis, DiagnosisInput, EngagementPage, EntryRow, ErrorPage, EventRow, FrustrationRow,
    FunnelRow, FunnelStepRow, GoalRef, PeriodTotals, SegmentRow, Telemetry, UserActivity,
    VitalsSamples,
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

/// Does `analytics_events` have a column?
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

/// Is the device class collected for this window: the column exists AND some
/// human row in the window carries one? The column alone is not enough — it
/// exists on every database now, and a site whose relay predates it would
/// show an all-empty device split instead of saying "not collected".
async fn device_collected(pool: &Pool<Sqlite>, project_id: &str, from: &str, to: &str) -> bool {
    if !has_column(pool, "device").await {
        return false;
    }
    sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS (SELECT 1 FROM analytics_events
                         WHERE project_id = ?1 AND is_bot = 0
                           AND device IS NOT NULL AND device <> ''
                           AND created_at >= ?2 AND created_at < ?3)",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_one(pool)
    .await
    .map(|n| n > 0)
    .unwrap_or(false)
}

/// Rows read per v3 signal: more than a busy site's month of page loads; the
/// newest are kept when there are more.
const TELEMETRY_ROW_CAP: i64 = 50_000;
/// Pages per v3 signal handed to the diagnosis (it reports at most three).
const TELEMETRY_PAGES: usize = 8;

/// A numeric property as REAL, or NULL. A bare CAST would read a string
/// ("fast") as 0.0 — a perfect score — so only JSON numbers count. `field`
/// is one of the fixed names below, never input.
fn number_sql(field: &str) -> String {
    format!(
        "CASE WHEN json_type(properties, '$.{field}') IN ('integer', 'real') \
         THEN CAST(json_extract(properties, '$.{field}') AS REAL) END"
    )
}

/// One `web_vitals` row: path, device class, LCP, INP, CLS.
type VitalsRow = (
    String,
    Option<String>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
);

/// Distinct human sessions with a pageview on `path` in the window.
async fn sessions_viewing(
    pool: &Pool<Sqlite>,
    project_id: &str,
    from: &str,
    to: &str,
    path: &str,
) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT session_id FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0 AND kind = 'pageview' AND path = ?4
            AND session_id IS NOT NULL AND session_id <> ''
            AND created_at >= ?2 AND created_at < ?3",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(path)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

/// What snippet v3 reported in the window, or `None` when no v3 snippet
/// reported at all (no `engagement` or `web_vitals` event) — the diagnosis
/// then says "install snippet v3" instead of reading silence as health.
async fn telemetry(
    pool: &Pool<Sqlite>,
    project_id: &str,
    from: &str,
    to: &str,
    goal: Option<&str>,
    has_device: bool,
) -> Option<Telemetry> {
    let live: i64 = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM analytics_events
                         WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event'
                           AND name IN ('engagement', 'web_vitals')
                           AND created_at >= ?2 AND created_at < ?3)",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_one(pool)
    .await
    .unwrap_or(0);
    if live == 0 {
        return None;
    }

    // ── Core Web Vitals, by page and site-wide by device ──
    // REAL so an integer and a real decode alike; a missing field is NULL.
    let device = if has_device { "device" } else { "NULL" };
    let (lcp, inp, cls) = (number_sql("lcp"), number_sql("inp"), number_sql("cls"));
    let vitals: Vec<VitalsRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT path, {device}, {lcp}, {inp}, {cls}
               FROM analytics_events
              WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event' AND name = 'web_vitals'
                AND created_at >= ?2 AND created_at < ?3
              ORDER BY id DESC
              LIMIT {TELEMETRY_ROW_CAP}"
    )))
    // `device` is one of two literals and the rest come from `number_sql`
    // over fixed names; every value is bound.
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut by_page: HashMap<String, VitalsSamples> = HashMap::new();
    let mut site: BTreeMap<String, VitalsSamples> = BTreeMap::new();
    let push = |v: &mut VitalsSamples, lcp: Option<f64>, inp: Option<f64>, cls: Option<f64>| {
        v.lcp_ms.extend(lcp);
        v.inp_ms.extend(inp);
        v.cls.extend(cls);
    };
    for (path, device, lcp, inp, cls) in vitals {
        let mut scopes = vec!["all".to_string()];
        scopes.extend(device.filter(|d| !d.is_empty()));
        for scope in scopes {
            let entry = site.entry(scope.clone()).or_insert_with(|| VitalsSamples {
                scope,
                ..Default::default()
            });
            push(entry, lcp, inp, cls);
        }
        let entry = by_page
            .entry(path.clone())
            .or_insert_with(|| VitalsSamples {
                scope: path,
                ..Default::default()
            });
        push(entry, lcp, inp, cls);
    }
    let mut vitals_pages: Vec<VitalsSamples> = by_page.into_values().collect();
    vitals_pages.sort_by(|a, b| b.loads().cmp(&a.loads()).then(a.scope.cmp(&b.scope)));
    vitals_pages.truncate(TELEMETRY_PAGES);

    // ── Engagement per page ──
    let (active, scroll) = (number_sql("active_ms"), number_sql("scroll"));
    let visits: Vec<(String, Option<f64>, Option<f64>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT path, {active}, {scroll}
               FROM analytics_events
              WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event' AND name = 'engagement'
                AND created_at >= ?2 AND created_at < ?3
              ORDER BY id DESC
              LIMIT {TELEMETRY_ROW_CAP}"
        )))
        .bind(project_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    let mut engaged: HashMap<String, EngagementPage> = HashMap::new();
    for (path, active, scroll) in visits {
        let page = engaged
            .entry(path.clone())
            .or_insert_with(|| EngagementPage {
                path,
                ..Default::default()
            });
        page.active_ms.extend(active);
        page.scroll.extend(scroll);
    }
    let mut engagement: Vec<EngagementPage> = engaged.into_values().collect();
    engagement.sort_by(|a, b| {
        b.active_ms
            .len()
            .cmp(&a.active_ms.len())
            .then(a.path.cmp(&b.path))
    });
    engagement.truncate(TELEMETRY_PAGES);

    // Sessions that reached the goal, for "do sessions with errors convert less".
    let converted: BTreeSet<String> = match goal {
        Some(goal) => sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT session_id FROM analytics_events
              WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event' AND name = ?4
                AND session_id IS NOT NULL AND session_id <> ''
                AND created_at >= ?2 AND created_at < ?3",
        )
        .bind(project_id)
        .bind(from)
        .bind(to)
        .bind(goal)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect(),
        None => BTreeSet::new(),
    };

    // ── JS errors per page ──
    let error_rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT path, session_id, json_extract(properties, '$.msg')
               FROM analytics_events
              WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event' AND name = 'js_error'
                AND session_id IS NOT NULL AND session_id <> ''
                AND created_at >= ?2 AND created_at < ?3
              ORDER BY id DESC
              LIMIT {TELEMETRY_ROW_CAP}"
        )))
        .bind(project_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    #[derive(Default)]
    struct Errors {
        sessions: BTreeSet<String>,
        count: i64,
        messages: BTreeMap<String, i64>,
    }
    let mut by_error_page: HashMap<String, Errors> = HashMap::new();
    for (path, session, msg) in error_rows {
        let page = by_error_page.entry(path).or_default();
        page.sessions.insert(session);
        page.count += 1;
        if let Some(msg) = msg.filter(|m| !m.trim().is_empty()) {
            *page.messages.entry(msg).or_default() += 1;
        }
    }
    let mut error_pages: Vec<(String, Errors)> = by_error_page.into_iter().collect();
    error_pages.sort_by(|a, b| {
        b.1.sessions
            .len()
            .cmp(&a.1.sessions.len())
            .then(a.0.cmp(&b.0))
    });
    error_pages.truncate(TELEMETRY_PAGES);
    let mut errors = Vec::with_capacity(error_pages.len());
    for (path, page) in error_pages {
        let viewing = sessions_viewing(pool, project_id, from, to, &path).await;
        let top_message = page
            .messages
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
            .map(|(m, _)| m.clone());
        errors.push(ErrorPage {
            sessions: viewing.len() as i64,
            converted: viewing.iter().filter(|s| converted.contains(*s)).count() as i64,
            error_sessions: page.sessions.len() as i64,
            error_converted: page
                .sessions
                .iter()
                .filter(|s| converted.contains(*s))
                .count() as i64,
            errors: page.count,
            top_message,
            path,
        });
    }

    // ── Rage and dead clicks (opt-in sites only send them) ──
    let clicks: Vec<(String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT path, name, coalesce(json_extract(properties, '$.el'), '(unnamed element)') AS el,
                count(DISTINCT coalesce(nullif(session_id, ''), visitor_hash)), count(*)
           FROM analytics_events
          WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event'
            AND name IN ('rage_click', 'dead_click')
            AND created_at >= ?2 AND created_at < ?3
          GROUP BY path, name, el
          ORDER BY 4 DESC, path ASC, el ASC
          LIMIT 10",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut page_sessions: HashMap<String, i64> = HashMap::new();
    let mut frustration = Vec::with_capacity(clicks.len());
    for (path, kind, element, sessions, count) in clicks {
        let viewing = match page_sessions.get(&path) {
            Some(n) => *n,
            None => {
                let n = sessions_viewing(pool, project_id, from, to, &path)
                    .await
                    .len() as i64;
                page_sessions.insert(path.clone(), n);
                n
            }
        };
        frustration.push(FrustrationRow {
            page_sessions: viewing,
            path,
            kind,
            element,
            sessions,
            clicks: count,
        });
    }

    Some(Telemetry {
        vitals_pages,
        vitals_site: site.into_values().collect(),
        engagement,
        errors,
        frustration,
    })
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
    let devices = if device_collected(pool, project_id, &start, &stop).await {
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

    let telemetry = telemetry(
        pool,
        project_id,
        &start,
        &stop,
        goal_name,
        has_column(pool, "device").await,
    )
    .await;
    let frustration_opt_in = crate::routes::first_party_analytics::drain_config(project)
        .is_some_and(|c| c.frustration_clicks);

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
        telemetry,
        frustration_opt_in,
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
        device: Option<&'a str>,
        props: Option<serde_json::Value>,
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
            device: None,
            props: None,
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
            device: None,
            props: None,
        }
    }

    async fn insert(pool: &Pool<Sqlite>, project_id: &str, now: DateTime<Utc>, rows: &[Row<'_>]) {
        for r in rows {
            let at = now - Duration::milliseconds((r.days_ago * 86_400_000.0) as i64);
            let properties = r.props.as_ref().map(|p| p.to_string()).or_else(|| {
                r.user
                    .map(|u| serde_json::json!({ "user_id": u }).to_string())
            });
            sqlx::query(
                "INSERT INTO analytics_events
                    (project_id, kind, path, name, session_id, visitor_hash, created_at,
                     is_bot, properties, country, device)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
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
            .bind(r.device)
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
        // The column exists on every database now; no row carries a device,
        // so the split is "not collected", never an empty table.
        assert!(input.devices.is_none(), "device class is not collected yet");
        assert!(input.telemetry.is_none(), "no v3 snippet reported");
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
        assert!(d.finding("D-GATE-v3").is_some());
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
    /// Once any human row in the window carries a device class, the split is
    /// read from each session's landing pageview; a bot's device never counts.
    #[tokio::test]
    async fn the_device_split_is_read_once_any_row_carries_a_device() {
        let pool = pool().await;
        let project = project(&pool).await;
        let now = Utc::now();
        let mut rows = Vec::new();
        let ids: Vec<String> = (0..60).map(|i| format!("s{i}")).collect();
        for (i, id) in ids.iter().enumerate() {
            let device = if i < 40 { "mobile" } else { "desktop" };
            rows.push(Row {
                device: Some(device),
                ..pv(id, "/", 2.0)
            });
            // A device-less row later in the session does not change its class.
            rows.push(pv(id, "/pricing", 1.99));
        }
        rows.push(Row {
            bot: true,
            device: Some("tablet"),
            ..pv("bot1", "/", 1.0)
        });
        // An older session with no device at all is simply not in the split.
        rows.push(pv("old-relay", "/", 3.0));
        insert(&pool, &project.id, now, &rows).await;

        let input = gather(&pool, &project, now).await;
        let devices = input.devices.clone().expect("collected now");
        let by = |k: &str| devices.iter().find(|d| d.key == k).map(|d| d.sessions);
        assert_eq!(by("mobile"), Some(40));
        assert_eq!(by("desktop"), Some(20));
        assert_eq!(by("tablet"), None, "a bot's device is not a segment");
        let d = diagnosis::diagnose(&input);
        assert!(d.finding("D-GATE-device").is_none());
        let mix = d.finding("D-DEVICE-mix").expect("the split is stated");
        assert!(mix.detail.contains("n = 60"), "{}", mix.detail);
    }

    /// Snippet v3 telemetry is gathered per page: vitals samples by page and
    /// device, engagement visits, JS-error sessions against the sessions that
    /// viewed the page (and which converted), and rage/dead-click elements.
    #[tokio::test]
    async fn gather_reads_snippet_v3_telemetry_per_page() {
        let pool = pool().await;
        let project = project(&pool).await;
        let now = Utc::now();
        let telemetry_row = |session: &'static str,
                             name: &'static str,
                             path: &'static str,
                             props: serde_json::Value,
                             device: Option<&'static str>| Row {
            path,
            device,
            props: Some(props),
            ..event(session, name, 1.0)
        };
        let ids: Vec<String> = (0..40).map(|i| format!("c{i}")).collect();
        let mut rows = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            rows.push(pv(id, "/checkout", 1.5));
            if i < 10 {
                rows.push(event(id, "order_completed", 1.4));
            }
        }
        for (i, id) in ids.iter().enumerate().skip(30) {
            // Ten sessions hit an error on checkout; none of them converts.
            rows.push(Row {
                path: "/checkout",
                props: Some(serde_json::json!({ "msg": "x is undefined", "line": 3 })),
                ..event(id, "js_error", 1.45)
            });
            if i == 30 {
                rows.push(Row {
                    path: "/checkout",
                    props: Some(serde_json::json!({ "msg": "rare", "line": 9 })),
                    ..event(id, "js_error", 1.44)
                });
            }
        }
        rows.extend([
            telemetry_row(
                "c0",
                "web_vitals",
                "/checkout",
                serde_json::json!({ "lcp": 4200, "inp": 180, "cls": 0.02 }),
                Some("mobile"),
            ),
            telemetry_row(
                "c1",
                "web_vitals",
                "/checkout",
                serde_json::json!({ "lcp": 1800.5 }),
                Some("desktop"),
            ),
            telemetry_row(
                "c2",
                "engagement",
                "/checkout",
                serde_json::json!({ "active_ms": 4000, "scroll": 40 }),
                None,
            ),
            telemetry_row(
                "c3",
                "engagement",
                "/checkout",
                serde_json::json!({ "active_ms": 64000, "scroll": 100 }),
                None,
            ),
            telemetry_row(
                "c4",
                "rage_click",
                "/checkout",
                serde_json::json!({ "el": "button[aria-label=\"Pay\"]" }),
                None,
            ),
            telemetry_row(
                "c4",
                "rage_click",
                "/checkout",
                serde_json::json!({ "el": "button[aria-label=\"Pay\"]" }),
                None,
            ),
            telemetry_row(
                "c5",
                "dead_click",
                "/checkout",
                serde_json::json!({ "el": "img" }),
                None,
            ),
        ]);
        // A pre-v3 row with a string where a number belongs is not a 0 ms load.
        rows.push(telemetry_row(
            "c6",
            "web_vitals",
            "/checkout",
            serde_json::json!({ "lcp": "fast" }),
            None,
        ));
        rows.push(Row {
            bot: true,
            ..telemetry_row(
                "bot",
                "web_vitals",
                "/checkout",
                serde_json::json!({ "lcp": 99999 }),
                None,
            )
        });
        insert(&pool, &project.id, now, &rows).await;
        let goal = GrowthGoal {
            event: Some("order_completed".into()),
            source: goal::SOURCE_OWNER.into(),
            confidence: goal::CONFIDENCE_HIGH.into(),
            alternatives: Vec::new(),
            inferred_at: now.to_rfc3339(),
        };
        write_goal(&pool, &project.id, &goal).await.unwrap();
        let project = projects::get_project(&pool, &project.id)
            .await
            .unwrap()
            .unwrap();

        let input = gather(&pool, &project, now).await;
        let t = input.telemetry.clone().expect("v3 reported");
        let page = t
            .vitals_pages
            .iter()
            .find(|v| v.scope == "/checkout")
            .unwrap();
        assert_eq!(
            page.lcp_ms.len(),
            2,
            "the bot's sample and the string are excluded"
        );
        assert!(page.lcp_ms.contains(&1800.5));
        assert_eq!(page.inp_ms, vec![180.0]);
        let mobile = t.vitals_site.iter().find(|v| v.scope == "mobile").unwrap();
        assert_eq!(mobile.lcp_ms, vec![4200.0]);
        assert_eq!(
            t.vitals_site
                .iter()
                .find(|v| v.scope == "all")
                .unwrap()
                .loads(),
            2
        );

        let engaged = t.engagement.iter().find(|e| e.path == "/checkout").unwrap();
        let mut active = engaged.active_ms.clone();
        active.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(active, vec![4000.0, 64000.0]);

        let errors = t.errors.iter().find(|e| e.path == "/checkout").unwrap();
        assert_eq!(errors.sessions, 40);
        assert_eq!(errors.converted, 10);
        assert_eq!(errors.error_sessions, 10);
        assert_eq!(errors.error_converted, 0);
        assert_eq!(errors.errors, 11);
        assert_eq!(errors.top_message.as_deref(), Some("x is undefined"));

        let rage = t
            .frustration
            .iter()
            .find(|f| f.kind == "rage_click")
            .unwrap();
        assert_eq!(rage.element, "button[aria-label=\"Pay\"]");
        assert_eq!((rage.sessions, rage.clicks, rage.page_sessions), (1, 2, 40));
        assert!(t.frustration.iter().any(|f| f.kind == "dead_click"));
        assert!(!input.frustration_opt_in, "a project without the setting");

        let d = diagnosis::diagnose(&input);
        let js = d.finding("D-JSERR-checkout").expect("10 of 40 sessions");
        assert!(js.title.contains("25% of sessions"), "{}", js.title);
        assert!(d.finding("D-GATE-v3").is_none());
        assert!(d.finding("D-GATE-frustration").is_some());
        // The telemetry never pairs as a failure or becomes the goal.
        assert!(d.finding("D-FAIL-js-error").is_none());
    }
}
