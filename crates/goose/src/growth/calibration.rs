//! Grow grading its own predictions.
//!
//! Every phase-3 action carries a predicted lift range (`impact_json`) and a
//! confidence, written before anything shipped. Once the sweep reaches a
//! verdict, this module compares the two — what Grow said the change would do
//! against what was measured — and keeps the error on the row
//! (`growth_actions.calibration_json`).
//!
//! Two consumers, both deterministic and free (no model call):
//!
//! * **Ranking.** A per-category and per-play damping factor multiplies the
//!   impact score of new recommendations. It only ever damps: a category whose
//!   past predictions over-promised has its future scores pulled down, one
//!   whose predictions held keeps them, and nothing is boosted above what the
//!   scorer computed (over-delivery once is not a licence to promise more).
//!   The factor is shrunk toward 1 by a prior worth [`PRIOR_WEIGHT`] actions
//!   and floored at [`MIN_DAMPING`], so one bad reading cannot bury a category.
//! * **The analyst's brief.** A short "your past predictions vs outcomes"
//!   block, so the model sizes lifts from what was measured.
//!
//! Only verdicts that feed learning are graded (helped, hindered, no
//! detectable change): an inconclusive window measured nothing, and grading a
//! prediction against noise would teach the ranking to chase it — the same rule
//! `power::Verdict::feeds_learning` enforces for the outcome loop.
//!
//! Pooled across every project rather than per project: one site measures too
//! few actions for a per-site calibration to mean anything, and what is being
//! calibrated is Grow's own habit of sizing lifts, not one site's response.

use super::metrics::TargetDir;
use super::recommendation::{Impact, PlaybookRef};
use super::store::{GrowthActionRow, OutcomeRow};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use std::collections::BTreeMap;

/// The lowest a damping factor goes. Halving a score is a strong signal
/// already; going lower would let a short run of bad luck silence advice
/// the evidence grade still supports.
pub const MIN_DAMPING: f64 = 0.5;
/// How many "as predicted" actions the factor starts from. With one judged
/// action that delivered nothing the factor is 3/4, not 0.
pub const PRIOR_WEIGHT: f64 = 3.0;
/// Realised ÷ predicted is clamped to this range before averaging: over-
/// delivery never boosts (capped at 1), and one disaster cannot count for
/// more than one full miss in the wrong direction.
pub const MAX_REALISED: f64 = 1.0;
pub const MIN_REALISED: f64 = -1.0;
/// How many groups the brief names.
const BRIEF_GROUPS: usize = 5;

/// One judged action's prediction against its outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionCalibration {
    #[serde(default)]
    pub predicted_low: Option<f64>,
    #[serde(default)]
    pub predicted_high: Option<f64>,
    /// The midpoint the score was computed from.
    pub predicted_mid: f64,
    /// high | medium | low, as the server derived it.
    #[serde(default)]
    pub confidence: Option<String>,
    /// The measured relative change IN THE PRE-REGISTERED DIRECTION: +0.05
    /// means the metric moved 5% the way the action said it would.
    pub observed: f64,
    /// `observed − predicted_mid`.
    pub error: f64,
    /// Did the measured change land inside the predicted range?
    pub within_range: bool,
    pub verdict: String,
    pub window_days: i64,
    pub judged_at: String,
}

/// Grade one action against its most settled learnable outcome, or `None`
/// when there is nothing to grade: no learnable verdict, no measured change,
/// or no positive prediction on the row.
pub fn evaluate(row: &GrowthActionRow, outcome: &OutcomeRow) -> Option<ActionCalibration> {
    // A change that never shipped tested no prediction (a two-step action
    // whose tracking never arrived).
    if super::two_step::ended_unshipped(row) {
        return None;
    }
    if !matches!(
        outcome.verdict.as_str(),
        "helped" | "hindered" | "no_effect"
    ) {
        return None;
    }
    let delta = outcome.delta_pct.filter(|d| d.is_finite())?;
    let impact: Impact = serde_json::from_str(row.impact_json.as_deref()?).ok()?;
    let (low, high) = (
        impact.lift_low.filter(|x| x.is_finite()),
        impact.lift_high.filter(|x| x.is_finite()),
    );
    let mid = match (low, high) {
        (Some(l), Some(h)) => (l + h) / 2.0,
        (Some(x), None) | (None, Some(x)) => x,
        (None, None) => return None,
    };
    if mid <= 0.0 {
        return None;
    }
    let dir = row
        .target_dir
        .as_deref()
        .and_then(|d| TargetDir::parse(d).ok())
        .unwrap_or(TargetDir::Up);
    let observed = match dir {
        TargetDir::Up => delta,
        TargetDir::Down => -delta,
    };
    let lo = low.unwrap_or(mid).min(high.unwrap_or(mid));
    let hi = high.unwrap_or(mid).max(low.unwrap_or(mid));
    Some(ActionCalibration {
        predicted_low: low,
        predicted_high: high,
        predicted_mid: mid,
        confidence: row.confidence.clone(),
        observed,
        error: observed - mid,
        within_range: observed >= lo - 1e-9 && observed <= hi + 1e-9,
        verdict: outcome.verdict.clone(),
        window_days: outcome.window_days,
        judged_at: outcome.judged_at.clone(),
    })
}

/// The outcome a calibration is graded against: the longest window with a
/// learnable verdict, which is the most settled reading.
pub fn settled_outcome(outcomes: &[OutcomeRow]) -> Option<&OutcomeRow> {
    outcomes
        .iter()
        .filter(|o| matches!(o.verdict.as_str(), "helped" | "hindered" | "no_effect"))
        .max_by_key(|o| o.window_days)
}

/// The shrunk, bounded damping factor for a set of realised ÷ predicted
/// ratios. Always within `[MIN_DAMPING, 1.0]`; exactly 1.0 with no data.
pub fn damping_factor(ratios: &[f64]) -> f64 {
    let sum: f64 = ratios
        .iter()
        .filter(|r| r.is_finite())
        .map(|r| r.clamp(MIN_REALISED, MAX_REALISED))
        .sum();
    let n = ratios.iter().filter(|r| r.is_finite()).count() as f64;
    ((sum + PRIOR_WEIGHT) / (n + PRIOR_WEIGHT)).clamp(MIN_DAMPING, 1.0)
}

/// One graded action, with what it is grouped by.
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationSample {
    pub category: Option<String>,
    pub plays: Vec<String>,
    pub calibration: ActionCalibration,
}

/// Predictions against outcomes for one category or one play.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationGroup {
    pub key: String,
    /// category | play | all.
    pub kind: String,
    pub n: usize,
    pub mean_predicted: f64,
    pub mean_observed: f64,
    /// How many landed inside their predicted range.
    pub within: usize,
    /// What a new recommendation in this group has its score multiplied by.
    pub factor: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationSummary {
    #[serde(default)]
    pub overall: Option<CalibrationGroup>,
    #[serde(default)]
    pub categories: Vec<CalibrationGroup>,
    #[serde(default)]
    pub plays: Vec<CalibrationGroup>,
}

fn group(key: &str, kind: &str, items: &[&ActionCalibration]) -> CalibrationGroup {
    let n = items.len().max(1) as f64;
    let ratios: Vec<f64> = items.iter().map(|c| c.observed / c.predicted_mid).collect();
    CalibrationGroup {
        key: key.to_string(),
        kind: kind.to_string(),
        n: items.len(),
        mean_predicted: items.iter().map(|c| c.predicted_mid).sum::<f64>() / n,
        mean_observed: items.iter().map(|c| c.observed).sum::<f64>() / n,
        within: items.iter().filter(|c| c.within_range).count(),
        factor: (damping_factor(&ratios) * 100.0).round() / 100.0,
    }
}

/// Group the graded actions by category and by play. Ordered by size, then
/// name, so the same data always renders the same way.
pub fn summarize(samples: &[CalibrationSample]) -> CalibrationSummary {
    if samples.is_empty() {
        return CalibrationSummary::default();
    }
    let mut by_category: BTreeMap<String, Vec<&ActionCalibration>> = BTreeMap::new();
    let mut by_play: BTreeMap<String, Vec<&ActionCalibration>> = BTreeMap::new();
    for s in samples {
        let category = s
            .category
            .clone()
            .unwrap_or_else(|| "uncategorised".to_string());
        by_category
            .entry(category)
            .or_default()
            .push(&s.calibration);
        for play in &s.plays {
            by_play
                .entry(play.clone())
                .or_default()
                .push(&s.calibration);
        }
    }
    let all: Vec<&ActionCalibration> = samples.iter().map(|s| &s.calibration).collect();
    let order = |groups: &mut Vec<CalibrationGroup>| {
        groups.sort_by(|a, b| b.n.cmp(&a.n).then_with(|| a.key.cmp(&b.key)));
    };
    let mut categories: Vec<CalibrationGroup> = by_category
        .iter()
        .map(|(k, v)| group(k, "category", v))
        .collect();
    let mut plays: Vec<CalibrationGroup> =
        by_play.iter().map(|(k, v)| group(k, "play", v)).collect();
    order(&mut categories);
    order(&mut plays);
    CalibrationSummary {
        overall: Some(group("all", "all", &all)),
        categories,
        plays,
    }
}

impl CalibrationSummary {
    /// The factor a new recommendation's score is multiplied by: the lowest of
    /// its category's and its plays' factors, or 1.0 where none has history.
    /// Always within `[MIN_DAMPING, 1.0]`.
    pub fn damping(&self, category: &str, plays: &[&str]) -> f64 {
        let category_factor = self
            .categories
            .iter()
            .find(|g| g.key == category)
            .map(|g| g.factor);
        let play_factor = self
            .plays
            .iter()
            .filter(|g| plays.contains(&g.key.as_str()))
            .map(|g| g.factor)
            .reduce(f64::min);
        [category_factor, play_factor]
            .into_iter()
            .flatten()
            .fold(1.0_f64, f64::min)
            .clamp(MIN_DAMPING, 1.0)
    }

    /// The analyst's "past predictions vs outcomes" block, or `None` before
    /// anything has been graded.
    pub fn render(&self) -> Option<String> {
        let overall = self.overall.as_ref()?;
        if overall.n == 0 {
            return None;
        }
        let pct = |x: f64| {
            format!(
                "{}{:.0}%",
                if x >= 0.0 { "+" } else { "-" },
                x.abs() * 100.0
            )
        };
        let mut out = format!(
            "YOUR PAST PREDICTIONS VS MEASURED OUTCOMES ({} judged action{} across this owner's \
             projects): predicted {} on average, measured {}; {} of {} landed inside the predicted \
             range.\n",
            overall.n,
            if overall.n == 1 { "" } else { "s" },
            pct(overall.mean_predicted),
            pct(overall.mean_observed),
            overall.within,
            overall.n,
        );
        for g in self
            .categories
            .iter()
            .chain(self.plays.iter())
            .take(BRIEF_GROUPS)
        {
            out.push_str(&format!(
                "- {} {} ({}): predicted {}, measured {}{}\n",
                g.kind,
                g.key,
                g.n,
                pct(g.mean_predicted),
                pct(g.mean_observed),
                if g.factor < 1.0 {
                    format!(" — new scores here are damped ×{:.2}", g.factor)
                } else {
                    String::new()
                },
            ));
        }
        out.push_str(
            "Size liftLow / liftHigh from what was measured, not from what was hoped. These are \
             before/after readings, not experiments: weak evidence, never a reason to drop a play \
             outright.\n",
        );
        Some(out)
    }
}

/// Every graded action on record, with its category and plays.
pub async fn load(pool: &Pool<Sqlite>) -> anyhow::Result<Vec<CalibrationSample>> {
    let rows: Vec<(Option<String>, Option<String>, String)> = sqlx::query_as(
        "SELECT category, playbook_refs_json, calibration_json FROM growth_actions
          WHERE calibration_json IS NOT NULL
            -- Only a change that shipped tested a prediction: a two-step
            -- action whose tracking never arrived is never graded.
            AND verified_at IS NOT NULL
          ORDER BY id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(category, plays, raw)| {
            let calibration: ActionCalibration = serde_json::from_str(&raw).ok()?;
            let plays: Vec<String> = plays
                .as_deref()
                .and_then(|p| serde_json::from_str::<Vec<PlaybookRef>>(p).ok())
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.id)
                .collect();
            Some(CalibrationSample {
                category,
                plays,
                calibration,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(lift: (Option<f64>, Option<f64>), dir: &str) -> GrowthActionRow {
        GrowthActionRow {
            id: "a1".into(),
            target_dir: Some(dir.into()),
            confidence: Some("medium".into()),
            impact_json: Some(
                serde_json::to_string(&Impact {
                    lift_low: lift.0,
                    lift_high: lift.1,
                    ..Default::default()
                })
                .unwrap(),
            ),
            ..Default::default()
        }
    }

    fn outcome(verdict: &str, delta: Option<f64>, window: i64) -> OutcomeRow {
        OutcomeRow {
            action_id: "a1".into(),
            window_days: window,
            before_json: "{}".into(),
            after_json: "{}".into(),
            delta_pct: delta,
            verdict: verdict.into(),
            rationale: "r".into(),
            confounders: None,
            judged_at: "2026-09-10T03:00:00Z".into(),
            detail_json: None,
        }
    }

    #[test]
    fn a_judged_action_is_graded_in_its_claimed_direction() {
        // Predicted a 10–20% drop in bounce; bounce fell 5%.
        let c = evaluate(
            &row((Some(0.10), Some(0.20)), "down"),
            &outcome("helped", Some(-0.05), 28),
        )
        .unwrap();
        assert!((c.predicted_mid - 0.15).abs() < 1e-9);
        assert!((c.observed - 0.05).abs() < 1e-9);
        assert!((c.error + 0.10).abs() < 1e-9);
        assert!(!c.within_range);
        assert_eq!(c.window_days, 28);
    }

    #[test]
    fn only_learnable_verdicts_with_a_prediction_are_graded() {
        let r = row((Some(0.1), Some(0.2)), "up");
        assert!(evaluate(&r, &outcome("inconclusive", Some(0.3), 28)).is_none());
        assert!(evaluate(&r, &outcome("confounded", Some(0.3), 28)).is_none());
        assert!(evaluate(&r, &outcome("not_measurable", None, 28)).is_none());
        assert!(evaluate(&r, &outcome("helped", None, 28)).is_none());
        assert!(evaluate(&row((None, None), "up"), &outcome("helped", Some(0.3), 28)).is_none());
        let outcomes = vec![
            outcome("helped", Some(0.1), 7),
            outcome("no_effect", Some(0.01), 14),
            outcome("inconclusive", Some(0.2), 28),
        ];
        assert_eq!(settled_outcome(&outcomes).unwrap().window_days, 14);
    }

    /// The damping factor is bounded both ways whatever the data: it never
    /// boosts, never drops below the floor, and is exactly 1 with no data.
    #[test]
    fn calibration_damping_is_bounded() {
        assert_eq!(damping_factor(&[]), 1.0);
        // Over-delivery never boosts.
        assert_eq!(damping_factor(&[5.0, 3.0, 10.0]), 1.0);
        // Twenty disasters stop at the floor.
        assert_eq!(damping_factor(&[-50.0; 20]), MIN_DAMPING);
        // One miss is shrunk toward the prior, not taken at face value.
        assert!((damping_factor(&[0.0]) - 0.75).abs() < 1e-9);
        // NaN is ignored rather than poisoning the mean.
        assert_eq!(damping_factor(&[f64::NAN]), 1.0);
        for ratios in [
            vec![0.2, 0.1],
            vec![-1.0],
            vec![0.5; 9],
            vec![1.0, -1.0, 0.0],
        ] {
            let f = damping_factor(&ratios);
            assert!((MIN_DAMPING..=1.0).contains(&f), "{ratios:?} -> {f}");
        }
    }

    fn sample(category: &str, plays: &[&str], predicted: f64, observed: f64) -> CalibrationSample {
        CalibrationSample {
            category: Some(category.into()),
            plays: plays.iter().map(|p| p.to_string()).collect(),
            calibration: ActionCalibration {
                predicted_low: Some(predicted),
                predicted_high: Some(predicted),
                predicted_mid: predicted,
                confidence: None,
                observed,
                error: observed - predicted,
                within_range: (observed - predicted).abs() < 1e-9,
                verdict: "no_effect".into(),
                window_days: 28,
                judged_at: "2026-09-10".into(),
            },
        }
    }

    #[test]
    fn a_category_that_over_promised_is_damped_and_one_that_delivered_is_not() {
        let summary = summarize(&[
            sample("conversion", &["CRO-FORM-VALIDATION"], 0.20, 0.0),
            sample("conversion", &["CRO-FORM-VALIDATION"], 0.20, 0.01),
            sample("conversion", &["CRO-OFFER-NOT-PAGE"], 0.10, 0.0),
            sample("retention", &["RET-TIME-TO-VALUE"], 0.10, 0.12),
        ]);
        let conversion = summary.damping("conversion", &[]);
        assert!((MIN_DAMPING..1.0).contains(&conversion), "{conversion}");
        assert_eq!(summary.damping("retention", &["RET-TIME-TO-VALUE"]), 1.0);
        assert_eq!(summary.damping("acquisition", &["UNKNOWN"]), 1.0);
        // A play's own history can damp a category with none.
        let by_play = summary.damping("acquisition", &["CRO-FORM-VALIDATION"]);
        assert!(by_play < 1.0, "{by_play}");
        assert_eq!(summary.overall.as_ref().unwrap().n, 4);

        let brief = summary.render().unwrap();
        assert!(brief.contains("4 judged actions"), "{brief}");
        assert!(brief.contains("category conversion (3)"), "{brief}");
        assert!(brief.contains("damped"), "{brief}");
        assert!(!brief.to_ascii_lowercase().contains("caus"));
        assert!(CalibrationSummary::default().render().is_none());
    }
}
