use crate::config::paths::Paths;
use crate::config::secret_source::{
    self, SecretSource, SECRET_SOURCES_KEY, SECRET_SOURCE_DEFAULT_KEY,
};
use crate::config::GooseMode;
use fs2::FileExt;
use keyring::Entry;
use once_cell::sync::OnceCell;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_yaml::Mapping;
use std::collections::HashMap;
use std::env;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use thiserror::Error;

fn write_secrets_file(path: &Path, content: &str) -> std::io::Result<()> {
    // Atomic replace via a same-directory 0600 temp file: never observable
    // world-readable (even when overwriting a file created with loose
    // permissions by an older version) and never observable half-written.
    super::secure_fs::write_private_file(path, content.as_bytes())
}

const KEYRING_SERVICE: &str = "permagent";
const KEYRING_USERNAME: &str = "secrets";

/// The Keychain service this process's secrets blob lives under.
///
/// 2026-11-06 (QA flow tests, P0 #3 "Secrets", Areas 1/4/7): a scratch, eval or
/// test daemon started with `PERMAGENT_PATH_ROOT` pointing somewhere else used
/// to share the service `"permagent"` with the user's real install — it read
/// the real keys (and spent them), and its `set_secret` rewrote the real blob.
/// The default root keeps `"permagent"` exactly as before; any other root gets
/// its own `"permagent:<hash of the root>"` service that starts EMPTY. Nothing
/// is copied from the live blob: a non-default profile must not import live
/// secrets — unless the caller opts in explicitly with [`KEYRING_SERVICE_ENV`].
pub fn keyring_service() -> String {
    keyring_service_choice().service
}

/// Explicit opt-in naming the Keychain service to read, overriding the per-root
/// choice of [`keyring_service`]. Never inferred from anything else.
///
/// 2026-11-06 (QA P0 #3 repair): the harness / bench / eval runners give every
/// run a fresh `PERMAGENT_PATH_ROOT` but deliberately take provider keys from
/// the live blob through the signed CLI (`permagent-eval --use-keyring`,
/// `scripts/bench/model_defaults_*.py`). Per-root isolation alone would hand
/// each run an empty, never-seedable service, so those runners set
/// `PERMAGENT_KEYRING_SERVICE=permagent`. When the override names a service
/// other than the root's own, the blob is READ-ONLY for this process: an eval
/// run can spend the live keys it was pointed at but can never rewrite them.
pub const KEYRING_SERVICE_ENV: &str = "PERMAGENT_KEYRING_SERVICE";

/// Which Keychain service this process uses, and whether it may write to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyringServiceChoice {
    pub service: String,
    /// True when [`KEYRING_SERVICE_ENV`] borrowed another root's service.
    pub read_only: bool,
}

/// [`keyring_service`] plus the read-only bit, from the process environment.
pub fn keyring_service_choice() -> KeyringServiceChoice {
    let default_root = dirs::home_dir().map(|h| h.join(".permagent"));
    keyring_service_choice_for(
        env::var(KEYRING_SERVICE_ENV).ok().as_deref(),
        env::var_os("PERMAGENT_PATH_ROOT").as_deref().map(Path::new),
        default_root.as_deref(),
    )
}

/// Pure half of [`keyring_service_choice`]. `service_override` is the value of
/// [`KEYRING_SERVICE_ENV`] (None / blank = no override).
pub fn keyring_service_choice_for(
    service_override: Option<&str>,
    root: Option<&Path>,
    default_root: Option<&Path>,
) -> KeyringServiceChoice {
    let own = keyring_service_for_root(root, default_root);
    match service_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(chosen) => KeyringServiceChoice {
            read_only: chosen != own,
            service: chosen.to_string(),
        },
        None => KeyringServiceChoice {
            service: own,
            read_only: false,
        },
    }
}

/// Pure half of [`keyring_service`]: `root` is `PERMAGENT_PATH_ROOT` (None or
/// empty = the default root), `default_root` is `~/.permagent`.
pub fn keyring_service_for_root(root: Option<&Path>, default_root: Option<&Path>) -> String {
    use sha2::{Digest, Sha256};

    let Some(root) = root.filter(|r| !r.as_os_str().is_empty()) else {
        return KEYRING_SERVICE.to_string();
    };
    // Lexical normalisation only (absolute + no trailing `/`, `.`), so the name
    // is stable whether or not the directory exists yet. A root that names the
    // default directory explicitly is still the default profile.
    let lexical = |p: &Path| -> PathBuf {
        std::path::absolute(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .components()
            .collect()
    };
    let normalised = lexical(root);
    if let Some(default_root) = default_root {
        let default_lexical = lexical(default_root);
        let same_dir = match (normalised.canonicalize(), default_lexical.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if normalised == default_lexical || same_dir {
            return KEYRING_SERVICE.to_string();
        }
    }
    let digest = Sha256::digest(normalised.to_string_lossy().as_bytes());
    // The first 6 bytes are the first 12 hex characters: the same service name.
    format!("{KEYRING_SERVICE}:{}", hex::encode(&digest[..6]))
}

/// Serialises every secrets-blob read-modify-write in THIS process, across all
/// `Config` instances (the per-instance `guard` only covers one instance).
///
/// 2026-11-06 (QA P0 #3): the blob is one JSON value, so two writers that each
/// read, insert their key and write back can drop each other's key. Inside this
/// lock the writer also re-reads the store fresh (not the cache) before
/// writing. Cross-process writers (two daemons on one root) are NOT covered —
/// that needs a cross-process lock or per-key Keychain items (follow-up).
static SECRET_BLOB_WRITE_LOCK: Mutex<()> = Mutex::new(());
/// Longest we wait for one system-keychain operation before reporting it as
/// failed.
///
/// The keyring crate's calls are synchronous FFI (`SecKeychainFindGenericPassword`
/// on macOS) and can park the calling thread indefinitely — observed when an
/// ACL refusal raises an authorisation prompt no headless daemon can answer.
/// A `tokio::time::timeout` around such a call is a deadline that cannot fire:
/// the timer is polled inline by the very task that is blocked. So the bound
/// lives HERE, at the one place every read and write goes through, and is
/// enforced by running the call on its own OS thread and waiting on a channel.
///
/// 30 s is long enough for a human to answer a legitimate keychain prompt, and
/// short enough that a wedged read surfaces in the log as an error that names
/// the keychain — instead of a daemon that serves HTTP, has no provider, and
/// says nothing about why. When it elapses the wedged thread stays parked until
/// the OS returns; that is a real remaining cost, and one parked thread beats a
/// silent daemon.
const KEYRING_OP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
pub const CONFIG_YAML_NAME: &str = "config.yaml";

/// Why a bounded keychain operation produced no result.
#[derive(Debug)]
enum KeyringOpFailure {
    /// The OS call did not return within the deadline. The worker thread is
    /// still parked on it.
    DeadlineElapsed(std::time::Duration),
    /// The worker thread could not be spawned, or exited (panicked) before
    /// sending a result.
    WorkerLost,
}

/// Run one keyring operation on a dedicated OS thread and wait at most
/// `deadline` for its answer. See [`KEYRING_OP_DEADLINE`] for why.
///
/// The `Entry` is constructed on the worker too, so the whole FFI surface is
/// behind the bound. `Ok(Err(_))` is the keyring's own verdict (absent, refused,
/// unavailable) and is classified by the caller; `Err(_)` means there was no
/// verdict at all.
fn run_keyring_op_with_deadline<T: Send + 'static>(
    service: &str,
    operation: impl FnOnce(keyring::Entry) -> Result<T, keyring::Error> + Send + 'static,
    deadline: std::time::Duration,
) -> Result<Result<T, keyring::Error>, KeyringOpFailure> {
    let service = service.to_string();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("keychain-op".to_string())
        .spawn(move || {
            let outcome = Entry::new(&service, KEYRING_USERNAME).and_then(operation);
            // The receiver is gone only if the caller already gave up on us.
            let _ = tx.send(outcome);
        });
    if spawned.is_err() {
        return Err(KeyringOpFailure::WorkerLost);
    }
    match rx.recv_timeout(deadline) {
        Ok(outcome) => Ok(outcome),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Err(KeyringOpFailure::DeadlineElapsed(deadline))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(KeyringOpFailure::WorkerLost),
    }
}

#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("Configuration value not found: {0}")]
    NotFound(String),
    #[error("Failed to deserialize value: {0}")]
    DeserializeError(String),
    #[error("Failed to read config file: {0}")]
    FileError(#[from] std::io::Error),
    #[error("Failed to create config directory: {0}")]
    DirectoryError(String),
    #[error("Failed to access keyring: {0}")]
    KeyringError(String),
    #[error("Failed to lock config file: {0}")]
    LockError(String),
    #[error("Secret stored using file-based fallback")]
    FallbackToFileStorage,
    /// A key configured to come from an external secret manager could not be
    /// read from it.
    ///
    /// This is deliberately NOT `NotFound`: callers treat `NotFound` as "the
    /// user hasn't set this up", and every provider would then report itself
    /// unconfigured — the exact misdiagnosis that cost three investigations
    /// when an unreadable keychain was reported as an empty one. A configured
    /// reference that cannot be read is a FAILURE and says which reference and
    /// why.
    #[error("Couldn't read '{key}' from {source_label}: {detail}")]
    SecretSource {
        key: String,
        /// NOT named `source`: thiserror reserves that name for a nested
        /// `std::error::Error`, and this is a human label ("1Password").
        source_label: String,
        detail: String,
    },
}

impl From<serde_json::Error> for ConfigError {
    fn from(err: serde_json::Error) -> Self {
        ConfigError::DeserializeError(err.to_string())
    }
}

impl From<serde_yaml::Error> for ConfigError {
    fn from(err: serde_yaml::Error) -> Self {
        ConfigError::DeserializeError(err.to_string())
    }
}

impl From<keyring::Error> for ConfigError {
    fn from(err: keyring::Error) -> Self {
        ConfigError::KeyringError(err.to_string())
    }
}

/// Configuration management for Permagent.
///
/// This module provides a flexible configuration system that supports:
/// - Dynamic configuration keys
/// - Multiple value types through serde deserialization
/// - Environment variable overrides
/// - YAML-based configuration file storage
/// - Hot reloading of configuration changes
/// - Secure secret storage in system keyring
///
/// Configuration values are loaded with the following precedence:
/// 1. Environment variables (exact key match)
/// 2. Configuration file (~/.permagent/config.yaml by default)
///
/// Secrets are loaded with the following precedence:
/// 1. Environment variables (exact key match)
/// 2. System keyring (which can be disabled with PERMAGENT_DISABLE_KEYRING)
/// 3. If the keyring is disabled, secrets are stored in a secrets file
///    (~/.permagent/secrets.yaml by default)
///
/// # Examples
///
/// ```no_run
/// use permagent::config::Config;
/// use serde::Deserialize;
///
/// // Get a string value
/// let config = Config::global();
/// let api_key: String = config.get_param("OPENAI_API_KEY").unwrap();
///
/// // Get a complex type
/// #[derive(Deserialize)]
/// struct ServerConfig {
///     host: String,
///     port: u16,
/// }
///
/// let server_config: ServerConfig = config.get_param("server").unwrap();
/// ```
///
/// # Naming Convention
/// we recommend snake_case for keys, and will convert to UPPERCASE when
/// checking for environment overrides. e.g. openai_api_key will check for an
/// environment variable OPENAI_API_KEY
///
/// For permagent-specific configuration, consider prefixing with "permagent_" to avoid conflicts.
pub struct Config {
    config_path: PathBuf,
    defaults_path: Option<PathBuf>,
    secrets: SecretStorage,
    /// Set after this instance observes an unavailable system keyring. Keeping
    /// fallback state here avoids mutating the process environment (which is
    /// shared by unrelated Config instances and threads).
    keyring_fallback_active: AtomicBool,
    guard: Mutex<()>,
    secrets_cache: Arc<Mutex<Option<HashMap<String, Value>>>>,
}

enum SecretStorage {
    /// `read_only`: set_secret/delete_secret refuse (see [`KEYRING_SERVICE_ENV`]).
    Keyring {
        service: String,
        read_only: bool,
    },
    File {
        path: PathBuf,
    },
}

// Global instance
static GLOBAL_CONFIG: OnceCell<Config> = OnceCell::new();

thread_local! {
    /// Config lock files THIS thread already holds. The cross-process config
    /// lock is reentrant per thread: `set_param` holds it across its whole
    /// read-modify-write, and the load inside may itself save (migrations,
    /// backup restore) — re-taking a `flock` on a second descriptor from the
    /// same thread would deadlock against itself.
    static HELD_CONFIG_LOCKS: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Releases a held config lock: forget it for reentrancy, then close the
/// descriptor (which drops the `flock`).
struct ConfigLockGuard {
    path: PathBuf,
    _file: std::fs::File,
}

impl Drop for ConfigLockGuard {
    fn drop(&mut self) {
        HELD_CONFIG_LOCKS.with(|held| {
            let mut held = held.borrow_mut();
            if let Some(i) = held.iter().rposition(|p| p == &self.path) {
                held.remove(i);
            }
        });
    }
}

/// The directory every config read in this test binary resolves under.
#[doc(hidden)]
pub fn test_config_root() -> PathBuf {
    env::temp_dir().join(format!("permagent-test-config-{}", std::process::id()))
}

/// Pin every config read in THIS TEST BINARY to a per-run temp directory.
///
/// `Config::global()` is a `OnceCell`: the first touch fixes the path for the
/// whole process, so a test that sets `PERMAGENT_PATH_ROOT` in its own body has
/// already lost the race. Without this the suite reads the developer's real
/// `~/.permagent/config.yaml` — the Guard flag, the telemetry choice — and a
/// green run proves only that it was green on that machine.
///
/// # Why this is `pub` rather than `#[cfg(test)]`
///
/// `cfg(test)` is set only while compiling THIS crate's own test binary. A
/// dependent crate's tests (`permagent-daemon`) link `permagent` as an ordinary
/// dependency, so a `cfg(test)` initialiser here never runs for them — they kept
/// reading the real config and the real system keyring. That is not theoretical:
/// the daemon's `secret_response_never_serializes_value` hung indefinitely in
/// `Config::get_secret -> all_secrets`, blocked on a macOS keychain
/// authorisation prompt no headless run can answer.
///
/// So it is exported, `#[doc(hidden)]`, for dependent TEST binaries to call from
/// their own `#[ctor]`. It is inert unless called, and calling it from
/// production code would only redirect that process's config to a temp dir —
/// loud and immediate, not silent corruption.
#[doc(hidden)]
pub fn pin_config_to_temp_root_for_tests() {
    forbid_real_side_effects();
    preserve_real_toolchain_homes();
    let root = test_config_root();
    // A pid can be reused; start from an empty directory so a previous run's
    // leftovers cannot decide this one's results.
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).expect("test config root");
    env::set_var("PERMAGENT_PATH_ROOT", &root);
    Config::init_for_tests(&root);
}

/// Set by [`pin_config_to_temp_root_for_tests`], which every dependent test
/// binary's config pin runs (their `cfg(test)` never reaches this crate).
static REAL_SIDE_EFFECTS_FORBIDDEN: AtomicBool = AtomicBool::new(false);

/// True in a test binary. Code that would act on real machine state outside
/// the test root (launchd jobs, LaunchAgent plists, `pip` installs, the user's
/// trading-bot checkout) checks this and refuses, whatever a test configured.
/// Three ways in, so no kind of test binary is missed:
/// - this crate's own `cfg(test)` build;
/// - the `test-side-effect-gate` feature, which every dependent crate enables
///   from its `[dev-dependencies]` (daemon, CLI, brain tests);
/// - [`forbid_real_side_effects`], which every `tests/*.rs` and `examples/*.rs`
///   of THIS crate calls from a `#[ctor]` (a test enforces it). A self
///   dev-dependency enabling the feature would add an edge to `Cargo.lock`,
///   and builds run `--locked`.
pub fn real_side_effects_forbidden() -> bool {
    cfg!(test)
        || cfg!(feature = "test-side-effect-gate")
        || REAL_SIDE_EFFECTS_FORBIDDEN.load(Ordering::SeqCst)
}

/// Arm [`real_side_effects_forbidden`] for this process. For test binaries and
/// examples; [`pin_config_to_temp_root_for_tests`] calls it too.
#[doc(hidden)]
pub fn forbid_real_side_effects() {
    REAL_SIDE_EFFECTS_FORBIDDEN.store(true, Ordering::SeqCst);
    // A test process must never download iCloud-only files. Shells that start
    // cargo can have the materialize policy ON and children inherit it, so a
    // test that walks a folder in ~/Documents blocked for hours on 2026-12-17.
    // Process-wide, and inherited by child processes the tests spawn.
    crate::icloud::set_process_policy(false);
}

/// Pin the toolchain managers to their real homes, before any test points
/// `HOME` at a temporary directory.
///
/// Many tests redirect the process-wide `HOME` (`env_lock`, `set_var`) while
/// other tests in the same process run `cargo`, `rustc` or `rustfmt` through
/// the repository's hermit shims. A shim finds its state and its rustup
/// toolchain under `HOME`, so under a temporary `HOME` it downloaded hermit,
/// rustup and a whole toolchain (about 1.5 GiB) into that temporary directory,
/// which then could not be removed while the download was still writing. Each
/// leaked directory held a full toolchain (18 of them, 26 GiB, on 2026-09-29).
/// Exporting the real locations once, at process start, makes every child
/// process reuse them whatever `HOME` is later. A variable already set, or a
/// location that does not exist, is left alone.
///
/// Public because the lib ctor below covers only this crate's own unit tests:
/// every integration-test binary (`crates/*/tests/*.rs`) links the library
/// without `cfg(test)`, so one that points `HOME` at a tempdir must call this
/// first, before it sets `HOME`.
#[doc(hidden)]
pub fn preserve_real_toolchain_homes() {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let homes: [(&str, &[&str]); 3] = [
        ("RUSTUP_HOME", &[".rustup"]),
        ("CARGO_HOME", &[".cargo"]),
        (
            "HERMIT_STATE_DIR",
            &["Library/Caches/hermit", ".cache/hermit"],
        ),
    ];
    for (var, candidates) in homes {
        if env::var_os(var).is_some() {
            continue;
        }
        if let Some(dir) = candidates
            .iter()
            .map(|candidate| home.join(candidate))
            .find(|dir| dir.is_dir())
        {
            env::set_var(var, dir);
        }
    }
}

#[cfg(test)]
#[ctor::ctor(unsafe)]
fn pin_config_for_this_crates_tests() {
    pin_config_to_temp_root_for_tests();
    crate::session::session_manager::pin_spectral_db_path_for_tests();
}

impl Default for Config {
    fn default() -> Self {
        let config_dir = Paths::config_dir();

        let config_path = config_dir.join(CONFIG_YAML_NAME);

        let defaults_path = find_workspace_or_exe_root().and_then(|root| {
            let path = root.join("defaults.yaml");
            if path.exists() {
                tracing::info!("Found bundled defaults.yaml at: {:?}", path);
                Some(path)
            } else {
                None
            }
        });

        let secrets = if env::var("PERMAGENT_DISABLE_KEYRING").is_ok()
            || keyring_disabled_in_config(&config_path)
        {
            SecretStorage::File {
                path: config_dir.join("secrets.yaml"),
            }
        } else {
            let choice = keyring_service_choice();
            SecretStorage::Keyring {
                service: choice.service,
                read_only: choice.read_only,
            }
        };
        Config {
            config_path,
            defaults_path,
            secrets,
            keyring_fallback_active: AtomicBool::new(false),
            guard: Mutex::new(()),
            secrets_cache: Arc::new(Mutex::new(None)),
        }
    }
}

/// Announce a completed config write on the daemon bus (#629 liveness).
///
/// This lives on `Config` itself rather than on the `/config/*` HTTP handlers
/// on purpose. The handlers are one caller among many — the CLI's `configure`,
/// the provider signup flows, the extension registry, and (next) the agent's
/// own config tools all write through `set_param`/`set_secret`. An emit per
/// handler would be an emit per caller, and every caller added later would be
/// silently missing one. One writer, one announcement.
///
/// `changed` is the "REAL mutations only" gate this bus requires: writing a key
/// back at its current value is a file write but not a change, and a Settings
/// pane must not churn because some bookkeeping key was re-persisted
/// identically.
fn announce_config_change<S: AsRef<str>>(keys: &[S], change: &str, secret: bool, changed: bool) {
    if !changed || keys.is_empty() {
        return;
    }
    // Keep routing caches coherent for every successful config writer, not
    // only the Settings HTTP handlers. In particular, approved config/model
    // changes and CLI/configure flows write through this same Config API.
    // Only key names are inspected; secret values never cross this boundary.
    // Config is also the input to adapter endpoint/auth/billing resolvers and
    // inventory policy keys; provider config-key schemas evolve independently
    // from this module. Invalidate after every actual Config mutation so new
    // routing-relevant keys cannot leave a stale candidate snapshot behind.
    // This runs only after a successful, non-noop mutation; values are never
    // logged here.
    crate::cost_router::invalidate_derived_role_map();
    crate::events::emit(crate::events::config_changed(keys, change, secret));
}

pub trait ConfigValue {
    const KEY: &'static str;
    const DEFAULT: &'static str;
}

macro_rules! config_value {
    ($key:ident, $type:ty) => {
        impl Config {
            pastey::paste! {
                pub fn [<get_ $key:lower>](&self) -> Result<$type, ConfigError> {
                    self.get_param(stringify!($key))
                }
            }
            pastey::paste! {
                pub fn [<set_ $key:lower>](&self, v: impl Into<$type>) -> Result<(), ConfigError> {
                    self.set_param(stringify!($key), &v.into())
                }
            }
        }
    };

    ($key:ident, $inner:ty, $default:expr) => {
        pastey::paste! {
            #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
            #[serde(transparent)]
            pub struct [<$key:camel>]($inner);

            impl ConfigValue for [<$key:camel>] {
                const KEY: &'static str = stringify!($key);
                const DEFAULT: &'static str = $default;
            }

            impl Default for [<$key:camel>] {
                fn default() -> Self {
                    [<$key:camel>]($default.into())
                }
            }

            impl std::ops::Deref for [<$key:camel>] {
                type Target = $inner;

                fn deref(&self) -> &Self::Target {
                    &self.0
                }
            }

            impl std::ops::DerefMut for [<$key:camel>] {
                fn deref_mut(&mut self) -> &mut Self::Target {
                    &mut self.0
                }
            }

            impl std::fmt::Display for [<$key:camel>] {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    write!(f, "{:?}", self.0)
                }
            }

            impl From<$inner> for [<$key:camel>] {
                fn from(value: $inner) -> Self {
                    [<$key:camel>](value)
                }
            }

            impl From<[<$key:camel>]> for $inner {
                fn from(value: [<$key:camel>]) -> $inner {
                    value.0
                }
            }

            config_value!($key, [<$key:camel>]);
        }
    };
}

fn parse_yaml_content(content: &str) -> Result<Mapping, ConfigError> {
    serde_yaml::from_str(content).map_err(|e| e.into())
}

/// Read the PERMAGENT_DISABLE_KEYRING flag from the config file.
///
/// Called before Config is fully initialised, so we do a minimal raw read
/// rather than going through `get_param`.  All errors are treated as `false`
/// (keyring stays enabled) so a missing/malformed file is never fatal here.
fn keyring_disabled_in_config(config_path: &Path) -> bool {
    std::fs::read_to_string(config_path)
        .ok()
        .and_then(|s| parse_yaml_content(&s).ok())
        .and_then(|m| {
            m.get("PERMAGENT_DISABLE_KEYRING")
                .map(|v| v.as_bool().unwrap_or(false) || v.as_str().is_some_and(|s| s == "true"))
        })
        .unwrap_or(false)
}

impl Config {
    /// Get the global configuration instance.
    ///
    /// This will initialize the configuration with the default path (~/.permagent/config.yaml)
    /// if it hasn't been initialized yet.
    pub fn global() -> &'static Config {
        GLOBAL_CONFIG.get_or_init(Config::default)
    }

    /// Pin the process-global config under `root`, with file-backed secrets so the
    /// suite never reaches the developer's system keyring. Returns `false` if the
    /// global was already initialised.
    ///
    /// Exported (hidden) rather than `cfg(test)` so dependent crates' test
    /// binaries can pin too — see [`pin_config_to_temp_root_for_tests`].
    #[doc(hidden)]
    pub fn init_for_tests(root: &Path) -> bool {
        // Create the file up front. A plain read of a missing file creates it
        // (`{}`) outside the write guard, so a reader at binary start could
        // overwrite a value another test had just set.
        let path = root.join(CONFIG_YAML_NAME);
        if !path.exists() {
            let _ = std::fs::create_dir_all(root);
            let _ = std::fs::write(&path, "{}\n");
        }
        let config =
            Config::new_with_file_secrets(root.join(CONFIG_YAML_NAME), root.join("secrets.yaml"))
                .expect("file-backed test config");
        let set = GLOBAL_CONFIG.set(config).is_ok();
        // Read the file once now. `load_raw` creates or migrates a file on a
        // plain read, and doing that on the first read of some test would
        // overwrite a value another test just set.
        if set {
            let _ = Config::global().all_values();
        }
        set
    }

    /// Create a new configuration instance with custom paths
    ///
    /// This is primarily useful for testing or for applications that need
    /// to manage multiple configuration files.
    pub fn new<P: AsRef<Path>>(config_path: P, service: &str) -> Result<Self, ConfigError> {
        Ok(Config {
            config_path: config_path.as_ref().to_path_buf(),
            defaults_path: None,
            secrets: SecretStorage::Keyring {
                service: service.to_string(),
                read_only: false,
            },
            keyring_fallback_active: AtomicBool::new(false),
            guard: Mutex::new(()),
            secrets_cache: Arc::new(Mutex::new(None)),
        })
    }

    /// Create a new configuration instance with custom paths
    ///
    /// This is primarily useful for testing or for applications that need
    /// to manage multiple configuration files.
    pub fn new_with_file_secrets<P1: AsRef<Path>, P2: AsRef<Path>>(
        config_path: P1,
        secrets_path: P2,
    ) -> Result<Self, ConfigError> {
        Ok(Config {
            config_path: config_path.as_ref().to_path_buf(),
            defaults_path: None,
            secrets: SecretStorage::File {
                path: secrets_path.as_ref().to_path_buf(),
            },
            keyring_fallback_active: AtomicBool::new(false),
            guard: Mutex::new(()),
            secrets_cache: Arc::new(Mutex::new(None)),
        })
    }

    pub fn new_with_defaults<P1: AsRef<Path>, P2: AsRef<Path>, P3: AsRef<Path>>(
        config_path: P1,
        secrets_path: P2,
        defaults_path: P3,
    ) -> Result<Self, ConfigError> {
        Ok(Config {
            config_path: config_path.as_ref().to_path_buf(),
            defaults_path: Some(defaults_path.as_ref().to_path_buf()),
            secrets: SecretStorage::File {
                path: secrets_path.as_ref().to_path_buf(),
            },
            keyring_fallback_active: AtomicBool::new(false),
            guard: Mutex::new(()),
            secrets_cache: Arc::new(Mutex::new(None)),
        })
    }

    pub fn exists(&self) -> bool {
        self.config_path.exists()
    }

    pub fn clear(&self) -> Result<(), ConfigError> {
        Ok(std::fs::remove_file(&self.config_path)?)
    }

    pub fn path(&self) -> String {
        self.config_path.to_string_lossy().to_string()
    }

    fn load_raw(&self) -> Result<Mapping, ConfigError> {
        let mut values = if self.config_path.exists() {
            self.load_values_with_recovery()?
        } else {
            // Config file doesn't exist, try to recover from backup first
            tracing::info!("Config file doesn't exist, attempting recovery from backup");

            if let Ok(backup_values) = self.try_restore_from_backup() {
                tracing::info!("Successfully restored config from backup");
                backup_values
            } else {
                // No backup available, create a default config
                tracing::info!("No backup found, creating default configuration");
                let default_config = self.load_init_config_if_exists().unwrap_or_default();
                self.create_and_save_default_config(default_config)?
            }
        };

        // Run migrations on the loaded config
        if crate::config::migrations::run_migrations(&mut values) {
            if let Err(e) = self.save_values(&values) {
                tracing::warn!("Failed to save migrated config: {}", e);
            }
        }

        Ok(values)
    }

    fn load(&self) -> Result<Mapping, ConfigError> {
        let mut values = self.load_raw()?;
        self.merge_missing_defaults(&mut values);
        Ok(values)
    }

    pub fn all_values(&self) -> Result<HashMap<String, Value>, ConfigError> {
        let config_values = self.load()?;
        Ok(HashMap::from_iter(config_values.into_iter().filter_map(
            |(k, v)| {
                k.as_str()
                    .map(|k| k.to_string())
                    .zip(serde_json::to_value(v).ok())
            },
        )))
    }

    // Helper method to create and save default config with consistent logging
    fn create_and_save_default_config(
        &self,
        default_config: Mapping,
    ) -> Result<Mapping, ConfigError> {
        // Try to write the default config to disk
        match self.save_values(&default_config) {
            Ok(_) => {
                if default_config.is_empty() {
                    tracing::info!("Created fresh empty config file");
                } else {
                    tracing::info!(
                        "Created fresh config file from init-config.yaml with {} keys",
                        default_config.len()
                    );
                }
                Ok(default_config)
            }
            Err(write_error) => {
                tracing::error!("Failed to write default config file: {}", write_error);
                // Even if we can't write to disk, return config so app can still run
                Ok(default_config)
            }
        }
    }

    fn load_values_with_recovery(&self) -> Result<Mapping, ConfigError> {
        let file_content = std::fs::read_to_string(&self.config_path)?;

        // A 0-byte / whitespace-only file is the signature of a truncated
        // write, not a user's choice: every config this code writes, even an
        // empty one, serialises as at least `{}`. serde_yaml reads a blank
        // document as a VALID empty mapping, so without this check the next
        // `set_param` saved `{extensions, <key>}` and every other key was gone
        // (the Sep 2026 loss of strix_docker_ssh / GOOSE_TELEMETRY_ENABLED).
        if file_content.trim().is_empty() {
            tracing::error!(
                "Config file {:?} is empty (a truncated write?) — restoring from backup \
                 rather than treating it as a blank configuration",
                self.config_path
            );
            if let Ok(backup_values) = self.try_restore_from_backup() {
                return Ok(backup_values);
            }
            return Ok(Mapping::new());
        }

        match parse_yaml_content(&file_content) {
            Ok(values) => Ok(values),
            Err(parse_error) => {
                tracing::warn!(
                    "Config file appears corrupted, attempting recovery: {}",
                    parse_error
                );

                // FIRST, sideline the corrupted file. Recovery used to write
                // straight over it — and because the single .bak slot is
                // refreshed on every save, one transient parse failure (e.g.
                // the daemon killed mid-write during an install) cascaded into
                // defaults REPLACING the user's config with no copy left
                // anywhere (2026-08-06: provider, model, wizard_complete all
                // destroyed). Whatever recovery does below, the bytes that
                // were in the file survive for manual repair.
                let sidelined = self.config_path.with_file_name(format!(
                    "config.yaml.corrupt-{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0)
                ));
                match std::fs::copy(&self.config_path, &sidelined) {
                    Ok(_) => tracing::error!(
                        "Corrupted config preserved at {} — recover user values from it manually",
                        sidelined.display()
                    ),
                    Err(e) => tracing::error!(
                        "Could not sideline corrupted config ({e}) — recovery continues but \
                         the corrupted bytes may be lost"
                    ),
                }

                // Try to recover from backup
                if let Ok(backup_values) = self.try_restore_from_backup() {
                    tracing::info!("Successfully restored config from backup");
                    return Ok(backup_values);
                }

                // Last resort: create a fresh default config file
                tracing::error!("Could not recover config file, creating fresh default configuration. Original error: {}", parse_error);
                let default_config = self.load_init_config_if_exists().unwrap_or_default();
                self.create_and_save_default_config(default_config)
            }
        }
    }

    fn try_restore_from_backup(&self) -> Result<Mapping, ConfigError> {
        let backup_paths = self.get_backup_paths();

        for backup_path in backup_paths {
            if backup_path.exists() {
                match std::fs::read_to_string(&backup_path) {
                    Ok(backup_content) => {
                        match parse_yaml_content(&backup_content) {
                            Ok(values) => {
                                // Successfully parsed backup, restore it as the main config
                                if let Err(e) = self.save_values(&values) {
                                    tracing::warn!(
                                        "Failed to restore backup as main config: {}",
                                        e
                                    );
                                } else {
                                    tracing::info!(
                                        "Restored config from backup: {:?}",
                                        backup_path
                                    );
                                }
                                return Ok(values);
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "Backup file {:?} is also corrupted: {}",
                                    backup_path,
                                    e
                                );
                                continue;
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Could not read backup file {:?}: {}", backup_path, e);
                        continue;
                    }
                }
            }
        }

        Err(ConfigError::NotFound("No valid backup found".to_string()))
    }

    // Get list of backup file paths in order of preference
    fn get_backup_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();

        // Primary backup (created by backup_config endpoint)
        if let Some(file_name) = self.config_path.file_name() {
            let mut backup_name = file_name.to_os_string();
            backup_name.push(".bak");
            paths.push(self.config_path.with_file_name(backup_name));
        }

        paths
    }

    fn load_init_config_if_exists(&self) -> Result<Mapping, ConfigError> {
        load_init_config_from_workspace()
    }

    fn config_write_target_path(&self) -> Result<PathBuf, ConfigError> {
        let mut path = self.config_path.clone();

        // Follow symlinks so we update the target file without replacing the link itself.
        const MAX_SYMLINK_HOPS: usize = 1;
        let mut hops = 0usize;
        loop {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    if hops >= MAX_SYMLINK_HOPS {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!(
                                "Too many symlink levels (or a cycle) while resolving config path: {:?}",
                                self.config_path
                            ),
                        )
                        .into());
                    }
                    hops += 1;

                    let link = std::fs::read_link(&path)?;
                    path = if link.is_absolute() {
                        link
                    } else {
                        path.parent().unwrap_or_else(|| Path::new(".")).join(link)
                    };
                }
                Ok(_) => return Ok(path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(path),
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// `<config>.lock`, beside the config file. A stable path every writer
    /// agrees on — the old lock was taken on the temp file, which each writer
    /// had already truncated before locking, so it excluded nothing.
    fn lock_path(&self) -> PathBuf {
        let mut name = self
            .config_path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| CONFIG_YAML_NAME.into());
        name.push(".lock");
        self.config_path.with_file_name(name)
    }

    /// Run `f` holding an exclusive advisory lock on [`Self::lock_path`].
    ///
    /// This is what makes a read-modify-write safe ACROSS PROCESSES (the
    /// daemon, CLI sessions, harness runs and test binaries each hold their
    /// own `Config`, whose in-process `guard` mutex protects nothing from the
    /// others) and across `Config` instances in one process: `flock` locks
    /// conflict per open descriptor, so a second instance or thread blocks
    /// until the first has re-read, merged and written. Reentrant per thread.
    fn with_file_lock<R>(
        &self,
        f: impl FnOnce() -> Result<R, ConfigError>,
    ) -> Result<R, ConfigError> {
        let lock_path = self.lock_path();
        if HELD_CONFIG_LOCKS.with(|held| held.borrow().contains(&lock_path)) {
            return f();
        }
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ConfigError::DirectoryError(e.to_string()))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        FileExt::lock_exclusive(&file).map_err(|e| ConfigError::LockError(e.to_string()))?;
        HELD_CONFIG_LOCKS.with(|held| held.borrow_mut().push(lock_path.clone()));
        let _release = ConfigLockGuard {
            path: lock_path,
            _file: file,
        };
        f()
    }

    /// Re-read the config under the cross-process lock, apply `mutate`, and
    /// write the result before releasing the lock. Every non-secret writer goes
    /// through here, so a save can never be built from a snapshot another
    /// process has since changed (the lost update that dropped keys).
    fn modify_values<R>(
        &self,
        mutate: impl FnOnce(&mut Mapping) -> Result<R, ConfigError>,
    ) -> Result<R, ConfigError> {
        let _guard = self.guard.lock().unwrap();
        self.with_file_lock(|| {
            let mut values = self.load_raw()?;
            let out = mutate(&mut values)?;
            self.save_values(&values)?;
            Ok(out)
        })
    }

    fn save_values(&self, values: &Mapping) -> Result<(), ConfigError> {
        self.with_file_lock(|| self.save_values_locked(values))
    }

    fn save_values_locked(&self, values: &Mapping) -> Result<(), ConfigError> {
        // Create backup before writing new config
        self.create_backup_if_needed()?;

        let target_path = self.config_write_target_path()?;

        // Convert to YAML for storage
        let yaml_value = serde_yaml::to_string(values)?;

        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ConfigError::DirectoryError(e.to_string()))?;
        }

        // Write to a temporary file first for atomic operation. The name is
        // unique per writer: the old shared `config.tmp` let writer B's
        // `open(truncate)` empty writer A's finished temp file just before A
        // renamed it into place — publishing a 0-byte config.yaml, which
        // parses as a VALID empty config (see `load_values_with_recovery`).
        // Binaries built before this fix still use `config.tmp` and do not
        // take the lock, so the unique name is what protects us from them.
        let temp_path = {
            let mut name = target_path
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_else(|| CONFIG_YAML_NAME.into());
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            name.push(format!(".tmp.{}.{}", std::process::id(), nanos));
            target_path.with_file_name(name)
        };

        let written = (|| -> Result<(), ConfigError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            file.write_all(yaml_value.as_bytes())?;
            file.sync_all()?;
            // Atomically replace the original file
            std::fs::rename(&temp_path, &target_path)?;
            Ok(())
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temp_path);
        }
        written
    }

    pub fn initialize_if_empty(&self, values: Mapping) -> Result<(), ConfigError> {
        let _guard = self.guard.lock().unwrap();
        self.with_file_lock(|| {
            if !self.exists() {
                self.save_values(&values)
            } else {
                Ok(())
            }
        })
    }

    // Create backup of current config file if it exists and is valid
    fn create_backup_if_needed(&self) -> Result<(), ConfigError> {
        if !self.config_path.exists() {
            return Ok(());
        }

        // Check if current config is valid before backing it up
        let current_content = std::fs::read_to_string(&self.config_path)?;
        if parse_yaml_content(&current_content).is_err() {
            // Don't back up corrupted files
            return Ok(());
        }
        if current_content.trim().is_empty() {
            // A blank file parses as an empty config, so it used to be
            // "backed up" right over the last good copy — the one save that
            // persisted a truncation also destroyed the only way back.
            return Ok(());
        }

        // Create new backup
        if let Some(file_name) = self.config_path.file_name() {
            let mut backup_name = file_name.to_os_string();
            backup_name.push(".bak");
            let backup_path = self.config_path.with_file_name(backup_name);

            if let Err(e) = std::fs::copy(&self.config_path, &backup_path) {
                tracing::warn!("Failed to create config backup: {}", e);
                // Don't fail the entire operation if backup fails
            } else {
                tracing::debug!("Created config backup: {:?}", backup_path);
            }
        }

        Ok(())
    }

    pub fn all_secrets(&self) -> Result<HashMap<String, Value>, ConfigError> {
        let mut cache = self.secrets_cache.lock().unwrap();

        let values = if let Some(ref cached_secrets) = *cache {
            cached_secrets.clone()
        } else {
            tracing::debug!("secrets cache miss, fetching from storage");

            let loaded = match &self.secrets {
                SecretStorage::Keyring { service, .. } => {
                    let result =
                        self.handle_keyring_operation(|entry| entry.get_password(), service, None);

                    match result {
                        Ok(content) => {
                            let values: HashMap<String, Value> = serde_json::from_str(&content)?;
                            values
                        }
                        Err(ConfigError::FallbackToFileStorage) => {
                            self.fallback_to_file_storage()?
                        }
                        Err(ConfigError::KeyringError(msg))
                            if msg.contains("No entry found")
                                || msg.contains("No matching entry found") =>
                        {
                            HashMap::new()
                        }
                        Err(e) => return Err(e),
                    }
                }
                SecretStorage::File { path } => self.read_secrets_from_file(path)?,
            };

            *cache = Some(loaded.clone());
            loaded
        };

        Ok(values)
    }

    /// Parse an environment variable value into a JSON Value.
    ///
    /// This function tries to intelligently parse environment variable values:
    /// 1. First attempts JSON parsing (for structured data)
    /// 2. If that fails, tries primitive type parsing for common cases
    /// 3. Falls back to string if nothing else works
    fn parse_env_value(val: &str) -> Result<Value, ConfigError> {
        // First try JSON parsing - this handles quoted strings, objects, arrays, etc.
        if let Ok(json_value) = serde_json::from_str(val) {
            return Ok(json_value);
        }

        let trimmed = val.trim();

        match trimmed.to_lowercase().as_str() {
            "true" => return Ok(Value::Bool(true)),
            "false" => return Ok(Value::Bool(false)),
            _ => {}
        }

        if let Ok(int_val) = trimmed.parse::<i64>() {
            return Ok(Value::Number(int_val.into()));
        }

        if let Ok(float_val) = trimmed.parse::<f64>() {
            if let Some(num) = serde_json::Number::from_f64(float_val) {
                return Ok(Value::Number(num));
            }
        }

        Ok(Value::String(val.to_string()))
    }

    // check all possible places for a parameter
    pub fn get(&self, key: &str, is_secret: bool) -> Result<Value, ConfigError> {
        if is_secret {
            self.get_secret(key)
        } else {
            self.get_param(key)
        }
    }

    // save a parameter in the appropriate location based on if it's secret or not
    pub fn set<V>(&self, key: &str, value: &V, is_secret: bool) -> Result<(), ConfigError>
    where
        V: Serialize,
    {
        if is_secret {
            self.set_secret(key, value)
        } else {
            self.set_param(key, value)
        }
    }

    /// Get a configuration value (non-secret).
    ///
    /// This will attempt to get the value from (in order):
    /// 1. Environment variable with the uppercase key name
    /// 2. Configuration file (~/.permagent/config.yaml)
    /// 3. Bundled defaults file (defaults.yaml in workspace root or executable directory)
    ///
    /// The value will be deserialized into the requested type. This works with
    /// both simple types (String, i32, etc.) and complex types that implement
    /// serde::Deserialize.
    ///
    /// # Errors
    ///
    /// Returns a ConfigError if:
    /// - The key doesn't exist in any of the above sources
    /// - The value cannot be deserialized into the requested type
    /// - There is an error reading the config file
    pub fn get_param<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<T, ConfigError> {
        if let Some(value) = super::candidate::candidate(key) {
            return Ok(serde_json::from_value(value)?);
        }

        let env_key = key.to_uppercase();
        if let Ok(val) = env::var(&env_key) {
            let value = Self::parse_env_value(&val)?;
            return Ok(serde_json::from_value(value)?);
        }

        let values = self.load()?;
        values
            .get(key)
            .ok_or_else(|| ConfigError::NotFound(key.to_string()))
            .and_then(|v| Ok(serde_yaml::from_value(v.clone())?))
    }

    fn load_defaults(&self) -> Option<Mapping> {
        use std::sync::{Mutex, OnceLock};
        use std::time::SystemTime;
        type DefaultsStamp = (Option<SystemTime>, u64);
        type DefaultsCache = HashMap<PathBuf, (DefaultsStamp, Option<Mapping>)>;
        static CACHE: OnceLock<Mutex<DefaultsCache>> = OnceLock::new();

        let path = self.defaults_path.as_ref()?;
        let meta = std::fs::metadata(path).ok()?;
        let stamp = (meta.modified().ok(), meta.len());
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock() {
            if let Some((cached_stamp, cached_mapping)) = guard.get(path) {
                if *cached_stamp == stamp {
                    return cached_mapping.clone();
                }
            }
        }
        let parsed = std::fs::read_to_string(path)
            .ok()
            .and_then(|content| parse_yaml_content(&content).ok());
        if let Ok(mut guard) = cache.lock() {
            guard.insert(path.clone(), (stamp, parsed.clone()));
        }
        parsed
    }

    fn merge_missing_defaults(&self, values: &mut Mapping) {
        let Some(defaults) = self.load_defaults() else {
            return;
        };

        for (key, default_value) in defaults {
            if !values.contains_key(&key) {
                values.insert(key, default_value);
            }
        }
    }

    /// Set a configuration value in the config file (non-secret).
    ///
    /// This will immediately write the value to the config file. The value
    /// can be any type that can be serialized to JSON/YAML.
    ///
    /// Note that this does not affect environment variables - those can only
    /// be set through the system environment.
    ///
    /// # Errors
    ///
    /// Returns a ConfigError if:
    /// - There is an error reading or writing the config file
    /// - There is an error serializing the value
    pub fn set_param<V: Serialize>(&self, key: &str, value: V) -> Result<(), ConfigError> {
        let yaml_key = serde_yaml::to_value(key)?;
        let yaml_value = serde_yaml::to_value(value)?;
        let changed = self.modify_values(|values| {
            let changed = values.get(&yaml_key) != Some(&yaml_value);
            values.insert(yaml_key, yaml_value);
            Ok(changed)
        })?;
        announce_config_change(&[key], "set", false, changed);
        Ok(())
    }

    /// Update a locally stored connector credential under the same lock as other settings.
    /// A missing entry stays absent when cleaning up an old credential.
    pub fn set_integration_credential(
        &self,
        provider: &str,
        token_path: Option<&Path>,
    ) -> Result<(), ConfigError> {
        let _guard = self.guard.lock().unwrap();
        self.with_file_lock(|| {
            // A credential cleanup must preserve a malformed operator config for repair.
            let mut values = match std::fs::read_to_string(&self.config_path) {
                Ok(content) => parse_yaml_content(&content)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Mapping::new(),
                Err(error) => return Err(error.into()),
            };
            if let Some(path) = token_path {
                let integrations = values
                    .entry("integrations".into())
                    .or_insert_with(|| serde_yaml::Value::Mapping(Mapping::new()))
                    .as_mapping_mut()
                    .ok_or_else(|| {
                        ConfigError::DeserializeError("integrations must be a mapping".into())
                    })?;
                let entry = integrations
                    .entry(provider.into())
                    .or_insert_with(|| serde_yaml::Value::Mapping(Mapping::new()))
                    .as_mapping_mut()
                    .ok_or_else(|| {
                        ConfigError::DeserializeError(format!(
                            "integrations.{provider} must be a mapping"
                        ))
                    })?;
                entry.insert("enabled".into(), true.into());
                entry.insert("token_path".into(), serde_yaml::to_value(path)?);
                entry
                    .entry("type".into())
                    .or_insert_with(|| "credential".into());
            } else {
                let sections = if provider == "gmail" {
                    &["integrations", "extensions"][..]
                } else {
                    &["integrations"][..]
                };
                let mut changed = false;
                for &section in sections {
                    let Some(entries) = values.get_mut(section) else {
                        continue;
                    };
                    let entries = entries.as_mapping_mut().ok_or_else(|| {
                        ConfigError::DeserializeError(format!("{section} must be a mapping"))
                    })?;
                    let Some(entry) = entries.get_mut(provider) else {
                        continue;
                    };
                    let entry = entry.as_mapping_mut().ok_or_else(|| {
                        ConfigError::DeserializeError(format!(
                            "{section}.{provider} must be a mapping"
                        ))
                    })?;
                    if entry.get("enabled").and_then(serde_yaml::Value::as_bool) != Some(false) {
                        entry.insert("enabled".into(), false.into());
                        changed = true;
                    }
                }
                if !changed {
                    return Ok(());
                }
            }
            self.save_values_locked(&values)
        })
    }

    /// Install a batch only if all keys are still unconfigured. Check while
    /// holding the same file lock as the write, including across processes.
    pub(crate) fn set_missing_params(
        &self,
        params: &[(String, String)],
    ) -> Result<bool, ConfigError> {
        if params.is_empty() {
            return Ok(true);
        }
        let changed = {
            let _guard = self.guard.lock().unwrap();
            self.with_file_lock(|| {
                let mut values = self.load_raw()?;
                let mut effective = values.clone();
                self.merge_missing_defaults(&mut effective);
                for (key, value) in params {
                    if env::var_os(key.to_uppercase()).is_some()
                        || effective.contains_key(key.as_str())
                    {
                        return Ok(false);
                    }
                    values.insert(serde_yaml::to_value(key)?, serde_yaml::to_value(value)?);
                }
                self.save_values_locked(&values)?;
                Ok(true)
            })?
        };
        if changed {
            let keys: Vec<_> = params.iter().map(|(k, _)| k).collect();
            announce_config_change(&keys, "set", false, true);
        }
        Ok(changed)
    }

    /// Set several non-secret configuration values with one atomic file write.
    pub fn set_params<I, K, V>(&self, params: I) -> Result<(), ConfigError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: Serialize,
    {
        let mut pairs: Vec<(String, serde_yaml::Value, serde_yaml::Value)> = Vec::new();
        for (key, value) in params {
            pairs.push((
                key.as_ref().to_string(),
                serde_yaml::to_value(key.as_ref())?,
                serde_yaml::to_value(value)?,
            ));
        }
        let changed_keys = self.modify_values(|values| {
            let mut changed_keys: Vec<String> = Vec::new();
            for (key, yaml_key, yaml_value) in pairs {
                if values.get(&yaml_key) != Some(&yaml_value) {
                    changed_keys.push(key);
                }
                values.insert(yaml_key, yaml_value);
            }
            Ok(changed_keys)
        })?;
        announce_config_change(&changed_keys, "set", false, !changed_keys.is_empty());
        Ok(())
    }

    /// Delete a configuration value in the config file.
    ///
    /// This will immediately write the value to the config file. The value
    /// can be any type that can be serialized to JSON/YAML.
    ///
    /// Note that this does not affect environment variables - those can only
    /// be set through the system environment.
    ///
    /// # Errors
    ///
    /// Returns a ConfigError if:
    /// - There is an error reading or writing the config file
    /// - There is an error serializing the value
    pub fn delete(&self, key: &str) -> Result<(), ConfigError> {
        // Re-read and write under the cross-process lock (see `modify_values`).
        let existed = self.modify_values(|values| Ok(values.shift_remove(key).is_some()))?;
        announce_config_change(&[key], "deleted", false, existed);
        Ok(())
    }

    /// The configured per-key source map, e.g.
    /// `secret_sources: { OPENAI_API_KEY: "op://Personal/OpenAI/credential" }`.
    ///
    /// A map that exists but cannot be read as `key: string` is logged LOUDLY
    /// and treated as empty. Failing every secret read because one config entry
    /// is the wrong shape would brick the app over a typo; being quiet about it
    /// would leave the user's references silently inert, which is the worse of
    /// the two failure modes this feature is meant to remove — so it is neither
    /// fatal nor silent.
    pub fn secret_source_map(&self) -> HashMap<String, String> {
        match self.get_param::<HashMap<String, String>>(SECRET_SOURCES_KEY) {
            Ok(map) => map,
            Err(ConfigError::NotFound(_)) => HashMap::new(),
            Err(e) => {
                tracing::error!(
                    "`{SECRET_SOURCES_KEY}` in config.yaml is not a map of key → source \
                     ({e}). Every key will fall back to its default source until this is \
                     fixed; any 1Password/Bitwarden references you configured are NOT in \
                     effect."
                );
                HashMap::new()
            }
        }
    }

    /// The configured default source spec, if any. `None` means keychain.
    pub fn secret_source_default(&self) -> Option<String> {
        self.get_param::<String>(SECRET_SOURCE_DEFAULT_KEY).ok()
    }

    /// Where `key` is read from: explicit per-key source → configured default →
    /// keychain.
    pub fn secret_source_for(&self, key: &str) -> Result<SecretSource, ConfigError> {
        let sources = self.secret_source_map();
        let default = self.secret_source_default();
        secret_source::source_for_key(key, &sources, default.as_deref()).map_err(|e| {
            ConfigError::SecretSource {
                key: key.to_string(),
                source_label: "its configured secret source".to_string(),
                detail: e.to_string(),
            }
        })
    }

    /// Point `key` at `spec` (`"keychain"`, `"file"`, `op://…`, `bw://…`).
    ///
    /// Validated BEFORE it is written: a spec that cannot be parsed is rejected
    /// here rather than persisted and discovered later at read time, when the
    /// only symptom is a provider that stopped working.
    pub fn set_secret_source(&self, key: &str, spec: &str) -> Result<SecretSource, ConfigError> {
        let parsed = SecretSource::parse(spec).map_err(|e| ConfigError::SecretSource {
            key: key.to_string(),
            source_label: "the requested secret source".to_string(),
            detail: e.to_string(),
        })?;

        let mut map = self.secret_source_map();
        // Replace any differently-cased spelling of the same key, or the map
        // ends up with two entries and the lookup answers with whichever one
        // `HashMap` iteration reached first.
        map.retain(|k, _| !k.eq_ignore_ascii_case(key));
        map.insert(key.to_string(), parsed.to_spec());
        self.set_param(SECRET_SOURCES_KEY, &map)?;

        // Anything cached under the OLD source is now a stale answer for this
        // key. Cheap to drop, and a stale "it works" right after an edit is
        // exactly as misleading as a silent fallback.
        secret_source::clear_cache();
        Ok(parsed)
    }

    /// Drop `key`'s explicit source, returning it to the configured default
    /// (and so, normally, to the keychain).
    pub fn clear_secret_source(&self, key: &str) -> Result<(), ConfigError> {
        let mut map = self.secret_source_map();
        let before = map.len();
        map.retain(|k, _| !k.eq_ignore_ascii_case(key));
        if map.len() != before {
            self.set_param(SECRET_SOURCES_KEY, &map)?;
            secret_source::clear_cache();
        }
        Ok(())
    }

    /// Where `SecretSource::File` reads from. The instance's own path when it
    /// has one (tests, and installs with the keyring disabled), otherwise the
    /// standard `~/.permagent/secrets.yaml`.
    fn builtin_secrets_file(&self) -> PathBuf {
        match &self.secrets {
            SecretStorage::File { path } => path.clone(),
            SecretStorage::Keyring { .. } => Self::secrets_file_path(),
        }
    }

    /// Get a secret value.
    ///
    /// Inside [`Candidates::scope`](super::Candidates::scope) a candidate for
    /// the key is the answer. Otherwise the resolution order is:
    /// 1. The key's configured [`SecretSource`], if that source is an external
    ///    password manager. Its answer — success or failure — is FINAL.
    /// 2. Otherwise the built-in store (system keyring, or the secrets file).
    /// 3. Otherwise an environment variable with the uppercase key name.
    ///
    /// The value will be deserialized into the requested type. This works with
    /// both simple types (String, i32, etc.) and complex types that implement
    /// serde::Deserialize.
    ///
    /// # Errors
    ///
    /// Returns a ConfigError if:
    /// - The key doesn't exist in either environment or keyring
    /// - The value cannot be deserialized into the requested type
    /// - There is an error accessing the keyring
    /// - The key's configured external source could not answer
    ///   ([`ConfigError::SecretSource`])
    pub fn get_secret<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<T, ConfigError> {
        if let Some(value) = super::candidate::candidate(key) {
            return Ok(serde_json::from_value(value)?);
        }

        let source = self.secret_source_for(key)?;

        // An external manager's answer is final — including when the answer is
        // "no". Falling through to the keychain here would be the silent
        // fallback the design forbids: the user would see a working key, never
        // learn their reference is broken, and be running on a credential they
        // believe they moved out of the keychain.
        //
        // Note the ordering: this happens BEFORE `all_secrets()`, so a key
        // sourced from 1Password never touches the keychain at all — which is
        // the entire point, since the ACL/partition-list failures that motivated
        // this feature happen on contact.
        if source.backend().is_some() {
            let value = self
                .resolve_external_secret(key, &source)?
                .ok_or_else(|| ConfigError::NotFound(key.to_string()))?;
            return Ok(serde_json::from_value(Value::String(value))?);
        }

        // Built-in stores. The keychain is checked FIRST — it's the
        // authoritative store for user-set secrets (e.g. API keys saved via the
        // Settings UI). Env vars serve only as a bootstrap fallback for initial
        // setup (plist, CI, etc.).
        let values = match source {
            SecretSource::File => self.read_secrets_from_file(&self.builtin_secrets_file())?,
            _ => self.all_secrets()?,
        };
        if let Some(v) = values.get(key) {
            // Only use the stored value if it's non-empty (empty string = removed)
            let is_empty = v.as_str().is_some_and(|s| s.is_empty());
            if !is_empty {
                return Ok(serde_json::from_value(v.clone())?);
            }
        }

        // Fall back to environment variable
        let env_key = key.to_uppercase();
        if let Ok(val) = env::var(&env_key) {
            let value = Self::parse_env_value(&val)?;
            return Ok(serde_json::from_value(value)?);
        }

        Err(ConfigError::NotFound(key.to_string()))
    }

    /// Read one key from an external manager, converting the failure into a
    /// `ConfigError` that names the key and the source.
    ///
    /// The `SecretValue` is unwrapped only at the return, so nothing between
    /// here and the caller can print it: `SecretSourceError` never carries the
    /// value, and `SecretValue`'s `Debug` is redacting.
    fn resolve_external_secret(
        &self,
        key: &str,
        source: &SecretSource,
    ) -> Result<Option<String>, ConfigError> {
        source
            .resolve(secret_source::READ_TIMEOUT)
            .map(|opt| opt.map(secret_source::SecretValue::expose))
            .map_err(|e| ConfigError::SecretSource {
                key: key.to_string(),
                source_label: source.label(),
                detail: e.to_string(),
            })
    }

    /// Get secrets. Checks keychain first (authoritative), then env vars as fallback.
    /// If primary is resolved from env, secondary keys also use env for consistency.
    ///
    /// Keys with an external [`SecretSource`] are resolved through it, one key
    /// at a time — this is the same single read path as `get_secret`, not a
    /// second one, and it is why the source lookup happens per key rather than
    /// once for the group.
    pub fn get_secrets(
        &self,
        primary: &str,
        maybe_secret: &[&str],
    ) -> Result<HashMap<String, String>, ConfigError> {
        // Try keychain first for the primary key. A store that cannot be read
        // is an error, not an empty store: `all_secrets` already maps a
        // genuinely absent entry to an empty map, so anything that reaches
        // here as `Err` is a refusal, a timeout, or corruption — and reporting
        // it as "no keys" is the misdiagnosis this file exists to prevent.
        //
        // A candidate primary counts as stored: the group is then read as it
        // will be once the candidate is saved. It does not come from the store,
        // so a store that cannot be read must not lose it.
        let primary_is_candidate = super::candidate::candidate(primary).is_some();
        let keychain_values = match self.all_secrets() {
            Err(_) if primary_is_candidate => HashMap::new(),
            stored => stored?,
        };
        let primary_in_keychain = primary_is_candidate
            || keychain_values
                .get(primary)
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty());

        let get_value = |key: &str| -> Result<String, ConfigError> {
            if let Some(Value::String(value)) = super::candidate::candidate(key) {
                return Ok(value);
            }
            let source = self.secret_source_for(key)?;
            if source.backend().is_some() {
                // Explicitly configured, so it wins over both the keychain and
                // the group's env-consistency rule — and its failure is
                // reported rather than swallowed, for the primary AND for the
                // secondary keys. A secondary that quietly vanished because
                // 1Password was locked would produce a half-built credential
                // set and a confusing 401 downstream.
                return self
                    .resolve_external_secret(key, &source)?
                    .ok_or_else(|| ConfigError::NotFound(key.to_string()));
            }
            if primary_in_keychain {
                // Keep the group on one source. Falling through to an env var
                // for only a secondary key can combine credentials from two
                // different accounts/configurations.
                keychain_values
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(ToOwned::to_owned)
                    .ok_or_else(|| ConfigError::NotFound(key.to_string()))
            } else {
                // Primary not in keychain — fall back to env for all keys
                env::var(key.to_uppercase()).map_err(|_| ConfigError::NotFound(key.to_string()))
            }
        };

        let mut result = HashMap::new();
        result.insert(primary.to_string(), get_value(primary)?);
        for &key in maybe_secret {
            match get_value(key) {
                Ok(v) => {
                    result.insert(key.to_string(), v);
                }
                // These keys are optional by contract, so an absent one is not
                // an error and never was.
                Err(ConfigError::NotFound(_)) => {}
                // A configured source that FAILED is a different thing from an
                // absent key. Swallowing it here would hand the provider a
                // half-built credential set and turn a fixable "1Password is
                // locked" into an unexplained 401 three layers away.
                Err(e) => return Err(e),
            }
        }
        Ok(result)
    }

    /// Set a secret value in the system keyring.
    ///
    /// This will store the value in a single JSON object in the system keyring,
    /// alongside any other secrets. The value can be any type that can be
    /// serialized to JSON.
    ///
    /// Note that this does not affect environment variables - those can only
    /// be set through the system environment.
    ///
    /// # Errors
    ///
    /// Returns a ConfigError if:
    /// - There is an error accessing the keyring
    /// - There is an error serializing the value
    pub fn set_secret<V>(&self, key: &str, value: &V) -> Result<(), ConfigError>
    where
        V: Serialize,
    {
        self.refuse_read_only_blob(key)?;
        // Refuse to write a key that is READ from somewhere else.
        //
        // The write would succeed, the keychain would hold a value nobody ever
        // reads, and the user would have every reason to believe they had
        // changed the key. That is the write-side twin of a silent fallback,
        // and it is worse here because it also puts a plaintext credential into
        // the store the reference existed to avoid.
        let source = self.secret_source_for(key)?;
        if let Some(backend) = source.backend() {
            return Err(ConfigError::SecretSource {
                key: key.to_string(),
                source_label: source.label(),
                detail: format!(
                    "This key is read from {} ({}), so saving a value here would have no \
                     effect. Change its source back to the keychain first.",
                    backend.display_name(),
                    source.locator()
                ),
            });
        }

        // Lock before reading to prevent race condition.
        let _guard = self.guard.lock().unwrap();
        let _blob = SECRET_BLOB_WRITE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Fresh read inside the lock (QA 2026-11-06): a cached map can predate
        // another writer's key, and writing it back would erase that key.
        self.invalidate_secrets_cache();

        let mut values = self.all_secrets()?;
        let new_value = serde_json::to_value(value)?;
        let changed = values.get(key) != Some(&new_value);
        values.insert(key.to_string(), new_value);

        match &self.secrets {
            SecretStorage::Keyring { service, .. } => {
                let json_value = serde_json::to_string(&values)?;
                match self.handle_keyring_operation(
                    move |entry| entry.set_password(&json_value),
                    service,
                    Some(&values),
                ) {
                    Ok(_) => {}
                    Err(ConfigError::FallbackToFileStorage) => {}
                    Err(e) => return Err(e),
                }
            }
            SecretStorage::File { path } => {
                let yaml_value = serde_yaml::to_string(&values)?;
                write_secrets_file(path, &yaml_value)?;
            }
        };

        self.invalidate_secrets_cache();

        // Name only, flagged secret — see `events::config_changed`.
        announce_config_change(&[key], "set", true, changed);
        Ok(())
    }

    /// Delete a secret from the system keyring.
    ///
    /// This will remove the specified key from the JSON object in the system keyring.
    /// Other secrets will remain unchanged.
    ///
    /// # Errors
    ///
    /// Returns a ConfigError if:
    /// - There is an error accessing the keyring
    /// - There is an error serializing the remaining values
    pub fn delete_secret(&self, key: &str) -> Result<(), ConfigError> {
        self.refuse_read_only_blob(key)?;
        // Lock before reading to prevent race condition.
        let _guard = self.guard.lock().unwrap();
        let _blob = SECRET_BLOB_WRITE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Fresh read inside the lock — see `set_secret`.
        self.invalidate_secrets_cache();

        let mut values = self.all_secrets()?;
        let existed = values.remove(key).is_some();

        match &self.secrets {
            SecretStorage::Keyring { service, .. } => {
                let json_value = serde_json::to_string(&values)?;
                match self.handle_keyring_operation(
                    move |entry| entry.set_password(&json_value),
                    service,
                    Some(&values),
                ) {
                    Ok(_) => {}
                    Err(ConfigError::FallbackToFileStorage) => {}
                    Err(e) => return Err(e),
                }
            }
            SecretStorage::File { path } => {
                let yaml_value = serde_yaml::to_string(&values)?;
                write_secrets_file(path, &yaml_value)?;
            }
        };

        self.invalidate_secrets_cache();

        announce_config_change(&[key], "deleted", true, existed);
        Ok(())
    }

    /// 2026-11-06 (QA P0 #3 repair): a blob borrowed via [`KEYRING_SERVICE_ENV`]
    /// is never written — fail loudly rather than touch the live secrets.
    fn refuse_read_only_blob(&self, key: &str) -> Result<(), ConfigError> {
        match &self.secrets {
            SecretStorage::Keyring {
                service,
                read_only: true,
            } => Err(ConfigError::KeyringError(format!(
                "not saving '{key}': Keychain service '{service}' is read-only in this process \
                 ({KEYRING_SERVICE_ENV} borrows another data root's secrets)"
            ))),
            _ => Ok(()),
        }
    }

    /// Read secrets from a YAML file
    fn read_secrets_from_file(&self, path: &Path) -> Result<HashMap<String, Value>, ConfigError> {
        if path.exists() {
            let file_content = std::fs::read_to_string(path)?;
            let yaml_value: serde_yaml::Value = serde_yaml::from_str(&file_content)?;
            let json_value: Value = serde_json::to_value(yaml_value)?;
            match json_value {
                Value::Object(map) => Ok(map.into_iter().collect()),
                _ => Ok(HashMap::new()),
            }
        } else {
            Ok(HashMap::new())
        }
    }

    /// Get the path to the secrets storage file
    fn secrets_file_path() -> PathBuf {
        Paths::config_dir().join("secrets.yaml")
    }

    /// Fall back to file storage when keyring is unavailable
    fn fallback_to_file_storage(&self) -> Result<HashMap<String, Value>, ConfigError> {
        let path = Self::secrets_file_path();
        self.read_secrets_from_file(&path)
    }

    /// Write secrets to file storage (used for fallback)
    fn write_secrets_to_file(&self, values: &HashMap<String, Value>) -> Result<(), ConfigError> {
        std::fs::create_dir_all(Paths::config_dir())?;
        let path = Self::secrets_file_path();
        let yaml_value = serde_yaml::to_string(values)?;
        write_secrets_file(&path, &yaml_value)?;
        Ok(())
    }

    pub fn invalidate_secrets_cache(&self) {
        let mut cache = self.secrets_cache.lock().unwrap();
        *cache = None;
    }

    /// Check if an error string indicates a keyring availability issue that should trigger fallback
    /// Does this platform error mean the store REFUSED us, rather than being absent?
    ///
    /// macOS reports a keychain authorization refusal as a generic platform
    /// failure, so the variant alone cannot distinguish "no store" from "store said
    /// no". These substrings are the refusal signatures seen from the Security
    /// framework; anything else is treated as genuine unavailability, which keeps
    /// headless and Linux installs falling back as before.
    fn is_authorization_refusal(cause: &str) -> bool {
        let lower = cause.to_ascii_lowercase();
        lower.contains("unable to obtain authorization")
            || lower.contains("authorization denied")
            || lower.contains("user interaction is not allowed")
            || lower.contains("interactionnotallowed")
            || lower.contains("errsecauthfailed")
            // Transient, and the most damaging to get wrong. Observed verbatim
            // on 2026-08-13: "In dark wake, no UI possible" — the display was
            // asleep, so macOS could not show a consent prompt. The store is
            // present and the keys are readable again moments later, but
            // `keyring_fallback_active` is sticky per Config instance: treating
            // this as absence silently degrades the whole process to an empty
            // secrets file until the daemon restarts.
            || lower.contains("dark wake")
            || lower.contains("no ui possible")
    }

    /// Is there NO usable secret store on this machine at all?
    ///
    /// Only that case may fall back to file storage. It is a narrow question,
    /// and it must not be confused with "the store exists but refused us" —
    /// see [`Self::handle_keyring_fallback_error`] for what that confusion
    /// cost.
    ///
    /// Matching is on the keyring crate's TYPED variant, because the two
    /// variants that matter render almost identical text and the previous
    /// substring match could not tell them apart:
    ///
    /// | variant            | Display                                        |
    /// |--------------------|------------------------------------------------|
    /// | `PlatformFailure`  | "Platform secure storage failure: …"           |
    /// | `NoStorageAccess`  | "Couldn't access platform secure storage: …"   |
    ///
    /// Both contain "platform secure storage", so both fell back. Only the
    /// first should.
    fn is_keyring_availability_error(&self, error: &keyring::Error) -> bool {
        match error {
            // The platform layer failed. Usually that means no usable store
            // (a Linux box with no secret service), and falling back keeps
            // those installs working — but macOS routes an AUTHORIZATION
            // refusal through this same variant, so the cause has to be read.
            //
            // Observed 2026-08-13, app-spawned daemon:
            //   "Platform secure storage failure: Unable to obtain
            //    authorization for this operation."
            // The keychain is present, unlocked, and its ACL allows all
            // applications; macOS still refuses because the item's PARTITION
            // LIST does not admit an ad-hoc-signed binary and the daemon is
            // non-interactive, so the consent prompt cannot be shown. The
            // secrets are real and reachable — falling back would hide them.
            keyring::Error::PlatformFailure(cause) => {
                !Self::is_authorization_refusal(&cause.to_string())
            }
            // A store exists and refused us — a locked keychain, or an ACL that
            // does not list this build. The secrets are real and still there,
            // so substituting empty file storage would hide them.
            keyring::Error::NoStorageAccess(_) => false,
            _ => false,
        }
    }

    /// Handle keyring errors, falling back to file storage ONLY when there is
    /// no secret store to talk to.
    ///
    /// Observed 2026-08-12, and the reason this is not a one-line predicate:
    /// rebuilding the desktop app changes its ad-hoc code signature, macOS
    /// binds keychain ACLs to that signature, and the new binary was refused
    /// access to the existing item. The old string match treated that denial
    /// as "keyring unavailable", silently swapped in an EMPTY secrets file,
    /// and every cloud provider then read as unconfigured. Requests went out
    /// with no auth header and the user saw `401 Missing bearer` — concluding
    /// their API keys had been deleted. All 25 were sitting in the keychain
    /// the whole time.
    ///
    /// The rule that prevents a repeat: a PERMISSION error must never be
    /// reported as ABSENCE, and must never cause an empty config to be
    /// synthesised on top of real saved data. Silently substituting empty
    /// state for unreadable state is indistinguishable from data loss, and it
    /// sends the user looking in the wrong place.
    fn handle_keyring_fallback_error<T>(
        &self,
        keyring_err: &keyring::Error,
        fallback_values: Option<&HashMap<String, Value>>,
    ) -> Result<T, ConfigError> {
        if self.is_keyring_availability_error(keyring_err) {
            // Log the UNDERLYING platform cause, not just the variant. Without
            // this the daemon said only "Keyring unavailable" — true, useless,
            // and impossible to act on. The `source()` chain is where the real
            // OS status lives (errSec*, dbus detail); the outer Display is
            // always the same generic sentence.
            let mut cause = keyring_err.to_string();
            let mut src: Option<&(dyn std::error::Error + 'static)> =
                std::error::Error::source(keyring_err);
            while let Some(e) = src {
                cause.push_str(&format!(" <- {e}"));
                src = e.source();
            }
            tracing::warn!(
                "Secret store unavailable; falling back to file storage. Cause: {cause}"
            );
            return self.activate_file_fallback(fallback_values);
        }

        let refused = matches!(keyring_err, keyring::Error::NoStorageAccess(_))
            || matches!(keyring_err, keyring::Error::PlatformFailure(c)
                if Self::is_authorization_refusal(&c.to_string()));
        if refused {
            // Loud on purpose: this is recoverable, but only by a human who
            // knows what to do — and they cannot know while it presents as
            // "no keys configured".
            tracing::error!(
                "Secret store refused access — your saved keys still exist but cannot be read, \
                 so every provider will look unconfigured. On macOS this usually means the app \
                 was rebuilt or updated and its new code signature is not on the keychain item's \
                 access list. Underlying error: {keyring_err}"
            );
        }
        Err(ConfigError::KeyringError(keyring_err.to_string()))
    }

    fn activate_file_fallback<T>(
        &self,
        fallback_values: Option<&HashMap<String, Value>>,
    ) -> Result<T, ConfigError> {
        self.keyring_fallback_active.store(true, Ordering::Release);
        tracing::warn!(
            "Keyring unavailable. Using file storage for secrets for this Config instance."
        );

        if let Some(values) = fallback_values {
            self.write_secrets_to_file(values)?;
        }
        Err(ConfigError::FallbackToFileStorage)
    }

    /// Handle keyring operation with automatic fallback to file storage.
    ///
    /// Every keychain read and write in this type funnels through here, and the
    /// OS call runs under [`KEYRING_OP_DEADLINE`] on its own thread — this is
    /// the single place that guarantees no caller, sync or async, blocks on the
    /// keychain forever.
    fn handle_keyring_operation<T: Send + 'static>(
        &self,
        operation: impl FnOnce(keyring::Entry) -> Result<T, keyring::Error> + Send + 'static,
        service: &str,
        fallback_values: Option<&HashMap<String, Value>>,
    ) -> Result<T, ConfigError> {
        if self.keyring_fallback_active.load(Ordering::Acquire) {
            return self.activate_file_fallback(fallback_values);
        }

        #[cfg(test)]
        if let Some(injected) = tests::injected_keyring_fault() {
            return self.handle_keyring_fallback_error(&injected, fallback_values);
        }

        match run_keyring_op_with_deadline(service, operation, KEYRING_OP_DEADLINE) {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(keyring_err)) => {
                self.handle_keyring_fallback_error(&keyring_err, fallback_values)
            }
            // No verdict from the keychain is not "no keychain": it must not
            // trigger the file fallback (which would synthesise an empty secret
            // set over real saved data) and it must name itself.
            Err(KeyringOpFailure::DeadlineElapsed(deadline)) => {
                tracing::error!(
                    "Secret store did not answer within {:?} — your saved keys still exist but \
                     could not be read this time, so providers may look unconfigured. On macOS \
                     this usually means a keychain authorisation prompt is waiting to be \
                     answered, or the app's code signature is not on the item's access list.",
                    deadline
                );
                Err(ConfigError::KeyringError(format!(
                    "keychain operation did not complete within {deadline:?} (the keychain may \
                     be waiting on an authorisation prompt); saved keys were not read"
                )))
            }
            Err(KeyringOpFailure::WorkerLost) => Err(ConfigError::KeyringError(
                "keychain worker thread exited without a result".to_string(),
            )),
        }
    }
}

config_value!(CLAUDE_CODE_COMMAND, String, "claude");
config_value!(GEMINI_CLI_COMMAND, String, "gemini");
config_value!(CURSOR_AGENT_COMMAND, String, "cursor-agent");
config_value!(CODEX_COMMAND, String, "codex");
config_value!(CODEX_REASONING_EFFORT, String, "high");
config_value!(CODEX_ENABLE_SKILLS, String, "true");
config_value!(CODEX_SKIP_GIT_CHECK, String, "false");
config_value!(CHATGPT_CODEX_REASONING_EFFORT, String, "medium");

config_value!(GOOSE_SEARCH_PATHS, Vec<String>);
impl Config {
    pub fn get_goose_mode(&self) -> Result<GooseMode, ConfigError> {
        let value: Value = self.get_param("GOOSE_MODE")?;
        match serde_json::from_value(value.clone()) {
            Ok(mode) => Ok(mode),
            Err(error) => {
                tracing::warn!(
                    value = %value,
                    %error,
                    "Invalid GOOSE_MODE; falling back to approve mode"
                );
                Ok(GooseMode::Approve)
            }
        }
    }

    pub fn set_goose_mode(&self, value: impl Into<GooseMode>) -> Result<(), ConfigError> {
        self.set_param("GOOSE_MODE", value.into())
    }
}
config_value!(GOOSE_PROVIDER, String);
config_value!(GOOSE_MODEL, String);
config_value!(GOOSE_PROMPT_EDITOR, Option<String>);
config_value!(GOOSE_PROMPT_EDITOR_ALWAYS, Option<bool>);
config_value!(GOOSE_MAX_ACTIVE_AGENTS, usize);
config_value!(GOOSE_DISABLE_SESSION_NAMING, bool);
config_value!(GEMINI3_THINKING_LEVEL, String);
config_value!(CLAUDE_THINKING_TYPE, String);
config_value!(CLAUDE_THINKING_EFFORT, String);
config_value!(CLAUDE_THINKING_BUDGET, i32);
config_value!(GOOSE_DEFAULT_EXTENSION_TIMEOUT, u64);

fn find_workspace_or_exe_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?.to_path_buf();

    let mut path = exe;
    while let Some(parent) = path.parent() {
        let cargo_toml = parent.join("Cargo.toml");
        if cargo_toml.exists() {
            if let Ok(content) = std::fs::read_to_string(&cargo_toml) {
                if content.contains("[workspace]") {
                    return Some(parent.to_path_buf());
                }
            }
        }
        path = parent.to_path_buf();
    }

    Some(exe_dir)
}

pub fn load_init_config_from_workspace() -> Result<Mapping, ConfigError> {
    let root = find_workspace_or_exe_root().ok_or_else(|| {
        ConfigError::FileError(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Could not determine executable path",
        ))
    })?;

    let init_config_path = root.join("init-config.yaml");
    if !init_config_path.exists() {
        return Err(ConfigError::NotFound(
            "init-config.yaml not found".to_string(),
        ));
    }

    let init_content = std::fs::read_to_string(&init_config_path)?;
    parse_yaml_content(&init_content)
}

#[cfg(test)]
mod side_effect_gate_tests {
    use std::path::Path;

    /// Every integration-test binary and example of this crate arms the
    /// side-effect gate at load time: their `cfg(test)` never reaches this lib.
    #[test]
    fn every_test_binary_and_example_forbids_real_side_effects() {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut checked = 0;
        let mut missing = Vec::new();
        for dir in ["tests", "examples"] {
            for entry in std::fs::read_dir(crate_dir.join(dir)).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                checked += 1;
                let source = std::fs::read_to_string(&path).unwrap();
                if !(source.contains("#[ctor::ctor(unsafe)]")
                    && source.contains("permagent::config::base::forbid_real_side_effects();"))
                {
                    missing.push(path.display().to_string());
                }
            }
        }
        assert!(
            checked > 30,
            "found only {checked} files; did the layout move?"
        );
        assert!(
            missing.is_empty(),
            "these test binaries or examples do not call forbid_real_side_effects from a \
             #[ctor]: {missing:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Candidates;
    use std::cell::Cell;

    // ── Keychain fault injection ────────────────────────────────────────
    //
    // The keyring crate exposes no trait to stand a fake store behind, and the
    // suite must never touch the developer's real keychain. This is the
    // minimal seam: `handle_keyring_operation` consults it (under `cfg(test)`
    // only) BEFORE spawning the OS call, and reports the injected error
    // exactly as if the keychain had returned it. Thread-local, so it scopes to
    // the one test that set it — the harness gives each test its own thread.

    thread_local! {
        static INJECTED_KEYRING_FAULT: Cell<Option<fn() -> keyring::Error>> = const { Cell::new(None) };
    }

    pub(super) fn injected_keyring_fault() -> Option<keyring::Error> {
        INJECTED_KEYRING_FAULT.with(|f| f.get().map(|make| make()))
    }

    /// Makes every keychain operation on this thread fail with `make()` until
    /// dropped.
    struct InjectedKeyringFault;

    impl InjectedKeyringFault {
        fn arm(make: fn() -> keyring::Error) -> Self {
            INJECTED_KEYRING_FAULT.with(|f| f.set(Some(make)));
            Self
        }
    }

    impl Drop for InjectedKeyringFault {
        fn drop(&mut self) {
            INJECTED_KEYRING_FAULT.with(|f| f.set(None));
        }
    }

    fn macos_acl_refusal() -> keyring::Error {
        // Verbatim cause the Security framework hands back when the calling
        // binary's code signature is not on the item's access list.
        keyring::Error::PlatformFailure(Box::new(std::io::Error::other(
            "Unable to obtain authorization for this operation.",
        )))
    }

    /// The rule at `handle_keyring_fallback_error`, exercised through the real
    /// read path rather than the classifier alone: a keychain that REFUSES a
    /// read must come back from `get_secret` as an error that names the
    /// refusal. It must not fall back to the secrets file, must not write an
    /// empty secrets file, and must not leave an empty set in the cache for
    /// the next read to report as "no keys configured".
    ///
    /// Historical failure this pins (2026-08-12): a rebuilt binary was refused
    /// the keychain item, the refusal was classed as "keyring unavailable", an
    /// empty secrets file was swapped in, every provider read as unconfigured
    /// and the user concluded 25 saved keys had been deleted.
    #[test]
    fn refused_keychain_read_is_an_error_not_an_empty_secret_set() {
        let cfg = Config::new(
            tempfile::NamedTempFile::new().unwrap().path(),
            "refused-read-test",
        )
        .unwrap();
        let fallback_file = Config::secrets_file_path();
        let fallback_before = std::fs::read(&fallback_file).ok();

        let _fault = InjectedKeyringFault::arm(macos_acl_refusal);

        // The full store: an error, never Ok(empty).
        let all = cfg.all_secrets();
        let Err(ConfigError::KeyringError(msg)) = all else {
            panic!("refused read must be KeyringError, got {all:?}");
        };
        assert!(
            msg.contains("Unable to obtain authorization"),
            "error must name the refusal so the user knows the keys exist and cannot be \
             read; got: {msg}"
        );

        // One key: the same error, not NotFound (which the UI renders as
        // "unconfigured").
        let one: Result<String, _> = cfg.get_secret("OPENAI_API_KEY");
        assert!(
            matches!(&one, Err(ConfigError::KeyringError(m)) if m.contains("Unable to obtain authorization")),
            "get_secret must surface the refusal, got {one:?}"
        );

        // A key group: the same error, not a silent fall-through to env vars.
        let group = cfg.get_secrets("OPENAI_API_KEY", &["OPENAI_CUSTOM_HEADERS"]);
        assert!(
            matches!(&group, Err(ConfigError::KeyringError(_))),
            "get_secrets must surface the refusal, got {group:?}"
        );

        // No fallback was activated, no empty secrets file was synthesised,
        // and nothing was cached — a later read (say, once the ACL is fixed)
        // must go back to the keychain rather than report the empty set.
        assert!(
            !cfg.keyring_fallback_active.load(Ordering::Acquire),
            "a refusal must not switch this Config to file storage"
        );
        assert_eq!(
            std::fs::read(&fallback_file).ok(),
            fallback_before,
            "a refusal must not write (or rewrite) the fallback secrets file"
        );
        assert!(
            cfg.secrets_cache.lock().unwrap().is_none(),
            "a refusal must not leave an empty secret set in the cache"
        );
    }

    /// The bound in `run_keyring_op_with_deadline`: a keychain call that never
    /// returns comes back as a named failure within the deadline, and the
    /// caller's thread is not the one left holding the bag.
    #[test]
    fn keychain_op_that_never_returns_is_reported_within_the_deadline() {
        let deadline = std::time::Duration::from_millis(50);
        let started = std::time::Instant::now();
        let outcome = run_keyring_op_with_deadline(
            "deadline-test",
            |_entry| {
                std::thread::sleep(std::time::Duration::from_secs(2));
                Ok(())
            },
            deadline,
        );
        assert!(
            matches!(outcome, Err(KeyringOpFailure::DeadlineElapsed(d)) if d == deadline),
            "got {outcome:?}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "the caller must be released at the deadline, not when the OS call returns"
        );
    }

    /// The bound must not change the answer when the keychain does answer.
    #[test]
    fn keychain_op_that_returns_in_time_passes_its_verdict_through() {
        let ok = run_keyring_op_with_deadline(
            "deadline-test",
            |_entry| Ok::<_, keyring::Error>("blob".to_string()),
            std::time::Duration::from_secs(5),
        );
        assert!(matches!(ok, Ok(Ok(ref s)) if s == "blob"), "got {ok:?}");

        let refused = run_keyring_op_with_deadline(
            "deadline-test",
            |_entry| Err::<(), _>(macos_acl_refusal()),
            std::time::Duration::from_secs(5),
        );
        assert!(
            matches!(refused, Ok(Err(keyring::Error::PlatformFailure(_)))),
            "got {refused:?}"
        );
    }

    /// Regression, 2026-10-20. Lib tests point `HOME` at a temporary directory
    /// while a sibling test runs a hermit shim (`cargo`, `rustc`, `rustfmt`);
    /// the shim then installed hermit, rustup and a whole toolchain (about
    /// 1.4 GiB, every ~40 s) under that fake `HOME` and the disk filled. The
    /// ctor exports the real toolchain homes first, so a faked `HOME` must not
    /// change where a child process would look.
    #[test]
    fn a_lib_test_that_fakes_home_still_sees_the_real_toolchain_homes_20261020() {
        let fake = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([("HOME", Some(fake.path().to_str().unwrap()))]);
        for var in ["RUSTUP_HOME", "CARGO_HOME", "HERMIT_STATE_DIR"] {
            let Some(value) = env::var_os(var) else {
                // Not set only when the real location does not exist on this machine.
                continue;
            };
            assert!(
                !PathBuf::from(&value).starts_with(fake.path()),
                "{var} follows the faked HOME: {value:?}"
            );
        }
    }

    /// The suite must never read the config of whoever launched it. If this
    /// fails, `Config::global()` resolved to the developer's real
    /// `~/.permagent/config.yaml` and every flag-sensitive test in this binary
    /// is reporting on that machine rather than on the code.
    #[test]
    fn global_config_is_pinned_to_the_test_temp_root() {
        assert_eq!(
            Config::global().config_path,
            test_config_root().join(CONFIG_YAML_NAME)
        );
        // Already initialised — proof the ctor, not some test body, won first access.
        assert!(!Config::init_for_tests(&env::temp_dir().join("too-late")));
    }

    /// Regression, 2026-08-12. Rebuilding the desktop app changed its ad-hoc
    /// code signature; macOS binds keychain ACLs to that signature, so the new
    /// binary was refused the existing item. The old classifier matched the
    /// bare substring "keyring" against the error text — which is present in
    /// essentially every error the crate emits — so a PERMISSION DENIAL was
    /// treated as "no keyring on this machine". An empty secrets file was
    /// synthesised over 25 real saved keys, every provider read as
    /// unconfigured, and requests went out with no auth header.
    ///
    /// A denial must never fall back: doing so is indistinguishable from data
    /// loss and sends the user hunting for keys that were never gone.
    #[test]
    fn access_denied_is_not_treated_as_missing_keyring() {
        let cfg = Config::new(
            tempfile::NamedTempFile::new().unwrap().path(),
            "acl-denial-test",
        )
        .unwrap();

        let denied = keyring::Error::NoStorageAccess(Box::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "SecKeychainSearchCopyNext: The user name or passphrase you entered is not correct",
        )));
        assert!(
            !cfg.is_keyring_availability_error(&denied),
            "an ACL denial is a permission problem, never an availability one"
        );

        let res: Result<String, _> = cfg.handle_keyring_fallback_error(&denied, None);
        assert!(
            matches!(res, Err(ConfigError::KeyringError(_))),
            "must surface the real error, not FallbackToFileStorage"
        );
        assert!(
            !cfg.keyring_fallback_active.load(Ordering::Acquire),
            "must NOT switch to file storage and hide the saved keys"
        );
    }

    /// Regression, 2026-08-13. macOS routes a keychain AUTHORIZATION refusal
    /// through `PlatformFailure`, the same variant a genuinely absent store
    /// uses — so the variant alone was not enough and the daemon silently fell
    /// back while 25 real keys sat readable in an unlocked keychain. This is
    /// the verbatim cause string the app-spawned daemon logged.
    #[test]
    fn macos_authorization_refusal_is_not_treated_as_missing_keyring() {
        let cfg = Config::new(
            tempfile::NamedTempFile::new().unwrap().path(),
            "authz-refusal-test",
        )
        .unwrap();

        let refused = keyring::Error::PlatformFailure(Box::new(std::io::Error::other(
            "Unable to obtain authorization for this operation.",
        )));
        assert!(
            !cfg.is_keyring_availability_error(&refused),
            "a refusal is not an absent store"
        );

        let res: Result<String, _> = cfg.handle_keyring_fallback_error(&refused, None);
        assert!(
            matches!(res, Err(ConfigError::KeyringError(_))),
            "must surface the refusal, not FallbackToFileStorage"
        );
        assert!(
            !cfg.keyring_fallback_active.load(Ordering::Acquire),
            "must not hide 25 readable keys behind empty file storage"
        );
    }

    /// A transient inability to prompt must not poison the process.
    /// `keyring_fallback_active` is sticky per Config instance, so treating a
    /// momentary "cannot show UI" as absence swaps in an empty secrets file
    /// until the daemon restarts — even though the keys become readable again
    /// seconds later. Verbatim cause observed 2026-08-13 with the display
    /// asleep.
    #[test]
    fn transient_no_ui_is_not_treated_as_missing_keyring() {
        let cfg = Config::new(
            tempfile::NamedTempFile::new().unwrap().path(),
            "dark-wake-test",
        )
        .unwrap();

        for cause in ["In dark wake, no UI possible", "No UI possible right now"] {
            let err = keyring::Error::PlatformFailure(Box::new(std::io::Error::other(cause)));
            assert!(
                !cfg.is_keyring_availability_error(&err),
                "transient prompt failure is not absence: {cause}"
            );
            let res: Result<String, _> = cfg.handle_keyring_fallback_error(&err, None);
            assert!(matches!(res, Err(ConfigError::KeyringError(_))));
            assert!(
                !cfg.keyring_fallback_active.load(Ordering::Acquire),
                "must stay on the keyring so a later read can succeed"
            );
        }
    }

    /// The case the fallback genuinely exists for: a Linux box with no secret
    /// service running. That must still fall back, or headless installs break.
    #[test]
    fn absent_secret_service_still_falls_back() {
        let cfg = Config::new(
            tempfile::NamedTempFile::new().unwrap().path(),
            "no-service-test",
        )
        .unwrap();

        let absent = keyring::Error::PlatformFailure(Box::new(std::io::Error::other(
            "dbus: org.freedesktop.secrets not provided by any .service files",
        )));
        assert!(cfg.is_keyring_availability_error(&absent));

        let res: Result<String, _> = cfg.handle_keyring_fallback_error(&absent, None);
        assert!(matches!(res, Err(ConfigError::FallbackToFileStorage)));
        assert!(cfg.keyring_fallback_active.load(Ordering::Acquire));
    }

    use serial_test::serial;
    use tempfile::{NamedTempFile, TempDir};
    #[test]
    fn fill_missing_config_never_partially_overwrites_pins() -> Result<(), ConfigError> {
        let config = new_test_config();
        let batch = [
            ("worker_provider".into(), "local".into()),
            ("worker_model".into(), "coder:7b".into()),
        ];
        config.set_param("worker_model", "manual")?;
        assert!(!config.set_missing_params(&batch)?);
        assert!(config.get_param::<String>("worker_provider").is_err());
        assert_eq!(config.get_param::<String>("worker_model")?, "manual");
        config.delete("worker_model")?;
        assert!(config.set_missing_params(&batch)?);
        assert_eq!(config.get_param::<String>("worker_model")?, "coder:7b");
        assert_eq!(config.get_param::<String>("worker_provider")?, "local");
        assert!(!config.set_missing_params(&batch)?);
        Ok(())
    }

    #[test]
    fn test_basic_config() -> Result<(), ConfigError> {
        let config = new_test_config();

        // Set a simple string value
        config.set_param("test_key", "test_value")?;

        // Test simple string retrieval
        let value: String = config.get_param("test_key")?;
        assert_eq!(value, "test_value");

        // Test with environment variable override
        std::env::set_var("TEST_KEY", "env_value");
        let value: String = config.get_param("test_key")?;
        assert_eq!(value, "env_value");

        Ok(())
    }

    #[test]
    fn test_complex_type() -> Result<(), ConfigError> {
        #[derive(Deserialize, Debug, PartialEq)]
        struct TestStruct {
            field1: String,
            field2: i32,
        }

        let config = new_test_config();

        // Set a complex value
        config.set_param(
            "complex_key",
            serde_json::json!({
                "field1": "hello",
                "field2": 42
            }),
        )?;

        let value: TestStruct = config.get_param("complex_key")?;
        assert_eq!(value.field1, "hello");
        assert_eq!(value.field2, 42);

        Ok(())
    }

    #[test]
    fn test_missing_value() {
        let config = new_test_config();

        let result: Result<String, ConfigError> = config.get_param("nonexistent_key");
        assert!(matches!(result, Err(ConfigError::NotFound(_))));
    }

    #[test]
    fn test_get_goose_mode_defaults_safely() {
        let _guard = env_lock::lock_env([("GOOSE_MODE", None::<&str>)]);
        let config = new_test_config();

        assert_eq!(config.get_goose_mode().unwrap_or_default(), GooseMode::Auto);

        config.set_param("GOOSE_MODE", "approv").unwrap();
        assert_eq!(config.get_goose_mode().unwrap(), GooseMode::Approve);
    }

    #[test]
    fn test_get_goose_mode_parses_valid_values() {
        let _guard = env_lock::lock_env([("GOOSE_MODE", None::<&str>)]);
        let config = new_test_config();

        for (value, expected) in [
            ("auto", GooseMode::Auto),
            ("approve", GooseMode::Approve),
            ("smart_approve", GooseMode::SmartApprove),
            ("chat", GooseMode::Chat),
        ] {
            config.set_param("GOOSE_MODE", value).unwrap();
            assert_eq!(config.get_goose_mode().unwrap(), expected);
        }
    }

    #[test]
    fn test_yaml_formatting() -> Result<(), ConfigError> {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config = Config::new_with_file_secrets(config_file.path(), secrets_file.path())?;

        config.set_param("key1", "value1")?;
        config.set_param("key2", 42)?;

        // Read the file directly to check YAML formatting
        let content = std::fs::read_to_string(config_file.path())?;
        assert!(content.contains("key1: value1"));
        assert!(content.contains("key2: 42"));

        Ok(())
    }

    #[test]
    fn test_value_management() -> Result<(), ConfigError> {
        let config = new_test_config();

        config.set_param("test_key", "test_value")?;
        config.set_param("another_key", 42)?;
        config.set_param("third_key", true)?;

        let _values = config.load()?;

        let result: Result<String, ConfigError> = config.get_param("key");
        assert!(matches!(result, Err(ConfigError::NotFound(_))));

        Ok(())
    }

    #[test]
    fn test_file_based_secrets_management() -> Result<(), ConfigError> {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config = Config::new_with_file_secrets(config_file.path(), secrets_file.path())?;

        config.set_secret("key", &"value")?;

        let value: String = config.get_secret("key")?;
        assert_eq!(value, "value");

        config.delete_secret("key")?;

        let result: Result<String, ConfigError> = config.get_secret("key");
        assert!(matches!(result, Err(ConfigError::NotFound(_))));

        let persisted: HashMap<String, Value> =
            serde_yaml::from_str(&std::fs::read_to_string(secrets_file.path())?)?;
        assert!(
            !persisted.contains_key("key"),
            "deleting a secret must remove the persisted key, not leave an empty ghost entry"
        );

        Ok(())
    }

    #[test]
    #[serial]
    fn test_secret_management() -> Result<(), ConfigError> {
        let config = new_test_config();

        // Test setting and getting a simple secret
        config.set_secret("api_key", &Value::String("secret123".to_string()))?;
        let value: String = config.get_secret("api_key")?;
        assert_eq!(value, "secret123");

        // Keychain takes priority over env var (env is fallback only)
        std::env::set_var("API_KEY", "env_secret");
        let value: String = config.get_secret("api_key")?;
        assert_eq!(value, "secret123");
        std::env::remove_var("API_KEY");

        // Test deleting a secret
        config.delete_secret("api_key")?;
        let result: Result<String, ConfigError> = config.get_secret("api_key");
        assert!(matches!(result, Err(ConfigError::NotFound(_))));

        Ok(())
    }

    #[test]
    fn test_multiple_secrets() -> Result<(), ConfigError> {
        let config = new_test_config();

        // Set multiple secrets
        config.set_secret("key1", &Value::String("secret1".to_string()))?;
        config.set_secret("key2", &Value::String("secret2".to_string()))?;

        // Verify both exist
        let value1: String = config.get_secret("key1")?;
        let value2: String = config.get_secret("key2")?;
        assert_eq!(value1, "secret1");
        assert_eq!(value2, "secret2");

        // Delete one secret
        config.delete_secret("key1")?;

        // Verify key1 is gone but key2 remains
        let result1: Result<String, ConfigError> = config.get_secret("key1");
        let value2: String = config.get_secret("key2")?;
        assert!(matches!(result1, Err(ConfigError::NotFound(_))));
        assert_eq!(value2, "secret2");

        Ok(())
    }

    #[test]
    fn test_concurrent_writes() -> Result<(), ConfigError> {
        use std::sync::{Arc, Barrier, Mutex};
        use std::thread;

        let config = Arc::new(new_test_config());
        let barrier = Arc::new(Barrier::new(3)); // For 3 concurrent threads
        let values = Arc::new(Mutex::new(Mapping::new()));
        let mut handles = vec![];

        // Initialize with empty values
        config.save_values(&Default::default())?;

        // Spawn 3 threads that will try to write simultaneously
        for i in 0..3 {
            let config = Arc::clone(&config);
            let barrier = Arc::clone(&barrier);
            let values = Arc::clone(&values);
            let handle = thread::spawn(move || -> Result<(), ConfigError> {
                // Wait for all threads to reach this point
                barrier.wait();

                // Get the lock and update values
                let mut values = values.lock().unwrap();
                values.insert(
                    serde_yaml::to_value(format!("key{}", i)).unwrap(),
                    serde_yaml::to_value(format!("value{}", i)).unwrap(),
                );

                // Write all values
                config.save_values(&values)?;
                Ok(())
            });
            handles.push(handle);
        }

        // Wait for all threads to complete
        for handle in handles {
            handle.join().unwrap()?;
        }

        // Verify all values were written correctly
        let final_values = config.all_values()?;

        // Print the final values for debugging
        println!("Final values: {:?}", final_values);

        // Check that our 3 keys are present (migrations may add additional keys like "extensions")
        for i in 0..3 {
            let key = format!("key{}", i);
            let value = format!("value{}", i);
            assert!(
                final_values.contains_key(&key),
                "Missing key {} in final values",
                key
            );
            assert_eq!(
                final_values.get(&key).unwrap(),
                &Value::String(value),
                "Incorrect value for key {}",
                key
            );
        }

        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn test_write_follows_symlink() -> Result<(), ConfigError> {
        use std::os::unix::fs as unix_fs;

        let dir = TempDir::new().unwrap();
        let target_path = dir.path().join("real_config.yaml");
        let symlink_path = dir.path().join("config.yaml");

        std::fs::write(&target_path, "{}\n")?;
        unix_fs::symlink(&target_path, &symlink_path)?;

        let secrets_file = NamedTempFile::new().unwrap();
        let config = Config::new_with_file_secrets(&symlink_path, secrets_file.path())?;

        config.set_param("key1", "value1")?;

        let meta = std::fs::symlink_metadata(&symlink_path)?;
        assert!(
            meta.file_type().is_symlink(),
            "config path should remain a symlink"
        );

        let content = std::fs::read_to_string(&symlink_path)?;
        assert!(content.contains("key1: value1"));

        let content = std::fs::read_to_string(&target_path)?;
        assert!(content.contains("key1: value1"));

        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn test_write_fails_on_long_symlink_chain() -> Result<(), ConfigError> {
        use std::os::unix::fs as unix_fs;

        let dir = TempDir::new().unwrap();
        let target_path = dir.path().join("real_config.yaml");
        std::fs::write(&target_path, "{}\n")?;

        // config.yaml -> link1.yaml -> real_config.yaml
        // We only allow following one symlink hop. If there's another symlink, we should fail
        // rather than overwrite the intermediate symlink.
        let config_symlink = dir.path().join("config.yaml");
        let link1 = dir.path().join("link1.yaml");
        unix_fs::symlink(&target_path, &link1)?;
        unix_fs::symlink(&link1, &config_symlink)?;

        let secrets_file = NamedTempFile::new().unwrap();
        let config = Config::new_with_file_secrets(&config_symlink, secrets_file.path())?;

        let err = config.set_param("key1", "value1").unwrap_err();
        assert!(
            err.to_string().contains("Too many symlink levels"),
            "unexpected error: {err}"
        );

        let meta = std::fs::symlink_metadata(&config_symlink)?;
        assert!(
            meta.file_type().is_symlink(),
            "config path should remain a symlink"
        );
        let meta = std::fs::symlink_metadata(&link1)?;
        assert!(
            meta.file_type().is_symlink(),
            "intermediate link should remain a symlink"
        );

        Ok(())
    }

    #[test]
    fn test_config_recovery_from_backup() -> Result<(), ConfigError> {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config = Config::new_with_file_secrets(config_file.path(), secrets_file.path())?;

        // Create a valid config first
        config.set_param("key1", "value1")?;

        // Verify the backup was created by the first write
        let backup_paths = config.get_backup_paths();
        println!("Backup paths: {:?}", backup_paths);
        for (i, path) in backup_paths.iter().enumerate() {
            println!("Backup {} exists: {}", i, path.exists());
        }

        // Make another write to ensure backup is created
        config.set_param("key2", 42)?;

        // Check again
        for (i, path) in backup_paths.iter().enumerate() {
            println!(
                "After second write - Backup {} exists: {}",
                i,
                path.exists()
            );
        }

        // Corrupt the main config file
        std::fs::write(config_file.path(), "invalid: yaml: content: [unclosed")?;

        // Try to load values - should recover from backup
        let recovered_values = config.all_values()?;
        println!("Recovered values: {:?}", recovered_values);

        // Should have recovered the data
        assert!(
            !recovered_values.is_empty(),
            "Should have recovered at least one key"
        );

        Ok(())
    }

    #[test]
    fn test_config_recovery_creates_fresh_file() -> Result<(), ConfigError> {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config = Config::new_with_file_secrets(config_file.path(), secrets_file.path())?;

        // Create a corrupted config file with no backup
        std::fs::write(config_file.path(), "invalid: yaml: content: [unclosed")?;

        // Try to load values - should create a fresh default config
        let recovered_values = config.all_values()?;

        // Note: migrations may add keys like "extensions", so we just verify
        // that no user-defined keys exist (the config was reset)
        assert!(
            !recovered_values.contains_key("key1"),
            "Should not have user keys after recovery"
        );

        // Verify that a clean config file was written to disk
        let file_content = std::fs::read_to_string(config_file.path())?;

        // Should be valid YAML
        let parsed: serde_yaml::Value = serde_yaml::from_str(&file_content)?;
        assert!(parsed.is_mapping());

        // Should be able to load it again without issues
        let _reloaded_values = config.all_values()?;

        Ok(())
    }

    #[test]
    fn test_config_file_creation_when_missing() -> Result<(), ConfigError> {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config_path = config_file.path().to_path_buf();
        let config = Config::new_with_file_secrets(&config_path, secrets_file.path())?;

        // Delete the file to simulate it not existing
        std::fs::remove_file(&config_path)?;
        assert!(!config_path.exists());

        // Try to load values - should create a fresh default config file
        let values = config.all_values()?;

        // Note: migrations may add keys like "extensions", so we just verify
        // that no user-defined keys exist (the config was freshly created)
        assert!(
            !values.contains_key("key1"),
            "Should not have user keys in fresh config"
        );

        // Verify that the config file was created
        assert!(config_path.exists());

        // Verify that it's valid YAML
        let file_content = std::fs::read_to_string(&config_path)?;
        let parsed: serde_yaml::Value = serde_yaml::from_str(&file_content)?;
        assert!(parsed.is_mapping());

        // Should be able to load it again without issues
        let _reloaded_values = config.all_values()?;

        Ok(())
    }

    #[test]
    fn test_config_recovery_from_backup_when_missing() -> Result<(), ConfigError> {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config_path = config_file.path().to_path_buf();
        let config = Config::new_with_file_secrets(&config_path, secrets_file.path())?;

        // First, create a config with some data
        config.set_param("test_key_backup", "backup_value")?;
        config.set_param("another_key", 42)?;

        // Verify the backup was created
        let backup_paths = config.get_backup_paths();
        let primary_backup = &backup_paths[0]; // .bak file

        // Make sure we have a backup by doing another write
        config.set_param("third_key", true)?;
        assert!(primary_backup.exists(), "Backup should exist after writes");

        // Now delete the main config file to simulate it being lost
        std::fs::remove_file(&config_path)?;
        assert!(!config_path.exists());

        // Try to load values - should recover from backup
        let recovered_values = config.all_values()?;

        // Should have recovered the data from backup
        assert!(
            !recovered_values.is_empty(),
            "Should have recovered data from backup"
        );

        // Verify the main config file was restored
        assert!(config_path.exists(), "Main config file should be restored");

        // Verify we can load the data (using a key that won't conflict with env vars)
        if let Ok(backup_value) = config.get_param::<String>("test_key_backup") {
            // If we recovered the key, great!
            assert_eq!(backup_value, "backup_value");
        }
        // Note: Due to back up rotation, we might not get the exact same data,
        // but we should get some data back

        Ok(())
    }

    #[test]
    fn updating_an_integration_preserves_other_settings_and_custom_fields() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new_with_file_secrets(
            dir.path().join("config.yaml"),
            dir.path().join("secrets.yaml"),
        )
        .unwrap();
        config.set_param("model", "local-test").unwrap();
        config
            .set_param(
                "integrations",
                serde_json::json!({
                    "slack": {"type": "stdio", "custom": "keep"},
                    "other": {"enabled": true}
                }),
            )
            .unwrap();
        let token = dir.path().join("secrets/slack_token.json");
        config
            .set_integration_credential("slack", Some(&token))
            .unwrap();
        config.set_integration_credential("gmail", None).unwrap();
        config.set_integration_credential("slack", None).unwrap();
        let raw = std::fs::read_to_string(dir.path().join("config.yaml")).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&raw).unwrap();
        let saved = &doc["integrations"];
        assert_eq!(saved["slack"]["enabled"].as_bool(), Some(false));
        assert_eq!(saved["slack"]["token_path"], token.to_str().unwrap());
        assert_eq!(saved["slack"]["custom"], "keep");
        assert_eq!(saved["slack"]["type"], "stdio");
        assert_eq!(saved["other"]["enabled"].as_bool(), Some(true));
        assert!(saved.get("gmail").is_none());
        assert_eq!(doc["model"], "local-test");
    }

    #[test]
    fn test_atomic_write_prevents_corruption() -> Result<(), ConfigError> {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config = Config::new_with_file_secrets(config_file.path(), secrets_file.path())?;

        // Set initial values
        config.set_param("key1", "value1")?;

        // Verify the config file exists and is valid
        assert!(config_file.path().exists());
        let content = std::fs::read_to_string(config_file.path())?;
        assert!(serde_yaml::from_str::<serde_yaml::Value>(&content).is_ok());

        // The temp file should not exist after successful write
        let temp_path = config_file.path().with_extension("tmp");
        assert!(!temp_path.exists(), "Temporary file should be cleaned up");

        Ok(())
    }

    #[test]
    fn test_backup_rotation() -> Result<(), ConfigError> {
        let config = new_test_config();

        // Create multiple versions to test rotation
        for i in 1..=7 {
            config.set_param("version", i)?;
        }

        let backup_paths = config.get_backup_paths();

        // Should have backups but not more than our limit
        let existing_backups: Vec<_> = backup_paths.iter().filter(|p| p.exists()).collect();
        assert!(
            existing_backups.len() == 1,
            "Should not exceed backup limit"
        ); // .bak + .bak.1 through .bak.5

        Ok(())
    }

    #[test]
    fn test_env_var_parsing_strings() -> Result<(), ConfigError> {
        // Test unquoted strings
        let value = Config::parse_env_value("ANTHROPIC")?;
        assert_eq!(value, Value::String("ANTHROPIC".to_string()));

        // Test strings with spaces
        let value = Config::parse_env_value("hello world")?;
        assert_eq!(value, Value::String("hello world".to_string()));

        // Test JSON quoted strings
        let value = Config::parse_env_value("\"ANTHROPIC\"")?;
        assert_eq!(value, Value::String("ANTHROPIC".to_string()));

        // Test empty string
        let value = Config::parse_env_value("")?;
        assert_eq!(value, Value::String("".to_string()));

        Ok(())
    }

    #[test]
    fn test_env_var_parsing_numbers() -> Result<(), ConfigError> {
        // Test integers
        let value = Config::parse_env_value("42")?;
        assert_eq!(value, Value::Number(42.into()));

        let value = Config::parse_env_value("-123")?;
        assert_eq!(value, Value::Number((-123).into()));

        // Test floats
        let value = Config::parse_env_value("3.41")?;
        assert!(matches!(value, Value::Number(_)));
        if let Value::Number(n) = value {
            assert_eq!(n.as_f64().unwrap(), 3.41);
        }

        let value = Config::parse_env_value("0.01")?;
        assert!(matches!(value, Value::Number(_)));
        if let Value::Number(n) = value {
            assert_eq!(n.as_f64().unwrap(), 0.01);
        }

        // Test zero
        let value = Config::parse_env_value("0")?;
        assert_eq!(value, Value::Number(0.into()));

        let value = Config::parse_env_value("0.0")?;
        assert!(matches!(value, Value::Number(_)));
        if let Value::Number(n) = value {
            assert_eq!(n.as_f64().unwrap(), 0.0);
        }

        // Test numbers starting with decimal point
        let value = Config::parse_env_value(".5")?;
        assert!(matches!(value, Value::Number(_)));
        if let Value::Number(n) = value {
            assert_eq!(n.as_f64().unwrap(), 0.5);
        }

        let value = Config::parse_env_value(".00001")?;
        assert!(matches!(value, Value::Number(_)));
        if let Value::Number(n) = value {
            assert_eq!(n.as_f64().unwrap(), 0.00001);
        }

        Ok(())
    }

    #[test]
    fn test_env_var_parsing_booleans() -> Result<(), ConfigError> {
        // Test true variants
        let value = Config::parse_env_value("true")?;
        assert_eq!(value, Value::Bool(true));

        let value = Config::parse_env_value("True")?;
        assert_eq!(value, Value::Bool(true));

        let value = Config::parse_env_value("TRUE")?;
        assert_eq!(value, Value::Bool(true));

        // Test false variants
        let value = Config::parse_env_value("false")?;
        assert_eq!(value, Value::Bool(false));

        let value = Config::parse_env_value("False")?;
        assert_eq!(value, Value::Bool(false));

        let value = Config::parse_env_value("FALSE")?;
        assert_eq!(value, Value::Bool(false));

        Ok(())
    }

    #[test]
    fn test_env_var_parsing_json() -> Result<(), ConfigError> {
        // Test JSON objects
        let value = Config::parse_env_value("{\"host\": \"localhost\", \"port\": 8080}")?;
        assert!(matches!(value, Value::Object(_)));
        if let Value::Object(obj) = value {
            assert_eq!(
                obj.get("host"),
                Some(&Value::String("localhost".to_string()))
            );
            assert_eq!(obj.get("port"), Some(&Value::Number(8080.into())));
        }

        // Test JSON arrays
        let value = Config::parse_env_value("[1, 2, 3]")?;
        assert!(matches!(value, Value::Array(_)));
        if let Value::Array(arr) = value {
            assert_eq!(arr.len(), 3);
            assert_eq!(arr[0], Value::Number(1.into()));
            assert_eq!(arr[1], Value::Number(2.into()));
            assert_eq!(arr[2], Value::Number(3.into()));
        }

        // Test JSON null
        let value = Config::parse_env_value("null")?;
        assert_eq!(value, Value::Null);

        Ok(())
    }

    #[test]
    fn test_env_var_parsing_edge_cases() -> Result<(), ConfigError> {
        // Test whitespace handling
        let value = Config::parse_env_value(" 42 ")?;
        assert_eq!(value, Value::Number(42.into()));

        let value = Config::parse_env_value(" true ")?;
        assert_eq!(value, Value::Bool(true));

        // Test strings that look like numbers but aren't
        let value = Config::parse_env_value("123abc")?;
        assert_eq!(value, Value::String("123abc".to_string()));

        let value = Config::parse_env_value("abc123")?;
        assert_eq!(value, Value::String("abc123".to_string()));

        // Test strings that look like booleans but aren't
        let value = Config::parse_env_value("truthy")?;
        assert_eq!(value, Value::String("truthy".to_string()));

        let value = Config::parse_env_value("falsy")?;
        assert_eq!(value, Value::String("falsy".to_string()));

        Ok(())
    }

    #[test]
    fn test_env_var_parsing_numeric_edge_cases() -> Result<(), ConfigError> {
        // Test leading zeros (should be treated as integers, not octal)
        let value = Config::parse_env_value("007")?;
        assert_eq!(value, Value::Number(7.into()));

        // Test large numbers
        let value = Config::parse_env_value("9223372036854775807")?; // i64::MAX
        assert_eq!(value, Value::Number(9223372036854775807i64.into()));

        // Test scientific notation (JSON parsing should handle this correctly)
        let value = Config::parse_env_value("1e10")?;
        assert!(matches!(value, Value::Number(_)));
        if let Value::Number(n) = value {
            assert_eq!(n.as_f64().unwrap(), 1e10);
        }

        // Test infinity (should be treated as string)
        let value = Config::parse_env_value("inf")?;
        assert_eq!(value, Value::String("inf".to_string()));

        Ok(())
    }

    #[test]
    fn test_env_var_with_config_integration() -> Result<(), ConfigError> {
        let config = new_test_config();

        // Test string environment variable (the original issue case)
        std::env::set_var("PROVIDER", "ANTHROPIC");
        let value: String = config.get_param("provider")?;
        assert_eq!(value, "ANTHROPIC");

        // Test number environment variable
        std::env::set_var("PORT", "8080");
        let value: i32 = config.get_param("port")?;
        assert_eq!(value, 8080);

        // Test boolean environment variable
        std::env::set_var("ENABLED", "true");
        let value: bool = config.get_param("enabled")?;
        assert!(value);

        // Test JSON object environment variable
        std::env::set_var("CONFIG", "{\"debug\": true, \"level\": 5}");
        #[derive(Deserialize, Debug, PartialEq)]
        struct TestConfig {
            debug: bool,
            level: i32,
        }
        let value: TestConfig = config.get_param("config")?;
        assert!(value.debug);
        assert_eq!(value.level, 5);

        // Clean up
        std::env::remove_var("PROVIDER");
        std::env::remove_var("PORT");
        std::env::remove_var("ENABLED");
        std::env::remove_var("CONFIG");

        Ok(())
    }

    #[test]
    fn test_env_var_precedence_over_config_file() -> Result<(), ConfigError> {
        let config = new_test_config();

        // Set value in config file
        config.set_param("test_precedence", "file_value")?;

        // Verify file value is returned when no env var
        let value: String = config.get_param("test_precedence")?;
        assert_eq!(value, "file_value");

        // Set environment variable
        std::env::set_var("TEST_PRECEDENCE", "env_value");

        // Environment variable should take precedence
        let value: String = config.get_param("test_precedence")?;
        assert_eq!(value, "env_value");

        // Clean up
        std::env::remove_var("TEST_PRECEDENCE");

        Ok(())
    }

    #[test]
    fn toolchain_homes_guard_keeps_preset_vars_and_pins_only_existing_real_dirs() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".rustup")).unwrap();
        std::fs::create_dir(home.path().join(".cargo")).unwrap();
        // Neither Library/Caches/hermit nor .cache/hermit exists under this HOME.
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("RUSTUP_HOME", None),
            ("CARGO_HOME", Some("/already/chosen")),
            ("HERMIT_STATE_DIR", None),
        ]);

        preserve_real_toolchain_homes();

        assert_eq!(
            env::var_os("RUSTUP_HOME"),
            Some(home.path().join(".rustup").into_os_string()),
            "a missing variable is pinned to the real directory that exists"
        );
        assert_eq!(
            env::var("CARGO_HOME").unwrap(),
            "/already/chosen",
            "a variable already set is left alone even when ~/.cargo exists"
        );
        assert!(
            env::var_os("HERMIT_STATE_DIR").is_none(),
            "a location that does not exist is not pinned"
        );
    }

    #[test]
    fn get_secrets_primary_from_env_uses_env_for_secondary() {
        let _guard = env_lock::lock_env([
            ("TEST_PRIMARY", Some("primary_env")),
            ("TEST_SECONDARY", Some("secondary_env")),
        ]);
        let config = new_test_config();
        let secrets = config
            .get_secrets("TEST_PRIMARY", &["TEST_SECONDARY"])
            .unwrap();

        assert_eq!(secrets["TEST_PRIMARY"], "primary_env");
        assert_eq!(secrets["TEST_SECONDARY"], "secondary_env");
    }

    #[test]
    fn get_secrets_primary_from_secret_uses_secret_for_secondary() {
        let _guard = env_lock::lock_env([("TEST_PRIMARY", None::<&str>), ("TEST_SECONDARY", None)]);
        let config = new_test_config();
        config
            .set_secret("TEST_PRIMARY", &"primary_secret")
            .unwrap();
        config
            .set_secret("TEST_SECONDARY", &"secondary_secret")
            .unwrap();

        let secrets = config
            .get_secrets("TEST_PRIMARY", &["TEST_SECONDARY"])
            .unwrap();

        assert_eq!(secrets["TEST_PRIMARY"], "primary_secret");
        assert_eq!(secrets["TEST_SECONDARY"], "secondary_secret");
    }

    #[test]
    fn get_secrets_does_not_mix_keychain_primary_with_env_secondary() {
        let _guard = env_lock::lock_env([
            ("TEST_PRIMARY", None::<&str>),
            ("TEST_SECONDARY", Some("secondary_env")),
        ]);
        let config = new_test_config();
        config
            .set_secret("TEST_PRIMARY", &"primary_secret")
            .unwrap();

        let secrets = config
            .get_secrets("TEST_PRIMARY", &["TEST_SECONDARY"])
            .unwrap();

        assert_eq!(secrets["TEST_PRIMARY"], "primary_secret");
        assert!(!secrets.contains_key("TEST_SECONDARY"));
    }

    #[test]
    fn keyring_fallback_is_instance_local_and_does_not_set_env() {
        let _guard = env_lock::lock_env([("PERMAGENT_DISABLE_KEYRING", None::<&str>)]);
        let config_file = NamedTempFile::new().unwrap();
        let config = Config::new(config_file.path(), "unreachable-test-keyring").unwrap();
        let other_config_file = NamedTempFile::new().unwrap();
        let other_config =
            Config::new(other_config_file.path(), "independent-test-keyring").unwrap();

        let result: Result<(), ConfigError> = config.activate_file_fallback(None);

        assert!(matches!(result, Err(ConfigError::FallbackToFileStorage)));
        assert!(config.keyring_fallback_active.load(Ordering::Acquire));
        assert!(!other_config.keyring_fallback_active.load(Ordering::Acquire));
        assert_eq!(std::env::var_os("PERMAGENT_DISABLE_KEYRING"), None);
    }

    #[test]
    fn get_secrets_primary_missing_returns_error() {
        let _guard = env_lock::lock_env([("TEST_PRIMARY", None::<&str>)]);
        let config = new_test_config();

        let result = config.get_secrets("TEST_PRIMARY", &[]);

        assert!(matches!(result, Err(ConfigError::NotFound(_))));
    }

    #[test]
    fn get_secret_keychain_wins_over_env() {
        let _guard = env_lock::lock_env([("MY_API_KEY", Some("env_value"))]);
        let config = new_test_config();
        config.set_secret("MY_API_KEY", &"keychain_value").unwrap();

        let value: String = config.get_secret("MY_API_KEY").unwrap();
        assert_eq!(
            value, "keychain_value",
            "keychain should take priority over env var"
        );
    }

    #[test]
    fn get_secret_falls_back_to_env_when_keychain_empty() {
        let _guard = env_lock::lock_env([("MY_API_KEY", Some("env_value"))]);
        let config = new_test_config();
        // No keychain entry → env var should be returned

        let value: String = config.get_secret("MY_API_KEY").unwrap();
        assert_eq!(value, "env_value");
    }

    #[test]
    fn get_secret_skips_empty_keychain_value() {
        let _guard = env_lock::lock_env([("MY_API_KEY", Some("env_value"))]);
        let config = new_test_config();
        config.set_secret("MY_API_KEY", &"").unwrap();

        let value: String = config.get_secret("MY_API_KEY").unwrap();
        assert_eq!(
            value, "env_value",
            "empty keychain entry should fall back to env var"
        );
    }

    fn new_test_config() -> Config {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        Config::new_with_file_secrets(config_file.path(), secrets_file.path()).unwrap()
    }

    // ── SecretSource wiring ──────────────────────────────────────────────
    //
    // These exercise the join between `secret_source.rs` and the single read
    // path. The mechanics of talking to `op`/`bw` are tested in that module;
    // what matters here is that `get_secret` HONOURS the configured source and
    // never quietly routes around it.

    /// A `#!/bin/sh` stand-in for `op`, installed via PERMAGENT_OP_BIN.
    #[cfg(unix)]
    fn op_stub(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("op");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    #[cfg(unix)]
    #[serial]
    fn get_secret_reads_from_the_configured_external_source() {
        crate::config::secret_source::clear_cache();
        let dir = TempDir::new().unwrap();
        let bin = op_stub(dir.path(), "printf 'from-1password'");
        let _guard = env_lock::lock_env([
            ("PERMAGENT_OP_BIN", Some(bin.to_str().unwrap())),
            ("MY_API_KEY", None),
        ]);

        let config = new_test_config();
        config
            .set_secret_source("MY_API_KEY", "op://Personal/OpenAI/credential")
            .unwrap();

        let value: String = config.get_secret("MY_API_KEY").unwrap();
        assert_eq!(value, "from-1password");
        crate::config::secret_source::clear_cache();
    }

    #[tokio::test]
    #[cfg(unix)]
    #[serial]
    async fn a_candidate_beats_every_source_and_is_gone_after_its_scope() {
        crate::config::secret_source::clear_cache();
        let dir = TempDir::new().unwrap();
        let bin = op_stub(dir.path(), "printf 'from-1password'");
        let _guard = env_lock::lock_env([
            ("PERMAGENT_OP_BIN", Some(bin.to_str().unwrap())),
            ("STORED_KEY", None),
            ("MANAGED_KEY", None),
            ("ENV_KEY", Some("from-env")),
            ("ENV_PARAM", Some("from-env")),
        ]);

        let config = new_test_config();
        config.set_secret("STORED_KEY", &"from-store").unwrap();
        config
            .set_secret_source("MANAGED_KEY", "op://Personal/OpenAI/credential")
            .unwrap();
        let read = || {
            ["STORED_KEY", "MANAGED_KEY", "ENV_KEY"]
                .map(|key| config.get_secret::<String>(key).unwrap())
        };
        let saved = ["from-store", "from-1password", "from-env"];
        assert_eq!(read(), saved);

        let typed = Candidates::new()
            .with("STORED_KEY", "typed")
            .with("MANAGED_KEY", "typed")
            .with("ENV_KEY", "typed")
            .with("ENV_PARAM", "typed");
        assert!(!format!("{typed:?}").contains("typed"));
        typed
            .scope(async {
                assert_eq!(read(), ["typed"; 3]);
                assert_eq!(config.get_param::<String>("ENV_PARAM").unwrap(), "typed");
                let group = config.get_secrets("STORED_KEY", &["MANAGED_KEY"]).unwrap();
                assert_eq!(group["STORED_KEY"], "typed");
                assert_eq!(group["MANAGED_KEY"], "typed");
                // A save rewrites the whole store: no candidate may slip in.
                config.set_secret("OTHER_KEY", &"other").unwrap();
            })
            .await;

        assert_eq!(read(), saved);
        assert_eq!(config.get_param::<String>("ENV_PARAM").unwrap(), "from-env");
        crate::config::secret_source::clear_cache();
    }

    #[tokio::test]
    async fn a_store_that_refuses_does_not_lose_the_candidate() {
        let cfg = Config::new(
            tempfile::NamedTempFile::new().unwrap().path(),
            "refused-candidate-test",
        )
        .unwrap();
        let _fault = InjectedKeyringFault::arm(macos_acl_refusal);
        let read = || cfg.get_secrets("CANDIDATE_ONLY_KEY", &["CANDIDATE_ONLY_HEADERS"]);

        let typed = Candidates::new().with("CANDIDATE_ONLY_KEY", "typed");
        let group = typed.scope(async { read().unwrap() }).await;
        assert_eq!(group["CANDIDATE_ONLY_KEY"], "typed");
        assert_eq!(group.len(), 1);

        assert!(matches!(read(), Err(ConfigError::KeyringError(_))));
    }

    #[tokio::test]
    async fn a_candidate_does_not_outlive_a_panic_or_a_dropped_future() {
        use futures::FutureExt;
        let config = new_test_config();
        let seen = || config.get_secret::<String>("CANDIDATE_ONLY_KEY").is_ok();
        let typed = Candidates::new().with("CANDIDATE_ONLY_KEY", "typed");

        let panicked = std::panic::AssertUnwindSafe(typed.clone().scope(async {
            if seen() {
                panic!("stopped in the middle");
            }
        }))
        .catch_unwind()
        .await;
        assert!(panicked.is_err());
        assert!(!seen());

        let mut waiting = Box::pin(typed.scope(std::future::pending::<()>()));
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        assert!(!seen());
        drop(waiting);
        assert!(!seen());
    }

    #[tokio::test]
    async fn two_candidates_at_the_same_time_do_not_mix() {
        async fn read(config: &Config, both: &tokio::sync::Barrier, value: &str) -> String {
            Candidates::new()
                .with("CANDIDATE_ONLY_KEY", value)
                .scope(async {
                    both.wait().await;
                    config.get_secret("CANDIDATE_ONLY_KEY").unwrap()
                })
                .await
        }

        let config = new_test_config();
        let both = tokio::sync::Barrier::new(2);
        let (first, second) =
            tokio::join!(read(&config, &both, "one"), read(&config, &both, "two"));
        assert_eq!((first.as_str(), second.as_str()), ("one", "two"));
    }

    /// The rule the whole feature stands on. A configured reference that cannot
    /// be read makes the key UNAVAILABLE. Here the same key is also present in
    /// the built-in store AND in the environment — both of which would "work" —
    /// and neither may be used, because using one would tell the user their
    /// 1Password reference is fine when it is broken.
    #[test]
    #[cfg(unix)]
    #[serial]
    fn a_failing_external_source_never_falls_back_to_the_keychain_or_env() {
        crate::config::secret_source::clear_cache();
        let dir = TempDir::new().unwrap();
        let bin = op_stub(
            dir.path(),
            "echo 'You are not currently signed in.' >&2\nexit 1",
        );
        let _guard = env_lock::lock_env([
            ("PERMAGENT_OP_BIN", Some(bin.to_str().unwrap())),
            ("MY_API_KEY", Some("value-from-env")),
        ]);

        let config = new_test_config();
        // Seed the built-in store first, then move the key to 1Password.
        config
            .set_secret("MY_API_KEY", &"value-from-keychain")
            .unwrap();
        config
            .set_secret_source("MY_API_KEY", "op://Personal/OpenAI/credential")
            .unwrap();

        let err = config.get_secret::<String>("MY_API_KEY").unwrap_err();
        let rendered = err.to_string();
        assert!(
            matches!(err, ConfigError::SecretSource { .. }),
            "must be a source failure, not NotFound (which reads as \
             'user never configured this'): {rendered}"
        );
        assert!(rendered.contains("MY_API_KEY"), "{rendered}");
        assert!(rendered.contains("1Password"), "{rendered}");
        assert!(rendered.contains("not signed in"), "{rendered}");
        assert!(
            !rendered.contains("value-from-keychain") && !rendered.contains("value-from-env"),
            "the fallback values must not appear anywhere: {rendered}"
        );
    }

    /// The stored value must not reach a log, an error, or a `Debug` render on
    /// the failure path. `op` here exits non-zero while shouting the secret on
    /// both channels — the worst-case CLI.
    #[test]
    #[cfg(unix)]
    #[serial]
    fn a_failed_external_read_does_not_leak_the_value() {
        crate::config::secret_source::clear_cache();
        const SECRET: &str = "sk-live-c0ffee1234567890abcdef1234567890";
        let dir = TempDir::new().unwrap();
        let bin = op_stub(
            dir.path(),
            &format!("printf '{SECRET}'\nprintf 'refused {SECRET}' >&2\nexit 1"),
        );
        let _guard = env_lock::lock_env([
            ("PERMAGENT_OP_BIN", Some(bin.to_str().unwrap())),
            ("MY_API_KEY", None),
        ]);

        let config = new_test_config();
        config
            .set_secret_source("MY_API_KEY", "op://Personal/OpenAI/credential")
            .unwrap();

        let err = config.get_secret::<String>("MY_API_KEY").unwrap_err();
        let rendered = format!("{err} | {err:?}");
        assert!(!rendered.contains(SECRET), "secret leaked: {rendered}");
        assert!(!rendered.contains("sk-live"), "secret leaked: {rendered}");
    }

    /// Writing a key that is READ from elsewhere would put a plaintext
    /// credential in the keychain that nothing ever reads, while showing the
    /// user a successful save.
    #[test]
    #[serial]
    fn set_secret_refuses_a_key_owned_by_an_external_source() {
        let _guard = env_lock::lock_env([("MY_API_KEY", None::<&str>)]);
        let config = new_test_config();
        config
            .set_secret_source("MY_API_KEY", "op://Personal/OpenAI/credential")
            .unwrap();

        let err = config
            .set_secret("MY_API_KEY", &"typed-by-hand")
            .unwrap_err();
        assert!(matches!(err, ConfigError::SecretSource { .. }), "{err}");
        assert!(err.to_string().contains("1Password"), "{err}");
    }

    /// Keys with no configured source must behave EXACTLY as before. This is
    /// the "keychain stays the default" guarantee, asserted rather than assumed.
    #[test]
    #[serial]
    fn unconfigured_keys_still_resolve_from_the_builtin_store() {
        let _guard = env_lock::lock_env([("MY_API_KEY", None::<&str>)]);
        let config = new_test_config();
        config.set_secret("MY_API_KEY", &"stored").unwrap();

        assert_eq!(
            config.secret_source_for("MY_API_KEY").unwrap(),
            SecretSource::Keychain
        );
        let value: String = config.get_secret("MY_API_KEY").unwrap();
        assert_eq!(value, "stored");
    }

    #[test]
    #[serial]
    fn secret_sources_round_trip_through_config_and_can_be_cleared() {
        let _guard = env_lock::lock_env([("MY_API_KEY", None::<&str>)]);
        let config = new_test_config();

        config
            .set_secret_source("MY_API_KEY", "op://Personal/OpenAI/credential")
            .unwrap();
        assert_eq!(
            config.secret_source_for("MY_API_KEY").unwrap(),
            SecretSource::OnePassword {
                reference: "op://Personal/OpenAI/credential".into()
            }
        );

        // Re-pointing with different casing must REPLACE, not accumulate — two
        // entries for one key would resolve by HashMap iteration order.
        config
            .set_secret_source("my_api_key", "bw://OpenAI/api-key")
            .unwrap();
        assert_eq!(config.secret_source_map().len(), 1);

        config.clear_secret_source("MY_API_KEY").unwrap();
        assert_eq!(
            config.secret_source_for("MY_API_KEY").unwrap(),
            SecretSource::Keychain
        );
    }

    #[test]
    #[serial]
    fn an_unparseable_source_is_rejected_at_write_time() {
        let config = new_test_config();
        let err = config
            .set_secret_source("MY_API_KEY", "op://Personal/OpenAI")
            .unwrap_err();
        assert!(matches!(err, ConfigError::SecretSource { .. }), "{err}");
        assert!(
            config.secret_source_map().is_empty(),
            "a rejected spec must not be persisted"
        );
    }

    /// A source string that is already in config.yaml but nonsense must make
    /// the key fail loudly, not silently resolve from the keychain.
    #[test]
    #[serial]
    fn an_unparseable_persisted_source_fails_the_read() {
        let _guard = env_lock::lock_env([("MY_API_KEY", Some("value-from-env"))]);
        let config = new_test_config();
        let mut map = HashMap::new();
        map.insert("MY_API_KEY".to_string(), "1password".to_string());
        config.set_param(SECRET_SOURCES_KEY, &map).unwrap();

        let err = config.get_secret::<String>("MY_API_KEY").unwrap_err();
        assert!(matches!(err, ConfigError::SecretSource { .. }), "{err}");
        assert!(
            err.to_string().contains("not a valid secret source"),
            "{err}"
        );
    }

    /// `secret_source_default` may only name a built-in store, and the keychain
    /// stays the answer when nothing is configured.
    #[test]
    #[serial]
    fn configured_default_applies_only_to_unlisted_keys() {
        let _guard = env_lock::lock_env([("MY_API_KEY", None::<&str>), ("OTHER_KEY", None)]);
        let config = new_test_config();
        config
            .set_secret_source("MY_API_KEY", "op://Personal/OpenAI/credential")
            .unwrap();
        config.set_param(SECRET_SOURCE_DEFAULT_KEY, "file").unwrap();

        assert!(matches!(
            config.secret_source_for("MY_API_KEY").unwrap(),
            SecretSource::OnePassword { .. }
        ));
        assert_eq!(
            config.secret_source_for("OTHER_KEY").unwrap(),
            SecretSource::File
        );
    }

    /// Lost update across processes: each process (daemon, CLI, harness, a
    /// test binary) has its OWN `Config`, so the in-process `guard` mutex
    /// never serialised them — two read-modify-writes could interleave and the
    /// later save dropped the earlier one's key. Separate instances on one
    /// file stand in for separate processes (`flock` conflicts per open
    /// descriptor either way). Every key written must survive.
    #[test]
    fn separate_config_instances_never_lose_each_others_writes() {
        use std::sync::{Arc, Barrier};

        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("config.yaml");
        let secrets_path = dir.path().join("secrets.yaml");
        const WRITERS: usize = 6;
        const KEYS_EACH: usize = 8;
        let barrier = Arc::new(Barrier::new(WRITERS));
        let handles: Vec<_> = (0..WRITERS)
            .map(|w| {
                let (config_path, secrets_path) = (config_path.clone(), secrets_path.clone());
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let config = Config::new_with_file_secrets(&config_path, &secrets_path)
                        .expect("config instance");
                    barrier.wait();
                    for k in 0..KEYS_EACH {
                        config
                            .set_param(&format!("lost_update_probe_{w}_{k}"), k as i64)
                            .expect("set_param");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        let reader = Config::new_with_file_secrets(&config_path, &secrets_path).unwrap();
        let values = reader.all_values().unwrap();
        let missing: Vec<String> = (0..WRITERS)
            .flat_map(|w| (0..KEYS_EACH).map(move |k| format!("lost_update_probe_{w}_{k}")))
            .filter(|key| !values.contains_key(key))
            .collect();
        assert!(missing.is_empty(), "lost updates: {missing:?}");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
    }

    /// A 0-byte config.yaml (a truncated publish) parsed as a VALID empty
    /// config: the next save wrote `{extensions, <key>}` and backed the blank
    /// file up over the last good copy. It must restore from the backup
    /// instead, and must never back a blank file up.
    #[test]
    fn a_blank_config_file_restores_from_backup_instead_of_wiping_keys() {
        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("config.yaml");
        let config =
            Config::new_with_file_secrets(&config_path, dir.path().join("secrets.yaml")).unwrap();
        config.set_param("blank_probe_ssh_target", "me@m1").unwrap();
        // This save backs up the file holding the key above.
        config.set_param("blank_probe_second", 2).unwrap();
        let backup = config.get_backup_paths()[0].clone();
        assert!(std::fs::read_to_string(&backup)
            .unwrap()
            .contains("blank_probe_ssh_target"));

        std::fs::write(&config_path, "").unwrap();
        config.set_param("blank_probe_after", "t").unwrap();

        assert_eq!(
            config
                .get_param::<String>("blank_probe_ssh_target")
                .unwrap(),
            "me@m1",
            "a key that was in the last good copy must survive a truncated file"
        );
        assert_eq!(
            config.get_param::<String>("blank_probe_after").unwrap(),
            "t"
        );
        let backup_now = std::fs::read_to_string(&backup).unwrap();
        assert!(
            !backup_now.trim().is_empty(),
            "the blank file must never be backed up over the last good copy"
        );
    }

    /// The 2026-08-06 config destruction: a corrupted config recovered to
    /// defaults with the original bytes written over — the user's provider,
    /// model, and wizard state gone with no copy anywhere. Recovery must
    /// sideline the corrupted file before touching anything.
    #[test]
    #[serial]
    fn corrupted_config_is_sidelined_before_recovery() {
        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("config.yaml");
        let secrets_path = dir.path().join("secrets.yaml");
        let corrupt = "GOOSE_PROVIDER: anthropic\n  broken:\nindent: [unclosed";
        std::fs::write(&config_path, corrupt).unwrap();

        let config = Config::new_with_file_secrets(&config_path, &secrets_path).unwrap();
        // Trigger the recovery path.
        let _ = config.load_raw();

        let sidelined: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.yaml.corrupt-")
            })
            .collect();
        assert_eq!(
            sidelined.len(),
            1,
            "the corrupted bytes must be preserved in a sidelined copy"
        );
        let preserved = std::fs::read_to_string(sidelined[0].path()).unwrap();
        assert_eq!(
            preserved, corrupt,
            "the sidelined copy must hold the original corrupted bytes"
        );
    }

    fn new_test_config_with_defaults(defaults_content: &str) -> (Config, NamedTempFile) {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let defaults_file = NamedTempFile::new().unwrap();
        std::fs::write(defaults_file.path(), defaults_content).unwrap();
        let config = Config::new_with_defaults(
            config_file.path(),
            secrets_file.path(),
            defaults_file.path(),
        )
        .unwrap();
        (config, defaults_file)
    }

    #[test]
    fn test_defaults_fallback_when_key_not_in_config() -> Result<(), ConfigError> {
        let (config, _defaults) =
            new_test_config_with_defaults("SECURITY_PROMPT_ENABLED: true\nsome_key: default_val");

        // Key only in defaults → returns defaults value
        let value: bool = config.get_param("SECURITY_PROMPT_ENABLED")?;
        assert!(value);

        let value: String = config.get_param("some_key")?;
        assert_eq!(value, "default_val");

        Ok(())
    }

    #[test]
    #[serial]
    fn test_full_precedence_env_over_config_over_defaults() -> Result<(), ConfigError> {
        let (config, _defaults) = new_test_config_with_defaults("my_key: from_defaults");

        // Only defaults → returns defaults
        let value: String = config.get_param("my_key")?;
        assert_eq!(value, "from_defaults");

        // Config file overrides defaults
        config.set_param("my_key", "from_config")?;
        let value: String = config.get_param("my_key")?;
        assert_eq!(value, "from_config");

        // Env var overrides config file (and defaults)
        std::env::set_var("MY_KEY", "from_env");
        let value: String = config.get_param("my_key")?;
        assert_eq!(value, "from_env");
        std::env::remove_var("MY_KEY");

        // After removing env var, config file value is back
        let value: String = config.get_param("my_key")?;
        assert_eq!(value, "from_config");

        Ok(())
    }

    #[test]
    fn test_no_defaults_file_behaves_as_before() {
        // Config without defaults (the normal open-source case)
        let config = new_test_config();

        let result: Result<String, ConfigError> = config.get_param("nonexistent_key");
        assert!(matches!(result, Err(ConfigError::NotFound(_))));
    }

    #[test]
    fn test_defaults_not_persisted_on_write() -> Result<(), ConfigError> {
        let (config, _defaults) = new_test_config_with_defaults("default_key: default_value");

        // Read a default value (should work)
        let value: String = config.get_param("default_key")?;
        assert_eq!(value, "default_value");

        // Write a different key
        config.set_param("user_key", "user_value")?;

        // Read config file directly - should NOT contain default_key
        let config_path = PathBuf::from(config.path());
        let file_content = std::fs::read_to_string(&config_path)?;
        assert!(
            !file_content.contains("default_key"),
            "Defaults should not be persisted to config file on write"
        );
        assert!(
            file_content.contains("user_key"),
            "User's key should be in config file"
        );

        // But reading via get_param should still return the default
        let value: String = config.get_param("default_key")?;
        assert_eq!(value, "default_value");

        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn test_secrets_file_created_with_restricted_permissions() -> Result<(), ConfigError> {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let config_file = NamedTempFile::new().unwrap();
        let secrets_path = dir.path().join("secrets.yaml");

        let config = Config::new_with_file_secrets(config_file.path(), &secrets_path)?;
        config.set_secret("key", &"value")?;

        let mode = std::fs::metadata(&secrets_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        Ok(())
    }

    // ── QA 2026-11-06 P0 #3: per-root Keychain service + blob write safety ──

    #[test]
    fn default_root_keeps_the_live_keychain_service() {
        let home = Path::new("/Users/someone/.permagent");
        assert_eq!(keyring_service_for_root(None, Some(home)), KEYRING_SERVICE);
        assert_eq!(
            keyring_service_for_root(Some(Path::new("")), Some(home)),
            KEYRING_SERVICE
        );
        // Naming the default directory explicitly is still the default profile.
        assert_eq!(
            keyring_service_for_root(Some(home), Some(home)),
            KEYRING_SERVICE
        );
        assert_eq!(
            keyring_service_for_root(Some(Path::new("/Users/someone/.permagent/")), Some(home)),
            KEYRING_SERVICE
        );
        assert_eq!(
            KEYRING_SERVICE, "permagent",
            "the live service name is unchanged"
        );
    }

    #[test]
    fn non_default_root_gets_its_own_stable_keychain_service() {
        let home = Path::new("/Users/someone/.permagent");
        let a = keyring_service_for_root(Some(Path::new("/tmp/eval-run-1")), Some(home));
        let a_again = keyring_service_for_root(Some(Path::new("/tmp/eval-run-1/")), Some(home));
        let b = keyring_service_for_root(Some(Path::new("/tmp/eval-run-2")), Some(home));
        assert_ne!(a, KEYRING_SERVICE);
        assert!(a.starts_with("permagent:"), "{a}");
        assert_eq!(a.len(), "permagent:".len() + 12, "{a}");
        assert_eq!(a, a_again, "the name must be stable for one root");
        assert_ne!(a, b, "two roots must not share a blob");
        // No home dir known: an explicit root is still isolated.
        assert_ne!(
            keyring_service_for_root(Some(Path::new("/tmp/eval-run-1")), None),
            KEYRING_SERVICE
        );
    }

    #[test]
    fn this_test_binary_does_not_resolve_the_live_service() {
        // The ctor pins PERMAGENT_PATH_ROOT to a temp root, so the resolver
        // `Config::default` uses must not name the user's real blob.
        let _guard = env_lock::lock_env([(KEYRING_SERVICE_ENV, None::<&str>)]);
        assert_ne!(keyring_service(), KEYRING_SERVICE);
    }

    #[test]
    fn explicit_service_override_borrows_the_live_blob_read_only() {
        let home = Path::new("/Users/someone/.permagent");
        let eval_root = Some(Path::new("/tmp/eval-run-1"));
        let own = keyring_service_for_root(eval_root, Some(home));

        // No override (or a blank one): the root's own, writable service.
        for none in [None, Some(""), Some("  ")] {
            assert_eq!(
                keyring_service_choice_for(none, eval_root, Some(home)),
                KeyringServiceChoice {
                    service: own.clone(),
                    read_only: false
                }
            );
        }
        // The bench/eval opt-in: an eval root reads the live service, read-only.
        assert_eq!(
            keyring_service_choice_for(Some("permagent"), eval_root, Some(home)),
            KeyringServiceChoice {
                service: KEYRING_SERVICE.to_string(),
                read_only: true
            }
        );
        // Naming the root's own service is a no-op: still writable.
        assert_eq!(
            keyring_service_choice_for(Some("permagent"), None, Some(home)),
            KeyringServiceChoice {
                service: KEYRING_SERVICE.to_string(),
                read_only: false
            }
        );
        assert!(!keyring_service_choice_for(Some(&own), eval_root, Some(home)).read_only);
    }

    #[test]
    fn env_override_is_read_by_the_process_resolver() {
        let _guard = env_lock::lock_env([(KEYRING_SERVICE_ENV, Some("permagent"))]);
        // The ctor pins PERMAGENT_PATH_ROOT to a temp root, so this borrows.
        assert_eq!(
            keyring_service_choice(),
            KeyringServiceChoice {
                service: KEYRING_SERVICE.to_string(),
                read_only: true
            }
        );
    }

    #[test]
    fn read_only_keyring_refuses_writes_before_touching_the_keychain() -> Result<(), ConfigError> {
        let config_file = NamedTempFile::new().unwrap();
        let mut config = Config::new(config_file.path(), "permagent-test-never-touched")?;
        config.secrets = SecretStorage::Keyring {
            service: "permagent-test-never-touched".to_string(),
            read_only: true,
        };
        for result in [
            config.set_secret("OPENAI_API_KEY", &"sk-nope"),
            config.delete_secret("OPENAI_API_KEY"),
        ] {
            match result {
                Err(ConfigError::KeyringError(msg)) => {
                    assert!(msg.contains("read-only"), "{msg}");
                    assert!(msg.contains(KEYRING_SERVICE_ENV), "{msg}");
                }
                other => panic!("expected a read-only refusal, got {other:?}"),
            }
        }
        Ok(())
    }

    #[test]
    fn two_writers_on_one_blob_both_keep_their_keys() -> Result<(), ConfigError> {
        let dir = TempDir::new().unwrap();
        let secrets_path = dir.path().join("secrets.yaml");
        let a = Config::new_with_file_secrets(NamedTempFile::new().unwrap().path(), &secrets_path)?;
        let b = Config::new_with_file_secrets(NamedTempFile::new().unwrap().path(), &secrets_path)?;

        // A caches the (empty) blob, then B writes; A's write must re-read
        // fresh instead of writing its stale map back over B's key.
        assert!(a.all_secrets()?.is_empty());
        b.set_secret("FIRST_KEY", &"one")?;
        a.set_secret("SECOND_KEY", &"two")?;
        a.set_secret("THIRD_KEY", &"three")?;

        let fresh =
            Config::new_with_file_secrets(NamedTempFile::new().unwrap().path(), &secrets_path)?;
        let all = fresh.all_secrets()?;
        assert_eq!(all.get("FIRST_KEY"), Some(&Value::from("one")));
        assert_eq!(all.get("SECOND_KEY"), Some(&Value::from("two")));
        assert_eq!(all.get("THIRD_KEY"), Some(&Value::from("three")));

        // Same for delete: B's cached view must neither resurrect the removed
        // key nor drop one written since.
        assert_eq!(b.all_secrets()?.len(), 3);
        a.delete_secret("THIRD_KEY")?;
        b.set_secret("FOURTH_KEY", &"four")?;
        fresh.invalidate_secrets_cache();
        let all = fresh.all_secrets()?;
        assert!(!all.contains_key("THIRD_KEY"), "{all:?}");
        assert_eq!(all.len(), 3, "{all:?}");
        Ok(())
    }
}
