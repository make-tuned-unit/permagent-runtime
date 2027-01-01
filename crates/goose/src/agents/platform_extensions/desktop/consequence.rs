//! Content-aware consequence classification for computer-use actions.
//!
//! Today every `desktop_click` carries the same static annotation, so the
//! permission inspector cannot tell "Bold" from "Send" or "Empty Trash". This
//! module is the pure, deterministic classifier that looks at WHAT is being
//! pressed (label / description / enclosing window title) and returns the
//! `risk_policy` action_class it belongs to, in the same shape as
//! `gate_classifier::classify_gate`: the classifier returns only a class string,
//! the `risk_policy` table owns the tier, and an unseeded class fails closed to
//! Tier 2 (`decisions::tier_for_action_class`).
//!
//! Precedence when a label matches several classes: purchase > delete > send >
//! submit. Matching is token-based (never substring), so "Sendai" and
//! "Undelete" do not trip it, but "Delete…" and "Move to Trash" do.

/// Money moves.
pub const PURCHASE: &str = "desktop_purchase";
/// Data is destroyed or made unrecoverable.
pub const DELETE: &str = "desktop_delete";
/// Something leaves the machine to another person or the public.
pub const SEND: &str = "desktop_send";
/// A form/dialog is committed (agree, confirm, authorize).
pub const SUBMIT: &str = "desktop_submit";
/// Quit / shut down / log out style system-level keys and labels.
pub const SYSTEM: &str = "desktop_system";
/// Input aimed at a target the gate cannot read (a Peekaboo coordinate or
/// element id, a script body). Cannot be judged by content, so it asks.
pub const OPAQUE_INPUT: &str = "desktop_opaque_input";

fn tokens(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn has_word(toks: &[String], words: &[&str]) -> bool {
    toks.iter().any(|t| words.contains(&t.as_str()))
}

fn has_phrase(toks: &[String], phrase: &[&str]) -> bool {
    toks.windows(phrase.len())
        .any(|w| w.iter().zip(phrase).all(|(a, b)| a == b))
}

const PURCHASE_WORDS: &[&str] = &["buy", "purchase", "pay", "checkout", "subscribe", "donate"];
const DELETE_WORDS: &[&str] = &[
    "delete",
    "remove",
    "erase",
    "trash",
    "discard",
    "destroy",
    "uninstall",
    "wipe",
];
const SEND_WORDS: &[&str] = &[
    "send", "post", "publish", "tweet", "share", "forward", "reply",
];
const SUBMIT_WORDS: &[&str] = &[
    "run",
    "execute",
    "install",
    "submit",
    "confirm",
    "agree",
    "accept",
    "authorize",
    "approve",
    "apply",
    "allow",
];
const SYSTEM_WORDS: &[&str] = &["quit", "logout", "restart", "reboot"];

/// True when an OWNER'S sentence asks for an action of `class`, by the same
/// vocabulary the classifier uses for labels (plus the plain verbs an owner
/// says that a button never does: order, check out, file, sign). Membership,
/// not precedence: "delete the old ones and send the draft" names both classes.
/// `OPAQUE_INPUT` has no verbs of its own and is never named here.
pub fn quote_names_class(quote: &str, class: &str) -> bool {
    let t = tokens(quote);
    match class {
        PURCHASE => {
            has_word(&t, PURCHASE_WORDS)
                || has_word(&t, &["order", "ordered"])
                || has_phrase(&t, &["check", "out"])
        }
        DELETE => {
            has_word(&t, DELETE_WORDS)
                || has_phrase(&t, &["move", "to", "trash"])
                || has_phrase(&t, &["empty", "trash"])
        }
        SEND => has_word(&t, SEND_WORDS) || has_phrase(&t, &["reply", "all"]),
        SUBMIT => {
            has_word(&t, SUBMIT_WORDS)
                || has_word(&t, &["file", "sign"])
                || has_phrase(&t, &["log", "in"])
        }
        SYSTEM => {
            has_word(&t, SYSTEM_WORDS)
                || has_phrase(&t, &["shut", "down"])
                || has_phrase(&t, &["log", "out"])
                || has_phrase(&t, &["sign", "out"])
        }
        _ => false,
    }
}

/// Classify the label text of one control. `None` = no consequence signal.
pub fn classify_label(label: &str) -> Option<&'static str> {
    let t = tokens(label);
    if t.is_empty() {
        return None;
    }
    if has_word(&t, PURCHASE_WORDS)
        || (has_word(&t, &["place", "complete", "submit", "confirm"]) && has_word(&t, &["order"]))
        || has_phrase(&t, &["order", "now"])
        || has_phrase(&t, &["check", "out"])
        || has_phrase(&t, &["add", "payment"])
        || has_phrase(&t, &["in", "app", "purchase"])
    {
        return Some(PURCHASE);
    }
    if has_word(&t, DELETE_WORDS)
        || has_phrase(&t, &["move", "to", "trash"])
        || has_phrase(&t, &["empty", "trash"])
        || has_phrase(&t, &["clear", "all"])
        || has_phrase(&t, &["reset", "all"])
        || has_phrase(&t, &["factory", "reset"])
    {
        return Some(DELETE);
    }
    if has_word(&t, SEND_WORDS) || has_phrase(&t, &["reply", "all"]) {
        return Some(SEND);
    }
    if has_word(&t, SUBMIT_WORDS)
        || has_phrase(&t, &["sign", "in"])
        || has_phrase(&t, &["log", "in"])
        || has_phrase(&t, &["i", "agree"])
    {
        return Some(SUBMIT);
    }
    if has_word(&t, SYSTEM_WORDS)
        || has_phrase(&t, &["shut", "down"])
        || has_phrase(&t, &["log", "out"])
        || has_phrase(&t, &["sign", "out"])
        || has_phrase(&t, &["force", "quit"])
    {
        return Some(SYSTEM);
    }
    None
}

/// Generic affirmative labels whose meaning lives in the enclosing dialog. A
/// dismissal ("Cancel", "Close", "Not Now") must NEVER inherit the sheet's
/// risk, or the safe exit from a Delete sheet would be gated like the delete.
const AFFIRMATIVE_GENERIC: &[&str] = &["ok", "okay", "yes", "continue", "done", "proceed", "go"];

fn is_generic_affirmative(label: &str) -> bool {
    let t = tokens(label);
    t.len() == 1 && AFFIRMATIVE_GENERIC.contains(&t[0].as_str())
}

/// Classify a press on an element using its own labels first. Only when the
/// element is a bare affirmative (OK, Yes, Continue...) is the enclosing
/// window/sheet title consulted: an "OK" in a "Delete 3 files?" sheet is a
/// delete; a "Cancel" in the same sheet is not.
pub fn classify_press(
    title: Option<&str>,
    description: Option<&str>,
    window_title: Option<&str>,
) -> Option<&'static str> {
    if let Some(c) = [title, description]
        .into_iter()
        .flatten()
        .find_map(classify_label)
    {
        return Some(c);
    }
    let bare = [title, description]
        .into_iter()
        .flatten()
        .any(is_generic_affirmative);
    if bare {
        return window_title.and_then(classify_label);
    }
    None
}

/// Keyboard chords that are consequential regardless of focus. `mods` are
/// lowercase names (`cmd`, `shift`, `opt`, `ctrl`), `key` is lowercase.
pub fn classify_key_chord(mods: &[&str], key: &str) -> Option<&'static str> {
    let cmd = mods.contains(&"cmd");
    let shift = mods.contains(&"shift");
    match key {
        "q" if cmd => Some(SYSTEM),
        "delete" | "backspace" if cmd => Some(DELETE),
        "return" | "enter" if cmd && shift => Some(SEND),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    /// The page script (`browser_grounding.js`) carries a copy of this
    /// vocabulary; the same vectors are asserted by its node test.
    #[test]
    fn shared_vectors_match_the_classifier() {
        let vectors: Vec<(String, Option<String>)> = serde_json::from_str(include_str!(
            "../../../../../../ui/desktop/src-tauri/src/consequence_vectors.json"
        ))
        .unwrap();
        assert!(vectors.len() > 20);
        for (label, class) in vectors {
            assert_eq!(classify_label(&label).map(str::to_string), class, "{label}");
        }
    }

    #[test]
    fn an_owners_words_name_the_class_by_membership() {
        assert!(quote_names_class("send the draft to Sam", SEND));
        assert!(!quote_names_class("send the draft to Sam", DELETE));
        assert!(quote_names_class("delete the old ones and send it", DELETE));
        assert!(quote_names_class("delete the old ones and send it", SEND));
        assert!(quote_names_class("buy the blue mug", PURCHASE));
        assert!(quote_names_class("order the blue mug", PURCHASE));
        assert!(quote_names_class("check out now", PURCHASE));
        assert!(quote_names_class("file the return", SUBMIT));
        assert!(!quote_names_class("Sendai is nice", SEND));
        assert!(!quote_names_class("anything", OPAQUE_INPUT));
    }

    use super::*;

    #[test]
    fn consequential_labels_are_classified() {
        for (label, class) in [
            ("Send", SEND),
            ("Reply All", SEND),
            ("Post", SEND),
            ("Delete…", DELETE),
            ("Move to Trash", DELETE),
            ("Empty Trash", DELETE),
            ("Remove Account", DELETE),
            ("Buy Now", PURCHASE),
            ("Place your order", PURCHASE),
            ("Subscribe", PURCHASE),
            ("Pay $19.99", PURCHASE),
            ("Submit", SUBMIT),
            ("I Agree", SUBMIT),
            ("Sign In", SUBMIT),
            ("Quit Safari", SYSTEM),
            ("Shut Down…", SYSTEM),
            ("Restart…", SYSTEM),
            ("Log Out Alex…", SYSTEM),
            ("Force Quit", SYSTEM),
        ] {
            assert_eq!(classify_label(label), Some(class), "{label}");
        }
    }

    #[test]
    fn benign_labels_are_not_flagged() {
        for label in [
            "Bold",
            "Cancel",
            "Save",
            "Open",
            "Close",
            "Sendai",
            "Undelete",
            "Spin",
            "Next",
            "Reload",
            "Copy",
            "Equals",
            "7",
            "",
            "Quitter",
            "Restore",
            "Shutdown Timer Info",
        ] {
            assert_eq!(classify_label(label), None, "{label}");
        }
    }

    #[test]
    fn precedence_is_purchase_then_delete_then_send_then_submit() {
        assert_eq!(classify_label("Pay and send"), Some(PURCHASE));
        assert_eq!(classify_label("Delete and send"), Some(DELETE));
        assert_eq!(classify_label("Confirm and send"), Some(SEND));
    }

    #[test]
    fn dialog_context_upgrades_a_bare_ok() {
        assert_eq!(
            classify_press(Some("OK"), None, Some("Delete 3 files?")),
            Some(DELETE)
        );
        assert_eq!(classify_press(Some("OK"), None, Some("Settings")), None);
        // Dismissals never inherit the sheet's risk.
        for safe in ["Cancel", "Close", "Not Now", "Dismiss"] {
            assert_eq!(
                classify_press(Some(safe), None, Some("Delete 3 files?")),
                None,
                "{safe}"
            );
        }
        // A specific label beats the window context.
        assert_eq!(
            classify_press(Some("Send"), None, Some("Delete 3 files?")),
            Some(SEND)
        );
    }

    #[test]
    fn description_is_consulted_for_icon_buttons() {
        assert_eq!(classify_press(None, Some("Send message"), None), Some(SEND));
        assert_eq!(classify_press(Some(""), Some("trash"), None), Some(DELETE));
    }

    #[test]
    fn key_chords() {
        assert_eq!(classify_key_chord(&["cmd"], "q"), Some(SYSTEM));
        assert_eq!(classify_key_chord(&["cmd"], "delete"), Some(DELETE));
        assert_eq!(classify_key_chord(&["cmd", "shift"], "return"), Some(SEND));
        assert_eq!(classify_key_chord(&["cmd"], "c"), None);
        assert_eq!(classify_key_chord(&[], "q"), None);
    }

    #[test]
    fn classes_are_unseeded_and_fail_closed_by_name() {
        // Guard: these class names must never silently collide with a seeded
        // low-tier class; unseeded => Tier 2 via tier_for_action_class.
        for c in [PURCHASE, DELETE, SEND, SUBMIT, SYSTEM, OPAQUE_INPUT] {
            assert!(c.starts_with("desktop_"));
            assert!(
                !crate::agents::platform_extensions::gate_classifier::SEEDED_CLASSES
                    .iter()
                    .any(|(seeded, _, _)| *seeded == c)
            );
        }
    }
}
