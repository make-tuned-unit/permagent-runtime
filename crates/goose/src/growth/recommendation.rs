//! The analyst's output contract and its deterministic validation
//! (investigation §7.2 Stage C, §7.4).
//!
//! The model writes; this module decides what survives. Every recommendation
//! must rest on diagnosis keys that exist, follow playbook plays that exist,
//! say which bucket it serves, and carry a measurement plan whose baseline and
//! power floor come from the diagnosis rather than from the model. Anything
//! that fails is dropped and COUNTED, never silently repaired into something
//! the model did not say.
//!
//! Replaces `parse_actions` / `split_targeted`, which only checked that four
//! traffic metrics were named.

use super::diagnosis::{Bucket, Diagnosis, PowerFloor};
use super::metrics::{MetricScope, TargetDir, TargetMetric};
use super::playbook::{Playbook, SourceLink};
use crate::growth::store::ActionDetail;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

/// The most recommendations read from one reply.
pub const MAX_READ: usize = 12;
pub const TITLE_MAX_CHARS: usize = 200;
const TEXT_MAX_CHARS: usize = 2000;
const ARTIFACT_MAX_CHARS: usize = 6000;

/// What a measurement plan may name as its primary metric. Closed, like
/// `TargetMetric`, but wider: the four the sweep can judge today, plus the
/// conversion, funnel and retention metrics phase 4 will judge, plus
/// `event_count` (did the new events arrive) and `qualitative` (replays,
/// tests, interviews — for effects no number at this traffic can show).
pub const PLAN_METRICS: &[&str] = &[
    "pageviews",
    "sessions",
    "aeo_visits",
    "bounce_rate",
    "conversion_rate",
    "funnel_step_rate",
    "retention_d7",
    "event_count",
    "qualitative",
];

pub const CATEGORIES: &[&str] = &[
    "conversion",
    "activation",
    "retention",
    "ux",
    "performance",
    "acquisition",
    "measurement",
    "content",
    "seo",
    "aeo",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookRef {
    pub id: String,
    /// Why the model says this play applies here.
    #[serde(default)]
    pub claim: String,
    /// Filled from the playbook, never from the model.
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub grade: String,
    #[serde(default)]
    pub sources: Vec<SourceLink>,
}

/// A diagnosis finding as a card cites it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceRef {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Impact {
    /// Sessions per 28 days the change reaches — from the cited findings
    /// when they are sized, else the model's estimate capped at the site.
    #[serde(default)]
    pub reach: Option<f64>,
    #[serde(default)]
    pub lift_low: Option<f64>,
    #[serde(default)]
    pub lift_high: Option<f64>,
    /// Server-computed (`ranking::score`).
    #[serde(default)]
    pub score: Option<f64>,
    /// The Part C leverage factors that applied.
    #[serde(default)]
    pub leverage: Vec<String>,
    #[serde(default)]
    pub leverage_score: i32,
    /// needle_moving | worthwhile | minor.
    #[serde(default)]
    pub class: String,
    /// The confidence factor the score used (0..1).
    #[serde(default)]
    pub confidence_factor: Option<f64>,
    /// The measurability multiplier the score used.
    #[serde(default)]
    pub measurability: Option<f64>,
    /// What past predictions in this category or play did to the score:
    /// present only when it damped it (`calibration`, always in 0.5..1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_damping: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Baseline {
    pub value: f64,
    #[serde(default)]
    pub denominator: Option<f64>,
    /// `start..end` of the diagnosis window it was read over.
    #[serde(default)]
    pub window: Option<String>,
    /// The `D-*` key it came from.
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Guardrail {
    pub metric: String,
    #[serde(default)]
    pub event: Option<String>,
    /// fall | rise — the move that would mean the change hurt.
    pub must_not: String,
    /// Added by the server because the model named none.
    #[serde(default)]
    pub defaulted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Proxy {
    pub metric: String,
    pub dir: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MeasurementPlan {
    /// One of [`PLAN_METRICS`].
    pub metric: String,
    /// The event a conversion_rate / event_count metric reads.
    #[serde(default)]
    pub event: Option<String>,
    #[serde(default)]
    pub from_event: Option<String>,
    #[serde(default)]
    pub to_event: Option<String>,
    /// e.g. "entry pages under /blog/".
    #[serde(default)]
    pub scope: Option<String>,
    /// The scope as the sweep reads it (phase 4): which pages and device the
    /// change reaches. Parsed from `scope`; absent means site-wide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_spec: Option<MetricScope>,
    /// up | down.
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub baseline: Option<Baseline>,
    #[serde(default)]
    pub target: Option<f64>,
    /// Measurement windows in days, from 7 / 14 / 28.
    #[serde(default)]
    pub windows: Vec<u32>,
    #[serde(default)]
    pub guardrail: Option<Guardrail>,
    /// A metric the sweep can judge today, when the primary one cannot be.
    #[serde(default)]
    pub proxy: Option<Proxy>,
    #[serde(default)]
    pub qualitative_check: Option<String>,
    /// The diagnosis's power floor for this metric and scope.
    #[serde(default)]
    pub power_key: Option<String>,
    #[serde(default)]
    pub mde_rel: Option<f64>,
    /// The target's change clears the power floor.
    #[serde(default)]
    pub detectable: Option<bool>,
    /// Below the floor with neither a proxy nor a qualitative check (§7.2
    /// Stage C: kept, flagged).
    #[serde(default)]
    pub likely_inconclusive: bool,
    /// What the outcome sweep pre-registers: the primary metric whenever the
    /// sweep can read it — conversion, funnel step and retention included
    /// since phase 4, as `conversion_rate:<event>` and the like — else the
    /// proxy.
    #[serde(default)]
    pub tracked_metric: Option<String>,
    #[serde(default)]
    pub tracked_dir: Option<String>,
    /// Plain notes the server added (where the baseline came from, why the
    /// target is unreadable at this traffic).
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InstrumentationItem {
    pub event: String,
    #[serde(default)]
    pub properties: Vec<String>,
    /// When it fires.
    #[serde(default)]
    pub when: Option<String>,
    /// client | server.
    #[serde(default)]
    pub side: Option<String>,
    /// Already arriving in this project's analytics (server-checked).
    #[serde(default)]
    pub collected: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Dissent {
    pub model: String,
    pub claim: String,
}

/// What the Council did with an action.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CouncilVerdict {
    /// agreed | modified | not_debated.
    pub status: String,
    /// The chair's reason for keeping or changing it — or, for not_debated,
    /// why the Council did not sit.
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub dissent: Vec<Dissent>,
    /// How many seats debated it.
    #[serde(default)]
    pub seats: usize,
    /// The analyst's wording, when the Council changed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
}

/// One minor item inside a quick-wins card.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuickWin {
    pub title: String,
    pub change: String,
    pub bucket: String,
    #[serde(default)]
    pub diagnosis_refs: Vec<String>,
    #[serde(default)]
    pub playbook_refs: Vec<String>,
    #[serde(default)]
    pub score: f64,
}

/// The analyst's answer to one of the owner's four questions, written before
/// any recommendation (§7.2 output contract 1).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosisNote {
    /// drop_off | conversion | user_issues | stickiness.
    pub question: String,
    pub answer: String,
    #[serde(default)]
    pub refs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Recommendation {
    /// A1, A2… in reply order; the Council refers to actions by it.
    pub id: String,
    pub title: String,
    pub bucket: Option<Bucket>,
    pub category: String,
    #[serde(default)]
    pub hypothesis: String,
    /// The concrete change (the row's `recommendation`).
    pub change: String,
    pub evidence: String,
    #[serde(default)]
    pub why_it_moves: String,
    pub diagnosis_refs: Vec<String>,
    pub playbook_refs: Vec<PlaybookRef>,
    #[serde(default)]
    pub steps: Vec<String>,
    /// prompt | post | brief | none.
    pub artifact_kind: String,
    #[serde(default)]
    pub artifact: Option<String>,
    /// S | M | L.
    pub effort: String,
    /// Server-derived high | medium | low.
    #[serde(default)]
    pub confidence: String,
    #[serde(default)]
    pub impact: Impact,
    pub measurement: MeasurementPlan,
    #[serde(default)]
    pub instrumentation: Vec<InstrumentationItem>,
    #[serde(default)]
    pub measurement_only: bool,
    /// The model said the change is cosmetic.
    #[serde(default)]
    pub cosmetic: bool,
    /// What validation repaired or flagged, in plain words.
    #[serde(default)]
    pub flags: Vec<String>,
    #[serde(default)]
    pub council: Option<CouncilVerdict>,
    /// Set on the batched quick-wins card only.
    #[serde(default)]
    pub quick_wins: Vec<QuickWin>,
}

/// What validation did to a reply.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ValidationReport {
    pub parsed: bool,
    pub proposed: usize,
    pub kept: usize,
    /// No title, change or evidence.
    pub dropped_malformed: usize,
    /// None of its `D-*` keys exist in the diagnosis.
    pub dropped_bad_evidence: usize,
    /// None of its play IDs exist in the playbook.
    pub dropped_bad_citation: usize,
    /// No usable measurement plan.
    pub dropped_no_measurement: usize,
    /// Invalid keys or IDs stripped from actions that were otherwise kept.
    pub refs_removed: usize,
    pub flagged_inconclusive: usize,
    /// One line per drop, for the log and the review record.
    pub notes: Vec<String>,
}

impl ValidationReport {
    pub fn dropped(&self) -> usize {
        self.dropped_malformed
            + self.dropped_bad_evidence
            + self.dropped_bad_citation
            + self.dropped_no_measurement
    }
}

/// What the validator checks against.
pub struct ValidationContext<'a> {
    pub diagnosis: &'a Diagnosis,
    pub playbook: &'a Playbook,
    /// Event names this project's analytics already receive.
    pub collected_events: &'a BTreeSet<String>,
}

impl ValidationContext<'_> {
    fn evidence_key_exists(&self, key: &str) -> bool {
        let d = self.diagnosis;
        d.findings.iter().any(|f| f.key == key)
            || d.power.iter().any(|p| p.key == key)
            || d.bottleneck.evidence.iter().any(|k| k == key)
    }

    fn evidence_ref(&self, key: &str) -> EvidenceRef {
        if let Some(f) = self.diagnosis.finding(key) {
            return EvidenceRef {
                key: key.to_string(),
                title: f.title.clone(),
                detail: f.detail.clone(),
            };
        }
        if let Some(p) = self.diagnosis.power.iter().find(|p| p.key == key) {
            return EvidenceRef {
                key: key.to_string(),
                title: format!("Power floor: {} ({})", p.metric, p.scope),
                detail: match p.mde_rel {
                    Some(m) => format!(
                        "Over n={}, the smallest change visible is ±{:.0}% relative.",
                        p.n,
                        m * 100.0
                    ),
                    None => format!("Over n={}, no change is detectable.", p.n),
                },
            };
        }
        EvidenceRef {
            key: key.to_string(),
            title: "Bottleneck evidence".to_string(),
            detail: self.diagnosis.bottleneck.summary.clone(),
        }
    }
}

// ── Parsing helpers ─────────────────────────────────────────────────────────

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn clip_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Cut at a word boundary with an ellipsis, never mid-word.
pub fn clip_at_word(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    let next_is_boundary = text
        .chars()
        .nth(max.saturating_sub(1))
        .is_some_and(char::is_whitespace);
    let kept = if next_is_boundary {
        head.as_str()
    } else {
        match head.rfind(char::is_whitespace) {
            Some(i) if i > 0 => head.get(..i).unwrap_or(head.as_str()),
            _ => head.as_str(),
        }
    };
    let kept = kept.trim_end_matches(|c: char| c.is_whitespace() || ",;:-—(".contains(c));
    format!("{kept}…")
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    match v.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|x| match x {
                Value::String(s) => Some(s.trim().to_string()),
                Value::Object(o) => o
                    .get("id")
                    .or_else(|| o.get("key"))
                    .and_then(|i| i.as_str())
                    .map(|s| s.trim().to_string()),
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn number(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().trim_end_matches('%').parse::<f64>().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

/// A sendable event name: what `permagent.event()` accepts.
pub fn valid_event_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

fn norm_dir(raw: Option<String>) -> Option<String> {
    raw.and_then(|d| TargetDir::parse(&d).ok())
        .map(|d| d.as_str().to_string())
}

/// `conversion_rate:signup_complete` → (`conversion_rate`, Some(event)).
fn split_metric(raw: &str) -> (String, Option<String>) {
    let raw = raw.trim().to_ascii_lowercase();
    match raw.split_once(':') {
        Some((metric, rest)) if !rest.is_empty() => (metric.to_string(), Some(rest.to_string())),
        _ => (raw, None),
    }
}

fn norm_metric(raw: &str) -> Option<String> {
    let low = raw.trim().to_ascii_lowercase();
    if let Ok(m) = TargetMetric::parse(&low) {
        // Only the bare traffic metrics come back whole; a metric carrying an
        // event is split by `split_metric` before it reaches here.
        if m.events().is_empty() {
            return Some(m.canonical());
        }
    }
    let canonical = match low.as_str() {
        "conversion" | "conversion_rate" | "conv_rate" => "conversion_rate",
        "funnel_step_rate" | "step_rate" | "funnel_step" => "funnel_step_rate",
        "retention_d7" | "d7_retention" | "retention" => "retention_d7",
        "event_count" | "events" | "event" => "event_count",
        "qualitative" | "qual" => "qualitative",
        _ => return None,
    };
    Some(canonical.to_string())
}

fn bucket_for_category(category: &str) -> Option<Bucket> {
    match category {
        "conversion" | "activation" | "ux" | "performance" => Some(Bucket::Conversion),
        "retention" | "churn" => Some(Bucket::Retention),
        "acquisition" | "content" | "seo" | "aeo" => Some(Bucket::Traffic),
        "measurement" => Some(Bucket::Measurement),
        _ => None,
    }
}

fn default_category(bucket: Bucket) -> &'static str {
    match bucket {
        Bucket::Traffic => "acquisition",
        Bucket::Conversion => "conversion",
        Bucket::Retention => "retention",
        Bucket::Measurement => "measurement",
    }
}

fn norm_effort(raw: Option<String>) -> String {
    match raw
        .as_deref()
        .and_then(|e| e.trim().chars().next())
        .map(|c| c.to_ascii_uppercase())
    {
        Some('S') => "S",
        Some('L') => "L",
        _ => "M",
    }
    .to_string()
}

// ── Measurement ─────────────────────────────────────────────────────────────

/// The diagnosis power floor that matches a plan's metric and scope.
fn power_floor_for<'d>(d: &'d Diagnosis, plan: &MeasurementPlan) -> Option<&'d PowerFloor> {
    let find = |key: &str| d.power.iter().find(|p| p.key == key);
    match plan.metric.as_str() {
        "sessions" => find("D-POWER-sessions"),
        "bounce_rate" => {
            let entry = find("D-POWER-entry");
            let scoped_to_entry = match (entry, plan.scope.as_deref()) {
                (Some(p), Some(scope)) => {
                    let path = p.scope.trim_start_matches("entry ").trim();
                    !path.is_empty() && scope.contains(path)
                }
                _ => false,
            };
            if scoped_to_entry {
                entry
            } else {
                find("D-POWER-bounce")
            }
        }
        "conversion_rate" => {
            let goal = d.goal.event.as_deref()?;
            (plan.event.as_deref() == Some(goal)).then(|| find("D-POWER-conversion"))?
        }
        _ => None,
    }
}

fn parse_plan(v: &Value) -> Option<MeasurementPlan> {
    let raw_metric = text(v, "metric")?;
    let (metric_part, event_from_metric) = split_metric(&raw_metric);
    let metric = norm_metric(&metric_part)?;
    // `funnel_step_rate:<from>><to>` carries both steps in the metric itself.
    let (step_from, step_to) = match event_from_metric.as_deref().and_then(|e| e.split_once('>')) {
        Some((from, to)) if metric == "funnel_step_rate" => (
            Some(from.trim().to_string()).filter(|e| valid_event_name(e)),
            Some(to.trim().to_string()).filter(|e| valid_event_name(e)),
        ),
        _ => (None, None),
    };
    let event = text(v, "event")
        .or(event_from_metric)
        .filter(|e| valid_event_name(e));
    let windows: Vec<u32> = match v.get("windows") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|w| w.as_u64())
            .filter_map(|w| u32::try_from(w).ok())
            .filter(|w| [7, 14, 28].contains(w))
            .collect(),
        _ => Vec::new(),
    };
    let guardrail = v.get("guardrail").and_then(|g| {
        let (gm, gev) = split_metric(&text(g, "metric")?);
        let gmetric = norm_metric(&gm)?;
        let must_not = match text(g, "mustNot")
            .or_else(|| text(g, "must_not"))
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "rise" | "up" | "increase" => "rise",
            _ => "fall",
        }
        .to_string();
        Some(Guardrail {
            metric: gmetric,
            event: text(g, "event").or(gev).filter(|e| valid_event_name(e)),
            must_not,
            defaulted: false,
        })
    });
    let proxy = v.get("proxy").and_then(|p| {
        let metric = TargetMetric::parse(&text(p, "metric")?).ok()?;
        let dir = norm_dir(text(p, "dir"))?;
        Some(Proxy {
            metric: metric.canonical(),
            dir,
        })
    });
    // A scope arrives as the structured string the prompt asks for
    // ("entry:/blog/*|device:mobile"), as a sentence, or as an object.
    let (scope_text, scope_spec) = match v.get("scope") {
        Some(Value::String(raw)) => {
            let raw = raw.trim().to_string();
            let spec = MetricScope::parse(&raw);
            ((!raw.is_empty()).then_some(raw), spec)
        }
        Some(obj @ Value::Object(_)) => {
            let path = text(obj, "entryPathPrefix")
                .or_else(|| text(obj, "entryPath"))
                .map(|p| ("entry", p))
                .or_else(|| {
                    text(obj, "pathPrefix")
                        .or_else(|| text(obj, "path"))
                        .map(|p| ("page", p))
                });
            let mut parts = Vec::new();
            if let Some((kind, p)) = path {
                let prefix =
                    obj.get("entryPathPrefix").is_some() || obj.get("pathPrefix").is_some();
                let p = if prefix && !p.ends_with('*') {
                    format!("{p}*")
                } else {
                    p
                };
                parts.push(format!("{kind}:{p}"));
            }
            if let Some(d) = text(obj, "device") {
                parts.push(format!("device:{d}"));
            }
            let joined = parts.join("|");
            let spec = MetricScope::parse(&joined);
            (spec.as_ref().map(MetricScope::label), spec)
        }
        _ => (None, None),
    };
    let baseline = v.get("baseline").and_then(|b| {
        Some(Baseline {
            value: number(b, "value")?,
            denominator: number(b, "denominator"),
            window: text(b, "window"),
            source: text(b, "source"),
        })
    });
    Some(MeasurementPlan {
        metric,
        event,
        from_event: text(v, "fromEvent")
            .filter(|e| valid_event_name(e))
            .or(step_from),
        to_event: text(v, "toEvent")
            .filter(|e| valid_event_name(e))
            .or(step_to),
        scope: scope_text.map(|s| clip_chars(&s, 200)),
        scope_spec,
        dir: norm_dir(text(v, "dir")),
        baseline,
        target: number(v, "target"),
        windows,
        guardrail,
        proxy,
        qualitative_check: text(v, "qualitativeCheck").map(|s| clip_chars(&s, 600)),
        ..Default::default()
    })
}

/// Fill what the server owns: the baseline and power floor from the
/// diagnosis, a default guardrail, the windows, and what the sweep tracks.
fn complete_plan(plan: &mut MeasurementPlan, ctx: &ValidationContext<'_>) {
    let d = ctx.diagnosis;
    // A conversion plan that names no event reads the site's goal.
    if plan.metric == "conversion_rate" && plan.event.is_none() {
        if let Some(goal) = d.goal.event.as_deref() {
            plan.event = Some(goal.to_string());
            plan.notes.push(format!(
                "Conversion is read against the site's goal event `{goal}`."
            ));
        }
    }
    if plan.windows.is_empty() {
        plan.windows = vec![14, 28];
    }
    if plan.dir.is_none() && plan.metric == "event_count" {
        plan.dir = Some("up".to_string());
    }
    if let Some(floor) = power_floor_for(d, plan) {
        plan.power_key = Some(floor.key.clone());
        plan.mde_rel = floor.mde_rel;
        plan.baseline = Some(Baseline {
            value: floor.baseline,
            denominator: Some(floor.n as f64),
            window: Some(format!(
                "{}..{}",
                d.window_start.get(..10).unwrap_or(&d.window_start),
                d.window_end.get(..10).unwrap_or(&d.window_end)
            )),
            source: Some(floor.key.clone()),
        });
        plan.notes.push(format!(
            "Baseline read from the diagnosis [{}], not from the model.",
            floor.key
        ));
    } else if let Some(b) = &plan.baseline {
        // A model baseline survives only when it names a key that exists.
        if !b
            .source
            .as_deref()
            .is_some_and(|k| ctx.evidence_key_exists(k))
        {
            plan.baseline = None;
            plan.notes.push(
                "No baseline in the diagnosis for this metric; it is read from the first window \
                 after the change ships."
                    .to_string(),
            );
        }
    }

    // Detectability: the target's relative change against the power floor.
    plan.detectable = match (plan.target, plan.baseline.as_ref()) {
        (Some(target), Some(base)) if base.value.abs() > f64::EPSILON => {
            let rel = (target / base.value - 1.0).abs();
            Some(plan.mde_rel.is_some_and(|m| rel + 1e-9 >= m))
        }
        _ if plan.power_key.is_some() && plan.mde_rel.is_none() => Some(false),
        _ => None,
    };
    if plan.metric == "qualitative" {
        plan.detectable = Some(false);
    }
    if plan.detectable == Some(false) {
        if plan.proxy.is_none() && plan.qualitative_check.is_none() {
            plan.likely_inconclusive = true;
            plan.notes.push(match plan.mde_rel {
                Some(m) => format!(
                    "The target is smaller than the ±{:.0}% this traffic can show; expect an \
                     inconclusive reading.",
                    m * 100.0
                ),
                None => "No change in this metric is detectable at this traffic; expect an \
                         inconclusive reading."
                    .to_string(),
            });
        } else {
            plan.notes.push(
                "Too small to see in the primary metric at this traffic; judged by the proxy or \
                 the qualitative check instead."
                    .to_string(),
            );
        }
    }

    if plan.guardrail.is_none() {
        // Playbook Part B default guardrail: the downstream conversion, or
        // human sessions (the traffic-mix check) when there is no goal.
        plan.guardrail = Some(match d.goal.event.as_deref() {
            Some(goal) if plan.metric != "conversion_rate" => Guardrail {
                metric: "conversion_rate".to_string(),
                event: Some(goal.to_string()),
                must_not: "fall".to_string(),
                defaulted: true,
            },
            _ => Guardrail {
                metric: "sessions".to_string(),
                event: None,
                must_not: "fall".to_string(),
                defaulted: true,
            },
        });
    }

    // What the sweep pre-registers: the primary metric whenever it can be
    // read (conversion, funnel and retention too, since phase 4), else the
    // proxy — or the proxy when the primary is below the power floor, which
    // is what the proxy was named for. A qualitative plan has none.
    if let Some((m, dir)) = super::tracking::tracked_from_plan(plan, d.goal.event.as_deref()) {
        plan.tracked_metric = Some(m.canonical());
        plan.tracked_dir = Some(dir.as_str().to_string());
    }
}

/// The events a plan reads, which must exist for it to be measured at all.
fn events_needed(plan: &MeasurementPlan) -> Vec<String> {
    let mut out = Vec::new();
    match plan.metric.as_str() {
        "conversion_rate" | "event_count" => out.extend(plan.event.clone()),
        "funnel_step_rate" => {
            out.extend(plan.from_event.clone());
            out.extend(plan.to_event.clone());
        }
        _ => {}
    }
    if let Some(g) = &plan.guardrail {
        if g.metric == "conversion_rate" || g.metric == "event_count" {
            out.extend(g.event.clone());
        }
    }
    out
}

fn parse_instrumentation(v: &Value) -> Vec<InstrumentationItem> {
    let Some(Value::Array(items)) = v.get("instrumentation") else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let event = match item {
                Value::String(s) => s.trim().to_string(),
                _ => text(item, "event")?,
            };
            if !valid_event_name(&event) {
                return None;
            }
            Some(InstrumentationItem {
                event,
                properties: strings(item, "properties")
                    .into_iter()
                    .filter(|p| valid_event_name(p))
                    .take(12)
                    .collect(),
                when: text(item, "when").map(|s| clip_chars(&s, 300)),
                side: text(item, "side").map(|s| s.to_ascii_lowercase()),
                collected: false,
            })
        })
        .take(10)
        .collect()
}

/// How [`instrumentation_section`] opens. A two-step action's change prompt
/// (`two_step::change_prompt`) cuts the artifact here, because step 1 has
/// already added the tracking this section asks for.
pub const INSTRUMENTATION_HEADING: &str = "Measurement events to add in the same change";

/// The section appended to a coding-agent prompt so the change and its
/// measurement ship together (owner decision §12.1).
pub fn instrumentation_section(missing: &[&InstrumentationItem]) -> String {
    let mut out = format!(
        "\n\n{INSTRUMENTATION_HEADING} (Grow cannot measure this action until they arrive). \
         Send each with `permagent.event(name, props)` — server-side where the outcome happens \
         on the server:\n",
    );
    for item in missing {
        out.push_str(&format!("- `{}`", item.event));
        if !item.properties.is_empty() {
            out.push_str(&format!(" with properties {}", item.properties.join(", ")));
        }
        if let Some(when) = &item.when {
            out.push_str(&format!(" — fire it {when}"));
        }
        if let Some(side) = &item.side {
            out.push_str(&format!(" ({side}-side)"));
        }
        out.push('\n');
    }
    out.push_str(
        "Use these exact names; do not rename existing events. Never put personal data (emails, \
         names) in properties.\n",
    );
    out
}

/// Mark which events already arrive, add the ones the plan reads but the
/// model forgot, and make sure the coding-agent prompt adds every missing one.
fn complete_instrumentation(rec: &mut Recommendation, collected: &BTreeSet<String>) {
    for needed in events_needed(&rec.measurement) {
        if !rec.instrumentation.iter().any(|i| i.event == needed) && !collected.contains(&needed) {
            rec.instrumentation.push(InstrumentationItem {
                event: needed.clone(),
                properties: Vec::new(),
                when: None,
                side: None,
                collected: false,
            });
            rec.flags.push(format!(
                "The plan reads `{needed}`, which is not collected yet; added to the instrumentation."
            ));
        }
    }
    for item in &mut rec.instrumentation {
        item.collected = collected.contains(&item.event);
    }
    let missing: Vec<&InstrumentationItem> = rec
        .instrumentation
        .iter()
        .filter(|i| !i.collected)
        .filter(|i| {
            !rec.artifact
                .as_deref()
                .is_some_and(|a| a.contains(&format!("`{}`", i.event)))
        })
        .collect();
    if missing.is_empty() {
        return;
    }
    let section = instrumentation_section(&missing);
    match rec.artifact_kind.as_str() {
        "prompt" | "post" | "brief" => {
            let base = rec.artifact.take().unwrap_or_default();
            rec.artifact = Some(format!("{}{section}", base.trim_end()));
        }
        _ => {
            rec.artifact_kind = "prompt".to_string();
            rec.artifact = Some(format!(
                "In this project's repo: {}{section}",
                rec.change.trim_end()
            ));
        }
    }
}

// ── The reply ───────────────────────────────────────────────────────────────

/// The JSON object in a model reply, tolerating prose or fences around it.
pub fn extract_json(raw: &str) -> Option<Value> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    serde_json::from_str(raw.get(start..=end)?).ok()
}

/// Parse and validate a reply. Returns the analyst's diagnosis notes, the
/// recommendations that survived, and what happened to the rest.
pub fn parse_reply(
    raw: &str,
    ctx: &ValidationContext<'_>,
) -> (Vec<DiagnosisNote>, Vec<Recommendation>, ValidationReport) {
    let mut report = ValidationReport::default();
    let Some(v) = extract_json(raw) else {
        return (Vec::new(), Vec::new(), report);
    };
    report.parsed = true;

    let notes: Vec<DiagnosisNote> = match v.get("diagnoses") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|n| {
                Some(DiagnosisNote {
                    question: text(n, "question").unwrap_or_default(),
                    answer: clip_chars(&text(n, "answer")?, 1200),
                    refs: strings(n, "refs")
                        .into_iter()
                        .filter(|k| ctx.evidence_key_exists(k))
                        .collect(),
                })
            })
            .take(6)
            .collect(),
        _ => Vec::new(),
    };

    let items = v
        .get("recommendations")
        .or_else(|| v.get("actions"))
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();
    let mut kept = Vec::new();
    for (i, item) in items.iter().take(MAX_READ).enumerate() {
        report.proposed += 1;
        match validate_one(i, item, ctx, &mut report) {
            Some(rec) => kept.push(rec),
            None => continue,
        }
    }
    report.kept = kept.len();
    (notes, kept, report)
}

fn validate_one(
    index: usize,
    item: &Value,
    ctx: &ValidationContext<'_>,
    report: &mut ValidationReport,
) -> Option<Recommendation> {
    let title = text(item, "title");
    let change = text(item, "change").or_else(|| text(item, "recommendation"));
    let evidence = text(item, "evidence");
    let (Some(title), Some(change), Some(evidence)) = (title, change, evidence) else {
        report.dropped_malformed += 1;
        report.notes.push(format!(
            "#{} dropped: no title, change or evidence",
            index + 1
        ));
        return None;
    };
    let title = clip_at_word(&title, TITLE_MAX_CHARS);
    let mut flags = Vec::new();

    // Evidence keys must resolve.
    let cited = strings(item, "diagnosisRefs");
    let (good, bad): (Vec<String>, Vec<String>) =
        cited.into_iter().partition(|k| ctx.evidence_key_exists(k));
    let mut refs: Vec<String> = Vec::new();
    for k in good {
        if !refs.contains(&k) {
            refs.push(k);
        }
    }
    if refs.is_empty() {
        report.dropped_bad_evidence += 1;
        report.notes.push(format!(
            "\"{title}\" dropped: none of its evidence keys ({}) exist in the diagnosis",
            if bad.is_empty() {
                "none given".to_string()
            } else {
                bad.join(", ")
            }
        ));
        return None;
    }
    if !bad.is_empty() {
        report.refs_removed += bad.len();
        flags.push(format!(
            "Unknown evidence keys removed: {}.",
            bad.join(", ")
        ));
    }

    // Play citations must resolve.
    let raw_plays: Vec<(String, String)> = match item.get("playbookRefs") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|p| match p {
                Value::String(s) => Some((s.trim().to_string(), String::new())),
                Value::Object(_) => Some((
                    text(p, "id")?,
                    text(p, "claim")
                        .map(|c| clip_chars(&c, 400))
                        .unwrap_or_default(),
                )),
                _ => None,
            })
            .collect(),
        _ => strings(item, "playbookRefs")
            .into_iter()
            .map(|s| (s, String::new()))
            .collect(),
    };
    let (valid, invalid) = ctx
        .playbook
        .validate_ids(raw_plays.iter().map(|(id, _)| id.as_str()));
    if valid.is_empty() {
        report.dropped_bad_citation += 1;
        report.notes.push(format!(
            "\"{title}\" dropped: it cites no play the playbook holds ({})",
            if invalid.is_empty() {
                "none given".to_string()
            } else {
                invalid.join(", ")
            }
        ));
        return None;
    }
    if !invalid.is_empty() {
        report.refs_removed += invalid.len();
        flags.push(format!("Unknown play IDs removed: {}.", invalid.join(", ")));
    }
    let playbook_refs: Vec<PlaybookRef> = valid
        .iter()
        .filter_map(|id| {
            let play = ctx.playbook.get(id)?;
            let claim = raw_plays
                .iter()
                .find(|(raw, _)| raw.eq_ignore_ascii_case(id))
                .map(|(_, c)| c.clone())
                .unwrap_or_default();
            Some(PlaybookRef {
                id: play.id.clone(),
                claim,
                title: play.title.clone(),
                grade: play.grade.clone(),
                sources: ctx.playbook.source_links(play, 3),
            })
        })
        .collect();

    // A measurement plan is not optional.
    let Some(mut measurement) = item.get("measurementPlan").and_then(parse_plan) else {
        report.dropped_no_measurement += 1;
        report.notes.push(format!(
            "\"{title}\" dropped: no measurement plan with a metric from {}",
            PLAN_METRICS.join(" | ")
        ));
        return None;
    };
    if measurement.dir.is_none()
        && !["qualitative", "event_count"].contains(&measurement.metric.as_str())
    {
        report.dropped_no_measurement += 1;
        report.notes.push(format!(
            "\"{title}\" dropped: its plan names {} but not which way it should move",
            measurement.metric
        ));
        return None;
    }
    complete_plan(&mut measurement, ctx);
    if measurement.likely_inconclusive {
        report.flagged_inconclusive += 1;
    }

    let category_raw = text(item, "category")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let bucket = text(item, "bucket")
        .and_then(|b| Bucket::parse(&b))
        .or_else(|| bucket_for_category(&category_raw));
    let Some(bucket) = bucket else {
        report.dropped_malformed += 1;
        report.notes.push(format!(
            "\"{title}\" dropped: no bucket and no category to infer one from"
        ));
        return None;
    };
    let category = if CATEGORIES.contains(&category_raw.as_str()) {
        category_raw
    } else {
        default_category(bucket).to_string()
    };

    let artifact = text(item, "artifact").map(|a| clip_chars(&a, ARTIFACT_MAX_CHARS));
    let artifact_kind = match (
        text(item, "artifactKind")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        artifact.is_some(),
    ) {
        (_, false) => "none",
        ("post", true) => "post",
        ("brief", true) => "brief",
        _ => "prompt",
    }
    .to_string();

    let impact = item
        .get("impact")
        .map(|imp| {
            let low = number(imp, "liftLow").map(|x| x.clamp(0.0, 1.0));
            let high = number(imp, "liftHigh").map(|x| x.clamp(0.0, 1.0));
            let (low, high) = match (low, high) {
                (Some(l), Some(h)) if l > h => (Some(h), Some(l)),
                pair => pair,
            };
            Impact {
                reach: number(imp, "reach").filter(|r| *r >= 0.0),
                lift_low: low,
                lift_high: high,
                ..Default::default()
            }
        })
        .unwrap_or_default();

    let mut rec = Recommendation {
        id: format!("A{}", index + 1),
        title,
        bucket: Some(bucket),
        category,
        hypothesis: text(item, "hypothesis")
            .map(|s| clip_chars(&s, 800))
            .unwrap_or_default(),
        change: clip_chars(&change, TEXT_MAX_CHARS),
        evidence: clip_chars(&evidence, TEXT_MAX_CHARS),
        why_it_moves: text(item, "whyItMoves")
            .map(|s| clip_chars(&s, 800))
            .unwrap_or_default(),
        diagnosis_refs: refs,
        playbook_refs,
        steps: strings(item, "steps")
            .into_iter()
            .map(|s| clip_chars(&s, 300))
            .take(8)
            .collect(),
        artifact_kind,
        artifact,
        effort: norm_effort(text(item, "effort")),
        confidence: String::new(),
        impact,
        measurement,
        instrumentation: parse_instrumentation(item),
        measurement_only: item
            .get("measurementOnly")
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        cosmetic: item
            .get("cosmetic")
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        flags,
        council: None,
        quick_wins: Vec::new(),
    };
    if rec.measurement.likely_inconclusive {
        rec.flags
            .push("Likely inconclusive at this traffic: no proxy or qualitative check.".into());
    }
    complete_instrumentation(&mut rec, ctx.collected_events);
    Some(rec)
}

impl Recommendation {
    pub fn bucket_str(&self) -> &'static str {
        self.bucket.map(Bucket::as_str).unwrap_or("conversion")
    }

    /// The finding titles and figures this action cites, for the card.
    pub fn evidence_refs(&self, d: &Diagnosis) -> Vec<EvidenceRef> {
        let book = super::playbook::playbook();
        let empty = BTreeSet::new();
        let ctx = ValidationContext {
            diagnosis: d,
            playbook: book,
            collected_events: &empty,
        };
        self.diagnosis_refs
            .iter()
            .map(|k| ctx.evidence_ref(k))
            .collect()
    }

    /// The durable columns for this action.
    pub fn detail(&self, d: &Diagnosis) -> ActionDetail {
        let evidence = serde_json::json!({
            "evidence": self.evidence,
            "whyItMoves": self.why_it_moves,
            "hypothesis": self.hypothesis,
            "refs": self.evidence_refs(d),
            "steps": self.steps,
            "flags": self.flags,
            "measurementOnly": self.measurement_only,
        });
        ActionDetail {
            bucket: Some(self.bucket_str().to_string()),
            effort: Some(self.effort.clone()),
            impact_json: to_json(&self.impact),
            confidence: (!self.confidence.is_empty()).then(|| self.confidence.clone()),
            score: self.impact.score,
            playbook_refs_json: to_json(&self.playbook_refs),
            measurement_plan_json: to_json(&self.measurement),
            instrumentation_json: to_json(&self.instrumentation),
            evidence_json: serde_json::to_string(&evidence).ok(),
            council_json: self
                .council
                .as_ref()
                .and_then(|c| serde_json::to_string(c).ok()),
            quick_wins_json: (!self.quick_wins.is_empty())
                .then(|| serde_json::to_string(&self.quick_wins).ok())
                .flatten(),
            target_scope: self
                .measurement
                .scope_spec
                .as_ref()
                .and_then(|scope| serde_json::to_string(scope).ok()),
        }
    }
}

fn to_json<T: Serialize>(value: &T) -> Option<String> {
    serde_json::to_string(value).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::growth::diagnosis::{Bottleneck, Finding, GoalStatus, DIAGNOSIS_VERSION};
    use crate::growth::playbook::playbook;

    pub(crate) fn fixture() -> Diagnosis {
        let finding = |key: &str, bucket: Bucket, reach: i64| Finding {
            key: key.into(),
            bucket,
            title: format!("title of {key}"),
            detail: format!("detail of {key}"),
            plays: Vec::new(),
            opportunity: Some(40.0),
            blocking: false,
            reach: Some(reach),
        };
        Diagnosis {
            version: DIAGNOSIS_VERSION,
            window_start: "2026-10-12T00:00:00Z".into(),
            window_end: "2026-11-09T00:00:00Z".into(),
            prior_start: "2026-09-14T00:00:00Z".into(),
            data_through: Some("2026-11-09T10:00:00Z".into()),
            sessions: 2000,
            prior_sessions: 1800,
            goal: GoalStatus {
                event: Some("signup_complete".into()),
                source: Some("inferred".into()),
                confidence: Some("high".into()),
                conversions: 40,
            },
            bottleneck: Bottleneck {
                bucket: Some(Bucket::Conversion),
                rule: "R4_conversion_concentrated".into(),
                summary: "One step leaks.".into(),
                evidence: vec!["D-FUNNEL-signup-2".into()],
                secondary: vec![Bucket::Traffic],
            },
            findings: vec![
                finding("D-TREND-sessions", Bucket::Traffic, 2000),
                finding("D-ENTRY-1", Bucket::Conversion, 600),
                finding("D-FUNNEL-signup-2", Bucket::Conversion, 300),
                finding("D-GATE-identity", Bucket::Measurement, 2000),
            ],
            power: vec![
                PowerFloor {
                    key: "D-POWER-bounce".into(),
                    metric: "bounce_rate".into(),
                    scope: "site".into(),
                    n: 2000,
                    baseline: 0.62,
                    mde_rel: Some(0.06),
                },
                PowerFloor {
                    key: "D-POWER-conversion".into(),
                    metric: "conversion_rate:signup_complete".into(),
                    scope: "site".into(),
                    n: 2000,
                    baseline: 0.02,
                    mde_rel: Some(0.75),
                },
            ],
            omitted: 0,
        }
    }

    fn ctx<'a>(d: &'a Diagnosis, events: &'a BTreeSet<String>) -> ValidationContext<'a> {
        ValidationContext {
            diagnosis: d,
            playbook: playbook(),
            collected_events: events,
        }
    }

    fn rec(overrides: serde_json::Value) -> serde_json::Value {
        let mut base = serde_json::json!({
            "title": "Put the answer above the fold on the top blog entry pages",
            "bucket": "conversion",
            "category": "conversion",
            "hypothesis": "Visitors leave before they see the answer.",
            "change": "Move the comparison table above the fold on mobile.",
            "evidence": "600 entries at 81% bounce vs 62% site-wide [D-ENTRY-1]",
            "whyItMoves": "600 entries/28d × a 10–25% engagement lift",
            "diagnosisRefs": ["D-ENTRY-1"],
            "playbookRefs": [{"id": "UX-FIRST-SCREEN", "claim": "first screen carries value"}],
            "steps": ["Move the table", "Ship"],
            "artifactKind": "prompt",
            "artifact": "In this repo, move the comparison table above the fold.",
            "effort": "S",
            "impact": {"reach": 600, "liftLow": 0.10, "liftHigh": 0.25},
            "measurementPlan": {
                "metric": "bounce_rate", "dir": "down", "scope": "blog entry pages",
                "target": 0.55, "windows": [14, 28],
                "guardrail": {"metric": "conversion_rate", "event": "signup_complete", "mustNot": "fall"}
            },
            "instrumentation": []
        });
        if let (Some(b), Some(o)) = (base.as_object_mut(), overrides.as_object()) {
            for (k, v) in o {
                b.insert(k.clone(), v.clone());
            }
        }
        base
    }

    fn reply(recs: Vec<serde_json::Value>) -> String {
        format!(
            "Here you go:\n{}",
            serde_json::json!({
                "diagnoses": [{"question": "drop_off", "answer": "Signup step 2 leaks.",
                               "refs": ["D-FUNNEL-signup-2", "D-NOPE"]}],
                "recommendations": recs
            })
        )
    }

    #[test]
    fn a_well_formed_recommendation_survives_with_server_owned_fields() {
        let d = fixture();
        let events = BTreeSet::from(["signup_complete".to_string()]);
        let (notes, recs, report) =
            parse_reply(&reply(vec![rec(serde_json::json!({}))]), &ctx(&d, &events));
        assert!(report.parsed);
        assert_eq!((report.proposed, report.kept, report.dropped()), (1, 1, 0));
        assert_eq!(notes.len(), 1);
        assert_eq!(
            notes[0].refs,
            vec!["D-FUNNEL-signup-2"],
            "unknown note refs are dropped"
        );
        let r = &recs[0];
        assert_eq!(r.id, "A1");
        assert_eq!(r.bucket, Some(Bucket::Conversion));
        assert_eq!(
            r.playbook_refs[0].title,
            playbook().get("UX-FIRST-SCREEN").unwrap().title
        );
        assert!(!r.playbook_refs[0].grade.is_empty());
        // The baseline is the diagnosis's, not the model's.
        let plan = &r.measurement;
        assert_eq!(plan.power_key.as_deref(), Some("D-POWER-bounce"));
        assert_eq!(plan.baseline.as_ref().unwrap().value, 0.62);
        assert_eq!(plan.baseline.as_ref().unwrap().denominator, Some(2000.0));
        // 0.55 vs 0.62 is −11%, past the ±6% floor.
        assert_eq!(plan.detectable, Some(true));
        assert!(!plan.likely_inconclusive);
        assert_eq!(plan.tracked_metric.as_deref(), Some("bounce_rate"));
        assert_eq!(plan.tracked_dir.as_deref(), Some("down"));
        assert_eq!(plan.guardrail.as_ref().unwrap().must_not, "fall");
        assert!(!plan.guardrail.as_ref().unwrap().defaulted);
    }

    #[test]
    fn evidence_keys_must_resolve_to_the_diagnosis() {
        let d = fixture();
        let events = BTreeSet::new();
        let (_, recs, report) = parse_reply(
            &reply(vec![
                rec(
                    serde_json::json!({"title": "Invented", "diagnosisRefs": ["D-ENTRY-9", "D-MADE-UP"]}),
                ),
                rec(
                    serde_json::json!({"title": "Half right", "diagnosisRefs": ["D-ENTRY-1", "D-MADE-UP"]}),
                ),
                rec(serde_json::json!({"title": "Power key", "diagnosisRefs": ["D-POWER-bounce"]})),
            ]),
            &ctx(&d, &events),
        );
        assert_eq!(report.dropped_bad_evidence, 1);
        assert_eq!(report.refs_removed, 1);
        let titles: Vec<&str> = recs.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, vec!["Half right", "Power key"]);
        assert_eq!(recs[0].diagnosis_refs, vec!["D-ENTRY-1"]);
        assert!(recs[0].flags.iter().any(|f| f.contains("D-MADE-UP")));
        assert!(report.notes.iter().any(|n| n.contains("Invented")));
    }

    #[test]
    fn unknown_playbook_ids_drop_the_recommendation_and_are_counted() {
        let d = fixture();
        let events = BTreeSet::new();
        let (_, recs, report) = parse_reply(
            &reply(vec![
                rec(serde_json::json!({"title": "Uncited", "playbookRefs": [{"id": "GEP-UX-04"}]})),
                rec(serde_json::json!({"title": "No refs", "playbookRefs": []})),
                rec(
                    serde_json::json!({"title": "Mixed", "playbookRefs": ["UX-FIRST-SCREEN", "GEP-UX-04"]}),
                ),
            ]),
            &ctx(&d, &events),
        );
        assert_eq!(report.dropped_bad_citation, 2);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].title, "Mixed");
        assert_eq!(recs[0].playbook_refs.len(), 1);
        assert!(recs[0].flags.iter().any(|f| f.contains("GEP-UX-04")));
    }

    #[test]
    fn a_recommendation_without_a_measurement_plan_is_dropped() {
        let d = fixture();
        let events = BTreeSet::new();
        let (_, recs, report) = parse_reply(
            &reply(vec![
                rec(serde_json::json!({"title": "No plan", "measurementPlan": null})),
                rec(
                    serde_json::json!({"title": "Vibes", "measurementPlan": {"metric": "delight", "dir": "up"}}),
                ),
                rec(
                    serde_json::json!({"title": "No direction", "measurementPlan": {"metric": "sessions"}}),
                ),
                rec(
                    serde_json::json!({"title": "Qual", "measurementPlan": {"metric": "qualitative",
                    "qualitativeCheck": "Watch 10 replays of sessions that bounced"}}),
                ),
            ]),
            &ctx(&d, &events),
        );
        assert_eq!(report.dropped_no_measurement, 3);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].measurement.metric, "qualitative");
        assert_eq!(recs[0].measurement.detectable, Some(false));
        assert!(
            !recs[0].measurement.likely_inconclusive,
            "it has a qualitative check"
        );
        assert!(recs[0].measurement.tracked_metric.is_none());
    }

    #[test]
    fn a_target_below_the_power_floor_is_kept_but_flagged_unless_a_proxy_reads_it() {
        let d = fixture();
        let events = BTreeSet::from(["signup_complete".to_string()]);
        let (_, recs, report) = parse_reply(
            &reply(vec![
                // +10% on a 2% rate is far under the ±75% floor.
                rec(serde_json::json!({"title": "Tiny", "measurementPlan": {
                    "metric": "conversion_rate:signup_complete", "dir": "up", "target": 0.022}})),
                rec(serde_json::json!({"title": "Proxied", "measurementPlan": {
                    "metric": "conversion_rate", "event": "signup_complete", "dir": "up",
                    "target": 0.022, "proxy": {"metric": "bounce_rate", "dir": "down"}}})),
            ]),
            &ctx(&d, &events),
        );
        assert_eq!(recs.len(), 2);
        assert_eq!(report.flagged_inconclusive, 1);
        let tiny = &recs[0].measurement;
        assert_eq!(tiny.metric, "conversion_rate");
        assert_eq!(tiny.event.as_deref(), Some("signup_complete"));
        assert_eq!(tiny.power_key.as_deref(), Some("D-POWER-conversion"));
        assert!(tiny.likely_inconclusive);
        // Phase 4 reads conversion: an underpowered primary with no proxy is
        // still tracked (and will most likely read inconclusive, as flagged).
        assert_eq!(
            tiny.tracked_metric.as_deref(),
            Some("conversion_rate:signup_complete")
        );
        assert_eq!(tiny.tracked_dir.as_deref(), Some("up"));
        // A conversion plan's default guardrail is the traffic-mix check,
        // not the metric it already reads.
        assert_eq!(tiny.guardrail.as_ref().unwrap().metric, "sessions");
        let proxied = &recs[1].measurement;
        assert!(!proxied.likely_inconclusive);
        assert_eq!(proxied.tracked_metric.as_deref(), Some("bounce_rate"));
        assert_eq!(proxied.tracked_dir.as_deref(), Some("down"));
    }

    /// The owner's rule: when the events an action is measured by are not
    /// collected yet, its coding-agent prompt adds them, so the change and
    /// its measurement ship together.
    #[test]
    fn missing_instrumentation_reaches_the_coding_agent_prompt() {
        let d = fixture();
        let events = BTreeSet::from(["signup_complete".to_string()]);
        let (_, recs, _) = parse_reply(
            &reply(vec![
                rec(serde_json::json!({
                    "title": "Fix the plan step",
                    "measurementPlan": {"metric": "funnel_step_rate", "fromEvent": "plan_view",
                        "toEvent": "signup_complete", "dir": "up", "target": 0.5},
                    "instrumentation": [{"event": "plan_view", "properties": ["plan"],
                        "when": "when the plan picker renders", "side": "client"},
                        {"event": "signup_complete"}]
                })),
                rec(serde_json::json!({
                    "title": "Count the new CTA",
                    "artifactKind": "none", "artifact": null,
                    "measurementPlan": {"metric": "event_count", "event": "cta_clicked"}
                })),
            ]),
            &ctx(&d, &events),
        );
        let fix = &recs[0];
        let plan_view = fix
            .instrumentation
            .iter()
            .find(|i| i.event == "plan_view")
            .unwrap();
        assert!(!plan_view.collected);
        assert!(
            fix.instrumentation
                .iter()
                .find(|i| i.event == "signup_complete")
                .unwrap()
                .collected
        );
        let prompt = fix.artifact.as_deref().unwrap();
        assert!(prompt.starts_with("In this repo, move"), "{prompt}");
        assert!(
            prompt.contains("`plan_view` with properties plan"),
            "{prompt}"
        );
        assert!(
            !prompt.contains("`signup_complete`"),
            "already collected: {prompt}"
        );

        // The model forgot to list the event its own plan reads, and gave no
        // prompt at all: one is made, carrying the change and the event.
        let count = &recs[1];
        assert_eq!(count.artifact_kind, "prompt");
        assert!(count
            .instrumentation
            .iter()
            .any(|i| i.event == "cta_clicked" && !i.collected));
        let prompt = count.artifact.as_deref().unwrap();
        assert!(prompt.contains("`cta_clicked`"), "{prompt}");
        assert!(count.flags.iter().any(|f| f.contains("cta_clicked")));
    }

    #[test]
    fn a_brief_is_an_owner_decision_and_measurement_only_actions_are_allowed() {
        let d = fixture();
        let events = BTreeSet::new();
        let (_, recs, _) = parse_reply(
            &reply(vec![
                rec(
                    serde_json::json!({"title": "Decide the trial model", "artifactKind": "brief",
                    "artifact": "Choose between a card-required and a no-card trial.",
                    "playbookRefs": ["CRO-TRIAL-MODEL"]}),
                ),
                rec(
                    serde_json::json!({"title": "Send user_id", "bucket": "measurement",
                    "category": "measurement", "measurementOnly": true,
                    "diagnosisRefs": ["D-GATE-identity"], "playbookRefs": ["MEAS-IDENTITY-FOR-RETENTION"],
                    "measurementPlan": {"metric": "event_count", "event": "identify"}}),
                ),
            ]),
            &ctx(&d, &events),
        );
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].artifact_kind, "brief");
        assert!(recs[1].measurement_only);
        assert_eq!(recs[1].bucket, Some(Bucket::Measurement));
        assert_eq!(recs[1].measurement.dir.as_deref(), Some("up"));
    }

    #[test]
    fn junk_replies_yield_nothing_and_say_so() {
        let d = fixture();
        let events = BTreeSet::new();
        for raw in ["", "I cannot help", "{}", "{\"recommendations\": []}"] {
            let (_, recs, report) = parse_reply(raw, &ctx(&d, &events));
            assert!(recs.is_empty(), "{raw}");
            assert_eq!(report.dropped(), 0);
        }
        let (_, recs, report) = parse_reply(
            &reply(vec![serde_json::json!({"title": "t"})]),
            &ctx(&d, &events),
        );
        assert!(recs.is_empty());
        assert_eq!(report.dropped_malformed, 1);
    }

    #[test]
    fn the_durable_detail_round_trips() {
        let d = fixture();
        let events = BTreeSet::new();
        let (_, recs, _) = parse_reply(&reply(vec![rec(serde_json::json!({}))]), &ctx(&d, &events));
        let detail = recs[0].detail(&d);
        assert_eq!(detail.bucket.as_deref(), Some("conversion"));
        assert_eq!(detail.effort.as_deref(), Some("S"));
        let plan: MeasurementPlan =
            serde_json::from_str(detail.measurement_plan_json.as_deref().unwrap()).unwrap();
        assert_eq!(plan, recs[0].measurement);
        let refs: Vec<PlaybookRef> =
            serde_json::from_str(detail.playbook_refs_json.as_deref().unwrap()).unwrap();
        assert_eq!(refs[0].id, "UX-FIRST-SCREEN");
        let evidence: serde_json::Value =
            serde_json::from_str(detail.evidence_json.as_deref().unwrap()).unwrap();
        assert_eq!(evidence["refs"][0]["key"], "D-ENTRY-1");
        assert_eq!(evidence["refs"][0]["title"], "title of D-ENTRY-1");
        assert!(detail.quick_wins_json.is_none());
    }

    #[test]
    fn long_titles_are_cut_at_a_word() {
        assert_eq!(clip_at_word("alpha beta gamma", 12), "alpha beta…");
        assert_eq!(clip_at_word("short", 12), "short");
    }

    /// Phase 4: a plan's scope is readable by the sweep whichever form the
    /// model wrote it in, and a plan with an event metric pre-registers it —
    /// the goal event standing in when a conversion plan names none.
    #[test]
    fn a_plan_carries_a_readable_scope_and_tracks_its_event_metric() {
        let d = fixture();
        let events = BTreeSet::from([
            "signup_complete".to_string(),
            "checkout_started".to_string(),
            "order_completed".to_string(),
        ]);
        let (_, recs, report) = parse_reply(
            &reply(vec![
                rec(
                    serde_json::json!({"title": "Blog intros", "measurementPlan": {
                    "metric": "bounce_rate", "dir": "down", "scope": "entry:/blog/*"}}),
                ),
                rec(
                    serde_json::json!({"title": "Checkout step", "measurementPlan": {
                    "metric": "funnel_step_rate:checkout_started>order_completed", "dir": "up",
                    "scope": {"pathPrefix": "/checkout/"}}}),
                ),
                rec(serde_json::json!({"title": "Goal", "measurementPlan": {
                    "metric": "conversion_rate", "dir": "up"}})),
            ]),
            &ctx(&d, &events),
        );
        assert_eq!(recs.len(), 3, "{:?}", report.notes);

        let blog = &recs[0].measurement;
        let scope = blog.scope_spec.as_ref().unwrap();
        assert_eq!(scope.path.as_deref(), Some("/blog/*"));
        assert!(scope.entry);
        let detail = recs[0].detail(&d);
        assert!(detail.target_scope.as_deref().unwrap().contains("/blog/*"));

        let checkout = &recs[1].measurement;
        assert_eq!(checkout.from_event.as_deref(), Some("checkout_started"));
        assert_eq!(checkout.to_event.as_deref(), Some("order_completed"));
        assert_eq!(
            checkout.tracked_metric.as_deref(),
            Some("funnel_step_rate:checkout_started>order_completed")
        );
        let cs = checkout.scope_spec.as_ref().unwrap();
        assert_eq!(cs.path.as_deref(), Some("/checkout/*"));
        assert!(!cs.entry);

        let goal = &recs[2].measurement;
        assert_eq!(goal.event.as_deref(), Some("signup_complete"));
        assert_eq!(
            goal.tracked_metric.as_deref(),
            Some("conversion_rate:signup_complete")
        );
    }
}
