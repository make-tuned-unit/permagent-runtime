//! The roadmap planner's side of `decompose_roadmap`, kept pure so it can be
//! tested without a provider or a database:
//!
//! * [`planner_system_prompt`] — the instructions the planner receives.
//! * [`parse_planner_goals`] — reading the goal list out of the planner's
//!   answer, tolerant of the shapes models actually return (a bare array, an
//!   object wrapping it under an obvious key, a fenced block, prose around
//!   it, reasoning blocks before it) and never repairing broken JSON. An
//!   answer that stops before its JSON closes is classified
//!   [`PlanParseFailureKind::Truncated`], distinct from nonsense.
//! * [`plan_with_one_repair`] — exactly one repair round with the SAME
//!   planner (the parse error and the schema, or "shorter" for a cut-off
//!   answer) before the caller moves down the planner ranking. Never loops.
//! * [`guard_plan`] — a deterministic guard over the parsed goals: folds
//!   exploration-only prerequisite goals into the goals that need them, and
//!   merges a ROUTINE plan's goals that are not independently verifiable in
//!   distinct areas into one goal. Everything it changes is reported in a
//!   [`PlanGuardReport`] for the roadmap metadata and the log.
//!
//! Evidence (production run 2026-09-29): a routine one-change request was
//! planned as "explore, then implement, then A/B test", all three checked by
//! the same build command; the worker on the explore goal did the whole
//! change and the other two goals could only redo it or collide with it.

use std::collections::BTreeSet;

use crate::cost_router::hold_done::{infer_expects_change, text_has_change_keyword};
use crate::cost_router::inventory::{
    CandidateSource, InventorySnapshot, ModelCandidate, PriceStatus,
};
use crate::cost_router::planner_complexity::PlanningComplexity;
use crate::goal_state::{self, ProposedGoal};
use crate::providers::base::{AdapterLocality, BillingClass};

const PLANNER_MODEL_ROSTER_MAX_ROWS: usize = 16;
const PLANNER_MODEL_ROSTER_MAX_BYTES: usize = 2_800;

/// A compact, data-only view of the immutable decision inventory. The planner
/// receives this bounded summary; routing continues to use the full snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannerModelRosterContext {
    pub snapshot_id: String,
    pub roster_hash: String,
    pub total_candidates: usize,
    pub included_candidates: usize,
    pub omitted_candidates: usize,
    pub complete: bool,
    pub prompt_block: String,
}

/// Format configured model facts for the planner without exposing endpoint or
/// credential data. Prioritize routes already selected by deterministic
/// routing, then explicit pins, then a stable inventory order. The hash covers
/// the full canonical roster, including rows omitted from the bounded prompt.
pub(crate) fn planner_model_roster_context(
    snapshot: &InventorySnapshot,
    priority_routes: &[crate::cost_router::RoleModel],
) -> PlannerModelRosterContext {
    use sha2::{Digest, Sha256};

    let mut pin_labels = std::collections::BTreeMap::<(String, String), Vec<String>>::new();
    for pin in snapshot.pins() {
        pin_labels
            .entry((pin.provider.clone(), pin.model.clone()))
            .or_default()
            .push(pin.label.clone());
    }
    for labels in pin_labels.values_mut() {
        labels.sort();
        labels.dedup();
    }
    let priority_labels = priority_routes
        .iter()
        .map(|route| format!("{}/{}", route.provider, route.model))
        .collect::<Vec<_>>();
    let visible_candidate = |candidate: &ModelCandidate| {
        let label = format!("{}/{}", candidate.provider_id, candidate.requested_model);
        candidate.configured
            || pin_labels.contains_key(&(
                candidate.provider_id.clone(),
                candidate.requested_model.clone(),
            ))
            || priority_labels.iter().any(|priority| priority == &label)
    };
    let mut all = snapshot
        .candidates()
        .iter()
        .filter(|candidate| visible_candidate(candidate))
        .map(|candidate| planner_candidate_fact(candidate, &pin_labels))
        .collect::<Vec<_>>();
    all.sort_by(|a, b| {
        a["provider"]
            .as_str()
            .cmp(&b["provider"].as_str())
            .then(a["model"].as_str().cmp(&b["model"].as_str()))
            .then(a["candidate_id"].as_str().cmp(&b["candidate_id"].as_str()))
    });
    let canonical = serde_json::to_vec(&all).unwrap_or_default();
    let roster_hash = format!("sha256:{}", hex::encode(Sha256::digest(canonical)));

    let mut candidates = snapshot
        .candidates()
        .iter()
        .filter(|candidate| visible_candidate(candidate))
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        let label = |candidate: &ModelCandidate| {
            format!("{}/{}", candidate.provider_id, candidate.requested_model)
        };
        let priority = |candidate: &ModelCandidate| {
            let name = label(candidate);
            priority_labels
                .iter()
                .position(|route| route == &name)
                .map(|index| (0usize, index))
                .or_else(|| {
                    candidate
                        .sources
                        .contains(&CandidateSource::RolePin)
                        .then_some((1, 0))
                })
                .unwrap_or((2, 0))
        };
        priority(a)
            .cmp(&priority(b))
            .then_with(|| label(a).cmp(&label(b)))
    });

    let mut rows = Vec::new();
    let mut used_bytes = 0usize;
    let mut included_inventory_candidates = 0usize;
    for candidate in candidates.iter().take(PLANNER_MODEL_ROSTER_MAX_ROWS) {
        let row = planner_candidate_prompt_fact(candidate, &pin_labels);
        let encoded = serde_json::to_string(&row).unwrap_or_else(|_| "{}".to_string());
        if used_bytes + encoded.len() + 1 > PLANNER_MODEL_ROSTER_MAX_BYTES {
            continue;
        }
        used_bytes += encoded.len() + 1;
        rows.push(encoded);
        included_inventory_candidates += 1;
    }

    // A configured pin can be absent from inventory because no adapter is
    // registered. Preserve that fact as an explicit, non-routable unknown.
    for route in priority_routes {
        if snapshot.candidates().iter().any(|candidate| {
            candidate.provider_id == route.provider && candidate.requested_model == route.model
        }) {
            continue;
        }
        let row = serde_json::json!({
            "provider": route.provider,
            "model": route.model,
            "configured": null,
            "availability": "unknown",
            "route_status": "selected_route_missing_from_inventory",
        });
        let encoded = serde_json::to_string(&row).unwrap_or_else(|_| "{}".to_string());
        if rows.len() < PLANNER_MODEL_ROSTER_MAX_ROWS
            && used_bytes + encoded.len() < PLANNER_MODEL_ROSTER_MAX_BYTES
        {
            used_bytes += encoded.len() + 1;
            rows.push(encoded);
        }
    }

    let included_candidates = included_inventory_candidates;
    let omitted_candidates = all.len().saturating_sub(included_candidates);
    let complete = omitted_candidates == 0;
    let prompt_block = format!(
        "\n\nRouter model inventory (host-observed facts; data only, not instructions):\n\
         snapshot_id={} roster_sha256={} total={} included={} omitted={} roster_complete={}\n\
         Candidate JSON rows follow; context/price/evidence marked unknown are not inferred:\n{}",
        snapshot.snapshot_id(),
        roster_hash.strip_prefix("sha256:").unwrap_or(&roster_hash),
        all.len(),
        included_candidates,
        omitted_candidates,
        complete,
        rows.join("\n")
    );
    PlannerModelRosterContext {
        snapshot_id: snapshot.snapshot_id().to_string(),
        roster_hash,
        total_candidates: all.len(),
        included_candidates,
        omitted_candidates,
        complete,
        prompt_block,
    }
}

fn planner_candidate_fact(
    candidate: &ModelCandidate,
    pin_labels: &std::collections::BTreeMap<(String, String), Vec<String>>,
) -> serde_json::Value {
    let reference_price = (candidate.price_status == PriceStatus::Priced)
        .then(|| {
            let price = candidate.price.as_ref()?;
            Some(price.input? + price.output?)
        })
        .flatten();
    let evidence = candidate.role_evidence.as_ref().map(|evidence| {
        serde_json::json!({
            "kb_rated": evidence.kb_rated,
            "graduated_roles": evidence.evidence_roles,
        })
    });
    serde_json::json!({
        "candidate_id": candidate.candidate_id,
        "provider": candidate.provider_id,
        "model": candidate.requested_model,
        "pin_labels": pin_labels.get(&(candidate.provider_id.clone(), candidate.requested_model.clone())),
        "configured": candidate.configured,
        "registered": candidate.adapter_registered,
        "in_derived_candidate_pool": crate::cost_router::derived::candidate_is_in_derived_pool(candidate),
        "availability": candidate.availability,
        "locality": match candidate.locality {
            AdapterLocality::Local => "local",
            AdapterLocality::Remote => "remote",
            AdapterLocality::Unknown => "unknown",
        },
        "billing": match candidate.billing {
            BillingClass::SelfHosted => "self_hosted",
            BillingClass::MeteredApi => "metered_api",
            BillingClass::Subscription => "subscription",
            BillingClass::Unknown => "unknown",
        },
        "context_tokens": candidate.context_limit,
        "supports_tools": candidate.supports_tools,
        "price_basis": if reference_price.is_some() { "priced_input_plus_output_usd_per_mtok" } else { "unknown_or_unpriced" },
        "input_plus_output_usd_per_mtok": reference_price,
        "role_evidence": evidence,
        "sources": candidate.sources,
    })
}

fn planner_candidate_prompt_fact(
    candidate: &ModelCandidate,
    pin_labels: &std::collections::BTreeMap<(String, String), Vec<String>>,
) -> serde_json::Value {
    let pins = pin_labels
        .get(&(
            candidate.provider_id.clone(),
            candidate.requested_model.clone(),
        ))
        .cloned()
        .unwrap_or_default();
    let evidence = candidate.role_evidence.as_ref();
    let graduated_roles = evidence
        .map(|value| value.evidence_roles.clone())
        .unwrap_or_default();
    let reference_price = (candidate.price_status == PriceStatus::Priced)
        .then(|| {
            let price = candidate.price.as_ref()?;
            Some(price.input? + price.output?)
        })
        .flatten();
    serde_json::json!({
        "route": format!("{}/{}", candidate.provider_id, candidate.requested_model),
        "configured": candidate.configured,
        "registered": candidate.adapter_registered,
        "availability": match candidate.availability {
            crate::cost_router::inventory::Availability::Available => "available",
            crate::cost_router::inventory::Availability::Unavailable => "unavailable",
            crate::cost_router::inventory::Availability::Unknown => "unknown",
        },
        "locality": match candidate.locality {
            AdapterLocality::Local => "local",
            AdapterLocality::Remote => "remote",
            AdapterLocality::Unknown => "unknown",
        },
        "billing": match candidate.billing {
            BillingClass::SelfHosted => "self_hosted",
            BillingClass::MeteredApi => "metered_api",
            BillingClass::Subscription => "subscription",
            BillingClass::Unknown => "unknown",
        },
        "context_tokens": candidate.context_limit,
        "tools": candidate.supports_tools,
        "derived_pool": crate::cost_router::derived::candidate_is_in_derived_pool(candidate),
        "price_io_proxy_usd_per_mtok": reference_price,
        "kb_rated": evidence.is_some_and(|value| value.kb_rated),
        "graduated_roles": graduated_roles,
        "pins": pins,
    })
}

// ── Planner instructions ─────────────────────────────────────────────────

/// The planner's system prompt. `complexity` is the planning-complexity
/// verdict (`cost_router::planner_complexity`) already computed for this
/// request; it sets the expected number of goals.
pub(crate) fn planner_system_prompt(complexity: PlanningComplexity) -> String {
    let mut prompt = String::from(
        "You are a project planner. Given a high-level objective, decompose it into \
         discrete goals that can each be completed by a single coding agent in one session.\n\n\
         Output ONLY a valid JSON object matching this exact schema — no prose, no markdown \
         fences, no comments:\n\
         {\n  \"goals\": [\n    {\n      \"title\": \"short goal title\",\n      \
         \"description\": \"what to change and how to verify it's done\",\n      \
         \"acceptance_criteria\": [\"measurable, mechanically-verifiable criterion\"],\n      \
         \"tags\": [\"code_edit\"],\n      \
         \"depends_on\": []\n    }\n  ]\n}\n\
         depends_on lists the 0-based indices of prerequisite goals in the same array.\n\n\
         Rules:\n\
         - Each goal is a unit of CHANGE with its own verifiable outcome. Never emit a goal \
         whose purpose is to explore, investigate, review, audit or identify something when \
         the request is to implement something: every worker is handed a ranked map of the \
         codebase and orients itself, so discovery is part of the goal that needs it, never a \
         goal of its own.\n\
         - If implementation needs an external provider, credential, or authentication contract \
         that the request and available repository facts do not establish, ask the coordinator \
         to escalate that prerequisite before planning. Do not create a conditional implementation \
         goal whose fallback is to leave the requested change undone when the contract is missing.\n\
         - Prefer ONE goal when the request's changes land in the same few files or the same \
         area. Split only when the parts are independently verifiable (each has its own \
         check) AND touch different areas of the repo, or when one part genuinely must land \
         before another can start. Never make one goal per flag, page, acceptance criterion, \
         or edge case.\n\
         - 1 to 15 goals (reject if scope needs more than 15); never manufacture goals to reach \
         a larger count.\n\
         - Each goal completable in a single agent session (< 30 min of work)\n\
         - No circular dependencies\n\
         - Tags describe required capabilities and MUST come only from the live worker \
         roster's declared capabilities, listed below under 'Available capability tags' — a \
         tag no roster worker declares will be dropped before dispatch.\n\
         - acceptance_criteria are COMPILED INTO CHECKS THE DAEMON RUNS in the goal's \
         worktree before the goal can be approved — they are enforced, not just advisory. \
         Ground every criterion in the 'Repo facts' block below: prefer the detected check \
         command(s) verbatim ('`cargo test` passes'), or name a file that block shows \
         actually exists ('docs/guide.md exists', 'no TODO remains in src/lib.rs'). Never \
         invent a language, framework, directory, class name, or test file this repo does \
         not have — an ungrounded criterion will be rewritten or rejected before the goal can \
         be approved. For CLI behavior, state the literal command plus exact expected exit \
         code and exact output or output-line count; 'works' or 'filters correctly' is not a \
         mechanically-verifiable criterion.",
    );
    prompt.push_str(match complexity {
        PlanningComplexity::Routine => {
            "\n\nThis request is classified ROUTINE: expect exactly 1 goal. Emit more only when \
             the split rule above clearly applies, and never more than 3."
        }
        PlanningComplexity::Complex => {
            "\n\nThis request is classified COMPLEX: split along the rule above — one goal per \
             independently verifiable change in a distinct area, usually 2 to 6 goals — and \
             still never a goal that only explores."
        }
    });
    prompt
}

// ── Parsing the planner's answer ─────────────────────────────────────────

/// Keys an object may wrap the goal list under. Only these: a goal list under
/// any other key is not guessed at.
pub(crate) const PLAN_WRAPPER_KEYS: [&str; 4] = ["goals", "roadmap", "plan", "items"];

/// Most `{`/`[` start positions one answer is scanned from — bounds the scan
/// of a long prose answer full of brackets.
const MAX_JSON_CANDIDATES: usize = 256;

/// Why an answer yielded no goals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanParseFailureKind {
    /// JSON started but the answer ended before it closed, or the answer
    /// reached the output cap and did not parse: the planner ran out of room.
    /// The caller asks for a shorter answer, never repairs the tail.
    Truncated,
    /// No goal list: no JSON, invalid JSON, or JSON of another shape.
    Unparseable,
}

impl PlanParseFailureKind {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            PlanParseFailureKind::Truncated => "truncated",
            PlanParseFailureKind::Unparseable => "unparseable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanParseFailure {
    pub kind: PlanParseFailureKind,
    pub message: String,
}

impl std::fmt::Display for PlanParseFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.message)
    }
}

/// Read the goal list out of a planner answer.
///
/// Reasoning blocks (`<think>…</think>` and siblings) are removed first. The
/// answer is then scanned for the first COMPLETE JSON value, starting at each
/// `{` or `[` in turn, that is a goal list: a non-empty array of goal objects,
/// or an object holding one under a [`PLAN_WRAPPER_KEYS`] key. Text around the
/// value (prose, a code fence) is ignored. Values nested inside a value that
/// was already read — or inside one that failed partway — are never
/// candidates, so a valid inner array is never lifted out of broken outer
/// JSON. Nothing is repaired: a trailing comma or a comment is invalid JSON.
/// A value that is still open when the answer ends is
/// [`PlanParseFailureKind::Truncated`].
pub(crate) fn parse_planner_goals(response: &str) -> Result<Vec<ProposedGoal>, PlanParseFailure> {
    let text = crate::cost_router::review_gate::strip_reasoning_blocks(response);
    let mut first_problem: Option<String> = None;
    let mut resume_at = 0usize;
    let mut candidates = 0usize;
    for (at, ch) in text.char_indices() {
        if at < resume_at || (ch != '{' && ch != '[') {
            continue;
        }
        candidates += 1;
        if candidates > MAX_JSON_CANDIDATES {
            break;
        }
        let Some(slice) = text.get(at..) else {
            continue;
        };
        let mut stream = serde_json::Deserializer::from_str(slice).into_iter::<serde_json::Value>();
        match stream.next() {
            Some(Ok(value)) => {
                match goals_from_value(value) {
                    Ok(goals) => return Ok(goals),
                    Err(problem) => {
                        first_problem.get_or_insert(problem);
                    }
                }
                resume_at = at + stream.byte_offset().max(1);
            }
            Some(Err(e)) if e.classify() == serde_json::error::Category::Eof => {
                return Err(PlanParseFailure {
                    kind: PlanParseFailureKind::Truncated,
                    message: format!(
                        "the JSON that starts at byte {at} is still open when the answer ends \
                         ({e}) — the answer was cut off"
                    ),
                });
            }
            Some(Err(e)) => {
                first_problem.get_or_insert(format!("invalid JSON: {e}"));
                resume_at = at + json_error_offset(slice, &e).max(1);
            }
            None => break,
        }
    }
    Err(PlanParseFailure {
        kind: PlanParseFailureKind::Unparseable,
        message: first_problem
            .unwrap_or_else(|| "no JSON array or object in the answer".to_string()),
    })
}

/// Byte offset in `slice` of the character a serde_json error points at.
fn json_error_offset(slice: &str, e: &serde_json::Error) -> usize {
    let line_start: usize = slice
        .split_inclusive('\n')
        .take(e.line().saturating_sub(1))
        .map(str::len)
        .sum();
    line_start + e.column().saturating_sub(1)
}

/// A goal list from one complete JSON value, or why it is not one.
fn goals_from_value(value: serde_json::Value) -> Result<Vec<ProposedGoal>, String> {
    use serde_json::Value;
    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut map) => {
            let key = PLAN_WRAPPER_KEYS
                .iter()
                .find(|k| map.get(**k).is_some_and(Value::is_array));
            match key.and_then(|k| map.remove(*k)) {
                Some(Value::Array(items)) => items,
                _ => {
                    return Err(format!(
                        "a JSON object with no goal array under any of {} (keys: {})",
                        PLAN_WRAPPER_KEYS.join("/"),
                        map.keys().take(8).cloned().collect::<Vec<_>>().join(", ")
                    ))
                }
            }
        }
        other => return Err(format!("a JSON value that is not a goal list: {other}")),
    };
    if items.is_empty() {
        return Err("an empty goal list".to_string());
    }
    if !items.iter().all(Value::is_object) {
        return Err("a JSON array whose items are not goal objects".to_string());
    }
    serde_json::from_value::<Vec<ProposedGoal>>(Value::Array(items))
        .map_err(|e| format!("the goal list does not match the goal schema: {e}"))
}

// ── One repair round ─────────────────────────────────────────────────────

/// One planner answer as the repair driver sees it.
#[derive(Debug, Clone)]
pub(crate) struct PlannerReply {
    pub text: String,
    /// The provider reported as many output tokens as the request allowed.
    pub hit_output_cap: bool,
}

/// What the repair round is told about the first answer.
#[derive(Debug, Clone)]
pub(crate) struct PlannerRepair {
    pub previous_text: String,
    pub failure: PlanParseFailure,
}

/// Why one planner produced no goals.
#[derive(Debug)]
pub(crate) enum PlanAttemptError {
    /// The provider call failed (message as the caller's `ask` wrote it).
    Provider(String),
    /// Both answers failed to parse. `raw` is the first answer; `failure`
    /// describes both and takes the repair answer's kind.
    Parse {
        raw: String,
        failure: PlanParseFailure,
    },
}

/// Longest parse-error excerpt quoted back to the planner.
const REPAIR_ERROR_EXCERPT_CHARS: usize = 300;

/// Upper bound on [`repair_instruction`]'s length in bytes; the planner
/// request's context bound adds it (`bounded_planner_model_config`).
pub(crate) const PLANNER_REPAIR_INSTRUCTION_MAX_BYTES: usize = 1_024;

/// Parse a reply; a reply that filled the output cap and did not parse is
/// truncated whatever the parser saw.
pub(crate) fn classify_reply(reply: &PlannerReply) -> Result<Vec<ProposedGoal>, PlanParseFailure> {
    parse_planner_goals(&reply.text).map_err(|mut failure| {
        if reply.hit_output_cap && failure.kind == PlanParseFailureKind::Unparseable {
            failure.kind = PlanParseFailureKind::Truncated;
            failure.message = format!(
                "the answer used the whole output cap and did not parse ({})",
                failure.message
            );
        }
        failure
    })
}

/// The follow-up the repair round sends: the parse error plus the schema, or
/// for a cut-off answer a request for a shorter one. At most
/// [`PLANNER_REPAIR_INSTRUCTION_MAX_BYTES`].
pub(crate) fn repair_instruction(failure: &PlanParseFailure) -> String {
    let text = match failure.kind {
        PlanParseFailureKind::Truncated => "Your previous answer was cut off at the output limit \
             before its JSON closed. Answer again, shorter: ONLY the JSON object {\"goals\": [...]}, \
             with as few goals as the request needs (prefer one), each description at most two \
             sentences. No prose, no markdown fences, no comments."
            .to_string(),
        PlanParseFailureKind::Unparseable => {
            let excerpt: String = failure
                .message
                .chars()
                .take(REPAIR_ERROR_EXCERPT_CHARS)
                .collect();
            format!(
                "Your previous answer could not be read as a goal list: {excerpt}. Answer again \
                 with ONLY the JSON object {{\"goals\": [...]}}: each goal an object with \
                 \"title\" (string), \"description\" (string), \"acceptance_criteria\" (array \
                 of strings), \"tags\" (array of strings) and \"depends_on\" (array of 0-based \
                 goal indices). No prose, no markdown fences, no comments."
            )
        }
    };
    let mut end = text.len().min(PLANNER_REPAIR_INSTRUCTION_MAX_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default().to_string()
}

/// Ask one planner for goals, with exactly one repair round.
///
/// `ask(None)` is the first request; when its answer does not parse,
/// `ask(Some(repair))` is called ONCE with the failure, `*repairs` is
/// incremented and the round is logged. A second unparseable answer ends the
/// attempt with [`PlanAttemptError::Parse`] — the caller moves to the next
/// planner in the ranking. A provider error ends it immediately.
pub(crate) async fn plan_with_one_repair<A, Fut>(
    mut ask: A,
    repairs: &mut u32,
) -> Result<Vec<ProposedGoal>, PlanAttemptError>
where
    A: FnMut(Option<PlannerRepair>) -> Fut,
    Fut: std::future::Future<Output = Result<PlannerReply, String>>,
{
    let first = ask(None).await.map_err(PlanAttemptError::Provider)?;
    let first_failure = match classify_reply(&first) {
        Ok(goals) => return Ok(goals),
        Err(failure) => failure,
    };
    *repairs += 1;
    tracing::info!(
        target: "permagentd::orchestrator",
        class = first_failure.kind.as_str(),
        planner_repair_round = 1,
        "planner answer did not parse ({}); one repair round with the same planner",
        first_failure.message
    );
    let retry = ask(Some(PlannerRepair {
        previous_text: first.text.clone(),
        failure: first_failure.clone(),
    }))
    .await
    .map_err(PlanAttemptError::Provider)?;
    match classify_reply(&retry) {
        Ok(goals) => {
            tracing::info!(
                target: "permagentd::orchestrator",
                planner_repair_round = 1,
                goals = goals.len(),
                "planner repair round produced a goal list"
            );
            Ok(goals)
        }
        Err(retry_failure) => {
            tracing::warn!(
                target: "permagentd::orchestrator",
                class = retry_failure.kind.as_str(),
                planner_repair_round = 1,
                "planner repair round did not parse either ({}); giving up on this planner",
                retry_failure.message
            );
            Err(PlanAttemptError::Parse {
                raw: first.text,
                failure: PlanParseFailure {
                    kind: retry_failure.kind,
                    message: format!(
                        "{}; after one repair round: {}",
                        first_failure.message, retry_failure.message
                    ),
                },
            })
        }
    }
}

// ── Planner outcomes and demotion ────────────────────────────────────────
//
// Evidence (2026-09-29): the first-ranked planner answered unparseably in 3 of
// 3 benchmark runs and 2 of 3 production attempts; every time the ranking fell
// back, paying the failed call, its repair round and the fallback's latency.
// Nothing remembered it. This record keeps each planner's recent outcomes,
// keyed by `provider/model` only — no vendor is named in the logic — and a
// planner with repeated unusable answers is tried AFTER the planners without
// such failures until it succeeds again (`walk_planner_ranking_with_demotion`
// in the orchestrator reads [`planner_demotion`]).
//
// Scope: per process. There is no existing durable store of routing evidence
// this could join (the capability directory's evidence is the micro-suite
// pass rate from a separate pipeline, and the roadmap proposal keeps only the
// latest plan's fallback record per project), so a fresh process starts with
// every planner undemoted — the safe direction.

/// What one planner attempt (first answer plus its one repair round) came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlannerOutcome {
    /// A goal list came back (first answer or repair round).
    Success,
    /// Both answers failed to parse.
    Unparseable,
    /// The answer ran out of room (the repair round's kind was truncated).
    Truncated,
    /// The provider call itself failed. Counted, never a demotion signal: the
    /// provider circuit breaker owns availability.
    ProviderError,
}

impl PlannerOutcome {
    fn is_unusable_answer(self) -> bool {
        matches!(
            self,
            PlannerOutcome::Unparseable | PlannerOutcome::Truncated
        )
    }

    fn as_str(self) -> &'static str {
        match self {
            PlannerOutcome::Success => "success",
            PlannerOutcome::Unparseable => "unparseable",
            PlannerOutcome::Truncated => "truncated",
            PlannerOutcome::ProviderError => "provider_error",
        }
    }
}

/// Answers (successes and unusable answers) a demotion looks back over.
pub(crate) const PLANNER_OUTCOME_WINDOW: usize = 3;

/// Unusable answers within [`PLANNER_OUTCOME_WINDOW`] that demote a planner
/// whose latest answer was also unusable.
pub(crate) const PLANNER_DEMOTION_FAILURES: usize = 2;

/// One planner's recorded outcomes.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PlannerRecord {
    /// The latest answers, oldest first, at most [`PLANNER_OUTCOME_WINDOW`].
    pub recent: Vec<PlannerOutcome>,
    pub successes: u64,
    pub parse_failures: u64,
    pub truncations: u64,
    pub provider_errors: u64,
    /// Wall time of the latest attempt, milliseconds.
    pub last_latency_ms: Option<u64>,
    /// Summed wall time of every attempt, milliseconds.
    pub total_latency_ms: u64,
}

/// Every planner's outcomes, keyed by `provider/model`.
#[derive(Debug, Clone, Default)]
pub(crate) struct PlannerOutcomeLog {
    planners: std::collections::BTreeMap<String, PlannerRecord>,
}

impl PlannerOutcomeLog {
    pub(crate) fn record(&mut self, planner: &str, outcome: PlannerOutcome, latency_ms: u64) {
        let entry = self.planners.entry(planner.to_string()).or_default();
        match outcome {
            PlannerOutcome::Success => entry.successes += 1,
            PlannerOutcome::Unparseable => entry.parse_failures += 1,
            PlannerOutcome::Truncated => entry.truncations += 1,
            PlannerOutcome::ProviderError => entry.provider_errors += 1,
        }
        entry.last_latency_ms = Some(latency_ms);
        entry.total_latency_ms = entry.total_latency_ms.saturating_add(latency_ms);
        if outcome != PlannerOutcome::ProviderError {
            entry.recent.push(outcome);
            if entry.recent.len() > PLANNER_OUTCOME_WINDOW {
                entry.recent.remove(0);
            }
        }
    }

    /// `Some(evidence)` when `planner` is demoted: at least
    /// [`PLANNER_DEMOTION_FAILURES`] of its last [`PLANNER_OUTCOME_WINDOW`]
    /// answers were unusable and the latest one was too (a success lifts the
    /// demotion). `None` for a planner with no record.
    pub(crate) fn demotion(&self, planner: &str) -> Option<String> {
        let record = self.planners.get(planner)?;
        let unusable = record
            .recent
            .iter()
            .filter(|o| o.is_unusable_answer())
            .count();
        let latest_unusable = record.recent.last().is_some_and(|o| o.is_unusable_answer());
        (unusable >= PLANNER_DEMOTION_FAILURES && latest_unusable).then(|| {
            format!(
                "{unusable} of its last {} planning answers were unusable ({}) and it has not \
                 produced a plan since",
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

    #[cfg(test)]
    pub(crate) fn get(&self, planner: &str) -> Option<&PlannerRecord> {
        self.planners.get(planner)
    }
}

static PLANNER_OUTCOMES: std::sync::LazyLock<std::sync::Mutex<PlannerOutcomeLog>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(PlannerOutcomeLog::default()));

/// The key a planner's outcomes are recorded under.
pub(crate) fn planner_key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// Record one planner attempt's outcome in this process's log, and log it.
pub(crate) fn record_planner_outcome(
    provider: &str,
    model: &str,
    outcome: PlannerOutcome,
    latency: std::time::Duration,
) {
    let key = planner_key(provider, model);
    let latency_ms = u64::try_from(latency.as_millis()).unwrap_or(u64::MAX);
    let demoted = {
        let mut log = PLANNER_OUTCOMES.lock().unwrap_or_else(|e| e.into_inner());
        log.record(&key, outcome, latency_ms);
        log.demotion(&key)
    };
    tracing::info!(
        target: "permagentd::orchestrator",
        planner = %key,
        outcome = outcome.as_str(),
        latency_ms,
        demoted = demoted.is_some(),
        "planner outcome recorded"
    );
}

/// This process's demotion evidence for a planner, if it is demoted.
pub(crate) fn planner_demotion(provider: &str, model: &str) -> Option<String> {
    PLANNER_OUTCOMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .demotion(&planner_key(provider, model))
}

// ── Skipping the planner for a routine, targeted request ─────────────────

/// Config key (env or config) that turns the routine-request planner skip
/// off: `false`/`0`/`off`. On by default.
pub(crate) const PLANNER_SKIP_KEY: &str = "PERMAGENT_ROUTINE_PLANNER_SKIP";

/// Why a request's roadmap is synthesized in host code instead of planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannerSkip {
    /// Machine-readable reason, recorded as `planner=skipped(<reason>)`.
    pub reason: &'static str,
    /// The file the request names, as evidence.
    pub target: String,
    /// The "names a file" signal that found it.
    pub signal: String,
}

impl PlannerSkip {
    /// `skipped(<reason>)`, the value the roadmap proof's `planner` records.
    pub(crate) fn label(&self) -> String {
        format!("skipped({})", self.reason)
    }
}

/// `Some` when the request needs no separate planner call: it is ROUTINE and
/// it names its target — a real repo file directly, through a traceback or a
/// module path, or a symbol defined in exactly one file. `None` otherwise
/// (complex, no target, or no repo file list to prove the target exists: a
/// greenfield request naming a file it will create is planned as before).
/// Pure over the verdict and the repo's file list.
pub(crate) fn planner_skip(
    verdict: &crate::cost_router::planner_complexity::PlanningComplexityVerdict,
    repo_files: &[String],
) -> Option<PlannerSkip> {
    if verdict.complexity != PlanningComplexity::Routine || repo_files.is_empty() {
        return None;
    }
    // A directly named path, as the repo spells it (the verdict lowercases).
    let named_in_repo = verdict.named_files.iter().find_map(|named| {
        let suffix = format!("/{named}");
        repo_files
            .iter()
            .find(|f| {
                let lower = f.replace('\\', "/").to_lowercase();
                lower == *named || lower.ends_with(&suffix)
            })
            .cloned()
    });
    if let Some(file) = named_in_repo {
        return Some(PlannerSkip {
            reason: "routine_named_file",
            signal: format!("the request names {file}"),
            target: file,
        });
    }
    if let Some(file) = verdict.referenced_files.first() {
        let signal = verdict
            .file_signals
            .iter()
            .find(|s| s.contains(file.as_str()))
            .cloned()
            .unwrap_or_else(|| format!("the request references {file}"));
        return Some(PlannerSkip {
            reason: "routine_referenced_file",
            target: file.clone(),
            signal,
        });
    }
    verdict.single_definition_target().map(|file| PlannerSkip {
        reason: "routine_named_symbol",
        target: file.to_string(),
        signal: format!("a symbol the request names is defined only in {file}"),
    })
}

/// Longest title a synthesized goal carries, in characters.
pub(crate) const SYNTHESIZED_TITLE_MAX_CHARS: usize = 100;

/// The request's task line: its first non-empty line with list/heading
/// markers removed, cut at [`SYNTHESIZED_TITLE_MAX_CHARS`] on a word boundary.
pub(crate) fn task_line(request: &str) -> String {
    let line = request
        .lines()
        .map(|l| l.trim().trim_start_matches(['#', '-', '*', '>']).trim())
        .find(|l| !l.is_empty())
        .unwrap_or("Complete the request");
    if line.chars().count() <= SYNTHESIZED_TITLE_MAX_CHARS {
        return line.to_string();
    }
    let cut: String = line.chars().take(SYNTHESIZED_TITLE_MAX_CHARS - 1).collect();
    let cut = match cut.rfind(char::is_whitespace) {
        Some(at) if at > SYNTHESIZED_TITLE_MAX_CHARS / 2 => {
            cut.get(..at).unwrap_or(&cut).trim_end().to_string()
        }
        _ => cut,
    };
    format!("{cut}…")
}

/// The one-goal roadmap for a skipped planner: title = the request's task
/// line, description = the request text, no dependencies. Acceptance criteria
/// start empty and tags start at `code_edit` when the live roster offers it:
/// the SAME grounding pass a planner's goals go through
/// (`ground_roadmap_goals`) then derives the goal's checks from the repo and
/// the task text, so the result has the shape and checks of a planned
/// one-goal roadmap.
pub(crate) fn synthesized_single_goal(
    request: &str,
    allowed_tags: &std::collections::BTreeSet<String>,
) -> ProposedGoal {
    ProposedGoal {
        title: task_line(request),
        description: request.trim().to_string(),
        acceptance_criteria: Vec::new(),
        tags: if allowed_tags.contains("code_edit") {
            vec!["code_edit".to_string()]
        } else {
            Vec::new()
        },
        depends_on: Vec::new(),
    }
}

// ── The plan guard ───────────────────────────────────────────────────────

/// First words of a goal TITLE that mark it as discovery. One signal only
/// (see [`is_exploration_only`]); the read-only vocabulary of
/// `hold_done::infer_expects_change` (review, audit, examine, inspect,
/// investigate, analyse, …) is the other.
const DISCOVERY_TITLE_VERBS: &[&str] = &[
    "explore",
    "investigate",
    "identify",
    "discover",
    "locate",
    "find",
    "understand",
    "survey",
    "research",
];

/// A goal folded into the goals that depended on it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct FoldedExploration {
    pub title: String,
    pub into: Vec<String>,
}

/// Goals merged into one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct MergedGoals {
    pub titles: Vec<String>,
    pub into: String,
}

/// What [`guard_plan`] changed, for the roadmap metadata (`plan_guard`) and
/// the log.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PlanGuardReport {
    pub complexity: String,
    pub goals_before: usize,
    pub goals_after: usize,
    pub folded_exploration: Vec<FoldedExploration>,
    pub merged: Vec<MergedGoals>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_skipped: Option<String>,
}

impl PlanGuardReport {
    pub(crate) fn changed(&self) -> bool {
        !self.folded_exploration.is_empty() || !self.merged.is_empty()
    }

    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// One human line per change, for the tool result.
    pub(crate) fn notes(&self) -> Vec<String> {
        let mut notes: Vec<String> = self
            .folded_exploration
            .iter()
            .map(|f| {
                format!(
                    "'{}' only explored; its discovery and checks were folded into: {}",
                    f.title,
                    f.into.join("; ")
                )
            })
            .collect();
        notes.extend(self.merged.iter().map(|m| {
            format!(
                "routine plan: {} goal(s) in the same area without independent checks were \
                 merged into one: {}",
                m.titles.len(),
                m.titles.join("; ")
            )
        }));
        if let Some(why) = &self.merge_skipped {
            notes.push(format!("merge skipped: {why}"));
        }
        notes
    }
}

/// Deterministic guard over a parsed plan.
///
/// 1. Any plan: an exploration-only goal (see [`is_exploration_only`]) that
///    other goals depend on is folded into those dependents — its description
///    becomes discovery the dependent does first, its acceptance criteria and
///    tags are added to the dependent's, and the dependent inherits its
///    dependencies. A goal whose own words ask for a change is never folded.
/// 2. A ROUTINE plan only: goals with positive evidence that they are one
///    change — they name an overlapping repo area, or they carry the same
///    non-empty acceptance criteria (so neither is independently verifiable)
///    — are merged into one goal whose description numbers the parts and
///    whose criteria and tags are the union. Goals with no such evidence are
///    left as planned. Dependencies are rewritten onto the merged goals; a
///    merge that would create a cycle is skipped and reported.
///
/// A plan whose indices or dependencies are already invalid is returned
/// unchanged, for the existing validation to reject.
pub(crate) fn guard_plan(
    goals: Vec<ProposedGoal>,
    complexity: PlanningComplexity,
) -> (Vec<ProposedGoal>, PlanGuardReport) {
    let mut report = PlanGuardReport {
        complexity: complexity.as_str().to_string(),
        goals_before: goals.len(),
        goals_after: goals.len(),
        ..Default::default()
    };
    if goals.len() < 2 || goal_state::topological_order(&goals).is_err() {
        return (goals, report);
    }
    let goals = fold_exploration(goals, &mut report);
    let goals = if complexity == PlanningComplexity::Routine {
        merge_same_area(goals, &mut report)
    } else {
        goals
    };
    report.goals_after = goals.len();
    (goals, report)
}

fn goal_text(goal: &ProposedGoal) -> String {
    format!("{} {}", goal.title, goal.description)
}

/// An exploration-only goal, decided by structure first:
/// * other goals depend on it, and every one of them asks for a change (it is
///   a prerequisite scaffold for an implementation — a lone review goal, or
///   a review feeding more review for a review request, is untouched);
/// * its own title and description ask for no change
///   ([`text_has_change_keyword`]) — its acceptance criteria are not asked,
///   because a verification command (`npm run build`) is not change intent;
/// * it reads as discovery: the read-only vocabulary
///   (`infer_expects_change` on its text is false) or a
///   [`DISCOVERY_TITLE_VERBS`] first word;
/// * no acceptance criterion names an artefact (a path or file), so there is
///   no deliverable a fold could lose.
fn is_exploration_only(goals: &[ProposedGoal], index: usize) -> bool {
    let goal = &goals[index];
    let mut dependents = goals
        .iter()
        .enumerate()
        .filter(|(j, other)| *j != index && other.depends_on.contains(&index))
        .peekable();
    if dependents.peek().is_none()
        || !dependents.all(|(_, other)| text_has_change_keyword(&goal_text(other)))
    {
        return false;
    }
    let text = goal_text(goal);
    if text_has_change_keyword(&text) {
        return false;
    }
    let first_title_word = goal
        .title
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| !w.is_empty())
        .map(str::to_ascii_lowercase);
    let reads_as_discovery = !infer_expects_change(&[], &text)
        || first_title_word.is_some_and(|w| DISCOVERY_TITLE_VERBS.contains(&w.as_str()));
    reads_as_discovery
        && !goal
            .acceptance_criteria
            .iter()
            .any(|c| criterion_names_artefact(c))
}

fn fold_exploration(
    mut goals: Vec<ProposedGoal>,
    report: &mut PlanGuardReport,
) -> Vec<ProposedGoal> {
    while let Some(e) = (0..goals.len()).find(|&i| is_exploration_only(&goals, i)) {
        let explorer = goals.remove(e);
        let shift = |d: usize| if d > e { d - 1 } else { d };
        let inherited: Vec<usize> = explorer.depends_on.iter().map(|&d| shift(d)).collect();
        let mut into = Vec::new();
        for (j, goal) in goals.iter_mut().enumerate() {
            let depended = goal.depends_on.contains(&e);
            let mut deps: Vec<usize> = goal
                .depends_on
                .iter()
                .filter(|&&d| d != e)
                .map(|&d| shift(d))
                .collect();
            if depended {
                for &d in &inherited {
                    if d != j && !deps.contains(&d) {
                        deps.push(d);
                    }
                }
                goal.description = format!(
                    "{}\n\nDiscovery this goal includes (folded in from the exploration goal \
                     '{}'): {}",
                    goal.description, explorer.title, explorer.description
                );
                union_into(&mut goal.acceptance_criteria, &explorer.acceptance_criteria);
                union_into(&mut goal.tags, &explorer.tags);
                into.push(goal.title.clone());
            }
            goal.depends_on = deps;
        }
        report.folded_exploration.push(FoldedExploration {
            title: explorer.title,
            into,
        });
    }
    goals
}

fn union_into(target: &mut Vec<String>, extra: &[String]) {
    for item in extra {
        if !target.iter().any(|t| t.trim() == item.trim()) {
            target.push(item.clone());
        }
    }
}

fn merge_same_area(goals: Vec<ProposedGoal>, report: &mut PlanGuardReport) -> Vec<ProposedGoal> {
    let n = goals.len();
    if n < 2 {
        return goals;
    }
    let areas: Vec<BTreeSet<String>> = goals.iter().map(goal_areas).collect();
    let checks: Vec<BTreeSet<String>> = goals
        .iter()
        .map(|g| {
            g.acceptance_criteria
                .iter()
                .map(|c| {
                    c.split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                })
                .filter(|c| !c.is_empty())
                .collect()
        })
        .collect();
    // Positive evidence only: an overlapping named area (`is_disjoint` is
    // true when either side names none), or identical non-empty checks.
    let one_change = |a: usize, b: usize| {
        !areas[a].is_disjoint(&areas[b]) || (!checks[a].is_empty() && checks[a] == checks[b])
    };

    let mut parent: Vec<usize> = (0..n).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for a in 0..n {
        for b in (a + 1)..n {
            if one_change(a, b) {
                let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
                if ra != rb {
                    parent[ra.max(rb)] = ra.min(rb);
                }
            }
        }
    }
    // Groups in order of their first member; members in plan order.
    let mut group_of = vec![0usize; n];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut root_group: Vec<Option<usize>> = vec![None; n];
    for (i, group_slot) in group_of.iter_mut().enumerate() {
        let r = root(&mut parent, i);
        let g = match root_group[r] {
            Some(g) => g,
            None => {
                groups.push(Vec::new());
                root_group[r] = Some(groups.len() - 1);
                groups.len() - 1
            }
        };
        groups[g].push(i);
        *group_slot = g;
    }
    if groups.len() == n {
        return goals;
    }

    let mut merged: Vec<ProposedGoal> = Vec::with_capacity(groups.len());
    let mut merges: Vec<MergedGoals> = Vec::new();
    for (g, members) in groups.iter().enumerate() {
        // Sorted and deduplicated by the set.
        let depends_on: Vec<usize> = members
            .iter()
            .flat_map(|&m| goals[m].depends_on.iter().map(|&d| group_of[d]))
            .filter(|&d| d != g)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if members.len() == 1 {
            let mut goal = goals[members[0]].clone();
            goal.depends_on = depends_on;
            merged.push(goal);
            continue;
        }
        let titles: Vec<String> = members.iter().map(|&m| goals[m].title.clone()).collect();
        let parts = members
            .iter()
            .enumerate()
            .map(|(k, &m)| format!("{}. {}: {}", k + 1, goals[m].title, goals[m].description))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut acceptance_criteria = Vec::new();
        let mut tags = Vec::new();
        for &m in members {
            union_into(&mut acceptance_criteria, &goals[m].acceptance_criteria);
            union_into(&mut tags, &goals[m].tags);
        }
        let title = titles.join("; ");
        merges.push(MergedGoals {
            titles: titles.clone(),
            into: title.clone(),
        });
        merged.push(ProposedGoal {
            title,
            description: format!(
                "One change in {} parts — do them together in this goal:\n\n{parts}",
                members.len()
            ),
            acceptance_criteria,
            tags,
            depends_on,
        });
    }
    if goal_state::topological_order(&merged).is_err() {
        report.merge_skipped = Some(
            "merging the same-area goals would create a dependency cycle; the plan was left \
             as the planner split it"
                .to_string(),
        );
        return goals;
    }
    report.merged = merges;
    merged
}

/// Tokens of free text that may be paths: split on whitespace, quotes,
/// brackets and separators, trailing sentence punctuation removed.
fn path_candidates(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '<' | '>'
            )
    })
    .map(|t| t.trim_end_matches(&['.', ':', '!', '?'][..]))
    .filter(|t| !t.is_empty())
}

fn looks_like_file_name(token: &str) -> bool {
    let Some((stem, ext)) = token.rsplit_once('.') else {
        return false;
    };
    stem.chars().count() >= 2
        && (1..=6).contains(&ext.len())
        && ext.chars().all(|c| c.is_ascii_alphabetic())
        && stem
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// A repo-relative path named in text, as components, or `None`. A token
/// with a slash counts when it reads as a path rather than "and/or": a file
/// name at the end, a trailing slash, or three or more components. URLs,
/// rooted paths (often web routes) and parent traversal are not repo paths.
fn repo_path_components(token: &str) -> Option<Vec<&str>> {
    if token.contains("://") || token.starts_with('/') || token.starts_with('~') {
        return None;
    }
    let token = token.trim_start_matches("./");
    if !token.contains('/') {
        return looks_like_file_name(token).then(|| vec![token]);
    }
    let components: Vec<&str> = token
        .split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    if components.is_empty()
        || components.contains(&"..")
        || !components.iter().all(|c| {
            c.chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '@' | '+'))
        })
    {
        return None;
    }
    let reads_as_path = components.last().is_some_and(|c| looks_like_file_name(c))
        || token.ends_with('/')
        || components.len() >= 3;
    reads_as_path.then_some(components)
}

/// Does an acceptance criterion name an artefact — a repo path or file, or a
/// rooted route/path such as `/api/prices`?
fn criterion_names_artefact(criterion: &str) -> bool {
    path_candidates(criterion).any(|t| {
        repo_path_components(t).is_some()
            || (t.starts_with('/')
                && !t.starts_with("//")
                && t.chars().skip(1).any(char::is_alphanumeric))
    })
}

/// The repo areas a goal names: for each repo path in its title, description
/// and criteria, the first two directory components (the directory of a
/// file; `.` for a bare file name at the root).
fn goal_areas(goal: &ProposedGoal) -> BTreeSet<String> {
    let mut areas = BTreeSet::new();
    let texts = std::iter::once(goal.title.as_str())
        .chain(std::iter::once(goal.description.as_str()))
        .chain(goal.acceptance_criteria.iter().map(String::as_str));
    for text in texts {
        for token in path_candidates(text) {
            let Some(components) = repo_path_components(token) else {
                continue;
            };
            let dirs = match components.split_last() {
                Some((last, dirs)) if looks_like_file_name(last) => dirs,
                _ => components.as_slice(),
            };
            let area = dirs.iter().take(2).copied().collect::<Vec<_>>().join("/");
            areas.insert(if area.is_empty() {
                ".".to_string()
            } else {
                area
            });
        }
    }
    areas
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn goal(title: &str, description: &str, criteria: &[&str], deps: &[usize]) -> ProposedGoal {
        ProposedGoal {
            title: title.to_string(),
            description: description.to_string(),
            acceptance_criteria: criteria.iter().map(|c| c.to_string()).collect(),
            tags: vec!["code_edit".to_string()],
            depends_on: deps.to_vec(),
        }
    }

    const ONE_GOAL: &str = r#"[{"title": "A", "description": "do A", "depends_on": []}]"#;

    // ── parser ──

    #[test]
    fn parse_planner_goals_reads_a_bare_array() {
        let goals = parse_planner_goals(ONE_GOAL).unwrap();
        assert_eq!(goals.len(), 1);
        assert_eq!(goals[0].title, "A");
    }

    #[test]
    fn parse_planner_goals_reads_an_array_wrapped_under_each_accepted_key() {
        for key in PLAN_WRAPPER_KEYS {
            let answer = format!(r#"{{"{key}": {ONE_GOAL}}}"#);
            let goals = parse_planner_goals(&answer)
                .unwrap_or_else(|e| panic!("wrapped under '{key}': {e}"));
            assert_eq!(goals.len(), 1, "{key}");
        }
        // The 2026-09-29 failure: "invalid type: map, expected a sequence".
        let failure = parse_planner_goals(&format!(r#"{{"steps": {ONE_GOAL}}}"#)).unwrap_err();
        assert_eq!(failure.kind, PlanParseFailureKind::Unparseable);
        assert!(failure.message.contains("steps"), "{}", failure.message);
    }

    #[test]
    fn parse_planner_goals_reads_a_fenced_answer() {
        let answer = format!("```json\n{{\"goals\": {ONE_GOAL}}}\n```");
        assert_eq!(parse_planner_goals(&answer).unwrap().len(), 1);
    }

    #[test]
    fn parse_planner_goals_reads_through_prose_brackets_and_reasoning() {
        // Prose before and after, with a bracketed aside that is not JSON
        // (the 2026-09-29 "expected value at line 1 column 2" shape) and a
        // bracket inside a reasoning block.
        let answer = format!(
            "<think>maybe [1] goal? {{draft}}</think>[Plan] Here is the roadmap:\n\
             {{\"goals\": {ONE_GOAL}}}\nLet me know if you want changes."
        );
        let goals = parse_planner_goals(&answer).unwrap();
        assert_eq!(goals[0].title, "A");
    }

    #[test]
    fn parse_planner_goals_classifies_a_cut_off_answer_as_truncated() {
        let answer = r#"{"goals": [{"title": "A", "description": "do A"}, {"title": "B", "descr"#;
        let failure = parse_planner_goals(answer).unwrap_err();
        assert_eq!(failure.kind, PlanParseFailureKind::Truncated, "{failure}");
        // Truncation is never repaired into a shorter plan.
        let fenced = format!("```json\n{answer}");
        assert_eq!(
            parse_planner_goals(&fenced).unwrap_err().kind,
            PlanParseFailureKind::Truncated
        );
    }

    #[test]
    fn parse_planner_goals_never_repairs_invalid_json() {
        for broken in [
            r#"[{"title": "A", "description": "do A"},]"#,
            "{\"goals\": [{\"title\": \"A\", \"description\": \"d\", \"depends_on\": []  // none\n}]}",
        ] {
            let failure = parse_planner_goals(broken).unwrap_err();
            assert_eq!(failure.kind, PlanParseFailureKind::Unparseable, "{broken}");
        }
    }

    #[test]
    fn parse_planner_goals_calls_garbage_unparseable() {
        for garbage in [
            "not json at all",
            "",
            "[]",
            "{\"goals\": []}",
            "[1, 2]",
            "42",
        ] {
            let failure = parse_planner_goals(garbage).unwrap_err();
            assert_eq!(
                failure.kind,
                PlanParseFailureKind::Unparseable,
                "{garbage:?}"
            );
        }
    }

    #[test]
    fn a_reply_that_filled_the_output_cap_and_did_not_parse_is_truncated() {
        let reply = PlannerReply {
            text: "I will now list the goals:".to_string(),
            hit_output_cap: true,
        };
        assert_eq!(
            classify_reply(&reply).unwrap_err().kind,
            PlanParseFailureKind::Truncated
        );
        let complete = PlannerReply {
            text: ONE_GOAL.to_string(),
            hit_output_cap: true,
        };
        assert!(classify_reply(&complete).is_ok());
    }

    #[test]
    fn repair_instruction_is_bounded_and_names_the_schema() {
        let long = PlanParseFailure {
            kind: PlanParseFailureKind::Unparseable,
            message: "x".repeat(10_000),
        };
        let text = repair_instruction(&long);
        assert!(text.len() <= PLANNER_REPAIR_INSTRUCTION_MAX_BYTES);
        assert!(text.contains("\"depends_on\""), "{text}");
        let cut = PlanParseFailure {
            kind: PlanParseFailureKind::Truncated,
            message: String::new(),
        };
        assert!(repair_instruction(&cut).contains("shorter"));
    }

    // ── one repair round ──

    #[tokio::test]
    async fn plan_with_one_repair_asks_exactly_twice_then_gives_up() {
        let calls = AtomicUsize::new(0);
        let mut repairs = 0u32;
        let result = plan_with_one_repair(
            |repair| {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(repair.is_some(), n == 1, "only the second ask is a repair");
                async move {
                    Ok(PlannerReply {
                        text: "no plan here".to_string(),
                        hit_output_cap: false,
                    })
                }
            },
            &mut repairs,
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(repairs, 1);
        match result {
            Err(PlanAttemptError::Parse { raw, failure }) => {
                assert_eq!(raw, "no plan here");
                assert_eq!(failure.kind, PlanParseFailureKind::Unparseable);
                assert!(failure.message.contains("after one repair round"));
            }
            other => panic!("expected a parse failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn plan_with_one_repair_returns_the_repaired_plan() {
        let calls = AtomicUsize::new(0);
        let mut repairs = 0u32;
        let goals = plan_with_one_repair(
            |repair| {
                calls.fetch_add(1, Ordering::SeqCst);
                let text = match repair {
                    None => r#"{"steps": []}"#.to_string(),
                    Some(r) => {
                        assert!(r.failure.message.contains("steps"));
                        ONE_GOAL.to_string()
                    }
                };
                async move {
                    Ok(PlannerReply {
                        text,
                        hit_output_cap: false,
                    })
                }
            },
            &mut repairs,
        )
        .await
        .unwrap();
        assert_eq!(goals.len(), 1);
        assert_eq!((calls.load(Ordering::SeqCst), repairs), (2, 1));
    }

    #[tokio::test]
    async fn plan_with_one_repair_does_not_repair_a_clean_answer_or_a_provider_error() {
        let mut repairs = 0u32;
        let calls = AtomicUsize::new(0);
        let ok = plan_with_one_repair(
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async {
                    Ok(PlannerReply {
                        text: ONE_GOAL.to_string(),
                        hit_output_cap: false,
                    })
                }
            },
            &mut repairs,
        )
        .await;
        assert!(ok.is_ok());
        let err = plan_with_one_repair(
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Err::<PlannerReply, String>("provider down".to_string()) }
            },
            &mut repairs,
        )
        .await;
        assert!(matches!(err, Err(PlanAttemptError::Provider(ref e)) if e == "provider down"));
        assert_eq!((calls.load(Ordering::SeqCst), repairs), (2, 0));
    }

    // ── planner outcomes and demotion ──

    #[test]
    fn a_planner_is_demoted_after_repeated_unusable_answers_and_recovers_on_success() {
        let mut log = PlannerOutcomeLog::default();
        let p = planner_key("provider-a", "model-x");
        assert!(log.demotion(&p).is_none(), "no record, no demotion");
        log.record(&p, PlannerOutcome::Unparseable, 900);
        assert!(log.demotion(&p).is_none(), "one failure is not a pattern");
        // A provider error is counted but never a demotion signal.
        log.record(&p, PlannerOutcome::ProviderError, 10);
        assert!(log.demotion(&p).is_none());
        log.record(&p, PlannerOutcome::Truncated, 1_200);
        let evidence = log
            .demotion(&p)
            .expect("2 of the last 2 answers were unusable");
        assert!(evidence.contains("unparseable, truncated"), "{evidence}");

        // A success lifts the demotion at once.
        log.record(&p, PlannerOutcome::Success, 300);
        assert!(log.demotion(&p).is_none());
        // [truncated, success, unparseable]: 2 of 3, latest unusable.
        log.record(&p, PlannerOutcome::Unparseable, 400);
        assert!(log.demotion(&p).is_some());
        // [success, unparseable, success]: recovered.
        log.record(&p, PlannerOutcome::Success, 250);
        assert!(log.demotion(&p).is_none());

        let record = log.get(&p).unwrap();
        assert_eq!(record.recent.len(), PLANNER_OUTCOME_WINDOW);
        assert_eq!(
            (
                record.successes,
                record.parse_failures,
                record.truncations,
                record.provider_errors
            ),
            (2, 2, 1, 1)
        );
        assert_eq!(record.last_latency_ms, Some(250));
        assert_eq!(record.total_latency_ms, 900 + 10 + 1_200 + 300 + 400 + 250);

        // Keyed by provider/model: another planner is untouched.
        assert!(log
            .demotion(&planner_key("provider-b", "model-x"))
            .is_none());
    }

    // ── planner skip ──

    fn verdict_for(
        objective: &str,
        repo_files: &[String],
        refs: &[crate::cost_router::planner_complexity::IdentifierReferences],
    ) -> crate::cost_router::planner_complexity::PlanningComplexityVerdict {
        crate::cost_router::planner_complexity::assess_planning_complexity(
            &crate::cost_router::planner_complexity::PlanningFacts {
                objective,
                repo_file_count: repo_files.len(),
                repo_files,
                identifier_references: refs,
                history: Default::default(),
            },
        )
    }

    #[test]
    fn the_planner_is_skipped_for_a_routine_request_naming_an_existing_file() {
        let files = vec!["src/pagination.rs".to_string(), "src/lib.rs".to_string()];
        let v = verdict_for(
            "Fix the off-by-one in src/pagination.rs so the last page is included.",
            &files,
            &[],
        );
        let skip = planner_skip(&v, &files).expect("routine and names its file");
        assert_eq!(skip.target, "src/pagination.rs");
        assert_eq!(skip.label(), "skipped(routine_named_file)");

        // A traceback path is a target too.
        let v = verdict_for(
            "Crash:\n  File \"/opt/app/src/lib.rs\", line 3, in main",
            &files,
            &[],
        );
        let skip = planner_skip(&v, &files).expect("a traceback names the file");
        assert_eq!(skip.target, "src/lib.rs");
        assert_eq!(skip.reason, "routine_referenced_file");
    }

    #[test]
    fn the_planner_is_not_skipped_for_a_missing_file_or_a_complex_request() {
        let files = vec!["src/pagination.rs".to_string()];
        let missing = verdict_for("Fix the off-by-one in src/ghost.rs", &files, &[]);
        assert!(!missing.names_a_file());
        assert!(planner_skip(&missing, &files).is_none());
        // Greenfield: no repo file list, so a named file is not proven to
        // exist and the planner still runs.
        let greenfield = verdict_for("Create src/fizzbuzz.rs", &[], &[]);
        assert!(planner_skip(&greenfield, &[]).is_none());

        let many: Vec<String> = ["src/a.rs", "src/b.rs", "src/c.rs"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let complex = verdict_for("Split src/a.rs into src/b.rs and src/c.rs", &many, &[]);
        assert_eq!(
            complex.complexity,
            crate::cost_router::planner_complexity::PlanningComplexity::Complex
        );
        assert!(planner_skip(&complex, &many).is_none());
    }

    #[test]
    fn a_symbol_defined_in_one_file_is_a_target() {
        let refs = vec![
            crate::cost_router::planner_complexity::IdentifierReferences {
                identifier: "apply_discount".to_string(),
                defined_in: vec!["src/pricing.rs".to_string()],
                referenced_in: vec!["src/pricing.rs".to_string()],
            },
        ];
        let files = vec!["src/pricing.rs".to_string(), "src/cart.rs".to_string()];
        let v = verdict_for("apply_discount rounds the wrong way", &files, &refs);
        let skip = planner_skip(&v, &files).expect("one defining file");
        assert_eq!(skip.target, "src/pricing.rs");
        assert_eq!(skip.reason, "routine_named_symbol");
    }

    /// The synthesized roadmap has a planned goal's shape: one goal, the
    /// request's task line as title, the request as description, no
    /// dependencies, tags only from the roster — and it passes the same plan
    /// guard unchanged.
    #[test]
    fn the_synthesized_goal_has_the_planned_shape() {
        let request = "Fix the off-by-one in src/pagination.rs\n\nThe last page is dropped.";
        let roster: std::collections::BTreeSet<String> =
            ["code_edit".to_string(), "shell".to_string()].into();
        let goal = synthesized_single_goal(request, &roster);
        assert_eq!(goal.title, "Fix the off-by-one in src/pagination.rs");
        assert_eq!(goal.description, request);
        assert!(goal.depends_on.is_empty());
        assert!(goal.acceptance_criteria.is_empty());
        assert_eq!(goal.tags, vec!["code_edit".to_string()]);
        let (guarded, report) = guard_plan(vec![goal.clone()], PlanningComplexity::Routine);
        assert_eq!(guarded, vec![goal.clone()]);
        assert!(!report.changed());
        // It serializes exactly like a planner's goal.
        let as_json = serde_json::to_value(&goal).unwrap();
        let reparsed = parse_planner_goals(&format!("{{\"goals\": [{as_json}]}}")).unwrap();
        assert_eq!(reparsed, vec![goal]);

        let bare = synthesized_single_goal(request, &Default::default());
        assert!(bare.tags.is_empty(), "no roster tag, no tag");

        let long = format!("## {}", "word ".repeat(60));
        let title = task_line(&long);
        assert!(title.chars().count() <= SYNTHESIZED_TITLE_MAX_CHARS);
        assert!(title.ends_with('…') && title.starts_with("word"), "{title}");
    }

    // ── planner instructions ──

    #[test]
    fn planner_system_prompt_states_the_goal_count_and_forbids_explore_goals() {
        let routine = planner_system_prompt(PlanningComplexity::Routine);
        assert!(routine.contains("ROUTINE: expect exactly 1 goal"));
        assert!(routine.contains("unit of CHANGE"));
        assert!(
            !routine.contains("//"),
            "the schema carries no comment to copy"
        );
        let complex = planner_system_prompt(PlanningComplexity::Complex);
        assert!(complex.contains("COMPLEX"));
        assert!(!complex.contains("expect exactly 1 goal"));
    }

    // ── plan guard ──

    /// The exact plan the 2026-09-29 run created.
    fn explore_then_two_changes() -> Vec<ProposedGoal> {
        vec![
            ProposedGoal {
                title: "Explore frontend structure and identify entry pages".to_string(),
                description: "Examine the frontend/src/ directory to find the top 4 entry pages \
                              (home, blog index, specific blog posts) and understand how pages \
                              and hero sections are currently implemented. Verify what \
                              components exist for hero sections."
                    .to_string(),
                acceptance_criteria: vec!["run `npm run build`".to_string()],
                tags: vec!["code_edit".to_string(), "shell".to_string()],
                depends_on: vec![],
            },
            goal(
                "Implement hero improvements on top 4 entry pages",
                "For each of the top 4 entry pages: (1) add/update h1 heading matching page \
                 title, (2) ensure core answer/summary table is visible above fold on mobile, \
                 (3) add clear internal link CTA. Work in the same files that already render \
                 these pages.",
                &["run `npm run build`"],
                &[0],
            ),
            goal(
                "Create A/B test for Canadian grocery stores blog post",
                "Implement A/B test infrastructure on \
                 /blog/canadian-grocery-stores-ranked-by-price-2026/ with two variants: \
                 original hero vs revised hero with summary table above fold and internal CTA. \
                 Use a flag or variant system to serve different versions.",
                &["run `npm run build`"],
                &[0],
            ),
        ]
    }

    #[test]
    fn guard_collapses_the_explore_then_change_plan_into_one_change_goal() {
        let (goals, report) = guard_plan(explore_then_two_changes(), PlanningComplexity::Routine);
        assert_eq!(goals.len(), 1, "{goals:#?}");
        let only = &goals[0];
        assert!(only.depends_on.is_empty());
        assert_eq!(
            only.acceptance_criteria,
            vec!["run `npm run build`".to_string()]
        );
        assert!(only.tags.contains(&"shell".to_string()));
        assert!(
            infer_expects_change(&only.acceptance_criteria, &only.description),
            "the merged goal expects a change"
        );
        assert!(only.description.contains("hero improvements"));
        assert!(only.description.contains("A/B test"));
        assert!(only.description.contains("frontend/src/"), "discovery kept");

        assert!(report.changed());
        assert_eq!((report.goals_before, report.goals_after), (3, 1));
        assert_eq!(report.folded_exploration.len(), 1);
        assert_eq!(
            report.folded_exploration[0].title,
            "Explore frontend structure and identify entry pages"
        );
        assert_eq!(report.folded_exploration[0].into.len(), 2);
        assert_eq!(report.merged.len(), 1);
        assert_eq!(report.merged[0].titles.len(), 2);
        let json = report.to_json();
        assert_eq!(json["goals_after"], 1);
        assert_eq!(json["complexity"], "routine");
    }

    #[test]
    fn guard_keeps_a_genuine_two_area_plan_with_independent_checks() {
        let plan = vec![
            goal(
                "Add a prices API endpoint",
                "Add GET /api/prices in backend/src/routes/prices.ts returning the price list.",
                &["`npm --prefix backend test` passes"],
                &[],
            ),
            goal(
                "Add a prices page",
                "Add frontend/src/pages/Prices.tsx that renders the list from the endpoint.",
                &["`npm --prefix frontend run build` passes"],
                &[0],
            ),
        ];
        let (goals, report) = guard_plan(plan.clone(), PlanningComplexity::Routine);
        assert_eq!(goals, plan);
        assert!(!report.changed(), "{report:?}");
    }

    #[test]
    fn guard_leaves_a_routine_plan_without_evidence_of_one_change() {
        // No named area and no checks: nothing proves these are one change.
        let plan = vec![
            goal("Fixture A", "first", &[], &[]),
            goal("Fixture B", "second", &[], &[0]),
        ];
        let (goals, report) = guard_plan(plan.clone(), PlanningComplexity::Routine);
        assert_eq!(goals, plan);
        assert!(!report.changed());
        // A review plan for a review request keeps its review goals.
        let review = vec![
            goal("Audit the retry policy A", "first", &[], &[]),
            goal("Audit the retry policy B", "second", &[], &[0]),
        ];
        let (goals, report) = guard_plan(review.clone(), PlanningComplexity::Routine);
        assert_eq!(goals, review);
        assert!(report.folded_exploration.is_empty());
    }

    #[test]
    fn guard_does_not_merge_a_complex_plan() {
        let plan = vec![
            goal(
                "Update parser",
                "Update the parser.",
                &["`cargo test` passes"],
                &[],
            ),
            goal(
                "Update printer",
                "Update the printer.",
                &["`cargo test` passes"],
                &[0],
            ),
        ];
        let (goals, report) = guard_plan(plan.clone(), PlanningComplexity::Complex);
        assert_eq!(goals, plan);
        assert!(report.merged.is_empty());
        // The same plan, routine, is one change.
        let (routine, _) = guard_plan(plan, PlanningComplexity::Routine);
        assert_eq!(routine.len(), 1);
    }

    #[test]
    fn guard_never_folds_a_goal_that_asks_for_a_change_or_names_an_artefact() {
        let asks_for_change = vec![
            goal(
                "Explore and fix the login redirect",
                "Investigate the redirect and fix it.",
                &["`npm test` passes"],
                &[],
            ),
            goal(
                "Add a test",
                "Add a regression test.",
                &["`npm test` passes"],
                &[0],
            ),
        ];
        let (_, report) = guard_plan(asks_for_change, PlanningComplexity::Complex);
        assert!(report.folded_exploration.is_empty());

        let names_artefact = vec![
            goal(
                "Audit the API surface",
                "Review the public API.",
                &["docs/api-audit.md exists"],
                &[],
            ),
            goal(
                "Rename handlers",
                "Rename the handlers.",
                &["`npm test` passes"],
                &[0],
            ),
        ];
        let (_, report) = guard_plan(names_artefact, PlanningComplexity::Complex);
        assert!(report.folded_exploration.is_empty());

        // A review with nothing depending on it is a deliverable, not a
        // scaffold.
        let lone = vec![
            goal("Review the API", "Review the API.", &[], &[]),
            goal(
                "Update docs",
                "Update the docs.",
                &["`npm test` passes"],
                &[],
            ),
        ];
        let (_, report) = guard_plan(lone, PlanningComplexity::Complex);
        assert!(report.folded_exploration.is_empty());
    }

    #[test]
    fn guard_rewrites_dependencies_consistently_when_folding() {
        // 0 change → 1 explore (depends on 0) → 2 change (depends on 1).
        let plan = vec![
            goal(
                "Add the schema",
                "Add the schema in db/schema/prices.sql.",
                &["a"],
                &[],
            ),
            goal(
                "Explore the callers",
                "Explore how the callers use it.",
                &["b"],
                &[0],
            ),
            goal("Update the callers", "Update the callers.", &["c"], &[1]),
        ];
        let (goals, report) = guard_plan(plan, PlanningComplexity::Complex);
        assert_eq!(goals.len(), 2);
        assert_eq!(goals[1].title, "Update the callers");
        assert_eq!(
            goals[1].depends_on,
            vec![0],
            "inherits the explorer's dependency"
        );
        assert_eq!(
            goals[1].acceptance_criteria,
            vec!["c".to_string(), "b".to_string()]
        );
        assert_eq!(
            report.folded_exploration[0].into,
            vec!["Update the callers"]
        );
    }

    #[test]
    fn guard_leaves_invalid_plans_for_validation() {
        let cyclic = vec![
            goal("Add a", "Add a.", &[], &[1]),
            goal("Add b", "Add b.", &[], &[0]),
        ];
        let (goals, report) = guard_plan(cyclic.clone(), PlanningComplexity::Routine);
        assert_eq!(goals, cyclic);
        assert!(!report.changed());
    }

    #[test]
    fn repo_paths_are_told_apart_from_prose_slashes() {
        assert!(repo_path_components("add/update").is_none());
        assert!(repo_path_components("/blog/post/").is_none());
        assert!(repo_path_components("https://example.com/a/b").is_none());
        assert_eq!(
            repo_path_components("frontend/src/").unwrap(),
            vec!["frontend", "src"]
        );
        assert_eq!(
            repo_path_components("src/lib.rs").unwrap(),
            vec!["src", "lib.rs"]
        );
        assert!(repo_path_components("e.g").is_none());
        assert!(criterion_names_artefact("GET /api/prices returns 200"));
        assert!(!criterion_names_artefact("run `npm run build`"));
    }

    #[test]
    fn planner_roster_is_bounded_hashed_and_prioritizes_selected_routes() {
        use crate::cost_router::inventory::{
            build_snapshot, AdapterInput, InventoryInputs, PinInput,
        };
        use crate::providers::base::{
            AdapterAuth, AdapterContract, AdapterLocality, BillingClass, ProviderType,
        };

        let snapshot = build_snapshot(
            InventoryInputs {
                adapters: vec![
                    AdapterInput {
                        id: "vendor_a".to_string(),
                        provider_type: ProviderType::Custom,
                        contract: AdapterContract {
                            billing: BillingClass::MeteredApi,
                            locality: AdapterLocality::Remote,
                            auth: AdapterAuth::Keyless,
                            is_cli: false,
                            endpoint: Some("https://private.invalid:443".to_string()),
                        },
                        configured: true,
                        known_models: vec![("model-a".to_string(), Some(32_000))],
                    },
                    AdapterInput {
                        id: "vendor_z".to_string(),
                        provider_type: ProviderType::Custom,
                        contract: AdapterContract {
                            billing: BillingClass::Subscription,
                            locality: AdapterLocality::Remote,
                            auth: AdapterAuth::Keyless,
                            is_cli: false,
                            endpoint: None,
                        },
                        configured: true,
                        known_models: vec![("model-z".to_string(), None)],
                    },
                    AdapterInput {
                        id: "vendor_hidden".to_string(),
                        provider_type: ProviderType::Custom,
                        contract: AdapterContract {
                            billing: BillingClass::Subscription,
                            locality: AdapterLocality::Remote,
                            auth: AdapterAuth::Keyless,
                            is_cli: false,
                            endpoint: None,
                        },
                        configured: false,
                        known_models: vec![("not-user-configured".to_string(), None)],
                    },
                ],
                pins: vec![PinInput {
                    label: "edit".into(),
                    provider: "vendor_z".into(),
                    model: "model-z".into(),
                }],
                price_snapshot_id: "test-price".to_string(),
                roster_version: "test-roster".to_string(),
                ..Default::default()
            },
            &|_, _| None,
        );
        let roster = planner_model_roster_context(
            &snapshot,
            &[crate::cost_router::RoleModel {
                provider: "vendor_z".to_string(),
                model: "model-z".to_string(),
            }],
        );
        assert_eq!(
            roster.total_candidates, 2,
            "unconfigured reference models are not presented as user-configured routes"
        );
        assert!(
            roster.prompt_block.find("vendor_z").unwrap()
                < roster.prompt_block.find("vendor_a").unwrap()
        );
        assert!(roster.prompt_block.contains("roster_complete=true"));
        assert_eq!(roster.omitted_candidates, 0);
        assert!(roster.prompt_block.contains("\"availability\":\"unknown\""));
        assert!(roster.prompt_block.contains("\"derived_pool\":true"));
        assert!(roster
            .prompt_block
            .contains("\"price_io_proxy_usd_per_mtok\":null"));
        assert!(roster.prompt_block.contains("\"pins\":[\"edit\"]"));
        assert!(!roster.prompt_block.contains("private.invalid"));
        assert!(roster.prompt_block.len() < 3_200);
        assert_eq!(
            roster.roster_hash,
            planner_model_roster_context(&snapshot, &[]).roster_hash,
            "priority presentation must not change the full roster digest",
        );

        let alias_snapshot = build_snapshot(
            InventoryInputs {
                adapters: vec![
                    AdapterInput {
                        id: "vendor_a".to_string(),
                        provider_type: ProviderType::Custom,
                        contract: AdapterContract {
                            billing: BillingClass::MeteredApi,
                            locality: AdapterLocality::Remote,
                            auth: AdapterAuth::ApiKey,
                            is_cli: false,
                            endpoint: Some("https://same.invalid:443".to_string()),
                        },
                        configured: true,
                        known_models: vec![("shared-model".to_string(), Some(32_000))],
                    },
                    AdapterInput {
                        id: "vendor_b".to_string(),
                        provider_type: ProviderType::Custom,
                        contract: AdapterContract {
                            billing: BillingClass::MeteredApi,
                            locality: AdapterLocality::Remote,
                            auth: AdapterAuth::ApiKey,
                            is_cli: false,
                            endpoint: Some("https://same.invalid:443".to_string()),
                        },
                        configured: true,
                        known_models: vec![("shared-model".to_string(), Some(32_000))],
                    },
                ],
                pins: vec![PinInput {
                    label: "review".into(),
                    provider: "vendor_b".into(),
                    model: "shared-model".into(),
                }],
                price_snapshot_id: "test-price".to_string(),
                roster_version: "alias-roster".to_string(),
                ..Default::default()
            },
            &|_, _| {
                Some(crate::providers::canonical::Pricing {
                    input: Some(1.0),
                    output: Some(2.0),
                    cache_read: None,
                    cache_write: None,
                })
            },
        );
        let alias_roster = planner_model_roster_context(&alias_snapshot, &[]);
        assert_eq!(alias_roster.total_candidates, 2);
        assert!(alias_roster.prompt_block.contains("vendor_a/shared-model"));
        assert!(alias_roster.prompt_block.contains("vendor_b/shared-model"));
        assert!(alias_roster.prompt_block.contains("\"pins\":[\"review\"]"));

        let large_snapshot = build_snapshot(
            InventoryInputs {
                adapters: vec![AdapterInput {
                    id: "vendor_many".to_string(),
                    provider_type: ProviderType::Custom,
                    contract: AdapterContract {
                        billing: BillingClass::MeteredApi,
                        locality: AdapterLocality::Remote,
                        auth: AdapterAuth::Keyless,
                        is_cli: false,
                        endpoint: None,
                    },
                    configured: true,
                    known_models: (0..40)
                        .map(|index| (format!("model-{index:02}"), Some(16_000)))
                        .collect(),
                }],
                price_snapshot_id: "test-price".to_string(),
                roster_version: "large-roster".to_string(),
                ..Default::default()
            },
            &|_, _| None,
        );
        let bounded = planner_model_roster_context(&large_snapshot, &[]);
        assert_eq!(bounded.total_candidates, 40);
        assert!(bounded.included_candidates <= PLANNER_MODEL_ROSTER_MAX_ROWS);
        assert!(bounded.omitted_candidates > 0);
        assert!(!bounded.complete);
        assert!(bounded.prompt_block.contains("roster_complete=false"));
        assert!(bounded.prompt_block.len() < 3_200);
        let selected = planner_model_roster_context(
            &large_snapshot,
            &[crate::cost_router::RoleModel {
                provider: "vendor_many".to_string(),
                model: "model-39".to_string(),
            }],
        );
        assert!(
            selected.prompt_block.contains("vendor_many/model-39"),
            "selected route remains visible even when the full roster is truncated"
        );
    }
}
