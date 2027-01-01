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

use std::collections::{HashMap, HashSet, VecDeque};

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
            NodeDifficulty::Trivial => 0.75,
            NodeDifficulty::Routine => 0.88,
            NodeDifficulty::Standard => 0.88,
            NodeDifficulty::Complex => 0.90,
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
    /// Models that already failed an earlier attempt on this exact node and
    /// should not be retried as primary (or escalation) when a stronger
    /// alternative is available.
    #[serde(default)]
    pub prior_failed_models: Vec<RoleModel>,
}

/// Deterministic structural facts describing a single DAG node, used to derive
/// a [`NodeProfile`] without relying on LLM prose guesses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeFacts {
    pub role: Option<WorkflowRole>,
    /// Distinct files the node is scoped to edit or inspect.
    pub files_in_scope: usize,
    /// Distinct code languages spanned by files in scope (e.g. Rust + TS = 2).
    pub distinct_languages: usize,
    /// Whether deterministic executable checks (tests/typecheck/lint) verify the node.
    pub has_executable_checks: bool,
    /// Number of downstream DAG nodes that transitively depend on this node.
    pub downstream_dependents: usize,
    /// High-risk domain tags (e.g. "auth", "security", "migration", "billing").
    pub risk_tags: Vec<String>,
    /// Models that already failed an earlier attempt on this exact node.
    pub prior_failed_models: Vec<RoleModel>,
}

const HIGH_RISK_KEYWORDS: &[&str] = &[
    "auth",
    "security",
    "secret",
    "credential",
    "migration",
    "schema",
    "billing",
    "payment",
    "destructive",
    "irreversible",
    "deploy",
    "production",
];

/// Classify a DAG node's structural difficulty purely from deterministic facts.
pub fn classify_difficulty(facts: &NodeFacts) -> NodeDifficulty {
    let has_high_risk_tag = facts.risk_tags.iter().any(|tag| {
        let lower = tag.to_ascii_lowercase();
        HIGH_RISK_KEYWORDS.iter().any(|kw| lower.contains(kw))
    });
    if has_high_risk_tag {
        return NodeDifficulty::HighRisk;
    }
    if facts.distinct_languages >= 2
        || facts.files_in_scope >= 5
        || facts.downstream_dependents >= 4
    {
        return NodeDifficulty::Complex;
    }
    if facts.files_in_scope >= 3 || facts.downstream_dependents >= 2 || !facts.has_executable_checks
    {
        return NodeDifficulty::Standard;
    }
    if facts.files_in_scope <= 1
        && facts.has_executable_checks
        && facts.downstream_dependents == 0
        && matches!(facts.role, Some(WorkflowRole::Mechanical))
    {
        return NodeDifficulty::Trivial;
    }
    NodeDifficulty::Routine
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
            prior_failed_models: Vec::new(),
        }
    }

    /// Derive a [`NodeProfile`] from deterministic DAG-node facts, tightening
    /// the quality floor smoothly when downstream DAG nodes depend on it.
    pub fn from_facts(facts: &NodeFacts) -> Self {
        let difficulty = classify_difficulty(facts);
        let role = facts.role.unwrap_or(match difficulty {
            NodeDifficulty::HighRisk => WorkflowRole::Orchestrate,
            _ => WorkflowRole::Edit,
        });
        let base_q = difficulty.default_min_pass_prob();
        let min_combined_pass_prob = if facts.downstream_dependents > 0 {
            let uplifted = 1.0 - (1.0 - base_q) / (1.0 + 0.25 * facts.downstream_dependents as f64);
            Some(uplifted.min(0.97))
        } else {
            None
        };
        Self {
            role,
            difficulty,
            has_executable_checks: facts.has_executable_checks,
            latency_budget_secs: None,
            min_combined_pass_prob,
            latency_cost_usd_per_min: 0.0,
            allow_two_stage_escalation: true,
            prior_failed_models: facts.prior_failed_models.clone(),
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
    /// Age of the observation in days (`0.0` = fresh). Older observations decay
    /// exponentially with half-life [`OBSERVATION_HALF_LIFE_DAYS`].
    #[serde(default)]
    pub age_days: f64,
}

/// Half-life (in days) for exponential recency decay on live outcomes so recent
/// model updates or harness fixes outweigh stale historical runs.
pub const OBSERVATION_HALF_LIFE_DAYS: f64 = 14.0;

/// Exponential recency weight in `(0.0, 1.0]` for an observation `age_days` old.
pub fn time_decay_weight(age_days: f64, half_life_days: f64) -> f64 {
    if !age_days.is_finite() || age_days <= 0.0 {
        return 1.0;
    }
    0.5_f64.powf(age_days / half_life_days.max(1.0))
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
    //    difficulty match, 0.35x weight for adjacent difficulty on same role),
    //    decayed exponentially by observation age so recent updates win.
    for obs in observations {
        if obs.provider != card.provider || obs.model != card.model || obs.role != profile.role {
            continue;
        }
        let diff_w = if obs.difficulty == profile.difficulty {
            1.0
        } else {
            0.35
        };
        let w = diff_w * time_decay_weight(obs.age_days, OBSERVATION_HALF_LIFE_DAYS);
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

    let is_prior_failed = |est: &PosteriorEstimate| {
        profile
            .prior_failed_models
            .iter()
            .any(|m| m.provider == est.provider && m.model == est.model)
    };
    let non_failed_exist = eligible.iter().any(|est| !is_prior_failed(est));
    let primary_pool: Vec<&PosteriorEstimate> = eligible
        .iter()
        .filter(|est| !non_failed_exist || !is_prior_failed(est))
        .collect();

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
            for esc in &primary_pool {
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

    #[derive(Clone)]
    struct RankedCandidate<'a> {
        est: &'a PosteriorEstimate,
        ecp: f64,
        exp_esc: f64,
        lat_pen: f64,
        combined_p: f64,
        esc_model: Option<RoleModel>,
    }

    let mut ranked: Vec<RankedCandidate<'_>> = primary_pool
        .iter()
        .copied()
        .map(|est| {
            let (ecp, exp_esc, lat_pen, combined_p, esc_model) = best_strategy_for(est);
            RankedCandidate {
                est,
                ecp,
                exp_esc,
                lat_pen,
                combined_p,
                esc_model,
            }
        })
        .collect();

    // Prefer candidates that meet the node's quality bar; if none meet the bar
    // (e.g. a single weak local model is all that's configured), fall back to
    // the highest combined pass probability.
    let mut qualified: Vec<RankedCandidate<'_>> = ranked
        .iter()
        .filter(|c| c.combined_p + 1e-9 >= min_quality)
        .cloned()
        .collect();

    if qualified.is_empty() {
        ranked.sort_by(|a, b| {
            b.combined_p
                .total_cmp(&a.combined_p)
                .then_with(|| a.ecp.total_cmp(&b.ecp))
                .then_with(|| a.est.provider.cmp(&b.est.provider))
                .then_with(|| a.est.model.cmp(&b.est.model))
        });
        qualified = ranked;
    } else {
        qualified.sort_by(|a, b| {
            a.ecp
                .total_cmp(&b.ecp)
                .then_with(|| b.combined_p.total_cmp(&a.combined_p))
                .then_with(|| a.est.provider.cmp(&b.est.provider))
                .then_with(|| a.est.model.cmp(&b.est.model))
        });
    }

    let best = qualified.first()?.clone();
    let runner_up = qualified.get(1);

    Some(EcpRouteDecision {
        primary: RoleModel {
            provider: best.est.provider.clone(),
            model: best.est.model.clone(),
        },
        escalation: best.esc_model,
        p_primary: best.est.p_hat,
        p_primary_lcb: best.est.p_lcb,
        p_prior: best.est.p_prior,
        sample_n: best.est.sample_n,
        direct_cost_usd: best.est.attempt_cost_usd,
        expected_escalation_usd: best.exp_esc,
        latency_penalty_usd: best.lat_pen,
        combined_pass_prob: best.combined_p,
        ecp_usd: best.ecp,
        runner_up: runner_up.map(|r| RoleModel {
            provider: r.est.provider.clone(),
            model: r.est.model.clone(),
        }),
        runner_up_ecp_usd: runner_up.map(|r| r.ecp),
        candidates_evaluated: eligible.len(),
    })
}

/// One node in a coding DAG entering [`plan_dag_routes`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DagNodeSpec {
    pub id: String,
    /// Upstream node ids that must complete before this node runs.
    pub depends_on: Vec<String>,
    pub facts: NodeFacts,
    /// Optional explicit profile override; when `None`, derived from `facts`
    /// plus transitive downstream blast radius computed from the DAG edges.
    pub profile_override: Option<NodeProfile>,
}

/// Model routing assignment for one node in a [`DagRoutingPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DagNodeAssignment {
    pub node_id: String,
    pub downstream_dependents: usize,
    pub profile: NodeProfile,
    pub decision: EcpRouteDecision,
}

/// Joint whole-DAG model routing plan maximizing end-to-end DAG completion
/// probability (`∏ P(node_i succeeds)`) at minimum expected spend, optionally
/// respecting a strict whole-DAG dollar budget cap via Multiple-Choice Knapsack
/// marginal log-reliability-per-dollar allocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DagRoutingPlan {
    pub assignments: Vec<DagNodeAssignment>,
    pub total_expected_cost_usd: f64,
    /// Product of `combined_pass_prob` across all DAG nodes.
    pub whole_dag_pass_prob: f64,
    pub budget_cap_usd: Option<f64>,
    pub budget_satisfied: bool,
    pub local_routed_nodes: usize,
    pub cloud_routed_nodes: usize,
}

fn expected_decision_cost(d: &EcpRouteDecision) -> f64 {
    d.direct_cost_usd + d.expected_escalation_usd + d.latency_penalty_usd
}

/// Cycle-safe count of transitive downstream dependents for every DAG node.
fn compute_downstream_counts(nodes: &[DagNodeSpec]) -> HashMap<String, usize> {
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for node in nodes {
        children.entry(node.id.as_str()).or_default();
        for dep in &node.depends_on {
            children
                .entry(dep.as_str())
                .or_default()
                .push(node.id.as_str());
        }
    }
    let mut counts = HashMap::with_capacity(nodes.len());
    for node in nodes {
        let mut visited: HashSet<&str> = HashSet::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        if let Some(kids) = children.get(node.id.as_str()) {
            for &kid in kids {
                if kid != node.id.as_str() && visited.insert(kid) {
                    queue.push_back(kid);
                }
            }
        }
        while let Some(curr) = queue.pop_front() {
            if let Some(kids) = children.get(curr) {
                for &kid in kids {
                    if kid != node.id.as_str() && visited.insert(kid) {
                        queue.push_back(kid);
                    }
                }
            }
        }
        counts.insert(node.id.clone(), visited.len());
    }
    counts
}

/// Enumerate the Pareto-efficient frontier of `(primary, optional escalation)`
/// strategies for a single node, ordered by ascending expected USD cost and
/// strictly increasing combined pass probability.
fn pareto_frontier_for_node(
    profile: &NodeProfile,
    cards: &[CapabilityCard],
    observations: &[NodeOutcomeObservation],
    balance: &ProviderUsageBalance,
) -> Vec<EcpRouteDecision> {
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
            profile
                .latency_budget_secs
                .is_none_or(|budget| est.expected_wall_secs <= budget * 2.0)
        })
        .collect();

    if eligible.is_empty() {
        return Vec::new();
    }

    let is_prior_failed = |est: &PosteriorEstimate| {
        profile
            .prior_failed_models
            .iter()
            .any(|m| m.provider == est.provider && m.model == est.model)
    };
    let non_failed_exist = eligible.iter().any(|est| !is_prior_failed(est));
    let pool: Vec<&PosteriorEstimate> = eligible
        .iter()
        .filter(|est| !non_failed_exist || !is_prior_failed(est))
        .collect();

    let conservative = profile.difficulty.requires_conservative_bound();
    let two_stage = profile.two_stage_allowed();
    let mut raw: Vec<EcpRouteDecision> = Vec::new();

    for &est in &pool {
        let p_eval = if conservative { est.p_lcb } else { est.p_hat };
        let mut push_strategy = |esc: Option<&PosteriorEstimate>| {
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
            let lat_pen = if profile.latency_cost_usd_per_min > 0.0 {
                (combined_wall_secs / 60.0) * profile.latency_cost_usd_per_min
            } else {
                0.0
            };
            let total_usd = est.attempt_cost_usd + exp_esc_usd + lat_pen;
            raw.push(EcpRouteDecision {
                primary: RoleModel {
                    provider: est.provider.clone(),
                    model: est.model.clone(),
                },
                escalation: esc_model,
                p_primary: est.p_hat,
                p_primary_lcb: est.p_lcb,
                p_prior: est.p_prior,
                sample_n: est.sample_n,
                direct_cost_usd: est.attempt_cost_usd,
                expected_escalation_usd: exp_esc_usd,
                latency_penalty_usd: lat_pen,
                combined_pass_prob: combined_p,
                ecp_usd: total_usd / combined_p,
                runner_up: None,
                runner_up_ecp_usd: None,
                candidates_evaluated: eligible.len(),
            });
        };

        push_strategy(None);
        if two_stage {
            for &esc in &pool {
                if esc.provider == est.provider && esc.model == est.model {
                    continue;
                }
                let p_esc = if conservative { esc.p_lcb } else { esc.p_hat };
                if p_esc > p_eval {
                    push_strategy(Some(esc));
                }
            }
        }
    }

    // Sort by ascending expected cost, then descending pass probability.
    raw.sort_by(|a, b| {
        expected_decision_cost(a)
            .total_cmp(&expected_decision_cost(b))
            .then_with(|| b.combined_pass_prob.total_cmp(&a.combined_pass_prob))
            .then_with(|| a.primary.provider.cmp(&b.primary.provider))
            .then_with(|| a.primary.model.cmp(&b.primary.model))
    });

    // Keep strictly improving Pareto frontier (higher pass prob for higher cost).
    let mut frontier: Vec<EcpRouteDecision> = Vec::new();
    let mut best_p = 0.0_f64;
    for candidate in raw {
        if candidate.combined_pass_prob > best_p + 1e-9 {
            best_p = candidate.combined_pass_prob;
            frontier.push(candidate);
        }
    }
    frontier
}

/// Jointly route an entire DAG of coding tasks across all available configured
/// models (local + cloud).
///
/// - Computes transitive downstream blast radius for every node so bottlenecks
///   automatically receive tighter reliability floors.
/// - When `budget_cap_usd` is `None` (or the unconstrained ECP optimum already
///   fits inside `budget_cap_usd`), selects each node's minimum-ECP route.
/// - When `budget_cap_usd` is tight, solves the Lagrangian Multiple-Choice
///   Knapsack across node Pareto frontiers, allocating cloud spend first to the
///   nodes with the highest blast-weighted marginal `Δln(P_pass) / Δ$` so
///   whole-DAG completion probability `∏ P_i` is maximized inside the budget.
pub fn plan_dag_routes(
    nodes: &[DagNodeSpec],
    cards: &[CapabilityCard],
    observations: &[NodeOutcomeObservation],
    balance: &ProviderUsageBalance,
    budget_cap_usd: Option<f64>,
) -> Option<DagRoutingPlan> {
    if nodes.is_empty() {
        return Some(DagRoutingPlan {
            assignments: Vec::new(),
            total_expected_cost_usd: 0.0,
            whole_dag_pass_prob: 1.0,
            budget_cap_usd,
            budget_satisfied: true,
            local_routed_nodes: 0,
            cloud_routed_nodes: 0,
        });
    }

    let downstream = compute_downstream_counts(nodes);
    let mut profiles: Vec<(String, usize, NodeProfile)> = Vec::with_capacity(nodes.len());
    let mut unconstrained: Vec<EcpRouteDecision> = Vec::with_capacity(nodes.len());

    for node in nodes {
        let deps = *downstream.get(&node.id).unwrap_or(&0);
        let profile = match &node.profile_override {
            Some(p) => p.clone(),
            None => {
                let mut facts = node.facts.clone();
                facts.downstream_dependents = facts.downstream_dependents.max(deps);
                NodeProfile::from_facts(&facts)
            }
        };
        let decision = choose_node_route(&profile, cards, observations, balance)?;
        profiles.push((node.id.clone(), deps, profile));
        unconstrained.push(decision);
    }

    let local_lookup: HashMap<(&str, &str), bool> = cards
        .iter()
        .map(|c| ((c.provider.as_str(), c.model.as_str()), c.is_local))
        .collect();

    let build_plan = |chosen: Vec<EcpRouteDecision>| -> DagRoutingPlan {
        let mut total_cost = 0.0;
        let mut whole_p = 1.0;
        let mut local_n = 0;
        let mut cloud_n = 0;
        let mut assignments = Vec::with_capacity(chosen.len());
        for ((id, deps, profile), decision) in profiles.iter().zip(chosen) {
            total_cost += expected_decision_cost(&decision);
            whole_p *= decision.combined_pass_prob.clamp(0.0, 1.0);
            if local_lookup
                .get(&(
                    decision.primary.provider.as_str(),
                    decision.primary.model.as_str(),
                ))
                .copied()
                .unwrap_or(false)
            {
                local_n += 1;
            } else {
                cloud_n += 1;
            }
            assignments.push(DagNodeAssignment {
                node_id: id.clone(),
                downstream_dependents: *deps,
                profile: profile.clone(),
                decision,
            });
        }
        let budget_satisfied = budget_cap_usd.is_none_or(|cap| total_cost <= cap + 1e-9);
        DagRoutingPlan {
            assignments,
            total_expected_cost_usd: total_cost,
            whole_dag_pass_prob: whole_p,
            budget_cap_usd,
            budget_satisfied,
            local_routed_nodes: local_n,
            cloud_routed_nodes: cloud_n,
        }
    };

    let unconstrained_cost: f64 = unconstrained.iter().map(expected_decision_cost).sum();
    let Some(cap) = budget_cap_usd.filter(|c| c.is_finite() && *c >= 0.0) else {
        return Some(build_plan(unconstrained));
    };
    if unconstrained_cost <= cap + 1e-9 {
        return Some(build_plan(unconstrained));
    }

    // Tight budget: build exact Pareto frontier per node and solve the
    // Multiple-Choice Knapsack via discrete-budget Dynamic Programming
    // (500 buckets across `0..=cap`) maximizing blast-weighted Σ ln(P_i).
    // Unlike greedy bang-per-buck, DP never lets cheap leaf upgrades starve a
    // HighRisk root bottleneck of the cloud budget it needs.
    let frontiers: Vec<Vec<EcpRouteDecision>> = profiles
        .iter()
        .map(|(_, _, p)| pareto_frontier_for_node(p, cards, observations, balance))
        .collect();
    if frontiers.iter().any(|f| f.is_empty()) {
        return None;
    }

    const BUDGET_BUCKETS: usize = 500;
    let min_cost_sum: f64 = frontiers
        .iter()
        .map(|f| expected_decision_cost(&f[0]))
        .sum();
    if min_cost_sum > cap + 1e-9 {
        // Even the cheapest possible strategy per node exceeds the cap.
        let chosen: Vec<EcpRouteDecision> = frontiers
            .into_iter()
            .map(|mut f| f.swap_remove(0))
            .collect();
        return Some(build_plan(chosen));
    }

    let step = if cap > 0.0 {
        cap / BUDGET_BUCKETS as f64
    } else {
        1.0
    };
    let to_bucket = |cost: f64| -> Option<usize> {
        if cost <= 0.0 {
            return Some(0);
        }
        if cap <= 0.0 || cost > cap + 1e-9 {
            return None;
        }
        let b = (cost / step).ceil() as usize;
        Some(b.min(BUDGET_BUCKETS))
    };

    // dp[b] = Some((best_weighted_ln_p, exact_usd_cost, chosen_indices))
    let mut dp: Vec<Option<(f64, f64, Vec<usize>)>> = vec![None; BUDGET_BUCKETS + 1];
    dp[0] = Some((0.0, 0.0, Vec::with_capacity(frontiers.len())));

    for (i, frontier) in frontiers.iter().enumerate() {
        let blast_weight = 1.0 + 0.25 * profiles[i].1 as f64;
        let mut next_dp: Vec<Option<(f64, f64, Vec<usize>)>> = vec![None; BUDGET_BUCKETS + 1];
        for entry in dp.iter().flatten() {
            let (prev_score, prev_usd, prev_choices) = entry;
            for (k, cand) in frontier.iter().enumerate() {
                let cand_usd = expected_decision_cost(cand);
                let new_usd = prev_usd + cand_usd;
                if new_usd > cap + 1e-9 {
                    continue;
                }
                let Some(b) = to_bucket(new_usd) else {
                    continue;
                };
                let new_score = prev_score + blast_weight * cand.combined_pass_prob.max(1e-6).ln();
                let replace = match &next_dp[b] {
                    None => true,
                    Some((best_s, best_u, _)) => {
                        new_score > best_s + 1e-12
                            || ((new_score - best_s).abs() <= 1e-12 && new_usd < *best_u)
                    }
                };
                if replace {
                    let mut choices = prev_choices.clone();
                    choices.push(k);
                    next_dp[b] = Some((new_score, new_usd, choices));
                }
            }
        }
        dp = next_dp;
    }

    let best_choices = dp
        .into_iter()
        .flatten()
        .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.1.total_cmp(&a.1)))
        .map(|(_, _, choices)| choices)
        .unwrap_or_else(|| vec![0; frontiers.len()]);

    let chosen: Vec<EcpRouteDecision> = frontiers
        .into_iter()
        .zip(best_choices)
        .map(|(mut f, i)| f.swap_remove(i))
        .collect();
    Some(build_plan(chosen))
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
                age_days: 0.0,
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

    #[test]
    fn prior_failed_model_is_never_retried_when_stronger_alternative_exists() {
        let dir = roster_with_qwen4_haiku_deepseek_opus();
        let mut profile = NodeProfile::for_node(WorkflowRole::Edit, NodeDifficulty::Routine);
        profile.prior_failed_models.push(RoleModel {
            provider: "qwen4_split".into(),
            model: "qwen4-35b-a3b".into(),
        });
        let decision =
            choose_node_route(&profile, &dir.cards, &[], &ProviderUsageBalance::default()).unwrap();
        assert_ne!(decision.primary.provider, "qwen4_split");
        assert!(
            decision.primary.model == "deepseek-reasoner"
                || decision.primary.model == "claude-haiku-5-5"
        );
    }

    #[test]
    fn recency_decay_lets_fresh_wins_override_stale_60_day_failures() {
        let dir = roster_with_qwen4_haiku_deepseek_opus();
        let profile = NodeProfile::for_node(WorkflowRole::Edit, NodeDifficulty::Routine);
        let qwen_card = dir
            .cards
            .iter()
            .find(|c| c.provider == "qwen4_split")
            .unwrap();
        // 10 stale failures from 70 days ago (~5 half-lives -> weight ~0.03 each)
        // vs 10 fresh passes from today (weight 1.0 each).
        let mut obs: Vec<NodeOutcomeObservation> = (0..10)
            .map(|_| NodeOutcomeObservation {
                provider: "qwen4_split".into(),
                model: "qwen4-35b-a3b".into(),
                role: WorkflowRole::Edit,
                difficulty: NodeDifficulty::Routine,
                passed: false,
                cost_usd: 0.0,
                wall_secs: 60.0,
                loop_aborted: false,
                age_days: 70.0,
            })
            .collect();
        obs.extend((0..10).map(|_| NodeOutcomeObservation {
            provider: "qwen4_split".into(),
            model: "qwen4-35b-a3b".into(),
            role: WorkflowRole::Edit,
            difficulty: NodeDifficulty::Routine,
            passed: true,
            cost_usd: 0.0,
            wall_secs: 45.0,
            loop_aborted: false,
            age_days: 0.0,
        }));
        let est = estimate_candidate(qwen_card, &profile, &obs);
        assert!(
            est.p_hat > 0.85,
            "fresh passes should dominate 70-day-old stale failures, got p_hat={}",
            est.p_hat
        );
    }

    #[test]
    fn dag_portfolio_routes_high_risk_root_to_frontier_leaves_to_local_and_honors_budget_cap() {
        let dir = roster_with_qwen4_haiku_deepseek_opus();
        let nodes = vec![
            DagNodeSpec {
                id: "schema-migration".into(),
                depends_on: vec![],
                facts: NodeFacts {
                    role: Some(WorkflowRole::Orchestrate),
                    files_in_scope: 2,
                    distinct_languages: 1,
                    has_executable_checks: false,
                    downstream_dependents: 0,
                    risk_tags: vec!["schema_migration".into()],
                    prior_failed_models: vec![],
                },
                profile_override: None,
            },
            DagNodeSpec {
                id: "backend-api".into(),
                depends_on: vec!["schema-migration".into()],
                facts: NodeFacts {
                    role: Some(WorkflowRole::Edit),
                    files_in_scope: 3,
                    distinct_languages: 1,
                    has_executable_checks: true,
                    downstream_dependents: 0,
                    risk_tags: vec![],
                    prior_failed_models: vec![],
                },
                profile_override: None,
            },
            DagNodeSpec {
                id: "cli-cmd".into(),
                depends_on: vec!["schema-migration".into()],
                facts: NodeFacts {
                    role: Some(WorkflowRole::Edit),
                    files_in_scope: 1,
                    distinct_languages: 1,
                    has_executable_checks: true,
                    downstream_dependents: 0,
                    risk_tags: vec![],
                    prior_failed_models: vec![],
                },
                profile_override: None,
            },
            DagNodeSpec {
                id: "unit-tests".into(),
                depends_on: vec!["backend-api".into(), "cli-cmd".into()],
                facts: NodeFacts {
                    role: Some(WorkflowRole::Mechanical),
                    files_in_scope: 1,
                    distinct_languages: 1,
                    has_executable_checks: true,
                    downstream_dependents: 0,
                    risk_tags: vec![],
                    prior_failed_models: vec![],
                },
                profile_override: None,
            },
        ];

        // 1. Unconstrained DAG plan: HighRisk root gets Opus, tested leaves get $0 local Qwen4.
        let plan = plan_dag_routes(
            &nodes,
            &dir.cards,
            &[],
            &ProviderUsageBalance::default(),
            None,
        )
        .unwrap();
        assert_eq!(plan.assignments[0].downstream_dependents, 3);
        assert_eq!(
            plan.assignments[0].decision.primary.model,
            "claude-opus-5-5"
        );
        assert!(
            plan.local_routed_nodes >= 2,
            "tested leaves should route to local Qwen4: {plan:?}"
        );
        assert!(
            plan.whole_dag_pass_prob > 0.55,
            "unconstrained DAG pass prob should be high even under HighRisk LCB: {}",
            plan.whole_dag_pass_prob
        );

        // 2. Tight budget cap ($0.02): knapsack must stay strictly under cap while
        //    maximizing whole-DAG reliability (using $0 local on leaves + cheap cloud on root).
        let tight = plan_dag_routes(
            &nodes,
            &dir.cards,
            &[],
            &ProviderUsageBalance::default(),
            Some(0.02),
        )
        .unwrap();
        assert!(
            tight.budget_satisfied && tight.total_expected_cost_usd <= 0.02 + 1e-9,
            "tight DAG plan exceeded $0.02 cap: {}",
            tight.total_expected_cost_usd
        );
        assert!(
            tight.assignments[0].decision.primary.provider != "qwen4_split",
            "DP knapsack must prioritize cloud budget for the HighRisk bottleneck root, got {:?}",
            tight.assignments[0].decision.primary
        );
        assert!(
            tight.whole_dag_pass_prob > 0.25
                && tight.whole_dag_pass_prob <= plan.whole_dag_pass_prob + 1e-9,
            "budgeted DAG plan should retain strong reliability without beating unconstrained optimum: tight={}, unconstrained={}",
            tight.whole_dag_pass_prob,
            plan.whole_dag_pass_prob
        );
    }
}
