//! Worker availability probing and caching.
//!
//! Checks whether a worker is available on this machine based on its
//! `availability_check` string from agent.yaml.

use std::collections::HashMap;
use std::env;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config::search_path::SearchPaths;

const CACHE_TTL: Duration = Duration::from_secs(300); // 5 minutes

/// Cached probe result for a single worker.
#[derive(Debug, Clone)]
pub struct WorkerAvailability {
    pub available: bool,
    pub last_checked: Instant,
    pub reason: Option<String>,
}

/// Thread-safe cache of worker availability results.
pub struct ProbeCache {
    inner: Mutex<HashMap<String, WorkerAvailability>>,
}

impl Default for ProbeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ProbeCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// Get a cached result if it exists and hasn't expired.
    pub fn get(&self, worker_key: &str) -> Option<WorkerAvailability> {
        let cache = self.inner.lock().unwrap();
        cache.get(worker_key).and_then(|entry| {
            if entry.last_checked.elapsed() < CACHE_TTL {
                Some(entry.clone())
            } else {
                None
            }
        })
    }

    /// Store a probe result.
    pub fn set(&self, worker_key: &str, available: bool, reason: Option<String>) {
        let mut cache = self.inner.lock().unwrap();
        cache.insert(
            worker_key.to_string(),
            WorkerAvailability {
                available,
                last_checked: Instant::now(),
                reason,
            },
        );
    }

    /// Clear all cached results (force re-probe on next access).
    pub fn clear(&self) {
        self.inner.lock().unwrap().clear();
    }

    /// Probe once per worker/configuration pair within the cache TTL.
    ///
    /// The availability check is part of the key, so editing agent.yaml does
    /// not leave the old answer live for five minutes. Callers that rebuild a
    /// prompt every model turn should use this instead of calling
    /// [`probe_worker`] directly: `model_loaded:` may otherwise add a two-
    /// second blocking HTTP timeout for every configured local worker on every
    /// turn.
    pub fn probe(&self, worker_key: &str, check: &str) -> (bool, Option<String>) {
        // Live, ahead of the cache: a toggle must not wait out the cache TTL.
        if is_worker_disabled(worker_key) {
            return (false, Some(worker_disabled_message(worker_key)));
        }
        self.probe_with(worker_key, check, probe_worker)
    }

    /// Cached availability probe without consulting the disabled-worker list.
    /// Used by `/api/agent/workers`, which reports `available` and `enabled`
    /// independently so disabled tools still show whether they are installed.
    pub fn probe_availability(&self, worker_key: &str, check: &str) -> (bool, Option<String>) {
        self.probe_with(worker_key, check, probe_worker)
    }

    fn probe_with<F>(&self, worker_key: &str, check: &str, probe: F) -> (bool, Option<String>)
    where
        F: FnOnce(&str) -> (bool, Option<String>),
    {
        let cache_key = format!("{worker_key}\0{check}");
        if let Some(cached) = self.get(&cache_key) {
            return (cached.available, cached.reason);
        }
        let (available, reason) = probe(check);
        self.set(&cache_key, available, reason.clone());
        (available, reason)
    }
}

// ── Turned-off workers ───────────────────────────────────────────────────

/// `config.yaml` key holding the worker keys the owner has turned off. A
/// separate list (not a `WorkerPersona` field) so an old PUT body of a persona
/// can never silently turn a worker back on, and so shipped-default merging
/// cannot revive one.
pub const DISABLED_WORKERS_KEY: &str = "disabled_workers";

static DISABLED_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// What is known about the turned-off list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffList {
    /// The list as last read (possibly the last good one, if a later read failed).
    Known(Vec<String>),
    /// The very first read failed and nothing is known. External coding tools
    /// are not started until the list can be read: starting one the owner may
    /// have turned off is worse than waiting.
    Unreadable,
}

/// The list as of the last successful read. A config read that fails (a
/// half-written file, a lock timeout) must not turn every tool back on, so an
/// error keeps using this. A key that is simply absent is a good read: nobody
/// is turned off.
static LAST_GOOD_DISABLED: Mutex<Option<Vec<String>>> = Mutex::new(None);
/// The previous read failed (so a repeat failure is not logged again).
static LAST_READ_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The turned-off list, read live from config on every call. It is deliberately
/// never cached, so a toggle takes effect on the very next dispatch, probe or
/// prompt; cached probe results only say whether the binary is installed.
pub fn off_list() -> OffList {
    // Test-only scoped override, per thread: no process-wide environment variable
    // to leak into tests running in parallel.
    #[cfg(test)]
    if let Some(list) = TEST_OFF.with(|t| t.borrow().clone()) {
        return OffList::Known(list);
    }
    read_disabled_with(
        crate::config::Config::global().get_param::<Vec<String>>(DISABLED_WORKERS_KEY),
        &LAST_GOOD_DISABLED,
        &LAST_READ_FAILED,
    )
}

fn read_disabled_with(
    read: Result<Vec<String>, crate::config::ConfigError>,
    last_good: &Mutex<Option<Vec<String>>>,
    failed_before: &std::sync::atomic::AtomicBool,
) -> OffList {
    read_list_with_memory(read, last_good, failed_before, "turned-off tools list")
}

/// A list setting read with a memory of its last good value: an error keeps
/// using that value, and with none known says so ([`OffList::Unreadable`]). The
/// one rule for every list the owner's choices live in.
pub(crate) fn read_list_with_memory(
    read: Result<Vec<String>, crate::config::ConfigError>,
    last_good: &Mutex<Option<Vec<String>>>,
    failed_before: &std::sync::atomic::AtomicBool,
    what: &str,
) -> OffList {
    use std::sync::atomic::Ordering;
    let mut last = last_good
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match read {
        Ok(list) => {
            failed_before.store(false, Ordering::Relaxed);
            *last = Some(list.clone());
            OffList::Known(list)
        }
        Err(crate::config::ConfigError::NotFound(_)) => {
            failed_before.store(false, Ordering::Relaxed);
            *last = Some(Vec::new());
            OffList::Known(Vec::new())
        }
        Err(e) => {
            // One warning per run of failures, not one per worker per dispatch.
            if !failed_before.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    target: "permagentd::agent",
                    "Could not read the {what} ({e}); using the last known list"
                );
            }
            match last.clone() {
                Some(list) => OffList::Known(list),
                None => OffList::Unreadable,
            }
        }
    }
}

/// Strict read for read-then-save: fails on any error except "not set yet", so a
/// toggle can never be saved over a list that could not be read.
pub fn read_list_strict(key: &str) -> Result<Vec<String>, String> {
    match crate::config::Config::global().get_param::<Vec<String>>(key) {
        Ok(list) => Ok(list),
        Err(crate::config::ConfigError::NotFound(_)) => Ok(Vec::new()),
        Err(e) => Err(format!("could not read the current setting: {e}")),
    }
}

/// One read of the off list for a whole selection, so a ranking over many
/// workers reads config once rather than once per worker.
#[derive(Debug, Clone)]
pub struct OffSnapshot {
    list: OffList,
    /// Worker keys that run an external CLI; only filled while the list is
    /// unreadable, when all of them are held back.
    external: std::collections::HashSet<String>,
}

impl OffSnapshot {
    pub fn is_disabled(&self, worker_key: &str) -> bool {
        match &self.list {
            OffList::Known(keys) => keys.iter().any(|k| k == worker_key),
            OffList::Unreadable => self.external.contains(worker_key),
        }
    }

    pub fn is_unreadable(&self) -> bool {
        self.list == OffList::Unreadable
    }
}

/// Read the off list once.
pub fn off_snapshot() -> OffSnapshot {
    snapshot_of(off_list())
}

fn snapshot_of(list: OffList) -> OffSnapshot {
    let external = if list == OffList::Unreadable {
        worker_bins().into_keys().collect()
    } else {
        Default::default()
    };
    OffSnapshot { list, external }
}

/// Worker keys currently turned off (empty while the list is unreadable; use
/// [`is_worker_disabled`] or [`off_snapshot`] to decide whether to start something).
pub fn disabled_worker_keys() -> Vec<String> {
    match off_list() {
        OffList::Known(keys) => keys,
        OffList::Unreadable => Vec::new(),
    }
}

/// Tool family of a program name or CLI-adapter name, so `claude`,
/// `claude-code` and `claude-agent-acp` are one tool.
fn program_family(program_base: &str) -> String {
    let b = program_base.replace('_', "-");
    match b.as_str() {
        "claude" | "claude-code" | "claude-acp" | "claude-agent-acp" => "claude".to_string(),
        "codex" | "codex-acp" => "codex".to_string(),
        "cursor-agent" | "cursor-agent-acp" => "cursor".to_string(),
        "agy" | "antigravity" => "antigravity".to_string(),
        "gemini" | "gemini-cli" => "gemini".to_string(),
        // The bare `cursor` program opens the editor, which is not the
        // subscription's coding agent; it never matches a tool family.
        "cursor" => "cursor-editor".to_string(),
        _ => b,
    }
}

/// Tool family of a worker key (`cursor` is the Cursor agent here, unlike the
/// bare `cursor` program, which is the editor).
fn key_family(worker_key: &str) -> String {
    match worker_key.replace('_', "-").as_str() {
        "cursor" => "cursor".to_string(),
        other => program_family(other),
    }
}

/// Program name of a path or bare command, lower-cased.
fn program_base(p: &str) -> String {
    std::path::Path::new(p)
        .file_name()
        .and_then(|b| b.to_str())
        .unwrap_or(p)
        .to_ascii_lowercase()
}

/// Pure core of [`disabled_worker_for_program`]: `bins` maps a worker key to the
/// program its engine runs.
fn match_disabled_program(
    disabled: &[String],
    bins: &std::collections::HashMap<String, String>,
    program: &str,
) -> Option<String> {
    let wanted = program_family(&program_base(program));
    disabled
        .iter()
        .find(|key| {
            let by_bin = bins
                .get(*key)
                .is_some_and(|b| program_family(&program_base(b)) == wanted);
            by_bin || key_family(key) == wanted
        })
        .cloned()
}

const WRAPPERS: &[&str] = &[
    "env",
    "exec",
    "command",
    "nohup",
    "sudo",
    "time",
    "npx",
    "bunx",
    "pnpx",
    "caffeinate",
    "timeout",
    "nice",
    "xargs",
    "setsid",
];

/// The flags of a wrapper that take a value (the next word), so the value is
/// not read as the program. Anything else starting with `-` is a lone flag.
fn wrapper_value_flags(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "env" => &["-u", "-C", "-S"],
        "sudo" => &["-u", "-g", "-C", "-h", "-p", "-r", "-t"],
        "nice" => &["-n"],
        "timeout" => &["-s", "-k"],
        "caffeinate" => &["-t", "-w"],
        "xargs" => &["-n", "-I", "-L", "-P", "-s", "-E", "-d"],
        "time" => &["-f", "-o"],
        "npx" => &["-p", "--package"],
        "exec" => &["-a"],
        _ => &[],
    }
}

/// `NAME=value` (a shell variable assignment), whatever the value holds.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Split a command line into simple commands at `&&`, `||`, `;`, `|`, `&` and
/// newlines that are not inside quotes, each as unquoted words.
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    let end_word = |cur: &mut String, in_word: &mut bool, words: &mut Vec<String>| {
        if *in_word {
            words.push(std::mem::take(cur));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_word = true;
                }
                '\\' => {
                    in_word = true;
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                }
                c if c.is_whitespace() && c != '\n' => end_word(&mut cur, &mut in_word, &mut words),
                '&' | '|' | ';' | '\n' | '(' | ')' => {
                    end_word(&mut cur, &mut in_word, &mut words);
                    if !words.is_empty() {
                        out.push(std::mem::take(&mut words));
                    }
                }
                c => {
                    in_word = true;
                    cur.push(c);
                }
            },
        }
    }
    end_word(&mut cur, &mut in_word, &mut words);
    if !words.is_empty() {
        out.push(words);
    }
    out
}

/// The programs a shell command line would start: quote-aware, looking through
/// `VAR=x`, `env`, `nohup`, `npx`, `timeout 5`, `caffeinate -i` and the like,
/// and into `bash -c '...'` strings. Small on purpose: dispatch is the real
/// guarantee; this only stops the obvious terminal launch.
fn programs_in_command(command: &str) -> Vec<String> {
    fn go(command: &str, depth: u8, out: &mut Vec<String>) {
        for words in simple_commands(command) {
            let mut i = 0;
            'cmd: while let Some(w) = words.get(i) {
                let base = program_base(w);
                if is_assignment(w) {
                    i += 1; // VAR=value
                    continue;
                }
                if WRAPPERS.contains(&base.as_str()) {
                    i += 1;
                    // `command -v claude` only looks the program up.
                    if base == "command" && words.get(i).is_some_and(|a| a == "-v" || a == "-V") {
                        break 'cmd;
                    }
                    // Skip the wrapper's own flags, and the duration `timeout` takes.
                    while let Some(a) = words.get(i) {
                        if a.len() > 1 && a.starts_with('-') {
                            i += if wrapper_value_flags(&base).contains(&a.as_str()) {
                                2
                            } else {
                                1
                            };
                        } else if base == "timeout"
                            && a.chars().next().is_some_and(|c| c.is_ascii_digit())
                        {
                            i += 1;
                            break;
                        } else {
                            break;
                        }
                    }
                    continue;
                }
                if matches!(base.as_str(), "bash" | "sh" | "zsh" | "dash") && depth < 3 {
                    let script = words[i + 1..]
                        .windows(2)
                        .find(|p| {
                            p[0].starts_with('-') && !p[0].starts_with("--") && p[0].contains('c')
                        })
                        .map(|p| p[1].clone());
                    if let Some(script) = script {
                        go(&script, depth + 1, out);
                    }
                }
                // `cursor agent` starts the agent; a bare `cursor` is the editor.
                if base == "cursor" && words.get(i + 1).is_some_and(|a| a == "agent") {
                    out.push("cursor-agent".to_string());
                } else {
                    out.push(w.clone());
                }
                break;
            }
        }
    }
    let mut out = Vec::new();
    go(command, 0, &mut out);
    out
}

fn worker_bins() -> std::collections::HashMap<String, String> {
    use crate::config::agent_identity::WorkerEngineKind;
    crate::config::agent_identity::load_agent_config()
        .workers
        .into_iter()
        .filter_map(|(k, w)| match w.engine {
            WorkerEngineKind::ExternalCli { bin, .. } | WorkerEngineKind::SupervisedCli { bin } => {
                Some((k, bin))
            }
            _ => None,
        })
        .collect()
}

/// The keys to hold back right now, with the workers' programs: the turned-off
/// list, or every external CLI worker while the list is unreadable. `None` when
/// nothing is held back, decided before `agent.yaml` is loaded: the common case
/// (nothing turned off) costs one cheap config read.
fn held_back_now() -> Option<(std::collections::HashMap<String, String>, Vec<String>)> {
    let list = off_list();
    if matches!(&list, OffList::Known(keys) if keys.is_empty()) {
        return None;
    }
    let bins = worker_bins();
    let held = match list {
        OffList::Known(keys) => keys,
        // Every external coding tool, including ones that are providers only.
        OffList::Unreadable => bins.keys().cloned().chain(["gemini".to_string()]).collect(),
    };
    Some((bins, held))
}

/// The turned-off worker whose CLI is `program` (a path or bare name), if any.
/// Matches the tool, not just the worker's configured path, so `claude`,
/// `claude-code` and the ACP adapters of the same tool all count. A launch that
/// bypasses the dispatcher (a supervised session, a provider process, a terminal
/// command) is still refused.
pub fn disabled_worker_for_program(program: &str) -> Option<String> {
    let (bins, held) = held_back_now()?;
    match_disabled_program(&held, &bins, program)
}

/// [`disabled_worker_for_program`] for every program a shell command line starts.
pub fn disabled_worker_for_command(command: &str) -> Option<String> {
    let (bins, held) = held_back_now()?;
    programs_in_command(command)
        .iter()
        .find_map(|p| match_disabled_program(&held, &bins, p))
}

/// Where a process for an external coding tool is about to be started (a model
/// provider, a supervised session): `Err` with the usual message when that tool
/// is turned off, or when settings could not be read. Checked at the spawn, so a
/// provider built before the switch was flipped is refused too.
pub fn refuse_if_tool_turned_off(program: &str) -> Result<(), String> {
    match disabled_worker_for_program(program) {
        Some(key) => Err(worker_disabled_message(&key)),
        None => Ok(()),
    }
}

/// [`refuse_if_tool_turned_off`] for a provider id (`codex-acp`, `claude-code`,
/// `cursor-agent`, `gemini-cli`), as used by the router inventory and role seats.
pub fn provider_turned_off(provider_id: &str, off: &OffSnapshot) -> bool {
    let wanted = program_family(&program_base(provider_id));
    match &off.list {
        OffList::Known(keys) => keys.iter().any(|k| key_family(k) == wanted),
        // Provider ids are not worker keys; while unreadable, hold back the known tools.
        OffList::Unreadable => matches!(
            wanted.as_str(),
            "claude" | "codex" | "cursor" | "antigravity" | "gemini"
        ),
    }
}

/// The program a CLI worker's engine runs, if it runs one.
pub fn worker_cli_program(persona: &crate::config::agent_identity::WorkerPersona) -> Option<&str> {
    use crate::config::agent_identity::WorkerEngineKind;
    match &persona.engine {
        WorkerEngineKind::ExternalCli { bin, .. } | WorkerEngineKind::SupervisedCli { bin } => {
            Some(bin.as_str())
        }
        _ => None,
    }
}

/// Is this worker turned off? The one check every dispatch and availability
/// path shares.
pub fn is_worker_disabled(worker_key: &str) -> bool {
    off_snapshot().is_disabled(worker_key)
}

/// What to tell someone who asks for a turned-off worker (or for any external
/// coding tool while the setting cannot be read).
pub fn worker_disabled_message(worker_key: &str) -> String {
    if off_list() == OffList::Unreadable {
        return format!(
            "Permagent could not read the turned-off tools setting, so it is not starting \
             external coding tools such as '{worker_key}' until it can. Check the config file."
        );
    }
    format!(
        "Worker '{worker_key}' is turned off, so Permagent will not give it work. \
         Turn it back on from Manage in the Coding subscriptions card on the Home screen."
    )
}

/// Pure list update: add or remove `key`, keeping the list sorted and unique.
pub fn apply_enabled(mut list: Vec<String>, worker_key: &str, enabled: bool) -> Vec<String> {
    list.retain(|k| k != worker_key);
    if !enabled {
        list.push(worker_key.to_string());
    }
    list.sort();
    list.dedup();
    list
}

/// Turn a worker on or off, persisting to `config.yaml`. The read-modify-write
/// is serialized so two quick toggles cannot lose one another. Returns the new
/// list of turned-off keys.
pub fn set_worker_enabled(worker_key: &str, enabled: bool) -> Result<Vec<String>, String> {
    let _guard = DISABLED_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Strict read: never save over a list that could not be read.
    let next = apply_enabled(read_list_strict(DISABLED_WORKERS_KEY)?, worker_key, enabled);
    crate::config::Config::global()
        .set_param(DISABLED_WORKERS_KEY, &next)
        .map_err(|e| format!("could not save the setting: {e}"))?;
    Ok(next)
}

/// [`probe_worker`] for a named worker: a turned-off worker is unavailable with
/// a reason saying so, checked before (and independent of) anything cached.
pub fn probe_worker_for(worker_key: &str, check: &str) -> (bool, Option<String>) {
    if is_worker_disabled(worker_key) {
        return (false, Some(worker_disabled_message(worker_key)));
    }
    probe_worker(check)
}

/// Probe whether a worker is available based on its `availability_check` string.
///
/// Supported formats:
/// - `"always"` — always available
/// - `"bin_exists:<name>"` — check if binary is on Permagent's search path
///   (the inherited PATH widened with `~/.local/bin`, `/usr/local/bin`,
///   Homebrew and npm-global — see [`SearchPaths`])
/// - `"api_credential:<env_var>"` — check if environment variable is set
/// - `"model_loaded:<model>"` — check if Ollama model is pulled (HTTP call)
///
/// Returns `(available, reason)` where reason is `None` if available,
/// or a human-readable explanation if not.
///
/// Blocking: `model_loaded:` performs a local HTTP request with a two-second
/// timeout. It is safe to call from an async context — `probe_model_loaded`
/// isolates the blocking HTTP client on a thread of its own — but async callers
/// should prefer [`probe_worker_async`] so that wait never lands on a reactor
/// thread.
pub fn probe_worker(check: &str) -> (bool, Option<String>) {
    if check == "always" || check.is_empty() {
        return (true, None);
    }

    if let Some(bin_name) = check.strip_prefix("bin_exists:") {
        return probe_bin_exists(bin_name);
    }

    if let Some(env_var) = check.strip_prefix("api_credential:") {
        return probe_api_credential(env_var);
    }

    if let Some(model) = check.strip_prefix("model_loaded:") {
        return probe_model_loaded(model);
    }

    (
        false,
        Some(format!("Unknown availability_check format: {}", check)),
    )
}

/// [`probe_worker`], run on a blocking thread.
///
/// `probe_worker` can block for up to two seconds (`model_loaded:` does a local
/// HTTP call), so an async caller that invokes it directly stalls a reactor
/// thread for that long. Every other async caller in the tree already wraps it
/// in `spawn_blocking` — `goose-server`'s worker routes, `app_perception`,
/// `reply_parts` — and this is that step, named once so the orchestrator's tool
/// handlers do not have to open-code it.
///
/// Correctness does not depend on using this: `probe_model_loaded` keeps the
/// blocking HTTP client off the caller's thread whatever the caller's context.
pub async fn probe_worker_async(check: &str) -> (bool, Option<String>) {
    let check = check.to_string();
    tokio::task::spawn_blocking(move || probe_worker(&check))
        .await
        .unwrap_or_else(|e| {
            (
                false,
                Some(format!("Worker availability probe failed: {e}")),
            )
        })
}

/// Probe for a binary against Permagent's augmented search path.
///
/// `which::which` resolves against the *process* PATH, and that was the bug
/// (reported 2026-08-18): the daemon is started by launchd, not by a login
/// shell, so it inherits a bare `/usr/bin:/bin:/usr/sbin:/sbin` with no
/// Homebrew on it. Every brew- or npm-installed tool in the roster — `docker`
/// for the Guard, `claude`, `codex`, `cursor-agent` — therefore probed as
/// missing on machines where the binary was plainly installed, and the user was
/// told "Binary docker not found on path" while `/opt/homebrew/bin/docker` sat
/// right there.
///
/// [`SearchPaths`] is the same widening the providers already use to *launch*
/// these binaries (`~/.local/bin`, `/usr/local/bin`, Homebrew, npm-global), so
/// probing through it makes "is it available" agree with "can we run it"
/// instead of contradicting it.
fn probe_bin_exists(name: &str) -> (bool, Option<String>) {
    let search = SearchPaths::builder()
        .with_npm()
        .path()
        // Assembling the path can only fail on a PATH entry containing the
        // separator itself. Fall back to the inherited PATH rather than
        // reporting a binary as absent because of it.
        .unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default());
    probe_bin_exists_in(name, &search)
}

/// The resolution step, with the search path passed in so a test can construct
/// the launchd condition (a minimal PATH plus an off-PATH install directory)
/// explicitly instead of relying on whatever PATH the test runner inherited.
fn probe_bin_exists_in(name: &str, search: &OsStr) -> (bool, Option<String>) {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    match which::which_in(name, Some(search), cwd) {
        Ok(_) => (true, None),
        // Still honest when the binary really is absent: the name is named, and
        // the message says where we looked so "not found" is checkable.
        Err(_) => (
            false,
            Some(format!(
                "Binary '{}' not found on PATH (searched PATH plus ~/.local/bin, \
                 /usr/local/bin, Homebrew and npm-global)",
                name
            )),
        ),
    }
}

fn probe_api_credential(env_var: &str) -> (bool, Option<String>) {
    if std::env::var(env_var).is_ok() {
        (true, None)
    } else {
        (
            false,
            Some(format!("Environment variable '{}' not set", env_var)),
        )
    }
}

/// Ollama's `/api/tags` check, run on a thread of its own.
///
/// The thread is not an optimisation, it is the correctness step. The body
/// below builds a `reqwest::blocking::Client`, and in a debug build
/// `reqwest::blocking::wait::enter` asserts it is not already inside a runtime
/// by *constructing a current-thread tokio runtime and immediately dropping it*
/// (`reqwest-0.13.4/src/blocking/wait.rs:80`). Dropping a runtime on a thread
/// that is inside an async context kills the process:
///
/// ```text
/// thread 'main' panicked at tokio/src/runtime/blocking/shutdown.rs:51:21:
/// Cannot drop a runtime in a context where blocking is not allowed.
/// ```
///
/// That is how a live harness run died on 2026-09-10 (fixture
/// `harness-cli-argparse-log-filter`): the coordinator called
/// `list_workers { refresh: true }`, the cleared cache forced a real probe, and
/// the orchestrator's async tool handler was calling [`probe_worker`] inline.
///
/// [`probe_worker`] is synchronous and has many callers — some async, some on
/// threads with no runtime at all, and one inside a `.map()` closure that
/// cannot `.await` — so the guarantee belongs here, at the single place that
/// owns the blocking client, rather than being re-derived at each call site.
fn probe_model_loaded(model: &str) -> (bool, Option<String>) {
    let model = model.to_string();
    let spawned = std::thread::Builder::new()
        .name("worker-probe-ollama".to_string())
        .spawn(move || probe_model_loaded_on_this_thread(&model));

    match spawned {
        Ok(handle) => handle.join().unwrap_or_else(|_| {
            (
                false,
                Some("Ollama availability probe panicked".to_string()),
            )
        }),
        Err(e) => (
            false,
            Some(format!("Ollama availability probe could not start: {e}")),
        ),
    }
}

/// The probe body. Only ever called on the dedicated thread that
/// [`probe_model_loaded`] spawns, which is what makes `reqwest::blocking` safe
/// here; call it from anywhere else and the panic above comes back.
fn probe_model_loaded_on_this_thread(model: &str) -> (bool, Option<String>) {
    // Synchronous HTTP check against Ollama's local API.
    // Uses a short timeout since Ollama should be local.
    let base = crate::config::ollama_base_url();
    let url = format!("{base}/api/tags");
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return (
                false,
                Some("Failed to create HTTP client for Ollama check".to_string()),
            )
        }
    };

    let resp = match client.get(&url).send() {
        Ok(r) => r,
        Err(_) => return (false, Some(format!("Ollama not reachable at {base}"))),
    };

    let body = match resp.text() {
        Ok(b) => b,
        Err(_) => return (false, Some("Failed to read Ollama response".to_string())),
    };

    // Ollama /api/tags returns {"models": [{"name": "model:tag", ...}, ...]}
    let parsed: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => return (false, Some("Failed to parse Ollama response".to_string())),
    };

    let empty = vec![];
    let models = parsed
        .get("models")
        .and_then(|m| m.as_array())
        .unwrap_or(&empty);

    let found = models.iter().any(|m| {
        m.get("name")
            .and_then(|n| n.as_str())
            .is_some_and(|n| n == model || n.starts_with(&format!("{}:", model)))
    });

    if found {
        (true, None)
    } else {
        (
            false,
            Some(format!("Model '{}' not found in Ollama", model)),
        )
    }
}

// The scoped override for tests: the turned-off list for THIS thread only.
// Nothing process-wide changes, so tests running in parallel never see it.
// (A test using it must stay on one thread: a plain `#[tokio::test]` does.)
#[cfg(test)]
thread_local! {
    static TEST_OFF: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// Sets the override and restores the previous one on drop, panics included.
#[cfg(test)]
struct TestOff(Option<Vec<String>>);

#[cfg(test)]
impl TestOff {
    fn set(keys: &[&str]) -> Self {
        let next = keys.iter().map(|k| k.to_string()).collect();
        TestOff(TEST_OFF.with(|t| t.replace(Some(next))))
    }
}

#[cfg(test)]
impl Drop for TestOff {
    fn drop(&mut self) {
        TEST_OFF.with(|t| *t.borrow_mut() = self.0.take());
    }
}

/// Test support: run `f` with the given worker keys turned off on this thread.
#[cfg(test)]
pub(crate) fn with_disabled_workers<R>(keys: &[&str], f: impl FnOnce() -> R) -> R {
    let _off = TestOff::set(keys);
    f()
}

/// Async variant of [`with_disabled_workers`], for a single-threaded test runtime.
#[cfg(test)]
pub(crate) async fn with_disabled_workers_async<F, R>(keys: &[&str], f: F) -> R
where
    F: std::future::Future<Output = R>,
{
    let _off = TestOff::set(keys);
    f.await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned_off_worker_is_unavailable_with_a_reason_and_beats_the_cache() {
        let cache = ProbeCache::new();
        // Warm the cache with "available" while the worker is on.
        let (ok, _) = cache.probe("zz_off_probe_worker", "always");
        assert!(ok);
        with_disabled_workers(&["zz_off_probe_worker"], || {
            let (ok, reason) = cache.probe("zz_off_probe_worker", "always");
            assert!(!ok);
            let reason = reason.unwrap();
            assert!(
                reason.contains("turned off") && reason.contains("Manage"),
                "{reason}"
            );
            assert!(!probe_worker_for("zz_off_probe_worker", "always").0);
            assert!(probe_worker_for("zz_other_worker", "always").0);
        });
        // Back on: the very next call sees it, no TTL wait.
        assert!(cache.probe("zz_off_probe_worker", "always").0);
    }

    #[test]
    fn a_failed_config_read_keeps_the_last_known_list_and_unknown_blocks_tools() {
        use std::sync::atomic::AtomicBool;
        let last = Mutex::new(None);
        let failed = AtomicBool::new(false);
        let lock_err = || Err(crate::config::ConfigError::LockError("busy".to_string()));
        // Nothing known and the first read fails: unreadable, not "nobody is off".
        assert_eq!(
            read_disabled_with(lock_err(), &last, &failed),
            OffList::Unreadable
        );
        assert_eq!(
            read_disabled_with(Ok(vec!["zz_a".to_string()]), &last, &failed),
            OffList::Known(vec!["zz_a".to_string()])
        );
        // A later failure keeps the last good list.
        assert_eq!(
            read_disabled_with(lock_err(), &last, &failed),
            OffList::Known(vec!["zz_a".to_string()])
        );
        // A key that is simply absent is a good read: nobody is turned off.
        let missing = Err(crate::config::ConfigError::NotFound(
            "disabled_workers".into(),
        ));
        assert_eq!(
            read_disabled_with(missing, &last, &failed),
            OffList::Known(vec![])
        );
        assert_eq!(
            read_disabled_with(lock_err(), &last, &failed),
            OffList::Known(vec![])
        );
    }

    #[test]
    fn an_unreadable_list_holds_back_external_tools_only() {
        let snap = OffSnapshot {
            list: OffList::Unreadable,
            external: ["codex".to_string()].into_iter().collect(),
        };
        assert!(snap.is_unreadable());
        assert!(snap.is_disabled("codex"));
        assert!(!snap.is_disabled("in_process_worker"));
        assert!(provider_turned_off("codex-acp", &snap));
        assert!(!provider_turned_off("ollama", &snap));
    }

    #[test]
    fn provider_ids_map_to_their_tool() {
        let off = OffSnapshot {
            list: OffList::Known(vec!["claude_code".into(), "cursor".into()]),
            external: Default::default(),
        };
        for p in ["claude-code", "claude-acp", "claude-agent-acp"] {
            assert!(provider_turned_off(p, &off), "{p}");
        }
        assert!(provider_turned_off("cursor-agent", &off));
        for p in ["codex", "codex-acp", "gemini-cli", "ollama", "anthropic"] {
            assert!(!provider_turned_off(p, &off), "{p}");
        }
    }

    #[test]
    fn the_command_matcher_ignores_quoted_text_and_sees_through_wrappers() {
        let hits = |c: &str| programs_in_command(c);
        // Searching for or committing about a tool is normal work.
        assert_eq!(hits(r#"rg "claude|codex" crates"#), vec!["rg"]);
        assert_eq!(
            hits(r#"git commit -m "fix claude && codex handling""#),
            vec!["git"]
        );
        assert_eq!(hits("echo 'a; codex'"), vec!["echo"]);
        // Real launches, through wrappers and shells.
        assert_eq!(
            hits("npx @anthropic-ai/claude-code"),
            vec!["@anthropic-ai/claude-code"]
        );
        assert_eq!(hits("timeout 30 codex exec hi"), vec!["codex"]);
        assert_eq!(hits("caffeinate -i claude -p x"), vec!["claude"]);
        assert_eq!(hits("FOO=1 nohup env BAR=2 codex"), vec!["codex"]);
        assert_eq!(
            hits(r#"bash -lc "cd app && claude -p 'hi'""#),
            vec!["cd", "claude", "bash"]
        );
        assert_eq!(hits("sh -c 'echo x | codex'"), vec!["echo", "codex", "sh"]);
        let bins = std::collections::HashMap::new();
        let off = vec!["claude_code".to_string()];
        let family_hit = |c: &str| {
            programs_in_command(c)
                .iter()
                .find_map(|p| match_disabled_program(&off, &bins, p))
        };
        assert_eq!(
            family_hit("npx @anthropic-ai/claude-code"),
            Some("claude_code".into())
        );
        assert_eq!(
            family_hit("bash -c 'claude -p hi'"),
            Some("claude_code".into())
        );
        assert_eq!(family_hit(r#"rg "claude" ."#), None);
        assert_eq!(family_hit("cursor ."), None);
        // Looking a tool up is not launching it.
        assert_eq!(family_hit("command -v claude"), None);
        assert_eq!(family_hit("which claude"), None);
        assert_eq!(family_hit("command -v claude && echo yes"), None);
        // Assignments are recognised whatever the value holds.
        assert_eq!(
            family_hit("PATH=/opt/bin:$PATH claude -p x"),
            Some("claude_code".into())
        );
        assert_eq!(
            family_hit("CFG=/etc/x/y.conf nohup claude"),
            Some("claude_code".into())
        );
        assert_eq!(family_hit("setsid claude -p x"), Some("claude_code".into()));
        // Each wrapper has its own value flags, so a lone flag is not a value.
        assert_eq!(
            family_hit("caffeinate -s claude -p x"),
            Some("claude_code".into())
        );
        assert_eq!(
            family_hit("caffeinate -t 600 claude"),
            Some("claude_code".into())
        );
        assert_eq!(family_hit("env -u FOO claude"), Some("claude_code".into()));
        assert_eq!(
            family_hit("nice -n 5 timeout -k 5 30 claude"),
            Some("claude_code".into())
        );
    }

    /// The owner dropped the Cursor subscription: turning `cursor` off refuses the
    /// agent, never the editor.
    #[test]
    fn turning_cursor_off_refuses_the_agent_and_not_the_editor() {
        let bins = std::collections::HashMap::new();
        let off = vec!["cursor".to_string()];
        let hit = |c: &str| {
            programs_in_command(c)
                .iter()
                .find_map(|p| match_disabled_program(&off, &bins, p))
        };
        assert_eq!(hit("cursor-agent -p hi"), Some("cursor".into()));
        assert_eq!(hit("cursor agent -p hi"), Some("cursor".into()));
        assert_eq!(
            hit("cd app && /usr/local/bin/cursor-agent"),
            Some("cursor".into())
        );
        assert_eq!(hit("cursor ."), None);
        assert_eq!(hit("cursor ~/notes.md"), None);
        assert_eq!(hit("code . && cursor --goto a.rs:3"), None);
        with_disabled_workers(&["cursor"], || {
            assert_eq!(disabled_worker_for_command("cursor ."), None);
            assert_eq!(
                disabled_worker_for_command("cursor-agent -p hi"),
                Some("cursor".into())
            );
            assert_eq!(disabled_worker_for_program("cursor"), None);
            assert_eq!(
                disabled_worker_for_program("cursor-agent"),
                Some("cursor".into())
            );
        });
    }

    #[test]
    fn nothing_turned_off_means_nothing_held_back_and_no_environment_is_touched() {
        with_disabled_workers(&[], || {
            assert!(held_back_now().is_none());
            assert_eq!(disabled_worker_for_program("claude"), None);
            assert_eq!(disabled_worker_for_command("claude -p x"), None);
            assert!(std::env::var("DISABLED_WORKERS").is_err());
        });
    }

    #[test]
    fn the_override_is_scoped_to_its_thread_and_restores_on_drop() {
        with_disabled_workers(&["claude_code"], || {
            assert_eq!(
                disabled_worker_for_program("claude"),
                Some("claude_code".into())
            );
            with_disabled_workers(&[], || assert!(held_back_now().is_none()));
            assert!(held_back_now().is_some());
        });
        assert!(TEST_OFF.with(|t| t.borrow().is_none()));
    }

    #[test]
    fn launches_of_a_turned_off_cli_are_matched_by_program() {
        let mut bins = std::collections::HashMap::new();
        bins.insert(
            "claude_code".to_string(),
            "/usr/local/bin/claude".to_string(),
        );
        bins.insert("second_codex".to_string(), "codex".to_string());
        let off = vec!["claude_code".to_string(), "second_codex".to_string()];
        let hit = |c: &str| {
            programs_in_command(c)
                .iter()
                .find_map(|p| match_disabled_program(&off, &bins, p))
        };
        assert_eq!(
            hit("claude --dangerously-skip-permissions"),
            Some("claude_code".into())
        );
        assert_eq!(
            hit("cd app && FOO=1 /opt/bin/claude -p hi"),
            Some("claude_code".into())
        );
        assert_eq!(hit("echo hi | codex exec"), Some("second_codex".into()));
        assert_eq!(hit("nohup env X=1 codex"), Some("second_codex".into()));
        assert_eq!(hit("git status && cargo test"), None);
        assert_eq!(hit("cursor-agent -p x"), None);
    }

    #[test]
    fn apply_enabled_keeps_a_sorted_unique_list() {
        let l = apply_enabled(vec![], "cursor", false);
        let l = apply_enabled(l, "codex", false);
        let l = apply_enabled(l, "cursor", false);
        assert_eq!(l, vec!["codex".to_string(), "cursor".to_string()]);
        let l = apply_enabled(l, "codex", true);
        assert_eq!(l, vec!["cursor".to_string()]);
        assert!(apply_enabled(l, "cursor", true).is_empty());
    }

    #[test]
    fn always_is_available() {
        let (ok, reason) = probe_worker("always");
        assert!(ok);
        assert!(reason.is_none());
    }

    #[test]
    fn empty_string_is_available() {
        let (ok, reason) = probe_worker("");
        assert!(ok);
        assert!(reason.is_none());
    }

    #[test]
    fn bin_exists_finds_sh() {
        // /bin/sh exists on macOS and Linux
        let (ok, reason) = probe_worker("bin_exists:sh");
        assert!(ok, "sh should be on PATH: {:?}", reason);
        assert!(reason.is_none());
    }

    #[test]
    fn bin_exists_missing_binary() {
        let (ok, reason) = probe_worker("bin_exists:__nonexistent_binary_xyz__");
        assert!(!ok);
        let reason = reason.unwrap();
        // A genuinely absent binary must still say so, and name itself.
        assert!(reason.contains("not found on PATH"), "{}", reason);
        assert!(reason.contains("__nonexistent_binary_xyz__"), "{}", reason);
    }

    /// Regression (reported 2026-08-18): the Guard reported "Binary docker not
    /// found on path" on a machine with `/opt/homebrew/bin/docker` installed,
    /// because the probe used `which::which`, which resolves against the
    /// *process* PATH — and the daemon is started by launchd with a bare
    /// `/usr/bin:/bin:/usr/sbin:/sbin`.
    ///
    /// This builds that condition rather than inheriting it: a PATH containing
    /// exactly one empty directory, and the binary installed in a second
    /// directory that stands in for `/opt/homebrew/bin`. Under the old
    /// `which::which` the probe cannot see the binary at all; it passes only if
    /// resolution honours the augmented search path.
    #[cfg(unix)]
    #[test]
    fn bin_exists_finds_binary_outside_a_launchd_style_path() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let bare_path = tmp.path().join("bare-path");
        let brew_bin = tmp.path().join("brew/bin");
        std::fs::create_dir_all(&bare_path).unwrap();
        std::fs::create_dir_all(&brew_bin).unwrap();

        let tool = brew_bin.join("permagent-probe-fixture");
        std::fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();

        // The launchd condition: the install directory is NOT on PATH.
        let minimal_path = bare_path.clone().into_os_string();
        let (ok, reason) = probe_bin_exists_in("permagent-probe-fixture", &minimal_path);
        assert!(
            !ok,
            "fixture must be invisible to the bare PATH, or the test proves nothing: {:?}",
            reason
        );

        // The fix: search the augmented path, and the installed binary is found.
        let augmented = env::join_paths([brew_bin.as_path(), bare_path.as_path()]).unwrap();
        let (ok, reason) = probe_bin_exists_in("permagent-probe-fixture", &augmented);
        assert!(
            ok,
            "binary is installed and must probe as present: {:?}",
            reason
        );
        assert!(reason.is_none());

        // And a binary that is absent from every searched directory still
        // reports absent — the fix must not turn the probe into a rubber stamp.
        let (ok, reason) = probe_bin_exists_in("permagent-probe-fixture-absent", &augmented);
        assert!(!ok);
        assert!(reason.unwrap().contains("not found on PATH"));
    }

    /// The other half of the regression: `probe_bin_exists` must hand
    /// `probe_bin_exists_in` a path that actually contains the directories
    /// package managers install into. Without this, the test above could pass
    /// against a search path the production probe never builds.
    #[test]
    fn probe_search_path_covers_the_directories_tools_install_into() {
        let search = SearchPaths::builder().with_npm().path().unwrap();
        let entries: Vec<PathBuf> = env::split_paths(&search).collect();
        let ends_with = |suffix: &str| entries.iter().any(|d| d.ends_with(suffix));
        let has = |p: &str| entries.iter().any(|d| d == std::path::Path::new(p));

        // pipx installs the Guard's own scanner here; npm-global is where
        // `claude` and `codex` land.
        assert!(ends_with(".local/bin"), "search path was {:?}", search);
        assert!(ends_with(".npm-global/bin"), "search path was {:?}", search);

        #[cfg(unix)]
        assert!(has("/usr/local/bin"), "search path was {:?}", search);

        if cfg!(target_os = "macos") {
            assert!(
                has("/opt/homebrew/bin"),
                "Homebrew is where `docker`, `claude` and `codex` live on macOS; \
                 search path was {:?}",
                search
            );
        }

        // And the inherited PATH is still honoured, not replaced.
        if let Some(inherited) = env::var_os("PATH") {
            for dir in env::split_paths(&inherited) {
                assert!(
                    entries.contains(&dir),
                    "inherited PATH entry {:?} was dropped from {:?}",
                    dir,
                    search
                );
            }
        }
    }

    #[test]
    fn api_credential_set_env() {
        // PATH is always set
        let (ok, reason) = probe_worker("api_credential:PATH");
        assert!(ok);
        assert!(reason.is_none());
    }

    #[test]
    fn api_credential_unset_env() {
        let (ok, reason) = probe_worker("api_credential:__NONEXISTENT_PERMAGENT_TEST_VAR__");
        assert!(!ok);
        assert!(reason.unwrap().contains("not set"));
    }

    #[test]
    fn unknown_format_returns_error() {
        let (ok, reason) = probe_worker("magic_check:foo");
        assert!(!ok);
        assert!(reason.unwrap().contains("Unknown availability_check"));
    }

    // model_loaded tests are skipped in CI since Ollama may not be running.
    // Run manually: cargo test -p permagent --lib -- worker_probe::tests::model_loaded --ignored
    #[test]
    #[ignore]
    fn model_loaded_ollama_not_running() {
        // This test assumes Ollama is NOT running — will fail if it is.
        let (ok, reason) = probe_worker("model_loaded:nonexistent-model");
        assert!(!ok);
        assert!(reason.is_some());
    }

    /// Regression (2026-09-10, harness fixture
    /// `harness-cli-argparse-log-filter`): the coordinator called
    /// `list_workers { refresh: true }`, the cleared cache forced a real probe,
    /// and the CLI died with
    ///
    /// ```text
    /// thread 'main' panicked at tokio/src/runtime/blocking/shutdown.rs:51:21:
    /// Cannot drop a runtime in a context where blocking is not allowed.
    /// ```
    ///
    /// because `probe_model_loaded` built a `reqwest::blocking` client — and so
    /// built and dropped that client's private runtime — on a tokio worker
    /// thread.
    ///
    /// This is that call, from inside a runtime. It panicked before the fix.
    /// Unlike `model_loaded_ollama_not_running` it is not `#[ignore]`d, because
    /// it does not care which verdict comes back: it asserts only that a
    /// verdict comes back at all, which holds whether or not Ollama is running
    /// on the machine running the test.
    #[tokio::test]
    async fn model_loaded_probe_does_not_panic_inside_a_runtime() {
        let (ok, reason) = probe_worker("model_loaded:permagent-probe-fixture-no-such-model");
        assert_eq!(
            ok,
            reason.is_none(),
            "a probe reports a reason exactly when it reports unavailable: {reason:?}"
        );
    }

    #[test]
    fn cache_returns_within_ttl() {
        let cache = ProbeCache::new();
        cache.set("test_worker", true, None);

        let result = cache.get("test_worker");
        assert!(result.is_some());
        assert!(result.unwrap().available);
    }

    #[test]
    fn cache_miss_for_unknown_key() {
        let cache = ProbeCache::new();
        assert!(cache.get("unknown").is_none());
    }

    #[test]
    fn cache_clear_works() {
        let cache = ProbeCache::new();
        cache.set("worker", true, None);
        assert!(cache.get("worker").is_some());

        cache.clear();
        assert!(cache.get("worker").is_none());
    }

    #[test]
    fn cached_probe_runs_once_and_configuration_changes_miss() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = ProbeCache::new();
        let calls = AtomicUsize::new(0);
        let first = cache.probe_with("worker", "bin_exists:first", |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            (true, None)
        });
        let second = cache.probe_with("worker", "bin_exists:first", |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            (false, Some("must not run".into()))
        });
        let changed = cache.probe_with("worker", "bin_exists:second", |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            (false, Some("changed".into()))
        });

        assert!(first.0);
        assert!(second.0);
        assert!(!changed.0);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
