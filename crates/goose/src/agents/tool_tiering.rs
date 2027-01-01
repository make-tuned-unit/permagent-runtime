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
a tool you do not see, call extensionmanager__find_tools with keywords, then extensionmanager__enable_tools with the \
exact name; its schema is in your tool list from your next step on, for the rest \
of the session.";

/// Tool the compact capability inventory points at; core whatever the allowlist.
const ALWAYS_CORE_TOOL: &str = "describe_capability";

/// The pattern that disables tiering when it appears in the allowlist.
pub const ALL_TOOLS_PATTERN: &str = "*";

// These platform tools are added outside the extension catalog, so discovery
// cannot enable them later. Keep them with the two native discovery tools.
const DISCOVERY_CORE: &[&str] = &[
    "extensionmanager__find_tools",
    "extensionmanager__enable_tools",
    "platform__describe_capability",
    "platform__load_feature_lesson",
    "platform__manage_schedule",
];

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
    "project_note_create",
    // reading what the owner saved: a deferred reader made "find my note"
    // answer "not searchable" (2026-11-25 voice diagnosis)
    "find_saved",
    "project_notes_list",
    "project_notes_search",
    "project_note_read",
    "list_captures",
    "search_captures",
    "get_capture",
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
    // 2026-11-17 (app E2E, S11): deferred, it was never loaded; asked to
    // delegate, the agent counted the files itself with `shell` instead.
    "delegate",
    // An async `delegate` tells the model to call `load` for the result;
    // deferred, that call first needed `enable_tools` and a cache rewrite.
    "load",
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
    // 2026-11-26 capability stress: meetings, people and finance turns each
    // paid a find_tools + enable_tools detour (225k-346k input tokens,
    // $0.10-0.18 against $0.01-0.03). These five read-only tools add about
    // 1.0k tokens of definitions to the cached prefix (cache reads cost a
    // tenth of fresh input), far below one detour.
    "list_meetings",
    "list_follow_ups",
    "search_people",
    "get_person",
    "finance_board",
    // 2026-12-17: "why did my traffic drop" went to memory search and ended in
    // "I cannot see recent analytics"; deferred, the right tool was never offered.
    "analytics_explain_change",
    // detail on demand for the compact capability inventory in the prompt
    "describe_capability",
    // image generation: its extension is default-off, so this only matters
    // once the user switched it on, and then "make me a picture" must not
    // need a find_tools round trip first
    "generate_image",
    // Desktop Control's read-only status: its extension is owner-enabled and
    // off by default, so this only matters once the user switched it on; the
    // model then checks the state before claiming it cannot see or drive an app.
    "desktop_status",
];

/// Each session's enabled tools, in the order they were first enabled.
fn enabled_by_session() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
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
    resolve_allowlist(configured_patterns())
}

fn configured_patterns() -> Option<Vec<String>> {
    crate::config::Config::global()
        .get_param::<Vec<String>>(TEXT_CHAT_TOOL_ALLOWLIST_KEY)
        .ok()
        .filter(|list| !list.is_empty())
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
        GoosePlatform::GooseDesktop | GoosePlatform::GooseCli => true,
    }
}

/// True when `allowlist` switches tiering off.
pub fn allows_everything(allowlist: &[String]) -> bool {
    allowlist.iter().any(|p| p == ALL_TOOLS_PATTERN)
}

type ActiveCore = HashMap<String, Option<Vec<String>>>;

fn active_sessions() -> &'static Mutex<ActiveCore> {
    static MAP: OnceLock<Mutex<ActiveCore>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Records whether the last request built for `session_id` was tiered, so the
/// `find_tools` / `enable_tools` handlers can say so honestly.
pub fn set_active(session_id: &str, active: bool) {
    if let Ok(mut map) = active_sessions().lock() {
        if active {
            map.entry(session_id.to_string()).or_insert(None);
        } else {
            map.remove(session_id);
        }
    }
}

/// Whether the session's tool list is currently tiered.
///
/// Voice turns use the slim voice profile rather than text-chat tool tiering,
/// so a voice request always sees `false` here without clearing a concurrent
/// typed turn's active flag on the same session.
pub fn is_active(session_id: &str) -> bool {
    if crate::events::voice_origin::is_voice_turn(session_id) {
        return false;
    }
    active_sessions()
        .lock()
        .ok()
        .map(|m| m.contains_key(session_id))
        .unwrap_or(false)
}

/// Tools enabled for `session_id` so far.
pub fn enabled_for_session(session_id: &str) -> BTreeSet<String> {
    enabled_in_order(session_id).into_iter().collect()
}

/// Tools enabled for `session_id`, in the order they were first enabled. A
/// request sends them in this order after the core set, so every enable
/// appends to the tools array (`reply_parts::prepare_tools_and_prompt_with`).
pub fn enabled_in_order(session_id: &str) -> Vec<String> {
    enabled_by_session()
        .lock()
        .ok()
        .and_then(|m| m.get(session_id).cloned())
        .unwrap_or_default()
}

/// Adds exact tool names to the session's enabled tools, after any already
/// enabled.
pub fn enable_for_session(session_id: &str, names: impl IntoIterator<Item = String>) {
    if let Ok(mut map) = enabled_by_session().lock() {
        let enabled = map.entry(session_id.to_string()).or_default();
        for name in names {
            if !enabled.contains(&name) {
                enabled.push(name);
            }
        }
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
    /// Owner-specified schemas stay visible regardless of their size.
    pub use_default_allowlist: bool,
    /// Text of the submitted turn, used only to rank matching builtin tool schemas.
    pub request_text: Option<String>,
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
            use_default_allowlist: true,
            request_text: None,
            always_send: Vec::new(),
            override_flag: None,
        }
    }

    /// Reads the three config keys.
    pub fn from_global() -> Self {
        let configured = configured_patterns();
        Self {
            use_default_allowlist: configured.is_none(),
            request_text: None,
            allowlist: resolve_allowlist(configured),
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
        allowlist: if cfg.use_default_allowlist {
            active_sessions()
                .lock()
                .ok()
                .and_then(|s| s.get(session_id).cloned().flatten())
                .unwrap_or_else(|| cfg.allowlist.clone())
        } else {
            cfg.allowlist.clone()
        },
        external: external_extension_keys(&configs),
        always_send: cfg.always_send.iter().map(|n| key_of(n)).collect(),
        enabled: enabled_for_session(session_id),
    }
}

pub async fn inherited_schedule_over_budget(tools: &[Tool], context_limit: usize) -> bool {
    DISCOVERY_CORE[..2]
        .iter()
        .all(|name| tools.iter().any(|tool| tool.name.as_ref() == *name))
        && super::reply_parts::counted_prompt_tokens(&[], &[], tools)
            .await
            .is_some_and(|tokens| tokens > context_limit / 3)
}

/// Keep space for instructions, history, tool results and the answer. Count the
/// actual default core here, not every schema returned by the catalog endpoint.
/// Explicitly enabled tools and owner-pinned external extensions are preserved.
pub async fn fit_default_core(
    session_id: &str,
    plan: &mut TierPlan,
    tools: &[Tool],
    context_limit: usize,
    request_text: Option<&str>,
) {
    // Re-evaluate the shipped default whenever the provider, its window or the
    // extension catalog changes. Retain prior matches on mid-turn rebuilds.
    let previous = active_sessions()
        .lock()
        .ok()
        .and_then(|s| s.get(session_id).cloned().flatten());
    plan.allowlist = resolve_allowlist(None);
    let core: Vec<_> = tools
        .iter()
        .filter(|tool| plan.is_core(tool))
        .cloned()
        .collect();
    let discovery = DISCOVERY_CORE[..2]
        .iter()
        .all(|name| tools.iter().any(|t| t.name.as_ref() == *name));
    let budget = context_limit / 3;
    let compact = discovery
        && super::reply_parts::counted_prompt_tokens(&[], &[], &core)
            .await
            .is_some_and(|n| n > budget);
    if compact {
        plan.allowlist = DISCOVERY_CORE
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        let ranked = match request_text {
            Some(text) => matching_builtins(tools, plan, text),
            None => previous
                .unwrap_or_default()
                .into_iter()
                .filter(|n| !DISCOVERY_CORE.contains(&n.as_str()))
                .collect(),
        };
        for name in ranked.into_iter().take(4) {
            plan.allowlist.push(name);
            let visible = plan.filter(tools.to_vec());
            if !super::reply_parts::counted_prompt_tokens(&[], &[], &visible)
                .await
                .is_some_and(|n| n <= budget)
            {
                plan.allowlist.pop();
            }
        }
    }
    if let Ok(mut sessions) = active_sessions().lock() {
        sessions.insert(
            session_id.to_string(),
            compact.then(|| plan.allowlist.clone()),
        );
    }
}

/// Use exact terms in a real tool name. A mention of a capability can expose
/// a few native schemas without enabling an external extension or changing
/// the owner's tool settings. The usual discovery tools cover every other case.
fn matching_builtins(tools: &[Tool], plan: &TierPlan, text: &str) -> Vec<String> {
    let mut terms = HashMap::new();
    for term in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|term| term.len() >= 4)
        .take(128)
    {
        *terms.entry(term.to_ascii_lowercase()).or_insert(0usize) += 1;
    }
    let candidates: Vec<_> = tools
        .iter()
        .filter(|t| {
            !plan.is_visible(t)
                && !get_tool_owner(t).is_some_and(|owner| plan.external.contains(&key_of(&owner)))
        })
        .map(|t| {
            let name = t.name.as_ref();
            let words: BTreeSet<_> = name
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| terms.contains_key(*word))
                .collect();
            (name, words)
        })
        .collect();
    // Weight distinctive names above common verbs such as `list` and `create`.
    let mut frequencies = HashMap::new();
    for (_, words) in &candidates {
        for &word in words {
            *frequencies.entry(word).or_insert(0usize) += 1;
        }
    }
    let mut ranked = Vec::new();
    for (name, words) in candidates {
        let score: usize = words
            .iter()
            .map(|&word| 256 * terms[word] / frequencies[word])
            .sum();
        if score > 0 {
            ranked.push((std::cmp::Reverse(score), name));
        }
    }
    ranked.sort_unstable();
    let minimum = ranked
        .first()
        .map_or(64, |(score, _)| score.0.div_ceil(2).max(64));
    ranked
        .into_iter()
        .take_while(|(score, _)| score.0 >= minimum)
        .map(|(_, name)| name.to_owned())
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
             if you need a whole extension that is switched off, use extensionmanager__search_available_extensions.",
            query.trim()
        );
    }
    let mut out = String::from(
        "Deferred tools (not in your tool list yet). To use one, call extensionmanager__enable_tools with its \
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
        "Deferred tools by extension (call extensionmanager__find_tools with keywords or an extension name to list \
         them, then extensionmanager__enable_tools):\n",
    );
    for (owner, n) in by_owner {
        out.push_str(&format!("- {owner}: {n}\n"));
    }
    out
}

/// A discovery request never dispatches a tool or changes its permissions.
#[derive(Debug, Default)]
pub struct EnableResolution {
    pub enabled: Vec<String>,
    pub available: Vec<String>,
    pub unknown: Vec<String>,
    pub suggestions: Vec<String>,
    pub truncated: bool,
}

pub fn resolve_enable(all: &[Tool], plan: &TierPlan, requested: &[String]) -> EnableResolution {
    let mut found = BTreeSet::new();
    let mut available = BTreeSet::new();
    let mut suggestions = BTreeSet::new();
    let mut result = EnableResolution::default();
    for req in requested {
        let req = req.trim();
        if req.is_empty() || req == ALL_TOOLS_PATTERN {
            result.unknown.push(req.to_string());
            continue;
        }
        let hits: Vec<&Tool> = all
            .iter()
            .filter(|t| {
                t.name.as_ref() == req || (req.ends_with("__*") && pattern_matches(req, &t.name))
            })
            .collect();
        if hits.is_empty() {
            result.unknown.push(req.to_string());
            // Recovery advice only. Never resolve an alias into a dispatch or
            // enablement, even if the suffix currently has only one owner.
            if !req.contains("__") && !req.contains('*') {
                for tool in all.iter().filter(|t| {
                    t.name
                        .rsplit_once("__")
                        .is_some_and(|(_, name)| name == req)
                }) {
                    suggestions.insert(tool.name.to_string());
                }
            }
        }
        for tool in hits {
            if plan.is_visible(tool) {
                available.insert(tool.name.to_string());
            } else {
                found.insert(tool.name.to_string());
            }
        }
    }
    result.truncated = found.len() > MAX_ENABLE_PER_CALL
        || available.len() > MAX_ENABLE_PER_CALL
        || suggestions.len() > MAX_ENABLE_PER_CALL;
    result.enabled = found.into_iter().take(MAX_ENABLE_PER_CALL).collect();
    result.available = available.into_iter().take(MAX_ENABLE_PER_CALL).collect();
    result.suggestions = suggestions.into_iter().take(MAX_ENABLE_PER_CALL).collect();
    result
}

/// Bound serialized contracts without truncating or inventing any schema.
pub const MAX_DISCOVERY_SCHEMA_BYTES: usize = 32_768;

pub fn render_enable_result(result: &EnableResolution, all: &[Tool]) -> String {
    let mut out = String::new();
    if result.enabled.is_empty() {
        out.push_str("No additional tool was enabled.");
    } else {
        out.push_str(&format!("Enabled for this session: {}. Their schemas are in your tool list from your next step.", result.enabled.join(", ")));
    }
    if !result.available.is_empty() {
        out.push_str(&format!(" Already available: {}. Call the exact canonical name directly; no further enablement is needed.", result.available.join(", ")));
    }
    if !result.unknown.is_empty() {
        out.push_str(&format!(
            " Unknown: {}. Use extensionmanager__find_tools to look up the exact name.",
            result.unknown.join(", ")
        ));
    }
    if !result.suggestions.is_empty() {
        out.push_str(&format!(" Canonical suggestions (not enabled by this request): {}. Use an exact name with extensionmanager__enable_tools; do not guess a bare alias.", result.suggestions.join(", ")));
    }
    if result.truncated {
        out.push_str(&format!(
            " Results limited to {MAX_ENABLE_PER_CALL} per category; ask for a narrower exact name."
        ));
    }
    let mut bytes = 0;
    for name in result.enabled.iter().chain(result.available.iter()) {
        if let Some(tool) = all.iter().find(|tool| tool.name.as_ref() == name.as_str()) {
            let contract =
                serde_json::json!({"name": tool.name, "input_schema": tool.input_schema});
            if let Ok(contract) = serde_json::to_string(&contract) {
                if bytes + contract.len() <= MAX_DISCOVERY_SCHEMA_BYTES {
                    bytes += contract.len();
                    out.push_str("\nTool contract: ");
                    out.push_str(&contract);
                } else {
                    out.push_str("\nSchema display limit reached; use the exact tool's schema in your next tool list. No schema was truncated.");
                    break;
                }
            }
        }
    }
    out.push_str("\nDiscovery does not execute tools or grant permission to act.");
    out
}

/// Search both visible and deferred tools so enabling cannot make a match disappear.
pub fn render_discovery_result(all: &[Tool], plan: &TierPlan, query: &str) -> String {
    let terms = query_terms(query);
    let mut matches: Vec<_> = all
        .iter()
        .map(|tool| (score(tool, &terms), tool))
        .filter(|(score, _)| terms.is_empty() || *score > 0)
        .collect();
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    let mut out = String::from(
        "Use exact canonical names. Deferred tools require extensionmanager__enable_tools; already available tools can be called directly with their current schema.\n",
    );
    if matches.is_empty() {
        out.push_str("No matching loaded tool. Use extensionmanager__search_available_extensions for an unloaded extension.");
    }
    for (_, tool) in matches.into_iter().take(MAX_FIND_RESULTS) {
        let status = if plan.is_visible(tool) {
            "already available"
        } else {
            "deferred"
        };
        out.push_str(&format!(
            "- {} [{}]: {}\n",
            tool.name,
            status,
            one_liner(tool.description.as_deref().unwrap_or(""))
        ));
    }
    out
}

/// Recovery advice only, restricted to tools actually visible in this session.
/// No fuzzy dispatch, extension startup, or change to the error's code.
pub fn missing_tool_guidance(all: &[Tool], plan: &TierPlan, requested: &str) -> String {
    let visible: Vec<_> = all
        .iter()
        .filter(|tool| {
            plan.is_visible(tool) && crate::agents::reply_parts::is_tool_visible_to_model(tool)
        })
        .collect();
    let mut suggestions: Vec<_> = visible
        .iter()
        .filter(|tool| {
            tool.name.len() <= 256
                && tool
                    .name
                    .rsplit_once("__")
                    .is_some_and(|(_, suffix)| suffix == requested)
        })
        .map(|tool| tool.name.to_string())
        .collect();
    suggestions.sort();
    suggestions.dedup();
    suggestions.truncate(8);
    let mut out =
        String::from(" No tool was executed. Use an exact name from your current tool list.");
    if !suggestions.is_empty() {
        out.push_str(&format!(" Available canonical candidates: {}. Choose the intended tool and use its declared schema; no alias was selected.", suggestions.join(", ")));
    }
    if visible
        .iter()
        .any(|tool| tool.name.as_ref() == "extensionmanager__find_tools")
    {
        out.push_str(" Search with extensionmanager__find_tools if needed.");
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

    #[test]
    fn submitted_text_selects_real_native_tools_and_respects_external_deferral() {
        let tools = [
            owned("finance_board", "finance", "The board"),
            owned("finance_watchlist", "finance", "Saved tickers"),
            owned(
                "finance_position_value",
                "finance",
                "Calculate dated position value",
            ),
            owned("acme__finance_board", "acme", "External board"),
            owned("forecaster_series", "forecast", "Bound series"),
        ];
        let plan = TierPlan {
            external: ["acme".into()].into(),
            ..Default::default()
        };
        assert_eq!(
            matching_builtins(&tools, &plan, "Read my Finance board"),
            ["finance_board"]
        );
        let finance = matching_builtins(
            &tools,
            &plan,
            "Read the Finance board. For two shares, report market value and dollar day change.",
        );
        assert!(finance.contains(&"finance_board".to_owned()));
        assert!(finance.contains(&"finance_position_value".to_owned()));
        assert_eq!(
            matching_builtins(&tools, &plan, "Which SERIES?"),
            ["forecaster_series"]
        );
        assert!(matching_builtins(&tools, &plan, "A simple greeting").is_empty());
    }

    #[tokio::test]
    async fn inherited_schedule_reduces_tools_only_with_discovery_and_real_pressure() {
        let tools = vec![
            tool("extensionmanager__find_tools", "Find", 1),
            tool("extensionmanager__enable_tools", "Enable", 1),
            tool("read", "Read", 6000),
        ];
        assert!(inherited_schedule_over_budget(&tools, 128).await);
        assert!(!inherited_schedule_over_budget(&tools, 100_000).await);
        assert!(!inherited_schedule_over_budget(&tools[1..], 128).await);
    }

    #[tokio::test]
    async fn small_context_core_keeps_discovery_activated_tools_and_external_pins() {
        let mut plan = TierPlan {
            allowlist: resolve_allowlist(None),
            enabled: ["financedata".to_string()].into(),
            external: ["accounting".to_string()].into(),
            always_send: ["accounting".to_string()].into(),
        };
        let tools = vec![
            tool("extensionmanager__find_tools", "Find", 1),
            tool("extensionmanager__enable_tools", "Enable", 1),
            tool("read", "Read", 6000),
            tool("financedata", "Enabled", 1),
            owned("accounts", "accounting", "Pinned"),
        ];
        let original = plan.allowlist.clone();
        fit_default_core("large-budget", &mut plan, &tools, 100_000, None).await;
        assert_eq!(plan.allowlist, original);
        fit_default_core("no-discovery", &mut plan, &tools[2..], 32, None).await;
        assert_eq!(plan.allowlist, original);
        fit_default_core("small-budget", &mut plan, &tools, 128, None).await;
        assert_eq!(
            names(&plan.filter(tools)),
            [
                "extensionmanager__find_tools",
                "extensionmanager__enable_tools",
                "financedata",
                "accounts"
            ]
        );
        set_active("small-budget", false);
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
        // CLI is tiered by default too, and can be opted out via override_flag = Some(false).
        assert!(tiering_applies(u, &cli, false, false, false, false, None));
        assert!(!tiering_applies(
            u,
            &cli,
            false,
            false,
            false,
            false,
            Some(false)
        ));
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

        let result = resolve_enable(&catalog, &p, &["finance__stock_quote".to_string()]);
        let EnableResolution {
            enabled,
            unknown,
            truncated,
            ..
        } = result;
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
    fn discovery_reenable_reports_available_with_exact_schema_and_stays_findable() {
        let catalog = vec![tool(
            "people__propose_enrichment",
            "Propose enrichment.",
            10,
        )];
        let mut p = plan();
        let first = resolve_enable(&catalog, &p, &["people__propose_enrichment".into()]);
        assert_eq!(first.enabled, vec!["people__propose_enrichment"]);
        assert!(first.available.is_empty());
        p.enabled.extend(first.enabled);
        let second = resolve_enable(&catalog, &p, &["people__propose_enrichment".into()]);
        assert!(second.enabled.is_empty());
        assert!(second.unknown.is_empty());
        assert_eq!(second.available, vec!["people__propose_enrichment"]);
        let text = render_enable_result(&second, &catalog);
        assert!(text.contains("Already available: people__propose_enrichment"));
        assert!(!text.contains("or unknown"));
        let contract: serde_json::Value = serde_json::from_str(
            text.lines()
                .find_map(|line| line.strip_prefix("Tool contract: "))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(contract["name"], "people__propose_enrichment");
        assert_eq!(
            contract["input_schema"],
            serde_json::to_value(&catalog[0].input_schema).unwrap()
        );
        assert!(render_discovery_result(&catalog, &p, "propose enrichment")
            .contains("people__propose_enrichment [already available]"));
    }

    #[test]
    fn discovery_unprefixed_canonical_tool_remains_exact_and_callable() {
        let catalog = vec![owned("propose_enrichment", "people", "Propose enrichment.")];
        let mut p = TierPlan::default();
        let first = resolve_enable(&catalog, &p, &["propose_enrichment".into()]);
        assert_eq!(first.enabled, vec!["propose_enrichment"]);
        assert!(first.unknown.is_empty() && first.suggestions.is_empty());
        p.enabled.extend(first.enabled);
        let again = resolve_enable(&catalog, &p, &["propose_enrichment".into()]);
        assert_eq!(again.available, vec!["propose_enrichment"]);
        assert!(again.enabled.is_empty() && again.unknown.is_empty());
        let text = render_enable_result(&again, &catalog);
        let contract: serde_json::Value = serde_json::from_str(
            text.lines()
                .find_map(|line| line.strip_prefix("Tool contract: "))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(contract["name"], "propose_enrichment");
        assert!(!text.contains("people__propose_enrichment"));
        assert!(render_discovery_result(&catalog, &p, "propose enrichment")
            .contains("propose_enrichment [already available]"));
        assert_eq!(names(&p.filter(catalog)), vec!["propose_enrichment"]);
    }

    #[test]
    fn discovery_bare_aliases_suggest_all_owners_without_enabling_or_dispatching() {
        let catalog = vec![
            tool("first__search", "Search.", 1),
            tool("second__search", "Search.", 1),
        ];
        let p = plan();
        let result = resolve_enable(&catalog, &p, &["search".into(), "missing".into()]);
        assert!(result.enabled.is_empty());
        assert!(result.available.is_empty());
        assert_eq!(result.unknown, vec!["search", "missing"]);
        assert_eq!(result.suggestions, vec!["first__search", "second__search"]);
        let text = render_enable_result(&result, &catalog);
        assert!(text.contains("not enabled by this request"));
        assert!(text.contains("extensionmanager__enable_tools"));
        assert!(!text.contains("Tool contract:"));
        let unique = resolve_enable(&catalog[..1], &p, &["search".into()]);
        assert!(
            unique.enabled.is_empty(),
            "a unique suffix is still not dispatch authority"
        );
        assert_eq!(unique.suggestions, vec!["first__search"]);
    }

    #[test]
    fn discovery_whole_catalog_and_mixed_requests_distinguish_unknown() {
        let catalog = vec![
            tool("first__search", "Search.", 1),
            tool("second__write", "Write.", 1),
        ];
        let mut p = TierPlan::default();
        p.enabled.insert("first__search".into());
        let requested = vec![
            "first__search".into(),
            "second__write".into(),
            "missing".into(),
        ];
        let mixed = resolve_enable(&catalog, &p, &requested);
        assert_eq!(mixed.available, vec!["first__search"]);
        assert_eq!(mixed.enabled, vec!["second__write"]);
        assert_eq!(mixed.unknown, vec!["missing"]);
        p.allowlist = vec![ALL_TOOLS_PATTERN.into()];
        let full = resolve_enable(&catalog, &p, &requested);
        assert!(full.enabled.is_empty());
        assert_eq!(full.available, vec!["first__search", "second__write"]);
        assert_eq!(full.unknown, vec!["missing"]);
    }

    #[test]
    fn discovery_dispatch_guidance_excludes_deferred_and_ui_only_tools() {
        let mut hidden = tool("ui__search", "Hidden.", 1);
        hidden.meta = Some(rmcp::model::Meta(
            serde_json::json!({"ui":{"visibility":["app"]}})
                .as_object()
                .unwrap()
                .clone(),
        ));
        let catalog = vec![
            tool("first__search", "Search.", 1),
            tool("second__search", "Search.", 1),
            hidden,
        ];
        let mut p = TierPlan::default();
        p.enabled.insert("first__search".into());
        p.enabled.insert("ui__search".into());
        let text = missing_tool_guidance(&catalog, &p, "search");
        assert!(text.contains("first__search"));
        assert!(!text.contains("second__search"));
        assert!(!text.contains("ui__search"));
        assert!(!text.contains("extensionmanager__find_tools"));
        assert!(text.contains("No tool was executed"));
        assert!(text.contains("no alias was selected"));
    }

    #[test]
    fn discovery_contract_budget_never_returns_partial_schema() {
        let catalog = vec![tool(
            "huge__schema",
            "Large.",
            MAX_DISCOVERY_SCHEMA_BYTES + 1,
        )];
        let result = resolve_enable(&catalog, &plan(), &["huge__schema".into()]);
        let text = render_enable_result(&result, &catalog);
        assert_eq!(result.enabled, vec!["huge__schema"]);
        assert!(text.contains("Schema display limit reached"));
        assert!(!text.contains("Tool contract:"));
        assert!(text.len() < MAX_DISCOVERY_SCHEMA_BYTES);
        let many: Vec<_> = (0..MAX_ENABLE_PER_CALL + 2)
            .map(|i| tool(&format!("many__{i}"), "Tool.", 1))
            .collect();
        let bounded = resolve_enable(&many, &plan(), &["many__*".into()]);
        assert!(bounded.truncated);
        assert_eq!(bounded.enabled.len(), MAX_ENABLE_PER_CALL);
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
        let result = resolve_enable(
            &catalog,
            &plan(),
            &["finance__*".to_string(), "no_such_tool".to_string()],
        );
        assert_eq!(result.enabled.len(), 2);
        assert_eq!(result.unknown, vec!["no_such_tool".to_string()]);
        assert!(render_enable_result(&result, &catalog).contains("Unknown: no_such_tool"));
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
            "project_note_create",
            "project_notes_search",
            // named by the compact capability inventory
            "describe_capability",
        ] {
            assert!(
                DEFAULT_TEXT_CHAT_TOOLS.contains(&needed),
                "{needed} must stay in the default set"
            );
        }
    }

    /// 2026-11-25 voice diagnosis: the agent could not read the owner's saved
    /// notes. The readers must be sent without a `find_tools` round trip.
    #[test]
    fn note_readers_are_core_by_default_20261125() {
        for name in [
            "find_saved",
            "project_notes_list",
            "project_notes_search",
            "project_note_read",
            "list_captures",
        ] {
            assert!(DEFAULT_TEXT_CHAT_TOOLS.contains(&name), "{name}");
        }
    }

    /// 2026-11-26 capability stress: the most-used read tools are core, their
    /// write siblings are not.
    #[test]
    fn most_used_read_tools_are_core_20261126() {
        for name in [
            "list_meetings",
            "list_follow_ups",
            "search_people",
            "get_person",
            "finance_board",
            "navigate_app",
        ] {
            assert!(plan().is_core(&tool(name, "d", 0)), "{name}");
        }
        for name in [
            "set_follow_up_done",
            "set_person_fields",
            "finance_watchlist_add",
        ] {
            assert!(!plan().is_core(&tool(name, "d", 0)), "{name}");
        }
    }

    /// 2026-11-17 (app E2E, S11): `delegate`, and `load` (which an async
    /// delegate tells the model to call for its result), are sent without
    /// `find_tools`/`enable_tools`, so delegating needs no enable and no
    /// tools-array change. `delegate_many` stays deferred.
    #[test]
    fn desktop_status_is_core_but_desktop_actions_stay_deferred() {
        assert!(plan().is_core(&tool("desktop_status", "d", 0)));
        for n in [
            "desktop_click",
            "desktop_type",
            "desktop_tree",
            "desktop_apps",
        ] {
            assert!(!plan().is_core(&tool(n, "d", 0)), "{n}");
        }
    }

    #[test]
    fn delegate_and_load_are_core_by_default_20261117() {
        let delegate = tool("delegate", "Delegate a task to a sub-agent.", 0);
        assert!(plan().is_core(&delegate));
        let load = tool("load", "Load a source or a background result.", 0);
        assert!(plan().is_core(&load));
        let many = tool("delegate_many", "Fan out to sub-agents.", 0);
        assert!(!plan().is_core(&many), "delegate_many stays deferred");
    }

    /// Enabled tools keep their enable order, without duplicates.
    #[test]
    fn enabled_tools_keep_their_enable_order_20261117() {
        let session = "sess-enable-order";
        enable_for_session(session, ["zeta".to_string()]);
        enable_for_session(session, ["alpha".to_string(), "zeta".to_string()]);
        assert_eq!(enabled_in_order(session), ["zeta", "alpha"]);
        assert_eq!(enabled_for_session(session).len(), 2);
        clear_session(session);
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

    #[tokio::test]
    async fn is_active_is_false_inside_voice_scope_without_clearing_typed_flag() {
        use crate::events::voice_origin::{
            scope_non_voice, scope_voice, VoiceOrigin, VoiceTurnContext,
        };
        use std::sync::Arc;

        let sid = "sess-tiering-voice-isolation";
        set_active(sid, true);
        let origin = VoiceOrigin::resolve(Some("desktop_voice"), None);
        let ctx = Arc::new(VoiceTurnContext::for_agent(
            sid,
            origin,
            &Default::default(),
            None,
            vec![],
        ));

        scope_voice(ctx, async {
            assert!(!is_active(sid));
        })
        .await;

        scope_non_voice(async {
            assert!(is_active(sid));
        })
        .await;

        clear_session(sid);
    }
}
