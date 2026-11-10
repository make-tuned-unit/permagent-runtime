//! Measure first, then change.
//!
//! Phase 4 tracks every action from Start, but one kind could never be
//! answered. When an action's own main metric reads an event the site does
//! not send yet, phase 3 puts that event into the coding-agent prompt, so the
//! change and its tracking ship together — and then there is no before-reading
//! by construction. The guardrails are still judged, but "did it help?" comes
//! out inconclusive for exactly the actions that needed new tracking.
//!
//! So those actions take two steps (the owner: "set up the tracking events
//! that let it measure the result of its proposal"):
//!
//! 1. **Instrument.** At Start the action enters [`Phase::Instrumenting`]. Its
//!    prompt ([`instrument_prompt`]) asks only for the missing events — no
//!    product or behaviour change — and its verify checks the event names are
//!    in the code. Events that simply start arriving count as step 1 shipping
//!    too (verified by event).
//! 2. **Accrue.** The sweep ([`advance`]) watches for the events. Once every
//!    one has been arriving for at least [`MIN_ARRIVAL_DAYS`] whole days AND
//!    that pre-period holds the sample the plan needs ([`sample_check`]), the
//!    before-reading is frozen from it ([`Phase::BaselineReady`]), the way
//!    Start freezes one. Events that never arrive within
//!    [`NEVER_ARRIVED_DAYS`] of step 1 shipping end the action
//!    `not_measurable` — "tracking never arrived" — as phase 4 ends a
//!    measurement whose events never came.
//! 3. **Change.** The owner starts step 2 ([`change_prompt`]: the original
//!    prompt minus the tracking already added). Its verify starts the
//!    measurement window from the ship day, and the verdict follows phase 4's
//!    rules — guardrails, confounding, calibration — against the step-1
//!    before-reading.
//!
//! "Ship together" at Start keeps the one-step behaviour, labelled as having
//! no before-reading. Everything lives in `tracking_json`; a two-step action is
//! one row, so Results and calibration count it once, with its step-2 outcome.

use super::diagnosis::{self, Improves};
use super::metrics::{
    self, DateRange, EventArrival, MetricScope, MetricWindow, TargetDir, TargetMetric, WINDOW_DAYS,
};
use super::power::{Judgement, PowerBasis, PowerCheck, Verdict, INFORMATIVE_MDE};
use super::recommendation::{InstrumentationItem, INSTRUMENTATION_HEADING};
use super::store::{self, GrowthActionRow, STATUS_JUDGED, VERIFIED_BY_EVENT};
use super::sweep;
use super::tracking::{self, MeasureSpec, TrackingRecord, JS_ERROR_EVENT};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use std::collections::BTreeSet;

/// Whole days the new events must have been arriving before their
/// before-reading may be frozen: one full week, so every weekday is in it.
pub const MIN_ARRIVAL_DAYS: i64 = 7;

/// Days after step 1 ships within which its events must start arriving.
/// Past this the action ends `not_measurable` ("tracking never arrived"):
/// two weeks is long enough for a deploy to reach production and for even a
/// rare outcome to fire once.
pub const NEVER_ARRIVED_DAYS: i64 = 14;

/// The longest the before-reading waits for its minimum sample. The longest
/// measurement window is 28 days and so is the longest before-window: a
/// pre-period past that cannot enlarge any reading, so waiting longer only
/// delays the change. At this point the before-reading is frozen anyway and
/// flagged as below the minimum sample.
pub const MAX_ACCRUAL_DAYS: i64 = 28;

/// Where a two-step action has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Step 1 started: the tracking is being added. Nothing is measured yet.
    Instrumenting,
    /// Step 1 shipped: waiting for the events to arrive and the sample to
    /// build.
    Accruing,
    /// The before-reading is frozen: step 2, the change, may start.
    BaselineReady,
    /// Step 2 started: the change is being built.
    ChangeStarted,
    /// Step 2 verified as shipped: the ordinary measurement has taken over.
    Shipped,
    /// The tracking never arrived; the action ended without a reading.
    NotMeasurable,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Instrumenting => "instrumenting",
            Self::Accruing => "accruing",
            Self::BaselineReady => "baseline_ready",
            Self::ChangeStarted => "change_started",
            Self::Shipped => "shipped",
            Self::NotMeasurable => "not_measurable",
        }
    }
}

/// Whether a pre-period holds the sample the plan needs, in the inputs phase
/// 3's power floor uses (`diagnosis::rate_mde` / `count_mde`): the smallest
/// change a 28-day comparison could show at this volume, against the change
/// the before-reading must be able to show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SampleCheck {
    /// Whole days of the pre-period read (whole weeks, at most 28).
    pub days: u32,
    /// The main metric over them: a rate, or a count.
    pub value: f64,
    /// What it rests on over those days: sessions for a conversion, the
    /// sessions that reached the first step for a funnel step, firings for a
    /// count.
    pub denominator: f64,
    /// The same volume per 28 days — the period a verdict compares.
    pub per_28_days: f64,
    /// The relative change the before-reading must be able to show.
    pub needed_rel: f64,
    /// The volume per 28 days that would show it, when one would.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needed_per_28_days: Option<f64>,
    /// The smallest relative change a 28-day comparison at this volume could
    /// show; `None` when none at all could (no conversions yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mde_rel: Option<f64>,
    pub met: bool,
}

/// `TrackingRecord::two_step`: a two-step action's own state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TwoStep {
    pub phase: Phase,
    /// The events step 1 adds: those the main metric reads that never fired
    /// in the 28 days before Start.
    pub events: Vec<String>,
    /// The plan's own target for the main metric, when it names one the
    /// before-reading can be compared with — what sets the sample it needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_target: Option<f64>,
    /// When step 1 was confirmed shipped (RFC3339, or the first event's
    /// timestamp as stored when the events arriving confirmed it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step1_shipped_at: Option<String>,
    /// git | self | event — how step 1 was confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step1_verified_by: Option<String>,
    /// The confirming check's own sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step1_detail: Option<String>,
    /// When the before-reading was frozen (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_ready_at: Option<String>,
    /// The first whole day every new event was arriving, `YYYY-MM-DD` — where
    /// the before-reading starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arriving_from: Option<String>,
    /// The sample the before-reading was frozen with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample: Option<SampleCheck>,
    /// Frozen at [`MAX_ACCRUAL_DAYS`] without the minimum sample: the main
    /// metric will likely read inconclusive, and the card says so.
    #[serde(default)]
    pub below_minimum_sample: bool,
    /// When the owner started step 2 (Send or Start), RFC3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step2_started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// Why it ended without a reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_reason: Option<String>,
}

impl TwoStep {
    /// Step 1 begins: the tracking for `events` is being added.
    pub fn begin(events: Vec<String>, plan_target: Option<f64>) -> Self {
        Self {
            phase: Phase::Instrumenting,
            events,
            plan_target,
            step1_shipped_at: None,
            step1_verified_by: None,
            step1_detail: None,
            baseline_ready_at: None,
            arriving_from: None,
            sample: None,
            below_minimum_sample: false,
            step2_started_at: None,
            ended_at: None,
            ended_reason: None,
        }
    }

    /// Step 1 is confirmed shipped — by its verify, or by its events
    /// arriving. Only from [`Phase::Instrumenting`]: a second confirmation
    /// cannot move the moment the 14-day clock started.
    pub fn step1_shipped(&mut self, at: &str, verified_by: &str, detail: Option<String>) {
        if self.phase != Phase::Instrumenting {
            return;
        }
        self.phase = Phase::Accruing;
        self.step1_shipped_at = Some(at.to_string());
        self.step1_verified_by = Some(verified_by.to_string());
        self.step1_detail = detail;
    }

    /// The owner starts step 2. Refused, with the reason the card shows,
    /// until the before-reading is frozen; a second start is a retry.
    pub fn start_step2(&mut self, at: &str) -> Result<(), String> {
        match self.phase {
            Phase::BaselineReady => {
                self.phase = Phase::ChangeStarted;
                if self.step2_started_at.is_none() {
                    self.step2_started_at = Some(at.to_string());
                }
                Ok(())
            }
            Phase::ChangeStarted | Phase::Shipped => Ok(()),
            Phase::Instrumenting => Err("Step 1 has not shipped yet. The tracking comes first; \
                                         the change waits until there is a before-reading."
                .to_string()),
            Phase::Accruing => Err("The change waits until there is a before-reading, and the \
                                    new tracking is still building one."
                .to_string()),
            Phase::NotMeasurable => Err("This action has ended: its tracking never arrived, so \
                                         there is no before-reading to measure the change \
                                         against."
                .to_string()),
        }
    }

    /// Step 2 is verified as shipped.
    pub fn change_shipped(&mut self, at: &str) {
        if matches!(self.phase, Phase::BaselineReady | Phase::ChangeStarted) {
            if self.step2_started_at.is_none() {
                self.step2_started_at = Some(at.to_string());
            }
            self.phase = Phase::Shipped;
        }
    }

    /// From when step 2's own work counts: its Start, else the moment the
    /// before-reading was frozen. Step 2's commit check reads only commits
    /// after this, so step 1's commit cannot verify the change.
    pub fn change_since(&self) -> Option<&str> {
        self.step2_started_at
            .as_deref()
            .or(self.baseline_ready_at.as_deref())
    }
}

/// How Results names an action that ended because its tracking never
/// arrived. Its change never shipped, so it is never counted as implemented,
/// judged or graded — only as not measurable, under this label, apart from a
/// change that shipped and could not be judged.
pub const NEVER_ARRIVED_LABEL: &str = "tracking never arrived; the change was not shipped";

/// Did this two-step action end because its tracking never arrived, with its
/// change never shipped? Such an action is not "implemented": Results counts
/// it only as not measurable ([`NEVER_ARRIVED_LABEL`]) and calibration never
/// grades it — there was no prediction to test.
pub fn ended_unshipped(row: &GrowthActionRow) -> bool {
    row.verified_at.is_none()
        && row
            .tracking_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<TrackingRecord>(raw).ok())
            .and_then(|record| record.two_step)
            .is_some_and(|two| two.phase == Phase::NotMeasurable)
}

// ── Which actions take two steps ────────────────────────────────────────────

/// Is this action's whole job adding measurement? Measuring it first would be
/// the action itself, so it never takes two steps.
pub fn measurement_only(row: &GrowthActionRow) -> bool {
    row.bucket.as_deref() == Some("measurement")
        || row.category.as_deref() == Some("measurement")
        || row
            .evidence_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|doc| doc.get("measurementOnly").and_then(|v| v.as_bool()))
            .unwrap_or(false)
}

/// The events `metric` reads that the site has not sent (`sent` is what it
/// did send over the 28 days before). A missing `js_error` is a site without
/// script errors, never missing tracking.
pub fn missing_events(metric: &TargetMetric, sent: &BTreeSet<String>) -> Vec<String> {
    metric
        .events()
        .into_iter()
        .filter(|e| e != JS_ERROR_EVENT && !sent.contains(e))
        .collect()
}

/// The events that make a started action two steps, read from what Start
/// froze: the main metric's events that never fired in the 28 days before
/// Start (`Baseline::events_missing_before` — phase 4's "events the plan
/// needs" against what is collected). Empty — one step — for a
/// measurement-only action, a metric this site cannot read at all, and every
/// action whose main metric is already collected. A guardrail's missing event
/// does not count: the main metric is what "did it help?" is asked of.
pub fn qualifying_events(row: &GrowthActionRow, start: &sweep::Baseline) -> Vec<String> {
    if measurement_only(row) || start.not_measurable.is_some() {
        return Vec::new();
    }
    start
        .metric
        .events()
        .into_iter()
        .filter(|e| start.events_missing_before.contains(e))
        .collect()
}

/// The same question asked of a suggestion before it is started, for the
/// card: which events Start would make step 1 add.
pub fn hint_events(
    row: &GrowthActionRow,
    metric: &TargetMetric,
    sent: &BTreeSet<String>,
) -> Vec<String> {
    if measurement_only(row) {
        return Vec::new();
    }
    missing_events(metric, sent)
}

/// The plan's target for `metric`, when the plan's own main claim is that
/// metric and its target is a rate a before-reading can be compared with.
pub fn plan_target(
    row: &GrowthActionRow,
    metric: &TargetMetric,
    goal_event: Option<&str>,
) -> Option<f64> {
    if !metric.is_ratio() {
        return None;
    }
    let plan = tracking::plan_of(row)?;
    if tracking::metric_from_plan(&plan, goal_event).as_ref() != Some(metric) {
        return None;
    }
    plan.target
        .filter(|t| t.is_finite() && *t > 0.0 && *t <= 1.0)
}

// ── The two prompts ─────────────────────────────────────────────────────────

fn quoted(events: &[String]) -> String {
    events
        .iter()
        .map(|e| format!("`{e}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn default_when(metric: &TargetMetric, event: &str) -> &'static str {
    match metric {
        TargetMetric::ConversionRate { .. } => {
            "at the moment a visitor completes it, once per completion"
        }
        TargetMetric::FunnelStepRate { from, .. } if from == event => {
            "when a visitor reaches that step"
        }
        TargetMetric::FunnelStepRate { .. } => "when a visitor completes that step",
        _ => "each time it happens",
    }
}

/// Step 1's coding-agent prompt: the missing events — names, properties,
/// where they fire, how to verify them — and explicitly no product or
/// behaviour change. It never carries the change itself, not even its title:
/// an agent shown the change is an agent that may make it, and a change
/// shipped with its tracking has no before-reading.
pub fn instrument_prompt(
    metric: &TargetMetric,
    events: &[String],
    items: &[InstrumentationItem],
    scope: Option<&MetricScope>,
) -> String {
    let mut out =
        String::from("Step 1 of 2: add measurement only. Make no product or behaviour change.\n\n");
    out.push_str(&format!(
        "Grow will judge a later change on {}, but this site does not send {} yet, so there is \
         nothing to compare that change against. This step adds only the tracking. The change \
         is step 2, and it waits until these events have been arriving for at least \
         {MIN_ARRIVAL_DAYS} days with enough traffic to give a before-reading.\n\n",
        metric.label(),
        quoted(events),
    ));
    out.push_str(
        "Events to add. Send each with `permagent.event(name, props)`, server-side where the \
         outcome happens on the server:\n",
    );
    for event in events {
        let item = items.iter().find(|i| i.event == *event);
        out.push_str(&format!("- `{event}`"));
        if let Some(props) = item.map(|i| &i.properties).filter(|p| !p.is_empty()) {
            out.push_str(&format!(" with properties {}", props.join(", ")));
        }
        let when = item
            .and_then(|i| i.when.clone())
            .unwrap_or_else(|| default_when(metric, event).to_string());
        out.push_str(&format!(" — fire it {when}"));
        if let Some(side) = item.and_then(|i| i.side.as_deref()) {
            out.push_str(&format!(" ({side}-side)"));
        }
        out.push('\n');
    }
    out.push_str(
        "\nWhere they fire: in the product exactly as it is today — its existing pages, forms \
         and flows",
    );
    if let Some(path) = scope.and_then(|s| s.path.as_deref()) {
        out.push_str(&format!(", on {path}"));
    }
    out.push_str(".\n\n");
    out.push_str(
        "Rules for this step:\n\
         - Do not change any product behaviour, UI, layout, copy, pricing, flows, performance \
         or SEO, and do not refactor beyond the lines that send these events.\n\
         - Use these exact names; do not rename or remove existing events.\n\
         - Never put personal data (emails, names, free text a visitor typed) in properties.\n\n",
    );
    out.push_str(
        "How to verify:\n\
         1. The event names appear in the code where they fire. Grow's step-1 check looks for \
         them in the repo.\n\
         2. Trigger each one locally and confirm, in the browser's network tab or the server \
         log, that it is sent with exactly that name.\n\
         3. Deploy. Grow then watches for the events to arrive and freezes the before-reading on \
         its own.\n",
    );
    out
}

/// The artifact without the tracking section phase 3 appended to it
/// (`recommendation::instrumentation_section`).
pub fn strip_instrumentation(artifact: &str) -> &str {
    match artifact.find(INSTRUMENTATION_HEADING) {
        Some(at) => artifact.get(..at).unwrap_or(artifact),
        None => artifact,
    }
}

/// Step 2's coding-agent prompt: the original prompt minus the tracking step 1
/// already added, and a line saying those events must stay as they are — the
/// before-reading was frozen against them.
pub fn change_prompt(artifact: Option<&str>, change: &str, events: &[String]) -> String {
    let base = artifact
        .map(strip_instrumentation)
        .map(str::trim_end)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("In this project's repo: {}", change.trim()));
    format!(
        "{base}\n\nThe tracking for {} was added in step 1 and is already arriving; Grow froze \
         the before-reading from it. Do not add, rename, move or remove those events in this \
         change.",
        quoted(events)
    )
}

// ── The before-reading's minimum sample ─────────────────────────────────────

/// The relative change the before-reading must be able to show: the plan's
/// own target against the measured value, when it names one, but never more
/// than [`INFORMATIVE_MDE`] — the size phase 4 calls a null result informative
/// at. A plan that claims a huge lift still needs a before-reading able to
/// see a moderate one.
pub fn needed_change(plan_target: Option<f64>, measured: f64) -> f64 {
    plan_target
        .filter(|t| t.is_finite() && *t > 0.0 && measured > 0.0)
        .map(|t| (t / measured - 1.0).abs())
        .filter(|r| r.is_finite() && *r > 1e-9)
        .map_or(INFORMATIVE_MDE, |r| r.min(INFORMATIVE_MDE))
}

/// Does this pre-period reading hold the sample the plan needs? Its volume is
/// projected to 28 days — the period a verdict compares — and held to the
/// same power floor phase 3 sizes plans with.
pub fn sample_check(
    metric: &TargetMetric,
    dir: TargetDir,
    window: &MetricWindow,
    plan_target: Option<f64>,
) -> SampleCheck {
    let days = window.days.max(1);
    let per_28_days = window.denominator.max(0.0) * 28.0 / f64::from(days);
    let needed_rel = needed_change(plan_target, window.value);
    // Saturating and NaN-safe: an `as` cast from f64 never panics.
    let n = per_28_days.floor() as i64;
    let (mde_rel, needed_per_28_days) = if metric.is_ratio() {
        let improves = match dir {
            TargetDir::Up => Improves::Up,
            TargetDir::Down => Improves::Down,
        };
        (
            diagnosis::rate_mde(window.value, n, improves),
            diagnosis::rate_n_needed(window.value, needed_rel, improves),
        )
    } else {
        (
            diagnosis::count_mde(n),
            diagnosis::count_n_needed(needed_rel),
        )
    };
    SampleCheck {
        days: window.days,
        value: window.value,
        denominator: window.denominator,
        per_28_days,
        needed_rel,
        needed_per_28_days,
        mde_rel,
        met: mde_rel.is_some_and(|m| m <= needed_rel + 1e-9),
    }
}

// ── Progress, read live ─────────────────────────────────────────────────────

fn iso(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// The UTC day of a stored timestamp: RFC3339, or anything that starts with a
/// date.
fn day_of(stamp: &str) -> Option<NaiveDate> {
    DateTime::parse_from_rfc3339(stamp)
        .map(|t| t.with_timezone(&Utc).date_naive())
        .ok()
        .or_else(|| {
            stamp
                .get(..10)
                .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
        })
}

/// Where step 1's tracking has got to, as of `now`. One reading for the
/// sweep and the card, so the two cannot disagree.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// Each new event since Start: how many human firings, and the first.
    pub arrivals: Vec<EventArrival>,
    pub all_arrived: bool,
    /// The first whole day every new event was arriving.
    pub arriving_from: Option<NaiveDate>,
    /// Whole days from `arriving_from` to today.
    pub days_arriving: i64,
    /// The pre-period's sample, once it spans [`MIN_ARRIVAL_DAYS`].
    pub sample: Option<SampleCheck>,
    /// Arriving for [`MIN_ARRIVAL_DAYS`] and the minimum sample met — or
    /// [`MAX_ACCRUAL_DAYS`] reached.
    pub ready: bool,
    /// Ready only because [`MAX_ACCRUAL_DAYS`] passed.
    pub below_minimum_sample: bool,
    /// The day step 1 counts as never having arrived, once it has shipped.
    pub gives_up_on: Option<NaiveDate>,
    pub never_arrived: bool,
}

/// Read a two-step action's progress.
///
/// Arrivals are counted from Start: no new event fired in the 28 days before
/// it (that is what qualified the action), so any firing since is the new
/// tracking — including firings before the owner pressed Verify. The
/// pre-period starts the day AFTER the last of them first fired, so a partly
/// covered day is never in it.
pub async fn read_progress(
    pool: &Pool<Sqlite>,
    project_id: &str,
    record: &TrackingRecord,
    two: &TwoStep,
    now: DateTime<Utc>,
) -> anyhow::Result<Progress> {
    let today = now.date_naive();
    let since = day_of(&record.started_at).unwrap_or(today);
    let arrivals = metrics::event_arrivals(pool, project_id, &two.events, since).await?;
    let all_arrived = !arrivals.is_empty() && arrivals.iter().all(|a| a.count > 0);
    let arriving_from = if all_arrived {
        arrivals
            .iter()
            .filter_map(|a| a.first_seen.as_deref().and_then(day_of))
            .max()
            .map(|d| d + Duration::days(1))
    } else {
        None
    };
    let days_arriving = arriving_from.map_or(0, |from| (today - from).num_days().max(0));
    let mut sample = None;
    if let (Some(from), Some(start)) = (arriving_from, record.baseline.as_ref()) {
        if days_arriving >= MIN_ARRIVAL_DAYS {
            let cover = sweep::covered_days(from, today);
            let range = DateRange {
                start: today - Duration::days(i64::from(cover)),
                end: today,
            };
            let window =
                metrics::load_window(pool, project_id, &start.metric, start.scope.as_ref(), range)
                    .await?;
            sample = Some(sample_check(
                &start.metric,
                start.dir,
                &window,
                two.plan_target,
            ));
        }
    }
    let met = sample.as_ref().is_some_and(|s| s.met);
    let ready = all_arrived
        && sample.is_some()
        && days_arriving >= MIN_ARRIVAL_DAYS
        && (met || days_arriving >= MAX_ACCRUAL_DAYS);
    let gives_up_on = two
        .step1_shipped_at
        .as_deref()
        .and_then(day_of)
        .map(|d| d + Duration::days(NEVER_ARRIVED_DAYS));
    let never_arrived = !all_arrived && gives_up_on.is_some_and(|d| today >= d);
    Ok(Progress {
        arrivals,
        all_arrived,
        arriving_from,
        days_arriving,
        sample,
        ready,
        below_minimum_sample: ready && !met,
        gives_up_on,
        never_arrived,
    })
}

// ── The sweep's two-step pass ───────────────────────────────────────────────

/// What one pass moved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdvanceReport {
    pub considered: usize,
    /// Step 1 confirmed by its events arriving.
    pub step1_seen: usize,
    /// Before-readings frozen.
    pub baselines_ready: usize,
    /// Ended `not_measurable`: the tracking never arrived.
    pub ended: usize,
    pub errors: Vec<String>,
    /// Projects whose board changed, deduplicated, for the caller to
    /// announce.
    pub projects_changed: Vec<String>,
}

/// Move every two-step action along: step 1 seen arriving, the
/// before-reading frozen once it is ready, or the action ended when its
/// tracking never arrived.
///
/// Idempotent and local, like `sweep::run`: it reads `analytics_events`,
/// writes only `tracking_json` (compare-and-swap, so a route writing the same
/// record at the same moment wins and this pass re-reads next time) and, for
/// an ended action, its one outcome row and status. Errors on one action are
/// collected, not propagated.
pub async fn advance(pool: &Pool<Sqlite>, now: DateTime<Utc>) -> anyhow::Result<AdvanceReport> {
    let mut report = AdvanceReport::default();
    for row in store::two_step_candidates(pool).await? {
        let Some(raw) = row.tracking_json.clone() else {
            continue;
        };
        let mut record: TrackingRecord = match serde_json::from_str(&raw) {
            Ok(r) => r,
            Err(e) => {
                report
                    .errors
                    .push(format!("action {}: unreadable tracking: {e}", row.id));
                continue;
            }
        };
        let Some(mut two) = record.two_step.clone() else {
            continue;
        };
        report.considered += 1;
        let was = two.clone();
        if let Err(e) = step(pool, &row, &mut record, &mut two, now).await {
            report.errors.push(format!("action {}: {e}", row.id));
            continue;
        }
        let mut changed = false;
        if two != was {
            record.two_step = Some(two.clone());
            let encoded = match serde_json::to_string(&record) {
                Ok(s) => s,
                Err(e) => {
                    report.errors.push(format!("action {}: {e}", row.id));
                    continue;
                }
            };
            match store::swap_tracking(pool, &row.project_id, &row.id, &raw, &encoded).await {
                Ok(true) => {
                    changed = true;
                    if was.phase == Phase::Instrumenting && two.phase != Phase::Instrumenting {
                        report.step1_seen += 1;
                    }
                    if two.phase == Phase::BaselineReady {
                        report.baselines_ready += 1;
                    }
                    if two.phase == Phase::NotMeasurable {
                        report.ended += 1;
                    }
                }
                // Another writer moved it first; read again next pass.
                Ok(false) => continue,
                Err(e) => {
                    report.errors.push(format!("action {}: {e}", row.id));
                    continue;
                }
            }
        }
        // Also repairs an end whose outcome write failed last pass: the row is
        // still `in_progress`, so it is still a candidate.
        if two.phase == Phase::NotMeasurable {
            match finish_not_measurable(pool, &row, &record, &two, now).await {
                Ok(()) => changed = true,
                Err(e) => report
                    .errors
                    .push(format!("action {}: ending it: {e}", row.id)),
            }
        }
        if changed && !report.projects_changed.contains(&row.project_id) {
            report.projects_changed.push(row.project_id.clone());
        }
    }
    Ok(report)
}

async fn step(
    pool: &Pool<Sqlite>,
    row: &GrowthActionRow,
    record: &mut TrackingRecord,
    two: &mut TwoStep,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    if !matches!(two.phase, Phase::Instrumenting | Phase::Accruing) {
        return Ok(());
    }
    let progress = read_progress(pool, &row.project_id, record, two, now).await?;
    if two.phase == Phase::Instrumenting {
        if !progress.all_arrived {
            return Ok(());
        }
        // The events arriving is itself the evidence step 1 shipped.
        let first = progress
            .arrivals
            .iter()
            .filter_map(|a| a.first_seen.clone())
            .max()
            .unwrap_or_else(|| now.to_rfc3339());
        let detail = format!(
            "{} began arriving in this project's analytics, so step 1 counts as shipped.",
            quoted(&two.events)
        );
        two.step1_shipped(&first, VERIFIED_BY_EVENT, Some(detail));
    }
    if progress.ready {
        let (Some(from), Some(start)) = (progress.arriving_from, record.baseline.as_ref()) else {
            return Ok(());
        };
        let spec = MeasureSpec {
            metric: start.metric.clone(),
            dir: start.dir,
            scope: start.scope.clone(),
            guardrails: sweep::guardrail_specs(start),
        };
        let frozen =
            sweep::freeze_pre_period(pool, &row.project_id, &spec, now.date_naive(), from, now)
                .await?;
        record.baseline = Some(frozen);
        two.phase = Phase::BaselineReady;
        two.baseline_ready_at = Some(now.to_rfc3339());
        two.arriving_from = Some(iso(from));
        two.sample = progress.sample;
        two.below_minimum_sample = progress.below_minimum_sample;
    } else if progress.never_arrived {
        let missing: Vec<String> = progress
            .arrivals
            .iter()
            .filter(|a| a.count == 0)
            .map(|a| a.event.clone())
            .collect();
        let shipped = progress
            .gives_up_on
            .map(|d| iso(d - Duration::days(NEVER_ARRIVED_DAYS)))
            .unwrap_or_default();
        two.phase = Phase::NotMeasurable;
        two.ended_at = Some(now.to_rfc3339());
        two.ended_reason = Some(format!(
            "tracking never arrived: {} {} not fired in the {NEVER_ARRIVED_DAYS} days since step \
             1 shipped ({shipped})",
            quoted(&missing),
            if missing.len() == 1 { "has" } else { "have" },
        ));
    }
    Ok(())
}

/// End an action whose tracking never arrived the way phase 4 ends a
/// measurement whose events never came: one `not_measurable` outcome on the
/// final window, with the reason, and the row `judged`. Idempotent — the
/// outcome is `INSERT OR REPLACE`.
async fn finish_not_measurable(
    pool: &Pool<Sqlite>,
    row: &GrowthActionRow,
    record: &TrackingRecord,
    two: &TwoStep,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let metric = record
        .baseline
        .as_ref()
        .map(|b| b.metric.clone())
        .or_else(|| {
            row.target_metric
                .as_deref()
                .and_then(|m| TargetMetric::parse(m).ok())
        });
    if let Some(metric) = metric {
        let final_window = WINDOW_DAYS[WINDOW_DAYS.len() - 1];
        let shipped = two
            .step1_shipped_at
            .as_deref()
            .and_then(day_of)
            .unwrap_or_else(|| now.date_naive());
        let empty = |start: NaiveDate, end: NaiveDate| MetricWindow {
            start: iso(start),
            end: iso(end),
            days: u32::try_from((end - start).num_days().max(0)).unwrap_or(0),
            metric: metric.clone(),
            value: 0.0,
            denominator: 0.0,
            pageviews: 0,
            sessions: 0,
        };
        let before = record
            .baseline
            .as_ref()
            .and_then(|b| b.before.get(&final_window).cloned())
            .unwrap_or_else(|| empty(shipped - Duration::days(i64::from(final_window)), shipped));
        let after = empty(shipped, shipped + Duration::days(NEVER_ARRIVED_DAYS));
        let reason = two
            .ended_reason
            .clone()
            .unwrap_or_else(|| "tracking never arrived".to_string());
        let judgement = Judgement {
            verdict: Verdict::NotMeasurable,
            delta_pct: None,
            rationale: format!(
                "Not measurable: {reason}, so there was never a before-reading to judge the \
                 change against, and step 2 never started."
            ),
            confounders: Vec::new(),
            power: PowerCheck {
                threshold_abs: f64::INFINITY,
                threshold_pct: None,
                basis: PowerBasis::Poisson,
                weeks_observed: 0,
                weekly_sd: None,
            },
            interval_pct: None,
            primary_verdict: Verdict::NotMeasurable,
            guardrails: Vec::new(),
        };
        store::upsert_outcome(
            pool,
            &row.id,
            final_window,
            &before,
            &after,
            &judgement,
            &now.to_rfc3339(),
        )
        .await?;
    }
    store::set_status(pool, &row.project_id, &row.id, STATUS_JUDGED, None).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::growth::recommendation::MeasurementPlan;
    use crate::growth::store::{ActionDetail, ActionSeed, VERIFIED_BY_GIT};
    use crate::session::spectral_schema::{
        apply_analytics_events_schema, apply_growth_actions_schema,
    };
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> Pool<Sqlite> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        apply_analytics_events_schema(&pool).await.unwrap();
        apply_growth_actions_schema(&pool).await.unwrap();
        pool
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn conversion() -> TargetMetric {
        TargetMetric::parse("conversion_rate:signup_complete").unwrap()
    }

    /// `per_day` sessions with one pageview each on each day of
    /// `[start, start + days)`, the first `converting` of them firing
    /// `signup_complete` when `from` (a day) has been reached. One statement
    /// per day.
    async fn traffic(
        pool: &Pool<Sqlite>,
        start: NaiveDate,
        days: i64,
        per_day: u32,
        converting: u32,
        converts_from: Option<NaiveDate>,
    ) {
        for back in 0..days {
            let date = start + Duration::days(back);
            let mut values = Vec::new();
            for i in 0..per_day {
                values.push(format!(
                    "('p1', 'pageview', '/signup', NULL, 'v{date}{i}', '{date}-s{i}', 0, \
                     '{date}T10:00:00Z')"
                ));
                if i < converting && converts_from.is_some_and(|from| date >= from) {
                    values.push(format!(
                        "('p1', 'event', '/signup', 'signup_complete', 'v{date}{i}', \
                         '{date}-s{i}', 0, '{date}T10:05:00Z')"
                    ));
                }
            }
            if values.is_empty() {
                continue;
            }
            // Test-only fixture: every value is a literal or a NaiveDate.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO analytics_events
                    (project_id, kind, path, name, visitor_hash, session_id, is_bot, created_at)
                 VALUES {}",
                values.join(",")
            )))
            .execute(pool)
            .await
            .unwrap();
        }
    }

    fn spec() -> MeasureSpec {
        MeasureSpec {
            metric: conversion(),
            dir: TargetDir::Up,
            scope: MetricScope::parse("page:/signup"),
            guardrails: Vec::new(),
        }
    }

    /// Mint an action, start it at `started_at` the way the route does —
    /// freeze, qualify, record — and return the row.
    async fn started(pool: &Pool<Sqlite>, started_at: &str) -> GrowthActionRow {
        let row = store::upsert_suggested(
            pool,
            "p1",
            &ActionSeed {
                title: "Shorten the signup form".into(),
                recommendation: "Cut the form to email and password".into(),
                category: Some("conversion".into()),
                artifact_kind: Some("prompt".into()),
                artifact: None,
                target_metric: Some(conversion().canonical()),
                target_dir: Some("up".into()),
                detail: None,
            },
        )
        .await
        .unwrap();
        store::set_status(pool, "p1", &row.id, store::STATUS_IN_PROGRESS, None)
            .await
            .unwrap();
        let s = spec();
        let start = sweep::freeze_at_start(pool, "p1", &s, at(started_at))
            .await
            .unwrap();
        let events = qualifying_events(&row, &start);
        assert_eq!(events, vec!["signup_complete".to_string()]);
        let record = TrackingRecord {
            started_at: at(started_at).to_rfc3339(),
            not_measurable: start.not_measurable.clone(),
            baseline: Some(start),
            two_step: Some(TwoStep::begin(events, None)),
            ship_together: None,
        };
        store::record_tracking(
            pool,
            "p1",
            &row.id,
            &serde_json::to_string(&record).unwrap(),
            Some((&s.metric, s.dir)),
            None,
        )
        .await
        .unwrap()
        .unwrap()
    }

    /// Mark step 1 shipped on the stored record, as its verify does.
    async fn ship_step1(pool: &Pool<Sqlite>, row: &GrowthActionRow, at: &str) {
        let raw = row.tracking_json.clone().unwrap();
        let mut record: TrackingRecord = serde_json::from_str(&raw).unwrap();
        let mut two = record.two_step.clone().unwrap();
        two.step1_shipped(at, VERIFIED_BY_GIT, Some("found in src/signup.tsx".into()));
        record.two_step = Some(two);
        assert!(store::swap_tracking(
            pool,
            "p1",
            &row.id,
            &raw,
            &serde_json::to_string(&record).unwrap()
        )
        .await
        .unwrap());
    }

    async fn record_of(pool: &Pool<Sqlite>, id: &str) -> (GrowthActionRow, TrackingRecord) {
        let row = store::get(pool, "p1", id).await.unwrap().unwrap();
        let record = serde_json::from_str(row.tracking_json.as_deref().unwrap()).unwrap();
        (row, record)
    }

    fn row_with(plan: Option<MeasurementPlan>, bucket: Option<&str>) -> GrowthActionRow {
        GrowthActionRow {
            id: "a1".into(),
            bucket: bucket.map(str::to_string),
            measurement_plan_json: plan.map(|p| serde_json::to_string(&p).unwrap()),
            ..Default::default()
        }
    }

    fn start_baseline(metric: &str, missing: &[&str], not_measurable: bool) -> sweep::Baseline {
        let reason: Option<&str> = not_measurable.then_some("no device column");
        serde_json::from_value(serde_json::json!({
            "metric": metric, "dir": "up", "pivot": "", "takenAt": "2026-08-01T09:00:00Z",
            "before": {}, "weekly": [], "earliestEvent": "2026-05-01",
            "eventsMissingBefore": missing,
            "notMeasurable": reason,
        }))
        .unwrap()
    }

    /// Which actions get two steps: one whose MAIN metric reads an event the
    /// site has not sent — and no other.
    #[test]
    fn only_a_main_metric_on_an_unsent_event_takes_two_steps() {
        let row = row_with(None, Some("conversion"));
        let sent = BTreeSet::from(["signup_complete".to_string()]);
        let none = BTreeSet::new();

        // Before Start, for the card.
        assert_eq!(
            hint_events(&row, &conversion(), &none),
            vec!["signup_complete".to_string()]
        );
        assert!(hint_events(&row, &conversion(), &sent).is_empty());
        let funnel = TargetMetric::parse("funnel_step_rate:plan_view>signup_complete").unwrap();
        assert_eq!(
            hint_events(&row, &funnel, &sent),
            vec!["plan_view".to_string()],
            "only the step the site does not send"
        );
        assert!(hint_events(&row, &TargetMetric::Sessions, &none).is_empty());
        assert!(hint_events(&row, &TargetMetric::BounceRate, &none).is_empty());
        // A measurement-only action IS the tracking.
        assert!(hint_events(&row_with(None, Some("measurement")), &conversion(), &none).is_empty());

        // At Start, from what was frozen.
        let missing = start_baseline(
            "conversion_rate:signup_complete",
            &["signup_complete"],
            false,
        );
        assert_eq!(
            qualifying_events(&row, &missing),
            vec!["signup_complete".to_string()]
        );
        let collected = start_baseline("conversion_rate:signup_complete", &[], false);
        assert!(qualifying_events(&row, &collected).is_empty());
        // A guardrail's missing event does not make it two steps.
        let guard_only = start_baseline("bounce_rate", &["signup_complete"], false);
        assert!(qualifying_events(&row, &guard_only).is_empty());
        // Nor does a metric this site cannot read at all.
        let unreadable = start_baseline(
            "conversion_rate:signup_complete",
            &["signup_complete"],
            true,
        );
        assert!(qualifying_events(&row, &unreadable).is_empty());
        assert!(qualifying_events(&row_with(None, Some("measurement")), &missing).is_empty());
    }

    /// Step 1's prompt asks for the tracking and nothing else; step 2's is the
    /// original prompt without the tracking step 1 already added.
    #[test]
    fn the_step_one_prompt_carries_no_product_change() {
        let items = vec![InstrumentationItem {
            event: "signup_complete".into(),
            properties: vec!["plan".into()],
            when: Some("when the account is created".into()),
            side: Some("server".into()),
            collected: false,
        }];
        let prompt = instrument_prompt(
            &conversion(),
            &["signup_complete".to_string()],
            &items,
            MetricScope::parse("page:/signup").as_ref(),
        );
        assert!(
            prompt.starts_with("Step 1 of 2: add measurement only."),
            "{prompt}"
        );
        assert!(prompt.contains("- `signup_complete` with properties plan — fire it when the account is created (server-side)"), "{prompt}");
        assert!(prompt.contains("on /signup"), "{prompt}");
        assert!(
            prompt.contains("Do not change any product behaviour"),
            "{prompt}"
        );
        assert!(prompt.contains("How to verify:"), "{prompt}");
        // The change itself is nowhere in it.
        for change in [
            "Shorten the signup form",
            "Cut the form",
            "email and password",
        ] {
            assert!(
                !prompt.contains(change),
                "{change} leaked into step 1: {prompt}"
            );
        }
        // An event the plan gave no detail for still says where it fires.
        let bare = instrument_prompt(&conversion(), &["signup_complete".to_string()], &[], None);
        assert!(
            bare.contains("fire it at the moment a visitor completes it"),
            "{bare}"
        );

        // Step 2: the tracking section phase 3 appended is cut, and the events
        // are left alone.
        let artifact = format!(
            "In this repo, cut the signup form to email and password.{}",
            crate::growth::recommendation::instrumentation_section(&[&items[0]])
        );
        let change = change_prompt(
            Some(&artifact),
            "Cut the form",
            &["signup_complete".to_string()],
        );
        assert!(change.starts_with("In this repo, cut the signup form to email and password."));
        assert!(!change.contains(INSTRUMENTATION_HEADING), "{change}");
        assert!(change.contains("was added in step 1"), "{change}");
        assert!(change.contains("Do not add, rename, move or remove those events"));
        let made = change_prompt(None, "Cut the form", &["signup_complete".to_string()]);
        assert!(
            made.starts_with("In this project's repo: Cut the form"),
            "{made}"
        );
    }

    /// The minimum sample is phase 3's power floor at the pre-period's volume,
    /// projected to the 28 days a verdict compares.
    #[test]
    fn the_minimum_sample_is_the_power_floor_at_this_volume() {
        let window = |sessions: f64, value: f64| MetricWindow {
            start: "2026-08-05".into(),
            end: "2026-08-12".into(),
            days: 7,
            metric: conversion(),
            value,
            denominator: sessions,
            pageviews: 0,
            sessions: 0,
        };
        // 700 sessions a week at 10% ≈ 2,800 per 28 days: a 25% change is
        // visible (≈2,500 needed).
        let busy = sample_check(&conversion(), TargetDir::Up, &window(700.0, 0.1), None);
        assert!(busy.met, "{busy:?}");
        assert!((busy.per_28_days - 2800.0).abs() < 1e-6);
        assert_eq!(busy.needed_rel, INFORMATIVE_MDE);
        assert!(busy.needed_per_28_days.unwrap() < 2800.0);
        // 70 a week cannot see it.
        let quiet = sample_check(&conversion(), TargetDir::Up, &window(70.0, 0.1), None);
        assert!(!quiet.met, "{quiet:?}");
        assert!(quiet.needed_per_28_days.unwrap() > quiet.per_28_days);
        // No conversion yet: no rate, no sample.
        assert!(!sample_check(&conversion(), TargetDir::Up, &window(700.0, 0.0), None).met);
        // A plan aiming at a smaller change needs more; one aiming at a bigger
        // one still needs to see a 25% change.
        assert!((needed_change(Some(0.11), 0.1) - 0.1).abs() < 1e-9);
        assert_eq!(needed_change(Some(0.5), 0.1), INFORMATIVE_MDE);
        assert!(
            !sample_check(
                &conversion(),
                TargetDir::Up,
                &window(700.0, 0.1),
                Some(0.105)
            )
            .met
        );
    }

    /// Baseline-ready needs BOTH a week of arrivals and the minimum sample,
    /// and the before-reading is frozen from that pre-period only.
    #[tokio::test]
    async fn the_before_reading_waits_for_a_week_and_the_minimum_sample() {
        let pool = pool().await;
        // 100 sessions a day on /signup from July; signup_complete starts
        // firing on Aug 4 for 10 of them.
        traffic(
            &pool,
            day("2026-07-01"),
            60,
            100,
            10,
            Some(day("2026-08-04")),
        )
        .await;
        let row = started(&pool, "2026-08-01T09:00:00Z").await;
        ship_step1(&pool, &row, "2026-08-03T15:00:00Z").await;

        // Six whole days (Aug 5–10): not yet.
        let early = advance(&pool, at("2026-08-11T03:00:00Z")).await.unwrap();
        assert_eq!(early.considered, 1);
        assert_eq!(early.baselines_ready, 0, "{early:?}");
        let (_, record) = record_of(&pool, &row.id).await;
        assert_eq!(record.two_step.as_ref().unwrap().phase, Phase::Accruing);

        // Seven whole days and 2,800 sessions per 28 days: ready.
        let ready = advance(&pool, at("2026-08-12T03:00:00Z")).await.unwrap();
        assert_eq!(ready.baselines_ready, 1, "{ready:?}");
        assert_eq!(ready.projects_changed, vec!["p1".to_string()]);
        let (row, record) = record_of(&pool, &row.id).await;
        assert_eq!(
            row.status,
            store::STATUS_IN_PROGRESS,
            "the change has not shipped"
        );
        let two = record.two_step.unwrap();
        assert_eq!(two.phase, Phase::BaselineReady);
        assert_eq!(two.arriving_from.as_deref(), Some("2026-08-05"));
        assert!(two.sample.as_ref().unwrap().met);
        assert!(!two.below_minimum_sample);
        let b = record.baseline.unwrap();
        assert_eq!(b.pre_period_from.as_deref(), Some("2026-08-05"));
        assert!(b.frozen_at_start.is_some());
        // Every window reads the pre-period, never the zeros before it.
        assert_eq!(b.before[&7].start, "2026-08-05");
        assert_eq!(b.before[&7].end, "2026-08-12");
        assert_eq!(
            b.before[&28].start, "2026-08-05",
            "a rate is read over the weeks there are"
        );
        assert_eq!(b.before[&28].days, 7);
        assert!(
            (b.before[&28].value - 0.1).abs() < 1e-9,
            "{:?}",
            b.before[&28]
        );
        assert!(b.weekly.is_empty(), "no history from before the tracking");
        assert!(b.events_missing_before.is_empty());
        assert_eq!(b.windows(), vec![7, 14, 28]);
        assert!(b.note.as_deref().unwrap().contains("step-1 pre-period"));

        // A second pass changes nothing.
        let again = advance(&pool, at("2026-08-12T09:00:00Z")).await.unwrap();
        assert_eq!(again.baselines_ready, 0);
        assert!(again.projects_changed.is_empty());
    }

    /// A week of arrivals is not enough on its own: a quiet site waits for
    /// the sample, and at 28 days is frozen anyway, flagged.
    #[tokio::test]
    async fn a_quiet_site_waits_for_the_sample_then_is_flagged_at_four_weeks() {
        let pool = pool().await;
        traffic(&pool, day("2026-07-01"), 75, 10, 1, Some(day("2026-08-04"))).await;
        let row = started(&pool, "2026-08-01T09:00:00Z").await;
        ship_step1(&pool, &row, "2026-08-03T15:00:00Z").await;

        for now in [
            "2026-08-12T03:00:00Z",
            "2026-08-19T03:00:00Z",
            "2026-09-01T03:00:00Z",
        ] {
            let pass = advance(&pool, at(now)).await.unwrap();
            assert_eq!(pass.baselines_ready, 0, "{now}: {pass:?}");
        }
        let (_, record) = record_of(&pool, &row.id).await;
        let two = record.two_step.clone().unwrap();
        assert_eq!(two.phase, Phase::Accruing);
        let progress = read_progress(&pool, "p1", &record, &two, at("2026-09-01T03:00:00Z"))
            .await
            .unwrap();
        assert!(progress.all_arrived && progress.days_arriving >= MIN_ARRIVAL_DAYS);
        assert!(!progress.sample.as_ref().unwrap().met, "{progress:?}");

        let capped = advance(&pool, at("2026-09-02T03:00:00Z")).await.unwrap();
        assert_eq!(capped.baselines_ready, 1, "{capped:?}");
        let (_, record) = record_of(&pool, &row.id).await;
        let two = record.two_step.unwrap();
        assert_eq!(two.phase, Phase::BaselineReady);
        assert!(two.below_minimum_sample);
        assert_eq!(record.baseline.unwrap().before[&28].start, "2026-08-05");
    }

    /// Tracking that never arrives within 14 days of step 1 shipping ends the
    /// action not measurable — one outcome, the reason, the row judged.
    #[tokio::test]
    async fn tracking_that_never_arrives_ends_not_measurable() {
        let pool = pool().await;
        traffic(&pool, day("2026-07-01"), 60, 100, 10, None).await;
        let row = started(&pool, "2026-08-01T09:00:00Z").await;

        // Not shipped: the clock does not run.
        let unshipped = advance(&pool, at("2026-08-30T03:00:00Z")).await.unwrap();
        assert_eq!(unshipped.ended, 0);

        ship_step1(&pool, &row, "2026-08-03T15:00:00Z").await;
        let waiting = advance(&pool, at("2026-08-16T23:00:00Z")).await.unwrap();
        assert_eq!(waiting.ended, 0, "{waiting:?}");
        assert!(store::outcomes_for(&pool, &row.id)
            .await
            .unwrap()
            .is_empty());

        let ended = advance(&pool, at("2026-08-17T03:00:00Z")).await.unwrap();
        assert_eq!(ended.ended, 1, "{ended:?}");
        let (row_now, record) = record_of(&pool, &row.id).await;
        assert_eq!(row_now.status, STATUS_JUDGED);
        let two = record.two_step.unwrap();
        assert_eq!(two.phase, Phase::NotMeasurable);
        assert!(two.ended_reason.as_deref().unwrap().contains(
            "`signup_complete` has not fired in the 14 days since step 1 shipped (2026-08-03)"
        ));
        let outcomes = store::outcomes_for(&pool, &row.id).await.unwrap();
        assert_eq!(outcomes.len(), 1, "counted once");
        assert_eq!(outcomes[0].verdict, "not_measurable");
        assert_eq!(outcomes[0].window_days, 28);
        assert!(
            outcomes[0]
                .rationale
                .starts_with("Not measurable: tracking never arrived"),
            "{}",
            outcomes[0].rationale
        );
        // Off the candidates: nothing more happens.
        let after = advance(&pool, at("2026-08-20T03:00:00Z")).await.unwrap();
        assert_eq!(after.considered, 0);
    }

    /// An action whose tracking never arrived shipped no change, so it tested
    /// no prediction: calibration never grades it, even if a learnable
    /// outcome or a stored grade were somehow on the row.
    #[tokio::test]
    async fn an_action_whose_tracking_never_arrived_is_never_graded() {
        use crate::growth::calibration;
        let pool = pool().await;
        traffic(&pool, day("2026-07-01"), 60, 100, 10, None).await;
        let row = started(&pool, "2026-08-01T09:00:00Z").await;
        ship_step1(&pool, &row, "2026-08-03T15:00:00Z").await;
        advance(&pool, at("2026-08-17T03:00:00Z")).await.unwrap();
        let (ended, _) = record_of(&pool, &row.id).await;
        assert!(ended_unshipped(&ended));
        let outcome = store::outcomes_for(&pool, &row.id).await.unwrap().remove(0);
        assert_eq!(outcome.verdict, "not_measurable");

        // Give the row a prediction and the outcome a learnable verdict: the
        // guard, not the verdict filter, is what refuses it.
        let predicted = GrowthActionRow {
            impact_json: Some(r#"{"liftLow":0.1,"liftHigh":0.3}"#.to_string()),
            ..ended.clone()
        };
        let learnable = store::OutcomeRow {
            verdict: "helped".into(),
            delta_pct: Some(0.2),
            ..outcome
        };
        assert!(calibration::evaluate(&predicted, &learnable).is_none());
        // The same prediction on a change that shipped is graded.
        let shipped = GrowthActionRow {
            verified_at: Some("2026-08-15T14:00:00Z".into()),
            ..predicted.clone()
        };
        assert!(calibration::evaluate(&shipped, &learnable).is_some());

        // The sweep never writes it a grade; one forced onto the row is still
        // left out of every summary and damping factor.
        sweep::record_calibration(&pool, &ended).await.unwrap();
        let (row_now, _) = record_of(&pool, &row.id).await;
        assert!(row_now.calibration_json.is_none());
        let forced = calibration::evaluate(&shipped, &learnable).unwrap();
        store::set_calibration(
            &pool,
            &row.id,
            Some(&serde_json::to_string(&forced).unwrap()),
        )
        .await
        .unwrap();
        assert!(calibration::load(&pool).await.unwrap().is_empty());
        assert!(
            calibration::summarize(&calibration::load(&pool).await.unwrap())
                .overall
                .is_none()
        );
    }

    /// Events that start arriving count as step 1 shipping, by event.
    #[tokio::test]
    async fn arriving_events_confirm_step_one_on_their_own() {
        let pool = pool().await;
        traffic(
            &pool,
            day("2026-07-01"),
            40,
            100,
            10,
            Some(day("2026-08-04")),
        )
        .await;
        let row = started(&pool, "2026-08-01T09:00:00Z").await;
        let pass = advance(&pool, at("2026-08-06T03:00:00Z")).await.unwrap();
        assert_eq!(pass.step1_seen, 1, "{pass:?}");
        let (_, record) = record_of(&pool, &row.id).await;
        let two = record.two_step.unwrap();
        assert_eq!(two.phase, Phase::Accruing);
        assert_eq!(two.step1_verified_by.as_deref(), Some(VERIFIED_BY_EVENT));
        assert!(two
            .step1_shipped_at
            .as_deref()
            .unwrap()
            .starts_with("2026-08-04"));
    }

    /// Step 2's verify starts the measurement from the ship day and judges it
    /// against the step-1 before-reading, by phase 4's own sweep.
    #[tokio::test]
    async fn the_change_is_measured_from_ship_against_the_step_one_reading() {
        let pool = pool().await;
        // 30% from Aug 4 over 200 sessions a day; the change ships Aug 15 and
        // lifts it to 50% — enough traffic for the 28-day reading to be
        // informative against a one-week before-reading.
        let from = Some(day("2026-08-04"));
        traffic(&pool, day("2026-07-01"), 45, 200, 60, from).await;
        traffic(&pool, day("2026-08-15"), 1, 200, 60, from).await;
        traffic(&pool, day("2026-08-16"), 30, 200, 100, from).await;
        let row = started(&pool, "2026-08-01T09:00:00Z").await;
        ship_step1(&pool, &row, "2026-08-03T15:00:00Z").await;
        advance(&pool, at("2026-08-12T03:00:00Z")).await.unwrap();
        let (row, record) = record_of(&pool, &row.id).await;
        let mut two = record.two_step.clone().unwrap();
        two.start_step2("2026-08-13T10:00:00Z").unwrap();
        assert_eq!(two.phase, Phase::ChangeStarted);
        assert_eq!(two.change_since(), Some("2026-08-13T10:00:00Z"));

        // What verify does: the frozen pre-period reading, pivot from ship.
        let spec = spec();
        let shipped = sweep::baseline_at_verify(
            &pool,
            "p1",
            &spec,
            record.baseline.clone(),
            at("2026-08-15T14:00:00Z"),
        )
        .await
        .unwrap();
        assert_eq!(
            shipped.pivot, "2026-08-16",
            "measured from the day after ship"
        );
        assert_eq!(shipped.before[&7].start, "2026-08-05", "the step-1 window");
        assert_eq!(shipped.start_gap_days, Some(3));
        assert!(shipped
            .note
            .as_deref()
            .unwrap()
            .contains("step-1 pre-period"));
        two.change_shipped("2026-08-15T14:00:00Z");
        assert_eq!(two.phase, Phase::Shipped);

        store::record_verification(
            &pool,
            "p1",
            &row.id,
            store::VerificationEvidence {
                baseline_json: Some(&serde_json::to_string(&shipped).unwrap()),
                ..store::VerificationEvidence::new(VERIFIED_BY_GIT, "2026-08-15T14:00:00Z")
            },
        )
        .await
        .unwrap();
        let report = sweep::run(&pool, at("2026-09-14T03:00:00Z")).await.unwrap();
        assert_eq!(report.windows_judged, 3, "{:?}", report.errors);
        let outcomes = store::outcomes_for(&pool, &row.id).await.unwrap();
        let last = outcomes.last().unwrap();
        assert_eq!(last.verdict, "helped", "{}", last.rationale);
        assert!(
            !last.rationale.contains("only began arriving"),
            "a two-step action has a before-reading: {}",
            last.rationale
        );
        let before: MetricWindow = serde_json::from_str(&last.before_json).unwrap();
        assert_eq!(before.start, "2026-08-05");
        assert_eq!(
            store::get(&pool, "p1", &row.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            store::STATUS_JUDGED
        );
    }

    /// A count read over a short pre-period keeps only the windows it fills,
    /// and only those are judged.
    #[test]
    fn a_short_pre_period_count_judges_only_the_windows_it_fills() {
        let b: sweep::Baseline = serde_json::from_value(serde_json::json!({
            "metric": "event_count:signup_complete", "dir": "up", "pivot": "2026-08-16",
            "takenAt": "2026-08-12T03:00:00Z", "weekly": [], "earliestEvent": "2026-05-01",
            "before": {"7": {"start": "2026-08-05", "end": "2026-08-12", "days": 7,
                "metric": "event_count:signup_complete", "value": 70.0, "denominator": 70.0,
                "pageviews": 0, "sessions": 0}},
            "prePeriodFrom": "2026-08-05",
        }))
        .unwrap();
        assert_eq!(b.windows(), vec![7]);
        assert_eq!(sweep::covered_days(day("2026-08-05"), day("2026-08-12")), 7);
        assert_eq!(
            sweep::covered_days(day("2026-08-05"), day("2026-08-25")),
            14
        );
        assert_eq!(
            sweep::covered_days(day("2026-07-01"), day("2026-09-25")),
            28
        );
    }

    /// Existing one-step actions are not touched by the two-step pass.
    #[tokio::test]
    async fn a_one_step_action_is_left_alone() {
        let pool = pool().await;
        traffic(
            &pool,
            day("2026-07-01"),
            40,
            100,
            10,
            Some(day("2026-07-01")),
        )
        .await;
        let row = store::upsert_suggested(
            &pool,
            "p1",
            &ActionSeed {
                title: "Shorten the signup form".into(),
                recommendation: "Cut the form".into(),
                category: Some("conversion".into()),
                artifact_kind: Some("prompt".into()),
                artifact: None,
                target_metric: Some(conversion().canonical()),
                target_dir: Some("up".into()),
                detail: Some(ActionDetail::default()),
            },
        )
        .await
        .unwrap();
        store::set_status(&pool, "p1", &row.id, store::STATUS_IN_PROGRESS, None)
            .await
            .unwrap();
        let start = sweep::freeze_at_start(&pool, "p1", &spec(), at("2026-08-01T09:00:00Z"))
            .await
            .unwrap();
        assert!(
            qualifying_events(&row, &start).is_empty(),
            "the event is collected"
        );
        let record = TrackingRecord {
            started_at: "2026-08-01T09:00:00Z".into(),
            baseline: Some(start),
            ..Default::default()
        };
        let encoded = serde_json::to_string(&record).unwrap();
        assert!(!encoded.contains("twoStep") && !encoded.contains("shipTogether"));
        store::record_tracking(&pool, "p1", &row.id, &encoded, None, None)
            .await
            .unwrap();
        let pass = advance(&pool, at("2026-08-20T03:00:00Z")).await.unwrap();
        assert_eq!(pass, AdvanceReport::default());
        let (_, after) = record_of(&pool, &row.id).await;
        assert!(after.two_step.is_none());
        // A record written before two-step fields existed still decodes.
        let old: TrackingRecord =
            serde_json::from_str(r#"{"startedAt":"2026-08-01T09:00:00Z"}"#).unwrap();
        assert!(old.two_step.is_none() && old.ship_together.is_none());
    }
}
