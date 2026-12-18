//! Analytics drain poller — the daemon half of relay-and-drain
//! (see `docs/architecture/LOCAL_FIRST_WEB_ANALYTICS.md`).
//!
//! A public site cannot beacon to this daemon: the browser would have to reach
//! a home machine behind NAT over HTTP from an HTTPS page. So the direction is
//! inverted. The site collects same-origin into its own database and exposes an
//! authenticated drain endpoint; this loop pulls outbound ONCE A DAY per site,
//! plus once shortly after boot, plus whenever the user clicks Refresh in the
//! analytics panel. There is no other timer — see [`POLL_INTERVAL`] for why
//! anything faster costs real money, and [`drain_now`] for the on-demand pass.
//!
//! Two properties fall out of that, and both are the point:
//!   * nothing inbound is exposed — no tunnel, no port-forward, no third party
//!     in the data path;
//!   * daemon downtime costs nothing. Events accumulate on the always-on side,
//!     and a machine that slept for a week catches up on wake.
//!
//! Correctness rests on two things the naive version gets wrong: rows carry the
//! source's row id into `source_event_id` (UNIQUE per project) so a retried or
//! overlapping drain is a no-op rather than double-counted traffic, and the
//! source's own timestamp is written to `created_at` rather than letting it
//! default to the fetch time, which would collapse history into one day.

use crate::routes::analytics_behaviour;
use crate::routes::analytics_classify as classify;
use crate::state::AppState;
use permagent::projects;
use serde::Deserialize;
use sqlx::{Pool, Sqlite};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// The one and only cadence: each site is drained once a day.
///
/// There is deliberately no shorter timer anywhere in this module — no tick, no
/// per-project backoff, no "poll quiet sites less often" heuristic. Every poll
/// is a real query into the SITE's database, not ours, and a Postgres that
/// scales to zero (Neon suspends after five idle minutes) simply cannot reach
/// idle while anything is knocking. The 120-second poller this replaces ran
/// three quiet sites for ~860 compute-hours in August 2026 and billed $91,
/// entirely for asking. An earlier attempt at backing quiet sites off to an
/// hour was still 24 wake-ups a day — still 24 hours of compute — which is why
/// the heuristic is gone rather than retuned: the interval has to clear the
/// site's own idle timeout by a wide margin, for every site, busy or quiet.
///
/// Freshness is paid back two ways, both of them events rather than timers:
///   * the pass at [`BOOT_DELAY`] after the daemon starts, so a restart or an
///     update never loses a day; and
///   * [`drain_now`], which the analytics panel's Refresh button calls, so the
///     user can always pull the last few hours on demand.
///
/// Daemon downtime still costs nothing: the site keeps accumulating, and the
/// next pass catches up from the stored cursor.
const POLL_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Let boot settle before the first pass (same courtesy as watcher_insights).
const BOOT_DELAY: Duration = Duration::from_secs(45);
const PAGE_LIMIT: u32 = 500;
/// Ceiling on the pages one pass will walk — a guard against a broken or
/// hostile relay that answers a full page forever, not a fairness quota.
///
/// It was 20 (10k events) when a project was polled every two minutes, where
/// anything left over was picked up 120 seconds later. At one pass a day the
/// leftovers wait 24 hours, so a site busier than the cap falls permanently
/// further behind and eventually loses events off the far end of the relay's
/// own retention. 200 pages is 100k events per site per day — two orders of
/// magnitude above what these sites produce — and still bounded.
const MAX_PAGES_PER_PASS: u32 = 200;
/// First cursor value for a project that has never drained. Every subsequent
/// request must carry the id of the last row ingested — see
/// [`a_second_pass_asks_for_rows_after_the_first_pass`] for the regression this
/// keeps nailed down.
const FIRST_CURSOR: &str = "0";
/// How long collected events are kept. Beyond the dashboard's longest window,
/// so nothing displayable is ever removed.
const RETENTION_DAYS: u32 = 400;
/// Ceiling on how many days of missed rollups one project will backfill in a
/// single pass — a guard against a corrupted or very old
/// `analytics_rollup_state` row walking months of history, not a fairness
/// quota. 35 days comfortably covers the "machine slept for a week" case the
/// event drain itself is documented to catch up on (see the module doc).
const MAX_ROLLUP_DAYS_PER_PASS: i64 = 35;

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client builds")
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DrainEvent {
    /// Source row id — monotonic, and the cursor. Accepts a number or string
    /// so a bigint/uuid-ish id survives JSON without the site having to care.
    #[serde(deserialize_with = "id_as_string")]
    id: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    referrer: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    visitor_hash: Option<String>,
    /// Event time, ISO-8601. Missing means the site is misimplemented; we fall
    /// back to now rather than dropping the event.
    #[serde(default)]
    at: Option<String>,

    // ── v40 dimensions ──
    // All optional: a relay built against the earlier contract keeps working
    // and simply carries none of them, rather than failing to parse and
    // stalling the cursor.
    /// Flat scalar event payload. Re-sanitized here rather than trusted: the
    /// site's collector is written by a coding agent against a brief, and the
    /// clamps are ours to enforce.
    #[serde(default)]
    properties: Option<serde_json::Value>,
    #[serde(default)]
    is_bot: Option<bool>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    utm_source: Option<String>,
    #[serde(default)]
    utm_medium: Option<String>,
    #[serde(default)]
    utm_campaign: Option<String>,
    #[serde(default)]
    country: Option<String>,
    /// Raw user agent, if the relay sends it. Used ONLY to classify is_bot when
    /// the site did not, and the device class when the relay sent none; never
    /// stored.
    #[serde(default)]
    user_agent: Option<String>,
    /// Device class the relay derived from the user agent at its own collect
    /// time (`mobile` / `tablet` / `desktop`, install brief v3). Anything else
    /// is ignored rather than stored.
    #[serde(default)]
    device: Option<String>,
}

fn id_as_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        other => Err(serde::de::Error::custom(format!(
            "drain event id must be a string or number, got {other}"
        ))),
    }
}

/// Same number-or-string tolerance as `id_as_string`, for the optional
/// envelope ids. A relay whose ids are `bigIncrements` naturally emits them as
/// JSON numbers; without this, one such response fails to parse and stalls the
/// cursor for that project entirely.
fn opt_id_as_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    match Option::<serde_json::Value>::deserialize(d)? {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s)),
        Some(serde_json::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(other) => Err(serde::de::Error::custom(format!(
            "drain envelope id must be a string or number, got {other}"
        ))),
    }
}

/// The drain envelope. **`camelCase`, like `DrainEvent`** — the install brief
/// tells the site to emit `latestId` / `firstAvailableId`, and without the
/// rename neither field ever bound: both v41 features (drain-lag reporting and
/// retention-gap detection) were reading `None` from every spec-compliant
/// relay and failing silently, which is exactly the class of hole the
/// retention detector was written to catch.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DrainResponse {
    #[serde(default)]
    events: Vec<DrainEvent>,
    /// Newest event id the relay currently holds (spec v41, optional). Lets
    /// the daemon report drain lag rather than infer health from silence.
    #[serde(default, deserialize_with = "opt_id_as_string")]
    latest_id: Option<String>,
    /// OLDEST event id the relay still holds (spec v41, optional). When this is
    /// greater than our cursor, the site's retention pruned rows the daemon
    /// never fetched — it slept past the window — and the resulting hole is
    /// otherwise INVISIBLE: the drain just resumes and under-reports forever.
    #[serde(default, deserialize_with = "opt_id_as_string")]
    first_available_id: Option<String>,
}

/// The entire schedule: one pass shortly after boot, then one a day.
///
/// There is no other timer. `sleep(POLL_INTERVAL)` between passes IS the
/// pacing — the per-project deadline map and the doubling backoff that used to
/// live here are gone, because any of them running faster than daily defeats
/// the point (see [`POLL_INTERVAL`]). Everything more urgent than a day arrives
/// through [`drain_now`] instead, on the user's click.
/// Build the partial index the stats query's identity check reads, once the
/// daemon has been serving for [`BOOT_DELAY`] (so it is off the startup path),
/// and try again every ten minutes, up to five times, if it fails. The build
/// holds the database write lock for as long as it takes (about 12 s of wall
/// time for 1.8M rows on a busy machine) and its duration is logged. Until it
/// exists the stats query uses the slower plain scan.
fn spawn_identity_index_build(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(BOOT_DELAY).await;
        for attempt in 1..=5u32 {
            let started = std::time::Instant::now();
            let built = match state.session_manager().pool_clone().await {
                Ok(pool) => {
                    permagent::session::spectral_schema::ensure_analytics_identity_index(&pool)
                        .await
                        .map_err(|e| e.to_string())
                }
                Err(e) => Err(e.to_string()),
            };
            match built {
                Ok(()) => {
                    tracing::info!(
                        target: "analytics_drain",
                        "identity index ready after {} ms (attempt {attempt})",
                        started.elapsed().as_millis()
                    );
                    return;
                }
                Err(e) => tracing::warn!(
                    target: "analytics_drain",
                    "identity index not built (attempt {attempt}, {} ms): {e}",
                    started.elapsed().as_millis()
                ),
            }
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    });
}

pub fn spawn(state: Arc<AppState>) {
    spawn_identity_index_build(state.clone());
    tokio::spawn(async move {
        tokio::time::sleep(BOOT_DELAY).await;
        loop {
            if let Err(e) = run_once(&state).await {
                tracing::debug!(target: "analytics_drain", "drain pass skipped: {e}");
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
}

async fn run_once(state: &AppState) -> Result<(), String> {
    // The global off-switch stays a plain early return rather than an audited
    // block: it covers requests that were never built, and the per-project
    // guard below is the audited choke point that covers every request a pass
    // actually makes.
    if permagent::sovereignty::global_sovereign_mode() {
        return Ok(());
    }
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| e.to_string())?;
    prune_old_events(&pool).await;
    let projects = projects::list_projects(&pool, Some("active")).await?;
    for project in &projects {
        let Some(outcome) = drain_one(&pool, project).await else {
            continue;
        };
        match outcome {
            Ok(0) => {}
            Ok(n) => tracing::info!(
                target: "analytics_drain",
                project = %project.name, ingested = n, "analytics drained"
            ),
            Err(e) => tracing::warn!(
                target: "analytics_drain",
                project = %project.name, "analytics drain failed: {e}"
            ),
        }
        // Fix-as-found (memory-feed lane, 2026-09-25, backfill 2026-09-26): one
        // Brain fact per project per day, fed from this SAME daily pass so it
        // needs no timer of its own. `rollup_backlog` walks every day since
        // this project's last successful rollup (bounded by
        // `MAX_ROLLUP_DAYS_PER_PASS`) rather than only ever "yesterday" — a
        // multi-day outage must not permanently lose every day but the most
        // recent. Best-effort throughout: a rollup failure must never stop
        // the drain loop from reaching the next project.
        rollup_backlog(&pool, &project.id, &project.name).await;
    }
    sweep_behavioural_bots(&pool, &projects).await;
    Ok(())
}

/// Lazily creates the tiny state table that remembers, per project, the last
/// date [`rollup_analytics_day`] was successfully run for (fix-as-found,
/// backfill lane 2026-09-26). Without it the daily pass only ever knew
/// "yesterday": a machine down for several days drained every backlogged raw
/// event into `analytics_events` (the cursor-based drain is fine) but fed the
/// Brain a rollup fact for only the single most recent day — every earlier
/// day's pageviews/CTA data sat in the database and was never surfaced.
/// `CREATE TABLE IF NOT EXISTS` here, next to the code that uses it, mirrors
/// how other single-file state (e.g. `council_weekly_parents`) is owned.
async fn ensure_rollup_state_table(pool: &Pool<Sqlite>) -> Result<(), String> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS analytics_rollup_state (
            project_id TEXT PRIMARY KEY,
            last_rolled_up_date TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

async fn last_rolled_up_date(pool: &Pool<Sqlite>, project_id: &str) -> Option<chrono::NaiveDate> {
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT last_rolled_up_date FROM analytics_rollup_state WHERE project_id = ?",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    stored.and_then(|s| chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok())
}

async fn set_last_rolled_up_date(
    pool: &Pool<Sqlite>,
    project_id: &str,
    date: chrono::NaiveDate,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO analytics_rollup_state (project_id, last_rolled_up_date) VALUES (?1, ?2)
         ON CONFLICT(project_id) DO UPDATE SET last_rolled_up_date = excluded.last_rolled_up_date",
    )
    .bind(project_id)
    .bind(date.format("%Y-%m-%d").to_string())
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Roll up every day since `project_id`'s last successful rollup, through
/// yesterday, instead of only ever computing the single most recent day.
///
/// A project that has never been rolled up starts at yesterday, same as the
/// original single-day behaviour — there is no earlier "last success" to
/// resume from, and walking a brand-new project's entire history on first
/// sight would be a surprise cost, not a backfill. A project that fell behind
/// (daemon downtime, a missed pass) resumes the day after its last success,
/// bounded by [`MAX_ROLLUP_DAYS_PER_PASS`] so a corrupted or ancient cursor
/// cannot walk unbounded history.
///
/// Stops at the first failing day so the next pass retries from there — the
/// persisted cursor only ever advances past a day that actually succeeded.
async fn rollup_backlog(pool: &Pool<Sqlite>, project_id: &str, project_name: &str) {
    if let Err(e) = ensure_rollup_state_table(pool).await {
        tracing::debug!(
            target: "analytics_drain",
            project = %project_name, "analytics rollup state unavailable: {e}"
        );
        return;
    }
    let yesterday = (chrono::Utc::now() - chrono::Duration::days(1)).date_naive();
    let earliest = last_rolled_up_date(pool, project_id)
        .await
        .map(|d| d + chrono::Duration::days(1))
        .unwrap_or(yesterday);
    let mut date = earliest.max(yesterday - chrono::Duration::days(MAX_ROLLUP_DAYS_PER_PASS));
    if date > yesterday {
        return; // already caught up — e.g. a second pass on the same day
    }
    loop {
        if let Err(e) = rollup_analytics_day(pool, project_id, project_name, date).await {
            tracing::debug!(
                target: "analytics_drain",
                project = %project_name, %date, "analytics rollup skipped: {e}"
            );
            break;
        }
        if let Err(e) = set_last_rolled_up_date(pool, project_id, date).await {
            tracing::debug!(
                target: "analytics_drain",
                project = %project_name, "could not persist rollup progress: {e}"
            );
            break;
        }
        if date >= yesterday {
            break;
        }
        date += chrono::Duration::days(1);
    }
}

/// Feed the Brain one memory summarizing `project_id`'s first-party analytics
/// for `date` (memory-feed lane, fix-as-found 2026-09-25) — pageviews, CTA
/// clicks (`analytics_events` rows with `kind='event' AND name='cta_click'`,
/// the convention `first_party_analytics.rs` documents), and the day's top
/// page. Keyed `analytics:{project_id}:{date}` so re-running this for the same
/// day (a restart, a second daily pass after a long sleep) upserts the same
/// fact instead of piling up duplicates. Returns the fed content for tests; a
/// day with no pageviews and no CTA clicks feeds nothing — a silent day is not
/// a fact worth remembering, and would otherwise read as "0 of everything"
/// forever once the project goes quiet.
pub async fn rollup_analytics_day(
    pool: &Pool<Sqlite>,
    project_id: &str,
    project_name: &str,
    date: chrono::NaiveDate,
) -> Result<Option<String>, String> {
    let date_str = date.format("%Y-%m-%d").to_string();
    let start = format!("{date_str}T00:00:00.000Z");
    let end = format!("{date_str}T23:59:59.999Z");

    let pageviews: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM analytics_events \
         WHERE project_id = ? AND kind = 'pageview' AND created_at >= ? AND created_at <= ?",
    )
    .bind(project_id)
    .bind(&start)
    .bind(&end)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;

    let cta_clicks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM analytics_events \
         WHERE project_id = ? AND kind = 'event' AND name = 'cta_click' \
           AND created_at >= ? AND created_at <= ?",
    )
    .bind(project_id)
    .bind(&start)
    .bind(&end)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;

    if pageviews == 0 && cta_clicks == 0 {
        return Ok(None);
    }

    let top_page: Option<String> = sqlx::query_scalar(
        "SELECT path FROM analytics_events \
         WHERE project_id = ? AND kind = 'pageview' AND created_at >= ? AND created_at <= ? \
         GROUP BY path ORDER BY COUNT(*) DESC, path ASC LIMIT 1",
    )
    .bind(project_id)
    .bind(&start)
    .bind(&end)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;

    let content = match &top_page {
        Some(p) => format!(
            "{project_name}, {date_str}: {pageviews} pageviews, {cta_clicks} CTA clicks, top page {p}"
        ),
        None => format!(
            "{project_name}, {date_str}: {pageviews} pageviews, {cta_clicks} CTA clicks"
        ),
    };

    permagent::brain_feed::feed_for_project(
        pool,
        permagent::brain_feed::FeedSource::Analytics,
        permagent::brain_feed::feed_key("analytics", project_id, &date_str),
        project_id,
        content.clone(),
    )
    .await;

    Ok(Some(content))
}

/// Drain ONE project and persist what the pass learned.
///
/// `None` means there was nothing to drain — analytics off, no drain URL
/// configured yet, no secret, or egress denied — as opposed to `Some(Err(_))`,
/// which is a pass that ran and failed. The caller needs that distinction:
/// only a project that was really polled should be paced.
async fn drain_one(
    pool: &Pool<Sqlite>,
    project: &projects::Project,
) -> Option<Result<usize, String>> {
    let mut config = crate::routes::first_party_analytics::drain_config(project)?;
    let drain_url = config.drain_url.clone()?;
    let secret = crate::routes::first_party_analytics::stored_drain_secret_readonly(&project.id)?;

    // This is the audited choke point for outbound drain HTTP; a mid-pass
    // sovereign flip or unwritable audit skips the project rather than
    // egressing unaudited.
    if !permagent::sovereignty::guard_outbound_egress(
        permagent::sovereignty::EgressKind::AnalyticsPull,
        &drain_url,
        &project.id,
    )
    .await
    {
        return None;
    }

    // The public site URL is passed alongside the drain URL: the drain endpoint
    // can live on a relay domain, and it is the SITE's host that decides what
    // counts as a self-referral (see `drain_project`).
    let outcome = drain_project(
        pool,
        &project.id,
        project.site_url.as_deref(),
        &drain_url,
        &secret,
        &mut config,
    )
    .await;
    // New rows: the cached aggregates are kept, but refreshed on their next
    // view. (A partial pass that then failed still inserted what it did.)
    if !matches!(outcome, Ok(0)) {
        crate::routes::first_party_analytics::mark_stats_stale(&project.id);
    }
    // Persist the cursor/status regardless of outcome: a partial catch-up
    // must keep its progress, and a failure must be visible in the UI
    // rather than looking like a quiet traffic day.
    if let Err(e) =
        crate::routes::first_party_analytics::persist_drain_state(pool, project, &config).await
    {
        tracing::warn!(target: "analytics_drain", "could not persist drain state: {e}");
    }
    Some(outcome)
}

/// Drain one project RIGHT NOW, on the user's say-so, ignoring the daily
/// pacing entirely.
///
/// This is the other half of [`POLL_INTERVAL`]: the background loop is allowed
/// to be a day stale precisely because the UI can ask for a pass whenever the
/// numbers actually matter. It is a manual, per-project action behind the
/// bearer choke point, so it does not need pacing of its own — and it must not
/// consult it either, or "check now" would silently do nothing for 24 hours.
///
/// `Ok(None)` is "nothing to drain" (see [`drain_one`]); the sovereign
/// off-switch is honoured here exactly as in the loop.
pub async fn drain_now(
    pool: &Pool<Sqlite>,
    project: &projects::Project,
) -> Result<Option<usize>, String> {
    if permagent::sovereignty::global_sovereign_mode() {
        return Err("sovereign mode is on — outbound drain is blocked".to_string());
    }
    match drain_one(pool, project).await {
        None => Ok(None),
        Some(Ok(n)) => {
            tracing::info!(
                target: "analytics_drain",
                project = %project.name, ingested = n, "analytics drained on request"
            );
            Ok(Some(n))
        }
        Some(Err(e)) => Err(e),
    }
}

/// Behavioural bot classification — the second half of bot detection.
///
/// The UA test runs at ingest and cannot see a headless browser, which sends a
/// stock Chrome UA (see `routes::analytics_behaviour` for the 2026-08-13/14
/// crawl this exists for). This pass reads behaviour out of what is already
/// stored instead, so it must run AFTER the drain: the rows that need it most
/// are the ones that just arrived in a backfill, days after the traffic
/// happened.
///
/// Best-effort and non-fatal, like the prune above.
///
/// It LOGS whenever it changes anything, because it changes numbers the user
/// reads — a guard that silently rewrites history is indistinguishable from a
/// bug in the dashboard. It stays silent when it changes nothing, which is
/// every tick but the rare one.
async fn sweep_behavioural_bots(pool: &Pool<Sqlite>, projects: &[projects::Project]) {
    match analytics_behaviour::flag_behavioural_bots(pool, analytics_behaviour::WINDOW_DAYS).await {
        Ok(sweep) if !sweep.is_empty() => {
            // Rows were reclassified as automated: every figure that counted
            // them as people is out of date.
            for id in &sweep.projects {
                crate::routes::first_party_analytics::mark_stats_stale(id);
            }
            // Project names where we have them; a sweep can touch a project
            // that is no longer active, and an id is better than nothing.
            let named = sweep
                .projects
                .iter()
                .map(|id| {
                    projects
                        .iter()
                        .find(|p| &p.id == id)
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| id.clone())
                })
                .collect::<Vec<_>>()
                .join(", ");
            tracing::info!(
                target: "analytics_drain",
                rows = sweep.rows_flagged,
                device_days = sweep.device_days,
                projects = %named,
                "reclassified traffic as automated by behaviour \
                 (>= {} pageviews with a distinct session per pageview)",
                analytics_behaviour::MIN_PAGEVIEWS
            );
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(
            target: "analytics_drain",
            "behavioural bot classification failed: {e}"
        ),
    }
}

/// Retention. `analytics_events` otherwise grows forever: the drain is a
/// read-only cursor that never deletes, so every pageview ever collected stays
/// in this database. The dashboard's longest window is a year, so anything
/// older cannot be displayed and is pure storage cost.
///
/// Best-effort and non-fatal: a failed prune must never stop a drain pass.
async fn prune_old_events(pool: &Pool<Sqlite>) {
    match sqlx::query("DELETE FROM analytics_events WHERE created_at < datetime('now', ?1)")
        .bind(format!("-{RETENTION_DAYS} days"))
        .execute(pool)
        .await
    {
        Ok(r) if r.rows_affected() > 0 => {
            crate::routes::first_party_analytics::mark_all_stats_stale();
            crate::routes::growth_actions::mark_figures_stale();
            tracing::info!(
                target: "analytics_drain",
                pruned = r.rows_affected(),
                "pruned analytics events older than {RETENTION_DAYS} days"
            )
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(target: "analytics_drain", "analytics prune failed: {e}"),
    }
}

async fn drain_project(
    pool: &Pool<Sqlite>,
    project_id: &str,
    site_url: Option<&str>,
    drain_url: &str,
    secret: &str,
    config: &mut crate::routes::first_party_analytics::DrainState,
) -> Result<usize, String> {
    let mut total = 0usize;
    // The drain URL is the relay endpoint and may be on a different host from
    // the public site. Use the project's authoritative site URL for the
    // self-referral drop; if it is absent, leave the host unknown rather than
    // silently discarding referrals to the relay host.
    let site_host = site_url.and_then(classify::referrer_host);
    // A retention gap is not an error — the drain succeeds, it just succeeds
    // over a hole. It therefore reached the success path at the bottom, which
    // clears `last_error`, and the one durable record that data was lost was
    // erased before the caller ever persisted it. Carried out of the loop so
    // the success path can keep it.
    let mut retention_warning: Option<String> = None;
    for _ in 0..MAX_PAGES_PER_PASS {
        // The cursor, or the beginning if this project has never drained. It is
        // read from `config` on EVERY page and every pass, and `config` is
        // persisted by the caller, which is what makes a pass resume where the
        // last one stopped instead of re-pulling the table.
        let since = config
            .cursor
            .clone()
            .unwrap_or_else(|| FIRST_CURSOR.to_string());
        // Strips any since/limit already baked into the configured URL — see
        // `drain_page_url` for the silent stall this prevents.
        let url =
            crate::routes::first_party_analytics::drain_page_url(drain_url, &since, PAGE_LIMIT);

        let resp = http_client()
            .get(&url)
            .header("x-permagent-key", secret)
            .send()
            .await
            .map_err(|e| {
                let msg = format!("network error: {e}");
                config.last_error = Some(msg.clone());
                msg
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let msg = format!(
                "drain returned {status}: {}",
                body.chars().take(200).collect::<String>()
            );
            config.last_error = Some(msg.clone());
            return Err(msg);
        }

        let parsed: DrainResponse = resp.json().await.map_err(|e| {
            let msg = format!("malformed drain response: {e}");
            config.last_error = Some(msg.clone());
            msg
        })?;

        // Record what the relay says it holds, every page (last wins). Set
        // even on an empty page: "cursor == latest" is the proof of caught-up.
        if parsed.latest_id.is_some() {
            config.relay_latest_id = parsed.latest_id.clone();
        }

        // Retention hole: the relay's oldest surviving row is newer than where
        // we left off, so events were pruned before we ever fetched them. Say
        // so loudly and durably — a silent under-report is indistinguishable
        // from a quiet traffic week, which is exactly how this stays unnoticed.
        if let (Some(first), Some(cursor)) = (&parsed.first_available_id, &config.cursor) {
            if numeric_id_gt(first, cursor) {
                let msg = format!(
                    "retention gap: the site's oldest kept event is {first} but this hub last \
                     drained {cursor} — events in between were pruned before they were \
                     collected and cannot be recovered"
                );
                tracing::warn!(target: "analytics_drain", "{msg}");
                retention_warning = Some(msg.clone());
                // Also set now, so an early `?` return from ingest below still
                // carries the explanation out with it.
                config.last_error = Some(msg);
                // Skip forward: staying behind the retention floor would refetch
                // nothing forever while the backlog silently grew.
                config.cursor = Some(first.clone());
            }
        }

        let batch = parsed.events.len();
        if batch == 0 {
            break;
        }
        for ev in &parsed.events {
            insert_event(pool, project_id, ev, site_host.as_deref()).await?;
            config.cursor = Some(ev.id.clone());
        }
        total += batch;
        if (batch as u32) < PAGE_LIMIT {
            break; // drained to the tip
        }
    }
    // A clean pass clears a stale error; a pass that found a hole keeps saying
    // so, next to the cursor that skipped over it.
    config.last_error = retention_warning;
    config.last_drain_at = Some(chrono::Utc::now().to_rfc3339());
    Ok(total)
}

/// Compare two drain ids numerically when both parse as integers, else
/// lexically. Relay ids are `bigIncrements` in the reference implementation,
/// but a string-id relay must not make this comparison nonsense.
fn numeric_id_gt(a: &str, b: &str) -> bool {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(x), Ok(y)) => x > y,
        _ => a > b,
    }
}

/// A relay's event time as the canonical RFC 3339 UTC text every reader of
/// `analytics_events.created_at` expects.
///
/// Valid RFC 3339 (`…Z`, `…+00:00`, any offset) is kept exactly as sent: the
/// column has always held it verbatim and the day windows read it through
/// `date()`. What a relay may also send — a space for the `T`
/// (`2026-12-17 08:00:00`, as a database prints it) or a bare `+00` offset —
/// sorts and parses differently from every other row, so it is rewritten to
/// `…T…Z`. Anything else is kept as it came.
fn normalize_event_time(raw: &str) -> String {
    let raw = raw.trim();
    // Kept verbatim only when it is already in the stored `T` form: current
    // chrono also parses a space in place of the `T`, and such a row would
    // sort differently from every other.
    if raw.as_bytes().get(10) == Some(&b'T') && chrono::DateTime::parse_from_rfc3339(raw).is_ok() {
        return raw.to_string();
    }
    let mut text = raw.replacen(' ', "T", 1);
    // `+00` / `-05`: add the minutes RFC 3339 requires. `get` rather than a
    // slice: the text is a relay's, and a multibyte character can straddle the
    // split.
    let offset_only = text
        .len()
        .checked_sub(3)
        .and_then(|split| Some((text.get(..split)?, text.get(split..)?)))
        .is_some_and(|(head, tail)| {
            (tail.starts_with('+') || tail.starts_with('-'))
                && tail.bytes().skip(1).all(|b| b.is_ascii_digit())
                && head.contains(':')
        });
    if offset_only {
        text.push_str(":00");
    }
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(&text) {
        return at
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    }
    // No offset at all: the relay's clock is UTC.
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%S%.f") {
        return naive
            .and_utc()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    }
    raw.to_string()
}

async fn insert_event(
    pool: &Pool<Sqlite>,
    project_id: &str,
    ev: &DrainEvent,
    // The site's own host, derived from the drain URL. Used to drop
    // self-referrals; `None` disables the check rather than guessing.
    site_host: Option<&str>,
) -> Result<(), String> {
    let kind = match ev.kind.as_deref() {
        Some("event") | Some("ev") => "event",
        _ => "pageview",
    };
    let created_at = ev
        .at
        .as_deref()
        .map(normalize_event_time)
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());

    // INSERT OR IGNORE against UNIQUE(project_id, source_event_id): re-draining
    // the same window is a no-op instead of inflating every count.
    // Campaign params ride in the path when the relay does not split them out,
    // so extract here too and store the path without its query — otherwise
    // every ?utm_source= variant is a separate "page".
    let raw_path = ev.path.as_deref().unwrap_or("/");
    let utm = classify::extract_utm(raw_path);
    let stored_path = classify::normalize_path(raw_path);
    // Trust the site's flag when it sent one; otherwise classify from the user
    // agent if the relay forwarded it. A relay that sends neither yields false,
    // which is the honest default — we cannot know.
    let is_bot = ev.is_bot.unwrap_or_else(|| {
        ev.user_agent
            .as_deref()
            .map(|ua| classify::is_bot(Some(ua)))
            .unwrap_or(false)
    }) as i64;
    // Prefer the relay's own class; derive it from a forwarded user agent
    // otherwise. A pre-v3 relay sends neither, and the row says so with NULL.
    let device = ev
        .device
        .as_deref()
        .and_then(classify::normalize_device)
        .or_else(|| {
            ev.user_agent
                .as_deref()
                .and_then(|ua| classify::device_class(Some(ua)))
        });
    let properties = ev
        .properties
        .as_ref()
        .and_then(|p| classify::sanitize_event_properties(kind, ev.name.as_deref(), p));
    // Drop self-referrals at ingest. `document.referrer` is the site's own URL
    // on every hard internal load — a reload, an open-in-new-tab, or crossing a
    // locale boundary that is a full navigation — so storing it raw makes the
    // site the top "referrer" of itself. The snippet cannot fix this without
    // knowing its own host reliably; the daemon does, from the drain URL. Fixed
    // here rather than in each query so every downstream aggregate inherits it.
    // The public project URL is passed separately because the drain endpoint
    // can be hosted on a relay domain. (Reported against reckonize.org,
    // 2026-08-06.)
    // Normalize BOTH sides through referrer_host: it lowercases and strips
    // `www.`, so comparing a normalized host against a raw one silently never
    // matches (caught by CI — "www.reckonize.org" vs "reckonize.org"). Running
    // the site host through it too makes this correct whether the caller hands
    // us a bare host or a full URL, instead of resting on an implicit contract.
    let own_host = site_host.and_then(classify::referrer_host);
    let referrer = ev.referrer.as_deref().filter(|r| {
        match (classify::referrer_host(r), own_host.as_deref()) {
            (Some(h), Some(own)) => h != own,
            _ => true,
        }
    });
    let referrer = crate::routes::analytics_classify::sanitize_referrer(referrer);

    // Join the visitor's open session (30-minute window) or keep/mint an id.
    // A re-drained duplicate is dropped by INSERT OR IGNORE below, so stitching
    // it is harmless.
    let session_id = crate::analytics_sessions::stitch_session_id(
        pool,
        project_id,
        ev.visitor_hash.as_deref(),
        &created_at,
        ev.session_id.as_deref(),
    )
    .await;

    // INSERT OR IGNORE against UNIQUE(project_id, source_event_id): re-draining
    // the same window is a no-op instead of inflating every count.
    sqlx::query(
        "INSERT OR IGNORE INTO analytics_events
            (project_id, kind, path, referrer, name, visitor_hash, created_at, source_event_id,
             properties, is_bot, session_id, utm_source, utm_medium, utm_campaign, country,
             device)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
    )
    .bind(project_id)
    .bind(kind)
    .bind(&stored_path)
    .bind(referrer)
    .bind(ev.name.as_deref())
    .bind(ev.visitor_hash.as_deref())
    .bind(created_at)
    .bind(&ev.id)
    .bind(&properties)
    .bind(is_bot)
    .bind(session_id.as_deref())
    .bind(ev.utm_source.as_deref().or(utm.source.as_deref()))
    .bind(ev.utm_medium.as_deref().or(utm.medium.as_deref()))
    .bind(ev.utm_campaign.as_deref().or(utm.campaign.as_deref()))
    .bind(ev.country.as_deref())
    .bind(device)
    .execute(pool)
    .await
    .map_err(|e| format!("insert failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replays `spawn`'s sleep sequence — `sleep(BOOT_DELAY)`, then a pass and
    /// `sleep(POLL_INTERVAL)` forever — and lists when a site's database is
    /// touched. That list IS the change: one pass at boot, then one a day.
    ///
    /// It fails on every earlier shape of this loop by a wide margin. The flat
    /// 120 s tick made 720 passes a day (5040 across this week); the doubling
    /// backoff capped at an hour made ~24 a day (172). Both are two orders of
    /// magnitude away from 7, so this cannot pass on either.
    #[test]
    fn a_site_is_drained_once_at_boot_and_once_a_day() {
        let week = Duration::from_secs(7 * 24 * 60 * 60);
        let mut passes = Vec::new();
        let mut t = BOOT_DELAY;
        while t <= week {
            passes.push(t);
            t += POLL_INTERVAL;
        }
        // Seven days, seven passes: the boot pass IS day one's, offset by the
        // boot delay, and each following day gets exactly one.
        assert_eq!(
            passes.len(),
            7,
            "one pass per day and not one more, got {passes:?}"
        );
        assert_eq!(
            passes[0], BOOT_DELAY,
            "the boot pass is what stops a restart losing a day"
        );
        assert_eq!(
            passes[1] - passes[0],
            POLL_INTERVAL,
            "and nothing between them"
        );
        assert_eq!(
            POLL_INTERVAL,
            Duration::from_secs(24 * 60 * 60),
            "the interval a Neon compute needs to reach idle is a day, not an hour"
        );
        assert!(
            BOOT_DELAY < POLL_INTERVAL,
            "the boot pass must land before the first scheduled one"
        );
    }

    /// A day's worth of a busy site has to fit in one pass, because the
    /// leftovers now wait 24 hours rather than 120 seconds — a site over the
    /// cap would fall further behind every day until the relay's own retention
    /// ate the difference.
    #[test]
    fn one_pass_can_absorb_a_busy_day() {
        let per_pass = MAX_PAGES_PER_PASS as u64 * PAGE_LIMIT as u64;
        assert_eq!(per_pass, 100_000);
        assert!(
            per_pass >= 50_000,
            "one daily pass must hold a busy day, holds {per_pass}"
        );
    }

    async fn mem_pool() -> Pool<Sqlite> {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        permagent::session::spectral_schema::apply_analytics_events_schema(&pool)
            .await
            .unwrap();
        pool
    }

    fn ev(id: &str, at: &str) -> DrainEvent {
        DrainEvent {
            id: id.to_string(),
            kind: Some("pageview".into()),
            path: Some("/deals".into()),
            referrer: None,
            name: None,
            visitor_hash: Some("abc".into()),
            at: Some(at.to_string()),
            properties: None,
            is_bot: None,
            session_id: None,
            utm_source: None,
            utm_medium: None,
            utm_campaign: None,
            country: None,
            user_agent: None,
            device: None,
        }
    }

    /// Re-draining an overlapping window must not double-count. Without the
    /// UNIQUE(project_id, source_event_id) + INSERT OR IGNORE pair, one retry
    /// silently inflates every number on the Analytics page.
    #[tokio::test]
    async fn redraining_the_same_events_is_a_no_op() {
        let pool = mem_pool().await;
        let e = ev("42", "2026-07-01T10:00:00Z");
        insert_event(&pool, "p1", &e, None).await.unwrap();
        insert_event(&pool, "p1", &e, None).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1, "same source id must insert once");
    }

    /// Self-referrals must not be stored. `document.referrer` is the site's own
    /// URL on every hard internal load (reload, new tab, locale switch), so
    /// storing it raw makes the site its own top referrer — reported live
    /// against reckonize.org, 2026-08-06.
    #[tokio::test]
    async fn same_host_referrer_is_dropped_but_foreign_referrers_are_kept() {
        let pool = mem_pool().await;
        let site = Some("www.reckonize.org");

        let mut own = ev("1", "2026-07-01T10:00:00Z");
        own.referrer = Some("https://www.reckonize.org/en/pricing".into());
        insert_event(&pool, "p1", &own, site).await.unwrap();

        let mut foreign = ev("2", "2026-07-01T10:00:00Z");
        foreign.referrer = Some("https://news.ycombinator.com/".into());
        insert_event(&pool, "p1", &foreign, site).await.unwrap();

        let stored: Vec<Option<String>> =
            sqlx::query_scalar("SELECT referrer FROM analytics_events ORDER BY source_event_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(stored[0], None, "a self-referral must not be stored");
        assert_eq!(
            stored[1].as_deref(),
            Some("https://news.ycombinator.com/"),
            "a genuine referrer must survive"
        );
    }

    /// Device class at the relay ingest path: the relay's own `device` wins,
    /// a forwarded user agent is classified when there is none, a value that
    /// is not one of the three classes is ignored, and a pre-v3 relay that
    /// sends neither leaves the column NULL — never a guess.
    #[tokio::test]
    async fn the_drain_stores_the_device_class_and_never_the_user_agent() {
        let pool = mem_pool().await;
        let mut reported = ev("1", "2026-07-01T10:00:00Z");
        reported.device = Some("Mobile".into());
        let mut from_ua = ev("2", "2026-07-01T10:00:01Z");
        from_ua.user_agent = Some(
            "Mozilla/5.0 (iPad; CPU OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like \
             Gecko) Version/17.5 Mobile/15E148 Safari/604.1"
                .into(),
        );
        let mut junk = ev("3", "2026-07-01T10:00:02Z");
        junk.device = Some("smart fridge".into());
        let old = ev("4", "2026-07-01T10:00:03Z");
        for e in [&reported, &from_ua, &junk, &old] {
            insert_event(&pool, "p1", e, None).await.unwrap();
        }
        let stored: Vec<Option<String>> =
            sqlx::query_scalar("SELECT device FROM analytics_events ORDER BY source_event_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            stored,
            vec![Some("mobile".into()), Some("tablet".into()), None, None]
        );
        let leaked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM analytics_events
              WHERE coalesce(properties, '') LIKE '%Mozilla%' OR coalesce(path, '') LIKE '%Mozilla%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leaked, 0, "the user agent itself is never stored");
    }

    /// Relayed v3 telemetry is validated again here: the site's collector was
    /// written by a coding agent, so its clamps are not ours to trust.
    #[tokio::test]
    async fn relayed_telemetry_is_sanitized_at_ingest() {
        let pool = mem_pool().await;
        let mut err = ev("1", "2026-07-01T10:00:00Z");
        err.kind = Some("event".into());
        err.name = Some("js_error".into());
        err.properties = Some(serde_json::json!({
            "msg": "no user jane@x.io (id 1234567)", "file": "app.js", "line": 3, "stack": "s"
        }));
        let mut vitals = ev("2", "2026-07-01T10:00:01Z");
        vitals.kind = Some("event".into());
        vitals.name = Some("web_vitals".into());
        vitals.properties = Some(serde_json::json!({ "lcp": "fast", "inp": 180, "cls": -1 }));
        let mut signup = ev("3", "2026-07-01T10:00:02Z");
        signup.kind = Some("event".into());
        signup.name = Some("signup_completed".into());
        signup.properties = Some(serde_json::json!({ "user_id": "jane@x.io", "plan": "pro" }));
        for e in [&err, &vitals, &signup] {
            insert_event(&pool, "p1", e, None).await.unwrap();
        }
        let stored: Vec<Option<String>> =
            sqlx::query_scalar("SELECT properties FROM analytics_events ORDER BY source_event_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        let parse = |i: usize| -> serde_json::Value {
            serde_json::from_str(stored[i].as_deref().unwrap()).unwrap()
        };
        assert_eq!(
            parse(0),
            serde_json::json!({ "msg": "no user <email> (id #)", "file": "app.js", "line": 3 })
        );
        assert_eq!(parse(1), serde_json::json!({ "inp": 180 }));
        assert_eq!(parse(2), serde_json::json!({ "plan": "pro" }));
    }

    #[tokio::test]
    async fn relay_events_one_minute_apart_share_a_stitched_session() {
        let pool = mem_pool().await;
        let mut a = ev("1", "2026-07-01T10:00:00Z");
        a.session_id = Some("tab-a".into());
        let mut b = ev("2", "2026-07-01T10:01:00Z");
        b.session_id = Some("tab-b".into());
        insert_event(&pool, "p1", &a, None).await.unwrap();
        insert_event(&pool, "p1", &b, None).await.unwrap();
        let stored: Vec<Option<String>> =
            sqlx::query_scalar("SELECT session_id FROM analytics_events ORDER BY source_event_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(stored[0].as_deref(), Some("tab-a"));
        assert_eq!(stored[1].as_deref(), Some("tab-a"));
    }

    #[tokio::test]
    async fn relay_events_forty_minutes_apart_keep_their_own_sessions() {
        let pool = mem_pool().await;
        let mut a = ev("1", "2026-07-01T10:00:00Z");
        a.session_id = Some("tab-a".into());
        let mut b = ev("2", "2026-07-01T10:40:00Z");
        b.session_id = Some("tab-b".into());
        insert_event(&pool, "p1", &a, None).await.unwrap();
        insert_event(&pool, "p1", &b, None).await.unwrap();
        let stored: Vec<Option<String>> =
            sqlx::query_scalar("SELECT session_id FROM analytics_events ORDER BY source_event_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(stored[0].as_deref(), Some("tab-a"));
        assert_eq!(stored[1].as_deref(), Some("tab-b"));
    }

    #[tokio::test]
    async fn drain_uses_project_site_url_not_relay_host_and_sanitizes_links() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "events": [
                    { "id": 1, "kind": "pageview", "path": "/", "referrer": "https://grocerysaver.ca/pricing?session=private#top", "at": "2026-07-01T10:00:00Z" },
                    { "id": 2, "kind": "pageview", "path": "/", "referrer": "https://www.reddit.com/r/example/comments/abc?context=3#comment-1", "at": "2026-07-01T10:01:00Z" }
                ],
                "latestId": "2"
            })))
            .mount(&server)
            .await;

        let pool = mem_pool().await;
        let mut state = crate::routes::first_party_analytics::DrainState {
            site_key: "k".into(),
            ingest_base: None,
            drain_url: None,
            cursor: None,
            last_drain_at: None,
            last_error: None,
            relay_latest_id: None,
            frustration_clicks: false,
            identify: false,
        };
        let relay_url = format!("{}/api/permagent-analytics/drain", server.uri());
        drain_project(
            &pool,
            "p1",
            Some("https://grocerysaver.ca"),
            &relay_url,
            "SECRET123",
            &mut state,
        )
        .await
        .unwrap();

        let stored: Vec<Option<String>> =
            sqlx::query_scalar("SELECT referrer FROM analytics_events ORDER BY source_event_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(stored[0], None, "the public site host is internal");
        assert_eq!(
            stored[1].as_deref(),
            Some("https://www.reddit.com/r/example/comments/abc"),
            "the relay host must not be treated as the public site and private suffixes are removed"
        );
    }

    /// The source's timestamp must be preserved. Letting created_at default to
    /// now() would stamp a week of backlog with the fetch time and collapse
    /// every chart into a single day.
    #[tokio::test]
    async fn event_time_is_preserved_not_ingest_time() {
        let pool = mem_pool().await;
        insert_event(&pool, "p1", &ev("1", "2026-07-01T10:00:00Z"), None)
            .await
            .unwrap();
        let at: String = sqlx::query_scalar("SELECT created_at FROM analytics_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(at.starts_with("2026-07-01"), "got {at}");
    }

    /// Distinct sources sharing an id must not collide (the unique index is
    /// per project, not global).
    #[tokio::test]
    async fn same_id_in_two_projects_both_land() {
        let pool = mem_pool().await;
        insert_event(&pool, "p1", &ev("7", "2026-07-01T10:00:00Z"), None)
            .await
            .unwrap();
        insert_event(&pool, "p2", &ev("7", "2026-07-01T10:00:00Z"), None)
            .await
            .unwrap();
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 2);
    }

    /// The envelope's own wire contract. Both v41 fields were declared
    /// snake_case while the install brief tells the site to emit camelCase, so
    /// neither ever bound — drain-lag reporting and retention-gap detection
    /// both read `None` from every correct relay and failed silently. Nothing
    /// caught it because nothing asserted on the envelope itself.
    #[test]
    fn the_drain_envelope_reads_the_camel_case_the_brief_asks_for() {
        let parsed: DrainResponse =
            serde_json::from_str(r#"{"events":[],"latestId":"5001","firstAvailableId":"5000"}"#)
                .expect("the documented shape parses");
        assert_eq!(parsed.latest_id.as_deref(), Some("5001"));
        assert_eq!(parsed.first_available_id.as_deref(), Some("5000"));
    }

    /// Relay ids are `bigIncrements` in the reference implementation, so a site
    /// emitting them as JSON numbers is the normal case, not an edge one — and
    /// a parse failure here stalls that project's cursor entirely.
    #[test]
    fn envelope_ids_survive_arriving_as_numbers() {
        let parsed: DrainResponse =
            serde_json::from_str(r#"{"events":[],"latestId":5001,"firstAvailableId":5000}"#)
                .expect("numeric ids parse");
        assert_eq!(parsed.latest_id.as_deref(), Some("5001"));
        assert_eq!(parsed.first_available_id.as_deref(), Some("5000"));
    }

    /// A relay built against the earlier contract carries neither field and
    /// must keep working rather than failing to parse and stalling.
    #[test]
    fn an_older_relay_without_the_v41_fields_still_parses() {
        let parsed: DrainResponse =
            serde_json::from_str(r#"{"events":[]}"#).expect("the pre-v41 shape parses");
        assert!(parsed.latest_id.is_none());
        assert!(parsed.first_available_id.is_none());
    }

    /// A retention gap is not an `Err`, so it reached the success path that
    /// clears `last_error` — and the one durable record that events were
    /// pruned before we collected them was erased before the caller persisted
    /// the state. A silent under-report is indistinguishable from a quiet
    /// traffic week, which is exactly how this would stay unnoticed.
    #[tokio::test]
    async fn a_retention_gap_survives_into_the_persisted_state() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // We left off at 1200; the relay's oldest surviving row is 5000.
        Mock::given(method("GET"))
            .and(path("/api/permagent-analytics/drain"))
            .and(query_param("since", "1200"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "events": [
                    { "id": 5001, "kind": "pageview", "path": "/", "referrer": null,
                      "name": null, "visitorHash": "aa11", "at": "2026-08-06T09:00:00.000Z" }
                ],
                "latestId": "5001",
                "firstAvailableId": "5000"
            })))
            .mount(&server)
            .await;

        let pool = mem_pool().await;
        let mut state = crate::routes::first_party_analytics::DrainState {
            site_key: "k".into(),
            ingest_base: None,
            drain_url: None,
            cursor: Some("1200".into()),
            last_drain_at: None,
            last_error: None,
            relay_latest_id: None,
            frustration_clicks: false,
            identify: false,
        };
        let url = format!("{}/api/permagent-analytics/drain", server.uri());

        let n = drain_project(&pool, "p1", None, &url, "SECRET123", &mut state)
            .await
            .expect("a gap is not a failure — the drain still succeeds");

        assert_eq!(n, 1, "the surviving event was still ingested");
        assert!(
            state
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("retention gap"),
            "the gap was erased before it could be persisted: {:?}",
            state.last_error
        );
        assert_eq!(
            state.cursor.as_deref(),
            Some("5001"),
            "skipped forward over the hole and then advanced normally"
        );
        assert!(state.last_drain_at.is_some(), "freshness still recorded");
    }

    /// REGRESSION — the `since=0` stall, observed live. An Aug 11 daemon on the
    /// user's Mac mini logged `analytics drained project=Evntally
    /// ingested=10000` every 131 seconds from Aug 4 onward: 20 pages x 500,
    /// the paging cap, every single tick. It was re-fetching the same ten
    /// thousand rows forever (~2 GB/day of egress) because the configured drain
    /// URL had the verification example's `?since=0&limit=500` baked into it,
    /// and every framework's `searchParams.get` returns the FIRST value — so
    /// the cursor this poller appended was ignored and page one was served
    /// forever. `INSERT OR IGNORE` swallowed the duplicates, so it reported a
    /// clean drain the whole time.
    ///
    /// Fixed 2026-08-18 by `1f67def4` (#1046), which made `drain_page_url` own
    /// `since`/`limit`. This asserts the behaviour that fix bought, from the
    /// poller's side and with the exact URL shape that broke: the drain asks
    /// for page one EXACTLY ONCE, ever, and the next pass resumes from the
    /// stored cursor.
    #[tokio::test]
    async fn a_second_pass_asks_for_rows_after_the_first_pass() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Page one. `expect(1)` is the whole point: under the old bug this was
        // hit by every pass, forever.
        Mock::given(method("GET"))
            .and(path("/api/permagent-analytics/drain"))
            .and(query_param("since", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "events": [
                    { "id": 1, "path": "/", "visitorHash": "aa", "at": "2026-07-20T09:00:00.000Z" },
                    { "id": 2, "path": "/x", "visitorHash": "bb", "at": "2026-07-20T09:01:00.000Z" }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        // Everything after page one resumes from the cursor.
        Mock::given(method("GET"))
            .and(path("/api/permagent-analytics/drain"))
            .and(query_param("since", "2"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "events": [] })),
            )
            .mount(&server)
            .await;

        let pool = mem_pool().await;
        let mut state = crate::routes::first_party_analytics::DrainState {
            site_key: "k".into(),
            ingest_base: None,
            drain_url: None,
            cursor: None,
            last_drain_at: None,
            last_error: None,
            relay_latest_id: None,
            frustration_clicks: false,
            identify: false,
        };
        // The URL EXACTLY as it was stored for Evntally — cursor params and all.
        let url = format!(
            "{}/api/permagent-analytics/drain?since=0&limit=500",
            server.uri()
        );

        let first = drain_project(&pool, "p1", None, &url, "SECRET123", &mut state)
            .await
            .expect("first pass succeeds");
        assert_eq!(first, 2, "first pass ingests page one");
        assert_eq!(state.cursor.as_deref(), Some("2"), "cursor advanced");

        // The cursor survives the trip through the project metadata bag, which
        // is what carries it from one day's pass to the next.
        let round_tripped: crate::routes::first_party_analytics::DrainState =
            serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
        assert_eq!(
            round_tripped.cursor.as_deref(),
            Some("2"),
            "the cursor must survive persistence, or every pass restarts at 0"
        );

        let mut next_day = round_tripped;
        let second = drain_project(&pool, "p1", None, &url, "SECRET123", &mut next_day)
            .await
            .expect("second pass succeeds");
        assert_eq!(second, 0, "nothing new — and nothing re-pulled");
        assert_eq!(next_day.cursor.as_deref(), Some("2"), "cursor held");

        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 2, "two events drained, not four");

        // Fails the test if page one was requested more than once.
        server.verify().await;
    }

    /// END-TO-END CONTRACT TEST. Stands up a mock site speaking exactly the
    /// JSON the install brief tells the coding agent to produce, and drains it.
    /// If the brief and the poller ever drift apart, this fails — which is the
    /// only thing standing between "the agent built it right" and silent zero.
    #[tokio::test]
    async fn drains_a_site_that_followed_the_install_brief() {
        use wiremock::matchers::{header, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Page 1: exactly the shape documented in agent_prompt_for().
        Mock::given(method("GET"))
            .and(path("/api/permagent-analytics/drain"))
            .and(header("x-permagent-key", "SECRET123"))
            .and(query_param("since", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "events": [
                    { "id": 1, "kind": "pageview", "path": "/", "referrer": null,
                      "name": null, "visitorHash": "aa11", "at": "2026-07-20T09:00:00.000Z" },
                    { "id": 2, "kind": "event", "path": "/deals", "referrer": "https://google.com",
                      "name": "signup", "visitorHash": "bb22", "at": "2026-07-21T10:30:00.000Z" }
                ]
            })))
            .mount(&server)
            .await;
        // Page 2 (cursor advanced): empty — drained to the tip.
        Mock::given(method("GET"))
            .and(path("/api/permagent-analytics/drain"))
            .and(query_param("since", "2"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "events": [] })),
            )
            .mount(&server)
            .await;

        let pool = mem_pool().await;
        let mut state = crate::routes::first_party_analytics::DrainState {
            site_key: "k".into(),
            ingest_base: None,
            drain_url: None,
            cursor: None,
            last_drain_at: None,
            last_error: None,
            relay_latest_id: None,
            frustration_clicks: false,
            identify: false,
        };
        let url = format!("{}/api/permagent-analytics/drain", server.uri());

        let n = drain_project(&pool, "p1", None, &url, "SECRET123", &mut state)
            .await
            .expect("drain succeeds");
        assert_eq!(n, 2, "both events ingested");
        assert_eq!(
            state.cursor.as_deref(),
            Some("2"),
            "cursor advanced to the tip"
        );
        assert!(state.last_error.is_none());
        assert!(
            state.last_drain_at.is_some(),
            "freshness recorded for the UI"
        );

        // Event identity survived the hop: kind, name, referrer, and — the one
        // that silently ruins charts — the ORIGINAL timestamps.
        let rows: Vec<(String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT kind, path, name, created_at FROM analytics_events ORDER BY source_event_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "pageview");
        assert_eq!(rows[1].0, "event");
        assert_eq!(rows[1].2.as_deref(), Some("signup"));
        assert!(rows[0].3.starts_with("2026-07-20"), "got {}", rows[0].3);
        assert!(rows[1].3.starts_with("2026-07-21"), "got {}", rows[1].3);

        // A second pass (daemon restarted, same window re-offered) must not
        // double-count — the failure mode that inflates every number.
        state.cursor = None;
        drain_project(&pool, "p1", None, &url, "SECRET123", &mut state)
            .await
            .unwrap();
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(total, 2, "re-drain must not duplicate");
    }

    /// A wrong/missing key must surface as a visible error, not silent zero.
    #[tokio::test]
    async fn rejected_key_reports_an_error() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Unauthorized"))
            .mount(&server)
            .await;

        let pool = mem_pool().await;
        let mut state = crate::routes::first_party_analytics::DrainState {
            site_key: "k".into(),
            ingest_base: None,
            drain_url: None,
            cursor: None,
            last_drain_at: None,
            last_error: None,
            relay_latest_id: None,
            frustration_clicks: false,
            identify: false,
        };
        let err = drain_project(&pool, "p1", None, &server.uri(), "WRONG", &mut state)
            .await
            .unwrap_err();
        assert!(err.contains("401"), "got {err}");
        assert!(
            state.last_error.as_deref().unwrap_or("").contains("401"),
            "the UI must be able to show why ingestion stopped"
        );
    }

    /// `rollup_analytics_day` — one Brain fact per project per day (fix-as-
    /// found, memory-feed lane 2026-09-25). Uses the full spectral schema
    /// (not the bare `mem_pool`) so the fed row actually lands in
    /// `brain_feed_outbox`, not just silently no-ops on a missing table.
    async fn full_pool() -> Pool<Sqlite> {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        pool
    }

    fn day_ev(id: &str, kind: &str, path: &str, name: Option<&str>, at: &str) -> DrainEvent {
        DrainEvent {
            id: id.to_string(),
            kind: Some(kind.to_string()),
            path: Some(path.to_string()),
            referrer: None,
            name: name.map(str::to_string),
            visitor_hash: Some("v".into()),
            at: Some(at.to_string()),
            properties: None,
            is_bot: None,
            session_id: None,
            utm_source: None,
            utm_medium: None,
            utm_campaign: None,
            country: None,
            user_agent: None,
            device: None,
        }
    }

    #[tokio::test]
    async fn rollup_counts_pageviews_cta_clicks_and_names_the_top_page() {
        let pool = full_pool().await;
        sqlx::query("INSERT INTO projects (id, user_id, slug, name, status) VALUES ('p1','default','evntally','Evntally','active')")
            .execute(&pool)
            .await
            .unwrap();

        let day = "2026-09-24";
        insert_event(
            &pool,
            "p1",
            &day_ev(
                "1",
                "pageview",
                "/events/freya-fest",
                None,
                &format!("{day}T10:00:00Z"),
            ),
            None,
        )
        .await
        .unwrap();
        insert_event(
            &pool,
            "p1",
            &day_ev(
                "2",
                "pageview",
                "/events/freya-fest",
                None,
                &format!("{day}T10:05:00Z"),
            ),
            None,
        )
        .await
        .unwrap();
        insert_event(
            &pool,
            "p1",
            &day_ev(
                "3",
                "pageview",
                "/pricing",
                None,
                &format!("{day}T10:10:00Z"),
            ),
            None,
        )
        .await
        .unwrap();
        insert_event(
            &pool,
            "p1",
            &day_ev(
                "4",
                "event",
                "/pricing",
                Some("cta_click"),
                &format!("{day}T10:11:00Z"),
            ),
            None,
        )
        .await
        .unwrap();
        // A different day must not bleed into this one.
        insert_event(
            &pool,
            "p1",
            &day_ev("5", "pageview", "/pricing", None, "2026-09-25T00:00:00Z"),
            None,
        )
        .await
        .unwrap();

        let date = chrono::NaiveDate::from_ymd_opt(2026, 9, 24).unwrap();
        let content = rollup_analytics_day(&pool, "p1", "Evntally", date)
            .await
            .unwrap()
            .expect("a day with traffic feeds a fact");
        assert_eq!(
            content,
            "Evntally, 2026-09-24: 3 pageviews, 1 CTA clicks, top page /events/freya-fest"
        );

        let fed: String =
            sqlx::query_scalar("SELECT content FROM brain_feed_outbox WHERE memory_key = ?")
                .bind(permagent::brain_feed::feed_key(
                    "analytics",
                    "p1",
                    "2026-09-24",
                ))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(fed, content);

        // Re-running the same day upserts — one row, not two.
        rollup_analytics_day(&pool, "p1", "Evntally", date)
            .await
            .unwrap();
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM brain_feed_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1, "a re-run must upsert the same key, not duplicate");
    }

    #[tokio::test]
    async fn a_silent_day_feeds_nothing() {
        let pool = full_pool().await;
        sqlx::query("INSERT INTO projects (id, user_id, slug, name, status) VALUES ('p1','default','evntally','Evntally','active')")
            .execute(&pool)
            .await
            .unwrap();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 9, 24).unwrap();
        let content = rollup_analytics_day(&pool, "p1", "Evntally", date)
            .await
            .unwrap();
        assert!(
            content.is_none(),
            "zero pageviews and zero CTA clicks is not a fact"
        );
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM brain_feed_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    /// REGRESSION — multi-day downtime must not silently lose every rollup
    /// but the most recent (confirmed finding, fix-as-found 2026-09-26). The
    /// old `run_once` computed a single hard-coded `yesterday` and never
    /// looped over the backlog `drain_one` had just caught up, so a machine
    /// down for several days fed the Brain a fact for only the latest day —
    /// earlier non-zero days sat in `analytics_events` and were never
    /// surfaced. This drives `rollup_backlog` from a stale
    /// `analytics_rollup_state` cursor (as if the daemon last rolled up three
    /// days ago) and asserts BOTH missed days get their own fact, and that
    /// the cursor advances all the way to yesterday.
    #[tokio::test]
    async fn multi_day_gap_backfills_every_missed_day_not_just_yesterday() {
        let pool = full_pool().await;
        sqlx::query("INSERT INTO projects (id, user_id, slug, name, status) VALUES ('p1','default','evntally','Evntally','active')")
            .execute(&pool)
            .await
            .unwrap();

        let yesterday = (chrono::Utc::now() - chrono::Duration::days(1)).date_naive();
        let two_days_ago = yesterday - chrono::Duration::days(1);
        let three_days_ago = yesterday - chrono::Duration::days(2);

        // Raw events for both missed days already sit in analytics_events —
        // the cursor-based event drain is not what's broken here — but no
        // rollup has run since `three_days_ago`.
        for (i, day) in [three_days_ago, two_days_ago, yesterday].iter().enumerate() {
            insert_event(
                &pool,
                "p1",
                &day_ev(
                    &(i + 1).to_string(),
                    "pageview",
                    "/deals",
                    None,
                    &format!("{}T10:00:00Z", day.format("%Y-%m-%d")),
                ),
                None,
            )
            .await
            .unwrap();
        }

        ensure_rollup_state_table(&pool).await.unwrap();
        set_last_rolled_up_date(&pool, "p1", three_days_ago)
            .await
            .unwrap();

        rollup_backlog(&pool, "p1", "Evntally").await;

        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM brain_feed_outbox WHERE memory_key LIKE 'analytics:p1:%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            n, 2,
            "both missed days must get their own rollup fact, not just yesterday"
        );

        assert_eq!(
            last_rolled_up_date(&pool, "p1").await,
            Some(yesterday),
            "the cursor must advance all the way to yesterday once caught up"
        );

        // A pass that runs again the same day must not re-walk what it just
        // caught up on.
        rollup_backlog(&pool, "p1", "Evntally").await;
        let n_again: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM brain_feed_outbox WHERE memory_key LIKE 'analytics:p1:%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n_again, 2, "already caught up — nothing to re-roll");
    }

    #[test]
    fn relay_event_times_become_canonical_utc_and_valid_ones_are_untouched() {
        for same in [
            "2026-12-17T08:00:00Z",
            "2026-12-17T08:00:00.123Z",
            "2026-12-17T08:00:00+00:00",
            "2026-12-17T10:00:00+02:00",
        ] {
            assert_eq!(normalize_event_time(same), same);
        }
        assert_eq!(
            normalize_event_time("2026-12-17 08:00:00"),
            "2026-12-17T08:00:00.000Z"
        );
        assert_eq!(
            normalize_event_time("2026-12-17 08:00:00+00:00"),
            "2026-12-17T08:00:00.000Z"
        );
        assert_eq!(
            normalize_event_time("2026-12-17 08:00:00.250"),
            "2026-12-17T08:00:00.250Z"
        );
        assert_eq!(
            normalize_event_time("2026-12-17 08:00:00+00"),
            "2026-12-17T08:00:00.000Z"
        );
        assert_eq!(
            normalize_event_time("2026-12-17 10:00:00+02"),
            "2026-12-17T08:00:00.000Z"
        );
        assert_eq!(normalize_event_time("not a time"), "not a time");
        // A multibyte character straddling the offset split must not panic.
        for odd in [
            "2026-12-17T08:00:00 \u{1F600}",
            "2026-12-17 08:00:00+\u{1F600}",
            "é:é",
            "\u{1F600}",
        ] {
            assert_eq!(normalize_event_time(odd), odd);
        }
    }
}
