//! NVIDIA Parakeet TDT 0.6B (v2, int8) speech recognition through sherpa-onnx,
//! with Moonshine kept as the fallback.
//!
//! Why: on a 65-utterance synthetic set (assistant commands, numbers, coined
//! product names, analytics vocabulary, long turns) Parakeet scored about 5%
//! word error against Moonshine tiny's 9%, kept every word of speech buried in
//! noise where Moonshine returns an EMPTY transcript, and decodes a full 60 s
//! capture in one pass. It costs ~410 MB on disk and ~1 GB resident, so the
//! app provisions it like the wake-word model and falls back to the installed
//! Moonshine whenever it is absent or fails to load.
//!
//! Contextual biasing: sherpa-onnx can bias NeMo transducers toward a hotword
//! list (modified beam search). The owner's names come from the runtime entity
//! list the voice socket already loads; [`persist_bias_terms`] writes them to
//! a per-user file OUTSIDE the repository and OUTSIDE the logs, and the
//! recognizer reads it when the daemon next starts (sherpa fixes hotwords at
//! recognizer construction).

use super::provider::{SpeechToText, SttConfig};
use super::sherpa_backend::{SherpaMoonshineStt, VoiceModelPaths};
use anyhow::Context;
use sherpa_onnx::{
    OfflineModelConfig, OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Pinned release asset (k2-fsa/sherpa-onnx `asr-models`, CC-BY-4.0 weights).
/// SHA-256 checked 2026-12-17 against the release API digest AND an
/// independent hash of the downloaded bytes.
pub const PARAKEET_MODEL_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2";
pub const PARAKEET_MODEL_SHA256: &str =
    "6fc4426b54aa549a0019b8a75b8dea59164e71790a37ac56a045ad57f915f714";
pub const PARAKEET_MODEL_BYTES: u64 = 482_440_461;
/// DownloadManager key for the Parakeet download.
pub const PARAKEET_DOWNLOAD_ID: &str = "stt-parakeet";
/// Directory name inside the tarball (and under the voice models dir).
pub const PARAKEET_DIR_NAME: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8";
/// Opt out of the automatic Parakeet download (the model stays Moonshine).
pub const PARAKEET_OPT_OUT_ENV: &str = "PERMAGENT_NO_STT_UPGRADE";

/// Hotword score. Measured on the synthetic set: 2 barely moves coined names,
/// 3.5 to 4 fixes them without side effects, 7 makes the decoder repeat the
/// bias word.
const BIAS_SCORE: f32 = 3.5;
/// More hotwords than this slows beam search and raises false triggers.
const MAX_BIAS_TERMS: usize = 300;
/// A single capture decodes in one pass up to this length (the daemon's
/// capture cap is 60 s); anything longer is cut at the quietest frame.
const MAX_SINGLE_PASS_SECS: f32 = 90.0;

/// Where the Parakeet model files live.
#[derive(Clone, Debug)]
pub struct ParakeetModelPaths {
    pub model_dir: PathBuf,
}

impl ParakeetModelPaths {
    /// Next to the Moonshine directory in the existing voice model store.
    pub fn beside(moonshine_dir: &Path) -> Self {
        Self {
            model_dir: moonshine_dir
                .parent()
                .unwrap_or(moonshine_dir)
                .join(PARAKEET_DIR_NAME),
        }
    }

    pub fn default_paths() -> Self {
        Self::beside(&VoiceModelPaths::default_paths().stt_model_dir)
    }

    pub fn tarball_path(&self) -> PathBuf {
        self.model_dir
            .parent()
            .unwrap_or(&self.model_dir)
            .join(format!("{PARAKEET_DIR_NAME}.tar.bz2"))
    }

    pub fn models_exist(&self) -> bool {
        [
            "encoder.int8.onnx",
            "decoder.int8.onnx",
            "joiner.int8.onnx",
            "tokens.txt",
        ]
        .iter()
        .all(|f| self.model_dir.join(f).exists())
    }

    /// Per-user bias files live beside the model store, never in the repo.
    pub fn bias_dir(&self) -> PathBuf {
        self.model_dir
            .parent()
            .unwrap_or(&self.model_dir)
            .join("stt-bias")
    }
}

/// Unpack the downloaded tarball into the voice model store, then delete it.
pub fn install_from_tarball(paths: &ParakeetModelPaths) -> anyhow::Result<()> {
    let tarball = paths.tarball_path();
    let dest = paths
        .model_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("model dir has no parent"))?;
    let file =
        std::fs::File::open(&tarball).with_context(|| format!("open {}", tarball.display()))?;
    let decoder = bzip2::read::BzDecoder::new(std::io::BufReader::new(file));
    let mut archive = tar::Archive::new(decoder);
    archive
        .unpack(dest)
        .with_context(|| format!("extract {} into {}", tarball.display(), dest.display()))?;
    if !paths.models_exist() {
        anyhow::bail!(
            "Parakeet tarball extracted but expected files are missing in {}",
            paths.model_dir.display()
        );
    }
    let _ = std::fs::remove_file(&tarball);
    Ok(())
}

// ── contextual biasing ────────────────────────────────────────────────────

/// Choose the names worth biasing toward: short phrases of letters, digits,
/// hyphens and apostrophes, deduplicated case-insensitively, longest first
/// (long names are the ones a recognizer splits into pieces) and capped.
pub fn select_bias_terms<I, S>(names: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = std::collections::HashSet::new();
    let mut terms: Vec<String> = Vec::new();
    for raw in names {
        let name = raw
            .as_ref()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let chars = name.chars().count();
        if !(4..=32).contains(&chars) || name.split(' ').count() > 3 {
            continue;
        }
        if !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\''))
        {
            continue;
        }
        if !name.chars().any(|c| c.is_alphabetic()) {
            continue;
        }
        if seen.insert(name.to_lowercase()) {
            terms.push(name);
        }
    }
    terms.sort_by(|a, b| {
        b.chars()
            .count()
            .cmp(&a.chars().count())
            .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });
    terms.truncate(MAX_BIAS_TERMS);
    terms
}

/// sherpa-onnx's hotword encoder wants `token score` lines for the model's
/// BPE vocabulary, and Parakeet's release ships none. Derive it from
/// `tokens.txt` deterministically: longer pieces score higher, so a name is
/// split into few, long pieces; control tokens score zero.
pub fn bpe_vocab_from_tokens(tokens_txt: &str) -> String {
    let mut out = String::new();
    for line in tokens_txt.lines() {
        let Some(token) = line.split_whitespace().next() else {
            continue;
        };
        let score = if token.starts_with('<') && token.ends_with('>') {
            0.0
        } else {
            token.trim_start_matches('\u{2581}').chars().count() as f32 - 12.0
        };
        out.push_str(&format!("{token}\t{score}\n"));
    }
    out
}

/// The two files sherpa needs for biasing.
#[derive(Clone, Debug)]
pub struct BiasFiles {
    pub hotwords: PathBuf,
    pub bpe_vocab: PathBuf,
}

impl BiasFiles {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            hotwords: dir.join("hotwords.txt"),
            bpe_vocab: dir.join("bpe.vocab"),
        }
    }

    pub fn exist(&self) -> bool {
        std::fs::metadata(&self.hotwords).is_ok_and(|m| m.len() > 0) && self.bpe_vocab.exists()
    }
}

/// Write the hotword list and derived vocabulary. Returns how many terms were
/// written; leaves the files untouched when nothing changed.
pub fn write_bias_files(paths: &ParakeetModelPaths, names: &[String]) -> anyhow::Result<usize> {
    let terms = select_bias_terms(names);
    if terms.is_empty() {
        return Ok(0);
    }
    let dir = paths.bias_dir();
    std::fs::create_dir_all(&dir)?;
    let files = BiasFiles::in_dir(&dir);
    let body = terms.join("\n") + "\n";
    if std::fs::read_to_string(&files.hotwords).ok().as_deref() != Some(body.as_str()) {
        std::fs::write(&files.hotwords, body)?;
    }
    let tokens = std::fs::read_to_string(paths.model_dir.join("tokens.txt"))
        .context("read Parakeet tokens.txt")?;
    let vocab = bpe_vocab_from_tokens(&tokens);
    if std::fs::read_to_string(&files.bpe_vocab).ok().as_deref() != Some(vocab.as_str()) {
        std::fs::write(&files.bpe_vocab, vocab)?;
    }
    Ok(terms.len())
}

/// Persist the runtime entity names for the next recognizer start. A no-op
/// when Parakeet is not installed. Never logs the names.
pub fn persist_bias_terms(moonshine_dir: &Path, names: &[String]) {
    let paths = ParakeetModelPaths::beside(moonshine_dir);
    if !paths.models_exist() {
        return;
    }
    match write_bias_files(&paths, names) {
        Ok(count) => tracing::debug!(
            target: "permagentd::voice",
            count,
            "STT bias terms saved for the next start"
        ),
        Err(error) => tracing::warn!(
            target: "permagentd::voice",
            "could not save STT bias terms: {error}"
        ),
    }
}

// ── the recognizer ────────────────────────────────────────────────────────

/// Parakeet TDT offline recognizer.
pub struct SherpaParakeetStt {
    recognizer: OfflineRecognizer,
    biased: bool,
}

impl SherpaParakeetStt {
    pub fn new(
        paths: &ParakeetModelPaths,
        num_threads: i32,
        bias: Option<&BiasFiles>,
    ) -> anyhow::Result<Self> {
        let dir = &paths.model_dir;
        let path = |f: &str| Some(dir.join(f).to_string_lossy().into_owned());
        let mut model_config = OfflineModelConfig {
            transducer: OfflineTransducerModelConfig {
                encoder: path("encoder.int8.onnx"),
                decoder: path("decoder.int8.onnx"),
                joiner: path("joiner.int8.onnx"),
            },
            tokens: path("tokens.txt"),
            num_threads,
            model_type: Some("nemo_transducer".into()),
            ..Default::default()
        };
        let mut config = OfflineRecognizerConfig::default();
        if let Some(bias) = bias {
            model_config.modeling_unit = Some("bpe".into());
            model_config.bpe_vocab = Some(bias.bpe_vocab.to_string_lossy().into_owned());
            config.decoding_method = Some("modified_beam_search".into());
            config.max_active_paths = 4;
            config.hotwords_file = Some(bias.hotwords.to_string_lossy().into_owned());
            config.hotwords_score = BIAS_SCORE;
        }
        config.model_config = model_config;
        let recognizer =
            OfflineRecognizer::create(&config).context("Failed to create Parakeet recognizer")?;
        Ok(Self {
            recognizer,
            biased: bias.is_some(),
        })
    }

    pub fn is_biased(&self) -> bool {
        self.biased
    }

    fn decode(&self, samples: &[f32], sample_rate: u32) -> anyhow::Result<String> {
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(sample_rate as i32, samples);
        self.recognizer.decode(&stream);
        let result = stream
            .get_result()
            .context("Parakeet: failed to get recognition result")?;
        Ok(result.text.trim().to_string())
    }
}

impl SpeechToText for SherpaParakeetStt {
    fn transcribe(
        &self,
        samples: &[f32],
        sample_rate: u32,
        _config: &SttConfig,
    ) -> anyhow::Result<String> {
        let ranges = super::sherpa_backend::segment_ranges_with(
            samples,
            sample_rate,
            MAX_SINGLE_PASS_SECS,
            MAX_SINGLE_PASS_SECS,
        );
        if ranges.len() <= 1 {
            return self.decode(samples, sample_rate);
        }
        let mut parts = Vec::with_capacity(ranges.len());
        for range in ranges {
            let text = self.decode(&samples[range], sample_rate)?;
            if !text.is_empty() {
                parts.push(text);
            }
        }
        Ok(parts.join(" "))
    }
}

// ── fallback ──────────────────────────────────────────────────────────────

/// Loads the Moonshine recognizer on first use, so a healthy Parakeet never
/// pays for a second resident model.
pub struct LazyMoonshine {
    dir: PathBuf,
    threads: i32,
    cell: OnceLock<Option<Arc<SherpaMoonshineStt>>>,
}

impl LazyMoonshine {
    pub fn new(dir: PathBuf, threads: i32) -> Self {
        Self {
            dir,
            threads,
            cell: OnceLock::new(),
        }
    }
}

impl SpeechToText for LazyMoonshine {
    fn transcribe(
        &self,
        samples: &[f32],
        sample_rate: u32,
        config: &SttConfig,
    ) -> anyhow::Result<String> {
        let loaded = self.cell.get_or_init(|| {
            if !self.dir.join("tokens.txt").exists() {
                return None;
            }
            match SherpaMoonshineStt::new(&self.dir, self.threads) {
                Ok(stt) => {
                    tracing::info!(target: "permagentd::voice", "STT fallback loaded: Moonshine");
                    Some(Arc::new(stt))
                }
                Err(error) => {
                    tracing::warn!(target: "permagentd::voice", "STT fallback load failed: {error}");
                    None
                }
            }
        });
        match loaded {
            Some(stt) => stt.transcribe(samples, sample_rate, config),
            None => anyhow::bail!("fallback speech recognizer is not available"),
        }
    }
}

/// Primary recognizer with a fallback for errors and for EMPTY results on
/// audio that clearly carries signal.
pub struct FallbackStt {
    primary: Arc<dyn SpeechToText>,
    fallback: Arc<dyn SpeechToText>,
}

impl FallbackStt {
    pub fn new(primary: Arc<dyn SpeechToText>, fallback: Arc<dyn SpeechToText>) -> Self {
        Self { primary, fallback }
    }
}

impl SpeechToText for FallbackStt {
    fn transcribe(
        &self,
        samples: &[f32],
        sample_rate: u32,
        config: &SttConfig,
    ) -> anyhow::Result<String> {
        match self.primary.transcribe(samples, sample_rate, config) {
            Ok(text) if !text.is_empty() => Ok(text),
            Ok(empty) => {
                if has_speech_level_signal(samples, sample_rate) {
                    if let Ok(text) = self.fallback.transcribe(samples, sample_rate, config) {
                        return Ok(text);
                    }
                }
                Ok(empty)
            }
            Err(error) => {
                tracing::warn!(
                    target: "permagentd::voice",
                    "primary STT failed, using fallback: {error}"
                );
                self.fallback
                    .transcribe(samples, sample_rate, config)
                    .or(Err(error))
            }
        }
    }
}

/// Build the batch recognizer: Parakeet (biased when a hotword list exists)
/// with lazy Moonshine behind it, or Moonshine alone when Parakeet is absent
/// or will not load. Returns a label for the log.
pub fn build_batch_stt(
    moonshine: &VoiceModelPaths,
    num_threads: i32,
) -> anyhow::Result<(Arc<dyn SpeechToText>, &'static str)> {
    let paths = ParakeetModelPaths::beside(&moonshine.stt_model_dir);
    if paths.models_exist() {
        let bias = BiasFiles::in_dir(&paths.bias_dir());
        let bias = bias.exist().then_some(bias);
        let loaded = match SherpaParakeetStt::new(&paths, num_threads, bias.as_ref()) {
            Ok(stt) => Ok(stt),
            // A bad hotword file must never cost the better model.
            Err(error) if bias.is_some() => {
                tracing::warn!(
                    target: "permagentd::voice",
                    "Parakeet with biasing failed ({error}); retrying without"
                );
                SherpaParakeetStt::new(&paths, num_threads, None)
            }
            Err(error) => Err(error),
        };
        match loaded {
            Ok(parakeet) => {
                let label = if parakeet.is_biased() {
                    "Parakeet TDT 0.6B (biased)"
                } else {
                    "Parakeet TDT 0.6B"
                };
                let fallback: Arc<dyn SpeechToText> = Arc::new(LazyMoonshine::new(
                    moonshine.stt_model_dir.clone(),
                    num_threads,
                ));
                return Ok((
                    Arc::new(FallbackStt::new(Arc::new(parakeet), fallback)),
                    label,
                ));
            }
            Err(error) => {
                tracing::warn!(
                    target: "permagentd::voice",
                    "Parakeet failed to load, using Moonshine: {error}"
                );
            }
        }
    }
    let moonshine_stt = SherpaMoonshineStt::new(&moonshine.stt_model_dir, num_threads)?;
    Ok((Arc::new(moonshine_stt), "Moonshine"))
}

// ── signal helpers ────────────────────────────────────────────────────────

/// RMS above which a capture counts as carrying speech-level signal, and the
/// shortest capture worth a second attempt.
const SPEECH_LEVEL_RMS: f32 = 0.004;
const MIN_RETRY_SECS: f32 = 0.4;

/// True when the audio is long and loud enough that an empty transcript is a
/// recognizer miss rather than silence.
pub fn has_speech_level_signal(samples: &[f32], sample_rate: u32) -> bool {
    if sample_rate == 0 || (samples.len() as f32) < MIN_RETRY_SECS * sample_rate as f32 {
        return false;
    }
    let energy: f64 = samples.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
    ((energy / samples.len() as f64).sqrt() as f32) >= SPEECH_LEVEL_RMS
}

/// 3-sample median filter: removes isolated clicks and pops while leaving
/// speech (which is smooth over three samples at 16 kHz) essentially intact.
pub fn despike_median3(samples: &[f32]) -> Vec<f32> {
    let n = samples.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let a = samples[i.saturating_sub(1)];
        let b = samples[i];
        let c = samples[(i + 1).min(n - 1)];
        // median of three without sorting
        out.push(a.max(b).min(a.min(b).max(c)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixed {
        reply: Result<&'static str, &'static str>,
        calls: AtomicUsize,
    }

    impl Fixed {
        fn ok(text: &'static str) -> Arc<Self> {
            Arc::new(Self {
                reply: Ok(text),
                calls: AtomicUsize::new(0),
            })
        }
        fn err() -> Arc<Self> {
            Arc::new(Self {
                reply: Err("boom"),
                calls: AtomicUsize::new(0),
            })
        }
    }

    impl SpeechToText for Fixed {
        fn transcribe(&self, _: &[f32], _: u32, _: &SttConfig) -> anyhow::Result<String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.reply
                .map(str::to_string)
                .map_err(|e| anyhow::anyhow!(e))
        }
    }

    fn tone(secs: f32, amp: f32) -> Vec<f32> {
        (0..(16_000.0 * secs) as usize)
            .map(|i| amp * (i as f32 * 0.05).sin())
            .collect()
    }

    #[test]
    fn an_empty_primary_result_on_loud_audio_asks_the_fallback() {
        let primary = Fixed::ok("");
        let fallback = Fixed::ok("open the dashboard");
        let stt = FallbackStt::new(primary.clone(), fallback.clone());
        let text = stt
            .transcribe(&tone(1.5, 0.2), 16_000, &SttConfig::default())
            .unwrap();
        assert_eq!(text, "open the dashboard");
        assert_eq!(fallback.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn silence_and_blips_do_not_wake_the_fallback() {
        let fallback = Fixed::ok("hallucination");
        let stt = FallbackStt::new(Fixed::ok(""), fallback.clone());
        assert_eq!(
            stt.transcribe(&vec![0.0; 32_000], 16_000, &SttConfig::default())
                .unwrap(),
            ""
        );
        assert_eq!(
            stt.transcribe(&tone(0.2, 0.3), 16_000, &SttConfig::default())
                .unwrap(),
            ""
        );
        assert_eq!(fallback.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_primary_error_falls_back_and_a_double_failure_reports_the_first_error() {
        let stt = FallbackStt::new(Fixed::err(), Fixed::ok("recovered"));
        assert_eq!(
            stt.transcribe(&tone(1.0, 0.2), 16_000, &SttConfig::default())
                .unwrap(),
            "recovered"
        );
        let stt = FallbackStt::new(Fixed::err(), Fixed::err());
        let error = stt
            .transcribe(&tone(1.0, 0.2), 16_000, &SttConfig::default())
            .unwrap_err();
        assert!(error.to_string().contains("boom"));
    }

    #[test]
    fn a_good_primary_result_never_touches_the_fallback() {
        let fallback = Fixed::ok("other");
        let stt = FallbackStt::new(Fixed::ok("hello there"), fallback.clone());
        assert_eq!(
            stt.transcribe(&tone(1.0, 0.2), 16_000, &SttConfig::default())
                .unwrap(),
            "hello there"
        );
        assert_eq!(fallback.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn despiking_removes_clicks_and_keeps_the_signal() {
        let clean = tone(0.5, 0.2);
        let mut noisy = clean.clone();
        for i in (7..noisy.len()).step_by(41) {
            noisy[i] += if i % 2 == 0 { 0.9 } else { -0.9 };
        }
        let cleaned = despike_median3(&noisy);
        let err_before: f32 = noisy
            .iter()
            .zip(&clean)
            .map(|(a, b)| (a - b).abs())
            .sum::<f32>()
            / clean.len() as f32;
        let err_after: f32 = cleaned
            .iter()
            .zip(&clean)
            .map(|(a, b)| (a - b).abs())
            .sum::<f32>()
            / clean.len() as f32;
        assert!(err_after < err_before / 10.0, "{err_before} -> {err_after}");
        assert_eq!(despike_median3(&[]).len(), 0);
        assert_eq!(despike_median3(&[0.5]), vec![0.5]);
    }

    #[test]
    fn speech_level_detection_ignores_short_and_quiet_audio() {
        assert!(has_speech_level_signal(&tone(1.0, 0.1), 16_000));
        assert!(!has_speech_level_signal(&tone(1.0, 0.001), 16_000));
        assert!(!has_speech_level_signal(&tone(0.2, 0.5), 16_000));
        assert!(!has_speech_level_signal(&[], 0));
    }

    #[test]
    fn bias_terms_are_filtered_deduplicated_capped_and_longest_first() {
        let names = vec![
            "Zentrova",
            "zentrova",
            "Quill Bee Labs",
            "ab",
            "Fennick",
            "x@y.com",
            "12345",
            "one two three four",
            "O'Brien-Smith",
        ];
        let terms = select_bias_terms(names);
        assert_eq!(
            terms,
            vec!["Quill Bee Labs", "O'Brien-Smith", "Zentrova", "Fennick"]
        );
        let many: Vec<String> = (0..1000).map(|i| format!("Name{i:04}x")).collect();
        assert_eq!(select_bias_terms(many).len(), MAX_BIAS_TERMS);
    }

    #[test]
    fn the_bpe_vocab_is_derived_from_tokens_deterministically() {
        let tokens = "<unk> 0\n\u{2581}t 1\n\u{2581}the 2\ning 3\n";
        let vocab = bpe_vocab_from_tokens(tokens);
        assert_eq!(
            vocab,
            "<unk>\t0\n\u{2581}t\t-11\n\u{2581}the\t-9\ning\t-9\n"
        );
        assert_eq!(vocab, bpe_vocab_from_tokens(tokens));
    }

    #[test]
    fn bias_files_are_written_beside_the_store_and_skip_empty_lists() {
        let dir = tempfile::tempdir().unwrap();
        let moonshine = dir.path().join("sherpa-onnx-moonshine-tiny-en-int8");
        let paths = ParakeetModelPaths::beside(&moonshine);
        std::fs::create_dir_all(&paths.model_dir).unwrap();
        std::fs::write(paths.model_dir.join("tokens.txt"), "<unk> 0\n\u{2581}a 1\n").unwrap();
        assert_eq!(write_bias_files(&paths, &[]).unwrap(), 0);
        assert!(!BiasFiles::in_dir(&paths.bias_dir()).exist());
        let written = write_bias_files(&paths, &["Zentrova".to_string()]).unwrap();
        assert_eq!(written, 1);
        assert!(BiasFiles::in_dir(&paths.bias_dir()).exist());
        assert!(paths.bias_dir().starts_with(dir.path()));
        assert!(!paths.models_exist());
    }

    // ── model-backed probes (read-only on the installed model directory) ──
    //
    // Run with PERMAGENT_STT_PROBE_DIR=<voice model store> and
    // PERMAGENT_STT_PROBE_CLIPS=<dir of 16 kHz mono wavs> and `--ignored`.

    fn read_wav(path: &Path) -> Vec<f32> {
        let bytes = std::fs::read(path).unwrap();
        // 44-byte canonical header written by afconvert/python soundfile.
        let data = bytes
            .windows(4)
            .position(|w| w == b"data")
            .map(|p| p + 8)
            .unwrap();
        bytes[data..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect()
    }

    #[test]
    #[ignore = "needs PERMAGENT_STT_PROBE_DIR (installed voice models) and PERMAGENT_STT_PROBE_CLIPS"]
    fn probe_installed_models_on_synthetic_clips() {
        let (Ok(store), Ok(clips)) = (
            std::env::var("PERMAGENT_STT_PROBE_DIR"),
            std::env::var("PERMAGENT_STT_PROBE_CLIPS"),
        ) else {
            return;
        };
        let moonshine = SherpaMoonshineStt::new(
            &Path::new(&store).join("sherpa-onnx-moonshine-tiny-en-int8"),
            4,
        )
        .unwrap();
        let parakeet_paths = ParakeetModelPaths::beside(&Path::new(&store).join("x"));
        let parakeet = parakeet_paths
            .models_exist()
            .then(|| SherpaParakeetStt::new(&parakeet_paths, 4, None).unwrap());
        // Optional: PERMAGENT_STT_PROBE_HOTWORDS = file of made-up names, to
        // check biasing end to end through the real crate and library.
        let biased = std::env::var("PERMAGENT_STT_PROBE_HOTWORDS")
            .ok()
            .filter(|_| parakeet.is_some())
            .map(|file| {
                let names: Vec<String> = std::fs::read_to_string(file)
                    .unwrap()
                    .lines()
                    .map(str::to_string)
                    .collect();
                let scratch = tempfile::tempdir().unwrap();
                let mut paths = parakeet_paths.clone();
                // Write the bias files into a scratch store, never the real one.
                let store = scratch.path().join("store");
                std::fs::create_dir_all(&store).unwrap();
                paths.model_dir = parakeet_paths.model_dir.clone();
                let bias_dir = store.join("stt-bias");
                std::fs::create_dir_all(&bias_dir).unwrap();
                let terms = select_bias_terms(&names);
                std::fs::write(bias_dir.join("hotwords.txt"), terms.join("\n") + "\n").unwrap();
                let tokens = std::fs::read_to_string(paths.model_dir.join("tokens.txt")).unwrap();
                std::fs::write(bias_dir.join("bpe.vocab"), bpe_vocab_from_tokens(&tokens)).unwrap();
                let files = BiasFiles::in_dir(&bias_dir);
                let stt = SherpaParakeetStt::new(&paths, 4, Some(&files)).unwrap();
                (stt, scratch)
            });
        let mut names: Vec<_> = std::fs::read_dir(&clips)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "wav"))
            .collect();
        names.sort();
        for path in names {
            let samples = read_wav(&path);
            let started = std::time::Instant::now();
            let m = moonshine
                .transcribe(&samples, 16_000, &SttConfig::default())
                .unwrap();
            let m_ms = started.elapsed().as_millis();
            let p = parakeet.as_ref().map(|p| {
                let t = std::time::Instant::now();
                let text = p
                    .transcribe(&samples, 16_000, &SttConfig::default())
                    .unwrap();
                (text, t.elapsed().as_millis())
            });
            if let Some((stt, _keep)) = biased.as_ref() {
                let text = stt
                    .transcribe(&samples, 16_000, &SttConfig::default())
                    .unwrap();
                println!("   biased: {text}");
            }
            println!(
                "{} | moonshine {} words {} ms | parakeet {}",
                path.file_name().unwrap().to_string_lossy(),
                m.split_whitespace().count(),
                m_ms,
                p.map_or("absent".to_string(), |(t, ms)| format!(
                    "{} words {} ms",
                    t.split_whitespace().count(),
                    ms
                ))
            );
        }
    }
}
