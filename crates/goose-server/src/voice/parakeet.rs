//! NVIDIA Parakeet TDT 0.6B (v2, int8) speech recognition through sherpa-onnx,
//! with Moonshine kept as the fallback.
//!
//! Why: on a 65-utterance synthetic set (assistant commands, numbers, coined
//! product names, analytics vocabulary, long turns) Parakeet scored about 5%
//! word error against Moonshine tiny's 9%, kept every word of speech buried in
//! noise where Moonshine returns an EMPTY transcript, and decodes a full 60 s
//! capture in one pass. It is OPT-IN: a 482 MB download (about 660 MB on
//! disk once unpacked) and roughly 1.0 to 1.7 GB of extra resident memory
//! while loaded (measured 1.7 GB right after load, a 1.8 s load). It loads
//! only when a voice socket opens, Moonshine answers until it is ready, and
//! it unloads after ten minutes without voice.
//!
//! Contextual biasing: sherpa-onnx can bias NeMo transducers toward a hotword
//! list (modified beam search). The owner's names come from the runtime entity
//! list the voice socket already loads; [`persist_bias_terms`] writes them to
//! a per-user file OUTSIDE the repository and OUTSIDE the logs, and the
//! recognizer reads it when the daemon next starts (sherpa fixes hotwords at
//! recognizer construction).

use super::provider::{SpeechToText, SttConfig};
use super::sherpa_backend::VoiceModelPaths;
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
/// Config key of the opt-in setting (absent or false keeps Moonshine only).
pub const PARAKEET_SETTING_KEY: &str = "voice_stt_parakeet";
/// Free disk needed before the download starts, and free memory needed
/// before the model loads.
pub const MIN_FREE_DISK_BYTES: u64 = 1_500_000_000;
pub const MIN_FREE_RAM_BYTES: u64 = 2_500_000_000;
/// Unload the recognizer after this long without a voice turn.
pub const IDLE_UNLOAD: std::time::Duration = std::time::Duration::from_secs(600);

pub fn parakeet_enabled() -> bool {
    permagent::config::Config::global()
        .get_param::<bool>(PARAKEET_SETTING_KEY)
        .unwrap_or(false)
}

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
    /// Hotword files live under the PROFILE root (`PERMAGENT_PATH_ROOT`
    /// aware), never in the machine-wide model folder.
    pub bias_dir: PathBuf,
}

impl ParakeetModelPaths {
    /// Next to the Moonshine directory in the existing voice model store.
    pub fn beside(moonshine_dir: &Path) -> Self {
        Self {
            model_dir: moonshine_dir
                .parent()
                .unwrap_or(moonshine_dir)
                .join(PARAKEET_DIR_NAME),
            bias_dir: permagent::config::paths::Paths::in_data_dir("voice-stt-bias"),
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

    pub fn bias_dir(&self) -> PathBuf {
        self.bias_dir.clone()
    }
}

const INSTALL_TEMP_PREFIX: &str = ".parakeet-install-";

fn sha256_hex(path: &Path) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Unpack the downloaded tarball into the voice model store, then delete it.
///
/// Atomic: the archive's checksum is verified, it is extracted into a hidden
/// temp folder BESIDE the target, and only a complete tree is renamed into
/// place. A kill mid-extract leaves only the temp folder (swept on the next
/// install), never a model directory that `models_exist` would accept.
pub fn install_from_tarball(
    paths: &ParakeetModelPaths,
    expected_sha256: &str,
) -> anyhow::Result<()> {
    let tarball = paths.tarball_path();
    let result = install_locked(paths, &tarball, expected_sha256);
    // The 482 MB archive never outlives an install attempt, good or bad.
    let _ = std::fs::remove_file(&tarball);
    result
}

fn install_locked(
    paths: &ParakeetModelPaths,
    tarball: &Path,
    expected_sha256: &str,
) -> anyhow::Result<()> {
    use fs2::FileExt;
    let dest = paths
        .model_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("model dir has no parent"))?;
    std::fs::create_dir_all(dest)?;
    // One installer at a time: a second one must not sweep the first one's
    // temp folder out from under it.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dest.join(INSTALL_LOCK_FILE))
        .context("open install lock")?;
    lock.lock_exclusive().context("take install lock")?;
    let actual = sha256_hex(tarball)?;
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        anyhow::bail!("Parakeet download failed its checksum; deleted it");
    }
    sweep_install_temps(dest);
    let temp = tempfile::Builder::new()
        .prefix(INSTALL_TEMP_PREFIX)
        .tempdir_in(dest)
        .context("create install temp folder")?;
    let file =
        std::fs::File::open(tarball).with_context(|| format!("open {}", tarball.display()))?;
    let decoder = bzip2::read::BzDecoder::new(std::io::BufReader::new(file));
    let mut archive = tar::Archive::new(decoder);
    archive
        .unpack(temp.path())
        .with_context(|| format!("extract {}", tarball.display()))?;
    let staged = ParakeetModelPaths {
        model_dir: temp.path().join(PARAKEET_DIR_NAME),
        bias_dir: PathBuf::new(),
    };
    if !staged.models_exist() {
        anyhow::bail!("Parakeet tarball extracted but expected files are missing");
    }
    if paths.model_dir.exists() {
        std::fs::remove_dir_all(&paths.model_dir).context("remove incomplete old model")?;
    }
    std::fs::rename(&staged.model_dir, &paths.model_dir).context("move model into place")?;
    Ok(())
}

const HOTCOPY_PREFIX: &str = ".hotcopy-";
const INSTALL_LOCK_FILE: &str = ".parakeet-install.lock";

fn sweep_install_temps(dest: &Path) {
    if let Ok(entries) = std::fs::read_dir(dest) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(INSTALL_TEMP_PREFIX)
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// After a crash: an installed model makes a leftover archive pointless, and
/// leftover temp folders are dead (nobody holds the lock). Call before loading.
pub fn sweep_leftovers(paths: &ParakeetModelPaths) {
    use fs2::FileExt;
    let Some(dest) = paths.model_dir.parent() else {
        return;
    };
    let Ok(lock) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dest.join(INSTALL_LOCK_FILE))
    else {
        return;
    };
    if lock.try_lock_exclusive().is_err() {
        return; // an install is running right now
    }
    sweep_install_temps(dest);
    if paths.models_exist() {
        let _ = std::fs::remove_file(paths.tarball_path());
    }
}

/// Why the model cannot be fetched or loaded right now, if it cannot.
pub fn preflight(
    free_disk: Option<u64>,
    free_ram: Option<u64>,
    need_download: bool,
) -> Result<(), String> {
    if need_download {
        if let Some(disk) = free_disk {
            if disk < MIN_FREE_DISK_BYTES {
                return Err(format!(
                    "Not enough free disk space for the better speech model: it needs about 1.5 GB and {:.1} GB is free.",
                    disk as f64 / 1e9
                ));
            }
        }
    }
    if let Some(ram) = free_ram {
        if ram < MIN_FREE_RAM_BYTES {
            return Err(format!(
                "Not enough free memory for the better speech model: it needs about 2.5 GB and {:.1} GB is available.",
                ram as f64 / 1e9
            ));
        }
    }
    Ok(())
}

/// Free plus reclaimable memory from `vm_stat` output (macOS).
pub fn parse_vm_stat_available(vm_stat: &str) -> Option<u64> {
    let page = vm_stat
        .lines()
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    let pages = |label: &str| -> u64 {
        vm_stat
            .lines()
            .find(|l| l.starts_with(label))
            .and_then(|l| l.split(':').nth(1))
            .and_then(|v| v.trim().trim_end_matches('.').parse::<u64>().ok())
            .unwrap_or(0)
    };
    Some((pages("Pages free") + pages("Pages inactive") + pages("Pages speculative")) * page)
}

pub fn available_memory_bytes() -> Option<u64> {
    let out = std::process::Command::new("vm_stat").output().ok()?;
    parse_vm_stat_available(&String::from_utf8_lossy(&out.stdout))
}

pub fn free_disk_bytes(dir: &Path) -> Option<u64> {
    let mut probe = dir;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    fs2::available_space(probe).ok()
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

/// Keep only terms whose every letter appears in the model's `tokens.txt`.
/// sherpa prints a hotword it cannot encode to stderr, which would put a
/// private name in `daemon.err`; filtering first means it never gets there.
pub fn filter_encodable(terms: Vec<String>, tokens_txt: &str) -> Vec<String> {
    let known: std::collections::HashSet<char> = tokens_txt
        .lines()
        .filter_map(|l| l.rsplit_once(' ').map(|(t, _)| t))
        .flat_map(|t| t.chars())
        .filter(|c| *c != '\u{2581}')
        .collect();
    terms
        .into_iter()
        .filter(|t| t.chars().all(|c| c == ' ' || known.contains(&c)))
        .collect()
}

/// A temp name no other writer shares (process id plus a counter).
fn unique_tmp(path: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    path.with_extension(format!("{}-{n}.tmp", std::process::id()))
}

#[cfg(unix)]
fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // Temp file then rename: a reader (or a recognizer load) never sees a
    // half-written or missing file.
    let tmp = unique_tmp(path);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(body.as_bytes())?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)
}

#[cfg(not(unix))]
fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    let tmp = unique_tmp(path);
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}

/// Remove the saved hotword list (the owner's vocabulary) from disk.
pub fn clear_bias_files(paths: &ParakeetModelPaths) {
    let files = BiasFiles::in_dir(&paths.bias_dir());
    let _ = std::fs::remove_file(&files.hotwords);
    let _ = std::fs::remove_file(&files.bpe_vocab);
}

/// Write the hotword list and derived vocabulary, owner-only (0600 in a 0700
/// folder). An empty list deletes the files. Returns how many terms were
/// written.
pub fn write_bias_files(paths: &ParakeetModelPaths, names: &[String]) -> anyhow::Result<usize> {
    let tokens = std::fs::read_to_string(paths.model_dir.join("tokens.txt"))
        .context("read Parakeet tokens.txt")?;
    let terms = filter_encodable(select_bias_terms(names), &tokens);
    if terms.is_empty() {
        clear_bias_files(paths);
        return Ok(0);
    }
    let dir = paths.bias_dir();
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let files = BiasFiles::in_dir(&dir);
    let body = terms.join("\n") + "\n";
    if std::fs::read_to_string(&files.hotwords).ok().as_deref() != Some(body.as_str()) {
        write_private(&files.hotwords, &body)?;
    }
    let vocab = bpe_vocab_from_tokens(&tokens);
    if std::fs::read_to_string(&files.bpe_vocab).ok().as_deref() != Some(vocab.as_str()) {
        write_private(&files.bpe_vocab, &vocab)?;
    }
    Ok(terms.len())
}

/// Persist the runtime entity names for the next recognizer load. A no-op
/// when Parakeet is not installed or not opted in. Never logs the names.
pub fn persist_bias_terms(moonshine_dir: &Path, names: &[String]) {
    let paths = ParakeetModelPaths::beside(moonshine_dir);
    if !paths.models_exist() || !parakeet_enabled() {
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

// ── fallback and hot swap ─────────────────────────────────────────────────

/// Primary recognizer with a fallback for errors and for EMPTY results on
/// audio with more than a second of voiced signal (not on every noise).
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
                if voiced_seconds(samples, sample_rate) > MIN_VOICED_SECS_FOR_RETRY {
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

/// Moonshine answers from the start; the better recognizer replaces it once
/// loaded (hot swap) and is dropped again after [`IDLE_UNLOAD`] without voice.
pub struct SwitchableStt {
    base: Arc<dyn SpeechToText>,
    upgrade: std::sync::RwLock<Option<Arc<dyn SpeechToText>>>,
    last_used: std::sync::Mutex<std::time::Instant>,
    loading: std::sync::atomic::AtomicBool,
    last_error: std::sync::Mutex<Option<String>>,
}

static SWITCH: OnceLock<Arc<SwitchableStt>> = OnceLock::new();

/// The process-wide switch built at startup (None when voice is disabled).
pub fn global_switch() -> Option<Arc<SwitchableStt>> {
    SWITCH.get().cloned()
}

pub fn register_global_switch(switch: Arc<SwitchableStt>) {
    let _ = SWITCH.set(switch);
}

impl SwitchableStt {
    pub fn new(base: Arc<dyn SpeechToText>) -> Arc<Self> {
        Arc::new(Self {
            base,
            upgrade: std::sync::RwLock::new(None),
            last_used: std::sync::Mutex::new(std::time::Instant::now()),
            loading: std::sync::atomic::AtomicBool::new(false),
            last_error: std::sync::Mutex::new(None),
        })
    }

    pub fn base(&self) -> Arc<dyn SpeechToText> {
        self.base.clone()
    }

    pub fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) = std::time::Instant::now();
    }

    pub fn is_loaded(&self) -> bool {
        self.upgrade
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub fn is_loading(&self) -> bool {
        self.loading.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Run `loader` (blocking) unless the upgrade is loaded or already
    /// loading; a result that finishes after the owner turned the setting
    /// off is discarded. On success the upgrade answers from the next turn; on failure
    /// Moonshine keeps answering and the error is remembered for the status.
    /// Returns true when a load actually ran and succeeded.
    pub fn load_blocking(
        &self,
        loader: impl FnOnce() -> anyhow::Result<Arc<dyn SpeechToText>>,
        still_wanted: impl FnOnce() -> bool,
    ) -> bool {
        use std::sync::atomic::Ordering;
        if self.is_loaded() || self.loading.swap(true, Ordering::SeqCst) {
            return false;
        }
        let result = loader();
        let ok = match result {
            // Turned off while it loaded: discard it, never install it.
            Ok(_) if !still_wanted() => false,
            Ok(stt) => {
                *self.upgrade.write().unwrap_or_else(|e| e.into_inner()) = Some(stt);
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                true
            }
            Err(error) => {
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(error.to_string());
                false
            }
        };
        self.loading.store(false, Ordering::SeqCst);
        ok
    }

    /// Drop the upgrade (frees its memory). Returns true when one was loaded.
    pub fn unload(&self) -> bool {
        self.upgrade
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some()
    }

    /// Unload when no voice turn happened for `idle`.
    pub fn unload_if_idle(&self, idle: std::time::Duration) -> bool {
        let quiet = self
            .last_used
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed();
        quiet >= idle && self.unload()
    }
}

impl SpeechToText for SwitchableStt {
    fn transcribe(
        &self,
        samples: &[f32],
        sample_rate: u32,
        config: &SttConfig,
    ) -> anyhow::Result<String> {
        self.touch();
        let upgrade = self
            .upgrade
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match upgrade {
            Some(stt) => stt.transcribe(samples, sample_rate, config),
            None => self.base.transcribe(samples, sample_rate, config),
        }
    }
}

/// Try the biased constructor, then the plain one: a bad hotword file must
/// never cost the better model.
pub fn load_with_bias_fallback<T>(
    bias: Option<&BiasFiles>,
    mut make: impl FnMut(Option<&BiasFiles>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    match make(bias) {
        Ok(v) => Ok(v),
        Err(error) if bias.is_some() => {
            tracing::warn!(
                target: "permagentd::voice",
                "Parakeet with biasing failed ({error}); retrying without"
            );
            make(None)
        }
        Err(error) => Err(error),
    }
}

/// Load Parakeet (biased when a hotword list exists) with Moonshine behind it.
pub fn load_upgrade(
    moonshine: &VoiceModelPaths,
    base: Arc<dyn SpeechToText>,
    num_threads: i32,
) -> anyhow::Result<Arc<dyn SpeechToText>> {
    let paths = ParakeetModelPaths::beside(&moonshine.stt_model_dir);
    if !paths.models_exist() {
        anyhow::bail!("the better speech model is not installed");
    }
    sweep_leftovers(&paths);
    // sherpa calls exit() if the hotword file vanishes during the ~2 s load,
    // so load from a private copy nobody else can touch.
    let shared = BiasFiles::in_dir(&paths.bias_dir());
    let copy_root = paths.bias_dir();
    std::fs::create_dir_all(&copy_root).context("hotword folder")?;
    if let Ok(entries) = std::fs::read_dir(&copy_root) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(HOTCOPY_PREFIX)
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let private = tempfile::Builder::new()
        .prefix(HOTCOPY_PREFIX)
        .tempdir_in(&copy_root)
        .context("private hotword copy")?;
    let bias = if shared.exist() {
        let copy = BiasFiles::in_dir(private.path());
        let both = std::fs::copy(&shared.hotwords, &copy.hotwords).is_ok()
            && std::fs::copy(&shared.bpe_vocab, &copy.bpe_vocab).is_ok();
        both.then_some(copy)
    } else {
        None
    };
    let started = std::time::Instant::now();
    let parakeet = load_with_bias_fallback(bias.as_ref(), |b| {
        SherpaParakeetStt::new(&paths, num_threads, b)
    })?;
    tracing::info!(
        target: "permagentd::voice",
        load_ms = started.elapsed().as_millis() as u64,
        biased = parakeet.is_biased(),
        "better speech model loaded"
    );
    Ok(Arc::new(FallbackStt::new(Arc::new(parakeet), base)))
}

// ── signal helpers ────────────────────────────────────────────────────────

/// A 20 ms frame counts as voiced above this RMS (about -40 dBFS), and a
/// second recognizer is only tried on more than this much voiced audio.
const VOICED_FRAME_RMS: f32 = 0.01;
const MIN_VOICED_SECS_FOR_RETRY: f32 = 1.0;
/// Captures whose peak-to-RMS ratio exceeds this are click-dominated. Good
/// speech turns measured 7 to 11; the blank turns 18 to 27.
pub const HIGH_CREST: f32 = 15.0;
/// A sample is a click when it stands out from the local median by more than
/// this many times the 20 ms RMS (and by at least [`CLICK_FLOOR`]).
const CLICK_RMS_MULTIPLE: f32 = 4.0;
const CLICK_FLOOR: f32 = 0.05;
const FRAME_20MS_16K: usize = 320;

/// Replace only the samples that stand out from their 3-sample median; every
/// other sample is byte-identical (about 0.03% of clean speech qualifies).
pub fn selective_declick(samples: &[f32]) -> Vec<f32> {
    let median = despike_median3(samples);
    let mut out = samples.to_vec();
    for (chunk_start, chunk) in samples.chunks(FRAME_20MS_16K).enumerate() {
        let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt();
        let limit = CLICK_FLOOR.max(CLICK_RMS_MULTIPLE * rms);
        let base = chunk_start * FRAME_20MS_16K;
        for (i, s) in chunk.iter().enumerate() {
            if (s - median[base + i]).abs() > limit {
                out[base + i] = median[base + i];
            }
        }
    }
    out
}

/// Seconds of audio in 20 ms frames above the voiced level. Clicks do not
/// count: frames are measured after the selective declick.
pub fn voiced_seconds(samples: &[f32], sample_rate: u32) -> f32 {
    if sample_rate == 0 {
        return 0.0;
    }
    let frame = (sample_rate as usize / 50).max(1);
    let cleaned = selective_declick(samples);
    let voiced = cleaned
        .chunks(frame)
        .filter(|c| {
            let e: f32 = c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32;
            e.sqrt() >= VOICED_FRAME_RMS
        })
        .count();
    voiced as f32 * frame as f32 / sample_rate as f32
}

/// Capture statistics for the per-turn log. Numbers only, never audio or text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioStats {
    pub peak: f32,
    pub rms: f32,
    pub crest: f32,
    pub clipped: usize,
    pub voiced_secs: f32,
}

pub fn audio_stats(samples: &[f32], sample_rate: u32) -> AudioStats {
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let energy: f64 = samples.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
    let rms = if samples.is_empty() {
        0.0
    } else {
        (energy / samples.len() as f64).sqrt() as f32
    };
    AudioStats {
        peak,
        rms,
        crest: if rms > 1e-6 { peak / rms } else { 0.0 },
        clipped: samples.iter().filter(|s| s.abs() >= 0.999).count(),
        voiced_secs: voiced_seconds(samples, sample_rate),
    }
}

/// Declick a click-dominated capture. Gated on crest factor alone: one clipped
/// sample in otherwise ordinary audio, and every normal turn, come back as
/// `None` (untouched).
pub fn condition_audio(samples: &[f32]) -> Option<Vec<f32>> {
    (audio_stats(samples, 16_000).crest > HIGH_CREST).then(|| selective_declick(samples))
}

/// How a transcription ended, for the turn log.
pub type ExitReason = &'static str;

/// Run `decode` on the capture, declicked first when it is click-dominated.
/// An empty result on audio with more than a second of voiced signal is
/// retried once on a median-filtered copy, unless the audio was already
/// cleaned (no re-cleaning).
pub fn transcribe_conditioned(
    samples: &[f32],
    sample_rate: u32,
    decode: impl Fn(&[f32]) -> anyhow::Result<String>,
) -> anyhow::Result<(String, ExitReason)> {
    let conditioned = condition_audio(samples);
    let first = decode(conditioned.as_deref().unwrap_or(samples))?;
    if !first.is_empty() {
        return Ok((
            first,
            if conditioned.is_some() {
                "declicked"
            } else {
                "ok"
            },
        ));
    }
    if voiced_seconds(samples, sample_rate) <= MIN_VOICED_SECS_FOR_RETRY {
        return Ok((first, "empty_not_voiced"));
    }
    if conditioned.is_some() {
        return Ok((first, "empty_after_declick"));
    }
    // Moonshine returns NOTHING (not a bad guess) for speech buried in
    // impulsive noise; a 3-sample median filter recovered every word in the
    // synthetic reproduction.
    let retried = decode(&despike_median3(samples))?;
    let reason = if retried.is_empty() {
        "empty_after_retry"
    } else {
        "recovered_on_retry"
    };
    Ok((retried, reason))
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
    use crate::voice::sherpa_backend::SherpaMoonshineStt;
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
    fn voiced_seconds_counts_only_loud_frames() {
        assert!((voiced_seconds(&tone(1.0, 0.1), 16_000) - 1.0).abs() < 0.05);
        assert_eq!(voiced_seconds(&tone(1.0, 0.001), 16_000), 0.0);
        assert_eq!(voiced_seconds(&[], 0), 0.0);
        let mut mixed = vec![0.0; 16_000];
        mixed.extend(tone(0.5, 0.1));
        assert!((voiced_seconds(&mixed, 16_000) - 0.5).abs() < 0.05);
    }

    fn with_clicks(clean: &[f32], every: usize) -> Vec<f32> {
        let mut noisy = clean.to_vec();
        for i in (7..noisy.len()).step_by(every) {
            noisy[i] += if i % 2 == 0 { 0.9 } else { -0.9 };
        }
        noisy
    }

    /// Speech-like test signal: a tone with a slow envelope.
    fn speechy(secs: f32, amp: f32) -> Vec<f32> {
        tone(secs, amp)
            .iter()
            .enumerate()
            .map(|(i, s)| s * (0.6 + 0.4 * (i as f32 * 0.0003).sin()))
            .collect()
    }

    #[test]
    fn clean_speech_and_a_single_clipped_sample_are_left_alone() {
        let clean = speechy(2.0, 0.3);
        assert!(condition_audio(&clean).is_none());
        let mut one_clip = clean.clone();
        one_clip[5_000] = 1.0;
        assert!(audio_stats(&one_clip, 16_000).crest < HIGH_CREST);
        assert!(
            condition_audio(&one_clip).is_none(),
            "one sample is not clicks"
        );
        // Even when applied, selective declick changes almost nothing of clean audio.
        let touched = selective_declick(&clean)
            .iter()
            .zip(&clean)
            .filter(|(a, b)| a != b)
            .count();
        assert!(touched * 1000 < clean.len(), "{touched} of {}", clean.len());
    }

    #[test]
    fn the_crest_gate_sits_at_fifteen() {
        let base = tone(2.0, 0.05);
        let rms = audio_stats(&base, 16_000).rms;
        let with_spike = |crest: f32| {
            let mut x = base.clone();
            x[8_000] = rms * crest;
            x
        };
        assert!(condition_audio(&with_spike(13.0)).is_none());
        let fixed = condition_audio(&with_spike(18.0)).expect("above the gate");
        assert!(fixed[8_000].abs() < 0.06, "the spike was replaced");
    }

    #[test]
    fn click_dominated_audio_is_declicked_and_the_speech_kept() {
        let clean = speechy(2.0, 0.05);
        let clicky = with_clicks(&clean, 1000);
        let stats = audio_stats(&clicky, 16_000);
        assert!(stats.crest > HIGH_CREST, "crest {}", stats.crest);
        let fixed = condition_audio(&clicky).expect("click-dominated audio is conditioned");
        let err = |a: &[f32]| {
            a.iter()
                .zip(&clean)
                .map(|(x, y)| (x - y).abs())
                .sum::<f32>()
                / clean.len() as f32
        };
        assert!(
            err(&fixed) < err(&clicky) / 10.0,
            "{} -> {}",
            err(&clicky),
            err(&fixed)
        );
    }

    #[test]
    fn clicks_do_not_count_as_voiced_audio() {
        let mut quiet = vec![0.0f32; 48_000];
        for i in (100..quiet.len()).step_by(320) {
            quiet[i] = 0.9;
        }
        assert!(voiced_seconds(&quiet, 16_000) < 0.1);
        let fallback = Fixed::ok("hallucination");
        let stt = FallbackStt::new(Fixed::ok(""), fallback.clone());
        assert_eq!(
            stt.transcribe(&quiet, 16_000, &SttConfig::default())
                .unwrap(),
            ""
        );
        assert_eq!(fallback.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_empty_decode_on_voiced_audio_is_retried_once_on_despiked_audio() {
        // The decoder only "hears" audio without spikes, like Moonshine did.
        let decode = |audio: &[f32]| -> anyhow::Result<String> {
            let spiky = audio.iter().any(|s| s.abs() > 0.5);
            Ok(if spiky {
                String::new()
            } else {
                "open the dashboard".into()
            })
        };
        // Dense small clicks over a loud tone keep the crest low, so only the
        // retry (not the crest-gated declick) can recover it.
        let mut dense = tone(2.0, 0.3);
        for i in (3..dense.len()).step_by(7) {
            dense[i] = if i % 2 == 0 { 0.7 } else { -0.7 };
        }
        assert!(condition_audio(&dense).is_none());
        let calls = std::cell::Cell::new(0);
        let counted = |a: &[f32]| {
            calls.set(calls.get() + 1);
            decode(a)
        };
        let (text, reason) = transcribe_conditioned(&dense, 16_000, counted).unwrap();
        assert_eq!(text, "open the dashboard");
        assert_eq!(reason, "recovered_on_retry");
        assert_eq!(calls.get(), 2);
        // Short captures are not retried.
        let calls2 = std::cell::Cell::new(0);
        let quiet = |_: &[f32]| {
            calls2.set(calls2.get() + 1);
            Ok(String::new()) as anyhow::Result<String>
        };
        let (text, reason) = transcribe_conditioned(&tone(0.5, 0.3), 16_000, quiet).unwrap();
        assert_eq!((text.as_str(), reason), ("", "empty_not_voiced"));
        assert_eq!(calls2.get(), 1);
    }

    #[test]
    fn declicked_audio_is_not_cleaned_a_second_time_on_an_empty_result() {
        let clicky = with_clicks(&speechy(3.0, 0.05), 1000);
        assert!(condition_audio(&clicky).is_some());
        let calls = std::cell::Cell::new(0);
        let (text, reason) = transcribe_conditioned(&clicky, 16_000, |_| {
            calls.set(calls.get() + 1);
            Ok(String::new())
        })
        .unwrap();
        assert_eq!((text.as_str(), reason), ("", "empty_after_declick"));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn the_second_recognizer_is_not_woken_by_short_voiced_noise() {
        let fallback = Fixed::ok("hallucination");
        let stt = FallbackStt::new(Fixed::ok(""), fallback.clone());
        assert_eq!(
            stt.transcribe(&tone(0.9, 0.3), 16_000, &SttConfig::default())
                .unwrap(),
            ""
        );
        assert_eq!(fallback.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_better_model_is_off_by_default() {
        assert!(!parakeet_enabled());
    }

    #[test]
    fn preflight_checks_disk_for_downloads_and_memory_for_loads() {
        assert!(preflight(Some(10_000_000_000), Some(8_000_000_000), true).is_ok());
        let disk = preflight(Some(1_000_000_000), Some(8_000_000_000), true).unwrap_err();
        assert!(disk.contains("disk"), "{disk}");
        let ram = preflight(Some(10_000_000_000), Some(1_000_000_000), false).unwrap_err();
        assert!(ram.contains("memory"), "{ram}");
        // Disk is not checked when nothing is downloaded; unknowns pass.
        assert!(preflight(Some(1), Some(8_000_000_000), false).is_ok());
        assert!(preflight(None, None, true).is_ok());
    }

    #[test]
    fn vm_stat_output_gives_free_plus_reclaimable_memory() {
        let out = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                               1000.\nPages active:                             5000.\nPages inactive:                           2000.\nPages speculative:                         500.\n";
        assert_eq!(parse_vm_stat_available(out), Some(3500 * 16384));
        assert_eq!(parse_vm_stat_available("garbage"), None);
    }

    #[test]
    fn the_switch_answers_from_moonshine_until_the_upgrade_loads_then_unloads() {
        let switch = SwitchableStt::new(Fixed::ok("moonshine"));
        let cfg = SttConfig::default();
        let say = |s: &SwitchableStt| s.transcribe(&tone(1.0, 0.1), 16_000, &cfg).unwrap();
        assert_eq!(say(&switch), "moonshine");
        assert!(!switch.is_loaded());
        // A failed load keeps Moonshine answering and reports the truth.
        assert!(!switch.load_blocking(|| anyhow::bail!("no memory"), || true));
        assert!(!switch.is_loaded());
        assert_eq!(switch.last_error().as_deref(), Some("no memory"));
        assert_eq!(say(&switch), "moonshine");
        // A good load swaps in without a restart and clears the error.
        assert!(switch.load_blocking(
            || Ok(Fixed::ok("parakeet") as Arc<dyn SpeechToText>),
            || true
        ));
        assert!(switch.is_loaded());
        assert_eq!(switch.last_error(), None);
        assert_eq!(say(&switch), "parakeet");
        // Already loaded: the loader is not even called.
        let called = std::cell::Cell::new(false);
        assert!(!switch.load_blocking(
            || {
                called.set(true);
                anyhow::bail!("unused")
            },
            || true
        ));
        assert!(!called.get());
        // Recent use keeps it loaded; idle use unloads it.
        assert!(!switch.unload_if_idle(std::time::Duration::from_secs(600)));
        assert!(switch.is_loaded());
        assert!(switch.unload_if_idle(std::time::Duration::ZERO));
        assert!(!switch.is_loaded());
        assert_eq!(say(&switch), "moonshine");
        // A load that finishes after the owner turned the setting off is dropped.
        assert!(!switch.load_blocking(
            || Ok(Fixed::ok("parakeet") as Arc<dyn SpeechToText>),
            || false
        ));
        assert!(!switch.is_loaded());
        assert!(!switch.is_loading());
        assert_eq!(say(&switch), "moonshine");
    }

    #[test]
    fn a_bad_hotword_file_costs_the_hotwords_not_the_model() {
        let bias = BiasFiles::in_dir(Path::new("/nonexistent"));
        let attempts = std::cell::RefCell::new(Vec::new());
        let loaded = load_with_bias_fallback(Some(&bias), |b| {
            attempts.borrow_mut().push(b.is_some());
            if b.is_some() {
                anyhow::bail!("bad hotwords")
            }
            Ok("plain")
        })
        .unwrap();
        assert_eq!(loaded, "plain");
        assert_eq!(*attempts.borrow(), vec![true, false]);
        // Without hotwords a failure is final (one attempt).
        let count = std::cell::Cell::new(0);
        assert!(load_with_bias_fallback(None, |_| {
            count.set(count.get() + 1);
            anyhow::bail!("boom") as anyhow::Result<()>
        })
        .is_err());
        assert_eq!(count.get(), 1);
    }

    fn make_tarball(dest: &Path, files: &[&str]) {
        let encoder = bzip2::write::BzEncoder::new(
            std::fs::File::create(dest).unwrap(),
            bzip2::Compression::fast(),
        );
        let mut builder = tar::Builder::new(encoder);
        for name in files {
            let data = format!("fake {name}").into_bytes().repeat(20_000);
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    format!("{PARAKEET_DIR_NAME}/{name}"),
                    &data[..],
                )
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }

    const MODEL_FILES: [&str; 4] = [
        "encoder.int8.onnx",
        "decoder.int8.onnx",
        "joiner.int8.onnx",
        "tokens.txt",
    ];

    fn store() -> (tempfile::TempDir, ParakeetModelPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            ParakeetModelPaths::beside(&dir.path().join("sherpa-onnx-moonshine-tiny-en-int8"));
        (dir, paths)
    }

    #[test]
    fn install_verifies_the_checksum_and_moves_a_complete_tree_into_place() {
        let (_dir, paths) = store();
        std::fs::create_dir_all(paths.model_dir.parent().unwrap()).unwrap();
        make_tarball(&paths.tarball_path(), &MODEL_FILES);
        let sha = sha256_hex(&paths.tarball_path()).unwrap();
        install_from_tarball(&paths, &sha).unwrap();
        assert!(paths.models_exist());
        assert!(!paths.tarball_path().exists(), "tarball removed");
        let leftovers: Vec<_> = std::fs::read_dir(paths.model_dir.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(INSTALL_TEMP_PREFIX)
            })
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn a_wrong_checksum_installs_nothing_and_deletes_the_download() {
        let (_dir, paths) = store();
        std::fs::create_dir_all(paths.model_dir.parent().unwrap()).unwrap();
        make_tarball(&paths.tarball_path(), &MODEL_FILES);
        let err = install_from_tarball(&paths, &"0".repeat(64)).unwrap_err();
        assert!(err.to_string().contains("checksum"));
        assert!(!paths.model_dir.exists());
        assert!(!paths.tarball_path().exists());
    }

    #[test]
    fn a_kill_mid_extract_never_leaves_a_model_that_looks_installed() {
        let (_dir, paths) = store();
        std::fs::create_dir_all(paths.model_dir.parent().unwrap()).unwrap();
        make_tarball(&paths.tarball_path(), &MODEL_FILES);
        // Cut the archive short: the checksum of the cut file is "right" for
        // the cut file, so only the atomic extract protects the store.
        let bytes = std::fs::read(paths.tarball_path()).unwrap();
        std::fs::write(paths.tarball_path(), &bytes[..bytes.len() / 2]).unwrap();
        let sha = sha256_hex(&paths.tarball_path()).unwrap();
        assert!(install_from_tarball(&paths, &sha).is_err());
        assert!(!paths.models_exist());
        assert!(!paths.model_dir.exists(), "no half-written model directory");
        // An archive missing a required file is rejected the same way.
        make_tarball(&paths.tarball_path(), &MODEL_FILES[..3]);
        let sha = sha256_hex(&paths.tarball_path()).unwrap();
        assert!(install_from_tarball(&paths, &sha).is_err());
        assert!(!paths.model_dir.exists());
        // And a later good install still succeeds and sweeps stale temp dirs.
        let stale = paths
            .model_dir
            .parent()
            .unwrap()
            .join(format!("{INSTALL_TEMP_PREFIX}stale"));
        std::fs::create_dir_all(&stale).unwrap();
        make_tarball(&paths.tarball_path(), &MODEL_FILES);
        let sha = sha256_hex(&paths.tarball_path()).unwrap();
        install_from_tarball(&paths, &sha).unwrap();
        assert!(paths.models_exist());
        assert!(!stale.exists());
    }

    #[test]
    fn hotwords_are_limited_to_known_letters_private_and_deleted_when_empty() {
        let tokens = "<unk> 0\n\u{2581}Z 1\nentrova 2\n\u{2581}Q 3\nuillbee 4\n";
        let kept = filter_encodable(
            vec![
                "Zentrova".into(),
                "Quillbee".into(),
                "Zentr\u{00f6}va".into(),
                "Z\u{4e2d}".into(),
            ],
            tokens,
        );
        assert_eq!(kept, vec!["Zentrova", "Quillbee"]);

        let (_dir, paths) = store();
        std::fs::create_dir_all(&paths.model_dir).unwrap();
        std::fs::write(paths.model_dir.join("tokens.txt"), tokens).unwrap();
        let names = vec!["Zentrova".to_string(), "Zentr\u{00f6}va".to_string()];
        assert_eq!(write_bias_files(&paths, &names).unwrap(), 1);
        let files = BiasFiles::in_dir(&paths.bias_dir());
        assert_eq!(
            std::fs::read_to_string(&files.hotwords).unwrap(),
            "Zentrova\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&files.hotwords), 0o600);
            assert_eq!(mode(&files.bpe_vocab), 0o600);
            assert_eq!(mode(&paths.bias_dir()), 0o700);
        }
        // Nothing encodable left: the files are deleted, not left stale.
        assert_eq!(
            write_bias_files(&paths, &["Zentr\u{00f6}va".to_string()]).unwrap(),
            0
        );
        assert!(!files.hotwords.exists());
        assert!(!files.bpe_vocab.exists());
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
        let mut paths = ParakeetModelPaths::beside(&moonshine);
        paths.bias_dir = dir.path().join("profile").join("stt-bias");
        std::fs::create_dir_all(&paths.model_dir).unwrap();
        std::fs::write(
            paths.model_dir.join("tokens.txt"),
            "<unk> 0\n\u{2581}Z 1\nentrova 2\n",
        )
        .unwrap();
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
