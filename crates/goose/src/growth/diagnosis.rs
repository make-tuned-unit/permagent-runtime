//! The deterministic diagnosis: where the site is losing people, and which
//! bucket is the bottleneck — before any model is asked anything.
//!
//! Investigation §7.2 Stage A, organised by the evidence playbook's Part A tree
//! (`docs/research/GROW_EVIDENCE_PLAYBOOK_2026-11-09.md`): the measurement gate
//! runs first (A.2), the bottleneck rules apply in order (A.3), the conversion
//! rate is compared only with a band whose definition matches (A.4), segment
//! gaps need non-overlapping intervals (A.5), and opportunity is sized by
//! funnel math in absolute numbers, never by the worst-looking rate (A.6).
//!
//! The model used to see a traffic summary and was asked "where do users drop
//! off, why is conversion X" with nothing in front of it that could answer.
//! This computes the answer's evidence, gives every finding a stable `D-*` key
//! the generator must cite, and says plainly what cannot be measured yet.
//!
//! Every function is pure. The SQL that fills [`DiagnosisInput`] lives in the
//! daemon (`growth_diagnosis.rs`); everything here is unit-tested on fixtures.

use super::goal::{is_machine_event, GoalKind, FAILURE_WORDS};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The window, in days. Twenty-eight rather than thirty so every weekday
/// appears exactly four times in each period (playbook A.0.6).
pub const WINDOW_DAYS: i64 = 28;

// ── Thresholds ──────────────────────────────────────────────────────────────
// Each one is the playbook's. Where it marks a threshold as a heuristic, the
// play it belongs to is named: changing one changes what every site is told.

/// Below this many human sessions in 28 days nothing quantitative is
/// learnable (A.2 G4; A.3 R1). Derived: at 200 sessions a 5% rate has a Wilson
/// interval wider than about ±60% relative.
pub const MIN_SESSIONS: i64 = 200;
/// Fewer goal conversions than this is too few to learn from (A.3 R1).
pub const MIN_CONVERSIONS: i64 = 10;
/// Enough sessions to estimate a 20–50% step rate to about ±5pp (A.3
/// `traffic_ok`). Heuristic.
pub const TRAFFIC_OK: i64 = 1000;
/// Bot share above which traffic and bounce are not trustworthy (A.2 G2).
/// Heuristic, grade D — MEAS-BOT-FILTER.
pub const BOT_SHARE_MAX: f64 = 0.30;
/// A day with more than this multiple of the median day's human traffic and
/// no campaign behind it is a bot burst (A.2 G2). Heuristic — MEAS-BOT-FILTER.
pub const SPIKE_MULTIPLE: f64 = 3.0;
/// "Direct" above this share means attribution is degraded, not loyalty
/// (A.2 G6). Heuristic — MEAS-ATTRIBUTION-HYGIENE.
pub const DIRECT_SHARE_MAX: f64 = 0.40;
/// No event for this long means collection may be dead (A.2 G1). Heuristic —
/// MEAS-COLLECTION-HEALTH.
pub const COLLECTION_STALE_HOURS: f64 = 72.0;
/// A segment gap is reported only for a segment holding at least this share
/// of the comparison's entrants (A.5 a).
pub const MIN_SEGMENT_SHARE: f64 = 0.20;
/// …and at least this many entrants (A.5 a).
pub const MIN_SEGMENT_ENTRANTS: i64 = 30;
/// One step losing at least this share of all funnel loss is a concentrated
/// leak (A.3 R4).
pub const LEAK_CONCENTRATION: f64 = 0.5;
/// A finding reaching less than this share of sessions is a minor tweak
/// (investigation §7.3). Heuristic.
pub const MATERIAL_REACH: f64 = 0.05;
/// Users per cohort before a retention curve is read at all (A.3
/// `retention_flattening`: "requires ≥200–400 users per cohort").
pub const RETENTION_MIN_COHORT: i64 = 200;
/// A failure event needs at least this many occurrences to be reported.
/// Heuristic (investigation §7.2.5).
pub const FAILURE_MIN_COUNT: i64 = 3;
/// …and a failure rate whose Wilson lower bound is at least this. Heuristic
/// (investigation §7.2.5).
pub const FAILURE_RATE_FLOOR: f64 = 0.05;
/// How many entry pages, sources and funnels a diagnosis carries.
pub const MAX_ENTRY_FINDINGS: usize = 5;
pub const MAX_FUNNELS: usize = 3;

// ── Snippet v3 signals ──────────────────────────────────────────────────────

/// Core Web Vitals thresholds at the 75th percentile, (good up to, poor
/// above): web.dev, unchanged 2024–2026 (playbook PERF section,
/// `SRC-WEBDEV-VITALS`).
pub const LCP_MS: (f64, f64) = (2500.0, 4000.0);
pub const INP_MS: (f64, f64) = (200.0, 500.0);
pub const CLS: (f64, f64) = (0.1, 0.25);
/// Page loads before a page's p75 is read at all. The PERF plays ask for
/// ≥100; 30 matches the segment floor, and every finding says whether its
/// interval clears the threshold. Heuristic.
pub const MIN_VITALS_LOADS: i64 = 30;
/// A page visit with less active time than this is not engaged: GA4's
/// engaged-session bar, and where exits concentrate (NN/g, `SRC-LIU-DWELL-2010`).
pub const ENGAGED_MS: f64 = 10_000.0;
/// Visits before a page's engagement is read.
pub const MIN_ENGAGEMENT_VISITS: i64 = 30;
/// A median scroll depth under this means most visitors never see the lower
/// half of the page (UX-SCANNABLE-CONTENT trigger).
pub const LOW_SCROLL_PCT: f64 = 50.0;
/// Key pages whose engagement is read: the most-visited.
pub const ENGAGEMENT_KEY_PAGES: usize = 5;
/// JS errors on a page are reported from this many affected sessions and
/// this share of the page's sessions. Heuristic (UX-JS-ERRORS-FUNNEL).
pub const MIN_ERROR_SESSIONS: i64 = 5;
pub const ERROR_SESSION_SHARE: f64 = 0.02;
/// A rage/dead-click hot spot: an element hit in ≥10 sessions and ≥2% of the
/// sessions viewing its page (UX-FRUSTRATION-SIGNALS trigger).
pub const FRUSTRATION_MIN_SESSIONS: i64 = 10;
pub const FRUSTRATION_SHARE: f64 = 0.02;
/// How many page-level findings each v3 signal contributes.
pub const MAX_TELEMETRY_FINDINGS: usize = 3;

/// Two-sided 95% normal quantile.
const Z: f64 = 1.959_964;
/// α = .05 two-sided plus power .8: the MDE table's basis
/// (MEAS-SMALL-SAMPLE-RULES, "two-proportion z, α=.05 two-sided, power .8").
const Z_POWER: f64 = 1.959_964 + 0.841_621;
/// Over-dispersion allowance on a count, the same one `power.rs` measures
/// verdicts with, so the floor shown here and the bar a verdict must clear
/// agree.
const COUNT_OVERDISPERSION: f64 = 1.5;

// ── Buckets ─────────────────────────────────────────────────────────────────

/// The playbook's Part A buckets. The owner's decision (§12.1): Review says
/// which one is the bottleneck.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    Traffic,
    Conversion,
    Retention,
    Measurement,
}

impl Bucket {
    pub const ALL: [Bucket; 4] = [
        Bucket::Traffic,
        Bucket::Conversion,
        Bucket::Retention,
        Bucket::Measurement,
    ];

    /// Read a bucket the way a model or the UI might spell it.
    pub fn parse(raw: &str) -> Option<Bucket> {
        let low = raw.trim().to_ascii_lowercase();
        match low.as_str() {
            "traffic" | "acquisition" => Some(Bucket::Traffic),
            "conversion"
            | "activation"
            | "activation/conversion"
            | "activation_conversion"
            | "activation / conversion" => Some(Bucket::Conversion),
            "retention" | "stickiness" => Some(Bucket::Retention),
            "measurement" => Some(Bucket::Measurement),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Bucket::Traffic => "traffic",
            Bucket::Conversion => "conversion",
            Bucket::Retention => "retention",
            Bucket::Measurement => "measurement",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Bucket::Traffic => "Traffic",
            Bucket::Conversion => "Activation / conversion",
            Bucket::Retention => "Retention",
            Bucket::Measurement => "Measurement",
        }
    }
}

// ── Inputs ──────────────────────────────────────────────────────────────────

/// One period's site totals. `bounced` is single-pageview sessions — the same
/// definition the measured `bounce_rate` target uses, so a diagnosis and a
/// later verdict cannot disagree about what bounce means.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PeriodTotals {
    pub sessions: i64,
    pub pageviews: i64,
    pub bounced: i64,
    /// Sessions that fired the goal event. Zero without a goal.
    pub converted: i64,
}

/// One segment of sessions — a traffic source, a country, a device class.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SegmentRow {
    pub key: String,
    pub sessions: i64,
    pub bounced: i64,
    pub converted: i64,
}

/// One landing page, both periods.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EntryRow {
    pub path: String,
    pub entries: i64,
    pub bounced: i64,
    pub converted: i64,
    pub prior_entries: i64,
    pub prior_bounced: i64,
}

/// One custom event's volume in the current window.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EventRow {
    pub name: String,
    /// Distinct sessions that fired it.
    pub sessions: i64,
    /// Firings.
    pub count: i64,
}

/// One computed funnel step (from `analytics_funnel::compute`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FunnelStepRow {
    pub label: String,
    /// Sessions reaching this step having passed every earlier one in order.
    pub sessions: i64,
    pub median_seconds_from_prev: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FunnelRow {
    pub name: String,
    pub steps: Vec<FunnelStepRow>,
}

/// One identified user's activity, by week index from the start of the prior
/// period (0..=7 for the 56 days the diagnosis reads).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserActivity {
    /// The week the user was FIRST seen, ever. Negative when that predates the
    /// prior period — such a user is not a new cohort member.
    pub first_week: i64,
    pub active_weeks: BTreeSet<i64>,
}

/// A weekly signup cohort.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CohortRow {
    pub week: i64,
    pub size: i64,
    /// `retained[k-1]`: members active again `k` weeks after their first.
    /// Only weeks that have fully happened are listed.
    pub retained: Vec<i64>,
}

/// The goal the diagnosis measures conversion against.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoalRef {
    pub event: String,
    pub source: String,
    pub confidence: String,
    pub kind: GoalKind,
}

/// Web-vitals samples, one per document load that reported: for one page, or
/// site-wide (`scope` = `all`, or a device class).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VitalsSamples {
    pub scope: String,
    pub lcp_ms: Vec<f64>,
    pub inp_ms: Vec<f64>,
    pub cls: Vec<f64>,
}

impl VitalsSamples {
    /// Loads that reported at least one metric (the largest metric's count).
    pub fn loads(&self) -> i64 {
        self.lcp_ms.len().max(self.inp_ms.len()).max(self.cls.len()) as i64
    }
}

/// One page's engagement events: active time and max scroll per visit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngagementPage {
    pub path: String,
    pub active_ms: Vec<f64>,
    pub scroll: Vec<f64>,
}

/// JS errors on one page, against the sessions that viewed it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ErrorPage {
    pub path: String,
    /// Sessions that viewed the page, and how many of them converted.
    pub sessions: i64,
    pub converted: i64,
    /// Sessions with at least one `js_error` on the page, and how many of
    /// them converted.
    pub error_sessions: i64,
    pub error_converted: i64,
    /// `js_error` events.
    pub errors: i64,
    /// The most frequent message (scrubbed at collect time).
    pub top_message: Option<String>,
}

/// One element where rage or dead clicks cluster.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrustrationRow {
    pub path: String,
    /// `rage_click` or `dead_click`.
    pub kind: String,
    /// Tag plus aria-label or data-* attribute; never page text.
    pub element: String,
    pub sessions: i64,
    pub clicks: i64,
    /// Sessions that viewed the page.
    pub page_sessions: i64,
}

/// What snippet v3 reported in the window. The daemon passes `None` when no
/// v3 snippet reported at all (no `engagement` or `web_vitals` event).
#[derive(Debug, Clone, Default)]
pub struct Telemetry {
    pub vitals_pages: Vec<VitalsSamples>,
    pub vitals_site: Vec<VitalsSamples>,
    pub engagement: Vec<EngagementPage>,
    pub errors: Vec<ErrorPage>,
    pub frustration: Vec<FrustrationRow>,
}

/// Everything the daemon's queries gathered for one diagnosis.
#[derive(Debug, Clone, Default)]
pub struct DiagnosisInput {
    pub window_start: String,
    pub window_end: String,
    pub prior_start: String,
    pub data_through: Option<String>,
    /// Hours from the newest event to the end of the window. `None` when there
    /// has never been an event.
    pub hours_since_last_event: Option<f64>,
    pub current: PeriodTotals,
    pub prior: PeriodTotals,
    /// Human and bot rows in the current window.
    pub human_events: i64,
    pub bot_events: i64,
    /// Human pageviews per day in the current window (for the burst check).
    pub daily_pageviews: Vec<i64>,
    pub goal: Option<GoalRef>,
    pub entries: Vec<EntryRow>,
    pub sources: Vec<SegmentRow>,
    /// Sessions whose first touch is `direct / none`.
    pub direct_sessions: i64,
    pub countries: Vec<SegmentRow>,
    /// `None` when the device class is not collected at all — never guessed.
    pub devices: Option<Vec<SegmentRow>>,
    pub events: Vec<EventRow>,
    pub funnels: Vec<FunnelRow>,
    /// Distinct `user_id`s ever seen. Zero means the site sends no identity.
    pub identified_users_ever: i64,
    pub identified_users: i64,
    pub users: Vec<UserActivity>,
    /// Event names called in the repo's code (`permagent.event(...)`).
    pub code_events: Vec<String>,
    /// Snippet v3's signals; `None` when no v3 snippet reported.
    pub telemetry: Option<Telemetry>,
    /// The site opted into rage/dead clicks (a per-site setting).
    pub frustration_opt_in: bool,
}

// ── Output ──────────────────────────────────────────────────────────────────

/// One finding. `key` is stable for the same data and is what a
/// recommendation must cite.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub key: String,
    pub bucket: Bucket,
    pub title: String,
    /// One sentence carrying the figures it rests on.
    pub detail: String,
    /// Playbook play IDs this finding routes to (Part B). Phase 3 validates
    /// citations against the playbook; here they are the routing hint.
    #[serde(default)]
    pub plays: Vec<String>,
    /// Absolute size, in the unit the detail names (sessions or conversions
    /// lost per 28 days), when the finding is sized.
    #[serde(default)]
    pub opportunity: Option<f64>,
    /// A failed gate that blocks the branches after it (A.2 `blocking`).
    #[serde(default)]
    pub blocking: bool,
    /// How many sessions (or, for retention, identified users) per 28 days
    /// the finding concerns: the entries to the page, the sessions reaching
    /// the leaking step, the source's sessions. Phase 3's impact score reads
    /// reach from here rather than from the model. Absent on diagnoses
    /// recorded before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Bottleneck {
    /// `None` only for a healthy site (A.3 R7): no single constraint.
    pub bucket: Option<Bucket>,
    /// The A.3 rule that named it, e.g. `R4_conversion_concentrated`.
    pub rule: String,
    pub summary: String,
    /// The finding keys it rests on.
    pub evidence: Vec<String>,
    /// Buckets whose later rules also matched.
    #[serde(default)]
    pub secondary: Vec<Bucket>,
}

/// The smallest change a metric could show at this site's traffic, comparing
/// two 28-day periods (α = .05, power .8). Below it, a change is invisible in
/// the numbers whatever its real size — MEAS-SMALL-SAMPLE-RULES.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PowerFloor {
    pub key: String,
    pub metric: String,
    pub scope: String,
    /// The denominator: sessions, entries or step entrants per 28 days.
    pub n: i64,
    /// The current value: a rate in 0..1, or a count.
    pub baseline: f64,
    /// Relative MDE. `None` when no change at all is detectable.
    pub mde_rel: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoalStatus {
    pub event: Option<String>,
    pub source: Option<String>,
    pub confidence: Option<String>,
    pub conversions: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Diagnosis {
    pub version: u32,
    pub window_start: String,
    pub window_end: String,
    pub prior_start: String,
    pub data_through: Option<String>,
    pub sessions: i64,
    pub prior_sessions: i64,
    pub goal: GoalStatus,
    pub bottleneck: Bottleneck,
    /// Material findings, grouped by bucket in [`Bucket::ALL`] order.
    pub findings: Vec<Finding>,
    pub power: Vec<PowerFloor>,
    /// Findings computed but below materiality, counted rather than shown.
    pub omitted: usize,
}

impl Diagnosis {
    pub fn findings_in(&self, bucket: Bucket) -> impl Iterator<Item = &Finding> {
        self.findings.iter().filter(move |f| f.bucket == bucket)
    }

    pub fn finding(&self, key: &str) -> Option<&Finding> {
        self.findings.iter().find(|f| f.key == key)
    }
}

pub const DIAGNOSIS_VERSION: u32 = 1;

// ── Statistics ──────────────────────────────────────────────────────────────

/// Wilson 95% interval for `k` of `n`. `None` when `n` is zero.
pub fn wilson(k: i64, n: i64) -> Option<(f64, f64)> {
    if n <= 0 {
        return None;
    }
    let n = n as f64;
    let p = (k.max(0) as f64 / n).min(1.0);
    let z2 = Z * Z;
    let denom = 1.0 + z2 / n;
    let centre = (p + z2 / (2.0 * n)) / denom;
    let half = Z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / denom;
    Some(((centre - half).max(0.0), (centre + half).min(1.0)))
}

/// 95% interval for the ratio of two Poisson counts, `a / b` (log scale).
pub fn count_ratio_ci(a: i64, b: i64) -> Option<(f64, f64)> {
    if a <= 0 || b <= 0 {
        return None;
    }
    let ratio = a as f64 / b as f64;
    let se = (1.0 / a as f64 + 1.0 / b as f64).sqrt();
    Some((ratio * (-Z * se).exp(), ratio * (Z * se).exp()))
}

/// Which way an improvement in a rate goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Improves {
    Up,
    Down,
}

/// Sessions per period needed to detect `p → p2` (two-proportion z-test,
/// unequal variances, α = .05 two-sided, power .8). This is the formula the
/// playbook's MDE table is computed with: at p = 2% and n = 1,000 it gives
/// 108%, and at 5% it gives 62%.
fn sessions_needed(p: f64, p2: f64) -> f64 {
    let diff = p2 - p;
    if diff == 0.0 {
        return f64::INFINITY;
    }
    Z_POWER * Z_POWER * (p * (1.0 - p) + p2 * (1.0 - p2)) / (diff * diff)
}

/// The smallest relative change in a rate `p` that two periods of `n`
/// sessions each could detect. `None` when no change in that direction is
/// detectable at all.
pub fn rate_mde(p: f64, n: i64, improves: Improves) -> Option<f64> {
    if n <= 0 || !(0.0..1.0).contains(&p) || p == 0.0 {
        return None;
    }
    let n = n as f64;
    // Largest relative change the rate can make in that direction.
    let ceiling = match improves {
        Improves::Up => ((1.0 - 1e-9) / p - 1.0).min(10.0),
        Improves::Down => 1.0 - 1e-9,
    };
    let target = |d: f64| match improves {
        Improves::Up => p * (1.0 + d),
        Improves::Down => p * (1.0 - d),
    };
    if sessions_needed(p, target(ceiling)) > n {
        return None;
    }
    let (mut lo, mut hi) = (0.0f64, ceiling);
    for _ in 0..80 {
        let mid = (lo + hi) / 2.0;
        if sessions_needed(p, target(mid)) > n {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(hi)
}

/// Sessions per period a rate `p` needs before a relative change of `rel` in
/// the improving direction is detectable: [`rate_mde`] the other way round,
/// for saying how much sample a reading still lacks. `None` when there is no
/// rate yet or the change leaves the rate's range.
pub fn rate_n_needed(p: f64, rel: f64, improves: Improves) -> Option<f64> {
    if !(0.0..1.0).contains(&p) || p == 0.0 || rel.is_nan() || rel <= 0.0 || rel.is_infinite() {
        return None;
    }
    let p2 = match improves {
        Improves::Up => p * (1.0 + rel),
        Improves::Down => p * (1.0 - rel),
    };
    if !(0.0..1.0).contains(&p2) {
        return None;
    }
    let n = sessions_needed(p, p2);
    n.is_finite().then_some(n)
}

/// The mean count per period a relative change of `rel` needs before two
/// periods can detect it: [`count_mde`] the other way round.
pub fn count_n_needed(rel: f64) -> Option<f64> {
    if rel.is_nan() || rel <= 0.0 || rel.is_infinite() {
        return None;
    }
    let k = Z_POWER * COUNT_OVERDISPERSION;
    Some(k * k * (2.0 + rel) / (rel * rel))
}

/// The smallest relative change in a count averaging `n` per period that two
/// periods could detect (Poisson, with the verdicts' over-dispersion).
pub fn count_mde(n: i64) -> Option<f64> {
    if n <= 0 {
        return None;
    }
    let lambda = n as f64;
    let needed = |d: f64| Z_POWER * COUNT_OVERDISPERSION * (lambda * (2.0 + d)).sqrt();
    let (mut lo, mut hi) = (0.0f64, 50.0f64);
    if hi * lambda < needed(hi) {
        return None;
    }
    for _ in 0..80 {
        let mid = (lo + hi) / 2.0;
        if mid * lambda < needed(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(hi)
}

/// The 75th percentile by nearest rank, with a distribution-free 95%
/// interval from the binomial order statistics: `(p75, low, high)`. Field
/// vitals are skewed, so no normal approximation of the value itself.
/// `None` without a finite sample.
pub fn p75(samples: &[f64]) -> Option<(f64, f64, f64)> {
    let mut v: Vec<f64> = samples.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len() as f64;
    // A 1-based rank, clamped into the sample.
    let at = |rank: f64| -> f64 {
        let i = (rank.clamp(1.0, n) as usize).saturating_sub(1);
        v.get(i).copied().unwrap_or(0.0)
    };
    let centre = 0.75 * n;
    let half = Z * (n * 0.75 * 0.25).sqrt();
    Some((
        at(centre.ceil()),
        at((centre - half).floor()),
        at((centre + half).ceil()),
    ))
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    })
}

fn rate(k: i64, n: i64) -> Option<f64> {
    (n > 0).then(|| k as f64 / n as f64)
}

/// `1,234`.
pub fn fmt_count(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

/// `2.7%` below 10%, `57%` above — the precision small rates need and large
/// ones do not.
pub fn fmt_pct(p: f64) -> String {
    let pct = p * 100.0;
    if pct.abs() < 10.0 {
        format!("{pct:.1}%")
    } else {
        format!("{pct:.0}%")
    }
}

fn fmt_interval(lo: f64, hi: f64) -> String {
    format!("{}–{}", fmt_pct(lo), fmt_pct(hi))
}

fn day(iso: &str) -> &str {
    iso.get(..10).unwrap_or(iso)
}

// ── Funnel auto-detection ───────────────────────────────────────────────────

/// A funnel found in the site's event names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedFunnel {
    pub name: String,
    /// Event names, in funnel order.
    pub steps: Vec<String>,
}

/// Where a word puts an event in a journey: seen → started → submitted →
/// completed. Numbered steps (`onboarding_step_2`) sort by their number.
fn stage_rank(word: &str) -> Option<i64> {
    match word {
        "view" | "viewed" | "views" | "impression" | "shown" | "open" | "opened" | "visit"
        | "visited" | "landing" => Some(0),
        "click" | "clicked" | "start" | "started" | "begin" | "began" | "initiated" | "init"
        | "focus" => Some(1),
        "attempt" | "attempted" | "submit" | "submitted" | "save" | "saved" | "added" => Some(2),
        "complete" | "completed" | "success" | "succeeded" | "confirmed" | "done" | "finished"
        | "created" | "placed" | "paid" => Some(3),
        _ => word.parse::<i64>().ok().map(|n| 10 + n),
    }
}

/// Canonical cross-object chains (playbook D.3): a shop's journey runs across
/// several objects, so it is never one stem.
const CANONICAL_CHAINS: &[(&str, &[&[&str]])] = &[(
    "checkout",
    &[
        &["product_viewed", "product_view", "view_item"],
        &["cart_item_added", "add_to_cart", "added_to_cart"],
        &["checkout_started", "begin_checkout", "checkout_start"],
        &[
            "order_completed",
            "purchase",
            "checkout_completed",
            "order_placed",
        ],
    ],
)];

/// Find the funnels a site's event names imply.
///
/// Events sharing a stem form one funnel when they sit at different stages
/// (`signup_view` → `signup_complete`; `event_cta_impression` →
/// `event_cta_click`), and the canonical shop chain is recognised across
/// objects. Failure events never form a funnel step. A funnel ending at the
/// goal comes first; the rest by entrants. At most [`MAX_FUNNELS`].
pub fn detect_funnels(events: &[EventRow], goal: Option<&str>) -> Vec<DetectedFunnel> {
    let volume: BTreeMap<&str, i64> = events
        .iter()
        .map(|e| (e.name.as_str(), e.sessions))
        .collect();
    let mut by_stem: BTreeMap<String, BTreeMap<i64, (&str, i64)>> = BTreeMap::new();
    for event in events {
        if is_machine_event(&event.name) {
            continue;
        }
        let words = super::goal::tokens(&event.name);
        if words.len() < 2 || words.iter().any(|w| FAILURE_WORDS.contains(&w.as_str())) {
            continue;
        }
        let Some(rank) = words.last().and_then(|w| stage_rank(w)) else {
            continue;
        };
        let stem = words[..words.len() - 1].join("_");
        let stages = by_stem.entry(stem).or_default();
        // Two events at one stage: the busier one stands for it.
        let keep = stages
            .get(&rank)
            .is_none_or(|(_, sessions)| event.sessions > *sessions);
        if keep {
            stages.insert(rank, (event.name.as_str(), event.sessions));
        }
    }

    let mut found: Vec<DetectedFunnel> = by_stem
        .into_iter()
        .filter(|(_, stages)| stages.len() >= 2)
        .map(|(stem, stages)| DetectedFunnel {
            name: stem,
            steps: stages.values().map(|(name, _)| name.to_string()).collect(),
        })
        .collect();

    for (name, chain) in CANONICAL_CHAINS {
        let steps: Vec<String> = chain
            .iter()
            .filter_map(|options| options.iter().find(|o| volume.contains_key(*o)))
            .map(|s| s.to_string())
            .collect();
        if steps.len() >= 2 && !found.iter().any(|f| f.steps == steps) {
            found.push(DetectedFunnel {
                name: name.to_string(),
                steps,
            });
        }
    }

    let entrants = |f: &DetectedFunnel| {
        f.steps
            .first()
            .and_then(|s| volume.get(s.as_str()))
            .copied()
            .unwrap_or(0)
    };
    found.sort_by(|a, b| {
        let a_goal = goal.is_some_and(|g| a.steps.last().map(String::as_str) == Some(g));
        let b_goal = goal.is_some_and(|g| b.steps.last().map(String::as_str) == Some(g));
        b_goal
            .cmp(&a_goal)
            .then(entrants(b).cmp(&entrants(a)))
            .then(a.name.cmp(&b.name))
    });
    found.truncate(MAX_FUNNELS);
    found
}

// ── Failure pairing ─────────────────────────────────────────────────────────

/// What a failure count is a rate OF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureBase {
    /// failed ÷ attempts.
    Attempts,
    /// failed ÷ (failed + successes).
    Successes,
    /// No sibling to divide by: reported as a count only.
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FailurePair {
    pub failed_event: String,
    pub base_event: Option<String>,
    pub base: FailureBase,
    pub failed: i64,
    pub base_count: i64,
    pub failed_sessions: i64,
}

impl FailurePair {
    /// (failures, denominator) for the rate, when there is one.
    pub fn fraction(&self) -> Option<(i64, i64)> {
        match self.base {
            FailureBase::Attempts if self.base_count > 0 => {
                Some((self.failed.min(self.base_count), self.base_count))
            }
            FailureBase::Successes => Some((self.failed, self.failed + self.base_count)),
            _ => None,
        }
    }
}

const ATTEMPT_WORDS: &[&str] = &["attempt", "attempted", "started", "start", "submitted"];
const SUCCESS_WORDS: &[&str] = &[
    "succeeded",
    "success",
    "successful",
    "completed",
    "complete",
    "done",
];

/// Pair every failure event with what it failed at: `receipt_scan_failed`
/// with `receipt_scan_succeeded` (a failure rate of all outcomes) or
/// `event_save_failure` with `event_save_attempt` (a failure rate of
/// attempts). A failure with no sibling is still reported, as a count.
pub fn pair_failures(events: &[EventRow]) -> Vec<FailurePair> {
    let by_name: BTreeMap<&str, &EventRow> = events.iter().map(|e| (e.name.as_str(), e)).collect();
    let mut stems: BTreeMap<String, Vec<&EventRow>> = BTreeMap::new();
    for event in events {
        let words = super::goal::tokens(&event.name);
        let stem: Vec<&str> = words
            .iter()
            .filter(|w| {
                !ATTEMPT_WORDS.contains(&w.as_str()) && !SUCCESS_WORDS.contains(&w.as_str())
            })
            .filter(|w| !FAILURE_WORDS.contains(&w.as_str()))
            .map(String::as_str)
            .collect();
        stems.entry(stem.join("_")).or_default().push(event);
    }
    let mut out = Vec::new();
    for event in events {
        // Snippet v3's `js_error` has its own page-level finding.
        if is_machine_event(&event.name) {
            continue;
        }
        let words = super::goal::tokens(&event.name);
        if !words.iter().any(|w| FAILURE_WORDS.contains(&w.as_str())) {
            continue;
        }
        let stem: Vec<&str> = words
            .iter()
            .filter(|w| !FAILURE_WORDS.contains(&w.as_str()))
            .map(String::as_str)
            .collect();
        let stem = stem.join("_");
        let siblings: Vec<&EventRow> = stems
            .get(&stem)
            .map(|v| v.iter().copied().filter(|e| e.name != event.name).collect())
            .unwrap_or_default();
        let is = |e: &EventRow, set: &[&str]| {
            super::goal::tokens(&e.name)
                .iter()
                .any(|w| set.contains(&w.as_str()))
        };
        let failure_sibling = |e: &EventRow| {
            super::goal::tokens(&e.name)
                .iter()
                .any(|w| FAILURE_WORDS.contains(&w.as_str()))
        };
        let attempt = siblings
            .iter()
            .find(|e| is(e, ATTEMPT_WORDS) && !failure_sibling(e));
        let success = siblings
            .iter()
            .find(|e| is(e, SUCCESS_WORDS) && !failure_sibling(e));
        let bare = by_name.get(stem.as_str()).filter(|e| e.name != event.name);
        let (base_event, base, base_count) = if let Some(a) = attempt {
            (Some(a.name.clone()), FailureBase::Attempts, a.count)
        } else if let Some(s) = success {
            (Some(s.name.clone()), FailureBase::Successes, s.count)
        } else if let Some(b) = bare {
            (Some(b.name.clone()), FailureBase::Attempts, b.count)
        } else {
            (None, FailureBase::None, 0)
        };
        out.push(FailurePair {
            failed_event: event.name.clone(),
            base_event,
            base,
            failed: event.count,
            base_count,
            failed_sessions: event.sessions,
        });
    }
    out
}

// ── Retention ───────────────────────────────────────────────────────────────

/// Weekly cohorts of identified users first seen inside the 8 weeks read.
/// `last_week` is the last week index with data (7 for 56 days).
pub fn cohorts(users: &[UserActivity], last_week: i64) -> Vec<CohortRow> {
    let mut by_week: BTreeMap<i64, Vec<&UserActivity>> = BTreeMap::new();
    for user in users {
        if (0..=last_week).contains(&user.first_week) {
            by_week.entry(user.first_week).or_default().push(user);
        }
    }
    by_week
        .into_iter()
        .map(|(week, members)| {
            let followup = (last_week - week).max(0);
            let retained = (1..=followup.min(3))
                .map(|k| {
                    members
                        .iter()
                        .filter(|u| u.active_weeks.contains(&(week + k)))
                        .count() as i64
                })
                .collect();
            CohortRow {
                week,
                size: members.len() as i64,
                retained,
            }
        })
        .collect()
}

/// Pooled retention at weeks 1..=3: (retained, eligible) per week.
fn pooled_retention(cohorts: &[CohortRow]) -> Vec<(i64, i64)> {
    (0..3)
        .map(|k| {
            cohorts
                .iter()
                .filter_map(|c| c.retained.get(k).map(|r| (*r, c.size)))
                .fold((0, 0), |(r, n), (cr, cn)| (r + cr, n + cn))
        })
        .collect()
}

/// Whether the curve has flattened by week 3: is the week-2 → week-3 drop
/// within the 95% interval of zero (A.3 `retention_flattening`)? `None` when
/// too few cohorts are big enough to read a curve at all.
pub fn retention_flattening(cohorts: &[CohortRow]) -> Option<bool> {
    let eligible: Vec<CohortRow> = cohorts
        .iter()
        .filter(|c| c.size >= RETENTION_MIN_COHORT && c.retained.len() >= 3)
        .cloned()
        .collect();
    if eligible.len() < 3 {
        return None;
    }
    let pooled = pooled_retention(&eligible);
    let (r2, n2) = pooled[1];
    let (r3, n3) = pooled[2];
    let (p2, p3) = (r2 as f64 / n2 as f64, r3 as f64 / n3 as f64);
    let se = (p2 * (1.0 - p2) / n2 as f64 + p3 * (1.0 - p3) / n3 as f64).sqrt();
    Some(p2 - p3 <= Z * se)
}

// ── The diagnosis ───────────────────────────────────────────────────────────

/// The conversion band a goal of this kind may be compared with (A.4): the
/// lower reference, below which a rate whose whole interval sits is "below
/// band". `None` where no band's definition matches.
pub fn band_low(kind: GoalKind) -> Option<(f64, &'static str)> {
    match kind {
        // Median e-commerce purchase conversion per session, 438 Shopify
        // stores (SRC-LITTLEDATA-2026, grade B).
        GoalKind::Purchase => Some((0.013, "the e-commerce median of 1.3% (Littledata 2026)")),
        // Card-required trial visitor → signup, low end
        // (SRC-CHARTMOGUL-CONVERSION-2026, grade C).
        GoalKind::Signup => Some((
            0.025,
            "the SaaS visitor-to-signup low end of 2.5% (ChartMogul 2026)",
        )),
        // Median SaaS landing-page conversion (SRC-UNBOUNCE-2024, grade B−/D).
        GoalKind::Lead => Some((0.038, "the SaaS lead-gen median of 3.8% (Unbounce 2024)")),
        _ => None,
    }
}

struct Builder {
    findings: Vec<Finding>,
    omitted: usize,
}

impl Builder {
    fn push(&mut self, material: bool, finding: Finding) {
        if material {
            self.findings.push(finding);
        } else {
            self.omitted += 1;
        }
    }
}

fn finding(
    key: impl Into<String>,
    bucket: Bucket,
    title: impl Into<String>,
    detail: impl Into<String>,
) -> Finding {
    Finding {
        key: key.into(),
        bucket,
        title: title.into(),
        detail: detail.into(),
        plays: Vec::new(),
        opportunity: None,
        blocking: false,
        reach: None,
    }
}

/// Where a user-facing failure routes: fix the broken step (the fix-broken
/// class has the highest prior of anything a review can propose, A.6), its
/// form's error handling, and watch the sessions that hit it.
const FAILURE_PLAYS: [&str; 3] = [
    "UX-JS-ERRORS-FUNNEL",
    "CRO-FORM-VALIDATION",
    "QUAL-SESSION-REPLAY",
];

fn plays(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

/// A safe key fragment: lowercase alphanumerics and dashes.
fn slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "root".to_string()
    } else {
        out
    }
}

/// A segment whose rate is clearly worse than the rest of the site (A.5):
/// ≥20% of entrants, ≥30 entrants, and non-overlapping Wilson intervals.
/// Returns (segment, its rate, rest rate, lost) for the largest absolute loss.
fn worst_segment(
    rows: &[SegmentRow],
    total_sessions: i64,
    metric: fn(&SegmentRow) -> i64,
    improves: Improves,
) -> Option<(SegmentRow, f64, f64, f64)> {
    let total_k: i64 = rows.iter().map(metric).sum();
    let total_n: i64 = rows.iter().map(|r| r.sessions).sum();
    let mut best: Option<(SegmentRow, f64, f64, f64)> = None;
    for row in rows {
        if row.sessions < MIN_SEGMENT_ENTRANTS
            || (row.sessions as f64) < MIN_SEGMENT_SHARE * total_sessions as f64
        {
            continue;
        }
        let rest_n = total_n - row.sessions;
        let rest_k = total_k - metric(row);
        let (Some((lo, hi)), Some((rlo, rhi))) =
            (wilson(metric(row), row.sessions), wilson(rest_k, rest_n))
        else {
            continue;
        };
        let (worse, gap) = match improves {
            // Bounce: the segment's whole interval above the rest's.
            Improves::Down => (
                lo > rhi,
                metric(row) as f64 / row.sessions as f64 - rest_k as f64 / rest_n as f64,
            ),
            // Conversion: the segment's whole interval below the rest's.
            Improves::Up => (
                hi < rlo,
                rest_k as f64 / rest_n as f64 - metric(row) as f64 / row.sessions as f64,
            ),
        };
        if !worse {
            continue;
        }
        let lost = gap * row.sessions as f64;
        if best.as_ref().is_none_or(|(_, _, _, l)| lost > *l) {
            best = Some((
                row.clone(),
                metric(row) as f64 / row.sessions as f64,
                rest_k as f64 / rest_n as f64,
                lost,
            ));
        }
    }
    best
}

/// "do not overlap — a real gap" / "overlap — within noise at this n".
fn gap_verdict(a: Option<(f64, f64)>, b: Option<(f64, f64)>) -> (bool, &'static str) {
    match (a, b) {
        (Some((alo, ahi)), Some((blo, bhi))) if ahi < blo || bhi < alo => (
            true,
            "the 95% intervals do not overlap, so the gap is significant",
        ),
        (Some(_), Some(_)) => (
            false,
            "the 95% intervals overlap, so the gap is within noise at this n",
        ),
        _ => (false, "too few sessions to compare"),
    }
}

fn device_mix(b: &mut Builder, devices: &[SegmentRow], has_goal: bool) {
    let total: i64 = devices.iter().map(|d| d.sessions).sum();
    if total < MIN_SEGMENT_ENTRANTS {
        b.omitted += usize::from(total > 0);
        return;
    }
    let metric = |d: &SegmentRow| if has_goal { d.converted } else { d.bounced };
    let what = if has_goal { "converts" } else { "bounces" };
    let mut rows: Vec<&SegmentRow> = devices.iter().collect();
    rows.sort_by(|a, b| b.sessions.cmp(&a.sessions).then(a.key.cmp(&b.key)));
    let parts = rows
        .iter()
        .copied()
        .map(|d| {
            let (lo, hi) = wilson(metric(d), d.sessions).unwrap_or((0.0, 0.0));
            format!(
                "{} {} ({} of sessions) {what} {} (95% {})",
                d.key,
                fmt_count(d.sessions),
                fmt_pct(d.sessions as f64 / total as f64),
                fmt_pct(metric(d) as f64 / d.sessions.max(1) as f64),
                fmt_interval(lo, hi)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let find = |key: &str| {
        devices
            .iter()
            .find(|d| d.key == key && d.sessions >= MIN_SEGMENT_ENTRANTS)
    };
    let (mobile_worse, verdict) = match (find("mobile"), find("desktop")) {
        (Some(m), Some(d)) => {
            let (significant, words) =
                gap_verdict(wilson(metric(m), m.sessions), wilson(metric(d), d.sessions));
            let m_rate = metric(m) as f64 / m.sessions as f64;
            let d_rate = metric(d) as f64 / d.sessions as f64;
            let worse = if has_goal {
                m_rate < d_rate
            } else {
                m_rate > d_rate
            };
            (significant && worse, format!("Mobile vs desktop: {words}."))
        }
        _ => (
            false,
            format!(
                "Mobile and desktop cannot be compared: one has fewer than \
                 {MIN_SEGMENT_ENTRANTS} sessions."
            ),
        ),
    };
    let mut f = finding(
        "D-DEVICE-mix",
        if has_goal {
            Bucket::Conversion
        } else {
            Bucket::Traffic
        },
        format!("How each device {what}"),
        format!(
            "By the device class of each session's landing page (n = {} sessions with a \
             device): {parts}. {verdict}",
            fmt_count(total)
        ),
    );
    if mobile_worse {
        f.plays = plays(&["CRO-MOBILE-GAP", "UX-TOUCH-TARGETS"]);
    }
    f.reach = Some(total);
    b.push(true, f);
}

/// One Core Web Vital: its name, thresholds, display and the plays that fix it.
struct Vital {
    name: &'static str,
    limits: (f64, f64),
    unit: fn(f64) -> String,
    plays: &'static [&'static str],
}

fn fmt_seconds(ms: f64) -> String {
    format!("{:.1} s", ms / 1000.0)
}

fn fmt_millis(ms: f64) -> String {
    format!("{ms:.0} ms")
}

fn fmt_shift(cls: f64) -> String {
    format!("{cls:.2}")
}

const VITALS: [Vital; 3] = [
    Vital {
        name: "LCP",
        limits: LCP_MS,
        unit: fmt_seconds,
        plays: &["PERF-LCP-TRIAGE", "PERF-LCP-IMAGE-PRIORITY"],
    },
    Vital {
        name: "INP",
        limits: INP_MS,
        unit: fmt_millis,
        plays: &["PERF-INP-THIRD-PARTY"],
    },
    Vital {
        name: "CLS",
        limits: CLS,
        unit: fmt_shift,
        plays: &["PERF-CLS-RESERVE-SPACE"],
    },
];

fn vital_samples(v: &VitalsSamples, i: usize) -> &[f64] {
    match i {
        0 => &v.lcp_ms,
        1 => &v.inp_ms,
        _ => &v.cls,
    }
}

fn rating(value: f64, (good, poor): (f64, f64)) -> &'static str {
    if value <= good {
        "good"
    } else if value <= poor {
        "needs improvement"
    } else {
        "poor"
    }
}

fn vitals_findings(b: &mut Builder, t: &Telemetry) {
    // Site-wide, and by device: the summary every page finding sits in.
    if let Some(all) = t.vitals_site.iter().find(|v| v.scope == "all") {
        let metrics: Vec<String> = VITALS
            .iter()
            .enumerate()
            .filter_map(|(i, vital)| {
                let samples = vital_samples(all, i);
                let (value, _, _) = p75(samples)?;
                Some(format!(
                    "{} {} ({}, n={})",
                    vital.name,
                    (vital.unit)(value),
                    rating(value, vital.limits),
                    fmt_count(samples.len() as i64)
                ))
            })
            .collect();
        if all.loads() >= MIN_VITALS_LOADS && !metrics.is_empty() {
            let devices: Vec<String> = t
                .vitals_site
                .iter()
                .filter(|v| v.scope != "all" && v.loads() >= MIN_VITALS_LOADS)
                .map(|v| {
                    let parts: Vec<String> = VITALS
                        .iter()
                        .enumerate()
                        .filter_map(|(i, vital)| {
                            let (value, _, _) = p75(vital_samples(v, i))?;
                            Some(format!("{} {}", vital.name, (vital.unit)(value)))
                        })
                        .collect();
                    format!(
                        "{} {} (n={})",
                        v.scope,
                        parts.join(" · "),
                        fmt_count(v.loads())
                    )
                })
                .collect();
            let mut f = finding(
                "D-VITALS-site",
                Bucket::Conversion,
                "Core Web Vitals at the 75th percentile",
                format!(
                    "Site-wide over {} page loads: {}.{} Good is LCP ≤ 2.5 s, INP ≤ 200 ms and \
                     CLS ≤ 0.1 at p75.",
                    fmt_count(all.loads()),
                    metrics.join(", "),
                    if devices.is_empty() {
                        String::new()
                    } else {
                        format!(" By device: {}.", devices.join("; "))
                    }
                ),
            );
            f.reach = Some(all.loads());
            b.push(true, f);
        } else if all.loads() > 0 {
            b.omitted += 1;
        }
    }

    // Pages whose p75 misses "good", busiest first.
    let mut pages: Vec<&VitalsSamples> = t.vitals_pages.iter().collect();
    pages.sort_by(|a, b| b.loads().cmp(&a.loads()).then(a.scope.cmp(&b.scope)));
    let mut shown = 0usize;
    for page in pages {
        let mut failing: Vec<(&Vital, f64, &'static str, String)> = Vec::new();
        for (i, vital) in VITALS.iter().enumerate() {
            let samples = vital_samples(page, i);
            let n = samples.len() as i64;
            let Some((value, lo, hi)) = p75(samples) else {
                continue;
            };
            if n < MIN_VITALS_LOADS || value <= vital.limits.0 {
                continue;
            }
            let verdict = if lo > vital.limits.0 {
                "clearly over the good line (significant)"
            } else {
                "the interval still reaches good, so not yet significant"
            };
            failing.push((
                vital,
                value,
                rating(value, vital.limits),
                format!(
                    "{} p75 {} over {} loads — {} (good ≤ {}, poor > {}); 95% interval {}–{}, {}",
                    vital.name,
                    (vital.unit)(value),
                    fmt_count(n),
                    rating(value, vital.limits),
                    (vital.unit)(vital.limits.0),
                    (vital.unit)(vital.limits.1),
                    (vital.unit)(lo),
                    (vital.unit)(hi),
                    verdict
                ),
            ));
        }
        if failing.is_empty() {
            continue;
        }
        let poor = failing.iter().any(|(_, _, r, _)| *r == "poor");
        let names = failing
            .iter()
            .map(|(v, _, _, _)| v.name)
            .collect::<Vec<_>>()
            .join(", ");
        let mut f = finding(
            format!("D-CWV-{}", slug(&page.scope)),
            Bucket::Conversion,
            format!(
                "Core Web Vitals {} on {} ({names})",
                if poor { "poor" } else { "need improvement" },
                page.scope
            ),
            format!(
                "On {}: {}.",
                page.scope,
                failing
                    .iter()
                    .map(|(_, _, _, d)| d.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        );
        let mut ids: Vec<&str> = Vec::new();
        for (vital, _, _, _) in &failing {
            for &id in vital.plays {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        f.plays = plays(&ids);
        f.reach = Some(page.loads());
        shown += 1;
        b.push(shown <= MAX_TELEMETRY_FINDINGS, f);
    }
}

fn error_findings(b: &mut Builder, t: &Telemetry, has_goal: bool) {
    let mut pages: Vec<&ErrorPage> = t.errors.iter().collect();
    pages.sort_by(|a, b| {
        b.error_sessions
            .cmp(&a.error_sessions)
            .then(a.path.cmp(&b.path))
    });
    let mut shown = 0usize;
    for page in pages {
        if page.error_sessions <= 0 {
            continue;
        }
        let sessions = page.sessions.max(page.error_sessions);
        let share = page.error_sessions as f64 / sessions as f64;
        let (lo, hi) = wilson(page.error_sessions, sessions).unwrap_or((0.0, 0.0));
        let message = page
            .top_message
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map(|m| format!("; most often `{}`", m.replace('`', "'")))
            .unwrap_or_default();
        let rest_n = sessions - page.error_sessions;
        let rest_k = (page.converted - page.error_converted).max(0);
        let err_rate = page.error_converted as f64 / page.error_sessions as f64;
        let rest_rate = rate(rest_k, rest_n);
        let converts_less = has_goal && rest_rate.is_some_and(|r| err_rate < r);
        let conversion = match (has_goal, rest_rate) {
            (false, _) => " Conversion cannot be compared without a goal event.".to_string(),
            (true, None) => " Every session on the page hit an error, so there is nothing to \
                             compare their conversion with."
                .to_string(),
            (true, Some(r)) => {
                let (_, words) = gap_verdict(
                    wilson(page.error_converted, page.error_sessions),
                    wilson(rest_k, rest_n),
                );
                format!(
                    " Those sessions converted {} vs {} for the page's other {} sessions; {words}.",
                    fmt_pct(err_rate),
                    fmt_pct(r),
                    fmt_count(rest_n)
                )
            }
        };
        let mut f = finding(
            format!("D-JSERR-{}", slug(&page.path)),
            Bucket::Conversion,
            format!(
                "JS errors on {} in {} of sessions{}",
                page.path,
                fmt_pct(share),
                if converts_less {
                    ", and those sessions convert less"
                } else {
                    ""
                }
            ),
            format!(
                "{} of {} sessions that viewed {} hit a JS error ({}, 95% {}; {} errors{message}).\
                 {conversion}",
                fmt_count(page.error_sessions),
                fmt_count(sessions),
                page.path,
                fmt_pct(share),
                fmt_interval(lo, hi),
                fmt_count(page.errors)
            ),
        );
        f.plays = plays(&["UX-JS-ERRORS-FUNNEL", "QUAL-SESSION-REPLAY"]);
        if converts_less {
            f.opportunity = rest_rate.map(|r| page.error_sessions as f64 * (r - err_rate));
        }
        f.reach = Some(page.error_sessions);
        let material = page.error_sessions >= MIN_ERROR_SESSIONS && share >= ERROR_SESSION_SHARE;
        if material {
            shown += 1;
        }
        b.push(material && shown <= MAX_TELEMETRY_FINDINGS, f);
    }
}

fn engagement_findings(b: &mut Builder, t: &Telemetry) {
    let mut pages: Vec<&EngagementPage> = t.engagement.iter().collect();
    pages.sort_by(|a, b| {
        b.active_ms
            .len()
            .cmp(&a.active_ms.len())
            .then(a.path.cmp(&b.path))
    });
    let mut shown = 0usize;
    for page in pages.into_iter().take(ENGAGEMENT_KEY_PAGES) {
        let visits = page.active_ms.len() as i64;
        if visits < MIN_ENGAGEMENT_VISITS {
            b.omitted += usize::from(visits > 0);
            continue;
        }
        let short = page.active_ms.iter().filter(|ms| **ms < ENGAGED_MS).count() as i64;
        let short_share = short as f64 / visits as f64;
        let (lo, hi) = wilson(short, visits).unwrap_or((0.0, 0.0));
        let median_active = median(&mut page.active_ms.clone()).unwrap_or(0.0);
        let median_scroll = median(&mut page.scroll.clone());
        let low_time = short_share > 0.5;
        let low_scroll = median_scroll.is_some_and(|m| m < LOW_SCROLL_PCT);
        let time_verdict = if lo > 0.5 {
            "significantly more than half"
        } else if low_time {
            "more than half, though not significantly at this n"
        } else {
            "under half"
        };
        let scroll_part = match median_scroll {
            Some(m) if m < LOW_SCROLL_PCT => format!(
                "; median scroll depth {m:.0}%, so most visitors never reach the lower half"
            ),
            Some(m) => format!("; median scroll depth {m:.0}%"),
            None => String::new(),
        };
        let mut f = finding(
            format!("D-ENGAGE-{}", slug(&page.path)),
            Bucket::Conversion,
            format!("Low engagement on {}", page.path),
            format!(
                "Of {} visits to {} in 28 days, {} had under 10 s of active time ({}, 95% {} — \
                 {time_verdict}); median active time {:.0} s{scroll_part}.",
                fmt_count(visits),
                page.path,
                fmt_count(short),
                fmt_pct(short_share),
                fmt_interval(lo, hi),
                median_active / 1000.0
            ),
        );
        f.plays = plays(&["UX-SCANNABLE-CONTENT", "CRO-VALUE-PROP", "UX-FIRST-SCREEN"]);
        f.reach = Some(visits);
        let material = low_time || low_scroll;
        if material {
            shown += 1;
        }
        b.push(material && shown <= MAX_TELEMETRY_FINDINGS, f);
    }
}

fn frustration_findings(b: &mut Builder, t: &Telemetry) {
    let mut rows: Vec<&FrustrationRow> = t.frustration.iter().collect();
    rows.sort_by(|a, b| {
        b.sessions
            .cmp(&a.sessions)
            .then(a.path.cmp(&b.path))
            .then(a.element.cmp(&b.element))
    });
    let mut shown = 0usize;
    for row in rows {
        if row.sessions <= 0 {
            continue;
        }
        let page_sessions = row.page_sessions.max(row.sessions);
        let share = row.sessions as f64 / page_sessions as f64;
        let (lo, hi) = wilson(row.sessions, page_sessions).unwrap_or((0.0, 0.0));
        let rage = row.kind == "rage_click";
        let material = row.sessions >= FRUSTRATION_MIN_SESSIONS && share >= FRUSTRATION_SHARE;
        if material {
            shown += 1;
        }
        let element = row.element.replace('`', "'");
        let mut f = finding(
            format!("D-FRUST-{}", shown.max(1)),
            Bucket::Conversion,
            format!(
                "{} clicks on `{element}` ({})",
                if rage { "Rage" } else { "Dead" },
                row.path
            ),
            format!(
                "{} sessions ({} of {} that viewed {}, 95% {}) {} `{element}` — {} clicks; {}.",
                fmt_count(row.sessions),
                fmt_pct(share),
                fmt_count(page_sessions),
                row.path,
                fmt_interval(lo, hi),
                if rage {
                    "rage-clicked (3+ clicks within 1 s)"
                } else {
                    "clicked, with nothing happening within 1 s, on"
                },
                fmt_count(row.clicks),
                if lo >= FRUSTRATION_SHARE {
                    "clearly above the 2% hot-spot bar (significant)"
                } else {
                    "not yet significantly above the 2% hot-spot bar"
                }
            ),
        );
        f.plays = if rage {
            plays(&["UX-FRUSTRATION-SIGNALS", "UX-TOUCH-TARGETS"])
        } else {
            plays(&["UX-FRUSTRATION-SIGNALS", "CRO-PRIMARY-CTA"])
        };
        f.reach = Some(row.sessions);
        b.push(material && shown <= MAX_TELEMETRY_FINDINGS, f);
    }
}

/// Compute the diagnosis.
pub fn diagnose(input: &DiagnosisInput) -> Diagnosis {
    let mut b = Builder {
        findings: Vec::new(),
        omitted: 0,
    };
    let cur = &input.current;
    let prior = &input.prior;
    let sessions = cur.sessions;
    let goal = input.goal.as_ref();

    // ── Measurement gate (A.2) ──────────────────────────────────────────────
    let stale = input
        .hours_since_last_event
        .is_none_or(|h| h > COLLECTION_STALE_HOURS);
    if stale {
        let mut f = finding(
            "D-GATE-collection",
            Bucket::Measurement,
            "Collection may have stopped",
            match input.hours_since_last_event {
                Some(h) => format!(
                    "The newest event is {:.0} hours old (over {COLLECTION_STALE_HOURS:.0}); nothing \
                     else here can be trusted until collection is confirmed live.",
                    h
                ),
                None => "No analytics event has ever been received for this project.".to_string(),
            },
        );
        f.plays = plays(&["MEAS-COLLECTION-HEALTH"]);
        f.blocking = true;
        f.reach = (sessions > 0).then_some(sessions);
        b.push(true, f);
    }

    let all_events = input.human_events + input.bot_events;
    let bot_share = rate(input.bot_events, all_events).unwrap_or(0.0);
    let mut daily = input
        .daily_pageviews
        .iter()
        .map(|d| *d as f64)
        .collect::<Vec<_>>();
    let median_day = median(&mut daily).unwrap_or(0.0);
    let max_day = input.daily_pageviews.iter().copied().max().unwrap_or(0) as f64;
    let burst = median_day > 0.0 && max_day > SPIKE_MULTIPLE * median_day && max_day >= 50.0;
    if bot_share > BOT_SHARE_MAX || burst {
        let detail = if bot_share > BOT_SHARE_MAX {
            format!(
                "{} of rows in 28 days are flagged as bots (over {}); sessions and bounce are \
                 inflated until filtering is tightened.",
                fmt_pct(bot_share),
                fmt_pct(BOT_SHARE_MAX)
            )
        } else {
            format!(
                "One day had {} human pageviews, over {SPIKE_MULTIPLE:.0}× the median day's {:.0} — \
                 the signature of automated traffic the filter missed.",
                fmt_count(max_day as i64),
                median_day
            )
        };
        let mut f = finding(
            "D-GATE-bots",
            Bucket::Measurement,
            "Bot traffic distorts the numbers",
            detail,
        );
        f.plays = plays(&["MEAS-BOT-FILTER"]);
        f.blocking = true;
        f.reach = (sessions > 0).then_some(sessions);
        b.push(true, f);
    }

    let goal_blocking = goal.is_none() && sessions >= MIN_SESSIONS;
    match goal {
        None => {
            let mut f = finding(
                "D-GATE-goal",
                Bucket::Measurement,
                "No conversion goal to diagnose against",
                "No event this site sends names an outcome (a signup, purchase, lead or \
                 subscription), so conversion cannot be diagnosed yet: only traffic and \
                 engagement can. Add one primary conversion event, sent server-side.",
            );
            f.plays = plays(&["MEAS-DEFINE-CONVERSION"]);
            f.blocking = goal_blocking;
            f.reach = (sessions > 0).then_some(sessions);
            b.push(true, f);
        }
        Some(g) if cur.converted == 0 && sessions >= MIN_SESSIONS => {
            let mut f = finding(
                "D-GATE-goal",
                Bucket::Measurement,
                "The goal event never fired",
                format!(
                    "The goal `{}` ({}) fired in 0 of {} sessions in 28 days — check it is still \
                     sent before reading any conversion figure.",
                    g.event,
                    g.source,
                    fmt_count(sessions)
                ),
            );
            f.plays = plays(&["MEAS-DEFINE-CONVERSION", "MEAS-COLLECTION-HEALTH"]);
            f.reach = Some(sessions);
            b.push(true, f);
        }
        Some(_) => {}
    }

    if sessions > 0 && sessions < MIN_SESSIONS {
        let mut f = finding(
            "D-GATE-volume",
            Bucket::Traffic,
            "Too little traffic to measure",
            format!(
                "{} sessions in 28 days, under {MIN_SESSIONS}: no rate here is estimable to better \
                 than about ±60%. Diagnose by watching sessions and testing with people; treat \
                 traffic as the constraint.",
                fmt_count(sessions)
            ),
        );
        f.plays = plays(&[
            "QUAL-SESSION-REPLAY",
            "QUAL-USABILITY-5",
            "ACQ-DEMAND-LED-CONTENT",
        ]);
        f.reach = Some(sessions);
        b.push(true, f);
    }

    // Identity (A.2 G5). The owner's words for it, verbatim in spirit.
    let retention_blind = input.identified_users_ever == 0;
    if retention_blind {
        let mut f = finding(
            "D-GATE-identity",
            Bucket::Measurement,
            "Retention not measurable",
            "Retention not measurable: the visitor hash rotates daily, so returning visitors \
             cannot be recognised across days. Send `identify` (a site-hashed user_id on signup, \
             login and the core action) to measure it.",
        );
        f.plays = plays(&["MEAS-IDENTITY-FOR-RETENTION"]);
        f.reach = (sessions > 0).then_some(sessions);
        b.push(true, f);
    }

    // A gate that passes is not a finding, so it is not pushed at all (and
    // not counted as omitted): `omitted` is for findings below materiality.
    let direct_share = rate(input.direct_sessions, sessions).unwrap_or(0.0);
    if direct_share > DIRECT_SHARE_MAX && sessions >= MIN_SEGMENT_ENTRANTS {
        let mut f = finding(
            "D-GATE-direct",
            Bucket::Measurement,
            "Attribution is degraded",
            format!(
                "{} of sessions arrive as \"direct\" (over {}): much of that is untagged links, \
                 apps and AI assistants, so channel decisions made on it are unreliable.",
                fmt_pct(direct_share),
                fmt_pct(DIRECT_SHARE_MAX)
            ),
        );
        f.plays = plays(&["MEAS-ATTRIBUTION-HYGIENE"]);
        f.reach = Some(input.direct_sessions);
        b.push(true, f);
    }

    if input.devices.is_none() && sessions > 0 {
        b.push(
            true,
            finding(
                "D-GATE-device",
                Bucket::Measurement,
                "Device class not collected yet",
                "Mobile and desktop cannot be compared: the device class is not collected yet — \
                 no session in the window carries one. It is read from the user agent at collect \
                 time; a relay site gets it by re-running the v3 install brief (its drain rows \
                 carry `device`). No device figure here is a guess.",
            ),
        );
    }

    // Snippet v3 signals (§7.7). Not collected is said, never guessed.
    match &input.telemetry {
        None if sessions > 0 => {
            let mut f = finding(
                "D-GATE-v3",
                Bucket::Measurement,
                "Not collected: install snippet v3",
                format!(
                    "Core Web Vitals, JS errors and engagement time are not collected: no page \
                     reported them in 28 days. They arrive with analytics snippet v3{} — until \
                     then page speed, breakage and engagement on key pages cannot be diagnosed.",
                    if input.frustration_opt_in {
                        ", as do the rage and dead clicks this site has opted into"
                    } else {
                        ""
                    }
                ),
            );
            f.plays = plays(&["MEAS-RUM-WEB-VITALS", "MEAS-ERROR-AND-FRUSTRATION-CAPTURE"]);
            f.reach = Some(sessions);
            b.push(true, f);
        }
        Some(t) if sessions > 0 => {
            if t.vitals_site.iter().all(|v| v.loads() == 0) {
                let mut f = finding(
                    "D-GATE-vitals",
                    Bucket::Measurement,
                    "Core Web Vitals not received",
                    "Snippet v3 is live, but no page load reported Core Web Vitals in 28 days — \
                     the snippet may have been altered, or the visitors' browsers cannot measure \
                     them. Page speed cannot be diagnosed until they arrive.",
                );
                f.plays = plays(&["MEAS-RUM-WEB-VITALS"]);
                f.reach = Some(sessions);
                b.push(true, f);
            }
            if !input.frustration_opt_in {
                let mut f = finding(
                    "D-GATE-frustration",
                    Bucket::Measurement,
                    "Rage and dead clicks are off",
                    "Not collected: rage and dead clicks are an opt-in, off for this site. Turn \
                     them on in the analytics settings and re-copy the snippet to find the \
                     elements people click in frustration.",
                );
                f.plays = plays(&["MEAS-ERROR-AND-FRUSTRATION-CAPTURE"]);
                b.push(true, f);
            }
        }
        _ => {}
    }

    let seen: BTreeSet<&str> = input.events.iter().map(|e| e.name.as_str()).collect();
    let silent: Vec<&str> = input
        .code_events
        .iter()
        .map(String::as_str)
        .filter(|name| !seen.contains(name))
        .collect();
    if !silent.is_empty() && sessions >= MIN_SEGMENT_ENTRANTS {
        let mut f = finding(
            "D-CODE-silent",
            Bucket::Measurement,
            "Events in the code that never arrive",
            format!(
                "{} event(s) are sent from the code but none arrived in 28 days: {}.",
                silent.len(),
                silent
                    .iter()
                    .take(6)
                    .map(|s| format!("`{s}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        f.plays = plays(&["MEAS-COLLECTION-HEALTH"]);
        f.reach = Some(sessions);
        b.push(true, f);
    }

    // ── Traffic ─────────────────────────────────────────────────────────────
    let trend_ci = count_ratio_ci(cur.sessions, prior.sessions);
    if cur.sessions > 0 || prior.sessions > 0 {
        let change = match (cur.sessions, prior.sessions) {
            (_, 0) => "with no traffic in the prior 28 days to compare".to_string(),
            (c, p) => {
                let pct = (c as f64 / p as f64 - 1.0) * 100.0;
                match trend_ci {
                    Some((lo, hi)) => format!(
                        "{:+.0}% (ratio 95% interval {:.2}–{:.2}×{})",
                        pct,
                        lo,
                        hi,
                        if lo > 1.0 {
                            ", a real rise"
                        } else if hi < 1.0 {
                            ", a real fall"
                        } else {
                            ", within noise"
                        }
                    ),
                    None => format!("{pct:+.0}%"),
                }
            }
        };
        let mut f = finding(
            "D-TREND-sessions",
            Bucket::Traffic,
            "Sessions, last 28 days vs the 28 before",
            format!(
                "{} sessions ({} pageviews) vs {} before: {change}.",
                fmt_count(cur.sessions),
                fmt_count(cur.pageviews),
                fmt_count(prior.sessions)
            ),
        );
        f.reach = Some(cur.sessions);
        b.push(true, f);
    }

    let mut sources = input.sources.clone();
    sources.sort_by(|a, b| b.sessions.cmp(&a.sessions).then(a.key.cmp(&b.key)));
    if sessions >= MIN_SEGMENT_ENTRANTS && !sources.is_empty() {
        let mix = sources
            .iter()
            .take(3)
            .map(|s| {
                let bounce = rate(s.bounced, s.sessions).map(fmt_pct).unwrap_or_default();
                let conv = if goal.is_some() {
                    rate(s.converted, s.sessions)
                        .map(|c| format!(", converts {}", fmt_pct(c)))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                format!(
                    "{} {} ({} of sessions, bounce {bounce}{conv})",
                    s.key,
                    fmt_count(s.sessions),
                    fmt_pct(s.sessions as f64 / sessions as f64)
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let mut f = finding(
            "D-SOURCE-mix",
            Bucket::Traffic,
            "Where sessions come from",
            format!("Top first-touch sources: {mix}."),
        );
        f.reach = Some(sessions);
        b.push(true, f);
    }
    if let Some((row, seg, rest, lost)) = worst_segment(
        &sources,
        sessions,
        |r: &SegmentRow| r.bounced,
        Improves::Down,
    ) {
        let mut f = finding(
            format!("D-SOURCE-{}", slug(&row.key)),
            Bucket::Traffic,
            format!("{} brings visitors who leave", row.key),
            format!(
                "{} sessions from {} bounce at {} vs {} for the rest — about {:.0} more \
                 single-page visits per 28 days than the rest of the site would have.",
                fmt_count(row.sessions),
                row.key,
                fmt_pct(seg),
                fmt_pct(rest),
                lost
            ),
        );
        f.plays = plays(&["ACQ-MESSAGE-MATCH", "RET-COHORT-BY-SOURCE"]);
        f.opportunity = Some(lost);
        f.reach = Some(row.sessions);
        b.push(true, f);
    }

    // ── Activation / conversion ─────────────────────────────────────────────
    let conv_rate = rate(cur.converted, sessions);
    let conv_ci = wilson(cur.converted, sessions);
    let band = goal.and_then(|g| band_low(g.kind));
    let below_band = match (band, conv_ci) {
        (Some((low, _)), Some((_, hi))) => cur.converted >= MIN_CONVERSIONS && hi < low,
        _ => false,
    };
    if let (Some(g), Some(r), Some((lo, hi))) = (goal, conv_rate, conv_ci) {
        if cur.converted > 0 {
            let prior_part = match (
                rate(prior.converted, prior.sessions),
                wilson(prior.converted, prior.sessions),
            ) {
                (Some(pr), Some((plo, phi))) if prior.converted > 0 => format!(
                    "; the 28 days before: {} ({})",
                    fmt_pct(pr),
                    fmt_interval(plo, phi)
                ),
                _ => String::new(),
            };
            let band_part = match band {
                Some((_, label)) if below_band => format!(" — clearly below {label}"),
                Some((_, label)) => format!(" — not clearly below {label}"),
                None => String::new(),
            };
            let mut f = finding(
                "D-TREND-conversion",
                Bucket::Conversion,
                format!("Conversion to `{}`", g.event),
                format!(
                    "{} of {} sessions converted: {} (95% {}){prior_part}{band_part}.",
                    fmt_count(cur.converted),
                    fmt_count(sessions),
                    fmt_pct(r),
                    fmt_interval(lo, hi)
                ),
            );
            f.reach = Some(sessions);
            b.push(true, f);
        }
    }

    // Landing pages: sessions lost relative to a typical entry page (§7.2.3).
    // Sized on the Wilson LOWER bound of bounce, so a page is only charged for
    // the loss its own numbers are sure of.
    let mut page_bounces: Vec<f64> = input
        .entries
        .iter()
        .filter(|e| e.entries >= MIN_SEGMENT_ENTRANTS)
        .filter_map(|e| rate(e.bounced, e.entries))
        .collect();
    let site_bounce = rate(cur.bounced, sessions);
    let typical_bounce = if page_bounces.len() >= 3 {
        median(&mut page_bounces)
    } else {
        site_bounce
    };
    let mut entries: Vec<(&EntryRow, f64, (f64, f64))> = Vec::new();
    if let Some(typical) = typical_bounce {
        for entry in &input.entries {
            let Some((lo, hi)) = wilson(entry.bounced, entry.entries) else {
                continue;
            };
            let opportunity = entry.entries as f64 * (lo - typical).max(0.0);
            entries.push((entry, opportunity, (lo, hi)));
        }
    }
    entries.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    for (rank, (entry, opportunity, (lo, hi))) in
        entries.iter().take(MAX_ENTRY_FINDINGS).enumerate()
    {
        let reach = entry.entries as f64 / sessions.max(1) as f64;
        let bounce = entry.bounced as f64 / entry.entries as f64;
        let trend = match rate(entry.prior_bounced, entry.prior_entries) {
            Some(prior_bounce) if entry.prior_entries >= MIN_SEGMENT_ENTRANTS => format!(
                "; {} entries at {} bounce the 28 days before",
                fmt_count(entry.prior_entries),
                fmt_pct(prior_bounce)
            ),
            _ => String::new(),
        };
        let conv = match (goal, rate(entry.converted, entry.entries)) {
            (Some(_), Some(c)) => format!(", {} convert", fmt_pct(c)),
            _ => String::new(),
        };
        let mut f = finding(
            format!("D-ENTRY-{}", rank + 1),
            Bucket::Conversion,
            format!("Landing page {} loses visitors", entry.path),
            format!(
                "{} sessions land on {} ({} of sessions) and {} bounce (95% {}){conv}, vs a \
                 typical entry page's {} — about {:.0} single-page visits per 28 days beyond \
                 typical{trend}.",
                fmt_count(entry.entries),
                entry.path,
                fmt_pct(reach),
                fmt_pct(bounce),
                fmt_interval(*lo, *hi),
                fmt_pct(typical_bounce.unwrap_or(0.0)),
                opportunity
            ),
        );
        f.plays = plays(&["CRO-VALUE-PROP", "UX-FIRST-SCREEN", "CRO-PRIMARY-CTA"]);
        f.opportunity = Some(*opportunity);
        f.reach = Some(entry.entries);
        b.push(
            *opportunity >= 1.0 && entry.entries >= MIN_SEGMENT_ENTRANTS && reach >= MATERIAL_REACH,
            f,
        );
    }

    // Funnels (A.3 top_leak; A.6 abs loss).
    let mut leak_concentrated: Option<String> = None;
    for funnel in &input.funnels {
        let Some(first) = funnel.steps.first() else {
            continue;
        };
        if funnel.steps.len() < 2 {
            continue;
        }
        let mut losses: Vec<(usize, i64, f64)> = Vec::new();
        for i in 1..funnel.steps.len() {
            let prev = funnel.steps[i - 1].sessions;
            let here = funnel.steps[i].sessions;
            let lost = (prev - here).max(0);
            // Ranked by the Wilson UPPER bound of drop-off × entrants (A.3).
            let drop_hi = wilson(lost, prev).map(|(_, hi)| hi).unwrap_or(0.0);
            losses.push((i, lost, drop_hi * prev as f64));
        }
        let total_loss: i64 = losses.iter().map(|(_, l, _)| *l).sum();
        let Some(&(top, top_lost, _)) = losses
            .iter()
            .max_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
        else {
            continue;
        };
        let concentration = if total_loss > 0 {
            top_lost as f64 / total_loss as f64
        } else {
            0.0
        };
        let last = funnel.steps.last().map(|s| s.sessions).unwrap_or(0);
        let prev = funnel.steps[top - 1].sessions;
        let here = funnel.steps[top].sessions;
        let downstream = if here > 0 {
            last as f64 / here as f64
        } else {
            0.0
        };
        let key = format!("D-FUNNEL-{}-{}", slug(&funnel.name), top + 1);
        let timing = funnel.steps[top]
            .median_seconds_from_prev
            .map(|s| format!(", median {:.0}s between the two", s))
            .unwrap_or_default();
        let (lo, hi) = wilson(here, prev).unwrap_or((0.0, 0.0));
        let mut f = finding(
            key.clone(),
            Bucket::Conversion,
            format!("Biggest drop in the {} funnel", funnel.name),
            format!(
                "Of {} sessions at `{}`, {} reached `{}` ({}, 95% {}){timing}: step {} loses {} \
                 ({} of all loss in this funnel). {} of {} entrants finish ({}).",
                fmt_count(prev),
                funnel.steps[top - 1].label,
                fmt_count(here),
                funnel.steps[top].label,
                fmt_pct(here as f64 / prev.max(1) as f64),
                fmt_interval(lo, hi),
                top + 1,
                fmt_count(top_lost),
                fmt_pct(concentration),
                fmt_count(last),
                fmt_count(first.sessions),
                fmt_pct(last as f64 / first.sessions.max(1) as f64)
            ),
        );
        f.plays = plays(&[
            "QUAL-SESSION-REPLAY",
            "QUAL-EXIT-SURVEY",
            "CRO-FORM-VALIDATION",
        ]);
        // Conversions recoverable if this step lost nothing, at the
        // downstream rate it already has.
        f.opportunity = Some(top_lost as f64 * downstream);
        f.reach = Some(prev);
        let material = first.sessions >= MIN_SEGMENT_ENTRANTS && top_lost >= 5;
        if material && concentration >= LEAK_CONCENTRATION && leak_concentrated.is_none() {
            leak_concentrated = Some(key);
        }
        b.push(material, f);
    }

    // The device split itself, with its n and whether mobile and desktop
    // differ beyond noise (A.5; CRO-MOBILE-GAP).
    if let Some(devices) = &input.devices {
        device_mix(&mut b, devices, goal.is_some());
    }

    // Segment gaps on the goal (A.5): device when collected, country always.
    let mut segment_gap: Option<String> = None;
    let segment_sets: Vec<(&str, &[SegmentRow])> = {
        let mut sets: Vec<(&str, &[SegmentRow])> = vec![("COUNTRY", input.countries.as_slice())];
        if let Some(devices) = &input.devices {
            sets.insert(0, ("DEVICE", devices.as_slice()));
        }
        sets
    };
    for (dimension, rows) in segment_sets {
        let (metric, improves, what): (fn(&SegmentRow) -> i64, Improves, &str) = if goal.is_some() {
            (|r: &SegmentRow| r.converted, Improves::Up, "converts")
        } else {
            (|r: &SegmentRow| r.bounced, Improves::Down, "bounces")
        };
        if let Some((row, seg, rest, lost)) = worst_segment(rows, sessions, metric, improves) {
            let key = format!("D-{dimension}-{}", slug(&row.key));
            let mut f =
                finding(
                    key.clone(),
                    Bucket::Conversion,
                    format!("{} {what} far worse than the rest", row.key),
                    format!(
                    "{} sessions from {} {what} at {} vs {} for everyone else (intervals do not \
                     overlap) — about {:.0} {} per 28 days.",
                    fmt_count(row.sessions),
                    row.key,
                    fmt_pct(seg),
                    fmt_pct(rest),
                    lost,
                    if goal.is_some() { "lost conversions" } else { "extra bounces" }
                ),
                );
            f.plays = if dimension == "DEVICE" {
                plays(&["CRO-MOBILE-GAP", "UX-TOUCH-TARGETS"])
            } else {
                plays(&["CRO-CHECKOUT-PAYMENT-METHODS", "CRO-PRICING-TRANSPARENT"])
            };
            f.opportunity = Some(lost);
            f.reach = Some(row.sessions);
            if goal.is_some() && segment_gap.is_none() {
                segment_gap = Some(key);
            }
            b.push(true, f);
        }
    }

    // User-facing failures (§7.2.5): the fix-broken class, the highest prior
    // of anything a review can propose (A.6).
    for pair in pair_failures(&input.events) {
        let key = format!("D-FAIL-{}", slug(&pair.failed_event));
        match pair.fraction() {
            Some((failed, total)) => {
                let (lo, hi) = wilson(failed, total).unwrap_or((0.0, 0.0));
                let mut f = finding(
                    key,
                    Bucket::Conversion,
                    format!("`{}` fails often", pair.failed_event),
                    format!(
                        "`{}` fired {} times against {} `{}` ({}: {}, 95% {}) across {} sessions — a \
                         broken step, the class of fix with the highest prior of success.",
                        pair.failed_event,
                        fmt_count(pair.failed),
                        fmt_count(pair.base_count),
                        pair.base_event.as_deref().unwrap_or("attempts"),
                        if pair.base == FailureBase::Successes {
                            "failure rate of all outcomes"
                        } else {
                            "failure rate of attempts"
                        },
                        fmt_pct(failed as f64 / total.max(1) as f64),
                        fmt_interval(lo, hi),
                        fmt_count(pair.failed_sessions)
                    ),
                );
                f.opportunity = Some(failed as f64);
                f.plays = plays(&FAILURE_PLAYS);
                f.reach = Some(pair.failed_sessions);
                b.push(
                    pair.failed >= FAILURE_MIN_COUNT && lo >= FAILURE_RATE_FLOOR,
                    f,
                );
            }
            None => {
                let mut f = finding(
                    key,
                    Bucket::Conversion,
                    format!("`{}` is firing", pair.failed_event),
                    format!(
                        "`{}` fired {} times in {} sessions; there is no matching attempt or \
                         success event to turn that into a rate.",
                        pair.failed_event,
                        fmt_count(pair.failed),
                        fmt_count(pair.failed_sessions)
                    ),
                );
                f.opportunity = Some(pair.failed as f64);
                f.plays = plays(&FAILURE_PLAYS);
                f.reach = Some(pair.failed_sessions);
                b.push(pair.failed >= FAILURE_MIN_COUNT, f);
            }
        }
    }

    // Snippet v3: page speed, breakage, engagement and frustration on key
    // pages (§7.7, playbook PERF-* / UX-*).
    if let Some(t) = &input.telemetry {
        vitals_findings(&mut b, t);
        error_findings(&mut b, t, goal.is_some());
        engagement_findings(&mut b, t);
        frustration_findings(&mut b, t);
    }

    // ── Retention ───────────────────────────────────────────────────────────
    let cohort_rows = cohorts(&input.users, 7);
    let flattening = retention_flattening(&cohort_rows);
    if !retention_blind {
        let pooled = pooled_retention(&cohort_rows);
        let new_users: i64 = cohort_rows.iter().map(|c| c.size).sum();
        let weeks = pooled
            .iter()
            .enumerate()
            .filter(|(_, (_, n))| *n > 0)
            .map(|(k, (r, n))| {
                let (lo, hi) = wilson(*r, *n).unwrap_or((0.0, 0.0));
                format!(
                    "week {}: {} ({})",
                    k + 1,
                    fmt_pct(*r as f64 / *n as f64),
                    fmt_interval(lo, hi)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let verdict = match flattening {
            Some(true) => " The curve flattens by week 3.".to_string(),
            Some(false) => {
                " The curve is still falling at week 3 — users are not staying.".to_string()
            }
            None => format!(
                " Too few users per weekly cohort (under {RETENTION_MIN_COHORT}) to read a curve; \
                 treat these as directional."
            ),
        };
        let mut f = finding(
            "D-RET-cohorts",
            Bucket::Retention,
            "Do identified users come back?",
            format!(
                "{} identified users active in 28 days; {} first seen in the last 8 weeks. \
                 Active again after their first week — {}.{verdict}",
                fmt_count(input.identified_users),
                fmt_count(new_users),
                if weeks.is_empty() {
                    "not enough follow-up yet".to_string()
                } else {
                    weeks
                }
            ),
        );
        f.plays = plays(&[
            "RET-DEFINE-ACTIVATION",
            "RET-TIME-TO-VALUE",
            "RET-COHORT-BY-SOURCE",
        ]);
        f.reach = Some(input.identified_users);
        b.push(input.identified_users >= 10 || new_users >= 10, f);
    }

    // ── Power floors (MEAS-SMALL-SAMPLE-RULES) ──────────────────────────────
    let mut power = Vec::new();
    if sessions > 0 {
        power.push(PowerFloor {
            key: "D-POWER-sessions".into(),
            metric: "sessions".into(),
            scope: "site".into(),
            n: sessions,
            baseline: sessions as f64,
            mde_rel: count_mde(sessions),
        });
    }
    if let Some(bounce) = site_bounce {
        power.push(PowerFloor {
            key: "D-POWER-bounce".into(),
            metric: "bounce_rate".into(),
            scope: "site".into(),
            n: sessions,
            baseline: bounce,
            mde_rel: rate_mde(bounce, sessions, Improves::Down),
        });
    }
    if let (Some(g), Some(r)) = (goal, conv_rate) {
        power.push(PowerFloor {
            key: "D-POWER-conversion".into(),
            metric: format!("conversion_rate:{}", g.event),
            scope: "site".into(),
            n: sessions,
            baseline: r,
            mde_rel: rate_mde(r, sessions, Improves::Up),
        });
    }
    if let Some(top) = input.entries.iter().max_by_key(|e| e.entries) {
        if let Some(r) = rate(top.bounced, top.entries) {
            power.push(PowerFloor {
                key: "D-POWER-entry".into(),
                metric: "bounce_rate".into(),
                scope: format!("entry {}", top.path),
                n: top.entries,
                baseline: r,
                mde_rel: rate_mde(r, top.entries, Improves::Down),
            });
        }
    }

    // ── Bottleneck (A.3, first matching rule wins) ──────────────────────────
    let blocking: Vec<String> = b
        .findings
        .iter()
        .filter(|f| f.blocking)
        .map(|f| f.key.clone())
        .collect();
    let too_small = sessions < MIN_SESSIONS || (goal.is_some() && cur.converted < MIN_CONVERSIONS);
    let trend_falling = trend_ci.is_some_and(|(_, hi)| hi < 1.0);
    let mut matched: Vec<(Bucket, &str, String, Vec<String>)> = Vec::new();
    if !blocking.is_empty() || goal_blocking {
        matched.push((
            Bucket::Measurement,
            "R0_measurement",
            "The numbers cannot be trusted or cannot answer the question yet; fix measurement \
             before anything else."
                .to_string(),
            blocking.clone(),
        ));
    }
    if too_small {
        let summary = if sessions < MIN_SESSIONS {
            format!(
                "{} sessions in 28 days is too few to learn from quantitatively; more qualified \
                 traffic, plus watching real sessions, comes first.",
                fmt_count(sessions)
            )
        } else {
            format!(
                "{} conversions in 28 days is too few to learn from; more qualified traffic comes \
                 first.",
                fmt_count(cur.converted)
            )
        };
        let mut evidence = vec!["D-TREND-sessions".to_string()];
        if sessions < MIN_SESSIONS && sessions > 0 {
            evidence.push("D-GATE-volume".to_string());
        }
        matched.push((Bucket::Traffic, "R1_too_small_to_learn", summary, evidence));
    }
    if flattening == Some(false) {
        matched.push((
            Bucket::Retention,
            "R2_retention",
            "Identified users keep falling away after week 2: acquiring more of them is a cost \
             until they stay."
                .to_string(),
            vec!["D-RET-cohorts".to_string()],
        ));
    }
    if goal.is_some() {
        if let Some(key) = leak_concentrated
            .clone()
            .filter(|_| below_band || segment_gap.is_some())
        {
            let mut evidence = vec![key];
            evidence.push("D-TREND-conversion".to_string());
            if let Some(gap) = &segment_gap {
                evidence.push(gap.clone());
            }
            matched.push((
                Bucket::Conversion,
                "R4_conversion_concentrated",
                "One funnel step loses most of the people who start it, and conversion is \
                 measurably weak; fix that step first."
                    .to_string(),
                evidence,
            ));
        } else if below_band {
            matched.push((
                Bucket::Conversion,
                "R5_conversion_diffuse",
                "Conversion is clearly below the reference band with no single leaking step — \
                 usually the offer, positioning or audience, not page friction."
                    .to_string(),
                vec!["D-TREND-conversion".to_string()],
            ));
        }
    }
    if sessions < TRAFFIC_OK || trend_falling {
        matched.push((
            Bucket::Traffic,
            "R6_traffic",
            if trend_falling {
                "Sessions are measurably falling against the prior 28 days; traffic is the \
                 constraint."
                    .to_string()
            } else {
                format!(
                    "{} sessions in 28 days is under {}: more qualified traffic is the constraint.",
                    fmt_count(sessions),
                    fmt_count(TRAFFIC_OK)
                )
            },
            vec!["D-TREND-sessions".to_string()],
        ));
    }

    let bottleneck = match matched.first() {
        Some((bucket, rule, summary, evidence)) => {
            let mut secondary: Vec<Bucket> = Vec::new();
            for (other, _, _, _) in matched.iter().skip(1) {
                if other != bucket && !secondary.contains(other) {
                    secondary.push(*other);
                }
            }
            Bottleneck {
                bucket: Some(*bucket),
                rule: rule.to_string(),
                summary: summary.clone(),
                evidence: evidence.clone(),
                secondary,
            }
        }
        None => Bottleneck {
            bucket: None,
            rule: "R7_healthy".to_string(),
            summary: "No single constraint: run bold experiments on the largest leak and keep \
                      growing acquisition."
                .to_string(),
            evidence: Vec::new(),
            secondary: Vec::new(),
        },
    };

    let mut findings = b.findings;
    findings.sort_by_key(|f| f.bucket);

    Diagnosis {
        version: DIAGNOSIS_VERSION,
        window_start: input.window_start.clone(),
        window_end: input.window_end.clone(),
        prior_start: input.prior_start.clone(),
        data_through: input.data_through.clone(),
        sessions,
        prior_sessions: prior.sessions,
        goal: GoalStatus {
            event: goal.map(|g| g.event.clone()),
            source: goal.map(|g| g.source.clone()),
            confidence: goal.map(|g| g.confidence.clone()),
            conversions: cur.converted,
        },
        bottleneck,
        findings,
        power,
        omitted: b.omitted,
    }
}

/// The diagnosis as the generation prompt reads it: its own data section,
/// every finding behind a `D-*` key the advice must cite.
pub fn render_diagnosis(d: &Diagnosis) -> String {
    let mut out = String::from(
        "DIAGNOSIS — computed deterministically from this project's analytics, no model \
         involved. Ground every action in it and cite the [D-*] keys you rely on.\n",
    );
    out.push_str(&format!(
        "Window: {} → {} (28 days) compared with the 28 days from {}. Data through {}.\n",
        day(&d.window_start),
        day(&d.window_end),
        day(&d.prior_start),
        d.data_through.as_deref().unwrap_or("no events yet"),
    ));
    match (&d.goal.event, &d.goal.source, &d.goal.confidence) {
        (Some(event), Some(source), Some(confidence)) => out.push_str(&format!(
            "Primary goal: `{event}` ({source}, {confidence} confidence), {} conversions in the window.\n",
            fmt_count(d.goal.conversions)
        )),
        _ => out.push_str("Primary goal: none identified — conversion cannot be diagnosed yet.\n"),
    }
    let bottleneck = match d.bottleneck.bucket {
        Some(bucket) => bucket.label().to_uppercase(),
        None => "NONE".to_string(),
    };
    out.push_str(&format!(
        "BOTTLENECK: {bottleneck} ({}) — {}",
        d.bottleneck.rule, d.bottleneck.summary
    ));
    if !d.bottleneck.evidence.is_empty() {
        out.push_str(&format!(" [{}]", d.bottleneck.evidence.join(", ")));
    }
    out.push('\n');
    if !d.bottleneck.secondary.is_empty() {
        out.push_str(&format!(
            "Also limiting: {}.\n",
            d.bottleneck
                .secondary
                .iter()
                .map(|b| b.label())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for bucket in Bucket::ALL {
        out.push_str(&format!("\n{}\n", bucket.label().to_uppercase()));
        let mut any = false;
        for f in d.findings_in(bucket) {
            any = true;
            out.push_str(&format!("- [{}] {}: {}", f.key, f.title, f.detail));
            if !f.plays.is_empty() {
                out.push_str(&format!(" (plays: {})", f.plays.join(", ")));
            }
            out.push('\n');
        }
        if !any {
            let why = match bucket {
                Bucket::Conversion if d.goal.event.is_none() => {
                    "not diagnosable without a goal event — see [D-GATE-goal]"
                }
                Bucket::Retention if d.finding("D-GATE-identity").is_some() => {
                    "not measurable — see [D-GATE-identity]"
                }
                _ => "nothing material",
            };
            out.push_str(&format!("- ({why})\n"));
        }
    }
    if !d.power.is_empty() {
        out.push_str(
            "\nPOWER — the smallest change each metric could show, 28 days vs 28 (α .05, power \
             .8). Do not promise or target a change smaller than this; it will not be visible:\n",
        );
        for p in &d.power {
            let base = if p.metric == "sessions" {
                fmt_count(p.baseline as i64)
            } else {
                fmt_pct(p.baseline)
            };
            let mde = p
                .mde_rel
                .map(|m| format!("±{} relative", fmt_pct(m)))
                .unwrap_or_else(|| "no change is detectable at this volume".to_string());
            out.push_str(&format!(
                "- [{}] {} ({}, {} over n={}): {mde}\n",
                p.key,
                p.metric,
                p.scope,
                base,
                fmt_count(p.n)
            ));
        }
    }
    if d.omitted > 0 {
        out.push_str(&format!(
            "\n{} further finding(s) were below materiality and are not listed.\n",
            d.omitted
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(event: &str, kind: GoalKind) -> Option<GoalRef> {
        Some(GoalRef {
            event: event.into(),
            source: "inferred".into(),
            confidence: "high".into(),
            kind,
        })
    }

    /// A live, healthy-looking base: collection fresh, no bots, identity sent.
    fn base() -> DiagnosisInput {
        DiagnosisInput {
            window_start: "2026-10-12T14:00:00.000Z".into(),
            window_end: "2026-11-09T14:00:00.000Z".into(),
            prior_start: "2026-09-14T14:00:00.000Z".into(),
            data_through: Some("2026-11-09T13:58:00.000Z".into()),
            hours_since_last_event: Some(0.1),
            current: PeriodTotals {
                sessions: 3000,
                pageviews: 7000,
                bounced: 1500,
                converted: 0,
            },
            prior: PeriodTotals {
                sessions: 2900,
                pageviews: 6800,
                bounced: 1450,
                converted: 0,
            },
            human_events: 9000,
            bot_events: 300,
            daily_pageviews: vec![250; 28],
            identified_users_ever: 50,
            identified_users: 40,
            devices: Some(Vec::new()),
            ..Default::default()
        }
    }

    fn ev(name: &str, sessions: i64, count: i64) -> EventRow {
        EventRow {
            name: name.into(),
            sessions,
            count,
        }
    }

    #[test]
    fn wilson_matches_the_playbooks_published_intervals() {
        // MEAS-SMALL-SAMPLE-RULES: 20/1,000 → 1.3%–3.1%; 10/500 → 1.1%–3.6%.
        let (lo, hi) = wilson(20, 1000).unwrap();
        assert!(
            (lo - 0.013).abs() < 0.001 && (hi - 0.031).abs() < 0.001,
            "{lo} {hi}"
        );
        let (lo, hi) = wilson(10, 500).unwrap();
        assert!(
            (lo - 0.011).abs() < 0.001 && (hi - 0.036).abs() < 0.001,
            "{lo} {hi}"
        );
        assert!(wilson(0, 0).is_none());
    }

    /// The power floor reproduces the playbook's computed MDE table row for
    /// row: n = 1,000 → 108% at 2%, 62% at 5%, 41% at 10%, 20% at 30%;
    /// n = 3,000 → 57% / 34% / 23% / 11%.
    #[test]
    fn the_power_floor_reproduces_the_playbooks_mde_table() {
        for (n, p, expected) in [
            (1000, 0.02, 1.08),
            (1000, 0.05, 0.62),
            (1000, 0.10, 0.41),
            (1000, 0.30, 0.20),
            (3000, 0.02, 0.57),
            (3000, 0.05, 0.34),
            (3000, 0.10, 0.23),
            (3000, 0.30, 0.11),
        ] {
            let mde = rate_mde(p, n, Improves::Up).unwrap();
            assert!(
                (mde - expected).abs() < 0.015,
                "n={n} p={p}: {mde} vs {expected}"
            );
        }
        // A downward change on a high rate (bounce) is detectable too, and a
        // tiny site cannot see anything at all.
        assert!(rate_mde(0.6, 2000, Improves::Down).unwrap() < 0.1);
        assert!(rate_mde(0.02, 20, Improves::Down).is_none());
        assert!(count_mde(1000).unwrap() < 0.2);
        assert!(count_mde(10).unwrap() > 1.0);
        assert!(count_mde(0).is_none());
    }

    #[test]
    fn funnels_are_detected_from_stems_and_the_shop_chain() {
        let events = vec![
            ev("signup_view", 88, 120),
            ev("signup_complete", 39, 39),
            ev("event_cta_impression", 2000, 28_074),
            ev("event_cta_click", 900, 4_490),
            ev("receipt_scan_failed", 4, 4),
            ev("receipt_scan_succeeded", 2, 2),
            ev("product_viewed", 300, 900),
            ev("cart_item_added", 40, 50),
            ev("order_completed", 9, 9),
            ev("scroll_depth", 2000, 20_000),
        ];
        let found = detect_funnels(&events, Some("signup_complete"));
        assert_eq!(
            found[0].steps,
            vec!["signup_view", "signup_complete"],
            "goal funnel first"
        );
        assert!(found
            .iter()
            .any(|f| f.steps == vec!["event_cta_impression", "event_cta_click"]));
        assert!(found.iter().any(|f| f.name == "checkout"
            && f.steps == vec!["product_viewed", "cart_item_added", "order_completed"]));
        // A failure is never a funnel step.
        assert!(found
            .iter()
            .all(|f| !f.steps.iter().any(|s| s.contains("failed"))));
        assert!(found.len() <= MAX_FUNNELS);
    }

    #[test]
    fn numbered_steps_order_by_number() {
        let events = vec![
            ev("onboarding_step_2", 40, 40),
            ev("onboarding_step_1", 90, 90),
            ev("onboarding_step_3", 10, 10),
        ];
        let found = detect_funnels(&events, None);
        assert_eq!(
            found[0].steps,
            vec![
                "onboarding_step_1",
                "onboarding_step_2",
                "onboarding_step_3"
            ]
        );
    }

    #[test]
    fn failure_rate_pairs_failed_with_attempted_or_succeeded() {
        let pairs = pair_failures(&[
            ev("receipt_scan_failed", 4, 4),
            ev("receipt_scan_succeeded", 2, 2),
            ev("event_save_failure", 30, 40),
            ev("event_save_attempt", 400, 459),
            ev("export_error", 5, 7),
        ]);
        let scan = pairs
            .iter()
            .find(|p| p.failed_event == "receipt_scan_failed")
            .unwrap();
        assert_eq!(scan.base, FailureBase::Successes);
        assert_eq!(scan.fraction(), Some((4, 6)));
        let save = pairs
            .iter()
            .find(|p| p.failed_event == "event_save_failure")
            .unwrap();
        assert_eq!(save.base, FailureBase::Attempts);
        assert_eq!(save.base_event.as_deref(), Some("event_save_attempt"));
        assert_eq!(save.fraction(), Some((40, 459)));
        let export = pairs
            .iter()
            .find(|p| p.failed_event == "export_error")
            .unwrap();
        assert_eq!(export.base, FailureBase::None);
        assert_eq!(export.fraction(), None);
    }

    fn user(first_week: i64, active: &[i64]) -> UserActivity {
        UserActivity {
            first_week,
            active_weeks: active.iter().copied().collect(),
        }
    }

    #[test]
    fn cohorts_count_only_new_users_and_only_weeks_that_happened() {
        let users = vec![
            user(0, &[0, 1, 2]),
            user(0, &[0]),
            user(6, &[6, 7]),
            user(-3, &[1, 2]), // first seen before the window: not a cohort member
        ];
        let rows = cohorts(&users, 7);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].week, 0);
        assert_eq!(rows[0].size, 2);
        assert_eq!(rows[0].retained, vec![1, 1, 0]);
        assert_eq!(rows[1].week, 6);
        assert_eq!(
            rows[1].retained,
            vec![1],
            "only one week of follow-up exists"
        );
    }

    #[test]
    fn retention_flattening_needs_big_cohorts_and_reads_the_week_three_drop() {
        let small = vec![
            CohortRow {
                week: 0,
                size: 50,
                retained: vec![20, 10, 5]
            };
            3
        ];
        assert_eq!(retention_flattening(&small), None);
        let flat = vec![
            CohortRow {
                week: 0,
                size: 300,
                retained: vec![90, 60, 58]
            };
            3
        ];
        assert_eq!(retention_flattening(&flat), Some(true));
        let falling = vec![
            CohortRow {
                week: 0,
                size: 300,
                retained: vec![90, 60, 20]
            };
            3
        ];
        assert_eq!(retention_flattening(&falling), Some(false));
    }

    /// The no-goal case: conversion is not diagnosed and a measurement
    /// finding says to add a goal. With enough traffic it is the bottleneck.
    #[test]
    fn without_a_goal_conversion_is_not_diagnosed_and_measurement_says_so() {
        let mut input = base();
        input.goal = None;
        let d = diagnose(&input);
        let gate = d.finding("D-GATE-goal").expect("a measurement finding");
        assert_eq!(gate.bucket, Bucket::Measurement);
        assert!(gate.plays.contains(&"MEAS-DEFINE-CONVERSION".to_string()));
        assert!(d.finding("D-TREND-conversion").is_none());
        assert_eq!(d.bottleneck.bucket, Some(Bucket::Measurement));
        assert_eq!(d.bottleneck.rule, "R0_measurement");
        let text = render_diagnosis(&d);
        assert!(
            text.contains("not diagnosable without a goal event"),
            "{text}"
        );
        assert!(d
            .power
            .iter()
            .all(|p| !p.metric.starts_with("conversion_rate")));
    }

    /// The no-`user_id` case, in the owner's words.
    #[test]
    fn without_user_id_retention_is_reported_unmeasurable_as_a_measurement_finding() {
        let mut input = base();
        input.identified_users_ever = 0;
        input.identified_users = 0;
        let d = diagnose(&input);
        let gate = d.finding("D-GATE-identity").unwrap();
        assert_eq!(gate.bucket, Bucket::Measurement);
        assert!(gate
            .detail
            .contains("Retention not measurable: the visitor hash rotates daily"));
        assert!(gate.detail.contains("identify"));
        assert!(
            d.finding("D-RET-cohorts").is_none(),
            "never estimated from anonymous data"
        );
        assert!(
            render_diagnosis(&d).contains("RETENTION\n- (not measurable — see [D-GATE-identity])")
        );
    }

    #[test]
    fn a_tiny_site_is_traffic_bound_and_says_nothing_is_measurable() {
        let mut input = base();
        input.current = PeriodTotals {
            sessions: 120,
            pageviews: 200,
            bounced: 80,
            converted: 3,
        };
        input.prior = PeriodTotals {
            sessions: 110,
            pageviews: 190,
            bounced: 70,
            converted: 2,
        };
        input.goal = goal("signup_completed", GoalKind::Signup);
        let d = diagnose(&input);
        assert_eq!(d.bottleneck.bucket, Some(Bucket::Traffic));
        assert_eq!(d.bottleneck.rule, "R1_too_small_to_learn");
        assert!(d.finding("D-GATE-volume").is_some());
        // The power floor says what is invisible at this volume.
        let conv = d
            .power
            .iter()
            .find(|p| p.key == "D-POWER-conversion")
            .unwrap();
        assert!(conv.mde_rel.is_none() || conv.mde_rel.unwrap() > 1.0);
    }

    #[test]
    fn stale_collection_and_bots_block_everything_else() {
        let mut input = base();
        input.goal = goal("order_completed", GoalKind::Purchase);
        input.current.converted = 60;
        input.hours_since_last_event = Some(100.0);
        input.bot_events = 9000;
        let d = diagnose(&input);
        assert_eq!(d.bottleneck.bucket, Some(Bucket::Measurement));
        assert!(d
            .bottleneck
            .evidence
            .contains(&"D-GATE-collection".to_string()));
        assert!(d.bottleneck.evidence.contains(&"D-GATE-bots".to_string()));
        assert!(d.finding("D-GATE-bots").unwrap().blocking);
    }

    #[test]
    fn a_concentrated_leak_below_band_is_a_conversion_bottleneck() {
        let mut input = base();
        input.goal = goal("order_completed", GoalKind::Purchase);
        // 0.6% purchase conversion: whole interval under the 1.3% band.
        input.current.converted = 18;
        input.funnels = vec![FunnelRow {
            name: "checkout".into(),
            steps: vec![
                FunnelStepRow {
                    label: "product_viewed".into(),
                    sessions: 600,
                    median_seconds_from_prev: None,
                },
                FunnelStepRow {
                    label: "cart_item_added".into(),
                    sessions: 120,
                    median_seconds_from_prev: Some(40.0),
                },
                FunnelStepRow {
                    label: "order_completed".into(),
                    sessions: 18,
                    median_seconds_from_prev: Some(300.0),
                },
            ],
        }];
        let d = diagnose(&input);
        assert_eq!(
            d.bottleneck.bucket,
            Some(Bucket::Conversion),
            "{:?}",
            d.bottleneck
        );
        assert_eq!(d.bottleneck.rule, "R4_conversion_concentrated");
        let leak = d
            .finding("D-FUNNEL-checkout-2")
            .expect("the product → cart step leaks most");
        assert!(leak.detail.contains("loses 480"), "{}", leak.detail);
        assert!(d
            .bottleneck
            .evidence
            .contains(&"D-FUNNEL-checkout-2".to_string()));
        assert!(d
            .finding("D-TREND-conversion")
            .unwrap()
            .detail
            .contains("clearly below"));
    }

    #[test]
    fn conversion_below_band_without_a_concentrated_leak_is_diffuse() {
        let mut input = base();
        input.goal = goal("order_completed", GoalKind::Purchase);
        input.current.converted = 15;
        let d = diagnose(&input);
        assert_eq!(d.bottleneck.rule, "R5_conversion_diffuse");
    }

    #[test]
    fn healthy_conversion_on_small_traffic_is_a_traffic_bottleneck() {
        let mut input = base();
        input.current.sessions = 800;
        input.current.bounced = 400;
        input.prior.sessions = 780;
        input.goal = goal("signup_completed", GoalKind::Signup);
        input.current.converted = 60; // 7.5%, above the 2.5% low end
        let d = diagnose(&input);
        assert_eq!(d.bottleneck.bucket, Some(Bucket::Traffic));
        assert_eq!(d.bottleneck.rule, "R6_traffic");
    }

    #[test]
    fn healthy_and_large_names_no_single_bottleneck() {
        let mut input = base();
        input.goal = goal("signup_completed", GoalKind::Signup);
        input.current.converted = 300;
        let d = diagnose(&input);
        assert_eq!(d.bottleneck.bucket, None);
        assert_eq!(d.bottleneck.rule, "R7_healthy");
        assert!(render_diagnosis(&d).contains("BOTTLENECK: NONE"));
    }

    #[test]
    fn retention_that_keeps_falling_is_the_retention_bottleneck() {
        let mut input = base();
        input.goal = goal("signup_completed", GoalKind::Signup);
        input.current.converted = 300;
        let mut users = Vec::new();
        for week in 0..3 {
            for i in 0..300 {
                let mut active = vec![week];
                if i < 90 {
                    active.push(week + 1);
                }
                if i < 60 {
                    active.push(week + 2);
                }
                if i < 15 {
                    active.push(week + 3);
                }
                users.push(user(week, &active));
            }
        }
        input.users = users;
        let d = diagnose(&input);
        assert_eq!(d.bottleneck.bucket, Some(Bucket::Retention));
        assert!(d
            .finding("D-RET-cohorts")
            .unwrap()
            .detail
            .contains("still falling"));
    }

    /// Opportunity is sized in absolute sessions, not by the worst rate: a
    /// 90% bounce on a page 20 people see loses less than 70% on one 2,000
    /// people see (A.0.3).
    #[test]
    fn entry_page_opportunity_ranks_lost_sessions_not_the_worst_rate() {
        let mut input = base();
        input.entries = vec![
            EntryRow {
                path: "/tiny".into(),
                entries: 20,
                bounced: 18,
                ..Default::default()
            },
            EntryRow {
                path: "/blog/big".into(),
                entries: 2000,
                bounced: 1400,
                ..Default::default()
            },
            EntryRow {
                path: "/".into(),
                entries: 600,
                bounced: 240,
                ..Default::default()
            },
            EntryRow {
                path: "/pricing".into(),
                entries: 300,
                bounced: 120,
                ..Default::default()
            },
        ];
        let d = diagnose(&input);
        let first = d.finding("D-ENTRY-1").expect("the big page leads");
        assert!(first.detail.contains("/blog/big"), "{}", first.detail);
        assert!(first.opportunity.unwrap() > 300.0);
        // /tiny is under the reach and entrant floors: counted, not shown.
        assert!(d.findings.iter().all(|f| !f.detail.contains("/tiny")));
        assert!(d.omitted > 0);
    }

    #[test]
    fn a_failure_rate_is_a_material_conversion_finding() {
        let mut input = base();
        input.events = vec![
            ev("receipt_scan_failed", 4, 40),
            ev("receipt_scan_succeeded", 20, 20),
        ];
        let d = diagnose(&input);
        let f = d.finding("D-FAIL-receipt-scan-failed").unwrap();
        assert_eq!(f.bucket, Bucket::Conversion);
        assert!(f.detail.contains("67%"), "{}", f.detail);
    }

    #[test]
    fn a_source_gap_needs_share_entrants_and_non_overlapping_intervals() {
        let mut input = base();
        input.sources = vec![
            SegmentRow {
                key: "google / organic".into(),
                sessions: 1500,
                bounced: 1200,
                converted: 0,
            },
            SegmentRow {
                key: "direct / none".into(),
                sessions: 1000,
                bounced: 200,
                converted: 0,
            },
            SegmentRow {
                key: "bing / organic".into(),
                sessions: 20,
                bounced: 20,
                converted: 0,
            },
        ];
        let d = diagnose(&input);
        assert!(d.finding("D-SOURCE-google-organic").is_some());
        assert!(
            d.finding("D-SOURCE-bing-organic").is_none(),
            "too few sessions to call"
        );
        assert!(d.finding("D-SOURCE-mix").is_some());
    }

    #[test]
    fn missing_device_class_is_said_not_guessed() {
        let mut input = base();
        input.devices = None;
        let d = diagnose(&input);
        assert!(d
            .finding("D-GATE-device")
            .unwrap()
            .detail
            .contains("not collected yet"));
    }

    #[test]
    fn code_events_that_never_arrive_are_flagged() {
        let mut input = base();
        input.events = vec![ev("signup_view", 50, 60)];
        input.code_events = vec!["signup_view".into(), "signup_completed".into()];
        let d = diagnose(&input);
        let f = d.finding("D-CODE-silent").unwrap();
        assert!(f.detail.contains("`signup_completed`"));
        assert!(!f.detail.contains("`signup_view`"));
    }

    #[test]
    fn the_render_groups_by_bucket_names_the_bottleneck_and_states_power() {
        let mut input = base();
        input.goal = goal("signup_completed", GoalKind::Signup);
        input.current.converted = 300;
        let d = diagnose(&input);
        let text = render_diagnosis(&d);
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}\n{text}"))
        };
        assert!(at("DIAGNOSIS") < at("BOTTLENECK:"));
        assert!(at("\nTRAFFIC\n") < at("\nACTIVATION / CONVERSION\n"));
        assert!(at("\nACTIVATION / CONVERSION\n") < at("\nRETENTION\n"));
        assert!(at("\nRETENTION\n") < at("\nMEASUREMENT\n"));
        assert!(text.contains("[D-TREND-sessions]"));
        assert!(text.contains("[D-POWER-conversion]"));
        assert!(text.contains("Window: 2026-10-12 → 2026-11-09"));
        // The stored form round-trips.
        let json = serde_json::to_string(&d).unwrap();
        let back: Diagnosis = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
    }
    // ── Snippet v3 signals ──────────────────────────────────────────────────

    #[test]
    fn p75_is_nearest_rank_with_an_order_statistic_interval() {
        let samples: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(p75(&samples), Some((75.0, 66.0, 84.0)));
        assert_eq!(p75(&[5.0]), Some((5.0, 5.0, 5.0)));
        assert_eq!(p75(&[]), None);
        assert_eq!(p75(&[f64::NAN]), None);
    }

    fn row(key: &str, sessions: i64, converted: i64) -> SegmentRow {
        SegmentRow {
            key: key.into(),
            sessions,
            bounced: sessions / 2,
            converted,
        }
    }

    #[test]
    fn the_device_split_states_its_n_and_whether_the_gap_is_significant() {
        let mut input = base();
        input.goal = goal("signup_completed", GoalKind::Signup);
        input.current.converted = 52;
        input.devices = Some(vec![row("mobile", 1200, 12), row("desktop", 800, 40)]);
        let d = diagnose(&input);
        let mix = d
            .finding("D-DEVICE-mix")
            .expect("the split is always stated");
        assert_eq!(mix.bucket, Bucket::Conversion);
        assert!(mix.detail.contains("n = 2,000"), "{}", mix.detail);
        assert!(mix
            .detail
            .contains("mobile 1,200 (60% of sessions) converts 1.0%"));
        assert!(mix.detail.contains("gap is significant"), "{}", mix.detail);
        assert!(mix.plays.contains(&"CRO-MOBILE-GAP".to_string()));
        assert_eq!(mix.reach, Some(2000));

        input.devices = Some(vec![row("mobile", 100, 3), row("desktop", 100, 4)]);
        let d = diagnose(&input);
        let mix = d.finding("D-DEVICE-mix").unwrap();
        assert!(mix.detail.contains("within noise"), "{}", mix.detail);
        assert!(mix.plays.is_empty());

        // Collected but too few to read: counted, not shown; and no gate.
        input.devices = Some(vec![row("mobile", 10, 0)]);
        let d = diagnose(&input);
        assert!(d.finding("D-DEVICE-mix").is_none());
        assert!(d.finding("D-GATE-device").is_none());
    }

    #[test]
    fn v3_signals_not_collected_are_gates_that_say_install_snippet_v3() {
        let mut input = base();
        input.telemetry = None;
        let d = diagnose(&input);
        let gate = d.finding("D-GATE-v3").expect("not collected is said");
        assert_eq!(gate.bucket, Bucket::Measurement);
        assert!(!gate.blocking);
        assert!(gate.title.contains("install snippet v3"));
        assert!(gate
            .detail
            .contains("Core Web Vitals, JS errors and engagement time"));
        assert!(gate.plays.contains(&"MEAS-RUM-WEB-VITALS".to_string()));
        assert!(!gate.detail.contains("rage"));
        input.frustration_opt_in = true;
        assert!(diagnose(&input)
            .finding("D-GATE-v3")
            .unwrap()
            .detail
            .contains("rage and dead clicks this site has opted into"));
        assert!(d.finding("D-GATE-frustration").is_none(), "v3 covers it");

        // v3 live, but no vitals and rage/dead clicks not opted into.
        input.frustration_opt_in = false;
        input.telemetry = Some(Telemetry::default());
        let d = diagnose(&input);
        assert!(d.finding("D-GATE-v3").is_none());
        assert!(d.finding("D-GATE-vitals").is_some());
        let off = d.finding("D-GATE-frustration").unwrap();
        assert!(off.detail.starts_with("Not collected"), "{}", off.detail);
        input.frustration_opt_in = true;
        assert!(diagnose(&input).finding("D-GATE-frustration").is_none());
    }

    fn vitals(scope: &str, lcp: Vec<f64>, inp: Vec<f64>, cls: Vec<f64>) -> VitalsSamples {
        VitalsSamples {
            scope: scope.into(),
            lcp_ms: lcp,
            inp_ms: inp,
            cls,
        }
    }

    #[test]
    fn poor_web_vitals_on_a_page_are_a_finding_with_n_and_significance() {
        let mut input = base();
        let slow: Vec<f64> = (0..200).map(|i| 3800.0 + f64::from(i) * 5.0).collect();
        let fine: Vec<f64> = (0..200).map(|i| 900.0 + f64::from(i)).collect();
        let shifty: Vec<f64> = [vec![0.05; 40], vec![0.12; 20]].concat();
        input.telemetry = Some(Telemetry {
            vitals_site: vec![
                vitals(
                    "all",
                    [slow.clone(), fine.clone()].concat(),
                    vec![120.0; 300],
                    vec![0.02; 400],
                ),
                vitals("mobile", slow.clone(), vec![150.0; 150], vec![0.02; 200]),
            ],
            vitals_pages: vec![
                vitals("/pricing", slow.clone(), vec![150.0; 40], vec![0.01; 40]),
                vitals("/", fine.clone(), vec![90.0; 100], shifty),
                vitals("/rare", vec![9000.0; 10], vec![], vec![]),
            ],
            ..Default::default()
        });
        input.frustration_opt_in = true;
        let d = diagnose(&input);

        let site = d.finding("D-VITALS-site").expect("the site-wide p75s");
        assert!(
            site.detail.contains("Site-wide over 400 page loads"),
            "{}",
            site.detail
        );
        assert!(
            site.detail.contains("By device: mobile LCP"),
            "{}",
            site.detail
        );

        let pricing = d.finding("D-CWV-pricing").expect("slow LCP on /pricing");
        assert_eq!(pricing.bucket, Bucket::Conversion);
        assert!(
            pricing.title.contains("poor on /pricing (LCP)"),
            "{}",
            pricing.title
        );
        assert!(
            pricing.detail.contains("over 200 loads"),
            "{}",
            pricing.detail
        );
        assert!(
            pricing.detail.contains("(significant)"),
            "{}",
            pricing.detail
        );
        assert!(pricing.plays.contains(&"PERF-LCP-TRIAGE".to_string()));
        assert_eq!(pricing.reach, Some(200));

        // CLS p75 0.12 over 60 loads: needs improvement, but the interval
        // reaches good, so it says it is not yet significant.
        let home = d.finding("D-CWV-root").expect("layout shift on /");
        assert!(
            home.title.contains("need improvement on / (CLS)"),
            "{}",
            home.title
        );
        assert!(
            home.detail.contains("not yet significant"),
            "{}",
            home.detail
        );
        assert!(home.plays.contains(&"PERF-CLS-RESERVE-SPACE".to_string()));
        assert!(d.finding("D-CWV-rare").is_none(), "10 loads is too few");
        assert!(d.finding("D-GATE-vitals").is_none());
    }

    fn error_page(sessions: i64, converted: i64, err: i64, err_conv: i64) -> ErrorPage {
        ErrorPage {
            path: "/checkout".into(),
            sessions,
            converted,
            error_sessions: err,
            error_converted: err_conv,
            errors: err * 2,
            top_message: Some("Cannot read properties of undefined (reading 'map')".into()),
        }
    }

    #[test]
    fn js_errors_on_a_page_whose_sessions_convert_less_are_a_finding() {
        let mut input = base();
        input.goal = goal("order_completed", GoalKind::Purchase);
        input.current.converted = 90;
        input.telemetry = Some(Telemetry {
            errors: vec![
                error_page(500, 40, 100, 0),
                ErrorPage {
                    path: "/about".into(),
                    ..error_page(300, 3, 2, 0)
                },
            ],
            ..Default::default()
        });
        let d = diagnose(&input);
        let f = d.finding("D-JSERR-checkout").expect("errors on checkout");
        assert_eq!(
            f.title,
            "JS errors on /checkout in 20% of sessions, and those sessions convert less"
        );
        assert!(f.detail.contains("100 of 500 sessions"), "{}", f.detail);
        assert!(f.detail.contains("0.0% vs 10%"), "{}", f.detail);
        assert!(f.detail.contains("gap is significant"), "{}", f.detail);
        assert!(f.detail.contains("`Cannot read properties"), "{}", f.detail);
        assert!(f.plays.contains(&"UX-JS-ERRORS-FUNNEL".to_string()));
        assert!((f.opportunity.unwrap() - 10.0).abs() < 1e-9, "100 × 10%");
        assert!(
            d.finding("D-JSERR-about").is_none(),
            "2 sessions is under the floor"
        );

        // Without a goal the share is still reported, the comparison is not.
        input.goal = None;
        let d = diagnose(&input);
        let f = d.finding("D-JSERR-checkout").unwrap();
        assert!(!f.title.contains("convert less"));
        assert!(f.detail.contains("without a goal event"), "{}", f.detail);
    }

    #[test]
    fn low_engagement_on_a_key_page_states_its_n_and_significance() {
        let mut input = base();
        let mut active: Vec<f64> = vec![4_000.0; 70];
        active.extend(vec![60_000.0; 30]);
        input.telemetry = Some(Telemetry {
            engagement: vec![
                EngagementPage {
                    path: "/blog/launch".into(),
                    active_ms: active,
                    scroll: vec![30.0; 100],
                },
                EngagementPage {
                    path: "/docs".into(),
                    active_ms: vec![90_000.0; 80],
                    scroll: vec![85.0; 80],
                },
            ],
            ..Default::default()
        });
        let d = diagnose(&input);
        let f = d.finding("D-ENGAGE-blog-launch").expect("short visits");
        assert_eq!(f.title, "Low engagement on /blog/launch");
        assert!(f.detail.contains("Of 100 visits"), "{}", f.detail);
        assert!(f.detail.contains("70 had under 10 s"), "{}", f.detail);
        assert!(
            f.detail.contains("significantly more than half"),
            "{}",
            f.detail
        );
        assert!(f.detail.contains("median scroll depth 30%"), "{}", f.detail);
        assert!(f.plays.contains(&"UX-SCANNABLE-CONTENT".to_string()));
        assert!(
            d.finding("D-ENGAGE-docs").is_none(),
            "an engaged page is not a finding"
        );
    }

    #[test]
    fn frustration_hot_spots_need_ten_sessions_and_two_percent_of_the_page() {
        let mut input = base();
        input.frustration_opt_in = true;
        input.telemetry = Some(Telemetry {
            frustration: vec![
                FrustrationRow {
                    path: "/checkout".into(),
                    kind: "rage_click".into(),
                    element: "button[aria-label=\"Apply coupon\"]".into(),
                    sessions: 14,
                    clicks: 52,
                    page_sessions: 400,
                },
                FrustrationRow {
                    path: "/checkout".into(),
                    kind: "dead_click".into(),
                    element: "div[data-testid=\"total\"]".into(),
                    sessions: 10,
                    clicks: 11,
                    page_sessions: 400,
                },
                FrustrationRow {
                    path: "/".into(),
                    kind: "dead_click".into(),
                    element: "img[data-testid=\"hero\"]".into(),
                    sessions: 5,
                    clicks: 6,
                    page_sessions: 2000,
                },
            ],
            ..Default::default()
        });
        let d = diagnose(&input);
        let f = d.finding("D-FRUST-1").expect("the coupon button");
        assert_eq!(
            f.title,
            "Rage clicks on `button[aria-label=\"Apply coupon\"]` (/checkout)"
        );
        assert!(
            f.detail.contains("14 sessions (3.5% of 400"),
            "{}",
            f.detail
        );
        assert!(f.detail.contains("52 clicks"), "{}", f.detail);
        assert!(
            f.detail.contains("clearly above the 2% hot-spot bar"),
            "{}",
            f.detail
        );
        assert!(f.plays.contains(&"UX-FRUSTRATION-SIGNALS".to_string()));
        let dead = d.finding("D-FRUST-2").expect("the total, at the floor");
        assert!(dead.title.starts_with("Dead clicks on"), "{}", dead.title);
        assert!(
            dead.detail.contains("not yet significantly"),
            "{}",
            dead.detail
        );
        assert!(dead.plays.contains(&"CRO-PRIMARY-CTA".to_string()));
        assert!(
            d.findings.iter().all(|f| !f.title.contains("hero")),
            "5 sessions is under the floor"
        );
        assert!(d.finding("D-GATE-frustration").is_none());
    }

    #[test]
    fn snippet_telemetry_never_pairs_as_a_failure_or_forms_a_funnel() {
        let mut input = base();
        input.events = vec![
            ev("js_error", 40, 90),
            ev("engagement", 2000, 5000),
            ev("web_vitals", 1500, 1600),
            ev("rage_click", 20, 30),
            ev("dead_click", 20, 30),
        ];
        let d = diagnose(&input);
        assert!(d.findings.iter().all(|f| !f.key.starts_with("D-FAIL-")));
        assert!(pair_failures(&input.events).is_empty());
        assert!(detect_funnels(&input.events, None).is_empty());
    }
}
