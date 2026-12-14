//! The measurement pass: for every verified action, judge each whole-week
//! window whose last day is over.
//!
//! Idempotent by construction — it recomputes a window from the events table and
//! `INSERT OR REPLACE`s the verdict, so running it twice in a night, or after a
//! late drain backfilled events, converges rather than duplicating.
//!
//! Phase 4 made every action self-measuring (investigation §12.1):
//!
//! * the baseline is frozen when the owner STARTS the action
//!   ([`freeze_at_start`]), and the after-windows begin once it is verified as
//!   shipped ([`baseline_at_verify`]); the gap between is in neither window;
//! * a window is read over the pages the change reaches (its scope), and only
//!   another change on overlapping pages confounds it;
//! * nothing is judged until the events the plan reads are arriving — the
//!   card says "waiting for <event>" — and a measurement whose events never
//!   arrive ends `not_measurable`, never a verdict computed from zeros;
//! * guardrails are read beside the primary metric, and a breached one makes
//!   the result hindered;
//! * once the final window is read, the prediction is graded
//!   (`calibration`).

use super::calibration;
use super::metrics::{
    self, DateRange, MetricScope, MetricWindow, TargetDir, TargetMetric, HISTORY_WEEKS, WINDOW_DAYS,
};
use super::power::{
    self, GuardrailInput, JudgeInput, Judgement, MustNot, PowerBasis, PowerCheck, Verdict,
};
use super::store::{self, GrowthActionRow, STATUS_ARCHIVED, STATUS_JUDGED, STATUS_MEASURING};
use super::tracking::{self, GuardrailSpec, MeasureSpec};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use std::collections::BTreeMap;

/// The longest a baseline frozen at Start is used for. Past four weeks the
/// before-windows describe a different season of the site than the
/// after-windows they would be compared with, so the windows are re-read
/// ending at the ship day instead, and the card says why.
pub const MAX_START_GAP_DAYS: i64 = 28;

/// A guardrail with its own frozen before-windows and history.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenGuardrail {
    pub metric: TargetMetric,
    pub must_not: MustNot,
    #[serde(default)]
    pub defaulted: bool,
    pub before: BTreeMap<u32, MetricWindow>,
    pub weekly: Vec<f64>,
}

/// The pre-registration snapshot.
///
/// The `before` windows are computed and stored HERE rather than at measurement
/// time, because by the time the 28-day window closes the events they were
/// counted from may be gone: `analytics_drain` prunes at 400 days
/// (analytics_drain.rs:38), and the whole before window is already in the past
/// at verify time anyway. Freezing it also means a verdict cannot quietly change
/// its own baseline between the 7-day and the 28-day reading.
///
/// Every field after `earliest_event` is phase 4 and defaults, so a baseline
/// frozen before it decodes unchanged.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Baseline {
    pub metric: TargetMetric,
    pub dir: TargetDir,
    /// First fully-post-change UTC day, `YYYY-MM-DD`. Empty on a baseline
    /// frozen at Start whose change has not shipped yet.
    pub pivot: String,
    pub taken_at: String,
    /// `window_days` → the matching before window.
    pub before: BTreeMap<u32, MetricWindow>,
    /// Whole-week totals of the metric leading up to the action, oldest first,
    /// zero-filled. This is what the power check's variance estimate reads.
    pub weekly: Vec<f64>,
    /// Earliest event date the database holds for this project, or `None` when
    /// it holds none.
    pub earliest_event: Option<String>,
    /// The pages (and device) the metric is read over. `None` is site-wide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<MetricScope>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guardrails: Vec<FrozenGuardrail>,
    /// The site-sent events the measurement reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events_needed: Vec<String>,
    /// Of those, the ones that never fired in the 28 days before: the change
    /// itself adds them, so there is no before-reading of them by
    /// construction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events_missing_before: Vec<String>,
    /// When the before-windows were frozen at Start (RFC3339) rather than at
    /// verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_at_start: Option<String>,
    /// Whole days from Start to the ship day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_gap_days: Option<i64>,
    /// Why the metric could not be read when it was frozen, if it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_measurable: Option<String>,
    /// A plain sentence about how this baseline was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Set on a two-step action's baseline (`two_step`): the first whole day
    /// the tracking step 1 added was arriving, `YYYY-MM-DD`. Nothing before
    /// it was measured for the main metric, so no before-window reaches past
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_period_from: Option<String>,
}

impl Baseline {
    /// The windows this metric is judged over: retention needs two weeks, and
    /// a baseline read over a step-1 pre-period holds only the windows that
    /// pre-period could fill (see [`freeze`]), so only those are judged.
    pub fn windows(&self) -> Vec<u32> {
        let min = self.metric.min_window_days();
        let pre_period = self.pre_period_from.is_some() && !self.before.is_empty();
        WINDOW_DAYS
            .into_iter()
            .filter(|d| *d >= min)
            .filter(|d| !pre_period || self.before.contains_key(d))
            .collect()
    }
}

/// The whole weeks of a pre-period that starts on `from` and ends before
/// `excluded_day`, in days, capped at the longest window: more than that
/// cannot enlarge any before-window.
pub fn covered_days(from: NaiveDate, excluded_day: NaiveDate) -> u32 {
    let days = (excluded_day - from).num_days().max(0);
    let longest = i64::from(WINDOW_DAYS[WINDOW_DAYS.len() - 1]);
    u32::try_from((days / 7 * 7).min(longest)).unwrap_or(0)
}

fn iso(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// Freeze the before-windows ending the day before `excluded_day`, which
/// itself is in neither window (it is half before, half after whatever
/// happened on it).
///
/// `covered_from` is set for a two-step action: the first whole day the
/// tracking step 1 added was arriving. Before it the main metric read zeros
/// that were never measured, and a before-window reaching back into them
/// would understate the before-reading and hand the change a lift it did not
/// make. So every metric that reads those events is read over the pre-period
/// only:
///
/// * a window the pre-period's whole weeks fill is read as usual;
/// * a longer one, for a RATE, is read over those whole weeks — a rate over
///   fewer whole weeks is the same quantity, its weekday mix still matches,
///   and its denominator says how much it rests on;
/// * a longer one, for a COUNT, is left out: a total over two weeks is not
///   comparable with one over four, and [`Baseline::windows`] then judges only
///   the windows that were frozen;
/// * the variance history starts at the pre-period too, so weeks of
///   never-measured zeros cannot inflate it.
async fn freeze(
    pool: &Pool<Sqlite>,
    project_id: &str,
    spec: &MeasureSpec,
    excluded_day: NaiveDate,
    covered_from: Option<NaiveDate>,
) -> anyhow::Result<Baseline> {
    let scope = spec.scope.as_ref();
    let mut not_measurable =
        metrics::unmeasurable_reason(pool, project_id, &spec.metric, scope).await?;
    let full = |days: u32| DateRange {
        start: excluded_day - Duration::days(i64::from(days)),
        end: excluded_day,
    };
    let cover = covered_from.map(|from| covered_days(from, excluded_day));
    let primary_events = spec.metric.events();
    // Does this metric read the events the pre-period was waiting for?
    let reads_new = |metric: &TargetMetric| {
        cover.is_some() && metric.events().iter().any(|e| primary_events.contains(e))
    };
    // The before-window for `days` of `metric`, or `None` when the
    // pre-period cannot fill one honestly.
    let range_for = |days: u32, metric: &TargetMetric| -> Option<DateRange> {
        match cover {
            Some(c) if reads_new(metric) && days > c => {
                (metric.is_ratio() && c >= WINDOW_DAYS[0]).then(|| full(c))
            }
            _ => Some(full(days)),
        }
    };
    // History ends where the shortest before-window begins, so the variance
    // estimate and the comparison never read the same weeks — reusing them would
    // measure the delta against a yardstick built from itself.
    let history_end = excluded_day - Duration::days(i64::from(WINDOW_DAYS[0]));
    let history_weeks = |metric: &TargetMetric| -> u32 {
        match covered_from {
            Some(from) if reads_new(metric) => {
                u32::try_from((history_end - from).num_days().max(0) / 7)
                    .unwrap_or(0)
                    .min(HISTORY_WEEKS)
            }
            _ => HISTORY_WEEKS,
        }
    };
    if not_measurable.is_none() && cover.is_some_and(|c| c < WINDOW_DAYS[0]) {
        not_measurable = Some(
            "the new tracking has not covered a whole week before this point, so there is no \
             before-reading of it"
                .to_string(),
        );
    }

    let mut before = BTreeMap::new();
    let mut weekly = Vec::new();
    let mut guardrails = Vec::new();
    if not_measurable.is_none() {
        for days in WINDOW_DAYS {
            if let Some(range) = range_for(days, &spec.metric) {
                before.insert(
                    days,
                    metrics::load_window(pool, project_id, &spec.metric, scope, range).await?,
                );
            }
        }
        weekly = metrics::weekly_history(
            pool,
            project_id,
            &spec.metric,
            scope,
            history_end,
            history_weeks(&spec.metric),
        )
        .await?;
        for g in &spec.guardrails {
            // A guardrail this site cannot read is left out rather than
            // failing the whole freeze.
            if metrics::unmeasurable_reason(pool, project_id, &g.metric, scope)
                .await?
                .is_some()
            {
                continue;
            }
            let mut gb = BTreeMap::new();
            for days in WINDOW_DAYS {
                if let Some(range) = range_for(days, &g.metric) {
                    gb.insert(
                        days,
                        metrics::load_window(pool, project_id, &g.metric, scope, range).await?,
                    );
                }
            }
            guardrails.push(FrozenGuardrail {
                metric: g.metric.clone(),
                must_not: g.must_not,
                defaulted: g.defaulted,
                before: gb,
                weekly: metrics::weekly_history(
                    pool,
                    project_id,
                    &g.metric,
                    scope,
                    history_end,
                    history_weeks(&g.metric),
                )
                .await?,
            });
        }
    }

    let events_needed = tracking::events_needed(spec);
    let mut longest = full(WINDOW_DAYS[WINDOW_DAYS.len() - 1]);
    if let Some(from) = covered_from {
        longest.start = longest.start.max(from);
    }
    let mut events_missing_before = Vec::new();
    for event in &events_needed {
        if metrics::event_count_between(pool, project_id, event, longest).await? == 0 {
            events_missing_before.push(event.clone());
        }
    }

    Ok(Baseline {
        metric: spec.metric.clone(),
        dir: spec.dir,
        pivot: String::new(),
        taken_at: Utc::now().to_rfc3339(),
        before,
        weekly,
        earliest_event: metrics::earliest_event_date(pool, project_id).await?,
        scope: spec.scope.clone(),
        guardrails,
        events_needed,
        events_missing_before,
        frozen_at_start: None,
        start_gap_days: None,
        not_measurable,
        note: None,
        pre_period_from: covered_from.map(iso),
    })
}

/// Has the site sent a script error in the last four weeks before `day`?
/// Decides whether the js_error guardrail applies.
async fn js_errors_seen(pool: &Pool<Sqlite>, project_id: &str, day: NaiveDate) -> bool {
    let range = DateRange {
        start: day - Duration::days(28),
        end: day,
    };
    metrics::event_count_between(pool, project_id, tracking::JS_ERROR_EVENT, range)
        .await
        .map(|n| n > 0)
        .unwrap_or(false)
}

/// The spec with its default guardrails, as of `day`.
pub async fn complete_spec(
    pool: &Pool<Sqlite>,
    project_id: &str,
    mut spec: MeasureSpec,
    day: NaiveDate,
) -> MeasureSpec {
    let seen = js_errors_seen(pool, project_id, day).await;
    tracking::add_default_guardrails(&mut spec, seen);
    spec
}

/// Freeze the baseline the moment the owner starts an action (Send or
/// Start). The before-windows end the day before Start; the after-windows
/// are fixed later, when the change is verified as shipped.
pub async fn freeze_at_start(
    pool: &Pool<Sqlite>,
    project_id: &str,
    spec: &MeasureSpec,
    started_at: DateTime<Utc>,
) -> anyhow::Result<Baseline> {
    let mut baseline = freeze(pool, project_id, spec, started_at.date_naive(), None).await?;
    baseline.frozen_at_start = Some(started_at.to_rfc3339());
    Ok(baseline)
}

/// Freeze a two-step action's before-reading once its tracking has been
/// arriving long enough (`two_step`): the windows end the day before
/// `excluded_day` and reach no further back than `covered_from`, the first
/// whole day that tracking was arriving. Stored like Start's freeze — its
/// `frozen_at_start` is this moment — so [`baseline_at_verify`] reuses it
/// when step 2 ships, and the gap from here to the ship day is in neither
/// window.
pub async fn freeze_pre_period(
    pool: &Pool<Sqlite>,
    project_id: &str,
    spec: &MeasureSpec,
    excluded_day: NaiveDate,
    covered_from: NaiveDate,
    frozen_at: DateTime<Utc>,
) -> anyhow::Result<Baseline> {
    let mut baseline = freeze(pool, project_id, spec, excluded_day, Some(covered_from)).await?;
    baseline.frozen_at_start = Some(frozen_at.to_rfc3339());
    let last = excluded_day - Duration::days(1);
    baseline.note = Some(format!(
        "Before-reading taken over the step-1 pre-period, {} to {}: the {} days the new tracking \
         had been arriving before the change.",
        iso(covered_from),
        iso(last),
        (excluded_day - covered_from).num_days().max(0)
    ));
    Ok(baseline)
}

/// Compute and freeze the baseline for a newly verified action that was never
/// started (no Start freeze to reuse).
pub async fn snapshot_baseline(
    pool: &Pool<Sqlite>,
    project_id: &str,
    metric: TargetMetric,
    dir: TargetDir,
    verified_at: DateTime<Utc>,
) -> anyhow::Result<Baseline> {
    let spec = MeasureSpec {
        metric,
        dir,
        scope: None,
        guardrails: Vec::new(),
    };
    baseline_at_verify(pool, project_id, &spec, None, verified_at).await
}

/// The baseline a verified action is measured against.
///
/// When the owner started the action, the windows frozen THEN are used and
/// only the pivot — the first fully-post-change day — is set now. A Start
/// freeze for a different claim, or one older than [`MAX_START_GAP_DAYS`], is
/// not used; the windows are read ending at the ship day, and the baseline's
/// `note` says why.
pub async fn baseline_at_verify(
    pool: &Pool<Sqlite>,
    project_id: &str,
    spec: &MeasureSpec,
    start: Option<Baseline>,
    verified_at: DateTime<Utc>,
) -> anyhow::Result<Baseline> {
    let pivot = metrics::pivot_date(verified_at);
    let verify_day = verified_at.date_naive();
    let mut stale_note = None;
    let mut stale_gap = None;
    // A two-step action's before-reading never reaches back before its
    // tracking began, however late the change ships.
    let covered_from = start
        .as_ref()
        .and_then(|b| b.pre_period_from.as_deref())
        .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
    if let Some(mut frozen) = start {
        let start_day = frozen
            .frozen_at_start
            .as_deref()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc).date_naive());
        if let Some(start_day) = start_day {
            let gap = (verify_day - start_day).num_days();
            let same_claim = frozen.metric == spec.metric && frozen.dir == spec.dir;
            if same_claim && (0..=MAX_START_GAP_DAYS).contains(&gap) {
                frozen.pivot = iso(pivot);
                frozen.start_gap_days = Some(gap);
                let days = if gap == 1 { "" } else { "s" };
                if let Some(from) = covered_from {
                    frozen.note = Some(format!(
                        "Before-reading taken over the step-1 pre-period, {} to {}, once the new \
                         tracking had been arriving long enough; the change shipped {gap} day{days} \
                         after it was frozen, and those days are in neither window.",
                        iso(from),
                        iso(start_day - Duration::days(1)),
                    ));
                } else if gap > 0 {
                    frozen.note = Some(format!(
                        "Baseline frozen at Start ({}); the change shipped {gap} day{days} later, \
                         and those days are in neither window.",
                        iso(start_day),
                    ));
                }
                return Ok(frozen);
            }
            stale_note = Some(if same_claim && covered_from.is_some() {
                format!(
                    "The change shipped {gap} days after its before-reading was frozen — more \
                     than {MAX_START_GAP_DAYS} — so the before-windows were re-read ending at the \
                     ship day, still no earlier than the new tracking began."
                )
            } else if same_claim {
                format!(
                    "Started {gap} days before it shipped — more than {MAX_START_GAP_DAYS} — so \
                     the before-windows were re-read ending at the ship day rather than at Start \
                     ({}).",
                    iso(start_day)
                )
            } else {
                "The claim changed after Start, so the before-windows were read at the ship day."
                    .to_string()
            });
            if same_claim {
                stale_gap = Some(gap);
            }
        }
    }
    let mut fresh = freeze(pool, project_id, spec, verify_day, covered_from).await?;
    fresh.pivot = iso(pivot);
    fresh.note = stale_note;
    fresh.start_gap_days = stale_gap;
    Ok(fresh)
}

/// Why a window produced no row this pass. Not an error — most actions are
/// simply waiting for the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skipped {
    /// The window's last day has not happened yet.
    NotDue,
    /// No baseline was frozen for this window at verify time.
    NoBaseline,
    /// Shorter than this metric can be read over (day-7 retention needs 14).
    TooShort,
    /// The metric cannot be read yet: the events it needs are not arriving,
    /// or it needs identity the site does not send. Holds the reason.
    Waiting(String),
}

#[derive(Debug, Clone)]
pub struct WindowResult {
    pub window_days: u32,
    pub judgement: Judgement,
}

/// Does the before window reach back past what the database ever recorded?
///
/// A window that starts before the first event is not a quiet period; it is a
/// period nothing was watching, either because the relay was not installed or
/// because retention removed it. The counts look identical, so the only honest
/// move is to refuse.
fn coverage_gap(before: &MetricWindow, earliest_event: Option<&str>, days: u32) -> Option<String> {
    let earliest = earliest_event?;
    if before.start.as_str() >= earliest {
        return None;
    }
    Some(format!(
        "The {days} days before this action start on {}, but the earliest traffic this project \
         ever recorded is {earliest}, so part of the baseline is a period nothing was measuring \
         rather than a quiet one.",
        before.start
    ))
}

/// What stops this measurement being read, if anything: the metric cannot be
/// read on this site, or an event it needs has not fired since the change
/// shipped. `None` when it can be judged.
pub async fn blocker(
    pool: &Pool<Sqlite>,
    project_id: &str,
    baseline: &Baseline,
    pivot: NaiveDate,
) -> anyhow::Result<Option<Blocker>> {
    if let Some(reason) =
        metrics::unmeasurable_reason(pool, project_id, &baseline.metric, baseline.scope.as_ref())
            .await?
    {
        return Ok(Some(Blocker {
            waiting_for: Vec::new(),
            reason,
        }));
    }
    let arrivals =
        metrics::event_arrivals(pool, project_id, &baseline.events_needed, pivot).await?;
    let missing: Vec<String> = arrivals
        .into_iter()
        .filter(|a| a.count == 0)
        .map(|a| a.event)
        .collect();
    if missing.is_empty() {
        return Ok(None);
    }
    let names = missing
        .iter()
        .map(|e| format!("`{e}`"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(Some(Blocker {
        reason: format!(
            "{names} {} not arrived since the change shipped ({})",
            if missing.len() == 1 { "has" } else { "have" },
            iso(pivot)
        ),
        waiting_for: missing,
    }))
}

/// Why a measurement cannot be read yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocker {
    /// The events still awaited; empty when the reason is not an event.
    pub waiting_for: Vec<String>,
    pub reason: String,
}

/// The verdict for a measurement that never became readable: said as such,
/// with the reason, rather than computed from zeros.
fn not_measurable(baseline: &Baseline, reason: &str, days: u32) -> Judgement {
    let last = baseline.windows().last().copied().unwrap_or(days);
    Judgement {
        verdict: Verdict::NotMeasurable,
        delta_pct: None,
        rationale: format!(
            "Not measurable: {reason}, and the {last}-day measurement window has now closed, so \
             there is nothing to compare."
        ),
        confounders: Vec::new(),
        power: PowerCheck {
            threshold_abs: f64::INFINITY,
            threshold_pct: None,
            basis: PowerBasis::Poisson,
            weeks_observed: baseline.weekly.len(),
            weekly_sd: None,
        },
        interval_pct: None,
        primary_verdict: Verdict::NotMeasurable,
        guardrails: Vec::new(),
    }
}

/// Judge one window, or say why it was skipped.
pub async fn measure_window(
    pool: &Pool<Sqlite>,
    action: &GrowthActionRow,
    baseline: &Baseline,
    days: u32,
    now: DateTime<Utc>,
) -> anyhow::Result<Result<WindowResult, Skipped>> {
    let pivot = NaiveDate::parse_from_str(&baseline.pivot, "%Y-%m-%d")?;
    if days < baseline.metric.min_window_days() {
        return Ok(Err(Skipped::TooShort));
    }
    if !metrics::window_is_complete(pivot, days, now) {
        return Ok(Err(Skipped::NotDue));
    }
    let (_, after_range) = metrics::windows_for(pivot, days);
    let scope = baseline.scope.as_ref();

    // Instrumentation first: nothing is judged until the events the plan
    // reads are arriving and the metric can be read on this site at all. A
    // metric that could not be read when the baseline was frozen has no
    // before-window, and that is said the same way. Once the LONGEST window
    // has closed with the block still in place, the measurement is over and
    // it ends not measurable.
    let block = match blocker(pool, &action.project_id, baseline, pivot).await? {
        Some(b) => Some(b.reason),
        None if !baseline.before.contains_key(&days) => baseline
            .not_measurable
            .as_ref()
            .map(|r| format!("{r} when the baseline was frozen, so there is no before-reading")),
        None => None,
    };
    if let Some(reason) = block {
        let last = baseline.windows().last().copied().unwrap_or(days);
        if !metrics::window_is_complete(pivot, last, now) {
            return Ok(Err(Skipped::Waiting(reason)));
        }
        let judgement = not_measurable(baseline, &reason, days);
        let empty = |range: DateRange| MetricWindow {
            start: iso(range.start),
            end: iso(range.end),
            days,
            metric: baseline.metric.clone(),
            value: 0.0,
            denominator: 0.0,
            pageviews: 0,
            sessions: 0,
        };
        let before = baseline
            .before
            .get(&days)
            .cloned()
            .unwrap_or_else(|| empty(metrics::windows_for(pivot, days).0));
        let after = metrics::load_window(
            pool,
            &action.project_id,
            &baseline.metric,
            scope,
            after_range,
        )
        .await
        .unwrap_or_else(|_| empty(after_range));
        store::upsert_outcome(
            pool,
            &action.id,
            days,
            &before,
            &after,
            &judgement,
            &now.to_rfc3339(),
        )
        .await?;
        return Ok(Ok(WindowResult {
            window_days: days,
            judgement,
        }));
    }

    let Some(before) = baseline.before.get(&days) else {
        return Ok(Err(Skipped::NoBaseline));
    };

    let after = metrics::load_window(
        pool,
        &action.project_id,
        &baseline.metric,
        scope,
        after_range,
    )
    .await?;

    // Confounders are looked for across the WHOLE comparison span, before window
    // included: a change verified three days before this one is still sitting
    // inside the "before" numbers this verdict rests on. Only a change whose
    // pages can overlap this one's counts: a change on /blog/* does not
    // confound one on /signup.
    let span = DateRange {
        start: before.start.parse()?,
        end: after_range.end,
    };
    let confounders: Vec<power::Confounder> = store::verified_between_scoped(
        pool,
        &action.project_id,
        &iso(span.start),
        &iso(span.end),
        &action.id,
    )
    .await?
    .into_iter()
    .filter(|(_, other)| MetricScope::overlaps(scope, other.as_ref()))
    .map(|(confounder, _)| confounder)
    .collect();

    // Each guardrail over the same after-window and scope. One that cannot be
    // read this pass is left out rather than failing the verdict.
    let mut guard_afters: Vec<(&FrozenGuardrail, &MetricWindow, MetricWindow)> = Vec::new();
    for g in &baseline.guardrails {
        let Some(gb) = g.before.get(&days) else {
            continue;
        };
        if let Ok(ga) =
            metrics::load_window(pool, &action.project_id, &g.metric, scope, after_range).await
        {
            guard_afters.push((g, gb, ga));
        }
    }
    let guard_inputs: Vec<GuardrailInput<'_>> = guard_afters
        .iter()
        .map(|(g, gb, ga)| GuardrailInput {
            must_not: g.must_not,
            before: gb,
            after: ga,
            weekly: &g.weekly,
        })
        .collect();

    let mut judgement = power::judge_with_guardrails(
        JudgeInput {
            dir: baseline.dir,
            before,
            after: &after,
            weekly: &baseline.weekly,
            confounders: &confounders,
            coverage_gap: coverage_gap(before, baseline.earliest_event.as_deref(), days),
        },
        &guard_inputs,
    );

    // An event the change itself added has no before-reading by construction;
    // say that rather than leave "no baseline" unexplained.
    let primary_events = baseline.metric.events();
    let new_events: Vec<&String> = baseline
        .events_missing_before
        .iter()
        .filter(|e| primary_events.contains(e))
        .collect();
    if !new_events.is_empty() && judgement.delta_pct.is_none() {
        judgement.rationale = format!(
            "{} only began arriving with this change, so there is no before-change reading to \
             compare against; the readings from here on are the baseline for the next change. {}",
            new_events
                .iter()
                .map(|e| format!("`{e}`"))
                .collect::<Vec<_>>()
                .join(", "),
            judgement.rationale
        );
    }

    store::upsert_outcome(
        pool,
        &action.id,
        days,
        before,
        &after,
        &judgement,
        &now.to_rfc3339(),
    )
    .await?;

    Ok(Ok(WindowResult {
        window_days: days,
        judgement,
    }))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub actions_considered: usize,
    pub windows_judged: usize,
    pub actions_completed: usize,
    /// Actions whose due windows are held back because the events they read
    /// have not arrived yet.
    pub actions_waiting: usize,
    pub errors: Vec<String>,
    /// Every project this pass actually wrote a verdict for, deduplicated and
    /// in first-judged order. The caller announces one `project_changed` per
    /// entry; an empty list is the common case and means there is nothing to
    /// tell anyone. Kept here rather than emitted from `run` on purpose — this
    /// module is pure arithmetic over the database and stays that way (D18).
    pub projects_judged: Vec<String>,
}

/// Grade the action's prediction against its most settled learnable outcome
/// and store it (or clear a stale grade when nothing learnable remains).
pub async fn record_calibration(
    pool: &Pool<Sqlite>,
    action: &GrowthActionRow,
) -> anyhow::Result<()> {
    let outcomes = store::outcomes_for(pool, &action.id).await?;
    let graded = calibration::settled_outcome(&outcomes)
        .and_then(|o| calibration::evaluate(action, o))
        .and_then(|c| serde_json::to_string(&c).ok());
    store::set_calibration(pool, &action.id, graded.as_deref()).await
}

/// Judge every due window for every verified, pre-registered action.
///
/// Errors on one action are collected, not propagated: a project whose analytics
/// table is in a strange state must not stop the other eighteen from being
/// measured.
pub async fn run(pool: &Pool<Sqlite>, now: DateTime<Utc>) -> anyhow::Result<SweepReport> {
    let mut report = SweepReport::default();
    for action in store::pending_measurement(pool).await? {
        report.actions_considered += 1;
        let Some(raw) = action.baseline_json.as_deref() else {
            continue;
        };
        let baseline: Baseline = match serde_json::from_str(raw) {
            Ok(b) => b,
            Err(e) => {
                report
                    .errors
                    .push(format!("action {}: unreadable baseline: {e}", action.id));
                continue;
            }
        };

        let windows = baseline.windows();
        let mut judged = 0usize;
        let mut waiting = false;
        for days in windows.iter().copied() {
            match measure_window(pool, &action, &baseline, days, now).await {
                Ok(Ok(_)) => {
                    judged += 1;
                    report.windows_judged += 1;
                    if !report.projects_judged.contains(&action.project_id) {
                        report.projects_judged.push(action.project_id.clone());
                    }
                }
                Ok(Err(Skipped::Waiting(_))) => waiting = true,
                Ok(Err(_)) => {}
                Err(e) => report
                    .errors
                    .push(format!("action {} at {days}d: {e}", action.id)),
            }
        }
        if waiting {
            report.actions_waiting += 1;
        }

        // `judged` while any window is still open, `judged` only once the
        // longest one has been read — an action that stops at 7 days would
        // freeze the provisional reading as the final word.
        let all_done = !windows.is_empty() && judged == windows.len();
        let next = if all_done {
            STATUS_JUDGED
        } else {
            STATUS_MEASURING
        };
        // An archived action keeps being MEASURED (see
        // `store::pending_measurement`) but never moves status. Archiving is the
        // user filing a card away; setting it back to `measuring` or `judged`
        // would push it onto the board they just cleared, and they would have
        // to archive it again after every pass. The outcomes are still written,
        // so the verdict lands — the card simply stays filed.
        if action.status != next && judged > 0 && action.status != STATUS_ARCHIVED {
            if let Err(e) =
                store::set_status(pool, &action.project_id, &action.id, next, None).await
            {
                report.errors.push(format!("action {}: {e}", action.id));
            }
        }
        if all_done {
            report.actions_completed += 1;
            if let Err(e) = record_calibration(pool, &action).await {
                report
                    .errors
                    .push(format!("action {}: calibration: {e}", action.id));
            }
        }
    }
    Ok(report)
}

/// Guardrail specs as frozen, for the card.
pub fn guardrail_specs(baseline: &Baseline) -> Vec<GuardrailSpec> {
    baseline
        .guardrails
        .iter()
        .map(|g| GuardrailSpec {
            metric: g.metric.clone(),
            must_not: g.must_not,
            defaulted: g.defaulted,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::growth::power::Verdict;
    use crate::growth::store::{ActionSeed, VERIFIED_BY_GIT};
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

    /// Insert `views` pageviews on `date`, each its own session so `sessions`
    /// and `pageviews` are both exercised. One statement per day: these tests
    /// insert five figures of rows and a statement per row makes them slow
    /// enough to skip, which is how coverage rots.
    async fn traffic(pool: &Pool<Sqlite>, project: &str, date: NaiveDate, views: u32) {
        if views == 0 {
            return;
        }
        let values: Vec<String> = (0..views)
            .map(|i| {
                format!(
                    "('{project}', 'pageview', '/', 'v{i}', '{date}-s{i}', 0, '{date}T12:00:00Z')"
                )
            })
            .collect();
        // Test-only fixture (#[cfg(test)]); every caller in this file passes a
        // hardcoded literal `project` ("p1") and NaiveDate literals — no
        // external input reaches this string.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO analytics_events
                (project_id, kind, path, visitor_hash, session_id, is_bot, created_at)
             VALUES {}",
            values.join(",")
        )))
        .execute(pool)
        .await
        .unwrap();
    }

    /// Fill `[start, end)` with `per_day` views a day.
    async fn traffic_over(
        pool: &Pool<Sqlite>,
        project: &str,
        start: NaiveDate,
        days: i64,
        per_day: u32,
    ) {
        for i in 0..days {
            traffic(pool, project, start + Duration::days(i), per_day).await;
        }
    }

    async fn verified_action(
        pool: &Pool<Sqlite>,
        project: &str,
        title: &str,
        verified_at: &str,
        metric: TargetMetric,
        dir: TargetDir,
    ) -> (GrowthActionRow, Baseline) {
        let row = store::upsert_suggested(
            pool,
            project,
            &ActionSeed {
                title: title.into(),
                recommendation: format!("recommendation for {title}"),
                category: Some("seo".into()),
                artifact_kind: Some("prompt".into()),
                artifact: None,
                target_metric: None,
                target_dir: None,
                detail: None,
            },
        )
        .await
        .unwrap();
        store::set_status(
            pool,
            project,
            &row.id,
            store::STATUS_DONE,
            Some((metric.clone(), dir)),
        )
        .await
        .unwrap();
        let baseline = snapshot_baseline(pool, project, metric, dir, at(verified_at))
            .await
            .unwrap();
        let encoded = serde_json::to_string(&baseline).unwrap();
        let row = store::record_verification(
            pool,
            project,
            &row.id,
            store::VerificationEvidence {
                baseline_json: Some(&encoded),
                ..store::VerificationEvidence::new(VERIFIED_BY_GIT, verified_at)
            },
        )
        .await
        .unwrap()
        .unwrap();
        (row, baseline)
    }

    /// End to end over real event rows: a genuine, large lift on traffic that
    /// can carry a verdict must come out as `helped`, with the numbers in the
    /// rationale.
    #[tokio::test]
    async fn a_real_lift_on_real_rows_is_judged_helped() {
        let pool = pool().await;
        // 100 views/day for the 13 weeks before, 160/day after.
        traffic_over(&pool, "p1", day("2026-05-01"), 103, 100).await;
        traffic_over(&pool, "p1", day("2026-08-12"), 28, 160).await;

        let (action, baseline) = verified_action(
            &pool,
            "p1",
            "Add FAQ schema",
            "2026-08-11T14:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;
        assert_eq!(baseline.pivot, "2026-08-12");
        assert_eq!(baseline.before[&7].value, 700.0);
        assert_eq!(baseline.weekly.len(), 12);

        let out = measure_window(&pool, &action, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            out.judgement.verdict,
            Verdict::Helped,
            "{:?}",
            out.judgement
        );
        assert!(
            out.judgement.rationale.contains("700 to 1120"),
            "{}",
            out.judgement.rationale
        );

        let stored = store::outcomes_for(&pool, &action.id).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].verdict, "helped");
        assert!(!stored[0].rationale.is_empty());
    }

    /// The same code path over a flat series must not manufacture a verdict.
    #[tokio::test]
    async fn a_flat_project_is_never_judged_helped() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 131, 100).await;

        let (action, baseline) = verified_action(
            &pool,
            "p1",
            "Rewrite hero copy",
            "2026-08-11T14:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;
        let out = measure_window(&pool, &action, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            out.judgement.verdict,
            Verdict::NoEffect,
            "{}",
            out.judgement.rationale
        );
        assert_eq!(out.judgement.delta_pct, Some(0.0));
    }

    /// A partial week is a different mix of weekdays than the full week it
    /// would be compared against, so nothing is said until it closes.
    #[tokio::test]
    async fn a_window_that_has_not_closed_yet_is_not_judged() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 110, 100).await;
        let (action, baseline) = verified_action(
            &pool,
            "p1",
            "t",
            "2026-08-11T14:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;

        // 2026-08-18 is the last day of the 7-day window; nothing before the
        // 19th.
        assert!(matches!(
            measure_window(&pool, &action, &baseline, 7, at("2026-08-18T23:00:00Z"))
                .await
                .unwrap(),
            Err(Skipped::NotDue)
        ));
        assert!(store::outcomes_for(&pool, &action.id)
            .await
            .unwrap()
            .is_empty());
        assert!(
            measure_window(&pool, &action, &baseline, 28, at("2026-09-30T00:00:00Z"))
                .await
                .unwrap()
                .is_ok()
        );
    }

    /// The confounding rule, over real rows: a second action verified inside the
    /// comparison span makes both unattributable.
    #[tokio::test]
    async fn a_second_change_inside_the_window_confounds_it() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 103, 100).await;
        traffic_over(&pool, "p1", day("2026-08-12"), 28, 160).await;

        let (action, baseline) = verified_action(
            &pool,
            "p1",
            "Add FAQ schema",
            "2026-08-11T14:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;
        verified_action(
            &pool,
            "p1",
            "Rewrite hero copy",
            "2026-08-14T10:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;

        let out = measure_window(&pool, &action, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out.judgement.verdict, Verdict::Confounded);
        assert!(
            out.judgement.rationale.contains("\"Rewrite hero copy\""),
            "{}",
            out.judgement.rationale
        );
        let stored = store::outcomes_for(&pool, &action.id).await.unwrap();
        assert!(stored[0]
            .confounders
            .as_deref()
            .unwrap()
            .contains("Rewrite"));
    }

    /// A baseline reaching back before the first event this project ever
    /// recorded is a period nothing was watching, not a quiet one.
    #[tokio::test]
    async fn a_baseline_older_than_the_data_is_refused() {
        let pool = pool().await;
        // Traffic starts only three days before the action.
        traffic_over(&pool, "p1", day("2026-08-08"), 4, 100).await;
        traffic_over(&pool, "p1", day("2026-08-12"), 8, 400).await;

        let (action, baseline) = verified_action(
            &pool,
            "p1",
            "t",
            "2026-08-11T14:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;
        assert_eq!(baseline.earliest_event.as_deref(), Some("2026-08-08"));

        let out = measure_window(&pool, &action, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out.judgement.verdict, Verdict::Inconclusive);
        assert!(
            out.judgement.rationale.contains("nothing was measuring"),
            "{}",
            out.judgement.rationale
        );
    }

    /// The sweep judges what is due, leaves what is not, and only calls an
    /// action finished once its longest window has been read.
    #[tokio::test]
    async fn the_sweep_judges_due_windows_and_finishes_at_the_longest() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 103, 100).await;
        traffic_over(&pool, "p1", day("2026-08-12"), 28, 160).await;
        let (action, _) = verified_action(
            &pool,
            "p1",
            "t",
            "2026-08-11T14:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;

        // Only the 7-day window has closed.
        let mid = run(&pool, at("2026-08-20T03:00:00Z")).await.unwrap();
        assert_eq!(mid.actions_considered, 1);
        assert_eq!(mid.windows_judged, 1);
        assert_eq!(mid.actions_completed, 0);
        assert!(mid.errors.is_empty(), "{:?}", mid.errors);
        assert_eq!(
            store::get(&pool, "p1", &action.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            STATUS_MEASURING
        );

        // All three closed. This pass re-judges the 7-day window it already
        // judged above, and there are still exactly three rows — the
        // INSERT OR REPLACE against PRIMARY KEY(action_id, window_days) is what
        // keeps a nightly re-evaluation from stacking verdicts.
        let done = run(&pool, at("2026-09-10T03:00:00Z")).await.unwrap();
        assert_eq!(done.windows_judged, 3);
        assert_eq!(done.actions_completed, 1);
        let outcomes = store::outcomes_for(&pool, &action.id).await.unwrap();
        assert_eq!(
            outcomes.iter().map(|o| o.window_days).collect::<Vec<_>>(),
            vec![7, 14, 28]
        );
        assert_eq!(
            store::get(&pool, "p1", &action.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            STATUS_JUDGED
        );

        // A finished action drops out of the sweep entirely rather than being
        // re-read every night forever.
        let again = run(&pool, at("2026-09-10T04:00:00Z")).await.unwrap();
        assert_eq!(again.actions_considered, 0);
        assert_eq!(
            store::outcomes_for(&pool, &action.id).await.unwrap().len(),
            3
        );
    }

    /// D18: the pass wrote verdicts and told nobody, so the Grow lens sat on a
    /// 120-second backstop poll waiting for a fact that had already landed. The
    /// report has to name the projects it actually judged something for — an
    /// announcement per project, not per action, and none at all for a pass
    /// that judged nothing (a `project_changed` on every 6-hourly tick would
    /// make every open client refetch four times a day for no change).
    #[tokio::test]
    async fn the_report_names_the_projects_it_judged() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 103, 100).await;
        traffic_over(&pool, "p1", day("2026-08-12"), 28, 160).await;
        verified_action(
            &pool,
            "p1",
            "t",
            "2026-08-11T14:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;

        // Nothing due yet: no judgement, so nothing to announce.
        let early = run(&pool, at("2026-08-14T03:00:00Z")).await.unwrap();
        assert_eq!(early.windows_judged, 0);
        assert!(
            early.projects_judged.is_empty(),
            "a pass that judged nothing must announce nothing"
        );

        let judged = run(&pool, at("2026-09-10T03:00:00Z")).await.unwrap();
        assert_eq!(judged.windows_judged, 3);
        assert_eq!(
            judged.projects_judged,
            vec!["p1".to_string()],
            "three windows on one project is ONE refetch, not three"
        );
    }

    /// REGRESSION. `pending_measurement` was widened so an archived action
    /// still owed a window keeps being measured; on its own that would let this
    /// same loop set the archived action's status back to `measuring` and then
    /// `judged`, putting the card the user just filed away back on the board on
    /// the next tick. The two changes only make sense together, so this test
    /// asserts both halves: the outcomes are written AND the status is
    /// untouched.
    #[tokio::test]
    async fn the_sweep_does_not_pull_an_archived_action_back_onto_the_board() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 103, 100).await;
        traffic_over(&pool, "p1", day("2026-08-12"), 28, 160).await;
        let (action, _) = verified_action(
            &pool,
            "p1",
            "t",
            "2026-08-11T14:00:00Z",
            TargetMetric::Pageviews,
            TargetDir::Up,
        )
        .await;
        store::set_status(&pool, "p1", &action.id, STATUS_ARCHIVED, None)
            .await
            .unwrap();

        let report = run(&pool, at("2026-09-10T03:00:00Z")).await.unwrap();
        assert_eq!(report.windows_judged, 3, "the verdict still lands");
        assert_eq!(report.actions_completed, 1);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            store::outcomes_for(&pool, &action.id).await.unwrap().len(),
            3
        );
        assert_eq!(
            store::get(&pool, "p1", &action.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            STATUS_ARCHIVED,
            "a filed card must not be dragged back to measuring or judged"
        );
        // And with every window written it drops out of the sweep for good.
        let again = run(&pool, at("2026-09-10T04:00:00Z")).await.unwrap();
        assert_eq!(again.actions_considered, 0);
    }

    /// The history that feeds the variance estimate must not overlap the
    /// windows being compared, or the delta is measured against a yardstick
    /// built partly from itself.
    #[tokio::test]
    async fn the_variance_history_stops_before_the_before_window() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 103, 100).await;
        let baseline = snapshot_baseline(
            &pool,
            "p1",
            TargetMetric::Pageviews,
            TargetDir::Up,
            at("2026-08-11T14:00:00Z"),
        )
        .await
        .unwrap();
        // pivot 2026-08-12, shortest before window [2026-08-04, 2026-08-11);
        // history therefore ends 2026-08-04 and covers the 12 weeks before it.
        assert_eq!(baseline.before[&7].start, "2026-08-04");
        assert_eq!(baseline.weekly.len(), 12);
        assert!(
            baseline.weekly.iter().all(|w| (*w - 700.0).abs() < 1e-9),
            "{:?}",
            baseline.weekly
        );
    }

    // ── Phase 4: self-measuring actions ─────────────────────────────────────

    /// Sessions of `views` pageviews each on `date`, on `path`.
    async fn sessions_on(
        pool: &Pool<Sqlite>,
        date: NaiveDate,
        count: u32,
        views: u32,
        path: &str,
        tag: &str,
    ) {
        let mut values = Vec::new();
        for i in 0..count {
            for v in 0..views {
                values.push(format!(
                    "('p1', 'pageview', '{path}', 'v{tag}{i}', '{date}-{tag}{i}', 0, \
                     '{date}T12:{:02}:00Z')",
                    v.min(59)
                ));
            }
        }
        if values.is_empty() {
            return;
        }
        // Test-only fixture: every value is a literal or a NaiveDate.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO analytics_events
                (project_id, kind, path, visitor_hash, session_id, is_bot, created_at)
             VALUES {}",
            values.join(",")
        )))
        .execute(pool)
        .await
        .unwrap();
    }

    async fn event_on(pool: &Pool<Sqlite>, date: NaiveDate, name: &str, session: &str) {
        sqlx::query(
            "INSERT INTO analytics_events
                (project_id, kind, path, name, visitor_hash, session_id, is_bot, created_at)
             VALUES ('p1', 'event', '/', ?1, ?2, ?2, 0, ?3)",
        )
        .bind(name)
        .bind(session)
        .bind(format!("{date}T12:30:00Z"))
        .execute(pool)
        .await
        .unwrap();
    }

    fn spec(metric: TargetMetric, scope: Option<&str>) -> MeasureSpec {
        MeasureSpec {
            metric,
            dir: TargetDir::Up,
            scope: scope.and_then(MetricScope::parse),
            guardrails: Vec::new(),
        }
    }

    /// Mint, start-freeze (optional) and verify an action the way the routes
    /// do, returning the row and the baseline the sweep will read.
    async fn tracked_action(
        pool: &Pool<Sqlite>,
        title: &str,
        spec: &MeasureSpec,
        started_at: Option<&str>,
        verified_at: &str,
    ) -> (GrowthActionRow, Baseline) {
        let row = store::upsert_suggested(
            pool,
            "p1",
            &ActionSeed {
                title: title.into(),
                recommendation: format!("recommendation for {title}"),
                category: Some("conversion".into()),
                artifact_kind: Some("prompt".into()),
                artifact: None,
                target_metric: Some(spec.metric.canonical()),
                target_dir: Some(spec.dir.as_str().into()),
                detail: None,
            },
        )
        .await
        .unwrap();
        let start = match started_at {
            Some(t) => Some(freeze_at_start(pool, "p1", spec, at(t)).await.unwrap()),
            None => None,
        };
        let baseline = baseline_at_verify(pool, "p1", spec, start, at(verified_at))
            .await
            .unwrap();
        let encoded = serde_json::to_string(&baseline).unwrap();
        let scope = spec
            .scope
            .as_ref()
            .map(|s| serde_json::to_string(s).unwrap());
        let row = store::record_verification(
            pool,
            "p1",
            &row.id,
            store::VerificationEvidence {
                baseline_json: Some(&encoded),
                scope_json: scope.as_deref(),
                ..store::VerificationEvidence::new(VERIFIED_BY_GIT, verified_at)
            },
        )
        .await
        .unwrap()
        .unwrap();
        (row, baseline)
    }

    /// Item 3: the baseline is frozen when the owner STARTS the action. The
    /// weeks spent building it — here a ramp that already moved traffic —
    /// are in neither window, and the gap is recorded.
    #[tokio::test]
    async fn the_baseline_is_frozen_at_start_not_at_verification() {
        let pool = pool().await;
        // 100/day until Start on Aug 1, 300/day while it was being built.
        traffic_over(&pool, "p1", day("2026-05-01"), 92, 100).await;
        traffic_over(&pool, "p1", day("2026-08-01"), 11, 300).await;
        let s = spec(TargetMetric::Pageviews, None);
        let (_, baseline) = tracked_action(
            &pool,
            "Rebuild pricing",
            &s,
            Some("2026-08-01T09:00:00Z"),
            "2026-08-11T14:00:00Z",
        )
        .await;
        // Before-windows end the day before Start, not the day before ship.
        assert_eq!(baseline.before[&7].end, "2026-08-01");
        assert_eq!(baseline.before[&7].value, 700.0, "the pre-Start level");
        // The after-windows still start the day after the change shipped.
        assert_eq!(baseline.pivot, "2026-08-12");
        assert_eq!(baseline.start_gap_days, Some(10));
        assert!(baseline.frozen_at_start.is_some());
        assert!(baseline.note.as_deref().unwrap().contains("10 days later"));

        // Verified without a Start: the windows end at the ship day, as before.
        let (_, plain) = tracked_action(&pool, "Plain", &s, None, "2026-08-11T14:00:00Z").await;
        assert_eq!(plain.before[&7].end, "2026-08-11");
        assert!(plain.frozen_at_start.is_none());
    }

    #[tokio::test]
    async fn a_start_freeze_older_than_four_weeks_is_re_read_at_ship() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-04-01"), 140, 100).await;
        let s = spec(TargetMetric::Pageviews, None);
        let (_, baseline) = tracked_action(
            &pool,
            "Slow build",
            &s,
            Some("2026-06-01T09:00:00Z"),
            "2026-08-11T14:00:00Z",
        )
        .await;
        assert_eq!(baseline.before[&7].end, "2026-08-11");
        assert_eq!(baseline.start_gap_days, Some(71));
        assert!(baseline.note.as_deref().unwrap().contains("re-read"));
    }

    /// Item 4: a plan whose events are not arriving after ship is held, then
    /// ends not measurable — never a verdict computed from zeros.
    #[tokio::test]
    async fn an_action_waits_for_its_events_and_ends_not_measurable_if_they_never_come() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 131, 100).await;
        let metric = TargetMetric::parse("conversion_rate:signup_complete").unwrap();
        let (action, baseline) = tracked_action(
            &pool,
            "Add signup tracking with the new form",
            &spec(metric, None),
            Some("2026-08-05T09:00:00Z"),
            "2026-08-11T14:00:00Z",
        )
        .await;
        assert_eq!(baseline.events_needed, vec!["signup_complete".to_string()]);
        assert_eq!(
            baseline.events_missing_before,
            vec!["signup_complete".to_string()]
        );

        match measure_window(&pool, &action, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
        {
            Err(Skipped::Waiting(reason)) => {
                assert!(
                    reason.contains("`signup_complete` has not arrived"),
                    "{reason}"
                )
            }
            other => panic!("expected to wait, got {other:?}"),
        }
        let mid = run(&pool, at("2026-08-20T03:00:00Z")).await.unwrap();
        assert_eq!(mid.windows_judged, 0);
        assert_eq!(mid.actions_waiting, 1);
        assert!(store::outcomes_for(&pool, &action.id)
            .await
            .unwrap()
            .is_empty());

        // The 28-day window closes and the event never came.
        let done = run(&pool, at("2026-09-10T03:00:00Z")).await.unwrap();
        assert_eq!(done.windows_judged, 3, "{:?}", done.errors);
        let outcomes = store::outcomes_for(&pool, &action.id).await.unwrap();
        assert!(outcomes.iter().all(|o| o.verdict == "not_measurable"));
        assert!(
            outcomes[2]
                .rationale
                .starts_with("Not measurable: `signup_complete`"),
            "{}",
            outcomes[2].rationale
        );
        assert_eq!(
            store::get(&pool, "p1", &action.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            STATUS_JUDGED
        );
    }

    /// Once the events arrive the action is judged — and an event the change
    /// itself added is said to have no before-reading, rather than "no
    /// baseline" with no reason.
    #[tokio::test]
    async fn events_that_arrive_release_the_verdict() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 131, 100).await;
        for i in 0..20 {
            event_on(
                &pool,
                day("2026-08-13"),
                "signup_complete",
                &format!("2026-08-13-s{i}"),
            )
            .await;
        }
        let metric = TargetMetric::parse("conversion_rate:signup_complete").unwrap();
        let (action, baseline) = tracked_action(
            &pool,
            "Add signup tracking with the new form",
            &spec(metric, None),
            None,
            "2026-08-11T14:00:00Z",
        )
        .await;
        let out = measure_window(&pool, &action, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out.judgement.verdict, Verdict::Inconclusive);
        assert!(
            out.judgement
                .rationale
                .starts_with("`signup_complete` only began arriving with this change"),
            "{}",
            out.judgement.rationale
        );
    }

    /// Item 6: only a change on overlapping pages confounds. A change on the
    /// blog does not confound one on /signup; a site-wide one still does.
    #[tokio::test]
    async fn a_change_on_other_pages_does_not_confound_and_a_site_wide_one_does() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 131, 100).await;
        let (signup, baseline) = tracked_action(
            &pool,
            "Shorten the signup form",
            &spec(TargetMetric::Sessions, Some("page:/")),
            None,
            "2026-08-11T14:00:00Z",
        )
        .await;
        tracked_action(
            &pool,
            "Answer-first blog intros",
            &spec(TargetMetric::Pageviews, Some("entry:/blog/*")),
            None,
            "2026-08-13T10:00:00Z",
        )
        .await;
        let clean = measure_window(&pool, &signup, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(
            clean.judgement.verdict,
            Verdict::Confounded,
            "{}",
            clean.judgement.rationale
        );

        tracked_action(
            &pool,
            "Site-wide redesign",
            &spec(TargetMetric::Pageviews, None),
            None,
            "2026-08-14T10:00:00Z",
        )
        .await;
        let mixed = measure_window(&pool, &signup, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(mixed.judgement.verdict, Verdict::Confounded);
        assert!(mixed.judgement.rationale.contains("Site-wide redesign"));
        assert!(!mixed.judgement.rationale.contains("blog intros"));
    }

    /// Item 5 end to end: the primary metric rose, a guardrail breached, and
    /// the stored verdict is hindered with the guardrail named and the
    /// primary's own reading kept.
    #[tokio::test]
    async fn a_breached_guardrail_is_stored_as_hindered() {
        let pool = pool().await;
        // Before: 200 sessions/day, half of them bounce.
        for i in 0..103 {
            let d = day("2026-05-01") + Duration::days(i);
            sessions_on(&pool, d, 100, 1, "/", "b").await;
            sessions_on(&pool, d, 100, 2, "/", "e").await;
        }
        // After: 300 sessions/day, almost all bounce.
        for i in 0..28 {
            let d = day("2026-08-12") + Duration::days(i);
            sessions_on(&pool, d, 280, 1, "/", "b").await;
            sessions_on(&pool, d, 20, 2, "/", "e").await;
        }
        let mut s = spec(TargetMetric::Sessions, None);
        s.guardrails.push(GuardrailSpec {
            metric: TargetMetric::BounceRate,
            must_not: MustNot::Rise,
            defaulted: true,
        });
        let (action, baseline) =
            tracked_action(&pool, "Buy ads", &s, None, "2026-08-11T14:00:00Z").await;
        assert_eq!(baseline.guardrails.len(), 1);
        let out = measure_window(&pool, &action, &baseline, 7, at("2026-08-20T03:00:00Z"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            out.judgement.primary_verdict,
            Verdict::Helped,
            "{}",
            out.judgement.rationale
        );
        assert_eq!(
            out.judgement.verdict,
            Verdict::Hindered,
            "{}",
            out.judgement.rationale
        );
        assert!(out
            .judgement
            .rationale
            .contains("guardrail bounce_rate rose"));
        let stored = store::outcomes_for(&pool, &action.id).await.unwrap();
        assert_eq!(stored[0].verdict, "hindered");
        let detail: store::OutcomeDetail =
            serde_json::from_str(stored[0].detail_json.as_deref().unwrap()).unwrap();
        assert_eq!(detail.primary_verdict.as_deref(), Some("helped"));
        assert!(detail.guardrails[0].breached);
        assert!(detail.interval_pct.is_some());
    }

    /// Item 7: once the final window is read the prediction is graded and
    /// stored on the row.
    #[tokio::test]
    async fn the_final_verdict_grades_the_prediction() {
        let pool = pool().await;
        traffic_over(&pool, "p1", day("2026-05-01"), 103, 100).await;
        traffic_over(&pool, "p1", day("2026-08-12"), 28, 160).await;
        let (action, _) = tracked_action(
            &pool,
            "Add FAQ schema",
            &spec(TargetMetric::Pageviews, None),
            None,
            "2026-08-11T14:00:00Z",
        )
        .await;
        sqlx::query("UPDATE growth_actions SET impact_json = ?1 WHERE id = ?2")
            .bind(r#"{"liftLow":0.1,"liftHigh":0.3}"#)
            .bind(&action.id)
            .execute(&pool)
            .await
            .unwrap();
        run(&pool, at("2026-09-10T03:00:00Z")).await.unwrap();
        let row = store::get(&pool, "p1", &action.id).await.unwrap().unwrap();
        let graded: calibration::ActionCalibration =
            serde_json::from_str(row.calibration_json.as_deref().unwrap()).unwrap();
        assert_eq!(graded.verdict, "helped");
        assert_eq!(graded.window_days, 28);
        assert!((graded.observed - 0.6).abs() < 1e-9, "{graded:?}");
        assert!((graded.predicted_mid - 0.2).abs() < 1e-9);
        assert!(!graded.within_range);
    }

    /// A baseline frozen before phase 4 still decodes and still measures.
    #[test]
    fn a_pre_phase_four_baseline_still_decodes() {
        let old: Baseline = serde_json::from_str(
            r#"{"metric":"sessions","dir":"up","pivot":"2026-08-13",
                "takenAt":"2026-08-12T00:00:00Z","before":{},"weekly":[4.0,6.0],
                "earliestEvent":null}"#,
        )
        .unwrap();
        assert_eq!(old.metric, TargetMetric::Sessions);
        assert!(old.scope.is_none() && old.guardrails.is_empty() && old.events_needed.is_empty());
        assert_eq!(old.windows(), vec![7, 14, 28]);
        let retention = Baseline {
            metric: TargetMetric::RetentionD7,
            ..old
        };
        assert_eq!(retention.windows(), vec![14, 28]);
    }
}
