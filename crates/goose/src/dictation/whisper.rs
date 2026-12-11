//! Local Whisper transcription using Candle
//!
//! This module provides local audio transcription using OpenAI's Whisper model
//! via the Candle ML framework. It supports loading GGUF quantized models for
//! efficient CPU inference.
//! Heavily "inspired" by the Candle Whisper example:
//! https://github.com/huggingface/candle/tree/main/candle-examples/whisper

use super::whisper_segments::{decoded_window, timestamp_floor, DecodedWindow};
use crate::config::paths::Paths;

pub const LOCAL_WHISPER_MODEL_CONFIG_KEY: &str = "LOCAL_WHISPER_MODEL";
use anyhow::{Context, Result};
use candle_core::{Device, IndexOp, Tensor};
use candle_nn::ops::log_softmax;
use candle_transformers::models::whisper::{self as m, audio, Config, N_FRAMES};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use tokenizers::Tokenizer;
use utoipa::ToSchema;

// Common suppress tokens for all Whisper models
const SUPPRESS_TOKENS: &[u32] = &[
    1, 2, 7, 8, 9, 10, 14, 25, 26, 27, 28, 29, 31, 58, 59, 60, 61, 62, 63, 90, 91, 92, 93, 359,
    503, 522, 542, 873, 893, 902, 918, 922, 931, 1350, 1853, 1982, 2460, 2627, 3246, 3253, 3268,
    3536, 3846, 3961, 4183, 4667, 6585, 6647, 7273, 9061, 9383, 10428, 10929, 11938, 12033, 12331,
    12562, 13793, 14157, 14635, 15265, 15618, 16553, 16604, 18362, 18956, 20075, 21675, 22520,
    26130, 26161, 26435, 28279, 29464, 31650, 32302, 32470, 36865, 42863, 47425, 49870, 50254,
    50258, 50360, 50362,
];

// Special token IDs
const SOT_TOKEN: u32 = 50258;
const TRANSCRIBE_TOKEN: u32 = 50359;
const EOT_TOKEN: u32 = 50257;
const TIMESTAMP_BEGIN: u32 = 50364;
const SAMPLE_BEGIN: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WhisperModel {
    /// Model identifier (e.g., "tiny", "base", "small")
    pub id: &'static str,
    /// Model file size in MB
    pub size_mb: u32,
    /// Download URL from HuggingFace
    pub url: &'static str,
    /// Expected SHA-256 of the model file (lowercase hex). Any code that
    /// fetches `url` MUST pass this to the DownloadManager so the GGUF is
    /// verified before candle's native parser ever sees it. Digests verified
    /// 2026-07 against both the HF API LFS metadata and the repos' raw LFS
    /// pointer files.
    pub sha256: &'static str,
    /// Description
    pub description: &'static str,
}

const MODELS: &[WhisperModel] = &[
    WhisperModel {
        id: "tiny",
        size_mb: 40,
        url: "https://huggingface.co/oxide-lab/whisper-tiny-GGUF/resolve/main/model-tiny-q80.gguf",
        sha256: "52deb0fdcbb9c36b4d570e35f5a65a5ad4275ccdb85e7a06e81a8b05b3743c9d",
        description: "Fastest, ~2-3x realtime on CPU (5-10x with GPU)",
    },
    WhisperModel {
        id: "base",
        size_mb: 78,
        url: "https://huggingface.co/oxide-lab/whisper-base-GGUF/resolve/main/whisper-base-q8_0.gguf",
        sha256: "7073e51db7ab02b38cc4fceeac39adc2d7a19beb98badf66aa708f4f0ac71aa9",
        description: "Good balance, ~1.5-2x realtime on CPU (4-8x with GPU)",
    },
    WhisperModel {
        id: "small",
        size_mb: 247,
        url: "https://huggingface.co/oxide-lab/whisper-small-GGUF/resolve/main/whisper-small-q8_0.gguf",
        sha256: "26d317490c2eb1b06ab36c28a13a0cf6fedb04e019d43fbe80bdec37b71cebf4",
        description: "High accuracy, ~0.8-1x realtime on CPU (3-5x with GPU)",
    },
    WhisperModel {
        id: "medium",
        size_mb: 777,
        url: "https://huggingface.co/oxide-lab/whisper-medium-GGUF/resolve/main/whisper-medium-q8_0.gguf",
        sha256: "abb06070a461de884f8e1c3aea68576ede3d1ff924388811fbbb5c875eb7740a",
        description: "Highest accuracy, ~0.5x realtime on CPU (2-4x with GPU)",
    },
];

impl WhisperModel {
    pub fn local_path(&self) -> PathBuf {
        let filename = self.url.rsplit('/').next().unwrap_or("");
        Paths::in_data_dir("models").join(filename)
    }

    pub fn is_downloaded(&self) -> bool {
        self.local_path().exists()
    }

    pub fn config(&self) -> Config {
        match self.id {
            "tiny" => Config {
                num_mel_bins: 80,
                max_source_positions: 1500,
                d_model: 384,
                encoder_attention_heads: 6,
                encoder_layers: 4,
                decoder_attention_heads: 6,
                decoder_layers: 4,
                vocab_size: 51865,
                suppress_tokens: SUPPRESS_TOKENS.to_vec(),
                max_target_positions: 448,
            },
            "base" => Config {
                num_mel_bins: 80,
                max_source_positions: 1500,
                d_model: 512,
                encoder_attention_heads: 8,
                encoder_layers: 6,
                decoder_attention_heads: 8,
                decoder_layers: 6,
                vocab_size: 51865,
                suppress_tokens: SUPPRESS_TOKENS.to_vec(),
                max_target_positions: 448,
            },
            "small" => Config {
                num_mel_bins: 80,
                max_source_positions: 1500,
                d_model: 768,
                encoder_attention_heads: 12,
                encoder_layers: 12,
                decoder_attention_heads: 12,
                decoder_layers: 12,
                vocab_size: 51865,
                suppress_tokens: SUPPRESS_TOKENS.to_vec(),
                max_target_positions: 448,
            },
            "medium" => Config {
                num_mel_bins: 80,
                max_source_positions: 1500,
                d_model: 1024,
                encoder_attention_heads: 16,
                encoder_layers: 24,
                decoder_attention_heads: 16,
                decoder_layers: 24,
                vocab_size: 51865,
                suppress_tokens: SUPPRESS_TOKENS.to_vec(),
                max_target_positions: 448,
            },
            _ => {
                tracing::warn!("Unknown model '{}', falling back to tiny config", self.id);
                Config {
                    num_mel_bins: 80,
                    max_source_positions: 1500,
                    d_model: 384,
                    encoder_attention_heads: 6,
                    encoder_layers: 4,
                    decoder_attention_heads: 6,
                    decoder_layers: 4,
                    vocab_size: 51865,
                    suppress_tokens: SUPPRESS_TOKENS.to_vec(),
                    max_target_positions: 448,
                }
            }
        }
    }
}

pub fn available_models() -> &'static [WhisperModel] {
    MODELS
}

pub fn get_model(id: &str) -> Option<&'static WhisperModel> {
    MODELS.iter().find(|m| m.id == id)
}

fn whisper_device() -> Device {
    if let Ok(device) = Device::new_cuda(0) {
        return device;
    }
    // Candle 0.11 indexes its runtime Metal device list without checking its
    // length. Sandboxed macOS processes can legitimately see an empty list.
    #[cfg(target_os = "macos")]
    if !objc2_metal::MTLCopyAllDevices().is_empty() {
        if let Ok(device) = Device::new_metal(0) {
            return device;
        }
    }
    Device::Cpu
}

pub fn recommend_model() -> &'static str {
    if !whisper_device().is_cpu() {
        "small"
    } else {
        let cpu_count = sys_info::cpu_num().unwrap_or(1) as u64;
        let cpu_speed_mhz = sys_info::cpu_speed().unwrap_or(0);

        if cpu_count * cpu_speed_mhz >= 16_000 {
            "base"
        } else {
            "tiny"
        }
    }
}

pub struct WhisperTranscriber {
    model: m::quantized_model::Whisper,
    config: Config,
    device: Device,
    mel_filters: Vec<f32>,
    tokenizer: Tokenizer,
    eot_token: u32,
    no_timestamps_token: u32,
    language_token: u32,
    max_initial_timestamp_index: u32,
}

impl WhisperTranscriber {
    pub fn new_with_tokenizer<P: AsRef<Path>>(
        model_id: &str,
        model_path: P,
        bundled_tokenizer: &str,
    ) -> Result<Self> {
        tracing::debug!(model_id, "initializing whisper transcriber");

        let device = whisper_device();
        tracing::debug!(device = ?device.location(), "selected Whisper inference device");

        let model_path_ref = model_path.as_ref();
        tracing::debug!(path = %model_path_ref.display(), "loading model from path");

        if !model_path_ref.exists() {
            anyhow::bail!("Model file not found: {}", model_path_ref.display());
        }

        let model =
            get_model(model_id).ok_or_else(|| anyhow::anyhow!("Unknown model: {}", model_id))?;
        let config = model.config();
        tracing::debug!(
            num_mel_bins = config.num_mel_bins,
            d_model = config.d_model,
            "loaded model config"
        );

        let mel_bytes = match config.num_mel_bins {
            80 => include_bytes!("whisper_data/melfilters.bytes").as_slice(),
            128 => include_bytes!("whisper_data/melfilters128.bytes").as_slice(),
            nmel => anyhow::bail!("unexpected num_mel_bins {nmel}"),
        };
        let mut mel_filters = vec![0f32; mel_bytes.len() / 4];
        byteorder::ReadBytesExt::read_f32_into::<byteorder::LittleEndian>(
            &mut &mel_bytes[..],
            &mut mel_filters,
        )?;
        tracing::debug!(mel_filters_len = mel_filters.len(), "loaded mel filters");

        tracing::debug!("loading GGUF model weights");
        let vb = candle_transformers::quantized_var_builder::VarBuilder::from_gguf(
            model_path_ref,
            &device,
        )?;
        let model = m::quantized_model::Whisper::load(&vb, config.clone())?;
        tracing::debug!("model weights loaded successfully");

        tracing::debug!("loading tokenizer");
        let tokenizer = Self::load_tokenizer(model_path_ref, Some(bundled_tokenizer))?;
        tracing::debug!("tokenizer loaded successfully");

        Ok(Self {
            model,
            config,
            device,
            mel_filters,
            tokenizer,
            eot_token: 50257,
            no_timestamps_token: 50363,
            language_token: 50259,
            max_initial_timestamp_index: 50,
        })
    }

    fn load_tokenizer(model_dir: &Path, bundled_tokenizer: Option<&str>) -> Result<Tokenizer> {
        let tokenizer_path = model_dir
            .parent()
            .unwrap_or(model_dir)
            .join("tokenizer.json");

        if tokenizer_path.exists() {
            return Tokenizer::from_file(tokenizer_path)
                .map_err(|e| anyhow::anyhow!("Failed to load tokenizer: {}", e));
        }

        if let Some(tokenizer_json) = bundled_tokenizer {
            if let Some(parent) = tokenizer_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&tokenizer_path, tokenizer_json)?;
            return Tokenizer::from_file(tokenizer_path)
                .map_err(|e| anyhow::anyhow!("Failed to load tokenizer: {}", e));
        }

        anyhow::bail!(
            "Tokenizer not found at {} and no bundled tokenizer provided",
            tokenizer_path.display()
        )
    }

    pub fn transcribe(&mut self, audio_data: &[u8]) -> Result<String> {
        tracing::debug!(audio_bytes = audio_data.len(), "starting transcription");

        if audio_data.is_empty() {
            tracing::debug!("empty audio data received");
            return Ok(String::new());
        }

        let Some((mel_tensor, actual_content_frames)) = self.prepare_audio_input(audio_data)?
        else {
            tracing::debug!(
                audio_bytes = audio_data.len(),
                "decoded exact digital silence"
            );
            return Ok(String::new());
        };
        let (_, _, padded_frames) = mel_tensor.dims3()?;

        let content_frames = actual_content_frames.min(padded_frames);
        let audio_duration_secs = (content_frames * 160) as f32 / 16000.0;
        tracing::debug!(
            actual_content_frames,
            padded_frames,
            content_frames,
            audio_duration_secs,
            "prepared mel spectrogram"
        );

        if content_frames == 0 {
            tracing::debug!("no content frames in mel spectrogram");
            return Ok(String::new());
        }

        let num_segments = content_frames.div_ceil(N_FRAMES);
        tracing::debug!(
            num_segments,
            n_frames = N_FRAMES,
            "processing audio segments"
        );

        let mut all_text_tokens = Vec::new();
        let mut seek = 0;
        let mut segment_num = 0;

        while seek < content_frames {
            segment_num += 1;
            let segment_size = usize::min(content_frames - seek, N_FRAMES);
            tracing::debug!(segment_num, segment_size, seek, "processing segment");

            let segment =
                self.process_segment(&mel_tensor, seek, segment_size, segment_num, num_segments)?;

            tracing::debug!(
                tokens_in_segment = segment.text_tokens.len(),
                advance_frames = segment.advance_frames,
                "segment produced tokens"
            );
            all_text_tokens.extend(segment.text_tokens);
            // Timestamp decoding may stop before the end of this window.
            // Preserve the remaining audio instead of skipping later speech.
            seek += segment.advance_frames;
        }

        tracing::debug!(
            total_tokens = all_text_tokens.len(),
            "decoding tokens to text"
        );

        if all_text_tokens.is_empty() {
            tracing::warn!(
                audio_bytes = audio_data.len(),
                audio_duration_secs,
                num_segments,
                "no tokens produced from audio - possible silence or unrecognized speech"
            );
            return Ok(String::new());
        }

        let raw_result = self.decode_tokens(&all_text_tokens)?;
        let result = deduplicate_text(&raw_result);
        if result != raw_result {
            tracing::debug!(
                before_len = raw_result.len(),
                after_len = result.len(),
                "text-level deduplication removed repeated phrases"
            );
        }
        tracing::debug!(result_len = result.len(), "transcription complete");
        Ok(result)
    }

    fn prepare_audio_input(&self, audio_data: &[u8]) -> Result<Option<(Tensor, usize)>> {
        tracing::debug!(audio_bytes = audio_data.len(), "decoding audio to PCM");
        let pcm_data = decode_audio_simple(audio_data)?;
        if is_exact_digital_silence(&pcm_data) {
            return Ok(None);
        }
        let pcm_samples = pcm_data.len();
        tracing::debug!(pcm_samples, "converting PCM to mel spectrogram");

        let actual_content_frames = pcm_samples / 160;

        let mel = audio::pcm_to_mel(&self.config, &pcm_data, &self.mel_filters);
        let mel_len = mel.len();
        tracing::debug!(
            mel_len,
            num_mel_bins = self.config.num_mel_bins,
            actual_content_frames,
            "creating mel tensor"
        );
        let mel_tensor = Tensor::from_vec(
            mel,
            (
                1,
                self.config.num_mel_bins,
                mel_len / self.config.num_mel_bins,
            ),
            &self.device,
        )?;

        Ok(Some((mel_tensor, actual_content_frames)))
    }

    fn process_segment(
        &mut self,
        mel_tensor: &Tensor,
        seek: usize,
        segment_size: usize,
        _segment_num: usize,
        _num_segments: usize,
    ) -> Result<DecodedWindow> {
        let _time_offset = (seek * 160) as f32 / 16000.0; // HOP_LENGTH = 160
        let _segment_duration = (segment_size * 160) as f32 / 16000.0;
        let mel_segment = mel_tensor.narrow(2, seek, segment_size)?;

        if tracing::enabled!(tracing::Level::DEBUG) {
            let mel_flat = mel_segment.flatten_all()?;
            let mel_mean: f32 = mel_flat.mean(0)?.to_scalar()?;
            let mel_max: f32 = mel_flat.max(0)?.to_scalar()?;
            let mel_min: f32 = mel_flat.min(0)?.to_scalar()?;
            tracing::debug!(mel_mean, mel_max, mel_min, "mel segment statistics");
        }

        self.model.decoder.reset_kv_cache();
        let audio_features = self.model.encoder.forward(&mel_segment, true)?;

        if tracing::enabled!(tracing::Level::DEBUG) {
            let af_flat = audio_features.flatten_all()?;
            let af_mean: f32 = af_flat.mean(0)?.to_scalar()?;
            let af_max: f32 = af_flat.max(0)?.to_scalar()?;
            let af_min: f32 = af_flat.min(0)?.to_scalar()?;
            tracing::debug!(af_mean, af_max, af_min, "audio features statistics");
        }
        let suppress_tokens = {
            let mut suppress = vec![0f32; self.config.vocab_size];
            for &token_id in &self.config.suppress_tokens {
                if (token_id as usize) < suppress.len() {
                    suppress[token_id as usize] = f32::NEG_INFINITY;
                }
            }
            suppress[self.no_timestamps_token as usize] = f32::NEG_INFINITY;
            Tensor::from_vec(suppress, self.config.vocab_size, &self.device)?
        };
        let mut tokens = vec![SOT_TOKEN, self.language_token, TRANSCRIBE_TOKEN];
        let sample_len = self.config.max_target_positions / 2;

        for i in 0..sample_len {
            let tokens_tensor = Tensor::new(tokens.as_slice(), &self.device)?.unsqueeze(0)?;
            let ys = self
                .model
                .decoder
                .forward(&tokens_tensor, &audio_features, i == 0)?;

            let (_, seq_len, _) = ys.dims3()?;
            let mut logits = self
                .model
                .decoder
                .final_linear(&ys.i((..1, seq_len - 1..))?)?
                .i(0)?
                .i(0)?;

            logits = self.apply_timestamp_rules(&logits, &tokens)?;
            let logits = logits.broadcast_add(&suppress_tokens)?;

            let logits_v: Vec<f32> = logits.to_vec1()?;
            let next_token = logits_v
                .iter()
                .enumerate()
                .max_by(|(_, u), (_, v)| u.total_cmp(v))
                .map(|(i, _)| i as u32)
                .unwrap();

            tokens.push(next_token);

            if next_token == EOT_TOKEN {
                tracing::debug!(tokens_generated = tokens.len() - 3, "EOT token received");
                break;
            }
            if tokens.len() > self.config.max_target_positions {
                tracing::debug!("max target positions reached");
                break;
            }

            if let Some(truncate_at) = self.detect_repetition(&tokens) {
                tracing::debug!(
                    truncate_at,
                    tokens_before = tokens.len(),
                    "repetition detected, truncating"
                );
                tokens.truncate(truncate_at);
                break;
            }
        }

        tracing::debug!(
            all_tokens = ?&tokens[3..],
            "all tokens generated in segment"
        );

        let segment = decoded_window(
            &tokens[SAMPLE_BEGIN..],
            segment_size,
            TIMESTAMP_BEGIN,
            EOT_TOKEN,
            N_FRAMES / self.config.max_source_positions,
        );

        if segment.text_tokens.is_empty() && tokens.len() > 3 {
            tracing::debug!(
                raw_tokens = ?&tokens[3..],
                "no text tokens found after filtering (all were EOT or timestamps)"
            );
        }

        Ok(segment)
    }

    fn apply_timestamp_rules(&self, input_logits: &Tensor, tokens: &[u32]) -> Result<Tensor> {
        let device = input_logits.device().clone();
        let vocab_size = self.model.config.vocab_size as u32;

        let sampled_tokens = if tokens.len() > SAMPLE_BEGIN {
            &tokens[SAMPLE_BEGIN..]
        } else {
            &[]
        };

        let mut masks = Vec::new();
        let mut mask_buffer = vec![0.0f32; vocab_size as usize];

        self.apply_timestamp_pairing_rule(
            sampled_tokens,
            vocab_size,
            &mut masks,
            &mut mask_buffer,
            &device,
        )?;
        self.apply_initial_timestamp_rule(
            tokens.len(),
            vocab_size,
            &mut masks,
            &mut mask_buffer,
            &device,
        )?;

        let mut logits = input_logits.clone();
        for mask in masks {
            logits = logits.broadcast_add(&mask)?;
        }

        logits =
            self.apply_timestamp_probability_rule(&logits, vocab_size, &mut mask_buffer, &device)?;

        Ok(logits)
    }

    fn apply_timestamp_pairing_rule(
        &self,
        sampled_tokens: &[u32],
        vocab_size: u32,
        masks: &mut Vec<Tensor>,
        mask_buffer: &mut [f32],
        device: &Device,
    ) -> Result<()> {
        if sampled_tokens.is_empty() {
            return Ok(());
        }

        let last_was_timestamp = sampled_tokens
            .last()
            .map(|&t| t >= TIMESTAMP_BEGIN)
            .unwrap_or(false);

        let penultimate_was_timestamp = if sampled_tokens.len() >= 2 {
            sampled_tokens[sampled_tokens.len() - 2] >= TIMESTAMP_BEGIN
        } else {
            true
        };

        if last_was_timestamp {
            if penultimate_was_timestamp {
                for i in 0..vocab_size {
                    mask_buffer[i as usize] = if i >= TIMESTAMP_BEGIN {
                        f32::NEG_INFINITY
                    } else {
                        0.0
                    };
                }
                masks.push(Tensor::new(mask_buffer as &[f32], device)?);
            } else {
                for i in 0..vocab_size {
                    mask_buffer[i as usize] = if i < self.eot_token {
                        f32::NEG_INFINITY
                    } else {
                        0.0
                    };
                }
                masks.push(Tensor::new(mask_buffer as &[f32], device)?);
            }
        }

        if let Some(timestamp_last) = timestamp_floor(sampled_tokens, TIMESTAMP_BEGIN) {
            for i in 0..vocab_size {
                mask_buffer[i as usize] = if i >= TIMESTAMP_BEGIN && i < timestamp_last {
                    f32::NEG_INFINITY
                } else {
                    0.0
                };
            }
            masks.push(Tensor::new(mask_buffer as &[f32], device)?);
        }

        Ok(())
    }

    fn apply_initial_timestamp_rule(
        &self,
        tokens_len: usize,
        vocab_size: u32,
        masks: &mut Vec<Tensor>,
        mask_buffer: &mut [f32],
        device: &Device,
    ) -> Result<()> {
        if tokens_len != SAMPLE_BEGIN {
            return Ok(());
        }

        for i in 0..vocab_size {
            mask_buffer[i as usize] = if i < TIMESTAMP_BEGIN {
                f32::NEG_INFINITY
            } else {
                0.0
            };
        }
        masks.push(Tensor::new(mask_buffer as &[f32], device)?);

        let last_allowed = TIMESTAMP_BEGIN + self.max_initial_timestamp_index;
        if last_allowed < vocab_size {
            for i in 0..vocab_size {
                mask_buffer[i as usize] = if i > last_allowed {
                    f32::NEG_INFINITY
                } else {
                    0.0
                };
            }
            masks.push(Tensor::new(mask_buffer as &[f32], device)?);
        }

        Ok(())
    }

    fn apply_timestamp_probability_rule(
        &self,
        logits: &Tensor,
        vocab_size: u32,
        mask_buffer: &mut [f32],
        device: &Device,
    ) -> Result<Tensor> {
        let log_probs = log_softmax(logits, 0)?;

        let timestamp_log_probs = log_probs.narrow(
            0,
            TIMESTAMP_BEGIN as usize,
            vocab_size as usize - TIMESTAMP_BEGIN as usize,
        )?;

        let text_log_probs = log_probs.narrow(0, 0, TIMESTAMP_BEGIN as usize)?;

        let timestamp_logprob = {
            let max_val = timestamp_log_probs.max(0)?;
            let shifted = timestamp_log_probs.broadcast_sub(&max_val)?;
            let exp_shifted = shifted.exp()?;
            let sum_exp = exp_shifted.sum(0)?;
            let log_sum = sum_exp.log()?;
            max_val.broadcast_add(&log_sum)?.to_scalar::<f32>()?
        };

        let max_text_token_logprob: f32 = text_log_probs.max(0)?.to_scalar::<f32>()?;

        tracing::debug!(
            timestamp_logprob,
            max_text_token_logprob,
            "timestamp vs text probability comparison"
        );

        if timestamp_logprob > max_text_token_logprob {
            for i in 0..vocab_size {
                mask_buffer[i as usize] = if i < TIMESTAMP_BEGIN {
                    f32::NEG_INFINITY
                } else {
                    0.0
                };
            }
            let mask_tensor = Tensor::new(mask_buffer as &[f32], device)?;
            return logits.broadcast_add(&mask_tensor).map_err(Into::into);
        }

        Ok(logits.clone())
    }

    fn decode_tokens(&self, tokens: &[u32]) -> Result<String> {
        self.tokenizer
            .decode(tokens, true)
            .map_err(|e| anyhow::anyhow!("Failed to decode tokens: {}", e))
    }

    fn detect_repetition(&self, tokens: &[u32]) -> Option<usize> {
        detect_repetition_impl(tokens, SAMPLE_BEGIN, TIMESTAMP_BEGIN)
    }
}

/// Remove repeated phrases from transcribed text.
///
/// Whisper models (especially smaller/quantized ones) tend to loop, producing output like
/// "I could build a record mode. I could build a record mode. I could build a record mode."
/// This function collapses adjacent duplicate sentences/phrases down to a single occurrence.
fn deduplicate_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Split into sentences on common boundaries (. ! ?)
    let sentences = split_into_sentences(trimmed);
    if sentences.len() <= 1 {
        return trimmed.to_string();
    }

    let mut result: Vec<&str> = Vec::new();

    let mut i = 0;
    while i < sentences.len() {
        // Try to find a repeating pattern starting at position i.
        // Check pattern lengths from 1 sentence up to half the remaining sentences.
        let remaining = sentences.len() - i;
        let max_pattern_len = remaining / 2;
        let mut best_pattern_len = 0;
        let mut best_repeat_count = 0;
        let mut best_total_consumed = 0;

        for pattern_len in 1..=max_pattern_len {
            let pattern = &sentences[i..i + pattern_len];
            let mut count = 1;
            let mut pos = i + pattern_len;
            while pos + pattern_len <= sentences.len() {
                let candidate = &sentences[pos..pos + pattern_len];
                if pattern
                    .iter()
                    .zip(candidate.iter())
                    .all(|(a, b)| a.trim() == b.trim())
                {
                    count += 1;
                    pos += pattern_len;
                } else {
                    break;
                }
            }
            // Prefer the pattern that removes the most repeated sentences
            let total_consumed = pattern_len * count;
            if count >= 2 && total_consumed > best_total_consumed {
                best_pattern_len = pattern_len;
                best_repeat_count = count;
                best_total_consumed = total_consumed;
            }
        }

        if best_repeat_count >= 2 {
            // Keep only the first occurrence of the repeated pattern
            for j in 0..best_pattern_len {
                result.push(sentences[i + j]);
            }
            i += best_pattern_len * best_repeat_count;
        } else {
            result.push(sentences[i]);
            i += 1;
        }
    }

    result.join("").trim_end().to_string()
}

#[allow(clippy::string_slice)] // Splitting on ASCII punctuation; indices are always valid UTF-8 boundaries
fn split_into_sentences(text: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut last = 0;
    let bytes = text.as_bytes();

    for (i, &b) in bytes.iter().enumerate() {
        if b == b'.' || b == b'!' || b == b'?' {
            // Include trailing whitespace with the sentence
            let mut end = i + 1;
            while end < bytes.len() && bytes[end] == b' ' {
                end += 1;
            }
            sentences.push(&text[last..end]);
            last = end;
        }
    }

    // Don't forget the trailing fragment (if any)
    if last < text.len() {
        sentences.push(&text[last..]);
    }

    sentences
}

/// Detect repetition in token sequence, returning the index to truncate to if repetition found.
/// Filters out timestamp tokens (>= timestamp_begin) when looking for patterns.
/// Returns Some(truncate_index) if repetition detected, None otherwise.
fn detect_repetition_impl(
    tokens: &[u32],
    sample_begin: usize,
    timestamp_begin: u32,
) -> Option<usize> {
    if tokens.len() <= sample_begin {
        return None;
    }

    // Filter out timestamp tokens to get just text tokens, but remember original positions
    let text_tokens: Vec<(usize, u32)> = tokens[sample_begin..]
        .iter()
        .enumerate()
        .filter(|(_, &t)| t < timestamp_begin)
        .map(|(i, &t)| (i + sample_begin, t))
        .collect();

    // Need at least 3 tokens to detect any repetition (e.g., [A, A, A])
    if text_tokens.len() < 3 {
        return None;
    }

    let n = text_tokens.len();

    // Try different pattern lengths, starting from 1
    for pattern_len in 1..=(n / 2) {
        // Check if the last `pattern_len` tokens match the preceding `pattern_len` tokens
        let pattern_start = n - pattern_len;
        let prev_pattern_start = n - 2 * pattern_len;

        let matches = (0..pattern_len)
            .all(|i| text_tokens[prev_pattern_start + i].1 == text_tokens[pattern_start + i].1);

        if !matches {
            continue;
        }

        // Found adjacent repeated pattern - count total repetitions
        let mut repeat_count = 2;
        let mut check_start = prev_pattern_start;

        while check_start >= pattern_len {
            let earlier_start = check_start - pattern_len;
            let still_matches = (0..pattern_len)
                .all(|i| text_tokens[earlier_start + i].1 == text_tokens[pattern_start + i].1);
            if still_matches {
                repeat_count += 1;
                check_start = earlier_start;
            } else {
                break;
            }
        }

        // Trigger on: 3+ repeats of anything, or 2 repeats of 5+ token patterns
        if repeat_count >= 3 || (repeat_count >= 2 && pattern_len >= 5) {
            // Return the original token position after the first pattern
            let first_pattern_end_text_idx = check_start + pattern_len;
            let truncate_pos = text_tokens[first_pattern_end_text_idx].0;
            return Some(truncate_pos);
        }
    }

    None
}

fn decode_audio_simple(audio_data: &[u8]) -> Result<Vec<f32>> {
    tracing::debug!(input_bytes = audio_data.len(), "decoding audio");
    let audio_vec = audio_data.to_vec();
    let cursor = Cursor::new(audio_vec);
    let mss = MediaSourceStream::new(Box::new(cursor), Default::default());

    let hint = Hint::new();

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .context("Failed to probe audio format - unsupported format")?;

    let mut format = probed.format;

    let track = format
        .default_track()
        .context("No default audio track found")?;

    let track_id = track.id;
    let codec_params = track.codec_params.clone();

    // What the *container* claims. This is a hint, not a precondition.
    //
    // A compressed track in MP4/M4A describes itself almost entirely inside its
    // codec-specific config, and symphonia's isomp4 demuxer copies that config
    // into `extra_data` without unpacking it: `EsdsAtom::fill_codec_params`
    // (AAC) and `AlacAtom::fill_codec_params` set the codec type and the extra
    // data and nothing else, so `channels` and `channel_layout` both stay
    // `None`. Only the decoder, which parses that config, knows the answer.
    // Demanding the channel count up front therefore rejected files that decode
    // perfectly -- absence of metadata was being reported as a decode failure.
    let declared_channels = codec_params.channels.map(|ch| ch.count()).or_else(|| {
        codec_params
            .channel_layout
            .map(|l| l.into_channels().count())
    });
    let declared_sample_rate = codec_params.sample_rate;

    tracing::debug!(
        ?declared_sample_rate,
        ?declared_channels,
        "container audio metadata (may be incomplete)"
    );

    let mut decoder = symphonia::default::get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .context("Failed to create audio decoder - unsupported audio codec")?;

    let mut pcm_data = Vec::new();
    let mut packet_count = 0;
    // Channel count and sample rate as reported by the frames we actually
    // decoded, filled in from the first successful packet.
    let mut decoded_spec: Option<(usize, u32)> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(symphonia::core::errors::Error::IoError(e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(e) => return Err(e).context("Failed to read audio packet")?,
        };

        // An MP4 can carry video and other tracks alongside the audio one; the
        // decoder must only ever see packets belonging to the track it was
        // built for.
        if packet.track_id() != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = *decoded.spec();
                let frame_channels = spec.channels.count();

                match decoded_spec {
                    None => decoded_spec = Some((frame_channels, spec.rate)),
                    // `pcm_data` is a single interleaved run: `audio_buffer_to_f32`
                    // writes each frame at the buffer's own channel stride, and
                    // `convert_to_mono` later reads it back at one fixed stride.
                    // A stream that changed its channel count partway would shear
                    // every sample after the change, silently. Refuse instead.
                    Some((prev_channels, _)) if prev_channels != frame_channels => {
                        anyhow::bail!(
                            "Audio track changes channel count mid-stream ({} then {}) - unsupported",
                            prev_channels,
                            frame_channels
                        );
                    }
                    Some(_) => {}
                }

                pcm_data.extend(audio_buffer_to_f32(&decoded));
                packet_count += 1;
            }
            Err(symphonia::core::errors::Error::DecodeError(_)) => {
                continue;
            }
            Err(e) => return Err(e).context("Failed to decode audio packet")?,
        }
    }

    tracing::debug!(
        packet_count,
        pcm_samples = pcm_data.len(),
        "decoded audio packets"
    );

    // Resolve the format of the samples now in hand. The decoded frames win over
    // the container when the two disagree, because these *are* the frames we
    // hold: `audio_buffer_to_f32` interleaved them at the decoder's channel
    // count, so anything else would de-interleave them wrongly. The container is
    // not merely silent about compressed tracks, it can be wrong about them --
    // an ALAC sample entry written by AVFoundation carries a legacy 44100 Hz /
    // 2-channel placeholder while the true 16000 Hz / 1-channel values live in
    // the ALAC magic cookie that only the decoder reads (verified against
    // afconvert output, 2026-08-19). Trusting the placeholder would resample
    // 16 kHz speech as if it were 44.1 kHz and hand Whisper gibberish. The
    // container values remain the fallback for when nothing decoded at all.
    let (channels, sample_rate) = match decoded_spec {
        Some((decoded_channels, decoded_rate)) => {
            if matches!(declared_channels, Some(c) if c != decoded_channels) {
                tracing::warn!(
                    ?declared_channels,
                    decoded_channels,
                    "container disagrees with decoder about channel count, trusting decoder"
                );
            }
            let sample_rate = if decoded_rate > 0 {
                if matches!(declared_sample_rate, Some(r) if r != decoded_rate) {
                    tracing::warn!(
                        ?declared_sample_rate,
                        decoded_rate,
                        "container disagrees with decoder about sample rate, trusting decoder"
                    );
                }
                decoded_rate
            } else {
                declared_sample_rate
                    .context("No sample rate from either the container or the decoder")?
            };
            (decoded_channels, sample_rate)
        }
        None => {
            // Nothing decoded, so there is no authority but the container.
            let channels = declared_channels.context(
                "No channel information from either the container or the decoder \
                 (the audio track produced no decodable frames)",
            )?;
            let sample_rate = declared_sample_rate.context("No sample rate in audio track")?;
            (channels, sample_rate)
        }
    };

    tracing::debug!(sample_rate, channels, "audio format resolved");

    let mono_data = if channels > 1 {
        tracing::debug!(channels, "converting to mono");
        convert_to_mono(&pcm_data, channels)
    } else {
        pcm_data
    };

    let resampled = if sample_rate != 16000 {
        tracing::debug!(from_rate = sample_rate, to_rate = 16000, "resampling audio");
        resample_audio(&mono_data, sample_rate, 16000)?
    } else {
        mono_data
    };

    if tracing::enabled!(tracing::Level::DEBUG) {
        if !resampled.is_empty() {
            let max_abs = resampled.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
            let mean_abs = resampled.iter().map(|s| s.abs()).sum::<f32>() / resampled.len() as f32;
            let rms =
                (resampled.iter().map(|s| s * s).sum::<f32>() / resampled.len() as f32).sqrt();
            tracing::debug!(
                output_samples = resampled.len(),
                max_abs,
                mean_abs,
                rms,
                "audio decoding complete with PCM stats"
            );
        } else {
            tracing::debug!(output_samples = 0, "audio decoding complete (empty)");
        }
    }

    Ok(resampled)
}

/// True only when decoded audio contains samples and every decoded sample is
/// exactly zero. This is a no-inference fast path for digital silence, not a
/// loudness threshold; quiet speech and low-level noise continue to Whisper.
fn is_exact_digital_silence(samples: &[f32]) -> bool {
    !samples.is_empty() && samples.iter().all(|sample| *sample == 0.0)
}

fn audio_buffer_to_f32(buffer: &AudioBufferRef) -> Vec<f32> {
    let num_channels = buffer.spec().channels.count();
    let num_frames = buffer.frames();
    let mut samples = Vec::with_capacity(num_frames * num_channels);

    match buffer {
        AudioBufferRef::F32(buf) => {
            for frame_idx in 0..num_frames {
                for ch_idx in 0..num_channels {
                    samples.push(buf.chan(ch_idx)[frame_idx]);
                }
            }
        }
        AudioBufferRef::S16(buf) => {
            for frame_idx in 0..num_frames {
                for ch_idx in 0..num_channels {
                    samples.push(buf.chan(ch_idx)[frame_idx] as f32 / 32768.0);
                }
            }
        }
        AudioBufferRef::S32(buf) => {
            for frame_idx in 0..num_frames {
                for ch_idx in 0..num_channels {
                    samples.push(buf.chan(ch_idx)[frame_idx] as f32 / 2147483648.0);
                }
            }
        }
        AudioBufferRef::F64(buf) => {
            for frame_idx in 0..num_frames {
                for ch_idx in 0..num_channels {
                    samples.push(buf.chan(ch_idx)[frame_idx] as f32);
                }
            }
        }
        _ => {
            tracing::warn!("Unsupported audio buffer format, returning silence");
        }
    }

    samples
}

fn convert_to_mono(data: &[f32], channels: usize) -> Vec<f32> {
    if channels == 1 {
        return data.to_vec();
    }

    let frames = data.len() / channels;
    let mut mono = Vec::with_capacity(frames);

    for frame_idx in 0..frames {
        let mut sum = 0.0;
        for ch in 0..channels {
            sum += data[frame_idx * channels + ch];
        }
        mono.push(sum / channels as f32);
    }

    mono
}

fn resample_audio(data: &[f32], from_rate: u32, to_rate: u32) -> Result<Vec<f32>> {
    use rubato::{
        Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
    };

    if from_rate == to_rate {
        return Ok(data.to_vec());
    }

    tracing::debug!(
        from_rate,
        to_rate,
        input_samples = data.len(),
        "resampling audio"
    );

    let params = SincInterpolationParameters {
        sinc_len: 256,
        f_cutoff: 0.95,
        interpolation: SincInterpolationType::Linear,
        oversampling_factor: 256,
        window: WindowFunction::BlackmanHarris2,
    };

    let mut resampler = SincFixedIn::<f32>::new(
        to_rate as f64 / from_rate as f64,
        2.0,
        params,
        data.len(),
        1,
    )?;

    let waves_in = vec![data.to_vec()];
    let waves_out = resampler.process(&waves_in, None)?;

    tracing::debug!(output_samples = waves_out[0].len(), "resampling complete");
    Ok(waves_out[0].clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    use test_case::test_case;

    const TS: u32 = 50364; // A timestamp token for tests

    // detect_repetition_impl tests
    // sample_begin=3 means tokens[0..3] are SOT, language, transcribe
    // timestamp_begin=50364 means tokens >= 50364 are timestamps

    #[test_case(&[0, 1, 2, 10, 10, 10], Some(4) ; "single token repeated 3x")]
    #[test_case(&[0, 1, 2, 10, 10], None ; "single token repeated 2x not enough")]
    #[test_case(&[0, 1, 2, 10, 20, 30, 10, 20, 30], None ; "3-token pattern repeated 2x not enough")]
    #[test_case(&[0, 1, 2, 10, 20, 30, 40, 50, 10, 20, 30, 40, 50], Some(8) ; "5-token pattern repeated 2x")]
    #[test_case(&[0, 1, 2, 10, 20, 10, 20, 10, 20], Some(5) ; "2-token pattern repeated 3x")]
    #[test_case(&[0, 1, 2, 10, 20, 30, 40, 10, 20, 30, 40], None ; "4-token pattern repeated 2x not enough")]
    #[test_case(&[0, 1, 2, 10, 99, 20, 10, 99, 20], None ; "non-adjacent same tokens no trigger")]
    fn test_detect_repetition_no_timestamps(tokens: &[u32], expected: Option<usize>) {
        assert_eq!(detect_repetition_impl(tokens, 3, 50364), expected);
    }

    #[test_case(
        &[0, 1, 2, TS, 10, 20, 30, TS+1, TS+2, 10, 20, 30, TS+3],
        None ;
        "phrase 3 tokens with timestamps 2x not enough"
    )]
    #[test_case(
        &[0, 1, 2, TS, 10, 10, 10, TS+1],
        Some(5) ;
        "single token 3x with surrounding timestamps"
    )]
    #[test_case(
        &[0, 1, 2, TS, 10, 20, TS+1, TS+2, 10, 20, TS+3, TS+4, 10, 20, TS+5],
        Some(8) ;
        "2-token pattern 3x with timestamps interleaved"
    )]
    fn test_detect_repetition_with_timestamps(tokens: &[u32], expected: Option<usize>) {
        assert_eq!(detect_repetition_impl(tokens, 3, 50364), expected);
    }

    // Real example from logs: phrase repeated 3x with timestamps
    #[test]
    fn test_detect_repetition_real_example() {
        let tokens: Vec<u32> = vec![
            0, 1, 2, // SOT, lang, transcribe (indices 0-2)
            50364, 286, 500, 380, 458, 983, 309, 311, 18617, 2564, 13, // first phrase + ts
            50450, 50475, 286, 500, 380, 458, 983, 309, 311, 18617, 2564,
            13, // second phrase + ts
            50550, 50551, 286, 500, 380, 458, 983, 309, 311, 18617, 2564,
            13, // third phrase + ts
        ];
        // Text tokens are: 286, 500, 380, 458, 983, 309, 311, 18617, 2564, 13 (10 tokens)
        // Repeated 3 times, should trigger
        let result = detect_repetition_impl(&tokens, 3, 50364);
        assert!(result.is_some(), "Should detect repetition in real example");
    }

    #[test]
    fn test_no_false_positive_on_dog_sentences() {
        // "I saw a dog. I liked the dog. I gave the dog food."
        // dog=100, other tokens are different
        let tokens: Vec<u32> = vec![
            0, 1, 2, 10, 11, 12, 100, 13, // I saw a dog.
            20, 21, 22, 100, 23, // I liked the dog.
            30, 31, 32, 100, 33, // I gave the dog food.
        ];
        assert_eq!(detect_repetition_impl(&tokens, 3, 50364), None);
    }

    // deduplicate_text tests
    #[test_case("", "" ; "empty")]
    #[test_case("   ", "" ; "whitespace")]
    #[test_case("I went to the store. Then I came home.", "I went to the store. Then I came home." ; "no repetition")]
    #[test_case(
        "I could build a record mode. I could build a record mode. I could build a record mode.",
        "I could build a record mode." ;
        "single sentence 3x"
    )]
    #[test_case(
        "Yeah I was thinking about that. Yeah I was thinking about that.",
        "Yeah I was thinking about that." ;
        "single sentence 2x"
    )]
    #[test_case(
        "Who works for Flux? Who works for Flux? Who works for Flux?",
        "Who works for Flux?" ;
        "question marks"
    )]
    #[test_case("Stop! Stop! Stop!", "Stop!" ; "exclamation marks")]
    #[test_case("hello hello hello hello", "hello hello hello hello" ; "no sentence boundaries")]
    fn test_deduplicate_text(input: &str, expected: &str) {
        assert_eq!(deduplicate_text(input), expected);
    }

    #[test_case("Hello. World. Foo.", vec!["Hello. ", "World. ", "Foo."] ; "basic")]
    #[test_case("Hello. World", vec!["Hello. ", "World"] ; "trailing fragment")]
    #[test_case("Really? Yes! Ok.", vec!["Really? ", "Yes! ", "Ok."] ; "mixed punctuation")]
    fn test_split_into_sentences(input: &str, expected: Vec<&str>) {
        assert_eq!(split_into_sentences(input), expected);
    }

    /// Every entry in the model table must have a downloadable-by-policy URL
    /// and a well-formed digest pin — a malformed entry would brick that
    /// model's install path at runtime.
    #[test]
    fn test_model_table_urls_and_digests_are_valid() {
        for model in available_models() {
            crate::download_manager::validate_download_url(model.url)
                .unwrap_or_else(|e| panic!("model '{}' URL rejected: {e}", model.id));
            assert_eq!(
                model.sha256.len(),
                64,
                "model '{}' sha256 must be 64 hex chars",
                model.id
            );
            assert!(
                model
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "model '{}' sha256 must be lowercase hex",
                model.id
            );
        }
    }

    // ---- audio decoding ----
    //
    // These read real encoder output (see testdata/README.md). A hand-built
    // fixture cannot exercise the bug they guard: the defect was that a
    // container which declares *no* channel count was rejected before the
    // decoder -- the only component that can read the count out of the codec's
    // own config -- was ever built.

    const WAV_MONO: &[u8] = include_bytes!("testdata/speech_mono_16k.wav");
    const AAC_MONO: &[u8] = include_bytes!("testdata/speech_mono_16k_aac.m4a");
    const AAC_STEREO: &[u8] = include_bytes!("testdata/speech_stereo_16k_aac.m4a");
    const ALAC_MONO: &[u8] = include_bytes!("testdata/speech_mono_16k_alac.m4a");

    fn pcm16_mono_wav(samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_len as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes()); // byte rate
        wav.extend_from_slice(&2u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav
    }

    #[test]
    fn exact_silence_detection_uses_decoded_samples_without_thresholding() {
        let silence_wav = pcm16_mono_wav(&vec![0; 4 * 16_000]);
        let silence = decode_audio_simple(&silence_wav).expect("valid silent WAV should decode");
        assert_eq!(silence.len(), 4 * 16_000);
        assert!(is_exact_digital_silence(&silence));

        let mut tiny_signal = vec![0; 4 * 16_000];
        tiny_signal[32_000] = 1;
        let non_silence_wav = pcm16_mono_wav(&tiny_signal);
        let non_silence = decode_audio_simple(&non_silence_wav)
            .expect("valid WAV with a nonzero sample should decode");
        assert!(!is_exact_digital_silence(&non_silence));
        assert!(non_silence.iter().any(|sample| *sample != 0.0));
    }

    #[test]
    fn exact_silence_detection_rejects_empty_and_preserves_signed_zero() {
        assert!(!is_exact_digital_silence(&[]));
        assert!(is_exact_digital_silence(&[0.0, -0.0, 0.0]));
        assert!(!is_exact_digital_silence(&[f32::from_bits(1)]));
    }

    /// What the container alone says, before any decoder exists. This is the
    /// exact information the old guard had to work with.
    fn container_metadata(audio: &[u8]) -> (Option<usize>, Option<u32>) {
        let mss = MediaSourceStream::new(Box::new(Cursor::new(audio.to_vec())), Default::default());
        let probed = symphonia::default::get_probe()
            .format(
                &Hint::new(),
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .expect("fixture should probe");
        let params = &probed
            .format
            .default_track()
            .expect("fixture has a track")
            .codec_params;
        let channels = params
            .channels
            .map(|c| c.count())
            .or_else(|| params.channel_layout.map(|l| l.into_channels().count()));
        (channels, params.sample_rate)
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().map(|s| s.abs()).fold(0.0f32, f32::max)
    }

    /// The precondition of the bug: MP4/M4A says nothing about channels for a
    /// compressed track, while WAV does. If this ever stops holding, the
    /// regression tests below stop testing anything.
    #[test]
    fn compressed_m4a_declares_no_channel_count_but_wav_does() {
        assert_eq!(
            container_metadata(WAV_MONO).0,
            Some(1),
            "WAV should declare its channel count in the container"
        );
        for (name, bytes) in [
            ("aac", AAC_MONO),
            ("aac stereo", AAC_STEREO),
            ("alac", ALAC_MONO),
        ] {
            assert_eq!(
                container_metadata(bytes).0,
                None,
                "{name} in M4A is expected to declare no channel count at the container level"
            );
        }
    }

    /// The regression. On the old code this returned
    /// "No channel information in audio track (neither channels nor
    /// channel_layout)" for a file that decodes perfectly.
    #[test]
    fn decodes_aac_in_m4a() {
        let samples = decode_audio_simple(AAC_MONO).expect("AAC-LC in M4A should decode");
        let wav = decode_audio_simple(WAV_MONO).expect("WAV should decode");

        assert!(!samples.is_empty(), "AAC decode produced no samples");
        assert!(peak(&samples) > 0.01, "AAC decode produced silence");

        // AAC carries encoder priming, so it runs slightly long; it must not
        // run short, and must not be off by a resampling factor.
        let ratio = samples.len() as f64 / wav.len() as f64;
        assert!(
            (0.98..1.15).contains(&ratio),
            "AAC length {} vs WAV length {} (ratio {ratio:.3}) - wrong sample rate or channel count",
            samples.len(),
            wav.len()
        );
    }

    /// ALAC is lossless, so it must reproduce the WAV's sample count exactly.
    /// This also pins the sample rate: AVFoundation writes a legacy 44100 Hz
    /// placeholder into the ALAC sample entry while the true rate lives in the
    /// magic cookie, and believing the placeholder resamples the audio to 36%
    /// of its true length.
    #[test]
    fn decodes_alac_in_m4a_at_its_true_sample_rate() {
        assert_eq!(
            container_metadata(ALAC_MONO).1,
            Some(44100),
            "this fixture is only interesting because the container misreports the rate"
        );

        let samples = decode_audio_simple(ALAC_MONO).expect("ALAC in M4A should decode");
        let wav = decode_audio_simple(WAV_MONO).expect("WAV should decode");

        assert!(peak(&samples) > 0.01, "ALAC decode produced silence");
        assert_eq!(
            samples.len(),
            wav.len(),
            "lossless ALAC should yield exactly as many 16 kHz samples as the WAV"
        );
    }

    /// Container metadata is still consulted first and the paths that had it
    /// are unchanged: mono and stereo WAV both land on the same mono sample
    /// count, so the stereo de-interleave still runs at the right stride.
    #[test]
    fn mono_and_stereo_produce_matching_sample_counts() {
        let wav = decode_audio_simple(WAV_MONO).expect("mono WAV should decode");
        let aac_mono = decode_audio_simple(AAC_MONO).expect("mono AAC should decode");
        let aac_stereo = decode_audio_simple(AAC_STEREO).expect("stereo AAC should decode");

        assert_eq!(
            aac_mono.len(),
            aac_stereo.len(),
            "stereo should downmix to the same number of mono samples as the mono encode"
        );
        assert!(
            peak(&aac_stereo) > 0.01,
            "stereo AAC decode produced silence"
        );

        // A channel count taken from the decoder rather than the container must
        // not corrupt the de-interleave: a stride of 1 where 2 was correct
        // would leave twice as many samples.
        let ratio = aac_stereo.len() as f64 / wav.len() as f64;
        assert!(
            (0.98..1.15).contains(&ratio),
            "stereo AAC downmix length {} vs mono WAV {} (ratio {ratio:.3})",
            aac_stereo.len(),
            wav.len()
        );
    }

    /// Widening the guard must not turn undecodable input into silent success.
    #[test]
    fn undecodable_input_still_errors() {
        let err = decode_audio_simple(b"this is not audio, not even a little").unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Failed to probe audio format"),
            "unhelpful error for garbage input: {msg}"
        );

        // A truncated but well-formed header is the nastier case: it must not
        // come back as an empty-but-successful transcript source.
        let truncated = &AAC_MONO[..64];
        assert!(
            decode_audio_simple(truncated).is_err(),
            "a truncated M4A should not decode successfully"
        );
    }
}
