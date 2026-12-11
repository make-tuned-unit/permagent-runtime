//! WHICH model reviews the work — the cross-family half of the review gate.
//!
//! [`super::review_gate`] owns the *decision* (lenses, parsing, default-to-reject).
//! This module owns the *choice of reviewer*, and it exists because the gate's
//! whole claim rests on one property: the model that judges the work is not from
//! the family that produced it. A same-family "review" is a model agreeing with
//! itself, and the card must never call that an independent review.
//!
//! Precedence, in order (best-fit, cost-conscious — the standing rule):
//!
//! 1. the operator's hand-configured REVIEW role ([`super::role_map`]) — an
//!    explicit mapping is honoured even when it shares the author's family, but
//!    it is then recorded as **not** cross-family and carries the warning;
//! 2. the recommender-derived REVIEW entry ([`super::derived`]);
//! 3. otherwise the cheapest model the user actually has that is from a
//!    different family AND clears a capability floor scaled to the size of the
//!    change — a local model is $0 and wins outright when it qualifies;
//! 4. nothing different-family at all ⇒ [`ReviewerSelection::Unavailable`], which
//!    the gate turns into "Uncertain + parked", never a Pass.
//!
//! Spend is failed CLOSED: a model with no published price is refused rather
//! than billed as $0.00, and a Gate/Hard budget band refuses too. A refusal is
//! never an approval — see [`reviewer_spend_gate`]. The price comes from the
//! knowledge base or, only when it has no row, from the published model
//! inventory's verified price for that exact route — the price the coordinator
//! roster shows.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use super::budget::{BudgetBand, BudgetVerdict};
use super::inventory::{ModelCandidate, PriceStatus};
use super::knowledge::{
    lookup as lookup_model, lookup_with_confidence, LookupConfidence, ModelKnowledge,
};
use super::recommend::AvailableModel;
use super::role_map::RoleModel;
use crate::providers::base::AdapterLocality;

/// The orchestration-strength floor a different-family model must clear to be
/// picked as the reviewer for an ordinary change. Below this a model is not a
/// useful adversary — it produces vapor findings the grounding filter drops,
/// which costs a round and proves nothing.
pub const REVIEWER_MIN_ORCHESTRATION: f64 = 0.60;

/// The floor for a LARGE change. A big diff needs a reviewer that can hold it;
/// cheapness stops being the deciding axis once the thing under review is big.
pub const REVIEWER_STRONG_ORCHESTRATION: f64 = 0.75;

/// A diff at or below this many changed lines is "small" — the cheap/local end
/// of the ladder is enough, so the gate spends the least it can.
pub const SMALL_DIFF_LINES: usize = 200;

/// Where the reviewer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerSource {
    /// The operator's hand-configured REVIEW role (`PERMAGENT_ROLE_REVIEW_*`).
    Configured,
    /// The recommender-derived best-fit REVIEW entry.
    Derived,
    /// Chosen here: the cheapest capable different-family model available.
    BestFit,
}

impl ReviewerSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReviewerSource::Configured => "configured",
            ReviewerSource::Derived => "derived",
            ReviewerSource::BestFit => "best-fit",
        }
    }
}

/// The chosen reviewer, with everything the goal card needs to say WHO reviewed
/// and why it was allowed to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewerPick {
    pub provider: String,
    pub model: String,
    /// Vendor family, or the provider id when the knowledge base has no row.
    pub family: String,
    /// Legacy author-family display. The contributor-set API records the sorted,
    /// comma-joined set here for compatibility. This display is never evidence
    /// from which contributor exclusions may be reconstructed.
    pub worker_family: String,
    pub source: ReviewerSource,
    /// THE property the gate rests on. False ⇒ the review still runs, but it is
    /// recorded as a same-family review and `warning` says so.
    pub cross_family: bool,
    /// Blended reference price (input + output per MTok); 0.0 for local.
    pub cost_hint_per_mtok: f64,
    /// Published input/output prices, when known — used to estimate one review.
    pub input_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
    /// Whether the knowledge base, or failing that the published inventory, had
    /// a price at all. False ⇒ the spend gate fails CLOSED (an unpriced model is
    /// not a free one).
    pub priced: bool,
    pub is_local: bool,
    /// One sentence for the card: how this reviewer was chosen.
    pub why: String,
    /// The diversity warning, when this review is not cross-family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

impl ReviewerPick {
    /// `provider/model` for logs and surfaces.
    pub fn label(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    /// Estimated USD for ONE review at the given token counts. `None` when the
    /// model is unpriced (the honest answer — not $0.00). Local is `Some(0.0)`.
    pub fn estimate_cost_usd(&self, input_tokens: u64, output_tokens: u64) -> Option<f64> {
        if self.is_local {
            return Some(0.0);
        }
        if !self.priced {
            return None;
        }
        Some(
            (input_tokens as f64 / 1_000_000.0) * self.input_usd_per_mtok
                + (output_tokens as f64 / 1_000_000.0) * self.output_usd_per_mtok,
        )
    }
}

/// The outcome of choosing a reviewer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ReviewerSelection {
    Reviewer(Box<ReviewerPick>),
    /// No model available can review this independently. The gate turns this
    /// into "Uncertain + parked" — never a Pass.
    Unavailable {
        reason: String,
    },
}

impl ReviewerSelection {
    pub fn pick(&self) -> Option<&ReviewerPick> {
        match self {
            ReviewerSelection::Reviewer(p) => Some(p),
            ReviewerSelection::Unavailable { .. } => None,
        }
    }
}

/// The family a (provider, model) pair belongs to. The knowledge base is the
/// authority; when it has no row the PROVIDER id stands in, normalized across
/// known declarative provider aliases (e.g. `custom_deepseek` → `deepseek`)
/// so reviewer independence never treats two spellings of the same vendor as
/// distinct families. Lowercased so the comparison is case-insensitive.
pub fn family_of(provider: &str, model: &str) -> String {
    match lookup_model(provider, model) {
        Some(k) => k.family.to_ascii_lowercase(),
        None => normalize_provider_family(provider, model),
    }
}

fn normalize_provider_family(provider: &str, model: &str) -> String {
    let p = provider.trim().to_ascii_lowercase();
    let m = model.trim().to_ascii_lowercase();
    if p == "custom_deepseek" || p == "deepseek" || m.starts_with("deepseek-") {
        return "deepseek".to_string();
    }
    p
}

/// Complete native contributor history, or history whose completeness/families
/// cannot be established. Callers must obtain this from protected physical-call
/// evidence, never model arguments or the latest worker route alone.
#[derive(Debug, Clone, Copy)]
pub enum ContributorFamilies<'a> {
    /// An empty set is valid only with native proof of no model editing
    /// contributors; absent history must be `Unknown` instead.
    Known(&'a BTreeSet<String>),
    Unknown,
}

/// A model family established by a knowledge row or an explicit KB alias.
/// Provider-id fallback, opaque runtime labels (including KB `ollama` rows),
/// and approximate local tag-prefix matches cannot prove the physical family
/// of an unknown model behind a proxy or alias.
pub fn known_physical_family_of(provider: &str, model: &str) -> Option<String> {
    let (row, confidence) = lookup_with_confidence(provider, model)?;
    let family = row.family.trim().to_ascii_lowercase();
    if confidence == LookupConfidence::FamilyEstimate || !physical_family_label(&family) {
        return None;
    }
    Some(family)
}

// These identify runtimes/transports or missing identity, not model producers.
fn physical_family_label(family: &str) -> bool {
    !matches!(
        family,
        "" | "ollama"
            | "local"
            | "openrouter"
            | "unknown"
            | "custom"
            | "proxy"
            | "openai-compatible"
            | "openai_compatible"
            | "vllm"
            | "llamacpp"
            | "llama.cpp"
            | "lmstudio"
            | "localai"
    )
}

/// Choose a reviewer independent of ALL contributors. Unlike the legacy API,
/// configured conflicts are not a fallback and unknown history fails closed.
/// This proves family exclusion only. Budget/runtime eligibility, empirical
/// local-model qualification, and rechecking the actual physical reviewer route
/// remain caller obligations before dispatch and before accepting a verdict.
pub fn select_reviewer_for_contributors(
    contributors: ContributorFamilies<'_>,
    configured: Option<&RoleModel>,
    derived: Option<&RoleModel>,
    available: &[AvailableModel],
    changed_lines: usize,
) -> ReviewerSelection {
    let ContributorFamilies::Known(families) = contributors else {
        return ReviewerSelection::Unavailable {
            reason: "complete trusted contributor family history is unavailable; an independent reviewer cannot be selected".into(),
        };
    };
    let families: BTreeSet<String> = families
        .iter()
        .map(|family| family.trim().to_ascii_lowercase())
        .collect();
    if families.iter().any(|family| !physical_family_label(family)) {
        return ReviewerSelection::Unavailable {
            reason: "trusted contributor history contains an unknown family; an independent reviewer cannot be selected".into(),
        };
    }
    let display = families.iter().cloned().collect::<Vec<_>>().join(",");
    let mut selection = select_reviewer_with_policy(
        FamilyPolicy {
            display: display.clone(),
            history_known: true,
            allow_configured_conflict: false,
            eligible: |provider: &str, model: &str| {
                !model_is_retired(provider, model)
                    && known_physical_family_of(provider, model)
                        .is_some_and(|family| !families.contains(&family))
            },
        },
        configured,
        derived,
        available,
        changed_lines,
    );
    match &mut selection {
        ReviewerSelection::Reviewer(pick) => {
            pick.cross_family = true; // Only the complete structured set proved this.
            pick.warning = None;
            pick.why = format!(
                "{}; known reviewer family {} is outside the complete contributor set [{}]",
                pick.why, pick.family, pick.worker_family
            );
        }
        ReviewerSelection::Unavailable { reason } => {
            *reason = format!(
                "no eligible known reviewer outside the complete contributor set [{display}] is available; the independent review could not run and the goal must remain parked"
            );
        }
    }
    selection
}

struct FamilyPolicy<F> {
    display: String,
    history_known: bool,
    allow_configured_conflict: bool,
    eligible: F,
}

/// The message recorded when nothing can review the work independently.
pub const NO_REVIEWER_AVAILABLE: &str =
    "no model from a family other than the worker's is available to review this work — \
     the independent review could not run, so the goal is not marked complete. Add a \
     model from another vendor (see `permagent packs recommend`), or turn the \
     independent review off for this project if you accept unreviewed completions.";

/// Anthropic API ids that 404 as of 2026-08. A configured REVIEW pin of one of
/// these was honouring the operator's mapping by calling a dead model, which
/// took the independent-review gate down (`claude-3-5-sonnet-20241022`).
/// Skipping them lets best-fit (or a live configured model) take over.
const RETIRED_ANTHROPIC_REVIEW_MODELS: &[&str] = &[
    "claude-3-5-sonnet-20241022",
    "claude-3-5-sonnet-20240620",
    "claude-3-5-haiku-20241022",
    "claude-3-opus-20240229",
    "claude-3-sonnet-20240229",
    "claude-3-haiku-20240307",
];

/// True when this (provider, model) will 404 if the reviewer actually calls it.
pub fn model_is_retired(provider: &str, model: &str) -> bool {
    provider.trim().eq_ignore_ascii_case("anthropic")
        && RETIRED_ANTHROPIC_REVIEW_MODELS
            .iter()
            .any(|id| id.eq_ignore_ascii_case(model.trim()))
}

/// What the published model inventory says about one exact `provider/model`
/// route, used only when the knowledge base has no row for it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct InventoryRouteFacts {
    /// Verified input/output USD per MTok, when some route carries a positive
    /// one. Contract-zero (self-hosted, subscription) and estimated prices are
    /// not counted as a price here.
    price: Option<(f64, f64)>,
    /// Every matching route is declared local.
    is_local: bool,
}

/// Pure: the inventory facts for `provider/model`, matched exactly on the
/// route or one of its merged aliases. `None` when no route matches. With
/// several matching routes the highest verified price is kept, so the spend
/// estimate can only err high.
fn inventory_route_facts(
    candidates: &[ModelCandidate],
    provider: &str,
    model: &str,
) -> Option<InventoryRouteFacts> {
    let label = format!("{provider}/{model}");
    let matched: Vec<&ModelCandidate> = candidates
        .iter()
        .filter(|c| {
            (c.provider_id == provider && c.requested_model == model) || c.aliases.contains(&label)
        })
        .collect();
    if matched.is_empty() {
        return None;
    }
    let price = matched
        .iter()
        .filter(|c| c.price_status == PriceStatus::Priced)
        .filter_map(|c| {
            let price = c.price.as_ref()?;
            Some((price.input?, price.output?))
        })
        .filter(|(input, output)| *input >= 0.0 && *output >= 0.0 && input + output > 0.0)
        .max_by(|(ai, ao), (bi, bo)| {
            (ai + ao)
                .partial_cmp(&(bi + bo))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    let is_local = matched.iter().all(|c| c.locality == AdapterLocality::Local);
    Some(InventoryRouteFacts { price, is_local })
}

/// Build a pick from a concrete (provider, model), resolving its family from
/// the knowledge base and its price from the knowledge base or, only when the
/// knowledge base has no row, from the published model inventory (the price
/// the coordinator roster shows). No published inventory ⇒ no inventory price.
fn pick_from(
    provider: &str,
    model: &str,
    worker_family: &str,
    source: ReviewerSource,
    why: String,
) -> ReviewerPick {
    let kb: Option<&'static ModelKnowledge> = lookup_model(provider, model);
    let inventory = if kb.is_none() {
        with_canonical_price(
            super::inventory::current_snapshot()
                .and_then(|snapshot| inventory_route_facts(snapshot.candidates(), provider, model)),
            canonical_price(provider, model),
        )
    } else {
        None
    };
    pick_from_sources(provider, model, worker_family, source, why, kb, inventory)
}

/// The model's published input/output USD per MTok from the canonical model
/// table (`providers::canonical`, which carries `published_prices.rs`), when
/// both are positive.
fn canonical_price(provider: &str, model: &str) -> Option<(f64, f64)> {
    let row = crate::providers::canonical::maybe_get_canonical_model(provider, model)?;
    match (row.cost.input, row.cost.output) {
        (Some(input), Some(output)) if input > 0.0 && output > 0.0 => Some((input, output)),
        _ => None,
    }
}

/// Pure: inventory facts with the canonical published price filled in where
/// the inventory has none (2026-11-08: MiniMax-M3.1-Flash and claude-opus-5-5
/// are priced in the canonical table but had no knowledge-base row or priced
/// inventory route, so the review escalation to them was refused as unpriced).
fn with_canonical_price(
    inventory: Option<InventoryRouteFacts>,
    canonical: Option<(f64, f64)>,
) -> Option<InventoryRouteFacts> {
    match (inventory, canonical) {
        (Some(facts), _) if facts.price.is_some() => Some(facts),
        (Some(facts), Some(price)) => Some(InventoryRouteFacts {
            price: Some(price),
            ..facts
        }),
        (None, Some(price)) => Some(InventoryRouteFacts {
            price: Some(price),
            is_local: false,
        }),
        (facts, None) => facts,
    }
}

/// Pure core of [`pick_from`]: the knowledge base row wins; inventory facts are
/// used only when it is absent.
fn pick_from_sources(
    provider: &str,
    model: &str,
    worker_family: &str,
    source: ReviewerSource,
    why: String,
    kb: Option<&'static ModelKnowledge>,
    inventory: Option<InventoryRouteFacts>,
) -> ReviewerPick {
    let family = family_of(provider, model);
    let cross_family = !family.is_empty() && family != worker_family;
    let warning = (!cross_family).then(|| {
        format!(
            "the reviewer ({provider}/{model}) is from the SAME model family as the worker \
             ({worker_family}) — this is not an independent cross-family review, and it is \
             recorded as such. Add a model from another vendor so the review is genuinely \
             independent."
        )
    });
    let (cost_hint_per_mtok, input_usd_per_mtok, output_usd_per_mtok, priced, is_local) =
        match (kb, inventory) {
            (Some(k), _) => (
                k.blended_cost_per_mtok(),
                k.input_usd_per_mtok,
                k.output_usd_per_mtok,
                true,
                k.is_local,
            ),
            (None, Some(facts)) => match facts.price {
                Some((input, output)) => (
                    if facts.is_local { 0.0 } else { input + output },
                    input,
                    output,
                    true,
                    facts.is_local,
                ),
                None => (0.0, 0.0, 0.0, false, facts.is_local),
            },
            (None, None) => (0.0, 0.0, 0.0, false, false),
        };
    ReviewerPick {
        provider: provider.to_string(),
        model: model.to_string(),
        family,
        worker_family: worker_family.to_string(),
        source,
        cross_family,
        cost_hint_per_mtok,
        input_usd_per_mtok,
        output_usd_per_mtok,
        priced,
        is_local,
        why,
        warning,
    }
}

/// Pure: choose the reviewer for one completed goal.
///
/// `worker` is the (provider, model) that produced the work — `None` when the
/// dispatch record did not capture it, in which case NO family can be proven
/// different and every candidate is treated as same-family (honest, and it makes
/// the card say so rather than claim independence it cannot show).
///
/// `changed_lines` scales the capability floor: a small change may be reviewed
/// by the cheap/local end of the ladder; a large one may not.
pub fn select_reviewer(
    worker: Option<(&str, &str)>,
    configured: Option<&RoleModel>,
    derived: Option<&RoleModel>,
    available: &[AvailableModel],
    changed_lines: usize,
) -> ReviewerSelection {
    let (worker_family, worker_known) = match worker {
        Some((p, m)) => (family_of(p, m), true),
        None => (String::new(), false),
    };
    select_reviewer_with_policy(
        FamilyPolicy {
            display: worker_family.clone(),
            history_known: worker_known,
            allow_configured_conflict: true,
            eligible: |provider: &str, model: &str| {
                worker_known && family_of(provider, model) != worker_family
            },
        },
        configured,
        derived,
        available,
        changed_lines,
    )
}

fn select_reviewer_with_policy(
    policy: FamilyPolicy<impl Fn(&str, &str) -> bool>,
    configured: Option<&RoleModel>,
    derived: Option<&RoleModel>,
    available: &[AvailableModel],
    changed_lines: usize,
) -> ReviewerSelection {
    let worker_family = policy.display;
    let worker_known = policy.history_known;
    let diverse = policy.eligible;

    // 1. The operator's explicit mapping wins — even same-family, which is then
    //    recorded (never silently rerouted, and never silently called independent).
    //    A retired id is not honoured: calling it 404s the gate.
    // Experiment control (G5a, 2026-10-14): PERMAGENT_REVIEW_PIN_STRICT=1 honours the configured REVIEW
    // role even when it shares the worker's family, so a worker-only substitution cannot also change the
    // reviewer. It is still recorded as NOT cross-family (pick_from computes that) with the warning.
    if review_pin_strict() {
        if let Some(rm) = configured {
            if !model_is_retired(&rm.provider, &rm.model) {
                return ReviewerSelection::Reviewer(Box::new(pick_from(
                    &rm.provider,
                    &rm.model,
                    &worker_family,
                    ReviewerSource::Configured,
                    "the model you mapped to the REVIEW role (strict pin: used regardless of the \
                     worker's family)"
                        .to_string(),
                )));
            }
        }
    }
    if let Some(rm) = configured {
        if !model_is_retired(&rm.provider, &rm.model) && diverse(&rm.provider, &rm.model) {
            return ReviewerSelection::Reviewer(Box::new(pick_from(
                &rm.provider,
                &rm.model,
                &worker_family,
                ReviewerSource::Configured,
                "the model you mapped to the REVIEW role, from a different family than the \
                 worker"
                    .to_string(),
            )));
        }
    }

    // 2. The recommender-derived REVIEW entry, when it is genuinely diverse.
    if let Some(rm) = derived {
        if !model_is_retired(&rm.provider, &rm.model) && diverse(&rm.provider, &rm.model) {
            return ReviewerSelection::Reviewer(Box::new(pick_from(
                &rm.provider,
                &rm.model,
                &worker_family,
                ReviewerSource::Derived,
                "the recommender's best-fit REVIEW model among the models you have, from a \
                 different family than the worker"
                    .to_string(),
            )));
        }
    }

    // 3. Cheapest capable different-family model the user actually has.
    let floor = if changed_lines <= SMALL_DIFF_LINES {
        REVIEWER_MIN_ORCHESTRATION
    } else {
        REVIEWER_STRONG_ORCHESTRATION
    };
    let mut candidates: Vec<(&AvailableModel, &'static ModelKnowledge)> = available
        .iter()
        .filter_map(|a| lookup_model(&a.provider, &a.model).map(|k| (a, k)))
        .filter(|(a, k)| diverse(&a.provider, &a.model) && k.orchestration_strength >= floor)
        .collect();
    // Cheapest first (local is 0.0 and wins outright); ties break to the stronger
    // model, then to the label so the choice is deterministic.
    candidates.sort_by(|(a, ka), (b, kb)| {
        ka.blended_cost_per_mtok()
            .partial_cmp(&kb.blended_cost_per_mtok())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                kb.orchestration_strength
                    .partial_cmp(&ka.orchestration_strength)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.label().cmp(&b.label()))
    });
    if let Some((a, k)) = candidates.first() {
        let size = if changed_lines <= SMALL_DIFF_LINES {
            "small"
        } else {
            "large"
        };
        let price = if k.is_local {
            "on-device, $0".to_string()
        } else {
            format!("${:.2}/MTok blended", k.blended_cost_per_mtok())
        };
        return ReviewerSelection::Reviewer(Box::new(pick_from(
            &a.provider,
            &a.model,
            &worker_family,
            ReviewerSource::BestFit,
            format!(
                "the cheapest different-family model you have that clears the \
                 {size}-change capability floor ({price})"
            ),
        )));
    }

    // 4. Last resort: an explicitly-configured reviewer that happens to share the
    //    author's family is still a second opinion, and honouring the operator's
    //    mapping beats refusing outright — but it is recorded as same-family.
    //    Retired ids are still skipped: a 404 is not a second opinion.
    if let Some(rm) = configured.filter(|_| policy.allow_configured_conflict) {
        if !model_is_retired(&rm.provider, &rm.model) {
            return ReviewerSelection::Reviewer(Box::new(pick_from(
                &rm.provider,
                &rm.model,
                &worker_family,
                ReviewerSource::Configured,
                "the model you mapped to the REVIEW role — no different-family model is \
                 available, so this review is not cross-family"
                    .to_string(),
            )));
        }
    }

    ReviewerSelection::Unavailable {
        reason: if worker_known {
            NO_REVIEWER_AVAILABLE.to_string()
        } else {
            format!(
                "the model that produced this work was not recorded, so no reviewer can be \
                 proven to come from a different family. {NO_REVIEWER_AVAILABLE}"
            )
        },
    }
}

/// Lane R63c: the cross-family candidate a REVIEW DISPATCH (`delegate` with
/// `worker_persona: "reviewer"`) escalates to when no dedicated review pin
/// decided it — the cheapest different-family model the user actually has
/// that clears the size-scaled capability floor ([`select_reviewer`]'s
/// BestFit step, with the configured and derived steps deliberately skipped).
///
/// Why not the derived map's REVIEW entry: the recommender picks REVIEW as the
/// *strongest* different-family verifier (`recommend::review_rank`), not the
/// cheapest capable one, so with an `ANTHROPIC_API_KEY` present it names
/// `claude-fable-5` — the priciest row in the knowledge base. M47 r63 s5
/// (`dschat`, every pack pinned to DeepSeek): the coordinator's reviewer
/// delegate ran five turns on `anthropic/claude-fable-5` for $1.97, ~85% of
/// the record's spend, for a one-line diff that `claude-haiku-4-5` clears the
/// small-change floor for. Review keeps its cross-family requirement (the
/// verification gate counts `reviewer_not_independent`); it just stops buying
/// the frontier model to satisfy it.
///
/// `None` when nothing different-family clears the floor, or the author is
/// unknown (no family can be proven different) — the caller's same-family
/// fallback then applies, honestly labeled.
///
/// Lane N3 (M48 r64 s5, ruling 2026-09-17): the reviewer delegate and the
/// reviewer mandate no longer call this. Its size-only floor read `git diff
/// HEAD`, which is 0 after an auto-land, so a complex change got the cheapest
/// reviewer; they now use `orchestrator::assign_delegate_reviewer`
/// (`recommend::assign_reviewer` over the goal's trunk-relative diff).
pub fn cheapest_cross_family_reviewer(
    author: Option<(&str, &str)>,
    available: &[AvailableModel],
    changed_lines: usize,
) -> Option<RoleModel> {
    select_reviewer(author, None, None, available, changed_lines)
        .pick()
        .filter(|pick| pick.cross_family)
        .map(|pick| RoleModel {
            provider: pick.provider.clone(),
            model: pick.model.clone(),
        })
}

// ── O3 (b1 forensics): reviewer reliability, per process ─────────────────────
//
// One reviewer twice answered with invented tool calls and no verdict (psf,
// sphinx); two others sent correct fixes back on findings the repository
// contradicted (sympy, sphinx). Ranking ignored all of it. This log keeps, per
// `provider/model`, what this process has seen a reviewer do, and demotes a
// reviewer with repeated bad replies below the others — the same shape as the
// planner demotion (`roadmap_plan::PlannerOutcomeLog`): a window of recent
// replies, demoted when enough of them were bad AND the latest was too, so a
// good reply lifts it.

/// What one reviewer reply turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerReplyOutcome {
    /// A readable verdict whose findings (if any) the host did not refute.
    Reliable,
    /// No readable verdict (O1).
    Unparseable,
    /// A readable verdict with at least one finding the host refuted (O2).
    FindingRefuted,
    /// An approval that a later verification or a revert contradicted.
    ApprovalContradicted,
}

impl ReviewerReplyOutcome {
    fn is_bad(self) -> bool {
        !matches!(self, ReviewerReplyOutcome::Reliable)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ReviewerReplyOutcome::Reliable => "reliable",
            ReviewerReplyOutcome::Unparseable => "unparseable",
            ReviewerReplyOutcome::FindingRefuted => "finding_refuted",
            ReviewerReplyOutcome::ApprovalContradicted => "approval_contradicted",
        }
    }
}

/// Replies a demotion looks back over (the planner's window).
pub const REVIEWER_OUTCOME_WINDOW: usize = 3;

/// Bad replies within [`REVIEWER_OUTCOME_WINDOW`] that demote a reviewer
/// whose latest reply was also bad.
pub const REVIEWER_DEMOTION_FAILURES: usize = 2;

/// One reviewer's record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReviewerRecord {
    /// The latest replies, oldest first, at most [`REVIEWER_OUTCOME_WINDOW`].
    pub recent: Vec<ReviewerReplyOutcome>,
    pub reliable: u64,
    pub unparseable: u64,
    pub findings_refuted: u64,
    pub approvals_contradicted: u64,
}

/// Every reviewer's record, keyed by `provider/model`.
#[derive(Debug, Clone, Default)]
pub struct ReviewerReliabilityLog {
    reviewers: std::collections::BTreeMap<String, ReviewerRecord>,
}

impl ReviewerReliabilityLog {
    pub fn record(&mut self, reviewer: &str, outcome: ReviewerReplyOutcome) {
        let entry = self.reviewers.entry(reviewer.to_string()).or_default();
        match outcome {
            ReviewerReplyOutcome::Reliable => entry.reliable += 1,
            ReviewerReplyOutcome::Unparseable => entry.unparseable += 1,
            ReviewerReplyOutcome::FindingRefuted => entry.findings_refuted += 1,
            ReviewerReplyOutcome::ApprovalContradicted => entry.approvals_contradicted += 1,
        }
        entry.recent.push(outcome);
        if entry.recent.len() > REVIEWER_OUTCOME_WINDOW {
            entry.recent.remove(0);
        }
    }

    /// `Some(evidence)` when `reviewer` is demoted: at least
    /// [`REVIEWER_DEMOTION_FAILURES`] of its last [`REVIEWER_OUTCOME_WINDOW`]
    /// replies were bad and the latest one was too. `None` for a reviewer
    /// with no record or a good latest reply.
    pub fn demotion(&self, reviewer: &str) -> Option<String> {
        let record = self.reviewers.get(reviewer)?;
        let bad = record.recent.iter().filter(|o| o.is_bad()).count();
        let latest_bad = record.recent.last().is_some_and(|o| o.is_bad());
        (bad >= REVIEWER_DEMOTION_FAILURES && latest_bad).then(|| {
            format!(
                "{bad} of its last {} review replies were unreliable ({}) and it has not given \
                 a reliable one since",
                record.recent.len(),
                record
                    .recent
                    .iter()
                    .map(|o| o.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }

    pub fn get(&self, reviewer: &str) -> Option<&ReviewerRecord> {
        self.reviewers.get(reviewer)
    }
}

static REVIEWER_RELIABILITY: std::sync::LazyLock<std::sync::Mutex<ReviewerReliabilityLog>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(ReviewerReliabilityLog::default()));

/// The key a reviewer's replies are recorded under.
pub fn reviewer_key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// Record one reviewer reply in this process's log, and log it.
pub fn record_reviewer_reply(provider: &str, model: &str, outcome: ReviewerReplyOutcome) {
    let key = reviewer_key(provider, model);
    let demoted = {
        let mut log = REVIEWER_RELIABILITY
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        log.record(&key, outcome);
        log.demotion(&key)
    };
    tracing::info!(
        target: "permagentd::orchestrator",
        reviewer = %key,
        outcome = outcome.as_str(),
        demoted = demoted.is_some(),
        "reviewer reply recorded"
    );
}

/// This process's demotion evidence for a reviewer, if it is demoted.
pub fn reviewer_demotion(provider: &str, model: &str) -> Option<String> {
    REVIEWER_RELIABILITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .demotion(&reviewer_key(provider, model))
}

/// Split `available` into the reviewers to rank first and the demoted ones
/// (with their evidence), using `demotion` (the live log's
/// [`reviewer_demotion`], or a test's). The caller ranks the preferred list
/// and falls back to the whole list only when nothing preferred qualifies —
/// "ranked below", never removed.
pub fn partition_by_reliability(
    available: &[AvailableModel],
    demotion: impl Fn(&str, &str) -> Option<String>,
) -> (Vec<AvailableModel>, Vec<(String, String)>) {
    let mut preferred = Vec::with_capacity(available.len());
    let mut demoted = Vec::new();
    for model in available {
        match demotion(&model.provider, &model.model) {
            Some(why) => demoted.push((reviewer_key(&model.provider, &model.model), why)),
            None => preferred.push(model.clone()),
        }
    }
    (preferred, demoted)
}

// ── O3: a raised floor for contract-bearing auto-land reviews ────────────────
//
// pylint-4970: a 0.62-agentic reviewer approved a wrong fix on a goal that
// carried the original task contract and landed with no human in the loop.
// When the review is the last check before an unattended landing of a goal
// held to the original task, its reviewer must clear one complexity tier
// above what the diff alone calls for. Configurable; recorded on the review.

/// Config key (env or config): turn the one-tier raise off with
/// `false`/`0`/`off`/`no`. On by default.
pub const REVIEW_CONTRACT_FLOOR_RAISE_KEY: &str = "PERMAGENT_REVIEW_CONTRACT_FLOOR_RAISE";

/// Whether the contract floor raise is on ([`REVIEW_CONTRACT_FLOOR_RAISE_KEY`]).
pub fn contract_floor_raise_enabled() -> bool {
    super::review_gate::switch_is_on(REVIEW_CONTRACT_FLOOR_RAISE_KEY)
}

/// The tier one above `base` (COMPLEX stays COMPLEX).
pub fn raised_review_tier(
    base: super::recommend::ReviewComplexity,
) -> super::recommend::ReviewComplexity {
    use super::recommend::ReviewComplexity;
    match base {
        ReviewComplexity::Routine => ReviewComplexity::Moderate,
        ReviewComplexity::Moderate | ReviewComplexity::Complex => ReviewComplexity::Complex,
    }
}

/// Which review floor applied and why — recorded on the review.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewerFloorDecision {
    /// What the diff alone calls for.
    pub base: super::recommend::ReviewComplexity,
    /// What the reviewer was held to.
    pub applied: super::recommend::ReviewComplexity,
    pub floor: f64,
    pub raised: bool,
    pub why: String,
}

impl ReviewerFloorDecision {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// Pure: the floor a goal's reviewer is held to. Raised one tier over `base`
/// only when the goal carries the original task contract AND the review is
/// the last gate before an unattended landing AND the raise is enabled.
pub fn reviewer_floor_for_goal(
    base: super::recommend::ReviewComplexity,
    carries_task_contract: bool,
    auto_lands_on_approval: bool,
    raise_enabled: bool,
) -> ReviewerFloorDecision {
    let raise = carries_task_contract && auto_lands_on_approval && raise_enabled;
    let applied = if raise {
        raised_review_tier(base)
    } else {
        base
    };
    let why = if raise {
        format!(
            "the goal carries the original task contract and lands on this approval with no \
             human review, so the reviewer is held one tier above the diff's {} review ({} \
             instead); {REVIEW_CONTRACT_FLOOR_RAISE_KEY}=off disables this",
            base.as_str(),
            applied.as_str()
        )
    } else if !carries_task_contract {
        format!(
            "default {} floor: the goal carries no task contract",
            base.as_str()
        )
    } else if !auto_lands_on_approval {
        format!(
            "default {} floor: an approval does not land the goal unattended",
            base.as_str()
        )
    } else {
        format!(
            "default {} floor: {REVIEW_CONTRACT_FLOOR_RAISE_KEY} is off",
            base.as_str()
        )
    };
    ReviewerFloorDecision {
        base,
        applied,
        floor: applied.floor(),
        raised: raise && applied != base,
        why,
    }
}

// ── Spend, failed closed ─────────────────────────────────────────────────────

/// Whether the review may be paid for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum SpendDecision {
    Allow,
    /// The review must NOT run. The gate records Uncertain and parks — a spend
    /// refusal is never an approval.
    Refuse {
        reason: String,
    },
}

impl SpendDecision {
    pub fn refused(&self) -> Option<&str> {
        match self {
            SpendDecision::Allow => None,
            SpendDecision::Refuse { reason } => Some(reason),
        }
    }
}

/// Pure: may this review be paid for?
///
/// - a local model is $0 and always allowed (it cannot move a spend cap);
/// - an UNPRICED cloud model is REFUSED — billing it as $0.00 would make the cap
///   unenforceable, so the gate fails closed rather than spending blind;
/// - a Gate or Hard budget band refuses — the caps already say stop.
///
/// A Soft band proceeds: it is an alert, not a stop.
pub fn reviewer_spend_gate(pick: &ReviewerPick, verdict: &BudgetVerdict) -> SpendDecision {
    if pick.is_local {
        return SpendDecision::Allow;
    }
    if !pick.priced {
        return SpendDecision::Refuse {
            reason: format!(
                "the reviewer ({}) has no published price (no price in the knowledge base or \
                 the configured inventory), so its spend cannot be counted against the cap — \
                 the review is refused rather than billed as $0.00. Add the model to the \
                 pricing knowledge base, or map the REVIEW role to a priced or on-device \
                 model.",
                pick.label()
            ),
        };
    }
    match verdict.band {
        BudgetBand::Gate => SpendDecision::Refuse {
            reason: format!(
                "the {} budget has reached its gate at ${:.2} (spent ${:.2}) — the \
                 independent review is not started until you raise it.",
                verdict.scope.word(),
                verdict.crossed,
                verdict.spent
            ),
        },
        BudgetBand::Hard => SpendDecision::Refuse {
            reason: format!(
                "the {} budget hard stop at ${:.2} has been reached (spent ${:.2}) — the \
                 independent review is not started.",
                verdict.scope.word(),
                verdict.crossed,
                verdict.spent
            ),
        },
        BudgetBand::Ok | BudgetBand::Soft => SpendDecision::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cost_router::budget::{BudgetConfig, BudgetScope};
    use crate::cost_router::knowledge::KNOWN_MODELS;

    fn rm(provider: &str, model: &str) -> RoleModel {
        RoleModel {
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }

    fn contributor_set(families: &[&str]) -> BTreeSet<String> {
        families
            .iter()
            .map(|family| (*family).to_string())
            .collect()
    }

    #[test]
    fn contributor_set_excludes_both_authors_on_all_selection_paths() {
        let families = contributor_set(&["anthropic", "openai"]);
        let available: Vec<AvailableModel> = KNOWN_MODELS
            .iter()
            .map(|model| AvailableModel::new(model.provider, model.model))
            .collect();
        let selection = select_reviewer_for_contributors(
            ContributorFamilies::Known(&families),
            Some(&rm("anthropic", "claude-sonnet-5")),
            Some(&rm("openai", "gpt-5.4-mini")),
            &available,
            10,
        );
        let pick = selection
            .pick()
            .expect("an unrelated capable family exists");
        assert!(!families.contains(&pick.family));
        assert_eq!(pick.source, ReviewerSource::BestFit);
        assert_eq!(pick.worker_family, "anthropic,openai");
        assert!(pick.cross_family);
    }

    #[test]
    fn contributor_set_conflicting_explicit_pin_cannot_be_a_last_resort() {
        let families = contributor_set(&["openai"]);
        let selection = select_reviewer_for_contributors(
            ContributorFamilies::Known(&families),
            Some(&rm("openai", "gpt-5.4-mini")),
            None,
            &[],
            10,
        );
        assert!(matches!(selection, ReviewerSelection::Unavailable { .. }));
    }

    #[test]
    fn contributor_set_refuses_unknown_history_even_with_explicit_reviewer() {
        let selection = select_reviewer_for_contributors(
            ContributorFamilies::Unknown,
            Some(&rm("anthropic", "claude-sonnet-5")),
            None,
            &[],
            10,
        );
        assert!(matches!(selection, ReviewerSelection::Unavailable { .. }));
    }

    #[test]
    fn contributor_set_refuses_proxy_provider_fallback_and_approximate_alias_family() {
        assert_eq!(
            known_physical_family_of("openrouter", "mystery-model"),
            None
        );
        assert_eq!(
            known_physical_family_of("ollama", "qwen3:unproven-custom-tag"),
            None
        );
        let families = contributor_set(&["openai"]);
        let selection = select_reviewer_for_contributors(
            ContributorFamilies::Known(&families),
            Some(&rm("openrouter", "mystery-model")),
            Some(&rm("ollama", "qwen3:unproven-custom-tag")),
            &[AvailableModel::new("openrouter", "mystery-model")],
            10,
        );
        assert!(matches!(selection, ReviewerSelection::Unavailable { .. }));
    }

    #[test]
    fn contributor_set_no_eligible_available_family_parks() {
        let available: Vec<AvailableModel> = KNOWN_MODELS
            .iter()
            .map(|model| AvailableModel::new(model.provider, model.model))
            .collect();
        let families: BTreeSet<String> = KNOWN_MODELS
            .iter()
            .map(|model| model.family.to_ascii_lowercase())
            .collect();
        assert!(matches!(
            select_reviewer_for_contributors(
                ContributorFamilies::Known(&families),
                None,
                None,
                &available,
                10
            ),
            ReviewerSelection::Unavailable { .. }
        ));
    }

    #[test]
    fn contributor_set_current_known_local_below_capability_floor_is_refused() {
        let families = contributor_set(&["anthropic", "openai"]);
        let local = lookup_model("qwen38_split", "qwen3.8-27b")
            .expect("the current local split model has a KB row");
        assert!(local.is_local);
        assert!(local.orchestration_strength < REVIEWER_MIN_ORCHESTRATION);
        assert_eq!(
            known_physical_family_of(local.provider, local.model),
            Some("qwen".into())
        );
        assert!(matches!(
            select_reviewer_for_contributors(
                ContributorFamilies::Known(&families),
                None,
                None,
                &[AvailableModel::new(local.provider, local.model)],
                10,
            ),
            ReviewerSelection::Unavailable { .. }
        ));
    }

    #[test]
    fn local_split_identity_allows_cross_family_review_but_not_unknown_aliases() {
        assert_eq!(
            known_physical_family_of("local_code_split", "local-code-split"),
            Some("openbmb".into())
        );
        assert_eq!(
            known_physical_family_of("local_code_split", "unknown"),
            None
        );
        let families = contributor_set(&["openbmb"]);
        assert!(select_reviewer_for_contributors(
            ContributorFamilies::Known(&families),
            Some(&rm("openai", "gpt-5.4-mini")),
            None,
            &[],
            10,
        )
        .pick()
        .is_some());
    }

    #[test]
    fn contributor_set_opaque_runtime_kb_family_never_proves_independence() {
        assert!(lookup_model("ollama", "qwen3-coder").is_some());
        assert_eq!(known_physical_family_of("ollama", "qwen3-coder"), None);
        let families = contributor_set(&["openai"]);
        assert!(matches!(
            select_reviewer_for_contributors(
                ContributorFamilies::Known(&families),
                Some(&rm("ollama", "qwen3-coder")),
                None,
                &[],
                10,
            ),
            ReviewerSelection::Unavailable { .. }
        ));
        let opaque_contributor = contributor_set(&["ollama"]);
        assert!(matches!(
            select_reviewer_for_contributors(
                ContributorFamilies::Known(&opaque_contributor),
                Some(&rm("openai", "gpt-5.4-mini")),
                None,
                &[],
                10,
            ),
            ReviewerSelection::Unavailable { .. }
        ));
    }

    #[test]
    fn contributor_set_known_empty_is_distinct_from_unknown_or_malformed_history() {
        let families = BTreeSet::new();
        assert!(select_reviewer_for_contributors(
            ContributorFamilies::Known(&families),
            Some(&rm("openai", "gpt-5.4-mini")),
            None,
            &[],
            10,
        )
        .pick()
        .is_some());
        let malformed = contributor_set(&[""]);
        assert!(select_reviewer_for_contributors(
            ContributorFamilies::Known(&malformed),
            Some(&rm("openai", "gpt-5.4-mini")),
            None,
            &[],
            10,
        )
        .pick()
        .is_none());
    }

    /// Two KB rows from DIFFERENT families, so the tests never hard-code a
    /// vendor: whatever the knowledge base actually ships, pick one row and the
    /// first row whose family differs.
    fn two_families() -> (&'static ModelKnowledge, &'static ModelKnowledge) {
        let a = KNOWN_MODELS.first().expect("knowledge base is not empty");
        let b = KNOWN_MODELS
            .iter()
            .find(|m| m.family != a.family)
            .expect("knowledge base has at least two families");
        (a, b)
    }

    fn a_local() -> Option<&'static ModelKnowledge> {
        KNOWN_MODELS.iter().find(|m| m.is_local)
    }

    #[test]
    fn family_falls_back_to_the_provider_when_the_model_is_unknown() {
        assert_eq!(family_of("Someco", "who-knows-1"), "someco");
    }

    #[test]
    fn configured_cross_family_reviewer_wins() {
        let (worker, reviewer) = two_families();
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            Some(&rm(reviewer.provider, reviewer.model)),
            None,
            &[],
            50,
        );
        let pick = sel.pick().expect("a reviewer");
        assert_eq!(pick.source, ReviewerSource::Configured);
        assert!(pick.cross_family, "must be recorded as cross-family");
        assert_ne!(pick.family, pick.worker_family);
        assert!(pick.warning.is_none());
    }

    #[test]
    fn a_retired_configured_reviewer_is_skipped_so_best_fit_can_run() {
        let worker = lookup_model("openai", "gpt-5.4-mini").expect("gpt-5.4-mini is in the KB");
        let available: Vec<AvailableModel> = KNOWN_MODELS
            .iter()
            .map(|m| AvailableModel::new(m.provider, m.model))
            .collect();
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            Some(&rm("anthropic", "claude-3-5-sonnet-20241022")),
            None,
            &available,
            10,
        );
        let pick = sel.pick().expect("best-fit must replace the dead pin");
        assert_ne!(pick.model, "claude-3-5-sonnet-20241022");
        assert_eq!(pick.source, ReviewerSource::BestFit);
        assert!(pick.cross_family);
    }

    #[test]
    fn a_retired_configured_reviewer_with_no_alternative_is_unavailable() {
        let worker = lookup_model("openai", "gpt-5.4-mini").expect("gpt-5.4-mini is in the KB");
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            Some(&rm("anthropic", "claude-3-5-sonnet-20241022")),
            None,
            &[],
            10,
        );
        assert!(
            matches!(sel, ReviewerSelection::Unavailable { .. }),
            "a 404 pin must not be called as a last resort, got {sel:?}"
        );
    }

    #[test]
    fn derived_review_entry_is_used_when_nothing_is_configured() {
        let (worker, reviewer) = two_families();
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            None,
            Some(&rm(reviewer.provider, reviewer.model)),
            &[],
            50,
        );
        let pick = sel.pick().expect("a reviewer");
        assert_eq!(pick.source, ReviewerSource::Derived);
        assert!(pick.cross_family);
    }

    #[test]
    fn same_family_configured_reviewer_is_honoured_but_never_called_independent() {
        let (worker, _) = two_families();
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            Some(&rm(worker.provider, worker.model)),
            None,
            &[],
            50,
        );
        let pick = sel.pick().expect("a reviewer");
        assert!(
            !pick.cross_family,
            "same family must not read as independent"
        );
        assert!(pick.warning.is_some(), "and it must say so");
    }

    #[test]
    fn best_fit_picks_the_cheapest_capable_different_family_model() {
        let (worker, _) = two_families();
        let worker_family = family_of(worker.provider, worker.model);
        let available: Vec<AvailableModel> = KNOWN_MODELS
            .iter()
            .map(|m| AvailableModel::new(m.provider, m.model))
            .collect();
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            None,
            None,
            &available,
            10,
        );
        let pick = sel.pick().expect("a reviewer");
        assert_eq!(pick.source, ReviewerSource::BestFit);
        assert!(pick.cross_family);
        assert_ne!(pick.family, worker_family);

        // Nothing eligible is cheaper than what was chosen.
        let cheapest = KNOWN_MODELS
            .iter()
            .filter(|m| {
                family_of(m.provider, m.model) != worker_family
                    && m.orchestration_strength >= REVIEWER_MIN_ORCHESTRATION
            })
            .map(|m| m.blended_cost_per_mtok())
            .fold(f64::INFINITY, f64::min);
        assert!((pick.cost_hint_per_mtok - cheapest).abs() < 1e-9);
    }

    /// Lane R63c (M47 r63 s5): a DeepSeek author with the Anthropic line
    /// available. The derived map's REVIEW entry is the strongest
    /// different-family verifier (`claude-fable-5`); the review DISPATCH
    /// candidate must instead be the cheapest different-family model that
    /// clears the size-scaled floor — never the frontier row for a one-line
    /// diff, and still never the author's own family.
    #[test]
    fn the_review_dispatch_candidate_is_the_cheapest_capable_cross_family_model_not_the_strongest()
    {
        let author = ("custom_deepseek", "deepseek-chat");
        let available = vec![
            AvailableModel::new("custom_deepseek", "deepseek-chat"),
            AvailableModel::new("anthropic", "claude-fable-5"),
            AvailableModel::new("anthropic", "claude-sonnet-5"),
            AvailableModel::new("anthropic", "claude-haiku-4-5-20251001"),
        ];
        let cheapest_price = |floor: f64| {
            available
                .iter()
                .filter_map(|a| lookup_model(&a.provider, &a.model))
                .filter(|k| k.family != "deepseek" && k.orchestration_strength >= floor)
                .map(|k| k.blended_cost_per_mtok())
                .fold(f64::INFINITY, f64::min)
        };

        let small = cheapest_cross_family_reviewer(Some(author), &available, 1)
            .expect("a cross-family model clears the small-change floor");
        assert_ne!(
            small.model, "claude-fable-5",
            "never the frontier row by default"
        );
        assert_ne!(family_of(&small.provider, &small.model), "deepseek");
        let small_kb = lookup_model(&small.provider, &small.model).expect("known");
        assert!(
            (small_kb.blended_cost_per_mtok() - cheapest_price(REVIEWER_MIN_ORCHESTRATION)).abs()
                < 1e-9
        );

        let large = cheapest_cross_family_reviewer(Some(author), &available, SMALL_DIFF_LINES + 1)
            .expect("a cross-family model clears the large-change floor");
        let large_kb = lookup_model(&large.provider, &large.model).expect("known");
        assert!(large_kb.orchestration_strength >= REVIEWER_STRONG_ORCHESTRATION);
        assert!(
            (large_kb.blended_cost_per_mtok() - cheapest_price(REVIEWER_STRONG_ORCHESTRATION))
                .abs()
                < 1e-9
        );
        assert_ne!(large.model, "claude-fable-5");

        // Only the author's own family available ⇒ no cross-family candidate
        // (the caller's honestly-labeled same-family fallback applies).
        assert_eq!(
            cheapest_cross_family_reviewer(
                Some(author),
                &[AvailableModel::new("custom_deepseek", "deepseek-chat")],
                1
            ),
            None
        );
        // Unknown author ⇒ nothing can be proven cross-family.
        assert_eq!(cheapest_cross_family_reviewer(None, &available, 1), None);
    }

    #[test]
    fn a_large_change_raises_the_capability_floor() {
        let (worker, _) = two_families();
        let worker_family = family_of(worker.provider, worker.model);
        let available: Vec<AvailableModel> = KNOWN_MODELS
            .iter()
            .map(|m| AvailableModel::new(m.provider, m.model))
            .collect();
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            None,
            None,
            &available,
            SMALL_DIFF_LINES + 1,
        );
        let pick = sel.pick().expect("a reviewer");
        let kb = lookup_model(&pick.provider, &pick.model).expect("known");
        assert!(
            kb.orchestration_strength >= REVIEWER_STRONG_ORCHESTRATION,
            "a large change must not be reviewed below the strong floor"
        );
        assert_ne!(pick.family, worker_family);
    }

    #[test]
    fn no_different_family_model_is_unavailable_not_a_pass() {
        let (worker, _) = two_families();
        let available = vec![AvailableModel::new(worker.provider, worker.model)];
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            None,
            None,
            &available,
            50,
        );
        assert!(matches!(sel, ReviewerSelection::Unavailable { .. }));
    }

    #[test]
    fn an_unrecorded_worker_model_can_never_be_proven_cross_family() {
        let available: Vec<AvailableModel> = KNOWN_MODELS
            .iter()
            .map(|m| AvailableModel::new(m.provider, m.model))
            .collect();
        let sel = select_reviewer(None, None, None, &available, 50);
        match sel {
            ReviewerSelection::Unavailable { reason } => {
                assert!(reason.contains("not recorded"));
            }
            ReviewerSelection::Reviewer(p) => {
                panic!("must not claim a reviewer: {}", p.label())
            }
        }
    }

    // ── Spend, failed closed ────────────────────────────────────────────────

    fn verdict(band: BudgetBand) -> BudgetVerdict {
        BudgetVerdict {
            band,
            scope: BudgetScope::Task,
            spent: 9.0,
            crossed: 5.0,
            unpriced_calls: 0,
        }
    }

    fn priced_pick(priced: bool, is_local: bool) -> ReviewerPick {
        ReviewerPick {
            provider: "p".into(),
            model: "m".into(),
            family: "f".into(),
            worker_family: "g".into(),
            source: ReviewerSource::BestFit,
            cross_family: true,
            cost_hint_per_mtok: 1.0,
            input_usd_per_mtok: 1.0,
            output_usd_per_mtok: 3.0,
            priced,
            is_local,
            why: String::new(),
            warning: None,
        }
    }

    #[test]
    fn an_unpriced_cloud_reviewer_is_refused_not_billed_as_zero() {
        let d = reviewer_spend_gate(&priced_pick(false, false), &verdict(BudgetBand::Ok));
        assert!(d.refused().expect("refused").contains("no published price"));
    }

    #[test]
    fn a_local_reviewer_runs_even_at_a_hard_stop() {
        assert_eq!(
            reviewer_spend_gate(&priced_pick(false, true), &verdict(BudgetBand::Hard)),
            SpendDecision::Allow
        );
    }

    #[test]
    fn a_gated_or_stopped_budget_refuses_the_review() {
        for band in [BudgetBand::Gate, BudgetBand::Hard] {
            assert!(
                reviewer_spend_gate(&priced_pick(true, false), &verdict(band))
                    .refused()
                    .is_some(),
                "{band:?} must refuse"
            );
        }
    }

    #[test]
    fn a_soft_alert_still_lets_the_review_run() {
        for band in [BudgetBand::Ok, BudgetBand::Soft] {
            assert_eq!(
                reviewer_spend_gate(&priced_pick(true, false), &verdict(band)),
                SpendDecision::Allow
            );
        }
    }

    #[test]
    fn one_review_is_estimated_in_dollars_or_honestly_not_at_all() {
        let priced = priced_pick(true, false);
        let est = priced.estimate_cost_usd(20_000, 500).expect("priced");
        // 20k in at $1/MTok + 500 out at $3/MTok.
        assert!((est - (0.02 + 0.0015)).abs() < 1e-9, "got {est}");
        assert_eq!(
            priced_pick(false, false).estimate_cost_usd(20_000, 500),
            None
        );
        assert_eq!(
            priced_pick(false, true).estimate_cost_usd(20_000, 500),
            Some(0.0)
        );
    }

    #[test]
    fn the_default_budget_config_is_not_needed_to_allow_a_local_review() {
        let cfg = BudgetConfig::default();
        let v = crate::cost_router::budget::budget_verdict(0.0, 0.0, &cfg);
        assert_eq!(
            reviewer_spend_gate(&priced_pick(false, true), &v),
            SpendDecision::Allow
        );
    }

    // ── D2: the inventory prices a reviewer the knowledge base does not ─────

    const INVENTORY_ONLY_PROVIDER: &str = "inventory-only-vendor";

    fn inventory_route(
        provider: &str,
        model: &str,
        price: Option<(f64, f64)>,
        locality: crate::providers::base::AdapterLocality,
    ) -> ModelCandidate {
        use crate::cost_router::inventory::{Availability, CandidatePrice, ProviderKind};
        use crate::providers::base::{AdapterAuth, AdapterLocality, BillingClass};
        let local = locality == AdapterLocality::Local;
        ModelCandidate {
            candidate_id: format!("test:{provider}/{model}"),
            provider_id: provider.to_string(),
            provider_kind: if local {
                ProviderKind::Local
            } else {
                ProviderKind::Native
            },
            is_declarative: false,
            adapter_registered: true,
            endpoint_ref: None,
            requested_model: model.to_string(),
            served_model_observed: None,
            aliases: Vec::new(),
            price: price.map(|(input, output)| CandidatePrice {
                input: Some(input),
                output: Some(output),
                cache_read: None,
                cache_write: None,
                reasoning: None,
                snapshot_id: "test".to_string(),
            }),
            price_status: if price.is_some() {
                PriceStatus::Priced
            } else {
                PriceStatus::Unpriced
            },
            billing: if local {
                BillingClass::SelfHosted
            } else {
                BillingClass::MeteredApi
            },
            locality,
            auth_mode: if local {
                AdapterAuth::Keyless
            } else {
                AdapterAuth::ApiKey
            },
            configured: true,
            authenticated: Some(true),
            availability: Availability::Unknown,
            availability_observed_at: None,
            context_limit: None,
            supports_tools: None,
            tool_support_evidence: None,
            model_enforceable: true,
            role_evidence: None,
            sources: Vec::new(),
        }
    }

    fn pick_with_inventory(routes: &[ModelCandidate], model: &str) -> ReviewerPick {
        assert!(
            lookup_model(INVENTORY_ONLY_PROVIDER, model).is_none(),
            "the test route must have no knowledge-base row"
        );
        pick_from_sources(
            INVENTORY_ONLY_PROVIDER,
            model,
            "otherco",
            ReviewerSource::Configured,
            String::new(),
            None,
            inventory_route_facts(routes, INVENTORY_ONLY_PROVIDER, model),
        )
    }

    #[test]
    fn a_kb_unrated_reviewer_priced_by_the_inventory_is_allowed_at_the_inventory_price() {
        let routes = vec![inventory_route(
            INVENTORY_ONLY_PROVIDER,
            "priced-1",
            Some((0.15, 0.60)),
            crate::providers::base::AdapterLocality::Remote,
        )];
        let pick = pick_with_inventory(&routes, "priced-1");
        assert!(pick.priced && !pick.is_local);
        assert!((pick.cost_hint_per_mtok - 0.75).abs() < 1e-9, "{pick:?}");
        assert_eq!(
            reviewer_spend_gate(&pick, &verdict(BudgetBand::Ok)),
            SpendDecision::Allow
        );
        let one_mtok_each = pick
            .estimate_cost_usd(1_000_000, 1_000_000)
            .expect("priced");
        assert!((one_mtok_each - 0.75).abs() < 1e-9, "got {one_mtok_each}");
    }

    #[test]
    fn a_reviewer_priced_by_neither_source_is_still_refused_naming_both() {
        let routes = vec![
            inventory_route(
                INVENTORY_ONLY_PROVIDER,
                "priced-1",
                Some((0.15, 0.60)),
                crate::providers::base::AdapterLocality::Remote,
            ),
            inventory_route(
                INVENTORY_ONLY_PROVIDER,
                "unpriced-1",
                None,
                crate::providers::base::AdapterLocality::Remote,
            ),
        ];
        // Listed but unpriced, and not listed at all: another route's price
        // never transfers.
        for model in ["unpriced-1", "absent-1"] {
            let pick = pick_with_inventory(&routes, model);
            assert!(!pick.priced, "{model}");
            let decision = reviewer_spend_gate(&pick, &verdict(BudgetBand::Ok));
            let reason = decision.refused().expect("refused");
            assert!(
                reason.contains("no price in the knowledge base or the configured inventory"),
                "{reason}"
            );
        }
    }

    #[test]
    fn a_kb_unrated_local_reviewer_from_the_inventory_stays_allowed() {
        let routes = vec![inventory_route(
            INVENTORY_ONLY_PROVIDER,
            "local-1",
            Some((0.0, 0.0)),
            crate::providers::base::AdapterLocality::Local,
        )];
        let pick = pick_with_inventory(&routes, "local-1");
        assert!(pick.is_local);
        assert_eq!(pick.cost_hint_per_mtok, 0.0);
        assert_eq!(
            reviewer_spend_gate(&pick, &verdict(BudgetBand::Hard)),
            SpendDecision::Allow
        );
        assert_eq!(pick.estimate_cost_usd(20_000, 500), Some(0.0));
    }

    // ── O3: reviewer reliability and the contract floor ─────────────────────

    #[test]
    fn o3_repeated_unparseable_replies_rank_a_reviewer_below_a_reliable_one_until_it_recovers() {
        let mut log = ReviewerReliabilityLog::default();
        let flaky = reviewer_key("vendor-a", "small-1");
        let steady = reviewer_key("vendor-b", "mid-1");
        log.record(&flaky, ReviewerReplyOutcome::Unparseable);
        assert!(
            log.demotion(&flaky).is_none(),
            "one bad reply does not demote"
        );
        log.record(&flaky, ReviewerReplyOutcome::Unparseable);
        log.record(&steady, ReviewerReplyOutcome::Reliable);
        let why = log
            .demotion(&flaky)
            .expect("two bad replies in the window demote");
        assert!(why.contains("unparseable"), "{why}");
        assert!(log.demotion(&steady).is_none());

        let available = vec![
            AvailableModel::new("vendor-a", "small-1"),
            AvailableModel::new("vendor-b", "mid-1"),
        ];
        let (preferred, demoted) =
            partition_by_reliability(&available, |p, m| log.demotion(&reviewer_key(p, m)));
        assert_eq!(preferred, vec![AvailableModel::new("vendor-b", "mid-1")]);
        assert_eq!(demoted.len(), 1);
        assert_eq!(demoted[0].0, flaky);

        // A refuted finding is as bad as an unreadable reply.
        let mut refuting = ReviewerReliabilityLog::default();
        refuting.record(&steady, ReviewerReplyOutcome::FindingRefuted);
        refuting.record(&steady, ReviewerReplyOutcome::FindingRefuted);
        assert!(refuting.demotion(&steady).is_some());

        // A reliable reply lifts the demotion; the counts are kept.
        log.record(&flaky, ReviewerReplyOutcome::Reliable);
        assert!(log.demotion(&flaky).is_none(), "a good reply recovers it");
        let (preferred, demoted) =
            partition_by_reliability(&available, |p, m| log.demotion(&reviewer_key(p, m)));
        assert_eq!(preferred.len(), 2);
        assert!(demoted.is_empty());
        assert_eq!(log.get(&flaky).expect("recorded").unparseable, 2);
    }

    #[test]
    fn o3_contract_bearing_auto_land_goals_get_the_raised_floor_and_others_do_not() {
        use crate::cost_router::recommend::ReviewComplexity;
        let raised = reviewer_floor_for_goal(ReviewComplexity::Routine, true, true, true);
        assert_eq!(raised.applied, ReviewComplexity::Moderate);
        assert!(raised.raised);
        assert!(raised.floor > REVIEWER_MIN_ORCHESTRATION);
        assert!(raised.why.contains(REVIEW_CONTRACT_FLOOR_RAISE_KEY));

        for (contract, auto_lands, enabled) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            let d =
                reviewer_floor_for_goal(ReviewComplexity::Routine, contract, auto_lands, enabled);
            assert_eq!(d.applied, ReviewComplexity::Routine, "{d:?}");
            assert!(!d.raised);
            assert!(d.why.starts_with("default routine floor"), "{}", d.why);
        }
        // COMPLEX is already the top tier.
        let top = reviewer_floor_for_goal(ReviewComplexity::Complex, true, true, true);
        assert_eq!(top.applied, ReviewComplexity::Complex);
        assert!(!top.raised);
        assert_eq!(
            raised_review_tier(ReviewComplexity::Moderate),
            ReviewComplexity::Complex
        );
    }

    #[test]
    fn a_local_model_is_preferred_when_one_can_review_a_small_change() {
        let Some(local) = a_local() else { return };
        let worker = KNOWN_MODELS
            .iter()
            .find(|m| m.family != local.family)
            .expect("a non-local family");
        if local.orchestration_strength < REVIEWER_MIN_ORCHESTRATION {
            return; // no local model in the KB is a capable enough reviewer
        }
        let available = vec![
            AvailableModel::new(worker.provider, worker.model),
            AvailableModel::new(local.provider, local.model),
        ];
        let sel = select_reviewer(
            Some((worker.provider, worker.model)),
            None,
            None,
            &available,
            10,
        );
        let pick = sel.pick().expect("a reviewer");
        assert!(
            pick.is_local,
            "a $0 capable reviewer should win a small diff"
        );
    }
}

/// `PERMAGENT_REVIEW_PIN_STRICT=1|true|yes` → the configured REVIEW role is the reviewer regardless of the
/// worker's family (experiment control). Unset = the cross-family precedence above, unchanged.
pub fn review_pin_strict() -> bool {
    review_pin_strict_from(std::env::var("PERMAGENT_REVIEW_PIN_STRICT").ok().as_deref())
}

fn review_pin_strict_from(v: Option<&str>) -> bool {
    matches!(
        v.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes")
    )
}

#[cfg(test)]
mod review_pin_strict_tests {
    use super::*;

    #[test]
    fn strict_review_pin_parses_only_truthy_values() {
        assert!(review_pin_strict_from(Some("1")));
        assert!(review_pin_strict_from(Some(" TRUE ")));
        assert!(!review_pin_strict_from(Some("0")));
        assert!(!review_pin_strict_from(Some("")));
        assert!(!review_pin_strict_from(None));
    }

    /// 2026-11-08: a model with no knowledge-base row and no priced inventory
    /// route is priced from the canonical table; an inventory price wins.
    #[test]
    fn canonical_published_price_fills_a_missing_inventory_price() {
        let filled = with_canonical_price(None, Some((0.15, 0.60))).unwrap();
        assert_eq!(filled.price, Some((0.15, 0.60)));
        assert!(!filled.is_local);
        let unpriced = InventoryRouteFacts {
            price: None,
            is_local: false,
        };
        assert_eq!(
            with_canonical_price(Some(unpriced), Some((4.0, 20.0)))
                .unwrap()
                .price,
            Some((4.0, 20.0))
        );
        let priced = InventoryRouteFacts {
            price: Some((1.0, 2.0)),
            is_local: false,
        };
        assert_eq!(
            with_canonical_price(Some(priced), Some((4.0, 20.0)))
                .unwrap()
                .price,
            Some((1.0, 2.0))
        );
        assert!(with_canonical_price(None, None).is_none());
        let pick = pick_from_sources(
            "minimax",
            "MiniMax-M3.1-Flash",
            "deepseek",
            ReviewerSource::Derived,
            String::new(),
            None,
            with_canonical_price(None, Some((0.15, 0.60))),
        );
        assert!(pick.priced);
        assert_eq!(pick.output_usd_per_mtok, 0.60);
    }

    #[test]
    fn family_of_unifies_custom_deepseek_and_deepseek_aliases() {
        assert_eq!(
            family_of("custom_deepseek", "deepseek-reasoner"),
            "deepseek"
        );
        assert_eq!(family_of("deepseek", "deepseek-chat"), "deepseek");
        assert_eq!(family_of("custom_deepseek", "deepseek-chat"), "deepseek");
        assert_eq!(family_of("openrouter", "deepseek-reasoner"), "deepseek");
    }
}
