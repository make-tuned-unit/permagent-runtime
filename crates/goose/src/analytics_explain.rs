//! "How is traffic, and why did it change?" from the local analytics store.
//!
//! One read-only call that does what an analyst would do by hand: find the day
//! the level of human traffic shifted, compare the days before and after, and
//! say which source, site section, country and page carried the change. The
//! answer is plain compact text (about 1.5 KB) so it works in chat and aloud.
//!
//! Cost shape. Human rows are read through the `(project_id, is_bot,
//! created_at)` index range once, for the last 35 days, and aggregated in Rust
//! (a scan per breakdown would multiply the table lookups that reading `kind`
//! needs). Bots are counted separately from the index alone. Both reads take
//! the shared analytics read permit, so this never starves the Grow panel.
//!
//! Freshness. Data arrives by a once-a-day drain (see the daemon's
//! `analytics_drain`), which keeps the site's own database awake only when
//! asked. So when the stored data is older than 15 minutes this asks the
//! daemon for one pull first, waits up to 20 s, and answers from what is
//! stored if the pull fails. A project is never pulled more than once per five
//! minutes by this tool. The goose crate cannot reach the daemon directly, so
//! the pull goes through [`AnalyticsDrainService`], registered at start-up.
//!
//! Output carries counts only: no visitor hashes, IPs, referrer URLs or rows.

use crate::app_views::analytics_read_permits;
use crate::projects::{self, Project};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Timelike, Utc};
use futures::TryStreamExt;
use schemars::JsonSchema;
use serde::Deserialize;
use sqlx::{Pool, Row, Sqlite};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Stored data older than this is refreshed before answering.
pub const STALE_AFTER: ChronoDuration = ChronoDuration::minutes(15);
/// How long one tool call waits for a pull.
pub const DRAIN_WAIT: Duration = Duration::from_secs(20);
/// At most one tool-triggered pull per project in this window.
pub const DRAIN_COOLDOWN: Duration = Duration::from_secs(5 * 60);
/// Most text the answer may hold.
pub const MAX_OUTPUT_BYTES: usize = 1500;
/// Longest the reads may take, the wait for a permit included.
const READ_LIMIT: Duration = Duration::from_secs(30);

/// Days the change point is searched over, and days of history kept before
/// them so the earliest candidates still have a full comparison week.
const DETECT_DAYS: i64 = 28;
const BEFORE_DAYS: i64 = 7;
const SCAN_DAYS: i64 = DETECT_DAYS + BEFORE_DAYS;
/// Longest explicit period or span the tool will scan.
const MAX_SPAN_DAYS: i64 = 120;
/// Distinct pages tracked; the rest fold into "(other pages)".
const MAX_PAGE_KEYS: usize = 20_000;

// ── The daemon hook ─────────────────────────────────────────────────────────

/// The one daemon capability this tool needs: pull a project's relay now.
/// `Ok(None)` means there is nothing to pull (no relay configured).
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
    /// True when `project_id` may be pulled at `now`; records the attempt.
    /// The attempt is stamped when it starts, so a pull that times out (and
    /// keeps running in the background) still holds the cooldown.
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
    /// What to count: "pageviews" (default; human visitors only, bots excluded),
    /// "visitors" (distinct people per day), or the exact name of a tracked
    /// event such as "signup".
    #[serde(default)]
    pub metric: Option<String>,
    /// Optional explicit comparison, as UTC dates YYYY-MM-DD, both ends
    /// inclusive. Give all four or none. With none, the change day is detected
    /// from the last 28 days.
    #[serde(default)]
    pub before_start: Option<String>,
    #[serde(default)]
    pub before_end: Option<String>,
    #[serde(default)]
    pub after_start: Option<String>,
    #[serde(default)]
    pub after_end: Option<String>,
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
            Metric::Visitors => "human visitors".to_string(),
            Metric::Event(name) => format!("\"{}\" events", clean(name, 40)),
        }
    }
}

// ── Time and freshness ──────────────────────────────────────────────────────

/// Everything the tool needs from the outside world, so tests can pin it.
pub struct ExplainContext<'a> {
    pub now: DateTime<Utc>,
    pub instant: Instant,
    pub service: Option<Arc<dyn AnalyticsDrainService>>,
    pub gate: &'a DrainGate,
    pub drain_wait: Duration,
}

#[derive(Debug, Clone, PartialEq)]
enum Freshness {
    /// The last pull was recent enough; nothing was asked.
    Recent,
    /// This call pulled and it worked.
    Pulled,
    /// No relay is configured, so there is nothing to refresh.
    NoRelay,
    /// A pull by this tool already ran in the last five minutes.
    CoolingDown,
    /// No daemon service here (a headless process).
    Unavailable,
    Failed,
    TimedOut,
}

fn drain_cfg(project: &Project) -> Option<&serde_json::Value> {
    project.metadata_json.get("first_party_analytics")
}

fn has_relay(project: &Project) -> bool {
    drain_cfg(project)
        .and_then(|c| c.get("drain_url").or_else(|| c.get("drainUrl")))
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
}

fn last_drain_at(project: &Project) -> Option<DateTime<Utc>> {
    let raw = drain_cfg(project)?
        .get("last_drain_at")
        .or_else(|| drain_cfg(project)?.get("lastDrainAt"))?
        .as_str()?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Pull first when the last pull is stale. Returns the project as it is after
/// the attempt (the pull rewrites its drain state) and what happened.
async fn refresh(
    pool: &Pool<Sqlite>,
    project: Project,
    ctx: &ExplainContext<'_>,
) -> (Project, Freshness) {
    if !has_relay(&project) {
        return (project, Freshness::NoRelay);
    }
    let fresh_enough = last_drain_at(&project).is_some_and(|t| ctx.now - t <= STALE_AFTER);
    if fresh_enough {
        return (project, Freshness::Recent);
    }
    let Some(service) = ctx.service.clone() else {
        return (project, Freshness::Unavailable);
    };
    if !ctx.gate.claim(&project.id, ctx.instant) {
        return (project, Freshness::CoolingDown);
    }
    // Run it detached: when the wait runs out the pull carries on and still
    // saves its cursor, instead of being dropped half-way and redone.
    let handle = {
        let pool = pool.clone();
        let project = project.clone();
        tokio::spawn(async move { service.drain(pool, project).await })
    };
    let outcome = match tokio::time::timeout(ctx.drain_wait, handle).await {
        Ok(Ok(Ok(_))) => Freshness::Pulled,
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

/// Visitor-controlled text made safe to print: no control characters, bounded.
fn clean(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if out.chars().count() >= max {
            out.push('~');
            break;
        }
        out.push(if c.is_control() { ' ' } else { c });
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
    let section = match p[1..].split('/').next() {
        Some(seg) if !seg.is_empty() => format!("/{}", seg.to_ascii_lowercase()),
        _ => "/".to_string(),
    };
    (clean(&p, 48), clean(&section, 24))
}

// ── The scan ────────────────────────────────────────────────────────────────

const DIM_SOURCE: usize = 0;
const DIM_SECTION: usize = 1;
const DIM_COUNTRY: usize = 2;
const DIM_PAGE: usize = 3;
const DIM_NAMES: [&str; 4] = ["Source", "Section", "Country", "Pages"];

/// Human rows of one kind in a time range. The `is_bot = 0` equality plus the
/// range is what the `(project_id, is_bot, created_at)` index serves; `kind`
/// is filtered after it. A test pins the plan.
const SCAN_SQL: &str =
    "SELECT created_at, path, referrer, utm_source, utm_medium, country, visitor_hash \
     FROM analytics_events \
     WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
       AND kind = ?4";
const SCAN_SQL_NAMED: &str =
    "SELECT created_at, path, referrer, utm_source, utm_medium, country, visitor_hash \
     FROM analytics_events \
     WHERE project_id = ?1 AND is_bot = 0 AND created_at >= ?2 AND created_at < ?3 \
       AND kind = ?4 AND name = ?5 COLLATE NOCASE";

struct Scan {
    start: NaiveDate,
    days: usize,
    total: Vec<u32>,
    dims: [HashMap<String, Vec<u32>>; 4],
    bots: Vec<u32>,
    rows: u64,
}

fn iso_start(d: NaiveDate) -> String {
    format!("{}T00:00:00", d.format("%Y-%m-%d"))
}

fn visitor_key(dim: usize, key: &str, day: usize, visitor: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (dim, key, day, visitor).hash(&mut h);
    h.finish()
}

fn metric_sql(metric: &Metric) -> (&'static str, Option<&str>) {
    match metric {
        Metric::Pageviews | Metric::Visitors => ("pageview", None),
        Metric::Event(name) => ("event", Some(name.as_str())),
    }
}

/// Human rows for `[start, start + days)` and bot events per day, one pass each.
async fn scan(
    pool: &Pool<Sqlite>,
    project: &Project,
    metric: &Metric,
    start: NaiveDate,
    days: usize,
) -> Result<Scan, String> {
    let end = start + ChronoDuration::days(days as i64);
    let (lo, hi) = (iso_start(start), iso_start(end));
    let (kind, name) = metric_sql(metric);
    let own = own_host(project);
    let mut out = Scan {
        start,
        days,
        total: vec![0; days],
        dims: Default::default(),
        bots: vec![0; days],
        rows: 0,
    };
    let sql = if name.is_some() {
        SCAN_SQL_NAMED
    } else {
        SCAN_SQL
    };
    let mut q = sqlx::query(sql)
        .bind(&project.id)
        .bind(&lo)
        .bind(&hi)
        .bind(kind);
    if let Some(n) = name {
        q = q.bind(n);
    }
    let distinct = *metric == Metric::Visitors;
    let mut seen: HashSet<u64> = HashSet::new();
    let mut last_day: (String, usize) = (String::new(), 0);
    let mut rows = q.fetch(pool);
    while let Some(row) = rows.try_next().await.map_err(|e| e.to_string())? {
        let created: String = row.try_get(0).map_err(|e| e.to_string())?;
        let Some(prefix) = created.get(..10) else {
            continue;
        };
        let day = if last_day.0 == prefix {
            last_day.1
        } else {
            let Ok(d) = NaiveDate::parse_from_str(prefix, "%Y-%m-%d") else {
                continue;
            };
            let idx = (d - start).num_days();
            if idx < 0 || idx as usize >= days {
                continue;
            }
            last_day = (prefix.to_string(), idx as usize);
            idx as usize
        };
        let path: Option<String> = row.try_get(1).ok();
        let referrer: Option<String> = row.try_get(2).ok().flatten();
        let utm_source: Option<String> = row.try_get(3).ok().flatten();
        let utm_medium: Option<String> = row.try_get(4).ok().flatten();
        let country: Option<String> = row.try_get(5).ok().flatten();
        let visitor: Option<String> = row.try_get(6).ok().flatten();
        let visitor = visitor.unwrap_or_default();
        out.rows += 1;

        let (page, section) = path_and_section(path.as_deref().unwrap_or("/"));
        let group = GROUPS[source_group(
            referrer.as_deref(),
            utm_source.as_deref(),
            utm_medium.as_deref(),
            own.as_deref(),
        )]
        .to_string();
        let country = country
            .map(|c| clean(&c, 3).to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| "unknown".to_string());

        let counted = |dim: usize, key: &str, seen: &mut HashSet<u64>| -> bool {
            !distinct || (!visitor.is_empty() && seen.insert(visitor_key(dim, key, day, &visitor)))
        };
        if counted(4, "", &mut seen) {
            out.total[day] += 1;
        }
        for (dim, key) in [
            (DIM_SOURCE, group),
            (DIM_SECTION, section),
            (DIM_COUNTRY, country),
            (DIM_PAGE, page),
        ] {
            if !counted(dim, &key, &mut seen) {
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
    drop(rows);

    // Bots: every kind, straight off the covering index.
    let bot_rows = sqlx::query(
        "SELECT substr(created_at, 1, 10), COUNT(*) FROM analytics_events \
         WHERE project_id = ?1 AND is_bot = 1 AND created_at >= ?2 AND created_at < ?3 \
         GROUP BY 1",
    )
    .bind(&project.id)
    .bind(&lo)
    .bind(&hi)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    for row in bot_rows {
        let d: String = row.try_get(0).map_err(|e| e.to_string())?;
        let n: i64 = row.try_get(1).map_err(|e| e.to_string())?;
        if let Ok(d) = NaiveDate::parse_from_str(&d, "%Y-%m-%d") {
            let idx = (d - start).num_days();
            if (0..days as i64).contains(&idx) {
                out.bots[idx as usize] = n.max(0) as u32;
            }
        }
    }
    Ok(out)
}

/// What the partial day holds so far, for the pace line.
async fn partial_count(
    pool: &Pool<Sqlite>,
    project: &Project,
    metric: &Metric,
    day: NaiveDate,
) -> Option<i64> {
    let (kind, name) = metric_sql(metric);
    let distinct = *metric == Metric::Visitors;
    let select = if distinct {
        "COUNT(DISTINCT visitor_hash)"
    } else {
        "COUNT(*)"
    };
    let sql = format!(
        "SELECT {select} FROM analytics_events WHERE project_id = ?1 AND is_bot = 0 \
         AND created_at >= ?2 AND created_at < ?3 AND kind = ?4{}",
        if name.is_some() {
            " AND name = ?5 COLLATE NOCASE"
        } else {
            ""
        }
    );
    let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
        .bind(&project.id)
        .bind(iso_start(day))
        .bind(iso_start(day + ChronoDuration::days(1)))
        .bind(kind);
    if let Some(n) = name {
        q = q.bind(n);
    }
    q.fetch_one(pool).await.ok()
}

/// Newest stored human event time.
async fn data_through(pool: &Pool<Sqlite>, project_id: &str) -> Option<DateTime<Utc>> {
    let raw: Option<String> = sqlx::query_scalar(
        "SELECT MAX(created_at) FROM analytics_events WHERE project_id = ?1 AND is_bot = 0",
    )
    .bind(project_id)
    .fetch_one(pool)
    .await
    .ok()
    .flatten();
    DateTime::parse_from_rfc3339(&raw?)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

// ── Change detection ────────────────────────────────────────────────────────

/// Index of the first "after" day that best splits `vals` into two flat
/// levels (least squared error), with at least `min_before` days before and
/// `min_after` after it.
pub fn detect_change_point(vals: &[f64], min_before: usize, min_after: usize) -> Option<usize> {
    let n = vals.len();
    if n < min_before + min_after {
        return None;
    }
    let sse = |s: &[f64]| -> f64 {
        let m = s.iter().sum::<f64>() / s.len() as f64;
        s.iter().map(|v| (v - m) * (v - m)).sum()
    };
    (min_before..=n - min_after)
        .map(|k| (k, sse(&vals[..k]) + sse(&vals[k..])))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(k, _)| k)
}

fn mean(s: &[f64]) -> f64 {
    if s.is_empty() {
        0.0
    } else {
        s.iter().sum::<f64>() / s.len() as f64
    }
}

fn std_dev(s: &[f64]) -> f64 {
    let m = mean(s);
    (s.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / s.len().max(1) as f64).sqrt()
}

/// A shift counts only when it clears both 10 % of the old level and 1.5
/// standard deviations of the week before it; otherwise it is ordinary noise.
fn is_clear_shift(before: &[f64], after: &[f64]) -> bool {
    let (b, a) = (mean(before), mean(after));
    let delta = (a - b).abs();
    b > 0.0 && delta >= 0.10 * b && delta >= 1.5 * std_dev(before)
}

// ── Report ──────────────────────────────────────────────────────────────────

struct Mover {
    key: String,
    before: f64,
    after: f64,
}

struct Report {
    project_name: String,
    metric: String,
    /// Complete days, oldest first, ending the day before the partial one.
    series_start: NaiveDate,
    series: Vec<u32>,
    change_day: Option<NaiveDate>,
    explicit: bool,
    steady: bool,
    before_days: usize,
    after_days: usize,
    before_avg: f64,
    after_avg: f64,
    movers: [Vec<Mover>; 4],
    bot_before: f64,
    bot_after: f64,
    partial: Option<(NaiveDate, f64, i64)>,
    through: Option<DateTime<Utc>>,
    freshness: Freshness,
    age: Option<ChronoDuration>,
    caveats: Vec<String>,
    as_of: DateTime<Utc>,
}

fn avg_range(v: &[u32], r: &std::ops::Range<usize>) -> f64 {
    if r.is_empty() {
        return 0.0;
    }
    v[r.clone()].iter().map(|x| *x as f64).sum::<f64>() / r.len() as f64
}

fn movers_for(
    map: &HashMap<String, Vec<u32>>,
    before: &std::ops::Range<usize>,
    after: &std::ops::Range<usize>,
    keep: usize,
) -> Vec<Mover> {
    let mut all: Vec<Mover> = map
        .iter()
        .map(|(k, v)| Mover {
            key: k.clone(),
            before: avg_range(v, before),
            after: avg_range(v, after),
        })
        .filter(|m| m.before > 0.0 || m.after > 0.0)
        .collect();
    all.sort_by(|a, b| {
        (b.after - b.before)
            .abs()
            .total_cmp(&(a.after - a.before).abs())
            .then_with(|| a.key.cmp(&b.key))
    });
    all.truncate(keep);
    all
}

fn parse_date(label: &str, raw: &Option<String>) -> Result<NaiveDate, String> {
    let raw = raw.as_deref().ok_or(
        "Give all four period dates (before_start, before_end, after_start, after_end) or none.",
    )?;
    NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .map_err(|_| format!("{label} must be a date like 2026-12-01 (UTC)."))
}

/// Answer for one project. `project_ref` has already been resolved to `project`.
pub async fn explain_change(
    pool: &Pool<Sqlite>,
    project: Project,
    args: &ExplainChangeArgs,
    ctx: &ExplainContext<'_>,
) -> Result<String, String> {
    let metric = Metric::parse(args.metric.as_deref());
    let explicit = [
        &args.before_start,
        &args.before_end,
        &args.after_start,
        &args.after_end,
    ]
    .iter()
    .any(|v| v.is_some());
    let periods = if explicit {
        let p = (
            parse_date("before_start", &args.before_start)?,
            parse_date("before_end", &args.before_end)?,
            parse_date("after_start", &args.after_start)?,
            parse_date("after_end", &args.after_end)?,
        );
        if p.0 > p.1 || p.2 > p.3 {
            return Err("A period's start must not be after its end.".into());
        }
        if (p.1 - p.0).num_days() >= MAX_SPAN_DAYS || (p.3 - p.2).num_days() >= MAX_SPAN_DAYS {
            return Err(format!(
                "Each period may span at most {MAX_SPAN_DAYS} days."
            ));
        }
        Some(p)
    } else {
        None
    };

    let (project, freshness) = refresh(pool, project, ctx).await;

    // Everything that reads the events table shares one permit with the Grow panel.
    let work = async {
        let _permit = analytics_read_permits()
            .acquire()
            .await
            .map_err(|e| e.to_string())?;
        build_report(pool, &project, &metric, periods, freshness, ctx).await
    };
    let report = match tokio::time::timeout(READ_LIMIT, work).await {
        Ok(r) => r?,
        Err(_) => {
            return Err("The analytics store was too busy to answer; try again shortly.".into())
        }
    };
    Ok(render(&report))
}

async fn build_report(
    pool: &Pool<Sqlite>,
    project: &Project,
    metric: &Metric,
    periods: Option<(NaiveDate, NaiveDate, NaiveDate, NaiveDate)>,
    freshness: Freshness,
    ctx: &ExplainContext<'_>,
) -> Result<Report, String> {
    let through = data_through(pool, &project.id).await;
    let drained = last_drain_at(project);
    // Events up to this moment are all in the store (the pull saw everything
    // the relay held when it ran), so it is the honest end of the data.
    let covered = [through, drained]
        .into_iter()
        .flatten()
        .max()
        .map(|t| t.min(ctx.now));
    let mut caveats: Vec<String> = Vec::new();
    let Some(covered) = covered else {
        return Ok(empty_report(
            project,
            metric,
            freshness,
            "no human traffic is stored for this project yet",
        ));
    };
    let partial_day = covered.date_naive();
    let last_complete = partial_day - ChronoDuration::days(1);

    // The span to read.
    let (scan_start, scan_end) = match periods {
        Some((bs, be, as_, ae)) => (bs.min(as_), be.max(ae).min(last_complete)),
        None => (
            last_complete - ChronoDuration::days(SCAN_DAYS - 1),
            last_complete,
        ),
    };
    if (scan_end - scan_start).num_days() >= 150 {
        return Err(
            "Those two periods are too far apart; keep them within 150 days of each other.".into(),
        );
    }
    if scan_end < scan_start {
        return Ok(empty_report(
            project,
            metric,
            freshness,
            "no complete day of data in the requested periods",
        ));
    }
    let days = ((scan_end - scan_start).num_days() + 1) as usize;
    let data = scan(pool, project, metric, scan_start, days).await?;
    let partial_total = partial_count(pool, project, metric, partial_day).await;

    let idx = |d: NaiveDate| ((d - scan_start).num_days()).clamp(0, days as i64 - 1) as usize;
    let totals: Vec<f64> = data.total.iter().map(|v| *v as f64).collect();

    let (before, after, change_day, steady) = if let Some((bs, be, as_, ae)) = periods {
        if ae > last_complete {
            caveats.push(format!(
                "the after period was cut at {} (the last complete day)",
                last_complete.format("%Y-%m-%d")
            ));
        }
        let ae = ae.min(last_complete);
        if as_ > ae {
            return Err(format!(
                "The after period starts after the last complete day of data ({}).",
                last_complete.format("%Y-%m-%d")
            ));
        }
        (
            idx(bs)..idx(be) + 1,
            idx(as_)..idx(ae) + 1,
            Some(as_),
            false,
        )
    } else {
        // Days before the first recorded one are "no collector yet", not a
        // drop from zero, so the search starts at the first day with data.
        let off = (SCAN_DAYS - DETECT_DAYS) as usize;
        let first = totals.iter().position(|v| *v > 0.0).unwrap_or(0);
        let off = off.max(first).min(totals.len());
        let cp = detect_change_point(&totals[off..], 3, 2).map(|k| k + off);
        match cp {
            Some(k) => {
                let b0 = k.saturating_sub(BEFORE_DAYS as usize).max(first);
                let (b, a) = (&totals[b0..k], &totals[k..]);
                if is_clear_shift(b, a) {
                    (
                        b0..k,
                        k..totals.len(),
                        Some(scan_start + ChronoDuration::days(k as i64)),
                        false,
                    )
                } else {
                    // No step: compare the latest week with the one before it.
                    let n = totals.len();
                    (n - 14..n - 7, n - 7..n, None, true)
                }
            }
            None => {
                let n = totals.len();
                if n >= 14 {
                    (n - 14..n - 7, n - 7..n, None, true)
                } else {
                    (0..n / 2, n / 2..n, None, true)
                }
            }
        }
    };

    let before_avg = avg_range(&data.total, &before);
    let after_avg = avg_range(&data.total, &after);
    let movers = [
        movers_for(&data.dims[DIM_SOURCE], &before, &after, 4),
        movers_for(&data.dims[DIM_SECTION], &before, &after, 4),
        movers_for(&data.dims[DIM_COUNTRY], &before, &after, 4),
        movers_for(&data.dims[DIM_PAGE], &before, &after, 4),
    ];

    // Series: the last 28 complete days (or the whole explicit span).
    let shown = (DETECT_DAYS as usize).min(days);
    let series_start = scan_start + ChronoDuration::days((days - shown) as i64);
    let series = data.total[days - shown..].to_vec();

    // Honest caveats.
    let observed_days = data.total.iter().filter(|v| **v > 0).count();
    if observed_days < 14 && periods.is_none() {
        caveats.push(format!(
            "only {observed_days} days of data are stored, so this is a rough read"
        ));
    }
    if before_avg < 30.0 && after_avg < 30.0 && data.rows > 0 {
        caveats.push("small numbers, so day-to-day swings are large".into());
    }
    if after.len() < 7 && !steady {
        caveats.push(format!(
            "only {} day{} since the change; weekday mix may differ",
            after.len(),
            if after.len() == 1 { "" } else { "s" }
        ));
    }
    if data.rows == 0 {
        if let Metric::Event(name) = metric {
            caveats.push(format!(
                "no human events named \"{}\" in this range; names must match exactly",
                clean(name, 40)
            ));
        }
    }
    // The partial day: scaled by hours covered, or left out when too early.
    let hours = covered.time().num_seconds_from_midnight() as f64 / 3600.0;
    let partial = match partial_total {
        Some(n) if hours >= 3.0 && n > 0 => {
            let pace = n as f64 * 24.0 / hours;
            Some((partial_day, pace, n))
        }
        _ => None,
    };
    let stale_day = partial_day < ctx.now.date_naive();
    if stale_day {
        caveats.push(format!(
            "stored data stops at {} UTC; that day and later are left out, not counted as zero",
            covered.format("%Y-%m-%d %H:%M")
        ));
    } else if partial.is_none() {
        caveats.push(if hours < 3.0 {
            "today is too early to read and is left out".to_string()
        } else {
            "today has no counts yet and is left out".to_string()
        });
    }

    let bot_before = avg_range(&data.bots, &before);
    let bot_after = avg_range(&data.bots, &after);

    Ok(Report {
        project_name: project.name.clone(),
        metric: metric.label(),
        series_start,
        series,
        change_day,
        explicit: periods.is_some(),
        steady,
        before_days: before.len(),
        after_days: after.len(),
        before_avg,
        after_avg,
        movers,
        bot_before,
        bot_after,
        partial: partial.filter(|_| !stale_day),
        through,
        freshness,
        age: drained.map(|t| ctx.now - t),
        caveats,
        as_of: ctx.now,
    })
}

fn empty_report(project: &Project, metric: &Metric, freshness: Freshness, why: &str) -> Report {
    Report {
        project_name: project.name.clone(),
        metric: metric.label(),
        series_start: Utc::now().date_naive(),
        series: Vec::new(),
        change_day: None,
        explicit: false,
        steady: true,
        before_days: 0,
        after_days: 0,
        before_avg: 0.0,
        after_avg: 0.0,
        movers: Default::default(),
        bot_before: 0.0,
        bot_after: 0.0,
        partial: None,
        through: None,
        freshness,
        age: None,
        caveats: vec![why.to_string()],
        as_of: Utc::now(),
    }
}

// ── Rendering ───────────────────────────────────────────────────────────────

fn num(v: f64) -> String {
    if v >= 10.0 || v == 0.0 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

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
    let age = r.age.map(age_text);
    let stored = || match &age {
        Some(a) => format!("stored data was last refreshed {a}"),
        None => "the age of the stored data is unknown".to_string(),
    };
    match r.freshness {
        Freshness::Pulled => "refreshed just now".into(),
        Freshness::Recent => format!("refreshed {}", age.unwrap_or_else(|| "recently".into())),
        Freshness::NoRelay => "no relay to refresh, stored events only".into(),
        Freshness::CoolingDown => {
            format!("not refreshed, asked within the last 5 min; {}", stored())
        }
        Freshness::Unavailable => format!("could not refresh here; {}", stored()),
        Freshness::Failed => format!("refresh failed; {}", stored()),
        Freshness::TimedOut => format!("refresh timed out; {}", stored()),
    }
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
    let mut out = String::new();
    let up = r.after_avg >= r.before_avg;
    let fmt_day = |d: NaiveDate| d.format("%Y-%m-%d").to_string();

    if r.series.is_empty() {
        out.push_str(&format!(
            "{}: no {} found.\n",
            clean(&r.project_name, 40),
            r.metric
        ));
    } else if r.steady {
        out.push_str(&format!(
            "{}: {} are steady, no clear step change. Last {} days {}/day vs the {} before {}/day ({}).\n",
            clean(&r.project_name, 40),
            r.metric,
            r.after_days,
            num(r.after_avg),
            r.before_days,
            num(r.before_avg),
            pct(r.before_avg, r.after_avg)
        ));
    } else {
        let when = r.change_day.map(fmt_day).unwrap_or_default();
        let verb = if up { "rose" } else { "fell" };
        let how = if r.explicit {
            format!("From {when}")
        } else {
            format!("{} started {when}", if up { "Growth" } else { "The drop" })
        };
        out.push_str(&format!(
            "{}: {} {} {}. {how}: {}/day before ({}d), {}/day after ({}d), {}/day.\n",
            clean(&r.project_name, 40),
            r.metric,
            verb,
            pct(r.before_avg, r.after_avg).trim_start_matches(['+', '-']),
            num(r.before_avg),
            r.before_days,
            num(r.after_avg),
            r.after_days,
            {
                let d = r.after_avg - r.before_avg;
                format!("{}{}", if d >= 0.0 { "+" } else { "-" }, num(d.abs()))
            },
        ));
    }

    if !r.series.is_empty() {
        let vals: Vec<String> = r.series.iter().map(|v| v.to_string()).collect();
        out.push_str(&format!(
            "Daily from {}: {}\n",
            r.series_start.format("%m-%d"),
            vals.join(" ")
        ));
        if let Some((day, pace, n)) = r.partial {
            out.push_str(&format!(
                "Today ({}) so far {n}, pace about {}/day.\n",
                day.format("%m-%d"),
                num(pace)
            ));
        }
    }

    let delta = r.after_avg - r.before_avg;
    if r.before_avg > 0.0 || r.after_avg > 0.0 {
        let dims: Vec<usize> = [
            Some(DIM_SOURCE),
            Some(DIM_SECTION),
            with_country.then_some(DIM_COUNTRY),
            with_pages.then_some(DIM_PAGE),
        ]
        .into_iter()
        .flatten()
        .collect();
        for d in dims {
            let items: Vec<String> = r.movers[d]
                .iter()
                .take(top)
                .map(|m| {
                    let share = if delta.abs() >= 1.0 {
                        format!(
                            ", {}% of change",
                            ((m.after - m.before) / delta * 100.0).round() as i64
                        )
                    } else {
                        String::new()
                    };
                    format!(
                        "{} {}->{} ({}{}{})",
                        m.key,
                        num(m.before),
                        num(m.after),
                        if m.after >= m.before { "+" } else { "-" },
                        num((m.after - m.before).abs()),
                        share
                    )
                })
                .collect();
            if !items.is_empty() {
                out.push_str(&format!("{}: {}\n", DIM_NAMES[d], items.join("; ")));
            }
        }
        if r.bot_before > 0.0 || r.bot_after > 0.0 {
            let trend = if r.bot_before <= 0.0 {
                "appeared".to_string()
            } else {
                let p = (r.bot_after - r.bot_before) / r.bot_before * 100.0;
                if p.abs() < 10.0 {
                    "steady".to_string()
                } else if p < 0.0 {
                    format!("fell {}%", p.abs().round() as i64)
                } else {
                    format!("rose {}%", p.round() as i64)
                }
            };
            out.push_str(&format!(
                "Bots (not in the numbers above): {}->{} events/day, {trend}.\n",
                num(r.bot_before),
                num(r.bot_after)
            ));
        }
    }

    let through = r
        .through
        .map(|t| format!("; newest event {}", t.format("%Y-%m-%d %H:%MZ")))
        .unwrap_or_default();
    out.push_str(&format!(
        "As of {}; {}{through}.",
        Utc::now().format("%Y-%m-%d %H:%MZ"),
        freshness_text(r)
    ));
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

    async fn project(
        pool: &Pool<Sqlite>,
        name: &str,
        relay_last: Option<DateTime<Utc>>,
    ) -> Project {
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
        if let Some(last) = relay_last {
            set_last_drain(pool, &p.id, last).await;
        }
        projects::get_project(pool, &p.id).await.unwrap().unwrap()
    }

    async fn set_last_drain(pool: &Pool<Sqlite>, id: &str, at: DateTime<Utc>) {
        let meta = serde_json::json!({"first_party_analytics": {
            "drain_url": "https://relay.example.test/drain",
            "last_drain_at": at.to_rfc3339(),
        }});
        sqlx::query("UPDATE projects SET metadata_json = ?1 WHERE id = ?2")
            .bind(meta.to_string())
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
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

    /// `days` complete days ending `last_day` (inclusive): 100 search visits to
    /// /events, 60 direct to /plans, 40 reddit to /category, plus bots; from
    /// `drop_from` the search visits fall to `search_after`.
    fn planted(first: NaiveDate, days: i64, drop_from: NaiveDate, search_after: usize) -> Vec<Row> {
        let mut rows = Vec::new();
        for d in 0..days {
            let day = first + ChronoDuration::days(d);
            let search = if day >= drop_from { search_after } else { 100 };
            let bots = if day >= drop_from { 30 } else { 50 };
            let mut n = 0usize;
            let ts = |n: &mut usize| {
                *n += 1;
                // Alternate the two stored formats and sometimes carry fractions.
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
            service,
            gate,
            drain_wait: Duration::from_millis(400),
        }
    }

    fn args(name: &str) -> ExplainChangeArgs {
        ExplainChangeArgs {
            project: name.to_string(),
            ..Default::default()
        }
    }

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    /// Stored today at 14:00, last pulled five minutes ago.
    async fn planted_world() -> (Pool<Sqlite>, Project, DateTime<Utc>) {
        let pool = test_pool().await;
        let now = at("2026-12-17", "14:05:00");
        let p = project(&pool, "Acme Shop", Some(now - ChronoDuration::minutes(5))).await;
        let mut rows = planted(date("2026-11-12"), 35, date("2026-12-03"), 33);
        // Today, a partial day at the new level: 9 hours' worth by 09:00.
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

    #[tokio::test]
    async fn a_planted_drop_names_its_source_and_section_with_exact_numbers() {
        let (pool, p, now) = planted_world().await;
        let gate = DrainGate::default();
        let out = explain_change(&pool, p, &args("Acme Shop"), &ctx_with(now, &gate, None))
            .await
            .unwrap();
        // 200/day -> 133/day from 2026-12-03, all of it search to /events.
        assert!(
            out.contains("fell 34%") || out.contains("fell 33%"),
            "{out}"
        );
        assert!(out.contains("started 2026-12-03"), "{out}");
        assert!(
            out.contains("200/day before (7d), 133/day after (14d), -67/day"),
            "{out}"
        );
        assert!(
            out.contains("Source: search engines 100->33 (-67, 100% of change)"),
            "{out}"
        );
        assert!(
            out.contains("Section: /events 100->33 (-67, 100% of change)"),
            "{out}"
        );
        assert!(out.contains("Country: US 200->133"), "{out}");
        assert!(out.contains("Pages: /events/spring 100->33"), "{out}");
        assert!(
            out.contains("Bots (not in the numbers above): 50->30 events/day, fell 40%"),
            "{out}"
        );
        assert!(out.contains("Daily from 11-19: 200 200"), "{out}");
        assert!(out.len() <= MAX_OUTPUT_BYTES, "{} bytes", out.len());
        // Counts only: nothing a visitor or a URL could identify.
        assert!(
            !out.contains("google.com") && !out.contains("reddit.com") && !out.contains("v1"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn timestamps_with_z_offsets_and_fractions_land_on_the_same_days() {
        // `planted` already mixes `...Z`, `...+00:00` and `...123Z`; every day
        // must still carry exactly its 200 human rows.
        let (pool, p, now) = planted_world().await;
        let gate = DrainGate::default();
        let out = explain_change(&pool, p, &args("Acme Shop"), &ctx_with(now, &gate, None))
            .await
            .unwrap();
        let series = out.lines().find(|l| l.starts_with("Daily from")).unwrap();
        let vals: Vec<&str> = series.split(": ").nth(1).unwrap().split(' ').collect();
        assert_eq!(vals.len(), 28);
        assert!(vals[..14].iter().all(|v| *v == "200"), "{series}");
        assert!(vals[14..].iter().all(|v| *v == "133"), "{series}");
    }

    #[tokio::test]
    async fn an_explicit_period_is_compared_as_given() {
        let (pool, p, now) = planted_world().await;
        let gate = DrainGate::default();
        let mut a = args("Acme Shop");
        a.before_start = Some("2026-11-20".into());
        a.before_end = Some("2026-11-26".into());
        a.after_start = Some("2026-12-05".into());
        a.after_end = Some("2026-12-11".into());
        let out = explain_change(&pool, p, &a, &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(out.contains("From 2026-12-05"), "{out}");
        assert!(
            out.contains("200/day before (7d), 133/day after (7d)"),
            "{out}"
        );
        assert!(out.contains("Source: search engines 100->33"), "{out}");
    }

    #[test]
    fn change_point_on_a_clean_step() {
        let mut v = vec![100.0; 15];
        v.extend(vec![60.0; 13]);
        assert_eq!(detect_change_point(&v, 3, 2), Some(15));
        assert!(is_clear_shift(&v[8..15], &v[15..]));
    }

    fn noise(i: usize) -> f64 {
        // Deterministic wobble in [-8, 8].
        let x = (i as u64)
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((x >> 33) % 17) as f64 - 8.0
    }

    #[test]
    fn change_point_on_a_noisy_series_and_noise_alone_is_not_a_change() {
        let stepped: Vec<f64> = (0..28)
            .map(|i| if i < 12 { 100.0 } else { 60.0 } + noise(i))
            .collect();
        let k = detect_change_point(&stepped, 3, 2).unwrap();
        assert!((11..=13).contains(&k), "found {k}");
        assert!(is_clear_shift(&stepped[k - 7..k], &stepped[k..]));

        let flat: Vec<f64> = (0..28).map(|i| 100.0 + noise(i + 100)).collect();
        let k = detect_change_point(&flat, 3, 2).unwrap();
        assert!(
            !is_clear_shift(&flat[k.saturating_sub(7)..k], &flat[k..]),
            "noise read as a change at {k}"
        );
    }

    #[tokio::test]
    async fn steady_traffic_says_so() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "12:00:00");
        let p = project(&pool, "Steady", Some(now - ChronoDuration::minutes(1))).await;
        let rows = planted(date("2026-11-12"), 35, date("2027-01-01"), 100);
        insert(&pool, &p.id, &rows).await;
        let gate = DrainGate::default();
        let out = explain_change(&pool, p, &args("Steady"), &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(out.contains("steady, no clear step change"), "{out}");
    }

    #[tokio::test]
    async fn today_is_scaled_by_hours_covered_and_left_out_of_the_comparison() {
        let (pool, p, now) = planted_world().await;
        // The planted today has 40 rows, the newest at 06:09; the pull at
        // 14:00 says everything up to then is in, so 14 hours are covered.
        let gate = DrainGate::default();
        let out = explain_change(&pool, p, &args("Acme Shop"), &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(out.contains("Today (12-17) so far 40, pace about"), "{out}");
        // 14.0 hours covered by the drain stamp: 40 * 24 / 14
        assert!(out.contains("pace about 69/day"), "{out}");
    }

    #[tokio::test]
    async fn early_in_the_day_the_partial_day_is_left_out_and_said() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "01:30:00");
        let p = project(&pool, "Early", Some(now - ChronoDuration::minutes(2))).await;
        insert(
            &pool,
            &p.id,
            &planted(date("2026-11-12"), 35, date("2027-01-01"), 100),
        )
        .await;
        let gate = DrainGate::default();
        let out = explain_change(&pool, p, &args("Early"), &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(
            out.contains("today is too early to read and is left out"),
            "{out}"
        );
        assert!(!out.contains("Today ("), "{out}");
    }

    #[tokio::test]
    async fn stored_data_that_stops_early_is_not_a_phantom_crash() {
        // The relay is down: data ends 2026-12-15 at 14:00, now is the 17th.
        // 12-15 is half a day and 12-16 is absent; neither is a drop.
        let pool = test_pool().await;
        let now = at("2026-12-17", "10:00:00");
        let p = project(&pool, "Stale Site", Some(at("2026-12-15", "14:00:00"))).await;
        let mut rows = planted(date("2026-11-11"), 34, date("2027-01-01"), 100);
        let day = date("2026-12-15");
        for i in 0..100 {
            rows.push(row(
                format!("{}T{:02}:{:02}:00Z", day, i / 10 + 2, i % 10),
                "/plans/basic",
                None,
            ));
        }
        insert(&pool, &p.id, &rows).await;
        let gate = DrainGate::default();
        let out = explain_change(&pool, p, &args("Stale Site"), &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(!out.contains("fell") && !out.contains("The drop"), "{out}");
        assert!(
            out.contains("stored data stops at 2026-12-15 14:00 UTC"),
            "{out}"
        );
        assert!(
            out.contains("refresh") && out.contains("could not refresh here"),
            "{out}"
        );
    }

    // ── freshness ──────────────────────────────────────────────────────────

    struct FakeDrain {
        calls: AtomicUsize,
        fail: bool,
        delay: Duration,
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
            if self.fail {
                return Err("relay unreachable".into());
            }
            if let Some(at) = self.stamp {
                set_last_drain(&pool, &project.id, at).await;
            }
            Ok(Some(3))
        }
    }

    fn fake(fail: bool, delay_ms: u64, stamp: Option<DateTime<Utc>>) -> Arc<FakeDrain> {
        Arc::new(FakeDrain {
            calls: AtomicUsize::new(0),
            fail,
            delay: Duration::from_millis(delay_ms),
            stamp,
        })
    }

    async fn stale_world() -> (Pool<Sqlite>, Project, DateTime<Utc>) {
        let pool = test_pool().await;
        let now = at("2026-12-17", "14:05:00");
        let p = project(&pool, "Acme Shop", Some(now - ChronoDuration::hours(5))).await;
        insert(
            &pool,
            &p.id,
            &planted(date("2026-11-12"), 35, date("2026-12-03"), 33),
        )
        .await;
        (pool, p, now)
    }

    #[tokio::test]
    async fn stale_data_triggers_one_pull_then_the_cooldown_holds() {
        let (pool, p, now) = stale_world().await;
        let svc = fake(false, 0, None); // pulls but leaves the stamp stale
        let gate = DrainGate::default();
        let ctx = ctx_with(now, &gate, Some(svc.clone()));
        let out = explain_change(&pool, p.clone(), &args("Acme Shop"), &ctx)
            .await
            .unwrap();
        assert_eq!(svc.calls.load(Ordering::SeqCst), 1);
        assert!(out.contains("refreshed just now"), "{out}");

        // Still stale by the stamp, one minute later: no second pull.
        let mut ctx2 = ctx_with(now + ChronoDuration::minutes(1), &gate, Some(svc.clone()));
        ctx2.instant = ctx.instant + Duration::from_secs(60);
        let out = explain_change(&pool, p.clone(), &args("Acme Shop"), &ctx2)
            .await
            .unwrap();
        assert_eq!(svc.calls.load(Ordering::SeqCst), 1, "cooldown ignored");
        assert!(
            out.contains("not refreshed, asked within the last 5 min"),
            "{out}"
        );

        // Six minutes on, it may pull again.
        let mut ctx3 = ctx_with(now + ChronoDuration::minutes(6), &gate, Some(svc.clone()));
        ctx3.instant = ctx.instant + Duration::from_secs(6 * 60);
        explain_change(&pool, p, &args("Acme Shop"), &ctx3)
            .await
            .unwrap();
        assert_eq!(svc.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn recent_data_skips_the_pull() {
        let (pool, p, now) = planted_world().await; // pulled five minutes ago
        let svc = fake(false, 0, None);
        let gate = DrainGate::default();
        let out = explain_change(
            &pool,
            p,
            &args("Acme Shop"),
            &ctx_with(now, &gate, Some(svc.clone())),
        )
        .await
        .unwrap();
        assert_eq!(svc.calls.load(Ordering::SeqCst), 0);
        assert!(out.contains("refreshed 5 min ago"), "{out}");
    }

    #[tokio::test]
    async fn a_failed_pull_answers_from_stored_data_and_says_how_old_it_is() {
        let (pool, p, now) = stale_world().await;
        let svc = fake(true, 0, None);
        let gate = DrainGate::default();
        let out = explain_change(
            &pool,
            p,
            &args("Acme Shop"),
            &ctx_with(now, &gate, Some(svc.clone())),
        )
        .await
        .unwrap();
        assert_eq!(svc.calls.load(Ordering::SeqCst), 1);
        assert!(
            out.contains("refresh failed; stored data was last refreshed 5 h ago"),
            "{out}"
        );
        assert!(!out.contains("unreachable"), "raw error leaked: {out}");
        assert!(out.contains("Source: search engines 100->33"), "{out}");
    }

    #[tokio::test]
    async fn a_pull_that_outlasts_the_wait_times_out_and_still_answers() {
        let (pool, p, now) = stale_world().await;
        let svc = fake(false, 5_000, None);
        let gate = DrainGate::default();
        let started = Instant::now();
        let out = explain_change(
            &pool,
            p,
            &args("Acme Shop"),
            &ctx_with(now, &gate, Some(svc)),
        )
        .await
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(out.contains("refresh timed out"), "{out}");
    }

    #[tokio::test]
    async fn a_project_with_no_relay_is_not_pulled() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "14:05:00");
        let p = project(&pool, "Local Only", None).await;
        insert(
            &pool,
            &p.id,
            &planted(date("2026-11-12"), 35, date("2026-12-03"), 33),
        )
        .await;
        let svc = fake(false, 0, None);
        let gate = DrainGate::default();
        let out = explain_change(
            &pool,
            p,
            &args("Local Only"),
            &ctx_with(now, &gate, Some(svc.clone())),
        )
        .await
        .unwrap();
        assert_eq!(svc.calls.load(Ordering::SeqCst), 0);
        assert!(out.contains("no relay to refresh"), "{out}");
    }

    // ── matching, size, other metrics ──────────────────────────────────────

    #[tokio::test]
    async fn projects_match_by_name_slug_and_id_and_unknown_or_ambiguous_ones_are_refused() {
        use crate::agents::platform_extensions::app_perception::resolve_project;
        let pool = test_pool().await;
        let a = project(&pool, "Acme Shop", None).await;
        project(&pool, "Twin", None).await;
        let twin2 = project(&pool, "TWIN", None).await;
        assert_eq!(resolve_project(&pool, "acme shop").await.unwrap().id, a.id);
        assert_eq!(resolve_project(&pool, &a.slug).await.unwrap().id, a.id);
        assert_eq!(resolve_project(&pool, &a.id).await.unwrap().id, a.id);
        assert!(resolve_project(&pool, "Nothing Like It")
            .await
            .unwrap_err()
            .contains("No project named"));
        let amb = resolve_project(&pool, "tWiN").await.unwrap_err();
        assert!(amb.contains("More than one project"), "{amb}");
        let _ = twin2;
    }

    #[tokio::test]
    async fn the_answer_stays_under_the_cap_whatever_the_visitors_typed() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "12:00:00");
        let p = project(&pool, "Cap Test", Some(now - ChronoDuration::minutes(1))).await;
        let mut rows = Vec::new();
        for d in 0..35 {
            let day = date("2026-11-12") + ChronoDuration::days(d);
            let n = if d < 22 { 400 } else { 40 };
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
        let out = explain_change(&pool, p, &args("Cap Test"), &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(out.len() <= MAX_OUTPUT_BYTES, "{} bytes\n{out}", out.len());
        assert!(!out.contains("secret"), "query string leaked: {out}");
        assert!(out.contains("Source:") && out.contains("Section:"), "{out}");
        assert!(
            out.lines().count() <= 9,
            "a path's newline split a line:\n{out}"
        );
    }

    #[tokio::test]
    async fn a_named_event_and_distinct_visitors_are_counted_on_their_own_terms() {
        let pool = test_pool().await;
        let now = at("2026-12-17", "12:00:00");
        let p = project(&pool, "Signups", Some(now - ChronoDuration::minutes(1))).await;
        let mut rows = Vec::new();
        for d in 0..35 {
            let day = date("2026-11-12") + ChronoDuration::days(d);
            let signups = if d < 22 { 10 } else { 4 };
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
            // 50 pageviews from only 5 distinct visitors a day.
            for i in 0..50 {
                let mut r = row(format!("{day}T11:{:02}:00Z", i % 60), "/", None);
                r.visitor = format!("p{}", i % 5);
                rows.push(r);
            }
        }
        insert(&pool, &p.id, &rows).await;
        let gate = DrainGate::default();
        let mut a = args("Signups");
        a.metric = Some("Signup".into());
        let out = explain_change(&pool, p.clone(), &a, &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(out.contains("\"Signup\" events fell 60%"), "{out}");
        assert!(
            out.contains("10/day before (7d), 4/day after (13d), -6/day"),
            "{out}"
        );
        let mut a = args("Signups");
        a.metric = Some("visitors".into());
        let out = explain_change(&pool, p.clone(), &a, &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(
            out.contains("human visitors are steady") || out.contains("5/day"),
            "{out}"
        );
        let mut a = args("Signups");
        a.metric = Some("nonexistent".into());
        let out = explain_change(&pool, p, &a, &ctx_with(now, &gate, None))
            .await
            .unwrap();
        assert!(out.contains("names must match exactly"), "{out}");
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
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {SCAN_SQL}"
        )))
        .bind("p")
        .bind("2026-01-01T00:00:00")
        .bind("2026-02-01T00:00:00")
        .bind("pageview")
        .fetch_all(&pool)
        .await
        .unwrap()
        .iter()
        .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
        .collect();
        assert!(
            plan.iter()
                .any(|d| d.contains("idx_analytics_events_project_bot_time")),
            "{plan:?}"
        );
        let plan: Vec<String> = sqlx::query("EXPLAIN QUERY PLAN SELECT substr(created_at, 1, 10), COUNT(*) FROM analytics_events WHERE project_id = ?1 AND is_bot = 1 AND created_at >= ?2 AND created_at < ?3 GROUP BY 1")
            .bind("p")
            .bind("2026-01-01T00:00:00")
            .bind("2026-02-01T00:00:00")
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
            .collect();
        assert!(
            plan.iter()
                .any(|d| d.contains("COVERING INDEX idx_analytics_events_project_bot_time")),
            "{plan:?}"
        );
    }

    /// 2 M rows shaped like the biggest real project: 40 to 100 K events a day,
    /// 15 to 40 % bots, and only about 7 K human pageviews (the rest are other
    /// kinds). Run: `cargo test -p permagent --lib analytics_explain -- --ignored --nocapture`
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
        let p = project(&pool, "Big Site", Some(now - ChronoDuration::minutes(1))).await;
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
        let first = date("2026-11-12");
        // ~45 K events a day for 45 days = ~2 M rows.
        for d in 0..45 {
            let day = first + ChronoDuration::days(d);
            let drop = day >= date("2026-12-03");
            for i in 0..45_000usize {
                let r = next() % 100;
                let (bot, kind, path, referrer) = if r < 30 {
                    (1, "event", "/bot".to_string(), None)
                } else if r < 30 + 15 && !(drop && next() % 3 != 0) {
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
                        "pageview",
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
            let out = explain_change(
                &pool,
                p.clone(),
                &args("Big Site"),
                &ctx_with(now, &gate, None),
            )
            .await
            .unwrap();
            println!("run {run}: {:?}, {} bytes", started.elapsed(), out.len());
            if run == 0 {
                println!("{out}");
            }
        }
    }
}
