//! Server-side impact ranking (investigation §7.3, playbook A.6 and Part C).
//!
//! The model's own high/medium/low labels used to be the primary sort key.
//! Now the server scores every recommendation from things it can check:
//!
//! ```text
//! reach        = sessions per 28 days the cited findings concern (or the
//!                model's estimate, capped at the site)
//! lift         = midpoint of the model's lift range
//! confidence   = min(evidence grade of the plays it follows,
//!                    data sufficiency against the power floor),
//!                raised for fixing something broken
//! measurability= 1.0 detectable, 0.8 by proxy or qualitative check, 0.6 not
//! effort       = S/M/L → 1/2/4
//! calibration  = 0.5–1.0: how past predictions in this category and these
//!                plays held up against measured outcomes (`calibration`);
//!                1.0 with no history, never above 1
//! score        = reach × lift × confidence × measurability × calibration
//!                ÷ effort (× 1.25 in the bottleneck bucket)
//! ```
//!
//! Part C's leverage rubric classifies each one needle-moving, worthwhile or
//! minor. Minor tweaks — cosmetic changes, tiny reach, a score far below the
//! leader — are batched into ONE "quick wins" card: one directive, one shared
//! measurement, fewer concurrent changes to confound each other. What has
//! worked on this project (`history`) only ever breaks ties.

use super::calibration::CalibrationSummary;
use super::diagnosis::{Bucket, Diagnosis, MATERIAL_REACH};
use super::playbook::{grade_factor, Playbook};
use super::recommendation::{Impact, QuickWin, Recommendation};
use std::collections::{BTreeSet, HashMap};

/// The most primary actions a review keeps (the quick-wins card is extra).
pub const MAX_PRIMARY: usize = 8;
/// Below this share of the leader's score an action is a minor tweak (§7.3).
pub const MINOR_SHARE_OF_TOP: f64 = 0.2;
/// Score boost for the bucket the diagnosis named as the bottleneck.
pub const BOTTLENECK_BOOST: f64 = 1.25;
/// Lift assumed when the model gave no range: small, as most changes are
/// (Part C.1: median A/B lift is near zero).
const DEFAULT_LIFT: f64 = 0.05;

/// Plays whose counterfactual is "broken" (Part C.2 `removes_blocker`).
const BLOCKER_PLAYS: &[&str] = &[
    "UX-JS-ERRORS-FUNNEL",
    "UX-BROKEN-LINKS",
    "UX-FRUSTRATION-SIGNALS",
    "MEAS-COLLECTION-HEALTH",
    "MEAS-BOT-FILTER",
    "PERF-LCP-TRIAGE",
    "PERF-LCP-IMAGE-PRIORITY",
    "PERF-INP-THIRD-PARTY",
    "CRO-CHECKOUT-GUEST",
    "CRO-CHECKOUT-TOTAL-COST",
    "CRO-FORM-VALIDATION",
];
/// Plays that change the offer or the value itself (Part C.2
/// `changes_offer_or_value`).
const OFFER_PLAYS: &[&str] = &[
    "CRO-OFFER-NOT-PAGE",
    "CRO-TRIAL-MODEL",
    "CRO-SIGNUP-DEFER",
    "CRO-PRICING-TRANSPARENT",
    "RET-TIME-TO-VALUE",
    "RET-ANNUAL-PLAN-OFFER",
];
/// Part C.3: changes the evidence says are usually minor.
const COSMETIC_WORDS: &[&str] = &[
    "button colour",
    "button color",
    "corner radius",
    "rounded corner",
    "meta description",
    "title tag",
    "llms.txt",
    "countdown",
    "font size",
    "font change",
    "cta copy",
    "cta wording",
    "carousel",
    "stock image",
    "keyword meta",
];

pub fn effort_weight(effort: &str) -> f64 {
    match effort {
        "S" => 1.0,
        "L" => 4.0,
        _ => 2.0,
    }
}

/// What the scorer reads.
pub struct RankContext<'a> {
    pub diagnosis: &'a Diagnosis,
    pub playbook: &'a Playbook,
    /// Net helped − hindered per category on this project.
    pub history: &'a HashMap<String, i32>,
    /// Predicted vs measured, across every project. `None` (or an empty
    /// summary) leaves every score as computed.
    pub calibration: Option<&'a CalibrationSummary>,
}

fn is_cosmetic(rec: &Recommendation) -> bool {
    if rec.cosmetic
        || rec
            .playbook_refs
            .iter()
            .any(|p| p.id == "ACQ-META-TWEAKS-DEPRIORITISE")
    {
        return true;
    }
    let text = format!("{} {}", rec.title, rec.change).to_ascii_lowercase();
    COSMETIC_WORDS.iter().any(|w| text.contains(w))
}

fn removes_blocker(rec: &Recommendation) -> bool {
    rec.diagnosis_refs.iter().any(|k| {
        k.starts_with("D-FAIL-")
            || k == "D-GATE-collection"
            || k == "D-GATE-bots"
            || k == "D-CODE-silent"
    }) || rec
        .playbook_refs
        .iter()
        .any(|p| BLOCKER_PLAYS.contains(&p.id.as_str()))
}

/// Score one recommendation in place: fills `impact` and `confidence`.
pub fn score(rec: &mut Recommendation, ctx: &RankContext<'_>) {
    let d = ctx.diagnosis;
    let sessions = d.sessions.max(0) as f64;

    // Reach: the cited findings' own size, never larger than the site.
    let cited_reach = rec
        .diagnosis_refs
        .iter()
        .filter_map(|k| d.finding(k).and_then(|f| f.reach))
        .max()
        .map(|r| r as f64);
    let reach = cited_reach
        .or(rec.impact.reach)
        .unwrap_or(sessions * MATERIAL_REACH)
        .clamp(0.0, sessions.max(1.0));

    let lift = match (rec.impact.lift_low, rec.impact.lift_high) {
        (Some(l), Some(h)) => (l + h) / 2.0,
        (Some(x), None) | (None, Some(x)) => x,
        (None, None) => DEFAULT_LIFT,
    }
    .clamp(0.0, 1.0);

    // Confidence: the best evidence grade among the plays it follows, capped
    // by whether the data can show the effect at all.
    let best_grade = rec
        .playbook_refs
        .iter()
        .filter_map(|p| ctx.playbook.get(&p.id))
        .map(|p| grade_factor(&p.grade_letter))
        .fold(0.2_f64, f64::max);
    let plan = &rec.measurement;
    let sufficiency = match (plan.detectable, plan.mde_rel) {
        (Some(true), _) => 1.0,
        (_, Some(mde)) if mde > 0.0 => (lift / mde).clamp(0.3, 1.0),
        (Some(false), _) => 0.3,
        _ => 0.5,
    };
    let blocker = removes_blocker(rec);
    let mut confidence = best_grade.min(sufficiency);
    if blocker {
        confidence = confidence.max(0.8);
    }
    let measurability = if plan.detectable == Some(true) {
        1.0
    } else if plan.proxy.is_some() || plan.qualitative_check.is_some() {
        0.8
    } else {
        0.6
    };

    // Bounded damping from how past predictions held up: never boosts, never
    // below `calibration::MIN_DAMPING`.
    let plays: Vec<&str> = rec.playbook_refs.iter().map(|p| p.id.as_str()).collect();
    let damping = ctx
        .calibration
        .map(|c| c.damping(&rec.category, &plays))
        .unwrap_or(1.0);
    let mut value =
        reach * lift * confidence * measurability * damping / effort_weight(&rec.effort);
    if rec.bucket.is_some() && rec.bucket == d.bottleneck.bucket {
        value *= BOTTLENECK_BOOST;
    }

    // Part C.2 leverage rubric.
    let mut leverage = Vec::new();
    let mut points = 0;
    if blocker {
        leverage.push("removes_blocker".to_string());
        points += 2;
    }
    let top_leak = d
        .findings
        .iter()
        .filter(|f| f.opportunity.is_some())
        .max_by(|a, b| {
            a.opportunity
                .partial_cmp(&b.opportunity)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|f| f.key.as_str());
    let bottleneck_keys: BTreeSet<&str> = d
        .bottleneck
        .evidence
        .iter()
        .map(String::as_str)
        .filter(|k| !k.starts_with("D-TREND-"))
        .collect();
    if rec
        .diagnosis_refs
        .iter()
        .any(|k| Some(k.as_str()) == top_leak || bottleneck_keys.contains(k.as_str()))
    {
        leverage.push("targets_top_leak".to_string());
        points += 2;
    }
    if rec
        .playbook_refs
        .iter()
        .any(|p| OFFER_PLAYS.contains(&p.id.as_str()))
    {
        leverage.push("changes_offer_or_value".to_string());
        points += 2;
    }
    if rec.bucket == Some(Bucket::Retention)
        && rec.playbook_refs.iter().any(|p| p.id.starts_with("RET-"))
    {
        leverage.push("improves_existing_user_retention".to_string());
        points += 2;
    }
    if sessions > 0.0 && reach >= 0.5 * sessions {
        leverage.push("breadth_majority_of_sessions".to_string());
        points += 1;
    }
    if plan.detectable == Some(true) || best_grade >= 0.7 {
        leverage.push("detectable_or_strong_prior".to_string());
        points += 1;
    }
    let cosmetic = is_cosmetic(rec) && !blocker;
    if cosmetic {
        leverage.push("cosmetic_only".to_string());
        points -= 3;
    }
    let class = if points >= 4 {
        "needle_moving"
    } else if points >= 2 {
        "worthwhile"
    } else {
        "minor"
    };

    rec.impact = Impact {
        reach: Some(reach.round()),
        lift_low: rec.impact.lift_low,
        lift_high: rec.impact.lift_high,
        score: Some((value * 1000.0).round() / 1000.0),
        leverage,
        leverage_score: points,
        class: class.to_string(),
        confidence_factor: Some((confidence * 100.0).round() / 100.0),
        measurability: Some(measurability),
        calibration_damping: (damping < 1.0).then(|| (damping * 100.0).round() / 100.0),
    };
    rec.confidence = if confidence >= 0.7 {
        "high"
    } else if confidence >= 0.4 {
        "medium"
    } else {
        "low"
    }
    .to_string();
}

/// Why an action is a minor tweak, or `None` when it is not one.
fn minor_reason(rec: &Recommendation, top: f64, sessions: f64, d: &Diagnosis) -> Option<String> {
    // Measurement in a measurement bottleneck gates everything else; it is
    // never a tidy-up however small its score.
    if rec.bucket == Some(Bucket::Measurement) && d.bottleneck.bucket == Some(Bucket::Measurement) {
        return None;
    }
    let score = rec.impact.score.unwrap_or(0.0);
    let reach = rec.impact.reach.unwrap_or(0.0);
    if rec.impact.class == "minor" {
        return Some("minor by the leverage rubric".to_string());
    }
    if sessions > 0.0 && reach < MATERIAL_REACH * sessions {
        return Some(format!(
            "reaches under {:.0}% of sessions",
            MATERIAL_REACH * 100.0
        ));
    }
    if top > 0.0 && score < MINOR_SHARE_OF_TOP * top {
        return Some(format!(
            "scores under {:.0}% of the leading action",
            MINOR_SHARE_OF_TOP * 100.0
        ));
    }
    None
}

/// The final order: score, then what has worked here, then reply order.
fn sort(recs: &mut [Recommendation], history: &HashMap<String, i32>) {
    recs.sort_by(|a, b| {
        let sa = a.impact.score.unwrap_or(0.0);
        let sb = b.impact.score.unwrap_or(0.0);
        sb.partial_cmp(&sa)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                // Clamped: single-digit samples cannot bury a category.
                let ha = history.get(&a.category).copied().unwrap_or(0).clamp(-1, 1);
                let hb = history.get(&b.category).copied().unwrap_or(0).clamp(-1, 1);
                hb.cmp(&ha)
            })
            .then_with(|| id_order(&a.id).cmp(&id_order(&b.id)))
    });
}

fn id_order(id: &str) -> usize {
    id.trim_start_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap_or(usize::MAX)
}

/// What ranking did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ranked {
    /// Primary actions, best first, then the quick-wins card when there is one.
    pub actions: Vec<Recommendation>,
    pub batched: usize,
    /// Kept out because more than [`MAX_PRIMARY`] survived.
    pub over_cap: usize,
}

/// Score, batch the minor tweaks, keep every bucket represented, and order.
pub fn rank(mut recs: Vec<Recommendation>, ctx: &RankContext<'_>) -> Ranked {
    for rec in &mut recs {
        score(rec, ctx);
    }
    let d = ctx.diagnosis;
    let sessions = d.sessions.max(0) as f64;
    // The leader is the best action that is not itself a tweak: a cosmetic
    // change with a large reach must not set the bar everything else is
    // measured against.
    let top = recs
        .iter()
        .filter(|r| r.impact.class != "minor")
        .filter_map(|r| r.impact.score)
        .fold(0.0_f64, f64::max);

    let (mut minor, mut primary): (Vec<Recommendation>, Vec<Recommendation>) = recs
        .into_iter()
        .partition(|r| minor_reason(r, top, sessions, d).is_some());
    sort(&mut primary, ctx.history);
    sort(&mut minor, ctx.history);
    // A single minor item is demoted, not bundled: a card of one is not a
    // batch. It goes last, whatever its score.
    let demoted = if minor.len() == 1 {
        let mut only = minor.remove(0);
        only.flags
            .push("A minor tweak: kept, ranked last.".to_string());
        Some(only)
    } else {
        None
    };

    // Cap the primaries, keeping the best action of every bucket.
    let mut over_cap = 0;
    if primary.len() > MAX_PRIMARY {
        let mut keep: Vec<Recommendation> = Vec::new();
        let mut rest: Vec<Recommendation> = Vec::new();
        let mut seen: BTreeSet<&'static str> = BTreeSet::new();
        for rec in primary {
            if seen.insert(rec.bucket_str()) {
                keep.push(rec);
            } else {
                rest.push(rec);
            }
        }
        for rec in rest {
            if keep.len() < MAX_PRIMARY {
                keep.push(rec);
            } else {
                over_cap += 1;
            }
        }
        sort(&mut keep, ctx.history);
        primary = keep;
    }

    if let Some(demoted) = demoted {
        if primary.len() < MAX_PRIMARY {
            primary.push(demoted);
        } else {
            over_cap += 1;
        }
    }
    let batched = minor.len();
    if let Some(card) = quick_wins(minor, ctx) {
        primary.push(card);
    }
    Ranked {
        actions: primary,
        batched,
        over_cap,
    }
}

/// Bundle minor tweaks into one card, or `None` for fewer than two.
pub fn quick_wins(items: Vec<Recommendation>, ctx: &RankContext<'_>) -> Option<Recommendation> {
    if items.len() < 2 {
        return None;
    }
    let lead = items.first()?.clone();
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    for item in &items {
        *counts.entry(item.bucket_str()).or_insert(0) += 1;
    }
    let bucket = items
        .iter()
        .max_by_key(|i| counts.get(i.bucket_str()).copied().unwrap_or(0))
        .and_then(|i| i.bucket);

    let mut refs: Vec<String> = Vec::new();
    let mut plays = Vec::new();
    let mut instrumentation = Vec::new();
    let mut steps = Vec::new();
    let mut prompt = format!(
        "Make these {} small changes in one pass and ship them together, so they are measured \
         as one change. Each is minor on its own; together they tidy the experience without \
         confounding the bigger changes being measured.\n",
        items.len()
    );
    let mut wins = Vec::new();
    for (n, item) in items.iter().enumerate() {
        for k in &item.diagnosis_refs {
            if !refs.contains(k) {
                refs.push(k.clone());
            }
        }
        for p in &item.playbook_refs {
            if !plays
                .iter()
                .any(|q: &super::recommendation::PlaybookRef| q.id == p.id)
            {
                plays.push(p.clone());
            }
        }
        for i in &item.instrumentation {
            if !instrumentation
                .iter()
                .any(|j: &super::recommendation::InstrumentationItem| j.event == i.event)
            {
                instrumentation.push(i.clone());
            }
        }
        steps.push(item.title.clone());
        prompt.push_str(&format!("\n{}. {} — {}\n", n + 1, item.title, item.change));
        if let Some(a) = item
            .artifact
            .as_deref()
            .filter(|_| item.artifact_kind == "prompt")
        {
            prompt.push_str(&format!("   Detail: {}\n", a.trim()));
        }
        wins.push(QuickWin {
            title: item.title.clone(),
            change: item.change.clone(),
            bucket: item.bucket_str().to_string(),
            diagnosis_refs: item.diagnosis_refs.clone(),
            playbook_refs: item.playbook_refs.iter().map(|p| p.id.clone()).collect(),
            score: item.impact.score.unwrap_or(0.0),
        });
    }
    let total: f64 = wins.iter().map(|w| w.score).sum();
    let effort = if items.iter().all(|i| i.effort == "S") {
        "S"
    } else {
        "M"
    };
    let mut measurement = lead.measurement.clone();
    measurement.notes.push(format!(
        "One shared measurement for the {} quick wins, taken from \"{}\".",
        items.len(),
        lead.title
    ));
    let mut card = Recommendation {
        id: "QW".to_string(),
        title: format!("Quick wins: {} small fixes in one pass", items.len()),
        bucket,
        category: lead.category.clone(),
        hypothesis: "Each change is small; shipped together they remove friction without \
                     adding separate experiments to measure."
            .to_string(),
        change: items
            .iter()
            .map(|i| format!("• {}", i.title))
            .collect::<Vec<_>>()
            .join("\n"),
        evidence: items
            .iter()
            .map(|i| i.evidence.as_str())
            .collect::<Vec<_>>()
            .join(" · "),
        why_it_moves: "Minor on their own (Part C): batched so they cost one change and one \
                       measurement, not several."
            .to_string(),
        diagnosis_refs: refs,
        playbook_refs: plays,
        steps,
        artifact_kind: "prompt".to_string(),
        artifact: Some(prompt),
        effort: effort.to_string(),
        confidence: String::new(),
        impact: Impact {
            reach: items.iter().filter_map(|i| i.impact.reach).reduce(f64::max),
            ..Default::default()
        },
        measurement,
        instrumentation,
        measurement_only: false,
        cosmetic: false,
        flags: Vec::new(),
        council: None,
        quick_wins: wins,
    };
    score(&mut card, ctx);
    card.impact.score = Some((total * 1000.0).round() / 1000.0);
    card.impact.class = "minor".to_string();
    Some(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::growth::playbook::playbook;
    use crate::growth::recommendation::tests::fixture;
    use crate::growth::recommendation::{MeasurementPlan, PlaybookRef, Recommendation};

    fn rec(id: &str, bucket: Bucket, refs: &[&str], plays: &[&str]) -> Recommendation {
        Recommendation {
            id: id.into(),
            title: format!("action {id}"),
            bucket: Some(bucket),
            category: match bucket {
                Bucket::Traffic => "acquisition",
                Bucket::Conversion => "conversion",
                Bucket::Retention => "retention",
                Bucket::Measurement => "measurement",
            }
            .into(),
            change: format!("change {id}"),
            evidence: format!("evidence {id}"),
            diagnosis_refs: refs.iter().map(|s| s.to_string()).collect(),
            playbook_refs: plays
                .iter()
                .map(|p| PlaybookRef {
                    id: p.to_string(),
                    ..Default::default()
                })
                .collect(),
            artifact_kind: "prompt".into(),
            artifact: Some(format!("do {id}")),
            effort: "S".into(),
            impact: Impact {
                lift_low: Some(0.1),
                lift_high: Some(0.2),
                ..Default::default()
            },
            measurement: MeasurementPlan {
                metric: "bounce_rate".into(),
                dir: Some("down".into()),
                detectable: Some(true),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn ctx<'a>(d: &'a Diagnosis, history: &'a HashMap<String, i32>) -> RankContext<'a> {
        RankContext {
            calibration: None,
            diagnosis: d,
            playbook: playbook(),
            history,
        }
    }

    /// The model's labels are not the score: reach comes from the cited
    /// findings, confidence from the plays' grades.
    #[test]
    fn score_is_computed_server_side_not_taken_from_the_model() {
        let d = fixture();
        let history = HashMap::new();
        let mut wide = rec(
            "A1",
            Bucket::Conversion,
            &["D-ENTRY-1"],
            &["UX-FIRST-SCREEN"],
        );
        // The model claims a huge reach; the finding says 600.
        wide.impact.reach = Some(99_999.0);
        wide.confidence = "high".into();
        score(&mut wide, &ctx(&d, &history));
        assert_eq!(wide.impact.reach, Some(600.0));
        // UX-FIRST-SCREEN is grade B: 0.7. Detectable: ×1. S: ÷1. Bottleneck: ×1.25.
        let expected = 600.0 * 0.15 * 0.7 * 1.0 * BOTTLENECK_BOOST;
        assert!(
            (wide.impact.score.unwrap() - expected).abs() < 0.01,
            "{:?}",
            wide.impact
        );
        assert_eq!(wide.confidence, "high");

        let mut weak = rec(
            "A2",
            Bucket::Traffic,
            &["D-TREND-sessions"],
            &["QUAL-PMF-SURVEY"],
        );
        weak.measurement.detectable = Some(false);
        weak.measurement.mde_rel = Some(1.5);
        score(&mut weak, &ctx(&d, &history));
        assert_eq!(
            weak.confidence, "low",
            "grade D, undetectable: {:?}",
            weak.impact
        );
        assert_eq!(weak.impact.measurability, Some(0.6));
    }

    #[test]
    fn fixing_something_broken_and_targeting_the_top_leak_is_needle_moving() {
        let d = fixture();
        let history = HashMap::new();
        let mut fix = rec(
            "A1",
            Bucket::Conversion,
            &["D-FUNNEL-signup-2"],
            &["CRO-FORM-VALIDATION"],
        );
        score(&mut fix, &ctx(&d, &history));
        assert!(fix.impact.leverage.contains(&"removes_blocker".to_string()));
        assert!(fix
            .impact
            .leverage
            .contains(&"targets_top_leak".to_string()));
        assert_eq!(fix.impact.class, "needle_moving", "{:?}", fix.impact);
        assert_eq!(fix.confidence, "high", "the fix-broken prior");

        let mut tweak = rec(
            "A2",
            Bucket::Traffic,
            &["D-TREND-sessions"],
            &["ACQ-META-TWEAKS-DEPRIORITISE"],
        );
        tweak.title = "Rewrite the meta description on the home page".into();
        score(&mut tweak, &ctx(&d, &history));
        assert!(tweak.impact.leverage.contains(&"cosmetic_only".to_string()));
        assert_eq!(tweak.impact.class, "minor");
    }

    #[test]
    fn minor_tweaks_are_batched_into_one_quick_wins_card() {
        let d = fixture();
        let history = HashMap::new();
        let big = rec(
            "A1",
            Bucket::Conversion,
            &["D-FUNNEL-signup-2"],
            &["CRO-FORM-VALIDATION"],
        );
        let mut a = rec(
            "A2",
            Bucket::Traffic,
            &["D-TREND-sessions"],
            &["ACQ-META-TWEAKS-DEPRIORITISE"],
        );
        a.cosmetic = true;
        let mut b = rec(
            "A3",
            Bucket::Conversion,
            &["D-ENTRY-1"],
            &["UX-FIRST-SCREEN"],
        );
        b.title = "Change the CTA button color".into();
        let mut c = rec(
            "A4",
            Bucket::Retention,
            &["D-GATE-identity"],
            &["RET-RIGHT-ENGAGEMENT-METRIC"],
        );
        c.measurement.detectable = Some(false);
        c.measurement.mde_rel = None;
        c.impact.lift_low = Some(0.01);
        c.impact.lift_high = Some(0.01);
        c.instrumentation = vec![crate::growth::recommendation::InstrumentationItem {
            event: "core_action".into(),
            ..Default::default()
        }];
        let ranked = rank(vec![a, big, b, c], &ctx(&d, &history));
        assert_eq!(ranked.batched, 3);
        let titles: Vec<&str> = ranked.actions.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles.len(), 2, "{titles:?}");
        assert_eq!(titles[0], "action A1");
        let card = &ranked.actions[1];
        assert_eq!(card.id, "QW");
        assert!(card.title.starts_with("Quick wins: 3"), "{}", card.title);
        assert_eq!(card.quick_wins.len(), 3);
        assert_eq!(card.impact.class, "minor");
        assert_eq!(card.artifact_kind, "prompt");
        let prompt = card.artifact.as_deref().unwrap();
        assert!(prompt.contains("Change the CTA button color"), "{prompt}");
        assert!(card
            .instrumentation
            .iter()
            .any(|i| i.event == "core_action"));
        assert!(card
            .measurement
            .notes
            .iter()
            .any(|n| n.contains("shared measurement")));
    }

    #[test]
    fn a_single_minor_tweak_is_demoted_not_bundled() {
        let d = fixture();
        let history = HashMap::new();
        let big = rec(
            "A1",
            Bucket::Conversion,
            &["D-FUNNEL-signup-2"],
            &["CRO-FORM-VALIDATION"],
        );
        let mut tweak = rec(
            "A2",
            Bucket::Traffic,
            &["D-TREND-sessions"],
            &["ACQ-META-TWEAKS-DEPRIORITISE"],
        );
        tweak.cosmetic = true;
        let ranked = rank(vec![tweak, big], &ctx(&d, &history));
        assert_eq!(ranked.batched, 0);
        assert_eq!(ranked.actions.len(), 2);
        assert_eq!(ranked.actions[1].id, "A2", "ranked last");
        assert!(ranked.actions[1].flags.iter().any(|f| f.contains("minor")));
    }

    /// `rank_with_history` survives as the tie-break: what worked here
    /// reorders two equal scores and nothing else.
    #[test]
    fn what_worked_here_breaks_a_tie_and_only_a_tie() {
        let d = fixture();
        let history = HashMap::from([
            ("retention".to_string(), 3),
            ("acquisition".to_string(), -1),
        ]);
        let a = rec(
            "A1",
            Bucket::Traffic,
            &["D-TREND-sessions"],
            &["ACQ-INDEXATION-FIX"],
        );
        let mut b = a.clone();
        b.id = "A2".into();
        b.category = "retention".into();
        let ranked = rank(vec![a.clone(), b], &ctx(&d, &history));
        assert_eq!(
            ranked.actions[0].id, "A2",
            "equal scores: the category that worked wins"
        );

        let mut stronger = a;
        stronger.id = "A3".into();
        stronger.effort = "S".into();
        let mut weaker = stronger.clone();
        weaker.id = "A4".into();
        weaker.category = "retention".into();
        weaker.effort = "L".into();
        let ranked = rank(vec![weaker, stronger], &ctx(&d, &history));
        assert_eq!(
            ranked.actions[0].id, "A3",
            "history never outranks a better score"
        );
    }

    #[test]
    fn the_cap_keeps_every_bucket_represented() {
        let d = fixture();
        let history = HashMap::new();
        let mut recs: Vec<Recommendation> = (1..=10)
            .map(|i| {
                rec(
                    &format!("A{i}"),
                    Bucket::Conversion,
                    &["D-FUNNEL-signup-2"],
                    &["CRO-FORM-VALIDATION"],
                )
            })
            .collect();
        let mut gate = rec(
            "A11",
            Bucket::Measurement,
            &["D-GATE-identity"],
            &["MEAS-IDENTITY-FOR-RETENTION"],
        );
        // Small, but not a tweak: it scores within reach of the leaders.
        gate.impact.lift_low = Some(0.01);
        gate.impact.lift_high = Some(0.01);
        recs.push(gate);
        let ranked = rank(recs, &ctx(&d, &history));
        assert_eq!(ranked.actions.len(), MAX_PRIMARY);
        assert!(ranked
            .actions
            .iter()
            .any(|r| r.bucket == Some(Bucket::Measurement)));
        assert_eq!(ranked.over_cap, 3);
    }

    /// Past predictions that over-promised damp a new action's score, within
    /// the documented bound, and the card says by how much.
    #[test]
    fn calibration_damps_a_category_that_over_promised_and_never_boosts() {
        use crate::growth::calibration::{
            summarize, ActionCalibration, CalibrationSample, MIN_DAMPING,
        };
        let d = fixture();
        let history = HashMap::new();
        let base = rec(
            "A1",
            Bucket::Conversion,
            &["D-ENTRY-1"],
            &["CRO-FORM-VALIDATION"],
        );
        let plain = {
            let mut r = base.clone();
            score(&mut r, &ctx(&d, &history));
            r
        };
        let miss = |observed: f64| CalibrationSample {
            category: Some("conversion".into()),
            plays: vec!["CRO-FORM-VALIDATION".into()],
            calibration: ActionCalibration {
                predicted_low: Some(0.1),
                predicted_high: Some(0.3),
                predicted_mid: 0.2,
                confidence: None,
                observed,
                error: observed - 0.2,
                within_range: false,
                verdict: "no_effect".into(),
                window_days: 28,
                judged_at: "2026-09-10".into(),
            },
        };
        let summary = summarize(&[miss(0.0), miss(0.0), miss(-0.05), miss(0.01)]);
        let mut damped = base.clone();
        score(
            &mut damped,
            &RankContext {
                calibration: Some(&summary),
                ..ctx(&d, &history)
            },
        );
        let factor = damped.impact.calibration_damping.unwrap();
        assert!((MIN_DAMPING..1.0).contains(&factor), "{factor}");
        let ratio = damped.impact.score.unwrap() / plain.impact.score.unwrap();
        assert!((ratio - factor).abs() < 0.01, "{ratio} vs {factor}");

        // A category whose predictions delivered is left exactly alone.
        let delivered = summarize(&[CalibrationSample {
            calibration: ActionCalibration {
                observed: 0.5,
                ..miss(0.0).calibration
            },
            ..miss(0.0)
        }]);
        let mut kept = base;
        score(
            &mut kept,
            &RankContext {
                calibration: Some(&delivered),
                ..ctx(&d, &history)
            },
        );
        assert_eq!(kept.impact.score, plain.impact.score);
        assert!(kept.impact.calibration_damping.is_none());
    }
}
