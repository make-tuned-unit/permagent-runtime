//! First-party web analytics (#23) — the daemon IS the collector; no
//! third-party analytics dependency. The ruling of 2026-07-28 supersedes
//! the 2026-07-20 connector-only decision: the connector lens
//! (`grow_analytics.rs`) stays for people who already have a provider, and
//! this module adds the self-hosted path:
//!
//!   POST /api/projects/{id}/analytics/first_party/enable — mint the site key
//!        (idempotent), optionally set the ingest base URL; returns the full
//!        setup payload (snippet + coding-agent prompt).
//!   GET  /api/projects/{id}/analytics/first_party        — status + setup payload
//!   GET  /api/projects/{id}/analytics/first_party/stats  — ?days=30 aggregates
//!   GET  /api/projects/{id}/analytics/first_party/funnel — ordered funnel
//!   GET  /api/projects/{id}/analytics/first_party/step_options — the event
//!        names and paths this project has actually recorded, so the funnel
//!        builder offers real steps rather than a guessed list
//!   POST /collect/{site_key}                             — the beacon endpoint
//!
//! The collect endpoint is deliberately **outside** both the bearer middleware
//! and the origin guard: the user's own website posts beacons cross-origin
//! from visitors' browsers, which can never hold a daemon token. Its exposure
//! is bounded: 128-bit random site key in the path, body parsed from raw
//! bytes (≤2 KiB), fixed field whitelist, per-key rate limit, and it can only
//! ever INSERT rows into `analytics_events`.
//!
//! Visitor uniques are privacy-preserving: sha256(site_key, UA,
//! Accept-Language, UTC day) — no IP stored, rotates daily.

use crate::routes::analytics_attribution as attribution;
use crate::routes::analytics_classify as classify;
use crate::routes::analytics_funnel as funnel;
use crate::routes::analytics_verify as verify;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use permagent::app_views::{self, AnalyticsWindow};
use permagent::projects::{self, Project, UpdateProject};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Sqlite};
use std::sync::{Arc, Mutex, OnceLock};

/// Metadata bag key on the project (`metadata_json.first_party_analytics`).
pub const METADATA_KEY: &str = "first_party_analytics";

/// Per-site-key rate limit: events accepted per rolling minute.
const EVENTS_PER_MINUTE: u32 = 300;
/// Beacon body cap — a legitimate beacon is < 300 bytes.
const MAX_BODY_BYTES: usize = 2048;

// ── Config stored in the project metadata bag ────────────────────────────────

/// Alias for the poller: the drain-relevant view of this config.
pub type DrainState = FirstPartyConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstPartyConfig {
    pub site_key: String,
    /// Base URL visitors' browsers can reach the daemon at (LAN URL, tailnet
    /// or tunnel hostname). The snippet embeds `<ingest_base>/collect/<key>`.
    ///
    /// DIRECT MODE ONLY — unusable for a public site, where the browser can
    /// never reach a home daemon (mixed content + NAT). Public sites use drain
    /// mode below.
    #[serde(default)]
    pub ingest_base: Option<String>,

    // ── Drain mode (relay-and-drain, docs/architecture/LOCAL_FIRST_WEB_ANALYTICS.md) ──
    // The site collects same-origin into its own database and the daemon pulls
    // outbound on a timer. No inbound exposure, and events survive daemon
    // downtime because the site buffers them.
    /// Absolute URL of the site's drain endpoint, e.g.
    /// `https://example.com/api/permagent-analytics/drain`.
    #[serde(default)]
    pub drain_url: Option<String>,
    /// Last successfully ingested source event id — the pull watermark.
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub last_drain_at: Option<String>,
    /// Last drain failure, surfaced in the UI so a dead poller never reads as
    /// a quiet traffic day.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Newest event id the relay reported holding at the last drain (optional
    /// `latest_id` in the drain response, spec v41). Against `cursor` this
    /// makes drain lag VISIBLE — "37 events behind" — instead of a healthy
    /// cursor and a backlog looking identical. Absent from pre-v41 relays.
    #[serde(default)]
    pub relay_latest_id: Option<String>,

    // ── Snippet v3 opt-ins (owner decision 2026-11-09, §12.3) ──
    // Device class, viewport, Core Web Vitals, JS errors and engagement are on
    // for every site. These two are not: they are per-site settings, baked
    // into the snippet Permagent serves, so a change reaches the site when its
    // snippet is re-copied (verify_install says when the deployed copy lags).
    /// Rage and dead clicks.
    #[serde(default)]
    pub frustration_clicks: bool,
    /// `permagent.identify(siteHashedUserId)`: a no-op unless this is on.
    #[serde(default)]
    pub identify: bool,
}

/// The snippet version this daemon serves (`window.permagent.v`).
pub const SNIPPET_VERSION: u32 = 3;

/// The per-site opt-ins baked into a served snippet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SnippetOptions {
    pub frustration_clicks: bool,
    pub identify: bool,
}

impl SnippetOptions {
    pub fn of(config: &FirstPartyConfig) -> Self {
        SnippetOptions {
            frustration_clicks: config.frustration_clicks,
            identify: config.identify,
        }
    }

    /// The string the snippet reads its opt-ins from (`"pa-opts:<this>"`):
    /// `frustration`, `identify`, both comma-separated, or empty.
    pub fn baked(&self) -> String {
        let mut on = Vec::new();
        if self.frustration_clicks {
            on.push("frustration");
        }
        if self.identify {
            on.push("identify");
        }
        on.join(",")
    }
}

/// Keyring key for a project's visitor-hash salt.
///
/// Permagent mints this rather than telling the install brief to "use a fixed
/// server-side salt", which left the coding agent to invent one — unrecorded,
/// unrotatable, and often just a literal it made up on the spot. The salt is
/// what stops the visitor hash being reversible by anyone who can guess a
/// user-agent string, so it is a real credential and belongs here with the
/// drain secret.
pub fn visitor_salt_key(project_id: &str) -> String {
    format!("analytics_visitor_salt_{project_id}")
}

/// Keyring key for a project's drain shared secret. Mirrors
/// `analytics::api_key_secret_key` — secrets never live in `metadata_json`.
pub fn drain_secret_key(project_id: &str) -> String {
    format!("analytics_drain_secret_{project_id}")
}

fn config_from_project(project: &Project) -> Option<FirstPartyConfig> {
    project
        .metadata_json
        .get(METADATA_KEY)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

// ── Poller API (crate::analytics_drain) ──────────────────────────────────────

/// This project's drain config, if analytics is enabled for it.
pub fn drain_config(project: &Project) -> Option<DrainState> {
    config_from_project(project)
}

/// Drain lag in events: how far the relay's newest id sits ahead of this
/// hub's cursor. `None` unless the relay reported `latestId` (spec v41) AND
/// both ids parse as integers — anything less is a guess, and a guessed zero
/// reads as "caught up", which is exactly the lie this figure exists to kill.
pub fn drain_lag_events(config: &FirstPartyConfig) -> Option<i64> {
    let latest: i64 = config.relay_latest_id.as_deref()?.parse().ok()?;
    let cursor: i64 = config.cursor.as_deref()?.parse().ok()?;
    Some((latest - cursor).max(0))
}

/// The drain secret WITHOUT minting one — the poller must never create
/// credentials as a side effect of a background pass.
pub fn stored_drain_secret_readonly(project_id: &str) -> Option<String> {
    permagent::config::Config::global()
        .get_secret::<String>(&drain_secret_key(project_id))
        .ok()
        .filter(|k| !k.is_empty())
}

/// Persist cursor/status after a drain pass.
///
/// Only the drain's own fields are written onto a FRESH read of the project:
/// a pass can take tens of seconds, and writing back the copy it started with
/// would silently undo a setting the owner changed meanwhile (the snippet
/// opt-ins, or the drain URL itself).
pub async fn persist_drain_state(
    pool: &Pool<Sqlite>,
    project: &Project,
    config: &DrainState,
) -> Result<(), String> {
    let fresh = projects::get_project_by_id_or_slug(pool, &project.id)
        .await
        .ok()
        .flatten();
    let current = fresh.as_ref().and_then(config_from_project);
    let base = fresh.unwrap_or_else(|| project.clone());
    let merged = match current {
        Some(mut current) if current.drain_url == config.drain_url => {
            current.cursor = config.cursor.clone();
            current.last_drain_at = config.last_drain_at.clone();
            current.last_error = config.last_error.clone();
            current.relay_latest_id = config.relay_latest_id.clone();
            current
        }
        // The target changed under the pass: its cursor belongs to the old
        // site, so nothing it learned is written.
        Some(current) => current,
        None => config.clone(),
    };
    // Not `write_config`: a drain pass changes only the drain fields, which
    // are read live on every stats request. Dropping the cached aggregates
    // here threw away the boot prewarm, and the first view then waited for a
    // full recompute. (A pass that ingests rows marks the cache stale instead.)
    write_config_quiet(pool, base, &merged)
        .await
        .map(|_| ())
        .map_err(|c| format!("metadata write failed: {c}"))
}

// ── Wire types ───────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnableRequest {
    #[serde(default)]
    ingest_base: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SetupResponse {
    enabled: bool,
    site_key: Option<String>,
    ingest_base: Option<String>,
    ingest_url: Option<String>,
    snippet: Option<String>,
    agent_prompt: Option<String>,
    /// Drain mode: where the daemon pulls from, and how ingestion is going.
    drain_url: Option<String>,
    /// The shared secret, echoed so the UI can put it in the copyable brief.
    /// Local-only surface behind the bearer choke point; it is a credential the
    /// user is about to paste into their own deployment anyway.
    drain_secret: Option<String>,
    /// The visitor-hash salt, minted here rather than invented by the coding
    /// agent. Shown alongside the key so both env vars can be set in one pass.
    visitor_salt: Option<String>,
    cursor: Option<String>,
    last_drain_at: Option<String>,
    last_error: Option<String>,
    /// True once at least one event has ever been ingested for this project.
    receiving: bool,
    /// The snippet version served above (`window.permagent.v`).
    snippet_version: u32,
    /// The two per-site opt-ins baked into `snippet` and the brief.
    frustration_clicks: bool,
    identify: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetOptionsRequest {
    /// Absent leaves the setting as it is.
    #[serde(default)]
    frustration_clicks: Option<bool>,
    #[serde(default)]
    identify: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetDrainRequest {
    /// Absolute URL of the site's drain endpoint. ABSENT (or no body at all)
    /// leaves the configured target untouched and just runs a drain pass — that
    /// is what the panel's Refresh button sends. An explicit EMPTY STRING
    /// clears the target and stops ingestion. The two used to mean the same
    /// thing, which made a bodyless POST wipe the config.
    #[serde(default)]
    drain_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DayCount {
    day: String,
    pageviews: i64,
    visitors: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct NamedCount {
    name: String,
    count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FirstPartyStats {
    /// When these figures were computed (RFC 3339). A repeat view inside the
    /// cache window returns the original computation, so a client can show how
    /// old the numbers are.
    computed_at: String,
    enabled: bool,
    receiving: bool,
    period_days: u32,
    pageviews: i64,
    /// Distinct DEVICE SIGNATURES, not people. The hash collapses everyone
    /// sharing a browser build, OS version and language into one value, which
    /// on mobile merges many real people — so this systematically UNDERCOUNTS.
    /// The field name is deliberately not `visitors`: the UI must not present
    /// it as a precise headcount.
    device_signatures: i64,
    /// Distinct PEOPLE, from the only identity this pipeline ever sees: a
    /// `user_id` the site itself attaches to its own events. `None` means the
    /// site has never sent a `user_id` on any event, so there is no identity
    /// to count — an honest gap, not a zero. `Some(0)` means the site DOES
    /// report identity and nobody signed up in this window, which is a real
    /// zero and must read as one.
    ///
    /// Never derived from `device_signatures`, `visitor_hash`, `session_id`,
    /// sessions, or a count of signup events: every one of those counts
    /// browsers or retries, not people, and presenting any of them as a user
    /// count would be a fabricated metric.
    signed_up_users: Option<i64>,
    /// Which event the count came from — the event name carrying the most
    /// distinct `user_id`s, read from the data rather than hardcoded, so the
    /// UI can name its source instead of asserting an unqualified "users".
    /// `None` exactly when `signed_up_users` is `None`.
    signup_event_name: Option<String>,
    /// Events in the last 5 minutes — the "live" indicator.
    /// `None` when the live read failed: unknown, never a stale or zero count.
    events_last_5m: Option<i64>,
    /// True when an older computation was served while a newer one runs; the
    /// aggregates will move, and the panel says so and asks again.
    refreshing: bool,
    /// When the last background refresh failed (RFC 3339), set only while an
    /// older computation is being served because of it.
    refresh_error: Option<String>,
    /// How many rows the bot filter removed from every figure above. Surfaced
    /// so a filtered number is never mistaken for a quiet day.
    bots_excluded: i64,
    /// True when bot traffic is included (the `includeBots` toggle).
    including_bots: bool,
    // ── Drain health (relay-and-drain) ──
    /// When the drain loop last completed a successful pass (RFC3339). `None`
    /// until the first pass, or in direct-ingest mode. Surfaced with the
    /// figures it dates, so a stale number never reads as a quiet day.
    last_drain_at: Option<String>,
    /// Events the relay reports holding beyond this hub's cursor (spec v41
    /// `latestId` vs `cursor`). `None` for a pre-v41 relay or non-numeric ids
    /// — an honest gap, not a reassuring zero.
    drain_lag_events: Option<i64>,
    by_day: Vec<DayCount>,
    top_pages: Vec<NamedCount>,
    top_referrers: Vec<NamedCount>,
    /// Bounded privacy-normalized external referrer URLs for the Grow
    /// "referred chatter" drilldown. Domain totals above remain the canonical
    /// aggregate used by observe_app; these links retain the origin/path so
    /// the user can inspect the Reddit thread/blog page without exposing
    /// query or fragment secrets.
    top_referrer_links: Vec<NamedCount>,
    top_events: Vec<NamedCount>,
    // ── v40 / traffic attribution ──
    /// First-touch `"source / medium"` ranks. Prefers `session_attribution`
    /// events; falls back to pageview referrer via the shared hostname map.
    /// Does **not** require `utm_*`.
    top_sources: Vec<NamedCount>,
    top_campaigns: Vec<NamedCount>,
    /// Answer-engine visits: `answer_engine_visit` and/or first-touch
    /// medium=`aeo` (ChatGPT, etc.) — countable without campaign params.
    aeo_visits: i64,
    /// Sessions and what they unlock. Zero/None until a relay sends session ids.
    sessions: i64,
    /// Share of sessions with exactly one pageview, 0..1. None when there are
    /// no sessions to divide by — an honest gap, not a misleading 0%.
    bounce_rate: Option<f64>,
    pages_per_session: Option<f64>,
    top_entry_pages: Vec<NamedCount>,
    /// The window the figures above cover, so the UI can label a delta ("vs
    /// Aug 1–30") instead of a bare percentage.
    period: PeriodMeta,
    /// The equivalent immediately-preceding window's headline metrics, for
    /// the Analytics tile's delta chip (dagK grow-deltas, 2026-09-26: neither
    /// this route nor the connector one used to return a prior-period figure
    /// at all, so Reach could only ever show a snapshot). `None` when this
    /// project's entire recorded history sits inside the CURRENT window —
    /// there is no prior period to compare against yet, which the UI must
    /// render as "no prior period", never as a fabricated zero.
    previous_period: Option<PreviousPeriod>,
}

/// See [`FirstPartyStats::period`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PeriodMeta {
    /// RFC-3339 UTC instant the current window starts (inclusive).
    start: String,
    /// RFC-3339 UTC instant the current window ends (exclusive — ~now).
    end: String,
    /// The window length in days. Mirrors `period_days`, repeated here so a
    /// caller reading only `period` still has it.
    days: u32,
}

/// See [`FirstPartyStats::previous_period`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviousPeriod {
    pageviews: i64,
    device_signatures: i64,
}

// ── Helpers ──────────────────────────────────────────────────────────────────

async fn project_and_pool(
    state: &AppState,
    project_id: &str,
) -> Result<(Pool<Sqlite>, Project), StatusCode> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let project = projects::get_project_by_id_or_slug(&pool, project_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok((pool, project))
}

/// Snippet v3's own event names as a SQL list (`'engagement', …`), for the
/// views that show the site's own events. Fixed literals, never input.
fn telemetry_names_sql() -> String {
    classify::TELEMETRY_EVENTS
        .iter()
        .map(|n| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn mint_site_key() -> String {
    let bytes: [u8; 16] = rand::random();
    hex::encode(bytes)
}

// Currently unused: the install snippet is served through the install-brief
// payload rather than generated here. Kept rather than deleted because it is
// the canonical sendBeacon/keepalive snippet and the brief may want to share
// it — delete it if the brief is now the single source of truth.
#[allow(dead_code)]
fn snippet_for(ingest_url: &str) -> String {
    // sendBeacon with a stringified body avoids a CORS preflight entirely
    // (text/plain simple request); fetch keepalive is the fallback.
    format!(
        r#"<script>
(function () {{
  var E = "{ingest_url}";
  function safeReferrer() {{
    try {{
      var raw = document.referrer;
      if (!raw) return null;
      var u = new URL(raw);
      if (u.protocol !== "http:" && u.protocol !== "https:") return null;
      u.username = "";
      u.password = "";
      u.search = "";
      u.hash = "";
      return u.toString();
    }} catch (e) {{ return null; }}
  }}
  function send(kind, name) {{
    var referrer = safeReferrer();
    var body = JSON.stringify({{ k: kind, p: location.pathname, r: referrer, referrer: referrer, n: name || null }});
    if (!(navigator.sendBeacon && navigator.sendBeacon(E, body))) {{
      fetch(E, {{ method: "POST", body: body, keepalive: true }}).catch(function () {{}});
    }}
  }}
  send("pv");
  var push = history.pushState;
  history.pushState = function () {{ push.apply(this, arguments); send("pv"); }};
  addEventListener("popstate", function () {{ send("pv"); }});
  window.permagent = window.permagent || {{}};
  window.permagent.event = function (name) {{ send("ev", name); }};
}})();
</script>"#
    )
}

/// The relay snippet: identical beacon, but posting to a SAME-ORIGIN path on
/// the site itself. Same-origin means no CORS, no mixed content, and — because
/// blockers target third-party analytics domains, not first-party paths —
/// materially higher capture than any vendor script.
fn relay_snippet(collect_path: &str, options: SnippetOptions) -> String {
    let body = include_str!("analytics_snippet.js")
        .replace("__PERMAGENT_COLLECT_PATH__", collect_path)
        .replace("__PERMAGENT_OPTIONS__", &options.baked());
    format!("<script>\n{}</script>", body)
}

/// The portable install brief: paste into a coding agent inside the project's
/// own repo and it builds the relay end to end.
///
/// This replaces the old "here's a script tag" prompt, which only worked when
/// the browser could reach the daemon — never true for a public site. What the
/// agent builds instead is the site half of relay-and-drain: collect
/// same-origin into the site's own database, expose an authenticated drain
/// endpoint, and let this daemon pull outbound on a timer.
fn agent_prompt_for(
    project_name: &str,
    collect_path: &str,
    drain_path: &str,
    secret: &str,
    visitor_salt: &str,
    options: SnippetOptions,
) -> String {
    let snippet = relay_snippet(collect_path, options);
    // Owner opt-ins (§12.3), baked into the snippet above; the brief says what
    // each means for the site's own code.
    let identity = if options.identify {
        "IDENTITY (opted in for this site). After signup and after login, call \
         permagent.identify(id) where id is a SITE-HASHED user id: computed on the server, \
         e.g. hex HMAC-SHA256(a server-side secret, the internal user id), and rendered into \
         the page. NEVER an email, a phone number or a raw database id — the snippet and \
         Permagent both refuse values that look like those. Call permagent.identify(null) on \
         logout. The id lives in sessionStorage for this tab only, and is attached to later \
         pageviews and events. Server-side conversion events should carry the same hashed id \
         as `user_id` in their properties, so retention can be measured."
    } else {
        "IDENTITY is off for this site (an owner opt-in in Permagent): do NOT call \
         permagent.identify. A server-side conversion event may still carry a site-hashed \
         `user_id` property — never an email, a phone number or a raw database id."
    };
    let frustration = if options.frustration_clicks {
        "\n\nRAGE AND DEAD CLICKS are on for this site. They need no code, but they are named \
         by an element's tag plus its aria-label or a data-* attribute (never its text), so give \
         the main controls and hero elements an aria-label or a data-testid."
    } else {
        ""
    };
    format!(
        "Install self-hosted Permagent analytics for \"{project_name}\". Everything stays on \
         our own infrastructure — do NOT add Plausible, PostHog, GA, or any third-party \
         analytics service, and remove any existing ones you find.\n\n\
         ARCHITECTURE. Visitors beacon same-origin to this app; this app stores the events in \
         its OWN database; a Permagent daemon on a home machine drains them outbound on a \
         timer. The daemon is NOT reachable from the internet — never point the browser at it. \
         Buffering in our database is deliberate: the daemon is often asleep, and events must \
         survive until it wakes.\n\n\
         BEFORE YOU START, two checks that cause TOTAL SILENT FAILURE when skipped.\n\n\
         (a) CONTENT SECURITY POLICY. The snippet below is INLINE. If this app sets a CSP with \
         script-src (helmet, a _headers or netlify.toml file, an nginx config, a \
         <meta http-equiv=\"Content-Security-Policy\"> tag, or a framework default such as \
         Next.js middleware or SvelteKit's csp config), the browser will REFUSE to run it and \
         you will get zero events in every environment with no error anywhere. grep for a CSP \
         first, then deliberately pick ONE of:\n\
         - a sha256 hash of the inline script, DERIVED FROM THE BUILT HTML AT RUNTIME (preferred \
         — it survives later snippet edits);\n\
         - a nonce, if the app already has nonce plumbing;\n\
         - serve the snippet as a first-party .js file and drop the inline approach.\n\
         Do NOT hardcode a literal hash string: it works once, then breaks silently the next \
         time the snippet changes.\n\n\
         (b) IDEMPOTENCY. This brief may be run twice. Detect and SKIP anything already \
         present — a duplicated snippet double-counts, and a duplicated migration fails the \
         deploy. The snippet counts as already present when EITHER the collect endpoint path \
         OR the literal `window.permagent.v` appears in the page source or templates. If you \
         find an older copy — WITHOUT `window.permagent.v`, or with `window.permagent.v = 2` — \
         replace it in place with the snippet below rather than adding a second one.\n\n\
         BUILD FOUR THINGS.\n\n\
         1) A table `permagent_analytics_events` via this project's normal migration mechanism \
         (Knex/Prisma/Drizzle/SQL — match what the repo already uses; on Railway or Neon this \
         is Postgres):\n\
         - id: auto-increment integer PRIMARY KEY — this is the drain cursor and MUST be \
         monotonic\n\
         - kind: text, 'pageview' or 'event'\n\
         - path: text; referrer: text null; name: text null\n\
         - visitor_hash: text null\n\
         - created_at: timestamptz NOT NULL default now()  <- the EVENT time\n\
         - properties: jsonb null      <- event payload; add a GIN index on it\n\
         - is_bot: boolean NOT NULL default false\n\
         - session_id: text null\n\
         - utm_source / utm_medium / utm_campaign: text null\n\
         - country: text null\n\
         - device: text null           <- 'mobile' | 'tablet' | 'desktop', from the User-Agent\n\
         Index (id) and (created_at), plus (is_bot, created_at). On an existing table, add \
         `device` with an additive migration.\n\n\
         2) POST {collect_path} — the collector. Requirements that are easy to get wrong:\n\
         - navigator.sendBeacon sends Content-Type text/plain, so a JSON body parser will NOT \
         parse it. Accept text/* (or any type) on THIS ROUTE and JSON.parse defensively; \
         malformed bodies return 204, never a 500.\n\
         - Body shape: {{ k: 'pv'|'ev', p: string, r: string|null, n: string|null, \
         d: object|null, s: string|null, b: 1 (optional) }}. Map k='pv' to kind='pageview', k='ev' to 'event'. \
         Clamp p/r to 512 chars, n to 128, s to 64.\n\
         - `d` is the event's PROPERTIES. Keep flat scalars only (string/number/bool); drop \
         nested objects and arrays, cap at 32 keys, 256 chars per value and 4 kb total, and \
         TRUNCATE rather than reject — a rejected beacon is a silently lost event. Store as \
         jsonb in `properties`. Pageviews carry `d` too (`{{ vw: 360|768|1024|1440 }}`, the \
         viewport bucket), and the snippet sends five events of its own — `engagement`, \
         `web_vitals`, `js_error`, `rage_click`, `dead_click` — whose `d` it has already \
         scrubbed; store them like any other event. Those five names are RESERVED: never use \
         them for this app's own events.\n\
         - `s` is a first-party session id from sessionStorage. Store verbatim in session_id. \
         Permagent stitches sessions on its own side (same visitor, 30-minute inactivity window), \
         so the site never needs persistent storage for this.\n\
         - `p` arrives as path+query. Store `path` WITHOUT the query (or every ?utm_source= \
         variant becomes a separate page), and extract utm_source/utm_medium/utm_campaign from \
         an ALLOWLIST — utm_*, ref, gclid, fbclid — never the whole query string, which routinely \
         carries emails and tokens.\n\
         - Set is_bot from the User-Agent server-side (bot/crawler/spider/headless/curl/ \
         python-requests/facebookexternalhit/…; a MISSING user agent counts as a bot). Store the \
         flag, never the agent string.\n\
         - When `b` is exactly 1, set is_bot = true regardless of the user agent: headless and \
         automation browsers report navigator.webdriver even with a normal user agent. When `b` \
         is absent or anything else, classify from the user agent exactly as above.\n\
         - Set `device` from the same User-Agent, server-side, case-insensitively: 'tablet' when \
         it contains iPad, Tablet, Kindle, Silk/ or PlayBook, or contains Android WITHOUT Mobi; \
         otherwise 'mobile' when it contains Mobi, iPhone, iPod, Android, Windows Phone, \
         BlackBerry or Opera Mini; otherwise 'desktop'. Null when the user agent is missing or \
         is not a browser (no Mozilla/ or Opera token). Store the class only, never the agent \
         string.\n\
         - If you can resolve country cheaply from an edge header (Cloudflare CF-IPCountry, \
         Vercel x-vercel-ip-country, Fly Fly-Client-IP region), store the two-letter code and \
         DISCARD the IP. Never persist the IP itself.\n\
         - EXEMPT this route from global rate limiting, or a normal browsing session gets \
         throttled and silently loses pageviews.\n\
         - Register it BEFORE any SPA catch-all route, or the catch-all swallows it.\n\
         - Do NOT gate it behind auth, and do not let it 503 while the DB warms up — a \
         pageview must never block or error a visitor.\n\
         - Compute visitor_hash SERVER-side, never from the client: \
         sha256(PERMAGENT_ANALYTICS_SALT + user-agent + accept-language + UTC date), store the \
         first 32 hex chars. Read the salt from the env var — do NOT invent one, and do NOT \
         commit it. Do NOT store IP addresses. The daily date component makes the hash rotate \
         every 24h, which is what keeps this privacy-preserving; the salt is what stops it \
         being reversible by anyone who can guess a user-agent string.\n\
         - Respond 202 with an empty body.\n\n\
         3) GET {drain_path} — the authenticated drain, for the daemon only.\n\
         - Auth: header `x-permagent-key` must equal env var PERMAGENT_ANALYTICS_KEY. Fail \
         CLOSED with 401 when the env var is unset or the header does not match. Do not accept \
         the key in a query param.\n\
         - HOW OFTEN PERMAGENT CALLS THIS: once a day, plus once when the Permagent \
         daemon starts, plus whenever the user presses Refresh in the analytics panel. \
         The collector writes a row on every visit, so a database that scales to zero is \
         woken by visitors regardless; the drain schedule is the only part Permagent \
         controls, and it is kept to once a day so the drain itself never keeps a quiet \
         site's database awake. \
         Design the route for a once-a-day caller that expects to receive everything \
         since its last visit.\n\
         - Query: ?since=<id>&limit=<n> (default limit 500, cap 1000).\n\
         - HONOURING `since` IS NOT OPTIONAL. The caller sends the id of the last row \
         it stored and expects only rows after it. A route that ignores `since` and \
         returns the newest N rows, or the whole table, makes every daily call re-read \
         your entire history — that shipped once and cost ~2 GB of egress a day before \
         anyone noticed, because duplicate rows are dropped on our side and the drain \
         reported success the whole time.\n\
         - Return rows with id > since, ORDERED BY id ASC, as JSON:\n\
         {{ \"events\": [ {{ \"id\": 123, \"kind\": \"pageview\", \"path\": \"/deals\", \
         \"referrer\": null, \"name\": null, \"visitorHash\": \"ab12…\", \
         \"at\": \"2026-07-29T15:04:05.000Z\", \"properties\": null, \"isBot\": false, \
         \"sessionId\": \"s1\", \"utmSource\": null, \"utmMedium\": null, \
         \"utmCampaign\": null, \"country\": null, \"device\": \"mobile\" }} ] }}\n\
         - The fields after `at` are optional: an older relay that omits them still drains \
         correctly, it simply carries no dimensions. Send them when you have them.\n\
         - `at` MUST be the row's created_at in ISO-8601 UTC. The daemon stores it verbatim; \
         if you send the current time instead, every chart collapses into one day.\n\
         - Ordering and the id > since filter are the entire correctness story — the daemon \
         re-requests from its last cursor after any failure.\n\n\
         4) The browser snippet (v3), injected on every page just before </head> (root layout \
         for Next.js/Astro/Remix, index.html for a Vite SPA). Besides pageviews it reports, on \
         its own and with no extra code: the viewport bucket, time on page and scroll depth, \
         Core Web Vitals (LCP, INP, CLS) and uncaught JS errors with URLs, emails and numbers \
         scrubbed out. No cookie, no IP, no persistent id.\n\n{snippet}\n\n\
         Paste it VERBATIM. In particular the endpoint must remain the relative path \
         \"{collect_path}\" exactly as written — echo that string back in your report. NEVER \
         substitute an absolute host: http://127.0.0.1:… beacons to each VISITOR'S own machine, \
         and any http:// URL is blocked as mixed content from an HTTPS page. The lastPath guard \
         is load-bearing; without it React Router's mount-time replaceState double-counts every \
         pageview.\n\n\
         If this app PRERENDERS or statically generates routes (headless Chrome at build time, \
         next export, astro build): (i) confirm the snippet survives into the built HTML for \
         every route — prerender post-processing sometimes strips <script> tags by regex, \
         written for some third-party provider but happy to eat this one too; and (ii) suppress \
         beacons during build-time renders, or each build records a phantom pageview per route.\n\n\
         CONFIG. Set BOTH of these on THE SERVICE THAT RUNS THIS APP'S SERVER PROCESS — not \
         the database service. On Railway/Render/Fly a project has several services and putting \
         them on Postgres looks completely correct while producing a 401 that is \
         indistinguishable from a wrong key. Redeploy/restart the service after adding them. \
         Both values are generated by Permagent; use them exactly as given:\n\n\
             PERMAGENT_ANALYTICS_KEY={secret}\n\
             PERMAGENT_ANALYTICS_SALT={visitor_salt}\n\n\
         On Vercel that is exactly these two commands, run once per environment \
         (repeat with `preview` and `development` if you deploy those):\n\n\
             vercel env add PERMAGENT_ANALYTICS_KEY production\n\
             vercel env add PERMAGENT_ANALYTICS_SALT production\n\n\
         Each prompts for the value; paste the matching one above. Then redeploy — \
         env changes do not apply to an existing deployment.\n\n\
         The KEY authenticates the drain. The SALT is what makes the visitor hash \
         non-reversible. Add both to .env.example as empty placeholders. NEVER commit the real \
         values.\n\n\
         RETENTION. The events table grows without bound — the drain is a read-only cursor and \
         never deletes. Add a prune step (e.g. delete rows older than 90 days) or state the \
         retention window you chose in your report.\n\n\
         VERIFY BEFORE YOU REPORT DONE. This is not optional and it is not a prose \
         checklist — it is one call that decides whether the install works:\n\n\
             POST <your-hub>/api/projects/<this-project>/analytics/first_party/verify\n\
             {{\"origin\": \"https://your-deployed-site\"}}\n\n\
         Run it against the DEPLOYED origin after the deploy finishes. It fetches the \
         served HTML, checks the Content-Security-Policy actually permits the snippet, \
         posts a real beacon, confirms one page load records exactly one pageview, and \
         exercises the drain with a correct AND a deliberately wrong key. It also checks that \
         the served snippet is the current version (`window.permagent.v = 3`, with this site's \
         opt-ins) and that a beacon carrying `b:1` is stored as a bot. It returns \
         pass/fail per assertion with what to change on each failure.\n\n\
         Do NOT report success because you got a drain URL, because the build passed, or \
         because you curled the collector yourself. Every failure mode here is silent — \
         fire-and-forget beacons, 202 responses, empty catch blocks, and a 401 that looks \
         identical whether the key is wrong, unset, or set on the wrong service. Two \
         previous installs were reported complete and were not; both would have been \
         caught by this call. If verification fails, fix and re-run until it passes, or \
         say plainly that it does not pass and which assertion failed.\n\n\
         REPORT PARTIAL WORK HONESTLY. If you finish only some of the four, say exactly which \
         — a committed snippet with no table, no endpoints and no migration looks like success \
         and produces silence.\n\n\
         MIGRATING OFF AN EXISTING PROVIDER. When you replace posthog.capture / mixpanel.track / \
         analytics.track calls, CARRY THE PROPERTIES ACROSS — they are the whole value of the \
         event. posthog.capture('list_item_added', {{ store: 'sobeys', price: 4.99 }}) becomes \
         permagent.event('list_item_added', {{ store: 'sobeys', price: 4.99 }}), NOT \
         permagent.event('list_item_added'). Dropping the second argument silently destroys the \
         data that answers every product question, and nothing will ever surface the loss. If \
         any call site's properties cannot be carried over, list it explicitly in your report.\n\n\
         TRAFFIC SOURCES. Do not emit `session_attribution` or `answer_engine_visit` events. \
         Permagent derives each session's source and medium on its own side from the session's \
         first pageview (its referrer plus the utm fields). A site that already emits \
         `session_attribution` from an earlier install can leave it in place; it still takes \
         precedence.\n\n\
         GOAL EVENTS. Permagent's Grow measures every recommendation against this site's \
         primary conversion, so make sure ONE outcome event exists, named object_action in \
         snake_case and fired when the outcome has really happened (after the server confirms \
         it, not on the button click): `signup_completed`, `order_completed` (with \
         {{ value, currency }}), `lead_submitted`, `subscription_started`. Fire it with \
         permagent.event(...) on the confirmation path, or write it server-side into the same \
         table. Add 2–4 step events before it (`signup_started`, `checkout_started`, \
         `cta_clicked` with a cta_id) so the funnel shows where people drop. Never put values in \
         names (`plan_viewed {{ plan }}`, not `pro_plan_viewed`). List the goal and step events \
         you added in your report.\n\n\
         {identity}{frustration}\n\n\
         WHERE THINGS GO, by stack (match the repo; these are the usual answers):\n\
         - Next.js app router: snippet in app/layout.tsx (next/script, strategy=afterInteractive \
         or a raw <script> in <head>); routes as app/api/permagent-analytics/{{collect,drain}}/route.ts; \
         CSP in next.config.js headers() or middleware.ts.\n\
         - Vite SPA + Express: snippet in index.html; routes on the Express app BEFORE the SPA \
         catch-all; CSP wherever helmet is configured.\n\
         - Astro: snippet in the base layout; routes as src/pages/api/…; CSP in the adapter or \
         host headers.\n\
         - Remix / React Router: snippet in root.tsx; routes as resource routes; CSP in \
         entry.server.tsx.\n\
         - SvelteKit: snippet in src/app.html; routes as +server.ts; CSP in svelte.config.js \
         (kit.csp).\n\
         - Rails: snippet in app/views/layouts/application.html.erb; routes + controller; CSP in \
         config/initializers/content_security_policy.rb.\n\
         - Django: snippet in the base template; a view + urls.py entry; CSP via django-csp.\n\
         - Laravel: snippet in resources/views/layouts/app.blade.php; routes/web.php or api.php; \
         CSP in middleware.\n\n\
         If this app has no server-side runtime at all (a purely static site), STOP and report \
         that — do not invent a third-party service or a serverless vendor to work around it.\n\n\
         VERIFY BEFORE REPORTING DONE — against the DEPLOYED origin, not localhost. Every \
         failure mode of this install is silent (fire-and-forget beacons, 202 responses, \
         empty catch blocks, a 401 that looks like a wrong key), so skipping this step is how \
         an install ships broken and looks finished.\n\
         - Fetch the deployed HTML for TWO different routes and confirm the snippet is in both, \
         with the relative endpoint intact.\n\
         - Confirm no CSP blocks it: either there is no script-src, or its hash/nonce covers \
         the snippet. Check the browser console for a Content Security Policy violation.\n\
         - Load a page and confirm the beacon POST returns 202 in the browser network tab, and \
         that a single load produces EXACTLY ONE pageview row (not two).\n\
         - Confirm a row actually landed: select the newest few rows from \
         permagent_analytics_events.\n\
         - Curl the drain with the key and confirm JSON comes back:\n\
           curl -s -H \"x-permagent-key: $PERMAGENT_ANALYTICS_KEY\" \
         '<deployed-origin>{drain_path}?since=0&limit=5'\n\
         - Curl it AGAIN with `since` set to the highest id that came back, and confirm \
         you get only newer rows (usually none). If the same rows come back a second \
         time, `since` is being ignored and the install is broken in the one way that \
         looks healthy from both ends.\n\
         - Confirm the drain returns 401 with a wrong key.\n\
         Paste the output of those checks into your report, then report the deployed origin and \
         the drain URL, which get pasted back into Permagent. REPORT THE URL WITH NO QUERY \
         STRING — `<deployed-origin>{drain_path}` and nothing else. The `?since=0&limit=5` above \
         is a smoke test, not the value to hand over: Permagent appends its own cursor, and a \
         pasted `?since=0` wins over it in every framework's searchParams, pinning every future \
         call to page one forever.\n\n\
         Permagent then runs the SAME assertions itself against the deployed origin before it \
         starts ingesting — fetching the HTML on two routes, reading the CSP, posting a real \
         beacon and exercising the drain with a correct and a wrong key. It reports pass/fail \
         per check. If your report and that run disagree, the run is right."
    )
}

/// Same-origin paths the generated relay uses. Fixed (not configurable) so the
/// prompt, the daemon's expectations, and the site's implementation can never
/// drift apart.
pub const COLLECT_PATH: &str = "/api/permagent-analytics/collect";
pub const DRAIN_PATH: &str = "/api/permagent-analytics/drain";

fn setup_response(
    config: Option<&FirstPartyConfig>,
    project: &Project,
    drain_secret: Option<&str>,
    receiving: bool,
) -> SetupResponse {
    match config {
        None => SetupResponse {
            enabled: false,
            site_key: None,
            ingest_base: None,
            ingest_url: None,
            snippet: None,
            agent_prompt: None,
            drain_url: None,
            drain_secret: None,
            visitor_salt: None,
            cursor: None,
            last_drain_at: None,
            last_error: None,
            receiving,
            snippet_version: SNIPPET_VERSION,
            frustration_clicks: false,
            identify: false,
        },
        Some(c) => {
            let options = SnippetOptions::of(c);
            // The install brief IS the deliverable: paste it into a coding
            // agent in the project's repo and it builds the site half.
            // Both credentials are minted here, so the brief the user pastes
            // is complete: nothing is left for the coding agent to invent.
            let visitor_salt = stored_visitor_salt(&project.id);
            let agent_prompt = drain_secret.map(|secret| {
                agent_prompt_for(
                    &project.name,
                    COLLECT_PATH,
                    DRAIN_PATH,
                    secret,
                    visitor_salt.as_deref().unwrap_or(""),
                    options,
                )
            });
            // Direct mode stays available for local dev (a browser on THIS
            // machine really can reach the daemon); it is simply never right
            // for a public site, which is what drain mode exists for.
            let ingest_url = c
                .ingest_base
                .as_deref()
                .map(|b| format!("{}/collect/{}", b.trim_end_matches('/'), c.site_key));
            SetupResponse {
                enabled: true,
                site_key: Some(c.site_key.clone()),
                ingest_base: c.ingest_base.clone(),
                ingest_url,
                snippet: Some(relay_snippet(COLLECT_PATH, options)),
                agent_prompt,
                drain_url: c.drain_url.clone(),
                drain_secret: drain_secret.map(str::to_owned),
                visitor_salt: visitor_salt.clone(),
                cursor: c.cursor.clone(),
                last_drain_at: c.last_drain_at.clone(),
                last_error: c.last_error.clone(),
                receiving,
                snippet_version: SNIPPET_VERSION,
                frustration_clicks: options.frustration_clicks,
                identify: options.identify,
            }
        }
    }
}

/// Base URL guess from the request's Host header — right for same-machine
/// dev, and the UI lets the user override it for anything public.
// Currently unused: callers derive the base URL from the stored project site
// URL instead of the request headers. Kept as the header-derivation fallback
// for a hosting setup where the site URL is not recorded.
#[allow(dead_code)]
fn base_from_headers(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| format!("http://{h}"))
}

async fn has_any_events<'e>(
    executor: impl sqlx::Executor<'e, Database = Sqlite>,
    project_id: &str,
) -> bool {
    // EXISTS stops at the first row; `count(*)` walked every row of the project.
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM analytics_events WHERE project_id = ?1)",
    )
    .bind(project_id)
    .fetch_one(executor)
    .await
    .unwrap_or(false)
}

/// `[start, end)` for the current window (ending at `now`) and the equivalent
/// immediately-preceding window of the same length.
///
/// Both are computed in UTC with a fixed-duration day count — `chrono::Duration`,
/// never a calendar month — so a window that spans a local DST transition or a
/// month boundary still shifts by exactly the number of days it covers, rather
/// than drifting by an hour or landing on the wrong day. `now` is a parameter
/// so this is unit-tested without depending on the wall clock.
type ComparisonWindow = (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>);

pub(crate) fn period_and_previous_window(
    now: chrono::DateTime<chrono::Utc>,
    days: u32,
) -> (ComparisonWindow, ComparisonWindow) {
    let end = now;
    let start = end - chrono::Duration::days(days as i64);
    // The previous window ends exactly where the current one starts, so the
    // two windows tile the timeline with no gap and no overlap.
    let previous_end = start;
    let previous_start = previous_end - chrono::Duration::days(days as i64);
    ((start, end), (previous_start, previous_end))
}

/// The previous window's pageviews and device signatures, or `None` when the
/// project has no event recorded before the CURRENT period even started —
/// there is genuinely no prior period yet (e.g. analytics went live inside
/// this same window), which is a different, honester state than "the prior
/// period was quiet" (a real, countable zero). Bot rows are excluded on the
/// same `includeBots` toggle as every other figure this route returns.
async fn previous_period_stats(
    conn: &mut sqlx::SqliteConnection,
    project_id: &str,
    days: u32,
    including_bots: bool,
) -> Result<Option<PreviousPeriod>, sqlx::Error> {
    // Both windows are in whole-date terms: `created_at >= datetime('now', '-N
    // days')` compared as text takes every row on the boundary date (a `T`
    // sorts above the space `datetime()` writes), and `created_at <
    // datetime('now', '-N days')` leaves that date out. The previous window is
    // therefore exactly the N dates before the current window's first date.
    // The current window also holds today so far, so against N whole dates it
    // is a little longer, by today's elapsed fraction of a day; that bias
    // (up to 1/N) is the same one the current window's own day-granular bound
    // has always had, and is accepted rather than mixing instant bounds in.
    let current_from = format!("-{days} days");
    let previous_from = format!("-{} days", u64::from(days) * 2);
    // Fixed fragment chosen from two literals, never user input — same
    // pattern as `bot_filter` throughout this file.
    let bot_filter = if including_bots {
        ""
    } else {
        " AND is_bot = 0"
    };
    // EXISTS, not `count(*)`: only "is there any row before the window" is
    // used, and counting walked every older row of the project.
    let has_prior_history: bool = sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS(SELECT 1 FROM analytics_events
          WHERE project_id = ?1 AND created_at < datetime('now', ?2){bot_filter})"
    )))
    .bind(project_id)
    .bind(&current_from)
    .fetch_one(&mut *conn)
    .await?;
    if !has_prior_history {
        return Ok(None);
    }

    let (pageviews, device_signatures): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT coalesce(sum(kind = 'pageview'), 0),
                count(DISTINCT CASE WHEN kind = 'pageview' THEN visitor_hash END)
           FROM analytics_events
          WHERE project_id = ?1
            AND created_at >= datetime('now', ?2) AND created_at < datetime('now', ?3){bot_filter}"
    )))
    .bind(project_id)
    .bind(&previous_from)
    .bind(&current_from)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Some(PreviousPeriod {
        pageviews,
        device_signatures,
    }))
}

/// A read inside the cached computation that must not be swallowed: a failed
/// sub-query made a zero or an empty list look like an answer, and the whole
/// result was then cached as a success. The computation fails instead, and
/// nothing is stored.
fn strict<T>(read: Result<T, sqlx::Error>, what: &str) -> Result<T, StatusCode> {
    read.map_err(|e| {
        tracing::warn!("first-party analytics {what} failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

// ── Protected handlers ───────────────────────────────────────────────────────

async fn get_setup(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    _headers: HeaderMap,
) -> Result<Json<SetupResponse>, StatusCode> {
    let (pool, project) = project_and_pool(&state, &project_id).await?;
    let config = config_from_project(&project);
    let receiving = has_any_events(&pool, &project.id).await;
    let secret = stored_drain_secret(&project.id);
    Ok(Json(setup_response(
        config.as_ref(),
        &project,
        secret.as_deref(),
        receiving,
    )))
}

/// The project's drain secret, minted on first read so the install brief always
/// carries one (the user should never have to invent a credential).
/// The project's visitor-hash salt, minting one on first read. Same
/// mint-on-demand shape as the drain secret so enabling analytics produces a
/// complete, pasteable configuration in one step.
fn stored_visitor_salt(project_id: &str) -> Option<String> {
    let key = visitor_salt_key(project_id);
    if let Ok(existing) = permagent::config::Config::global().get_secret::<String>(&key) {
        if !existing.is_empty() {
            return Some(existing);
        }
    }
    let bytes: [u8; 32] = rand::random();
    let minted = hex::encode(bytes);
    match permagent::config::Config::global().set_secret(&key, &minted) {
        Ok(_) => Some(minted),
        Err(e) => {
            tracing::warn!("could not persist analytics visitor salt: {e}");
            None
        }
    }
}

fn stored_drain_secret(project_id: &str) -> Option<String> {
    let key = drain_secret_key(project_id);
    if let Ok(existing) = permagent::config::Config::global().get_secret::<String>(&key) {
        if !existing.is_empty() {
            return Some(existing);
        }
    }
    let bytes: [u8; 32] = rand::random();
    let minted = hex::encode(bytes);
    match permagent::config::Config::global().set_secret(&key, &minted) {
        Ok(_) => Some(minted),
        Err(e) => {
            tracing::warn!("could not persist analytics drain secret: {e}");
            None
        }
    }
}

/// Mint a NEW drain secret, replacing the current one.
///
/// There was no rotation path at all, which matters more than usual here: the
/// secret is embedded in the install brief, so it lands in the coding agent's
/// transcript, its context window and often its tool logs. A credential that
/// has been through a third-party model's context should be rotatable without
/// tearing the whole install down.
///
/// Rotating INVALIDATES the deployed site until the new value is set on the
/// app service and it redeploys — draining will 401 in the meantime, which the
/// UI already surfaces. The response carries the fresh brief to paste.
async fn rotate_drain_secret(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<SetupResponse>, StatusCode> {
    let (pool, project) = project_and_pool(&state, &project_id).await?;
    let config = config_from_project(&project).ok_or(StatusCode::NOT_FOUND)?;
    let bytes: [u8; 32] = rand::random();
    let minted = hex::encode(bytes);
    permagent::config::Config::global()
        .set_secret(&drain_secret_key(&project.id), &minted)
        .map_err(|e| {
            tracing::warn!("could not rotate analytics drain secret: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    tracing::info!(
        target: "permagentd::analytics",
        project = %project.name,
        "analytics drain secret rotated — the deployed site will 401 until the new value is set"
    );
    let receiving = has_any_events(&pool, &project.id).await;
    Ok(Json(setup_response(
        Some(&config),
        &project,
        Some(minted.as_str()),
        receiving,
    )))
}

/// Build one drain page request from the configured drain URL.
///
/// The configured URL is whatever the operator pasted, and the install brief's
/// verification example is `…/drain?since=0&limit=5`; pasting that verbatim
/// (Evntally, 2026-08-13) produced `?since=0&limit=500&since=506&limit=500`.
/// Every framework's `searchParams.get` returns the FIRST value, so the relay
/// served ids 1..500 on every tick, `INSERT OR IGNORE` swallowed them, and the
/// project reported a clean drain with `lastError: null` while its data
/// silently stopped the day the table crossed one page. Any `since`/`limit`
/// already on the URL is therefore ours to own: drop them, then append the
/// cursor. Unrelated params (a routing token, say) are preserved.
pub(crate) fn drain_page_url(drain_url: &str, since: &str, limit: u32) -> String {
    let base = strip_cursor_params(drain_url);
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}since={since}&limit={limit}")
}

/// Remove `since` and `limit` from a drain URL's query, keeping everything
/// else. Falls back to the input untouched if it does not parse as a URL — the
/// poller then fails loudly on the request instead of us guessing here.
pub(crate) fn strip_cursor_params(drain_url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(drain_url) else {
        return drain_url.to_string();
    };
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| k != "since" && k != "limit")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    parsed.set_query(None);
    if !kept.is_empty() {
        let mut q = parsed.query_pairs_mut();
        for (k, v) in &kept {
            q.append_pair(k, v);
        }
    }
    parsed.to_string()
}

/// `POST …/analytics/first_party/drain` — configure the drain target and/or
/// run a drain pass right now. It is the ONE manual entry point into the
/// relay, and it does both things because the user only ever wants one of two
/// outcomes from it: "start ingesting from this URL" (setup) or "go and get my
/// numbers" (the panel's Refresh button).
///
/// Running the pass here is not a nicety. The background loop drains each site
/// once a day and nothing faster (`analytics_drain::POLL_INTERVAL` — a poller
/// on a shorter timer stops the site's database ever scaling to zero, which
/// cost $91 in August 2026). This route is deliberately NOT subject to that
/// pacing: the whole schedule is affordable because the user can always ask.
///
/// Body semantics, and the trap they close: `drainUrl` ABSENT (or no body at
/// all) means "leave the target alone, just drain" — that is what Refresh
/// sends. An explicit empty string means "clear it and stop ingesting". Those
/// used to be the same thing, so a bodyless POST silently wiped the config.
///
/// Failures are reported as a 200 with `lastError` set rather than a 5xx, the
/// convention this panel is built on: the UI must be able to render "drain
/// failing" honestly instead of an opaque error. The response is re-read after
/// the pass, so the caller sees the new cursor, timestamp and error in one
/// round trip.
async fn set_drain(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    body: Option<Json<SetDrainRequest>>,
) -> Result<Json<SetupResponse>, StatusCode> {
    let (pool, project) = project_and_pool(&state, &project_id).await?;
    // Some(Some(url)) = set it, Some(None) = clear it, None = leave it alone.
    let requested: Option<Option<String>> = body.and_then(|Json(b)| b.drain_url).map(|s| {
        let s = s.trim().to_string();
        // The poller owns the cursor params; a pasted verification URL that
        // carries `?since=0&limit=…` must not pin every request to page one.
        (!s.is_empty()).then(|| strip_cursor_params(&s))
    });

    if let Some(Some(url)) = requested.as_ref() {
        // Reject anything the poller could not use, loudly, at config time —
        // a bad URL discovered only by a silent background failure is the worst
        // version of this.
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }

    let mut config = config_from_project(&project).ok_or(StatusCode::NOT_FOUND)?;
    if let Some(requested) = requested {
        // A changed target is a different data source; reset the watermark so
        // the new site is drained from its beginning rather than from a stale
        // cursor.
        if config.drain_url != requested {
            config.cursor = None;
            config.last_error = None;
        }
        config.drain_url = requested;
    }

    let updated = write_config(&pool, project, &config).await?;

    // Then pull, immediately. A project with no URL configured yet returns
    // Ok(None) and this is a no-op, which is exactly right for the setup call
    // that just cleared the target.
    if let Err(e) = crate::analytics_drain::drain_now(&pool, &updated).await {
        tracing::warn!(target: "analytics_drain", "on-demand drain failed: {e}");
    }

    // Re-read: the pass wrote cursor/lastDrainAt/lastError into the metadata
    // bag, so `config` above is already stale.
    let updated = projects::get_project_by_id_or_slug(&pool, &project_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let config = config_from_project(&updated);
    let receiving = has_any_events(&pool, &updated.id).await;
    let secret = stored_drain_secret(&updated.id);
    Ok(Json(setup_response(
        config.as_ref(),
        &updated,
        secret.as_deref(),
        receiving,
    )))
}

/// Read-modify-write the project's metadata bag, preserving sibling keys.
async fn write_config(
    pool: &Pool<Sqlite>,
    project: Project,
    config: &FirstPartyConfig,
) -> Result<Project, StatusCode> {
    let id = project.id.clone();
    let written = write_config_quiet(pool, project, config).await?;
    invalidate_stats_cache(&id);
    Ok(written)
}

/// [`write_config`] without dropping the project's cached stats.
async fn write_config_quiet(
    pool: &Pool<Sqlite>,
    project: Project,
    config: &FirstPartyConfig,
) -> Result<Project, StatusCode> {
    let mut metadata = if project.metadata_json.is_object() {
        project.metadata_json.clone()
    } else {
        serde_json::json!({})
    };
    metadata.as_object_mut().expect("object ensured").insert(
        METADATA_KEY.to_string(),
        serde_json::to_value(config).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    );
    let id = project.id.clone();
    let written = projects::update_project(
        pool,
        &id,
        UpdateProject {
            metadata_json: Some(metadata),
            ..Default::default()
        },
    )
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .unwrap_or(project);
    Ok(written)
}

/// `POST …/analytics/first_party/options` — the per-site snippet opt-ins
/// (rage/dead clicks, `identify`). The response carries the re-baked snippet
/// and brief; the site picks the change up when they are re-copied.
async fn set_snippet_options(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(req): Json<SetOptionsRequest>,
) -> Result<Json<SetupResponse>, StatusCode> {
    let (pool, project) = project_and_pool(&state, &project_id).await?;
    let mut config = config_from_project(&project).ok_or(StatusCode::NOT_FOUND)?;
    if let Some(on) = req.frustration_clicks {
        config.frustration_clicks = on;
    }
    if let Some(on) = req.identify {
        config.identify = on;
    }
    let updated = write_config(&pool, project, &config).await?;
    tracing::info!(
        target: "permagentd::analytics",
        project = %updated.name,
        frustration_clicks = config.frustration_clicks,
        identify = config.identify,
        "analytics snippet opt-ins changed"
    );
    let receiving = has_any_events(&pool, &updated.id).await;
    let secret = stored_drain_secret(&updated.id);
    Ok(Json(setup_response(
        Some(&config),
        &updated,
        secret.as_deref(),
        receiving,
    )))
}

async fn enable_first_party(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    _headers: HeaderMap,
    body: Option<Json<EnableRequest>>,
) -> Result<Json<SetupResponse>, StatusCode> {
    let (pool, project) = project_and_pool(&state, &project_id).await?;
    let requested_base = body
        .and_then(|Json(b)| b.ingest_base)
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty());

    let mut config = config_from_project(&project).unwrap_or_else(|| FirstPartyConfig {
        site_key: mint_site_key(),
        ingest_base: None,
        drain_url: None,
        cursor: None,
        last_drain_at: None,
        last_error: None,
        relay_latest_id: None,
        frustration_clicks: false,
        identify: false,
    });
    if requested_base.is_some() {
        config.ingest_base = requested_base;
    }

    // Read-modify-write the metadata bag, preserving unrelated keys.
    let mut metadata = if project.metadata_json.is_object() {
        project.metadata_json.clone()
    } else {
        serde_json::json!({})
    };
    metadata.as_object_mut().expect("object ensured").insert(
        METADATA_KEY.to_string(),
        serde_json::to_value(&config).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    );
    let updated = projects::update_project(
        &pool,
        &project.id,
        UpdateProject {
            metadata_json: Some(metadata),
            ..Default::default()
        },
    )
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .unwrap_or(project);
    invalidate_stats_cache(&updated.id);

    let receiving = has_any_events(&pool, &updated.id).await;
    let secret = stored_drain_secret(&updated.id);
    Ok(Json(setup_response(
        Some(&config),
        &updated,
        secret.as_deref(),
        receiving,
    )))
}

#[derive(Debug, Deserialize)]
struct StatsQuery {
    #[serde(default)]
    days: Option<u32>,
    /// Include traffic classified as automated. Off by default — crawler
    /// traffic on an SEO-heavy site otherwise dominates every figure.
    #[serde(default)]
    include_bots: Option<bool>,
    /// `1` / `true`: compute now, joining a computation already running, and
    /// never answer from an older one (the Refresh button).
    #[serde(default)]
    fresh: Option<String>,
}

/// Query for `/analytics/first_party/funnel`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FunnelQuery {
    /// Ordered, comma-separated steps: `/pricing,event:checkout_started,event:purchase`.
    steps: String,
    days: Option<i64>,
    include_bots: Option<bool>,
    /// Property holding a numeric amount on the final step, e.g. `value`.
    /// Named rather than assumed, because a site's field might be `amount`
    /// or `total` and silently reading the wrong one would misreport revenue.
    value_key: Option<String>,
    /// Optional first-touch traffic source filter (e.g. `google`, `chatgpt`).
    source: Option<String>,
    /// Optional first-touch medium filter (e.g. `organic`, `aeo`, `social`).
    medium: Option<String>,
    /// What one "user" IS: `session` (default, first-party session id) or
    /// `visitor` (daily-rotating device hash). Explicit because the two give
    /// materially different numbers and a funnel with an unnamed denominator
    /// cannot be checked by anyone.
    identity: Option<String>,
}

/// Query for `/analytics/first_party/step_options`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StepOptionsQuery {
    days: Option<i64>,
    include_bots: Option<bool>,
}

/// The event names and paths this project has ACTUALLY recorded, so the funnel
/// builder offers real steps.
///
/// A hardcoded list of "common" event names is worse than useless here: every
/// project names its own events (`list_item_added`, `shopping_plan_viewed`,
/// `cta_click`), and offering names that were never sent produces funnels that
/// are empty for reasons the user cannot see.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StepOptions {
    /// Distinct `kind='event'` names, most frequent first.
    events: Vec<NamedCount>,
    /// Distinct pageview paths, most frequent first.
    paths: Vec<NamedCount>,
    period_days: i64,
    including_bots: bool,
}

async fn first_party_step_options(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(q): Query<StepOptionsQuery>,
) -> Result<Json<StepOptions>, StatusCode> {
    let (pool, project) = project_and_pool(&state, &project_id).await?;
    let resolved_id = project.id.as_str();
    let days = q.days.unwrap_or(30).clamp(1, 365);
    let since = format!("-{days} days");
    let including_bots = q.include_bots.unwrap_or(false);
    // Fixed fragment chosen from two literals, never user input.
    let bot_filter = if including_bots {
        ""
    } else {
        " AND is_bot = 0"
    };

    async fn options(
        pool: &Pool<Sqlite>,
        sql: &str,
        project_id: &str,
        since: &str,
    ) -> Vec<NamedCount> {
        // Both call sites below build `sql` from fixed literal fragments plus
        // the `bot_filter` literal chosen from two hardcoded options — no
        // external data reaches the SQL text; project_id/since are bound.
        sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(sql))
            .bind(project_id)
            .bind(since)
            .fetch_all(pool)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(name, count)| NamedCount { name, count })
            .collect()
    }

    // 200 is a deliberate ceiling, not a round number: it is far past what any
    // real site names by hand, and it keeps a runaway autocapture bug from
    // rendering a dropdown with ten thousand entries. Snippet v3's own
    // telemetry is not a funnel step, and would top the list.
    let telemetry = telemetry_names_sql();
    let events = options(
        &pool,
        &format!(
            "SELECT name, count(*) FROM analytics_events
             WHERE project_id = ?1 AND kind = 'event' AND name IS NOT NULL AND name <> ''
               AND name NOT IN ({telemetry})
               AND created_at >= datetime('now', ?2){bot_filter}
             GROUP BY name ORDER BY count(*) DESC LIMIT 200"
        ),
        resolved_id,
        &since,
    )
    .await;
    let paths = options(
        &pool,
        &format!(
            "SELECT path, count(*) FROM analytics_events
             WHERE project_id = ?1 AND kind = 'pageview'
               AND created_at >= datetime('now', ?2){bot_filter}
             GROUP BY path ORDER BY count(*) DESC LIMIT 200"
        ),
        resolved_id,
        &since,
    )
    .await;

    Ok(Json(StepOptions {
        events,
        paths,
        period_days: days,
        including_bots,
    }))
}

/// Where visitors drop out of a funnel, and what completing it is worth.
///
/// The rows already carry everything needed — named events, first-party session
/// ids and properties — so this is pure analysis over what the collector
/// stores. Sequencing lives in `analytics_funnel`, where it is unit-tested
/// against the ways a funnel can lie (out-of-order hits, repeat visits,
/// later steps exceeding earlier ones).
async fn first_party_funnel(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(q): Query<FunnelQuery>,
) -> Result<Json<funnel::Funnel>, StatusCode> {
    let (pool, project) = project_and_pool(&state, &project_id).await?;
    let resolved_id = project.id.as_str();

    let steps: Vec<funnel::Step> = q.steps.split(',').filter_map(funnel::Step::parse).collect();
    if steps.is_empty() || steps.len() > 8 {
        // A funnel with no steps is meaningless; more than eight is almost
        // always a mistaken query string, and each step costs a scan.
        return Err(StatusCode::BAD_REQUEST);
    }

    let days = q.days.unwrap_or(30).clamp(1, 365);
    let since = format!("-{days} days");
    let include_bots = q.include_bots.unwrap_or(false);
    let identity = funnel::Identity::parse(q.identity.as_deref().unwrap_or("session"));

    // One scan for all steps; the step each row satisfies is resolved in Rust.
    // `is_bot` comes back rather than being filtered in SQL so the bot rows that
    // WOULD have matched a step can be counted and reported — an excluded row
    // nobody can see is how a filtered funnel starts reading as a real one.
    let sql = "SELECT session_id, visitor_hash, kind, path, name, created_at, properties, is_bot
         FROM analytics_events
         WHERE project_id = ?1 AND created_at >= datetime('now', ?2)
         ORDER BY created_at";
    let rows = sqlx::query_as::<
        _,
        (
            Option<String>,
            Option<String>,
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            i64,
        ),
    >(sql)
    .bind(resolved_id)
    .bind(&since)
    .fetch_all(&pool)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // First-touch source/medium per session — same map as Traffic sources —
    // so funnels can slice by traffic source for every drained project.
    let traffic =
        attribution::rollup_traffic_sources(&pool, resolved_id, &since, include_bots).await;
    let allowed = attribution::sessions_matching(
        &traffic.by_session,
        q.source.as_deref(),
        q.medium.as_deref(),
    );

    let value_key = q.value_key.unwrap_or_else(|| "value".to_string());
    let mut touches = Vec::new();
    let mut excluded = funnel::Excluded::default();

    for (session_id, visitor_hash, kind, path, name, created_at, properties, is_bot) in rows {
        let matched = steps.iter().position(|s| match s {
            funnel::Step::Path { value } => kind == "pageview" && &path == value,
            funnel::Step::Event { value } => {
                kind == "event" && name.as_deref() == Some(value.as_str())
            }
        });
        let Some(step_index) = matched else { continue };
        // Counted only for rows that would OTHERWISE have mattered — tallying
        // every unrelated pageview would make both exclusion figures useless as
        // confidence signals.
        if is_bot != 0 && !include_bots {
            excluded.bots += 1;
            continue;
        }
        let id = match identity {
            funnel::Identity::Session => session_id.clone(),
            funnel::Identity::Visitor => visitor_hash,
        };
        let Some(id) = id else {
            excluded.no_identity += 1;
            continue;
        };
        // Traffic-source attribution is keyed by SESSION, so it can only filter
        // rows that have one — regardless of which identity sequences the funnel.
        if let Some(ref allow) = allowed {
            match session_id {
                Some(ref s) if allow.contains(s) => {}
                _ => continue,
            }
        }
        let value = properties
            .as_deref()
            .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok())
            .and_then(|v| v.get(&value_key).and_then(|n| n.as_f64()));
        // Timestamps are stored RFC3339 (both `…Z` and `…+00:00` appear, from
        // direct collect and from drained relays). An unparseable one costs the
        // time-between-steps figure for that row, never its place in the order.
        let at_ms = chrono::DateTime::parse_from_rfc3339(&created_at)
            .ok()
            .map(|dt| dt.timestamp_millis());
        touches.push(funnel::Touch {
            identity: id,
            step_index,
            at: created_at,
            at_ms,
            value,
        });
    }

    Ok(Json(funnel::compute(&steps, &touches, excluded, identity)))
}

/// Events a project received in the last five minutes.
///
/// `created_at` is stored as RFC 3339 text (`2026-12-17T08:00:00.000Z`, or
/// `…+00:00`, with a `T`), while SQLite's `datetime()` writes a space. Compared
/// as text, `'T'` sorts above `' '`, so every row from earlier the same UTC day
/// counted as "in the last 5 minutes". The raw-column bound below is a
/// superset that the `(project_id, created_at)` index can range over: a bare
/// date sorts below every timestamp on that date, whichever separator (`T` or
/// the space the drain stores verbatim from a relay) the row uses, and 14 hours
/// of margin covers any UTC offset. The exact test is on the parsed instant.
const EVENTS_LAST_5M_SQL: &str = "SELECT count(*) FROM analytics_events
     WHERE project_id = ?1
       AND created_at >= date('now', '-5 minutes', '-14 hours')
       AND julianday(created_at) >= julianday('now', '-5 minutes')";

async fn count_events_last_5m(conn: &mut sqlx::SqliteConnection, project_id: &str) -> Option<i64> {
    sqlx::query_scalar(EVENTS_LAST_5M_SQL)
        .bind(project_id)
        .fetch_one(conn)
        .await
        .ok()
}

/// Put the figures that must never be old onto a (possibly cached) result:
/// the live counter, whether the collector is receiving, and the drain state
/// from the project as it is now. Each is one indexed read or a field of the
/// project already loaded; none touches the window the aggregates scan.
async fn overlay_live_fields(pool: &Pool<Sqlite>, project: &Project, stats: &mut FirstPartyStats) {
    let config = config_from_project(project);
    stats.enabled = config.is_some();
    stats.last_drain_at = config.as_ref().and_then(|c| c.last_drain_at.clone());
    stats.drain_lag_events = config.as_ref().and_then(drain_lag_events);
    match pool.acquire().await {
        Ok(mut conn) => {
            stats.events_last_5m = count_events_last_5m(&mut conn, &project.id).await;
            stats.receiving = stats.pageviews > 0 || has_any_events(&mut *conn, &project.id).await;
        }
        // Not read: unknown, rather than the cached count presented as live.
        Err(_) => stats.events_last_5m = None,
    }
}

/// The per-request window table (see `app_views::materialize_analytics_window`).
const WINDOW: &str = app_views::ANALYTICS_WINDOW_TABLE;

async fn first_party_stats(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(q): Query<StatsQuery>,
) -> Result<Json<FirstPartyStats>, StatusCode> {
    let (pool, project) = project_and_pool(&state, &project_id).await?;
    let days = q.days.unwrap_or(30).clamp(1, 365);
    let including_bots = q.include_bots.unwrap_or(false);
    let key = (project.id.clone(), days, including_bots);
    let fresh = matches!(q.fresh.as_deref(), Some("1" | "true"));
    let live_pool = pool.clone();
    let live_project = project.clone();
    // Overlapping requests for the same figures share one computation, and a
    // repeat view inside the cache window costs nothing: the aggregate reads a
    // million-row window, and on a busy daemon the UI's own retries used to
    // stack dozens of them (see `SingleFlight`).
    //
    // The aggregates may be served from an earlier computation (and say so in
    // `refreshing`); what is live is read on every request.
    let failure_key = key.clone();
    let (mut stats, refreshing) = if fresh {
        // The Refresh button: computed now, never from the cache, and never
        // by joining a run that began before the latest drain marked it stale.
        let stats = STATS_FLIGHT
            .get_or_compute_current(key, move || {
                compute_first_party_stats(pool, project, days, including_bots)
            })
            .await?;
        (stats, false)
    } else {
        STATS_FLIGHT
            .get_or_compute_marked(key, stats_cache_ttl(), stats_max_stale(), move || {
                compute_first_party_stats(pool, project, days, including_bots)
            })
            .await?
    };
    overlay_live_fields(&live_pool, &live_project, &mut stats).await;
    stats.refreshing = refreshing;
    stats.refresh_error = if refreshing {
        STATS_FLIGHT.last_refresh_failure(&failure_key)
    } else {
        None
    };
    Ok(Json(stats))
}

/// Compute the Analytics tab's default figures ahead of the first view, so the
/// first open after a restart is served from the cache.
pub async fn prewarm_stats(pool: Pool<Sqlite>, project: Project, days: u32, including_bots: bool) {
    let key = (project.id.clone(), days, including_bots);
    let _ = STATS_FLIGHT
        .get_or_compute_marked(key, stats_cache_ttl(), stats_max_stale(), move || {
            compute_first_party_stats(pool, project, days, including_bots)
        })
        .await;
}

/// How long a computed stats result is served as current. The figures are daily
/// aggregates over days of traffic; the live ones (events in the last 5
/// minutes, receiving, drain state) are read on every request, and a drain
/// pass marks the result stale sooner (see `mark_stats_stale`). `computedAt`
/// states the age. Zero under test so each test reads its own fresh rows (the
/// single-flight behaviour is tested directly).
fn stats_cache_ttl() -> std::time::Duration {
    #[cfg(test)]
    if let Some((ttl, _)) = *test_windows().lock().unwrap_or_else(|e| e.into_inner()) {
        return ttl;
    }
    if cfg!(test) {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_secs(10 * 60)
    }
}

/// How old a computed result may be and still be served at once while a
/// refresh runs behind it. The stats read costs seconds on a project holding
/// a million rows; the figures are daily aggregates and `computedAt` states
/// the age, so showing the last result immediately beats a spinner.
fn stats_max_stale() -> std::time::Duration {
    #[cfg(test)]
    if let Some((_, max_stale)) = *test_windows().lock().unwrap_or_else(|e| e.into_inner()) {
        return max_stale;
    }
    if cfg!(test) {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_secs(6 * 60 * 60)
    }
}

/// Test-only override of the two windows above, so the stale path the
/// handler takes in production can be exercised. Tests that set it are
/// `#[serial]` and clear it afterwards.
#[cfg(test)]
fn test_windows() -> &'static std::sync::Mutex<Option<(std::time::Duration, std::time::Duration)>> {
    static WINDOWS: std::sync::Mutex<Option<(std::time::Duration, std::time::Duration)>> =
        std::sync::Mutex::new(None);
    &WINDOWS
}

/// Longest one stats computation may run before the callers waiting on it get
/// an error (and a later request starts afresh).
const STATS_COMPUTE_LIMIT: std::time::Duration = app_views::ANALYTICS_READ_LIMIT;

type StatsKey = (String, u32, bool);

/// Bounded with the other readers of the events table (`observe_app`, the
/// growth diagnosis) through one shared semaphore.
static STATS_FLIGHT: std::sync::LazyLock<SingleFlight<StatsKey, FirstPartyStats, StatusCode>> =
    std::sync::LazyLock::new(|| {
        SingleFlight::new(
            app_views::analytics_read_permits().clone(),
            STATS_COMPUTE_LIMIT,
            StatusCode::INTERNAL_SERVER_ERROR,
        )
    });

/// Drop every cached stats result for a project (its configuration or site
/// changed, so `enabled`, `receiving`, the drain fields and the site host may
/// all differ).
pub fn invalidate_stats_cache(project_id: &str) {
    STATS_FLIGHT.invalidate(|key| key.0 == project_id);
}

/// New analytics rows arrived for a project (a drain pass): keep its cached
/// aggregates but have the next view refresh them behind the old figures.
pub fn mark_stats_stale(project_id: &str) {
    STATS_FLIGHT.mark_stale(|key| key.0 == project_id);
}

/// Analytics rows were deleted (the retention prune): keep every cached result
/// but have each refreshed on its next view.
pub fn mark_all_stats_stale() {
    STATS_FLIGHT.mark_stale(|_| true);
}

/// Single-flight computation with a short result cache, keyed by `K`.
///
/// * Concurrent callers for one key share one computation and its outcome,
///   an error included: waiters do not each recompute in turn. An error is
///   never kept, so a caller arriving afterwards computes afresh.
/// * The computation runs in its own task, so a caller that goes away (client
///   disconnect) neither cancels it for the others nor starts another. A panic
///   or the time limit turns into `on_failure` for the waiters.
/// * Only successes are cached, and a computation that began before an
///   `invalidate` does not store its (older) result. The epoch check, the
///   store and `invalidate` share one lock per key.
/// * Computations across all keys hold one permit from `permits`.
struct SingleFlight<K, V, E> {
    slots: std::sync::Mutex<std::collections::HashMap<K, SharedSlot<V, E>>>,
    permits: Arc<tokio::sync::Semaphore>,
    limit: std::time::Duration,
    on_failure: E,
}

type Outcome<V, E> = Option<Result<V, E>>;
type SharedSlot<V, E> = Arc<std::sync::Mutex<Slot<V, E>>>;

/// A computation in progress. Callers join it only while it belongs to the
/// slot's current epoch: after an `invalidate` (new events were pulled, the
/// project changed) it may be reading older data.
struct Running<V, E> {
    run: u64,
    epoch: u64,
    /// The slot's `marks` when this run began: a run that began before the
    /// latest `mark_stale` may have read rows from before the drain.
    marks: u64,
    rx: tokio::sync::watch::Receiver<Outcome<V, E>>,
}

struct Slot<V, E> {
    /// When the cached value was READ (the run's start), the value, and the
    /// slot's `marks` as that read began.
    cached: Option<(std::time::Instant, V, u64)>,
    /// Bumped by `mark_stale`: a value read before it is still served (and
    /// refreshed) but no longer counts as fresh.
    marks: u64,
    /// When the last run failed (and the wall-clock time, for the response),
    /// until one succeeds. A stale value is not refreshed again for
    /// [`REFRESH_RETRY_AFTER`] after a failure.
    failed: Option<(std::time::Instant, String)>,
    running: Option<Running<V, E>>,
    epoch: u64,
    next_run: u64,
}

/// After a failed refresh, how long a stale value is served before another
/// background refresh is tried.
const REFRESH_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// Slots kept before idle ones (nothing running, cache expired) are pruned.
const SLOT_PRUNE_ABOVE: usize = 64;

impl<K, V, E> SingleFlight<K, V, E>
where
    K: std::hash::Hash + Eq + Clone + Send + 'static,
    V: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + 'static,
{
    fn new(
        permits: Arc<tokio::sync::Semaphore>,
        limit: std::time::Duration,
        on_failure: E,
    ) -> Self {
        Self {
            slots: std::sync::Mutex::new(std::collections::HashMap::new()),
            permits,
            limit,
            on_failure,
        }
    }

    #[cfg(test)]
    async fn get_or_compute<F, Fut>(
        &self,
        key: K,
        ttl: std::time::Duration,
        compute: F,
    ) -> Result<V, E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<V, E>> + Send + 'static,
    {
        self.get_or_compute_stale(key, ttl, ttl, compute).await
    }

    /// [`Self::get_or_compute`], but a cached value older than `ttl` and
    /// younger than `max_stale` is returned at once while one run refreshes it
    /// in the background (shared by every caller that arrives meanwhile). A
    /// value past `max_stale`, or none, is computed with the caller waiting.
    /// `invalidate` still drops the value outright: what it covers (project
    /// configuration, deleted rows) must not be served from before the change.
    #[cfg(test)]
    async fn get_or_compute_stale<F, Fut>(
        &self,
        key: K,
        ttl: std::time::Duration,
        max_stale: std::time::Duration,
        compute: F,
    ) -> Result<V, E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<V, E>> + Send + 'static,
    {
        self.get_or_compute_marked(key, ttl, max_stale, compute)
            .await
            .map(|(value, _)| value)
    }

    /// [`Self::get_or_compute_stale`], also saying whether the value returned
    /// is an older one served while a refresh runs (`true`).
    async fn get_or_compute_marked<F, Fut>(
        &self,
        key: K,
        ttl: std::time::Duration,
        max_stale: std::time::Duration,
        compute: F,
    ) -> Result<(V, bool), E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<V, E>> + Send + 'static,
    {
        self.lookup(key, ttl, max_stale, false, compute).await
    }

    /// A value computed now: never the cache, and never a run that began
    /// before the latest `mark_stale` or `invalidate` (the Refresh button).
    async fn get_or_compute_current<F, Fut>(&self, key: K, compute: F) -> Result<V, E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<V, E>> + Send + 'static,
    {
        self.lookup(
            key,
            std::time::Duration::ZERO,
            std::time::Duration::ZERO,
            true,
            compute,
        )
        .await
        .map(|(value, _)| value)
    }

    /// When the last background refresh of `key` failed (RFC 3339), if it did
    /// and none has succeeded since.
    fn last_refresh_failure(&self, key: &K) -> Option<String> {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let slot = slots.get(key)?;
        let st = slot.lock().unwrap_or_else(|e| e.into_inner());
        st.failed.as_ref().map(|(_, at)| at.clone())
    }

    async fn lookup<F, Fut>(
        &self,
        key: K,
        ttl: std::time::Duration,
        max_stale: std::time::Duration,
        current_only: bool,
        compute: F,
    ) -> Result<(V, bool), E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<V, E>> + Send + 'static,
    {
        let slot = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            if slots.len() > SLOT_PRUNE_ABOVE {
                // The cache's own windows (the same under every caller), so a
                // `fresh=1` request passing zero cannot evict other projects'
                // values, and a value past max-stale is not kept for nothing.
                let keep = stats_cache_ttl().max(stats_max_stale());
                slots.retain(|_, slot| {
                    let st = slot.lock().unwrap_or_else(|e| e.into_inner());
                    st.running.is_some()
                        || st
                            .cached
                            .as_ref()
                            .is_some_and(|(at, _, _)| at.elapsed() < keep)
                });
            }
            slots
                .entry(key)
                .or_insert_with(|| {
                    Arc::new(std::sync::Mutex::new(Slot {
                        cached: None,
                        marks: 0,
                        failed: None,
                        running: None,
                        epoch: 0,
                        next_run: 0,
                    }))
                })
                .clone()
        };

        let (mut rx, run_marks) = {
            let mut st = slot.lock().unwrap_or_else(|e| e.into_inner());
            let mut stale = None;
            if let Some((at, v, marks)) = &st.cached {
                let age = at.elapsed();
                if age < ttl && *marks == st.marks {
                    return Ok((v.clone(), false));
                }
                if age < max_stale {
                    stale = Some(v.clone());
                }
            }
            // A stale value is not refreshed again right after a refresh failed.
            let backing_off = stale.is_some()
                && st
                    .failed
                    .as_ref()
                    .is_some_and(|(at, _)| at.elapsed() < REFRESH_RETRY_AFTER);
            if backing_off {
                if let Some(v) = stale {
                    return Ok((v, true));
                }
            }
            let run_marks;
            let rx = match &st.running {
                Some(r) if r.epoch == st.epoch && (!current_only || r.marks == st.marks) => {
                    run_marks = r.marks;
                    r.rx.clone()
                }
                _ => {
                    let (tx, rx) = tokio::sync::watch::channel(None);
                    let run = st.next_run;
                    st.next_run += 1;
                    let epoch = st.epoch;
                    let marks = st.marks;
                    run_marks = marks;
                    st.running = Some(Running {
                        run,
                        epoch,
                        marks,
                        rx: rx.clone(),
                    });
                    let (permits, limit, on_failure) =
                        (self.permits.clone(), self.limit, self.on_failure.clone());
                    let slot = slot.clone();
                    tokio::spawn(async move {
                        let deadline = tokio::time::Instant::now() + limit;
                        let outcome = Self::run_once(
                            &slot,
                            run,
                            epoch,
                            permits,
                            deadline,
                            &on_failure,
                            compute,
                        )
                        .await;
                        let _ = tx.send(Some(outcome));
                    });
                    rx
                }
            };
            if let Some(v) = stale {
                return Ok((v, true));
            }
            (rx, run_marks)
        };
        let outcome = rx.wait_for(|o| o.is_some()).await.map(|o| o.clone());
        match outcome {
            // A run that began before the latest mark may have read rows from
            // before it (whoever started it): its result is not current, and
            // the caller must be told so it asks again.
            Ok(Some(result)) => {
                let marks_now = slot.lock().unwrap_or_else(|e| e.into_inner()).marks;
                result.map(|v| (v, run_marks != marks_now))
            }
            _ => Err(self.on_failure.clone()),
        }
    }

    /// One run: wait for a permit, compute, store, clear `running`. The limit
    /// covers the wait for the permit as well as the work, and the permit is
    /// kept until the work has actually ended, even after a timeout.
    async fn run_once<F, Fut>(
        slot: &SharedSlot<V, E>,
        run: u64,
        epoch: u64,
        permits: Arc<tokio::sync::Semaphore>,
        deadline: tokio::time::Instant,
        on_failure: &E,
        compute: F,
    ) -> Result<V, E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<V, E>> + Send + 'static,
    {
        let finish = |outcome: &Result<V, E>, read_at: Option<(std::time::Instant, u64)>| {
            let mut st = slot.lock().unwrap_or_else(|e| e.into_inner());
            match (outcome, read_at) {
                (Ok(v), Some((at, marks))) => {
                    // An older run finishing after a newer one must not put
                    // older data back.
                    let older = st.cached.as_ref().is_some_and(|(_, _, m)| *m > marks);
                    if st.epoch == epoch && !older {
                        st.cached = Some((at, v.clone(), marks));
                        st.failed = None;
                    }
                }
                (Err(_), _) if st.epoch == epoch => {
                    st.failed = Some((std::time::Instant::now(), chrono::Utc::now().to_rfc3339()));
                }
                _ => {}
            }
            // Only the run that is still current clears the marker; a newer
            // run (started after an invalidate) keeps its own.
            if st.running.as_ref().is_some_and(|r| r.run == run) {
                st.running = None;
            }
        };
        let permit = match tokio::time::timeout_at(deadline, permits.acquire_owned()).await {
            Ok(Ok(permit)) => permit,
            _ => {
                let outcome = Err(on_failure.clone());
                finish(&outcome, None);
                return outcome;
            }
        };
        // Superseded while queued: the newer run answers for this one, so
        // repeated invalidations never pile up work behind the permits.
        let newer = {
            let st = slot.lock().unwrap_or_else(|e| e.into_inner());
            if st.epoch != epoch {
                st.running
                    .as_ref()
                    .filter(|r| r.run != run)
                    .map(|r| r.rx.clone())
            } else {
                None
            }
        };
        if let Some(mut newer) = newer {
            drop(permit);
            let outcome =
                match tokio::time::timeout_at(deadline, newer.wait_for(|o| o.is_some())).await {
                    Ok(Ok(o)) => o.clone().unwrap_or_else(|| Err(on_failure.clone())),
                    _ => Err(on_failure.clone()),
                };
            finish(&outcome, None);
            return outcome;
        }
        let read_at = (
            std::time::Instant::now(),
            slot.lock().unwrap_or_else(|e| e.into_inner()).marks,
        );
        let work = tokio::spawn(compute());
        let abort = work.abort_handle();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let joined = work.await;
            // The permit is released only now: after a timeout the work is
            // aborted, and a new run may not overlap its database statement.
            drop(permit);
            let _ = done_tx.send(joined);
        });
        let outcome = match tokio::time::timeout_at(deadline, done_rx).await {
            Ok(Ok(Ok(result))) => result,
            Ok(_) => Err(on_failure.clone()),
            Err(_) => {
                abort.abort();
                Err(on_failure.clone())
            }
        };
        finish(&outcome, Some(read_at));
        outcome
    }

    /// Keep what is cached for matching keys but count it as out of date: the
    /// next caller still gets it at once, and starts a refresh.
    fn mark_stale(&self, matches: impl Fn(&K) -> bool) {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        for (_, slot) in slots.iter().filter(|(k, _)| matches(k)) {
            slot.lock().unwrap_or_else(|e| e.into_inner()).marks += 1;
        }
    }

    fn invalidate(&self, matches: impl Fn(&K) -> bool) {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        for (_, slot) in slots.iter().filter(|(k, _)| matches(k)) {
            let mut st = slot.lock().unwrap_or_else(|e| e.into_inner());
            st.epoch += 1;
            st.cached = None;
            st.failed = None;
            // A run in progress began before this change: callers from now on
            // start their own (see `Running`).
        }
    }
}

/// The computation behind one stats response: copy the window into a
/// transaction-local table once, read every figure from it.
async fn compute_first_party_stats(
    pool: Pool<Sqlite>,
    project: Project,
    days: u32,
    including_bots: bool,
) -> Result<FirstPartyStats, StatusCode> {
    // A transaction that is never committed: the window table lives only inside
    // it, so rolling back (explicitly below, or by dropping the future if the
    // client disconnects) removes the table and no pooled connection can
    // carry one. It also gives every figure one consistent read snapshot.
    let read_at = chrono::Utc::now().to_rfc3339();
    let mut times = StageTimes::new();
    let mut tx = pool.begin().await.map_err(|e| {
        tracing::warn!("first-party analytics could not open a read transaction: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    app_views::materialize_analytics_window(
        &mut tx,
        &project.id,
        AnalyticsWindow::days(days),
        including_bots,
        app_views::AnalyticsWindowColumns {
            event_detail: true,
            properties_for_events: &[
                attribution::SESSION_ATTRIBUTION_EVENT,
                attribution::ANSWER_ENGINE_VISIT_EVENT,
            ],
        },
    )
    .await
    .map_err(|e| {
        tracing::warn!("first-party analytics window failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    times.mark("window_copy");
    let stats = first_party_stats_on_window(&mut tx, project, days, including_bots, &mut times)
        .await
        .map(|Json(mut stats)| {
            // When the data was read, not when the work ended.
            stats.computed_at = read_at;
            stats
        });
    if let Err(e) = tx.rollback().await {
        tracing::warn!("first-party analytics could not end its read transaction: {e}");
    }
    times.log_if_slow(days);
    stats
}

/// Wall time of each stage of one stats computation, in milliseconds, logged
/// (numbers and the window length only) when the computation is slow.
struct StageTimes {
    last: std::time::Instant,
    marks: Vec<(&'static str, u128)>,
}

impl StageTimes {
    fn new() -> Self {
        Self {
            last: std::time::Instant::now(),
            marks: Vec::new(),
        }
    }

    /// Close the stage that ran since the previous mark.
    fn mark(&mut self, stage: &'static str) {
        self.marks.push((stage, self.last.elapsed().as_millis()));
        self.last = std::time::Instant::now();
    }

    fn log_if_slow(&self, days: u32) {
        let total: u128 = self.marks.iter().map(|(_, ms)| ms).sum();
        if total > 2000 {
            let stages = self
                .marks
                .iter()
                .map(|(name, ms)| format!("{name}={ms}ms"))
                .collect::<Vec<_>>()
                .join(" ");
            tracing::info!(
                target: "first_party_stats",
                "slow stats computation: days={days} total={total}ms {stages}"
            );
        }
    }
}

const IDENTITY_EVER: &str = "SELECT coalesce(name, '(unnamed)') AS event_name,
            count(DISTINCT json_extract(properties, '$.user_id')) AS users
     FROM analytics_events {INDEX}
     WHERE project_id = ?1 AND kind = 'event' AND is_bot = 0
       AND json_extract(properties, '$.user_id') IS NOT NULL
     GROUP BY event_name
     ORDER BY users DESC, event_name ASC
     LIMIT 1";

async fn first_party_stats_on_window(
    conn: &mut sqlx::SqliteConnection,
    project: Project,
    days: u32,
    including_bots: bool,
    times: &mut StageTimes,
) -> Result<Json<FirstPartyStats>, StatusCode> {
    let config = config_from_project(&project);
    let enabled = config.is_some();
    let since = format!("-{days} days");
    let now = chrono::Utc::now();
    let ((period_start, _period_end), _previous) = period_and_previous_window(now, days);

    // Bots are excluded from EVERY figure by default. On a site with 50
    // prerendered SEO pages, crawler traffic is a large share of all requests
    // and counting it makes the numbers noise. `?includeBots=true` opts back in.
    // (`including_bots` arrives decoded from that query parameter.)
    // Interpolated, not bound: it is a fixed fragment chosen from two literals,
    // never user input.
    let bot_filter = if including_bots {
        ""
    } else {
        " AND is_bot = 0"
    };

    // Shared with `observe_app`: the Grow UI and Henry must use one definition
    // of visitors, pageviews, bot filtering, top paths, and campaigns.
    let shared = app_views::analytics_summary_on_window(
        &mut *conn,
        &project.id,
        AnalyticsWindow::days(days),
        including_bots,
        10,
    )
    .await
    .map_err(|e| {
        tracing::warn!("first-party analytics aggregation failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let bots_excluded = shared.bot_events;
    let pageviews = shared.pageviews;
    let device_signatures = shared.unique_visitors;
    times.mark("aggregates");

    // ── Sessions (v40) ──
    // visitor_hash rotates daily, so none of this is computable without a
    // session id. Rows predating the relay change have NULL and are simply not
    // counted, rather than being invented as one-page sessions.
    // `bot_filter` is a fixed fragment chosen from two literals above; no
    // external data reaches this SQL text.
    let sessions_read: Result<(i64, i64, i64), sqlx::Error> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT count(*), coalesce(sum(views), 0), coalesce(sum(views = 1), 0) FROM (
           SELECT session_id, count(*) AS views
           FROM {WINDOW}
           WHERE kind = 'pageview' AND session_id IS NOT NULL{bot_filter}
           GROUP BY session_id
         )"
        )))
        .fetch_one(&mut *conn)
        .await;
    let (sessions, session_pageviews, bounced) = strict(sessions_read, "sessions")?;
    let bounce_rate = (sessions > 0).then(|| bounced as f64 / sessions as f64);
    let pages_per_session = (sessions > 0).then(|| session_pageviews as f64 / sessions as f64);

    times.mark("sessions");
    // ── Signed-up users (identity, not devices) ──
    // The one truthful people-count this pipeline can produce: distinct
    // `user_id` values the SITE attaches to its own events. `visitor_hash`,
    // `session_id`, `device_signatures` and a plain count of signup events all
    // count browsers or retries, so none of them may ever back this figure.
    //
    // Bot rows are excluded unconditionally, even under `?includeBots=true`: a
    // crawler never completes a signup, so a bot-flagged row carrying a
    // `user_id` is corruption rather than traffic.
    //
    // `properties` is always written through `analytics_classify::sanitize_properties`
    // on both ingest paths, which emits a JSON object or NULL — so `json_extract`
    // never meets malformed text here.
    //
    // Step 1: does this site report identity AT ALL (any time, not just this
    // window)? This is what separates "no identity instrumented" (None) from
    // "instrumented, nobody signed up in the window" (a real Some(0)).
    // Read through the partial index when it exists (see
    // `idx_analytics_events_identity`); the plain form is the same query for a
    // database that has not had the index created yet.
    let identity_ever: Option<(String, i64)> = {
        let indexed = sqlx::query_as(sqlx::AssertSqlSafe(
            IDENTITY_EVER.replace("{INDEX}", "INDEXED BY idx_analytics_events_identity"),
        ))
        .bind(&project.id)
        .fetch_optional(&mut *conn)
        .await;
        match indexed {
            Ok(row) => row,
            Err(_) => strict(
                sqlx::query_as(sqlx::AssertSqlSafe(IDENTITY_EVER.replace("{INDEX}", "")))
                    .bind(&project.id)
                    .fetch_optional(&mut *conn)
                    .await,
                "identity",
            )?,
        }
    };

    let (signed_up_users, signup_event_name) = match identity_ever {
        None => (None, None),
        Some((ever_name, _)) => {
            // Step 2: distinct people in THIS window, across every event that
            // carries a user_id — one person who fires two events, or the same
            // event twice, counts once.
            let users_read: Result<i64, sqlx::Error> = sqlx::query_scalar(
                "SELECT count(DISTINCT json_extract(properties, '$.user_id'))
                 FROM analytics_events
                 WHERE project_id = ?1 AND kind = 'event' AND is_bot = 0
                   AND created_at >= datetime('now', ?2)
                   AND json_extract(properties, '$.user_id') IS NOT NULL",
            )
            .bind(&project.id)
            .bind(&since)
            .fetch_one(&mut *conn)
            .await;
            let users = strict(users_read, "signed-up users")?;

            // Step 3: name the source event — the one carrying the most
            // distinct user_ids in the window, falling back to the all-time
            // winner so an empty window still names what it would have counted.
            let windowed_read: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
                "SELECT coalesce(name, '(unnamed)') AS event_name
                 FROM analytics_events
                 WHERE project_id = ?1 AND kind = 'event' AND is_bot = 0
                   AND created_at >= datetime('now', ?2)
                   AND json_extract(properties, '$.user_id') IS NOT NULL
                 GROUP BY event_name
                 ORDER BY count(DISTINCT json_extract(properties, '$.user_id')) DESC,
                          event_name ASC
                 LIMIT 1",
            )
            .bind(&project.id)
            .bind(&since)
            .fetch_optional(&mut *conn)
            .await;
            let windowed_name = strict(windowed_read, "signup event")?;

            (Some(users), Some(windowed_name.unwrap_or(ever_name)))
        }
    };

    times.mark("identity");
    let events_last_5m = count_events_last_5m(&mut *conn, &project.id).await;

    let by_day_read = sqlx::query_as::<_, (String, i64, i64)>(sqlx::AssertSqlSafe(format!(
        "SELECT date(created_at), count(*), count(DISTINCT visitor_hash)
         FROM {WINDOW}
         WHERE kind = 'pageview'{bot_filter}
         GROUP BY date(created_at) ORDER BY date(created_at)"
    )))
    .fetch_all(&mut *conn)
    .await;
    let by_day: Vec<DayCount> = strict(by_day_read, "daily series")?
        .into_iter()
        .map(|(day, pageviews, visitors)| DayCount {
            day,
            pageviews,
            visitors,
        })
        .collect();

    let named = |rows: Vec<(String, i64)>| -> Vec<NamedCount> {
        rows.into_iter()
            .map(|(name, count)| NamedCount { name, count })
            .collect()
    };

    let top_pages = shared
        .top_paths
        .items
        .iter()
        .map(|item| NamedCount {
            name: item.name.clone(),
            count: item.count,
        })
        .collect();

    // Referrers, grouped by HOST rather than full URL — a hundred distinct
    // deep links from one site are one source, not a hundred. Existing rows
    // may predate write-time normalization, so display links are sanitized
    // again below before they reach Grow.
    let referrer_rows = strict(
        sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(format!(
            "SELECT referrer, count(*) FROM {WINDOW}
         WHERE kind = 'pageview' AND referrer IS NOT NULL
           AND referrer <> ''{bot_filter}
         GROUP BY referrer ORDER BY count(*) DESC LIMIT 200"
        )))
        .fetch_all(&mut *conn)
        .await,
        "referrers",
    )?;

    // Self-referrals are internal navigation, not a traffic source. On an SPA
    // document.referrer still holds the ORIGINAL external referrer after a
    // client-side route change, so without this every internal navigation
    // re-reports it and inflates the list.
    // `drain_url` is the relay endpoint, not necessarily the public site
    // origin. Use the project's authoritative site URL; when it is absent,
    // leave the host unknown rather than misclassifying the relay as the site.
    let site_host = project
        .site_url
        .as_deref()
        .and_then(classify::referrer_host);

    let mut by_host: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    let mut by_link: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for (referrer, count) in &referrer_rows {
        let class = classify::classify_referrer(Some(referrer), site_host.as_deref());
        if class == classify::ReferrerClass::Internal {
            continue;
        }
        if let Some(host) = classify::referrer_host(referrer) {
            *by_host.entry(host).or_default() += count;
            if let Some(link) = display_referrer_link(referrer) {
                *by_link.entry(link).or_default() += count;
            }
        }
    }

    let sort_desc = |mut v: Vec<NamedCount>| -> Vec<NamedCount> {
        v.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
        v.truncate(10);
        v
    };
    let top_referrers = sort_desc(
        by_host
            .into_iter()
            .map(|(name, count)| NamedCount { name, count })
            .collect(),
    );
    let top_referrer_links = sort_desc(
        by_link
            .into_iter()
            .map(|(name, count)| NamedCount { name, count })
            .collect(),
    );

    // Traffic sources: first-touch source/medium per session. Prefer
    // session_attribution; fall back to the first pageview (referrer +
    // utm_source/utm_medium). Never require utm_*.
    times.mark("lists");
    let traffic = strict(
        attribution::rollup_traffic_sources_on_window(&mut *conn, including_bots).await,
        "traffic sources",
    )?;
    let top_sources: Vec<NamedCount> = traffic
        .top_sources
        .into_iter()
        .map(|(name, count)| NamedCount { name, count })
        .collect();
    let aeo_visits = traffic.aeo_visits;

    let top_campaigns = shared
        .top_utm_campaigns
        .items
        .iter()
        .map(|item| NamedCount {
            name: item.name.clone(),
            count: item.count,
        })
        .collect();

    // Entry pages: the first pageview of each session. Feeds the funnel view
    // and answers "where do people land?".
    let top_entry_pages = named(strict(
        sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(format!(
            "SELECT path, count(*) FROM (
               SELECT session_id, path,
                      row_number() OVER (PARTITION BY session_id ORDER BY id) AS rn
               FROM {WINDOW}
               WHERE kind = 'pageview' AND session_id IS NOT NULL{bot_filter}
             ) WHERE rn = 1
             GROUP BY path ORDER BY count(*) DESC LIMIT 10"
        )))
        .fetch_all(&mut *conn)
        .await,
        "entry pages",
    )?);

    // The site's own events. Snippet v3's telemetry (one engagement and one
    // web_vitals event per page) would otherwise fill the whole list; Grow's
    // diagnosis reads it instead.
    let telemetry = telemetry_names_sql();
    let top_events = named(strict(
        sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(format!(
            "SELECT coalesce(name, '(unnamed)'), count(*) FROM {WINDOW}
             WHERE kind = 'event'
               AND coalesce(name, '') NOT IN ({telemetry}){bot_filter}
             GROUP BY name ORDER BY count(*) DESC LIMIT 10"
        )))
        .fetch_all(&mut *conn)
        .await,
        "events",
    )?);

    times.mark("attribution_and_tops");
    let receiving = pageviews > 0 || has_any_events(&mut *conn, &project.id).await;
    // Drain health rides with the figures it dates: the poller has captured
    // `relay_latest_id` since v41 but never surfaced it, so a healthy cursor
    // and a growing backlog looked identical from the UI.
    let last_drain_at = config.as_ref().and_then(|c| c.last_drain_at.clone());
    let drain_lag = config.as_ref().and_then(drain_lag_events);

    // Period-over-period delta (dagK grow-deltas, 2026-09-26): computed from
    // the same `analytics_events` table with the window shifted back by its
    // own length — never a second, differently-shaped query, and never
    // fabricated when there is nothing to shift back into.
    times.mark("receiving");
    let previous_period = strict(
        previous_period_stats(&mut *conn, &project.id, days, including_bots).await,
        "previous period",
    )?;
    times.mark("previous_period");
    let period = PeriodMeta {
        start: period_start.to_rfc3339(),
        end: now.to_rfc3339(),
        days,
    };
    Ok(Json(FirstPartyStats {
        computed_at: chrono::Utc::now().to_rfc3339(),
        enabled,
        receiving,
        period_days: days,
        pageviews,
        device_signatures,
        signed_up_users,
        signup_event_name,
        events_last_5m,
        refreshing: false,
        refresh_error: None,
        bots_excluded,
        including_bots,
        last_drain_at,
        drain_lag_events: drain_lag,
        by_day,
        top_pages,
        top_referrers,
        top_referrer_links,
        top_events,
        top_sources,
        top_campaigns,
        aeo_visits,
        sessions,
        bounce_rate,
        pages_per_session,
        top_entry_pages,
        period,
        previous_period,
    }))
}

/// Read-path defense for rows collected before write-time referrer
/// normalization was added. Keep legacy click-through links useful while
/// preventing old query strings/fragments from leaking into Grow.
fn display_referrer_link(raw: &str) -> Option<String> {
    classify::sanitize_referrer(Some(raw))
}

// ── Install verification ─────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyRequest {
    /// Deployed origin, e.g. `https://www.grocerysaver.ca`.
    origin: String,
    /// Extra route to check besides `/`. The snippet being on the home page
    /// only is a common partial install.
    #[serde(default)]
    second_route: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VerifyResponse {
    verified: bool,
    checks: Vec<verify::Check>,
    summary: String,
    /// What a passing install should still hear: a v2 snippet that works but
    /// collects none of v3's signals, or opt-ins not yet deployed.
    notes: Vec<String>,
}

/// Run the install checks against a DEPLOYED origin.
///
/// This exists because analytics has no natural error signal: a broken install
/// looks exactly like a quiet one. It does not trust the site's own report —
/// it fetches the HTML, reads the CSP, posts a real beacon, and exercises the
/// drain with a correct and an incorrect key.
async fn verify_install(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(req): Json<VerifyRequest>,
) -> Result<Json<VerifyResponse>, StatusCode> {
    let (_pool, project) = project_and_pool(&state, &project_id).await?;
    let config = config_from_project(&project).ok_or(StatusCode::NOT_FOUND)?;
    let origin = req.origin.trim().trim_end_matches('/').to_string();
    if !origin.starts_with("http://") && !origin.starts_with("https://") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let secret = stored_drain_secret_readonly(&project.id);

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        // A redirect to a login wall would otherwise be reported as "snippet
        // missing", which sends the user hunting in the wrong place.
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // ── HTML on two routes, and the CSP from the first ──
    let mut html_by_route: Vec<(String, Result<String, String>)> = Vec::new();
    let mut csp: Option<String> = None;
    let routes = ["/".to_string(), req.second_route.unwrap_or_default()];
    for route in routes.iter().filter(|r| !r.is_empty()) {
        let url = format!("{origin}{route}");
        match client.get(&url).send().await {
            Ok(resp) => {
                if csp.is_none() {
                    csp = resp
                        .headers()
                        .get("content-security-policy")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                }
                match resp.text().await {
                    Ok(body) => {
                        // A meta tag counts too — frameworks set it that way.
                        if csp.is_none() {
                            // Search AND slice the same lowercased string. The
                            // previous version found the index in
                            // `body.to_lowercase()` and then sliced `body` —
                            // lowercasing can change byte length for non-ASCII
                            // input, so that offset could be wrong, land
                            // mid-character, or sit past the end and panic.
                            // CSP directives are case-insensitive, so matching
                            // on the lowered copy loses nothing here.
                            let lowered = body.to_lowercase();
                            if let Some(idx) =
                                lowered.find("http-equiv=\"content-security-policy\"")
                            {
                                if let Some(content) = lowered
                                    .get(idx..)
                                    .and_then(|tail| tail.split("content=\"").nth(1))
                                {
                                    if let Some(end) = content.find('"') {
                                        if let Some(value) = content.get(..end) {
                                            csp = Some(value.to_string());
                                        }
                                    }
                                }
                            }
                        }
                        html_by_route.push((route.clone(), Ok(body)));
                    }
                    Err(e) => html_by_route.push((route.clone(), Err(e.to_string()))),
                }
            }
            Err(e) => html_by_route.push((route.clone(), Err(e.to_string()))),
        }
    }

    // ── Drain before, beacon, drain after ──
    // The delta is how we assert "exactly one pageview per load" without any
    // access to the site's database.
    let drain_url = config
        .drain_url
        .clone()
        .unwrap_or_else(|| format!("{origin}{DRAIN_PATH}"));
    let drain_get = |since: String, key: Option<String>| {
        let client = client.clone();
        let url = drain_page_url(&drain_url, &since, 1000);
        async move {
            let mut req = client.get(&url);
            if let Some(k) = key {
                req = req.header("x-permagent-key", k);
            }
            req.send().await
        }
    };

    let mut before_max = "0".to_string();
    let mut drain_result: Option<(u16, bool)> = None;
    if let Some(key) = secret.clone() {
        if let Ok(resp) = drain_get("0".to_string(), Some(key)).await {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            let parsed: Option<serde_json::Value> = serde_json::from_str(&body).ok();
            let is_json = parsed
                .as_ref()
                .map(|v| v.get("events").is_some())
                .unwrap_or(false);
            drain_result = Some((status, is_json));
            if let Some(events) = parsed.as_ref().and_then(|v| v["events"].as_array()) {
                for ev in events {
                    let id = ev["id"]
                        .as_i64()
                        .map(|n| n.to_string())
                        .or_else(|| ev["id"].as_str().map(str::to_string));
                    if let Some(id) = id {
                        if id.parse::<i64>().unwrap_or(0) >= before_max.parse::<i64>().unwrap_or(0)
                        {
                            before_max = id;
                        }
                    }
                }
            }
        }
    }

    // One real beacon, exactly as a browser would send it.
    let beacon_status = client
        .post(format!("{origin}{COLLECT_PATH}"))
        .header("content-type", "text/plain")
        .header(
            "user-agent",
            // Marked so the row it creates is classified as a bot and never
            // pollutes the user's real figures.
            "Mozilla/5.0 (compatible; PermagentVerify/1.0; +headless) HeadlessChrome/1.0",
        )
        .body(r#"{"k":"pv","p":"/__permagent_verify","r":null,"n":null}"#)
        .send()
        .await
        .ok()
        .map(|r| r.status().as_u16());

    // A second beacon carrying the v2 snippet's bot flag. Its user agent is
    // deliberately NOT bot-like: the check must prove the collector honours `b`,
    // not that the user-agent list happens to catch the verifier.
    let _ = client
        .post(format!("{origin}{COLLECT_PATH}"))
        .header("content-type", "text/plain")
        .header(
            "user-agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36",
        )
        .body(r#"{"k":"pv","p":"/__permagent_verify_bot","r":null,"n":null,"b":1}"#)
        .send()
        .await;

    // Give the site a moment to commit before re-reading.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;

    let mut pageview_delta: Option<i64> = None;
    let mut bot_row: Option<Option<bool>> = None;
    if let Some(key) = secret.clone() {
        if let Ok(resp) = drain_get(before_max.clone(), Some(key)).await {
            if let Ok(body) = resp.text().await {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                    pageview_delta = v["events"].as_array().map(|a| {
                        a.iter()
                            .filter(|e| e["path"].as_str() == Some("/__permagent_verify"))
                            .count() as i64
                    });
                    if let Some(events) = v["events"].as_array() {
                        bot_row = Some(
                            events
                                .iter()
                                .find(|e| e["path"].as_str() == Some("/__permagent_verify_bot"))
                                .and_then(|e| e["isBot"].as_bool()),
                        );
                    }
                }
            }
        }
    }

    // A deliberately wrong key must be refused.
    let wrong_key_status = drain_get("0".to_string(), Some("permagent-verify-wrong-key".into()))
        .await
        .ok()
        .map(|r| r.status().as_u16());

    let checks = verify::build_checks(
        &html_by_route,
        csp.as_deref(),
        beacon_status,
        pageview_delta,
        drain_result,
        wrong_key_status,
        bot_row,
    );
    let notes = verify::snippet_notes(&html_by_route, &SnippetOptions::of(&config).baked());
    let verified = verify::verdict(&checks);
    let summary = verify::summarize_with_notes(&checks, &notes);
    tracing::info!(
        target: "permagentd::analytics",
        project = %project.name, %verified, "install verification run"
    );
    Ok(Json(VerifyResponse {
        verified,
        checks,
        summary,
        notes,
    }))
}

// ── Public collect endpoint ──────────────────────────────────────────────────

/// Rolling per-site-key rate limiter. Coarse by design: one bucket per key,
/// pruned lazily; protects the DB, not a billing meter.
fn rate_ok(site_key: &str) -> bool {
    static BUCKETS: OnceLock<Mutex<std::collections::HashMap<String, (std::time::Instant, u32)>>> =
        OnceLock::new();
    let buckets = BUCKETS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let Ok(mut map) = buckets.lock() else {
        return true;
    };
    let now = std::time::Instant::now();
    map.retain(|_, (start, _)| now.duration_since(*start).as_secs() < 120);
    let entry = map.entry(site_key.to_string()).or_insert((now, 0));
    if now.duration_since(entry.0).as_secs() >= 60 {
        *entry = (now, 0);
    }
    entry.1 += 1;
    entry.1 <= EVENTS_PER_MINUTE
}

#[derive(Debug, Deserialize)]
struct BeaconBody {
    /// "pv" (pageview) or "ev" (custom event).
    #[serde(default)]
    k: Option<String>,
    #[serde(default)]
    p: Option<String>,
    #[serde(default)]
    r: Option<String>,
    /// Descriptive spelling accepted by newer clients. When both fields are
    /// present, this field wins deterministically; the generated clients send
    /// identical values, while the precedence keeps the explicit field from
    /// being silently ignored by a proxy or hand-authored beacon.
    #[serde(default)]
    referrer: Option<String>,
    #[serde(default)]
    n: Option<String>,
    /// Event properties (v40). Flat scalars only; sanitized server-side.
    /// Without this an event carried a NAME alone, so migrating a site off a
    /// third-party analytics tool — which the install brief mandates —
    /// silently destroyed every property on every call site.
    #[serde(default)]
    d: Option<serde_json::Value>,
    /// First-party session id from sessionStorage (v40). No cookie, not
    /// cross-site. visitor_hash rotates daily, so this is what makes bounce
    /// rate, pages-per-session and entry/exit pages computable at all.
    #[serde(default)]
    s: Option<String>,
    /// Optional bot flag: the v2 snippet sends `1` when `navigator.webdriver`
    /// is true (headless and automation browsers report it even with a normal
    /// user agent). Older snippets never send it.
    #[serde(default)]
    b: Option<serde_json::Value>,
}

/// True only for the JSON number 1 or boolean true. Anything else (absent, 0,
/// "1", null) leaves classification to the user agent.
fn beacon_bot_flag(b: Option<&serde_json::Value>) -> bool {
    match b {
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(serde_json::Value::Number(n)) => n.as_i64() == Some(1),
        _ => false,
    }
}

impl BeaconBody {
    /// Resolve the two wire-compatible spellings without serde treating them
    /// as duplicate aliases. `referrer` is the explicit modern spelling and
    /// therefore takes precedence when both are present.
    fn normalized_referrer(&self) -> Option<String> {
        self.referrer.clone().or_else(|| self.r.clone())
    }
}

fn clamp(s: Option<String>, max: usize) -> Option<String> {
    s.map(|v| v.chars().take(max).collect::<String>())
        .filter(|v| !v.is_empty())
}

/// Referrers are user-controlled input. Keep only privacy-normalized bounded
/// absolute HTTP(S) URLs with a host so scripts, custom schemes, malformed
/// values, credentials, query strings, and fragments can never be persisted
/// or exposed as clickable Grow links.
fn validated_referrer(raw: Option<String>) -> Option<String> {
    classify::sanitize_referrer(raw.as_deref())
}

/// Resolve a site key to its project id by scanning project metadata. Personal
/// scale (a handful of projects); the rate limiter fronts this.
async fn project_for_site_key(
    pool: &Pool<Sqlite>,
    site_key: &str,
) -> Option<(String, Option<String>)> {
    let rows: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT id, site_url, metadata_json FROM projects WHERE metadata_json LIKE ?1",
    )
    .bind(format!("%{site_key}%"))
    .fetch_all(pool)
    .await
    .ok()?;
    for (id, site_url, metadata) in rows {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&metadata) {
            if value
                .get(METADATA_KEY)
                .and_then(|c| c.get("siteKey"))
                .and_then(|k| k.as_str())
                == Some(site_key)
            {
                return Some((id, site_url));
            }
        }
    }
    None
}

async fn collect(
    State(state): State<Arc<AppState>>,
    Path(site_key): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> StatusCode {
    // Shape checks before any DB work.
    if site_key.len() != 32 || !site_key.chars().all(|c| c.is_ascii_hexdigit()) {
        return StatusCode::NOT_FOUND;
    }
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE;
    }
    if !rate_ok(&site_key) {
        return StatusCode::TOO_MANY_REQUESTS;
    }
    // sendBeacon posts text/plain — parse from raw bytes, never via the JSON
    // extractor (which would 415 on the missing content type).
    let beacon: BeaconBody = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(_) => return StatusCode::BAD_REQUEST,
    };
    let kind = match beacon.k.as_deref() {
        None | Some("pv") => "pageview",
        Some("ev") => "event",
        Some(_) => return StatusCode::BAD_REQUEST,
    };

    let Ok(pool) = state.session_manager().pool_clone().await else {
        return StatusCode::INTERNAL_SERVER_ERROR;
    };
    let Some((project_id, site_url)) = project_for_site_key(&pool, &site_key).await else {
        return StatusCode::NOT_FOUND;
    };

    // Privacy-preserving daily visitor hash: UA + language + UTC day + key.
    // No IP, no cookie, rotates at midnight UTC.
    let ua = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let lang = headers
        .get(axum::http::header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let day = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mut hasher = Sha256::new();
    hasher.update(site_key.as_bytes());
    hasher.update(ua.as_bytes());
    hasher.update(lang.as_bytes());
    hasher.update(day.as_bytes());
    let visitor_hash = hex::encode(&hasher.finalize()[..16]);

    // Validate the user-controlled referrer at collect time before storing it;
    // only bounded absolute HTTP(S) URLs survive. The user agent decides
    // is_bot and is then discarded, and only allowlisted campaign params
    // survive out of the query string.
    let raw_path = beacon.p.clone().unwrap_or_else(|| "/".to_string());
    let utm = classify::extract_utm(&raw_path);
    // The stored path drops the query, or every ?utm_source= variant becomes a
    // distinct "page" and the top-pages list fragments into near-duplicates.
    let path = classify::normalize_path(&raw_path);
    let site_host = site_url.as_deref().and_then(classify::referrer_host);
    let referrer = validated_referrer(beacon.normalized_referrer()).filter(|value| {
        classify::classify_referrer(Some(value), site_host.as_deref())
            != classify::ReferrerClass::Internal
    });
    let name = clamp(beacon.n, 128);
    let is_bot = (classify::is_bot(Some(ua)) || beacon_bot_flag(beacon.b.as_ref())) as i64;
    // The coarse class only; the user agent goes no further than this line
    // and the visitor hash above.
    let device = classify::device_class(Some(ua));
    // Snippet v3's own events are validated field by field; the site's own
    // events keep the generic flat-scalar rules.
    let properties = beacon
        .d
        .as_ref()
        .and_then(|d| classify::sanitize_event_properties(kind, name.as_deref(), d));
    let incoming_session = clamp(beacon.s, 64);
    // Same text format as the column default, so the stitch lookup and the
    // stored time agree.
    let created_at = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let session_id = crate::analytics_sessions::stitch_session_id(
        &pool,
        &project_id,
        Some(&visitor_hash),
        &created_at,
        incoming_session.as_deref(),
    )
    .await;

    let inserted = sqlx::query(
        "INSERT INTO analytics_events
           (project_id, kind, path, referrer, name, visitor_hash,
            properties, is_bot, session_id, utm_source, utm_medium, utm_campaign, created_at,
            device)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )
    .bind(&project_id)
    .bind(kind)
    .bind(&path)
    .bind(&referrer)
    .bind(&name)
    .bind(&visitor_hash)
    .bind(&properties)
    .bind(is_bot)
    .bind(&session_id)
    .bind(&utm.source)
    .bind(&utm.medium)
    .bind(&utm.campaign)
    .bind(&created_at)
    .bind(device)
    .execute(&pool)
    .await;

    match inserted {
        Ok(_) => StatusCode::ACCEPTED,
        Err(e) => {
            tracing::warn!("analytics collect insert failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

// ── Routers ──────────────────────────────────────────────────────────────────

/// Bearer-protected management surface (merged into the protected group).
pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/api/projects/{project_id}/analytics/first_party",
            get(get_setup),
        )
        .route(
            "/api/projects/{project_id}/analytics/first_party/enable",
            post(enable_first_party),
        )
        .route(
            "/api/projects/{project_id}/analytics/first_party/stats",
            get(first_party_stats),
        )
        .route(
            "/api/projects/{project_id}/analytics/first_party/funnel",
            get(first_party_funnel),
        )
        .route(
            "/api/projects/{project_id}/analytics/first_party/step_options",
            get(first_party_step_options),
        )
        .route(
            "/api/projects/{project_id}/analytics/first_party/drain",
            post(set_drain),
        )
        .route(
            "/api/projects/{project_id}/analytics/first_party/verify",
            post(verify_install),
        )
        .route(
            "/api/projects/{project_id}/analytics/first_party/rotate",
            post(rotate_drain_secret),
        )
        .route(
            "/api/projects/{project_id}/analytics/first_party/options",
            post(set_snippet_options),
        )
        .with_state(state)
}

/// The beacon endpoint — mounted OUTSIDE bearer auth and the origin guard
/// (see module docs for the exposure bounds).
pub fn collect_routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/collect/{site_key}", post(collect))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use serial_test::serial;
    use tower::ServiceExt;

    /// Regression: a drain URL pasted with the verification example's
    /// `?since=0&limit=500` pinned every request to page one, so the relay
    /// served the same 500 rows forever and the project silently stalled.
    #[test]
    fn drain_page_url_owns_cursor_params() {
        assert_eq!(
            drain_page_url("https://x.test/api/permagent-analytics/drain", "506", 500),
            "https://x.test/api/permagent-analytics/drain?since=506&limit=500"
        );
        assert_eq!(
            drain_page_url(
                "https://x.test/api/permagent-analytics/drain?since=0&limit=500",
                "506",
                500
            ),
            "https://x.test/api/permagent-analytics/drain?since=506&limit=500"
        );
        // Unrelated params survive; ours are replaced, not appended.
        assert_eq!(
            drain_page_url("https://x.test/drain?token=abc&since=0", "9", 1000),
            "https://x.test/drain?token=abc&since=9&limit=1000"
        );
        // Not a URL: pass through untouched so the request fails loudly.
        assert_eq!(strip_cursor_params("not a url"), "not a url");
    }

    // ── Period-over-period window math (dagK grow-deltas, 2026-09-26) ────────
    //
    // Pure — no DB, no clock — so the arithmetic behind the Analytics delta
    // chip is pinned directly rather than only through a seeded-rows round
    // trip. `chrono::Duration::days` is fixed-length, so neither a local DST
    // transition nor a short month can shift these windows by anything other
    // than exactly `days`.

    #[test]
    fn period_and_previous_window_tiles_with_no_gap_or_overlap() {
        use chrono::TimeZone;
        // 2026-03-08 is a US "spring forward" DST date; the function works in
        // UTC throughout, so that transition must not perturb the math.
        let now = chrono::Utc.with_ymd_and_hms(2026, 3, 8, 12, 0, 0).unwrap();
        let ((start, end), (prev_start, prev_end)) = period_and_previous_window(now, 30);
        assert_eq!(end, now);
        assert_eq!(end - start, chrono::Duration::days(30));
        assert_eq!(
            prev_end, start,
            "the previous window must end exactly where the current one starts \
             — no gap, no overlap"
        );
        assert_eq!(prev_end - prev_start, chrono::Duration::days(30));
    }

    #[test]
    fn period_and_previous_window_crosses_a_month_boundary_cleanly() {
        use chrono::TimeZone;
        let now = chrono::Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap();
        let ((start, _end), (prev_start, prev_end)) = period_and_previous_window(now, 7);
        // Mar 1 minus 7 days is Feb 22; the previous window's start is
        // another 7 days back, Feb 15 — crossing clean from March into
        // February with no drift.
        assert_eq!(
            start.date_naive(),
            chrono::NaiveDate::from_ymd_opt(2026, 2, 22).unwrap()
        );
        assert_eq!(
            prev_end.date_naive(),
            chrono::NaiveDate::from_ymd_opt(2026, 2, 22).unwrap()
        );
        assert_eq!(
            prev_start.date_naive(),
            chrono::NaiveDate::from_ymd_opt(2026, 2, 15).unwrap()
        );
    }

    #[test]
    fn relay_snippet_renders_the_v3_script_with_its_opt_ins() {
        let snippet = relay_snippet(
            "/api/permagent-analytics/collect",
            SnippetOptions::default(),
        );
        assert!(snippet.starts_with("<script>"));
        assert!(snippet.ends_with("</script>"));
        assert!(snippet.contains("/api/permagent-analytics/collect"));
        assert!(snippet.contains("window.permagent.v = 3"));
        assert!(!snippet.contains("__PERMAGENT_COLLECT_PATH__"));
        assert!(!snippet.contains("__PERMAGENT_OPTIONS__"));
        assert!(!snippet.contains("referrer:"));
        assert!(snippet.contains("\"pa-opts:\""), "no opt-ins by default");

        let both = SnippetOptions {
            frustration_clicks: true,
            identify: true,
        };
        let snippet = relay_snippet(COLLECT_PATH, both);
        assert!(snippet.contains("\"pa-opts:frustration,identify\""));
        // What verify_install will read back off the deployed page.
        let seen = verify::inspect_snippet_version(&snippet).unwrap();
        assert_eq!(seen.version, Some(SNIPPET_VERSION));
        assert_eq!(seen.options.as_deref(), Some("frustration,identify"));
        let identify_only = SnippetOptions {
            frustration_clicks: false,
            identify: true,
        };
        assert_eq!(identify_only.baked(), "identify");
    }

    #[test]
    fn the_brief_carries_device_goal_and_identity_guidance() {
        let off = agent_prompt_for(
            "Ladle",
            COLLECT_PATH,
            DRAIN_PATH,
            "secret",
            "salt",
            SnippetOptions::default(),
        );
        // The relay stores the device class, never the agent string, and
        // reports it on drain rows.
        assert!(off.contains("- device: text null"), "{off}");
        assert!(off.contains("Android WITHOUT Mobi"));
        assert!(off.contains("Store the class only, never the agent"));
        assert!(off.contains("\"device\": \"mobile\""));
        // v3's own events are reserved names.
        assert!(off.contains("RESERVED"));
        for name in [
            "engagement",
            "web_vitals",
            "js_error",
            "rage_click",
            "dead_click",
        ] {
            assert!(off.contains(&format!("`{name}`")), "{name}");
        }
        assert!(
            off.contains("window.permagent.v = 2"),
            "an old copy is replaced in place"
        );
        assert!(off.contains("GOAL EVENTS"));
        assert!(off.contains("`signup_completed`"));
        assert!(off.contains("IDENTITY is off for this site"));
        assert!(!off.contains("RAGE AND DEAD CLICKS are on"));
        assert!(off.contains("window.permagent.v = 3"));

        let on = agent_prompt_for(
            "Ladle",
            COLLECT_PATH,
            DRAIN_PATH,
            "secret",
            "salt",
            SnippetOptions {
                frustration_clicks: true,
                identify: true,
            },
        );
        assert!(on.contains("IDENTITY (opted in for this site)"));
        assert!(on.contains("SITE-HASHED user id"));
        assert!(on.contains("permagent.identify(null)"));
        assert!(on.contains("NEVER an email"));
        assert!(on.contains("RAGE AND DEAD CLICKS are on"));
        assert!(on.contains("\"pa-opts:frustration,identify\""));
    }

    async fn request(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let mut builder = Request::builder().uri(uri).method(method);
        let body = match body {
            Some(v) => {
                builder = builder.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json = if bytes.is_empty() {
            serde_json::json!(null)
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| serde_json::json!(String::from_utf8_lossy(&bytes)))
        };
        (status, json)
    }

    /// Beacon POST with NO content-type header — exactly what sendBeacon sends.
    async fn beacon(app: &Router, uri: &str, body: serde_json::Value) -> StatusCode {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .method("POST")
                    .header("user-agent", "test-browser/1.0")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        response.status()
    }

    const CHROME_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

    /// Beacon POST with an explicit user agent.
    async fn beacon_with_ua(
        app: &Router,
        uri: &str,
        body: serde_json::Value,
        user_agent: &str,
    ) -> StatusCode {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .method("POST")
                    .header("user-agent", user_agent)
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        response.status()
    }

    async fn test_app() -> (Router, Router, Pool<Sqlite>, Arc<AppState>) {
        let state = AppState::new(true).await.unwrap();
        let pool = state.session_manager().pool_clone().await.unwrap();
        (
            routes(state.clone()),
            collect_routes(state.clone()),
            pool,
            state,
        )
    }

    async fn seed_project(pool: &Pool<Sqlite>, name: &str) -> Project {
        projects::create_project(
            pool,
            projects::CreateProject {
                name: name.to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn beacons_from_two_tabs_stitch_into_one_session() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-analytics-stitch").await;
        let (_, setup) = request(
            &app,
            "POST",
            &format!("/api/projects/{}/analytics/first_party/enable", project.id),
            None,
        )
        .await;
        let site_key = setup["siteKey"].as_str().unwrap().to_string();

        for (path, tab) in [("/", "tab-a"), ("/pricing", "tab-b")] {
            assert_eq!(
                beacon_with_ua(
                    &collect_app,
                    &format!("/collect/{site_key}"),
                    serde_json::json!({ "k": "pv", "p": path, "s": tab }),
                    CHROME_UA,
                )
                .await,
                StatusCode::ACCEPTED
            );
        }

        let ids: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT session_id FROM analytics_events WHERE project_id = ?1 ORDER BY id",
        )
        .bind(&project.id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0].as_deref(), Some("tab-a"));
        assert_eq!(ids[1].as_deref(), Some("tab-a"));

        let (status, stats) = request(
            &app,
            "GET",
            &format!(
                "/api/projects/{}/analytics/first_party/stats?days=7",
                project.id
            ),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["sessions"], serde_json::json!(1));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn enable_collect_stats_roundtrip() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-analytics-roundtrip").await;
        projects::update_project(
            &pool,
            &project.id,
            UpdateProject {
                site_url: Some(Some("https://grocerysaver.ca".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Enable mints a key and returns the setup payload.
        let (status, setup) = request(
            &app,
            "POST",
            &format!("/api/projects/{}/analytics/first_party/enable", project.id),
            Some(serde_json::json!({ "ingestBase": "https://example.tail1234.ts.net" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let site_key = setup["siteKey"].as_str().unwrap().to_string();
        assert_eq!(site_key.len(), 32);
        assert!(setup["ingestUrl"]
            .as_str()
            .unwrap()
            .starts_with("https://example.tail1234.ts.net/collect/"));
        // The snippet is now SAME-ORIGIN (relay mode): it carries the fixed
        // collect path, not the site key, because a public site's visitors can
        // never reach this daemon directly.
        let snippet = setup["snippet"].as_str().unwrap();
        assert!(snippet.contains(COLLECT_PATH));
        assert!(
            snippet.contains("replaceState"),
            "SPA routes must be counted"
        );
        // Hooking both WITHOUT a pathname guard double-counts every load:
        // React Router calls replaceState during mount, so the initial
        // pageview fires again from the wrapper. Measured 2x on a real
        // install — plausible-looking and permanently wrong. Hooking only
        // pushState is not the fix either; that undercounts Router
        // navigations.
        assert!(
            snippet.contains("lastPath"),
            "snippet must dedupe pageviews on pathname or every figure is ~2x high"
        );
        assert!(snippet.contains("function safeReferrer"));
        assert!(snippet.contains("u.search = \"\""));
        assert!(snippet.contains("u.hash = \"\""));
        assert!(
            !snippet.contains("r: document.referrer"),
            "the beacon must not transmit the raw referrer before server normalization"
        );
        assert!(
            !snippet.contains("http://") && !snippet.contains("https://"),
            "the collect endpoint must stay RELATIVE — an absolute host beacons to the \
             visitor's own machine and is blocked as mixed content"
        );
        let prompt = setup["agentPrompt"].as_str().unwrap();
        assert!(prompt.contains("window.permagent.event"));
        // The install's one total-silent-failure mode. Omitting it cost ~3
        // hours on the first real install: helmet's script-src 'self' refused
        // the inline snippet, producing zero events and no error anywhere.
        assert!(
            prompt.contains("Content Security Policy") || prompt.contains("CONTENT SECURITY"),
            "brief must make the agent check CSP before injecting an inline script"
        );
        // The env var went on the Postgres service on the first real install:
        // everything looked right and the only symptom was an ambiguous 401.
        assert!(
            prompt.contains("SERVICE THAT RUNS THIS APP'S SERVER PROCESS"),
            "brief must disambiguate WHICH service gets the key"
        );
        // The brief must carry the drain contract and a real secret, or the
        // agent on the other end cannot build a working relay.
        assert!(prompt.contains(DRAIN_PATH));
        assert!(prompt.contains("x-permagent-key"));
        let secret = setup["drainSecret"].as_str().unwrap();
        assert_eq!(secret.len(), 64, "256-bit hex drain secret");
        assert!(
            prompt.contains(secret),
            "brief must embed the actual secret"
        );
        // Permagent mints the visitor salt too. The brief used to say "use a
        // fixed server-side salt", leaving the coding agent to invent one:
        // unrecorded, unrotatable, and often a literal made up on the spot.
        let salt = setup["visitorSalt"].as_str().unwrap();
        assert_eq!(salt.len(), 64, "256-bit hex visitor salt");
        assert_ne!(salt, secret, "the two credentials must be distinct");
        assert!(
            prompt.contains(&format!("PERMAGENT_ANALYTICS_SALT={salt}")),
            "brief must embed the generated salt as an env var"
        );
        assert!(
            prompt.contains(&format!("PERMAGENT_ANALYTICS_KEY={secret}")),
            "brief must embed the key as an env var"
        );
        assert_eq!(setup["receiving"], serde_json::json!(false));

        // Re-enable is idempotent: same key.
        let (_, setup2) = request(
            &app,
            "POST",
            &format!("/api/projects/{}/analytics/first_party/enable", project.id),
            None,
        )
        .await;
        assert_eq!(setup2["siteKey"].as_str().unwrap(), site_key);

        // Beacons ingest without auth and without a JSON content type.
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{site_key}"),
                serde_json::json!({ "k": "pv", "p": "/pricing", "r": "https://news.ycombinator.com/" }),
            )
            .await,
            StatusCode::ACCEPTED
        );
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{site_key}"),
                serde_json::json!({ "k": "ev", "p": "/pricing", "n": "signup" }),
            )
            .await,
            StatusCode::ACCEPTED
        );
        // The live collect path accepts both spellings. If they ever differ,
        // the explicit descriptive field is the documented winner.
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{site_key}"),
                serde_json::json!({
                    "k": "ev",
                    "p": "/pricing",
                    "r": "https://legacy.example/thread",
                    "referrer": "https://reddit.com/r/example/comments/abc"
                }),
            )
            .await,
            StatusCode::ACCEPTED
        );
        // The project's public site URL, not the analytics relay URL, is the
        // authority for self-referral filtering. This hit must not appear as
        // a referred-chatter link or inflate the external host totals.
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{site_key}"),
                serde_json::json!({
                    "k": "pv",
                    "p": "/deals",
                    "referrer": "https://grocerysaver.ca/pricing?session=private#top"
                }),
            )
            .await,
            StatusCode::ACCEPTED
        );
        let collected_referrer: Option<String> = sqlx::query_scalar(
            "SELECT referrer FROM analytics_events WHERE project_id = ?1 AND kind = 'event' \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(&project.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            collected_referrer.as_deref(),
            Some("https://reddit.com/r/example/comments/abc")
        );

        // Unknown key 404s; malformed body 400s.
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{}", "0".repeat(32)),
                serde_json::json!({ "k": "pv" }),
            )
            .await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{site_key}"),
                serde_json::json!("nope")
            )
            .await,
            StatusCode::BAD_REQUEST
        );

        // Stats aggregate what was ingested.
        let (status, stats) = request(
            &app,
            "GET",
            &format!(
                "/api/projects/{}/analytics/first_party/stats?days=7",
                project.id
            ),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["enabled"], serde_json::json!(true));
        assert_eq!(stats["receiving"], serde_json::json!(true));
        assert_eq!(stats["pageviews"], serde_json::json!(2));
        assert_eq!(stats["deviceSignatures"], serde_json::json!(1));
        // Bots are excluded by default, and the count of what was filtered is
        // surfaced so a filtered figure never reads as a quiet day.
        assert_eq!(stats["includingBots"], serde_json::json!(false));
        assert!(stats["botsExcluded"].is_number());
        // `/pricing` and `/deals` each have one pageview, so neither is a
        // meaningful winner. SQLite is free to return tied GROUP BY rows in
        // either order; assert the aggregate rather than an accidental order.
        let top_pages = stats["topPages"].as_array().unwrap();
        assert!(top_pages.iter().any(|page| {
            page["name"] == serde_json::json!("/pricing") && page["count"] == serde_json::json!(1)
        }));
        assert!(top_pages.iter().any(|page| {
            page["name"] == serde_json::json!("/deals") && page["count"] == serde_json::json!(1)
        }));
        // Grouped by HOST, not raw URL: a hundred deep links from one site are
        // one source, not a hundred rows.
        assert_eq!(
            stats["topReferrers"][0]["name"],
            serde_json::json!("news.ycombinator.com")
        );
        assert_eq!(
            stats["topReferrerLinks"][0]["name"],
            serde_json::json!("https://news.ycombinator.com/")
        );
        // First-touch source/medium from the shared referrer map (no utm_*).
        let top_sources = stats["topSources"].as_array().unwrap();
        assert!(top_sources.iter().any(|source| {
            source["name"] == serde_json::json!("news.ycombinator.com / referral")
                && source["count"] == serde_json::json!(1)
        }));
        assert!(
            top_sources.iter().all(|source| {
                source["name"] != serde_json::json!("grocerysaver.ca / referral")
            }),
            "the project's own host must not become a traffic source: {top_sources:?}"
        );
        assert_eq!(stats["topEvents"][0]["name"], serde_json::json!("signup"));
    }

    /// Signed-up users is the ONLY people-count this pipeline is allowed to
    /// produce, and it is only producible when the site itself attaches a
    /// `user_id` to an event. The three states must stay distinguishable:
    ///
    /// * no site-supplied identity anywhere  → `None` (an honest gap; the UI
    ///   must show what to instrument, never a zero)
    /// * identity instrumented, none in this window → `Some(0)` (a real zero)
    /// * identity in the window → distinct PEOPLE, so one person firing the
    ///   same event twice counts once
    ///
    /// The counter-cases matter as much: the figure must never equal the number
    /// of signup EVENTS, nor `deviceSignatures`/`sessions`, because each of
    /// those would be a fabricated headcount.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn signed_up_users_counts_people_or_admits_it_cannot() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, collect_app, pool, _state) = test_app().await;

        async fn enable(app: &Router, project_id: &str) -> String {
            let (status, setup) = request(
                app,
                "POST",
                &format!("/api/projects/{project_id}/analytics/first_party/enable"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            setup["siteKey"].as_str().unwrap().to_string()
        }
        async fn stats_for(app: &Router, project_id: &str, days: u32) -> serde_json::Value {
            let (status, stats) = request(
                app,
                "GET",
                &format!("/api/projects/{project_id}/analytics/first_party/stats?days={days}"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            stats
        }

        // ── A site with NO identity instrumented ──
        let silent = seed_project(&pool, "fp-identity-silent").await;
        let silent_key = enable(&app, &silent.id).await;
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{silent_key}"),
                serde_json::json!({ "k": "pv", "p": "/" }),
            )
            .await,
            StatusCode::ACCEPTED
        );
        // An event WITH properties but no user_id — properties alone are not
        // identity.
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{silent_key}"),
                serde_json::json!({
                    "k": "ev", "p": "/signup", "n": "signup_complete",
                    "d": { "plan": "free" }
                }),
            )
            .await,
            StatusCode::ACCEPTED
        );
        let silent_stats = stats_for(&app, &silent.id, 7).await;
        assert_eq!(
            silent_stats["signedUpUsers"],
            serde_json::json!(null),
            "a site that reports no identity must yield null, never 0 — a zero \
             would read as 'nobody signed up' when the truth is 'nothing counts \
             people here'"
        );
        assert_eq!(silent_stats["signupEventName"], serde_json::json!(null));
        // The forbidden substitutions: this project HAS a device signature, a
        // session and one signup event, and none of them may leak into the
        // user count.
        assert!(silent_stats["deviceSignatures"].as_i64().unwrap() > 0);

        // ── A site that DOES report identity ──
        let ladle = seed_project(&pool, "fp-identity-reporting").await;
        let ladle_key = enable(&app, &ladle.id).await;
        let signup = |user: &str| {
            serde_json::json!({
                "k": "ev", "p": "/signup", "n": "signup_complete",
                "d": { "user_id": user }
            })
        };
        // Alice signs up twice (a retry, or a second device) — one person.
        for body in [
            signup("11111111-1111-4111-8111-111111111111"),
            signup("11111111-1111-4111-8111-111111111111"),
            signup("22222222-2222-4222-8222-222222222222"),
        ] {
            assert_eq!(
                beacon(&collect_app, &format!("/collect/{ladle_key}"), body).await,
                StatusCode::ACCEPTED
            );
        }
        // A different event also carrying Alice's id: she is still one person,
        // and this event must not win the "which event names the figure" vote.
        assert_eq!(
            beacon(
                &collect_app,
                &format!("/collect/{ladle_key}"),
                serde_json::json!({
                    "k": "ev", "p": "/checkout", "n": "checkout_complete",
                    "d": { "user_id": "11111111-1111-4111-8111-111111111111" }
                }),
            )
            .await,
            StatusCode::ACCEPTED
        );

        let ladle_stats = stats_for(&app, &ladle.id, 7).await;
        assert_eq!(
            ladle_stats["signedUpUsers"],
            serde_json::json!(2),
            "two distinct user_ids across four events: the same id twice counts once"
        );
        assert_eq!(
            ladle_stats["signupEventName"],
            serde_json::json!("signup_complete"),
            "the source event is READ FROM THE DATA (most distinct user_ids), \
             not hardcoded"
        );
        // Guard the three fabrications this metric exists to prevent.
        let signup_events = ladle_stats["topEvents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == serde_json::json!("signup_complete"))
            .unwrap()["count"]
            .as_i64()
            .unwrap();
        assert_eq!(signup_events, 3, "three signup EVENTS were ingested");
        assert_ne!(
            ladle_stats["signedUpUsers"].as_i64().unwrap(),
            signup_events,
            "a count of signup events is not a count of people"
        );
        assert_ne!(
            ladle_stats["signedUpUsers"].as_i64().unwrap(),
            ladle_stats["deviceSignatures"].as_i64().unwrap(),
            "device signatures are not people"
        );

        // ── Identity instrumented, but nobody in THIS window: a real zero ──
        // Age every row out of the window rather than the table: the site still
        // reports identity, so the honest answer is 0, not "no source".
        sqlx::query(
            "UPDATE analytics_events SET created_at = datetime('now', '-40 days')
             WHERE project_id = ?1",
        )
        .bind(&ladle.id)
        .execute(&pool)
        .await
        .unwrap();
        let quiet = stats_for(&app, &ladle.id, 7).await;
        assert_eq!(
            quiet["signedUpUsers"],
            serde_json::json!(0),
            "a site that reports identity and had no signups this window is a \
             REAL zero, and must not collapse back into the null gap"
        );
        assert_eq!(
            quiet["signupEventName"],
            serde_json::json!("signup_complete"),
            "an empty window still names the event it would have counted"
        );
    }

    fn lag_config(cursor: Option<&str>, latest: Option<&str>) -> FirstPartyConfig {
        FirstPartyConfig {
            site_key: "k".repeat(32),
            ingest_base: None,
            drain_url: None,
            cursor: cursor.map(str::to_string),
            last_drain_at: None,
            last_error: None,
            relay_latest_id: latest.map(str::to_string),
            frustration_clicks: false,
            identify: false,
        }
    }

    #[test]
    fn beacon_bot_flag_is_true_only_for_one_or_true() {
        use serde_json::json;
        assert!(beacon_bot_flag(Some(&json!(1))));
        assert!(beacon_bot_flag(Some(&json!(true))));
        assert!(!beacon_bot_flag(None));
        assert!(!beacon_bot_flag(Some(&json!(0))));
        assert!(!beacon_bot_flag(Some(&json!(2))));
        assert!(!beacon_bot_flag(Some(&json!(false))));
        assert!(!beacon_bot_flag(Some(&json!("1"))));
        assert!(!beacon_bot_flag(Some(&serde_json::Value::Null)));
        let body: BeaconBody = serde_json::from_str(r#"{"k":"pv","b":1}"#).unwrap();
        assert!(beacon_bot_flag(body.b.as_ref()));
        let body: BeaconBody = serde_json::from_str(r#"{"k":"pv"}"#).unwrap();
        assert!(!beacon_bot_flag(body.b.as_ref()));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn collector_honours_the_bot_flag_regardless_of_user_agent() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-analytics-bot-flag").await;
        let (status, setup) = request(
            &app,
            "POST",
            &format!("/api/projects/{}/analytics/first_party/enable", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let site_key = setup["siteKey"].as_str().unwrap().to_string();
        let uri = format!("/collect/{site_key}");

        assert_eq!(
            beacon_with_ua(
                &collect_app,
                &uri,
                serde_json::json!({ "k": "pv", "p": "/flagged", "b": 1 }),
                CHROME_UA,
            )
            .await,
            StatusCode::ACCEPTED
        );
        assert_eq!(
            beacon_with_ua(
                &collect_app,
                &uri,
                serde_json::json!({ "k": "pv", "p": "/unflagged" }),
                CHROME_UA,
            )
            .await,
            StatusCode::ACCEPTED
        );

        let is_bot = |path: &'static str| {
            let pool = pool.clone();
            let project_id = project.id.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT is_bot FROM analytics_events WHERE project_id = ?1 AND path = ?2",
                )
                .bind(project_id)
                .bind(path)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(is_bot("/flagged").await, 1);
        assert_eq!(is_bot("/unflagged").await, 0);
    }

    #[test]
    fn beacon_referrer_wire_variants_have_deterministic_precedence() {
        let cases = [
            (
                r#"{"r":"https://legacy.example/thread"}"#,
                Some("https://legacy.example/thread"),
            ),
            (
                r#"{"referrer":"https://reddit.com/r/example/comments/abc"}"#,
                Some("https://reddit.com/r/example/comments/abc"),
            ),
            (
                r#"{"r":"https://reddit.com/r/example/comments/abc","referrer":"https://reddit.com/r/example/comments/abc"}"#,
                Some("https://reddit.com/r/example/comments/abc"),
            ),
            (
                r#"{"r":"https://legacy.example/thread","referrer":"https://reddit.com/r/example/comments/abc"}"#,
                Some("https://reddit.com/r/example/comments/abc"),
            ),
        ];
        for (json, expected) in cases {
            let body: BeaconBody = serde_json::from_str(json).unwrap();
            assert_eq!(body.normalized_referrer().as_deref(), expected);
        }
    }

    #[test]
    fn referrer_storage_is_bounded_and_http_only() {
        assert_eq!(
            validated_referrer(Some("https://www.example.com/thread".to_string())).as_deref(),
            Some("https://www.example.com/thread")
        );
        assert_eq!(
            validated_referrer(Some(
                "https://www.reddit.com/r/example/comments/abc?token=private#comment-1".to_string(),
            ))
            .as_deref(),
            Some("https://www.reddit.com/r/example/comments/abc")
        );
        assert!(validated_referrer(Some("javascript:alert(1)".to_string())).is_none());
        assert!(validated_referrer(Some("file:///etc/passwd".to_string())).is_none());
        assert!(validated_referrer(Some("not a url".to_string())).is_none());
        let long = format!("https://example.com/{}", "x".repeat(700));
        let bounded = validated_referrer(Some(long)).unwrap();
        assert!(bounded.chars().count() <= 512);
    }

    #[test]
    fn legacy_referrer_links_are_sanitized_before_grow_display() {
        assert_eq!(
            display_referrer_link(
                "https://www.reddit.com/r/example/comments/abc?token=private#comment-1"
            )
            .as_deref(),
            Some("https://www.reddit.com/r/example/comments/abc")
        );
        assert!(display_referrer_link("javascript:alert(1)").is_none());
    }

    /// Drain lag is only ever computed, never guessed. A pre-v41 relay (no
    /// `latestId`) and a string-id relay both yield `None` — a guessed zero
    /// would read as "caught up", which is the exact lie the figure exists
    /// to kill.
    #[test]
    fn drain_lag_is_honest_about_what_it_can_know() {
        assert_eq!(
            drain_lag_events(&lag_config(Some("1200"), Some("1237"))),
            Some(37)
        );
        // Caught up (or the relay pruned): clamped to zero, not negative.
        assert_eq!(
            drain_lag_events(&lag_config(Some("1237"), Some("1200"))),
            Some(0)
        );
        assert_eq!(drain_lag_events(&lag_config(Some("1200"), None)), None);
        assert_eq!(drain_lag_events(&lag_config(None, Some("1237"))), None);
        assert_eq!(
            drain_lag_events(&lag_config(Some("uuid-a"), Some("uuid-b"))),
            None
        );
    }

    /// ITEM: surface drain lag. The poller has captured `relay_latest_id`
    /// since v41 but never surfaced it — a healthy cursor and a growing
    /// backlog looked identical from the stats the Grow UI reads. The stats
    /// payload now carries `drainLagEvents` and `lastDrainAt`.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn stats_surface_drain_lag_and_freshness() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-drain-lag").await;

        let mut config = lag_config(Some("1200"), Some("1237"));
        config.drain_url = Some("https://example.org/api/permagent-analytics/drain".into());
        config.last_drain_at = Some("2026-08-10T12:00:00Z".into());
        write_config(&pool, project.clone(), &config).await.unwrap();

        let (status, stats) = request(
            &app,
            "GET",
            &format!("/api/projects/{}/analytics/first_party/stats", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["drainLagEvents"], serde_json::json!(37));
        assert_eq!(
            stats["lastDrainAt"],
            serde_json::json!("2026-08-10T12:00:00Z")
        );

        // A relay that never reported latestId yields an honest null, not 0.
        let older = seed_project(&pool, "fp-drain-lag-pre-v41").await;
        write_config(&pool, older.clone(), &lag_config(Some("1200"), None))
            .await
            .unwrap();
        let (status, stats) = request(
            &app,
            "GET",
            &format!("/api/projects/{}/analytics/first_party/stats", older.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["drainLagEvents"], serde_json::json!(null));
    }

    /// REGRESSION. `events_last_5m` compared the stored `…T…Z` text against
    /// `datetime('now', '-5 minutes')` (which has a space), so every row from
    /// earlier the same UTC day counted as "in the last 5 minutes".
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn events_last_5m_counts_only_the_last_five_minutes() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-live-5m").await;
        let now = chrono::Utc::now();
        let at = |ago: chrono::Duration, offset_style: bool| {
            let t = now - ago;
            if offset_style {
                t.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
            } else {
                t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
            }
        };
        let rows = [
            // 3 minutes old, in both RFC 3339 styles: two of the three that count.
            at(chrono::Duration::minutes(3), false),
            at(chrono::Duration::minutes(3), true),
            // The drain stores a relay's time verbatim, space and all.
            (now - chrono::Duration::minutes(3))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
            // 10 minutes old: the row that, unlike the 2-hour ones (the
            // previous date between 00:00 and 02:00 UTC), is on today's date
            // at every hour the test can run, so it catches a text compare.
            at(chrono::Duration::minutes(10), false),
            at(chrono::Duration::minutes(10), true),
            // 2 hours old and yesterday: must not.
            at(chrono::Duration::hours(2), false),
            at(chrono::Duration::hours(2), true),
            at(chrono::Duration::hours(26), false),
            at(chrono::Duration::hours(26), true),
        ];
        for created_at in &rows {
            sqlx::query(
                "INSERT INTO analytics_events (project_id, kind, path, is_bot, created_at)
                 VALUES (?1, 'pageview', '/', 0, ?2)",
            )
            .bind(&project.id)
            .bind(created_at)
            .execute(&pool)
            .await
            .unwrap();
        }
        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(count_events_last_5m(&mut conn, &project.id).await, Some(3));
        drop(conn);

        // And the endpoint reports the same, with the live fields on it.
        let (status, stats) = request(
            &app,
            "GET",
            &format!("/api/projects/{}/analytics/first_party/stats", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["eventsLast5m"], serde_json::json!(3));
        assert_eq!(stats["refreshing"], serde_json::json!(false));
        assert_eq!(stats["receiving"], serde_json::json!(true));
        // `fresh=1` computes now and answers the same.
        let (status, fresh) = request(
            &app,
            "GET",
            &format!(
                "/api/projects/{}/analytics/first_party/stats?fresh=1",
                project.id
            ),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fresh["eventsLast5m"], serde_json::json!(3));
        assert_eq!(fresh["refreshing"], serde_json::json!(false));
    }

    /// Sets the test-only cache windows and clears them when dropped, so a
    /// failing assertion cannot leave them set for the next test.
    struct WindowsOverride;
    impl WindowsOverride {
        fn set(ttl: Duration, max_stale: Duration) -> Self {
            *test_windows().lock().unwrap_or_else(|e| e.into_inner()) = Some((ttl, max_stale));
            Self
        }
        fn none() -> Self {
            *test_windows().lock().unwrap_or_else(|e| e.into_inner()) = None;
            Self
        }
    }
    impl Drop for WindowsOverride {
        fn drop(&mut self) {
            *test_windows().lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    async fn insert_recent_pageviews(pool: &Pool<Sqlite>, project_id: &str, n: usize) {
        for i in 0..n {
            sqlx::query(
                "INSERT INTO analytics_events
                   (project_id, kind, path, is_bot, visitor_hash, session_id, created_at)
                 VALUES (?1, 'pageview', '/', 0, ?2, ?3, ?4)",
            )
            .bind(project_id)
            .bind(format!("v{i}"))
            .bind(format!("s{i}"))
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(pool)
            .await
            .unwrap();
        }
    }

    async fn stats_json(app: &Router, project_id: &str, query: &str) -> serde_json::Value {
        let (status, stats) = request(
            app,
            "GET",
            &format!("/api/projects/{project_id}/analytics/first_party/stats{query}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        stats
    }

    /// Wait until the stats endpoint reports `pageviews` (a background refresh
    /// landed), without the call that checks it starting a refresh of its own
    /// that is not needed.
    async fn wait_for_pageviews(
        app: &Router,
        project_id: &str,
        pageviews: i64,
        and_current: bool,
    ) -> serde_json::Value {
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let stats = stats_json(app, project_id, "").await;
            if stats["pageviews"] == serde_json::json!(pageviews)
                && (!and_current || stats["refreshing"] == false)
            {
                return stats;
            }
        }
        panic!("the background refresh never landed");
    }

    /// The stale path the handler takes in production: an older computation is
    /// served at once and says so, the live figures are read per request, and
    /// the refresh lands behind it. `?fresh=1` never answers stale.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_stale_result_is_served_as_refreshing_with_live_fields_read_now() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-stale-served").await;
        let _windows = WindowsOverride::set(Duration::ZERO, Duration::from_secs(3600));
        insert_recent_pageviews(&pool, &project.id, 4).await;

        let first = stats_json(&app, &project.id, "").await;
        assert_eq!(first["pageviews"], serde_json::json!(4));
        assert_eq!(first["refreshing"], serde_json::json!(false));

        insert_recent_pageviews(&pool, &project.id, 3).await;
        let second = stats_json(&app, &project.id, "").await;
        assert_eq!(second["refreshing"], serde_json::json!(true));
        assert_eq!(
            second["pageviews"],
            serde_json::json!(4),
            "the aggregates are the older computation"
        );
        assert_eq!(
            second["eventsLast5m"],
            serde_json::json!(7),
            "the live counter is read on this request"
        );
        assert_eq!(second["refreshError"], serde_json::json!(null));

        let landed = wait_for_pageviews(&app, &project.id, 7, false).await;
        assert_eq!(landed["pageviews"], serde_json::json!(7));

        insert_recent_pageviews(&pool, &project.id, 2).await;
        let fresh = stats_json(&app, &project.id, "?fresh=1").await;
        assert_eq!(fresh["pageviews"], serde_json::json!(9));
        assert_eq!(fresh["refreshing"], serde_json::json!(false));
    }

    /// A drain pass writes its cursor and time through `persist_drain_state`;
    /// that must not drop the cached aggregates (it threw away the boot
    /// prewarm). Only a pass that ingests rows marks them stale, and the old
    /// value is then served while one refresh runs.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_drain_keeps_the_cached_stats_and_marks_them_stale_only_when_it_ingests() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-drain-keeps-cache").await;
        let mut config = lag_config(Some("1"), Some("1"));
        config.drain_url = Some("https://example.org/api/permagent-analytics/drain".into());
        write_config(&pool, project.clone(), &config).await.unwrap();
        let _windows =
            WindowsOverride::set(Duration::from_secs(3600), Duration::from_secs(6 * 3600));
        insert_recent_pageviews(&pool, &project.id, 4).await;

        let warmed = stats_json(&app, &project.id, "").await;
        assert_eq!(warmed["pageviews"], serde_json::json!(4));

        // The boot drain: rows arrive, the pass records its progress.
        insert_recent_pageviews(&pool, &project.id, 3).await;
        config.last_drain_at = Some("2026-12-17T08:00:00Z".into());
        persist_drain_state(&pool, &project, &config).await.unwrap();
        let after_persist = stats_json(&app, &project.id, "").await;
        assert_eq!(after_persist["refreshing"], serde_json::json!(false));
        assert_eq!(
            after_persist["pageviews"],
            serde_json::json!(4),
            "persisting the drain state did not drop the cached aggregates"
        );
        assert_eq!(
            after_persist["lastDrainAt"],
            serde_json::json!("2026-12-17T08:00:00Z"),
            "the drain fields are live"
        );

        // The pass ingested rows: stale but served, refreshed behind it.
        mark_stats_stale(&project.id);
        let stale = stats_json(&app, &project.id, "").await;
        assert_eq!(stale["refreshing"], serde_json::json!(true));
        assert_eq!(stale["pageviews"], serde_json::json!(4));
        let refreshed = wait_for_pageviews(&app, &project.id, 7, true).await;
        assert_eq!(refreshed["refreshing"], serde_json::json!(false));
    }

    #[test]
    fn a_failed_sub_query_fails_the_computation_instead_of_becoming_an_answer() {
        assert_eq!(strict(Ok::<_, sqlx::Error>(5), "x"), Ok(5));
        assert_eq!(
            strict(Err::<i64, _>(sqlx::Error::PoolTimedOut), "x"),
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        );
    }

    #[tokio::test]
    async fn a_fresh_caller_never_joins_a_run_that_began_before_the_latest_mark() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let hour = Duration::from_secs(3600);
        // A slow run starts, then a drain marks the slot stale.
        let slow = {
            let (flight, runs) = (flight.clone(), runs.clone());
            tokio::spawn(async move {
                flight
                    .get_or_compute_marked("k", hour, hour, counted(&runs, 200, 1))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        flight.mark_stale(|k| *k == "k");
        // The Refresh button must not wait on the run that read before the
        // drain: it starts its own.
        let current = flight
            .get_or_compute_current("k", counted(&runs, 1, 2))
            .await;
        assert_eq!(current, Ok(2));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        // It began before the mark, so even its own caller is told it is not current.
        assert_eq!(slow.await.unwrap(), Ok((1, true)));
        // The older run finishing last did not put its older data back.
        tokio::time::sleep(Duration::from_millis(250)).await;
        let held = flight
            .get_or_compute_marked("k", hour, hour, counted(&runs, 1, 3))
            .await;
        assert_eq!(held, Ok((2, false)));
    }

    #[tokio::test]
    async fn joining_a_run_that_began_before_a_mark_is_reported_as_refreshing() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let hour = Duration::from_secs(3600);
        // Cold: the prewarm starts, then the boot drain marks the slot.
        let prewarm = {
            let (flight, runs) = (flight.clone(), runs.clone());
            tokio::spawn(async move {
                flight
                    .get_or_compute_marked("k", hour, hour, counted(&runs, 200, 1))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        flight.mark_stale(|k| *k == "k");
        // The owner opens the tab and joins the older run: its answer is not
        // current, so it must say so (the page polls on it).
        let joined = flight
            .get_or_compute_marked("k", hour, hour, counted(&runs, 1, 2))
            .await;
        assert_eq!(joined, Ok((1, true)));
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "it joined, it did not start a run"
        );
        assert_eq!(prewarm.await.unwrap(), Ok((1, true)));
    }

    #[tokio::test]
    async fn a_failed_refresh_is_reported_and_not_retried_at_once() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let hour = Duration::from_secs(3600);
        flight
            .get_or_compute_marked("k", hour, hour, counted(&runs, 1, 1))
            .await
            .unwrap();
        flight.mark_stale(|k| *k == "k");
        let failing = |runs: &Arc<AtomicUsize>| {
            let runs = runs.clone();
            move || async move {
                runs.fetch_add(1, Ordering::SeqCst);
                Err::<u32, &'static str>("boom")
            }
        };
        let served = flight
            .get_or_compute_marked("k", hour, hour, failing(&runs))
            .await;
        assert_eq!(served, Ok((1, true)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(flight.last_refresh_failure(&"k").is_some());
        let again = flight
            .get_or_compute_marked("k", hour, hour, failing(&runs))
            .await;
        assert_eq!(again, Ok((1, true)), "the old value keeps being served");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            runs.load(Ordering::SeqCst),
            2,
            "the first value plus one failed refresh; the call right after it started no other"
        );
    }

    /// The live reads must be index ranges, not scans of the project's rows.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_live_reads_use_an_index_range() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (_app, _collect_app, pool, _state) = test_app().await;
        for sql in [
            EVENTS_LAST_5M_SQL,
            "SELECT EXISTS(SELECT 1 FROM analytics_events WHERE project_id = ?1)",
        ] {
            let plan: Vec<(i64, i64, i64, String)> =
                sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
                    .bind("p")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            let text = plan
                .iter()
                .map(|r| r.3.as_str())
                .collect::<Vec<_>>()
                .join(" | ");
            println!("{sql}\n  -> {text}");
            assert!(
                text.contains("USING INDEX") || text.contains("USING COVERING INDEX"),
                "expected an index search, got: {text}"
            );
            assert!(!text.contains("SCAN analytics_events"), "full scan: {text}");
        }
    }

    #[tokio::test]
    async fn marked_and_stale_results_are_reported_as_refreshing_and_fresh_never_is() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let hour = Duration::from_secs(3600);
        let first = flight
            .get_or_compute_marked("k", hour, hour, counted(&runs, 1, 1))
            .await;
        assert_eq!(first, Ok((1, false)));
        let again = flight
            .get_or_compute_marked("k", hour, hour, counted(&runs, 1, 2))
            .await;
        assert_eq!(again, Ok((1, false)), "inside the window it is current");
        // A drain pass marks it: the value is kept, served as refreshing, and
        // refreshed once behind the answer.
        flight.mark_stale(|k| *k == "k");
        let marked = flight
            .get_or_compute_marked("k", hour, hour, counted(&runs, 100, 3))
            .await;
        assert_eq!(marked, Ok((1, true)));
        tokio::time::sleep(Duration::from_millis(250)).await;
        let after = flight
            .get_or_compute_marked("k", hour, hour, counted(&runs, 1, 4))
            .await;
        assert_eq!(after, Ok((3, false)));
        // `fresh=1`: no window at all, so it waits for a computation.
        let forced = flight
            .get_or_compute_marked("k", Duration::ZERO, Duration::ZERO, counted(&runs, 1, 5))
            .await;
        assert_eq!(forced, Ok((5, false)));
        // A deletion drops the value outright rather than serving it stale.
        flight.invalidate(|k| *k == "k");
        let dropped = flight
            .get_or_compute_marked("k", hour, hour, counted(&runs, 1, 6))
            .await;
        assert_eq!(dropped, Ok((6, false)));
    }

    /// The Refresh button's wiring. It POSTs to this route with `{}` — no
    /// `drainUrl` — meaning "leave the target alone, just go and pull". That
    /// distinction is the whole test: the field used to be Option<String>
    /// where absent and empty both cleared the configuration, so wiring
    /// Refresh here would have silently switched analytics OFF on the first
    /// click. An explicit empty string must still clear it, because that is
    /// how the panel turns ingestion off.
    ///
    /// The route runs a drain pass on every call and is deliberately not
    /// subject to the daily pacing — that is what makes a once-a-day poller
    /// acceptable. There is no drain URL configured here, so the pass is a
    /// no-op and this test stays hermetic (no outbound HTTP); the pass itself
    /// is covered in `analytics_drain`.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn refresh_drains_without_clearing_the_configured_target() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-refresh-drains").await;
        let drain = format!("/api/projects/{}/analytics/first_party/drain", project.id);

        request(
            &app,
            "POST",
            &format!("/api/projects/{}/analytics/first_party/enable", project.id),
            Some(serde_json::json!({})),
        )
        .await;

        // Setup: point it at the site. The pasted cursor params are stripped —
        // keeping them is what pinned Evntally to page one for two weeks.
        let (status, setup) = request(
            &app,
            "POST",
            &drain,
            Some(serde_json::json!({
                "drainUrl": "https://example.org/api/permagent-analytics/drain?since=0&limit=500"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            setup["drainUrl"],
            serde_json::json!("https://example.org/api/permagent-analytics/drain"),
            "since/limit belong to the poller, not the stored URL"
        );

        // Refresh: no drainUrl at all. The target must survive.
        let (status, after) = request(&app, "POST", &drain, Some(serde_json::json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            after["drainUrl"],
            serde_json::json!("https://example.org/api/permagent-analytics/drain"),
            "a bodyless refresh must not clear the drain target"
        );

        // And with no body whatsoever, which is what a bare POST sends.
        let (status, after) = request(&app, "POST", &drain, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            after["drainUrl"],
            serde_json::json!("https://example.org/api/permagent-analytics/drain")
        );

        // An explicit empty string still means "stop ingesting".
        let (status, cleared) = request(
            &app,
            "POST",
            &drain,
            Some(serde_json::json!({ "drainUrl": "" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            cleared["drainUrl"],
            serde_json::json!(null),
            "an explicit empty string is how the panel clears the target"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn disabled_project_reports_honestly() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-analytics-disabled").await;

        let (status, setup) = request(
            &app,
            "GET",
            &format!("/api/projects/{}/analytics/first_party", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(setup["enabled"], serde_json::json!(false));
        assert_eq!(setup["siteKey"], serde_json::json!(null));

        let (status, stats) = request(
            &app,
            "GET",
            &format!("/api/projects/{}/analytics/first_party/stats", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["enabled"], serde_json::json!(false));
        assert_eq!(stats["receiving"], serde_json::json!(false));
        assert_eq!(stats["pageviews"], serde_json::json!(0));
        // A project with no events at all has no prior period to compare
        // against — null, never a fabricated zero (or a fabricated "flat").
        assert_eq!(stats["previousPeriod"], serde_json::json!(null));
        assert_eq!(stats["period"]["days"], serde_json::json!(30));
        assert!(stats["period"]["start"].as_str().is_some());
        assert!(stats["period"]["end"].as_str().is_some());

        // Unknown project 404s.
        let (status, _) = request(
            &app,
            "GET",
            "/api/projects/does-not-exist/analytics/first_party",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// Insert a row the way a drained relay does — full control over identity,
    /// timestamp and bot flag, which the beacon path deliberately does not give.
    #[allow(clippy::too_many_arguments)]
    async fn insert_event(
        pool: &Pool<Sqlite>,
        project_id: &str,
        kind: &str,
        path: &str,
        name: Option<&str>,
        session: Option<&str>,
        visitor: &str,
        at: &str,
        is_bot: i64,
    ) {
        sqlx::query(
            "INSERT INTO analytics_events
               (project_id, kind, path, name, visitor_hash, session_id, created_at, is_bot)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(project_id)
        .bind(kind)
        .bind(path)
        .bind(name)
        .bind(visitor)
        .bind(session)
        .bind(at)
        .bind(is_bot)
        .execute(pool)
        .await
        .unwrap();
    }

    /// Timestamps are derived from ONE base instant, not from `now()` per row:
    /// two `Utc::now()` calls are microseconds apart, and a 20.0003-second gap
    /// would make every median assertion below flaky rather than exact.
    fn stamp(base: chrono::DateTime<chrono::Utc>, plus_seconds: i64) -> String {
        (base + chrono::Duration::seconds(plus_seconds))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string()
    }

    /// The builder's dropdown must come from what this project ACTUALLY sent —
    /// a hardcoded list of "common" event names produces funnels that are empty
    /// for reasons the user cannot see.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn step_options_come_from_real_rows_and_exclude_bots() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-step-options").await;
        // One base instant for every row in this test — see `stamp`.
        let base = chrono::Utc::now() - chrono::Duration::minutes(60);

        for i in 0..3 {
            insert_event(
                &pool,
                &project.id,
                "event",
                "/p",
                Some("cta_click"),
                Some(&format!("s{i}")),
                &format!("v{i}"),
                &stamp(base, i),
                0,
            )
            .await;
        }
        insert_event(
            &pool,
            &project.id,
            "event",
            "/p",
            Some("rare_event"),
            Some("s9"),
            "v9",
            &stamp(base, 9),
            0,
        )
        .await;
        insert_event(
            &pool,
            &project.id,
            "pageview",
            "/pricing",
            None,
            Some("s1"),
            "v1",
            &stamp(base, 60),
            0,
        )
        .await;
        // A crawler's event name must not be offered as a funnel step.
        insert_event(
            &pool,
            &project.id,
            "event",
            "/p",
            Some("bot_only_event"),
            Some("sb"),
            "vb",
            &stamp(base, 120),
            1,
        )
        .await;
        // Snippet v3's own telemetry outnumbers every site event, and is
        // neither a funnel step nor one of the site's events.
        for i in 0..5 {
            insert_event(
                &pool,
                &project.id,
                "event",
                "/p",
                Some(if i % 2 == 0 {
                    "engagement"
                } else {
                    "web_vitals"
                }),
                Some(&format!("t{i}")),
                &format!("vt{i}"),
                &stamp(base, 200 + i),
                0,
            )
            .await;
        }

        let (status, opts) = request(
            &app,
            "GET",
            &format!(
                "/api/projects/{}/analytics/first_party/step_options",
                project.id
            ),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let events = opts["events"].as_array().unwrap();
        // Ordered by frequency, so the step people mean is the first one offered.
        assert_eq!(events[0]["name"], serde_json::json!("cta_click"));
        assert_eq!(events[0]["count"], serde_json::json!(3));
        let names: Vec<&str> = events.iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"rare_event"));
        assert!(
            !names.contains(&"bot_only_event"),
            "bot rows are excluded by default: {names:?}"
        );
        assert!(
            !names.contains(&"engagement") && !names.contains(&"web_vitals"),
            "snippet telemetry is not a funnel step: {names:?}"
        );
        assert_eq!(opts["paths"][0]["name"], serde_json::json!("/pricing"));
        assert_eq!(opts["includingBots"], serde_json::json!(false));

        let (_, stats) = request(
            &app,
            "GET",
            &format!(
                "/api/projects/{}/analytics/first_party/stats?days=7",
                project.id
            ),
            None,
        )
        .await;
        let top: Vec<&str> = stats["topEvents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(top.first(), Some(&"cta_click"), "{top:?}");
        assert!(!top.contains(&"engagement"), "{top:?}");
    }

    /// The funnel's numbers have to say what they count and what they left out.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn funnel_counts_by_identity_excludes_bots_and_times_the_median_gap() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-funnel-identity").await;
        // One base instant for every row in this test — see `stamp`.
        let base = chrono::Utc::now() - chrono::Duration::minutes(60);

        // Three sessions walk /pricing → cta_click, taking 10s, 20s and 600s.
        // Mean: 210s, a wait no visitor had. Median: 20s.
        for (i, gap) in [10i64, 20, 600].iter().enumerate() {
            let s = format!("s{i}");
            let v = format!("v{i}");
            insert_event(
                &pool,
                &project.id,
                "pageview",
                "/pricing",
                None,
                Some(&s),
                &v,
                &stamp(base, 0),
                0,
            )
            .await;
            insert_event(
                &pool,
                &project.id,
                "event",
                "/pricing",
                Some("cta_click"),
                Some(&s),
                &v,
                &stamp(base, *gap),
                0,
            )
            .await;
        }
        // A crawler that walked the whole funnel. Counting it inflates every step.
        insert_event(
            &pool,
            &project.id,
            "pageview",
            "/pricing",
            None,
            Some("sbot"),
            "vbot",
            &stamp(base, 60),
            1,
        )
        .await;
        insert_event(
            &pool,
            &project.id,
            "event",
            "/pricing",
            Some("cta_click"),
            Some("sbot"),
            "vbot",
            &stamp(base, 80),
            1,
        )
        .await;
        // A relay that never sent session ids: sequenceable by visitor, not by
        // session. Same 20s gap, so it cannot move the median either way.
        insert_event(
            &pool,
            &project.id,
            "pageview",
            "/pricing",
            None,
            None,
            "vnosession",
            &stamp(base, 120),
            0,
        )
        .await;
        insert_event(
            &pool,
            &project.id,
            "event",
            "/pricing",
            Some("cta_click"),
            None,
            "vnosession",
            &stamp(base, 140),
            0,
        )
        .await;

        let uri = |identity: &str| {
            format!(
                "/api/projects/{}/analytics/first_party/funnel?steps={}&identity={identity}",
                project.id, "path:/pricing,event:cta_click"
            )
        };

        let (status, f) = request(&app, "GET", &uri("session"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f["identity"], serde_json::json!("session"));
        assert_eq!(f["steps"][0]["sessions"], serde_json::json!(3));
        assert_eq!(f["steps"][1]["sessions"], serde_json::json!(3));
        // Median, not mean: 20s, not 210s.
        assert_eq!(
            f["steps"][1]["medianSecondsFromPrev"],
            serde_json::json!(20.0)
        );
        assert_eq!(
            f["steps"][0]["medianSecondsFromPrev"],
            serde_json::json!(null)
        );
        // Both exclusions travel with the numbers they shaped.
        assert_eq!(f["excludedBots"], serde_json::json!(2));
        assert_eq!(f["excludedNoIdentity"], serde_json::json!(2));
        assert_eq!(f["conversionRate"], serde_json::json!(1.0));

        // Counting visitors instead: the sessionless rows can now be sequenced,
        // so the funnel is one identity wider and nothing is excluded for want
        // of an id. Same denominator question, different — and stated — answer.
        let (status, f) = request(&app, "GET", &uri("visitor"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f["identity"], serde_json::json!("visitor"));
        assert_eq!(f["steps"][0]["sessions"], serde_json::json!(4));
        assert_eq!(f["steps"][1]["sessions"], serde_json::json!(4));
        assert_eq!(f["excludedNoIdentity"], serde_json::json!(0));
        assert_eq!(
            f["steps"][1]["medianSecondsFromPrev"],
            serde_json::json!(20.0)
        );
    }

    /// Order is what separates a funnel from a bar chart.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn funnel_refuses_to_credit_a_step_reached_out_of_order() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-funnel-order").await;
        // One base instant for every row in this test — see `stamp`.
        let base = chrono::Utc::now() - chrono::Duration::minutes(60);

        // Landed on the confirmation first (a bookmark), saw pricing after.
        insert_event(
            &pool,
            &project.id,
            "event",
            "/thanks",
            Some("purchase"),
            Some("s1"),
            "v1",
            &stamp(base, 0),
            0,
        )
        .await;
        insert_event(
            &pool,
            &project.id,
            "pageview",
            "/pricing",
            None,
            Some("s1"),
            "v1",
            &stamp(base, 60),
            0,
        )
        .await;

        let (status, f) = request(
            &app,
            "GET",
            &format!(
                "/api/projects/{}/analytics/first_party/funnel?steps={}",
                project.id, "path:/pricing,event:purchase"
            ),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f["steps"][0]["sessions"], serde_json::json!(1));
        // A GROUP BY name would report 1 here and a 100% conversion rate.
        assert_eq!(f["steps"][1]["sessions"], serde_json::json!(0));
        assert_eq!(f["conversionRate"], serde_json::json!(0.0));
    }

    /// The stats route's `previousPeriod`, seeded with real rows: a pageview
    /// inside the CURRENT window, one inside the equivalent PRECEDING window,
    /// and one older still that must not leak into either — the shifted
    /// window has to be bounded on both sides, not "everything before now".
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn previous_period_is_the_bounded_prior_window_not_all_of_history() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-previous-period").await;
        let now = chrono::Utc::now();

        // Current window (?days=7): 2 days ago.
        insert_event(
            &pool,
            &project.id,
            "pageview",
            "/pricing",
            None,
            Some("s-now"),
            "v-now",
            &now_minus(now, chrono::Duration::days(2)),
            0,
        )
        .await;
        // Previous window (7–14 days ago): 10 days ago.
        insert_event(
            &pool,
            &project.id,
            "pageview",
            "/pricing",
            None,
            Some("s-prev"),
            "v-prev",
            &now_minus(now, chrono::Duration::days(10)),
            0,
        )
        .await;
        // Older than the previous window entirely: 40 days ago. Must not be
        // counted as "previous" — that would be reporting all-time history
        // relabeled as one window, not the equivalent preceding period.
        insert_event(
            &pool,
            &project.id,
            "pageview",
            "/pricing",
            None,
            Some("s-old"),
            "v-old",
            &now_minus(now, chrono::Duration::days(40)),
            0,
        )
        .await;

        let (status, stats) = request(
            &app,
            "GET",
            &format!(
                "/api/projects/{}/analytics/first_party/stats?days=7",
                project.id
            ),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            stats["pageviews"],
            serde_json::json!(1),
            "only the 2-days-ago row is in the current 7-day window"
        );
        assert_eq!(stats["period"]["days"], serde_json::json!(7));
        let previous = &stats["previousPeriod"];
        assert!(
            !previous.is_null(),
            "history exists before this window, so a previous period must be reported"
        );
        assert_eq!(
            previous["pageviews"],
            serde_json::json!(1),
            "only the 10-days-ago row falls in the 7-14-days-ago previous window; \
             the 40-days-ago row must not leak in: {stats}"
        );
        assert_eq!(previous["deviceSignatures"], serde_json::json!(1));
    }

    /// A project whose entire recorded history sits inside the current window
    /// has no prior period to compare against — `null`, distinct from a
    /// previous period that genuinely had zero traffic.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn previous_period_is_null_when_all_history_is_inside_the_current_window() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-previous-period-none").await;
        let now = chrono::Utc::now();

        insert_event(
            &pool,
            &project.id,
            "pageview",
            "/pricing",
            None,
            Some("s-now"),
            "v-now",
            &now_minus(now, chrono::Duration::days(2)),
            0,
        )
        .await;

        let (status, stats) = request(
            &app,
            "GET",
            &format!(
                "/api/projects/{}/analytics/first_party/stats?days=7",
                project.id
            ),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["pageviews"], serde_json::json!(1));
        assert_eq!(
            stats["previousPeriod"],
            serde_json::json!(null),
            "no event predates this window, so there is no prior period yet: {stats}"
        );
    }

    /// RFC-3339 timestamp `offset` before `now`, in the same millisecond
    /// format [`stamp`] uses — kept separate from `stamp` because these tests
    /// need an arbitrary `Duration` offset, not a small integer seconds count.
    fn now_minus(now: chrono::DateTime<chrono::Utc>, offset: chrono::Duration) -> String {
        (now - offset).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
    }
    const IPHONE_UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) \
        AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";

    /// The direct ingest path stores the device class (never the agent
    /// string), the bucketed viewport, and v3 telemetry re-sanitized.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn collect_stores_the_device_class_and_sanitized_v3_telemetry() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-analytics-device").await;
        let (_, setup) = request(
            &app,
            "POST",
            &format!("/api/projects/{}/analytics/first_party/enable", project.id),
            None,
        )
        .await;
        let site_key = setup["siteKey"].as_str().unwrap().to_string();
        assert_eq!(setup["snippetVersion"], serde_json::json!(3));
        let uri = format!("/collect/{site_key}");
        for (body, ua) in [
            (
                serde_json::json!({ "k": "pv", "p": "/", "s": "m1", "d": { "vw": 360 } }),
                IPHONE_UA,
            ),
            (
                serde_json::json!({ "k": "pv", "p": "/", "s": "d1", "d": { "vw": 1366 } }),
                CHROME_UA,
            ),
            (
                serde_json::json!({
                    "k": "ev", "p": "/checkout", "n": "js_error", "s": "m1",
                    "d": { "msg": "card 4111 1111 1111 1111 for a@b.co", "file": "app.js", "line": 9 }
                }),
                IPHONE_UA,
            ),
            (
                serde_json::json!({
                    "k": "ev", "p": "/", "n": "web_vitals", "s": "d1",
                    "d": { "lcp": 3100, "inp": "x", "cls": -0.5 }
                }),
                CHROME_UA,
            ),
            (
                serde_json::json!({ "k": "pv", "p": "/bot", "s": "c1" }),
                "curl/8.4.0",
            ),
        ] {
            assert_eq!(
                beacon_with_ua(&collect_app, &uri, body, ua).await,
                StatusCode::ACCEPTED
            );
        }
        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT path, device, properties FROM analytics_events
              WHERE project_id = ?1 ORDER BY id",
        )
        .bind(&project.id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].1.as_deref(), Some("mobile"));
        assert_eq!(rows[0].2.as_deref(), Some(r#"{"vw":360}"#));
        assert_eq!(rows[1].1.as_deref(), Some("desktop"));
        assert_eq!(
            rows[1].2, None,
            "an unbucketed width is dropped, not stored"
        );
        let err: serde_json::Value = serde_json::from_str(rows[2].2.as_deref().unwrap()).unwrap();
        assert_eq!(err["msg"], "card # for <email>");
        assert_eq!(err["line"], 9);
        assert_eq!(rows[3].2.as_deref(), Some(r#"{"lcp":3100}"#));
        assert_eq!(rows[4].1, None, "a non-browser agent gets no class");
        let leaked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM analytics_events
              WHERE coalesce(properties, '') LIKE '%Mozilla%' OR path LIKE '%Mozilla%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leaked, 0);
    }

    /// The two per-site opt-ins: off by default, set independently, and the
    /// snippet and brief re-baked with them.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn snippet_opt_ins_are_per_site_and_rebake_the_snippet() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-analytics-optins").await;
        let other = seed_project(&pool, "fp-analytics-optins-other").await;
        for p in [&project, &other] {
            request(
                &app,
                "POST",
                &format!("/api/projects/{}/analytics/first_party/enable", p.id),
                None,
            )
            .await;
        }
        let options_uri = format!("/api/projects/{}/analytics/first_party/options", project.id);
        let (status, setup) = request(
            &app,
            "POST",
            &options_uri,
            Some(serde_json::json!({ "frustrationClicks": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(setup["frustrationClicks"], serde_json::json!(true));
        assert_eq!(setup["identify"], serde_json::json!(false));
        assert!(setup["snippet"]
            .as_str()
            .unwrap()
            .contains("\"pa-opts:frustration\""));
        assert!(setup["agentPrompt"]
            .as_str()
            .unwrap()
            .contains("RAGE AND DEAD CLICKS are on"));

        let (_, setup) = request(
            &app,
            "POST",
            &options_uri,
            Some(serde_json::json!({ "identify": true })),
        )
        .await;
        assert_eq!(
            setup["frustrationClicks"],
            serde_json::json!(true),
            "absent leaves it"
        );
        assert_eq!(setup["identify"], serde_json::json!(true));

        // Persisted, and only for this project.
        let (_, read) = request(
            &app,
            "GET",
            &format!("/api/projects/{}/analytics/first_party", project.id),
            None,
        )
        .await;
        assert!(read["snippet"]
            .as_str()
            .unwrap()
            .contains("\"pa-opts:frustration,identify\""));
        let (_, untouched) = request(
            &app,
            "GET",
            &format!("/api/projects/{}/analytics/first_party", other.id),
            None,
        )
        .await;
        assert_eq!(untouched["frustrationClicks"], serde_json::json!(false));
        assert_eq!(untouched["identify"], serde_json::json!(false));
        assert!(untouched["snippet"]
            .as_str()
            .unwrap()
            .contains("\"pa-opts:\""));

        // A drain pass that started before the change cannot undo it.
        let stale = seed_stale_copy(&pool, &project.id).await;
        let mut drained = config_from_project(&stale).unwrap();
        drained.cursor = Some("7".into());
        persist_drain_state(&pool, &stale, &drained).await.unwrap();
        let after = projects::get_project_by_id_or_slug(&pool, &project.id)
            .await
            .unwrap()
            .unwrap();
        let after = config_from_project(&after).unwrap();
        assert_eq!(after.cursor.as_deref(), Some("7"));
        assert!(after.frustration_clicks && after.identify);
    }

    /// A copy of the project as a drain pass would have read it before the
    /// opt-ins changed: the same row with both opt-ins off.
    async fn seed_stale_copy(pool: &Pool<Sqlite>, project_id: &str) -> Project {
        let mut stale = projects::get_project_by_id_or_slug(pool, project_id)
            .await
            .unwrap()
            .unwrap();
        let mut config = config_from_project(&stale).unwrap();
        config.frustration_clicks = false;
        config.identify = false;
        if let Some(obj) = stale.metadata_json.as_object_mut() {
            obj.insert(
                METADATA_KEY.to_string(),
                serde_json::to_value(&config).unwrap(),
            );
        }
        stale
    }

    /// The stats read copies its window into a connection-private table once
    /// and reads every figure from it. Pin the figures on seeded rows that
    /// include bots, sessionless rows, telemetry events and a project with no
    /// identity, for both bot settings, and prove no window table is left on
    /// a pooled connection afterwards.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn stats_window_figures_hold_for_bots_null_sessions_and_no_identity() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        let (app, _collect_app, pool, _state) = test_app().await;
        let project = seed_project(&pool, "fp-window-figures").await;
        // (kind, path, name, visitor, session, bot, referrer, days ago)
        type SeedRow = (
            &'static str,
            &'static str,
            Option<&'static str>,
            &'static str,
            Option<&'static str>,
            i64,
            Option<&'static str>,
            i64,
        );
        let rows: Vec<SeedRow> = vec![
            (
                "pageview",
                "/",
                None,
                "v1",
                Some("s1"),
                0,
                Some("https://news.example/a"),
                1,
            ),
            ("pageview", "/pricing", None, "v1", Some("s1"), 0, None, 1),
            (
                "pageview",
                "/",
                None,
                "v2",
                Some("s2"),
                0,
                Some("https://news.example/b"),
                1,
            ),
            ("pageview", "/x", None, "v3", None, 0, None, 1),
            (
                "pageview",
                "/bot",
                None,
                "vb",
                Some("sb"),
                1,
                Some("https://crawl.example"),
                1,
            ),
            ("event", "/", Some("signup"), "v1", Some("s1"), 0, None, 1),
            (
                "event",
                "/",
                Some("engagement"),
                "v1",
                Some("s1"),
                0,
                None,
                1,
            ),
            ("event", "/", Some("signup"), "vb", Some("sb"), 1, None, 1),
            ("pageview", "/older", None, "v4", Some("s4"), 0, None, 20),
        ];
        for (kind, path, name, visitor, session, bot, referrer, days_ago) in rows {
            sqlx::query(
                "INSERT INTO analytics_events
                    (project_id, kind, path, name, visitor_hash, session_id, is_bot, referrer,
                     created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?))",
            )
            .bind(&project.id)
            .bind(kind)
            .bind(path)
            .bind(name)
            .bind(visitor)
            .bind(session)
            .bind(bot)
            .bind(referrer)
            .bind(format!("-{days_ago} days"))
            .execute(&pool)
            .await
            .unwrap();
        }
        let stats_uri = |bots: bool| {
            format!(
                "/api/projects/{}/analytics/first_party/stats?days=7&include_bots={bots}",
                project.id
            )
        };

        let (status, human) = request(&app, "GET", &stats_uri(false), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(human["pageviews"], serde_json::json!(4), "{human}");
        assert_eq!(human["deviceSignatures"], serde_json::json!(3));
        assert_eq!(human["botsExcluded"], serde_json::json!(2));
        assert_eq!(
            human["sessions"],
            serde_json::json!(2),
            "null sessions are not sessions"
        );
        assert_eq!(human["bounceRate"], serde_json::json!(0.5));
        assert_eq!(human["pagesPerSession"], serde_json::json!(1.5));
        assert_eq!(human["topEntryPages"][0]["name"], serde_json::json!("/"));
        assert_eq!(human["topEntryPages"][0]["count"], serde_json::json!(2));
        assert_eq!(
            human["topEvents"],
            serde_json::json!([{"name": "signup", "count": 1}])
        );
        assert_eq!(human["signedUpUsers"], serde_json::json!(null));
        assert_eq!(
            human["topReferrers"][0]["name"],
            serde_json::json!("news.example")
        );
        assert_eq!(human["topReferrers"][0]["count"], serde_json::json!(2));
        assert_eq!(human["byDay"].as_array().unwrap().len(), 1);
        assert_eq!(human["byDay"][0]["pageviews"], serde_json::json!(4));
        // The only older row is 20 days old: before the prior 7..14-day
        // window. History exists, so the prior period is a real zero, not null.
        assert_eq!(
            human["previousPeriod"],
            serde_json::json!({ "pageviews": 0, "deviceSignatures": 0 })
        );

        let (status, with_bots) = request(&app, "GET", &stats_uri(true), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(with_bots["pageviews"], serde_json::json!(5), "{with_bots}");
        assert_eq!(with_bots["sessions"], serde_json::json!(3));
        assert_eq!(
            with_bots["topEvents"],
            serde_json::json!([{"name": "signup", "count": 2}])
        );

        // Hold every connection the pool will give us: none carries a window
        // table.
        let mut held = Vec::new();
        while let Some(conn) = pool.try_acquire() {
            held.push(conn);
            if held.len() >= 8 {
                break;
            }
        }
        assert!(!held.is_empty());
        for conn in &mut held {
            let left: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_temp_master WHERE name = 'analytics_window'",
            )
            .fetch_one(&mut **conn)
            .await
            .unwrap();
            assert_eq!(
                left, 0,
                "a stats read must not leave its window table behind"
            );
        }
    }

    /// Times the stats computation on the synthetic database that
    /// `permagent growth::pooled::tests::synthetic_volume_bench` builds at
    /// `$PMG_BENCH_DB`, then the same request served stale.
    #[tokio::test]
    #[ignore]
    async fn synthetic_volume_stats_bench() {
        use sqlx::sqlite::SqliteConnectOptions;
        let path = std::env::var("PMG_BENCH_DB").expect("set PMG_BENCH_DB");
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        let id: String = sqlx::query_scalar("SELECT id FROM projects WHERE name = 'Bench busy'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let project = projects::get_project_by_id_or_slug(&pool, &id)
            .await
            .unwrap()
            .unwrap();
        let t = std::time::Instant::now();
        let stats = compute_first_party_stats(pool.clone(), project.clone(), 30, false)
            .await
            .unwrap();
        println!(
            "stats cold compute: {:.2?} (pageviews {})",
            t.elapsed(),
            stats.pageviews
        );
        let flight = SingleFlight::<u32, FirstPartyStats, StatusCode>::new(
            Arc::new(tokio::sync::Semaphore::new(2)),
            Duration::from_secs(600),
            StatusCode::INTERNAL_SERVER_ERROR,
        );
        let hour = Duration::from_secs(3600);
        let (p2, pr2) = (pool.clone(), project.clone());
        let t = std::time::Instant::now();
        flight
            .get_or_compute_stale(1, hour, hour, move || {
                compute_first_party_stats(p2, pr2, 30, false)
            })
            .await
            .unwrap();
        println!("flight first call: {:.2?}", t.elapsed());
        let (p3, pr3) = (pool.clone(), project.clone());
        let t = std::time::Instant::now();
        flight
            .get_or_compute_stale(1, Duration::ZERO, hour, move || {
                compute_first_party_stats(p3, pr3, 30, false)
            })
            .await
            .unwrap();
        println!("expired result served stale: {:.2?}", t.elapsed());
        // Let the background refresh finish before the pool drops.
        tokio::time::sleep(Duration::from_secs(120)).await;
    }

    // ── SingleFlight ────────────────────────────────────────────────────────

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn flight(permits: usize) -> SingleFlight<&'static str, u32, &'static str> {
        SingleFlight::new(
            Arc::new(tokio::sync::Semaphore::new(permits)),
            Duration::from_secs(30),
            "failed",
        )
    }

    fn counted(
        runs: &Arc<AtomicUsize>,
        millis: u64,
        value: u32,
    ) -> impl FnOnce() -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<u32, &'static str>> + Send>,
    > + Send
           + 'static {
        let runs = runs.clone();
        move || {
            Box::pin(async move {
                runs.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(millis)).await;
                Ok(value)
            })
        }
    }

    #[tokio::test]
    async fn concurrent_identical_requests_run_one_computation() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let mut callers = Vec::new();
        for _ in 0..8 {
            let (flight, runs) = (flight.clone(), runs.clone());
            callers.push(tokio::spawn(async move {
                flight
                    .get_or_compute("k", Duration::ZERO, counted(&runs, 100, 7))
                    .await
            }));
        }
        for caller in callers {
            assert_eq!(caller.await.unwrap(), Ok(7));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_expired_result_is_served_at_once_and_refreshed_once_in_the_background() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let hour = Duration::from_secs(3600);
        let first = flight
            .get_or_compute_stale("k", hour, hour, counted(&runs, 1, 1))
            .await;
        assert_eq!(first, Ok(1));
        // Expired (ttl zero) but inside the stale allowance: the old value
        // comes back without waiting for the 150 ms refresh, however many ask.
        let started = std::time::Instant::now();
        for _ in 0..5 {
            let got = flight
                .get_or_compute_stale("k", Duration::ZERO, hour, counted(&runs, 150, 2))
                .await;
            assert_eq!(got, Ok(1));
        }
        assert!(started.elapsed() < Duration::from_millis(100));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2, "one refresh, shared");
        let after = flight
            .get_or_compute_stale("k", hour, hour, counted(&runs, 1, 3))
            .await;
        assert_eq!(after, Ok(2));
        // An invalidation drops the value rather than serving it stale.
        flight.invalidate(|k| *k == "k");
        let fresh = flight
            .get_or_compute_stale("k", Duration::ZERO, hour, counted(&runs, 1, 4))
            .await;
        assert_eq!(fresh, Ok(4));
    }

    #[tokio::test]
    async fn a_dropped_caller_neither_cancels_nor_repeats_the_computation() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let first = {
            let (flight, runs) = (flight.clone(), runs.clone());
            tokio::spawn(async move {
                flight
                    .get_or_compute("k", Duration::ZERO, counted(&runs, 200, 9))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        let second = {
            let (flight, runs) = (flight.clone(), runs.clone());
            tokio::spawn(async move {
                flight
                    .get_or_compute("k", Duration::ZERO, counted(&runs, 200, 9))
                    .await
            })
        };
        // The client behind the first request goes away mid-computation.
        tokio::time::sleep(Duration::from_millis(30)).await;
        first.abort();
        assert_eq!(
            second.await.unwrap(),
            Ok(9),
            "the waiter is not left hanging"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_error_is_not_cached_and_does_not_poison_the_next_call() {
        let flight = flight(2);
        let failed = flight
            .get_or_compute("k", Duration::from_secs(60), || async {
                Err::<u32, _>("boom")
            })
            .await;
        assert_eq!(failed, Err("boom"));
        let runs = Arc::new(AtomicUsize::new(0));
        let ok = flight
            .get_or_compute("k", Duration::from_secs(60), counted(&runs, 1, 3))
            .await;
        assert_eq!(ok, Ok(3));
        // A success is served again inside the TTL, then dropped on invalidate.
        let again = flight
            .get_or_compute("k", Duration::from_secs(60), counted(&runs, 1, 4))
            .await;
        assert_eq!(again, Ok(3));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        flight.invalidate(|k| *k == "k");
        let fresh = flight
            .get_or_compute("k", Duration::from_secs(60), counted(&runs, 1, 5))
            .await;
        assert_eq!(fresh, Ok(5));
    }

    #[tokio::test]
    async fn a_result_computed_across_an_invalidation_is_not_stored() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let slow = {
            let (flight, runs) = (flight.clone(), runs.clone());
            tokio::spawn(async move {
                flight
                    .get_or_compute("k", Duration::from_secs(60), counted(&runs, 150, 1))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        flight.invalidate(|_| true);
        assert_eq!(slow.await.unwrap(), Ok(1));
        let next = flight
            .get_or_compute("k", Duration::from_secs(60), counted(&runs, 1, 2))
            .await;
        assert_eq!(next, Ok(2), "the pre-invalidation result was not kept");
    }

    #[tokio::test]
    async fn distinct_computations_are_bounded() {
        let flight = Arc::new(SingleFlight::<u32, u32, &'static str>::new(
            Arc::new(tokio::sync::Semaphore::new(2)),
            Duration::from_secs(30),
            "failed",
        ));
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut callers = Vec::new();
        for key in 0..6u32 {
            let (flight, live, peak) = (flight.clone(), live.clone(), peak.clone());
            callers.push(tokio::spawn(async move {
                flight
                    .get_or_compute(key, Duration::ZERO, move || async move {
                        let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        live.fetch_sub(1, Ordering::SeqCst);
                        Ok::<u32, &'static str>(key)
                    })
                    .await
            }));
        }
        for caller in callers {
            assert!(caller.await.unwrap().is_ok());
        }
        assert!(
            peak.load(Ordering::SeqCst) <= 2,
            "peak {}",
            peak.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn waiters_share_the_leaders_error_and_later_callers_start_afresh() {
        let flight = Arc::new(flight(2));
        let runs = Arc::new(AtomicUsize::new(0));
        let mut callers = Vec::new();
        for _ in 0..5 {
            let (flight, runs) = (flight.clone(), runs.clone());
            callers.push(tokio::spawn(async move {
                flight
                    .get_or_compute("k", Duration::from_secs(60), move || async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        Err::<u32, _>("boom")
                    })
                    .await
            }));
        }
        for caller in callers {
            assert_eq!(caller.await.unwrap(), Err("boom"));
        }
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "one failure, not one per waiter"
        );
        let later = flight
            .get_or_compute("k", Duration::from_secs(60), counted(&runs, 1, 8))
            .await;
        assert_eq!(later, Ok(8), "the error was not served to a later caller");
    }

    #[tokio::test]
    async fn a_computation_that_never_finishes_times_out_for_its_waiters() {
        let flight = SingleFlight::<&'static str, u32, &'static str>::new(
            Arc::new(tokio::sync::Semaphore::new(1)),
            Duration::from_millis(150),
            "timed out",
        );
        let result = flight
            .get_or_compute("k", Duration::ZERO, || async {
                std::future::pending::<Result<u32, &'static str>>().await
            })
            .await;
        assert_eq!(result, Err("timed out"));
        // The slot is free again: the next call computes.
        let next = flight
            .get_or_compute("k", Duration::ZERO, || async { Ok(4) })
            .await;
        assert_eq!(next, Ok(4));
    }

    #[tokio::test]
    #[serial]
    async fn idle_slots_are_pruned() {
        let _windows = WindowsOverride::none();
        let flight = flight(2);
        for n in 0..(SLOT_PRUNE_ABOVE + 20) {
            let key: &'static str = Box::leak(format!("k{n}").into_boxed_str());
            let _ = flight
                .get_or_compute(key, Duration::ZERO, || async { Ok(1) })
                .await;
        }
        let slots = flight.slots.lock().unwrap().len();
        assert!(slots <= SLOT_PRUNE_ABOVE + 1, "{slots} slots kept");
    }

    #[tokio::test]
    async fn the_indexed_identity_query_is_accepted_and_agrees_with_the_plain_one() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::apply_analytics_events_schema(&pool)
            .await
            .unwrap();
        // Before the background build the named index does not exist: the
        // INDEXED BY form must fail (so the handler falls back) ...
        let indexed_sql =
            IDENTITY_EVER.replace("{INDEX}", "INDEXED BY idx_analytics_events_identity");
        let plain_sql = IDENTITY_EVER.replace("{INDEX}", "");
        let run = |sql: String| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(sql))
                    .bind("p1")
                    .fetch_optional(&pool)
                    .await
            }
        };
        assert!(run(indexed_sql.clone()).await.is_err());
        permagent::session::spectral_schema::ensure_analytics_identity_index(&pool)
            .await
            .unwrap();
        for (n, user) in [("signup", "u1"), ("signup", "u2"), ("login", "u1")] {
            sqlx::query(
                "INSERT INTO analytics_events (project_id, kind, path, name, is_bot, properties)
                 VALUES ('p1', 'event', '/', ?1, 0, json_object('user_id', ?2))",
            )
            .bind(n)
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        }
        // ... and once built it is accepted and gives the plain query's answer.
        let with_index = run(indexed_sql).await.unwrap();
        assert_eq!(with_index, run(plain_sql).await.unwrap());
        assert_eq!(with_index, Some(("signup".to_string(), 2)));
    }

    #[tokio::test]
    async fn a_call_after_an_invalidate_does_not_join_the_older_run() {
        let flight = Arc::new(flight(2));
        let old = {
            let flight = flight.clone();
            tokio::spawn(async move {
                flight
                    .get_or_compute("k", Duration::from_secs(60), || async {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        Ok(1)
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(40)).await;
        // New events arrived: anything started before this is out of date.
        flight.invalidate(|_| true);
        let started = std::time::Instant::now();
        let fresh = flight
            .get_or_compute("k", Duration::from_secs(60), || async { Ok(2) })
            .await;
        assert_eq!(
            fresh,
            Ok(2),
            "the forced reload computes against the new data"
        );
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "it did not wait for the first run"
        );
        assert_eq!(
            old.await.unwrap(),
            Ok(1),
            "the first caller still gets its own answer"
        );
        // The older run finishing later neither cached over nor cleared the new one.
        let again = flight
            .get_or_compute("k", Duration::from_secs(60), || async { Ok(3) })
            .await;
        assert_eq!(again, Ok(2));
    }

    #[tokio::test]
    async fn repeated_invalidations_do_not_stack_runs_beyond_the_permits() {
        let flight = Arc::new(flight(1));
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let runs = Arc::new(AtomicUsize::new(0));
        let mut callers = Vec::new();
        for _ in 0..6 {
            let (f, live, peak, runs) = (flight.clone(), live.clone(), peak.clone(), runs.clone());
            callers.push(tokio::spawn(async move {
                let result = f
                    .get_or_compute("k", Duration::ZERO, move || async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        live.fetch_sub(1, Ordering::SeqCst);
                        Ok::<u32, &'static str>(7)
                    })
                    .await;
                result
            }));
            tokio::time::sleep(Duration::from_millis(10)).await;
            flight.invalidate(|_| true);
        }
        for caller in callers {
            assert_eq!(caller.await.unwrap(), Ok(7));
        }
        assert_eq!(peak.load(Ordering::SeqCst), 1, "one permit, one at a time");
        assert!(
            runs.load(Ordering::SeqCst) <= 2,
            "superseded queued runs forward to the newest instead of computing: {}",
            runs.load(Ordering::SeqCst)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_permit_is_kept_until_timed_out_work_has_stopped() {
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let quick = SingleFlight::<&'static str, u32, &'static str>::new(
            permits.clone(),
            Duration::from_millis(100),
            "timed out",
        );
        let patient = SingleFlight::<&'static str, u32, &'static str>::new(
            permits,
            Duration::from_secs(5),
            "timed out",
        );
        let live = Arc::new(AtomicUsize::new(0));
        let overlapped = Arc::new(AtomicUsize::new(0));
        let probe = |live: Arc<AtomicUsize>, overlapped: Arc<AtomicUsize>| async move {
            if live.fetch_add(1, Ordering::SeqCst) > 0 {
                overlapped.fetch_add(1, Ordering::SeqCst);
            }
            // Work that cannot be interrupted: it keeps running past the limit.
            std::thread::sleep(Duration::from_millis(300));
            live.fetch_sub(1, Ordering::SeqCst);
            Ok::<u32, &'static str>(1)
        };
        let (l1, o1) = (live.clone(), overlapped.clone());
        let first = quick
            .get_or_compute("a", Duration::ZERO, move || probe(l1, o1))
            .await;
        assert_eq!(first, Err("timed out"));
        let (l2, o2) = (live.clone(), overlapped.clone());
        let second = patient
            .get_or_compute("b", Duration::ZERO, move || probe(l2, o2))
            .await;
        assert_eq!(second, Ok(1));
        assert_eq!(
            overlapped.load(Ordering::SeqCst),
            0,
            "the new run waited for the timed-out one to stop"
        );
    }
}
