//! Server-side classification for incoming analytics beacons.
//!
//! Three jobs, all done at collect time so the raw signal is never stored:
//! bot detection from the user agent, UTM extraction from an allowlist (never
//! the whole query string), and referrer classification.
//!
//! Everything here is pure so it can be tested against real user-agent strings
//! and real referrers rather than by inspection.

use serde::Serialize;
use std::sync::OnceLock;

/// Maximum length of a stored referrer after privacy normalization.
pub const MAX_REFERRER_CHARS: usize = 512;

/// Keep a referrer useful as a click-through link without retaining common
/// sources of secrets. Browser referrers can contain query strings or
/// fragments copied from a private search, invite, or tracking URL; the path
/// is enough to identify a Reddit thread, blog post, or comment page in the
/// Grow surface. Credentials are never a useful referral signal either.
pub fn sanitize_referrer(raw: Option<&str>) -> Option<String> {
    let value = raw?.trim();
    let mut parsed = url::Url::parse(value).ok()?;
    match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" | "https" if parsed.host_str().is_some() => {}
        _ => return None,
    }

    // Retain origin + path for click-through, but discard credentials,
    // query parameters, and fragments which commonly carry secrets or
    // visitor-specific state.
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);

    // A normal referral path is short; bounding it before serialization keeps
    // even a pathological host/path within the storage contract without
    // cutting a URL in the middle of a percent-encoded query or fragment.
    let bounded_path: String = parsed.path().chars().take(200).collect();
    parsed.set_path(&bounded_path);
    let normalized = parsed.to_string();
    if normalized.chars().count() > MAX_REFERRER_CHARS {
        return None;
    }
    Some(normalized)
}

/// Substrings that mark a request as automated. Matched case-insensitively
/// against the user agent.
///
/// Deliberately broad: on a site with 50 prerendered SEO pages, crawler traffic
/// is a large share of all requests, and counting it makes every figure noise.
/// A false positive costs one under-counted visit; a false negative pollutes
/// the number the user actually reads. `headless` is included because our own
/// verification browser counted itself as a visitor on the first real install.
const BOT_MARKERS: &[&str] = &[
    "bot",
    "crawler",
    "spider",
    "crawling",
    "headless",
    "phantomjs",
    "puppeteer",
    "playwright",
    "selenium",
    "curl/",
    "wget/",
    "python-requests",
    "httpx",
    "axios/",
    "go-http-client",
    "java/",
    "okhttp",
    "libwww",
    "scrapy",
    "slurp",
    "archiver",
    "monitoring",
    "uptime",
    "pingdom",
    "lighthouse",
    "gtmetrix",
    "pagespeed",
    "preview",
    "fetcher",
    "feedfetcher",
    "facebookexternalhit",
    "whatsapp",
    "telegrambot",
    "discordbot",
    "slackbot",
    "twitterbot",
    "linkedinbot",
    "embedly",
    "quora link preview",
    "bitlybot",
    "google-inspectiontool",
    "chrome-lighthouse",
    "ahrefs",
    "semrush",
    "mj12",
    "dotbot",
    "petalbot",
    "yandex",
    "bingpreview",
    "applebot",
    "duckduckbot",
    "baiduspider",
];

/// Is this user agent an automated client?
///
/// An ABSENT user agent counts as a bot: every real browser sends one, and
/// scripted traffic frequently does not.
pub fn is_bot(user_agent: Option<&str>) -> bool {
    let Some(ua) = user_agent else { return true };
    let ua = ua.trim();
    if ua.is_empty() {
        return true;
    }
    let lower = ua.to_ascii_lowercase();
    BOT_MARKERS.iter().any(|m| lower.contains(m))
}

/// The coarse device class of a browser user agent: `mobile`, `tablet` or
/// `desktop`. Only this enum is ever stored; the user agent is not.
///
/// `None` for an absent user agent or one that is not a browser (no
/// `Mozilla/` or `Opera` token) — that traffic is flagged as a bot anyway, and
/// a guessed class would only dilute the split.
///
/// Tablets are checked first: an iPad's Safari says `Mobile/…` too, and an
/// Android tablet is Android WITHOUT the `Mobile` token. iPadOS 13+ Safari in
/// its default "desktop site" mode sends a Mac user agent and is counted as
/// desktop; nothing on the server can tell them apart.
pub fn device_class(user_agent: Option<&str>) -> Option<&'static str> {
    let ua = user_agent?.trim();
    if ua.is_empty() {
        return None;
    }
    let lower = ua.to_ascii_lowercase();
    if !lower.contains("mozilla/") && !lower.contains("opera") {
        return None;
    }
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    if has(&["ipad", "tablet", "kindle", "silk/", "playbook"])
        || (lower.contains("android") && !lower.contains("mobi"))
    {
        return Some("tablet");
    }
    if has(&[
        "mobi",
        "iphone",
        "ipod",
        "android",
        "windows phone",
        "blackberry",
        "opera mini",
    ]) {
        return Some("mobile");
    }
    Some("desktop")
}

/// A device class a relay reported, accepted only as one of the three values.
pub fn normalize_device(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mobile" => Some("mobile"),
        "tablet" => Some("tablet"),
        "desktop" => Some("desktop"),
        _ => None,
    }
}

/// Campaign parameters, extracted from an allowlist.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Utm {
    pub source: Option<String>,
    pub medium: Option<String>,
    pub campaign: Option<String>,
}

/// Maximum stored length for any single campaign value.
const UTM_MAX: usize = 128;

fn clamp(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(UTM_MAX).collect())
}

/// Pull campaign parameters out of a path that may carry a query string.
///
/// An ALLOWLIST, never the whole query: arbitrary query params routinely carry
/// emails, tokens and search terms, and storing them wholesale would drag PII
/// into a store that promises not to hold any. `gclid`/`fbclid` map to source
/// because that is the only campaign signal those ad platforms provide.
pub fn extract_utm(path_with_query: &str) -> Utm {
    let Some((_, query)) = path_with_query.split_once('?') else {
        return Utm::default();
    };
    let mut utm = Utm::default();
    for pair in query.split('&') {
        let (key, value) = match pair.split_once('=') {
            Some(kv) => kv,
            None => continue,
        };
        let value = percent_decode(value);
        match key.to_ascii_lowercase().as_str() {
            "utm_source" | "ref" => utm.source = utm.source.or_else(|| clamp(&value)),
            "utm_medium" => utm.medium = clamp(&value),
            "utm_campaign" => utm.campaign = clamp(&value),
            "gclid" => {
                utm.source = utm.source.or_else(|| Some("google".to_string()));
                utm.medium = utm.medium.or_else(|| Some("cpc".to_string()));
            }
            "fbclid" => {
                utm.source = utm.source.or_else(|| Some("facebook".to_string()));
                utm.medium = utm.medium.or_else(|| Some("cpc".to_string()));
            }
            _ => {}
        }
    }
    utm
}

/// Strip the query string from a path so the stored path aggregates.
///
/// Without this every `?utm_source=…` variant is a distinct "page" and the top
/// pages list fragments into near-duplicates.
pub fn normalize_path(path_with_query: &str) -> String {
    let base = path_with_query
        .split_once('?')
        .map(|(p, _)| p)
        .unwrap_or(path_with_query);
    let base = base.split_once('#').map(|(p, _)| p).unwrap_or(base);
    if base.is_empty() {
        "/".to_string()
    } else {
        base.chars().take(512).collect()
    }
}

/// How a visit arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferrerClass {
    Direct,
    Search,
    Social,
    Internal,
    Referral,
}

// NOTE: no `as_str` on ReferrerClass on purpose. The in-progress work this
// completes (Cursor, 2026-08-10) left one as dead code — user-facing labels
// come from `TrafficAttribution::label()`, and the enum's only consumer
// (`first_party_analytics`) matches on variants directly. Add a serializer
// when a wire format actually needs one.

const SEARCH_HOSTS: &[&str] = &[
    "google.",
    "bing.",
    "duckduckgo.",
    "yahoo.",
    "ecosia.",
    "baidu.",
    "yandex.",
    "brave.",
    "startpage.",
    "qwant.",
];
const SOCIAL_HOSTS: &[&str] = &[
    "facebook.",
    "instagram.",
    "twitter.",
    "x.com",
    "t.co",
    "linkedin.",
    "reddit.",
    "pinterest.",
    "tiktok.",
    "youtube.",
    "threads.",
    "mastodon",
    "bsky.",
    "news.ycombinator.com",
];

/// Host portion of a URL, lowercased and without `www.`.
pub fn referrer_host(referrer: &str) -> Option<String> {
    let trimmed = referrer.trim();
    if trimmed.is_empty() {
        return None;
    }
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let host = after_scheme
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

/// Bucket a referrer, given the site's own host so self-referrals are seen as
/// internal rather than inflating the referral list.
pub fn classify_referrer(referrer: Option<&str>, site_host: Option<&str>) -> ReferrerClass {
    let Some(host) = referrer.and_then(referrer_host) else {
        return ReferrerClass::Direct;
    };
    if let Some(own) = site_host.and_then(referrer_host) {
        if host == own {
            return ReferrerClass::Internal;
        }
    }
    if SEARCH_HOSTS
        .iter()
        .any(|s| host.starts_with(s) || host.contains(s))
    {
        return ReferrerClass::Search;
    }
    if SOCIAL_HOSTS
        .iter()
        .any(|s| host.starts_with(s) || host.contains(s))
    {
        return ReferrerClass::Social;
    }
    ReferrerClass::Referral
}

// ── First-party traffic attribution (source / medium) ───────────────────────
//
// Traffic sources must not require `utm_*`. Organic search, social, and answer
// engines almost always arrive with an empty campaign string — the referrer
// (or an explicit `session_attribution` event) is the signal. This map is the
// shared default for every drained project; keep it extensible later.

/// First-touch traffic source for a session (or a single sessionless hit).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct TrafficAttribution {
    pub source: String,
    pub medium: String,
}

impl TrafficAttribution {
    pub fn new(source: impl Into<String>, medium: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            medium: medium.into(),
        }
    }

    /// Display form used by the Traffic sources widget and growth brief.
    pub fn label(&self) -> String {
        format!("{} / {}", self.source, self.medium)
    }

    pub fn is_aeo(&self) -> bool {
        self.medium.eq_ignore_ascii_case("aeo")
    }
}

/// Exact-host → (source, medium). Hosts are compared after `referrer_host`
/// normalization (lowercase, no `www.`).
const ATTRIBUTION_HOSTS: &[(&str, &str, &str)] = &[
    ("google.com", "google", "organic"),
    ("bing.com", "bing", "organic"),
    ("duckduckgo.com", "duckduckgo", "organic"),
    ("chatgpt.com", "chatgpt", "aeo"),
    ("chat.openai.com", "chatgpt", "aeo"),
    ("reddit.com", "reddit", "social"),
    ("com.reddit.frontpage", "reddit", "social"),
    ("ca.search.yahoo.com", "yahoo", "organic"),
    ("search.yahoo.com", "yahoo", "organic"),
    ("yahoo.com", "yahoo", "organic"),
    ("youtube.com", "youtube", "social"),
    // Additional AEO hosts — same medium, countable without campaign params.
    ("perplexity.ai", "perplexity", "aeo"),
    ("claude.ai", "claude", "aeo"),
    ("copilot.microsoft.com", "copilot", "aeo"),
    ("gemini.google.com", "gemini", "aeo"),
];

/// Suffix matches for regional Google / Bing hosts (`google.ca`, `google.co.uk`).
fn host_matches_engine(host: &str, engine: &str) -> bool {
    host == engine
        || host.ends_with(&format!(".{engine}"))
        || host.starts_with(&format!("{engine}."))
}

/// Map a raw referrer URL (or android-app URI) to source / medium.
///
/// Empty → `direct / none`. Known hosts use the table above. Everything else
/// with a parseable host → `<hostname> / referral`.
pub fn attribute_from_referrer(referrer: Option<&str>) -> TrafficAttribution {
    let Some(raw) = referrer.map(str::trim).filter(|s| !s.is_empty()) else {
        return TrafficAttribution::new("direct", "none");
    };

    // Android in-app browsers often send `android-app://com.reddit.frontpage`
    // rather than an https URL. Treat the package as the host.
    let host = if let Some(rest) = raw
        .strip_prefix("android-app://")
        .or_else(|| raw.strip_prefix("android-app:"))
    {
        let pkg = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        Some(pkg.to_ascii_lowercase())
    } else {
        referrer_host(raw)
    };

    let Some(host) = host else {
        return TrafficAttribution::new("direct", "none");
    };

    for (mapped, source, medium) in ATTRIBUTION_HOSTS {
        if host == *mapped {
            return TrafficAttribution::new(*source, *medium);
        }
    }
    // Regional search engines not listed exactly (google.ca, google.co.uk, …).
    if host_matches_engine(&host, "google.com") || host.starts_with("google.") {
        return TrafficAttribution::new("google", "organic");
    }
    if host_matches_engine(&host, "bing.com") || host.starts_with("bing.") {
        return TrafficAttribution::new("bing", "organic");
    }
    if host.contains("duckduckgo.") {
        return TrafficAttribution::new("duckduckgo", "organic");
    }
    if host.contains("yahoo.") {
        return TrafficAttribution::new("yahoo", "organic");
    }
    if host.contains("reddit.") {
        return TrafficAttribution::new("reddit", "social");
    }
    if host.contains("youtube.") || host == "youtu.be" {
        return TrafficAttribution::new("youtube", "social");
    }

    TrafficAttribution::new(host, "referral")
}

/// Normalize a client-supplied `session_attribution` payload.
///
/// Prefer explicit `source` / `medium` when both are present; otherwise derive
/// from `referrer_raw` (or `referrer`) via the shared map so every project lands
/// on the same dimensions.
pub fn attribute_from_session_props(props: &serde_json::Value) -> TrafficAttribution {
    let str_prop = |keys: &[&str]| -> Option<String> {
        for key in keys {
            if let Some(s) = props.get(*key).and_then(|v| v.as_str()) {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.chars().take(128).collect());
                }
            }
        }
        None
    };
    let source = str_prop(&["source"]);
    let medium = str_prop(&["medium"]);
    let referrer = str_prop(&["referrer_raw", "referrer"]);

    attribute_from_parts(source.as_deref(), medium.as_deref(), referrer.as_deref())
}

/// The one precedence rule for source / medium / referrer: both given →
/// lowercased as given; one given → the other from the referrer map; neither →
/// the referrer map alone.
pub fn attribute_from_parts(
    source: Option<&str>,
    medium: Option<&str>,
    referrer: Option<&str>,
) -> TrafficAttribution {
    match (source, medium) {
        (Some(s), Some(m)) => {
            TrafficAttribution::new(s.to_ascii_lowercase(), m.to_ascii_lowercase())
        }
        (Some(s), None) => {
            let derived = attribute_from_referrer(referrer);
            TrafficAttribution::new(s.to_ascii_lowercase(), derived.medium)
        }
        (None, Some(m)) => {
            let derived = attribute_from_referrer(referrer);
            TrafficAttribution::new(derived.source, m.to_ascii_lowercase())
        }
        (None, None) => attribute_from_referrer(referrer),
    }
}

/// Attribution for a session from its first pageview row: referrer plus the
/// utm_source / utm_medium stored with it. Empty strings count as absent.
pub fn attribute_from_first_pageview(
    referrer: Option<&str>,
    utm_source: Option<&str>,
    utm_medium: Option<&str>,
) -> TrafficAttribution {
    fn clean(v: Option<&str>) -> Option<&str> {
        v.map(str::trim).filter(|s| !s.is_empty())
    }
    attribute_from_parts(clean(utm_source), clean(utm_medium), clean(referrer))
}

// ── Event properties ────────────────────────────────────────────────────────

/// Clamps on a properties payload. Chosen to be generous enough for real
/// product events and small enough that a runaway client cannot bloat the
/// store.
pub const PROPS_MAX_KEYS: usize = 32;
pub const PROPS_MAX_VALUE_CHARS: usize = 256;
pub const PROPS_MAX_BYTES: usize = 4096;

/// Sanitize a client-supplied properties object.
///
/// TRUNCATES RATHER THAN REJECTS, deliberately: analytics is fire-and-forget,
/// so a rejected event is an event silently lost. Nested objects and arrays are
/// dropped (flat scalars only) because they cannot be aggregated in a
/// breakdown, which is the entire point of storing properties.
///
/// Returns None when nothing usable survives, so the column stays NULL rather
/// than holding `{}`.
///
/// A `user_id` that looks like raw PII — an email, or a phone/account-shaped
/// run of 7+ digits — is dropped: identity must be the site's own pseudonymous
/// id (snippet v3 `identify` refuses the same values in the browser).
pub fn sanitize_properties(raw: &serde_json::Value) -> Option<String> {
    let obj = raw.as_object()?;
    let mut out = serde_json::Map::new();
    for (key, value) in obj.iter() {
        if out.len() >= PROPS_MAX_KEYS {
            break;
        }
        let key: String = key.chars().take(64).collect();
        if key == "user_id" && looks_like_raw_pii(value) {
            continue;
        }
        let kept = match value {
            serde_json::Value::String(s) => {
                serde_json::Value::String(s.chars().take(PROPS_MAX_VALUE_CHARS).collect())
            }
            serde_json::Value::Number(n) => serde_json::Value::Number(n.clone()),
            serde_json::Value::Bool(b) => serde_json::Value::Bool(*b),
            // Null carries no signal for a breakdown; objects and arrays cannot
            // be grouped by. Drop rather than stringify.
            _ => continue,
        };
        out.insert(key, kept);
    }
    if out.is_empty() {
        return None;
    }
    let mut encoded = serde_json::to_string(&out).ok()?;
    if encoded.len() > PROPS_MAX_BYTES {
        // Shed keys until it fits rather than truncating the JSON into
        // something unparseable.
        let mut keys: Vec<String> = out.keys().cloned().collect();
        while encoded.len() > PROPS_MAX_BYTES {
            let drop = keys.pop()?;
            out.remove(&drop);
            if out.is_empty() {
                return None;
            }
            encoded = serde_json::to_string(&out).ok()?;
        }
    }
    Some(encoded)
}

/// Is this identity value an email or a phone/account number rather than a
/// pseudonymous id? `@` anywhere; all digits and 7+ long; or, once spaces,
/// brackets, dots, plus and dashes are removed, 7–19 digits — the length of a
/// phone or card number written with separators. A dashed UUID that happens
/// to be all digits (32) is still an id.
pub fn looks_like_raw_pii(value: &serde_json::Value) -> bool {
    let text = match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => return false,
    };
    if text.contains('@') {
        return true;
    }
    let all_digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if all_digits(&text) && text.len() >= 7 {
        return true;
    }
    let stripped: String = text
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '(' | ')' | '.' | '+' | '-'))
        .collect();
    all_digits(&stripped) && (7..=19).contains(&stripped.len())
}

// ── Snippet v3 telemetry ─────────────────────────────────────────────────────

/// Events snippet v3 sends on its own. Their properties are a fixed contract,
/// so they are validated field by field rather than passed through.
pub const TELEMETRY_EVENTS: &[&str] = &[
    "engagement",
    "web_vitals",
    "js_error",
    "rage_click",
    "dead_click",
];

/// The viewport buckets a v3 pageview may carry (`vw`).
pub const VIEWPORT_BUCKETS: &[i64] = &[360, 768, 1024, 1440];

/// Longest error message kept, matching the snippet.
pub const ERROR_MSG_MAX_CHARS: usize = 120;

fn scrub_patterns() -> &'static [(regex::Regex, &'static str); 3] {
    static PATTERNS: OnceLock<[(regex::Regex, &'static str); 3]> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        // The snippet's rules, in the same order: URLs (which hold emails and
        // digits of their own) first, then emails, then number runs of four or
        // more characters (phones, ids, card numbers, dates), which keeps a
        // three-digit status or error code readable.
        let re = |p: &str| regex::Regex::new(p).expect("static scrub pattern");
        [
            (re(r#"(?i)[a-z][a-z0-9+.\-]*://[^\s"'<>]*"#), "<url>"),
            (re(r#"[^\s@"'<>(),;:]+@[^\s@"'<>(),;:]+"#), "<email>"),
            (re(r"\+?[0-9][0-9\s()./\-]{2,}[0-9]"), "#"),
        ]
    })
}

/// Strip what could identify someone from free text a browser reported (an
/// error message, a file name, an element label): URLs, emails and number runs
/// become placeholders, and the result is cut to `max` characters. The
/// snippet already did this; a relay or a hand-written beacon may not have.
pub fn scrub_text(raw: &str, max: usize) -> String {
    let mut text = raw.to_string();
    for (pattern, placeholder) in scrub_patterns() {
        text = pattern.replace_all(&text, *placeholder).into_owned();
    }
    text.chars().take(max).collect()
}

/// A finite number inside `[lo, hi]`, or None. Strings, NaN-producing values
/// and anything out of range are malformed telemetry and are dropped.
fn bounded_number(value: Option<&serde_json::Value>, lo: f64, hi: f64) -> Option<f64> {
    let n = value?.as_f64()?;
    (n.is_finite() && n >= lo && n <= hi).then_some(n)
}

fn bounded_string(value: Option<&serde_json::Value>, max: usize) -> Option<String> {
    let s = value?.as_str()?;
    let cleaned = scrub_text(s, max);
    (!cleaned.trim().is_empty()).then_some(cleaned)
}

/// Sanitize a beacon's properties knowing what the beacon is.
///
/// Snippet v3's own events carry a fixed set of fields, so each is validated
/// (numeric ranges for vitals and engagement; scrubbed, bounded text for
/// errors and click descriptors) and anything else is dropped — a malformed
/// value is never stored raw. A pageview's `vw` must be one of the buckets.
/// Every other event goes through [`sanitize_properties`] unchanged.
pub fn sanitize_event_properties(
    kind: &str,
    name: Option<&str>,
    raw: &serde_json::Value,
) -> Option<String> {
    let obj = raw.as_object()?;
    let mut out = serde_json::Map::new();
    let int =
        |out: &mut serde_json::Map<String, serde_json::Value>, key: &str, lo: f64, hi: f64| {
            if let Some(n) = bounded_number(obj.get(key), lo, hi) {
                out.insert(key.to_string(), serde_json::json!(n.round() as i64));
            }
        };
    match (kind, name) {
        ("event", Some("web_vitals")) => {
            // A minute is far past any real LCP or interaction; it is a
            // broken clock or a hand-made beacon.
            int(&mut out, "lcp", 0.0, 60_000.0);
            int(&mut out, "inp", 0.0, 60_000.0);
            if let Some(cls) = bounded_number(obj.get("cls"), 0.0, 10.0) {
                out.insert(
                    "cls".to_string(),
                    serde_json::json!((cls * 1000.0).round() / 1000.0),
                );
            }
        }
        ("event", Some("engagement")) => {
            int(&mut out, "active_ms", 0.0, 1_800_000.0);
            int(&mut out, "scroll", 0.0, 100.0);
        }
        ("event", Some("js_error")) => {
            if let Some(msg) = bounded_string(obj.get("msg"), ERROR_MSG_MAX_CHARS) {
                out.insert("msg".to_string(), serde_json::json!(msg));
            }
            if let Some(file) = bounded_string(obj.get("file"), 64) {
                out.insert("file".to_string(), serde_json::json!(file));
            }
            int(&mut out, "line", 0.0, 10_000_000.0);
        }
        ("event", Some("rage_click" | "dead_click")) => {
            if let Some(el) = bounded_string(obj.get("el"), 96) {
                out.insert("el".to_string(), serde_json::json!(el));
            }
        }
        ("pageview", _) => {
            let mut cleaned = obj.clone();
            if let Some(vw) = cleaned.remove("vw") {
                if let Some(bucket) = vw.as_i64().filter(|b| VIEWPORT_BUCKETS.contains(b)) {
                    cleaned.insert("vw".to_string(), serde_json::json!(bucket));
                }
            }
            return sanitize_properties(&serde_json::Value::Object(cleaned));
        }
        _ => return sanitize_properties(raw),
    }
    if out.is_empty() {
        return None;
    }
    serde_json::to_string(&out).ok()
}

/// Minimal percent-decoding for query values (`%20`, `+`). Full URL parsing is
/// unnecessary here and would pull a dependency for three characters.
fn percent_decode(value: &str) -> String {
    let bytes = value.replace('+', " ");
    let bytes = bytes.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&String::from_utf8_lossy(&bytes[i + 1..i + 3]), 16)
            {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn real_browsers_are_not_bots() {
        for ua in [
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:127.0) Gecko/20100101 Firefox/127.0",
        ] {
            assert!(!is_bot(Some(ua)), "should be human: {ua}");
        }
    }

    #[test]
    fn crawlers_and_tooling_are_bots() {
        for ua in [
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            "Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)",
            "curl/8.4.0",
            "python-requests/2.31.0",
            "Mozilla/5.0 (X11; Linux x86_64) HeadlessChrome/126.0.0.0 Safari/537.36",
            "facebookexternalhit/1.1",
            "Mozilla/5.0 (compatible; AhrefsBot/7.0; +http://ahrefs.com/robot/)",
        ] {
            assert!(is_bot(Some(ua)), "should be a bot: {ua}");
        }
    }

    /// Our own verification browser counted itself as a visitor on the first
    /// real install — the case that motivated including "headless".
    #[test]
    fn our_own_headless_verifier_is_excluded() {
        assert!(is_bot(Some(
            "Mozilla/5.0 (Macintosh) AppleWebKit/537.36 HeadlessChrome/126.0 Safari/537.36"
        )));
    }

    #[test]
    fn a_missing_user_agent_counts_as_a_bot() {
        assert!(is_bot(None));
        assert!(is_bot(Some("")));
        assert!(is_bot(Some("   ")));
    }

    #[test]
    fn extracts_only_allowlisted_campaign_params() {
        let utm = extract_utm("/deals?utm_source=newsletter&utm_medium=email&utm_campaign=july&email=a@b.com&token=secret");
        assert_eq!(utm.source.as_deref(), Some("newsletter"));
        assert_eq!(utm.medium.as_deref(), Some("email"));
        assert_eq!(utm.campaign.as_deref(), Some("july"));
        // The PII-bearing params are simply not represented anywhere.
        let encoded = serde_json::to_string(&utm).unwrap();
        assert!(!encoded.contains("a@b.com"), "{encoded}");
        assert!(!encoded.contains("secret"), "{encoded}");
    }

    #[test]
    fn maps_ad_click_ids_to_a_source() {
        let utm = extract_utm("/?gclid=abc123");
        assert_eq!(utm.source.as_deref(), Some("google"));
        assert_eq!(utm.medium.as_deref(), Some("cpc"));
        let fb = extract_utm("/?fbclid=xyz");
        assert_eq!(fb.source.as_deref(), Some("facebook"));
    }

    #[test]
    fn an_explicit_utm_source_beats_a_click_id() {
        let utm = extract_utm("/?utm_source=newsletter&gclid=abc");
        assert_eq!(utm.source.as_deref(), Some("newsletter"));
    }

    #[test]
    fn paths_aggregate_by_stripping_query_and_hash() {
        assert_eq!(normalize_path("/deals?utm_source=x"), "/deals");
        assert_eq!(normalize_path("/deals#top"), "/deals");
        assert_eq!(normalize_path("/deals"), "/deals");
        assert_eq!(normalize_path(""), "/");
    }

    #[test]
    fn classifies_referrers_into_useful_buckets() {
        assert_eq!(classify_referrer(None, None), ReferrerClass::Direct);
        assert_eq!(
            classify_referrer(Some("https://www.google.com/search?q=x"), None),
            ReferrerClass::Search
        );
        assert_eq!(
            classify_referrer(Some("https://t.co/abc"), None),
            ReferrerClass::Social
        );
        assert_eq!(
            classify_referrer(Some("https://someblog.dev/post"), None),
            ReferrerClass::Referral
        );
    }

    /// On an SPA, document.referrer still holds the ORIGINAL external referrer
    /// after client-side navigation, so every internal route change re-reports
    /// it. Self-referrals must be seen as internal or the referrer list inflates.
    #[test]
    fn self_referrals_are_internal_not_referral() {
        assert_eq!(
            classify_referrer(
                Some("https://www.grocerysaver.ca/deals"),
                Some("https://grocerysaver.ca")
            ),
            ReferrerClass::Internal
        );
    }

    #[test]
    fn referrer_host_normalizes() {
        assert_eq!(
            referrer_host("https://www.Example.com/x?y=1").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            referrer_host("http://example.com:8080/").as_deref(),
            Some("example.com")
        );
        assert_eq!(referrer_host(""), None);
    }

    #[test]
    fn sanitize_referrer_keeps_clickable_path_but_drops_private_suffixes() {
        assert_eq!(
            sanitize_referrer(Some(
                "https://user:secret@www.reddit.com/r/example/comments/abc?token=private#comment-1",
            ))
            .as_deref(),
            Some("https://www.reddit.com/r/example/comments/abc")
        );
        assert!(sanitize_referrer(Some("javascript:alert(1)")).is_none());
        assert!(sanitize_referrer(Some("file:///etc/passwd")).is_none());
        assert!(sanitize_referrer(Some("https://example.com/".to_string().as_str())).is_some());
        let long_path = format!("https://example.com/{}", "x".repeat(700));
        let bounded = sanitize_referrer(Some(&long_path)).unwrap();
        assert!(bounded.chars().count() <= MAX_REFERRER_CHARS);
    }

    // ── properties ──

    #[test]
    fn keeps_flat_scalars() {
        let props = sanitize_properties(&json!({
            "source": "deals", "deal_id": 12, "sale_price": 4.99, "had_original_price": true
        }))
        .unwrap();
        let back: serde_json::Value = serde_json::from_str(&props).unwrap();
        assert_eq!(back["source"], "deals");
        assert_eq!(back["deal_id"], 12);
        assert_eq!(back["had_original_price"], true);
    }

    #[test]
    fn drops_nested_values_that_cannot_be_grouped_by() {
        let props =
            sanitize_properties(&json!({ "ok": "yes", "nested": {"a": 1}, "list": [1, 2] }))
                .unwrap();
        let back: serde_json::Value = serde_json::from_str(&props).unwrap();
        assert_eq!(back["ok"], "yes");
        assert!(back.get("nested").is_none());
        assert!(back.get("list").is_none());
    }

    #[test]
    fn truncates_rather_than_rejecting() {
        // Analytics is fire-and-forget: a rejected event is a lost event.
        let long = "x".repeat(1000);
        let props = sanitize_properties(&json!({ "big": long })).unwrap();
        let back: serde_json::Value = serde_json::from_str(&props).unwrap();
        assert_eq!(back["big"].as_str().unwrap().len(), PROPS_MAX_VALUE_CHARS);
    }

    #[test]
    fn caps_key_count() {
        let mut obj = serde_json::Map::new();
        for i in 0..100 {
            obj.insert(format!("k{i}"), json!(i));
        }
        let props = sanitize_properties(&serde_json::Value::Object(obj)).unwrap();
        let back: serde_json::Value = serde_json::from_str(&props).unwrap();
        assert_eq!(back.as_object().unwrap().len(), PROPS_MAX_KEYS);
    }

    #[test]
    fn stays_under_the_byte_ceiling_and_remains_parseable() {
        let mut obj = serde_json::Map::new();
        for i in 0..PROPS_MAX_KEYS {
            obj.insert(format!("key{i}"), json!("v".repeat(PROPS_MAX_VALUE_CHARS)));
        }
        let props = sanitize_properties(&serde_json::Value::Object(obj)).unwrap();
        assert!(props.len() <= PROPS_MAX_BYTES, "{} bytes", props.len());
        serde_json::from_str::<serde_json::Value>(&props).expect("must stay valid JSON");
    }

    #[test]
    fn empty_or_non_object_becomes_null() {
        assert!(sanitize_properties(&json!({})).is_none());
        assert!(sanitize_properties(&json!("nope")).is_none());
        assert!(sanitize_properties(&json!(null)).is_none());
        // An object of only nested values keeps nothing.
        assert!(sanitize_properties(&json!({ "a": {"b": 1} })).is_none());
    }

    // ── traffic attribution ──

    #[test]
    fn maps_canonical_referrers_to_source_medium() {
        assert_eq!(
            attribute_from_referrer(Some("https://www.google.com/search?q=x")),
            TrafficAttribution::new("google", "organic")
        );
        assert_eq!(
            attribute_from_referrer(Some("https://bing.com/")),
            TrafficAttribution::new("bing", "organic")
        );
        assert_eq!(
            attribute_from_referrer(Some("https://chatgpt.com/")),
            TrafficAttribution::new("chatgpt", "aeo")
        );
        assert_eq!(
            attribute_from_referrer(Some("https://www.reddit.com/r/canada")),
            TrafficAttribution::new("reddit", "social")
        );
        assert_eq!(
            attribute_from_referrer(Some("android-app://com.reddit.frontpage")),
            TrafficAttribution::new("reddit", "social")
        );
        assert_eq!(
            attribute_from_referrer(Some("https://ca.search.yahoo.com/search")),
            TrafficAttribution::new("yahoo", "organic")
        );
        assert_eq!(
            attribute_from_referrer(Some("https://www.youtube.com/watch?v=1")),
            TrafficAttribution::new("youtube", "social")
        );
        assert_eq!(
            attribute_from_referrer(Some("https://someblog.dev/post")),
            TrafficAttribution::new("someblog.dev", "referral")
        );
        assert_eq!(
            attribute_from_referrer(None),
            TrafficAttribution::new("direct", "none")
        );
        assert_eq!(
            attribute_from_referrer(Some("")),
            TrafficAttribution::new("direct", "none")
        );
    }

    #[test]
    fn regional_google_still_maps_organic() {
        assert_eq!(
            attribute_from_referrer(Some("https://www.google.ca/search?q=milk")),
            TrafficAttribution::new("google", "organic")
        );
    }

    #[test]
    fn session_attribution_props_prefer_explicit_source_medium() {
        let props = json!({
            "source": "chatgpt",
            "medium": "aeo",
            "referrer_raw": "https://chatgpt.com/"
        });
        assert_eq!(
            attribute_from_session_props(&props),
            TrafficAttribution::new("chatgpt", "aeo")
        );
    }

    #[test]
    fn session_attribution_falls_back_to_referrer_raw() {
        let props = json!({ "referrer_raw": "https://www.google.com/" });
        assert_eq!(
            attribute_from_session_props(&props),
            TrafficAttribution::new("google", "organic")
        );
    }
    #[test]
    fn device_class_reads_real_user_agents() {
        for (ua, expected) in [
            // Phones.
            ("Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1", Some("mobile")),
            ("Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36", Some("mobile")),
            ("Mozilla/5.0 (Linux; Android 13; SAMSUNG SM-S911B) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/23.0 Chrome/115.0.0.0 Mobile Safari/537.36", Some("mobile")),
            ("Mozilla/5.0 (Android 14; Mobile; rv:127.0) Gecko/127.0 Firefox/127.0", Some("mobile")),
            ("Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/126.0.6478.54 Mobile/15E148 Safari/604.1", Some("mobile")),
            ("Opera/9.80 (J2ME/MIDP; Opera Mini/9.80 (S60; SymbOS; Opera Mobi/23.348; U; en) Presto/2.5.25 Version/10.54", Some("mobile")),
            // Tablets: an iPad says Mobile too; an Android tablet lacks it.
            ("Mozilla/5.0 (iPad; CPU OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1", Some("tablet")),
            ("Mozilla/5.0 (Linux; Android 13; SM-X710) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36", Some("tablet")),
            ("Mozilla/5.0 (Android 13; Tablet; rv:127.0) Gecko/127.0 Firefox/127.0", Some("tablet")),
            ("Mozilla/5.0 (Linux; Android 9; KFTRWI) AppleWebKit/537.36 (KHTML, like Gecko) Silk/124.2.1 like Chrome/124.0.6367.219 Safari/537.36", Some("tablet")),
            // Desktops, including iPadOS in its default desktop-site mode,
            // which the server cannot tell from a Mac.
            ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36", Some("desktop")),
            ("Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:127.0) Gecko/20100101 Firefox/127.0", Some("desktop")),
            ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 Edg/126.0.0.0", Some("desktop")),
            ("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36", Some("desktop")),
            ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Safari/605.1.15", Some("desktop")),
            // Not a browser at all: no class rather than a guess.
            ("curl/8.4.0", None),
            ("python-requests/2.32", None),
            ("test-browser/1.0", None),
            ("", None),
        ] {
            assert_eq!(device_class(Some(ua)), expected, "{ua}");
        }
        assert_eq!(device_class(None), None);
    }

    #[test]
    fn a_relay_reported_device_is_one_of_three_values_or_nothing() {
        assert_eq!(normalize_device(" Mobile "), Some("mobile"));
        assert_eq!(normalize_device("tablet"), Some("tablet"));
        assert_eq!(normalize_device("DESKTOP"), Some("desktop"));
        assert_eq!(normalize_device("phone"), None);
        assert_eq!(normalize_device("Mozilla/5.0 (iPhone…)"), None);
        assert_eq!(normalize_device(""), None);
    }

    #[test]
    fn a_pii_shaped_user_id_is_dropped_and_a_pseudonymous_one_kept() {
        for bad in [
            json!("jane@example.com"),
            json!("5551234567"),
            json!("+1 (555) 123-4567"),
            json!(41_111_111_111_u64),
        ] {
            let out = sanitize_properties(&json!({ "user_id": bad, "plan": "pro" })).unwrap();
            let v: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert!(v.get("user_id").is_none(), "{bad} must not be stored");
            assert_eq!(v["plan"], "pro");
        }
        for good in [
            json!("h_9f2c41"),
            json!("123456"),
            json!(42),
            json!("u-8b1e0f2a"),
        ] {
            let out = sanitize_properties(&json!({ "user_id": good })).unwrap();
            let v: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["user_id"], good);
        }
        // Only the identity key is held to this; other properties are the
        // site's own business.
        let out = sanitize_properties(&json!({ "order_ref": "5551234567" })).unwrap();
        assert!(out.contains("5551234567"));
    }

    #[test]
    fn scrub_text_strips_urls_emails_and_number_runs_and_is_bounded() {
        let raw = format!(
            "Failed for jane.doe@example.com at https://api.example.com/v1/users/12345?token=abc, \
             call 555-123-4567 or 4111 1111 1111 1111 (HTTP 500) {}",
            "é".repeat(300)
        );
        let out = scrub_text(&raw, ERROR_MSG_MAX_CHARS);
        assert!(!out.contains('@'), "{out}");
        assert!(!out.contains("example.com"), "{out}");
        assert!(!out.contains("token"), "{out}");
        assert!(!out.contains("4567") && !out.contains("1111"), "{out}");
        assert!(out.contains("<email>") && out.contains("<url>") && out.contains('#'));
        assert!(
            out.contains("HTTP 500"),
            "a status code stays readable: {out}"
        );
        assert_eq!(out.chars().count(), ERROR_MSG_MAX_CHARS);
        // The snippet's own output passes through unchanged.
        assert_eq!(scrub_text("order # not found", 120), "order # not found");
    }

    fn props(kind: &str, name: &str, raw: serde_json::Value) -> serde_json::Value {
        sanitize_event_properties(kind, Some(name), &raw)
            .map(|s| serde_json::from_str(&s).unwrap())
            .unwrap_or(serde_json::Value::Null)
    }

    #[test]
    fn web_vitals_keep_only_in_range_numbers() {
        assert_eq!(
            props(
                "event",
                "web_vitals",
                json!({ "lcp": 2400.4, "inp": 304, "cls": 0.12345, "x": 1 })
            ),
            json!({ "lcp": 2400, "inp": 304, "cls": 0.123 })
        );
        assert_eq!(
            props(
                "event",
                "web_vitals",
                json!({ "lcp": -5, "inp": "slow", "cls": 99, "user_id": "u1" })
            ),
            serde_json::Value::Null,
            "every field malformed: nothing is stored"
        );
        assert_eq!(
            props("event", "web_vitals", json!({ "lcp": 1e12, "inp": 120 })),
            json!({ "inp": 120 })
        );
    }

    #[test]
    fn engagement_is_bounded_to_thirty_minutes_and_a_percentage() {
        assert_eq!(
            props(
                "event",
                "engagement",
                json!({ "active_ms": 5000, "scroll": 75 })
            ),
            json!({ "active_ms": 5000, "scroll": 75 })
        );
        assert_eq!(
            props(
                "event",
                "engagement",
                json!({ "active_ms": 9_999_999, "scroll": 140, "note": "x" })
            ),
            serde_json::Value::Null
        );
        assert_eq!(
            props(
                "event",
                "engagement",
                json!({ "active_ms": 1_800_000, "scroll": "75" })
            ),
            json!({ "active_ms": 1_800_000 })
        );
    }

    #[test]
    fn js_errors_are_scrubbed_again_on_the_server() {
        let v = props(
            "event",
            "js_error",
            json!({
                "msg": "Bad token for bob@corp.io from https://x.test/a?b=c, id 98765",
                "file": "https://cdn.test/users/12345678/app.js",
                "line": 42.0,
                "stack": "at secret()"
            }),
        );
        assert_eq!(v["msg"], "Bad token for <email> from <url> id #");
        assert_eq!(v["file"], "<url>");
        assert_eq!(v["line"], 42);
        assert!(v.get("stack").is_none(), "unknown fields are not kept");
        let v = props(
            "event",
            "js_error",
            json!({ "msg": "x".repeat(500), "line": -1 }),
        );
        assert_eq!(
            v["msg"].as_str().unwrap().chars().count(),
            ERROR_MSG_MAX_CHARS
        );
        assert!(v.get("line").is_none());
    }

    #[test]
    fn click_descriptors_are_scrubbed_and_bounded() {
        let v = props(
            "event",
            "rage_click",
            json!({ "el": "div[aria-label=\"Email jane@x.io\"]", "text": "page words" }),
        );
        assert_eq!(v, json!({ "el": "div[aria-label=\"Email <email>\"]" }));
        let v = props("event", "dead_click", json!({ "el": "p".repeat(400) }));
        assert_eq!(v["el"].as_str().unwrap().len(), 96);
        assert_eq!(
            props("event", "dead_click", json!({ "el": 7 })),
            serde_json::Value::Null
        );
    }

    #[test]
    fn a_pageview_keeps_a_bucketed_viewport_only() {
        assert_eq!(
            props("pageview", "", json!({ "vw": 768 })),
            json!({ "vw": 768 })
        );
        assert_eq!(
            props("pageview", "", json!({ "vw": 1366 })),
            serde_json::Value::Null
        );
        assert_eq!(
            props("pageview", "", json!({ "vw": "1024", "user_id": "h_1" })),
            json!({ "user_id": "h_1" })
        );
        assert_eq!(
            sanitize_event_properties("pageview", None, &json!({ "vw": 1440 })).as_deref(),
            Some(r#"{"vw":1440}"#)
        );
    }

    #[test]
    fn a_sites_own_event_is_sanitized_as_before() {
        let raw = json!({ "store": "sobeys", "price": 4.99, "nested": { "a": 1 } });
        assert_eq!(
            sanitize_event_properties("event", Some("list_item_added"), &raw),
            sanitize_properties(&raw)
        );
        assert_eq!(
            sanitize_event_properties("event", None, &raw),
            sanitize_properties(&raw)
        );
    }
}
