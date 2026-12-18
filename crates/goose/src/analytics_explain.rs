//! "How is traffic, and why did it change?" from the local analytics store.
//!
//! One read-only call that gives an owner the facts an analyst would pull by
//! hand: the last 7 complete days against the 7 before (and 28 against 28),
//! a 14-day table with weekday names, the biggest movers by source, section,
//! country and page, today against the same hours last week, and the bot
//! trend. It also makes a calibrated call on whether the 7-day change is
//! outside normal week-to-week variation, and says "too little data" instead
//! of guessing when it cannot. It never names a "start date": it does not
//! know why traffic moved, and says so.
//!
//! Honest horizon. Data arrives by a pull from the site's relay, and a pull
//! can stop early (a page cap, an error). So "complete through" is the newest
//! stored human event, or the last pull's time only when the relay's newest id
//! equals our cursor. A day that contains the horizon is partial and is never
//! counted as complete. Days are the Mac's local days, and the answer says so.
//!
//! Cost. A model-driven pull wakes the site's database, so it only happens on
//! an interactive owner turn (chat or voice), at most once per project per 15
//! minutes whatever happened last time, and never when a Refresh or the daily
//! pass ran within 15 minutes. Reads take the shared analytics read permit.
//!
//! Output carries counts only: no visitor hashes, IPs, referrer URLs or rows.

use crate::app_views::analytics_read_permits;
use crate::projects::{self, Project};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, NaiveDate, NaiveDateTime, Utc};
use futures::TryStreamExt;
use schemars::JsonSchema;
use serde::Deserialize;
use sqlx::{Pool, Row, Sqlite};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Stored data older than this is refreshed before answering, and a project is
/// never pulled by this tool more often than this (the Refresh limiter's span).
pub const STALE_AFTER: ChronoDuration = ChronoDuration::minutes(15);
pub const DRAIN_COOLDOWN: Duration = Duration::from_secs(15 * 60);
/// How long one tool call waits for a pull.
pub const DRAIN_WAIT: Duration = Duration::from_secs(20);
/// Most text the answer may hold.
pub const MAX_OUTPUT_BYTES: usize = 1500;

/// Days shown, and the windows compared (7 against 7; 28 against 28).
const TABLE_DAYS: usize = 14;
const HISTORY_DAYS: usize = 70;
/// A change must beat this many standard deviations of past week-over-week
/// changes (calibrated against a simulation, see the tests) and 10 %.
const NOISE_SD_MULT: f64 = 2.5;
/// Fewer events than this in a week: too little data to call.
const MIN_WEEK_EVENTS: f64 = 50.0;
const MIN_HISTORY_PAIRS: usize = 4;
/// Distinct pages tracked; the rest fold into "(other pages)".
const MAX_PAGE_KEYS: usize = 20_000;

// ── The daemon hook ─────────────────────────────────────────────────────────

/// The one daemon capability this tool needs: pull a project's relay now.
/// `Ok(None)` means nothing was pulled (no key, or the egress guard refused).
#[async_trait]
pub trait AnalyticsDrainService: Send + Sync {
    async fn drain(&self, pool: Pool<Sqlite>, project: Project) -> Result<Option<usize>, String>;
}

static SERVICE: OnceLock<Arc<dyn AnalyticsDrainService>> = OnceLock::new();

/// Register the daemon's drain. Inert until a tool call asks for it.
pub fn register_drain_service(service: Arc<dyn AnalyticsDrainService>) -> bool {
    SERVICE.set(service).is_ok()
}

pub fn global_drain_service() -> Option<Arc<dyn AnalyticsDrainService>> {
    SERVICE.get().cloned()
}

/// Remembers when each project was last pulled by this tool.
#[derive(Default)]
pub struct DrainGate {
    last: Mutex<HashMap<String, Instant>>,
}

impl DrainGate {
    /// True when `project_id` may be pulled at `now`; records the attempt
    /// whatever its outcome, so a failure is not retried inside the window.
    pub fn claim(&self, project_id: &str, now: Instant) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = last.get(project_id) {
            if now.saturating_duration_since(*prev) < DRAIN_COOLDOWN {
                return false;
            }
        }
        last.insert(project_id.to_string(), now);
        true
    }
}

pub fn global_gate() -> &'static DrainGate {
    static GATE: LazyLock<DrainGate> = LazyLock::new(DrainGate::default);
    &GATE
}

// ── Arguments ───────────────────────────────────────────────────────────────

#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct ExplainChangeArgs {
    /// Project name, slug or id.
    pub project: String,
    /// What to count: "pageviews" (default; human visitors only, bots
    /// excluded), "visitors" (distinct people per day), or the exact name of
    /// a tracked event such as "signup".
    #[serde(default)]
    pub metric: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Metric {
    Pageviews,
    Visitors,
    Event(String),
}

impl Metric {
    fn parse(raw: Option<&str>) -> Metric {
        let raw = raw.map(str::trim).unwrap_or("");
        match raw.to_ascii_lowercase().as_str() {
            "" | "pageviews" | "pageview" | "page views" | "views" | "traffic"
            | "human pageviews" => Metric::Pageviews,
            "visitors" | "visitor" | "unique visitors" | "users" => Metric::Visitors,
            _ => Metric::Event(raw.to_string()),
        }
    }

    fn label(&self) -> String {
        match self {
            Metric::Pageviews => "human pageviews".to_string(),
            Metric::Visitors => "human visitors per day".to_string(),
            Metric::Event(name) => format!("\"{}\" events", clean(name, 40)),
        }
    }

    fn kind_name(&self) -> (&'static str, Option<&str>) {
        match self {
            Metric::Pageviews | Metric::Visitors => ("pageview", None),
            Metric::Event(name) => ("event", Some(name.as_str())),
        }
    }
}

// ── Time and freshness ──────────────────────────────────────────────────────

/// Everything the tool needs from the outside world, so tests can pin it.
pub struct ExplainContext<'a> {
    pub now: DateTime<Utc>,
    pub instant: Instant,
    /// The Mac's UTC offset: days are local days.
    pub tz: FixedOffset,
    pub service: Option<Arc<dyn AnalyticsDrainService>>,
    pub gate: &'a DrainGate,
    pub drain_wait: Duration,
    /// True only on an interactive owner turn (chat or voice).
    pub may_pull: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Freshness {
    /// The last pull was recent enough; nothing was asked.
    Recent,
    /// This call pulled `n` events.
    Pulled(usize),
    /// Nothing was refreshed, and why.
    NotRefreshed(&'static str),
    Failed,
    TimedOut,
}

fn drain_cfg(project: &Project) -> Option<&serde_json::Value> {
    project.metadata_json.get("first_party_analytics")
}

fn cfg_str<'a>(project: &'a Project, snake: &str, camel: &str) -> Option<&'a str> {
    let c = drain_cfg(project)?;
    c.get(camel).or_else(|| c.get(snake))?.as_str()
}

fn has_relay(project: &Project) -> bool {
    cfg_str(project, "drain_url", "drainUrl").is_some_and(|s| !s.trim().is_empty())
}

fn last_drain_at(project: &Project) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(cfg_str(project, "last_drain_at", "lastDrainAt")?)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Events the relay holds that this hub has not pulled yet, when both ids are
/// known; the same arithmetic as the Grow panel's drain lag.
fn drain_lag(project: &Project) -> Option<i64> {
    let latest: i64 = cfg_str(project, "relay_latest_id", "relayLatestId")?
        .parse()
        .ok()?;
    let cursor: i64 = cfg_str(project, "cursor", "cursor")?.parse().ok()?;
    Some((latest - cursor).max(0))
}

fn last_error(project: &Project) -> Option<String> {
    let e = cfg_str(project, "last_error", "lastError")?.trim();
    (!e.is_empty()).then(|| clean(e, 80))
}

/// Pull first when the last pull is stale. Returns the project as it is after
/// the attempt (the pull rewrites its drain state) and what happened.
async fn refresh(
    pool: &Pool<Sqlite>,
    project: Project,
    ctx: &ExplainContext<'_>,
) -> (Project, Freshness) {
    if !has_relay(&project) {
        return (project, Freshness::NotRefreshed("no relay is configured"));
    }
    if last_drain_at(&project).is_some_and(|t| ctx.now - t <= STALE_AFTER) {
        return (project, Freshness::Recent);
    }
    if !ctx.may_pull {
        return (
            project,
            Freshness::NotRefreshed("a refresh only starts from an owner chat or voice turn"),
        );
    }
    let Some(service) = ctx.service.clone() else {
        return (
            project,
            Freshness::NotRefreshed("no daemon service is available here"),
        );
    };
    if !ctx.gate.claim(&project.id, ctx.instant) {
        return (
            project,
            Freshness::NotRefreshed("a refresh was already started in the last 15 min"),
        );
    }
    tracing::info!(
        target: "analytics_explain",
        project = %project.name,
        "pulling analytics: stored data older than 15 min, owner asked about traffic"
    );
    // Run it detached: when the wait runs out the pull carries on and still
    // saves its cursor, instead of being dropped half-way and redone.
    let handle = {
        let pool = pool.clone();
        let project = project.clone();
        tokio::spawn(async move { service.drain(pool, project).await })
    };
    let outcome = match tokio::time::timeout(ctx.drain_wait, handle).await {
        Ok(Ok(Ok(Some(n)))) => Freshness::Pulled(n),
        Ok(Ok(Ok(None))) => {
            Freshness::NotRefreshed("the relay has no key or the network guard refused it")
        }
        Ok(_) => Freshness::Failed,
        Err(_) => Freshness::TimedOut,
    };
    let project = match projects::get_project(pool, &project.id).await {
        Ok(Some(p)) => p,
        _ => project,
    };
    (project, outcome)
}

// ── Classification ──────────────────────────────────────────────────────────

const GROUPS: [&str; 6] = [
    "search engines",
    "direct",
    "social",
    "AI assistants",
    "other sites",
    "campaigns",
];

const AI_HOSTS: &[&str] = &[
    "chatgpt.com",
    "chat.openai.com",
    "openai.com",
    "perplexity.ai",
    "claude.ai",
    "copilot.microsoft.com",
    "gemini.google.com",
    "bard.google.com",
    "poe.com",
    "you.com",
    "phind.com",
    "grok.com",
    "meta.ai",
];
const AI_NAMES: &[&str] = &[
    "chatgpt",
    "openai",
    "perplexity",
    "claude",
    "copilot",
    "gemini",
    "poe",
];
const SEARCH_TOKENS: &[&str] = &[
    "google",
    "bing",
    "duckduckgo",
    "yahoo",
    "baidu",
    "yandex",
    "ecosia",
    "startpage",
    "qwant",
    "kagi",
    "naver",
    "brave",
    "seznam",
];
const SOCIAL_TOKENS: &[&str] = &[
    "facebook",
    "instagram",
    "twitter",
    "linkedin",
    "lnkd",
    "reddit",
    "pinterest",
    "tiktok",
    "youtube",
    "youtu",
    "threads",
    "mastodon",
    "bsky",
    "whatsapp",
    "telegram",
];

fn host_of(url: &str) -> Option<String> {
    let t = url.trim();
    let rest = t.split_once("://").map(|(_, r)| r).unwrap_or(t);
    let host = rest
        .split(['/', '?', '#'])
        .next()?
        .split('@')
        .next_back()?
        .split(':')
        .next()?
        .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
}

fn own_host(project: &Project) -> Option<String> {
    project.site_url.as_deref().and_then(host_of)
}

fn host_is(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// The group a visit belongs to. Order matters: an AI assistant's own host is
/// found before the search tokens (`gemini.google.com`), campaign tags win over
/// the referrer, and the site's own host is "direct", not an "other site".
fn source_group(
    referrer: Option<&str>,
    utm_source: Option<&str>,
    utm_medium: Option<&str>,
    own: Option<&str>,
) -> usize {
    let medium = utm_medium.map(str::trim).unwrap_or("").to_ascii_lowercase();
    let source = utm_source.map(str::trim).unwrap_or("").to_ascii_lowercase();
    let host = referrer.and_then(host_of);
    if medium == "aeo" || AI_NAMES.contains(&source.as_str()) && medium.is_empty() {
        return 3;
    }
    if host
        .as_deref()
        .is_some_and(|h| AI_HOSTS.iter().any(|d| host_is(h, d)))
    {
        return 3;
    }
    let tagged = !medium.is_empty() && !["organic", "referral", "none"].contains(&medium.as_str());
    if tagged || (!source.is_empty() && medium.is_empty() && !source.contains('.')) {
        // A bare `utm_source=chatgpt.com` style tag (it has a dot) is not a campaign.
        return 5;
    }
    let Some(host) = host else { return 1 };
    if own.is_some_and(|o| host_is(&host, o)) {
        return 1;
    }
    let tokens: Vec<&str> = host.split('.').collect();
    if SEARCH_TOKENS.iter().any(|t| tokens.contains(t)) {
        return 0;
    }
    if SOCIAL_TOKENS.iter().any(|t| tokens.contains(t))
        || host == "t.co"
        || host == "x.com"
        || host == "news.ycombinator.com"
    {
        return 2;
    }
    4
}

/// Visitor-controlled text made safe to print: no control, line-break, or bidi
/// override characters, and bounded in length.
fn clean(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if out.chars().count() >= max {
            out.push('~');
            break;
        }
        let unsafe_char = c.is_control()
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            );
        out.push(if unsafe_char { ' ' } else { c });
    }
    out.trim().to_string()
}

/// `/events/2026/x?utm=1#top` -> path `/events/2026/x`, section `/events`.
fn path_and_section(raw: &str) -> (String, String) {
    let p = raw.split(['?', '#']).next().unwrap_or("");
    let p = if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    };
    let section = match p.trim_start_matches('/').split('/').next() {
        Some(seg) if !seg.is_empty() => format!("/{}", seg.to_ascii_lowercase()),
        _ => "/".to_string(),
    };
    (clean(&p, 48), clean(&section, 24))
}

// ── The reads ───────────────────────────────────────────────────────────────

const DIM_SOURCE: usize = 0;
const DIM_SECTION: usize = 1;
const DIM_COUNTRY: usize = 2;
const DIM_PAGE: usize = 3;
const DIM_NAMES: [&str; 4] = ["Sources", "Sections", "Countries", "Pages"];

/// Human rows of one kind in a time range, the kind filtered in SQL. The
/// `is_bot = 0` equality plus the range is what the `(project_id, is_bot,
/// created_at)` index serves. A test pins the plan.
const SCAN_SQL: &str =
    "SELECT created_at, path, referrer, utm_source, utm_medium, country, visitor_hash \
     FROM analytics_events \
     WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
       AND kind = ?4";
const SCAN_SQL_NAMED: &str =
    "SELECT created_at, path, referrer, utm_source, utm_medium, country, visitor_hash \
     FROM analytics_events \
     WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
       AND kind = ?4 AND name = ?5";
/// Counts per local day, for the older history (no row leaves the database).
/// The `created_at` range carries a ±1 day margin so non-UTC offsets and legacy
/// space-separated timestamps stay inside the index scan, while
/// `date(created_at, ?4)` assigns each row to its exact local day.
const DAILY_SQL: &str = "SELECT date(created_at, ?4), COUNT(*) FROM analytics_events \
     WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
       AND kind = ?5 GROUP BY 1";
const DAILY_SQL_NAMED: &str = "SELECT date(created_at, ?4), COUNT(*) FROM analytics_events \
     WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
       AND kind = ?5 AND name = ?6 GROUP BY 1";
/// Bot events per local day, from the covering index alone.
const BOT_SQL: &str = "SELECT date(created_at, ?4), COUNT(*) FROM analytics_events \
     WHERE project_id = ?1 AND is_bot = 1 AND created_at >= ?2 AND created_at < ?3 GROUP BY 1";

struct RawRow {
    created: String,
    path: String,
    referrer: Option<String>,
    utm_source: Option<String>,
    utm_medium: Option<String>,
    country: Option<String>,
    visitor: String,
}

struct Agg {
    total: Vec<u32>,
    dims: [HashMap<String, Vec<u32>>; 4],
}

fn naive_midnight(d: NaiveDate) -> NaiveDateTime {
    d.and_hms_opt(0, 0, 0).expect("midnight exists")
}

/// The UTC instant a local day starts.
fn local_midnight_utc(d: NaiveDate, tz: FixedOffset) -> DateTime<Utc> {
    (naive_midnight(d) - ChronoDuration::seconds(tz.local_minus_utc() as i64)).and_utc()
}

/// Bare YYYY-MM-DD bounds with a ±1 day margin around `[lo, hi]` so non-UTC
/// RFC 3339 offsets (up to +14:00 / -12:00) and legacy space-separated
/// timestamps never slip past the indexed text range (`"YYYY-MM-DD" <
/// "YYYY-MM-DD HH:MM:SS" < "YYYY-MM-DDT..."`).
fn range_margin(lo: DateTime<Utc>, hi: DateTime<Utc>) -> (String, String) {
    (
        (lo - ChronoDuration::days(1))
            .format("%Y-%m-%d")
            .to_string(),
        (hi + ChronoDuration::days(2))
            .format("%Y-%m-%d")
            .to_string(),
    )
}

/// SQLite date modifier for a fixed local offset (`date(created_at, ?)`).
fn tz_modifier(tz: FixedOffset) -> String {
    format!("{:+} seconds", tz.local_minus_utc())
}

/// Parse an event timestamp stored by Grow (`normalize_event_time`: RFC 3339
/// with `Z` or an offset) or a legacy naive space-separated UTC timestamp.
fn parse_event_time(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f"))
        .ok()
        .map(|n| n.and_utc())
}

fn visitor_key(dim: usize, key: &str, day: usize, visitor: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (dim, key, day, visitor).hash(&mut h);
    h.finish()
}

/// Group the rows into per-day counts by local day, per dimension. Runs on a
/// blocking thread: it is CPU work over up to a few hundred thousand rows.
fn aggregate(
    rows: Vec<RawRow>,
    first: NaiveDate,
    tz: FixedOffset,
    distinct: bool,
    own: Option<String>,
) -> Agg {
    let days = TABLE_DAYS;
    let mut out = Agg {
        total: vec![0; days],
        dims: Default::default(),
    };
    let mut seen: HashSet<u64> = HashSet::new();
    for r in rows {
        // `created_at` is RFC 3339 (Z or offset) or a legacy naive UTC space
        // timestamp; the local day comes from the instant, not from the text.
        let Some(t) = parse_event_time(&r.created) else {
            continue;
        };
        let idx = (t.with_timezone(&tz).date_naive() - first).num_days();
        if !(0..days as i64).contains(&idx) {
            continue;
        }
        let day = idx as usize;
        let (page, section) = path_and_section(&r.path);
        let group = GROUPS[source_group(
            r.referrer.as_deref(),
            r.utm_source.as_deref(),
            r.utm_medium.as_deref(),
            own.as_deref(),
        )]
        .to_string();
        let country = r
            .country
            .map(|c| clean(&c, 3).to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        let mut counted = |dim: usize, key: &str| -> bool {
            !distinct
                || (!r.visitor.is_empty() && seen.insert(visitor_key(dim, key, day, &r.visitor)))
        };
        if counted(4, "") {
            out.total[day] += 1;
        }
        for (dim, key) in [
            (DIM_SOURCE, group),
            (DIM_SECTION, section),
            (DIM_COUNTRY, country),
            (DIM_PAGE, page),
        ] {
            if !counted(dim, &key) {
                continue;
            }
            let map = &mut out.dims[dim];
            let key = if dim == DIM_PAGE && map.len() >= MAX_PAGE_KEYS && !map.contains_key(&key) {
                "(other pages)".to_string()
            } else {
                key
            };
            map.entry(key).or_insert_with(|| vec![0; days])[day] += 1;
        }
    }
    out
}

async fn fetch_rows(
    pool: &Pool<Sqlite>,
    project_id: &str,
    metric: &Metric,
    lo: DateTime<Utc>,
    hi: DateTime<Utc>,
) -> Result<Vec<RawRow>, String> {
    let (kind, name) = metric.kind_name();
    let sql = if name.is_some() {
        SCAN_SQL_NAMED
    } else {
        SCAN_SQL
    };
    // Bare-date margin each side: stored text with a non-UTC offset or legacy
    // space separator stays inside the index scan; the exact local day is
    // decided per row afterwards.
    let (lo, hi) = range_margin(lo, hi);
    let q = sqlx::query(sql)
        .bind(project_id)
        .bind(&lo)
        .bind(&hi)
        .bind(kind);
    let mut rows = match name {
        Some(n) => q.bind(n).fetch(pool),
        None => q.fetch(pool),
    };
    let mut out = Vec::new();
    while let Some(row) = rows.try_next().await.map_err(|e| e.to_string())? {
        out.push(RawRow {
            created: row.try_get(0).map_err(|e| e.to_string())?,
            path: row
                .try_get::<Option<String>, _>(1)
                .ok()
                .flatten()
                .unwrap_or_else(|| "/".into()),
            referrer: row.try_get(2).ok().flatten(),
            utm_source: row.try_get(3).ok().flatten(),
            utm_medium: row.try_get(4).ok().flatten(),
            country: row.try_get(5).ok().flatten(),
            visitor: row
                .try_get::<Option<String>, _>(6)
                .ok()
                .flatten()
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

/// Per-local-day counts for `[first, first + days)`, computed in SQLite with
/// `date(created_at, ?tz_mod)` inside a ±1 day indexed range margin.
#[allow(clippy::too_many_arguments)]
async fn day_counts(
    pool: &Pool<Sqlite>,
    sql: &'static str,
    project_id: &str,
    lo: DateTime<Utc>,
    hi: DateTime<Utc>,
    first: NaiveDate,
    days: usize,
    tz: FixedOffset,
    kind: &str,
    name: Option<&str>,
) -> Result<Vec<u32>, String> {
    let (margin_lo, margin_hi) = range_margin(lo, hi);
    let tz_mod = tz_modifier(tz);
    let q = sqlx::query(sql)
        .bind(project_id)
        .bind(&margin_lo)
        .bind(&margin_hi)
        .bind(&tz_mod);
    let rows = if sql == BOT_SQL {
        q.fetch_all(pool).await
    } else {
        let q = q.bind(kind);
        match name {
            Some(n) => q.bind(n).fetch_all(pool).await,
            None => q.fetch_all(pool).await,
        }
    }
    .map_err(|e| e.to_string())?;
    let mut out = vec![0u32; days];
    for r in rows {
        let Some(day_str) = r
            .try_get::<Option<String>, _>(0)
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        let n = r.try_get::<i64, _>(1).map_err(|e| e.to_string())?;
        let Ok(local) = NaiveDate::parse_from_str(&day_str, "%Y-%m-%d") else {
            continue;
        };
        let idx = (local - first).num_days();
        if (0..days as i64).contains(&idx) {
            out[idx as usize] = out[idx as usize].saturating_add(n.max(0) as u32);
        }
    }
    Ok(out)
}

async fn count_between(
    pool: &Pool<Sqlite>,
    project_id: &str,
    metric: &Metric,
    lo: DateTime<Utc>,
    hi: DateTime<Utc>,
) -> Option<i64> {
    let (kind, name) = metric.kind_name();
    let (margin_lo, margin_hi) = range_margin(lo, hi);
    let (exact_lo, exact_hi) = (lo.to_rfc3339(), hi.to_rfc3339());
    let sql = match (*metric == Metric::Visitors, name.is_some()) {
        (true, _) => {
            "SELECT COUNT(DISTINCT visitor_hash) FROM analytics_events \
             WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
               AND julianday(created_at) >= julianday(?4) AND julianday(created_at) <= julianday(?5) \
               AND kind = ?6"
        }
        (false, false) => {
            "SELECT COUNT(*) FROM analytics_events \
             WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
               AND julianday(created_at) >= julianday(?4) AND julianday(created_at) <= julianday(?5) \
               AND kind = ?6"
        }
        (false, true) => {
            "SELECT COUNT(*) FROM analytics_events \
             WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
               AND julianday(created_at) >= julianday(?4) AND julianday(created_at) <= julianday(?5) \
               AND kind = ?6 AND name = ?7"
        }
    };
    let mut q = sqlx::query_scalar::<_, i64>(sql)
        .bind(project_id)
        .bind(&margin_lo)
        .bind(&margin_hi)
        .bind(&exact_lo)
        .bind(&exact_hi)
        .bind(kind);
    if let Some(n) = name {
        q = q.bind(n);
    }
    q.fetch_one(pool).await.ok()
}

/// Newest stored human event, normalized across RFC 3339 offsets, fractional
/// seconds, and legacy space-separated timestamps while staying on the covering
/// index. Falls back to an unbounded covering-index scan if a corrupt
/// `created_at` string poisons the lexicographic `MAX(created_at)` bound.
async fn newest_event(pool: &Pool<Sqlite>, project_id: &str) -> Option<DateTime<Utc>> {
    let bounded: Option<String> = sqlx::query_scalar(
        "SELECT MAX(strftime('%Y-%m-%dT%H:%M:%fZ', created_at)) FROM analytics_events \
         WHERE project_id = ?1 AND is_bot = 0 \
           AND created_at >= date(substr((SELECT MAX(created_at) FROM analytics_events \
               WHERE project_id = ?1 AND is_bot = 0), 1, 10), '-2 days')",
    )
    .bind(project_id)
    .fetch_one(pool)
    .await
    .ok()
    .flatten();
    if let Some(parsed) = bounded.as_deref().and_then(parse_event_time) {
        return Some(parsed);
    }
    let fallback: Option<String> = sqlx::query_scalar(
        "SELECT MAX(strftime('%Y-%m-%dT%H:%M:%fZ', created_at)) FROM analytics_events \
         WHERE project_id = ?1 AND is_bot = 0",
    )
    .bind(project_id)
    .fetch_one(pool)
    .await
    .ok()
    .flatten();
    parse_event_time(&fallback?)
}

/// The event names actually present, for a metric that matched nothing.
async fn present_event_names(
    pool: &Pool<Sqlite>,
    project_id: &str,
    since: DateTime<Utc>,
) -> Vec<String> {
    let since_margin = (since - ChronoDuration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    sqlx::query_scalar::<_, String>(
        "SELECT name FROM analytics_events WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 \
         AND kind = 'event' AND name IS NOT NULL GROUP BY name ORDER BY COUNT(*) DESC LIMIT 8",
    )
    .bind(project_id)
    .bind(&since_margin)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|n| clean(&n, 30))
    .collect()
}

// ── The call ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Call {
    /// Beyond normal week-to-week variation.
    Outside,
    Within,
    TooLittle,
}

fn mean(s: &[f64]) -> f64 {
    s.iter().sum::<f64>() / s.len().max(1) as f64
}

fn sd(s: &[f64]) -> f64 {
    let m = mean(s);
    (s.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / s.len().max(1) as f64).sqrt()
}

/// Is the last week different from the week before, beyond what this series'
/// own weeks do? `daily` is oldest first and ends on the last complete day.
///
/// Rule (calibrated in the tests): |change| must beat max(10 %, 2.5 x the sd
/// of up to 8 earlier week-over-week % changes) AND a Poisson |z| >= 3 on the
/// two weekly counts. Fewer than 4 earlier pairs, or a week under 50 events,
/// is "too little data".
pub fn assess(daily: &[f64]) -> Call {
    assess_with_swing(daily).0
}

/// [`assess`] plus the typical week-over-week swing (the sd of earlier weekly
/// % changes, as a fraction), when there are enough earlier pairs.
fn assess_with_swing(daily: &[f64]) -> (Call, Option<f64>) {
    let mut padded = vec![0.0; HISTORY_DAYS.saturating_sub(daily.len())];
    padded.extend_from_slice(daily);
    let d = &padded[padded.len() - HISTORY_DAYS..];
    let week = |i: usize| -> f64 {
        d[HISTORY_DAYS - 7 * (i + 1)..HISTORY_DAYS - 7 * i]
            .iter()
            .sum()
    };
    let (a, b) = (week(0), week(1));
    let pcts: Vec<f64> = (1..9)
        .filter(|i| week(*i) > 0.0 && week(i + 1) > 0.0)
        .map(|i| (week(i) - week(i + 1)) / week(i + 1))
        .collect();
    if pcts.len() < MIN_HISTORY_PAIRS || a < MIN_WEEK_EVENTS || b < MIN_WEEK_EVENTS {
        return (
            Call::TooLittle,
            (pcts.len() >= MIN_HISTORY_PAIRS).then(|| sd(&pcts)),
        );
    }
    let change = (a - b) / b;
    let z = (a - b).abs() / (a + b).sqrt();
    let swing = sd(&pcts);
    let call = if change.abs() > f64::max(0.10, NOISE_SD_MULT * swing) && z >= 3.0 {
        Call::Outside
    } else {
        Call::Within
    };
    (call, Some(swing))
}

// ── Report ──────────────────────────────────────────────────────────────────

struct Mover {
    key: String,
    before: u32,
    after: u32,
}

struct Report {
    project_name: String,
    metric: String,
    tz: FixedOffset,
    horizon: Option<DateTime<Utc>>,
    behind: Option<i64>,
    last_error: Option<String>,
    freshness: Freshness,
    age: Option<ChronoDuration>,
    days: Vec<(NaiveDate, u32)>,
    week_a: u32,
    week_b: u32,
    month: Option<(u64, u64)>,
    call: Call,
    /// Typical week-over-week swing as a fraction, when known.
    swing: Option<f64>,
    movers: [Vec<Mover>; 4],
    bots: (u32, u32),
    /// (local time label, weekday label, today so far, same hours last week)
    today: Option<(String, String, i64, i64)>,
    caveats: Vec<String>,
    as_of: DateTime<Utc>,
}

fn movers_for(map: &HashMap<String, Vec<u32>>, keep: usize) -> Vec<Mover> {
    let sum = |v: &[u32]| v.iter().sum::<u32>();
    let mut all: Vec<Mover> = map
        .iter()
        .map(|(k, v)| Mover {
            key: k.clone(),
            before: sum(&v[..7]),
            after: sum(&v[7..]),
        })
        .filter(|m| m.before > 0 || m.after > 0)
        .collect();
    all.sort_by(|a, b| {
        (b.after as i64 - b.before as i64)
            .abs()
            .cmp(&(a.after as i64 - a.before as i64).abs())
            .then_with(|| a.key.cmp(&b.key))
    });
    all.truncate(keep);
    all
}

/// Wait for an owned analytics read permit and run `compute` under one shared
/// deadline. The permit is shared via `Arc` with `compute` so callers can also
/// move a clone into `spawn_blocking` work; the permit cannot return to the
/// semaphore until both the spawned async task and any blocking thread exit.
async fn run_with_permit<T, F, Fut>(
    permits: Arc<tokio::sync::Semaphore>,
    limit: Duration,
    compute: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(Arc<tokio::sync::OwnedSemaphorePermit>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
{
    const BUSY: &str = "The analytics store was too busy to answer; try again shortly.";
    let deadline = tokio::time::Instant::now() + limit;
    let permit = match tokio::time::timeout_at(deadline, permits.acquire_owned()).await {
        Ok(Ok(permit)) => Arc::new(permit),
        _ => return Err(BUSY.into()),
    };
    let work_permit = Arc::clone(&permit);
    let work = tokio::spawn(compute(work_permit));
    let abort = work.abort_handle();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let joined = work.await;
        // Drop the outer clone only after `work` has exited; any clone moved
        // into `spawn_blocking` keeps the permit alive until that thread exits.
        drop(permit);
        let _ = done_tx.send(joined);
    });
    match tokio::time::timeout_at(deadline, done_rx).await {
        Ok(Ok(Ok(result))) => result,
        Ok(Ok(Err(join_err))) => Err(join_err.to_string()),
        _ => {
            abort.abort();
            Err(BUSY.into())
        }
    }
}

/// Answer for one project. `project` has already been resolved.
pub async fn explain_change(
    pool: &Pool<Sqlite>,
    project: Project,
    args: &ExplainChangeArgs,
    ctx: &ExplainContext<'_>,
) -> Result<String, String> {
    let metric = Metric::parse(args.metric.as_deref());
    let (project, freshness) = refresh(pool, project, ctx).await;
    let pool = pool.clone();
    let now = ctx.now;
    let tz = ctx.tz;
    // Shares the two read permits with the Grow panel; waits for one under the
    // shared analytics read limit and holds the permit until work finishes.
    let report = run_with_permit(
        Arc::clone(analytics_read_permits()),
        crate::app_views::ANALYTICS_READ_LIMIT,
        move |permit| build_report(pool, project, metric, freshness, now, tz, permit),
    )
    .await?;
    Ok(render(&report))
}

async fn build_report(
    pool: Pool<Sqlite>,
    project: Project,
    metric: Metric,
    freshness: Freshness,
    now: DateTime<Utc>,
    tz: FixedOffset,
    permit: Arc<tokio::sync::OwnedSemaphorePermit>,
) -> Result<Report, String> {
    let newest = newest_event(&pool, &project.id).await;
    let lag = drain_lag(&project);
    let drained = last_drain_at(&project);
    // The horizon: everything up to here is stored. The newest stored event is
    // always safe (clamped to `now`). The last pull's time counts only when the
    // relay's newest id equals our cursor (a pull that stopped at a page cap
    // stamps its time too).
    let horizon = match (lag, drained, newest) {
        (Some(0), Some(d), n) => Some(n.map_or(d, |n| n.max(d)).min(now)),
        (_, _, n) => n.map(|t| t.min(now)),
    };
    let mut report = Report {
        project_name: project.name.clone(),
        metric: metric.label(),
        tz,
        horizon,
        behind: lag.filter(|l| *l > 0),
        last_error: last_error(&project),
        freshness,
        age: drained.map(|t| now - t),
        days: Vec::new(),
        week_a: 0,
        week_b: 0,
        month: None,
        call: Call::TooLittle,
        swing: None,
        movers: Default::default(),
        bots: (0, 0),
        today: None,
        caveats: Vec::new(),
        as_of: now,
    };
    let Some(horizon) = horizon else {
        report
            .caveats
            .push("no human traffic is stored for this project yet".into());
        return Ok(report);
    };
    // The day holding the horizon is partial; the complete days end before it.
    let partial_day = horizon.with_timezone(&tz).date_naive();
    let last_complete = partial_day - ChronoDuration::days(1);
    let first_table = last_complete - ChronoDuration::days(TABLE_DAYS as i64 - 1);
    let first_history = last_complete - ChronoDuration::days(HISTORY_DAYS as i64 - 1);
    let table_lo = local_midnight_utc(first_table, tz);
    let table_hi = local_midnight_utc(partial_day, tz);

    let rows = fetch_rows(&pool, &project.id, &metric, table_lo, table_hi).await?;
    let distinct = metric == Metric::Visitors;
    let own = own_host(&project);
    let blocking_permit = Arc::clone(&permit);
    let agg = tokio::task::spawn_blocking(move || {
        let _hold = blocking_permit;
        aggregate(rows, first_table, tz, distinct, own)
    })
    .await
    .map_err(|e| e.to_string())?;

    // Older history grouped by local day in SQLite (`date(created_at, ?tz)`).
    // Distinct visitors cannot be summed across days without scanning rows, so
    // visitors get no older history (and no call).
    let mut daily = vec![0u32; HISTORY_DAYS - TABLE_DAYS];
    let has_history = !distinct;
    if has_history {
        let (kind, name) = metric.kind_name();
        let sql = if name.is_some() {
            DAILY_SQL_NAMED
        } else {
            DAILY_SQL
        };
        daily = day_counts(
            &pool,
            sql,
            &project.id,
            local_midnight_utc(first_history, tz),
            table_lo,
            first_history,
            HISTORY_DAYS - TABLE_DAYS,
            tz,
            kind,
            name,
        )
        .await?;
    }
    daily.extend_from_slice(&agg.total);
    let series: Vec<f64> = daily.iter().map(|v| *v as f64).collect();

    report.days = (0..TABLE_DAYS)
        .map(|i| (first_table + ChronoDuration::days(i as i64), agg.total[i]))
        .collect();
    report.week_b = agg.total[..7].iter().sum();
    report.week_a = agg.total[7..].iter().sum();
    (report.call, report.swing) = if has_history {
        assess_with_swing(&series)
    } else {
        (Call::TooLittle, None)
    };
    let n = series.len();
    if n >= 56 && daily[n - 56..n].iter().filter(|v| **v > 0).count() >= 56 {
        let tail = |r: std::ops::Range<usize>| series[r].iter().sum::<f64>() as u64;
        report.month = Some((tail(n - 56..n - 28), tail(n - 28..n)));
    }
    report.movers = [
        movers_for(&agg.dims[DIM_SOURCE], 3),
        movers_for(&agg.dims[DIM_SECTION], 3),
        movers_for(&agg.dims[DIM_COUNTRY], 3),
        movers_for(&agg.dims[DIM_PAGE], 4),
    ];

    // Bots, from the covering index alone.
    let bot_days = day_counts(
        &pool,
        BOT_SQL,
        &project.id,
        table_lo,
        table_hi,
        first_table,
        TABLE_DAYS,
        tz,
        "",
        None,
    )
    .await?;
    report.bots = (bot_days[..7].iter().sum(), bot_days[7..].iter().sum());

    // Today so far, against the same hours on the same weekday last week.
    let (cut_h, cut_m) = {
        let l = horizon.with_timezone(&tz);
        (l.format("%H").to_string(), l.format("%M").to_string())
    };
    if let (Some(now_n), Some(then_n)) = (
        count_between(
            &pool,
            &project.id,
            &metric,
            local_midnight_utc(partial_day, tz),
            horizon,
        )
        .await,
        count_between(
            &pool,
            &project.id,
            &metric,
            local_midnight_utc(partial_day - ChronoDuration::days(7), tz),
            horizon - ChronoDuration::days(7),
        )
        .await,
    ) {
        report.today = Some((
            format!("{cut_h}:{cut_m}"),
            partial_day.format("%A").to_string(),
            now_n,
            then_n,
        ));
    }

    // Stated unknowns.
    let zero_days = report.days.iter().filter(|(_, n)| *n == 0).count();
    if zero_days > 0 {
        report.caveats.push(format!(
            "{zero_days} of the last {TABLE_DAYS} days had no events, so the collector may have been down (newest event {})",
            newest.map_or("unknown".into(), |n| n.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string())
        ));
    }
    if agg.total.iter().all(|v| *v == 0) {
        if let Metric::Event(ref name) = metric {
            let present =
                present_event_names(&pool, &project.id, table_lo - ChronoDuration::days(30)).await;
            report.caveats.push(format!(
                "no events named \"{}\" (names match exactly); names present: {}",
                clean(name, 40),
                if present.is_empty() {
                    "none".to_string()
                } else {
                    present.join(", ")
                }
            ));
        }
    }
    if report.call == Call::TooLittle {
        report
            .caveats
            .push("too little history or volume for a firm call".into());
    }
    Ok(report)
}

// ── Rendering ───────────────────────────────────────────────────────────────

fn pct(before: f64, after: f64) -> String {
    if before <= 0.0 {
        return "from nothing".into();
    }
    let p = (after - before) / before * 100.0;
    format!(
        "{}{}%",
        if p >= 0.0 { "+" } else { "-" },
        p.abs().round() as i64
    )
}

fn age_text(age: ChronoDuration) -> String {
    let m = age.num_minutes();
    if m < 2 {
        "just now".into()
    } else if m < 120 {
        format!("{m} min ago")
    } else if m < 48 * 60 {
        format!("{} h ago", m / 60)
    } else {
        format!("{} days ago", m / (24 * 60))
    }
}

fn freshness_text(r: &Report) -> String {
    let stored = match r.age {
        Some(a) => format!("last pull {}", age_text(a)),
        None => "last pull time unknown".to_string(),
    };
    match &r.freshness {
        Freshness::Pulled(n) => format!("refreshed just now ({n} events pulled)"),
        Freshness::Recent => format!("not refreshed, the {stored} is recent"),
        Freshness::NotRefreshed(why) => format!("not refreshed: {why}; {stored}"),
        Freshness::Failed => format!("refresh failed; {stored}"),
        Freshness::TimedOut => format!("refresh timed out and may still finish; {stored}"),
    }
}

fn tz_label(tz: FixedOffset) -> String {
    let s = tz.local_minus_utc();
    format!(
        "UTC{}{:02}:{:02}",
        if s < 0 { "-" } else { "+" },
        s.abs() / 3600,
        s.abs() % 3600 / 60
    )
}

/// One answer under `MAX_OUTPUT_BYTES`: drop optional rows whole, then shrink
/// the lists, before anything is cut mid-line.
fn render(r: &Report) -> String {
    for (top, with_country, with_pages) in [
        (3, true, true),
        (3, false, true),
        (3, false, false),
        (2, false, false),
        (1, false, false),
    ] {
        let text = render_with(r, top, with_country, with_pages);
        if text.len() <= MAX_OUTPUT_BYTES {
            return text;
        }
    }
    let mut text = render_with(r, 1, false, false);
    let mut cut = MAX_OUTPUT_BYTES - 3;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push_str("...");
    text
}

fn render_with(r: &Report, top: usize, with_country: bool, with_pages: bool) -> String {
    let local = |t: DateTime<Utc>| {
        t.with_timezone(&r.tz)
            .format("%a %Y-%m-%d %H:%M")
            .to_string()
    };
    let mut out = format!(
        "{}: {}. Days are local time ({}).",
        clean(&r.project_name, 40),
        r.metric,
        tz_label(r.tz)
    );
    match r.horizon {
        Some(h) => {
            out.push_str(&format!(" Complete through {}", local(h)));
            if let Some(n) = r.behind {
                out.push_str(&format!(", {n} events not yet pulled"));
            }
            out.push_str(".\n");
        }
        None => {
            out.push_str("\nNo human events stored.\n");
        }
    }
    if r.days.is_empty() {
        out.push_str(&format!("As of {}; {}.", local(r.as_of), freshness_text(r)));
        if let Some(err) = &r.last_error {
            out.push_str(&format!(" Last pull failed: {err}."));
        }
        if !r.caveats.is_empty() {
            out.push_str(&format!("\nCaveats: {}.", r.caveats.join("; ")));
        }
        return out;
    }
    let change = if r.week_b > 0 {
        (r.week_a as f64 - r.week_b as f64) / r.week_b as f64
    } else {
        0.0
    };
    let head = format!(
        "Last 7 complete days {} vs the 7 before {} ({})",
        r.week_a,
        r.week_b,
        pct(r.week_b as f64, r.week_a as f64)
    );
    match (r.call, r.swing) {
        (Call::Outside, _) => out.push_str(&format!("{head}: outside normal variation.")),
        // Large but not flagged: never say steady or normal.
        (Call::Within, Some(x)) if change.abs() >= 0.15 => out.push_str(&format!(
            "{head}. Weekly swings here are often this large (typical \u{b1}{}%), so this isn't a clear change yet; check again next week.",
            (x * 100.0).round() as i64
        )),
        (Call::Within, _) => out.push_str(&format!("{head}: within normal variation.")),
        (Call::TooLittle, _) => out.push_str(&format!("{head}: too little data to call it.")),
    }
    if let Some((b, a)) = r.month {
        out.push_str(&format!(
            " 28 days {a} vs the 28 before {b} ({}).",
            pct(b as f64, a as f64)
        ));
    }
    out.push('\n');
    let table: Vec<String> = r
        .days
        .iter()
        .map(|(d, n)| format!("{} {n}", d.format("%a %m-%d")))
        .collect();
    out.push_str(&format!("Daily: {}\n", table.join(", ")));
    if let Some((time, weekday, now_n, then_n)) = &r.today {
        out.push_str(&format!(
            "Today so far (to {time}, partial) {now_n} vs {then_n} by the same time last {weekday} ({}).\n",
            pct(*then_n as f64, *now_n as f64)
        ));
    }
    let dims: Vec<usize> = [
        Some(DIM_SOURCE),
        Some(DIM_SECTION),
        with_country.then_some(DIM_COUNTRY),
        with_pages.then_some(DIM_PAGE),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut any = false;
    for d in dims {
        let items: Vec<String> = r.movers[d]
            .iter()
            .take(top)
            .map(|m| format!("{} {}->{}", m.key, m.before, m.after))
            .collect();
        if !items.is_empty() {
            any = true;
            out.push_str(&format!(
                "{} (7 before -> last 7): {}\n",
                DIM_NAMES[d],
                items.join("; ")
            ));
        }
    }
    if any {
        out.push_str("These show where it changed, not why.\n");
    }
    if r.bots.0 > 0 || r.bots.1 > 0 {
        out.push_str(&format!(
            "Bots, not counted above: {}->{} events.\n",
            r.bots.0, r.bots.1
        ));
    }
    out.push_str(&format!("As of {}; {}.", local(r.as_of), freshness_text(r)));
    if let Some(e) = &r.last_error {
        out.push_str(&format!("\nLast pull error: {e}."));
    }
    if !r.caveats.is_empty() {
        out.push_str(&format!("\nCaveats: {}.", r.caveats.join("; ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::CreateProject;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn test_pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        pool
    }

    fn at(day: &str, hms: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(&format!("{day}T{hms}Z"))
            .unwrap()
            .with_timezone(&Utc)
    }

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[derive(Clone, Default)]
    struct Meta {
        last_drain: Option<DateTime<Utc>>,
        /// (cursor, relay latest id)
        ids: Option<(i64, i64)>,
        error: Option<&'static str>,
    }

    async fn set_meta(pool: &Pool<Sqlite>, id: &str, m: &Meta) {
        let mut cfg = serde_json::json!({"drainUrl": "https://relay.example.test/drain"});
        if let Some(t) = m.last_drain {
            cfg["lastDrainAt"] = t.to_rfc3339().into();
        }
        if let Some((c, l)) = m.ids {
            cfg["cursor"] = c.to_string().into();
            cfg["relayLatestId"] = l.to_string().into();
        }
        if let Some(e) = m.error {
            cfg["lastError"] = e.into();
        }
        let meta = serde_json::json!({ "first_party_analytics": cfg });
        sqlx::query("UPDATE projects SET metadata_json = ?1 WHERE id = ?2")
            .bind(meta.to_string())
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn project(pool: &Pool<Sqlite>, name: &str, meta: Option<Meta>) -> Project {
        let p = projects::create_project(
            pool,
            CreateProject {
                name: name.to_string(),
                slug: None,
                description: None,
                root_path: None,
                site_url: Some("https://www.example-shop.test".to_string()),
                repo_url: None,
                notes: None,
                tags: None,
            },
        )
        .await
        .unwrap();
        if let Some(m) = meta {
            set_meta(pool, &p.id, &m).await;
        }
        projects::get_project(pool, &p.id).await.unwrap().unwrap()
    }

    #[derive(Clone)]
    struct Row {
        ts: String,
        kind: &'static str,
        path: String,
        referrer: Option<&'static str>,
        country: &'static str,
        bot: bool,
        name: Option<&'static str>,
        visitor: String,
    }

    fn row(ts: String, path: &str, referrer: Option<&'static str>) -> Row {
        Row {
            ts,
            kind: "pageview",
            path: path.to_string(),
            referrer,
            country: "US",
            bot: false,
            name: None,
            visitor: String::new(),
        }
    }

    async fn insert(pool: &Pool<Sqlite>, project_id: &str, rows: &[Row]) {
        let mut tx = pool.begin().await.unwrap();
        for (i, r) in rows.iter().enumerate() {
            sqlx::query(
                "INSERT INTO analytics_events (project_id, kind, path, referrer, name, visitor_hash, \
                 created_at, is_bot, country) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            )
            .bind(project_id)
            .bind(r.kind)
            .bind(&r.path)
            .bind(r.referrer)
            .bind(r.name)
            .bind(if r.visitor.is_empty() { format!("v{i}") } else { r.visitor.clone() })
            .bind(&r.ts)
            .bind(r.bot as i64)
            .bind(r.country)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
    }

    /// Complete days from `first` for `days` days: 100 search visits to
    /// /events, 60 direct to /plans, 40 reddit to /category, plus bots; from
    /// `drop_from` the search visits fall to `search_after`. Timestamps rotate
    /// through `Z`, `+00:00` and fractional forms, all inside the UTC day.
    fn planted(first: NaiveDate, days: i64, drop_from: NaiveDate, search_after: usize) -> Vec<Row> {
        let mut rows = Vec::new();
        for d in 0..days {
            let day = first + ChronoDuration::days(d);
            let search = if day >= drop_from { search_after } else { 100 };
            let bots = if day >= drop_from { 30 } else { 50 };
            let mut n = 0usize;
            let ts = |n: &mut usize| {
                *n += 1;
                let t = format!(
                    "{}T{:02}:{:02}:{:02}",
                    day.format("%Y-%m-%d"),
                    (*n / 60) % 24,
                    *n % 60,
                    5
                );
                match *n % 3 {
                    0 => format!("{t}Z"),
                    1 => format!("{t}+00:00"),
                    _ => format!("{t}.123Z"),
                }
            };
            for _ in 0..search {
                rows.push(row(
                    ts(&mut n),
                    "/events/spring?x=1",
                    Some("https://www.google.com/"),
                ));
            }
            for _ in 0..60 {
                rows.push(row(ts(&mut n), "/plans/basic", None));
            }
            for _ in 0..40 {
                rows.push(row(
                    ts(&mut n),
                    "/category/shoes",
                    Some("https://old.reddit.com/r/x"),
                ));
            }
            for _ in 0..bots {
                let mut r = row(ts(&mut n), "/events/spring", None);
                r.bot = true;
                rows.push(r);
            }
        }
        rows
    }

    fn ctx_with<'a>(
        now: DateTime<Utc>,
        gate: &'a DrainGate,
        service: Option<Arc<dyn AnalyticsDrainService>>,
    ) -> ExplainContext<'a> {
        ExplainContext {
            now,
            instant: Instant::now(),
            tz: FixedOffset::east_opt(0).unwrap(),
            service,
            gate,
            drain_wait: Duration::from_millis(400),
            may_pull: true,
        }
    }

    fn args(name: &str) -> ExplainChangeArgs {
        ExplainChangeArgs {
            project: name.to_string(),
            metric: None,
        }
    }

    fn recent(now: DateTime<Utc>) -> Meta {
        Meta {
            last_drain: Some(now - ChronoDuration::minutes(5)),
            ids: Some((100, 100)),
            error: None,
        }
    }

    /// 70 days to 12-16 at 200/day (search falls to 33 from 12-10), today a
    /// partial day, pulled five minutes ago and fully caught up.
    async fn planted_world() -> (Pool<Sqlite>, Project, DateTime<Utc>) {
        let pool = test_pool().await;
        let now = at("2026-12-17", "14:05:00");
        let p = project(&pool, "Acme Shop", Some(recent(now))).await;
        let mut rows = planted(date("2026-10-08"), 70, date("2026-12-10"), 33);
        for i in 0..40 {
            rows.push(row(
                format!("2026-12-17T{:02}:{:02}:00Z", 5 + i / 10, i % 10),
                "/plans/basic",
                None,
            ));
        }
        insert(&pool, &p.id, &rows).await;
        (pool, p, now)
    }

    async fn ask(pool: &Pool<Sqlite>, p: &Project, ctx: &ExplainContext<'_>) -> String {
        explain_change(pool, p.clone(), &args(&p.name), ctx)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_planted_drop_shows_its_source_section_and_numbers_without_a_cause() {
        let (pool, p, now) = planted_world().await;
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, None)).await;
        assert!(
            out.contains(
                "Last 7 complete days 931 vs the 7 before 1400 (-34%): outside normal variation."
            ),
            "{out}"
        );
        assert!(out.contains("28 days "), "{out}");
        assert!(
            out.contains("Sources (7 before -> last 7): search engines 700->231"),
            "{out}"
        );
        assert!(
            out.contains("Sections (7 before -> last 7): /events 700->231"),
            "{out}"
        );
        assert!(
            out.contains("Pages (7 before -> last 7): /events/spring 700->231"),
            "{out}"
        );
        assert!(
            out.contains("These show where it changed, not why."),
            "{out}"
        );
        assert!(
            out.contains("Bots, not counted above: 350->210 events."),
            "{out}"
        );
        assert!(out.contains("12-16 133"), "{out}");
        assert!(
            out.contains(
                "Today so far (to 14:00, partial) 40 vs 133 by the same time last Thursday"
            ),
            "{out}"
        );
        assert!(
            out.contains("Complete through Thu 2026-12-17 14:00"),
            "{out}"
        );
        assert!(
            !out.contains("started") && !out.contains("The drop"),
            "no start date is claimed: {out}"
        );
        assert!(out.len() <= MAX_OUTPUT_BYTES, "{} bytes", out.len());
        assert!(
            !out.contains("google.com") && !out.contains("reddit.com") && !out.contains("v1"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn timestamps_with_z_offsets_and_fractions_land_on_the_same_days() {
        let (pool, p, now) = planted_world().await;
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, None)).await;
        let daily = out.lines().find(|l| l.starts_with("Daily:")).unwrap();
        let vals: Vec<&str> = daily
            .strip_prefix("Daily: ")
            .unwrap()
            .split(", ")
            .map(|d| d.rsplit(' ').next().unwrap())
            .collect();
        assert_eq!(vals.len(), 14, "{daily}");
        assert!(vals[..7].iter().all(|v| *v == "200"), "{daily}");
        assert!(vals[7..].iter().all(|v| *v == "133"), "{daily}");
    }

    #[test]
    fn local_days_and_non_utc_offsets_are_decided_by_the_instant() {
        let tz = FixedOffset::west_opt(4 * 3600).unwrap();
        let mk = |created: &str| RawRow {
            created: created.to_string(),
            path: "/".into(),
            referrer: None,
            utm_source: None,
            utm_medium: None,
            country: None,
            visitor: String::new(),
        };
        // First local day 12-15. 01:30Z on the 16th is 21:30 on the 15th; the
        // -04:00 stamp on the 15th at 22:30 is the same local day; 05:00 +00:00
        // on the 16th is 01:00 local on the 16th; 03:30Z on the 15th is the 14th.
        let rows = vec![
            mk("2026-12-16T01:30:00Z"),
            mk("2026-12-15T22:30:00-04:00"),
            mk("2026-12-16T05:00:00+00:00"),
            mk("2026-12-15T03:30:00Z"),
            mk("2026-12-15T10:00:00.250+02:00"),
        ];
        let agg = aggregate(rows, date("2026-12-15"), tz, false, None);
        assert_eq!(agg.total[0], 3, "{:?}", agg.total); // 12-15 local: first, second, fifth (06:00 local)
        assert_eq!(agg.total[1], 1, "{:?}", agg.total);
        assert_eq!(agg.total.iter().sum::<u32>(), 4);
    }

    #[tokio::test]
    async fn local_time_decides_which_day_an_evening_visit_belongs_to() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "16:00:00");
        let p = project(&pool, "Evening", Some(recent(now))).await;
        let mut rows = planted(date("2026-10-08"), 70, date("2027-01-01"), 100);
        // 60 extra visits at 22:00 local (-04:00) on 12-15 = 02:00Z on 12-16.
        for i in 0..60 {
            rows.push(row(
                format!("2026-12-16T02:{:02}:00Z", i % 60),
                "/plans/basic",
                None,
            ));
        }
        insert(&pool, &p.id, &rows).await;
        let gate = DrainGate::default();
        let mut ctx = ctx_with(now, &gate, None);
        ctx.tz = FixedOffset::west_opt(4 * 3600).unwrap();
        let out = ask(&pool, &p, &ctx).await;
        assert!(out.contains("Days are local time (UTC-04:00)"), "{out}");
        let daily = out.lines().find(|l| l.starts_with("Daily:")).unwrap();
        assert!(daily.contains("Tue 12-15 260"), "{daily}");
    }

    #[tokio::test]
    async fn a_pull_that_is_behind_says_so_and_never_invents_a_drop() {
        // Stored data stops 12-15 11:00 while the relay holds 5000 more events.
        // The last pull stamped its time recently, but that is not "complete".
        let pool = test_pool().await;
        let now = at("2026-12-17", "10:00:00");
        let meta = Meta {
            last_drain: Some(now - ChronoDuration::minutes(3)),
            ids: Some((100, 5100)),
            error: Some("page cap reached"),
        };
        let p = project(&pool, "Behind", Some(meta)).await;
        let mut rows = planted(date("2026-10-08"), 68, date("2027-01-01"), 100);
        for i in 0..60 {
            rows.push(row(
                format!("2026-12-15T{:02}:{:02}:00Z", 2 + i / 10, i % 10),
                "/plans/basic",
                None,
            ));
        }
        insert(&pool, &p.id, &rows).await;
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, None)).await;
        assert!(
            out.contains("Complete through Tue 2026-12-15 07:09"),
            "{out}"
        );
        assert!(out.contains("5000 events not yet pulled"), "{out}");
        assert!(out.contains("Last pull error: page cap reached."), "{out}");
        assert!(
            out.contains("(+0%)") && out.contains("within normal variation"),
            "{out}"
        );
        assert!(
            !out.contains("12-15 60"),
            "a partial day is not in the table as complete: {out}"
        );
    }

    // ── freshness ──────────────────────────────────────────────────────────

    struct FakeDrain {
        calls: AtomicUsize,
        result: Result<Option<usize>, String>,
        delay: Duration,
        /// Rows to add and the stamp to write when the pull "works".
        add_day: Option<NaiveDate>,
        stamp: Option<DateTime<Utc>>,
    }

    #[async_trait]
    impl AnalyticsDrainService for FakeDrain {
        async fn drain(
            &self,
            pool: Pool<Sqlite>,
            project: Project,
        ) -> Result<Option<usize>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            if self.result.is_ok() {
                if let Some(day) = self.add_day {
                    let rows: Vec<Row> = (0..200)
                        .map(|i| {
                            row(
                                format!("{day}T{:02}:{:02}:00Z", i / 60, i % 60),
                                "/plans/basic",
                                None,
                            )
                        })
                        .collect();
                    insert(&pool, &project.id, &rows).await;
                }
                if let Some(at) = self.stamp {
                    set_meta(
                        &pool,
                        &project.id,
                        &Meta {
                            last_drain: Some(at),
                            ids: Some((200, 200)),
                            error: None,
                        },
                    )
                    .await;
                }
            }
            self.result.clone()
        }
    }

    fn fake(result: Result<Option<usize>, String>, delay_ms: u64) -> Arc<FakeDrain> {
        Arc::new(FakeDrain {
            calls: AtomicUsize::new(0),
            result,
            delay: Duration::from_millis(delay_ms),
            add_day: None,
            stamp: None,
        })
    }

    async fn stale_world() -> (Pool<Sqlite>, Project, DateTime<Utc>) {
        let pool = test_pool().await;
        let now = at("2026-12-17", "14:05:00");
        let meta = Meta {
            last_drain: Some(now - ChronoDuration::hours(5)),
            ids: Some((100, 100)),
            error: None,
        };
        let p = project(&pool, "Acme Shop", Some(meta)).await;
        insert(
            &pool,
            &p.id,
            &planted(date("2026-10-08"), 68, date("2026-12-10"), 33),
        )
        .await;
        (pool, p, now)
    }

    #[tokio::test]
    async fn a_pull_that_adds_rows_shows_them_in_the_answer() {
        let (pool, p, now) = stale_world().await; // data to 12-14, pulled 5 h ago
        let svc = Arc::new(FakeDrain {
            calls: AtomicUsize::new(0),
            result: Ok(Some(200)),
            delay: Duration::ZERO,
            add_day: Some(date("2026-12-15")),
            stamp: Some(now),
        });
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, Some(svc.clone()))).await;
        assert_eq!(svc.calls.load(Ordering::SeqCst), 1);
        assert!(
            out.contains("refreshed just now (200 events pulled)"),
            "{out}"
        );
        assert!(out.contains("12-15 200"), "{out}");
    }

    #[tokio::test]
    async fn a_pull_that_pulled_nothing_is_not_called_a_refresh() {
        let (pool, p, now) = stale_world().await;
        let svc = fake(Ok(None), 0);
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, Some(svc.clone()))).await;
        assert_eq!(svc.calls.load(Ordering::SeqCst), 1);
        assert!(!out.contains("refreshed just now"), "{out}");
        assert!(out.contains("not refreshed: the relay has no key or the network guard refused it; last pull 5 h ago"), "{out}");
    }

    #[tokio::test]
    async fn pulls_are_spaced_fifteen_minutes_whatever_happened_last_time() {
        let (pool, p, now) = stale_world().await;
        let svc = fake(Err("relay unreachable".into()), 0);
        let gate = DrainGate::default();
        let ctx = ctx_with(now, &gate, Some(svc.clone()));
        let out = ask(&pool, &p, &ctx).await;
        assert!(out.contains("refresh failed; last pull 5 h ago"), "{out}");
        assert!(!out.contains("unreachable"), "raw error leaked: {out}");

        let mut ctx2 = ctx_with(now + ChronoDuration::minutes(6), &gate, Some(svc.clone()));
        ctx2.instant = ctx.instant + Duration::from_secs(6 * 60);
        let out = ask(&pool, &p, &ctx2).await;
        assert_eq!(
            svc.calls.load(Ordering::SeqCst),
            1,
            "a failed pull was retried inside 15 min"
        );
        assert!(out.contains("already started in the last 15 min"), "{out}");

        let mut ctx3 = ctx_with(now + ChronoDuration::minutes(16), &gate, Some(svc.clone()));
        ctx3.instant = ctx.instant + Duration::from_secs(16 * 60);
        ask(&pool, &p, &ctx3).await;
        assert_eq!(svc.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn recent_data_and_non_owner_turns_do_not_pull() {
        let (pool, p, now) = planted_world().await; // pulled five minutes ago
        let svc = fake(Ok(Some(1)), 0);
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, Some(svc.clone()))).await;
        assert_eq!(svc.calls.load(Ordering::SeqCst), 0);
        assert!(
            out.contains("not refreshed, the last pull 5 min ago is recent"),
            "{out}"
        );

        let (pool, p, now) = stale_world().await;
        let mut ctx = ctx_with(now, &gate, Some(svc.clone()));
        ctx.may_pull = false;
        let out = ask(&pool, &p, &ctx).await;
        assert_eq!(svc.calls.load(Ordering::SeqCst), 0);
        assert!(
            out.contains("a refresh only starts from an owner chat or voice turn"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn a_pull_that_outlasts_the_wait_times_out_and_still_answers() {
        let (pool, p, now) = stale_world().await;
        let svc = fake(Ok(Some(1)), 5_000);
        let gate = DrainGate::default();
        let started = Instant::now();
        let out = ask(&pool, &p, &ctx_with(now, &gate, Some(svc))).await;
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(
            out.contains("refresh timed out and may still finish"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn a_project_with_no_relay_is_not_pulled() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "14:05:00");
        let p = project(&pool, "Local Only", None).await;
        insert(
            &pool,
            &p.id,
            &planted(date("2026-10-08"), 68, date("2027-01-01"), 100),
        )
        .await;
        let svc = fake(Ok(Some(1)), 0);
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, Some(svc.clone()))).await;
        assert_eq!(svc.calls.load(Ordering::SeqCst), 0);
        assert!(
            out.contains("not refreshed: no relay is configured"),
            "{out}"
        );
    }

    // ── the call ───────────────────────────────────────────────────────────

    /// Deterministic generator: weekly seasonality, daily overdispersion
    /// (lognormal with the given CV) and Poisson counts.
    struct Rng(u64);
    impl Rng {
        fn unit(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            (-2.0 * self.unit().ln()).sqrt() * (2.0 * std::f64::consts::PI * self.unit()).cos()
        }
        fn poisson(&mut self, l: f64) -> f64 {
            if l > 60.0 {
                return (l + l.sqrt() * self.gauss()).round().max(0.0);
            }
            let (limit, mut k, mut p) = ((-l).exp(), 0.0, 1.0);
            loop {
                p *= self.unit();
                if p <= limit {
                    return k;
                }
                k += 1.0;
            }
        }
    }

    fn series(rng: &mut Rng, base: f64, cv: f64, drop: f64) -> Vec<f64> {
        let wk = [1.0, 1.0, 1.0, 1.0, 1.0, 0.45, 0.4];
        (0..HISTORY_DAYS)
            .map(|i| {
                let noise = (cv * rng.gauss() - cv * cv / 2.0).exp();
                let cut = if i >= HISTORY_DAYS - 7 {
                    1.0 - drop
                } else {
                    1.0
                };
                rng.poisson(base * wk[i % 7] * noise * cut)
            })
            .collect()
    }

    fn rate(base: f64, cv: f64, drop: f64, want: Call) -> f64 {
        let mut rng = Rng(0x5eed);
        let runs = 200;
        (0..runs)
            .filter(|_| assess(&series(&mut rng, base, cv, drop)) == want)
            .count() as f64
            / runs as f64
    }

    /// The measured rates behind the noise rule (the same rule was calibrated
    /// in a Python simulation of 2000 runs per case; these are 200 seeded runs).
    #[test]
    fn unchanged_traffic_is_rarely_flagged_and_a_real_drop_usually_is() {
        for base in [10.0, 100.0, 1000.0, 7000.0] {
            for cv in [0.10, 0.15, 0.20] {
                let fp = rate(base, cv, 0.0, Call::Outside);
                println!("unchanged base {base} cv {cv}: outside {fp:.3}");
                assert!(fp <= 0.07, "false alarm rate {fp} at {base}/day, cv {cv}");
            }
        }
        for (base, cv, floor) in [
            (100.0, 0.10, 0.75),
            (1000.0, 0.10, 0.90),
            (7000.0, 0.10, 0.90),
            (1000.0, 0.15, 0.75),
        ] {
            let power = rate(base, cv, 0.30, Call::Outside);
            println!("-30% base {base} cv {cv}: outside {power:.3}");
            assert!(power >= floor, "power {power} at {base}/day, cv {cv}");
        }
    }

    #[test]
    fn a_large_unflagged_change_never_reads_steady_or_normal() {
        // Weekly totals swing about +-30%, then the last week is -27%.
        let weeks = [
            1000.0, 1400.0, 800.0, 1300.0, 700.0, 1350.0, 750.0, 1300.0, 1000.0, 730.0,
        ];
        let daily: Vec<f64> = weeks.iter().flat_map(|w| vec![w / 7.0; 7]).collect();
        let (call, swing) = assess_with_swing(&daily);
        assert_eq!(call, Call::Within);
        let swing = swing.unwrap();
        let r = Report {
            project_name: "X".into(),
            metric: "m".into(),
            tz: FixedOffset::east_opt(0).unwrap(),
            horizon: Some(at("2026-12-17", "12:00:00")),
            behind: None,
            last_error: None,
            freshness: Freshness::Recent,
            age: None,
            days: vec![(date("2026-12-16"), 1)],
            week_a: 730,
            week_b: 1000,
            month: None,
            call,
            swing: Some(swing),
            movers: Default::default(),
            bots: (0, 0),
            today: None,
            caveats: Vec::new(),
            as_of: at("2026-12-17", "12:00:00"),
        };
        let out = render(&r);
        assert!(out.contains("(-27%)"), "{out}");
        assert!(
            out.contains("Weekly swings here are often this large (typical \u{b1}"),
            "{out}"
        );
        assert!(
            out.contains("isn't a clear change yet; check again next week."),
            "{out}"
        );
        assert!(
            !out.contains("steady") && !out.contains("within normal variation"),
            "{out}"
        );
    }

    #[test]
    fn too_little_data_is_not_called() {
        assert_eq!(assess(&[3.0; 70]), Call::TooLittle); // 21 events a week
        assert_eq!(assess(&[500.0; 20]), Call::TooLittle); // 2 earlier pairs only
        assert_eq!(assess(&[500.0; 70]), Call::Within);
        let mut dropped = vec![500.0; 70];
        for v in dropped.iter_mut().skip(63) {
            *v = 300.0;
        }
        assert_eq!(assess(&dropped), Call::Outside);
    }

    // ── matching, size, other metrics ──────────────────────────────────────

    #[tokio::test]
    async fn projects_match_by_name_slug_and_id_and_unknown_or_ambiguous_ones_are_refused() {
        use crate::agents::platform_extensions::app_perception::resolve_project;
        let pool = test_pool().await;
        let a = project(&pool, "Acme Shop", None).await;
        project(&pool, "Twin", None).await;
        project(&pool, "TWIN", None).await;
        assert_eq!(resolve_project(&pool, "acme shop").await.unwrap().id, a.id);
        assert_eq!(resolve_project(&pool, &a.slug).await.unwrap().id, a.id);
        assert_eq!(resolve_project(&pool, &a.id).await.unwrap().id, a.id);
        assert!(resolve_project(&pool, "Nothing Like It")
            .await
            .unwrap_err()
            .contains("No project named"));
        let amb = resolve_project(&pool, "tWiN").await.unwrap_err();
        assert!(amb.contains("More than one project"), "{amb}");
    }

    #[tokio::test]
    async fn the_answer_stays_under_the_cap_whatever_the_visitors_typed() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "12:00:00");
        let p = project(&pool, "Cap Test", Some(recent(now))).await;
        let mut rows = Vec::new();
        for d in 0..70 {
            let day = date("2026-10-08") + ChronoDuration::days(d);
            let n = if d < 63 { 400 } else { 40 };
            for i in 0..n {
                let section = format!("/s{}-{}\n{}", i % 50, "x".repeat(60), "y".repeat(10));
                let mut r = row(
                    format!("{day}T{:02}:{:02}:00Z", (i / 60) % 24, i % 60),
                    &format!("{section}/{}?q=secret", i % 97),
                    Some("https://www.google.com/"),
                );
                r.country = ["US", "CA", "GB", "DE", "FR"][i % 5];
                rows.push(r);
            }
        }
        insert(&pool, &p.id, &rows).await;
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, None)).await;
        assert!(out.len() <= MAX_OUTPUT_BYTES, "{} bytes\n{out}", out.len());
        assert!(!out.contains("secret"), "query string leaked: {out}");
        assert!(out.contains("Sources") && out.contains("Sections"), "{out}");
        assert!(
            out.lines().count() <= 12,
            "a path's newline split a line:\n{out}"
        );
    }

    #[tokio::test]
    async fn a_named_event_matches_exactly_and_a_miss_lists_the_names_present() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "12:00:00");
        let p = project(&pool, "Signups", Some(recent(now))).await;
        let mut rows = Vec::new();
        for d in 0..70 {
            let day = date("2026-10-08") + ChronoDuration::days(d);
            let signups = if d < 63 { 10 } else { 4 };
            for i in 0..signups {
                let mut r = row(
                    format!("{day}T10:{i:02}:00Z"),
                    "/join",
                    Some("https://www.google.com/"),
                );
                r.kind = "event";
                r.name = Some("signup");
                rows.push(r);
            }
            for i in 0..50 {
                let mut r = row(format!("{day}T11:{:02}:00Z", i % 60), "/", None);
                r.visitor = format!("p{}", i % 5);
                rows.push(r);
            }
        }
        insert(&pool, &p.id, &rows).await;
        let gate = DrainGate::default();
        let mut a = args("Signups");
        a.metric = Some("signup".into());
        let out = explain_change(&pool, p.clone(), &a, &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(out.contains("\"signup\" events"), "{out}");
        assert!(
            out.contains("Last 7 complete days 28 vs the 7 before 70 (-60%)"),
            "{out}"
        );
        a.metric = Some("Signup".into());
        let out = explain_change(&pool, p.clone(), &a, &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(
            out.contains("names match exactly") && out.contains("names present: signup"),
            "{out}"
        );
        a.metric = Some("visitors".into());
        let out = explain_change(&pool, p, &a, &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(
            out.contains("human visitors per day") && out.contains("12-16 5"),
            "{out}"
        );
        assert!(
            out.contains("too little data to call it"),
            "visitors have no history: {out}"
        );
    }

    #[tokio::test]
    async fn zero_event_days_name_the_newest_event_time() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "12:00:00");
        let p = project(&pool, "Quiet", Some(recent(now))).await;
        // Traffic stops after 12-10; the pull says it is caught up.
        insert(
            &pool,
            &p.id,
            &planted(date("2026-10-08"), 64, date("2027-01-01"), 100),
        )
        .await;
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, None)).await;
        assert!(
            out.contains(
                "had no events, so the collector may have been down (newest event 2026-12-10"
            ),
            "{out}"
        );
    }

    #[test]
    fn sources_are_grouped_the_way_an_owner_would_say_them() {
        let own = Some("example-shop.test");
        let g =
            |r: Option<&str>, s: Option<&str>, m: Option<&str>| GROUPS[source_group(r, s, m, own)];
        assert_eq!(
            g(Some("https://www.google.co.uk/"), None, None),
            "search engines"
        );
        assert_eq!(
            g(Some("https://gemini.google.com/app"), None, None),
            "AI assistants"
        );
        assert_eq!(
            g(Some("https://chatgpt.com/"), Some("chatgpt.com"), None),
            "AI assistants"
        );
        assert_eq!(g(None, None, None), "direct");
        assert_eq!(
            g(Some("https://example-shop.test/plans"), None, None),
            "direct"
        );
        assert_eq!(
            g(Some("https://l.facebook.com/l.php"), None, None),
            "social"
        );
        assert_eq!(
            g(Some("https://news.ycombinator.com/item?id=1"), None, None),
            "social"
        );
        assert_eq!(
            g(Some("https://some-blog.test/post"), None, None),
            "other sites"
        );
        assert_eq!(
            g(
                Some("https://www.google.com/"),
                Some("spring"),
                Some("email")
            ),
            "campaigns"
        );
        assert_eq!(g(None, Some("newsletter"), None), "campaigns");
    }

    #[tokio::test]
    async fn the_scan_uses_the_human_index_range() {
        let pool = test_pool().await;
        let scan_plan = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {SCAN_SQL}"
        )))
        .bind("p")
        .bind("2026-01-01")
        .bind("2026-02-01")
        .bind("pageview")
        .fetch_all(&pool)
        .await
        .unwrap()
        .iter()
        .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
        .collect::<Vec<_>>();
        assert!(
            scan_plan
                .iter()
                .any(|d| d.contains("idx_analytics_events_project_bot_time")),
            "{scan_plan:?}"
        );
        let daily_plan = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {DAILY_SQL}"
        )))
        .bind("p")
        .bind("2026-01-01")
        .bind("2026-02-01")
        .bind("-14400 seconds")
        .bind("pageview")
        .fetch_all(&pool)
        .await
        .unwrap()
        .iter()
        .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
        .collect::<Vec<_>>();
        assert!(
            daily_plan
                .iter()
                .any(|d| d.contains("idx_analytics_events_project_bot_time")),
            "{daily_plan:?}"
        );
        let bot_plan = sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {BOT_SQL}")))
            .bind("p")
            .bind("2026-01-01")
            .bind("2026-02-01")
            .bind("-14400 seconds")
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
            .collect::<Vec<_>>();
        assert!(
            bot_plan
                .iter()
                .any(|d| d.contains("COVERING INDEX idx_analytics_events_project_bot_time")),
            "{bot_plan:?}"
        );
    }

    #[tokio::test]
    async fn volatile_large_unflagged_change_renders_not_a_clear_change_end_to_end() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "14:00:00");
        let p = project(
            &pool,
            "Volatile",
            Some(Meta {
                last_drain: Some(now),
                ids: Some((0, 0)),
                error: None,
            }),
        )
        .await;
        // Ten weeks of volatile +-30% weekly totals, ending on a -27% week.
        let weeks = [105, 140, 84, 133, 70, 140, 77, 133, 105, 77];
        let mut tx = pool.begin().await.unwrap();
        let first_day = date("2026-12-16") - ChronoDuration::days(69);
        for (w, total) in weeks.iter().enumerate() {
            let per_day = total / 7;
            for d in 0..7 {
                let day = first_day + ChronoDuration::days((w * 7 + d) as i64);
                for k in 0..per_day {
                    let ts = format!("{}T12:{:02}:00Z", day.format("%Y-%m-%d"), k % 60);
                    sqlx::query(
                        "INSERT INTO analytics_events \
                         (project_id, kind, path, visitor_hash, is_bot, created_at) \
                         VALUES (?1, 'pageview', '/', ?2, 0, ?3)",
                    )
                    .bind(&p.id)
                    .bind(format!("v{w}_{d}_{k}"))
                    .bind(&ts)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                }
            }
        }
        tx.commit().await.unwrap();
        let gate = DrainGate::default();
        let out = ask(&pool, &p, &ctx_with(now, &gate, None)).await;
        assert!(
            out.contains("isn't a clear change yet; check again next week."),
            "{out}"
        );
        assert!(
            !out.contains("within normal variation") && !out.contains("steady"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn non_utc_offsets_and_space_timestamps_agree_across_daily_today_and_newest() {
        let pool = test_pool().await;
        let p = project(&pool, "Zones", None).await;
        let tz = FixedOffset::west_opt(4 * 3600).unwrap();
        // Mix of Z, +14:00, -12:00, -04:00, fractional seconds, legacy
        // space-separated naive UTC, AND a corrupt string sorting above '2':
        // - 2026-12-16T01:30:00Z          => 2026-12-15 21:30 local
        // - 2026-12-15T22:30:00-04:00     => 2026-12-15 22:30 local (12-16 02:30Z)
        // - 2026-12-15 22:30:00.250       => 2026-12-15 18:30 local (12-15 22:30Z)
        // - 2026-12-17T22:00:00+14:00     => 2026-12-17 04:00 local (12-17 08:00Z)
        // - 2026-12-16T21:00:00.750-12:00 => 2026-12-17 05:00 local (12-17 09:00:00.750Z — true newest)
        // - not-a-timestamp               => corrupt; must not poison newest_event or crash day_counts
        for (i, ts) in [
            "2026-12-16T01:30:00Z",
            "2026-12-15T22:30:00-04:00",
            "2026-12-15 22:30:00.250",
            "2026-12-17T22:00:00+14:00",
            "2026-12-16T21:00:00.750-12:00",
            "not-a-timestamp",
        ]
        .iter()
        .enumerate()
        {
            sqlx::query(
                "INSERT INTO analytics_events \
                 (project_id, kind, path, visitor_hash, is_bot, created_at) \
                 VALUES (?1, 'pageview', '/', ?2, 0, ?3)",
            )
            .bind(&p.id)
            .bind(format!("v{i}"))
            .bind(ts)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            newest_event(&pool, &p.id).await,
            Some(
                DateTime::parse_from_rfc3339("2026-12-17T09:00:00.750Z")
                    .unwrap()
                    .with_timezone(&Utc)
            ),
            "true newest survives +14/-12 offsets, fractional seconds, and a corrupt row"
        );
        let lo = local_midnight_utc(date("2026-12-15"), tz);
        let hi = local_midnight_utc(date("2026-12-18"), tz);
        let counts = day_counts(
            &pool,
            DAILY_SQL,
            &p.id,
            lo,
            hi,
            date("2026-12-15"),
            3,
            tz,
            "pageview",
            None,
        )
        .await
        .unwrap();
        assert_eq!(counts, vec![3, 0, 2]);
        let rows = fetch_rows(&pool, &p.id, &Metric::Pageviews, lo, hi)
            .await
            .unwrap();
        let agg = aggregate(rows, date("2026-12-15"), tz, false, None);
        assert_eq!(&agg.total[..3], counts.as_slice());
        let between = count_between(
            &pool,
            &p.id,
            &Metric::Pageviews,
            at("2026-12-17", "08:00:00"),
            DateTime::parse_from_rfc3339("2026-12-17T09:00:00.750Z")
                .unwrap()
                .with_timezone(&Utc),
        )
        .await;
        assert_eq!(between, Some(2));
    }

    #[tokio::test]
    async fn run_with_permit_waits_times_out_and_holds_permit_until_blocking_work_exits() {
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let held = Arc::clone(&permits).acquire_owned().await.unwrap();
        // Waiting succeeds once the permit is released within the budget.
        let p2 = Arc::clone(&permits);
        let waiter = tokio::spawn(async move {
            run_with_permit(p2, Duration::from_secs(2), |_permit| async {
                Ok::<_, String>(42)
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        drop(held);
        assert_eq!(waiter.await.unwrap().unwrap(), 42);

        // Waiting times out cleanly when permits remain held.
        let held2 = Arc::clone(&permits).acquire_owned().await.unwrap();
        let err = run_with_permit(
            Arc::clone(&permits),
            Duration::from_millis(40),
            |_permit| async { Ok::<_, String>(1) },
        )
        .await
        .unwrap_err();
        assert!(err.contains("too busy"), "{err}");
        drop(held2);

        // On timeout while inside `spawn_blocking`, the permit stays held until
        // the blocking thread finishes (not released early on async abort).
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let err = run_with_permit(
            Arc::clone(&permits),
            Duration::from_millis(50),
            move |permit| async move {
                let blocking_permit = Arc::clone(&permit);
                tokio::task::spawn_blocking(move || {
                    let _hold = blocking_permit;
                    let _ = started_tx.send(());
                    let _ = release_rx.recv();
                })
                .await
                .map_err(|e| e.to_string())?;
                Ok::<_, String>(1)
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("too busy"), "{err}");
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        // Give the aborted async wrapper a moment to run: permit must STILL be held.
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(permits.available_permits(), 0);
        // Unblock the blocking thread: now the permit returns.
        let _ = release_tx.send(());
        let regained =
            tokio::time::timeout(Duration::from_secs(1), Arc::clone(&permits).acquire_owned())
                .await;
        assert!(
            regained.is_ok(),
            "permit must return once blocking work exits"
        );
    }

    #[test]
    fn the_tool_is_registered_and_open_to_voice() {
        use crate::agents::platform_extensions::app_perception::AppPerceptionClient;
        let tool = AppPerceptionClient::explain_change_tool();
        assert_eq!(tool.name.as_ref(), "analytics_explain_change");
        let ann = tool.annotations.expect("annotated");
        assert_eq!(ann.read_only_hint, Some(true));
        assert_eq!(ann.open_world_hint, Some(true));
        assert!(AppPerceptionClient::get_tools()
            .iter()
            .any(|t| t.name.as_ref() == "analytics_explain_change"));
        assert!(crate::events::voice_origin::voice_slim_tool_allowed(
            "analytics_explain_change"
        ));
        assert!(crate::events::voice_origin::voice_slim_tool_allowed(
            "app_perception__analytics_explain_change"
        ));
        assert!(crate::agents::tool_tiering::DEFAULT_TEXT_CHAT_TOOLS
            .contains(&"analytics_explain_change"));
    }

    /// 2 M rows shaped like the biggest real project: ~45 K events a day for
    /// 45 days, 30 % bots, ~15 K human pageviews and the rest other kinds.
    /// Run: `cargo test -p permagent --lib timing_on_two_million_rows -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "builds a 2 M row database; run on demand"]
    async fn timing_on_two_million_rows() {
        let dir = tempfile::tempdir().unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(dir.path().join("bench.db"))
                    .create_if_missing(true)
                    .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                    .synchronous(sqlx::sqlite::SqliteSynchronous::Off),
            )
            .await
            .unwrap();
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        let now = at("2026-12-17", "14:05:00");
        let p = project(&pool, "Big Site", Some(recent(now))).await;
        let t0 = Instant::now();
        let mut tx = pool.begin().await.unwrap();
        let mut total = 0u64;
        let mut seed = 12345u64;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        let first = date("2026-11-03");
        for d in 0..45 {
            let day = first + ChronoDuration::days(d);
            for i in 0..45_000usize {
                let r = next() % 100;
                let (bot, kind, path, referrer) = if r < 30 {
                    (1, "event", "/bot".to_string(), None)
                } else if r < 45 {
                    (
                        0,
                        "pageview",
                        format!("/events/{}", next() % 400),
                        Some("https://www.google.com/"),
                    )
                } else if r < 70 {
                    (0, "event", format!("/plans/{}", next() % 20), None)
                } else {
                    (
                        0,
                        "event",
                        format!("/category/{}", next() % 100),
                        Some("https://t.co/x"),
                    )
                };
                let secs = i * 86_400 / 45_000;
                let ts = format!(
                    "{day}T{:02}:{:02}:{:02}Z",
                    secs / 3600,
                    secs / 60 % 60,
                    secs % 60
                );
                sqlx::query("INSERT INTO analytics_events (project_id, kind, path, referrer, visitor_hash, created_at, is_bot, country, session_id, source_event_id) VALUES (?1,?2,?3,?4,?5,?6,?7,'US',?8,?9)")
                    .bind(&p.id).bind(kind).bind(path).bind(referrer)
                    .bind(format!("v{}", next() % 50_000)).bind(ts).bind(bot as i64)
                    .bind(format!("s{}", next() % 90_000)).bind(total.to_string())
                    .execute(&mut *tx).await.unwrap();
                total += 1;
            }
        }
        tx.commit().await.unwrap();
        println!("built {total} rows in {:?}", t0.elapsed());
        let gate = DrainGate::default();
        for run in 0..3 {
            let started = Instant::now();
            let out = ask(&pool, &p, &ctx_with(now, &gate, None)).await;
            println!("run {run}: {:?}, {} bytes", started.elapsed(), out.len());
            if run == 0 {
                println!("{out}");
            }
        }
    }
}
