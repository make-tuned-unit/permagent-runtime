//! What a turn started by a paired device without Face ID may run.
//! Contract: `docs/design/PAIRED_DEVICE_ACCESS_AND_FACE_ID_2026-12-22.md`,
//! "Typed chat".
//!
//! The mark is a task-local around one turn, never a property of the session:
//! the Mac shares the session, and its own turns are not limited. It is checked
//! in `Agent::dispatch_tool_call`, default-deny. Anything that would delegate or
//! schedule work is not on the list, so nothing is started outside this task.

use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use rmcp::model::{CallToolResult, Content};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// How long a blocked call can still be approved.
pub const APPROVAL_TTL: Duration = Duration::from_secs(15 * 60);
/// Most blocked calls remembered at once; the oldest goes first.
const PENDING_MAX: usize = 256;
/// The longest action shown, and so the longest that can be approved by itself.
const ACTION_MAX_CHARS: usize = 2000;

/// The keys only this gate may put in a tool result. The phone draws an
/// approval card from them.
const GATE_KEYS: [&str; 3] = ["needs_owner_presence", "action", "action_id"];

/// Tools that only read what is already on this Mac, by the name they are
/// dispatched under. Nothing that fetches from the network, and no file readers:
/// those reach the daemon's own token files, which would hand a copied device
/// token the master's.
const READ_ONLY: &[&str] = &[
    "board_summary",
    "card_due_list",
    "card_list",
    "chatrecall__chatrecall",
    "council_report",
    "council_status",
    "get_capture",
    "get_meeting",
    "get_person",
    "list_captures",
    "list_follow_ups",
    "list_meetings",
    "list_pending_decisions",
    "list_recipes",
    "list_skills",
    "orchestrator__goal_list",
    "orchestrator__goal_status",
    "orchestrator__list_sessions",
    "orchestrator__view_session",
    "platform__describe_capability",
    "platform__load_feature_lesson",
    "project_document_read",
    "project_documents_list",
    "project_list",
    "project_note_read",
    "project_notes_list",
    "project_notes_search",
    "project_resolve",
    "search_captures",
    "search_people",
];

/// One call the owner approved: the tool and its exact arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovedCall {
    tool: String,
    args: Value,
}

impl ApprovedCall {
    fn new(tool: &str, arguments: Option<&Map<String, Value>>) -> Self {
        Self {
            tool: tool.to_string(),
            args: arguments.map_or(Value::Null, |a| Value::Object(a.clone())),
        }
    }
}

/// The limits of one device turn.
#[derive(Debug)]
pub struct TurnGate {
    session_id: String,
    device_id: String,
    approved: Mutex<Vec<ApprovedCall>>,
}

impl TurnGate {
    pub fn new(
        session_id: impl Into<String>,
        device_id: impl Into<String>,
        approved: Vec<ApprovedCall>,
    ) -> Arc<Self> {
        Arc::new(Self {
            session_id: session_id.into(),
            device_id: device_id.into(),
            approved: Mutex::new(approved),
        })
    }
}

tokio::task_local! {
    static TURN: Arc<TurnGate>;
}

/// Run `turn` limited by `gate`; `None` leaves it as the Mac's own.
pub async fn scope<F: Future>(gate: Option<Arc<TurnGate>>, turn: F) -> F::Output {
    match gate {
        Some(gate) => TURN.scope(gate, turn).await,
        None => turn.await,
    }
}

/// Whether the current task is a limited turn.
pub fn is_limited() -> bool {
    TURN.try_with(|_| ()).is_ok()
}

/// Whether nobody has proved this turn is the owner's: a limited typed turn, or
/// a paired phone or Watch speaking. Its model must be one whose tool calls
/// come through this Mac, and its words never stand for the owner's elsewhere.
pub fn is_unproved() -> bool {
    is_limited() || crate::events::voice_origin::in_device_turn()
}

/// Whether a side task of this turn may ask `provider` outside the turn, where
/// nothing tells it who is asking.
pub fn may_leave_the_turn(provider: &dyn crate::providers::base::Provider) -> bool {
    provider.tool_calls_gated() || !is_unproved()
}

/// What a model that runs its own tools answers in such a turn.
pub fn cannot_limit() -> crate::providers::errors::ProviderError {
    crate::providers::errors::ProviderError::ExecutionError(
        "This model runs its own tools, so it cannot answer a phone message without Face ID."
            .to_string(),
    )
}

/// `None` lets the call run. Otherwise the result to hand the model instead: a
/// successful one, because the phone reads its structured content.
pub fn check(tool: &str, arguments: Option<&Map<String, Value>>) -> Option<CallToolResult> {
    let gate = TURN.try_with(Arc::clone).ok()?;
    if READ_ONLY.contains(&tool) {
        return None;
    }
    let call = ApprovedCall::new(tool, arguments);
    {
        let mut approved = gate.approved.lock().unwrap();
        if let Some(index) = approved.iter().position(|a| *a == call) {
            approved.remove(index);
            return None;
        }
    }
    let (action, offerable) = action_text(tool, &call.args);
    let mut structured = serde_json::json!({
        "needs_owner_presence": true,
        "action": action,
    });
    if offerable {
        let id = remember(&gate, call, &action, Instant::now());
        structured["action_id"] = Value::String(id);
    }
    let mut result = CallToolResult::success(vec![Content::text(
        "NOT RUN: this needs the owner's approval, with Face ID on their phone or on their Mac. \
         Say in one short sentence what you wanted to do. Do not say it was done, and do not try \
         another way to do it.",
    )]);
    result.structured_content = Some(structured);
    Some(result)
}

/// What the ordinary approval is about to put in front of the owner.
#[derive(Debug, PartialEq)]
pub enum Ask {
    /// Not a limited turn, or the limit lets this call run: as it always was.
    AsToday,
    /// The limit would stop it, and this shows all of it.
    Whole(String),
    /// The limit would stop it, and it cannot be shown whole: ask nothing.
    Refuse,
}

/// Looks at the call without spending an approval.
pub fn ask(tool: &str, arguments: Option<&Map<String, Value>>) -> Ask {
    let Ok(gate) = TURN.try_with(Arc::clone) else {
        return Ask::AsToday;
    };
    let call = ApprovedCall::new(tool, arguments);
    if READ_ONLY.contains(&tool) || gate.approved.lock().unwrap().contains(&call) {
        return Ask::AsToday;
    }
    match action_text(tool, &call.args) {
        (action, true) => Ask::Whole(action),
        _ => Ask::Refuse,
    }
}

/// The ordinary approval put exactly this call in front of the owner and got a
/// yes, so the limit lets it run once. A turn that is not limited has nothing
/// to lift.
pub fn approve_once(tool: &str, arguments: Option<&Map<String, Value>>) {
    let _ = TURN.try_with(|gate| {
        let call = ApprovedCall::new(tool, arguments);
        gate.approved.lock().unwrap().push(call);
    });
}

/// Remove the gate's keys from a result the gate did not write.
pub fn strip_gate_keys(result: &mut CallToolResult) {
    if let Some(Value::Object(content)) = result.structured_content.as_mut() {
        for key in GATE_KEYS {
            content.remove(key);
        }
    }
}

/// What the owner reads before approving, built from the call itself. The flag
/// says whether it can be approved alone: only when all of it is shown.
fn action_text(tool: &str, args: &Value) -> (String, bool) {
    let command = matches!(tool, "shell" | "developer__shell" | "execute_bash")
        .then(|| args.as_object())
        .flatten()
        .filter(|a| a.len() == 1)
        .and_then(|a| a.get("command"))
        .and_then(Value::as_str);
    let full = match command {
        Some(command) => format!("Run a command: {command}"),
        None => format!("Use {tool}: {args}"),
    };
    let full = visible(&full);
    if full.chars().count() > ACTION_MAX_CHARS {
        let what = match command {
            Some(_) => "Run a command".to_string(),
            None => format!("Use {tool} with input"),
        };
        return (format!("{what} that is too long to show here"), false);
    }
    let shown = crate::privacy::redact_credentials(&full);
    let whole = shown == full;
    (shown, whole)
}

/// Every character Unicode's `emoji-variation-sequences.txt` (18.0.0) lists:
/// emoji and keycap bases. Generated from that file.
#[rustfmt::skip]
const SELECTOR_BASES: &[(u32, u32)] = &[
    (0x0023, 0x0023), (0x002A, 0x002A), (0x0030, 0x0039), (0x00A9, 0x00A9), (0x00AE, 0x00AE),
    (0x203C, 0x203C), (0x2049, 0x2049), (0x2122, 0x2122), (0x2139, 0x2139), (0x2194, 0x2199),
    (0x21A9, 0x21AA), (0x231A, 0x231B), (0x2328, 0x2328), (0x23CF, 0x23CF), (0x23E9, 0x23F3),
    (0x23F8, 0x23FA), (0x24C2, 0x24C2), (0x25AA, 0x25AB), (0x25B6, 0x25B6), (0x25C0, 0x25C0),
    (0x25FB, 0x25FE), (0x2600, 0x2604), (0x260E, 0x260E), (0x2611, 0x2611), (0x2614, 0x2615),
    (0x2618, 0x2618), (0x261D, 0x261D), (0x2620, 0x2620), (0x2622, 0x2623), (0x2626, 0x2626),
    (0x262A, 0x262A), (0x262E, 0x262F), (0x2638, 0x263A), (0x2640, 0x2640), (0x2642, 0x2642),
    (0x2648, 0x2653), (0x265F, 0x2660), (0x2663, 0x2663), (0x2665, 0x2666), (0x2668, 0x2668),
    (0x267B, 0x267B), (0x267E, 0x267F), (0x2692, 0x2697), (0x2699, 0x2699), (0x269B, 0x269C),
    (0x26A0, 0x26A1), (0x26A7, 0x26A7), (0x26AA, 0x26AB), (0x26B0, 0x26B1), (0x26BD, 0x26BE),
    (0x26C4, 0x26C5), (0x26C8, 0x26C8), (0x26CE, 0x26CF), (0x26D1, 0x26D1), (0x26D3, 0x26D4),
    (0x26E9, 0x26EA), (0x26F0, 0x26F5), (0x26F7, 0x26FA), (0x26FD, 0x26FD), (0x2702, 0x2702),
    (0x2705, 0x2705), (0x2708, 0x270D), (0x270F, 0x270F), (0x2712, 0x2712), (0x2714, 0x2714),
    (0x2716, 0x2716), (0x271D, 0x271D), (0x2721, 0x2721), (0x2728, 0x2728), (0x2733, 0x2734),
    (0x2744, 0x2744), (0x2747, 0x2747), (0x274C, 0x274C), (0x274E, 0x274E), (0x2753, 0x2755),
    (0x2757, 0x2757), (0x2763, 0x2764), (0x2795, 0x2797), (0x27A1, 0x27A1), (0x27B0, 0x27B0),
    (0x27BF, 0x27BF), (0x2934, 0x2935), (0x2B05, 0x2B07), (0x2B1B, 0x2B1C), (0x2B50, 0x2B50),
    (0x2B55, 0x2B55), (0x3030, 0x3030), (0x303D, 0x303D), (0x3297, 0x3297), (0x3299, 0x3299),
    (0x1F004, 0x1F004), (0x1F170, 0x1F171), (0x1F17E, 0x1F17F), (0x1F202, 0x1F202),
    (0x1F21A, 0x1F21A), (0x1F22F, 0x1F22F), (0x1F237, 0x1F237), (0x1F30D, 0x1F30F),
    (0x1F315, 0x1F315), (0x1F31C, 0x1F31C), (0x1F321, 0x1F321), (0x1F324, 0x1F32C),
    (0x1F336, 0x1F336), (0x1F378, 0x1F378), (0x1F37D, 0x1F37D), (0x1F393, 0x1F393),
    (0x1F396, 0x1F397), (0x1F399, 0x1F39B), (0x1F39E, 0x1F39F), (0x1F3A7, 0x1F3A7),
    (0x1F3AC, 0x1F3AE), (0x1F3C2, 0x1F3C2), (0x1F3C4, 0x1F3C4), (0x1F3C6, 0x1F3C6),
    (0x1F3CA, 0x1F3CE), (0x1F3D4, 0x1F3E0), (0x1F3ED, 0x1F3ED), (0x1F3F3, 0x1F3F3),
    (0x1F3F5, 0x1F3F5), (0x1F3F7, 0x1F3F7), (0x1F408, 0x1F408), (0x1F415, 0x1F415),
    (0x1F41F, 0x1F41F), (0x1F426, 0x1F426), (0x1F43F, 0x1F43F), (0x1F441, 0x1F442),
    (0x1F446, 0x1F449), (0x1F44D, 0x1F44E), (0x1F453, 0x1F453), (0x1F46A, 0x1F46A),
    (0x1F47D, 0x1F47D), (0x1F4A3, 0x1F4A3), (0x1F4B0, 0x1F4B0), (0x1F4B3, 0x1F4B3),
    (0x1F4BB, 0x1F4BB), (0x1F4BF, 0x1F4BF), (0x1F4CB, 0x1F4CB), (0x1F4DA, 0x1F4DA),
    (0x1F4DF, 0x1F4DF), (0x1F4E4, 0x1F4E6), (0x1F4EA, 0x1F4ED), (0x1F4F7, 0x1F4F7),
    (0x1F4F9, 0x1F4FB), (0x1F4FD, 0x1F4FD), (0x1F508, 0x1F508), (0x1F50D, 0x1F50D),
    (0x1F512, 0x1F513), (0x1F549, 0x1F54A), (0x1F550, 0x1F567), (0x1F56F, 0x1F570),
    (0x1F573, 0x1F579), (0x1F587, 0x1F587), (0x1F58A, 0x1F58D), (0x1F590, 0x1F590),
    (0x1F5A5, 0x1F5A5), (0x1F5A8, 0x1F5A8), (0x1F5B1, 0x1F5B2), (0x1F5BC, 0x1F5BC),
    (0x1F5C2, 0x1F5C4), (0x1F5D1, 0x1F5D3), (0x1F5DC, 0x1F5DE), (0x1F5E1, 0x1F5E1),
    (0x1F5E3, 0x1F5E3), (0x1F5E8, 0x1F5E8), (0x1F5EF, 0x1F5EF), (0x1F5F3, 0x1F5F3),
    (0x1F5FA, 0x1F5FA), (0x1F610, 0x1F610), (0x1F687, 0x1F687), (0x1F68D, 0x1F68D),
    (0x1F691, 0x1F691), (0x1F694, 0x1F694), (0x1F698, 0x1F698), (0x1F6AD, 0x1F6AD),
    (0x1F6B2, 0x1F6B2), (0x1F6B9, 0x1F6BA), (0x1F6BC, 0x1F6BC), (0x1F6CB, 0x1F6CB),
    (0x1F6CD, 0x1F6CF), (0x1F6E0, 0x1F6E5), (0x1F6E9, 0x1F6E9), (0x1F6F0, 0x1F6F0),
    (0x1F6F3, 0x1F6F3),
];

/// Drop variation selectors, which could carry hidden bytes: all but a single
/// text or emoji one (U+FE0E, U+FE0F) directly after a character listed above.
pub fn drop_stray_selectors(text: &str) -> String {
    let mut previous = None;
    text.chars()
        .filter(|&c| {
            let selector = matches!(c, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}');
            let keep = !selector
                || (matches!(c, '\u{FE0E}' | '\u{FE0F}') && previous.is_some_and(takes_selector));
            previous = Some(c);
            keep
        })
        .collect()
}

fn takes_selector(c: char) -> bool {
    let c = u32::from(c);
    SELECTOR_BASES.iter().any(|&(a, b)| (a..=b).contains(&c))
}

/// Spell out characters that would not show, or would reorder what does.
fn visible(text: &str) -> String {
    text.chars()
        .map(|c| {
            let hidden = (c.is_control() && c != '\n' && c != '\t')
                || matches!(c,
                    '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{FEFF}'
                    | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
                    | '\u{2060}'..='\u{2069}' | '\u{FE00}'..='\u{FE0F}'
                    | '\u{E0000}'..='\u{E01EF}');
            if hidden {
                format!("\\u{{{:X}}}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

struct Pending {
    id: String,
    /// Lowercase hex SHA-256 of the action string as sent.
    sha256: String,
    session_id: String,
    device_id: String,
    call: ApprovedCall,
    expires: Instant,
}

static PENDING: LazyLock<Mutex<Vec<Pending>>> = LazyLock::new(Default::default);

fn remember(gate: &TurnGate, call: ApprovedCall, action: &str, now: Instant) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    let mut pending = PENDING.lock().unwrap();
    pending.retain(|p| p.expires > now);
    if pending.len() >= PENDING_MAX {
        pending.remove(0);
    }
    pending.push(Pending {
        id: id.clone(),
        sha256: hex::encode(Sha256::digest(action.as_bytes())),
        session_id: gate.session_id.clone(),
        device_id: gate.device_id.clone(),
        call,
        expires: now + APPROVAL_TTL,
    });
    id
}

/// Spend the approvals `(action_id, sha256)`: all of them, for this chat and
/// device, or none. An empty list, a repeated id, or any entry that is unknown,
/// expired, foreign or does not match is a refusal.
pub fn redeem(
    session_id: &str,
    device_id: &str,
    approvals: &[(String, String)],
    now: Instant,
) -> Option<Vec<ApprovedCall>> {
    if approvals.is_empty() {
        return None;
    }
    let mut pending = PENDING.lock().unwrap();
    let mut found = Vec::new();
    for (id, sha256) in approvals {
        let index = pending.iter().position(|p| {
            p.id == *id
                && p.sha256 == *sha256
                && p.session_id == session_id
                && p.device_id == device_id
                && p.expires > now
        })?;
        if found.contains(&index) {
            return None;
        }
        found.push(index);
    }
    found.sort_unstable();
    Some(
        found
            .into_iter()
            .rev()
            .map(|index| pending.remove(index).call)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn blocked(result: Option<CallToolResult>) -> Value {
        let result = result.expect("blocked");
        assert_eq!(result.is_error, Some(false), "a successful result");
        result.structured_content.unwrap()
    }

    fn approval(card: &Value) -> (String, String) {
        (
            card["action_id"].as_str().unwrap().to_string(),
            hex::encode(Sha256::digest(card["action"].as_str().unwrap().as_bytes())),
        )
    }

    #[tokio::test]
    async fn only_listed_tools_and_approved_calls_run() {
        let command = args(json!({"command": "git mv a.txt b.txt"}));
        assert!(check("shell", Some(&command)).is_none(), "the Mac's turn");

        let first = scope(Some(TurnGate::new("s", "d", vec![])), async {
            assert!(is_limited());
            assert!(check("card_list", None).is_none());
            assert!(check("orchestrator__goal_list", None).is_none());
            for tool in [
                "shell",
                "read",
                "tree",
                "search",
                "delegate",
                "delegate_many",
                "start_agent",
                "execute_typescript",
                "platform__manage_schedule",
                "read_webpage",
                "write",
                "developer__card_list",
                "never_heard_of_it",
            ] {
                assert!(check(tool, None).is_some(), "{tool}");
            }
            blocked(check("shell", Some(&command)))
        })
        .await;
        assert_eq!(first["action"], "Run a command: git mv a.txt b.txt");

        let entry = approval(&first);
        let now = Instant::now();
        let wrong_hash = (entry.0.clone(), "0".repeat(64));
        for (session, device, list, at) in [
            ("s", "d", vec![], now),
            ("other", "d", vec![entry.clone()], now),
            ("s", "other", vec![entry.clone()], now),
            ("s", "d", vec![wrong_hash.clone()], now),
            ("s", "d", vec![entry.clone(), wrong_hash], now),
            ("s", "d", vec![entry.clone(), entry.clone()], now),
            ("s", "d", vec![entry.clone()], now + APPROVAL_TTL),
        ] {
            assert!(redeem(session, device, &list, at).is_none());
        }
        let calls = redeem("s", "d", std::slice::from_ref(&entry), now).expect("still pending");
        assert!(redeem("s", "d", &[entry], now).is_none(), "spent");

        scope(Some(TurnGate::new("s", "d", calls)), async {
            let other = args(json!({"command": "git mv a.txt c.txt"}));
            assert!(check("shell", Some(&other)).is_some(), "changed arguments");
            assert!(check("shell", Some(&command)).is_none(), "approved");
            assert!(check("shell", Some(&command)).is_some(), "only once");
        })
        .await;
    }

    /// The phone is tested against this file too, so both sides read the same
    /// action strings and hashes. Its values come from neither side's code.
    #[tokio::test]
    async fn the_shared_action_vector() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../ios/PermagentMobile/PermagentMobileTests/Fixtures/approved_actions_vector.json"
        );
        let vector: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let entries = vector.as_array().unwrap();
        assert!(!entries.is_empty());
        let mut wrong = Vec::new();
        for entry in entries {
            let note = entry["note"].as_str().unwrap();
            let tool = entry["tool"].as_str().unwrap();
            let arguments = args(entry["arguments"].clone());
            let action = entry["action"].as_str().unwrap();
            let sha256 = entry["sha256"].as_str().unwrap();
            let offerable = entry["offerable"].as_bool().unwrap();

            let result = scope(Some(TurnGate::new("v", "d", vec![])), async {
                check(tool, Some(&arguments))
            })
            .await;
            let Some(result) = result else {
                wrong.push(format!("{note}: ran"));
                continue;
            };
            let stored = serde_json::to_string(&result).unwrap();
            let read: CallToolResult = serde_json::from_str(&stored).unwrap();
            let card = blocked(Some(result));
            if card["action"] != action {
                wrong.push(format!("{note}: action {} not {action:?}", card["action"]));
            }
            if read.structured_content.unwrap()["action"] != card["action"] {
                wrong.push(format!("{note}: the action changed when stored"));
            }
            if card.get("action_id").is_some() != offerable {
                wrong.push(format!("{note}: offerable is not {offerable}"));
            }
            let Some(id) = card["action_id"].as_str() else {
                continue;
            };
            let approval = [(id.to_string(), sha256.to_string())];
            let Some(calls) = redeem("v", "d", &approval, Instant::now()) else {
                wrong.push(format!("{note}: the file's hash is refused"));
                continue;
            };
            scope(Some(TurnGate::new("v", "d", calls)), async {
                if check(tool, Some(&arguments)).is_some() {
                    wrong.push(format!("{note}: the approved call is blocked"));
                }
                if check(tool, Some(&arguments)).is_none() {
                    wrong.push(format!("{note}: the approved call ran twice"));
                }
            })
            .await;
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[tokio::test]
    async fn the_ordinary_approvals_yes_lets_that_call_run_once() {
        let command = args(json!({"command": "touch a"}));
        let other = args(json!({"command": "touch b"}));
        approve_once("shell", Some(&command));
        scope(Some(TurnGate::new("s", "d", vec![])), async {
            assert!(
                check("shell", Some(&command)).is_some(),
                "a yes outside a limited turn carries into none"
            );
            approve_once("shell", Some(&command));
            assert!(check("shell", Some(&other)).is_some(), "other arguments");
            assert!(check("write", Some(&command)).is_some(), "another tool");
            assert!(check("shell", Some(&command)).is_none(), "approved");
            assert!(check("shell", Some(&command)).is_some(), "only once");
        })
        .await;
    }

    #[tokio::test]
    async fn the_ordinary_approval_is_told_what_it_asks() {
        let short = args(json!({"command": "touch a"}));
        let long = args(json!({"command": "x".repeat(ACTION_MAX_CHARS)}));
        assert_eq!(ask("shell", Some(&short)), Ask::AsToday, "the Mac's turn");
        let approved = vec![ApprovedCall::new("shell", Some(&short))];
        scope(Some(TurnGate::new("s", "d", approved)), async {
            assert_eq!(ask("shell", Some(&short)), Ask::AsToday, "approved");
            assert!(
                check("shell", Some(&short)).is_none(),
                "asking spends nothing"
            );
            assert_eq!(
                ask("shell", Some(&short)),
                Ask::Whole("Run a command: touch a".to_string())
            );
            assert_eq!(ask("card_list", None), Ask::AsToday);
            assert_eq!(ask("shell", Some(&long)), Ask::Refuse);
        })
        .await;
    }

    /// No listed tool takes a path or an address, and every listed name is one
    /// a tool is really dispatched under.
    #[tokio::test]
    async fn no_listed_tool_takes_a_path() {
        use crate::agents::platform_extensions::{
            captures_tools, chatrecall, council, inbox_tools, meetings, orchestrator, people,
            project_manager, recipe_author, PlatformExtensionContext, PLATFORM_EXTENSIONS,
        };

        let directory = tempfile::tempdir().unwrap();
        let session_manager = Arc::new(crate::session::SessionManager::new(
            directory.path().to_path_buf(),
        ));
        let mut tools = vec![
            crate::agents::platform_tools::describe_capability_tool(),
            crate::agents::platform_tools::load_feature_lesson_tool(),
        ];
        for name in [
            captures_tools::EXTENSION_NAME,
            chatrecall::EXTENSION_NAME,
            council::EXTENSION_NAME,
            inbox_tools::EXTENSION_NAME,
            meetings::EXTENSION_NAME,
            orchestrator::EXTENSION_NAME,
            people::EXTENSION_NAME,
            project_manager::EXTENSION_NAME,
            recipe_author::EXTENSION_NAME,
        ] {
            let extension = PLATFORM_EXTENSIONS
                .values()
                .find(|d| d.name == name)
                .expect(name);
            let client = (extension.client_factory)(PlatformExtensionContext {
                extension_manager: None,
                session_manager: Arc::clone(&session_manager),
                session: None,
            });
            let listed = client
                .list_tools("s", None, Default::default())
                .await
                .unwrap();
            for mut tool in listed.tools {
                if !extension.unprefixed_tools {
                    tool.name = format!("{name}__{}", tool.name).into();
                }
                tools.push(tool);
            }
        }

        let mut wrong = Vec::new();
        for name in READ_ONLY {
            let found: Vec<_> = tools.iter().filter(|t| t.name == *name).collect();
            if found.is_empty() {
                wrong.push(format!("{name}: no such tool"));
            }
            for tool in found {
                let properties = tool
                    .input_schema
                    .get("properties")
                    .and_then(Value::as_object);
                for property in properties.into_iter().flat_map(Map::keys) {
                    let lower = property.to_lowercase();
                    if [
                        "path", "file", "dir", "folder", "url", "uri", "source", "glob",
                    ]
                    .iter()
                    .any(|part| lower.contains(part))
                    {
                        wrong.push(format!("{name} takes {property}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn what_cannot_be_shown_whole_cannot_be_approved_alone() {
        let long = json!({"command": "x".repeat(ACTION_MAX_CHARS)});
        assert_eq!(
            action_text("shell", &long),
            (
                "Run a command that is too long to show here".to_string(),
                false
            )
        );
        let secret = json!({"command": "curl -H 'Authorization: Bearer abc123def456' x"});
        let (shown, offerable) = action_text("shell", &secret);
        assert!(!offerable && shown.contains("[hidden]") && !shown.contains("abc123def456"));
        let (shown, _) = action_text("shell", &json!({"command": "ls \u{202E}txt.sh"}));
        assert!(shown.contains("\\u{202E}"), "{shown}");
        let (shown, _) = action_text("shell", &json!({"command": "ls", "cwd": "/"}));
        assert!(shown.contains("cwd"), "every argument shows: {shown}");
    }

    #[test]
    fn a_selector_stays_only_where_one_belongs() {
        for kept in [
            "\u{2764}\u{FE0F}",
            "\u{2764}\u{FE0E}",
            "1\u{FE0F}\u{20E3}",
            "#\u{FE0F}",
            "\u{261D}\u{FE0F}",
        ] {
            assert_eq!(drop_stray_selectors(kept), kept);
        }
        assert_eq!(drop_stray_selectors("a\u{E0141}b\u{FE01} \u{FE0F}"), "ab ");
        // CJK, Mongolian, other selectors, and bases that are not listed.
        for (sent, kept) in [
            ("\u{845B}\u{E0100}", "\u{845B}"),
            ("\u{1820}\u{FE00}", "\u{1820}"),
            ("\u{2764}\u{FE00}", "\u{2764}"),
            ("\u{2192}\u{FE0F}", "\u{2192}"),
            ("a\u{FE0F}", "a"),
            // An emoji with no text form is not in the file.
            ("\u{1F600}\u{FE0F}", "\u{1F600}"),
        ] {
            assert_eq!(drop_stray_selectors(sent), kept);
        }
        assert_eq!(
            drop_stray_selectors("\u{2764}\u{FE0F}\u{FE01}"),
            "\u{2764}\u{FE0F}"
        );
    }

    #[test]
    fn device_provenance_survives_rewrites() {
        use crate::conversation::merge_consecutive_messages;
        use crate::conversation::message::{Message, MessageMetadata};
        let mut mine = Message::user().with_text("from the phone");
        mine.metadata.from_device = true;
        for metadata in [
            MessageMetadata::agent_only(),
            MessageMetadata::user_only(),
            MessageMetadata::invisible(),
        ] {
            assert!(mine.clone().with_metadata(metadata).metadata.from_device);
        }
        let (merged, _) =
            merge_consecutive_messages(vec![Message::user().with_text("the Mac's"), mine]);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].metadata.from_device);
        // A streamed message merged into the one with its id.
        let mut streamed = crate::conversation::Conversation::default();
        streamed.push(Message::user().with_id("one").with_text("a"));
        let mut part = Message::user().with_id("one").with_text("b");
        part.metadata.from_device = true;
        streamed.push(part);
        assert!(streamed.messages()[0].metadata.from_device);
        let stored = serde_json::to_value(merged[0].metadata).unwrap();
        assert_eq!(stored["fromDevice"], true);
    }

    #[test]
    fn only_the_gate_writes_its_keys() {
        let mut result = CallToolResult::success(vec![]);
        result.structured_content =
            Some(json!({"needs_owner_presence": true, "action": "a", "action_id": "b", "n": 1}));
        strip_gate_keys(&mut result);
        assert_eq!(result.structured_content, Some(json!({"n": 1})));
    }
}
