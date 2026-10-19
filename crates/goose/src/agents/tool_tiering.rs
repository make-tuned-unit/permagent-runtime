//! Text-chat tool tiering: send a small core tool set on every chat request and
//! make everything else reachable on demand.
//!
//! Why: a chat request used to carry all ~177 tool schemas (about 170 KB, an
//! estimated 50-65k tokens) on every model call, although the chat uses a few
//! dozen tools in practice (CHATFIX M1/C3). The voice turn already has a slim
//! allowlist (`events::voice_origin::VOICE_TOOL_ALLOWLIST`); this is the same
//! idea for interactive text chat, with two differences: membership comes from
//! config (key [`TEXT_CHAT_TOOL_ALLOWLIST_KEY`], default
//! [`DEFAULT_TEXT_CHAT_TOOLS`]), and the model can pull any other tool in:
//! `find_tools(query)` lists matching deferred tools, and `enable_tools(names)`
//! adds their schemas to the model's tool list for the rest of the session.
//!
//! Deliberately NOT a gate. The filter only decides what the model is *shown*;
//! dispatch is untouched, so a deferred tool the model calls by name anyway
//! (it learns names from the capability inventory in the prompt) still runs.
//! Nothing becomes unreachable, and a stale name never costs a failed turn.
//!
//! Pattern syntax is the voice allowlist's: `foo__*` is an extension prefix, a
//! bare name matches the tool on its own or after any `<extension>__` prefix,
//! and a lone `*` turns tiering off (send everything).

use crate::agents::GoosePlatform;
use crate::events::voice_origin::pattern_matches;
use crate::session::SessionType;
use rmcp::model::Tool;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

/// Config key holding the text-chat allowlist (a list of patterns). Absent or
/// empty means [`DEFAULT_TEXT_CHAT_TOOLS`]; a present list REPLACES the default.
/// The voice profile keeps its own list and is unaffected.
pub const TEXT_CHAT_TOOL_ALLOWLIST_KEY: &str = "text_chat_tool_allowlist";

/// Config key (bool) overriding where tiering applies. Unset: interactive
/// desktop chat only. `false`: never. `true`: also interactive CLI sessions.
pub const TEXT_CHAT_TOOL_TIERING_KEY: &str = "text_chat_tool_tiering";

/// The pattern that disables tiering when it appears in the allowlist.
pub const ALL_TOOLS_PATTERN: &str = "*";

/// The most tools one `enable_tools` call may add, so a broad pattern cannot
/// rebuild the full catalog in one step.
pub const MAX_ENABLE_PER_CALL: usize = 25;

/// How many deferred tools one `find_tools` call lists.
pub const MAX_FIND_RESULTS: usize = 12;

/// Default core set. Derived from the tools the chat agent actually called in
/// the last 30 days of user sessions (messages table, tool requests) plus the
/// categories the brief names: developer tools, memory, projects and goals,
/// decisions, harness visibility, session send/list, web read, verify. A tool
/// in neither group is deferred (found with `find_tools`). One entry per line.
pub const DEFAULT_TEXT_CHAT_TOOLS: &[&str] = &[
    // developer
    "shell",
    "read",
    "write",
    "edit",
    "tree",
    "search",
    "verify",
    // memory
    "search_memory",
    "get_memory",
    // discovery: the way to everything else
    "find_tools",
    "enable_tools",
    "search_available_extensions",
    "manage_extensions",
    // projects and the board
    "project_list",
    "project_resolve",
    "project_create",
    "project_update",
    "project_launch",
    "card_list",
    "card_due_list",
    "board_summary",
    // goals, sessions and workers
    "goal_status",
    "goal_list",
    "goal_advance",
    "steer_goal",
    "decompose_roadmap",
    "create_roadmap",
    "view_session",
    "list_sessions",
    "check_worker",
    "send_message",
    "list_workers",
    "routing_roster",
    "escalate",
    "interrupt_agent",
    // decisions
    "list_pending_decisions",
    "answer_decisions",
    // harness / terminal visibility
    "harness_runs",
    "harness_run_status",
    "harness_attention",
    // web read and search (the user's chosen search server exposes more; these
    // are the ones the chat uses)
    "read_webpage",
    "brave_web_search",
    "tavily_search",
    "tavily_extract",
    // skills, failure reports, the tour loader and the schedule tool (the last
    // two are appended outside the extension manager, so find_tools could not
    // list them if they were deferred)
    "load_skill",
    "report_failure",
    "load_feature_lesson",
    "manage_schedule",
];

fn enabled_by_session() -> &'static Mutex<HashMap<String, BTreeSet<String>>> {
    static MAP: OnceLock<Mutex<HashMap<String, BTreeSet<String>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The allowlist in force: the configured list when it is non-empty, else the
/// default. Pure so a test can exercise it without touching global config.
pub fn resolve_allowlist(configured: Option<Vec<String>>) -> Vec<String> {
    match configured {
        Some(list) if !list.is_empty() => list,
        _ => DEFAULT_TEXT_CHAT_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    }
}

/// Reads [`TEXT_CHAT_TOOL_ALLOWLIST_KEY`] from the global config.
pub fn configured_allowlist() -> Vec<String> {
    resolve_allowlist(
        crate::config::Config::global()
            .get_param::<Vec<String>>(TEXT_CHAT_TOOL_ALLOWLIST_KEY)
            .ok(),
    )
}

/// Reads [`TEXT_CHAT_TOOL_TIERING_KEY`] from the global config.
pub fn configured_tiering_override() -> Option<bool> {
    crate::config::Config::global()
        .get_param::<bool>(TEXT_CHAT_TOOL_TIERING_KEY)
        .ok()
}

/// Whether this request gets the tiered tool set. Interactive chat only: not a
/// voice turn (own allowlist), goal worker, scheduled job, terminal, gateway or
/// hidden session, not a headless coordinator or compact worker, and not the
/// CLI unless `override_flag` is `Some(true)`.
pub fn tiering_applies(
    session_type: SessionType,
    platform: &GoosePlatform,
    headless_coding_coordinator: bool,
    compact_worker_profile: bool,
    voice_turn: bool,
    override_flag: Option<bool>,
) -> bool {
    if override_flag == Some(false)
        || voice_turn
        || headless_coding_coordinator
        || compact_worker_profile
    {
        return false;
    }
    if !matches!(session_type, SessionType::User) {
        return false;
    }
    match platform {
        GoosePlatform::GooseDesktop => true,
        GoosePlatform::GooseCli => override_flag == Some(true),
    }
}

/// True when `allowlist` switches tiering off.
pub fn allows_everything(allowlist: &[String]) -> bool {
    allowlist.iter().any(|p| p == ALL_TOOLS_PATTERN)
}

fn in_core(name: &str, allowlist: &[String]) -> bool {
    allows_everything(allowlist) || allowlist.iter().any(|p| pattern_matches(p, name))
}

/// Tools enabled for `session_id` so far.
pub fn enabled_for_session(session_id: &str) -> BTreeSet<String> {
    enabled_by_session()
        .lock()
        .ok()
        .and_then(|m| m.get(session_id).cloned())
        .unwrap_or_default()
}

/// Adds exact tool names to the session's enabled set.
pub fn enable_for_session(session_id: &str, names: impl IntoIterator<Item = String>) {
    if let Ok(mut map) = enabled_by_session().lock() {
        map.entry(session_id.to_string()).or_default().extend(names);
    }
}

/// Forgets a session's enabled set.
pub fn clear_session(session_id: &str) {
    if let Ok(mut map) = enabled_by_session().lock() {
        map.remove(session_id);
    }
}

/// The tools the model is shown: the core set plus whatever this session has
/// enabled. Order is preserved (the caller sorts).
pub fn visible_tools(session_id: &str, tools: Vec<Tool>, allowlist: &[String]) -> Vec<Tool> {
    if allows_everything(allowlist) {
        return tools;
    }
    let enabled = enabled_for_session(session_id);
    tools
        .into_iter()
        .filter(|t| in_core(&t.name, allowlist) || enabled.contains(t.name.as_ref()))
        .collect()
}

fn one_liner(description: &str) -> String {
    let text = description.trim();
    let first = text
        .find(['.', '!', '?'])
        .and_then(|i| text.get(..=i))
        .unwrap_or(text);
    let first = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if first.chars().count() > 140 {
        let cut: String = first.chars().take(137).collect();
        format!("{cut}...")
    } else {
        first
    }
}

fn query_terms(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 2)
        .map(str::to_string)
        .collect()
}

fn score(tool: &Tool, terms: &[String]) -> usize {
    let name = tool.name.to_lowercase();
    let desc = tool
        .description
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    terms
        .iter()
        .map(|t| {
            (if name.contains(t.as_str()) { 3 } else { 0 })
                + (if desc.contains(t.as_str()) { 1 } else { 0 })
        })
        .sum()
}

/// Deferred tools (outside the core set and not yet enabled) matching `query`,
/// best match first. An empty query lists deferred tools by name.
pub fn find_deferred<'a>(
    all: &'a [Tool],
    allowlist: &[String],
    enabled: &BTreeSet<String>,
    query: &str,
    limit: usize,
) -> Vec<&'a Tool> {
    let terms = query_terms(query);
    let mut scored: Vec<(usize, &Tool)> = all
        .iter()
        .filter(|t| !in_core(&t.name, allowlist) && !enabled.contains(t.name.as_ref()))
        .map(|t| (score(t, &terms), t))
        .filter(|(s, _)| terms.is_empty() || *s > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored.into_iter().take(limit).map(|(_, t)| t).collect()
}

/// The text `find_tools` returns.
pub fn render_find_result(matches: &[&Tool], query: &str) -> String {
    if matches.is_empty() {
        return format!(
            "No deferred tool matches '{}'. Everything already shown to you is in your tool list; \
             if you need a whole extension that is switched off, use search_available_extensions.",
            query.trim()
        );
    }
    let mut out = String::from(
        "Deferred tools (not in your tool list yet). To use one, call enable_tools with its \
         exact name; its schema is in your tool list from your next step on.\n",
    );
    for t in matches {
        out.push_str(&format!(
            "- {}: {}\n",
            t.name,
            one_liner(t.description.as_deref().unwrap_or(""))
        ));
    }
    out
}

/// Resolves requested names or patterns to deferred tools. Returns
/// `(enabled_names, unknown_requests, truncated)`.
pub fn resolve_enable(
    all: &[Tool],
    allowlist: &[String],
    requested: &[String],
) -> (Vec<String>, Vec<String>, bool) {
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut unknown = Vec::new();
    for req in requested {
        let req = req.trim();
        if req.is_empty() || req == ALL_TOOLS_PATTERN {
            continue;
        }
        let hits: Vec<&Tool> = all.iter().filter(|t| pattern_matches(req, &t.name)).collect();
        if hits.is_empty() {
            unknown.push(req.to_string());
        }
        for t in hits {
            if !in_core(&t.name, allowlist) {
                found.insert(t.name.to_string());
            }
        }
    }
    let truncated = found.len() > MAX_ENABLE_PER_CALL;
    let names = found.into_iter().take(MAX_ENABLE_PER_CALL).collect();
    (names, unknown, truncated)
}

/// The text `enable_tools` returns.
pub fn render_enable_result(enabled: &[String], unknown: &[String], truncated: bool) -> String {
    let mut out = String::new();
    if enabled.is_empty() {
        out.push_str("No tool was enabled (they are either already in your tool list or unknown).");
    } else {
        out.push_str(&format!(
            "Enabled for this session: {}. Their schemas are in your tool list from your next step.",
            enabled.join(", ")
        ));
    }
    if truncated {
        out.push_str(&format!(
            " Only the first {MAX_ENABLE_PER_CALL} matches were enabled; ask for a narrower name."
        ));
    }
    if !unknown.is_empty() {
        out.push_str(&format!(
            " Unknown: {}. Use find_tools to look up the exact name.",
            unknown.join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn tool(name: &str, description: &str, schema_pad: usize) -> Tool {
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "pad": { "type": "string", "description": "x".repeat(schema_pad) } }
        });
        Tool::new(
            name.to_string(),
            description.to_string(),
            Arc::new(schema.as_object().expect("object").clone()),
        )
    }

    fn names(tools: &[Tool]) -> Vec<String> {
        tools.iter().map(|t| t.name.to_string()).collect()
    }

    fn default_list() -> Vec<String> {
        resolve_allowlist(None)
    }

    #[test]
    fn tiering_applies_to_interactive_desktop_chat_only() {
        let d = GoosePlatform::GooseDesktop;
        let cli = GoosePlatform::GooseCli;
        assert!(tiering_applies(SessionType::User, &d, false, false, false, None));
        // Voice keeps its own allowlist.
        assert!(!tiering_applies(SessionType::User, &d, false, false, true, None));
        // Goal workers, scheduled jobs and the other non-chat session types.
        for st in [
            SessionType::SubAgent,
            SessionType::Scheduled,
            SessionType::Hidden,
            SessionType::Terminal,
            SessionType::Gateway,
            SessionType::Acp,
        ] {
            assert!(!tiering_applies(st, &d, false, false, false, None), "{st:?}");
        }
        assert!(!tiering_applies(SessionType::User, &d, true, false, false, None));
        assert!(!tiering_applies(SessionType::User, &d, false, true, false, None));
        // CLI only when configured.
        assert!(!tiering_applies(SessionType::User, &cli, false, false, false, None));
        assert!(tiering_applies(SessionType::User, &cli, false, false, false, Some(true)));
        // And it can be switched off everywhere.
        assert!(!tiering_applies(SessionType::User, &d, false, false, false, Some(false)));
    }

    #[test]
    fn core_tools_stay_and_deferred_tools_are_hidden() {
        let tools = vec![
            tool("shell", "Run a command.", 10),
            tool("extensionmanager__search_memory", "Search memory.", 10),
            tool("finance__stock_quote", "Get a stock quote.", 10),
            tool("people__merge_people", "Merge two people.", 10),
        ];
        let shown = visible_tools("sess-core", tools, &default_list());
        assert_eq!(
            names(&shown),
            vec!["shell", "extensionmanager__search_memory"]
        );
    }

    #[test]
    fn find_tools_returns_a_deferred_tool_and_enabling_adds_its_schema() {
        let catalog = vec![
            tool("shell", "Run a command.", 10),
            tool(
                "finance__stock_quote",
                "Get a live stock quote for a ticker. Extra detail.",
                10,
            ),
            tool("people__merge_people", "Merge two people records.", 10),
        ];
        let allow = default_list();
        let session = "sess-find-enable";
        clear_session(session);

        let found = find_deferred(&catalog, &allow, &enabled_for_session(session), "stock quote", 12);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name.as_ref(), "finance__stock_quote");
        let text = render_find_result(&found, "stock quote");
        assert!(text.contains("- finance__stock_quote: Get a live stock quote for a ticker."));
        assert!(text.contains("enable_tools"));
        assert!(!text.contains("Extra detail"));

        // Before enabling, the request does not carry the schema.
        assert!(!names(&visible_tools(session, catalog.clone(), &allow))
            .contains(&"finance__stock_quote".to_string()));

        let (enabled, unknown, truncated) =
            resolve_enable(&catalog, &allow, &["finance__stock_quote".to_string()]);
        assert_eq!(enabled, vec!["finance__stock_quote".to_string()]);
        assert!(unknown.is_empty() && !truncated);
        enable_for_session(session, enabled);

        // The next request's tool list now has it, and find_tools stops
        // offering it.
        assert!(names(&visible_tools(session, catalog.clone(), &allow))
            .contains(&"finance__stock_quote".to_string()));
        assert!(find_deferred(&catalog, &allow, &enabled_for_session(session), "stock", 12).is_empty());
        // Another session is unaffected.
        assert!(!names(&visible_tools("other-sess", catalog, &allow))
            .contains(&"finance__stock_quote".to_string()));
        clear_session(session);
    }

    #[test]
    fn enabling_an_unknown_name_says_so_and_a_prefix_enables_the_extension() {
        let catalog = vec![
            tool("finance__stock_quote", "Quote.", 10),
            tool("finance__stock_history", "History.", 10),
        ];
        let allow = default_list();
        let (enabled, unknown, _) = resolve_enable(
            &catalog,
            &allow,
            &["finance__*".to_string(), "no_such_tool".to_string()],
        );
        assert_eq!(enabled.len(), 2);
        assert_eq!(unknown, vec!["no_such_tool".to_string()]);
        let text = render_enable_result(&enabled, &unknown, false);
        assert!(text.contains("Unknown: no_such_tool"));
    }

    #[test]
    fn config_override_replaces_the_default_set() {
        // Absent or empty config means the default.
        assert_eq!(resolve_allowlist(None), default_list());
        assert_eq!(resolve_allowlist(Some(vec![])), default_list());
        let custom = resolve_allowlist(Some(vec!["finance__*".to_string()]));
        assert_eq!(custom, vec!["finance__*".to_string()]);
        let tools = vec![
            tool("shell", "Run a command.", 10),
            tool("finance__stock_quote", "Quote.", 10),
        ];
        // The override REPLACES: shell is no longer core.
        assert_eq!(
            names(&visible_tools("sess-custom", tools.clone(), &custom)),
            vec!["finance__stock_quote"]
        );
        // `*` turns tiering off.
        let all = resolve_allowlist(Some(vec![ALL_TOOLS_PATTERN.to_string()]));
        assert_eq!(visible_tools("sess-all", tools, &all).len(), 2);
    }

    #[test]
    fn the_default_set_names_the_discovery_tools() {
        for needed in ["find_tools", "enable_tools", "search_available_extensions"] {
            assert!(
                DEFAULT_TEXT_CHAT_TOOLS.contains(&needed),
                "{needed} must stay core: it is the only way to reach every other tool"
            );
        }
    }

    /// Measured serialized size (name + description + input_schema, chars) of
    /// each default-set tool, from the M1 estimate of the 164 platform tools.
    /// The two search-server tools and the two discovery tools are sized from
    /// the exact MCP schema cache and the new tools' own schemas.
    const MEASURED_CORE_BYTES: &[(&str, usize)] = &[
        ("shell", 612),
        ("read", 667),
        ("write", 333),
        ("edit", 689),
        ("tree", 940),
        ("search", 1811),
        ("verify", 4285),
        ("search_memory", 1691),
        ("get_memory", 915),
        ("find_tools", 900),
        ("enable_tools", 900),
        ("search_available_extensions", 670),
        ("manage_extensions", 333),
        ("project_list", 329),
        ("project_resolve", 709),
        ("project_create", 888),
        ("project_update", 1642),
        ("project_launch", 2110),
        ("card_list", 469),
        ("card_due_list", 563),
        ("board_summary", 643),
        ("goal_status", 386),
        ("goal_list", 406),
        ("goal_advance", 3882),
        ("steer_goal", 849),
        ("decompose_roadmap", 1021),
        ("create_roadmap", 1164),
        ("view_session", 885),
        ("list_sessions", 488),
        ("check_worker", 1169),
        ("send_message", 339),
        ("list_workers", 585),
        ("routing_roster", 672),
        ("escalate", 1294),
        ("interrupt_agent", 207),
        ("list_pending_decisions", 354),
        ("answer_decisions", 630),
        ("harness_runs", 457),
        ("harness_run_status", 548),
        ("harness_attention", 327),
        ("read_webpage", 200),
        ("brave_web_search", 5134),
        ("tavily_search", 2892),
        ("tavily_extract", 1000),
        ("load_skill", 534),
        ("report_failure", 254),
        ("load_feature_lesson", 700),
        ("manage_schedule", 1300),
    ];

    /// Byte budget for the serialized default-chat tool list. The measured core
    /// set above sums to about 50 KB; the budget leaves ~25 percent headroom for
    /// description edits and is a third or less of the ~170 KB the unfiltered
    /// catalog weighed.
    const TEXT_CHAT_TOOL_BYTE_BUDGET: usize = 62_000;

    #[test]
    fn text_chat_prefix_is_slim_by_default_20261019() {
        // The measured table and the default list must be the same set, so a
        // tool added to the default cannot dodge the budget.
        let measured: BTreeSet<&str> = MEASURED_CORE_BYTES.iter().map(|(n, _)| *n).collect();
        let default: BTreeSet<&str> = DEFAULT_TEXT_CHAT_TOOLS.iter().copied().collect();
        assert_eq!(
            measured, default,
            "update MEASURED_CORE_BYTES when the default set changes, and re-check the budget"
        );

        // A catalog shaped like the real one: every core tool at its measured
        // size, plus 130 deferred tools of ~1 KB each (the real catalog has ~120
        // non-core platform tools and the unused search-server tools).
        let mut catalog: Vec<Tool> = MEASURED_CORE_BYTES
            .iter()
            .map(|(n, bytes)| tool(n, "core", bytes.saturating_sub(150)))
            .collect();
        for i in 0..130 {
            catalog.push(tool(&format!("ext{}__tool{}", i % 20, i), "deferred", 1000));
        }
        let full: usize = serde_json::to_string(&catalog).expect("serializes").len();

        let shown = visible_tools("sess-budget", catalog, &default_list());
        let slim: usize = serde_json::to_string(&shown).expect("serializes").len();
        assert_eq!(shown.len(), DEFAULT_TEXT_CHAT_TOOLS.len());
        assert!(
            slim <= TEXT_CHAT_TOOL_BYTE_BUDGET,
            "default chat tool list is {slim} bytes, budget {TEXT_CHAT_TOOL_BYTE_BUDGET}"
        );
        assert!(slim * 3 < full, "slim {slim} should be under a third of full {full}");
    }
}
