//! Shared, read-only aggregations for data rendered by Permagent surfaces.
//!
//! The daemon routes and the agent's app-perception tool both call these
//! functions. Keeping the aggregation here prevents the app and Henry from
//! giving different answers over the same local data.

use crate::cost_router::budget::{budget_verdict, BudgetBand, BudgetCeilings, BudgetConfig};
use serde::Serialize;
use sqlx::{Pool, Row, Sqlite};
use std::collections::BTreeMap;
use std::path::Path;

// ── First-party analytics ──────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyticsWindow {
    Days(u32),
    AllTime,
}

impl AnalyticsWindow {
    pub fn days(days: u32) -> Self {
        Self::Days(days.clamp(1, 365))
    }

    fn since_modifier(self) -> Option<String> {
        match self {
            Self::Days(days) => Some(format!("-{days} days")),
            Self::AllTime => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RankedCount {
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RankedCounts {
    pub items: Vec<RankedCount>,
    pub total: i64,
    pub limit: usize,
    pub truncated: bool,
}

/// One day of traffic. The agent could previously only see WINDOW TOTALS, so
/// "traffic dipped on the 3rd" or "the campaign spiked Tuesday" were
/// unanswerable — it had the same numbers whether the window was flat or a
/// cliff. The Grow UI already charted this; the agent's view simply never
/// carried it (reported 2026-08-04 as no daily drilldown).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AnalyticsDay {
    pub date: String,
    pub pageviews: i64,
    pub visitors: i64,
    pub events: i64,
}

#[derive(Debug, Clone)]
pub struct AnalyticsSummary {
    pub event_count: i64,
    pub pageviews: i64,
    pub unique_visitors: i64,
    pub human_events: i64,
    pub bot_events: i64,
    pub range_start: Option<String>,
    pub range_end: Option<String>,
    pub top_paths: RankedCounts,
    pub top_utm_sources: RankedCounts,
    pub top_utm_mediums: RankedCounts,
    pub top_utm_campaigns: RankedCounts,
    /// Traffic-source domains, normalized to lowercase without `www.`.
    pub top_referrers: RankedCounts,
    /// Ascending by date, one row per day that had traffic. Days with no
    /// traffic are absent rather than zero-filled — the caller knows the
    /// window, and inventing rows would imply measurement that did not happen.
    pub daily: Vec<AnalyticsDay>,
}

fn referrer_host(referrer: &str) -> Option<String> {
    let trimmed = referrer.trim();
    let authority = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let host = authority
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split('@')
        .next_back()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if host.is_empty() {
        return None;
    }
    let host = host.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
}

fn analytics_where(including_bots: bool) -> String {
    let mut clauses = vec!["(?2 IS NULL OR created_at >= datetime('now', ?2))"];
    if !including_bots {
        clauses.push("is_bot = 0");
    }
    format!(" AND {}", clauses.join(" AND "))
}

async fn ranked_analytics_counts(
    pool: &Pool<Sqlite>,
    project_id: &str,
    window: AnalyticsWindow,
    including_bots: bool,
    expression: &str,
    extra_filter: &str,
    limit: usize,
) -> anyhow::Result<RankedCounts> {
    // `expression` and `extra_filter` are fixed call-site literals, never
    // caller input. Values and the project scope remain bound parameters.
    let filter = analytics_where(including_bots);
    let since = window.since_modifier();
    let rows_sql = format!(
        "SELECT {expression} AS name, count(*) AS count
           FROM analytics_events
          WHERE project_id = ?1{extra_filter}{filter}
          GROUP BY {expression}
          ORDER BY count(*) DESC, name ASC
          LIMIT {}",
        limit.saturating_add(1)
    );
    let rows = sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(rows_sql))
        .bind(project_id)
        .bind(&since)
        .fetch_all(pool)
        .await?;

    let total_sql = format!(
        "SELECT count(DISTINCT {expression})
           FROM analytics_events
          WHERE project_id = ?1{extra_filter}{filter}"
    );
    let total = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(total_sql))
        .bind(project_id)
        .bind(&since)
        .fetch_one(pool)
        .await?;

    let truncated = rows.len() > limit;
    let items = rows
        .into_iter()
        .take(limit)
        .map(|(name, count)| RankedCount { name, count })
        .collect();
    Ok(RankedCounts {
        items,
        total,
        limit,
        truncated,
    })
}

/// The same aggregation straight off `analytics_events`, one pass per figure.
/// Used for the all-time window (materializing a whole project would cost more
/// than it saves) and as the reference the windowed path is tested against.
async fn analytics_summary_direct(
    pool: &Pool<Sqlite>,
    project_id: &str,
    window: AnalyticsWindow,
    including_bots: bool,
    limit: usize,
) -> anyhow::Result<AnalyticsSummary> {
    let filter = analytics_where(including_bots);
    let since = window.since_modifier();

    let headline_sql = format!(
        "SELECT count(*) AS event_count,
                coalesce(sum(kind = 'pageview'), 0) AS pageviews,
                count(DISTINCT CASE WHEN kind = 'pageview' THEN visitor_hash END)
                    AS unique_visitors,
                coalesce(sum(is_bot = 0), 0) AS human_events,
                coalesce(sum(is_bot = 1), 0) AS bot_events,
                min(date(created_at)) AS range_start,
                max(date(created_at)) AS range_end
           FROM analytics_events
          WHERE project_id = ?1{filter}"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(headline_sql))
        .bind(project_id)
        .bind(&since)
        .fetch_one(pool)
        .await?;

    // Bot split reports the full measured traffic even when the headline view
    // excludes bots. This is the same "bots excluded" truth signal the Grow UI
    // shows, not a hidden filter.
    let bot_sql = format!(
        "SELECT coalesce(sum(is_bot = 0), 0), coalesce(sum(is_bot = 1), 0)
           FROM analytics_events
          WHERE project_id = ?1{}",
        match window {
            AnalyticsWindow::Days(_) => " AND created_at >= datetime('now', ?2)",
            AnalyticsWindow::AllTime => " AND ?2 IS NULL",
        }
    );
    let (human_events, bot_events) = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(bot_sql))
        .bind(project_id)
        .bind(&since)
        .fetch_one(pool)
        .await?;

    let top_paths = ranked_analytics_counts(
        pool,
        project_id,
        window,
        including_bots,
        "path",
        " AND kind = 'pageview'",
        limit,
    )
    .await?;
    let top_utm_sources = ranked_analytics_counts(
        pool,
        project_id,
        window,
        including_bots,
        "utm_source",
        " AND utm_source IS NOT NULL AND utm_source <> ''",
        limit,
    )
    .await?;
    let top_utm_mediums = ranked_analytics_counts(
        pool,
        project_id,
        window,
        including_bots,
        "utm_medium",
        " AND utm_medium IS NOT NULL AND utm_medium <> ''",
        limit,
    )
    .await?;
    let top_utm_campaigns = ranked_analytics_counts(
        pool,
        project_id,
        window,
        including_bots,
        "coalesce(utm_campaign, utm_source)",
        " AND (utm_campaign IS NOT NULL OR utm_source IS NOT NULL)",
        limit,
    )
    .await?;

    // Keep the bounded, normalized domain rollup in the shared app view so
    // Grow and observe_app cannot disagree about traffic sources. Raw URLs
    // remain available only to the explicit Grow drilldown, where they are
    // actionable links rather than conversation context.
    let referrer_rows = sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(format!(
        "SELECT referrer, count(*) AS count
           FROM analytics_events
          WHERE project_id = ?1 AND kind = 'pageview'
            AND referrer IS NOT NULL AND referrer <> ''{filter}
          GROUP BY referrer
          ORDER BY count DESC, referrer ASC
          LIMIT {}",
        limit.saturating_mul(20).saturating_add(1)
    )))
    .bind(project_id)
    .bind(&since)
    .fetch_all(pool)
    .await?;
    let top_referrers = referrer_domains(referrer_rows, limit);

    // Daily drilldown. Same window and same bot filter as the headline, so a
    // reader can add the days up and land on the totals above — a series that
    // disagreed with its own headline would be worse than none.
    let daily_sql = format!(
        "SELECT date(created_at) AS day,
                coalesce(sum(kind = 'pageview'), 0) AS pageviews,
                count(DISTINCT CASE WHEN kind = 'pageview' THEN visitor_hash END) AS visitors,
                count(*) AS events
           FROM analytics_events
          WHERE project_id = ?1{filter}
          GROUP BY date(created_at)
          ORDER BY date(created_at)"
    );
    let daily = sqlx::query(sqlx::AssertSqlSafe(daily_sql))
        .bind(project_id)
        .bind(&since)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|r| -> anyhow::Result<AnalyticsDay> {
            Ok(AnalyticsDay {
                date: r.try_get("day")?,
                pageviews: r.try_get("pageviews")?,
                visitors: r.try_get("visitors")?,
                events: r.try_get("events")?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    Ok(AnalyticsSummary {
        event_count: row.try_get("event_count")?,
        pageviews: row.try_get("pageviews")?,
        unique_visitors: row.try_get("unique_visitors")?,
        human_events,
        bot_events,
        range_start: row.try_get("range_start")?,
        range_end: row.try_get("range_end")?,
        top_paths,
        top_utm_sources,
        top_utm_mediums,
        top_utm_campaigns,
        top_referrers,
        daily,
    })
}

/// Name of the per-connection TEMP table that holds one request's window.
pub const ANALYTICS_WINDOW_TABLE: &str = "analytics_window";

/// Extra columns for a caller that reads more than [`analytics_summary`] does.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnalyticsWindowColumns<'a> {
    /// Also carry `id`, `name` and `session_id`.
    pub event_detail: bool,
    /// Carry `properties` too, but only for events with these names (event
    /// payloads can be large; most callers need none of them).
    pub properties_for_events: &'a [&'a str],
}

/// Copy one project's rows for a window into a TEMP table on `conn`, once, so
/// every aggregate that follows reads that table instead of scanning
/// `analytics_events` again.
///
/// A busy project has millions of wide rows (event payloads sit inline), and
/// the Grow stats read used to make about twenty-five separate passes over the
/// same window. Under disk pressure each pass was a full read of the table, so
/// the endpoint took tens of seconds; one pass plus twenty-odd scans of a
/// small table is several times cheaper in CPU and far cheaper in I/O.
///
/// When `including_bots` is false only human rows are copied, exactly the rows
/// every aggregate would have kept with its `is_bot = 0` filter. The table is
/// private to the connection. Call this inside a transaction you roll back
/// (never commit): the rollback, or a dropped future, removes the table, so a
/// pooled connection cannot keep one. [`drop_analytics_window`] is for callers
/// that hold a bare connection.
pub async fn materialize_analytics_window(
    conn: &mut sqlx::SqliteConnection,
    project_id: &str,
    window: AnalyticsWindow,
    including_bots: bool,
    columns: AnalyticsWindowColumns<'_>,
) -> anyhow::Result<()> {
    drop_analytics_window(conn).await?;
    let mut select = String::from(
        "kind, is_bot, path, referrer, visitor_hash, created_at, \
         utm_source, utm_medium, utm_campaign",
    );
    if columns.event_detail {
        select.push_str(", id, name, session_id");
    }
    let first_name_bind = 3;
    if !columns.properties_for_events.is_empty() {
        let marks = (0..columns.properties_for_events.len())
            .map(|i| format!("?{}", first_name_bind + i))
            .collect::<Vec<_>>()
            .join(", ");
        select.push_str(&format!(
            ", CASE WHEN kind = 'event' AND name IN ({marks}) THEN properties END \
             AS properties"
        ));
    }
    let bots = if including_bots {
        ""
    } else {
        " AND is_bot = 0"
    };
    // `select` and `marks` are built from fixed column names and `?N`
    // placeholders; the project, window and event names are bound values.
    // A plain `created_at >= …` (not `?2 IS NULL OR created_at >= …`): the OR
    // hides the range from the planner, which then reads every row of the
    // project through (project_id, is_bot) and filters by date afterwards.
    let since = match window {
        AnalyticsWindow::Days(_) => " AND created_at >= datetime('now', ?2)",
        AnalyticsWindow::AllTime => " AND ?2 IS NULL",
    };
    let sql = format!(
        "CREATE TEMP TABLE {ANALYTICS_WINDOW_TABLE} AS
         SELECT {select} FROM analytics_events
          WHERE project_id = ?1{since}{bots}"
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(window.since_modifier());
    for name in columns.properties_for_events {
        query = query.bind(*name);
    }
    query.execute(&mut *conn).await?;
    Ok(())
}

/// Drop the table [`materialize_analytics_window`] made (no error if absent).
pub async fn drop_analytics_window(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP TABLE IF EXISTS temp.{ANALYTICS_WINDOW_TABLE}"
    )))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Aggregate the first-party analytics view for one project.
///
/// This is the canonical computation used by both the Grow Analytics route and
/// `observe_app(surface="analytics")`. It never returns event rows or join-only
/// identifiers.
pub async fn analytics_summary(
    pool: &Pool<Sqlite>,
    project_id: &str,
    window: AnalyticsWindow,
    including_bots: bool,
    limit: usize,
) -> anyhow::Result<AnalyticsSummary> {
    if window == AnalyticsWindow::AllTime {
        return analytics_summary_direct(pool, project_id, window, including_bots, limit).await;
    }
    // Bounded together with the stats endpoint (see `analytics_read_permits`)
    // and by the same time limit, which starts before the wait for a permit.
    // On timeout the future is dropped: the transaction rolls back, and the
    // permit is released only when the borrowed connection work has unwound.
    let work = async {
        let _permit = analytics_read_permits().acquire().await?;
        // The window table lives inside a transaction that is never committed,
        // so rolling back (or dropping this future) removes it; no pooled
        // connection can carry one.
        let mut tx = pool.begin().await?;
        materialize_analytics_window(
            &mut tx,
            project_id,
            window,
            including_bots,
            AnalyticsWindowColumns::default(),
        )
        .await?;
        let summary =
            analytics_summary_on_window(&mut tx, project_id, window, including_bots, limit).await;
        tx.rollback().await?;
        summary
    };
    match tokio::time::timeout(ANALYTICS_READ_LIMIT, work).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!(
            "analytics read took longer than {} s",
            ANALYTICS_READ_LIMIT.as_secs()
        )),
    }
}

/// [`ranked_analytics_counts`] over the materialized window: the ranked rows
/// and the distinct total come from one grouping instead of two scans. The
/// total is the number of non-NULL groups, which is what `count(DISTINCT expr)`
/// counted.
async fn ranked_window_counts(
    conn: &mut sqlx::SqliteConnection,
    including_bots: bool,
    expression: &str,
    extra_filter: &str,
    limit: usize,
) -> anyhow::Result<RankedCounts> {
    let bots = if including_bots {
        ""
    } else {
        " AND is_bot = 0"
    };
    // `expression` and `extra_filter` are fixed call-site literals, never
    // caller input.
    let sql = format!(
        "WITH g AS (
             SELECT {expression} AS name, count(*) AS count
               FROM {ANALYTICS_WINDOW_TABLE}
              WHERE 1 = 1{extra_filter}{bots}
              GROUP BY {expression}
         )
         SELECT name, count, (SELECT count(name) FROM g) AS total
           FROM g
          ORDER BY count DESC, name ASC
          LIMIT {}",
        limit.saturating_add(1)
    );
    let rows = sqlx::query_as::<_, (String, i64, i64)>(sqlx::AssertSqlSafe(sql))
        .fetch_all(&mut *conn)
        .await?;
    let total = rows.first().map(|(_, _, total)| *total).unwrap_or(0);
    let truncated = rows.len() > limit;
    let items = rows
        .into_iter()
        .take(limit)
        .map(|(name, count, _)| RankedCount { name, count })
        .collect();
    Ok(RankedCounts {
        items,
        total,
        limit,
        truncated,
    })
}

/// The human/bot split over the real table for a window. `is_bot IN (0, 1)`
/// names both values the column holds, which lets the planner take two index
/// range seeks on `(project_id, is_bot, created_at)` instead of walking the
/// whole project and testing the date; without it the grouped scan was about
/// seven times slower on 1.4M rows. It changes no figure: a row is counted
/// only when `is_bot` is 0 or 1 either way.
fn bot_split_window_sql(window: AnalyticsWindow) -> String {
    format!(
        "SELECT coalesce(sum(is_bot = 0), 0), coalesce(sum(is_bot = 1), 0)
           FROM analytics_events
          WHERE project_id = ?1 AND is_bot IN (0, 1){}",
        match window {
            AnalyticsWindow::Days(_) => " AND created_at >= datetime('now', ?2)",
            AnalyticsWindow::AllTime => " AND ?2 IS NULL",
        }
    )
}

/// How many analytics reads of the events table may run at once, across the
/// stats endpoint, Henry's `observe_app` and the growth diagnosis. Each copies
/// a window of the table into a temp table.
const ANALYTICS_READS_AT_ONCE: usize = 2;

/// Longest one analytics read may take, the wait for a permit included.
pub const ANALYTICS_READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(180);

pub fn analytics_read_permits() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    static PERMITS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    PERMITS
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(ANALYTICS_READS_AT_ONCE)))
}

/// The aggregation behind [`analytics_summary`], over a window already
/// materialized on `conn` with the same `window` and `including_bots`.
pub async fn analytics_summary_on_window(
    conn: &mut sqlx::SqliteConnection,
    project_id: &str,
    window: AnalyticsWindow,
    including_bots: bool,
    limit: usize,
) -> anyhow::Result<AnalyticsSummary> {
    let bots = if including_bots {
        ""
    } else {
        " AND is_bot = 0"
    };
    let since = window.since_modifier();

    let headline_sql = format!(
        "SELECT count(*) AS event_count,
                coalesce(sum(kind = 'pageview'), 0) AS pageviews,
                count(DISTINCT CASE WHEN kind = 'pageview' THEN visitor_hash END)
                    AS unique_visitors,
                min(date(created_at)) AS range_start,
                max(date(created_at)) AS range_end
           FROM {ANALYTICS_WINDOW_TABLE}
          WHERE 1 = 1{bots}"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(headline_sql))
        .fetch_one(&mut *conn)
        .await?;

    // Bot split reports the full measured traffic even when the headline view
    // excludes bots, so it reads the real table (a covering index answers it)
    // rather than the window copy, which holds only human rows in that case.
    let bot_sql = bot_split_window_sql(window);
    let (human_events, bot_events) = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(bot_sql))
        .bind(project_id)
        .bind(&since)
        .fetch_one(&mut *conn)
        .await?;

    let top_paths = ranked_window_counts(
        conn,
        including_bots,
        "path",
        " AND kind = 'pageview'",
        limit,
    )
    .await?;
    let top_utm_sources = ranked_window_counts(
        conn,
        including_bots,
        "utm_source",
        " AND utm_source IS NOT NULL AND utm_source <> ''",
        limit,
    )
    .await?;
    let top_utm_mediums = ranked_window_counts(
        conn,
        including_bots,
        "utm_medium",
        " AND utm_medium IS NOT NULL AND utm_medium <> ''",
        limit,
    )
    .await?;
    let top_utm_campaigns = ranked_window_counts(
        conn,
        including_bots,
        "coalesce(utm_campaign, utm_source)",
        " AND (utm_campaign IS NOT NULL OR utm_source IS NOT NULL)",
        limit,
    )
    .await?;

    let referrer_rows = sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(format!(
        "SELECT referrer, count(*) AS count
           FROM {ANALYTICS_WINDOW_TABLE}
          WHERE kind = 'pageview'
            AND referrer IS NOT NULL AND referrer <> ''{bots}
          GROUP BY referrer
          ORDER BY count DESC, referrer ASC
          LIMIT {}",
        limit.saturating_mul(20).saturating_add(1)
    )))
    .fetch_all(&mut *conn)
    .await?;
    let top_referrers = referrer_domains(referrer_rows, limit);

    let daily_sql = format!(
        "SELECT date(created_at) AS day,
                coalesce(sum(kind = 'pageview'), 0) AS pageviews,
                count(DISTINCT CASE WHEN kind = 'pageview' THEN visitor_hash END) AS visitors,
                count(*) AS events
           FROM {ANALYTICS_WINDOW_TABLE}
          WHERE 1 = 1{bots}
          GROUP BY date(created_at)
          ORDER BY date(created_at)"
    );
    let daily = sqlx::query(sqlx::AssertSqlSafe(daily_sql))
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|r| -> anyhow::Result<AnalyticsDay> {
            Ok(AnalyticsDay {
                date: r.try_get("day")?,
                pageviews: r.try_get("pageviews")?,
                visitors: r.try_get("visitors")?,
                events: r.try_get("events")?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    Ok(AnalyticsSummary {
        event_count: row.try_get("event_count")?,
        pageviews: row.try_get("pageviews")?,
        unique_visitors: row.try_get("unique_visitors")?,
        human_events,
        bot_events,
        range_start: row.try_get("range_start")?,
        range_end: row.try_get("range_end")?,
        top_paths,
        top_utm_sources,
        top_utm_mediums,
        top_utm_campaigns,
        top_referrers,
        daily,
    })
}

/// Fold raw referrer URLs into ranked domains (shared by both read paths).
fn referrer_domains(referrer_rows: Vec<(String, i64)>, limit: usize) -> RankedCounts {
    let mut by_referrer = BTreeMap::<String, i64>::new();
    for (raw, count) in referrer_rows {
        if let Some(host) = referrer_host(&raw) {
            *by_referrer.entry(host).or_default() += count;
        }
    }
    let mut referrer_items: Vec<_> = by_referrer
        .into_iter()
        .map(|(name, count)| RankedCount { name, count })
        .collect();
    referrer_items.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    let referrer_total = referrer_items.len() as i64;
    let referrer_truncated = referrer_items.len() > limit;
    referrer_items.truncate(limit);
    RankedCounts {
        items: referrer_items,
        total: referrer_total,
        limit,
        truncated: referrer_truncated,
    }
}

// ── Spend ──────────────────────────────────────────────────────────────────

/// A lean per-session spend row read from the `sessions` rollup columns.
#[derive(Debug, Clone)]
pub struct SpendRow {
    pub id: String,
    pub name: String,
    pub working_dir: String,
    pub session_type: String,
    pub cost_usd: f64,
    pub tokens: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSpend {
    pub id: String,
    pub name: String,
    pub working_dir: String,
    pub session_type: String,
    pub cost_usd: f64,
    pub tokens: i64,
    pub updated_at: String,
    pub band: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSpend {
    pub path: String,
    pub label: String,
    pub cost_usd: f64,
    pub tokens: i64,
    pub session_count: usize,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CeilingsView {
    pub soft: f64,
    pub gate: f64,
    pub hard: f64,
}

impl From<BudgetCeilings> for CeilingsView {
    fn from(c: BudgetCeilings) -> Self {
        Self {
            soft: c.soft,
            gate: c.gate,
            hard: c.hard,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetView {
    pub session: CeilingsView,
    pub task: CeilingsView,
}

impl From<BudgetConfig> for BudgetView {
    fn from(c: BudgetConfig) -> Self {
        Self {
            session: c.session.into(),
            task: c.task.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpendSnapshot {
    pub running_total_usd: f64,
    pub total_tokens: i64,
    pub session_count: usize,
    pub budget: BudgetView,
    pub sessions: Vec<SessionSpend>,
    pub projects: Vec<ProjectSpend>,
}

fn band_str(b: BudgetBand) -> &'static str {
    match b {
        BudgetBand::Ok => "ok",
        BudgetBand::Soft => "soft",
        BudgetBand::Gate => "gate",
        BudgetBand::Hard => "hard",
    }
}

fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// Canonical Governance Spend aggregation.
pub fn build_spend_snapshot(
    rows: Vec<SpendRow>,
    project_names: &BTreeMap<String, String>,
    cfg: &BudgetConfig,
    limit: usize,
) -> SpendSnapshot {
    let running_total_usd: f64 = rows.iter().map(|r| r.cost_usd).sum();
    let total_tokens: i64 = rows.iter().map(|r| r.tokens).sum();
    let session_count = rows.len();

    let mut by_project: BTreeMap<String, ProjectSpend> = BTreeMap::new();
    for r in &rows {
        let entry = by_project
            .entry(r.working_dir.clone())
            .or_insert_with(|| ProjectSpend {
                path: r.working_dir.clone(),
                label: project_names
                    .get(&r.working_dir)
                    .cloned()
                    .unwrap_or_else(|| basename(&r.working_dir)),
                cost_usd: 0.0,
                tokens: 0,
                session_count: 0,
            });
        entry.cost_usd += r.cost_usd;
        entry.tokens += r.tokens;
        entry.session_count += 1;
    }
    let mut projects: Vec<ProjectSpend> = by_project.into_values().collect();
    projects.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut sessions: Vec<SessionSpend> = rows
        .into_iter()
        .map(|r| {
            let band = budget_verdict(0.0, r.cost_usd, cfg).band;
            SessionSpend {
                id: r.id,
                name: r.name,
                working_dir: r.working_dir,
                session_type: r.session_type,
                cost_usd: r.cost_usd,
                tokens: r.tokens,
                updated_at: r.updated_at,
                band: band_str(band).to_string(),
            }
        })
        .collect();
    sessions.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    sessions.truncate(limit);

    SpendSnapshot {
        running_total_usd,
        total_tokens,
        session_count,
        budget: (*cfg).into(),
        sessions,
        projects,
    }
}

pub async fn read_spend_rows(pool: &Pool<Sqlite>) -> anyhow::Result<Vec<SpendRow>> {
    let rows = sqlx::query(
        "SELECT id,
                CASE WHEN name != '' THEN name ELSE description END AS label,
                working_dir, session_type,
                COALESCE(accumulated_cost_usd, 0.0) AS cost,
                COALESCE(accumulated_total_tokens, 0) AS tokens,
                updated_at
           FROM sessions
          WHERE COALESCE(accumulated_cost_usd, 0.0) > 0.0
             OR COALESCE(accumulated_total_tokens, 0) > 0
          ORDER BY cost DESC, id",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .iter()
        .map(|row| SpendRow {
            id: row.try_get("id").unwrap_or_default(),
            name: row.try_get("label").unwrap_or_default(),
            working_dir: row.try_get("working_dir").unwrap_or_default(),
            session_type: row.try_get("session_type").unwrap_or_default(),
            cost_usd: row.try_get("cost").unwrap_or(0.0),
            tokens: row.try_get("tokens").unwrap_or(0),
            updated_at: row.try_get("updated_at").unwrap_or_default(),
        })
        .collect())
}

pub async fn read_project_names(pool: &Pool<Sqlite>) -> anyhow::Result<BTreeMap<String, String>> {
    let rows = sqlx::query("SELECT root_path, name FROM projects WHERE root_path IS NOT NULL")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let path: String = row.try_get("root_path").ok()?;
            let name: String = row.try_get("name").ok()?;
            if path.is_empty() {
                None
            } else {
                Some((path, name))
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn analytics_summary_is_aggregate_bot_filtered_and_explicitly_capped() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE analytics_events (
                project_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                path TEXT NOT NULL,
                visitor_hash TEXT,
                is_bot INTEGER NOT NULL,
                referrer TEXT,
                utm_source TEXT,
                utm_medium TEXT,
                utm_campaign TEXT,
                created_at TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        for row in [
            ("pageview", "/one", "v1", 0, "newsletter", "email", "launch"),
            ("pageview", "/one", "v1", 0, "newsletter", "email", "launch"),
            ("pageview", "/two", "v2", 0, "search", "organic", ""),
            ("event", "/one", "v1", 0, "", "", ""),
            ("event", "/two", "v2", 0, "", "", ""),
            ("pageview", "/bot", "bot", 1, "", "", ""),
        ] {
            sqlx::query(
                "INSERT INTO analytics_events
                    (project_id, kind, path, visitor_hash, is_bot, referrer, utm_source,
                     utm_medium, utm_campaign, created_at)
                 VALUES ('p1', ?, ?, ?, ?, null, nullif(?, ''), nullif(?, ''),
                         nullif(?, ''), '2026-07-30T12:00:00Z')",
            )
            .bind(row.0)
            .bind(row.1)
            .bind(row.2)
            .bind(row.3)
            .bind(row.4)
            .bind(row.5)
            .bind(row.6)
            .execute(&pool)
            .await
            .unwrap();
        }

        let summary = analytics_summary(&pool, "p1", AnalyticsWindow::AllTime, false, 1)
            .await
            .unwrap();
        assert_eq!(summary.event_count, 5);
        assert_eq!(summary.pageviews, 3);
        assert_eq!(summary.unique_visitors, 2);
        assert_eq!(summary.human_events, 5);
        assert_eq!(summary.bot_events, 1);
        assert_eq!(summary.range_start.as_deref(), Some("2026-07-30"));
        assert_eq!(summary.top_paths.items[0].name, "/one");
        assert_eq!(summary.top_paths.items[0].count, 2);
        assert_eq!(summary.top_paths.total, 2);
        assert!(summary.top_paths.truncated);
        assert_eq!(summary.top_utm_campaigns.items[0].name, "launch");
    }

    /// (project, kind, path, visitor, bot, referrer, utm source/medium/campaign,
    /// days ago).
    type FixtureRow = (
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
        i64,
        Option<&'static str>,
        [&'static str; 3],
        i64,
    );

    /// The windowed read (one TEMP table, merged ranked totals) must give the
    /// same summary as the straight per-figure queries, bots and nulls and
    /// ties and the row cap included, for every window and bot setting.
    #[tokio::test]
    async fn the_windowed_bot_split_seeks_the_date_range_in_the_index() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE analytics_events (
                id TEXT, project_id TEXT NOT NULL, kind TEXT, path TEXT, name TEXT,
                visitor_hash TEXT, session_id TEXT, referrer TEXT, properties TEXT,
                utm_source TEXT, utm_medium TEXT, utm_campaign TEXT,
                is_bot INTEGER NOT NULL, created_at TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        for index in [
            "CREATE INDEX idx_analytics_events_project_time
             ON analytics_events(project_id, created_at)",
            "CREATE INDEX idx_analytics_events_project_bot_time
             ON analytics_events(project_id, is_bot, created_at)",
        ] {
            sqlx::query(index).execute(&pool).await.unwrap();
        }
        let sql = format!(
            "EXPLAIN QUERY PLAN {}",
            bot_split_window_sql(AnalyticsWindow::days(30))
        );
        let query = sqlx::query_as::<_, (i64, i64, i64, String)>(sqlx::AssertSqlSafe(sql))
            .bind("p1")
            .bind("-30 days");
        let plan: Vec<(i64, i64, i64, String)> =
            futures::TryStreamExt::try_collect(query.fetch(&pool))
                .await
                .unwrap();
        let text = plan
            .iter()
            .map(|r| r.3.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(
            text.contains("idx_analytics_events_project_bot_time") && text.contains("created_at>?"),
            "the date bound must be an index range, not a filter after a project scan: {text}"
        );
    }

    #[tokio::test]
    async fn windowed_summary_matches_the_direct_queries() {
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE analytics_events (
                project_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                path TEXT NOT NULL,
                visitor_hash TEXT,
                is_bot INTEGER NOT NULL,
                referrer TEXT,
                utm_source TEXT,
                utm_medium TEXT,
                utm_campaign TEXT,
                created_at TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        // (project, kind, path, visitor, bot, referrer, utm source/medium/
        // campaign, days ago). Includes a null visitor, empty strings, a
        // campaign-less source, exact count ties, a second project, and rows
        // outside the 7 and 30 day windows.
        let rows: Vec<FixtureRow> = vec![
            (
                "p1",
                "pageview",
                "/a",
                Some("v1"),
                0,
                Some("https://www.Example.com/x?y=1"),
                ["news", "email", "launch"],
                1,
            ),
            (
                "p1",
                "pageview",
                "/a",
                Some("v2"),
                0,
                Some("https://example.com/"),
                ["news", "email", ""],
                2,
            ),
            (
                "p1",
                "pageview",
                "/b",
                Some("v1"),
                0,
                Some("https://other.org"),
                ["", "", ""],
                2,
            ),
            ("p1", "pageview", "/b", None, 0, Some(""), ["", "", ""], 3),
            (
                "p1",
                "pageview",
                "/c",
                Some("v3"),
                0,
                None,
                ["search", "", ""],
                5,
            ),
            (
                "p1",
                "pageview",
                "/c",
                Some("v3"),
                1,
                Some("https://bot.example"),
                ["bot", "bot", "botc"],
                5,
            ),
            (
                "p1",
                "event",
                "/a",
                Some("v1"),
                0,
                None,
                ["", "", "viaevent"],
                6,
            ),
            ("p1", "event", "/a", Some("v2"), 1, None, ["", "", ""], 6),
            (
                "p1",
                "pageview",
                "/old",
                Some("v9"),
                0,
                Some("https://old.example"),
                ["old", "old", "old"],
                20,
            ),
            (
                "p1",
                "pageview",
                "/older",
                Some("v8"),
                0,
                Some("https://older.example"),
                ["older", "", ""],
                80,
            ),
            (
                "p2",
                "pageview",
                "/other-project",
                Some("z"),
                0,
                Some("https://z.example"),
                ["z", "z", "z"],
                1,
            ),
        ];
        for (project, kind, path, visitor, bot, referrer, utm, days_ago) in rows {
            sqlx::query(
                "INSERT INTO analytics_events
                    (project_id, kind, path, visitor_hash, is_bot, referrer, utm_source,
                     utm_medium, utm_campaign, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, nullif(?, ''), nullif(?, ''), nullif(?, ''),
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?))",
            )
            .bind(project)
            .bind(kind)
            .bind(path)
            .bind(visitor)
            .bind(bot)
            .bind(referrer)
            .bind(utm[0])
            .bind(utm[1])
            .bind(utm[2])
            .bind(format!("-{days_ago} days"))
            .execute(&pool)
            .await
            .unwrap();
        }

        for (days, bots, limit) in [
            (7, false, 1),
            (7, true, 2),
            (30, false, 10),
            (30, true, 1),
            (90, false, 3),
            (365, true, 10),
        ] {
            let window = AnalyticsWindow::days(days);
            let windowed = analytics_summary(&pool, "p1", window, bots, limit)
                .await
                .unwrap();
            let direct = analytics_summary_direct(&pool, "p1", window, bots, limit)
                .await
                .unwrap();
            assert_eq!(
                format!("{windowed:?}"),
                format!("{direct:?}"),
                "days={days} bots={bots} limit={limit}"
            );
            assert!(windowed.event_count > 0, "the fixture must hit the window");
        }

        // No window table is left behind on a pooled connection.
        for _ in 0..2 {
            let mut conn = pool.acquire().await.unwrap();
            let left: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_temp_master WHERE name = 'analytics_window'",
            )
            .fetch_one(&mut *conn)
            .await
            .unwrap();
            assert_eq!(left, 0);
        }
        // An empty project is all zeros, not an error.
        let empty = analytics_summary(&pool, "nobody", AnalyticsWindow::days(30), false, 5)
            .await
            .unwrap();
        assert_eq!(empty.event_count, 0);
        assert_eq!(empty.top_paths.total, 0);
        assert!(empty.top_paths.items.is_empty());
    }

    #[test]
    fn spend_snapshot_matches_governance_rollup_and_caps_sessions() {
        let rows = vec![
            SpendRow {
                id: "s1".into(),
                name: "First".into(),
                working_dir: "/projects/one".into(),
                session_type: "user".into(),
                cost_usd: 1.25,
                tokens: 100,
                updated_at: "2026-07-30T00:00:00Z".into(),
            },
            SpendRow {
                id: "s2".into(),
                name: "Second".into(),
                working_dir: "/projects/two".into(),
                session_type: "scheduled".into(),
                cost_usd: 3.75,
                tokens: 300,
                updated_at: "2026-07-30T01:00:00Z".into(),
            },
        ];
        let names = BTreeMap::from([
            ("/projects/one".to_string(), "One".to_string()),
            ("/projects/two".to_string(), "Two".to_string()),
        ]);
        let snapshot = build_spend_snapshot(rows, &names, &BudgetConfig::default(), 1);
        assert_eq!(snapshot.running_total_usd, 5.0);
        assert_eq!(snapshot.total_tokens, 400);
        assert_eq!(snapshot.session_count, 2);
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].name, "Second");
        assert_eq!(snapshot.projects.len(), 2);
        assert_eq!(snapshot.projects[0].label, "Two");
    }

    #[tokio::test]
    async fn spend_read_uses_session_rollups_and_omits_unmeasured_sessions() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL,
                working_dir TEXT NOT NULL,
                session_type TEXT NOT NULL,
                accumulated_cost_usd REAL,
                accumulated_total_tokens INTEGER,
                updated_at TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions VALUES
                ('measured', 'Measured', '', '/p', 'user', 1.5, 42, '2026-07-30'),
                ('empty', 'Empty', '', '/p', 'user', 0.0, 0, '2026-07-30')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let rows = read_spend_rows(&pool).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "measured");
        assert_eq!(rows[0].cost_usd, 1.5);
        assert_eq!(rows[0].tokens, 42);
    }
}
