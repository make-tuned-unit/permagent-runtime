//! Settle-wait and post-action verification, as pure logic.
//!
//! After an action the UI is mid-transition (animation, async load, sheet
//! sliding in). Reading too early gives a stale or half-drawn tree; reading
//! too late wastes the latency budget. [`SettleTracker`] decides "stable yet?"
//! from successive snapshot fingerprints against an injected clock, and
//! [`verify`] decides whether the change the agent EXPECTED actually happened.
//! Nothing here touches the OS, so it is deterministic under test.

use super::tree::RawElement;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Stable fingerprint of a window set: role/title/value/enabled/focus of every
/// node in order. Frames are excluded on purpose (animations jitter them;
/// content is what matters) — pass `include_frames` to add them.
pub fn fingerprint(windows: &[RawElement], include_frames: bool) -> u64 {
    fn walk(el: &RawElement, h: &mut DefaultHasher, frames: bool) {
        el.role.hash(h);
        el.subrole.hash(h);
        el.title.hash(h);
        el.value.hash(h);
        el.enabled.hash(h);
        el.focused.hash(h);
        if frames {
            if let Some(f) = el.frame {
                for v in [f.x, f.y, f.w, f.h] {
                    v.to_bits().hash(h);
                }
            }
        }
        el.children.len().hash(h);
        for c in &el.children {
            walk(c, h, frames);
        }
    }
    let mut h = DefaultHasher::new();
    windows.len().hash(&mut h);
    for w in windows {
        walk(w, &mut h, include_frames);
    }
    h.finish()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleState {
    /// Keep polling.
    Waiting,
    /// Unchanged for the whole quiet window.
    Settled,
    /// Never went quiet before the hard cap; act on the latest read, flagged.
    TimedOut,
}

/// Quiet-window settle detector driven by an injected clock (milliseconds).
#[derive(Debug, Clone)]
pub struct SettleTracker {
    quiet_ms: u64,
    max_ms: u64,
    started_ms: u64,
    last_fp: Option<u64>,
    stable_since_ms: u64,
}

impl SettleTracker {
    pub fn new(now_ms: u64, quiet_ms: u64, max_ms: u64) -> Self {
        Self {
            quiet_ms,
            max_ms,
            started_ms: now_ms,
            last_fp: None,
            stable_since_ms: now_ms,
        }
    }

    pub fn observe(&mut self, now_ms: u64, fp: u64) -> SettleState {
        if self.last_fp != Some(fp) {
            self.last_fp = Some(fp);
            self.stable_since_ms = now_ms;
        }
        if now_ms.saturating_sub(self.stable_since_ms) >= self.quiet_ms {
            return SettleState::Settled;
        }
        if now_ms.saturating_sub(self.started_ms) >= self.max_ms {
            return SettleState::TimedOut;
        }
        SettleState::Waiting
    }
}

/// What the agent expects its action to have done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expect {
    /// Anything at all differs from before.
    AnyChange,
    /// An element with this role and (case-insensitive) title now exists.
    Appears { role: String, title: String },
    /// No element with this role/title remains.
    Disappears { role: String, title: String },
    /// Some element titled `title` has exactly this value.
    ValueIs { title: String, value: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Confirmed,
    /// Nothing changed: the action was likely swallowed (wrong focus, disabled).
    NoEffect,
    /// Something changed, but not what was expected.
    Unexpected(String),
}

fn flatten<'a>(els: &'a [RawElement], out: &mut Vec<&'a RawElement>) {
    for e in els {
        out.push(e);
        flatten(&e.children, out);
    }
}

fn find<'a>(all: &[&'a RawElement], role: &str, title: &str) -> Option<&'a RawElement> {
    all.iter().copied().find(|e| {
        e.role == role
            && e.title
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(title))
    })
}

/// Compare before/after trees against the expectation.
pub fn verify(before: &[RawElement], after: &[RawElement], expect: &Expect) -> Verdict {
    let changed = fingerprint(before, false) != fingerprint(after, false);
    let mut flat = Vec::new();
    flatten(after, &mut flat);
    let ok = match expect {
        Expect::AnyChange => changed,
        Expect::Appears { role, title } => find(&flat, role, title).is_some(),
        Expect::Disappears { role, title } => find(&flat, role, title).is_none(),
        Expect::ValueIs { title, value } => flat.iter().any(|e| {
            e.title
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(title))
                && e.value.as_deref() == Some(value.as_str())
        }),
    };
    match (ok, changed) {
        (true, _) => Verdict::Confirmed,
        (false, false) => Verdict::NoEffect,
        (false, true) => Verdict::Unexpected(format!("UI changed but {expect:?} did not hold")),
    }
}
