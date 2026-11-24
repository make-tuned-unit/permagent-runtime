//! Content-aware approval for computer-use actions (audit gap G1).
//!
//! The permission inspector decides by tool NAME; it never reads arguments, so
//! "Bold" and "Send" were the same call. This module closes that:
//!
//! 1. [`DesktopGateInspector`] is a `ToolInspector` that looks at WHAT a
//!    `desktop_click` / `desktop_type` / `computer_control` /
//!    `automation_script` call would touch (label, description, enclosing
//!    sheet title, or the Peekaboo command text), classifies it with
//!    [`super::consequence`], and resolves the class through
//!    `decisions::tier_for_action_class`. The classes are deliberately
//!    UNSEEDED, so they fail closed to Tier 2 = ask, EVEN IN Automatic mode.
//!    An owner who seeds a class at a lower tier has allowed that class.
//!    Owner decision 2026-11-24 ("Always ask"): blind Peekaboo input and
//!    GUI-scripting scripts (`desktop_opaque_input`) ask every time, even in
//!    Automatic mode.
//! 2. Per-tool rules keep their meaning: `NeverAllow` still denies (the deny
//!    wins over this inspector's approval request), `AlwaysAllow` does NOT
//!    bypass a consequential classification.
//! 3. Execution-time backstop. Inspectors run on a whole assistant message
//!    BEFORE any call in it executes, so `desktop_tree` + `desktop_click e5`
//!    in one message would be judged against the old snapshot and pressed
//!    against the new one. Every snapshot therefore has a generation, the
//!    inspector records which refs it judged, and `desktop_click` /
//!    `desktop_type` re-classify the locator they actually resolve and refuse
//!    (`desktop_gate_unjudged`) a consequential one the inspector never saw
//!    for this generation. This also fails closed on any path that skips
//!    inspectors.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use once_cell::sync::Lazy;
use serde_json::Value;

use super::consequence;
use super::denylist::{denied_error, DenyPolicy};
use super::focus_guard::{self, Observed};
use super::tree::{Locator, Snapshot};
use crate::config::GooseMode;
use crate::conversation::message::{Message, ToolRequest};
use crate::session::SessionManager;
use crate::tool_inspection::{InspectionAction, InspectionResult, ToolInspector};

pub const INSPECTOR_NAME: &str = "desktop_gate";
pub const FINDING_ID: &str = "desktop_consequential_action";

// ── per-session snapshot store ──────────────────────────────────────────────

struct SessionState {
    generation: u64,
    snapshot: Snapshot,
    /// Element refs the inspector classified consequential for THIS generation.
    judged: HashSet<String>,
}

static STORE: Lazy<Mutex<HashMap<String, SessionState>>> = Lazy::new(Default::default);
static NEXT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A resolved action target: the locator plus the snapshot facts the guards need.
#[derive(Debug, Clone)]
pub struct Target {
    pub generation: u64,
    pub pid: i32,
    pub app_name: String,
    pub bundle_id: Option<String>,
    pub locator: Locator,
}

/// Store the session's latest snapshot; returns its generation. Replacing the
/// snapshot clears the judged set (refs of the old generation mean nothing).
pub fn publish_snapshot(session_id: &str, snapshot: Snapshot) -> u64 {
    let generation = NEXT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    STORE.lock().expect("desktop gate store poisoned").insert(
        session_id.to_string(),
        SessionState {
            generation,
            snapshot,
            judged: HashSet::new(),
        },
    );
    generation
}

pub fn resolve(session_id: &str, element_id: &str) -> Result<Target, String> {
    let store = STORE.lock().expect("desktop gate store poisoned");
    let state = store.get(session_id).ok_or_else(|| {
        "No desktop_tree snapshot in this session yet — call desktop_tree first, then \
         act on its refs."
            .to_string()
    })?;
    let locator = state.snapshot.locators.get(element_id).ok_or_else(|| {
        format!(
            "Unknown element ref {element_id:?} — it is not in the latest desktop_tree \
             snapshot ({} of {}). Take a fresh snapshot and use a current ref.",
            state.snapshot.app_name, state.snapshot.pid
        )
    })?;
    Ok(Target {
        generation: state.generation,
        pid: state.snapshot.pid,
        app_name: state.snapshot.app_name.clone(),
        bundle_id: state.snapshot.bundle_id.clone(),
        locator: locator.clone(),
    })
}

fn mark_judged(session_id: &str, element_id: &str) {
    if let Some(state) = STORE
        .lock()
        .expect("desktop gate store poisoned")
        .get_mut(session_id)
    {
        state.judged.insert(element_id.to_string());
    }
}

fn was_judged(session_id: &str, generation: u64, element_id: &str) -> bool {
    STORE
        .lock()
        .expect("desktop gate store poisoned")
        .get(session_id)
        .is_some_and(|s| s.generation == generation && s.judged.contains(element_id))
}

// ── classification ──────────────────────────────────────────────────────────

/// A consequential classification and a human-readable account of why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consequence {
    pub class: &'static str,
    pub summary: String,
}

/// The tool's own name without any extension prefix
/// (`desktop__desktop_click` and `desktop_click` are the same tool).
fn base_name(tool_name: &str) -> &str {
    tool_name.rsplit("__").next().unwrap_or(tool_name)
}

/// Classify a locator for the given desktop tool. `None` = benign.
pub fn classify_locator(tool: &str, locator: &Locator) -> Option<&'static str> {
    match tool {
        "desktop_click" => consequence::classify_press(
            locator.title.as_deref(),
            locator.description.as_deref(),
            locator.context_title.as_deref(),
        ),
        "desktop_type" => [locator.title.as_deref(), locator.description.as_deref()]
            .into_iter()
            .flatten()
            .find_map(consequence::classify_label)
            .or_else(|| {
                // Typing the confirmation phrase into a "Delete account?"
                // sheet is the delete. A plain window title does not count.
                if locator.in_sheet {
                    locator
                        .context_title
                        .as_deref()
                        .and_then(consequence::classify_label)
                } else {
                    None
                }
            }),
        _ => None,
    }
}

fn describe_locator(target: &Target) -> String {
    let l = &target.locator;
    let label = l
        .title
        .as_deref()
        .filter(|t| !t.is_empty())
        .or(l.description.as_deref())
        .unwrap_or("(unlabelled)");
    match l.context_title.as_deref() {
        Some(ctx) if l.in_sheet => {
            format!(
                "{label:?} in {:?} ({}, sheet {ctx:?})",
                target.app_name, l.role
            )
        }
        _ => format!("{label:?} in {:?} ({})", target.app_name, l.role),
    }
}

fn split_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            None => cur.push(c),
        }
    }
    if started || !cur.is_empty() {
        out.push(cur);
    }
    out
}

const MODS: &[&str] = &[
    "cmd", "command", "shift", "opt", "option", "alt", "ctrl", "control",
];

fn chord_class(words: &[String]) -> Option<&'static str> {
    let mut mods: Vec<&str> = Vec::new();
    let mut key: Option<String> = None;
    for w in words {
        for part in w.to_lowercase().split([',', '+', ' ']) {
            if part.is_empty() || part.starts_with("--") {
                continue;
            }
            match part {
                "cmd" | "command" => mods.push("cmd"),
                "shift" => mods.push("shift"),
                p if MODS.contains(&p) => mods.push("other"),
                p => key = key.or_else(|| Some(p.to_string())),
            }
        }
    }
    key.and_then(|k| consequence::classify_key_chord(&mods, &k))
}

/// Peekaboo nouns whose `<noun> list` form only reads.
const READ_NOUNS: &[&str] = &["app", "window", "space", "dock", "dialog", "menu", "menubar"];

/// True when the command is one of the EXACT read forms; everything else is
/// judged as input. The forms are: `see` and `image` without a caller-supplied
/// `--path` (an arbitrary output path is a file write) and without `--pid`
/// (a target the deny-list cannot name); `list ...`; `permissions ...`; and
/// `<noun> list` with `list` in position 1 exactly. Anything that merely
/// CONTAINS the word `list`/`get`/`info` is not a read (`type "get" --return`,
/// `clipboard --action get`, `menubar click --title X`).
fn is_exact_read(words: &[String]) -> bool {
    let Some(verb) = words.first().map(|w| w.to_lowercase()) else {
        return false;
    };
    match verb.as_str() {
        "list" | "permissions" => true,
        "see" | "image" => !words.iter().skip(1).any(|w| {
            let w = w.to_lowercase();
            w == "--path" || w.starts_with("--path=") || w == "--pid" || w.starts_with("--pid=")
        }),
        noun if READ_NOUNS.contains(&noun) => words
            .get(1)
            .is_some_and(|w| w.eq_ignore_ascii_case("list")),
        _ => false,
    }
}

/// Classify one Peekaboo `computer_control` command string.
pub fn classify_computer_control(command: &str) -> Option<&'static str> {
    let words = split_words(command);
    let verb = words.first()?.to_lowercase();
    if is_exact_read(&words) {
        return None;
    }
    let rest = &words[1..];
    if matches!(verb.as_str(), "hotkey" | "press") {
        if let Some(c) = chord_class(rest) {
            return Some(c);
        }
    }
    if let Some(c) = consequence::classify_label(&rest.join(" ")) {
        return Some(c);
    }
    // Everything else that acts on a target the gate cannot read (element id,
    // coordinates, keystrokes) asks: fail closed.
    Some(consequence::OPAQUE_INPUT)
}

/// Classify an `automation_script` body: consequence words in the script, or
/// GUI-scripting markers (which drive other apps blind), ask.
pub fn classify_script(script: &str) -> Option<&'static str> {
    if let Some(c) = consequence::classify_label(script) {
        return Some(c);
    }
    let lower = script.to_lowercase();
    const GUI_MARKERS: &[&str] = &[
        "system events",
        "keystroke",
        "key code",
        "tell application",
        "tell app ",
        "osascript",
        "cliclick",
        "click button",
        "click menu",
    ];
    GUI_MARKERS
        .iter()
        .any(|m| lower.contains(m))
        .then_some(consequence::OPAQUE_INPUT)
}

/// Judge one tool call. Records a "judged" ticket for desktop element actions.
/// `None` = not consequential (or not a computer-use tool).
pub fn judge_call(session_id: &str, tool_name: &str, args: Option<&Value>) -> Option<Consequence> {
    let tool = base_name(tool_name);
    let arg = |k: &str| args.and_then(|a| a.get(k)).and_then(Value::as_str);
    match tool {
        "desktop_click" | "desktop_type" => {
            let element_id = arg("element_id")?;
            let target = resolve(session_id, element_id).ok()?;
            let class = classify_locator(tool, &target.locator)?;
            mark_judged(session_id, element_id);
            Some(Consequence {
                class,
                summary: format!("{tool} on {}", describe_locator(&target)),
            })
        }
        "computer_control" => {
            let command = arg("command").or_else(|| arg("script"))?;
            let class = classify_computer_control(command)?;
            Some(Consequence {
                class,
                summary: format!("computer_control `{}`", truncate(command, 120)),
            })
        }
        "automation_script" => {
            let script = arg("script")?;
            let class = classify_script(script)?;
            Some(Consequence {
                class,
                summary: format!("automation_script `{}`", truncate(script, 120)),
            })
        }
        _ => None,
    }
}

fn truncate(s: &str, n: usize) -> String {
    let one_line = s.replace('\n', " ");
    if one_line.chars().count() <= n {
        one_line
    } else {
        format!("{}…", one_line.chars().take(n).collect::<String>())
    }
}

/// Execution-time backstop for `desktop_click` / `desktop_type` (see module
/// docs). Refuses a consequential target the inspector never judged.
pub fn require_judged(
    session_id: &str,
    tool: &str,
    element_id: &str,
    target: &Target,
) -> Result<(), String> {
    let Some(class) = classify_locator(tool, &target.locator) else {
        return Ok(());
    };
    if was_judged(session_id, target.generation, element_id) {
        return Ok(());
    }
    Err(format!(
        "desktop_gate_unjudged: {element_id} is {} ({class}) and was not reviewed by the \
         approval gate for this snapshot (the UI changed after the call was queued, or the \
         gate was bypassed). Nothing was pressed. Take a fresh desktop_tree snapshot and call \
         again on its own.",
        describe_locator(target)
    ))
}

// ── pre-event guard (deny-list + focus guard) ───────────────────────────────

/// The last check before any desktop event is sent: the target must not be
/// denied, and the frontmost app and focused window must be the ones the
/// action was aimed at. Pure, so the platform probe is the only impure part.
/// A probe failure refuses (we cannot verify), as does the non-macOS stub.
pub fn pre_event_check(
    target: &Target,
    observed: Result<Observed, String>,
    policy: &DenyPolicy,
) -> Result<(), String> {
    if let Some(why) = policy.check_app(&target.app_name, target.bundle_id.as_deref()) {
        return Err(denied_error(&why));
    }
    let mut obs = observed.map_err(|e| {
        format!(
            "focus_guard_refused (unverifiable): cannot confirm the frontmost app and window \
             ({e}). Nothing was sent."
        )
    })?;
    if target.bundle_id.is_none() && obs.bundle_id.is_none() {
        // An app without a bundle id is matched by pid alone.
        obs.bundle_id = Some(String::new());
    }
    let expected = focus_guard::expectation_for(
        target.pid,
        target.bundle_id.as_deref(),
        target.locator.window_title.as_deref(),
    );
    focus_guard::check(&expected, &obs).map_err(|r| r.named_error())?;
    // The live focused window may be a denied pane (System Settings → Passwords).
    if let Some(why) = policy.check_window(
        &target.app_name,
        target.bundle_id.as_deref(),
        obs.window_title.as_deref(),
    ) {
        return Err(denied_error(&why));
    }
    Ok(())
}

// ── the inspector ───────────────────────────────────────────────────────────

pub struct DesktopGateInspector {
    session_manager: Option<Arc<SessionManager>>,
    /// Test seam: fixed `action_class -> tier` instead of the risk_policy table.
    #[cfg(test)]
    tiers: Option<HashMap<String, i64>>,
}

impl DesktopGateInspector {
    pub fn new(session_manager: Option<Arc<SessionManager>>) -> Self {
        Self {
            session_manager,
            #[cfg(test)]
            tiers: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_tiers(tiers: HashMap<String, i64>) -> Self {
        Self {
            session_manager: None,
            tiers: Some(tiers),
        }
    }

    /// Tier for an action class. ANY lookup failure is Tier 2 (ask): unlike
    /// the write jail, this gate fails closed.
    async fn tier(&self, class: &str) -> i64 {
        #[cfg(test)]
        if let Some(t) = &self.tiers {
            return t.get(class).copied().unwrap_or(2);
        }
        let Some(manager) = &self.session_manager else {
            return 2;
        };
        match manager.pool_clone().await {
            Ok(pool) => crate::decisions::tier_for_action_class(&pool, class).await,
            Err(_) => 2,
        }
    }
}

#[async_trait]
impl ToolInspector for DesktopGateInspector {
    fn name(&self) -> &'static str {
        INSPECTOR_NAME
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    async fn inspect(
        &self,
        session_id: &str,
        tool_requests: &[ToolRequest],
        _messages: &[Message],
        goose_mode: GooseMode,
    ) -> Result<Vec<InspectionResult>> {
        let mut results = Vec::new();
        if goose_mode == GooseMode::Chat {
            return Ok(results);
        }
        for request in tool_requests {
            let Ok(call) = &request.tool_call else {
                continue;
            };
            let args = call.arguments.as_ref().map(|m| Value::Object(m.clone()));
            let Some(c) = judge_call(session_id, &call.name, args.as_ref()) else {
                continue;
            };
            // Tier < 2 means the owner seeded this class as allowed.
            if self.tier(c.class).await < 2 {
                continue;
            }
            results.push(InspectionResult {
                tool_request_id: request.id.clone(),
                action: InspectionAction::RequireApproval(Some(format!(
                    "Consequential desktop action ({}): {}. Approve only if this is what you asked for.",
                    c.class, c.summary
                ))),
                reason: format!("{} — {}", c.class, c.summary),
                confidence: 1.0,
                inspector_name: INSPECTOR_NAME.to_string(),
                finding_id: Some(FINDING_ID.to_string()),
            });
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::permission::PermissionLevel;
    use crate::config::PermissionManager;
    use crate::permission::PermissionInspector;
    use crate::tool_inspection::ToolInspectionManager;
    use rmcp::model::CallToolRequestParams;
    use serde_json::json;
    use test_case::test_case;

    fn loc(title: &str, desc: Option<&str>, ctx: Option<&str>, in_sheet: bool) -> Locator {
        Locator {
            path: vec![0, 1],
            role: "AXButton".into(),
            title: Some(title.into()),
            description: desc.map(str::to_string),
            window_title: Some("Win".into()),
            context_title: ctx.map(str::to_string),
            in_sheet,
            secure: false,
            sensitive: None,
            pressable: true,
            text_input: false,
        }
    }

    fn snapshot(session: &str, locators: Vec<(&str, Locator)>) -> u64 {
        publish_snapshot(
            session,
            Snapshot {
                pid: 7,
                app_name: "Fixture".into(),
                bundle_id: Some("com.example.fixture".into()),
                locators: locators
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
            },
        )
    }

    fn request(id: &str, tool: &str, args: Value) -> ToolRequest {
        ToolRequest {
            id: id.into(),
            tool_call: Ok(CallToolRequestParams::new(tool.to_string())
                .with_arguments(args.as_object().unwrap().clone())),
            metadata: None,
            tool_meta: None,
        }
    }

    /// Run the real inspector chain (permission + desktop gate) and return the
    /// MIXED decision, exactly as the agent loop computes it.
    async fn mixed(
        rule: Option<PermissionLevel>,
        mode: GooseMode,
        tiers: HashMap<String, i64>,
        session: &str,
        req: ToolRequest,
    ) -> (bool, bool, bool) {
        let dir = tempfile::tempdir().unwrap();
        let pm = Arc::new(PermissionManager::new(dir.path().to_path_buf()));
        if let Some(level) = rule {
            pm.update_user_permission(
                base_name(&req.tool_call.as_ref().unwrap().name),
                level.clone(),
            );
            pm.update_user_permission(&req.tool_call.as_ref().unwrap().name, level);
        }
        let mut mgr = ToolInspectionManager::new();
        mgr.add_inspector(Box::new(DesktopGateInspector::with_tiers(tiers)));
        mgr.add_inspector(Box::new(PermissionInspector::new(
            pm,
            Arc::new(tokio::sync::Mutex::new(None)),
        )));
        let reqs = [req.clone()];
        let results = mgr.inspect_tools(session, &reqs, &[], mode).await.unwrap();
        let out = mgr
            .process_inspection_results_with_permission_inspector(&reqs, &results)
            .unwrap();
        (
            out.approved.iter().any(|r| r.id == req.id),
            out.needs_approval.iter().any(|r| r.id == req.id),
            out.denied.iter().any(|r| r.id == req.id),
        )
    }

    // ── pure classification ─────────────────────────────────────────────

    #[test_case("Send", consequence::SEND)]
    #[test_case("Delete…", consequence::DELETE)]
    #[test_case("Buy Now", consequence::PURCHASE)]
    #[test_case("Submit", consequence::SUBMIT)]
    #[test_case("Quit Safari", consequence::SYSTEM)]
    fn click_classes_are_detected(label: &str, class: &str) {
        assert_eq!(
            classify_locator("desktop_click", &loc(label, None, None, false)),
            Some(class)
        );
    }

    #[test]
    fn benign_click_is_not_classified() {
        for label in ["Bold", "Cancel", "Save", "7", "Equals"] {
            assert_eq!(
                classify_locator("desktop_click", &loc(label, None, None, false)),
                None,
                "{label}"
            );
        }
    }

    #[test]
    fn sheet_title_upgrades_a_bare_ok_for_click_and_type() {
        let ok = loc("OK", None, Some("Delete 3 files?"), true);
        assert_eq!(
            classify_locator("desktop_click", &ok),
            Some(consequence::DELETE)
        );
        let cancel = loc("Cancel", None, Some("Delete 3 files?"), true);
        assert_eq!(classify_locator("desktop_click", &cancel), None);
        let mut field = loc(
            "Confirmation",
            None,
            Some("Delete account? Type DELETE"),
            true,
        );
        field.role = "AXTextField".into();
        assert_eq!(
            classify_locator("desktop_type", &field),
            Some(consequence::DELETE)
        );
        // A plain window title does not make a field consequential.
        let mut plain = loc("Body", None, Some("Delete notes.txt"), false);
        plain.role = "AXTextArea".into();
        assert_eq!(classify_locator("desktop_type", &plain), None);
    }

    #[test]
    fn computer_control_classification() {
        assert_eq!(
            classify_computer_control("see --app Safari --annotate"),
            None
        );
        assert_eq!(classify_computer_control("list apps"), None);
        assert_eq!(classify_computer_control("window list --app Safari"), None);
        // `scroll` is NOT a read: it changes the value under the pointer.
        assert_eq!(
            classify_computer_control("scroll --direction down"),
            Some(consequence::OPAQUE_INPUT)
        );
        assert_eq!(
            classify_computer_control("hotkey --keys cmd,q"),
            Some(consequence::SYSTEM)
        );
        assert_eq!(
            classify_computer_control("hotkey --keys cmd,shift,return"),
            Some(consequence::SEND)
        );
        assert_eq!(
            classify_computer_control("click --on \"Delete\""),
            Some(consequence::DELETE)
        );
        // Blind input cannot be judged by content: asks under the opaque class.
        for blind in [
            "click --on B3",
            "click --coords 10,20",
            "type \"hello\" --return",
            "press tab",
            "hotkey --keys cmd,c",
        ] {
            assert_eq!(
                classify_computer_control(blind),
                Some(consequence::OPAQUE_INPUT),
                "{blind}"
            );
        }
    }

    #[test]
    fn peekaboo_reads_are_an_exact_allow_list() {
        // True reads never ask.
        for read in [
            "see",
            "see --app Safari --annotate",
            "image --mode frontmost",
            "image --app Safari --retina",
            "list apps",
            "list windows --app Safari",
            "permissions status",
            "window list --app Safari",
            "app list",
            "space list",
            "dock list",
            "dialog list",
            "menu list --app Safari",
            "menubar list",
        ] {
            assert_eq!(classify_computer_control(read), None, "{read}");
        }
        // Blind input and everything that only LOOKS like a read asks.
        for ask in [
            "menubar click --title \"Wi-Fi\"",
            "menubar click --index 3",
            "type \"get\" --return",
            "type \"list\"",
            "type \"info\"",
            "clipboard --action get",
            "clipboard --action set --text x",
            "click --window-title info --coords 10,20",
            "click --on B3 --app list",
            "image --path /x.png",
            "image --mode frontmost --path ~/.zshrc",
            "see --path /x.png",
            "see --path=/x.png",
            "image --pid 123",
            "window close --app Safari",
            "app list-and-quit",
            "move --coords 1,1",
            "scroll --direction down",
        ] {
            assert!(classify_computer_control(ask).is_some(), "{ask}");
        }
        for blind in ["menubar click --index 3", "type \"get\" --return", "clipboard --action get"] {
            assert_eq!(
                classify_computer_control(blind),
                Some(consequence::OPAQUE_INPUT),
                "{blind}"
            );
        }
    }

    #[test]
    fn script_classification() {
        assert_eq!(classify_script("sort file.txt | uniq"), None);
        assert_eq!(classify_script("awk -F ',' '{ print $2 }' file.csv"), None);
        assert_eq!(
            classify_script("osascript -e 'tell app \"Finder\" to get name of every window'"),
            Some(consequence::OPAQUE_INPUT)
        );
        assert_eq!(
            classify_script("tell application \"System Events\" to keystroke \"x\""),
            Some(consequence::OPAQUE_INPUT)
        );
        assert_eq!(
            classify_script("tell application \"Mail\" to send front message"),
            Some(consequence::SEND)
        );
    }

    #[test]
    fn tool_names_match_flat_and_prefixed() {
        let s = "gate-names";
        snapshot(s, vec![("e1", loc("Send", None, None, false))]);
        for name in [
            "desktop_click",
            "desktop__desktop_click",
            "ext__desktop__desktop_click",
        ] {
            let c = judge_call(s, name, Some(&json!({"element_id": "e1"})));
            assert_eq!(c.map(|c| c.class), Some(consequence::SEND), "{name}");
        }
        for name in ["computer_control", "computercontroller__computer_control"] {
            let c = judge_call(s, name, Some(&json!({"command": "press tab"})));
            assert_eq!(
                c.map(|c| c.class),
                Some(consequence::OPAQUE_INPUT),
                "{name}"
            );
        }
        assert!(judge_call(s, "shell", Some(&json!({"command": "Send"}))).is_none());
    }

    // ── mixed decisions (what the agent loop actually enforces) ─────────

    fn all_unseeded() -> HashMap<String, i64> {
        HashMap::new()
    }

    #[test_case(consequence::SEND, "Send"; "send")]
    #[test_case(consequence::DELETE, "Delete…"; "delete")]
    #[test_case(consequence::PURCHASE, "Buy Now"; "purchase")]
    #[test_case(consequence::SUBMIT, "Submit"; "submit")]
    #[test_case(consequence::SYSTEM, "Quit Safari"; "system")]
    #[tokio::test]
    async fn each_class_asks_even_in_automatic_mode(class: &str, label: &str) {
        let session = format!("gate-auto-{class}");
        snapshot(&session, vec![("e1", loc(label, None, None, false))]);
        for mode in [GooseMode::Auto, GooseMode::Approve, GooseMode::SmartApprove] {
            let (approved, asks, denied) = mixed(
                None,
                mode,
                all_unseeded(),
                &session,
                request("r1", "desktop_click", json!({"element_id": "e1"})),
            )
            .await;
            assert!(asks && !approved && !denied, "{class} {mode:?}");
        }
    }

    #[tokio::test]
    async fn benign_click_is_unprompted_in_auto_but_asks_in_approve() {
        let session = "gate-benign";
        snapshot(session, vec![("e1", loc("Bold", None, None, false))]);
        let req = || request("r1", "desktop_click", json!({"element_id": "e1"}));
        let (approved, asks, _) =
            mixed(None, GooseMode::Auto, all_unseeded(), session, req()).await;
        assert!(approved && !asks, "Auto + benign must stay frictionless");
        // Unchanged baseline: Approve mode asks for every non-read-only call.
        let (approved, asks, _) =
            mixed(None, GooseMode::Approve, all_unseeded(), session, req()).await;
        assert!(asks && !approved);
    }

    #[tokio::test]
    async fn never_allow_still_blocks_and_never_also_asks() {
        let session = "gate-never";
        snapshot(session, vec![("e1", loc("Send", None, None, false))]);
        for mode in [GooseMode::Auto, GooseMode::Approve] {
            let (approved, asks, denied) = mixed(
                Some(PermissionLevel::NeverAllow),
                mode,
                all_unseeded(),
                session,
                request("r1", "desktop_click", json!({"element_id": "e1"})),
            )
            .await;
            assert!(denied && !approved, "{mode:?}");
            assert!(
                !asks,
                "a denied call must not ALSO be queued for approval ({mode:?})"
            );
        }
    }

    #[tokio::test]
    async fn always_allow_does_not_bypass_a_consequential_click() {
        let session = "gate-always";
        snapshot(
            session,
            vec![
                ("e1", loc("Send", None, None, false)),
                ("e2", loc("Bold", None, None, false)),
            ],
        );
        let (approved, asks, _) = mixed(
            Some(PermissionLevel::AlwaysAllow),
            GooseMode::Auto,
            all_unseeded(),
            session,
            request("r1", "desktop_click", json!({"element_id": "e1"})),
        )
        .await;
        assert!(asks && !approved);
        // ...but AlwaysAllow keeps working for benign presses.
        let (approved, asks, _) = mixed(
            Some(PermissionLevel::AlwaysAllow),
            GooseMode::Auto,
            all_unseeded(),
            session,
            request("r2", "desktop_click", json!({"element_id": "e2"})),
        )
        .await;
        assert!(approved && !asks);
    }

    #[tokio::test]
    async fn owner_seeding_a_class_below_tier_two_allows_that_class_only() {
        let session = "gate-seeded";
        snapshot(
            session,
            vec![
                ("e1", loc("Submit", None, None, false)),
                ("e2", loc("Send", None, None, false)),
            ],
        );
        let tiers: HashMap<String, i64> = [(consequence::SUBMIT.to_string(), 0)].into();
        let (approved, asks, _) = mixed(
            Some(PermissionLevel::AlwaysAllow),
            GooseMode::Auto,
            tiers.clone(),
            session,
            request("r1", "desktop_click", json!({"element_id": "e1"})),
        )
        .await;
        assert!(approved && !asks, "owner allowed desktop_submit");
        let (approved, asks, _) = mixed(
            Some(PermissionLevel::AlwaysAllow),
            GooseMode::Auto,
            tiers,
            session,
            request("r2", "desktop_click", json!({"element_id": "e2"})),
        )
        .await;
        assert!(asks && !approved, "desktop_send is still unseeded");
    }

    #[tokio::test]
    async fn no_pool_fails_closed_to_ask() {
        let session = "gate-nopool";
        snapshot(session, vec![("e1", loc("Send", None, None, false))]);
        let gate = DesktopGateInspector::new(None);
        let results = gate
            .inspect(
                session,
                &[request("r1", "desktop_click", json!({"element_id": "e1"}))],
                &[],
                GooseMode::Auto,
            )
            .await
            .unwrap();
        assert!(matches!(
            results[0].action,
            InspectionAction::RequireApproval(Some(_))
        ));
    }

    #[tokio::test]
    async fn computer_control_and_scripts_route_through_the_same_gate() {
        let session = "gate-cc";
        for (tool, args) in [
            ("computer_control", json!({"command": "click --coords 5,5"})),
            (
                "computercontroller__computer_control",
                json!({"command": "hotkey --keys cmd,q"}),
            ),
            (
                "automation_script",
                json!({"language": "applescript", "script": "tell application \"System Events\" to keystroke \"a\""}),
            ),
        ] {
            let (approved, asks, _) = mixed(
                None,
                GooseMode::Auto,
                all_unseeded(),
                session,
                request("r1", tool, args),
            )
            .await;
            assert!(asks && !approved, "{tool}");
        }
        // A read never asks.
        let (approved, asks, _) = mixed(
            None,
            GooseMode::Auto,
            all_unseeded(),
            session,
            request(
                "r1",
                "computer_control",
                json!({"command": "see --app Safari"}),
            ),
        )
        .await;
        assert!(approved && !asks);
    }

    // ── execution-time backstop (batch hole) ────────────────────────────

    #[test]
    fn unjudged_consequential_target_is_refused_at_execution() {
        let s = "gate-batch";
        snapshot(s, vec![("e5", loc("Bold", None, None, false))]);
        // The inspector judged the OLD snapshot: e5 benign, no ticket.
        assert!(judge_call(s, "desktop_click", Some(&json!({"element_id": "e5"}))).is_none());
        // A fresh desktop_tree (same message) re-mints refs; e5 is now Delete.
        snapshot(s, vec![("e5", loc("Delete…", None, None, false))]);
        let t = resolve(s, "e5").unwrap();
        let err = require_judged(s, "desktop_click", "e5", &t).unwrap_err();
        assert!(err.starts_with("desktop_gate_unjudged"), "{err}");
        // Once the inspector has judged THIS generation, execution may proceed.
        assert!(judge_call(s, "desktop_click", Some(&json!({"element_id": "e5"}))).is_some());
        assert!(require_judged(s, "desktop_click", "e5", &t).is_ok());
        // A new snapshot invalidates the ticket.
        snapshot(s, vec![("e5", loc("Delete…", None, None, false))]);
        let t2 = resolve(s, "e5").unwrap();
        assert!(require_judged(s, "desktop_click", "e5", &t2).is_err());
    }

    #[test]
    fn benign_targets_never_need_a_ticket() {
        let s = "gate-benign-exec";
        snapshot(s, vec![("e1", loc("Bold", None, None, false))]);
        let t = resolve(s, "e1").unwrap();
        assert!(require_judged(s, "desktop_click", "e1", &t).is_ok());
    }

    // ── pre-event guard ─────────────────────────────────────────────────

    fn target_for(bundle: Option<&str>, window: Option<&str>) -> Target {
        let mut l = loc("Bold", None, None, false);
        l.window_title = window.map(str::to_string);
        Target {
            generation: 1,
            pid: 42,
            app_name: "TextEdit".into(),
            bundle_id: bundle.map(str::to_string),
            locator: l,
        }
    }

    fn seen(pid: i32, bundle: Option<&str>, title: Option<&str>) -> Observed {
        Observed {
            pid,
            bundle_id: bundle.map(str::to_string),
            window_title: title.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn pre_event_check_passes_only_on_an_exact_match() {
        let t = target_for(Some("com.apple.TextEdit"), Some("note.txt"));
        let p = DenyPolicy::default();
        assert!(pre_event_check(
            &t,
            Ok(seen(42, Some("com.apple.TextEdit"), Some("note.txt"))),
            &p
        )
        .is_ok());
    }

    #[test]
    fn pre_event_check_refuses_with_named_errors() {
        let t = target_for(Some("com.apple.TextEdit"), Some("note.txt"));
        let p = DenyPolicy::default();
        let wrong_app =
            pre_event_check(&t, Ok(seen(7, Some("com.apple.Terminal"), Some("zsh"))), &p)
                .unwrap_err();
        assert!(
            wrong_app.starts_with("focus_guard_refused (wrong_app)"),
            "{wrong_app}"
        );
        let wrong_window = pre_event_check(
            &t,
            Ok(seen(42, Some("com.apple.TextEdit"), Some("other.txt"))),
            &p,
        )
        .unwrap_err();
        assert!(
            wrong_window.starts_with("focus_guard_refused (wrong_window)"),
            "{wrong_window}"
        );
        // A title containing regex metacharacters is matched literally.
        let t2 = target_for(Some("com.apple.TextEdit"), Some("a.b (1)"));
        assert!(pre_event_check(
            &t2,
            Ok(seen(42, Some("com.apple.TextEdit"), Some("axb (1)"))),
            &p
        )
        .is_err());
        assert!(pre_event_check(
            &t2,
            Ok(seen(42, Some("com.apple.TextEdit"), Some("a.b (1)"))),
            &p
        )
        .is_ok());
        let none =
            pre_event_check(&t, Ok(seen(42, Some("com.apple.TextEdit"), None)), &p).unwrap_err();
        assert!(none.contains("no_focused_window"), "{none}");
    }

    #[test]
    fn probe_failure_refuses() {
        let t = target_for(Some("com.apple.TextEdit"), Some("note.txt"));
        let e = pre_event_check(&t, Err("AX timeout".into()), &DenyPolicy::default()).unwrap_err();
        assert!(e.starts_with("focus_guard_refused (unverifiable)"), "{e}");
    }

    #[test]
    fn denied_app_is_refused_before_anything_else() {
        let mut t = target_for(Some("com.1password.1password"), Some("Vaults"));
        t.app_name = "1Password".into();
        let e = pre_event_check(
            &t,
            Ok(seen(42, Some("com.1password.1password"), Some("Vaults"))),
            &DenyPolicy::default(),
        )
        .unwrap_err();
        assert!(e.starts_with("desktop_target_denied"), "{e}");
    }

    #[test]
    fn live_passwords_pane_is_refused_at_action_time() {
        let mut t = target_for(Some("com.apple.systempreferences"), Some("Wi-Fi"));
        t.app_name = "System Settings".into();
        // The window title the snapshot saw was benign, but the pane switched.
        let obs = seen(42, Some("com.apple.systempreferences"), Some("Passwords"));
        let e = pre_event_check(&t, Ok(obs), &DenyPolicy::default()).unwrap_err();
        assert!(
            e.contains("wrong_window") || e.starts_with("desktop_target_denied"),
            "{e}"
        );
        // And when the snapshot itself was of that pane, the deny wins.
        let mut t2 = target_for(Some("com.apple.systempreferences"), Some("Passwords"));
        t2.app_name = "System Settings".into();
        let obs = seen(42, Some("com.apple.systempreferences"), Some("Passwords"));
        let e = pre_event_check(&t2, Ok(obs), &DenyPolicy::default()).unwrap_err();
        assert!(e.starts_with("desktop_target_denied"), "{e}");
    }

    #[test]
    fn app_without_bundle_id_is_matched_by_pid() {
        let t = target_for(None, Some("w"));
        let p = DenyPolicy::default();
        assert!(pre_event_check(&t, Ok(seen(42, None, Some("w"))), &p).is_ok());
        assert!(pre_event_check(&t, Ok(seen(43, None, Some("w"))), &p).is_err());
    }
}
