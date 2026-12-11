//! Pre-registerable metrics and the closed measurement windows they are read
//! over.
//!
//! Everything else in `analytics` land measures a *trailing* window:
//! `created_at >= datetime('now', '-30 days')` (app_views.rs:81,
//! analytics_attribution.rs:43, growth_actions.rs:633). None of those can
//! express "the seven days ending the day before this action was verified",
//! which is exactly what a before/after comparison needs. This module adds the
//! closed `[start, end)` form and nothing else.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};

/// Named event a relay may emit when an answer engine sent the visit. Must stay
/// identical to the drain's spelling; `analytics_attribution` re-exports this
/// one rather than declaring a second copy.
pub const ANSWER_ENGINE_VISIT_EVENT: &str = "answer_engine_visit";

/// Referrer hosts that mean a generated answer cited this site. Distinct from
/// ordinary search: the content was quoted, not merely ranked.
///
/// This lives here, in the shared crate, rather than beside the prompt that
/// renders it. `render_summary` (goose-server) labels a project's AEO signal
/// from this list and [`crate::growth::pooled::segment_for`] (goose) decides a
/// project's dominant acquisition channel from it; two copies would let the
/// brief tell the model "answer engines are your biggest source" while the
/// segment those results are pooled against says "search", and neither line
/// would look wrong on its own.
pub const ANSWER_ENGINE_HOSTS: &[&str] = &[
    "chatgpt.com",
    "chat.openai.com",
    "perplexity.ai",
    "claude.ai",
    "copilot.microsoft.com",
    "gemini.google.com",
    "you.com",
    "phind.com",
];

/// Does this path hold written content — a post, a guide, an article?
///
/// One definition for the same reason as the list above: `render_summary` uses
/// it to tell the model which pages are worth expanding, and
/// [`crate::growth::pooled::segment_for`] uses it to decide whether a project
/// is a content site at all. If the two ever drifted, an action would be
/// pooled against a segment the brief never described.
pub fn is_content_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.contains("/blog") || p.contains("/guide") || p.contains("/article") || p.contains("/post")
}

/// The whole-week windows an action is measured over, shortest first (proposal
/// "Open decisions" 2: 7/14/28 evaluated progressively, early ones provisional).
pub const WINDOW_DAYS: [u32; 3] = [7, 14, 28];

/// How much history the variance estimate looks back over. Twelve weeks is the
/// most the 400-day analytics retention (analytics_drain.rs:38) can be relied
/// on to hold for an action verified a while ago, and enough weeks that a
/// sample standard deviation means something.
pub const HISTORY_WEEKS: u32 = 12;

/// A metric an action is allowed to pre-register against.
///
/// Deliberately a closed set. `AnalyticsSummary` carries fifteen fields
/// (growth_actions.rs:127) but most cannot carry a verdict: `device_signatures`
/// merges people sharing a browser build so a delta in it is uninterpretable
/// (growth_actions.rs:198), `bots_excluded` is a filter diagnostic, and
/// `period_days`/`days_with_traffic` are properties of the window rather than
/// outcomes. Accepting an arbitrary string here would make pre-registration
/// decorative.
///
/// Phase 4 widened the set beyond traffic (investigation §7.5): a conversion
/// or retention fix used to be graded on pageviews or nothing. The new members
/// carry the event they read, and persist as the SAME `target_metric` text the
/// old ones do — `conversion_rate:signup_complete`, `funnel_step_rate:a>b` —
/// so every value already stored parses unchanged ([`TargetMetric::canonical`]
/// is the only spelling ever written, and serde reads and writes it too).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetMetric {
    Pageviews,
    Sessions,
    AeoVisits,
    BounceRate,
    /// Sessions that fired `event` ÷ sessions (`conversion_rate:<event>`).
    ConversionRate {
        event: String,
    },
    /// Of the sessions that fired `from`, the share that fired `to` at or
    /// after it (`funnel_step_rate:<from>><to>`).
    FunnelStepRate {
        from: String,
        to: String,
    },
    /// Of the identified users (a `user_id` on their events) first seen in
    /// the window — all but its last seven days, so each has a full week to
    /// come back inside it — the share active again within seven days.
    /// Never measured from device signatures or sessions: those count
    /// browsers, not people (playbook D.4).
    RetentionD7,
    /// Human firings of `event` (`event_count:<event>`).
    EventCount {
        event: String,
    },
}

/// A sendable event name: what `permagent.event()` accepts. The same rule
/// `recommendation::valid_event_name` applies, repeated here so the metric
/// parser does not depend on the recommendation module.
fn event_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

impl TargetMetric {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        // The metric half is case-insensitive; an event name is the site's
        // own spelling and is kept exactly.
        let (head, rest) = match raw.split_once(':') {
            Some((head, rest)) => (head.trim().to_ascii_lowercase(), Some(rest.trim())),
            None => (raw.to_ascii_lowercase(), None),
        };
        let needs_event = |what: &str, rest: Option<&str>| -> Result<String, String> {
            match rest {
                Some(event) if event_name_ok(event) => Ok(event.to_string()),
                Some(event) => Err(format!(
                    "\"{event}\" is not an event name a site can send, so {what} cannot be measured \
                     against it."
                )),
                None => Err(format!(
                    "{what} needs the event it reads: write it as {what}:<event>."
                )),
            }
        };
        match (head.as_str(), rest) {
            ("pageviews" | "pageview" | "views", None) => Ok(Self::Pageviews),
            ("sessions" | "session", None) => Ok(Self::Sessions),
            ("aeo_visits" | "aeo" | "answer_engine_visits", None) => Ok(Self::AeoVisits),
            ("bounce_rate" | "bounce", None) => Ok(Self::BounceRate),
            ("retention_d7" | "d7_retention", None) => Ok(Self::RetentionD7),
            ("conversion_rate" | "conversion" | "conv_rate", rest) => Ok(Self::ConversionRate {
                event: needs_event("conversion_rate", rest)?,
            }),
            ("event_count" | "events", rest) => Ok(Self::EventCount {
                event: needs_event("event_count", rest)?,
            }),
            ("funnel_step_rate" | "step_rate" | "funnel_step", rest) => {
                let Some((from, to)) = rest.and_then(|r| r.split_once('>')) else {
                    return Err(
                        "funnel_step_rate needs both steps: write it as funnel_step_rate:<from>><to>."
                            .to_string(),
                    );
                };
                let (from, to) = (from.trim(), to.trim());
                if !event_name_ok(from) || !event_name_ok(to) || from == to {
                    return Err(format!(
                        "\"{from}\" > \"{to}\" is not a funnel step a site can send."
                    ));
                }
                Ok(Self::FunnelStepRate {
                    from: from.to_string(),
                    to: to.to_string(),
                })
            }
            _ => Err(format!(
                "\"{raw}\" is not a measurable target. Choose one of: pageviews, sessions, \
                 aeo_visits, bounce_rate, conversion_rate:<event>, funnel_step_rate:<from>><to>, \
                 retention_d7, event_count:<event>."
            )),
        }
    }

    /// The one spelling written to `target_metric` and into every stored
    /// window. The four traffic metrics keep the exact text they always had.
    pub fn canonical(&self) -> String {
        match self {
            Self::Pageviews => "pageviews".to_string(),
            Self::Sessions => "sessions".to_string(),
            Self::AeoVisits => "aeo_visits".to_string(),
            Self::BounceRate => "bounce_rate".to_string(),
            Self::RetentionD7 => "retention_d7".to_string(),
            Self::ConversionRate { event } => format!("conversion_rate:{event}"),
            Self::EventCount { event } => format!("event_count:{event}"),
            Self::FunnelStepRate { from, to } => format!("funnel_step_rate:{from}>{to}"),
        }
    }

    /// How a sentence names it. The four traffic metrics keep their stored
    /// spelling, which every existing rationale already uses.
    pub fn label(&self) -> String {
        match self {
            // The script-error guardrail is a session share, not a conversion.
            Self::ConversionRate { event } if event == "js_error" => {
                "sessions with a script error".to_string()
            }
            Self::ConversionRate { event } => format!("conversion to {event}"),
            Self::EventCount { event } => format!("{event} events"),
            Self::FunnelStepRate { from, to } => format!("the {from} → {to} step rate"),
            Self::RetentionD7 => "day-7 retention".to_string(),
            other => other.canonical(),
        }
    }

    /// Is this a rate rather than a count? Counts get the Poisson floor; a rate
    /// is bounded in [0,1] and its noise depends on its denominator, so it gets
    /// a proportion test instead ([`crate::growth::power::ratio_power`]).
    pub fn is_ratio(&self) -> bool {
        matches!(
            self,
            Self::BounceRate
                | Self::ConversionRate { .. }
                | Self::FunnelStepRate { .. }
                | Self::RetentionD7
        )
    }

    /// The site-sent events this metric reads. Each must be arriving before
    /// anything is judged (the sweep's instrumentation check). Answer-engine
    /// visits are not among them: the relay classifies those itself, and a
    /// week with none is a reading, not missing instrumentation.
    pub fn events(&self) -> Vec<String> {
        match self {
            Self::ConversionRate { event } | Self::EventCount { event } => vec![event.clone()],
            Self::FunnelStepRate { from, to } => vec![from.clone(), to.clone()],
            _ => Vec::new(),
        }
    }

    /// The shortest window this metric can be read over. Day-7 retention
    /// needs a week of follow-up INSIDE the window, so a 7-day window holds no
    /// cohort at all.
    pub fn min_window_days(&self) -> u32 {
        match self {
            Self::RetentionD7 => 14,
            _ => WINDOW_DAYS[0],
        }
    }
}

impl std::fmt::Display for TargetMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.canonical())
    }
}

impl Serialize for TargetMetric {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical())
    }
}

impl<'de> Deserialize<'de> for TargetMetric {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Which part of a site an action changes, and therefore which sessions its
/// metric is read over (investigation §7.5).
///
/// Two jobs. It narrows the measurement to the traffic the change can reach
/// — a fix on `/signup` read over the whole site is diluted by every visit
/// that never saw it. And it decides confounding: a change on `/blog/*` and
/// one on `/signup` touch different pages, so one shipping inside the other's
/// window no longer makes both unattributable ([`MetricScope::overlaps`]).
///
/// Persisted as JSON (`growth_actions.target_scope`, and inside the frozen
/// baseline). `None` everywhere means site-wide.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricScope {
    /// A path, or a prefix when it ends in `*` (`/signup`, `/blog/*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Match the session's landing page (`true`), or any page it viewed.
    #[serde(default)]
    pub entry: bool,
    /// mobile | tablet | desktop. Read from `analytics_events.device`, which
    /// arrives with snippet v3; until that column exists a device scope is
    /// reported as not measurable rather than silently ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

const DEVICES: &[&str] = &["mobile", "tablet", "desktop"];

/// A path a scope may name: rooted, no whitespace, bounded.
fn clean_path(raw: &str) -> Option<String> {
    let p = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ',' | ';' | ')' | '(' | '.'));
    if !p.starts_with('/') || p.len() > 200 || p.chars().any(char::is_whitespace) {
        return None;
    }
    Some(p.to_string())
}

impl MetricScope {
    /// Read a scope from the analyst's plan. Accepts the structured form the
    /// prompt asks for — `entry:/blog/*`, `page:/signup`, `device:mobile`,
    /// joined by `|` — and the plain sentences models write anyway ("entry
    /// pages under /blog/", "mobile visitors to /pricing"). `None` when it
    /// names neither a path nor a device: site-wide, said as such.
    pub fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        if text.is_empty() {
            return None;
        }
        let lower = text.to_ascii_lowercase();
        let mut scope = MetricScope::default();
        let mut structured = false;
        for part in text.split(['|', ',']) {
            let Some((key, value)) = part.trim().split_once(':') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "entry" | "landing" => {
                    if let Some(p) = clean_path(value) {
                        scope.path = Some(p);
                        scope.entry = true;
                        structured = true;
                    }
                }
                "page" | "path" | "visit" => {
                    if let Some(p) = clean_path(value) {
                        scope.path = Some(p);
                        scope.entry = false;
                        structured = true;
                    }
                }
                "device" => {
                    let d = value.to_ascii_lowercase();
                    if DEVICES.contains(&d.as_str()) {
                        scope.device = Some(d);
                        structured = true;
                    }
                }
                _ => {}
            }
        }
        if !structured {
            // A sentence: the first rooted path in it, a device word, and
            // whether it talks about landing.
            scope.path = text
                .split_whitespace()
                .find_map(clean_path)
                .filter(|p| p.len() > 1 || lower.contains("home"));
            if let Some(p) = scope.path.as_mut() {
                let under = lower.contains("under ")
                    || lower.contains("prefix")
                    || lower.contains("all ")
                    || lower.contains("pages in")
                    || lower.contains("section");
                if under && p.ends_with('/') && !p.ends_with('*') {
                    p.push('*');
                }
            }
            scope.entry = scope.path.is_some()
                && (lower.contains("entry")
                    || lower.contains("landing")
                    || lower.contains("land on"));
            scope.device = DEVICES
                .iter()
                .find(|d| {
                    lower
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|w| w == **d)
                })
                .map(|d| d.to_string());
        }
        (scope.path.is_some() || scope.device.is_some()).then_some(scope)
    }

    /// `/blog/*` → (`/blog/`, true); `/signup` → (`/signup`, false).
    fn pattern(&self) -> Option<(String, bool)> {
        let p = self.path.as_deref()?;
        Some(match p.strip_suffix('*') {
            Some(prefix) => (prefix.to_string(), true),
            None => (p.to_string(), false),
        })
    }

    /// "sessions landing on /blog/* · mobile".
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(p) = &self.path {
            parts.push(if self.entry {
                format!("sessions landing on {p}")
            } else {
                format!("sessions viewing {p}")
            });
        }
        if let Some(d) = &self.device {
            parts.push(format!("{d} only"));
        }
        if parts.is_empty() {
            "site-wide".to_string()
        } else {
            parts.join(" · ")
        }
    }

    /// Could two changes be reaching the same traffic?
    ///
    /// Disjoint only when it can be shown: different devices, or path sets
    /// that cannot meet (`/signup` vs `/blog/*`). A site-wide change overlaps
    /// everything. Whether a scope matches the landing page or any viewed page
    /// is deliberately ignored here — it is the PAGES each change touched that
    /// decide whether two changes can be told apart, which is the owner's rule
    /// ("a change on /blog/* no longer confounds a change on /signup").
    pub fn overlaps(a: Option<&MetricScope>, b: Option<&MetricScope>) -> bool {
        let (Some(a), Some(b)) = (a, b) else {
            return true;
        };
        if let (Some(da), Some(db)) = (&a.device, &b.device) {
            if da != db {
                return false;
            }
        }
        let (Some((pa, prefix_a)), Some((pb, prefix_b))) = (a.pattern(), b.pattern()) else {
            return true;
        };
        let (pa, pb) = (pa.to_ascii_lowercase(), pb.to_ascii_lowercase());
        match (prefix_a, prefix_b) {
            (false, false) => pa == pb,
            (false, true) => pa.starts_with(&pb),
            (true, false) => pb.starts_with(&pa),
            (true, true) => pa.starts_with(&pb) || pb.starts_with(&pa),
        }
    }
}

/// Which way the action claimed the metric would move. Recorded before the
/// verdict so "it moved, therefore I was right" is not available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetDir {
    Up,
    Down,
}

impl TargetDir {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "up" | "increase" | "higher" => Ok(Self::Up),
            "down" | "decrease" | "lower" => Ok(Self::Down),
            other => Err(format!(
                "\"{other}\" is not a direction. Use \"up\" or \"down\"."
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }

    /// Does `delta` move the way the action claimed it would?
    pub fn agrees_with(self, delta: f64) -> bool {
        match self {
            Self::Up => delta > 0.0,
            Self::Down => delta < 0.0,
        }
    }
}

/// One closed measurement window and what the pre-registered metric read over
/// it. Serialised verbatim into `growth_actions.baseline_json` and into
/// `growth_action_outcomes.before_json` / `after_json`, so a verdict can be
/// re-derived later from the row alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricWindow {
    /// Inclusive UTC date, `YYYY-MM-DD`.
    pub start: String,
    /// Exclusive UTC date, `YYYY-MM-DD`.
    pub end: String,
    pub days: u32,
    pub metric: TargetMetric,
    /// The metric's value: a count for counts, a rate in [0,1] for ratios.
    pub value: f64,
    /// What the value rests on — the count itself, or the session denominator
    /// for a rate. The power check needs this and a bare `value` cannot supply
    /// it: a 70% bounce rate over 8 sessions and over 800 are different claims.
    pub denominator: f64,
    /// Carried for context on the card even when they are not the target.
    pub pageviews: i64,
    pub sessions: i64,
}

/// Half-open `[start, end)` in whole UTC days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRange {
    pub start: NaiveDate,
    pub end: NaiveDate,
}

impl DateRange {
    pub fn days(&self) -> u32 {
        (self.end - self.start).num_days().max(0) as u32
    }
}

/// The first UTC day whose traffic is entirely post-change.
///
/// The verification day itself is half before and half after the change, so it
/// belongs to neither window and is dropped from both (see [`windows_for`]).
pub fn pivot_date(verified_at: DateTime<Utc>) -> NaiveDate {
    verified_at.date_naive() + Duration::days(1)
}

/// The `(before, after)` pair for one whole-week window, both exactly
/// `days` long.
///
/// ```text
///        before                    │ verify │        after
///   [pivot-1-days, pivot-1)        │  day   │   [pivot, pivot+days)
/// ```
///
/// Equal length and a whole multiple of 7 means both sides contain each weekday
/// the same number of times — the proposal's reason for refusing arbitrary
/// spans ("so day-of-week composition matches on both sides"). A Tuesday-heavy
/// B2B site compared over 5 days against 9 would show a swing that is nothing
/// but the calendar.
pub fn windows_for(pivot: NaiveDate, days: u32) -> (DateRange, DateRange) {
    let d = i64::from(days);
    let after = DateRange {
        start: pivot,
        end: pivot + Duration::days(d),
    };
    let before = DateRange {
        start: pivot - Duration::days(d + 1),
        end: pivot - Duration::days(1),
    };
    (before, after)
}

/// Is the `after` window complete as of `now`?
///
/// A partial week is a different mix of weekdays than the full week it is
/// compared against, and at these traffic levels that difference alone can read
/// as a decline. Nothing is judged until the last day of the window is over.
pub fn window_is_complete(pivot: NaiveDate, days: u32, now: DateTime<Utc>) -> bool {
    now.date_naive() >= pivot + Duration::days(i64::from(days))
}

fn iso(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// Read one metric over a closed window, over the sessions `scope` names.
///
/// Filters on `date(created_at)` rather than comparing the raw column against a
/// timestamp literal. `created_at` holds whatever the source sent
/// (analytics_drain.rs:353 preserves it verbatim), so the same table mixes
/// `…T10:00:00Z` and `…T10:00:00+00:00`; those two sort differently as strings
/// but identically through `date()`. Windows here are whole days anyway, so the
/// only cost is that the `(project_id, created_at)` index narrows by project
/// rather than by both — acceptable at per-project volumes, where a wrong
/// boundary would not be.
///
/// A session is a `session_id` with at least one human pageview — the unit
/// the diagnosis, the Analytics lens and every rate here share. A scope keeps
/// the sessions that LANDED on its path (`entry`) or that viewed it at all.
/// Day-7 retention is a cohort of identified users and ignores a path scope.
///
/// A device scope on a database without `analytics_events.device` is an
/// error, never a silently unscoped read: [`unmeasurable_reason`] says so
/// before anything is frozen.
pub async fn load_window(
    pool: &Pool<Sqlite>,
    project_id: &str,
    metric: &TargetMetric,
    scope: Option<&MetricScope>,
    range: DateRange,
) -> anyhow::Result<MetricWindow> {
    let (start, end) = (iso(range.start), iso(range.end));
    let device = scope.and_then(|s| s.device.clone()).unwrap_or_default();
    let device_sql = if device.is_empty() {
        // Still references ?8, so the bound parameter count never varies.
        " AND ?8 = ''"
    } else if has_device_column(pool).await {
        " AND coalesce(device, '') = ?8"
    } else {
        anyhow::bail!(
            "this action is scoped to {device} traffic, but this database records no device \
             class yet (snippet v3 adds it)"
        );
    };

    if matches!(metric, TargetMetric::RetentionD7) {
        return retention_window(pool, project_id, range).await;
    }

    let (path, prefix) = scope
        .and_then(MetricScope::pattern)
        .unwrap_or((String::new(), false));
    let (event_a, event_b) = match metric {
        TargetMetric::ConversionRate { event } | TargetMetric::EventCount { event } => {
            (event.clone(), String::new())
        }
        TargetMetric::FunnelStepRate { from, to } => (from.clone(), to.clone()),
        TargetMetric::AeoVisits => (ANSWER_ENGINE_VISIT_EVENT.to_string(), String::new()),
        _ => (String::new(), String::new()),
    };
    let filter = Filter {
        project_id,
        start: &start,
        end: &end,
        event_a: &event_a,
        event_b: &event_b,
        path: &path,
        prefix,
        // 0 = every session, 1 = landed on the path, 2 = viewed the path.
        mode: match scope {
            Some(s) if s.path.is_some() && s.entry => 1,
            Some(s) if s.path.is_some() => 2,
            _ => 0,
        },
        device: &device,
        device_sql,
        // A funnel step is read over the sessions that fired its first
        // event; every other session metric over sessions with a pageview.
        require_views: !matches!(metric, TargetMetric::FunnelStepRate { .. }),
    };

    let totals = session_totals(pool, &filter).await?;
    let pageviews = match scope {
        // Unscoped pageviews keep their original definition: every human
        // pageview, with or without a session id.
        None => unscoped_pageviews(pool, &filter).await?,
        // Pageviews ON the scoped pages: what a page-level change can move.
        Some(_) if filter.mode == 2 || (filter.mode == 0 && !device.is_empty()) => {
            pageview_rows(pool, &filter).await?
        }
        Some(_) => totals.views,
    };

    let rate = |k: i64, n: i64| if n > 0 { k as f64 / n as f64 } else { 0.0 };
    // Zero sessions gives 0.0 with a zero denominator, which `judge` reads
    // as "no baseline" rather than as a 0% rate. Returning None here instead
    // would force every caller to re-derive that distinction.
    let (value, denominator) = match metric {
        TargetMetric::Pageviews => (pageviews as f64, pageviews as f64),
        TargetMetric::Sessions => (totals.sessions as f64, totals.sessions as f64),
        TargetMetric::AeoVisits | TargetMetric::EventCount { .. } => {
            let n = event_rows(pool, &filter).await?;
            (n as f64, n as f64)
        }
        TargetMetric::BounceRate => (
            rate(totals.bounced, totals.sessions),
            totals.sessions as f64,
        ),
        TargetMetric::ConversionRate { .. } => (
            rate(totals.converted, totals.sessions),
            totals.sessions as f64,
        ),
        // `sessions` here is the sessions that fired the first step.
        TargetMetric::FunnelStepRate { .. } => (
            rate(totals.stepped, totals.sessions),
            totals.sessions as f64,
        ),
        TargetMetric::RetentionD7 => (0.0, 0.0),
    };

    Ok(MetricWindow {
        start,
        end,
        days: range.days(),
        metric: metric.clone(),
        value,
        denominator,
        pageviews,
        sessions: totals.sessions,
    })
}

/// What one window read is filtered by. Every SQL below binds the same eight
/// leading parameters in the same order, so a query can never be handed a
/// value meant for another slot.
struct Filter<'a> {
    project_id: &'a str,
    start: &'a str,
    end: &'a str,
    event_a: &'a str,
    event_b: &'a str,
    path: &'a str,
    prefix: bool,
    mode: i64,
    device: &'a str,
    /// One of three fixed literals chosen in `load_window`.
    device_sql: &'static str,
    require_views: bool,
}

#[derive(Debug, Default)]
struct SessionTotals {
    sessions: i64,
    views: i64,
    bounced: i64,
    converted: i64,
    stepped: i64,
}

/// One pass over the window's sessions. The landing page is the path of the
/// earliest pageview, picked with a sortable "time|id|path" key so it is a
/// plain aggregate (fixed-width julianday and id, so the path starts at 32).
async fn session_totals(pool: &Pool<Sqlite>, f: &Filter<'_>) -> anyhow::Result<SessionTotals> {
    let sql = format!(
        "SELECT count(*),
                coalesce(sum(views), 0),
                coalesce(sum(views = 1), 0),
                coalesce(sum(hit_a), 0),
                coalesce(sum(a_at IS NOT NULL AND b_last IS NOT NULL AND b_last >= a_at), 0)
           FROM (SELECT session_id,
                        sum(kind = 'pageview') AS views,
                        substr(min(CASE WHEN kind = 'pageview'
                                        THEN printf('%017.8f|%012d|', julianday(created_at), id)
                                             || path
                                   END), 32) AS entry_path,
                        coalesce(max(kind = 'pageview'
                                     AND (CASE WHEN ?6 = 1 THEN substr(path, 1, length(?5)) = ?5
                                               ELSE path = ?5 END)), 0) AS touched,
                        coalesce(max(kind = 'event' AND name = ?4), 0) AS hit_a,
                        min(CASE WHEN kind = 'event' AND name = ?4
                                 THEN julianday(created_at) END) AS a_at,
                        max(CASE WHEN kind = 'event' AND name = ?9
                                 THEN julianday(created_at) END) AS b_last
                   FROM analytics_events
                  WHERE project_id = ?1 AND is_bot = 0
                    AND session_id IS NOT NULL AND session_id <> ''
                    AND date(created_at) >= ?2 AND date(created_at) < ?3{}
                  GROUP BY session_id) s
          WHERE (?10 = 0 OR views > 0)
            AND (?10 = 1 OR a_at IS NOT NULL)
            AND (?7 = 0
                 OR (?7 = 1 AND (CASE WHEN ?6 = 1 THEN substr(entry_path, 1, length(?5)) = ?5
                                      ELSE entry_path = ?5 END))
                 OR (?7 = 2 AND touched = 1))",
        f.device_sql
    );
    // `device_sql` is a fixed literal; every value is bound.
    let (sessions, views, bounced, converted, stepped): (i64, i64, i64, i64, i64) =
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(f.project_id)
            .bind(f.start)
            .bind(f.end)
            .bind(f.event_a)
            .bind(f.path)
            .bind(i64::from(f.prefix))
            .bind(f.mode)
            .bind(f.device)
            .bind(f.event_b)
            .bind(i64::from(f.require_views))
            .fetch_one(pool)
            .await?;
    Ok(SessionTotals {
        sessions,
        views,
        bounced,
        converted,
        stepped,
    })
}

async fn unscoped_pageviews(pool: &Pool<Sqlite>, f: &Filter<'_>) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM analytics_events
          WHERE project_id = ?1 AND kind = 'pageview' AND is_bot = 0
            AND date(created_at) >= ?2 AND date(created_at) < ?3",
    )
    .bind(f.project_id)
    .bind(f.start)
    .bind(f.end)
    .fetch_one(pool)
    .await?)
}

/// Pageview rows on the scoped path (any path when the scope names none),
/// on the scoped device.
async fn pageview_rows(pool: &Pool<Sqlite>, f: &Filter<'_>) -> anyhow::Result<i64> {
    let sql = format!(
        "SELECT count(*) FROM analytics_events
          WHERE project_id = ?1 AND kind = 'pageview' AND is_bot = 0
            AND date(created_at) >= ?2 AND date(created_at) < ?3{}
            AND (?7 = 0 OR (CASE WHEN ?6 = 1 THEN substr(path, 1, length(?5)) = ?5
                                 ELSE path = ?5 END))
            AND ?4 = ?4",
        f.device_sql
    );
    Ok(sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
        .bind(f.project_id)
        .bind(f.start)
        .bind(f.end)
        .bind(f.event_a)
        .bind(f.path)
        .bind(i64::from(f.prefix))
        .bind(f.mode)
        .bind(f.device)
        .fetch_one(pool)
        .await?)
}

/// Rows of the named event. An event's own path is where it fired, so a
/// path scope matches that.
async fn event_rows(pool: &Pool<Sqlite>, f: &Filter<'_>) -> anyhow::Result<i64> {
    let sql = format!(
        "SELECT count(*) FROM analytics_events
          WHERE project_id = ?1 AND kind = 'event' AND is_bot = 0 AND name = ?4
            AND date(created_at) >= ?2 AND date(created_at) < ?3{}
            AND (?7 = 0 OR (CASE WHEN ?6 = 1 THEN substr(path, 1, length(?5)) = ?5
                                 ELSE path = ?5 END))",
        f.device_sql
    );
    Ok(sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
        .bind(f.project_id)
        .bind(f.start)
        .bind(f.end)
        .bind(f.event_a)
        .bind(f.path)
        .bind(i64::from(f.prefix))
        .bind(f.mode)
        .bind(f.device)
        .fetch_one(pool)
        .await?)
}

/// Day-7 retention over `[start, end)`: the identified users whose FIRST
/// sighting ever falls in `[start, end − 7)`, and how many of them were seen
/// again on any of the seven days after it. The cohort stops a week short of
/// the window's end so every member's follow-up week lies inside the window
/// — a before-window never reads a single event from after the change.
async fn retention_window(
    pool: &Pool<Sqlite>,
    project_id: &str,
    range: DateRange,
) -> anyhow::Result<MetricWindow> {
    let (start, end) = (iso(range.start), iso(range.end));
    let cohort_end = iso(range.end - Duration::days(7));
    let (cohort, returned): (i64, i64) = sqlx::query_as(
        "WITH days AS (
             SELECT CAST(json_extract(properties, '$.user_id') AS TEXT) AS uid,
                    date(created_at) AS d
               FROM analytics_events
              WHERE project_id = ?1 AND is_bot = 0
                AND json_extract(properties, '$.user_id') IS NOT NULL
                AND date(created_at) < ?3
              GROUP BY uid, d),
         firsts AS (SELECT uid, min(d) AS first_d FROM days GROUP BY uid)
         SELECT count(*),
                coalesce(sum(EXISTS (SELECT 1 FROM days x
                                      WHERE x.uid = f.uid AND x.d > f.first_d
                                        AND x.d <= date(f.first_d, '+7 days'))), 0)
           FROM firsts f
          WHERE f.first_d >= ?2 AND f.first_d < ?4",
    )
    .bind(project_id)
    .bind(&start)
    .bind(&end)
    .bind(&cohort_end)
    .fetch_one(pool)
    .await?;
    let value = if cohort > 0 {
        returned as f64 / cohort as f64
    } else {
        0.0
    };
    Ok(MetricWindow {
        start,
        end,
        days: range.days(),
        metric: TargetMetric::RetentionD7,
        value,
        denominator: cohort as f64,
        pageviews: 0,
        sessions: 0,
    })
}

/// Does `analytics_events` carry the device class (snippet v3, phase 5)?
/// Checked, never assumed: a query naming a missing column fails outright.
pub async fn has_device_column(pool: &Pool<Sqlite>) -> bool {
    sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM pragma_table_info('analytics_events') WHERE name = 'device'",
    )
    .fetch_one(pool)
    .await
    .map(|n| n > 0)
    .unwrap_or(false)
}

/// Why this metric and scope cannot be read on this project at all, or
/// `None` when they can. Said before a baseline is frozen and again before
/// each verdict, so an unreadable target ends "not measurable" with its reason
/// rather than as a verdict computed from zeros.
pub async fn unmeasurable_reason(
    pool: &Pool<Sqlite>,
    project_id: &str,
    metric: &TargetMetric,
    scope: Option<&MetricScope>,
) -> anyhow::Result<Option<String>> {
    if let Some(device) = scope.and_then(|s| s.device.as_deref()) {
        if !has_device_column(pool).await {
            return Ok(Some(format!(
                "it is scoped to {device} traffic and nothing here records a device class yet \
                 (snippet v3 adds it)"
            )));
        }
    }
    if matches!(metric, TargetMetric::RetentionD7) {
        let identified: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM analytics_events
              WHERE project_id = ?1 AND is_bot = 0
                AND json_extract(properties, '$.user_id') IS NOT NULL",
        )
        .bind(project_id)
        .fetch_one(pool)
        .await?;
        if identified == 0 {
            return Ok(Some(
                "day-7 retention is read from identified users (a user_id on events), and this \
                 site has never sent one"
                    .to_string(),
            ));
        }
    }
    Ok(None)
}

/// How one needed event is arriving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventArrival {
    pub event: String,
    /// Human firings on or after `since`.
    pub count: i64,
    /// The first of them, as stored.
    pub first_seen: Option<String>,
}

/// Human firings of each event on or after `since` (a UTC day).
pub async fn event_arrivals(
    pool: &Pool<Sqlite>,
    project_id: &str,
    events: &[String],
    since: NaiveDate,
) -> anyhow::Result<Vec<EventArrival>> {
    let since = iso(since);
    let mut out = Vec::with_capacity(events.len());
    for event in events {
        let (count, first_seen): (i64, Option<String>) = sqlx::query_as(
            "SELECT count(*), min(created_at) FROM analytics_events
              WHERE project_id = ?1 AND kind = 'event' AND is_bot = 0 AND name = ?2
                AND date(created_at) >= ?3",
        )
        .bind(project_id)
        .bind(event)
        .bind(&since)
        .fetch_one(pool)
        .await?;
        out.push(EventArrival {
            event: event.clone(),
            count,
            first_seen,
        });
    }
    Ok(out)
}

/// Human firings of `event` inside `range`.
pub async fn event_count_between(
    pool: &Pool<Sqlite>,
    project_id: &str,
    event: &str,
    range: DateRange,
) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM analytics_events
          WHERE project_id = ?1 AND kind = 'event' AND is_bot = 0 AND name = ?2
            AND date(created_at) >= ?3 AND date(created_at) < ?4",
    )
    .bind(project_id)
    .bind(event)
    .bind(iso(range.start))
    .bind(iso(range.end))
    .fetch_one(pool)
    .await?)
}

/// Whole-week totals of `metric` for the `weeks` weeks immediately before
/// `end`, oldest first.
///
/// Zero-filled by construction: a week with no traffic contributes a `0.0`, not
/// an absent entry. `AnalyticsSummary.daily` omits empty days (app_views.rs:74)
/// and summing that series into weeks would silently drop the quiet ones —
/// which is exactly where an intermittent project's variance lives. Dropping
/// them makes the project look far steadier than it is, and a too-small
/// variance estimate manufactures verdicts.
///
/// A rate is read week by week too, so its history is a series of weekly
/// rates. Day-7 retention has no one-week reading (its cohort needs a week of
/// follow-up inside the window), so its history is empty and its power check
/// falls back to the proportion floor alone.
pub async fn weekly_history(
    pool: &Pool<Sqlite>,
    project_id: &str,
    metric: &TargetMetric,
    scope: Option<&MetricScope>,
    end: NaiveDate,
    weeks: u32,
) -> anyhow::Result<Vec<f64>> {
    if matches!(metric, TargetMetric::RetentionD7) {
        return Ok(Vec::new());
    }
    // Weeks that predate the project's first recorded event are NOT zeros — they
    // are absence of data, and the difference matters enormously here.
    //
    // Pushing them unconditionally zero-padded every history to exactly `weeks`
    // entries. Three things followed (adversarial review, 2026-08-14):
    // MIN_HISTORY_WEEKS could never fire because the slice was always full;
    // `weeks_observed` always reported 12 no matter how long the project had
    // existed; and the fabricated zeros inflated the standard deviation, so a
    // steady 1000-views/week project five weeks post-install got a 143%
    // detection threshold instead of 14% — locking it out of verdicts and
    // telling it a reason that was untrue.
    //
    // A verdict that states numbers it does not rest on is the failure this
    // whole module exists to prevent, so the history now reports only weeks the
    // project was actually being measured.
    let first_event = earliest_event_date(pool, project_id)
        .await?
        .and_then(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok());

    let mut out = Vec::with_capacity(weeks as usize);
    for i in (1..=i64::from(weeks)).rev() {
        let range = DateRange {
            start: end - Duration::days(i * 7),
            end: end - Duration::days((i - 1) * 7),
        };
        // Skip a week that ended before the project produced any events at all.
        if let Some(first) = first_event {
            if range.end <= first {
                continue;
            }
        }
        out.push(
            load_window(pool, project_id, metric, scope, range)
                .await?
                .value,
        );
    }
    Ok(out)
}

/// Earliest event date recorded for the project, `YYYY-MM-DD`.
///
/// A `before` window that starts before this is not a measurement of a quiet
/// period — it is a measurement of a period the database never saw, either
/// because the relay was not installed yet or because the 400-day prune
/// (analytics_drain.rs:38) removed it. The two are indistinguishable from the
/// counts alone, so the caller must refuse rather than compare.
pub async fn earliest_event_date(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar::<_, Option<String>>(
        "SELECT min(date(created_at)) FROM analytics_events WHERE project_id = ?1",
    )
    .bind(project_id)
    .fetch_one(pool)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn only_measurable_metrics_are_pre_registerable() {
        assert_eq!(TargetMetric::parse("sessions"), Ok(TargetMetric::Sessions));
        assert_eq!(
            TargetMetric::parse("Bounce_Rate"),
            Ok(TargetMetric::BounceRate)
        );
        // The three the survey ruled uninterpretable must not sneak through.
        for bad in [
            "device_signatures",
            "bots_excluded",
            "days_with_traffic",
            "",
        ] {
            let err = TargetMetric::parse(bad).unwrap_err();
            assert!(err.contains("not a measurable target"), "{bad}: {err}");
            assert!(
                err.contains("pageviews"),
                "{bad}: {err} must name the choices"
            );
        }
    }

    /// Both sides must be the same length and a whole number of weeks, or the
    /// day-of-week composition differs and the calendar shows up as an effect.
    #[test]
    fn windows_are_equal_length_whole_weeks_and_skip_the_verify_day() {
        let pivot = pivot_date(at("2026-08-11T14:30:00Z"));
        assert_eq!(pivot, date("2026-08-12"));

        for days in WINDOW_DAYS {
            let (before, after) = windows_for(pivot, days);
            assert_eq!(before.days(), days, "{days}d before");
            assert_eq!(after.days(), days, "{days}d after");
            assert_eq!(days % 7, 0, "{days} is not whole weeks");
            // The verification day (2026-08-11) is in neither window: it is
            // half pre-change traffic and half post-change.
            assert_eq!(before.end, date("2026-08-11"));
            assert_eq!(after.start, date("2026-08-12"));
        }
    }

    #[test]
    fn a_window_is_not_judged_until_its_last_day_is_over() {
        let pivot = date("2026-08-12");
        assert!(!window_is_complete(pivot, 7, at("2026-08-18T23:59:00Z")));
        assert!(window_is_complete(pivot, 7, at("2026-08-19T00:01:00Z")));
        assert!(!window_is_complete(pivot, 28, at("2026-09-08T00:00:00Z")));
        assert!(window_is_complete(pivot, 28, at("2026-09-09T00:00:00Z")));
    }

    /// Pins the single definition both crates now share. Before this const
    /// existed the goose-server summary carried its own inline closure, so a
    /// path could be "content" to the brief and not to the segment it was
    /// pooled against.
    #[test]
    fn is_content_path_matches_what_the_summary_calls_content() {
        for content in [
            "/blog/x",
            "/guides/y",
            "/article/z",
            "/posts/1",
            "/BLOG/Caps",
        ] {
            assert!(is_content_path(content), "{content} should be content");
        }
        for not_content in ["/", "/pricing", "/app/dashboard", "/about"] {
            assert!(
                !is_content_path(not_content),
                "{not_content} should not be content"
            );
        }
    }

    #[test]
    fn direction_reads_the_sign_not_the_size() {
        assert!(TargetDir::Up.agrees_with(0.1));
        assert!(!TargetDir::Up.agrees_with(-0.1));
        assert!(TargetDir::Down.agrees_with(-40.0));
        // A flat delta agrees with neither claim.
        assert!(!TargetDir::Up.agrees_with(0.0));
        assert!(!TargetDir::Down.agrees_with(0.0));
    }

    // ── Phase 4: the wider metric set and scopes ────────────────────────────

    /// Every value already stored must parse unchanged, and every new value
    /// must survive the trip through `target_metric` and through JSON.
    #[test]
    fn old_metric_strings_still_parse() {
        for (raw, metric) in [
            ("pageviews", TargetMetric::Pageviews),
            ("sessions", TargetMetric::Sessions),
            ("aeo_visits", TargetMetric::AeoVisits),
            ("bounce_rate", TargetMetric::BounceRate),
        ] {
            assert_eq!(TargetMetric::parse(raw), Ok(metric.clone()));
            assert_eq!(metric.canonical(), raw, "the stored spelling must not move");
            let json = serde_json::to_string(&metric).unwrap();
            assert_eq!(json, format!("\"{raw}\""));
        }
        // A baseline frozen before phase 4 still decodes.
        let old: MetricWindow = serde_json::from_str(
            r#"{"start":"2026-08-04","end":"2026-08-11","days":7,"metric":"bounce_rate",
                "value":0.7,"denominator":120.0,"pageviews":300,"sessions":120}"#,
        )
        .unwrap();
        assert_eq!(old.metric, TargetMetric::BounceRate);
    }

    #[test]
    fn new_metric_strings_round_trip() {
        for metric in [
            TargetMetric::ConversionRate {
                event: "signup_complete".into(),
            },
            TargetMetric::FunnelStepRate {
                from: "checkout_started".into(),
                to: "order_completed".into(),
            },
            TargetMetric::RetentionD7,
            TargetMetric::EventCount {
                event: "cta_clicked".into(),
            },
        ] {
            let text = metric.canonical();
            assert_eq!(TargetMetric::parse(&text), Ok(metric.clone()), "{text}");
            let json = serde_json::to_string(&metric).unwrap();
            let back: TargetMetric = serde_json::from_str(&json).unwrap();
            assert_eq!(back, metric, "{json}");
        }
        assert_eq!(
            TargetMetric::parse("conversion_rate:signup_complete")
                .unwrap()
                .canonical(),
            "conversion_rate:signup_complete"
        );
        // The metric half is case-insensitive; the event is the site's own.
        assert_eq!(
            TargetMetric::parse("Conversion_Rate:SignupDone"),
            Ok(TargetMetric::ConversionRate {
                event: "SignupDone".into()
            })
        );
        assert!(TargetMetric::RetentionD7.is_ratio());
        assert!(!TargetMetric::EventCount { event: "x".into() }.is_ratio());
    }

    #[test]
    fn a_metric_that_needs_an_event_refuses_one_it_cannot_read() {
        assert!(TargetMetric::parse("conversion_rate")
            .unwrap_err()
            .contains("conversion_rate:<event>"));
        assert!(TargetMetric::parse("conversion_rate:has space").is_err());
        assert!(TargetMetric::parse("funnel_step_rate:only_one").is_err());
        assert!(TargetMetric::parse("funnel_step_rate:a>a").is_err());
        assert!(serde_json::from_str::<TargetMetric>("\"device_signatures\"").is_err());
    }

    #[test]
    fn scopes_parse_from_the_structured_form_and_from_sentences() {
        let blog = MetricScope::parse("entry:/blog/*").unwrap();
        assert_eq!(blog.path.as_deref(), Some("/blog/*"));
        assert!(blog.entry);
        let signup = MetricScope::parse("page:/signup|device:mobile").unwrap();
        assert_eq!(signup.path.as_deref(), Some("/signup"));
        assert!(!signup.entry);
        assert_eq!(signup.device.as_deref(), Some("mobile"));

        let loose = MetricScope::parse("entry pages under /blog/").unwrap();
        assert_eq!(loose.path.as_deref(), Some("/blog/*"));
        assert!(loose.entry);
        let mobile = MetricScope::parse("mobile visitors to /pricing.").unwrap();
        assert_eq!(mobile.path.as_deref(), Some("/pricing"));
        assert_eq!(mobile.device.as_deref(), Some("mobile"));

        assert!(MetricScope::parse("").is_none());
        assert!(MetricScope::parse("the whole site").is_none());
        assert_eq!(blog.label(), "sessions landing on /blog/*");
    }

    #[test]
    fn disjoint_scopes_do_not_overlap() {
        let blog = MetricScope::parse("entry:/blog/*");
        let signup = MetricScope::parse("page:/signup");
        let post = MetricScope::parse("page:/blog/how-to");
        let mobile_signup = MetricScope::parse("page:/signup|device:mobile");
        let desktop_signup = MetricScope::parse("page:/signup|device:desktop");

        assert!(!MetricScope::overlaps(blog.as_ref(), signup.as_ref()));
        assert!(MetricScope::overlaps(blog.as_ref(), post.as_ref()));
        assert!(MetricScope::overlaps(post.as_ref(), blog.as_ref()));
        assert!(!MetricScope::overlaps(
            mobile_signup.as_ref(),
            desktop_signup.as_ref()
        ));
        assert!(MetricScope::overlaps(
            signup.as_ref(),
            mobile_signup.as_ref()
        ));
        // Site-wide reaches everything.
        assert!(MetricScope::overlaps(None, signup.as_ref()));
        assert!(MetricScope::overlaps(blog.as_ref(), None));
    }

    async fn pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::session::spectral_schema::apply_analytics_events_schema(&pool)
            .await
            .unwrap();
        pool
    }

    /// (kind, path, name, session, created_at, properties)
    type Row<'a> = (
        &'a str,
        &'a str,
        Option<&'a str>,
        &'a str,
        &'a str,
        Option<&'a str>,
    );

    async fn insert(pool: &Pool<Sqlite>, rows: &[Row<'_>]) {
        for (kind, path, name, session, at, props) in rows {
            sqlx::query(
                "INSERT INTO analytics_events
                    (project_id, kind, path, name, visitor_hash, session_id, is_bot,
                     created_at, properties)
                 VALUES ('p1', ?1, ?2, ?3, ?4, ?4, 0, ?5, ?6)",
            )
            .bind(*kind)
            .bind(*path)
            .bind(*name)
            .bind(*session)
            .bind(*at)
            .bind(*props)
            .execute(pool)
            .await
            .unwrap();
        }
    }

    fn week() -> DateRange {
        DateRange {
            start: date("2026-08-01"),
            end: date("2026-08-08"),
        }
    }

    #[tokio::test]
    async fn conversion_rate_reads_sessions_reaching_the_event() {
        let pool = pool().await;
        insert(
            &pool,
            &[
                ("pageview", "/", None, "s1", "2026-08-02T10:00:00Z", None),
                (
                    "event",
                    "/signup",
                    Some("signup_complete"),
                    "s1",
                    "2026-08-02T10:05:00Z",
                    None,
                ),
                // Fired twice in one session: still one converted session.
                (
                    "event",
                    "/signup",
                    Some("signup_complete"),
                    "s1",
                    "2026-08-02T10:06:00Z",
                    None,
                ),
                ("pageview", "/", None, "s2", "2026-08-03T10:00:00Z", None),
                (
                    "pageview",
                    "/pricing",
                    None,
                    "s3",
                    "2026-08-04T10:00:00+00:00",
                    None,
                ),
                ("pageview", "/", None, "s4", "2026-08-05T10:00:00Z", None),
                // Outside the window.
                ("pageview", "/", None, "s5", "2026-08-09T10:00:00Z", None),
                (
                    "event",
                    "/",
                    Some("signup_complete"),
                    "s5",
                    "2026-08-09T10:01:00Z",
                    None,
                ),
            ],
        )
        .await;
        let metric = TargetMetric::parse("conversion_rate:signup_complete").unwrap();
        let w = load_window(&pool, "p1", &metric, None, week())
            .await
            .unwrap();
        assert_eq!(w.denominator, 4.0, "four sessions with a pageview");
        assert!((w.value - 0.25).abs() < 1e-9, "{w:?}");
        assert_eq!(w.metric, metric);

        let count = TargetMetric::parse("event_count:signup_complete").unwrap();
        let c = load_window(&pool, "p1", &count, None, week())
            .await
            .unwrap();
        assert_eq!(c.value, 2.0, "every human firing in the window");
    }

    #[tokio::test]
    async fn scoped_bounce_reads_only_matching_entry_sessions() {
        let pool = pool().await;
        insert(
            &pool,
            &[
                // Lands on the blog and bounces.
                (
                    "pageview",
                    "/blog/a",
                    None,
                    "b1",
                    "2026-08-02T10:00:00Z",
                    None,
                ),
                // Lands on the blog, goes on.
                (
                    "pageview",
                    "/blog/b",
                    None,
                    "b2",
                    "2026-08-02T11:00:00Z",
                    None,
                ),
                (
                    "pageview",
                    "/pricing",
                    None,
                    "b2",
                    "2026-08-02T11:01:00Z",
                    None,
                ),
                // Lands on / and bounces: outside the scope.
                ("pageview", "/", None, "h1", "2026-08-03T10:00:00Z", None),
                // Lands on /, visits the blog later: not an entry to it.
                ("pageview", "/", None, "h2", "2026-08-03T11:00:00Z", None),
                (
                    "pageview",
                    "/blog/a",
                    None,
                    "h2",
                    "2026-08-03T11:02:00Z",
                    None,
                ),
            ],
        )
        .await;
        let scope = MetricScope::parse("entry:/blog/*");
        let w = load_window(
            &pool,
            "p1",
            &TargetMetric::BounceRate,
            scope.as_ref(),
            week(),
        )
        .await
        .unwrap();
        assert_eq!(w.denominator, 2.0, "{w:?}");
        assert!((w.value - 0.5).abs() < 1e-9, "{w:?}");

        // Viewing rather than landing takes in h2 as well.
        let page = MetricScope::parse("page:/blog/*");
        let s = load_window(&pool, "p1", &TargetMetric::Sessions, page.as_ref(), week())
            .await
            .unwrap();
        assert_eq!(s.value, 3.0);
        let pv = load_window(&pool, "p1", &TargetMetric::Pageviews, page.as_ref(), week())
            .await
            .unwrap();
        assert_eq!(pv.value, 3.0, "pageviews ON the blog pages");

        let site = load_window(&pool, "p1", &TargetMetric::BounceRate, None, week())
            .await
            .unwrap();
        assert_eq!(site.denominator, 4.0);
        assert!((site.value - 0.5).abs() < 1e-9);
    }

    #[tokio::test]
    async fn the_funnel_step_counts_only_the_second_step_after_the_first() {
        let pool = pool().await;
        insert(
            &pool,
            &[
                (
                    "event",
                    "/c",
                    Some("checkout_started"),
                    "f1",
                    "2026-08-02T10:00:00Z",
                    None,
                ),
                (
                    "event",
                    "/c",
                    Some("order_completed"),
                    "f1",
                    "2026-08-02T10:05:00Z",
                    None,
                ),
                (
                    "event",
                    "/c",
                    Some("checkout_started"),
                    "f2",
                    "2026-08-02T11:00:00Z",
                    None,
                ),
                // Completed BEFORE starting: not this step.
                (
                    "event",
                    "/c",
                    Some("order_completed"),
                    "f3",
                    "2026-08-02T09:00:00Z",
                    None,
                ),
                (
                    "event",
                    "/c",
                    Some("checkout_started"),
                    "f3",
                    "2026-08-02T09:30:00Z",
                    None,
                ),
                // Never started: not in the denominator.
                (
                    "event",
                    "/c",
                    Some("order_completed"),
                    "f4",
                    "2026-08-02T12:00:00Z",
                    None,
                ),
            ],
        )
        .await;
        let metric =
            TargetMetric::parse("funnel_step_rate:checkout_started>order_completed").unwrap();
        let w = load_window(&pool, "p1", &metric, None, week())
            .await
            .unwrap();
        assert_eq!(w.denominator, 3.0, "{w:?}");
        assert!((w.value - 1.0 / 3.0).abs() < 1e-9, "{w:?}");
    }

    #[tokio::test]
    async fn retention_reads_identified_users_and_refuses_without_them() {
        let pool = pool().await;
        assert!(
            unmeasurable_reason(&pool, "p1", &TargetMetric::RetentionD7, None)
                .await
                .unwrap()
                .unwrap()
                .contains("user_id")
        );

        let u = |id: &str| format!(r#"{{"user_id":"{id}"}}"#);
        let (a, b, c, old) = (u("a"), u("b"), u("c"), u("old"));
        insert(
            &pool,
            &[
                // Seen before the window: not new, not in the cohort.
                (
                    "event",
                    "/",
                    Some("x"),
                    "o1",
                    "2026-07-20T10:00:00Z",
                    Some(old.as_str()),
                ),
                (
                    "event",
                    "/",
                    Some("x"),
                    "o2",
                    "2026-08-02T10:00:00Z",
                    Some(old.as_str()),
                ),
                // New on the 2nd, back on the 5th: retained.
                (
                    "event",
                    "/",
                    Some("x"),
                    "a1",
                    "2026-08-02T10:00:00Z",
                    Some(a.as_str()),
                ),
                (
                    "event",
                    "/",
                    Some("x"),
                    "a2",
                    "2026-08-05T10:00:00Z",
                    Some(a.as_str()),
                ),
                // New on the 3rd, only seen that day.
                (
                    "event",
                    "/",
                    Some("x"),
                    "b1",
                    "2026-08-03T10:00:00Z",
                    Some(b.as_str()),
                ),
                (
                    "event",
                    "/",
                    Some("x"),
                    "b2",
                    "2026-08-03T18:00:00Z",
                    Some(b.as_str()),
                ),
                // New on the 10th: inside the window's last week, so outside
                // the cohort — its follow-up would run past the window.
                (
                    "event",
                    "/",
                    Some("x"),
                    "c1",
                    "2026-08-10T10:00:00Z",
                    Some(c.as_str()),
                ),
                // Anonymous traffic never counts.
                ("pageview", "/", None, "anon", "2026-08-02T10:00:00Z", None),
            ],
        )
        .await;
        assert!(
            unmeasurable_reason(&pool, "p1", &TargetMetric::RetentionD7, None)
                .await
                .unwrap()
                .is_none()
        );
        let fortnight = DateRange {
            start: date("2026-08-01"),
            end: date("2026-08-15"),
        };
        let w = load_window(&pool, "p1", &TargetMetric::RetentionD7, None, fortnight)
            .await
            .unwrap();
        assert_eq!(w.denominator, 2.0, "{w:?}");
        assert!((w.value - 0.5).abs() < 1e-9, "{w:?}");
        assert_eq!(TargetMetric::RetentionD7.min_window_days(), 14);
    }

    #[tokio::test]
    async fn a_device_scope_is_refused_without_the_column_and_applied_with_it() {
        let pool = pool().await;
        insert(
            &pool,
            &[
                ("pageview", "/", None, "m1", "2026-08-02T10:00:00Z", None),
                ("pageview", "/", None, "d1", "2026-08-02T11:00:00Z", None),
            ],
        )
        .await;
        // The schema now adds `device` (snippet v3); drop it to stand for a
        // database that schema has not reached yet.
        sqlx::query("ALTER TABLE analytics_events DROP COLUMN device")
            .execute(&pool)
            .await
            .unwrap();
        let mobile = MetricScope::parse("device:mobile");
        // No silent fallback to the whole site.
        assert!(load_window(
            &pool,
            "p1",
            &TargetMetric::Sessions,
            mobile.as_ref(),
            week()
        )
        .await
        .is_err());
        assert!(
            unmeasurable_reason(&pool, "p1", &TargetMetric::Sessions, mobile.as_ref())
                .await
                .unwrap()
                .unwrap()
                .contains("device")
        );

        // Once the column exists (snippet v3), the scope applies.
        sqlx::query("ALTER TABLE analytics_events ADD COLUMN device TEXT")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE analytics_events SET device = 'mobile' WHERE session_id = 'm1'")
            .execute(&pool)
            .await
            .unwrap();
        let w = load_window(
            &pool,
            "p1",
            &TargetMetric::Sessions,
            mobile.as_ref(),
            week(),
        )
        .await
        .unwrap();
        assert_eq!(w.value, 1.0);
        let pv = load_window(
            &pool,
            "p1",
            &TargetMetric::Pageviews,
            mobile.as_ref(),
            week(),
        )
        .await
        .unwrap();
        assert_eq!(pv.value, 1.0);
    }

    #[tokio::test]
    async fn arrivals_count_human_firings_since_a_day() {
        let pool = pool().await;
        insert(
            &pool,
            &[
                (
                    "event",
                    "/",
                    Some("signup_complete"),
                    "s1",
                    "2026-08-01T10:00:00Z",
                    None,
                ),
                (
                    "event",
                    "/",
                    Some("signup_complete"),
                    "s2",
                    "2026-08-05T10:00:00Z",
                    None,
                ),
            ],
        )
        .await;
        let got = event_arrivals(
            &pool,
            "p1",
            &["signup_complete".to_string(), "never_sent".to_string()],
            date("2026-08-03"),
        )
        .await
        .unwrap();
        assert_eq!(got[0].count, 1);
        assert_eq!(got[0].first_seen.as_deref(), Some("2026-08-05T10:00:00Z"));
        assert_eq!(got[1].count, 0);
        assert!(got[1].first_seen.is_none());
    }
}
