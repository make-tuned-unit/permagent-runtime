//! Shared code-map slicing: the term-matching + directory-ancestry logic for a
//! project's stored code map (`code:{project_id}:map`, written by
//! `POST /api/projects/{id}/index-code`).
//!
//! Two call sites consume the same map and MUST slice it the same way, so the
//! logic lives here instead of being duplicated:
//!
//! - the orchestrator's dispatch-time injection ([`format_code_map_block`]) —
//!   a goal-aware slice prepended to worker instructions; and
//! - the analyze extension's worker-callable `map_query` tool
//!   ([`render_map_query`]) — the on-demand form, added after the goals A/B
//!   measurement (2026-08-10) showed injected maps do not change navigation
//!   behaviour: workers grep anyway unless they can ASK for the slice they
//!   need at the moment they need it.
//!
//! The map is a 2-space-indented tree; directory lines end with `/`. A matched
//! line is only navigable together with its ancestor directories, so every
//! slice here carries ancestry ([`matching_lines_with_ancestors`]).
//!
//! Since 2026-09-28 a goal worker's brief map is NOT the stored map: it is
//! built from the worker's own worktree when the worktree is cut
//! ([`worker_code_map_block`], on top of
//! [`super::analyze::live_map`]). The stored map is only the fallback when
//! that live build yields nothing, and `map_query` answers from a live map of
//! the caller's working tree whenever the stored one is missing or older than
//! the tree.

use std::path::Path;

use super::analyze::live_map::{self, BriefMapBounds};
pub(crate) use super::goal_engine::WorkerMapRequest;

/// Character budget for the dispatch-time injected code map. Roughly a
/// thousand tokens — enough for the tree and top-level symbols of a mid-sized
/// repo, and far less than the multi-turn ls/grep exploration it replaces. A
/// map that costs more than the exploration would be the feature defeating
/// itself.
pub(crate) const CODE_MAP_INJECT_MAX_CHARS: usize = 4_000;

/// Character budget for a `map_query` answer. Half the injection budget: a
/// query names ONE term, so a result bigger than this means the term is too
/// broad — the honest response is a cut plus "narrow the term", not more map.
pub(crate) const MAP_QUERY_MAX_CHARS: usize = 2_000;

/// Words in a goal that say nothing about WHERE its work lives. Kept small:
/// over-filtering costs matches, and a stray weak term only adds a few lines.
const GOAL_TERM_STOPWORDS: &[&str] = &[
    "should", "every", "their", "there", "which", "record", "update", "create", "write", "make",
    "field", "using", "them", "this", "that", "with", "into", "from", "have", "when", "also",
];

/// Terms worth matching against map lines: lowercase alphanumeric-ish words of
/// 4+ chars, minus stopwords. Snake/kebab identifiers split into their parts
/// ("execution_receipt" matches via "execution" AND "receipt"), and each term
/// also matches its own singular ("receipts" finds `execution_receipt.rs`).
pub(crate) fn goal_terms(goal_text: &str) -> Vec<String> {
    let mut terms: Vec<String> = goal_text
        .to_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric()))
        .filter(|t| t.len() >= 4)
        .filter(|t| !GOAL_TERM_STOPWORDS.contains(t))
        .map(str::to_string)
        .collect();
    terms.sort_unstable();
    terms.dedup();
    terms
}

/// Does this map line mention any goal term (allowing for a trailing plural)?
pub(crate) fn line_matches(line_lower: &str, terms: &[String]) -> bool {
    terms.iter().any(|t| {
        line_lower.contains(t.as_str())
            || (t.len() > 4
                && t.strip_suffix('s')
                    .is_some_and(|stem| line_lower.contains(stem)))
    })
}

/// The ancestry walk both slices share: mark every map line matching `terms`,
/// PLUS each match's not-yet-marked ancestor directory lines — a path fragment
/// without its ancestry is not navigable. Returns the inclusion bitmap and the
/// characters the marked lines would occupy (newlines included).
///
/// `char_cap` bounds the walk: once the marked lines alone exceed it, scoring
/// stops — a caller with a budget learns "there is more than fits" without
/// paying to score a 100k-line map to the end.
pub(crate) fn matching_lines_with_ancestors(
    lines: &[&str],
    terms: &[String],
    char_cap: usize,
) -> (Vec<bool>, usize) {
    let mut included = vec![false; lines.len()];
    let mut relevant_chars = 0usize;
    if terms.is_empty() {
        return (included, 0);
    }
    // Stack of (indent_level, line_index) for the current directory chain.
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let indent = line.len() - line.trim_start().len();
        while stack.last().is_some_and(|&(d, _)| d >= indent) {
            stack.pop();
        }
        let is_dir = line.trim_end().ends_with('/');
        if line_matches(&line.to_lowercase(), terms) {
            for &(_, ai) in &stack {
                if !included[ai] {
                    included[ai] = true;
                    relevant_chars += lines[ai].len() + 1;
                }
            }
            if !included[i] {
                included[i] = true;
                relevant_chars += line.len() + 1;
            }
        }
        if is_dir {
            stack.push((indent, i));
        }
        if relevant_chars > char_cap {
            break;
        }
    }
    (included, relevant_chars)
}

/// A snapshot disclaimer every slice carries: the index is not a live view —
/// a worker that trusts a stale entry over the filesystem edits files that
/// moved.
const SNAPSHOT_DISCLAIMER: &str = "\nThe map reflects the last index, not necessarily HEAD — \
                                   confirm a path exists before editing it.";

/// Pure: render a stored map as the dispatch-time instructions block, sliced
/// around the goal.
///
/// The first measurement (2026-08-10, goals A/B) showed why a flat top-slice is
/// inert: 4k chars of a 1,660-file tree never reaches the deep path the goal
/// actually concerns, so the worker greps exactly as if the map were absent.
/// The slice is therefore goal-aware: lines mentioning the goal's own terms are
/// included WITH their ancestor directories, and whatever budget remains
/// carries the plain top of the tree for orientation. A goal whose terms match
/// nothing falls back to the flat slice — a worse map than none is not on the
/// menu.
pub(crate) fn format_code_map_block(content: &str, goal_text: &str) -> Option<String> {
    let map = content.trim();
    if map.is_empty() {
        return None;
    }

    let terms = goal_terms(goal_text);
    let lines: Vec<&str> = map.lines().collect();
    let budget = CODE_MAP_INJECT_MAX_CHARS;

    // ── Relevant subtree: matching lines plus their unemitted ancestors ──
    let (included, relevant_chars) = matching_lines_with_ancestors(&lines, &terms, budget);

    // ── Compose: relevant subtree first (it is the goal's map), then fill the
    //    remaining budget with the top of the tree for orientation. ──
    let mut shown = String::new();
    if relevant_chars > 0 {
        shown.push_str("## Paths matching this goal\n");
        for (i, line) in lines.iter().enumerate() {
            if included[i] {
                if shown.len() + line.len() + 1 > budget {
                    break;
                }
                shown.push_str(line);
                shown.push('\n');
            }
        }
        shown.push_str("## Repository overview\n");
    }
    let mut truncated = false;
    for (i, line) in lines.iter().enumerate() {
        if included[i] {
            continue; // already shown in the subtree section
        }
        if shown.len() + line.len() + 1 > budget {
            truncated = true;
            break;
        }
        shown.push_str(line);
        shown.push('\n');
    }

    let mut block = format!(
        "Codebase map (pre-indexed — use this to navigate instead of exploring \
         with ls/grep; it lists the tree with per-file line counts and symbols):\n{}",
        shown
    );
    if truncated {
        block.push_str(
            "\n[map truncated — deeper paths exist; explore only below the directories shown]",
        );
    }
    block.push_str(SNAPSHOT_DISCLAIMER);
    Some(block)
}

/// Closing line of every `map_query` path slice: the map is a hint.
const MAP_HINT_DISCLAIMER: &str =
    "\nThe map is a hint, not the filesystem — confirm a path exists before editing it.";

/// Pure: the `map_query` tool's path-slice answer for a map (or its absence).
///
/// `map` is the tree-style map text — live (built from the caller's working
/// tree) or stored — or `None` when there is none. `source` names which map
/// answered and when it was built, or, when `map` is `None`, why there is no
/// map. The answer never tells the caller to call an HTTP route: the agent
/// reading it cannot. Split from the map fetch so every branch — ancestry,
/// plural, no-map, budget cut — is unit-testable without a daemon.
pub(crate) fn render_map_query(
    map: Option<&str>,
    term: &str,
    label: &str,
    source: &str,
    max_chars: usize,
) -> String {
    let Some(map) = map.map(str::trim).filter(|m| !m.is_empty()) else {
        return format!(
            "No code map is available for {label}: {source}. Use the `analyze` tool on a \
             directory for a structure view, or run one targeted search."
        );
    };

    // A query term is already the caller's chosen needle: split and normalize
    // it like a goal, but never let normalization eat it entirely — a short
    // term ("db", "ios") still deserves a literal match.
    let mut terms = goal_terms(term);
    if terms.is_empty() {
        let raw = term.trim().to_lowercase();
        if raw.is_empty() {
            return "map_query needs a non-empty term to search for.".to_string();
        }
        terms = vec![raw];
    }

    let lines: Vec<&str> = map.lines().collect();
    // An identifier-shaped term matches its own spellings first (strong
    // hits); only when no line holds it do its parts answer — `source` of
    // `utm_source` alone matches paths all over a repo.
    let spellings = live_map::identifier_spellings(term);
    let strong = (!spellings.is_empty())
        .then(|| matching_lines_with_ancestors(&lines, &spellings, max_chars))
        .filter(|(_, chars)| *chars > 0);
    let (included, relevant_chars) =
        strong.unwrap_or_else(|| matching_lines_with_ancestors(&lines, &terms, max_chars));

    if relevant_chars == 0 {
        return format!(
            "No lines in the code map of {label} match \"{term}\" (case-insensitive, \
             trailing-plural tolerant; map: {source}). Try a different term, or a symbol name."
        );
    }

    let mut shown = String::new();
    let mut cut = relevant_chars > max_chars;
    for (i, line) in lines.iter().enumerate() {
        if !included[i] {
            continue;
        }
        // Cut at a line boundary so the slice never ends mid-entry, which
        // reads as a file that exists with a mangled name.
        if shown.len() + line.len() + 1 > max_chars {
            cut = true;
            break;
        }
        shown.push_str(line);
        shown.push('\n');
    }

    let mut answer = format!(
        "Code map lines in {label} matching \"{term}\" (each with its ancestor directories; \
         map: {source}):\n{shown}"
    );
    if cut {
        answer.push_str(
            "[output cut at the character budget on a line boundary — more matches exist; \
             narrow the term]",
        );
    }
    answer.push_str(MAP_HINT_DISCLAIMER);
    answer
}

// ── The goal worker's map, built from its worktree at dispatch ───────────

/// Why a skipped planner's target file leads "Start here", by skip reason.
fn planner_skip_why(reason: &str) -> String {
    match reason {
        "routine_named_symbol" => "the request's named symbol is defined here".to_string(),
        "routine_named_file" => "the request names this file".to_string(),
        other => format!("the planner was skipped ({other}) on the strength of this file"),
    }
}

/// The request for one goal, reading the planner's persisted scan (R3) — and,
/// when the planner was skipped, the file the skip rested on
/// (`planner_skipped.target`, first in `planner_files`) — off the card's
/// metadata. Absent planning metadata (a goal not created through
/// `decompose_roadmap`) leaves the planner lists empty; the map then works from
/// the goal's own terms.
pub(crate) fn worker_map_request(
    project_id: &str,
    title: &str,
    description: &str,
    card_metadata: &serde_json::Value,
    compact_bounds: Option<(usize, usize)>,
) -> WorkerMapRequest {
    let planning = &card_metadata[super::orchestrator::ROADMAP_PLANNING_METADATA_KEY];
    let signals = &planning["planner_complexity_signals"];
    let skipped = &planning["planner_skipped"];
    let planner_target = skipped["target"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|target| {
            (
                target.to_string(),
                planner_skip_why(skipped["reason"].as_str().unwrap_or("unknown")),
            )
        });
    let mut planner_files: Vec<String> = signals["identifier_reference_paths"]
        .as_array()
        .map(|paths| {
            paths
                .iter()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if let Some((target, _)) = &planner_target {
        planner_files.retain(|f| f != target);
        planner_files.insert(0, target.clone());
    }
    let planner_identifiers = signals["identifiers"]
        .as_array()
        .map(|ids| {
            ids.iter()
                .filter_map(|i| i["identifier"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    WorkerMapRequest {
        project_id: project_id.to_string(),
        goal_text: format!("{title} {description}"),
        planner_files,
        planner_identifiers,
        planner_target,
        compact_bounds,
    }
}

fn brief_bounds(tokens: usize, compact_bounds: Option<(usize, usize)>) -> BriefMapBounds {
    BriefMapBounds {
        budget_tokens: tokens,
        max_chars: compact_bounds.map(|(_, chars)| chars),
        max_lines: compact_bounds.map(|(lines, _)| lines),
    }
}

/// Upper bound, in tokens, of what [`worker_code_map_block`] adds to a
/// worker's first request — for the orchestrator's pre-dispatch window check,
/// which runs before the worktree (and so the map) exists. Counted at 3 chars
/// per token rather than the map's own 4, since a real tokenizer can count
/// code denser than the heuristic; floored at the no-map line.
pub(crate) fn worker_map_token_ceiling(compact_bounds: Option<(usize, usize)>) -> usize {
    let chars = brief_bounds(live_map::configured_map_tokens(), compact_bounds).char_cap();
    chars.div_ceil(3).max(64)
}

/// The project's stored map and its date, when the Brain is running and the
/// project was ever indexed.
async fn stored_code_map(project_id: &str) -> Option<(String, Option<String>)> {
    let brain = super::get_global_brain()?;
    let mem = brain
        .get_memory_by_key(&format!("code:{project_id}:map"))
        .await
        .ok()??;
    Some((mem.content, mem.created_at))
}

/// The map block for a goal worker, built from `worktree` — the tree the
/// worker will actually edit — at the moment it exists. This per-dispatch
/// build is the map's freshness guarantee; never replace it with a map built
/// earlier (at launch, or for the main checkout): see
/// [`super::analyze::live_map`]'s module doc.
///
/// Order of sources: the live worktree map; else the stored Brain map, framed
/// as a recalled, unverified snapshot with its date; else one line saying
/// there is no map and why. Every miss is logged (`permagent::code_map`)
/// with the project, root and reason — never a silent skip.
pub(crate) async fn worker_code_map_block(req: &WorkerMapRequest, worktree: &Path) -> String {
    let tokens = live_map::configured_map_tokens();
    let project = req.project_id.as_str();
    let root = worktree.display().to_string();
    if tokens == 0 {
        let reason = format!("maps are disabled ({} is 0)", live_map::REPO_MAP_TOKENS_KEY);
        tracing::warn!(
            target: "permagent::code_map",
            project,
            root = %root,
            reason = %reason,
            "goal worker brief carries no code map",
        );
        return live_map::no_map_line(&reason);
    }
    let bounds = brief_bounds(tokens, req.compact_bounds);
    let reason =
        match live_map::build_live_map(worktree.to_path_buf(), live_map::DISPATCH_BUILD_TIMEOUT)
            .await
        {
            Ok(live) => {
                tracing::info!(
                    target: "permagent::code_map",
                    project,
                    root = %root,
                    parsed_files = live.parsed_files,
                    parsed_now = live.parsed_now,
                    "goal worker code map built from its worktree",
                );
                match live_map::render_brief_block(
                    &live,
                    &req.goal_text,
                    &req.planner_files,
                    &req.planner_identifiers,
                    req.planner_target
                        .as_ref()
                        .map(|(path, why)| (path.as_str(), why.as_str())),
                    &bounds,
                ) {
                    Some(block) => return block,
                    None => format!("the map budget ({tokens} tokens) cannot hold a map"),
                }
            }
            Err(reason) => reason,
        };

    if let Some((content, created_at)) = stored_code_map(project).await {
        if let Some(block) = format_code_map_block(&content, &req.goal_text) {
            tracing::warn!(
                target: "permagent::code_map",
                project,
                root = %root,
                reason = %reason,
                "live code map unavailable at dispatch; the worker gets the stored map",
            );
            let dated = created_at.as_deref().unwrap_or("undated");
            let framed = format!(
                "STORED code map (fallback: the live map of your worktree could not be built — \
                 {reason}). Recalled from Brain memory 'code:{project}:map', dated {dated}; NOT \
                 verified against your worktree — where it conflicts with the code, the code \
                 wins.\n{block}"
            );
            return live_map::fit_lines(&framed, bounds.char_cap(), bounds.max_lines);
        }
    }
    tracing::warn!(
        target: "permagent::code_map",
        project,
        root = %root,
        reason = %reason,
        "goal worker brief carries no code map (no live build and no stored map)",
    );
    live_map::no_map_line(&reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LABEL: &str = "project \"P\" (slug: p)";
    const SOURCE: &str = "the live map of /repo (commit abc1234, built 2026-09-28T00:00:00Z)";

    /// A matched deep path must arrive WITH its ancestor directory lines — an
    /// orphan basename is not navigable — and unrelated siblings must not.
    #[test]
    fn map_query_match_carries_its_ancestry() {
        let map =
            "crates/\n  goose/\n    src/\n      agents/\n        execution_receipt.rs [200L, 8F]\n\
                   other/\n  unrelated.rs [5L, 1F]\n";
        let out = render_map_query(
            Some(map),
            "execution receipt",
            LABEL,
            SOURCE,
            MAP_QUERY_MAX_CHARS,
        );
        assert!(out.contains("execution_receipt.rs"));
        for anc in ["crates/", "  goose/", "    src/", "      agents/"] {
            assert!(out.contains(anc), "missing ancestor {anc:?}");
        }
        assert!(!out.contains("unrelated.rs"), "non-matching sibling leaked");
        assert!(!out.contains("other/"), "non-ancestor directory leaked");
    }

    /// "receipts" (plural) must find `execution_receipt.rs` (singular).
    #[test]
    fn map_query_trailing_plural_matches_singular_lines() {
        let map = "src/\n  execution_receipt.rs [200L, 8F]\n  main.rs [10L, 1F]\n";
        let out = render_map_query(Some(map), "receipts", LABEL, SOURCE, MAP_QUERY_MAX_CHARS);
        assert!(out.contains("execution_receipt.rs"));
        assert!(!out.contains("main.rs"));
        // The mechanism: the plural term itself survives normalization.
        assert!(goal_terms("execution receipts").contains(&"receipts".to_string()));
    }

    /// No map at all must say so and why — not return an empty result that
    /// reads as "no matches" — and must never send the agent to an HTTP route
    /// it cannot call.
    #[test]
    fn map_query_without_a_map_says_why_and_names_no_http_route() {
        let why = "no working directory is known for this session";
        let out = render_map_query(None, "receipts", LABEL, why, MAP_QUERY_MAX_CHARS);
        assert!(out.contains("No code map is available"));
        assert!(out.contains(why));
        for route_hint in ["POST ", "/api/", "http", "index-code"] {
            assert!(!out.contains(route_hint), "{route_hint:?} in {out:?}");
        }
        // Whitespace-only content is the same case as absent.
        let blank = render_map_query(Some("   \n  "), "receipts", LABEL, why, 2_000);
        assert!(blank.contains("No code map is available"));
    }

    /// Every answer names the map that answered.
    #[test]
    fn map_query_names_its_source() {
        let map = "src/\n  main.rs [10L, 1F]\n";
        let out = render_map_query(Some(map), "main", LABEL, SOURCE, MAP_QUERY_MAX_CHARS);
        assert!(out.contains(SOURCE), "{out}");
    }

    /// Q1f (the 2026-09-29 run): an identifier-shaped term answers with the
    /// lines holding it in any naming convention, not with every path that
    /// holds one of its parts; with no such line, its parts answer as before.
    #[test]
    fn map_query_identifier_term_matches_its_spellings_before_its_parts() {
        let map = "src/\n  db/\n    schema.ts [40L, 2F] utmSource utmMedium\n  \
                   lib/\n    utm-source.ts [10L, 1F]\n  sources/\n    feed.ts [5L, 1F]\n  \
                   components/\n    SourceBadge.tsx [8L, 1F]\n";
        let out = render_map_query(Some(map), "utm_source", LABEL, SOURCE, MAP_QUERY_MAX_CHARS);
        assert!(out.contains("schema.ts"), "{out}");
        assert!(out.contains("utm-source.ts"), "{out}");
        assert!(!out.contains("feed.ts"), "{out}");
        assert!(!out.contains("SourceBadge.tsx"), "{out}");

        let out = render_map_query(Some(map), "feed_source", LABEL, SOURCE, MAP_QUERY_MAX_CHARS);
        assert!(out.contains("feed.ts"), "parts answer as a fallback: {out}");
    }

    /// The planner's persisted scan reaches the worker's map request; a card
    /// without planning metadata still yields a request built from the goal.
    #[test]
    fn worker_map_request_reads_the_planner_scan_off_the_card() {
        let metadata = serde_json::json!({
            "roadmap_planning": {
                "planner_complexity_signals": {
                    "identifier_reference_paths": ["src/a.rs", "src/b.rs"],
                    "identifiers": [{"identifier": "quoteShipping", "defined_in": ["src/a.rs"]}],
                }
            }
        });
        let req = worker_map_request("p1", "Title", "Desc", &metadata, Some((40, 1_600)));
        assert_eq!(req.planner_files, vec!["src/a.rs", "src/b.rs"]);
        assert_eq!(req.planner_identifiers, vec!["quoteShipping"]);
        assert_eq!(req.goal_text, "Title Desc");
        assert_eq!(req.compact_bounds, Some((40, 1_600)));

        let bare = worker_map_request("p1", "T", "D", &serde_json::json!({}), None);
        assert!(bare.planner_files.is_empty() && bare.planner_identifiers.is_empty());
        assert_eq!(bare.planner_target, None);
        assert_eq!(req.planner_target, None);
    }

    /// Q1 (the 2026-09-29 run): a skipped planner's target reaches the map
    /// request — first among the planner's files and with its reason — so it
    /// leads the worker's "Start here" list.
    #[test]
    fn worker_map_request_carries_the_planner_skip_target_first() {
        let metadata = serde_json::json!({
            "roadmap_planning": {
                "planner_complexity_signals": {
                    "identifier_reference_paths": [
                        "src/lib/analytics.ts",
                        "src/app/api/collect/route.ts",
                    ],
                },
                "planner_skipped": {
                    "reason": "routine_named_symbol",
                    "target": "src/app/api/collect/route.ts",
                    "signal": "a symbol the request names is defined only in src/app/api/collect/route.ts",
                },
            }
        });
        let req = worker_map_request("p1", "T", "D", &metadata, None);
        assert_eq!(
            req.planner_files,
            vec!["src/app/api/collect/route.ts", "src/lib/analytics.ts"]
        );
        assert_eq!(
            req.planner_target,
            Some((
                "src/app/api/collect/route.ts".to_string(),
                "the request's named symbol is defined here".to_string()
            ))
        );
    }

    /// The skip target leads the rendered brief block, with its reason.
    #[tokio::test]
    async fn worker_code_map_block_leads_with_the_planner_skip_target() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "src/app/api/collect/route.ts",
            "export function collectSkipQ1(req: Request) { return req; }\n",
        );
        write(
            dir.path(),
            "src/components/Widget.tsx",
            "export function WidgetSkipQ1() { return null; }\n",
        );
        let metadata = serde_json::json!({
            "roadmap_planning": {
                "planner_skipped": {
                    "reason": "routine_named_symbol",
                    "target": "src/app/api/collect/route.ts",
                },
            }
        });
        let req = worker_map_request("no-such-project", "Tag widgets", "", &metadata, None);
        let block = worker_code_map_block(&req, dir.path()).await;
        assert!(
            block.contains(
                "Start here (most relevant first — why):\n- src/app/api/collect/route.ts — \
                 the request's named symbol is defined here"
            ),
            "{block}"
        );
    }

    fn write(root: &std::path::Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// The worker's brief map, with no Brain in the process (the harness
    /// case): a tree with source yields the live block with its instruction
    /// line and the planner's file; an empty tree yields the explicit
    /// "no map" line with its reason.
    #[tokio::test]
    async fn worker_code_map_block_works_without_a_brain() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "src/pricing/discount.rs",
            "pub fn apply_discount_wm(p: u32) -> u32 { p }\n",
        );
        write(
            dir.path(),
            "src/cart.rs",
            "fn cart_total_wm() -> u32 { apply_discount_wm(3) }\n",
        );
        let req = WorkerMapRequest {
            project_id: "no-such-project".to_string(),
            goal_text: "Cap apply_discount_wm at 50 percent".to_string(),
            planner_files: vec!["src/cart.rs".to_string()],
            planner_identifiers: vec!["apply_discount_wm".to_string()],
            planner_target: None,
            compact_bounds: None,
        };
        let block = worker_code_map_block(&req, dir.path()).await;
        assert!(
            block.starts_with("Codebase map, built at dispatch"),
            "{block}"
        );
        assert!(block.contains("Orient from it"), "{block}");
        assert!(block.contains("- src/pricing/discount.rs — defines `apply_discount_wm`"));
        assert!(block.contains("- src/cart.rs"), "{block}");

        let compact = WorkerMapRequest {
            compact_bounds: Some((40, 1_600)),
            ..req.clone()
        };
        let small = worker_code_map_block(&compact, dir.path()).await;
        assert!(
            small.len() <= 1_600 && small.lines().count() <= 40,
            "{small}"
        );

        let empty = tempfile::tempdir().unwrap();
        write(empty.path(), "NOTES.md", "nothing to parse\n");
        let none = worker_code_map_block(&req, empty.path()).await;
        assert!(
            none.starts_with("Codebase map: none for this dispatch"),
            "{none}"
        );
        assert!(none.contains("no source file"), "{none}");
        assert_eq!(none.lines().count(), 1, "one line: {none}");
    }

    /// A term matching nothing is a distinct, honest answer.
    #[test]
    fn map_query_with_no_matching_lines_says_so() {
        let map = "src/\n  main.rs [10L, 1F]\n";
        let out = render_map_query(Some(map), "zzzz qqqq", LABEL, SOURCE, MAP_QUERY_MAX_CHARS);
        assert!(out.contains("match"), "must speak about matching");
        assert!(out.contains("No lines"));
        assert!(!out.contains("main.rs"));
    }

    /// An over-broad term is cut at a LINE boundary within budget, and the
    /// answer says so — a mid-line cut reads as a mangled filename.
    #[test]
    fn map_query_output_is_budget_cut_on_line_boundaries() {
        let line_len = "widget0000.rs [10L, 1F]".len();
        let big: String = (0..500)
            .map(|i| format!("widget{i:04}.rs [10L, 1F]\n"))
            .collect();
        let out = render_map_query(Some(&big), "widget", LABEL, SOURCE, MAP_QUERY_MAX_CHARS);
        assert!(out.contains("[output cut"), "cut must be announced");
        assert!(
            out.chars().count() < MAP_QUERY_MAX_CHARS + 400,
            "answer must stay near its budget, got {} chars",
            out.chars().count()
        );
        for line in out.lines().filter(|l| l.starts_with("widget")) {
            assert_eq!(line.len(), line_len, "cut mid-line: {line:?}");
        }
    }

    /// Injection slice: surface the DEEP path a goal names, with its ancestry,
    /// ahead of the generic tree top (ported from orchestrator.rs with the
    /// extraction).
    #[test]
    fn goal_aware_slice_surfaces_the_deep_path_with_its_ancestry() {
        // A tree where the goal-relevant file sits far past any flat 4k cut.
        let mut map = String::from("9999 files, 1L, 1F, 0C (unlimited)\n\n");
        for i in 0..400 {
            map.push_str(&format!(
                "padding{:03}/\n  filler{:03}.rs [10L, 1F]\n",
                i, i
            ));
        }
        map.push_str(
            "crates/\n  goose/\n    src/\n      agents/\n        execution_receipt.rs [200L, 8F]\n",
        );

        let block = format_code_map_block(
            &map,
            "Record the dispatching machine's hostname on execution receipts",
        )
        .unwrap();

        assert!(
            block.contains("execution_receipt.rs"),
            "the goal's deep path must be in the slice"
        );
        // Ancestry, not a bare basename: an orphan filename is not navigable.
        for anc in ["crates/", "  goose/", "    src/", "      agents/"] {
            assert!(block.contains(anc), "missing ancestor {anc:?}");
        }
        assert!(
            block.contains("## Paths matching this goal"),
            "the subtree section must be labeled"
        );
        assert!(
            block.chars().count() < CODE_MAP_INJECT_MAX_CHARS + 600,
            "budget still holds: {}",
            block.chars().count()
        );
    }

    /// A goal whose words match nothing must degrade to the flat slice — a map
    /// with an empty "matching paths" section is worse than no framing at all.
    #[test]
    fn unmatched_goal_falls_back_to_the_flat_slice() {
        let map = "5 files, 1L, 1F, 0C\n\nsrc/\n  main.rs [10L, 1F]\n";
        let block = format_code_map_block(map, "zzz qqqq wwww").unwrap();
        assert!(!block.contains("## Paths matching this goal"));
        assert!(block.contains("main.rs"));
    }

    /// The injected block stays navigable, bounded, and honest about being a
    /// snapshot (ported from orchestrator.rs with the extraction).
    #[test]
    fn code_map_block_is_bounded_and_cut_on_line_boundaries() {
        // Small map: injected whole, with the navigation and staleness framing.
        let small =
            format_code_map_block("src/\n  main.rs (120 loc, 3 fn)", "irrelevant goal").unwrap();
        assert!(small.contains("main.rs"));
        assert!(small.contains("instead of exploring"));
        assert!(small.contains("confirm a path exists"));
        assert!(!small.contains("[map truncated"));

        // Oversized map: cut at a LINE boundary within budget, and says so.
        let long_line = format!("dir{:04}/file.rs (10 loc)", 0);
        let big: String = (0..2000)
            .map(|i| format!("dir{:04}/file.rs (10 loc)\n", i))
            .collect();
        let block = format_code_map_block(&big, "no matching words").unwrap();
        assert!(block.contains("[map truncated"));
        assert!(
            block.chars().count() < CODE_MAP_INJECT_MAX_CHARS + 400,
            "the injected map must stay near its budget, got {} chars",
            block.chars().count()
        );
        // Every map line that survived is complete.
        for line in block.lines().filter(|l| l.starts_with("dir")) {
            assert_eq!(line.len(), long_line.len(), "cut mid-line: {line:?}");
        }

        // Empty map: no block at all rather than framing around nothing.
        assert!(format_code_map_block("   ", "anything").is_none());
    }

    /// The coding harness's session-start fallback
    /// (`analyze::stored_code_map_block`) has no goal text — it is session
    /// orientation, not a dispatched task — so it calls this with an empty
    /// goal string. That call pattern must stay bounded by
    /// [`CODE_MAP_INJECT_MAX_CHARS`] exactly like the goal-aware slice does;
    /// the system prompt this lands in is already ~90 KB before this runs.
    #[test]
    fn empty_goal_slice_used_by_the_session_start_fallback_respects_the_budget() {
        let big: String = (0..2000)
            .map(|i| format!("dir{:04}/file.rs (10 loc)\n", i))
            .collect();
        let block = format_code_map_block(&big, "").unwrap();
        assert!(
            block.chars().count() < CODE_MAP_INJECT_MAX_CHARS + 400,
            "fallback slice must stay near its budget, got {} chars",
            block.chars().count()
        );
        // No goal terms means nothing matches, so it degrades to the flat
        // top-of-tree slice rather than an empty "matching paths" section.
        assert!(!block.contains("## Paths matching this goal"));
    }
}
