//! Cache-break telemetry (chatfix lane T7): record WHAT changed in the prompt
//! prefix whenever a call's cached prefix could have been shorter than the
//! previous call's.
//!
//! Finding the cause of the 20261019_6 history rewrites took a ledger replay
//! and three wrong hypotheses, because the ledger only said that
//! `cache_read_tokens` fell, never why. Each request now leaves a cheap
//! fingerprint of exactly what was sent: one hash per message, one for the
//! stable system prefix, one for the tools array. The next call of the same
//! session diffs against it and the verdict rides the turn's existing
//! `cost_ledger.timing_json` as `cache_break` ([`TurnTiming::cache_break`]),
//! so no schema change is needed.
//!
//! Cost: the hashing streams each message's JSON straight into a BLAKE3
//! hasher (no intermediate buffer), so it is O(request bytes) with no model
//! call and no network. Expected well under 2 ms for a 400 KB request; the
//! coordinator measures.
//!
//! Persistence: the previous fingerprint is kept in memory only, per session.
//! After a daemon restart the first call of a session records `first_call`
//! rather than a diff. Nothing is written to the session row or a table.

use crate::conversation::message::Message;
use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Sessions tracked at once. The map is cleared when it grows past this, which
/// at worst turns one later call's diff into `first_call`.
const MAX_TRACKED_SESSIONS: usize = 512;

/// `reason` values. `mask_boundary`, `summary_applied`, `history_edited` and
/// `first_call` are the harness's known causes; `system_changed` and
/// `tools_changed` name a break above the history.
pub const REASON_FIRST_CALL: &str = "first_call";
pub const REASON_MASK_BOUNDARY: &str = "mask_boundary";
pub const REASON_SUMMARY_APPLIED: &str = "summary_applied";
pub const REASON_HISTORY_EDITED: &str = "history_edited";
pub const REASON_SYSTEM_CHANGED: &str = "system_changed";
pub const REASON_TOOLS_CHANGED: &str = "tools_changed";

/// What was sent on one call, as short hashes (first 8 hex of BLAKE3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixFingerprint {
    /// Hash of the stable system prefix. The volatile suffix sits after the
    /// cache breakpoint and is free to change, so it is not hashed.
    pub system: String,
    /// Hash of the tools array.
    pub tools: String,
    /// One hash per message, in the order sent (after masking and summaries).
    pub messages: Vec<String>,
    /// Observation-mask boundary (`observation_mask::mask_boundary`) in force
    /// for this request.
    pub mask_boundary: usize,
}

/// Why this call's cached prefix is shorter than the previous call's.
/// Stored as `timing_json.cache_break`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheBreak {
    /// `"system"`, `"tools"`, the decimal index of the first message whose
    /// hash differs from the previous call, or `"none"` for `first_call`.
    pub first_diff: String,
    /// Previously sent messages that no longer match (the previous message
    /// count minus the index of the first difference).
    pub rewritten_messages: usize,
    pub reason: String,
    pub prefix_hash_system: String,
    pub prefix_hash_tools: String,
}

#[derive(Default)]
struct SessionCacheState {
    last: Option<PrefixFingerprint>,
    /// A tool-pair summary was swapped into the history since the last call.
    summary_applied: bool,
    /// The break found by this turn's call, waiting for the ledger write.
    pending: Option<CacheBreak>,
}

fn states() -> std::sync::MutexGuard<'static, HashMap<String, SessionCacheState>> {
    static STATES: OnceLock<Mutex<HashMap<String, SessionCacheState>>> = OnceLock::new();
    STATES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn short_hash(hasher: &blake3::Hasher) -> String {
    hasher.finalize().to_hex()[..8].to_string()
}

fn hash_json<T: Serialize + ?Sized>(value: &T) -> String {
    let mut hasher = blake3::Hasher::new();
    // Serializing into a hasher cannot fail on I/O; a value that cannot be
    // serialized hashes as whatever was written before the error, which is
    // still stable for identical input.
    let _ = serde_json::to_writer(&mut hasher, value);
    short_hash(&hasher)
}

/// Fingerprint exactly what is about to be sent.
pub fn fingerprint_request(
    stable_system_prefix: &str,
    tools: &[Tool],
    messages: &[Message],
    mask_boundary: usize,
) -> PrefixFingerprint {
    let mut system = blake3::Hasher::new();
    system.update(stable_system_prefix.as_bytes());
    PrefixFingerprint {
        system: short_hash(&system),
        tools: hash_json(tools),
        messages: messages.iter().map(hash_json).collect(),
        mask_boundary,
    }
}

/// Compare this request against the previous call of the same session.
/// `None` means the previous prefix is intact (history only grew, or the
/// request repeated). `previous == None` is `first_call`.
pub fn diff_prefix(
    previous: Option<&PrefixFingerprint>,
    current: &PrefixFingerprint,
    summary_applied: bool,
) -> Option<CacheBreak> {
    let make = |first_diff: String, rewritten: usize, reason: &str| CacheBreak {
        first_diff,
        rewritten_messages: rewritten,
        reason: reason.to_string(),
        prefix_hash_system: current.system.clone(),
        prefix_hash_tools: current.tools.clone(),
    };
    let Some(previous) = previous else {
        return Some(make("none".to_string(), 0, REASON_FIRST_CALL));
    };
    if previous.system != current.system {
        return Some(make(
            "system".to_string(),
            previous.messages.len(),
            REASON_SYSTEM_CHANGED,
        ));
    }
    if previous.tools != current.tools {
        return Some(make(
            "tools".to_string(),
            previous.messages.len(),
            REASON_TOOLS_CHANGED,
        ));
    }
    let common = previous.messages.len().min(current.messages.len());
    let first_diff = (0..common)
        .find(|&i| previous.messages[i] != current.messages[i])
        // The history got shorter without any shared message changing: the
        // tail was dropped, so the first difference is where it now ends.
        .or_else(|| (current.messages.len() < previous.messages.len()).then_some(common))?;
    // Seam for lane T4: when its pure `rewrite_decision(...)` lands on this
    // branch, tag a rewrite it ordered here instead of comparing boundaries.
    let reason = if current.mask_boundary != previous.mask_boundary {
        REASON_MASK_BOUNDARY
    } else if summary_applied {
        REASON_SUMMARY_APPLIED
    } else {
        REASON_HISTORY_EDITED
    };
    Some(make(
        first_diff.to_string(),
        previous.messages.len() - first_diff,
        reason,
    ))
}

/// Record the request about to be sent for `session_id`: diff it against the
/// session's previous call and keep the verdict for [`take_pending_break`].
/// An identical retry of the same request keeps the verdict the first
/// attempt found.
pub fn record_request(session_id: &str, current: PrefixFingerprint) {
    let mut states = states();
    if states.len() >= MAX_TRACKED_SESSIONS && !states.contains_key(session_id) {
        states.clear();
    }
    let state = states.entry(session_id.to_string()).or_default();
    let summary_applied = std::mem::take(&mut state.summary_applied);
    if let Some(found) = diff_prefix(state.last.as_ref(), &current, summary_applied) {
        state.pending = Some(found);
    }
    state.last = Some(current);
}

/// A tool-pair summary replaced messages in the session's history; the next
/// call that finds a rewritten message is tagged `summary_applied`.
pub fn note_summary_applied(session_id: &str) {
    states()
        .entry(session_id.to_string())
        .or_default()
        .summary_applied = true;
}

/// Forget any verdict left over from an earlier turn. Call at the top of a
/// turn, before its provider call.
pub fn begin_turn(session_id: &str) {
    if let Some(state) = states().get_mut(session_id) {
        state.pending = None;
    }
}

/// The break this turn's call found, if any. Call when the turn's timing is
/// finished and attached to its ledger row.
pub fn take_pending_break(session_id: &str) -> Option<CacheBreak> {
    states().get_mut(session_id)?.pending.take()
}

/// One turn row of a session's ledger, as the report reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheLedgerObservation {
    pub call_id: String,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub timing_json: String,
}

/// One grep-able line per call whose `cache_read_tokens` fell below the
/// previous turn call's, in the order given (oldest first):
///
/// ```text
/// cache_break call=<id> read=<n> prev_read=<n> write=<n> first_diff=<..> rewritten=<n> reason=<..>
/// ```
///
/// A fall with no recorded `cache_break` (a row from before this telemetry)
/// reads `first_diff=unknown rewritten=unknown reason=unrecorded`.
pub fn cache_break_report_lines(rows: &[CacheLedgerObservation]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut previous_read: Option<i64> = None;
    for row in rows {
        if let Some(prev) = previous_read.filter(|&prev| row.cache_read_tokens < prev) {
            let recorded = serde_json::from_str::<serde_json::Value>(&row.timing_json)
                .ok()
                .and_then(|timing| timing.get("cache_break").cloned())
                .and_then(|value| serde_json::from_value::<CacheBreak>(value).ok());
            let (first_diff, rewritten, reason) = match recorded {
                Some(found) => (
                    found.first_diff,
                    found.rewritten_messages.to_string(),
                    found.reason,
                ),
                None => (
                    "unknown".to_string(),
                    "unknown".to_string(),
                    "unrecorded".to_string(),
                ),
            };
            lines.push(format!(
                "cache_break call={} read={} prev_read={} write={} first_diff={} rewritten={} reason={}",
                row.call_id, row.cache_read_tokens, prev, row.cache_write_tokens, first_diff, rewritten, reason
            ));
        }
        previous_read = Some(row.cache_read_tokens);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history(texts: &[&str]) -> Vec<Message> {
        texts
            .iter()
            .enumerate()
            .map(|(i, text)| {
                if i % 2 == 0 {
                    Message::user().with_text(*text)
                } else {
                    Message::assistant().with_text(*text)
                }
            })
            .collect()
    }

    fn fp(texts: &[&str], mask_boundary: usize) -> PrefixFingerprint {
        fingerprint_request("system", &[], &history(texts), mask_boundary)
    }

    #[test]
    fn a_call_whose_history_was_rewritten_records_the_first_differing_message_and_the_reason_20261020() {
        let before = fp(&["a", "b", "c", "d", "e", "f"], 0);

        // Observation masking advanced a block: message 2 now carries a
        // placeholder, everything after it is unchanged text.
        let masked = fp(&["a", "b", "[masked]", "d", "e", "f", "g"], 10);
        let found = diff_prefix(Some(&before), &masked, false).expect("a rewrite is a break");
        assert_eq!(found.first_diff, "2");
        assert_eq!(found.rewritten_messages, 4);
        assert_eq!(found.reason, "mask_boundary");
        assert_eq!(found.prefix_hash_system, masked.system);
        assert_eq!(found.prefix_hash_tools, masked.tools);

        // Same rewrite after a summary swap, boundary unchanged.
        let summarised = fp(&["a", "b", "[summary]", "d", "e", "f"], 0);
        let found = diff_prefix(Some(&before), &summarised, true).unwrap();
        assert_eq!((found.first_diff.as_str(), found.reason.as_str()), ("2", "summary_applied"));

        // Same rewrite with no known cause.
        let found = diff_prefix(Some(&before), &summarised, false).unwrap();
        assert_eq!(found.reason, "history_edited");

        // The history lost its tail without any shared message changing.
        let shorter = fp(&["a", "b", "c", "d"], 0);
        let found = diff_prefix(Some(&before), &shorter, false).unwrap();
        assert_eq!((found.first_diff.as_str(), found.rewritten_messages), ("4", 2));

        // A change above the history is named as such.
        let new_system = fingerprint_request("other", &[], &history(&["a", "b", "c", "d", "e", "f"]), 0);
        let found = diff_prefix(Some(&before), &new_system, false).unwrap();
        assert_eq!(
            (found.first_diff.as_str(), found.reason.as_str(), found.rewritten_messages),
            ("system", "system_changed", 6)
        );

        // The first call of a session has nothing to diff against.
        let found = diff_prefix(None, &before, false).unwrap();
        assert_eq!((found.first_diff.as_str(), found.reason.as_str()), ("none", "first_call"));
    }

    #[test]
    fn an_unchanged_prefix_records_no_cache_break_20261020() {
        let before = fp(&["a", "b", "c", "d"], 0);
        // History only grew.
        let grown = fp(&["a", "b", "c", "d", "e", "f"], 0);
        assert_eq!(diff_prefix(Some(&before), &grown, false), None);
        // An identical request (a retry).
        assert_eq!(diff_prefix(Some(&before), &before, false), None);

        // Through the per-session state: the second call, which only appended,
        // leaves nothing for the ledger row, while the first call recorded
        // `first_call`.
        let session = "cache-telemetry-unchanged-prefix-20261020";
        begin_turn(session);
        record_request(session, before);
        assert_eq!(take_pending_break(session).unwrap().reason, "first_call");
        begin_turn(session);
        record_request(session, grown);
        assert_eq!(take_pending_break(session), None);
    }

    #[test]
    fn a_summary_noted_between_calls_tags_the_next_rewrite_through_the_session_state_20261020() {
        let session = "cache-telemetry-summary-state-20261020";
        record_request(session, fp(&["a", "b", "c", "d"], 0));
        note_summary_applied(session);
        record_request(session, fp(&["a", "[summary]", "c", "d", "e"], 0));
        let found = take_pending_break(session).expect("the rewrite is pending");
        assert_eq!((found.first_diff.as_str(), found.reason.as_str()), ("1", "summary_applied"));
        // Taking consumes it, and the flag does not leak into the next call.
        assert_eq!(take_pending_break(session), None);
        record_request(session, fp(&["a", "[summary]", "X", "d", "e"], 0));
        assert_eq!(take_pending_break(session).unwrap().reason, "history_edited");
    }

    #[test]
    fn the_cost_report_lists_cache_breaks_with_their_reason_20261020() {
        let row = |call_id: &str, read: i64, write: i64, break_json: &str| CacheLedgerObservation {
            call_id: call_id.to_string(),
            cache_read_tokens: read,
            cache_write_tokens: write,
            timing_json: format!("{{\"wall_ms\":1{break_json}}}"),
        };
        let rewritten = serde_json::to_string(&CacheBreak {
            first_diff: "2".to_string(),
            rewritten_messages: 4,
            reason: "mask_boundary".to_string(),
            prefix_hash_system: "aaaaaaaa".to_string(),
            prefix_hash_tools: "bbbbbbbb".to_string(),
        })
        .unwrap();
        let rows = vec![
            row("c1", 106_749, 5_000, ""),
            row("c2", 110_000, 300, ""),
            // Fell to the static breakpoint, with a recorded reason.
            row("c3", 106_749, 14_700, &format!(",\"cache_break\":{rewritten}")),
            // Fell again, from a row written before this telemetry existed.
            row("c4", 90_000, 100, ""),
            // Recovered: not listed.
            row("c5", 120_000, 100, ""),
        ];
        assert_eq!(
            cache_break_report_lines(&rows),
            vec![
                "cache_break call=c3 read=106749 prev_read=110000 write=14700 first_diff=2 rewritten=4 reason=mask_boundary".to_string(),
                "cache_break call=c4 read=90000 prev_read=106749 write=100 first_diff=unknown rewritten=unknown reason=unrecorded".to_string(),
            ]
        );
        assert!(cache_break_report_lines(&[]).is_empty());
    }
}
