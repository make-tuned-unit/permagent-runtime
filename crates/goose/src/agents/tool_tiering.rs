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
//!
//! Tools of external extensions (stdio, streamable HTTP, SSE, inline Python:
//! anything the user connected rather than shipped) are deferred by default, so
//! no connector's schemas ride every request; the user opts a connector in with
//! config key [`ALWAYS_SEND_EXTENSIONS_KEY`] (a list of extension names). The
//! allowlist patterns apply to platform tools only. No server or vendor is named
//! anywhere in this module.

use crate::agents::extension::ExtensionConfig;
use crate::agents::extension_manager::get_tool_owner;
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

/// Config key (list of extension names) of external extensions whose tools are
/// always sent. Unset or empty: every external extension's tools are deferred.
pub const ALWAYS_SEND_EXTENSIONS_KEY: &str = "text_chat_always_send_extensions";

/// Added to the system prompt of tiered sessions only (a session with the full
/// tool list must not be told its list is partial).
pub const TIERING_PROMPT_KEY: &str = "text_chat_tool_tiering";
pub const TIERING_PROMPT: &str = "\
# Your tool list
Your tool list is a core set, not everything: more tools exist. When a task needs \
a tool you do not see, call find_tools with keywords, then enable_tools with the \
exact name; its schema is in your tool list from your next step on, for the rest \
of the session.";

/// Tool the compact capability inventory points at; core whatever the allowlist.
const ALWAYS_CORE_TOOL: &str = "describe_capability";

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
/// decisions, harness visibility, session send/list, web read, verify. Also
/// every tool a prompt TEMPLATE (system.md, the tour skill) tells the model to
/// call by name. A tool in neither group is deferred (found with `find_tools`).
/// One entry per line.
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
    // web read (search connectors are external extensions: deferred unless the
    // user lists them under text_chat_always_send_extensions)
    "read_webpage",
    // tools the system prompt or a prompt template tells the model to call
    // (prompts/system.md, the tour skill, the apps/Build instructions)
    "open_website",
    "navigate_app",
    "open_item",
    "configure_read",
    "council_status",
    "card_create",
    // skills, failure reports, the tour loader and the schedule tool (the last
    // two are appended outside the extension manager, so find_tools could not
    // list them if they were deferred)
    "load_skill",
    "report_failure",
    "load_feature_lesson",
    "manage_schedule",
    // detail on demand for the compact capability inventory in the prompt
    "describe_capability",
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
/// hidden session, not a headless coordinator or compact worker, not a session
/// that carries a recipe (a recipe's structured-output tool and declared
/// extensions must stay visible), and not the CLI unless `override_flag` is
/// `Some(true)`.
pub fn tiering_applies(
    session_type: SessionType,
    platform: &GoosePlatform,
    headless_coding_coordinator: bool,
    compact_worker_profile: bool,
    voice_turn: bool,
    has_recipe: bool,
    override_flag: Option<bool>,
) -> bool {
    if override_flag == Some(false)
        || voice_turn
        || headless_coding_coordinator
        || compact_worker_profile
        || has_recipe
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

fn active_sessions() -> &'static Mutex<HashMap<String, bool>> {
    static MAP: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Records whether the last request built for `session_id` was tiered, so the
/// `find_tools` / `enable_tools` handlers can say so honestly.
pub fn set_active(session_id: &str, active: bool) {
    if let Ok(mut map) = active_sessions().lock() {
        map.insert(session_id.to_string(), active);
    }
}

/// Whether the session's tool list is currently tiered.
pub fn is_active(session_id: &str) -> bool {
    active_sessions()
        .lock()
        .ok()
        .and_then(|m| m.get(session_id).copied())
        .unwrap_or(false)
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
    if let Ok(mut map) = active_sessions().lock() {
        map.remove(session_id);
    }
}

fn key_of(name: &str) -> String {
    crate::config::name_to_key(name)
}

/// Keys of the extensions the user connected (as opposed to shipped ones).
pub fn external_extension_keys(configs: &[ExtensionConfig]) -> BTreeSet<String> {
    configs
        .iter()
        .filter(|c| {
            matches!(
                c,
                ExtensionConfig::Stdio { .. }
                    | ExtensionConfig::StreamableHttp { .. }
                    | ExtensionConfig::Sse { .. }
                    | ExtensionConfig::InlinePython { .. }
            )
        })
        .map(|c| c.key())
        .collect()
}

/// Everything needed to decide, for one session, which tools are core.
#[derive(Debug, Clone, Default)]
pub struct TierPlan {
    pub allowlist: Vec<String>,
    /// Extension keys whose tools are deferred unless listed in `always_send`.
    pub external: BTreeSet<String>,
    /// Extension keys the user opted in.
    pub always_send: BTreeSet<String>,
    /// Exact tool names enabled for this session.
    pub enabled: BTreeSet<String>,
}

impl TierPlan {
    /// Core tool: sent on every request without being enabled.
    pub fn is_core(&self, tool: &Tool) -> bool {
        if allows_everything(&self.allowlist) {
            return true;
        }
        // The compact capability inventory tells the model to call this tool,
        // so a custom allowlist cannot defer it.
        if tool.name.as_ref() == ALWAYS_CORE_TOOL
            || tool.name.ends_with(concat!("__", "describe_capability"))
        {
            return true;
        }
        if let Some(owner) = get_tool_owner(tool).map(|o| key_of(&o)) {
            if self.external.contains(&owner) {
                return self.always_send.contains(&owner);
            }
        }
        self.allowlist
            .iter()
            .any(|p| pattern_matches(p, &tool.name))
    }

    /// Core, or enabled for this session.
    pub fn is_visible(&self, tool: &Tool) -> bool {
        self.is_core(tool) || self.enabled.contains(tool.name.as_ref())
    }

    /// The tools the model is shown. Order is preserved (the caller sorts).
    pub fn filter(&self, tools: Vec<Tool>) -> Vec<Tool> {
        tools.into_iter().filter(|t| self.is_visible(t)).collect()
    }
}

/// The tiering settings, read from config in one place so a caller (or a test)
/// can supply them explicitly instead of depending on the machine's config.
#[derive(Debug, Clone, Default)]
pub struct TierConfig {
    /// Allowlist patterns; already resolved (never empty unless `*`-style).
    pub allowlist: Vec<String>,
    /// Names of external extensions whose tools are always sent.
    pub always_send: Vec<String>,
    /// [`TEXT_CHAT_TOOL_TIERING_KEY`].
    pub override_flag: Option<bool>,
}

impl TierConfig {
    /// The shipped defaults: default set, no opted-in extension, no override.
    pub fn defaults() -> Self {
        Self {
            allowlist: resolve_allowlist(None),
            always_send: Vec::new(),
            override_flag: None,
        }
    }

    /// Reads the three config keys.
    pub fn from_global() -> Self {
        Self {
            allowlist: configured_allowlist(),
            always_send: crate::config::Config::global()
                .get_param::<Vec<String>>(ALWAYS_SEND_EXTENSIONS_KEY)
                .unwrap_or_default(),
            override_flag: configured_tiering_override(),
        }
    }
}

/// Builds the plan for a session from the given settings and loaded extensions.
pub async fn plan_for(
    session_id: &str,
    manager: &crate::agents::extension_manager::ExtensionManager,
    cfg: &TierConfig,
) -> TierPlan {
    let configs = manager.get_extension_configs().await;
    TierPlan {
        allowlist: cfg.allowlist.clone(),
        external: external_extension_keys(&configs),
        always_send: cfg.always_send.iter().map(|n| key_of(n)).collect(),
        enabled: enabled_for_session(session_id),
    }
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

/// Deferred tools (not core, not yet enabled) matching `query`, best match
/// first. An empty query returns every deferred tool by name (the caller shows
/// an overview, not the list).
pub fn find_deferred<'a>(
    all: &'a [Tool],
    plan: &TierPlan,
    query: &str,
    limit: usize,
) -> Vec<&'a Tool> {
    let terms = query_terms(query);
    let mut scored: Vec<(usize, &Tool)> = all
        .iter()
        .filter(|t| !plan.is_visible(t))
        .map(|t| (score(t, &terms), t))
        .filter(|(s, _)| terms.is_empty() || *s > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored.into_iter().take(limit).map(|(_, t)| t).collect()
}

/// The text `find_tools` returns for a keyword query.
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

/// The text `find_tools` returns for an empty query: deferred tool counts per
/// owner, so the whole catalog can be browsed without listing it.
pub fn render_overview(deferred: &[&Tool]) -> String {
    let mut by_owner: std::collections::BTreeMap<String, usize> = Default::default();
    for t in deferred {
        let owner = get_tool_owner(t).unwrap_or_else(|| "platform".to_string());
        *by_owner.entry(owner).or_default() += 1;
    }
    if by_owner.is_empty() {
        return "Nothing is deferred: every tool is already in your tool list.".to_string();
    }
    let mut out = String::from(
        "Deferred tools by extension (call find_tools with keywords or an extension name to list \
         them, then enable_tools):\n",
    );
    for (owner, n) in by_owner {
        out.push_str(&format!("- {owner}: {n}\n"));
    }
    out
}

/// Resolves requested names or patterns to deferred tools. Returns
/// `(enabled_names, unknown_requests, truncated)`.
pub fn resolve_enable(
    all: &[Tool],
    plan: &TierPlan,
    requested: &[String],
) -> (Vec<String>, Vec<String>, bool) {
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut unknown = Vec::new();
    for req in requested {
        let req = req.trim();
        if req.is_empty() || req == ALL_TOOLS_PATTERN {
            continue;
        }
        let hits: Vec<&Tool> = all
            .iter()
            .filter(|t| pattern_matches(req, &t.name))
            .collect();
        if hits.is_empty() {
            unknown.push(req.to_string());
        }
        for t in hits {
            if !plan.is_visible(t) {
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

/// What `find_tools` / `enable_tools` answer in a session whose list is whole.
pub const NOT_TIERED_MESSAGE: &str =
    "All tools are already in your tool list in this session; nothing is deferred.";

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

    /// A tool owned by an extension, the way `public_tools` stamps it.
    fn owned(name: &str, owner: &str, description: &str) -> Tool {
        let mut t = tool(name, description, 10);
        let mut meta = serde_json::Map::new();
        meta.insert("goose_extension".into(), serde_json::json!(owner));
        t.meta = Some(rmcp::model::Meta(meta));
        t
    }

    fn names(tools: &[Tool]) -> Vec<String> {
        tools.iter().map(|t| t.name.to_string()).collect()
    }

    fn plan() -> TierPlan {
        TierPlan {
            allowlist: resolve_allowlist(None),
            ..Default::default()
        }
    }

    #[test]
    fn tiering_applies_to_interactive_desktop_chat_only() {
        let d = GoosePlatform::GooseDesktop;
        let cli = GoosePlatform::GooseCli;
        let u = SessionType::User;
        assert!(tiering_applies(u, &d, false, false, false, false, None));
        // Voice keeps its own allowlist.
        assert!(!tiering_applies(u, &d, false, false, true, false, None));
        // A session carrying a recipe keeps its full list (final_output etc.).
        assert!(!tiering_applies(u, &d, false, false, false, true, None));
        for st in [
            SessionType::SubAgent,
            SessionType::Scheduled,
            SessionType::Hidden,
            SessionType::Terminal,
            SessionType::Gateway,
            SessionType::Acp,
        ] {
            assert!(
                !tiering_applies(st, &d, false, false, false, false, None),
                "{st:?}"
            );
        }
        assert!(!tiering_applies(u, &d, true, false, false, false, None));
        assert!(!tiering_applies(u, &d, false, true, false, false, None));
        // CLI only when configured.
        assert!(!tiering_applies(u, &cli, false, false, false, false, None));
        assert!(tiering_applies(
            u,
            &cli,
            false,
            false,
            false,
            false,
            Some(true)
        ));
        assert!(!tiering_applies(
            u,
            &d,
            false,
            false,
            false,
            false,
            Some(false)
        ));
    }

    #[test]
    fn core_tools_stay_and_deferred_tools_are_hidden() {
        let tools = vec![
            tool("shell", "Run a command.", 10),
            tool("extensionmanager__search_memory", "Search memory.", 10),
            tool("finance__stock_quote", "Get a stock quote.", 10),
            tool("people__merge_people", "Merge two people.", 10),
        ];
        let shown = plan().filter(tools);
        assert_eq!(
            names(&shown),
            vec!["shell", "extensionmanager__search_memory"]
        );
    }

    #[test]
    fn external_extension_tools_are_deferred_unless_the_user_opts_in() {
        // A connector tool whose bare name collides with a core pattern is
        // still deferred: the allowlist covers platform tools only.
        let tools = vec![
            owned("acme__search", "acme", "Search the web."),
            owned("acme__fetch", "acme", "Fetch a page."),
            tool("shell", "Run a command.", 10),
        ];
        let mut p = plan();
        p.external.insert("acme".into());
        assert_eq!(names(&p.filter(tools.clone())), vec!["shell"]);
        // Opt-in sends all of that extension's tools.
        p.always_send.insert("acme".into());
        assert_eq!(names(&p.filter(tools)).len(), 3);
    }

    #[test]
    fn external_extension_keys_picks_connected_servers_only() {
        let stdio = ExtensionConfig::stdio("Some Server", "x", "", 30u64);
        let platform = ExtensionConfig::Platform {
            name: "developer".into(),
            description: String::new(),
            display_name: None,
            bundled: None,
            available_tools: vec![],
        };
        let keys = external_extension_keys(&[stdio, platform]);
        assert_eq!(
            keys.into_iter().collect::<Vec<_>>(),
            vec!["someserver".to_string()]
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
        let session = "sess-find-enable";
        clear_session(session);
        let mut p = plan();
        p.enabled = enabled_for_session(session);

        let found = find_deferred(&catalog, &p, "stock quote", 12);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name.as_ref(), "finance__stock_quote");
        let text = render_find_result(&found, "stock quote");
        assert!(text.contains("- finance__stock_quote: Get a live stock quote for a ticker."));
        assert!(text.contains("enable_tools"));
        assert!(!text.contains("Extra detail"));

        // Before enabling, the request does not carry the schema.
        assert!(!names(&p.filter(catalog.clone())).contains(&"finance__stock_quote".to_string()));

        let (enabled, unknown, truncated) =
            resolve_enable(&catalog, &p, &["finance__stock_quote".to_string()]);
        assert_eq!(enabled, vec!["finance__stock_quote".to_string()]);
        assert!(unknown.is_empty() && !truncated);
        enable_for_session(session, enabled);

        // The next request's plan carries it, and find_tools stops offering it.
        p.enabled = enabled_for_session(session);
        assert!(names(&p.filter(catalog.clone())).contains(&"finance__stock_quote".to_string()));
        assert!(find_deferred(&catalog, &p, "stock", 12).is_empty());
        // Another session is unaffected.
        let other = plan();
        assert!(!names(&other.filter(catalog)).contains(&"finance__stock_quote".to_string()));
        clear_session(session);
    }

    #[test]
    fn empty_query_gives_a_per_extension_overview() {
        let catalog = vec![
            owned("a1", "alpha", "One."),
            owned("a2", "alpha", "Two."),
            owned("b1", "beta", "Three."),
        ];
        let p = plan();
        let all = find_deferred(&catalog, &p, "", 1000);
        let text = render_overview(&all);
        assert!(text.contains("- alpha: 2"));
        assert!(text.contains("- beta: 1"));
    }

    #[test]
    fn enabling_an_unknown_name_says_so_and_a_prefix_enables_the_extension() {
        let catalog = vec![
            tool("finance__stock_quote", "Quote.", 10),
            tool("finance__stock_history", "History.", 10),
        ];
        let (enabled, unknown, _) = resolve_enable(
            &catalog,
            &plan(),
            &["finance__*".to_string(), "no_such_tool".to_string()],
        );
        assert_eq!(enabled.len(), 2);
        assert_eq!(unknown, vec!["no_such_tool".to_string()]);
        assert!(render_enable_result(&enabled, &unknown, false).contains("Unknown: no_such_tool"));
    }

    #[test]
    fn config_override_replaces_the_default_set() {
        assert_eq!(resolve_allowlist(None), resolve_allowlist(Some(vec![])));
        let custom = resolve_allowlist(Some(vec!["finance__*".to_string()]));
        assert_eq!(custom, vec!["finance__*".to_string()]);
        let tools = vec![
            tool("shell", "Run a command.", 10),
            tool("finance__stock_quote", "Quote.", 10),
        ];
        let p = TierPlan {
            allowlist: custom,
            ..Default::default()
        };
        // The override REPLACES: shell is no longer core.
        assert_eq!(
            names(&p.filter(tools.clone())),
            vec!["finance__stock_quote"]
        );
        // `*` turns tiering off.
        let all = TierPlan {
            allowlist: resolve_allowlist(Some(vec![ALL_TOOLS_PATTERN.to_string()])),
            ..Default::default()
        };
        assert_eq!(all.filter(tools).len(), 2);
    }

    #[test]
    fn describe_capability_stays_core_under_a_custom_allowlist_20261020() {
        let p = TierPlan {
            allowlist: resolve_allowlist(Some(vec!["finance__*".to_string()])),
            ..Default::default()
        };
        let tools = vec![
            tool("platform__describe_capability", "Describe.", 10),
            tool("shell", "Run a command.", 10),
        ];
        assert_eq!(
            names(&p.filter(tools)),
            vec!["platform__describe_capability"]
        );
    }

    #[test]
    fn the_default_set_keeps_discovery_and_prompt_mandated_tools() {
        for needed in [
            "find_tools",
            "enable_tools",
            "search_available_extensions",
            // named by prompts/system.md and the tour skill
            "open_website",
            "navigate_app",
            "configure_read",
            "council_status",
            "card_create",
            // named by the compact capability inventory
            "describe_capability",
        ] {
            assert!(
                DEFAULT_TEXT_CHAT_TOOLS.contains(&needed),
                "{needed} must stay in the default set"
            );
        }
    }

    #[test]
    fn the_default_set_names_no_vendor_search_server() {
        for name in DEFAULT_TEXT_CHAT_TOOLS {
            for vendor in ["brave", "tavily", "exa_", "serper"] {
                assert!(!name.contains(vendor), "{name} names a vendor");
            }
        }
    }

    #[test]
    fn not_tiered_message_is_stable_and_session_flag_round_trips() {
        set_active("sess-flag", true);
        assert!(is_active("sess-flag"));
        set_active("sess-flag", false);
        assert!(!is_active("sess-flag"));
        assert!(!is_active("never-seen"));
        assert!(NOT_TIERED_MESSAGE.contains("already in your tool list"));
        clear_session("sess-flag");
    }
}
