//! What an action is measured on, from the moment the owner starts it.
//!
//! The owner's rule (investigation §12.1): "Once I run the Grow action, it
//! needs to be tracked to ensure we know whether it helped or hindered." So
//! an action's measurement is fixed when it is STARTED — Send or an explicit
//! Start, never a copied prompt (§12 Q2) — not later when somebody verifies
//! it shipped:
//!
//! * the claim (metric, direction, scope) is resolved from the row and its
//!   phase-3 measurement plan and pre-registered on the row;
//! * the guardrails — what must not get worse — are chosen;
//! * the baseline is frozen over the windows ending the day before Start
//!   (`sweep::freeze_at_start`), so the weeks spent building the change, when
//!   a partial rollout can already move the numbers, are in neither window.
//!
//! The measurement WINDOW still starts when the change is verified as shipped
//! (`sweep::baseline_at_verify`): what follows the ship day is the "after".
//! The gap between Start and ship is recorded and shown.
//!
//! Everything here is pure; the database work is in `sweep`.

use super::metrics::{MetricScope, TargetDir, TargetMetric};
use super::power::MustNot;
use super::recommendation::{Guardrail, MeasurementPlan};
use super::store::GrowthActionRow;
use super::sweep::Baseline;
use super::two_step::TwoStep;
use serde::{Deserialize, Serialize};

/// The most guardrails one action is held to. Each is another chance for
/// noise to read as harm; three keeps the false-alarm rate small (each must
/// clear the same z ≈ 2.9 bar a verdict does) while covering the downstream
/// conversion, the page's own engagement and errors.
pub const MAX_GUARDRAILS: usize = 3;

/// The event snippet v3 sends for an uncaught script error (phase 5). Its
/// session share is a default guardrail wherever the site sends it.
pub const JS_ERROR_EVENT: &str = "js_error";

/// A guardrail as pre-registered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardrailSpec {
    pub metric: TargetMetric,
    pub must_not: MustNot,
    /// Added by the server rather than named in the plan.
    #[serde(default)]
    pub defaulted: bool,
}

/// What one action is measured on.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasureSpec {
    pub metric: TargetMetric,
    pub dir: TargetDir,
    pub scope: Option<MetricScope>,
    pub guardrails: Vec<GuardrailSpec>,
}

/// `growth_actions.tracking_json`: what was frozen when the owner started
/// the action.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackingRecord {
    /// When it was started (RFC3339).
    pub started_at: String,
    /// The baseline frozen at Start. Its `pivot` is empty until the change is
    /// verified as shipped; the sweep never reads this copy directly. On a
    /// two-step action it is replaced, once the new tracking has been arriving
    /// long enough, by the before-reading of that pre-period.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<Baseline>,
    /// Why nothing could be frozen — no computable metric, or one this site
    /// cannot read yet. The card says so instead of promising a verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_measurable: Option<String>,
    /// Measure first, then change: the main metric reads an event the site
    /// did not send before Start, so the tracking ships first and the change
    /// waits for a before-reading (`two_step`). Absent on every one-step
    /// action, including all started before this existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub two_step: Option<TwoStep>,
    /// The owner chose "Ship together" for an action that qualified for two
    /// steps: these events ship with the change, so the main metric has no
    /// before-reading and cannot be judged; the guardrails still are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ship_together: Option<Vec<String>>,
}

/// The row's phase-3 measurement plan, when it has one that parses.
pub fn plan_of(row: &GrowthActionRow) -> Option<MeasurementPlan> {
    serde_json::from_str(row.measurement_plan_json.as_deref()?).ok()
}

/// A plan's primary metric as something the sweep can read, or `None` when
/// it is qualitative or names an event it does not give.
///
/// A conversion plan that names no event reads the site's goal event — the
/// same default the analyst was told to use.
pub fn metric_from_plan(plan: &MeasurementPlan, goal_event: Option<&str>) -> Option<TargetMetric> {
    let event = plan.event.as_deref().or(match plan.metric.as_str() {
        "conversion_rate" => goal_event,
        _ => None,
    });
    let text = match plan.metric.as_str() {
        "conversion_rate" => format!("conversion_rate:{}", event?),
        "event_count" => format!("event_count:{}", event?),
        "funnel_step_rate" => format!(
            "funnel_step_rate:{}>{}",
            plan.from_event.as_deref()?,
            plan.to_event.as_deref()?
        ),
        "qualitative" => return None,
        other => other.to_string(),
    };
    TargetMetric::parse(&text).ok()
}

/// A plan guardrail as a readable metric, or `None` when it is not one.
pub fn guardrail_metric(g: &Guardrail, goal_event: Option<&str>) -> Option<TargetMetric> {
    let event = g.event.as_deref().or(match g.metric.as_str() {
        "conversion_rate" => goal_event,
        _ => None,
    });
    let text = match g.metric.as_str() {
        "conversion_rate" => format!("conversion_rate:{}", event?),
        "event_count" => format!("event_count:{}", event?),
        "qualitative" | "funnel_step_rate" => return None,
        other => other.to_string(),
    };
    TargetMetric::parse(&text).ok()
}

/// The scope a plan names: its structured scope, else its sentence.
pub fn plan_scope(plan: &MeasurementPlan) -> Option<MetricScope> {
    plan.scope_spec
        .clone()
        .or_else(|| plan.scope.as_deref().and_then(MetricScope::parse))
}

/// The claim a plan pre-registers: its primary metric whenever the sweep can
/// read it, else its proxy — and the proxy too when the plan itself says the
/// primary is below this site's power floor, because that is what the proxy
/// was named for ("RESPECT THE POWER FLOOR … add a proxy that can show it").
/// `None` for a qualitative plan, or one missing the event it reads.
pub fn tracked_from_plan(
    plan: &MeasurementPlan,
    goal_event: Option<&str>,
) -> Option<(TargetMetric, TargetDir)> {
    let primary = metric_from_plan(plan, goal_event)
        .zip(plan.dir.as_deref().and_then(|d| TargetDir::parse(d).ok()));
    let proxy = plan.proxy.as_ref().and_then(|p| {
        Some((
            TargetMetric::parse(&p.metric).ok()?,
            TargetDir::parse(&p.dir).ok()?,
        ))
    });
    if plan.detectable == Some(false) && proxy.is_some() {
        return proxy;
    }
    primary.or(proxy)
}

/// Resolve what an action is measured on.
///
/// The plan's claim ([`tracked_from_plan`]) wins over a stored target in one
/// case only: a phase-3 row whose stored target is exactly the plan's proxy,
/// written because the sweep could not read the primary then. Nothing has
/// been frozen against it (this runs at Start, from `suggested`), and the
/// primary is the claim the analyst actually made. Any other stored target is
/// the pre-registration and is kept.
pub fn spec_for(row: &GrowthActionRow, goal_event: Option<&str>) -> Result<MeasureSpec, String> {
    let plan = plan_of(row);
    let stored = row
        .target_metric
        .as_deref()
        .and_then(|m| TargetMetric::parse(m).ok());
    let stored_dir = row
        .target_dir
        .as_deref()
        .and_then(|d| TargetDir::parse(d).ok());
    let planned = plan.as_ref().and_then(|p| tracked_from_plan(p, goal_event));
    let stored_is_proxy = matches!(
        (&stored, plan.as_ref().and_then(|p| p.proxy.as_ref())),
        (Some(m), Some(p)) if m.canonical() == p.metric
    );
    let (metric, dir) = match (stored, planned) {
        (Some(stored), Some((pm, pd))) if stored_is_proxy && pm != stored => (pm, Some(pd)),
        (Some(stored), planned) => {
            let dir =
                stored_dir.or_else(|| planned.filter(|(pm, _)| *pm == stored).map(|(_, pd)| pd));
            (stored, dir)
        }
        (None, Some((pm, pd))) => (pm, Some(pd)),
        (None, None) => {
            return Err(match plan.as_ref().map(|p| p.metric.as_str()) {
                Some("qualitative") => "its plan is a qualitative check (replays, a user test), \
                                        so no number will grade it"
                    .to_string(),
                Some(other) => format!(
                    "its plan names {other} without what it reads, so there is nothing to \
                     compute"
                ),
                None => "it names no metric to measure".to_string(),
            })
        }
    };
    let dir = dir.ok_or_else(|| {
        format!(
            "it names {} but not which way it should move",
            metric.label()
        )
    })?;
    let scope = row
        .target_scope
        .as_deref()
        .and_then(|raw| serde_json::from_str::<MetricScope>(raw).ok())
        .or_else(|| plan.as_ref().and_then(plan_scope));
    let mut guardrails = Vec::new();
    if let Some(g) = plan.as_ref().and_then(|p| p.guardrail.as_ref()) {
        if let Some(gm) = guardrail_metric(g, goal_event).filter(|gm| *gm != metric) {
            guardrails.push(GuardrailSpec {
                metric: gm,
                must_not: MustNot::parse(&g.must_not),
                defaulted: g.defaulted,
            });
        }
    }
    Ok(MeasureSpec {
        metric,
        dir,
        scope,
        guardrails,
    })
}

/// Add the default guardrails the plan did not name, up to
/// [`MAX_GUARDRAILS`]:
///
/// * the session share with a script error must not rise, wherever the site
///   sends `js_error` (playbook B's default `js_error_session_share`);
/// * for a change aimed at a conversion, a funnel step or an event on a page,
///   that page's bounce rate must not rise — "shifting clicks is easy"
///   (Kohavi rule 5): a CTA that lifts its own clicks while more people leave
///   at once has not helped.
///
/// Traffic metrics get no bounce guardrail: new visitors from a new channel
/// often bounce more, and that is the traffic mix, not harm.
pub fn add_default_guardrails(spec: &mut MeasureSpec, js_errors_seen: bool) {
    let has = |spec: &MeasureSpec, m: &TargetMetric| {
        spec.metric == *m || spec.guardrails.iter().any(|g| g.metric == *m)
    };
    let js = TargetMetric::ConversionRate {
        event: JS_ERROR_EVENT.to_string(),
    };
    if js_errors_seen && !has(spec, &js) {
        spec.guardrails.push(GuardrailSpec {
            metric: js,
            must_not: MustNot::Rise,
            defaulted: true,
        });
    }
    let page_change = matches!(
        spec.metric,
        TargetMetric::ConversionRate { .. }
            | TargetMetric::FunnelStepRate { .. }
            | TargetMetric::EventCount { .. }
    );
    if page_change && !has(spec, &TargetMetric::BounceRate) {
        spec.guardrails.push(GuardrailSpec {
            metric: TargetMetric::BounceRate,
            must_not: MustNot::Rise,
            defaulted: true,
        });
    }
    spec.guardrails.truncate(MAX_GUARDRAILS);
}

/// The events a measurement reads — the primary metric's and each
/// guardrail's — deduplicated, primary first.
pub fn events_needed(spec: &MeasureSpec) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in spec
        .metric
        .events()
        .into_iter()
        .chain(spec.guardrails.iter().flat_map(|g| g.metric.events()))
    {
        // A missing js_error is a site that has no script errors (or does not
        // report them), not missing instrumentation.
        if e == JS_ERROR_EVENT || out.contains(&e) {
            continue;
        }
        out.push(e);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::growth::recommendation::Proxy;

    fn plan(metric: &str) -> MeasurementPlan {
        MeasurementPlan {
            metric: metric.into(),
            dir: Some("up".into()),
            ..Default::default()
        }
    }

    fn row_with(plan: &MeasurementPlan, target: Option<(&str, &str)>) -> GrowthActionRow {
        GrowthActionRow {
            id: "a1".into(),
            measurement_plan_json: Some(serde_json::to_string(plan).unwrap()),
            target_metric: target.map(|(m, _)| m.to_string()),
            target_dir: target.map(|(_, d)| d.to_string()),
            ..Default::default()
        }
    }

    /// Item 2: a conversion, funnel or retention plan used to have no
    /// tracked target at all. Every plan with a computable metric gets one.
    #[test]
    fn every_plan_with_a_computable_metric_gets_a_tracked_target() {
        let mut conv = plan("conversion_rate");
        conv.event = Some("signup_complete".into());
        let spec = spec_for(&row_with(&conv, None), None).unwrap();
        assert_eq!(spec.metric.canonical(), "conversion_rate:signup_complete");
        assert_eq!(spec.dir, TargetDir::Up);

        // No event in the plan: the site's goal stands in.
        let bare = plan("conversion_rate");
        assert_eq!(
            spec_for(&row_with(&bare, None), Some("purchase"))
                .unwrap()
                .metric
                .canonical(),
            "conversion_rate:purchase"
        );
        assert!(spec_for(&row_with(&bare, None), None).is_err());

        let mut funnel = plan("funnel_step_rate");
        funnel.from_event = Some("checkout_started".into());
        funnel.to_event = Some("order_completed".into());
        assert_eq!(
            spec_for(&row_with(&funnel, None), None)
                .unwrap()
                .metric
                .canonical(),
            "funnel_step_rate:checkout_started>order_completed"
        );
        assert_eq!(
            spec_for(&row_with(&plan("retention_d7"), None), None)
                .unwrap()
                .metric,
            TargetMetric::RetentionD7
        );
        let qual = spec_for(&row_with(&plan("qualitative"), None), None).unwrap_err();
        assert!(qual.contains("qualitative"), "{qual}");
    }

    /// A phase-3 row pre-registered its proxy because the sweep could not
    /// read the primary. At Start the primary is upgraded in; any other
    /// stored target is the pre-registration and is kept.
    #[test]
    fn a_stored_proxy_is_upgraded_to_the_primary_and_a_real_target_is_kept() {
        let mut conv = plan("conversion_rate");
        conv.event = Some("signup_complete".into());
        conv.proxy = Some(Proxy {
            metric: "bounce_rate".into(),
            dir: "down".into(),
        });
        let spec = spec_for(&row_with(&conv, Some(("bounce_rate", "down"))), None).unwrap();
        assert_eq!(spec.metric.canonical(), "conversion_rate:signup_complete");
        assert_eq!(spec.dir, TargetDir::Up, "the primary's own direction");

        let kept = spec_for(&row_with(&conv, Some(("sessions", "up"))), None).unwrap();
        assert_eq!(kept.metric, TargetMetric::Sessions);
    }

    #[test]
    fn the_plan_scope_and_guardrail_are_carried_and_defaults_are_bounded() {
        let mut conv = plan("conversion_rate");
        conv.event = Some("signup_complete".into());
        conv.scope = Some("page:/signup".into());
        conv.guardrail = Some(Guardrail {
            metric: "sessions".into(),
            event: None,
            must_not: "fall".into(),
            defaulted: false,
        });
        let mut spec = spec_for(&row_with(&conv, None), None).unwrap();
        assert_eq!(
            spec.scope.as_ref().unwrap().path.as_deref(),
            Some("/signup")
        );
        assert_eq!(spec.guardrails.len(), 1);
        add_default_guardrails(&mut spec, true);
        let names: Vec<String> = spec
            .guardrails
            .iter()
            .map(|g| g.metric.canonical())
            .collect();
        assert_eq!(
            names,
            vec!["sessions", "conversion_rate:js_error", "bounce_rate"],
        );
        assert!(spec.guardrails.len() <= MAX_GUARDRAILS);
        // js_error is never "missing instrumentation".
        assert_eq!(events_needed(&spec), vec!["signup_complete".to_string()]);

        // A traffic action gets no bounce guardrail.
        let mut traffic = spec_for(&row_with(&plan("sessions"), None), None).unwrap();
        add_default_guardrails(&mut traffic, false);
        assert!(traffic.guardrails.is_empty());
    }
}
