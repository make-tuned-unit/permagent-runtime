//! Voice provider abstraction and implementations.
//!
//! The provider trait is deliberately decoupled from any specific backend
//! (sherpa-onnx, standalone ort+misaki, cloud APIs) so the TTS and STT
//! backends can be swapped via config, not code. This is load-bearing:
//! the shipping TTS backend will differ from the development backend.

pub mod ack;
pub mod bpe;
pub mod compound;
pub mod kws;
pub mod loudness;
pub mod name_syllables;
pub mod oov_fallback;
pub mod oov_log;
pub mod ort_kokoro_backend;
pub mod parakeet;
pub mod prewarm;
pub mod pronunciations;
pub mod proper_noun_corrector;
pub mod prosody;
pub mod provider;
pub mod sherpa_backend;
pub mod speakable;
pub mod speaker_print;
pub mod speech_normalize;
pub mod spoken_verdict;
pub mod tool_syntax;
pub mod tts_warm;
pub mod turn_timing;
pub mod user_lexicon;

// The streaming types are referenced through `voice::provider::*` at every use
// site, so re-exporting them here only created names nothing reads.
pub use provider::{SpeechToText, TextToSpeech};
