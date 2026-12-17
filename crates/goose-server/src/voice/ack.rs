//! The short spoken acknowledgement before a tool call ("One moment.").
//!
//! A turn that starts with a tool call is silent until the tool returns and the
//! model writes its answer. The phrase is synthesized once at TTS warm-up and
//! played from memory the instant the model asks for a tool, so the owner hears
//! Henry react in well under a second. At most one per turn, only when the turn
//! begins with a tool call (an instant answer never gets one), in the style of
//! the spoken-budget bridges in `routes/voice.rs`: short, a statement, never a
//! question or a promise.

use crate::voice::provider::AudioOutput;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub const ACK_ONE_MOMENT: &str = "One moment.";
pub const ACK_LET_ME_CHECK: &str = "Let me check.";

/// Every phrase pre-synthesized at warm-up.
pub const ACK_PHRASES: [&str; 2] = [ACK_ONE_MOMENT, ACK_LET_ME_CHECK];

/// Tools that look something up: "Let me check." fits.
const LOOKUP_HINTS: [&str; 5] = ["search", "find", "lookup", "recall", "query"];

/// Tools that read something already known: "One moment."
const READ_HINTS: [&str; 4] = ["list", "get", "read", "fetch"];

/// The acknowledgement for a turn whose first move is `tool_name`, or `None`.
///
/// Only read-only lookups are acknowledged. A tool that acts (sends, writes,
/// deletes) may be refused or wait on a confirmation card, and "One moment."
/// before a refusal or a question is wrong; a tool that answers instantly
/// (navigation, clipboard) needs no phrase either.
pub fn phrase_for_tool(tool_name: &str) -> Option<&'static str> {
    let name = tool_name.to_ascii_lowercase();
    // The action wins over a lookup word elsewhere in the name
    // ("send_search_results").
    const ACTING: [&str; 14] = [
        "send",
        "create",
        "delete",
        "remove",
        "write",
        "update",
        "set",
        "post",
        "move",
        "install",
        "run",
        "execute",
        "navigate",
        "clipboard",
    ];
    if ACTING.iter().any(|hint| name.contains(hint)) {
        return None;
    }
    if LOOKUP_HINTS.iter().any(|hint| name.contains(hint)) {
        Some(ACK_LET_ME_CHECK)
    } else if READ_HINTS.iter().any(|hint| name.contains(hint)) {
        Some(ACK_ONE_MOMENT)
    } else {
        None
    }
}

/// What the reply loop knows when a tool request arrives.
#[derive(Debug, Clone, Copy, Default)]
pub struct TurnState {
    /// Any reply text has been seen (the turn did not begin with a tool call).
    pub text_seen: bool,
    /// Audio has already gone out, or a chunk is queued or being synthesized.
    pub speech_started: bool,
    /// An acknowledgement was already queued this turn.
    pub acked: bool,
}

/// Whether to queue the acknowledgement now.
pub fn should_ack(state: TurnState) -> bool {
    !state.text_seen && !state.speech_started && !state.acked
}

/// Voice generations whose phrases are kept at once.
const MAX_GENERATIONS: usize = 4;

type Cache = Mutex<HashMap<(String, &'static str), Arc<AudioOutput>>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The pre-synthesized audio for `phrase` under a TTS generation key, if warmed.
pub fn cached(generation_key: &str, phrase: &str) -> Option<Arc<AudioOutput>> {
    let phrase = ACK_PHRASES.iter().find(|p| **p == phrase)?;
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(generation_key.to_string(), *phrase))
        .cloned()
}

pub fn store(generation_key: &str, phrase: &'static str, audio: AudioOutput) {
    let mut map = cache().lock().unwrap_or_else(|e| e.into_inner());
    map.insert((generation_key.to_string(), phrase), Arc::new(audio));
    // Keyed by voice generation, so two voices in use each keep their phrases.
    // More than a handful of generations means old voices or models are gone:
    // keep only the current one so the map cannot grow without bound.
    let generations: std::collections::HashSet<&String> = map.keys().map(|(key, _)| key).collect();
    if generations.len() > MAX_GENERATIONS {
        map.retain(|(key, _), _| key == generation_key);
    }
}

/// The phrases still to synthesize for this generation.
pub fn missing(generation_key: &str) -> Vec<&'static str> {
    ACK_PHRASES
        .iter()
        .copied()
        .filter(|p| cached(generation_key, p).is_none())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_get_let_me_check_and_reads_get_one_moment() {
        assert_eq!(phrase_for_tool("web_search"), Some(ACK_LET_ME_CHECK));
        assert_eq!(
            phrase_for_tool("calendar__list_events"),
            Some(ACK_ONE_MOMENT)
        );
    }

    #[test]
    fn tools_that_act_or_answer_instantly_get_no_acknowledgement() {
        assert_eq!(phrase_for_tool("navigate_app"), None);
        assert_eq!(phrase_for_tool("set_clipboard"), None);
        // They may be refused or wait on a card.
        assert_eq!(phrase_for_tool("send_email"), None);
        assert_eq!(phrase_for_tool("send_search_results"), None);
        assert_eq!(phrase_for_tool("delete_event"), None);
        assert_eq!(phrase_for_tool("unknown_tool"), None);
    }

    #[test]
    fn two_voices_keep_their_own_phrases() {
        let audio = || AudioOutput {
            samples: vec![0.0],
            sample_rate: 24_000,
        };
        store("voice-a-test", ACK_ONE_MOMENT, audio());
        store("voice-b-test", ACK_ONE_MOMENT, audio());
        assert!(cached("voice-a-test", ACK_ONE_MOMENT).is_some());
        assert!(cached("voice-b-test", ACK_ONE_MOMENT).is_some());
    }

    #[test]
    fn acknowledgements_are_short_statements_like_the_bridges() {
        for phrase in ACK_PHRASES {
            assert!(phrase.split_whitespace().count() <= 4, "{phrase}");
            assert!(phrase.ends_with('.') && !phrase.contains('?'), "{phrase}");
        }
    }

    #[test]
    fn only_a_turn_that_begins_with_a_tool_call_is_acknowledged_once() {
        assert!(should_ack(TurnState::default()));
        assert!(!should_ack(TurnState {
            text_seen: true,
            ..Default::default()
        }));
        assert!(!should_ack(TurnState {
            speech_started: true,
            ..Default::default()
        }));
        assert!(!should_ack(TurnState {
            acked: true,
            ..Default::default()
        }));
    }

    #[test]
    fn the_cache_is_per_generation_and_reports_what_is_missing() {
        let audio = || AudioOutput {
            samples: vec![0.0; 8],
            sample_rate: 24_000,
        };
        assert_eq!(missing("ack-test-1:v").len(), 2);
        store("ack-test-1:v", ACK_ONE_MOMENT, audio());
        assert!(cached("ack-test-1:v", ACK_ONE_MOMENT).is_some());
        assert_eq!(missing("ack-test-1:v"), vec![ACK_LET_ME_CHECK]);
        assert!(cached("ack-test-1:other", ACK_ONE_MOMENT).is_none());
        assert!(cached("ack-test-1:v", "Something else.").is_none());
    }
}
