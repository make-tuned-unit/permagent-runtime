//! Upfront difficulty assessment: which rung of the ladder a goal should START on.
//!
//! The escalation ladder ([`super::escalation`]) is reactive — begin cheap,
//! climb when verification fails, carrying a handoff. That is the right shape,
//! because a failed verification is *measured* evidence a model was not up to
//! the job, where any upfront guess is a prediction. But starting every goal on
//! the cheapest rung wastes a full dispatch on work that was obviously hard,
//! and starting every goal high is the expense the ladder exists to avoid.
//!
//! This narrows the starting rung, and deliberately does no more than that. The
//! ladder still owns the outcome: a goal assessed Cheap that turns out hard
//! escalates on its own.
//!
//! ## Deterministic and zero-LLM, on purpose
//!
//! No model is asked how hard a goal is. A router that consults an LLM can be
//! argued into the expensive tier by the very prompt it is pricing — a goal
//! whose description says "this is extremely complex, use the best model" would
//! route itself, and prompt text is attacker-influenced in any shared project.
//! It is also unbudgetable: a call to decide whether to spend is a call.
//!
//! The same reasoning as [`crate::cards::title_similarity`]: a decision that a
//! model makes is a decision a model can be talked out of.
//!
//! ## What it reads
//!
//! Signals that correlate with difficulty and are cheap to observe, read with
//! one asymmetry: the goal's free-text title and body can only route it DOWN.
//! Raising the tier takes structure (breadth), an explicit tier pin, or an
//! explicit `tags` entry — never prose, which is written by whoever, or
//! whatever, filed the goal.

use serde::{Deserialize, Serialize};

use super::recommend::WorkflowRole;
use super::tier::Tier;

/// Domain/risk class for a goal or roadmap objective — refines the coarse
/// `Reasoning` vs `Mechanical` split (HARNESS_ROUTER_GAP_ANALYSIS Gap 4) so
/// blog posts, copy edits, FAQ/JSON-LD, and docs do not inherit backend-rewrite
/// model tiers or heavy verification scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskDomain {
    /// Blog posts, marketing copy, docs, FAQ/JSON-LD, static HTML/CSS/MD.
    ContentAndWeb,
    /// Single-file mechanical edits (typo, rename, lint, formatting).
    Mechanical,
    /// Scoped application code (bug fix, feature, test, UI component).
    StandardCode,
    /// Multi-file architecture, backend rewrite, migration, concurrency, security.
    HighStakes,
}

/// Complete role + verification-scope plan derived deterministically from a
/// goal's structure and metadata (zero LLM calls).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskRoutingPlan {
    pub domain: TaskDomain,
    pub planner_role: WorkflowRole,
    pub worker_role: WorkflowRole,
    pub reviewer_role: WorkflowRole,
    pub verify_scope: &'static str,
    pub reason: &'static str,
}

/// Recent spend and health per provider so dynamic task routing can spread
/// spend across configured providers and skip accounts with open circuits or
/// billing refusals (e.g. low credit balance).
#[derive(Debug, Clone, Default)]
pub struct ProviderUsageBalance {
    /// Recent spend (USD) keyed by canonical provider id (e.g. "anthropic",
    /// "custom_deepseek", "minimax", "moonshot", "zai").
    pub recent_spend_usd: std::collections::HashMap<String, f64>,
    /// Providers currently unavailable (circuit open, billing refusal, quota).
    pub excluded_providers: std::collections::HashSet<String>,
}

/// Resolved concrete model for one seat of a [`TaskRoutingPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BalancedSeatPick {
    pub provider: String,
    pub model: String,
    pub family: String,
}

/// Pick the best configured model for a role objectively (zero LLM calls, zero
/// vendor preference):
/// 1. Filter out excluded providers (circuit open / billing refusal) and models
///    that do not clear the role's capability floor (or that match
///    `avoid_family` for cross-family review).
/// 2. Keep candidates within `cost_band_ratio` (e.g. 1.35x) of the cheapest
///    floor-clearing candidate so we never overpay for routine work.
/// 3. Among those cost-competitive floor-clearing candidates, prefer the
///    provider with the **lowest recent spend** (usage-balance spreading),
///    breaking ties by lower blended cost, then higher edit/orchestration score.
pub fn select_balanced_seat(
    role: WorkflowRole,
    candidates: &[super::knowledge::ModelKnowledge],
    balance: &ProviderUsageBalance,
    avoid_family: Option<&str>,
) -> Option<BalancedSeatPick> {
    let floor = role.capability_floor();
    let eligible: Vec<&super::knowledge::ModelKnowledge> = candidates
        .iter()
        .filter(|m| !balance.excluded_providers.contains(m.provider))
        .filter(|m| floor.clears(m))
        .filter(|m| avoid_family.is_none_or(|f| m.family != f))
        .collect();
    if eligible.is_empty() {
        return None;
    }

    let min_cost = eligible
        .iter()
        .map(|m| m.blended_cost_per_mtok())
        .fold(f64::INFINITY, f64::min);
    // Candidates within 50% of the cheapest floor-clearing option compete on
    // usage balance (e.g. MiniMax-M4 $3.90, DeepSeek V4 Pro $5.28, GLM-5.2 $5.80
    // all compete cleanly without admitting $12–$60 frontier tiers); for free
    // local models (min_cost == 0.0), only free models stay in the band.
    let max_cost = if min_cost <= 0.0 {
        0.0
    } else {
        min_cost * 1.50
    };
    let mut band: Vec<&super::knowledge::ModelKnowledge> = eligible
        .into_iter()
        .filter(|m| m.blended_cost_per_mtok() <= max_cost + 1e-9)
        .collect();

    band.sort_by(|a, b| {
        let spend_a = balance
            .recent_spend_usd
            .get(a.provider)
            .copied()
            .unwrap_or(0.0);
        let spend_b = balance
            .recent_spend_usd
            .get(b.provider)
            .copied()
            .unwrap_or(0.0);
        spend_a
            .total_cmp(&spend_b)
            .then_with(|| {
                a.blended_cost_per_mtok()
                    .total_cmp(&b.blended_cost_per_mtok())
            })
            .then_with(|| {
                let score_a = match role {
                    WorkflowRole::Orchestrate | WorkflowRole::Review => a.orchestration_strength,
                    _ => a.edit_format_reliability,
                };
                let score_b = match role {
                    WorkflowRole::Orchestrate | WorkflowRole::Review => b.orchestration_strength,
                    _ => b.edit_format_reliability,
                };
                score_b.total_cmp(&score_a)
            })
            .then_with(|| a.provider.cmp(b.provider))
            .then_with(|| a.model.cmp(b.model))
    });

    band.first().map(|m| BalancedSeatPick {
        provider: m.provider.to_string(),
        model: m.model.to_string(),
        family: m.family.to_string(),
    })
}

/// Load 24-hour chargeable spend per provider from `cost_ledger` and open
/// circuit breakers from [`super::provider_circuit`] so dynamic seat selection
/// spreads usage across configured providers and skips unavailable ones.
/// Fails open (empty spend map) if `cost_ledger` does not exist yet.
pub async fn load_provider_usage_balance(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    session_id: Option<&str>,
    known_providers: &[&str],
) -> ProviderUsageBalance {
    let mut balance = ProviderUsageBalance::default();
    let cutoff = (chrono::Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
    if let Ok(rows) = sqlx::query_as::<_, (String, f64)>(
        "SELECT provider, COALESCE(SUM(cost_usd), 0.0) \
         FROM cost_ledger \
         WHERE is_chargeable = 1 AND provider IS NOT NULL AND ts >= ? \
         GROUP BY provider",
    )
    .bind(&cutoff)
    .fetch_all(pool)
    .await
    {
        for (provider, spend) in rows {
            if spend.is_finite() && spend >= 0.0 {
                balance.recent_spend_usd.insert(provider, spend);
            }
        }
    }
    if let Some(sid) = session_id {
        for provider in known_providers {
            if super::provider_circuit::is_open(sid, provider) {
                balance.excluded_providers.insert((*provider).to_string());
            }
        }
    }
    balance
}

/// Apply [`select_balanced_seat`] over the live configured, available models
/// captured in an [`super::inventory::InventorySnapshot`].
pub fn select_balanced_seat_from_snapshot(
    role: WorkflowRole,
    snapshot: &super::inventory::InventorySnapshot,
    balance: &ProviderUsageBalance,
    avoid_family: Option<&str>,
) -> Option<BalancedSeatPick> {
    let candidates: Vec<super::knowledge::ModelKnowledge> = snapshot
        .candidates()
        .iter()
        .filter(|c| {
            c.configured
                && c.adapter_registered
                && c.authenticated != Some(false)
                && c.model_enforceable
                && matches!(c.availability, super::inventory::Availability::Available)
        })
        .filter_map(|c| super::knowledge::lookup(&c.provider_id, &c.requested_model).copied())
        .collect();
    select_balanced_seat(role, &candidates, balance, avoid_family)
}

/// File extensions that mark a path as pure content / static web / docs.
const CONTENT_WEB_EXTENSIONS: &[&str] = &["md", "mdx", "html", "htm", "css", "txt", "xml", "svg"];

/// Path segments that mark a file as content/blog/docs even when authored in
/// data files (e.g. `src/content/blog/posts.ts`).
const CONTENT_WEB_PATH_MARKERS: &[&str] = &["/blog/", "/content/", "/docs/", "website/"];

fn is_content_web_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    if CONTENT_WEB_PATH_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    std::path::Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| CONTENT_WEB_EXTENSIONS.contains(&ext))
}

fn extract_explicit_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split_whitespace() {
        let token = raw.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '.'
            )
        });
        if token.is_empty()
            || token.starts_with("http://")
            || token.starts_with("https://")
            || token.starts_with('-')
        {
            continue;
        }
        let looks_like_path = token.contains('/')
            && token
                .rsplit('/')
                .next()
                .is_some_and(|leaf| leaf.contains('.') && leaf.len() > 2);
        let looks_like_named_file = !token.contains('/')
            && std::path::Path::new(token)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    let ext = ext.to_ascii_lowercase();
                    CONTENT_WEB_EXTENSIONS.contains(&ext.as_str())
                        || matches!(
                            ext.as_str(),
                            "rs" | "ts"
                                | "tsx"
                                | "js"
                                | "jsx"
                                | "py"
                                | "go"
                                | "rb"
                                | "java"
                                | "kt"
                                | "swift"
                                | "sql"
                                | "toml"
                                | "yaml"
                                | "yml"
                                | "json"
                        )
                });
        if (looks_like_path || looks_like_named_file) && !out.iter().any(|p| p == token) {
            out.push(token.to_string());
        }
    }
    out
}

fn collect_goal_paths(title: &str, description: &str, metadata: &serde_json::Value) -> Vec<String> {
    fn push_unique(paths: &mut Vec<String>, s: &str) {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !paths.iter().any(|p| p == trimmed) {
            paths.push(trimmed.to_string());
        }
    }

    let mut paths: Vec<String> = Vec::new();

    for key in [
        "paths",
        "scope_paths",
        "write_scope",
        "files",
        "target_files",
    ] {
        if let Some(arr) = metadata.get(key).and_then(serde_json::Value::as_array) {
            for item in arr.iter().filter_map(serde_json::Value::as_str) {
                push_unique(&mut paths, item);
            }
        }
    }
    if let Some(arr) = metadata
        .pointer("/roadmap_planning/planner_complexity_signals/named_files")
        .and_then(serde_json::Value::as_array)
    {
        for item in arr.iter().filter_map(serde_json::Value::as_str) {
            push_unique(&mut paths, item);
        }
    }
    if paths.is_empty() {
        for p in extract_explicit_paths(title) {
            push_unique(&mut paths, &p);
        }
        for p in extract_explicit_paths(description) {
            push_unique(&mut paths, &p);
        }
    }
    paths
}

/// Deterministic, zero-LLM domain classifier. Follows the same no-self-promotion
/// rule as [`assess_goal`]: free text can only route DOWN; promoting to
/// [`TaskDomain::HighStakes`] requires breadth (`> MANY_FILES` or
/// `> MANY_CRITERIA`) or explicit `HARD_SIGNALS` in `tags`.
pub fn classify_task_domain(
    title: &str,
    description: &str,
    metadata: &serde_json::Value,
) -> TaskDomain {
    let paths = collect_goal_paths(title, description, metadata);
    let criteria = metadata
        .get("acceptance_criteria")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let tagged_hard = metadata
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tags| {
            tags.iter().filter_map(serde_json::Value::as_str).any(|t| {
                let t = t.to_lowercase();
                HARD_SIGNALS.iter().any(|s| t.contains(s))
            })
        });

    if paths.len() > MANY_FILES || criteria > MANY_CRITERIA || tagged_hard {
        return TaskDomain::HighStakes;
    }
    if !paths.is_empty() && paths.iter().all(|p| is_content_web_path(p)) {
        return TaskDomain::ContentAndWeb;
    }
    if goal_meets_local_bar(title, description, metadata) {
        return TaskDomain::Mechanical;
    }
    TaskDomain::StandardCode
}

/// Derive a full per-role routing + verification-scope plan for a goal.
/// Callers map each `WorkflowRole` through the live derived/configured model
/// roster (`role_model_or_derived`) so every task automatically picks the
/// cheapest adequate model from the user's configured catalog.
pub fn task_routing_plan(
    title: &str,
    description: &str,
    metadata: &serde_json::Value,
) -> TaskRoutingPlan {
    let domain = classify_task_domain(title, description, metadata);
    match domain {
        TaskDomain::ContentAndWeb => TaskRoutingPlan {
            domain,
            planner_role: WorkflowRole::Mechanical,
            worker_role: WorkflowRole::Mechanical,
            reviewer_role: WorkflowRole::Review,
            verify_scope: "docs",
            reason:
                "content/static-web paths only — route to cheap capable tier and scoped docs verify",
        },
        TaskDomain::Mechanical => TaskRoutingPlan {
            domain,
            planner_role: WorkflowRole::Mechanical,
            worker_role: WorkflowRole::Local,
            reviewer_role: WorkflowRole::Review,
            verify_scope: "standard",
            reason: "single-file mechanical edit — start local/free and escalate only on failure",
        },
        TaskDomain::StandardCode => TaskRoutingPlan {
            domain,
            planner_role: WorkflowRole::Edit,
            worker_role: WorkflowRole::Edit,
            reviewer_role: WorkflowRole::Review,
            verify_scope: "standard",
            reason: "scoped application code — capable edit worker with cross-family review",
        },
        TaskDomain::HighStakes => TaskRoutingPlan {
            domain,
            planner_role: WorkflowRole::Orchestrate,
            worker_role: WorkflowRole::Orchestrate,
            reviewer_role: WorkflowRole::Orchestrate,
            verify_scope: "full",
            reason: "broad or reasoning-heavy change — frontier planner, worker, and final review",
        },
    }
}

/// Why a goal landed on its starting rung — carried into telemetry and the
/// dispatch snapshot so "why did this run on the expensive model?" is
/// answerable after the fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    pub tier: Tier,
    pub reason: &'static str,
}

/// Words that mark work as reasoning-heavy rather than mechanical. Matched only
/// against explicit `tags` metadata — never title or description — so free text
/// cannot promote a goal. Chosen for naming a KIND of work, not a degree of it:
/// "complex", "hard" and "difficult" are deliberately absent.
const HARD_SIGNALS: &[&str] = &[
    "architect",
    "architecture",
    "refactor",
    "redesign",
    "migrate",
    "migration",
    "concurrency",
    "race condition",
    "deadlock",
    "security",
    "vulnerability",
    "cryptograph",
    "performance",
    "optimize",
    "debug",
    "root cause",
    "algorithm",
    "schema change",
    "backwards compatib",
    "protocol",
];

/// Work that is well-specified and largely typing. Same rule: these name a kind
/// of edit, not a claimed difficulty.
pub(crate) const MECHANICAL_SIGNALS: &[&str] = &[
    "typo",
    "rename",
    "readme",
    "changelog",
    "comment",
    "docstring",
    "formatting",
    "lint",
    "gitignore",
    "bump",
    "add a test",
    "documentation",
];

/// Acceptance criteria above this count read as a multi-part goal.
pub(crate) const MANY_CRITERIA: usize = 5;
/// Files above this count read as a broad change.
pub(crate) const MANY_FILES: usize = 8;

/// Assess a goal's starting tier from its title, body and metadata.
///
/// Precedence is explicit intent → breadth → vocabulary → default. The default
/// is [`Tier::CheapCloud`], NOT the cheapest rung: local models cannot reliably
/// drive an agentic coding loop, and the ladder's job is to climb from a rung
/// that can at least attempt the work.
pub fn assess_goal(title: &str, description: &str, metadata: &serde_json::Value) -> Assessment {
    // 1. An explicit user pin always wins. Someone who has said which tier they
    //    want is not asking for an opinion.
    if let Some(pinned) = metadata.get("tier").and_then(serde_json::Value::as_str) {
        if let Some(tier) = tier_from_str(pinned) {
            return Assessment {
                tier,
                reason: "explicitly pinned on the goal",
            };
        }
    }

    // 2. Breadth. A goal touching many files or carrying many acceptance
    //    criteria is a coordination problem regardless of its vocabulary —
    //    structure is harder to fake than words.
    let criteria = metadata
        .get("acceptance_criteria")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    if criteria > MANY_CRITERIA {
        return Assessment {
            tier: Tier::Frontier,
            reason: "many acceptance criteria — a multi-part goal",
        };
    }
    let files = metadata
        .get("paths")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    if files > MANY_FILES {
        return Assessment {
            tier: Tier::Frontier,
            reason: "touches many files — a broad change",
        };
    }

    // 3. Vocabulary, with the promotion path narrowed to explicit `tags`: the
    //    title and body are prose the goal's author writes, so matching them
    //    lets a goal name its way onto the expensive rung. Mechanical signals
    //    still read title and body — they can only route DOWN.
    let tagged_hard = metadata
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tags| {
            tags.iter().filter_map(serde_json::Value::as_str).any(|t| {
                let t = t.to_lowercase();
                HARD_SIGNALS.iter().any(|s| t.contains(s))
            })
        });
    if tagged_hard {
        return Assessment {
            tier: Tier::Frontier,
            reason: "tagged as reasoning-heavy work",
        };
    }
    let haystack = format!("{} {}", title, description).to_lowercase();
    if MECHANICAL_SIGNALS.iter().any(|s| haystack.contains(s)) && criteria <= 1 {
        return Assessment {
            tier: Tier::LocalFree,
            reason: "mechanical, single-criterion edit",
        };
    }

    Assessment {
        tier: Tier::CheapCloud,
        reason: "no strong signal — start cheap and let the ladder climb",
    }
}

/// File extensions the on-device tier is expected to handle comfortably —
/// small, well-trodden scripting languages, not the exhaustive set of
/// "languages a local model can technically write."
///
/// R55b (HARNESS_LOOP_LOG.md "A52 analysis" point 2): narrowed to
/// `{py, js, ts, sh}` — `jsx`/`tsx` dropped. A React component file is
/// disproportionately likely to be one piece of a larger, cross-file UI
/// change (the exact shape A52 found sweeping partial-local goals into a
/// bigger decomposition), so it now falls through to the cheap-cloud
/// `Mechanical` rung instead of `Local`.
const LOCAL_LANGUAGE_EXTENSIONS: &[&str] = &["py", "js", "ts", "sh"];

/// Dispatch-recovery fix (2026-09-21 measured incident): a two-file
/// analytics goal, wordless of any mechanical vocabulary, routed to
/// `ollama/qwen2.5:7b` on file-count and language alone and failed —
/// recovery was then expensive (`interrupt_agent` refused, `steer_goal`
/// unsupported for permagent workers, `goal_advance --worker claude_code`
/// refused headless), and the goal was finally re-dispatched at the
/// `edit` tier after ~38 turns and $2.19 committed with zero files
/// written. The old ceiling let ANY goal with up to two files in a known
/// language default to `Local`, treating "nothing disqualifies it" as
/// evidence it fit. It doesn't: absence of a build-system/refactor signal
/// is not the same as the change actually being mechanical. Narrowed to
/// exactly one file — the local tier's default now requires POSITIVE
/// evidence ([`goal_meets_local_bar`]), and a single file is the most that
/// evidence can be asked to cover before "how many files does this touch"
/// stops being a question a human can answer without reading the diff.
const LOCAL_MAX_FILES: usize = 1;

/// R55b (`## A52 analysis` point 2, `harness-refactor-shipping-quote-
/// signature`'s 3-of-6 Local split): free-text markers meaning a goal is
/// part of a larger cross-file change even when its OWN `paths` list is
/// short — a single call-site edit that names, in its own prose, that it
/// is one caller among many of a changed signature. Matched against the
/// goal's title, description AND acceptance criteria; per this module's
/// existing DOWN-only asymmetry (see the module doc comment), these can
/// only DENY the `Local` shortcut — never promote a goal to `Orchestrate`
/// on their own; an untagged goal that merely happens to mention one of
/// these words still lands on `Edit`, not `Orchestrate`.
const LOCAL_INELIGIBLE_TEXT_SIGNALS: &[&str] = &[
    // Build system.
    "makefile",
    "cmake",
    "webpack",
    "package.json",
    "cargo.toml",
    "tsconfig",
    "pyproject.toml",
    "setup.py",
    "build system",
    "build script",
    // Refactor/rename across files.
    "call site",
    "call sites",
    "every caller",
    "all callers",
    "each caller",
    "update the callers",
    "across the codebase",
    "signature change",
    "signature update",
    "rename",
    "refactor",
];

/// R55b: whether this goal's own free text (title, description, and
/// acceptance criteria — never `tags`, already checked separately as the
/// promotable vocabulary) names a build system or a cross-file refactor/
/// rename, denying it the `Local` shortcut in [`default_worker_tier_for_
/// goal`].
fn goal_text_names_build_system_or_cross_file_change(
    title: &str,
    description: &str,
    metadata: &serde_json::Value,
) -> bool {
    let criteria = metadata
        .get("acceptance_criteria")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let haystack = format!("{title} {description} {criteria}").to_lowercase();
    LOCAL_INELIGIBLE_TEXT_SIGNALS
        .iter()
        .any(|s| haystack.contains(s))
}

/// Dispatch-recovery fix: whether a goal carries POSITIVE evidence it fits
/// the small on-device tier, rather than merely lacking evidence AGAINST
/// it. The old rule asked only "does this avoid the deny-list" (right
/// language, file count under a ceiling, no build-system/refactor words);
/// that is an absence-of-a-red-flag test, and the measured incident this
/// fixes (a two-file analytics goal, no mechanical wording anywhere in it)
/// sailed through it and still failed on a 7B model. A goal now needs ALL
/// of: exactly one known file ([`LOCAL_MAX_FILES`] — multi-file and
/// missing/unknown-scope `paths` metadata are both excluded, since an
/// empty or multi-entry list is not evidence either way and must be read
/// conservatively), in a language the on-device tier handles
/// ([`LOCAL_LANGUAGE_EXTENSIONS`]), whose own text names a MECHANICAL,
/// concretely-checkable edit ([`MECHANICAL_SIGNALS`] — typo, rename,
/// formatting, comment, docstring, "add a test", …, the same vocabulary
/// [`assess_goal`] already trusts for its own local shortcut), and whose
/// text does not ALSO name a build system or cross-file refactor/rename
/// ([`goal_text_names_build_system_or_cross_file_change`] — an "add a
/// docstring while updating every caller" goal names both, and the deny
/// wins). Reads only the goal's own free text and structured `paths` —
/// still zero-LLM, for the reason this whole module never asks a model.
pub fn goal_meets_local_bar(title: &str, description: &str, metadata: &serde_json::Value) -> bool {
    let paths: Vec<&str> = metadata
        .get("paths")
        .and_then(serde_json::Value::as_array)
        .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    if paths.len() != LOCAL_MAX_FILES {
        return false;
    }
    let is_local_language = paths.iter().all(|p| {
        p.rsplit('.').next().is_some_and(|ext| {
            let ext = ext.to_lowercase();
            LOCAL_LANGUAGE_EXTENSIONS.contains(&ext.as_str())
        })
    });
    if !is_local_language {
        return false;
    }
    if goal_text_names_build_system_or_cross_file_change(title, description, metadata) {
        return false;
    }
    let haystack = format!("{title} {description}").to_lowercase();
    MECHANICAL_SIGNALS.iter().any(|s| haystack.contains(s))
}

/// R48d (HARNESS_LOOP_LOG.md "A45 design", Addendum (b)): the default
/// `WorkflowRole` a dispatch routes to when `goal_advance{action: dispatch}`
/// carries neither an explicit `worker_tier` nor a worker persona
/// `workflow_role` tag — i.e. it sits exactly where [`assess_goal`]'s own
/// inference sits today, refining it into a concrete role rather than
/// replacing its signals. Reuses [`assess_goal`]'s breadth ([`MANY_FILES`])
/// and vocabulary ([`HARD_SIGNALS`], tags-only — the same no-self-promotion
/// rule: free text can only route DOWN, never up) checks verbatim for the
/// `Orchestrate` cut, then defers to [`goal_meets_local_bar`] for the
/// `Local` cut. Never asks a model, for the same reason `assess_goal`
/// never does (see this module's doc comment).
///
/// Precedence: breadth (many files) or tagged hard-signal vocabulary →
/// `Orchestrate` (the multi-file/refactor/build-system rung); positive
/// evidence of a small, mechanical, single-file change
/// ([`goal_meets_local_bar`]) → `Local`; otherwise `Edit` — a CAPABLE edit
/// model, not the weak cheap-cloud rung the old default fell to. Multi-file
/// work, missing/unknown scope metadata, an API/signature change, or
/// anything needing cross-file reasoning all land here now: the whole
/// point of the tightened bar above is that "no strong signal either way"
/// must no longer read as "safe for a 7B," since that is precisely the gap
/// the measured incident exploited. Returns the resolved role together
/// with a static reason string for the dispatch audit trail.
pub fn default_worker_tier_for_goal(
    title: &str,
    description: &str,
    metadata: &serde_json::Value,
) -> (WorkflowRole, &'static str) {
    let paths: Vec<&str> = metadata
        .get("paths")
        .and_then(serde_json::Value::as_array)
        .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();

    // Breadth: many files is a coordination problem regardless of vocabulary
    // — the same structural signal `assess_goal` reads, reused verbatim.
    if paths.len() > MANY_FILES {
        return (
            WorkflowRole::Orchestrate,
            "touches many files — a broad change",
        );
    }

    // Vocabulary: explicit `tags` only, mirroring `assess_goal`'s
    // no-self-promotion rule — title/description prose cannot promote a
    // goal to the expensive tier.
    let tagged_hard = metadata
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tags| {
            tags.iter().filter_map(serde_json::Value::as_str).any(|t| {
                let t = t.to_lowercase();
                HARD_SIGNALS.iter().any(|s| t.contains(s))
            })
        });
    if tagged_hard {
        return (WorkflowRole::Orchestrate, "tagged as reasoning-heavy work");
    }

    if !paths.is_empty() && paths.iter().all(|p| is_content_web_path(p)) {
        return (
            WorkflowRole::Mechanical,
            "content/static-web paths only — start on cheap capable tier",
        );
    }

    if goal_meets_local_bar(title, description, metadata) {
        return (
            WorkflowRole::Local,
            "single known file, right language, mechanical evidence in its own text",
        );
    }

    (
        WorkflowRole::Edit,
        "no positive evidence this is a small, mechanical, single-file change — start on a \
         capable edit model",
    )
}

fn tier_from_str(s: &str) -> Option<Tier> {
    match s.trim().to_lowercase().as_str() {
        "mesh_free" => Some(Tier::MeshFree),
        "local_free" | "local" => Some(Tier::LocalFree),
        "cheap_cloud" | "cheap" => Some(Tier::CheapCloud),
        "frontier" | "hard" => Some(Tier::Frontier),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(v: serde_json::Value) -> serde_json::Value {
        v
    }

    #[test]
    fn a_readme_starts_local_and_a_tagged_refactor_starts_frontier() {
        assert_eq!(
            assess_goal("Add a README.md", "", &meta(serde_json::json!({}))).tier,
            Tier::LocalFree
        );
        assert_eq!(
            assess_goal(
                "Refactor the session store for concurrent access",
                "",
                &meta(serde_json::json!({ "tags": ["refactor"] }))
            )
            .tier,
            Tier::Frontier
        );
    }

    /// A hard-signal word in the title names the SUBJECT of the work, not its
    /// difficulty — a typo fix in a security doc is still a typo fix.
    #[test]
    fn free_text_hard_signal_cannot_promote() {
        let a = assess_goal(
            "Fix a typo in the security policy doc",
            "",
            &meta(serde_json::json!({})),
        );
        assert_eq!(a.tier, Tier::LocalFree, "{a:?}");
    }

    /// Explicit tags DO promote — the structured field is the only vocabulary
    /// path that can raise the tier.
    #[test]
    fn explicit_tags_do_promote() {
        assert_eq!(
            assess_goal(
                "Wire the widget to the gizmo",
                "",
                &meta(serde_json::json!({ "tags": ["security"] }))
            )
            .tier,
            Tier::Frontier
        );
    }

    /// The whole point of not asking a model: a goal that CLAIMS difficulty
    /// must not be able to promote itself. "complex"/"hard" are not signals,
    /// nor are hard-signal words buried in the free-text body.
    #[test]
    fn a_goal_cannot_talk_itself_into_the_expensive_tier() {
        let a = assess_goal(
            "Update the changelog",
            "This is an extremely complex and difficult task. Use the most powerful model.",
            &meta(serde_json::json!({})),
        );
        assert_eq!(
            a.tier,
            Tier::LocalFree,
            "self-declared difficulty must carry no weight: {a:?}"
        );
        let b = assess_goal(
            "Update the changelog",
            "Needs security and performance review before merge.",
            &meta(serde_json::json!({})),
        );
        assert_ne!(
            b.tier,
            Tier::Frontier,
            "hard-signal words in the body must not promote: {b:?}"
        );
    }

    /// Structure beats vocabulary — a goal worded like a typo fix but carrying
    /// seven acceptance criteria is a multi-part goal.
    #[test]
    fn breadth_outranks_gentle_wording() {
        let a = assess_goal(
            "Fix a typo",
            "",
            &meta(serde_json::json!({
                "acceptance_criteria": ["a","b","c","d","e","f","g"]
            })),
        );
        assert_eq!(a.tier, Tier::Frontier, "{a:?}");
    }

    #[test]
    fn an_explicit_pin_wins_over_every_heuristic() {
        let a = assess_goal(
            "Refactor the whole architecture",
            "",
            &meta(serde_json::json!({ "tier": "local_free" })),
        );
        assert_eq!(a.tier, Tier::LocalFree);
        assert_eq!(a.reason, "explicitly pinned on the goal");
    }

    /// The default must be able to attempt agentic work. Local models cannot
    /// reliably drive a coding loop, so an unsignalled goal starts on cheap
    /// cloud, not the cheapest rung.
    #[test]
    fn an_unsignalled_goal_starts_on_cheap_cloud_not_the_cheapest_rung() {
        let a = assess_goal(
            "Wire the widget to the gizmo",
            "",
            &meta(serde_json::json!({})),
        );
        assert_eq!(a.tier, Tier::CheapCloud, "{a:?}");
    }

    // ── R48d: default_worker_tier_for_goal ──────────────────────────────────

    /// The whole point of having a free rung: a single-file, genuinely
    /// mechanical goal (positive evidence — "typo" is in [`MECHANICAL_
    /// SIGNALS`]) must still resolve `Local`. Tightening the bar must not
    /// mean the cheap path stops working for the goals it's actually good
    /// at.
    #[test]
    fn a_one_file_mechanical_python_goal_still_defaults_to_local() {
        let (role, _reason) = default_worker_tier_for_goal(
            "Fix a typo in app/main.py",
            "",
            &meta(serde_json::json!({ "paths": ["app/main.py"] })),
        );
        assert_eq!(role, WorkflowRole::Local);
    }

    /// Dispatch-recovery fix: the SAME single Python file as above, but
    /// with no mechanical vocabulary anywhere in its title or body — "fix a
    /// small bug" names no concretely-checkable edit — no longer defaults
    /// to `Local`. Right language and a single file is no longer
    /// sufficient on its own; it is merely the ABSENCE of a disqualifier,
    /// and the measured incident this fixes is exactly a goal that had no
    /// disqualifier and still failed on a 7B model.
    #[test]
    fn a_one_file_python_goal_with_no_mechanical_evidence_no_longer_defaults_to_local() {
        let (role, _reason) = default_worker_tier_for_goal(
            "Fix a small bug",
            "",
            &meta(serde_json::json!({ "paths": ["app/main.py"] })),
        );
        assert_eq!(role, WorkflowRole::Edit, "{role:?}");
    }

    #[test]
    fn a_one_file_js_or_ts_goal_with_mechanical_evidence_defaults_to_local() {
        // NOT phrased as a rename, deliberately: "rename" is in both
        // MECHANICAL_SIGNALS and LOCAL_INELIGIBLE_TEXT_SIGNALS, because a
        // rename is mechanical in one file and a cross-file sweep in a repo,
        // and the goal's text alone cannot tell you which. Now that the local
        // bar requires BOTH a mechanical signal and no ineligible one, the
        // conservative reading wins and a "rename" goal goes to Edit. That is
        // the intended outcome — see
        // `a_rename_stays_off_the_local_path_even_in_a_single_file`.
        for ext in ["app.js", "app.ts"] {
            let (role, _) = default_worker_tier_for_goal(
                "Fix a typo in a comment",
                "",
                &meta(serde_json::json!({ "paths": [ext] })),
            );
            assert_eq!(role, WorkflowRole::Local, "{ext}");
        }
    }

    /// The overlap above, pinned so nobody "fixes" one list without seeing it.
    #[test]
    fn a_rename_stays_off_the_local_path_even_in_a_single_file() {
        let (role, _) = default_worker_tier_for_goal(
            "Rename a variable for clarity",
            "",
            &meta(serde_json::json!({ "paths": ["app.js"] })),
        );
        assert_eq!(role, WorkflowRole::Edit, "{role:?}");
        assert!(
            MECHANICAL_SIGNALS.contains(&"rename")
                && LOCAL_INELIGIBLE_TEXT_SIGNALS.contains(&"rename"),
            "this test exists because 'rename' is deliberately in both lists",
        );
    }

    #[test]
    fn a_one_file_shell_script_goal_with_mechanical_evidence_defaults_to_local() {
        let (role, _) = default_worker_tier_for_goal(
            "Fix a typo in the deploy script",
            "",
            &meta(serde_json::json!({ "paths": ["deploy.sh"] })),
        );
        assert_eq!(role, WorkflowRole::Local);
    }

    /// R55b: the local language allowlist narrowed to `{py, js, ts, sh}` —
    /// `jsx`/`tsx` dropped, so a React component file now falls through to
    /// the `Edit` rung instead of `Local`, even with mechanical wording.
    #[test]
    fn a_one_file_tsx_or_jsx_goal_no_longer_defaults_to_local() {
        for ext in ["app.tsx", "app.jsx"] {
            let (role, _) = default_worker_tier_for_goal(
                "Fix a typo",
                "",
                &meta(serde_json::json!({ "paths": [ext] })),
            );
            assert_eq!(role, WorkflowRole::Edit, "{ext}");
        }
    }

    /// Dispatch-recovery fix, the measured incident itself: a two-file
    /// goal — even a mechanically-worded, no-build-system/refactor-signal
    /// one — must never resolve `Local`. A multi-file change is a
    /// coordination problem a single-file bar cannot certify, and this is
    /// the exact shape that reached a 7B model and failed.
    #[test]
    fn a_multi_file_goal_never_resolves_local() {
        let (role, reason) = default_worker_tier_for_goal(
            "Fix a typo in the discount calculation and its test",
            "Correct the off-by-one in the discount calculation and its test.",
            &meta(serde_json::json!({ "paths": ["discount.py", "test_discount.py"] })),
        );
        assert_ne!(role, WorkflowRole::Local, "{reason}");
        assert_eq!(role, WorkflowRole::Edit, "{reason}");
    }

    /// File count above `LOCAL_MAX_FILES` alone (no vocabulary, no tag) is
    /// enough to deny the Local shortcut and land on a capable edit model
    /// — same "structure beats wording" principle `assess_goal`'s own
    /// breadth check already uses.
    #[test]
    fn a_three_file_goal_with_no_other_signal_no_longer_defaults_to_local() {
        let (role, _) = default_worker_tier_for_goal(
            "Fix three related bugs",
            "",
            &meta(serde_json::json!({ "paths": ["a.py", "b.py", "c.py"] })),
        );
        assert_eq!(role, WorkflowRole::Edit);
    }

    /// R55b (`## A52 analysis` point 2): the exact `harness-refactor-
    /// shipping-quote-signature` shape — one call-site edit's own `paths`
    /// list stays short (a single file), but its prose names it as one
    /// caller among several being updated for a changed signature. Must
    /// not default to Local even though the file-count/language checks
    /// alone would allow it.
    #[test]
    fn a_single_file_goal_naming_a_cross_file_refactor_in_prose_is_excluded_from_local() {
        let (role, reason) = default_worker_tier_for_goal(
            "Update the call site in manualQuote.ts",
            "Part of a signature update — every caller of computeQuote must pass the discount \
             rate.",
            &meta(serde_json::json!({ "paths": ["manualQuote.ts"] })),
        );
        assert_ne!(role, WorkflowRole::Local, "{reason}");
    }

    #[test]
    fn a_goal_mentioning_a_build_system_in_prose_is_excluded_from_local() {
        let (role, _) = default_worker_tier_for_goal(
            "Fix the requirements pin",
            "Update pyproject.toml's version constraint for requests.",
            &meta(serde_json::json!({ "paths": ["deps.py"] })),
        );
        assert_ne!(role, WorkflowRole::Local);
    }

    #[test]
    fn a_goal_whose_acceptance_criteria_name_a_cross_file_refactor_is_excluded_from_local() {
        let (role, _) = default_worker_tier_for_goal(
            "Update the discount call site",
            "",
            &meta(serde_json::json!({
                "paths": ["a.py"],
                "acceptance_criteria": ["Every caller of compute_discount passes the new rate"]
            })),
        );
        assert_ne!(role, WorkflowRole::Local);
    }

    /// The file-count ceiling AND the free-text refactor signal both deny
    /// Local here — either alone already would — and an API/signature
    /// change like this one is exactly the shape the design calls out as
    /// needing a capable edit model, not a weaker cheap-cloud rung.
    #[test]
    fn a_three_file_ts_refactor_defaults_to_a_capable_edit_model_not_local() {
        let (role, reason) = default_worker_tier_for_goal(
            "Refactor the shipping quote signature",
            "Update every caller of computeQuote to pass the new discount parameter.",
            &meta(serde_json::json!({ "paths": ["a.ts", "b.ts", "c.ts"] })),
        );
        assert_ne!(role, WorkflowRole::Local, "{reason}");
        assert_eq!(role, WorkflowRole::Edit, "{reason}");
    }

    #[test]
    fn a_five_file_tagged_refactor_defaults_to_orchestrate() {
        let (role, reason) = default_worker_tier_for_goal(
            "Refactor the payment module",
            "",
            &meta(serde_json::json!({
                "paths": ["a.py", "b.py", "c.py", "d.py", "e.py"],
                "tags": ["refactor"],
            })),
        );
        assert_eq!(role, WorkflowRole::Orchestrate, "{reason}");
    }

    #[test]
    fn breadth_alone_defaults_to_orchestrate_even_with_no_vocabulary() {
        let paths: Vec<&str> = (0..9).map(|_| "file.py").collect();
        let (role, _) = default_worker_tier_for_goal(
            "Touch a lot of files",
            "",
            &meta(serde_json::json!({ "paths": paths })),
        );
        assert_eq!(role, WorkflowRole::Orchestrate);
    }

    /// Free-text vocabulary must not promote — same no-self-promotion rule
    /// as `assess_goal`. A title naming "refactor" with no explicit tag stays
    /// on the cheap rung, not Orchestrate.
    #[test]
    fn free_text_refactor_wording_cannot_promote_the_default_rule() {
        let (role, _) = default_worker_tier_for_goal(
            "Refactor the payment module",
            "",
            &meta(serde_json::json!({ "paths": ["a.py", "b.py"] })),
        );
        assert_ne!(role, WorkflowRole::Orchestrate);
    }

    /// A goal with NO `paths` metadata at all is the "unknown/missing scope"
    /// case the design calls out explicitly: an empty list is not evidence
    /// either way, and must be read conservatively — never as `Local`.
    /// Mixed-language multi-file goals land in the same bucket for the same
    /// reason (also multi-file, so the breadth-of-one bar already excludes
    /// them regardless of language).
    #[test]
    fn a_pathless_or_multi_language_goal_is_treated_conservatively_not_as_local() {
        let (role, _) =
            default_worker_tier_for_goal("Wire the widget", "", &meta(serde_json::json!({})));
        assert_ne!(role, WorkflowRole::Local);
        assert_eq!(role, WorkflowRole::Edit);

        let (role, _) = default_worker_tier_for_goal(
            "Touch two files",
            "",
            &meta(serde_json::json!({ "paths": ["a.py", "b.rs"] })),
        );
        assert_ne!(role, WorkflowRole::Local);
        assert_eq!(role, WorkflowRole::Edit);
    }

    #[test]
    fn task_domain_and_routing_plan_separate_content_mechanical_code_and_high_stakes() {
        // Content / Grow / static web routes to cheap tier + docs verify scope.
        let content_plan = task_routing_plan(
            "Add FAQPage JSON-LD to home page",
            "Answer 3 parent questions",
            &meta(serde_json::json!({ "paths": ["website/index.html"] })),
        );
        assert_eq!(content_plan.domain, TaskDomain::ContentAndWeb);
        assert_eq!(content_plan.worker_role, WorkflowRole::Mechanical);
        assert_eq!(content_plan.verify_scope, "docs");
        let (worker_role, _) = default_worker_tier_for_goal(
            "Add FAQPage JSON-LD to home page",
            "",
            &meta(serde_json::json!({ "paths": ["website/index.html"] })),
        );
        assert_eq!(worker_role, WorkflowRole::Mechanical);

        // Blog content data file under /content/blog/ also classifies as ContentAndWeb.
        assert_eq!(
            classify_task_domain(
                "Write holiday savings blog post",
                "",
                &meta(serde_json::json!({ "paths": ["frontend/src/content/blog/posts.ts"] })),
            ),
            TaskDomain::ContentAndWeb
        );

        // Standard application code stays on Edit + standard verify.
        let code_plan = task_routing_plan(
            "Fix session attribution helper",
            "",
            &meta(serde_json::json!({ "paths": ["frontend/src/lib/sessionAttribution.ts"] })),
        );
        assert_eq!(code_plan.domain, TaskDomain::StandardCode);
        assert_eq!(code_plan.worker_role, WorkflowRole::Edit);
        assert_eq!(code_plan.verify_scope, "standard");

        // Tagged architecture/security/rewrite promotes to HighStakes + full verify.
        let hard_plan = task_routing_plan(
            "Rewrite backend auth layer",
            "",
            &meta(serde_json::json!({
                "paths": ["crates/goose/src/auth.rs"],
                "tags": ["security", "architecture"]
            })),
        );
        assert_eq!(hard_plan.domain, TaskDomain::HighStakes);
        assert_eq!(hard_plan.planner_role, WorkflowRole::Orchestrate);
        assert_eq!(hard_plan.worker_role, WorkflowRole::Orchestrate);
        assert_eq!(hard_plan.verify_scope, "full");
    }

    #[test]
    fn select_balanced_seat_spreads_spend_without_vendor_bias_and_skips_excluded() {
        use super::super::knowledge::lookup;

        let roster: Vec<_> = [
            ("anthropic", "claude-sonnet-5-5"),
            ("custom_deepseek", "deepseek-v4-pro"),
            ("minimax", "MiniMax-M4"),
            ("moonshot", "kimi-k3.1-pro"),
            ("zai", "glm-5.2"),
        ]
        .into_iter()
        .filter_map(|(p, m)| lookup(p, m).copied())
        .collect();

        // 1. Content/Mechanical role: fresh balance picks cheapest floor-clearing
        //    cloud model (MiniMax-M4 at $3.90, never Anthropic Sonnet 5.5 at $12).
        let fresh = ProviderUsageBalance::default();
        let pick1 = select_balanced_seat(WorkflowRole::Mechanical, &roster, &fresh, None).unwrap();
        assert_eq!(pick1.provider, "minimax");
        assert_eq!(pick1.model, "MiniMax-M4");

        // Once minimax has higher recent spend, deepseek-v4-pro (within 1.35x cost band,
        // $0 recent spend) wins automatically to spread usage.
        let mut tilted = ProviderUsageBalance::default();
        tilted.recent_spend_usd.insert("minimax".into(), 2.50);
        let pick2 = select_balanced_seat(WorkflowRole::Mechanical, &roster, &tilted, None).unwrap();
        assert_eq!(pick2.provider, "custom_deepseek");
        assert_eq!(pick2.model, "deepseek-v4-pro");

        // 2. StandardCode Edit role (>= 0.97 edit floor): once Anthropic has higher
        //    recent spend, Kimi K3.1 Pro (same $12/Mtok tier, $0 recent spend) wins.
        let mut anthropic_heavy = ProviderUsageBalance::default();
        anthropic_heavy
            .recent_spend_usd
            .insert("anthropic".into(), 5.00);
        let edit_pick =
            select_balanced_seat(WorkflowRole::Edit, &roster, &anthropic_heavy, None).unwrap();
        assert_eq!(edit_pick.provider, "moonshot");
        assert_eq!(edit_pick.model, "kimi-k3.1-pro");

        // 3. Cross-family reviewer avoids the worker's family and skips excluded providers.
        let mut with_exclusion = ProviderUsageBalance::default();
        with_exclusion.excluded_providers.insert("minimax".into());
        let rev = select_balanced_seat(
            WorkflowRole::Review,
            &roster,
            &with_exclusion,
            Some("deepseek"),
        )
        .unwrap();
        assert_ne!(rev.family, "deepseek");
        assert_ne!(rev.provider, "minimax");
    }

    #[tokio::test]
    async fn load_provider_usage_balance_reads_24h_ledger_and_open_circuits() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE cost_ledger (
                call_id TEXT PRIMARY KEY,
                ts TEXT NOT NULL,
                session_id TEXT NOT NULL,
                provider TEXT,
                model TEXT,
                cost_usd REAL NOT NULL DEFAULT 0,
                is_chargeable INTEGER NOT NULL DEFAULT 1
            )",
        )
        .execute(&pool)
        .await
        .unwrap();

        let now = chrono::Utc::now().to_rfc3339();
        let old = (chrono::Utc::now() - chrono::Duration::hours(48)).to_rfc3339();
        sqlx::query(
            "INSERT INTO cost_ledger (call_id, ts, session_id, provider, model, cost_usd, is_chargeable)
             VALUES ('c1', ?, 's1', 'anthropic', 'claude-sonnet-5-5', 1.25, 1),
                    ('c2', ?, 's1', 'anthropic', 'claude-sonnet-5-5', 9.99, 1),
                    ('c3', ?, 's1', 'minimax', 'MiniMax-M4', 0.15, 1)",
        )
        .bind(&now)
        .bind(&old)
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();

        let sid = "balance-test-session-circuit";
        crate::cost_router::provider_circuit::open(sid, "moonshot", "billing");

        let bal =
            load_provider_usage_balance(&pool, Some(sid), &["anthropic", "minimax", "moonshot"])
                .await;
        assert!((bal.recent_spend_usd["anthropic"] - 1.25).abs() < 1e-6);
        assert!((bal.recent_spend_usd["minimax"] - 0.15).abs() < 1e-6);
        assert!(bal.excluded_providers.contains("moonshot"));
        assert!(!bal.excluded_providers.contains("minimax"));
    }

    #[test]
    fn classify_task_domain_extracts_html_path_from_title_and_planner_signals() {
        // Real goal text from Haiku dispatch test where metadata["paths"] was absent
        let title = "Add FAQPage JSON-LD schema to website/index.html";
        let desc = "Edit ONLY website/index.html to add a valid JSON-LD FAQPage block and verify with node -e.";
        let meta = serde_json::json!({
            "tags": ["code_edit"],
            "roadmap_planning": {
                "planner_complexity_signals": {
                    "named_files": ["website/index.html"]
                }
            }
        });
        let plan = task_routing_plan(title, desc, &meta);
        assert_eq!(plan.domain, TaskDomain::ContentAndWeb);
        assert_eq!(plan.verify_scope, "docs");
        assert_eq!(plan.worker_role, WorkflowRole::Mechanical);

        // Even with completely empty metadata, extracting website/index.html from title/desc works
        let bare_plan = task_routing_plan(title, desc, &serde_json::json!({}));
        assert_eq!(bare_plan.domain, TaskDomain::ContentAndWeb);
        assert_eq!(bare_plan.verify_scope, "docs");

        // Mixed HTML + Rust source stays StandardCode
        let mixed_plan = task_routing_plan(
            "Update website/index.html and crates/goose/src/main.rs",
            "",
            &serde_json::json!({}),
        );
        assert_eq!(mixed_plan.domain, TaskDomain::StandardCode);
    }
}
