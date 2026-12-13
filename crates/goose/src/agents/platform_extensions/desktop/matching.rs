//! Element matching and ranking: resolve "the Save button" to ONE element.
//!
//! Deterministic scoring over a [`RawElement`] tree so an agent (or a planner)
//! can target by label instead of juggling refs, and so ambiguity is a
//! reported condition rather than a silent first-match.

use super::tree::RawElement;

#[derive(Debug, Clone, Default)]
pub struct Query {
    pub label: String,
    /// Restrict to this AX role (e.g. "AXButton") when set.
    pub role: Option<String>,
    /// Allow disabled elements (default: excluded).
    pub allow_disabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    /// Locator path (window index then child indices), same contract as tree.rs.
    pub path: Vec<usize>,
    pub score: i32,
    pub role: String,
    pub title: Option<String>,
}

fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn text_score(candidate: &str, query: &str) -> i32 {
    let c = norm(candidate);
    if c.is_empty() || query.is_empty() {
        return 0;
    }
    if c == query {
        return 100;
    }
    if c.starts_with(query) {
        return 70;
    }
    if c.contains(query) {
        return 50;
    }
    let qt: Vec<&str> = query.split(' ').collect();
    let ct: Vec<&str> = c.split(' ').collect();
    let hits = qt.iter().filter(|t| ct.contains(t)).count();
    if hits == qt.len() {
        40
    } else if hits > 0 {
        20 * hits as i32 / qt.len() as i32 + 5
    } else {
        0
    }
}

fn score(el: &RawElement, q: &Query, qn: &str) -> i32 {
    let by_title = el.title.as_deref().map_or(0, |t| text_score(t, qn));
    let by_desc = el
        .description
        .as_deref()
        .map_or(0, |d| text_score(d, qn) * 8 / 10);
    let by_value = el
        .value
        .as_deref()
        .map_or(0, |v| text_score(v, qn) * 5 / 10);
    let mut s = by_title.max(by_desc).max(by_value);
    if s == 0 {
        return 0;
    }
    if q.role.is_some() {
        s += 20;
    }
    if el.focused {
        s += 5;
    }
    if el.actions.iter().any(|a| a == "AXPress") {
        s += 3;
    }
    if el.enabled == Some(false) {
        s -= 50;
    }
    if el.frame.is_some_and(|f| f.w <= 0.0 || f.h <= 0.0) {
        s -= 30;
    }
    s.max(1)
}

/// All matches best-first. Ties break by tree order (path) for determinism.
pub fn rank(windows: &[RawElement], q: &Query) -> Vec<Match> {
    let qn = norm(&q.label);
    let mut out = Vec::new();
    fn walk(el: &RawElement, path: Vec<usize>, q: &Query, qn: &str, out: &mut Vec<Match>) {
        let role_ok = q.role.as_deref().is_none_or(|r| r == el.role);
        let allowed = q.allow_disabled || el.enabled != Some(false);
        if role_ok && allowed {
            let s = score(el, q, qn);
            if s > 0 {
                out.push(Match {
                    path: path.clone(),
                    score: s,
                    role: el.role.clone(),
                    title: el.title.clone(),
                });
            }
        }
        for (i, c) in el.children.iter().enumerate() {
            let mut p = path.clone();
            p.push(i);
            walk(c, p, q, qn, out);
        }
    }
    for (i, w) in windows.iter().enumerate() {
        walk(w, vec![i], q, &qn, &mut out);
    }
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    Unique(Match),
    NotFound,
    /// Best two are within `margin` points: refuse to guess.
    Ambiguous(Vec<Match>),
}

/// Resolve to exactly one element or say why not.
pub fn resolve(windows: &[RawElement], q: &Query, margin: i32) -> Resolution {
    let ranked = rank(windows, q);
    match ranked.as_slice() {
        [] => Resolution::NotFound,
        [one] => Resolution::Unique(one.clone()),
        [a, b, ..] => {
            if a.score - b.score >= margin {
                Resolution::Unique(a.clone())
            } else {
                Resolution::Ambiguous(
                    ranked
                        .iter()
                        .take_while(|m| a.score - m.score < margin)
                        .cloned()
                        .collect(),
                )
            }
        }
    }
}
