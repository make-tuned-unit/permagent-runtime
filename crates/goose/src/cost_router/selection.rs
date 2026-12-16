//! One ranking for the automatic role map and first goal dispatch. Cost
//! observations compete only within a single, complete evaluation cohort.
use super::assess::ProviderUsageBalance;
use super::capability_directory::{
    evidence_excludes_role, CapabilityCard, CapabilityDirectory, CardSource, PLANNER_STRENGTH_BAND,
};
use super::derived::Provenance;
use super::knowledge::{lookup_with_confidence, LookupConfidence};
use super::recommend::{
    WorkflowRole, EDIT_RELIABILITY_BAND, REVIEW_DIVERSITY_MAX_STRENGTH_GAP, REVIEW_STRENGTH_BAND,
};
use super::role_map::RoleModel;

#[derive(Clone, Debug)]
pub(super) struct Decision {
    pub basis: &'static str,
    pub comparisons: usize,
    pub evidence_exclusions: usize,
    pub cost_per_solved: Option<f64>,
    pub reference_usd: f64,
    pub cohort: Option<String>,
    pub solved: Option<usize>,
    pub attempted: Option<usize>,
}

fn strength(card: &CapabilityCard, role: WorkflowRole) -> f64 {
    match role {
        WorkflowRole::Review | WorkflowRole::Orchestrate => card.strengths.orchestration,
        _ => card.strengths.edit_format,
    }
}

// Same workload as the goal dispatch cost audit. This is only a ranking
// proxy. Reservation and settlement always use the actual call and caps.
fn reference(card: &CapabilityCard) -> f64 {
    if card.is_local {
        0.0
    } else {
        (8_000.0 * card.input_usd_per_mtok + 1_000.0 * card.output_usd_per_mtok) / 1_000_000.0
    }
}

/// Express the dispatch reference workload as a rate for planner receipts.
/// A straight sum of input and output rates assumes equal token counts.
pub(super) fn reference_rate(card: &CapabilityCard) -> f64 {
    reference(card) * 1_000_000.0 / 9_000.0
}

fn floor_met(card: &CapabilityCard, role: WorkflowRole) -> bool {
    let floor = role.capability_floor();
    card.source == CardSource::KnowledgeBase
        && card.strengths.orchestration >= floor.orchestration_min
        && card.strengths.edit_format >= floor.edit_format_reliability_min
}

fn confidence(card: &CapabilityCard) -> LookupConfidence {
    lookup_with_confidence(&card.provider, &card.model).map_or(LookupConfidence::Exact, |(_, c)| c)
}

fn identity_rank(card: &CapabilityCard) -> u8 {
    match confidence(card) {
        LookupConfidence::Exact => 0,
        LookupConfidence::Alias => 1,
        LookupConfidence::FamilyEstimate => 2,
    }
}

/// Compare dollars per solve only across complete evaluations of the same
/// workload. Both planner dispatch and worker ranking use this gate.
pub(super) fn matched_samples<'a>(
    candidates: &[&'a CapabilityCard],
    role: WorkflowRole,
) -> Option<&'a permagent_eval::graduate::SolveCostSample> {
    let first = candidates
        .first()?
        .role(role)
        .and_then(|e| e.solve_cost_sample());
    first.filter(|sample| {
        candidates.len() > 1
            && candidates.iter().all(|c| {
                c.role(role)
                    .and_then(|e| e.solve_cost_sample())
                    .is_some_and(|s| {
                        s.cohort_sha256 == sample.cohort_sha256
                            && s.attempted == sample.attempted
                            && (s.total_cost_usd > 0.0 || reference(c) == 0.0)
                    })
            })
    })
}

pub(super) fn choose<'a>(
    directory: &'a CapabilityDirectory,
    role: WorkflowRole,
    balance: &ProviderUsageBalance,
    editor_family: Option<&str>,
) -> Option<(&'a CapabilityCard, Provenance, Decision)> {
    use WorkflowRole::*;
    let mut evidence_exclusions = 0;
    let mut candidates = Vec::new();
    for card in &directory.cards {
        if balance.excluded_providers.contains(&card.provider)
            || (role == Local && !card.is_local)
            || ![
                card.input_usd_per_mtok,
                card.output_usd_per_mtok,
                reference(card),
            ]
            .iter()
            .all(|n| n.is_finite() && *n >= 0.0)
            || ![card.strengths.edit_format, card.strengths.orchestration]
                .iter()
                .all(|n| (0.0..=1.0).contains(n))
        {
            continue;
        }
        if evidence_excludes_role(card, role) {
            evidence_exclusions += 1;
            continue;
        }
        if floor_met(card, role) || card.role(role).is_some_and(|e| e.graduated()) {
            candidates.push(card);
        }
    }
    // Keep the role's original quality contract. Graduates without a KB
    // strength can fill a gap, but don't guess a score to displace a known
    // editor or reviewer. Locality is never waived by a graduation.
    if role != Orchestrate && candidates.iter().any(|c| floor_met(c, role)) {
        candidates.retain(|c| floor_met(c, role));
    }
    let strongest =
        |pool: &[&CapabilityCard]| pool.iter().map(|c| strength(c, role)).reduce(f64::max);
    if role == Review {
        let diversity_floor = strongest(&candidates)? - REVIEW_DIVERSITY_MAX_STRENGTH_GAP;
        let diverse = |c: &&CapabilityCard| {
            Some(c.family.as_str()) != editor_family && strength(c, role) >= diversity_floor
        };
        if candidates.iter().any(diverse) {
            candidates.retain(diverse);
        }
    }
    let band = match role {
        Edit => EDIT_RELIABILITY_BAND,
        Review => REVIEW_STRENGTH_BAND,
        Orchestrate => PLANNER_STRENGTH_BAND,
        Local => 0.0,
        Mechanical => f64::INFINITY,
    };
    let minimum = strongest(&candidates)? - band;
    candidates.retain(|c| strength(c, role) + 1e-9 >= minimum);

    // Never turn a zero-marginal-cost route into a metered one. Never mix
    // benchmark dollars and a token estimate on a single comparison axis.
    if candidates.iter().any(|c| reference(c) == 0.0) {
        candidates.retain(|c| reference(c) == 0.0);
    }
    let cohort = matched_samples(&candidates, role);
    let cost = |c: &CapabilityCard| {
        if cohort.is_some() {
            let s = c
                .role(role)
                .and_then(|e| e.solve_cost_sample())
                .expect("matched cohort");
            s.total_cost_usd / s.solved as f64
        } else {
            reference(c)
        }
    };
    let spend = |c: &CapabilityCard| {
        balance
            .recent_spend_usd
            .get(&c.provider)
            .copied()
            .filter(|x| x.is_finite() && *x >= 0.0)
            .unwrap_or_default()
    };
    // Balance usage as a tie-break only. Deliberately paying up to 50%
    // extra to move spend to another provider defeats cost minimization.
    let pick = *candidates.iter().min_by(|a, b| {
        cost(a)
            .total_cmp(&cost(b))
            .then_with(|| strength(b, role).total_cmp(&strength(a, role)))
            .then_with(|| {
                b.strengths
                    .orchestration
                    .total_cmp(&a.strengths.orchestration)
            })
            .then_with(|| spend(a).total_cmp(&spend(b)))
            .then_with(|| identity_rank(a).cmp(&identity_rank(b)))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.model.cmp(&b.model))
    })?;
    let floor_met = floor_met(pick, role);
    let sample = cohort.and_then(|_| pick.role(role)?.solve_cost_sample());
    let basis = if sample.is_some() {
        "measured_cost_per_solved"
    } else if !floor_met {
        "graduated_fallback"
    } else if candidates.iter().any(|other| {
        cost(other) == cost(pick)
            && strength(other, role) == strength(pick, role)
            && other.strengths.orchestration == pick.strengths.orchestration
            && spend(other) > spend(pick)
    }) {
        "usage_balance"
    } else {
        "quality_band"
    };
    Some((
        pick,
        Provenance {
            floor_met,
            confidence: confidence(pick),
            cost_hint: pick.blended_cost_per_mtok(),
        },
        Decision {
            basis,
            comparisons: candidates.len(),
            evidence_exclusions,
            cost_per_solved: sample.map(|_| cost(pick)),
            reference_usd: reference(pick),
            cohort: sample.map(|s| s.cohort_sha256.clone()),
            solved: sample.map(|s| s.solved),
            attempted: sample.map(|s| s.attempted),
        },
    ))
}

pub(super) fn route(card: &CapabilityCard) -> RoleModel {
    RoleModel {
        provider: card.provider.clone(),
        model: card.model.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        capability_directory::RoleEvidence,
        derived::{derive_role_map_from_directory, model_routing_receipt, RoleSource},
        recommend::AvailableModel,
    };
    use super::*;
    use WorkflowRole::*;

    fn pair() -> (Vec<AvailableModel>, CapabilityDirectory) {
        let available = vec![
            AvailableModel::new("openai", "gpt-5.6"),
            AvailableModel::new("anthropic", "claude-opus-4-8"),
        ];
        let mut roster = CapabilityDirectory::build_with_persisted(&available, None);
        assert_eq!(roster.cards.len(), 2);
        for (i, c) in roster.cards.iter_mut().enumerate() {
            c.strengths.edit_format = 0.99;
            c.strengths.orchestration = 0.88;
            c.input_usd_per_mtok = 1.0 + i as f64;
            c.output_usd_per_mtok = 9.0 - 3.0 * i as f64;
        }
        (available, roster)
    }

    fn sample(hash: &str, solved: usize, total: f64) -> RoleEvidence {
        serde_json::from_value(serde_json::json!({
            "graduated": true, "smoke_passed": true,
            "micro_suite_pass_pct": solved as f64 / 30.0,
            "evidence_run_ids": ["a","b","c"],
            "snapshot_date": chrono::Utc::now().date_naive(),
            "solve_cost_sample": {
                "cohort_sha256":hash.repeat(64), "attempted":30, "solved":solved, "total_cost_usd":total
            }
        })).unwrap()
    }

    #[test]
    fn input_heavy_price_wins_despite_lower_blended_price_and_spend_elsewhere() {
        let (_, mut roster) = pair();
        let mut balance = ProviderUsageBalance::default();
        balance.recent_spend_usd.insert("anthropic".into(), 500.0);
        for _ in 0..2 {
            let (pick, _, d) = choose(&roster, Edit, &balance, None).unwrap();
            assert_eq!(pick.provider, "anthropic");
            assert_eq!(d.reference_usd, 0.017);
            assert_eq!(d.comparisons, 2);
            assert_eq!(
                choose(&roster, Orchestrate, &balance, None)
                    .unwrap()
                    .0
                    .provider,
                "anthropic"
            );
            roster.cards.reverse();
        }
        roster.cards[1].input_usd_per_mtok = 1.0;
        roster.cards[1].output_usd_per_mtok = 9.0;
        let (pick, _, d) = choose(&roster, Edit, &balance, None).unwrap();
        assert_eq!(pick.provider, "openai");
        assert_eq!(d.basis, "usage_balance");
    }

    #[test]
    fn live_planning_and_fallback_use_matched_costs_within_the_quality_band() {
        use super::super::capability_directory::{
            resolve_planner_fallback, resolve_planner_for_complexity, PlannerGate, PlannerReason,
        };
        use super::super::planner_complexity::PlanningComplexity::{Complex, Routine};
        let (_, mut roster) = pair();
        let first = route(&roster.cards[0]);
        let second = route(&roster.cards[1]);
        let gate = PlannerGate {
            complexity: Routine,
            coordinator: Some(second.clone()),
            spend_capped: false,
        };
        let pick = |roster: &CapabilityDirectory| {
            resolve_planner_for_complexity(None, None, roster, &gate)
        };
        // Second has the lower reference price ($0.014 vs $0.017) and
        // the higher measured cost.
        roster.cards[1].input_usd_per_mtok = 1.0;
        roster.cards[0]
            .roles
            .insert("orchestrate".into(), sample("a", 24, 2.4));
        roster.cards[1]
            .roles
            .insert("orchestrate".into(), sample("a", 30, 3.0001));
        let (chosen, why) = pick(&roster);
        assert_eq!(chosen.as_ref(), Some(&first));
        assert!(matches!(
            why,
            PlannerReason::MeasuredCostPerSolved {
                solved: 24,
                attempted: 30,
                ..
            }
        ));
        assert_eq!(roster.planner().unwrap().0, first);
        assert_eq!(
            resolve_planner_for_complexity(None, Some(second.clone()), &roster, &gate).0,
            Some(second.clone())
        );
        assert_eq!(
            resolve_planner_fallback(&roster, &gate, std::slice::from_ref(&second)).0,
            Some(first.clone())
        );
        // A paid planner outside the expert band can still plan routine tasks.
        roster.cards[1].strengths.orchestration = 0.99;
        let complex = PlannerGate {
            complexity: Complex,
            ..gate.clone()
        };
        assert_eq!(
            resolve_planner_for_complexity(None, None, &roster, &complex).0,
            Some(second.clone())
        );
        assert_eq!(pick(&roster).0, Some(first));
        // The coordinator keeps its warm prefix on a genuine decimal tie.
        roster.cards[1]
            .roles
            .insert("orchestrate".into(), sample("a", 30, 3.0));
        assert!(matches!(
            pick(&roster),
            (
                None,
                PlannerReason::MeasuredCostPerSolved {
                    coordinator: true,
                    ..
                }
            )
        ));
        roster.cards[1]
            .roles
            .insert("orchestrate".into(), sample("b", 30, 6.0));
        assert!(matches!(
            pick(&roster),
            (None, PlannerReason::RoutineCoordinator { .. })
        ));
        roster.cards[1]
            .roles
            .insert("orchestrate".into(), sample("a", 30, 6.0));
        roster.cards[1].is_local = true;
        assert!(matches!(
            pick(&roster),
            (None, PlannerReason::RoutineCoordinator { .. })
        ));
    }

    #[test]
    fn matched_cost_includes_failures_and_receipt_changes_with_circuit() {
        let (available, mut roster) = pair();
        roster.cards[0]
            .roles
            .insert("edit".into(), sample("a", 24, 2.4));
        roster.cards[1]
            .roles
            .insert("edit".into(), sample("a", 30, 2.7));
        let mut map = derive_role_map_from_directory(&available, &roster);
        let winner = map.get(Edit).unwrap().0.clone();
        assert_eq!(winner.provider, "openai");
        let preview = map.recommendation(&available);
        assert!(preview.recommendations.iter().any(|r| r.role == Edit
            && r.provider == winner.provider
            && r.reason.contains("$0.0900")));
        let receipt = model_routing_receipt(
            Some(Edit),
            Some(&(winner.clone(), RoleSource::Derived)),
            &map,
        );
        assert_eq!(receipt["selection_basis"], "measured_cost_per_solved");
        assert_eq!(receipt["cohort_sha256"], "a".repeat(64));
        assert!((receipt["cost_per_solved_usd"].as_f64().unwrap() - 0.09).abs() < 1e-9);
        let mut balance = ProviderUsageBalance::default();
        balance.excluded_providers.insert("openai".into());
        let next = map.select(Edit, &balance).unwrap();
        assert_eq!(next.provider, "anthropic");
        let receipt = model_routing_receipt(Some(Edit), Some(&(next, RoleSource::Derived)), &map);
        assert!(receipt["cost_per_solved_usd"].is_null());
        assert_eq!(receipt["comparison_count"], 1);
        let pinned =
            model_routing_receipt(Some(Edit), Some(&(winner, RoleSource::Configured)), &map);
        assert_eq!(pinned["source"], "configured");
        assert!(pinned.get("selection_basis").is_none());
        balance.excluded_providers.insert("anthropic".into());
        assert!(map.select(Edit, &balance).is_none());
    }

    #[test]
    fn partial_unpriced_or_mismatched_samples_cannot_beat_a_cheaper_route() {
        let (_, mut roster) = pair();
        roster.cards[0]
            .roles
            .insert("edit".into(), sample("a", 24, 2.4));
        for invalid in [
            RoleEvidence::default(),
            sample("b", 30, 0.1),
            sample("a", 30, 0.0),
            sample("a", 30, -3.0),
        ] {
            roster.cards[1].roles.insert("edit".into(), invalid);
            let (pick, _, d) = choose(&roster, Edit, &Default::default(), None).unwrap();
            assert_eq!(pick.provider, "anthropic");
            assert!(d.cost_per_solved.is_none());
        }
        roster.cards[0].input_usd_per_mtok = f64::NAN;
        assert_eq!(
            choose(&roster, Edit, &Default::default(), None)
                .unwrap()
                .0
                .provider,
            "openai"
        );
    }

    #[test]
    fn cost_cannot_bypass_edit_quality_or_locality() {
        let (_, mut roster) = pair();
        roster.cards[0].strengths.edit_format = 0.97;
        roster.cards[0].input_usd_per_mtok = 0.0;
        roster.cards[0].output_usd_per_mtok = 0.0;
        roster.cards[0]
            .roles
            .insert("local".into(), sample("a", 30, 0.0));
        assert!(choose(&roster, Local, &Default::default(), None).is_none());
        assert_eq!(
            choose(&roster, Edit, &Default::default(), None)
                .unwrap()
                .0
                .provider,
            "openai"
        );
        assert_eq!(
            choose(&roster, Mechanical, &Default::default(), None)
                .unwrap()
                .0
                .provider,
            "anthropic"
        );
        assert_eq!(
            choose(
                &roster,
                Review,
                &Default::default(),
                Some(&roster.cards[0].family)
            )
            .unwrap()
            .0
            .provider,
            "openai"
        );
    }

    #[test]
    fn role_failure_excludes_only_that_tag_and_keeps_a_working_sibling() {
        let available = vec![
            AvailableModel::new("ollama", "qwen3-coder"),
            AvailableModel::new("ollama", "qwen3-coder:30b"),
        ];
        let mut roster = CapabilityDirectory::build_with_persisted(&available, None);
        roster.cards[0].roles.insert(
            "mechanical".into(),
            RoleEvidence::new(
                false,
                true,
                Some(0.4),
                None,
                vec![],
                None,
                None,
                None,
                chrono::Utc::now().date_naive(),
            )
            .unwrap(),
        );
        let map = derive_role_map_from_directory(&available, &roster);
        let chosen = map.get(Mechanical).unwrap().0;
        assert_eq!(chosen.model, "qwen3-coder:30b");
        assert_eq!(map.get(Local).unwrap().0.model, "qwen3-coder");
        assert!(map
            .recommendation(&available)
            .recommendations
            .iter()
            .any(|r| r.role == Mechanical && r.model == chosen.model));
        let receipt = model_routing_receipt(
            Some(Mechanical),
            Some(&(chosen.clone(), RoleSource::Derived)),
            &map,
        );
        assert_eq!(receipt["evidence_exclusions"], 1);
    }
}
