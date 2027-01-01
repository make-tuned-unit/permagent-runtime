//! Empirical-Bayes Expected-Cost-to-Pass (ECP) per-DAG-node model router.
//!
//! Static token-price routing picks models by nominal `8k*in + 1k*out` rate
//! inside a fixed quality band, and only uses measured `$/solve` when *every*
//! finalist shares an identical offline `cohort_sha256` (`selection::matched_samples`).
//! That misses two realities of real DAG execution:
//!
//! 1. **Partial evidence is still information.** When Model A has 30 real
//!    outcomes on a workload and Model B has only a KB prior, throwing away
//!    Model A's outcomes throws away the strongest signal we have.
//! 2. **Cheap failure + escalation is a two-stage bet.** Trying a `$0` local
//!    model (e.g. `qwen4-35b-a3b`) or cheap cloud model (`deepseek-reasoner`,
//!    `claude-haiku-5-5`) with pass probability `p` and strong escalation
//!    fallback cost `C_esc` has expected total spend:
//!    ```text
//!    E[cost] = C_primary + (1 - p) * C_esc + latency_penalty
//!    E[pass] = p + (1 - p) * p_esc
//!    ECP     = E[cost] / E[pass]
//!    ```
//!    When `p` is high (e.g. 0.70 on a routine node with unit tests), trying
//!    local first saves ~70% of cloud spend while achieving `1 - 0.30*0.10 = 97%`
//!    combined quality. When `p` is low (e.g. 0.15 on a complex cross-language
//!    refactor, or a regressing model with 0/5 recent outcomes), the expected
//!    escalation + retry/latency cost makes starting on a stronger model BOTH
//!    higher-quality and cheaper!
//!
//! This module is pure (zero IO/DB) so every DAG-node routing policy decision
//! is deterministic, auditable via [`EcpRouteReceipt`], and unit-tested.

use serde::{Deserialize, Serialize};

use super::assess::ProviderUsageBalance;
use super::capability_directory::{evidence_excludes_role, CapabilityCard};
use super::recommend::WorkflowRole;
use super::role_map::RoleModel;

/// Structural difficulty bucket of one DAG node — derived from repo/graph facts
/// (file count, cross-language boundary, testability, risk), never from prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeDifficulty {
    /// Single-file mechanical edit, rename, or typo fix with clear check.
    Trivial,
    /// Localized bug fix or feature in 1-2 files within one language.
    Routine,
    /// Multi-file change or subtle logic fix needing careful verification.
    Standard,
    /// Cross-language, architectural, or wide fan-out refactor (>= 3 files).
    Complex,
    /// Security, auth, schema migration, or irreversible external-effect node.
    HighRisk,
}

impl NodeDifficulty {
    /// Difficulty scaling factor applied to a model's baseline KB strength
    /// prior `s` via `s^gamma` so harder nodes separate strong models from
    /// weaker local models smoothly (always monotonic in `s`).
    pub fn prior_exponent(self) -> f64 {
        match self {
            NodeDifficulty::Trivial => 0.55,
            NodeDifficulty::Routine => 0.85,
            NodeDifficulty::Standard => 1.15,
            NodeDifficulty::Complex => 1.85,
            NodeDifficulty::HighRisk => 2.40,
        }
    }

    /// Default minimum combined pass probability required for this difficulty.
    pub fn default_min_pass_prob(self) -> f64 {
        match self {
            NodeDifficulty::Trivial => 0.70,
            NodeDifficulty::Routine => 0.80,
            NodeDifficulty::Standard => 0.85,
            NodeDifficulty::Complex => 0.88,
            NodeDifficulty::HighRisk => 0.92,
        }
    }

    /// Whether quality filtering should enforce the conservative lower
    /// confidence bound (`p_lcb`) rather than posterior mean (`p_hat`).
    pub fn requires_conservative_bound(self) -> bool {
        matches!(self, NodeDifficulty::Complex | NodeDifficulty::HighRisk)
    }
}

/// Structural profile of one DAG node entering the model router.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeProfile {
    pub role: WorkflowRole,
    pub difficulty: NodeDifficulty,
    /// Whether deterministic executable checks (tests/typecheck/lint) can
    /// catch a bad first attempt cleanly before escalation.
    pub has_executable_checks: bool,
    /// Optional wall-clock budget (seconds). Candidates whose expected attempt
    /// wall time exceeds this pay a soft latency penalty (or are disqualified
    /// when strictly above 2x budget).
    pub latency_budget_secs: Option<f64>,
    /// Minimum acceptable combined pass probability (overrides difficulty
    /// default when `Some`).
    pub min_combined_pass_prob: Option<f64>,
    /// Optional USD cost per minute of wall-clock latency when trading off
    /// slow free local models against fast cheap cloud models. `0.0` = pure
    /// dollar minimization.
    pub latency_cost_usd_per_min: f64,
    /// Allow a two-stage attempt (cheap/local primary -> strong escalation
    /// fallback). Disabled automatically when `has_executable_checks` is false
    /// on `HighRisk` nodes so unverified silent bugs cannot slip past.
    pub allow_two_stage_escalation: bool,
}

impl NodeProfile {
    pub fn for_node(role: WorkflowRole, difficulty: NodeDifficulty) -> Self {
        Self {
            role,
            difficulty,
            has_executable_checks: true,
            latency_budget_secs: None,
            min_combined_pass_prob: None,
            latency_cost_usd_per_min: 0.0,
            allow_two_stage_escalation: true,
        }
    }

    pub fn required_pass_prob(&self) -> f64 {
        self.min_combined_pass_prob
            .unwrap_or_else(|| self.difficulty.default_min_pass_prob())
            .clamp(0.0, 0.999)
    }

    pub fn two_stage_allowed(&self) -> bool {
        self.allow_two_stage_escalation
            && (self.has_executable_checks || self.difficulty != NodeDifficulty::HighRisk)
    }
}

/// One historical outcome observed on a live or eval DAG node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeOutcomeObservation {
    pub provider: String,
    pub model: String,
    pub role: WorkflowRole,
    pub difficulty: NodeDifficulty,
    pub passed: bool,
    pub cost_usd: f64,
    pub wall_secs: f64,
    pub loop_aborted: bool,
}

/// Aggregated empirical-Bayes estimate for one candidate on a [`NodeProfile`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PosteriorEstimate {
    pub provider: String,
    pub model: String,
    pub is_local: bool,
    /// Difficulty-adjusted KB prior pass probability.
    pub p_prior: f64,
    /// Empirical-Bayes posterior mean pass probability.
    pub p_hat: f64,
    /// Conservative lower confidence bound (approximate 1-sigma Beta LCB).
    pub p_lcb: f64,
    /// Effective observed sample count (card eval + matching live outcomes).
    pub sample_n: f64,
    /// Expected USD cost of a single attempt on this candidate.
    pub attempt_cost_usd: f64,
    /// Expected attempt wall-clock seconds (observed mean or local/cloud prior).
    pub expected_wall_secs: f64,
}

/// Full auditable receipt explaining why the ECP router selected a route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EcpRouteDecision {
    pub primary: RoleModel,
    pub escalation: Option<RoleModel>,
    pub p_primary: f64,
    pub p_primary_lcb: f64,
    pub p_prior: f64,
    pub sample_n: f64,
    pub direct_cost_usd: f64,
    pub expected_escalation_usd: f64,
    pub latency_penalty_usd: f64,
    pub combined_pass_prob: f64,
    pub ecp_usd: f64,
    pub runner_up: Option<RoleModel>,
    pub runner_up_ecp_usd: Option<f64>,
    pub candidates_evaluated: usize,
}

/// Effective pseudo-count strength of the KB prior when blending with real
/// observations. `6.0` prevents a single lucky 1/1 run from swinging a model
/// to 100% while allowing 10-30 real outcomes to dominate the prior.
pub const PRIOR_PSEUDO_COUNT: f64 = 6.0;

/// Compute the empirical-Bayes Beta-Binomial posterior mean and 1-sigma lower
/// confidence bound from a prior pass probability and observed successes/trials.
pub fn empirical_bayes_pass_rate(
    p_prior: f64,
    prior_weight: f64,
    solved: f64,
    attempted: f64,
) -> (f64, f64) {
    let p0 = p_prior.clamp(0.02, 0.98);
    let w = prior_weight.max(0.5);
    let n = attempted.max(0.0);
    let k = solved.clamp(0.0, n);
    let alpha = p0 * w + k;
    let beta = (1.0 - p0) * w + (n - k);
    let total = alpha + beta;
    let mean = alpha / total;
    let variance = (alpha * beta) / (total * total * (total + 1.0));
    let lcb = (mean - variance.sqrt()).clamp(0.0, 1.0);
    (mean, lcb)
}

fn role_strength(card: &CapabilityCard, role: WorkflowRole) -> f64 {
    match role {
        WorkflowRole::Review | WorkflowRole::Orchestrate => card.strengths.orchestration,
        WorkflowRole::Edit | WorkflowRole::Mechanical | WorkflowRole::Local => {
            // Code execution blends diff reliability and agentic orchestration.
            0.6 * card.strengths.edit_format + 0.4 * card.strengths.orchestration
        }
    }
    .clamp(0.05, 0.99)
}

fn reference_attempt_cost(card: &CapabilityCard, difficulty: NodeDifficulty) -> f64 {
    if card.is_local {
        return 0.0;
    }
    // Scale reference workload tokens with node difficulty (8k/1k for Routine).
    let (in_tok, out_tok) = match difficulty {
        NodeDifficulty::Trivial => (4_000.0, 500.0),
        NodeDifficulty::Routine => (8_000.0, 1_000.0),
        NodeDifficulty::Standard => (16_000.0, 2_500.0),
        NodeDifficulty::Complex => (32_000.0, 5_000.0),
        NodeDifficulty::HighRisk => (40_000.0, 6_000.0),
    };
    (in_tok * card.input_usd_per_mtok + out_tok * card.output_usd_per_mtok) / 1_000_000.0
}

fn default_wall_secs(card: &CapabilityCard, difficulty: NodeDifficulty) -> f64 {
    let mult = match difficulty {
        NodeDifficulty::Trivial => 0.5,
        NodeDifficulty::Routine => 1.0,
        NodeDifficulty::Standard => 1.5,
        NodeDifficulty::Complex => 2.5,
        NodeDifficulty::HighRisk => 3.0,
    };
    let base = if card.is_local { 60.0 } else { 20.0 };
    base * mult
}

/// Build the empirical-Bayes posterior estimate for one [`CapabilityCard`]
/// given a [`NodeProfile`] and any live [`NodeOutcomeObservation`] history.
pub fn estimate_candidate(
    card: &CapabilityCard,
    profile: &NodeProfile,
    observations: &[NodeOutcomeObservation],
) -> PosteriorEstimate {
    let base_strength = role_strength(card, profile.role);
    let p_prior = base_strength
        .powf(profile.difficulty.prior_exponent())
        .clamp(0.03, 0.98);

    let mut solved = 0.0;
    let mut attempted = 0.0;
    let mut measured_cost_sum = 0.0;
    let mut measured_cost_n = 0.0;
    let mut wall_sum = 0.0;
    let mut wall_n = 0.0;

    // 1. Fold in persisted offline graduation evidence from the CapabilityCard
    //    at 0.5x weight for cross-difficulty evidence (exact role match).
    if let Some(ev) = card.role(profile.role) {
        if let Some(sample) = ev.solve_cost_sample() {
            if sample.attempted > 0 {
                let w = 0.5;
                solved += sample.solved as f64 * w;
                attempted += sample.attempted as f64 * w;
                if sample.total_cost_usd > 0.0 || card.is_local {
                    measured_cost_sum += sample.total_cost_usd * w;
                    measured_cost_n += sample.attempted as f64 * w;
                }
            }
        } else if let Some(pass_pct) = ev.micro_suite_pass_pct() {
            if (0.0..=1.0).contains(&pass_pct) {
                let w = 3.0;
                solved += pass_pct * w;
                attempted += w;
            }
        }
    }

    // 2. Fold in live DAG-node outcome observations (1.0x weight for exact
    //    difficulty match, 0.35x weight for adjacent difficulty on same role).
    for obs in observations {
        if obs.provider != card.provider || obs.model != card.model || obs.role != profile.role {
            continue;
        }
        let w = if obs.difficulty == profile.difficulty {
            1.0
        } else {
            0.35
        };
        attempted += w;
        if obs.passed && !obs.loop_aborted {
            solved += w;
        }
        if obs.cost_usd.is_finite() && obs.cost_usd >= 0.0 {
            measured_cost_sum += obs.cost_usd * w;
            measured_cost_n += w;
        }
        if obs.wall_secs.is_finite() && obs.wall_secs > 0.0 {
            wall_sum += obs.wall_secs * w;
            wall_n += w;
        }
    }

    let (p_hat, p_lcb) = empirical_bayes_pass_rate(p_prior, PRIOR_PSEUDO_COUNT, solved, attempted);
    let attempt_cost_usd = if card.is_local {
        0.0
    } else if measured_cost_n > 0.0 {
        measured_cost_sum / measured_cost_n
    } else {
        reference_attempt_cost(card, profile.difficulty)
    };
    let expected_wall_secs = if wall_n > 0.0 {
        wall_sum / wall_n
    } else {
        default_wall_secs(card, profile.difficulty)
    };

    PosteriorEstimate {
        provider: card.provider.clone(),
        model: card.model.clone(),
        is_local: card.is_local,
        p_prior,
        p_hat,
        p_lcb,
        sample_n: attempted,
        attempt_cost_usd,
        expected_wall_secs,
    }
}

/// Choose the minimum Expected-Cost-to-Pass (`ECP`) primary model (and optional
/// escalation fallback) for a single DAG node across all available models.
pub fn choose_node_route(
    profile: &NodeProfile,
    cards: &[CapabilityCard],
    observations: &[NodeOutcomeObservation],
    balance: &ProviderUsageBalance,
) -> Option<EcpRouteDecision> {
    let eligible: Vec<PosteriorEstimate> = cards
        .iter()
        .filter(|card| {
            !balance.excluded_providers.contains(&card.provider)
                && (profile.role != WorkflowRole::Local || card.is_local)
                && !evidence_excludes_role(card, profile.role)
                && card.input_usd_per_mtok.is_finite()
                && card.output_usd_per_mtok.is_finite()
                && card.input_usd_per_mtok >= 0.0
                && card.output_usd_per_mtok >= 0.0
        })
        .map(|card| estimate_candidate(card, profile, observations))
        .filter(|est| {
            // Disqualify candidates whose expected latency exceeds 2x budget.
            profile
                .latency_budget_secs
                .is_none_or(|budget| est.expected_wall_secs <= budget * 2.0)
        })
        .collect();

    if eligible.is_empty() {
        return None;
    }

    let min_quality = profile.required_pass_prob();
    let conservative = profile.difficulty.requires_conservative_bound();
    let two_stage = profile.two_stage_allowed();

    let eval_strategy = |est: &PosteriorEstimate,
                         esc: Option<&PosteriorEstimate>|
     -> (f64, f64, f64, f64, Option<RoleModel>) {
        let p_eval = if conservative { est.p_lcb } else { est.p_hat };
        let (esc_model, exp_esc_usd, combined_p, combined_wall_secs) = if let Some(esc) = esc {
            let p_esc = if conservative { esc.p_lcb } else { esc.p_hat };
            let fail_prob = (1.0 - p_eval).clamp(0.0, 1.0);
            let combined = (p_eval + fail_prob * p_esc).clamp(0.01, 0.9999);
            (
                Some(RoleModel {
                    provider: esc.provider.clone(),
                    model: esc.model.clone(),
                }),
                fail_prob * esc.attempt_cost_usd,
                combined,
                est.expected_wall_secs + fail_prob * esc.expected_wall_secs,
            )
        } else {
            (
                None,
                0.0,
                p_eval.clamp(0.01, 0.9999),
                est.expected_wall_secs,
            )
        };

        let latency_penalty = if profile.latency_cost_usd_per_min > 0.0 {
            (combined_wall_secs / 60.0) * profile.latency_cost_usd_per_min
        } else {
            0.0
        };
        let total_expected_usd = est.attempt_cost_usd + exp_esc_usd + latency_penalty;
        let ecp = total_expected_usd / combined_p;
        (ecp, exp_esc_usd, latency_penalty, combined_p, esc_model)
    };

    // For each primary candidate, optimize its escalation partner across solo
    // (`None`) and all strictly stronger eligible candidates. A cheap/local
    // primary therefore pairs with the lowest-ECP escalator that clears
    // `min_quality` (e.g. `qwen4 -> deepseek-reasoner` on Routine nodes)
    // instead of blindly paying frontier escalation cost on every fallback.
    let best_strategy_for = |est: &PosteriorEstimate| -> (f64, f64, f64, f64, Option<RoleModel>) {
        let mut options = vec![eval_strategy(est, None)];
        if two_stage {
            let p_est = if conservative { est.p_lcb } else { est.p_hat };
            for esc in &eligible {
                if esc.provider == est.provider && esc.model == est.model {
                    continue;
                }
                let p_esc = if conservative { esc.p_lcb } else { esc.p_hat };
                if p_esc <= p_est {
                    continue;
                }
                options.push(eval_strategy(est, Some(esc)));
            }
        }
        fn esc_key(m: &Option<RoleModel>) -> Option<(&str, &str)> {
            m.as_ref().map(|r| (r.provider.as_str(), r.model.as_str()))
        }
        if let Some(best_qualified) = options
            .iter()
            .filter(|opt| opt.3 + 1e-9 >= min_quality)
            .min_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| b.3.total_cmp(&a.3))
                    .then_with(|| esc_key(&a.4).cmp(&esc_key(&b.4)))
            })
        {
            return best_qualified.clone();
        }
        options
            .into_iter()
            .max_by(|a, b| {
                a.3.total_cmp(&b.3)
                    .then_with(|| b.0.total_cmp(&a.0))
                    .then_with(|| esc_key(&b.4).cmp(&esc_key(&a.4)))
            })
            .expect("options always includes the solo strategy")
    };

    let mut ranked: Vec<(&PosteriorEstimate, f64, f64, f64, f64, Option<RoleModel>)> = eligible
        .iter()
        .map(|est| {
            let (ecp, exp_esc, lat_pen, combined_p, esc_model) = best_strategy_for(est);
            (est, ecp, exp_esc, lat_pen, combined_p, esc_model)
        })
        .collect();

    // Prefer candidates that meet the node's quality bar; if none meet the bar
    // (e.g. a single weak local model is all that's configured), fall back to
    // the highest combined pass probability.
    let mut qualified: Vec<_> = ranked
        .iter()
        .cloned()
        .filter(|(_, _, _, _, combined_p, _)| *combined_p + 1e-9 >= min_quality)
        .collect();

    if qualified.is_empty() {
        ranked.sort_by(|a, b| {
            b.4.total_cmp(&a.4)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.0.provider.cmp(&b.0.provider))
                .then_with(|| a.0.model.cmp(&b.0.model))
        });
        qualified = ranked;
    } else {
        qualified.sort_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then_with(|| b.4.total_cmp(&a.4))
                .then_with(|| a.0.provider.cmp(&b.0.provider))
                .then_with(|| a.0.model.cmp(&b.0.model))
        });
    }

    let (best, best_ecp, best_esc_usd, best_lat_pen, best_combined_p, best_esc_model) =
        qualified.first()?.clone();
    let runner_up = qualified.get(1);

    Some(EcpRouteDecision {
        primary: RoleModel {
            provider: best.provider.clone(),
            model: best.model.clone(),
        },
        escalation: best_esc_model,
        p_primary: best.p_hat,
        p_primary_lcb: best.p_lcb,
        p_prior: best.p_prior,
        sample_n: best.sample_n,
        direct_cost_usd: best.attempt_cost_usd,
        expected_escalation_usd: best_esc_usd,
        latency_penalty_usd: best_lat_pen,
        combined_pass_prob: best_combined_p,
        ecp_usd: best_ecp,
        runner_up: runner_up.map(|r| RoleModel {
            provider: r.0.provider.clone(),
            model: r.0.model.clone(),
        }),
        runner_up_ecp_usd: runner_up.map(|r| r.1),
        candidates_evaluated: eligible.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cost_router::capability_directory::CapabilityDirectory;
    use crate::cost_router::recommend::AvailableModel;

    fn roster_with_qwen4_haiku_deepseek_opus() -> CapabilityDirectory {
        CapabilityDirectory::build_with_persisted(
            &[
                AvailableModel::new("qwen4_split", "qwen4-35b-a3b"),
                AvailableModel::new("anthropic", "claude-haiku-5-5"),
                AvailableModel::new("custom_deepseek", "deepseek-reasoner"),
                AvailableModel::new("anthropic", "claude-opus-5-5"),
            ],
            None,
        )
    }

    #[test]
    fn local_qwen4_wins_routine_node_with_tests_and_escalation_fallback() {
        let dir = roster_with_qwen4_haiku_deepseek_opus();
        let profile = NodeProfile::for_node(WorkflowRole::Edit, NodeDifficulty::Routine);
        let decision =
            choose_node_route(&profile, &dir.cards, &[], &ProviderUsageBalance::default()).unwrap();

        assert_eq!(decision.primary.provider, "qwen4_split");
        assert_eq!(decision.primary.model, "qwen4-35b-a3b");
        let esc = decision
            .escalation
            .as_ref()
            .expect("routine local primary should pair with a cloud escalation fallback");
        assert_ne!(
            esc.model, "claude-opus-5-5",
            "ECP optimizer should escalate to a cheap strong cloud fallback, not frontier Opus, on Routine nodes"
        );
        assert_eq!(decision.direct_cost_usd, 0.0);
        assert!(
            decision.combined_pass_prob >= profile.required_pass_prob(),
            "combined pass prob {} must meet floor",
            decision.combined_pass_prob
        );
        assert!(
            decision.ecp_usd < decision.runner_up_ecp_usd.unwrap(),
            "primary ECP {} should beat runner-up {:?}",
            decision.ecp_usd,
            decision.runner_up_ecp_usd
        );
    }

    #[test]
    fn live_failures_demote_local_model_to_cheap_cloud_automatically() {
        let dir = roster_with_qwen4_haiku_deepseek_opus();
        let mut profile = NodeProfile::for_node(WorkflowRole::Edit, NodeDifficulty::Standard);
        profile.latency_cost_usd_per_min = 0.01;
        // Record 10 consecutive local failures on Standard nodes.
        let obs: Vec<NodeOutcomeObservation> = (0..10)
            .map(|_| NodeOutcomeObservation {
                provider: "qwen4_split".into(),
                model: "qwen4-35b-a3b".into(),
                role: WorkflowRole::Edit,
                difficulty: NodeDifficulty::Standard,
                passed: false,
                cost_usd: 0.0,
                wall_secs: 180.0,
                loop_aborted: true,
            })
            .collect();

        let decision =
            choose_node_route(&profile, &dir.cards, &obs, &ProviderUsageBalance::default())
                .unwrap();
        assert_ne!(
            decision.primary.provider, "qwen4_split",
            "failing local model must lose to cheap cloud once empirical failures accumulate"
        );
        assert!(
            decision.primary.model == "deepseek-reasoner"
                || decision.primary.model == "claude-haiku-5-5",
            "expected cheap strong cloud winner, got {:?}",
            decision.primary
        );
    }

    #[test]
    fn high_risk_untested_node_routes_directly_to_strong_frontier_without_gambling() {
        let dir = roster_with_qwen4_haiku_deepseek_opus();
        let mut profile =
            NodeProfile::for_node(WorkflowRole::Orchestrate, NodeDifficulty::HighRisk);
        profile.has_executable_checks = false;

        let decision =
            choose_node_route(&profile, &dir.cards, &[], &ProviderUsageBalance::default()).unwrap();
        assert_eq!(decision.primary.model, "claude-opus-5-5");
        assert!(
            decision.escalation.is_none(),
            "HighRisk node without executable checks must not gamble on two-stage escalation"
        );
    }

    #[test]
    fn empirical_bayes_blends_prior_and_observations_monotonically() {
        let (p0, lcb0) = empirical_bayes_pass_rate(0.80, 6.0, 0.0, 0.0);
        let (p_good, lcb_good) = empirical_bayes_pass_rate(0.80, 6.0, 20.0, 20.0);
        let (p_bad, lcb_bad) = empirical_bayes_pass_rate(0.80, 6.0, 0.0, 10.0);
        assert!((p0 - 0.80).abs() < 1e-9);
        assert!(p_good > p0 && lcb_good > lcb0);
        assert!(p_bad < 0.35 && lcb_bad < p_bad);
    }
}
