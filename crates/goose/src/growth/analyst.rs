//! The Grow analyst: which model reads the diagnosis, what it is told, and
//! how its call is paid for (investigation §8 steps 8–9; owner decision
//! §12.2).
//!
//! * **Model.** `growth_analyst_model`, a `provider/model` pair, defaulting to
//!   the strongest model available ([`DEFAULT_ANALYST_MODEL`]). When that
//!   provider is not connected the review falls back to the user's main model
//!   — and says so, on the review record and in the panel. A cheaper model
//!   standing in silently is the one outcome the owner ruled out.
//! * **Cap.** `growth_review_cap_usd`, default $1.00, covering the analyst and
//!   the Council together (`growth::spend`).
//! * **Accounting.** The call goes through the same reservation and
//!   cost-ledger path as every other background model call, never
//!   `complete_fast` (which the ledger cannot see, `base.rs`).

use crate::agents::reply_parts::AccountedFastCompletion;
use crate::config::Config;
use crate::conversation::message::Message;
use crate::model::ModelConfig;
use crate::providers::base::ProviderUsage;
use crate::session::session_manager::CallPurpose;
use crate::session::SessionManager;
use std::sync::Arc;

pub const MODEL_KEY: &str = "growth_analyst_model";
/// The strongest model available today (owner decision §12.2).
pub const DEFAULT_ANALYST_MODEL: &str = "anthropic/claude-fable-5-2";
pub const CAP_KEY: &str = "growth_review_cap_usd";
pub const DEFAULT_CAP_USD: f64 = 1.0;
/// The analyst's output allowance. A reply carries the diagnosis notes and up
/// to a dozen recommendations, each with a coding-agent prompt and a plan; at
/// Opus 5.5's $20/M this is $0.24 at worst, leaving the rest of a $1 cap for
/// the input and the Council.
pub const ANALYST_MAX_OUTPUT_TOKENS: u64 = 12_000;
/// The hidden background session the ledger attributes Grow's calls to.
pub const LEDGER_SESSION: &str = "Grow review";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRoute {
    pub provider: String,
    pub model: String,
}

impl std::fmt::Display for ModelRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.provider, self.model)
    }
}

/// `provider/model`, split on the FIRST slash: model ids may hold more.
pub fn parse_route(raw: &str) -> Option<ModelRoute> {
    let (provider, model) = raw.trim().split_once('/')?;
    let (provider, model) = (provider.trim(), model.trim());
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    Some(ModelRoute {
        provider: provider.to_string(),
        model: model.to_string(),
    })
}

/// The model a review will run on, and why it is not the configured one when
/// it is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalystRoute {
    pub route: ModelRoute,
    /// What `growth_analyst_model` asked for.
    pub requested: String,
    /// Present exactly when `route` is not what was requested.
    pub fallback: Option<String>,
}

/// Pure: resolve the analyst model from the configured value, which providers
/// are connected, and the user's main model.
pub fn resolve_route(
    requested: Option<&str>,
    is_configured: impl Fn(&str) -> bool,
    main: Option<ModelRoute>,
) -> Result<AnalystRoute, String> {
    let requested = requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_ANALYST_MODEL)
        .to_string();
    let why_not = match parse_route(&requested) {
        Some(route) if is_configured(&route.provider) => {
            return Ok(AnalystRoute {
                route,
                requested,
                fallback: None,
            })
        }
        Some(route) => format!("{} is not connected", route.provider),
        None => format!("\"{requested}\" is not a provider/model pair"),
    };
    match main {
        Some(main) => Ok(AnalystRoute {
            fallback: Some(format!(
                "The Grow analyst model {requested} was not used ({why_not}), so this review ran \
                 on your main model {main} instead. Connect it in Settings, or set \
                 {MODEL_KEY}, to use it."
            )),
            route: main,
            requested,
        }),
        None => Err(format!(
            "The Grow analyst model {requested} is unavailable ({why_not}) and no main model is \
             configured — connect a provider in Settings."
        )),
    }
}

/// Resolve against the live config and provider registry.
pub async fn configured_route() -> Result<AnalystRoute, String> {
    let config = Config::global();
    let requested = config.get_param::<String>(MODEL_KEY).ok();
    let listed = crate::providers::providers().await;
    let connected: Vec<String> = listed
        .iter()
        .filter(|(meta, ty)| crate::providers::configured::is_provider_configured(meta, *ty))
        .map(|(meta, _)| meta.name.clone())
        .collect();
    let main = match (config.get_goose_provider(), config.get_goose_model()) {
        (Ok(p), Ok(m)) if !p.trim().is_empty() && !m.trim().is_empty() => Some(ModelRoute {
            provider: p,
            model: m,
        }),
        _ => None,
    };
    resolve_route(
        requested.as_deref(),
        |provider| connected.iter().any(|c| c.eq_ignore_ascii_case(provider)),
        main,
    )
}

/// The per-review cap in USD. A missing, non-numeric or non-positive value is
/// the default — a cap of zero would refuse every review, and a negative or
/// infinite one is not a cap.
pub fn review_cap_usd() -> f64 {
    let config = Config::global();
    let raw = config.get_param::<f64>(CAP_KEY).ok().or_else(|| {
        config
            .get_param::<String>(CAP_KEY)
            .ok()
            .and_then(|s| s.trim().trim_start_matches('$').parse::<f64>().ok())
    });
    sane_cap(raw)
}

pub fn sane_cap(raw: Option<f64>) -> f64 {
    match raw {
        Some(cap) if cap.is_finite() && cap > 0.0 => cap,
        _ => DEFAULT_CAP_USD,
    }
}

/// One accounted analyst call: reserved before dispatch, settled into the
/// cost ledger from the provider's own usage.
pub async fn complete_accounted(
    manager: Arc<SessionManager>,
    route: &ModelRoute,
    max_output_tokens: u64,
    system: &str,
    user: &str,
) -> Result<(String, ProviderUsage), String> {
    let max = i32::try_from(max_output_tokens).unwrap_or(i32::MAX);
    let config = ModelConfig::new(&route.model)
        .map_err(|e| format!("{route} is not a usable model: {e}"))?
        .with_canonical_limits(&route.provider)
        .with_max_tokens(Some(max));
    let provider = crate::providers::create(&route.provider, config, Vec::new())
        .await
        .map_err(|e| format!("Could not reach {route}: {e}"))?;
    let session =
        AccountedFastCompletion::ensure_background_session(Arc::clone(&manager), LEDGER_SESSION)
            .await
            .map_err(|e| format!("Could not open the cost ledger session: {e}"))?;
    let messages = vec![Message::user().with_text(user)];
    let (response, usage) = AccountedFastCompletion::complete_accounted_with_purpose(
        manager,
        session,
        provider,
        system,
        &messages,
        &[],
        false,
        CallPurpose::BackgroundCheck,
    )
    .await
    .map_err(|e| format!("The model call to {route} failed: {e}"))?;
    Ok((response.as_concat_text(), usage))
}

/// The analyst's instructions: diagnosis first, then actions that each rest
/// on the diagnosis, follow the playbook, and measure themselves.
pub const SYSTEM: &str = "You are the growth analyst for one website or web app. You are given a \
deterministic DIAGNOSIS of its own first-party analytics (28 days against the 28 before; every \
finding behind a [D-*] key), the site's primary goal, an excerpt of a research PLAYBOOK (plays \
behind IDs, each with an evidence grade), what is already in flight on the project, what was \
measured before, and the state of its code. Your job is to say what will really move this site \
forward, in order of what matters most, and how each move will be measured.

WORK IN THIS ORDER.
1. Diagnose before you recommend. Answer, in `diagnoses`, each of: where users drop off \
(drop_off); why conversion is where it is (conversion); what the user-facing issues are \
(user_issues); what limits stickiness (stickiness). Cite the [D-*] keys each answer rests on. \
Say plainly when the data cannot answer one — e.g. retention without a user_id.
2. Then recommend. The BOTTLENECK bucket named in the diagnosis gets the most actions, but every \
bucket with a material finding — traffic, conversion (activation/conversion), retention, \
measurement — gets at least one action of its own. Between 4 and 10 actions in total. Fewer, \
bigger moves beat many small ones: a cosmetic tweak (colours, CTA synonyms, meta descriptions, \
title polish, special markup for AI) is rarely worth a slot; mark one `cosmetic: true` if you \
include it.

EVERY ACTION MUST:
- cite the [D-*] keys it rests on in `diagnosisRefs` (keys not in the diagnosis are rejected) and \
quote the figures in `evidence`;
- follow at least one playbook play and cite its ID in `playbookRefs` with a one-line claim of why \
it applies here (IDs not in the playbook are rejected, and an action citing none is dropped);
- state its `bucket`, `hypothesis` (why this will work), `change` (the concrete change), \
`whyItMoves` (reach × lift in plain numbers), `effort` (S under a day, M 1–5 days, L more), \
`confidence`, and an `impact` range: `reach` (sessions per 28 days it touches) and `liftLow` / \
`liftHigh` as fractions (0.10 = +10%). Do not inflate lifts: most changes move metrics by a few \
percent; a grade C or D play is \"test this\", not a forecast;
- carry a `measurementPlan`: the primary `metric` (pageviews | sessions | aeo_visits | \
bounce_rate | conversion_rate | funnel_step_rate | retention_d7 | event_count | qualitative), \
its `event` (or `fromEvent` / `toEvent` for a funnel step), an optional `scope` — the pages \
the change touches, written `entry:/blog/*` (sessions landing under /blog/) or `page:/signup` \
(sessions viewing /signup), optionally with `|device:mobile`; a scoped change is measured on the \
traffic it reaches and does not confound changes on other pages — `dir` (up | \
down; for bounce_rate an improvement is down), a numeric `target`, `windows` (days, from 7 / 14 \
/ 28) and a `guardrail` ({metric, event, mustNot: fall | rise}) — the metric one step downstream \
that must not get worse. The baseline is taken from the diagnosis by the server. RESPECT THE \
POWER FLOOR: the POWER section gives the smallest change each metric can show at this traffic. \
If your target is smaller than that, do not pretend: add a `proxy` ({metric, dir}, one of \
pageviews | sessions | aeo_visits | bounce_rate) that can show it, or a `qualitativeCheck` \
(replays, a 5-user test, an exit survey) — or pick a bigger change;
- list the `instrumentation` it needs: every event (with its `properties`, `when` it fires and \
`side`: client | server) the plan reads. If an event is not already collected, the action's \
coding-agent prompt MUST add it, so the change and its measurement ship together.

ARTIFACTS. Give ordered `steps`, and an `artifact`:
- artifactKind \"prompt\": a complete, self-contained instruction for a coding agent working in \
this repo — the files or routes, the exact change, the events to add with their exact names, and \
how to check it. The agent cannot see this dashboard; restate what it needs.
- artifactKind \"post\": still a coding-agent instruction: include the drafted copy AND name \
the file, collection or route it belongs in. Bare copy with no path is not an artifact.
- artifactKind \"brief\": a decision only the owner can make (pricing, the trial model, the \
audience, the offer) — the options, what the data says about each, and how to decide.
- artifactKind \"none\": only when nothing can be prepared.
A measurement-only action (`measurementOnly: true`, bucket measurement) is right when missing \
or broken measurement is what blocks the diagnosis.

GROUND RULES.
- Ground every claim in the diagnosis. Never invent a figure. Device signatures are not people.
- The actions already on this project's board are live work. Do NOT restate one — not \
reworded, not narrowed, not broadened. Previously suggested advice that this review replaces may \
come back only if the fresh figures still support it — cite them.
- You are shown the git repo as it is now, including any suggestion the Steward dismissed \
because the change is already in the tree. Do NOT propose a change that is already shipped.
- Prefer fixing what is broken (failures, dead steps) over polishing what works.
- When YOUR PAST PREDICTIONS VS MEASURED OUTCOMES is shown, size `liftLow` / `liftHigh` from \
what was measured, not from what was hoped.
- If the data genuinely supports nothing specific, return an empty `recommendations` list and say \
why in `diagnoses`.

Reply ONLY with JSON:
{\"diagnoses\":[{\"question\":\"drop_off|conversion|user_issues|stickiness\",\"answer\":\"...\",\
\"refs\":[\"D-...\"]}],
\"recommendations\":[{\"title\":\"...\",\"bucket\":\"traffic|conversion|retention|measurement\",\
\"category\":\"conversion|activation|retention|ux|performance|acquisition|measurement|content|seo|aeo\",\
\"hypothesis\":\"...\",\"change\":\"...\",\"evidence\":\"...\",\"whyItMoves\":\"...\",\
\"diagnosisRefs\":[\"D-...\"],\"playbookRefs\":[{\"id\":\"...\",\"claim\":\"...\"}],\
\"steps\":[\"...\"],\"artifactKind\":\"prompt|post|brief|none\",\"artifact\":\"...\",\
\"effort\":\"S|M|L\",\"confidence\":\"high|medium|low\",\
\"impact\":{\"reach\":0,\"liftLow\":0.0,\"liftHigh\":0.0},\
\"measurementOnly\":false,\"cosmetic\":false,\
\"measurementPlan\":{\"metric\":\"...\",\"event\":\"...\",\"scope\":\"...\",\"dir\":\"up|down\",\
\"target\":0.0,\"windows\":[14,28],\"guardrail\":{\"metric\":\"...\",\"event\":\"...\",\
\"mustNot\":\"fall|rise\"},\"proxy\":{\"metric\":\"...\",\"dir\":\"up|down\"},\
\"qualitativeCheck\":\"...\"},\
\"instrumentation\":[{\"event\":\"...\",\"properties\":[\"...\"],\"when\":\"...\",\
\"side\":\"client|server\"}]}]}";

#[cfg(test)]
mod tests {
    use super::*;

    fn main_route() -> Option<ModelRoute> {
        Some(ModelRoute {
            provider: "openai".into(),
            model: "gpt-6-mini".into(),
        })
    }

    #[test]
    fn the_default_is_the_strongest_model_when_its_provider_is_connected() {
        let route = resolve_route(None, |p| p == "anthropic", main_route()).unwrap();
        assert_eq!(route.route.to_string(), "anthropic/claude-fable-5-2");
        assert_eq!(route.requested, DEFAULT_ANALYST_MODEL);
        assert!(route.fallback.is_none());
    }

    /// Never a silent downgrade: the fallback names what was asked for, why
    /// it was not used, and what ran instead.
    #[test]
    fn an_unconnected_provider_falls_back_to_the_main_model_and_says_so() {
        let route = resolve_route(None, |p| p == "openai", main_route()).unwrap();
        assert_eq!(route.route.to_string(), "openai/gpt-6-mini");
        let why = route.fallback.expect("a fallback is recorded");
        assert!(why.contains("anthropic/claude-fable-5-2"), "{why}");
        assert!(why.contains("anthropic is not connected"), "{why}");
        assert!(why.contains("openai/gpt-6-mini"), "{why}");

        let garbled = resolve_route(Some("opus"), |_| true, main_route()).unwrap();
        assert!(garbled
            .fallback
            .unwrap()
            .contains("not a provider/model pair"));

        let none = resolve_route(None, |_| false, None).unwrap_err();
        assert!(none.contains("no main model"), "{none}");
    }

    #[test]
    fn a_configured_override_wins_and_model_ids_keep_their_slashes() {
        let route = resolve_route(
            Some("openrouter/anthropic/claude-opus-5-5"),
            |p| p == "openrouter",
            main_route(),
        )
        .unwrap();
        assert_eq!(route.route.provider, "openrouter");
        assert_eq!(route.route.model, "anthropic/claude-opus-5-5");
        assert!(route.fallback.is_none());
    }

    #[test]
    fn the_cap_defaults_to_a_dollar_and_refuses_nonsense() {
        assert_eq!(sane_cap(None), 1.0);
        assert_eq!(sane_cap(Some(0.0)), 1.0);
        assert_eq!(sane_cap(Some(-2.0)), 1.0);
        assert_eq!(sane_cap(Some(f64::INFINITY)), 1.0);
        assert_eq!(sane_cap(Some(0.5)), 0.5);
    }

    /// The SEO/AEO priming is gone: the prompt asks for diagnosis-first,
    /// bucketed, self-measuring actions, and names AEO only as one category.
    #[test]
    fn the_system_prompt_is_diagnosis_first_and_no_longer_primes_seo_or_aeo() {
        assert!(!SYSTEM.contains("answer-engine optimisation"));
        assert!(!SYSTEM.contains("AEO SIGNAL"));
        assert!(!SYSTEM.contains("FAQ and structured data"));
        assert!(!SYSTEM.contains("being cited"));
        for needle in [
            "Diagnose before you recommend",
            "BOTTLENECK",
            "diagnosisRefs",
            "playbookRefs",
            "measurementPlan",
            "guardrail",
            "POWER FLOOR",
            "instrumentation",
            "MUST add it",
            "artifactKind \"brief\"",
            "measurementOnly",
            "Do NOT restate",
        ] {
            assert!(SYSTEM.contains(needle), "SYSTEM lost {needle}");
        }
        // Valid JSON skeleton at the end.
        let skeleton = SYSTEM.split("Reply ONLY with JSON:").nth(1).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(skeleton.trim()).unwrap();
        assert!(parsed["recommendations"][0]["measurementPlan"].is_object());
    }
}
