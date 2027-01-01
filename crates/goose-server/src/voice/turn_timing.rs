//! One `voice_turn_timing` line per spoken turn: every stage between the owner
//! stopping speaking and Henry's first audio, as milliseconds since the end of
//! speech. Before this, the stages were scattered over a dozen log lines with
//! three different clocks, so the live 2026-12-17 timeline had to be rebuilt by
//! hand from timestamps.
//!
//! Only offsets are recorded: no transcript, no reply text.

use std::time::Instant;

/// The stages of the path from end of speech to first audio, in the order a
/// normal turn passes through them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Speech-to-text finished.
    SttDone,
    /// The model request was handed to the provider (the request leaves a few
    /// ms later; the provider adds no logged stage of its own).
    LlmCallStarted,
    /// First model text delta.
    FirstToken,
    /// First sentence or clause was queued for synthesis.
    FirstSentenceReady,
    /// The first synthesized chunk came back from TTS.
    FirstTtsChunk,
    /// The first audio frame was written to the socket.
    FirstAudioSent,
    /// The model asked for a tool before saying anything.
    FirstToolRequest,
    /// The acknowledgement phrase's audio reached the socket. Kept apart from
    /// `FirstAudioSent`, which is the first audio of the ANSWER, so a tool turn
    /// does not look fast because "One moment." played early.
    AckAudioSent,
}

const STAGES: [(Stage, &str); 8] = [
    (Stage::SttDone, "stt_done_ms"),
    (Stage::LlmCallStarted, "llm_call_started_ms"),
    (Stage::FirstToken, "first_token_ms"),
    (Stage::FirstSentenceReady, "first_sentence_ready_ms"),
    (Stage::FirstTtsChunk, "first_tts_chunk_ms"),
    (Stage::FirstAudioSent, "first_audio_sent_ms"),
    (Stage::FirstToolRequest, "first_tool_request_ms"),
    (Stage::AckAudioSent, "ack_audio_sent_ms"),
];

#[derive(Debug, Clone)]
pub struct TurnTiming {
    speech_end: Instant,
    marks: [Option<u64>; 8],
    /// The pre-synthesized acknowledgement played before a tool call, if any.
    pub ack_phrase: Option<&'static str>,
    /// Words in the first spoken chunk.
    pub first_chunk_words: Option<u32>,
    /// The `thinking` setting and effort the model request carried.
    pub thinking: Option<String>,
    pub effort: Option<String>,
}

impl TurnTiming {
    pub fn new(speech_end: Instant) -> Self {
        Self {
            speech_end,
            marks: [None; 8],
            ack_phrase: None,
            first_chunk_words: None,
            thinking: None,
            effort: None,
        }
    }

    /// The clock starts when the capture ended, not when the turn object was
    /// created (the capture itself can take many seconds).
    pub fn set_speech_end(&mut self, speech_end: Instant) {
        self.speech_end = speech_end;
    }

    /// Record a stage now. The first mark of a stage wins: later sentences and
    /// later tool calls are not "the first".
    pub fn mark(&mut self, stage: Stage) {
        self.mark_at(stage, Instant::now());
    }

    pub fn mark_at(&mut self, stage: Stage, at: Instant) {
        let idx = STAGES
            .iter()
            .position(|(s, _)| *s == stage)
            .expect("every stage is listed");
        if self.marks[idx].is_none() {
            let ms = at.saturating_duration_since(self.speech_end).as_millis();
            self.marks[idx] = Some(u64::try_from(ms).unwrap_or(u64::MAX));
        }
    }

    pub fn get(&self, stage: Stage) -> Option<u64> {
        STAGES
            .iter()
            .position(|(s, _)| *s == stage)
            .and_then(|idx| self.marks[idx])
    }

    /// Every field of the line, for the log and for tests.
    #[cfg(test)]
    pub fn fields(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert("end_of_speech_ms".into(), 0.into());
        for (idx, (_, name)) in STAGES.iter().enumerate() {
            map.insert((*name).into(), serde_json::json!(self.marks[idx]));
        }
        map.insert("ack_phrase".into(), serde_json::json!(self.ack_phrase));
        map.insert(
            "first_chunk_words".into(),
            serde_json::json!(self.first_chunk_words),
        );
        map.insert("thinking".into(), serde_json::json!(self.thinking));
        map.insert("effort".into(), serde_json::json!(self.effort));
        serde_json::Value::Object(map)
    }

    /// Emit the single timing line for the turn.
    pub fn log(&self, turn_id: u64, socket_epoch: u64, session_id: &str, outcome: &str) {
        tracing::info!(
            target: "permagentd::voice",
            event = "voice_turn_timing",
            turn_id,
            socket_epoch,
            session_id,
            outcome,
            end_of_speech_ms = 0u64,
            stt_done_ms = self.get(Stage::SttDone),
            llm_call_started_ms = self.get(Stage::LlmCallStarted),
            first_token_ms = self.get(Stage::FirstToken),
            first_sentence_ready_ms = self.get(Stage::FirstSentenceReady),
            first_tts_chunk_ms = self.get(Stage::FirstTtsChunk),
            first_audio_sent_ms = self.get(Stage::FirstAudioSent),
            first_tool_request_ms = self.get(Stage::FirstToolRequest),
            ack_audio_sent_ms = self.get(Stage::AckAudioSent),
            ack_phrase = self.ack_phrase.unwrap_or("none"),
            first_chunk_words = self.first_chunk_words,
            thinking = self.thinking.as_deref().unwrap_or("unknown"),
            effort = self.effort.as_deref().unwrap_or("unknown"),
            "voice turn timing"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stages_are_offsets_from_the_end_of_speech_and_first_mark_wins() {
        let t0 = Instant::now();
        let mut timing = TurnTiming::new(t0);
        timing.mark_at(Stage::SttDone, t0 + Duration::from_millis(160));
        timing.mark_at(Stage::FirstToken, t0 + Duration::from_millis(1200));
        timing.mark_at(Stage::FirstToken, t0 + Duration::from_millis(9000));
        assert_eq!(timing.get(Stage::SttDone), Some(160));
        assert_eq!(timing.get(Stage::FirstToken), Some(1200));
        assert_eq!(timing.get(Stage::FirstAudioSent), None);
    }

    #[test]
    fn the_clock_restarts_when_the_speech_end_is_set() {
        let t0 = Instant::now();
        let mut timing = TurnTiming::new(t0);
        timing.set_speech_end(t0 + Duration::from_secs(5));
        timing.mark_at(Stage::SttDone, t0 + Duration::from_millis(5200));
        assert_eq!(timing.get(Stage::SttDone), Some(200));
        // A mark before the end of speech clamps to zero, never wraps.
        timing.mark_at(Stage::FirstToolRequest, t0);
        assert_eq!(timing.get(Stage::FirstToolRequest), Some(0));
    }

    #[test]
    fn the_line_carries_every_stage_and_no_text() {
        let t0 = Instant::now();
        let mut timing = TurnTiming::new(t0);
        for (i, (stage, _)) in STAGES.iter().enumerate() {
            timing.mark_at(*stage, t0 + Duration::from_millis(100 * (i as u64 + 1)));
        }
        timing.ack_phrase = Some("One moment.");
        timing.first_chunk_words = Some(5);
        timing.thinking = Some("between_tools".into());
        timing.effort = Some("medium".into());
        let fields = timing.fields();
        let object = fields.as_object().expect("an object");
        for name in [
            "end_of_speech_ms",
            "stt_done_ms",
            "llm_call_started_ms",
            "first_token_ms",
            "first_sentence_ready_ms",
            "first_tts_chunk_ms",
            "first_audio_sent_ms",
            "first_tool_request_ms",
            "ack_phrase",
            "first_chunk_words",
            "thinking",
            "effort",
        ] {
            assert!(object.contains_key(name), "{name} missing");
        }
        assert_eq!(object["first_audio_sent_ms"], 600);
        assert_eq!(object["end_of_speech_ms"], 0);
        assert_eq!(object["thinking"], "between_tools");
        assert_eq!(object["effort"], "medium");
        // A stage that never happened is null, not zero.
        let empty = TurnTiming::new(t0).fields();
        assert!(empty["first_token_ms"].is_null());
    }
}
