//! Action planning: turn "press the Save button" / "type X into Name" into a
//! decision BEFORE anything is sent. Composes element resolution
//! ([`super::matching`]), the secret-field refusal ([`super::tree`]) and the
//! consequence classifier ([`super::consequence`]) into one deterministic,
//! offline-testable verdict.

use super::consequence;
use super::matching::{resolve, Match, Query, Resolution};
use super::tree::{is_secure, sensitive_field_kind, RawElement};

#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Safe to perform now.
    Act {
        path: Vec<usize>,
        role: String,
    },
    /// Resolved, but consequential: raise an approval with this action_class.
    NeedsApproval {
        path: Vec<usize>,
        action_class: &'static str,
    },
    /// Must not be performed at all (secret field, not editable...).
    Refuse {
        reason: String,
    },
    /// Several equally good candidates: ask, do not guess.
    Ambiguous(Vec<Match>),
    NotFound,
}

const TEXT_INPUT: &[&str] = &["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];

/// The element at a locator path plus its ancestors (window first).
fn at_path<'a>(
    windows: &'a [RawElement],
    path: &[usize],
) -> Option<(Vec<&'a RawElement>, &'a RawElement)> {
    let (first, rest) = path.split_first()?;
    let mut cur = windows.get(*first)?;
    let mut ancestors = Vec::new();
    for i in rest {
        ancestors.push(cur);
        cur = cur.children.get(*i)?;
    }
    Some((ancestors, cur))
}

fn context_title<'a>(ancestors: &[&'a RawElement]) -> Option<&'a str> {
    ancestors
        .iter()
        .rev()
        .find(|a| matches!(a.role.as_str(), "AXSheet" | "AXDialog" | "AXSystemDialog"))
        .or_else(|| ancestors.first())
        .and_then(|a| a.title.as_deref())
}

pub fn plan_press(windows: &[RawElement], q: &Query, margin: i32) -> Plan {
    match resolve(windows, q, margin) {
        Resolution::NotFound => Plan::NotFound,
        Resolution::Ambiguous(ms) => Plan::Ambiguous(ms),
        Resolution::Unique(m) => {
            let Some((anc, el)) = at_path(windows, &m.path) else {
                return Plan::NotFound;
            };
            if !el.actions.iter().any(|a| a == "AXPress") {
                return Plan::Refuse {
                    reason: format!("{} {:?} does not advertise AXPress", el.role, el.title),
                };
            }
            match consequence::classify_press(
                el.title.as_deref(),
                el.description.as_deref(),
                context_title(&anc),
            ) {
                Some(class) => Plan::NeedsApproval {
                    path: m.path,
                    action_class: class,
                },
                None => Plan::Act {
                    path: m.path,
                    role: el.role.clone(),
                },
            }
        }
    }
}

pub fn plan_type(windows: &[RawElement], q: &Query, margin: i32) -> Plan {
    match resolve(windows, q, margin) {
        Resolution::NotFound => Plan::NotFound,
        Resolution::Ambiguous(ms) => Plan::Ambiguous(ms),
        Resolution::Unique(m) => {
            let Some((_, el)) = at_path(windows, &m.path) else {
                return Plan::NotFound;
            };
            if is_secure(&el.role, el.subrole.as_deref()) {
                return Plan::Refuse {
                    reason: "secure (password) field".into(),
                };
            }
            if let Some(kind) = sensitive_field_kind(el) {
                return Plan::Refuse {
                    reason: format!("looks like a {kind} field"),
                };
            }
            if !TEXT_INPUT.contains(&el.role.as_str()) {
                return Plan::Refuse {
                    reason: format!("{} is not an editable text field", el.role),
                };
            }
            Plan::Act {
                path: m.path,
                role: el.role.clone(),
            }
        }
    }
}
