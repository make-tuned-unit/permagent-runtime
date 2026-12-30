//! K1/K2/K3 (harness fix 2026-09-28): a runnable, isolated project
//! environment for every goal worktree, prepared by the host before the
//! worker's first turn.
//!
//! The B0 forensics (`recovery/harness-fix-2026-09-28/b0-failure-forensics.md`,
//! Failure B question 4, ranked change 3) measured three failures of the same
//! root cause, "the worker cannot run the code it changes":
//!   - pylint could not be imported (its dependencies were installed nowhere,
//!     `pytest` was not on PATH and `python` did not exist), so the worker
//!     "verified" with `py_compile` and shipped a fix at the wrong layer;
//!   - sympy's worker ran `pip install --user mpmath`, which wrote into the
//!     user's `~/Library/Python/3.9` and still changes every later run;
//!   - a production TypeScript worker spent 87 s on `npm ci` itself, and each
//!     new attempt's fresh worktree would pay that again.
//!
//! ## Design
//!
//! - **Ecosystems are data.** [`ECOSYSTEMS`] is a table: the marker files that
//!   detect a project, the files hashed into its cache key, an extra
//!   qualifying test (Node needs a lockfile), and a planner. A planner turns a
//!   detected project into a [`Plan`] of commands; Rust and Go have no planner
//!   (their toolchains need nothing) and are only named in the brief. Adding an
//!   ecosystem is one table row plus one planner function.
//! - **Commands are planned, then executed through an injected
//!   [`EnvRunner`].** Tests assert the commands that WOULD run; nothing in the
//!   test suite installs anything.
//! - **Where environments live.** Under the harness state root
//!   (`Paths::in_state_dir("worker-env")`, so `PERMAGENT_PATH_ROOT`-relative):
//!   `runs/<run_id>/{venv,scratch,bootstrap.log,activation.json}` per worktree,
//!   `cache/<ecosystem>-<key>/` per prepared environment, and the package
//!   managers' own caches (`uv-cache`, `pip-cache`, `npm-cache`, …). The only
//!   thing that ever lands inside the worktree is a Node project's
//!   `node_modules` (and setuptools' `*.egg-info`), and those paths are added
//!   to the exclude file git actually reads for the worktree, so neither a
//!   checkpoint's `git add -A` nor the measured diff can pick them up.
//! - **Cache and reuse.** The key is (ecosystem, resolved runtime version,
//!   install variant, a hash of the dependency manifests and lockfiles).
//!   Python: a venv cannot be moved (absolute paths in its scripts), so every
//!   worktree gets a FRESH venv and the reuse comes from `uv`'s shared cache —
//!   on a key hit the install runs `--offline` first, which links the already
//!   built wheels out of the cache in about a second with no download and no
//!   build. A fresh venv per attempt also keeps one attempt's `pip install`
//!   from leaking into the next. Without `uv` the fallback is `python -m venv`
//!   and pip with a shared wheel cache (no re-download or rebuild of wheels, but
//!   the install step itself runs again). Node: `node_modules` is copied out of
//!   the cache with `cp -c` (an APFS copy-on-write clone on macOS, a plain
//!   copy elsewhere), falling back to the lockfile install.
//! - **Bounded and non-fatal.** One wall-clock cap for the whole bootstrap
//!   (default [`DEFAULT_BOOTSTRAP_TIMEOUT_SECS`], `PERMAGENT_WORKER_ENV_TIMEOUT_SECS`
//!   overrides), run on a blocking thread, every command streamed into
//!   `bootstrap.log`. A failure or timeout never fails the dispatch: the brief
//!   says what was attempted, what failed (the log's last lines) and what that
//!   means.
//! - **Activation reaches the shell through a file.** The executor writes
//!   `runs/<run_id>/activation.json`; the developer `shell` tool (and `verify`,
//!   which shares `shell::child_process_env`) reads it for any cwd inside a
//!   goal worktree via [`shell_activation`]. Every goal worktree also gets the
//!   hardening variables ([`hardening_env`]) even when nothing was prepared, so
//!   a stray `pip install` can never fall back to the user site.
//! - **Policy.** See [`bootstrap_policy`] and
//!   `security::write_jail::host_install_violation`: the bootstrap runs only
//!   when the worker's own permission mode would run the same install commands
//!   unattended, and every planned command is checked against the same
//!   host-install rules the worker's shell is held to.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use fs2::FileExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::paths::Paths;
use crate::config::{Config, GooseMode};

/// Default wall-clock cap for one worktree's whole bootstrap.
pub const DEFAULT_BOOTSTRAP_TIMEOUT_SECS: u64 = 300;
/// Config key (or env var) that turns the bootstrap off when `false`.
pub const BOOTSTRAP_ENABLED_KEY: &str = "PERMAGENT_WORKER_ENV_BOOTSTRAP";
/// Config key (or env var) overriding [`DEFAULT_BOOTSTRAP_TIMEOUT_SECS`].
pub const BOOTSTRAP_TIMEOUT_KEY: &str = "PERMAGENT_WORKER_ENV_TIMEOUT_SECS";

const ENV_ROOT_DIR: &str = "worker-env";
const LOG_TAIL_LINES: usize = 20;
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Directories never scanned for a monorepo package one level down.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "dist",
    "venv",
    "env",
    "vendor",
    "__pycache__",
    "site-packages",
];

// ── Layout ────────────────────────────────────────────────────────────────

/// Where every worker environment lives: under the harness state root, never
/// under the user's home directories that other tools own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvLayout {
    root: PathBuf,
}

impl EnvLayout {
    /// `<state root>/worker-env` — `PERMAGENT_PATH_ROOT`-relative.
    pub fn from_state_root() -> Self {
        Self::at(Paths::in_state_dir(ENV_ROOT_DIR))
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Everything that belongs to one worktree (one attempt).
    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        self.root.join("runs").join(sanitize_run_id(run_id))
    }

    pub fn venv_dir(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("venv")
    }

    /// The worker's scratch space for reproduction scripts: outside the
    /// worktree, so nothing written there can reach a checkpoint commit.
    pub fn scratch_dir(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("scratch")
    }

    pub fn log_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("bootstrap.log")
    }

    /// Written when the install finishes: `ok`, `failed: <reason>` or
    /// `skipped: <reason>`. Absent while the install is still running.
    pub fn ready_marker(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("env-ready")
    }

    /// Records which worktree a run directory belongs to (cleanup reads it).
    fn worktree_stamp(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("worktree")
    }

    /// The activation the plan WILL produce, for a process spawned once
    /// (an external CLI worker) while the install may still be running.
    pub fn planned_activation_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("activation.planned.json")
    }

    pub fn activation_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("activation.json")
    }

    /// 2026-09-29 (M4): a few plain lines on what the bootstrap prepared for
    /// this run (interpreter, what installed, what failed), for the NEXT
    /// attempt's brief. Rewritten when the install finishes.
    pub fn summary_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("environment-summary.txt")
    }

    /// One prepared environment, shared by every worktree with the same key.
    pub fn cache_entry(&self, ecosystem: Ecosystem, key: &str) -> PathBuf {
        self.root
            .join("cache")
            .join(format!("{}-{}", ecosystem.slug(), key))
    }

    fn shared(&self, name: &str) -> String {
        self.root.join(name).to_string_lossy().into_owned()
    }
}

/// Run ids are session ids today; keep them a single safe path component
/// whatever they become.
fn sanitize_run_id(run_id: &str) -> String {
    let cleaned: String = run_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        "_".to_string()
    } else {
        cleaned
    }
}

/// K2: the variables every goal-worktree child process gets, whether or not
/// an environment was prepared. A stray `pip install` cannot fall back to the
/// user site (`PIP_REQUIRE_VIRTUALENV`, `PIP_USER=0`), packages already sitting
/// in the user site (the forensics' stray `mpmath`) cannot leak into results
/// (`PYTHONNOUSERSITE`), and npm/pnpm/yarn/corepack global state is pointed
/// inside the harness state root so `npm install -g` cannot write to the
/// user's global prefix. `PYTHONDONTWRITEBYTECODE` keeps the worker's own manual
/// swaps (`git checkout <base> -- f; run; git checkout HEAD -- f` inside one
/// second, b5 sphinx forensics) from leaving a `.pyc` whose recorded source
/// mtime and size match the restored file, which made a later check run the
/// baseline's code and lose a correct fix.
pub fn hardening_env(layout: &EnvLayout) -> Vec<(String, String)> {
    vec![
        ("PIP_REQUIRE_VIRTUALENV".into(), "1".into()),
        ("PIP_USER".into(), "0".into()),
        ("PIP_BREAK_SYSTEM_PACKAGES".into(), "0".into()),
        ("PIP_DISABLE_PIP_VERSION_CHECK".into(), "1".into()),
        ("PYTHONNOUSERSITE".into(), "1".into()),
        ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
        ("PIP_CACHE_DIR".into(), layout.shared("pip-cache")),
        ("UV_CACHE_DIR".into(), layout.shared("uv-cache")),
        ("npm_config_prefix".into(), layout.shared("npm-prefix")),
        ("npm_config_cache".into(), layout.shared("npm-cache")),
        ("npm_config_store_dir".into(), layout.shared("pnpm-store")),
        ("YARN_CACHE_FOLDER".into(), layout.shared("yarn-cache")),
        ("COREPACK_HOME".into(), layout.shared("corepack")),
    ]
}

// ── Activation (what the shell tool applies) ──────────────────────────────

/// PATH entries to put first and variables to set for every child process a
/// worker runs in its worktree. Persisted as `runs/<run_id>/activation.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activation {
    pub path_prepend: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl Activation {
    /// Add `other`'s entries; the first value set for a variable wins.
    pub fn merge(&mut self, other: &Activation) {
        for dir in &other.path_prepend {
            if !self.path_prepend.contains(dir) {
                self.path_prepend.push(dir.clone());
            }
        }
        for (key, value) in &other.env {
            if !self.env.iter().any(|(k, _)| k == key) {
                self.env.push((key.clone(), value.clone()));
            }
        }
    }

    /// The pairs a child process gets: `PATH` (the activation's directories
    /// first, then `base_path`), then every variable.
    pub fn child_env(&self, base_path: Option<&str>) -> Vec<(String, String)> {
        let mut out = Vec::with_capacity(self.env.len() + 1);
        let mut parts: Vec<String> = self.path_prepend.clone();
        if let Some(base) = base_path.filter(|p| !p.is_empty()) {
            parts.push(base.to_string());
        }
        if !parts.is_empty() {
            let separator = if cfg!(windows) { ";" } else { ":" };
            out.push(("PATH".to_string(), parts.join(separator)));
        }
        out.extend(self.env.iter().cloned());
        out
    }
}

/// The run id of the goal worktree `path` sits in: the component right after
/// `.permagent-goal-worktrees`, or `None` outside the worktree namespace.
pub fn goal_worktree_run_id(path: &Path) -> Option<String> {
    let mut components = path.components();
    while let Some(component) = components.next() {
        if component.as_os_str() == super::goal_engine::GOAL_WORKTREES_DIR {
            return components
                .next()
                .map(|c| c.as_os_str().to_string_lossy().into_owned());
        }
    }
    None
}

/// 2026-09-29 (P4): when the host's environment bootstrap of the goal
/// worktree `worktree` ran: from the worktree directory's creation to the
/// run's ready marker being written (`ok`, `failed` or `skipped`). A file
/// created inside that window, that nothing the worker ran names, is the
/// bootstrap's (an `egg-info`, a `_version.py`, a lockfile), not a
/// deliverable. `None` outside the worktree namespace, before the bootstrap
/// has finished, or when the file system reports no creation time.
pub fn bootstrap_window(worktree: &Path) -> Option<(std::time::SystemTime, std::time::SystemTime)> {
    bootstrap_window_in(&EnvLayout::from_state_root(), worktree)
}

/// [`bootstrap_window`] against an explicit state layout (tests).
pub fn bootstrap_window_in(
    layout: &EnvLayout,
    worktree: &Path,
) -> Option<(std::time::SystemTime, std::time::SystemTime)> {
    let run_id = goal_worktree_run_id(worktree)?;
    let started = fs::metadata(worktree).ok()?.created().ok()?;
    let finished = fs::metadata(layout.ready_marker(&run_id))
        .ok()?
        .modified()
        .ok()?;
    (finished >= started).then_some((started, finished))
}

/// K2: the activation for a shell/verify child whose cwd is `working_dir`.
/// `None` outside goal worktrees (ordinary sessions are untouched). Inside
/// one: the persisted activation when the bootstrap wrote one, otherwise the
/// hardening variables alone.
pub fn shell_activation(working_dir: &Path) -> Option<Activation> {
    shell_activation_in(&EnvLayout::from_state_root(), working_dir)
}

pub fn shell_activation_in(layout: &EnvLayout, working_dir: &Path) -> Option<Activation> {
    let run_id = goal_worktree_run_id(working_dir)?;
    let persisted = fs::read_to_string(layout.activation_path(&run_id))
        .ok()
        .and_then(|text| serde_json::from_str::<Activation>(&text).ok());
    let mut activation = persisted.unwrap_or_else(|| Activation {
        path_prepend: Vec::new(),
        env: hardening_env(layout),
    });
    with_scratch_env(&mut activation, layout, &run_id);
    Some(activation)
}

/// The variable naming the worker's scratch directory in every shell/verify
/// child. The bootstrap creates the directory before the worker starts, so a
/// worker can write `$PERMAGENT_SCRATCH/repro.py` directly instead of spending
/// calls finding or creating a place for it (2026-11-05: ~3-5 setup calls per
/// SWE task on deepseek-reasoner before this).
pub const SCRATCH_ENV: &str = "PERMAGENT_SCRATCH";

fn with_scratch_env(activation: &mut Activation, layout: &EnvLayout, run_id: &str) {
    let dir = layout.scratch_dir(run_id);
    let tools_dir = dir.join("tools");
    let tools_dir_str = tools_dir.display().to_string();
    // Recreate them if something removed them: a missing directory would turn
    // the first `> $PERMAGENT_SCRATCH/x.py` or dynamic tool write into a failed call.
    let _ = fs::create_dir_all(&tools_dir);
    if !activation.path_prepend.iter().any(|p| p == &tools_dir_str) {
        activation.path_prepend.push(tools_dir_str);
    }
    if activation.env.iter().any(|(k, _)| k == SCRATCH_ENV) {
        return;
    }
    activation
        .env
        .push((SCRATCH_ENV.to_string(), dir.display().to_string()));
}

/// The environment for a process spawned ONCE in a goal worktree (an external
/// CLI worker): the planned activation when the bootstrap wrote one — its
/// PATH entries become live as the background install creates them — else
/// [`shell_activation`]. The in-process shell keeps using
/// [`shell_activation`], which only ever names environments that exist.
pub fn process_activation(working_dir: &Path) -> Option<Activation> {
    let layout = EnvLayout::from_state_root();
    let run_id = goal_worktree_run_id(working_dir)?;
    fs::read_to_string(layout.planned_activation_path(&run_id))
        .ok()
        .and_then(|text| serde_json::from_str::<Activation>(&text).ok())
        .or_else(|| shell_activation_in(&layout, working_dir))
}

/// The directory a goal worker may write to besides its worktree: its own
/// run directory (scratch space and its own environment). Used by the write
/// jail. `None` when `worktree_root` is not a goal worktree.
pub fn worker_env_dir_for(layout: &EnvLayout, worktree_root: &Path) -> Option<PathBuf> {
    goal_worktree_run_id(worktree_root).map(|run_id| layout.run_dir(&run_id))
}

/// Remove a reaped worktree's run directory (its venv, scratch and log).
/// Shared caches are kept.
pub async fn remove_run_env(run_id: &str) {
    let dir = EnvLayout::from_state_root().run_dir(run_id);
    if let Err(e) = tokio::fs::remove_dir_all(&dir).await {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::debug!(dir = %dir.display(), "could not remove a worker environment: {e}");
        }
    }
}

// ── Ecosystem table ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Ecosystem {
    Python,
    Node,
    Rust,
    Go,
}

impl Ecosystem {
    pub fn slug(self) -> &'static str {
        match self {
            Ecosystem::Python => "python",
            Ecosystem::Node => "node",
            Ecosystem::Rust => "rust",
            Ecosystem::Go => "go",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Ecosystem::Python => "Python",
            Ecosystem::Node => "Node",
            Ecosystem::Rust => "Rust",
            Ecosystem::Go => "Go",
        }
    }
}

/// Turns a detected project into the commands that prepare it.
pub type Planner = fn(&PlanContext<'_>, &DetectedProject) -> Plan;

/// One row of the ecosystem table.
pub struct EcosystemSpec {
    pub ecosystem: Ecosystem,
    /// Any of these in a directory marks a project (`*` is a wildcard).
    pub markers: &'static [&'static str],
    /// Files hashed into the cache key (`*` is a wildcard).
    pub key_files: &'static [&'static str],
    /// Extra condition beyond a marker (Node needs a lockfile).
    pub qualifies: fn(&Path) -> bool,
    /// At most one project of this ecosystem per worktree (root preferred).
    pub one_per_worktree: bool,
    /// `None`: nothing to prepare beyond the toolchain.
    pub planner: Option<Planner>,
    /// 2026-09-29 (M2): lower-case extensions of this ecosystem's source
    /// files. Verification, salvage and the brief read a changed path's
    /// ecosystem from here ([`ecosystem_for_path`]), so a Python-only diff in
    /// a repository that also carries a `package.json` is never judged by
    /// the JS suite.
    pub source_extensions: &'static [&'static str],
}

const PYTHON_MARKERS: &[&str] = &[
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements*.txt",
    "tox.ini",
];
const PYTHON_KEY_FILES: &[&str] = &[
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements*.txt",
    "constraints*.txt",
    "tox.ini",
    "uv.lock",
    "poetry.lock",
    "Pipfile.lock",
];
const NODE_KEY_FILES: &[&str] = &[
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    ".yarnrc.yml",
    "bun.lock",
    "bun.lockb",
    ".npmrc",
];

fn always(_: &Path) -> bool {
    true
}

fn node_has_lockfile(dir: &Path) -> bool {
    node_manager_for(dir).is_some()
}

pub static ECOSYSTEMS: &[EcosystemSpec] = &[
    EcosystemSpec {
        ecosystem: Ecosystem::Python,
        markers: PYTHON_MARKERS,
        key_files: PYTHON_KEY_FILES,
        qualifies: always,
        one_per_worktree: true,
        planner: Some(plan_python),
        source_extensions: &["py", "pyi", "pyx", "pxd"],
    },
    EcosystemSpec {
        ecosystem: Ecosystem::Node,
        markers: &["package.json"],
        key_files: NODE_KEY_FILES,
        qualifies: node_has_lockfile,
        one_per_worktree: false,
        planner: Some(plan_node),
        source_extensions: &[
            "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "vue", "svelte",
        ],
    },
    EcosystemSpec {
        ecosystem: Ecosystem::Rust,
        markers: &["Cargo.toml"],
        key_files: &[],
        qualifies: always,
        one_per_worktree: true,
        planner: None,
        source_extensions: &["rs"],
    },
    EcosystemSpec {
        ecosystem: Ecosystem::Go,
        markers: &["go.mod"],
        key_files: &[],
        qualifies: always,
        one_per_worktree: true,
        planner: None,
        source_extensions: &["go"],
    },
];

fn spec_for(ecosystem: Ecosystem) -> Option<&'static EcosystemSpec> {
    ECOSYSTEMS.iter().find(|spec| spec.ecosystem == ecosystem)
}

/// 2026-09-29 (M2): the ecosystem a changed path belongs to, read from the
/// table above — its source extension, or a manifest/lockfile the ecosystem
/// owns (`package.json` is Node, `pyproject.toml` is Python). `None` for a
/// path no ecosystem claims (docs, shell scripts, data files).
pub fn ecosystem_for_path(path: &str) -> Option<Ecosystem> {
    if let Some(ecosystem) = source_ecosystem_for_path(path) {
        return Some(ecosystem);
    }
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let matches_pattern = |pattern: &str| match pattern.split_once('*') {
        None => name == pattern,
        Some((prefix, suffix)) => {
            name.len() >= prefix.len() + suffix.len()
                && name.starts_with(prefix)
                && name.ends_with(suffix)
        }
    };
    ECOSYSTEMS
        .iter()
        .find(|spec| {
            spec.markers
                .iter()
                .chain(spec.key_files.iter())
                .any(|pattern| matches_pattern(pattern))
        })
        .map(|spec| spec.ecosystem)
}

/// 2026-09-29 (M2): the ecosystem whose SOURCE extension `path` has (not a
/// manifest or lockfile) — for reading which code a text is about.
pub fn source_ecosystem_for_path(path: &str) -> Option<Ecosystem> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    let ext = Path::new(&lower).extension().and_then(|e| e.to_str())?;
    ECOSYSTEMS
        .iter()
        .find(|spec| spec.source_extensions.contains(&ext))
        .map(|spec| spec.ecosystem)
}

/// 2026-09-29 (M2): every ecosystem the given paths belong to
/// ([`ecosystem_for_path`]). Empty when none of them is claimed by one.
pub fn ecosystems_of_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> BTreeSet<Ecosystem> {
    paths.into_iter().filter_map(ecosystem_for_path).collect()
}

/// 2026-09-29 (M5): where `program` resolves on `path_value` (a `PATH`
/// string), the way a shell would find it: a name containing `/` is taken
/// as a path (relative to `cwd`), anything else is looked up in each PATH
/// directory. On Unix the file must be executable. `None` when it is not
/// found.
pub fn resolve_program(program: &str, path_value: Option<&str>, cwd: &Path) -> Option<PathBuf> {
    fn executable(candidate: &Path) -> bool {
        let Ok(meta) = fs::metadata(candidate) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
    if program.is_empty() {
        return None;
    }
    if program.contains('/') {
        let candidate = if Path::new(program).is_absolute() {
            PathBuf::from(program)
        } else {
            cwd.join(program)
        };
        return executable(&candidate).then_some(candidate);
    }
    let separator = if cfg!(windows) { ';' } else { ':' };
    path_value?
        .split(separator)
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(program))
        .find(|candidate| executable(candidate))
}

/// A project found in the worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedProject {
    pub ecosystem: Ecosystem,
    /// Absolute directory.
    pub dir: PathBuf,
    /// Worktree-relative directory (`.` for the root).
    pub rel: String,
    /// The marker files that matched.
    pub markers: Vec<String>,
}

/// Files in `dir` matching any of `patterns` (`*` wildcard), sorted.
fn matching_files(dir: &Path, patterns: &[&str]) -> Vec<String> {
    let mut found = BTreeSet::new();
    let mut listing: Option<Vec<String>> = None;
    for pattern in patterns {
        match pattern.split_once('*') {
            None => {
                if dir.join(pattern).is_file() {
                    found.insert((*pattern).to_string());
                }
            }
            Some((prefix, suffix)) => {
                let names = listing.get_or_insert_with(|| {
                    fs::read_dir(dir)
                        .map(|rd| {
                            rd.filter_map(Result::ok)
                                .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
                                .map(|e| e.file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default()
                });
                for name in names.iter() {
                    if name.len() >= prefix.len() + suffix.len()
                        && name.starts_with(prefix)
                        && name.ends_with(suffix)
                    {
                        found.insert(name.clone());
                    }
                }
            }
        }
    }
    found.into_iter().collect()
}

/// Detect projects at the worktree root and one directory level down (the
/// common monorepo layouts: `frontend/`, `backend/`, `web/`, …).
pub fn detect(worktree: &Path) -> Vec<DetectedProject> {
    let mut dirs: Vec<(PathBuf, String)> = vec![(worktree.to_path_buf(), ".".to_string())];
    let mut subdirs: Vec<(PathBuf, String)> = fs::read_dir(worktree)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    (!name.starts_with('.') && !SKIP_DIRS.contains(&name.as_str()))
                        .then(|| (e.path(), name))
                })
                .collect()
        })
        .unwrap_or_default();
    subdirs.sort_by(|a, b| a.1.cmp(&b.1));
    dirs.extend(subdirs);

    let mut out: Vec<DetectedProject> = Vec::new();
    for spec in ECOSYSTEMS {
        for (dir, rel) in &dirs {
            if spec.one_per_worktree && out.iter().any(|p| p.ecosystem == spec.ecosystem) {
                break;
            }
            let markers = matching_files(dir, spec.markers);
            if markers.is_empty() || !(spec.qualifies)(dir) {
                continue;
            }
            out.push(DetectedProject {
                ecosystem: spec.ecosystem,
                dir: dir.clone(),
                rel: rel.clone(),
                markers,
            });
        }
    }
    out
}

/// Cache key: ecosystem, runtime version, install variant, and the name and
/// content of every dependency manifest/lockfile present. Stable while those
/// are unchanged; any manifest edit makes a new key.
pub fn cache_key(
    ecosystem: Ecosystem,
    runtime: &str,
    variant: &str,
    dir: &Path,
    key_files: &[&str],
) -> String {
    let mut hasher = Sha256::new();
    for part in [ecosystem.slug(), runtime, variant] {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    for name in matching_files(dir, key_files) {
        hasher.update(name.as_bytes());
        hasher.update([0u8]);
        hasher.update(fs::read(dir.join(&name)).unwrap_or_default());
        hasher.update([0u8]);
    }
    let encoded = hex::encode(hasher.finalize());
    encoded.get(..16).unwrap_or(&encoded).to_string()
}

// ── Commands, runner ──────────────────────────────────────────────────────

/// One command the host would run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

impl Cmd {
    fn new(argv: Vec<String>, cwd: &Path, env: &[(String, String)]) -> Self {
        Self {
            argv,
            cwd: cwd.to_path_buf(),
            env: env.to_vec(),
        }
    }

    /// Shell-readable rendering for logs and the brief.
    pub fn display(&self) -> String {
        self.argv
            .iter()
            .map(|a| {
                if a.is_empty()
                    || a.chars()
                        .any(|c| c.is_whitespace() || matches!(c, '"' | '<' | '>'))
                {
                    format!("'{a}'")
                } else {
                    a.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A step: its attempts run in order until one succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub label: String,
    pub attempts: Vec<Cmd>,
    /// A required step's failure ends this project's bootstrap as FAILED; an
    /// optional one is only noted.
    pub required: bool,
    /// Skip the step when this probe succeeds.
    pub skip_if: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CmdResult {
    Ok,
    Failed(Option<i32>),
    TimedOut,
    SpawnError(String),
}

/// Everything the bootstrap asks of the machine, injectable for tests.
pub trait EnvRunner: Send + Sync {
    fn which(&self, bin: &str) -> Option<PathBuf>;
    /// A quick probe: stdout when the command exits 0.
    fn probe(&self, argv: &[String]) -> Option<String>;
    /// Run `cmd` to completion or until `deadline`, appending its output to `log`.
    fn run(&self, cmd: &Cmd, log: &Path, deadline: Instant) -> CmdResult;
}

/// The real runner. `path` is the login-shell PATH (the daemon's own PATH
/// can lack Homebrew and `uv` when it was started by launchd).
pub struct SystemRunner {
    pub path: Option<String>,
}

impl SystemRunner {
    fn command(&self, program: &str) -> std::process::Command {
        let mut command = std::process::Command::new(program);
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        command.stdin(Stdio::null());
        command
    }

    /// Wait for `child` until `deadline`; kill its whole process group on
    /// expiry. `None` means it timed out.
    fn wait_bounded(
        child: &mut std::process::Child,
        deadline: Instant,
    ) -> Option<std::io::Result<std::process::ExitStatus>> {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Some(Ok(status)),
                Ok(None) => {}
                Err(e) => return Some(Err(e)),
            }
            if Instant::now() >= deadline {
                super::goal_engine::kill_process_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl EnvRunner for SystemRunner {
    fn which(&self, bin: &str) -> Option<PathBuf> {
        match &self.path {
            Some(path) => which::which_in(bin, Some(path), std::env::temp_dir()).ok(),
            None => which::which(bin).ok(),
        }
    }

    fn probe(&self, argv: &[String]) -> Option<String> {
        let (program, args) = argv.split_first()?;
        let mut command = self.command(program);
        command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            // permagent-dispatch: seam=worker_env_probe_v1 class=excluded reason=local_toolchain_version_probe authority=worker_env_bootstrap_cap
            .spawn()
            .ok()?;
        let status = Self::wait_bounded(&mut child, Instant::now() + PROBE_TIMEOUT)?.ok()?;
        if !status.success() {
            return None;
        }
        let mut out = String::new();
        child.stdout.take()?.read_to_string(&mut out).ok()?;
        Some(out.trim().to_string())
    }

    fn run(&self, cmd: &Cmd, log: &Path, deadline: Instant) -> CmdResult {
        let Some((program, args)) = cmd.argv.split_first() else {
            return CmdResult::SpawnError("empty command".to_string());
        };
        let open_log = || fs::OpenOptions::new().create(true).append(true).open(log);
        let (stdout, stderr) = match (open_log(), open_log()) {
            (Ok(out), Ok(err)) => (out, err),
            (Err(e), _) | (_, Err(e)) => {
                return CmdResult::SpawnError(format!("cannot open {}: {e}", log.display()))
            }
        };
        let mut command = self.command(program);
        command
            .args(args)
            .current_dir(&cmd.cwd)
            .envs(cmd.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = match command
            // permagent-dispatch: seam=worker_env_bootstrap_v1 class=excluded reason=package_manager_install_no_model authority=worker_env_bootstrap_cap
            .spawn()
        {
            Ok(child) => child,
            Err(e) => return CmdResult::SpawnError(format!("could not start `{program}`: {e}")),
        };
        match Self::wait_bounded(&mut child, deadline) {
            None => CmdResult::TimedOut,
            Some(Ok(status)) if status.success() => CmdResult::Ok,
            Some(Ok(status)) => CmdResult::Failed(status.code()),
            Some(Err(e)) => CmdResult::SpawnError(format!("waiting on `{program}`: {e}")),
        }
    }
}

// ── Plans ─────────────────────────────────────────────────────────────────

pub struct PlanContext<'a> {
    pub worktree: &'a Path,
    pub run_id: &'a str,
    pub layout: &'a EnvLayout,
    pub runner: &'a dyn EnvRunner,
}

/// What the host will do for one detected project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub ecosystem: Ecosystem,
    pub rel: String,
    /// e.g. "Python 3.12.7 (/opt/homebrew/bin/python3.12)".
    pub runtime: Option<String>,
    pub notes: Vec<String>,
    /// Set when the project cannot be prepared at all (missing toolchain).
    pub blocked: Option<String>,
    /// The project manages its own environment already; nothing to run.
    pub already_present: Option<String>,
    pub cache_key: Option<String>,
    pub cache_hit: bool,
    /// Written after every required step succeeded.
    pub marker: Option<PathBuf>,
    /// Removed before the steps run (a stale venv from a crashed attempt).
    pub fresh_dirs: Vec<PathBuf>,
    pub steps: Vec<Step>,
    pub install_summary: String,
    pub test_command: Option<String>,
    pub environment_path: Option<PathBuf>,
    pub activation: Activation,
    /// The activation applies only when this step succeeded.
    pub activation_after: Option<usize>,
    /// Worktree exclude patterns for anything the install writes in the tree.
    pub excludes: Vec<&'static str>,
    /// Q2a: the other package manager's install, the last attempt of the
    /// install step (tried once when the chosen manager's install fails).
    pub fallback: Option<InstallFallback>,
    /// Removed before a step's second or later attempt: what a failed
    /// attempt may have half-written (a partial `node_modules`).
    pub retry_clears: Vec<PathBuf>,
    /// Lane E1: `(command as [`Cmd::display`] renders it, note)` pairs; the
    /// note joins the report when that exact attempt is the one that
    /// succeeded (a fallback attempt that should be visible, not silent).
    pub attempt_notes: Vec<(String, String)>,
    /// Lane E2: what the legacy-compatibility attempt needs (Python only).
    pub legacy: Option<LegacyRepair>,
}

/// Q2a: a second package manager's install, and what the report says when
/// it is the one that installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFallback {
    /// Its command, as [`Cmd::display`] renders it.
    pub command: String,
    pub install_summary: String,
    pub test_command: Option<String>,
    pub note: String,
}

impl Plan {
    fn new(ecosystem: Ecosystem, project: &DetectedProject) -> Self {
        Self {
            ecosystem,
            rel: project.rel.clone(),
            runtime: None,
            notes: Vec::new(),
            blocked: None,
            already_present: None,
            cache_key: None,
            cache_hit: false,
            marker: None,
            fresh_dirs: Vec::new(),
            steps: Vec::new(),
            install_summary: String::new(),
            test_command: None,
            environment_path: None,
            activation: Activation::default(),
            activation_after: None,
            excludes: Vec::new(),
            fallback: None,
            retry_clears: Vec::new(),
            attempt_notes: Vec::new(),
            legacy: None,
        }
    }
}

// ── Python ────────────────────────────────────────────────────────────────

/// What the project's metadata says, read without executing anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PythonMeta {
    pub requires_python: Option<String>,
    /// Declared optional-dependency groups, in declaration order.
    pub extras: Vec<String>,
    /// `pip install -e .` can work: a PEP 517/621 pyproject or a setup.py.
    pub installable: bool,
    pub uses_pytest: bool,
    pub uses_tox: bool,
    pub uses_scm: bool,
    pub setup_requires: bool,
    pub requirements: Vec<String>,
    pub test_requirements: Vec<String>,
    pub tests_dir: Option<String>,
    /// `[tool.poetry.dependencies] python`, already converted to a
    /// `requires-python`-style specifier.
    pub poetry_python: Option<String>,
    /// Everything the checkout says about which Python it runs on.
    pub version_signals: PythonVersionSignals,
}

/// A `major.minor` Python version.
pub type MinorVersion = (u32, u32);

/// What the checkout itself says about which Python it runs on, read from
/// files only (K1 follow-up: a lower-bound-only `requires-python` let the
/// newest interpreter on the machine win, and older code and its pinned
/// dependencies often do not build there).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PythonVersionSignals {
    /// Version sets in priority order, each with the files it came from:
    /// exact pins (`.python-version`, `runtime.txt`, `Pipfile`,
    /// `.tool-versions`), then the versions the project tests on (`tox.ini`
    /// envlist, CI matrices), then trove classifiers. The first non-empty
    /// tier decides.
    pub tiers: Vec<(String, BTreeSet<MinorVersion>)>,
    /// Bounds every choice must satisfy (`requires-python`, poetry's
    /// `python`).
    pub constraints: Vec<String>,
}

/// Extras preferred for a test run, in order.
const TEST_EXTRAS: &[&str] = &["test", "tests", "testing", "dev"];

impl PythonMeta {
    pub fn preferred_extra(&self) -> Option<String> {
        TEST_EXTRAS.iter().find_map(|wanted| {
            self.extras
                .iter()
                .find(|e| e.eq_ignore_ascii_case(wanted))
                .cloned()
        })
    }
}

fn unquote(value: &str) -> String {
    let value = value.split(" #").next().unwrap_or(value).trim();
    value
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .to_string()
}

fn is_key_name(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn scan_pyproject(text: &str, meta: &mut PythonMeta) {
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line
                .trim_matches(|c| c == '[' || c == ']')
                .trim()
                .to_string();
            if section == "project" || section == "build-system" {
                meta.installable = true;
            }
            if section.starts_with("tool.pytest") {
                meta.uses_pytest = true;
            }
            if section.starts_with("tool.tox") {
                meta.uses_tox = true;
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches(|c| c == '"' || c == '\'');
        match section.as_str() {
            "project" if key == "requires-python" => {
                meta.requires_python = Some(unquote(value));
            }
            "tool.poetry.dependencies" if key == "python" => {
                meta.poetry_python = poetry_python_spec(&unquote(value));
            }
            "project.optional-dependencies"
                if is_key_name(key) && value.trim_start().starts_with('[') =>
            {
                meta.extras.push(key.to_string());
            }
            _ => {}
        }
    }
}

fn scan_setup_cfg(text: &str, meta: &mut PythonMeta) {
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('#') || line.starts_with(';') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line
                .trim_matches(|c| c == '[' || c == ']')
                .trim()
                .to_string();
            if section == "tool:pytest" {
                meta.uses_pytest = true;
            }
            continue;
        }
        // Continuation lines are indented; keys start at column 0.
        let indented = raw.starts_with(' ') || raw.starts_with('\t');
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        match section.as_str() {
            "options" if key == "python_requires" && !indented => {
                meta.requires_python = Some(unquote(value));
            }
            "options.extras_require" if !indented && is_key_name(key) => {
                meta.extras.push(key.to_string());
            }
            _ => {}
        }
    }
}

static PYTHON_REQUIRES_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"python_requires\s*=\s*['"]([^'"]+)['"]"#).unwrap());
static EXTRAS_REQUIRE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"extras_require\s*=\s*(\{|[A-Za-z_][A-Za-z0-9_]*)").unwrap());
static DICT_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"['"]([A-Za-z0-9_.\-]+)['"]\s*:"#).unwrap());

/// The balanced `{…}` block starting at `start` (which must be a `{`).
fn brace_block(text: &str, start: usize) -> Option<&str> {
    let mut depth = 0usize;
    for (offset, c) in text.get(start..)?.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return text.get(start..start + offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Top-level keys of a dict literal block.
fn top_level_dict_keys(block: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut depth = 0usize;
    let mut level_one = String::new();
    for c in block.chars() {
        match c {
            '{' | '[' | '(' => {
                depth += 1;
                if depth == 1 {
                    continue;
                }
            }
            '}' | ']' | ')' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
        if depth == 1 {
            level_one.push(c);
        }
    }
    for capture in DICT_KEY_RE.captures_iter(&level_one) {
        keys.push(capture[1].to_string());
    }
    keys
}

fn scan_setup_py(text: &str, meta: &mut PythonMeta) {
    if meta.requires_python.is_none() {
        if let Some(capture) = PYTHON_REQUIRES_RE.captures(text) {
            meta.requires_python = Some(capture[1].trim().to_string());
        }
    }
    let Some(capture) = EXTRAS_REQUIRE_RE.captures(text) else {
        return;
    };
    let target = capture.get(1).expect("group 1");
    let block_start = if target.as_str() == "{" {
        Some(target.start())
    } else {
        let ident = regex::escape(target.as_str());
        Regex::new(&format!(r"(?m)^\s*{ident}\s*=\s*\{{"))
            .ok()
            .and_then(|re| re.find(text))
            .map(|m| m.end() - 1)
    };
    if let Some(block) = block_start.and_then(|start| brace_block(text, start)) {
        for key in top_level_dict_keys(block) {
            if !meta.extras.contains(&key) {
                meta.extras.push(key);
            }
        }
    }
}

/// Read a Python project's metadata from its files — never by running it.
pub fn read_python_meta(dir: &Path) -> PythonMeta {
    let mut meta = PythonMeta::default();
    let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
    let mut corpus = String::new();
    if let Some(text) = read("pyproject.toml") {
        scan_pyproject(&text, &mut meta);
        corpus.push_str(&text);
    }
    if let Some(text) = read("setup.cfg") {
        scan_setup_cfg(&text, &mut meta);
        corpus.push_str(&text);
    }
    if let Some(text) = read("setup.py") {
        meta.installable = true;
        scan_setup_py(&text, &mut meta);
        corpus.push_str(&text);
    }
    if let Some(text) = read("tox.ini") {
        meta.uses_tox = true;
        if text.contains("[pytest]") {
            meta.uses_pytest = true;
        }
        corpus.push_str(&text);
    }
    for name in matching_files(dir, &["requirements*.txt"]) {
        if let Some(text) = read(&name) {
            corpus.push_str(&text);
        }
        if name.contains("test") {
            meta.test_requirements.push(name.clone());
        }
        meta.requirements.push(name);
    }
    if dir.join("pytest.ini").is_file()
        || dir.join("conftest.py").is_file()
        || dir.join("tests/conftest.py").is_file()
        || corpus.contains("pytest")
    {
        meta.uses_pytest = true;
    }
    meta.tests_dir = ["tests", "test", "testing"]
        .iter()
        .find(|d| dir.join(d).is_dir())
        .map(|d| (*d).to_string());
    meta.uses_scm = ["setuptools_scm", "setuptools-scm", "use_scm_version"]
        .iter()
        .any(|signal| corpus.contains(signal));
    meta.setup_requires = corpus.contains("setup_requires");
    meta.version_signals = read_version_signals(dir, &meta);
    meta
}

// ── Which Python the project runs on ──────────────────────────────────────

static MINOR_VERSION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b3\.(\d{1,2})\b").unwrap());
static CLASSIFIER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"Programming Language\s*::\s*Python\s*::\s*3\.(\d{1,2})\b").unwrap()
});
static TOX_ENV_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bpy3(\d{1,2})\b").unwrap());
static BRACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([A-Za-z0-9_.\-]*)\{([^{}]*)\}").unwrap());

/// `3.X` versions mentioned in `text`. `3.0`/`3.1` are dropped: in YAML an
/// unquoted `3.10` reads as `3.1`, and no project targets 3.0 or 3.1.
fn minor_versions(text: &str) -> BTreeSet<MinorVersion> {
    MINOR_VERSION_RE
        .captures_iter(text)
        .filter_map(|c| c[1].parse::<u32>().ok())
        .filter(|minor| *minor >= 2)
        .map(|minor| (3, minor))
        .collect()
}

/// Poetry's `python = "^3.8"` as a `requires-python`-style specifier.
fn poetry_python_spec(value: &str) -> Option<String> {
    if value.contains("||") {
        return None;
    }
    let mut clauses = Vec::new();
    for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if part == "*" {
            continue;
        }
        if let Some(rest) = part.strip_prefix('^') {
            let v = PyVersion::parse(rest)?;
            clauses.push(format!(">={rest}"));
            clauses.push(format!("<{}.0", v.0 + 1));
        } else if let Some(rest) = part.strip_prefix('~').filter(|r| !r.starts_with('=')) {
            let v = PyVersion::parse(rest)?;
            clauses.push(format!(">={rest}"));
            clauses.push(format!("<{}.{}", v.0, v.1 + 1));
        } else if part.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            clauses.push(format!("=={part}"));
        } else {
            clauses.push(part.to_string());
        }
    }
    (!clauses.is_empty()).then(|| clauses.join(","))
}

/// The `envlist` value of a tox config (continuation lines included), with
/// `py{38,39}`-style braces expanded.
fn tox_envlist(text: &str) -> String {
    let mut value = String::new();
    let mut in_envlist = false;
    for raw in text.lines() {
        let continuation = raw.starts_with(' ') || raw.starts_with('\t');
        if in_envlist && continuation {
            value.push(',');
            value.push_str(raw.trim());
            continue;
        }
        in_envlist = false;
        if let Some((key, rest)) = raw.split_once('=') {
            if key.trim() == "envlist" && !continuation {
                in_envlist = true;
                value.push(',');
                value.push_str(rest.trim());
            }
        }
    }
    for _ in 0..4 {
        if !value.contains('{') {
            break;
        }
        value = BRACE_RE
            .replace_all(&value, |c: &regex::Captures<'_>| {
                c[2].split(',')
                    .map(|alt| format!("{}{}", &c[1], alt.trim()))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .into_owned();
    }
    value
}

/// Versions a CI config lists under a Python-version key (`python-version`,
/// `python`, `python.version`, …), on the key's line or as list items below it.
fn ci_python_versions(text: &str) -> BTreeSet<MinorVersion> {
    const KEYS: &[&str] = &[
        "python-version",
        "python",
        "python.version",
        "python_version",
        "pythonversion",
    ];
    let mut out = BTreeSet::new();
    let lines: Vec<&str> = text.lines().collect();
    for (index, raw) in lines.iter().enumerate() {
        let indent = raw.len() - raw.trim_start().len();
        let line = raw.trim().trim_start_matches("- ").trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches(|c| c == '"' || c == '\'');
        if !KEYS.contains(&key.to_ascii_lowercase().as_str()) {
            continue;
        }
        let value = value.trim();
        if !value.is_empty() {
            out.extend(minor_versions(value));
            continue;
        }
        for next in &lines[index + 1..] {
            let next_indent = next.len() - next.trim_start().len();
            let item = next.trim();
            if item.is_empty() {
                continue;
            }
            if next_indent < indent || !item.starts_with('-') {
                break;
            }
            out.extend(minor_versions(item));
        }
    }
    out
}

fn read_version_signals(dir: &Path, meta: &PythonMeta) -> PythonVersionSignals {
    let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
    let mut signals = PythonVersionSignals::default();

    // (a1) exact pins the project provides.
    let mut pinned = BTreeSet::new();
    let mut pin_sources = Vec::new();
    for name in [".python-version", "runtime.txt"] {
        if let Some(text) = read(name) {
            let found = minor_versions(&text);
            if !found.is_empty() {
                pin_sources.push(name.to_string());
                pinned.extend(found);
            }
        }
    }
    if let Some(text) = read("Pipfile") {
        let found: BTreeSet<MinorVersion> = text
            .lines()
            .filter(|l| l.trim_start().starts_with("python_"))
            .flat_map(minor_versions)
            .collect();
        if !found.is_empty() {
            pin_sources.push("Pipfile".to_string());
            pinned.extend(found);
        }
    }
    if let Some(text) = read(".tool-versions") {
        let found: BTreeSet<MinorVersion> = text
            .lines()
            .filter(|l| l.trim_start().starts_with("python "))
            .flat_map(minor_versions)
            .collect();
        if !found.is_empty() {
            pin_sources.push(".tool-versions".to_string());
            pinned.extend(found);
        }
    }
    signals
        .tiers
        .push((format!("pinned in {}", pin_sources.join(", ")), pinned));

    // (a2) the versions the project tests on.
    let mut tested = BTreeSet::new();
    let mut test_sources = Vec::new();
    for name in ["tox.ini", "setup.cfg"] {
        if let Some(text) = read(name) {
            let found: BTreeSet<MinorVersion> = TOX_ENV_RE
                .captures_iter(&tox_envlist(&text))
                .filter_map(|c| c[1].parse::<u32>().ok())
                .filter(|minor| *minor >= 2)
                .map(|minor| (3, minor))
                .collect();
            if !found.is_empty() {
                test_sources.push(format!("{name} envlist"));
                tested.extend(found);
            }
        }
    }
    let mut ci_files: Vec<String> = [".travis.yml", "azure-pipelines.yml"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let workflows = dir.join(".github").join("workflows");
    for name in matching_files(&workflows, &["*.yml", "*.yaml"]) {
        ci_files.push(format!(".github/workflows/{name}"));
    }
    for name in ci_files {
        if let Some(text) = read(&name) {
            let found = ci_python_versions(&text);
            if !found.is_empty() {
                test_sources.push(name);
                tested.extend(found);
            }
        }
    }
    signals
        .tiers
        .push((format!("tested on in {}", test_sources.join(", ")), tested));

    // (b) trove classifiers.
    let mut declared = BTreeSet::new();
    for name in ["setup.py", "setup.cfg", "pyproject.toml"] {
        if let Some(text) = read(name) {
            declared.extend(
                CLASSIFIER_RE
                    .captures_iter(&text)
                    .filter_map(|c| c[1].parse::<u32>().ok())
                    .map(|minor| (3, minor)),
            );
        }
    }
    signals
        .tiers
        .push(("declared in its trove classifiers".to_string(), declared));

    // (c) bounds.
    signals.constraints.extend(meta.requires_python.clone());
    signals.constraints.extend(meta.poetry_python.clone());
    signals
}

/// A Python version, `major.minor.patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PyVersion(pub u32, pub u32, pub u32);

impl PyVersion {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_start_matches("Python").trim();
        let mut parts = text.split('.').map(|p| {
            p.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse::<u32>()
        });
        let major = parts.next()?.ok()?;
        let minor = parts.next().and_then(Result::ok).unwrap_or(0);
        let patch = parts.next().and_then(Result::ok).unwrap_or(0);
        Some(Self(major, minor, patch))
    }

    fn parts(self) -> [u32; 3] {
        [self.0, self.1, self.2]
    }
}

impl std::fmt::Display for PyVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

fn prefix_matches(version: PyVersion, parts: &[u32]) -> bool {
    version.parts().iter().zip(parts).all(|(a, b)| a == b)
}

/// Does `version` satisfy a `requires-python` specifier such as
/// `>=3.8,<4` or `~=3.9`? Clauses this reader does not understand are
/// ignored rather than guessed at.
pub fn satisfies(version: PyVersion, spec: &str) -> bool {
    spec.split(',')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .all(|clause| clause_ok(version, clause))
}

fn clause_ok(version: PyVersion, clause: &str) -> bool {
    const OPS: &[&str] = &["~=", "==", "!=", ">=", "<=", ">", "<"];
    let Some((op, rest)) = OPS
        .iter()
        .find_map(|op| clause.strip_prefix(op).map(|rest| (*op, rest.trim())))
    else {
        return true;
    };
    let wildcard = rest.ends_with(".*");
    let rest = rest.trim_end_matches(".*");
    let Some(parts) = rest
        .split('.')
        .map(|p| p.parse::<u32>().ok())
        .collect::<Option<Vec<u32>>>()
    else {
        return true;
    };
    let target = PyVersion(
        parts.first().copied().unwrap_or(0),
        parts.get(1).copied().unwrap_or(0),
        parts.get(2).copied().unwrap_or(0),
    );
    match op {
        "==" if wildcard || parts.len() < 3 => prefix_matches(version, &parts),
        "==" => version == target,
        "!=" if wildcard || parts.len() < 3 => !prefix_matches(version, &parts),
        "!=" => version != target,
        ">=" => version >= target,
        "<=" => version <= target,
        ">" => version > target,
        "<" => version < target,
        "~=" if parts.len() >= 2 => {
            version >= target && prefix_matches(version, &parts[..parts.len() - 1])
        }
        _ => true,
    }
}

/// The interpreter a Python project's venv is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PythonChoice {
    pub path: PathBuf,
    pub version: PyVersion,
    /// Said in the brief when `requires-python` could not be honoured.
    pub note: Option<String>,
}

const PYTHON_CANDIDATES: &[&str] = &[
    "python3",
    "python3.14",
    "python3.13",
    "python3.12",
    "python3.11",
    "python3.10",
    "python3.9",
    "python3.8",
    "python3.7",
    "python3.6",
];
/// The macOS system interpreter, probed directly (it is often not the
/// `python3` a login PATH finds first).
const SYSTEM_PYTHON: &str = "/usr/bin/python3";
/// Prints the version only from a usable interpreter. It must load `pyexpat`,
/// and on macOS `platform.mac_ver()` must not be empty. 2026-11-06: Homebrew
/// python@3.12 3.12.14 on macOS 26.2 has a `pyexpat` linked against a newer
/// libexpat than the system's, so plistlib fails, `mac_ver()` is empty and uv
/// refuses it ("Broken Python installation"). It was still picked, the
/// virtualenv was never created in 7 of 51 SWE runs, and the worker spent its
/// turns downloading the project's own dependencies. A failed probe drops the
/// candidate, so a healthy interpreter of the same version (uv's, say) is used.
const PY_VERSION_SCRIPT: &str = "import sys,platform,pyexpat;\
assert sys.platform!='darwin' or platform.mac_ver()[0];\
print('%d.%d.%d' % sys.version_info[:3])";

/// Every interpreter this machine has: `python3.X` on the login PATH, the
/// macOS system one, and uv's installed interpreters when uv is present. The
/// default `python3` comes first; one entry per version.
pub fn available_pythons(runner: &dyn EnvRunner) -> Vec<(String, PathBuf, PyVersion)> {
    let mut paths: Vec<(String, PathBuf)> = PYTHON_CANDIDATES
        .iter()
        .filter_map(|name| runner.which(name).map(|p| ((*name).to_string(), p)))
        .collect();
    paths.push(("system".to_string(), PathBuf::from(SYSTEM_PYTHON)));
    if let Some(uv) = runner.which("uv") {
        let argv = vec![
            uv.to_string_lossy().into_owned(),
            "python".into(),
            "list".into(),
            "--only-installed".into(),
        ];
        for line in runner.probe(&argv).unwrap_or_default().lines() {
            if let Some(path) = line.split_whitespace().find(|t| t.starts_with('/')) {
                paths.push(("uv".to_string(), PathBuf::from(path)));
            }
        }
    }
    let mut found: Vec<(String, PathBuf, PyVersion)> = Vec::new();
    for (label, path) in paths {
        if found.iter().any(|(_, p, _)| *p == path) {
            continue;
        }
        let argv = vec![
            path.to_string_lossy().into_owned(),
            "-c".to_string(),
            PY_VERSION_SCRIPT.to_string(),
        ];
        if let Some(version) = runner.probe(&argv).as_deref().and_then(PyVersion::parse) {
            if !found
                .iter()
                .any(|(_, _, v)| (v.0, v.1) == (version.0, version.1))
            {
                found.push((label, path, version));
            }
        }
    }
    found
}

fn range_text(set: &BTreeSet<MinorVersion>) -> String {
    let first = set.iter().next().copied().unwrap_or((3, 0));
    let last = set.iter().next_back().copied().unwrap_or((3, 0));
    if first == last {
        format!("{}.{}", first.0, first.1)
    } else {
        format!("{}.{}–{}.{}", first.0, first.1, last.0, last.1)
    }
}

/// Choose the interpreter from the project's own signals: the newest
/// available interpreter in the first non-empty version tier (exact pins,
/// then tested-on versions, then classifiers) that satisfies every bound.
/// When none of the declared versions is installed, the closest available
/// above the newest declared one (else the closest below), said in the
/// brief with a `uv python install` suggestion when uv is present — nothing
/// is downloaded. With no signals at all: the default `python3`, as before.
pub fn resolve_python(
    runner: &dyn EnvRunner,
    signals: &PythonVersionSignals,
) -> Option<PythonChoice> {
    let found = available_pythons(runner);
    let default = found
        .iter()
        .find(|(name, _, _)| name == "python3")
        .or_else(|| found.first())
        .cloned();
    let fits = |v: PyVersion| signals.constraints.iter().all(|c| satisfies(v, c));
    let choice = |entry: &(String, PathBuf, PyVersion), note: Option<String>| PythonChoice {
        path: entry.1.clone(),
        version: entry.2,
        note,
    };

    let Some((source, declared)) = signals.tiers.iter().find(|(_, set)| !set.is_empty()) else {
        if let Some(entry) = default.as_ref().filter(|e| fits(e.2)) {
            return Some(choice(entry, None));
        }
        if let Some(entry) = found.iter().filter(|e| fits(e.2)).max_by_key(|e| e.2) {
            return Some(choice(entry, None));
        }
        let entry = default?;
        let installed: Vec<String> = found.iter().map(|(_, _, v)| v.to_string()).collect();
        return Some(choice(
            &entry,
            Some(format!(
                "the project declares requires-python `{}`, but no installed interpreter \
                 satisfies it (found: {}); the default Python {} was used instead, so some of \
                 the project's code or dependencies may not work here",
                signals.constraints.join(","),
                installed.join(", "),
                entry.2
            )),
        ));
    };

    if let Some(entry) = found
        .iter()
        .filter(|e| fits(e.2) && declared.contains(&(e.2 .0, e.2 .1)))
        .max_by_key(|e| e.2)
    {
        return Some(choice(entry, None));
    }
    let newest_declared = declared.iter().next_back().copied().unwrap_or((3, 0));
    let above = found
        .iter()
        .filter(|e| fits(e.2) && (e.2 .0, e.2 .1) > newest_declared)
        .min_by_key(|e| e.2);
    let below = found
        .iter()
        .filter(|e| fits(e.2) && (e.2 .0, e.2 .1) < newest_declared)
        .max_by_key(|e| e.2);
    let (entry, direction) = match (above, below) {
        (Some(entry), _) => (entry.clone(), "above"),
        (None, Some(entry)) => (entry.clone(), "below"),
        (None, None) => (default?, "default"),
    };
    let wanted = format!("{}.{}", newest_declared.0, newest_declared.1);
    let mut note = format!(
        "the project declares Python {} ({source}), and none of those versions is installed \
         here; using {}.{}, the closest available {}",
        range_text(declared),
        entry.2 .0,
        entry.2 .1,
        if direction == "default" {
            "(the default; no installed interpreter satisfies the project's bounds)".to_string()
        } else {
            format!("{direction} it")
        }
    );
    if runner.which("uv").is_some() {
        note.push_str(&format!(
            ". `uv python install {wanted}` could provide the exact version (not done \
             automatically)"
        ));
    }
    Some(choice(&entry, Some(note)))
}

// ── Official environment specs (Lane E3) ──────────────────────────────────
//
// Environment parity with the official `swebench` harness: which Python, which
// dependency pins and which install command each repo + version was validated
// with. Source: <https://github.com/SWE-bench/SWE-bench>, tag `v4.1.0` (commit
// 726c5461e2ef52d83cf1ea2107870a8bb3328d57), file
// `swebench/harness/constants/python.py` (MIT licence): `SPECS_SPHINX`,
// `SPECS_PYTEST`, `SPECS_DJANGO`, `SPECS_SYMPY`, `SPECS_ASTROPY`,
// `SPECS_PYLINT`, `SPECS_REQUESTS`, and `MAP_REPO_TO_REQS_PATHS`.
//
// ONLY environment facts are carried: the python version, pip pins, the
// environment-only `pre_install` steps and the install command. Deliberately
// NOT carried: `test_cmd` / `eval_commands` / `get_test_directives` (they
// name test files and read `test_patch` / FAIL_TO_PASS), `apt-get` and locale
// steps (system packages; the host-install policy forbids them), conda
// `packages`, and docker `nano_cpus`. A task's marker holds repo and version
// only, never anything from the hidden test data.
//
// Deviations from upstream, each deliberate: (1) the `sed -i … setup.py` lines
// that only pin dependencies are expressed as the equivalent constraints
// (so no tracked file needs editing); (2) a non-editable upstream install
// (`pip install .`, `setup.py install`) is run editable so the worker's edits
// take effect; (3) the pins are constraints, not forced installs.

/// One row of the official specs: the same environment for every listed
/// version of `repo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfficialEnvSpec {
    pub repo: &'static str,
    pub versions: &'static [&'static str],
    /// `major.minor`, a preference: used when installed, else the ordinary
    /// choice with a note.
    pub python: &'static str,
    /// pip pins, applied as constraints (`name==x`, `name<x`, …).
    pub pins: &'static [&'static str],
    /// `(file, sed expression)`: an in-place `sed` on one build/config file,
    /// run before the install and undone after it.
    pub pre_install: &'static [(&'static str, &'static str)],
    /// The upstream install command (kept verbatim; see
    /// [`spec_install_target`] for what is run).
    pub install: &'static str,
    /// Requirement files (relative to the project) installed after the
    /// project when present.
    pub requirements: &'static [&'static str],
}

/// The only files a `pre_install` step may edit.
const SPEC_EDITABLE_FILES: &[&str] = &["setup.py", "setup.cfg", "tox.ini", "pyproject.toml"];

const SPHINX_TOX_SED: (&str, &str) = ("tox.ini", "s/pytest/pytest -rA/");
const SPHINX_BASE_PINS: &[&str] = &["tox==4.16.0", "tox-current-env==0.0.11", "Jinja2==3.0.3"];
/// Sphinx 3.0–4.4: upstream's `setup.py` seds, as constraints (and Jinja2<3.0
/// instead of 3.0.3, the state the seds leave behind).
const SPHINX_LEGACY_PINS: &[&str] = &[
    "tox==4.16.0",
    "tox-current-env==0.0.11",
    "Jinja2<3.0",
    "sphinxcontrib-applehelp<=1.0.7",
    "sphinxcontrib-devhelp<=1.0.5",
    "sphinxcontrib-qthelp<=1.0.6",
    "alabaster<0.7.12",
    "markupsafe<=2.0.1",
    "sphinxcontrib-htmlhelp<=2.0.4",
    "sphinxcontrib-serializinghtml<=1.1.9",
];
const PYTEST_V44: &[&str] = &[
    "atomicwrites==1.4.1",
    "attrs==23.1.0",
    "more-itertools==10.1.0",
    "pluggy==0.13.1",
    "py==1.11.0",
    "setuptools==68.0.0",
    "six==1.16.0",
];
const PYTEST_V45: &[&str] = &[
    "atomicwrites==1.4.1",
    "attrs==23.1.0",
    "more-itertools==10.1.0",
    "pluggy==0.11.0",
    "py==1.11.0",
    "setuptools==68.0.0",
    "six==1.16.0",
    "wcwidth==0.2.6",
];
const PYTEST_V46: &[&str] = &[
    "atomicwrites==1.4.1",
    "attrs==23.1.0",
    "more-itertools==10.1.0",
    "packaging==23.1",
    "pluggy==0.13.1",
    "py==1.11.0",
    "six==1.16.0",
    "wcwidth==0.2.6",
];
const PYTEST_V50: &[&str] = &[
    "atomicwrites==1.4.1",
    "attrs==23.1.0",
    "more-itertools==10.1.0",
    "packaging==23.1",
    "pluggy==0.13.1",
    "py==1.11.0",
    "wcwidth==0.2.6",
];
const PYTEST_V53: &[&str] = &[
    "attrs==23.1.0",
    "more-itertools==10.1.0",
    "packaging==23.1",
    "pluggy==0.13.1",
    "py==1.11.0",
    "wcwidth==0.2.6",
];
const PYTEST_V54: &[&str] = &[
    "py==1.11.0",
    "packaging==23.1",
    "attrs==23.1.0",
    "more-itertools==10.1.0",
    "pluggy==0.13.1",
];
const PYTEST_V60: &[&str] = &[
    "attrs==23.1.0",
    "iniconfig==2.0.0",
    "more-itertools==10.1.0",
    "packaging==23.1",
    "pluggy==0.13.1",
    "py==1.11.0",
    "toml==0.10.2",
];
const PYTEST_V62: &[&str] = &[
    "attrs==23.1.0",
    "iniconfig==2.0.0",
    "packaging==23.1",
    "pluggy==0.13.1",
    "py==1.11.0",
    "toml==0.10.2",
];
const PYTEST_V70: &[&str] = &[
    "attrs==23.1.0",
    "iniconfig==2.0.0",
    "packaging==23.1",
    "pluggy==0.13.1",
    "py==1.11.0",
];
const PYTEST_V71: &[&str] = &[
    "attrs==23.1.0",
    "iniconfig==2.0.0",
    "packaging==23.1",
    "pluggy==0.13.1",
    "py==1.11.0",
    "tomli==2.0.1",
];
const PYTEST_V74: &[&str] = &[
    "iniconfig==2.0.0",
    "packaging==23.1",
    "pluggy==1.3.0",
    "exceptiongroup==1.1.3",
    "tomli==2.0.1",
];
const ASTROPY_PINS: &[&str] = &[
    "attrs==23.1.0",
    "exceptiongroup==1.1.3",
    "execnet==2.0.2",
    "hypothesis==6.82.6",
    "iniconfig==2.0.0",
    "numpy==1.25.2",
    "packaging==23.1",
    "pluggy==1.3.0",
    "psutil==5.9.5",
    "pyerfa==2.0.0.3",
    "pytest-arraydiff==0.5.0",
    "pytest-astropy-header==0.2.2",
    "pytest-astropy==0.10.0",
    "pytest-cov==4.1.0",
    "pytest-doctestplus==1.0.0",
    "pytest-filter-subpackage==0.1.2",
    "pytest-mock==3.11.1",
    "pytest-openfiles==0.5.0",
    "pytest-remotedata==0.4.0",
    "pytest-xdist==3.3.1",
    "pytest==7.4.0",
    "PyYAML==6.0.1",
    "setuptools==68.0.0",
    "sortedcontainers==2.4.0",
    "tomli==2.0.1",
];

const PIP_E: &str = "python -m pip install -e .";
const PIP_E_TEST: &str = "python -m pip install -e .[test]";

const fn row(
    repo: &'static str,
    versions: &'static [&'static str],
    python: &'static str,
    pins: &'static [&'static str],
    pre_install: &'static [(&'static str, &'static str)],
    install: &'static str,
    requirements: &'static [&'static str],
) -> OfficialEnvSpec {
    OfficialEnvSpec {
        repo,
        versions,
        python,
        pins,
        pre_install,
        install,
        requirements,
    }
}

/// Keyed by repo + version; see the section comment for provenance.
pub static OFFICIAL_ENV_SPECS: &[OfficialEnvSpec] = &[
    // sphinx-doc/sphinx
    row(
        "sphinx-doc/sphinx",
        &[
            "1.5", "1.6", "1.7", "1.8", "2.0", "2.1", "2.2", "2.3", "2.4",
        ],
        "3.9",
        SPHINX_BASE_PINS,
        &[SPHINX_TOX_SED],
        PIP_E_TEST,
        &[],
    ),
    row(
        "sphinx-doc/sphinx",
        &[
            "3.0", "3.1", "3.2", "3.3", "3.4", "3.5", "4.0", "4.1", "4.2", "4.3", "4.4",
        ],
        "3.9",
        SPHINX_LEGACY_PINS,
        &[SPHINX_TOX_SED],
        PIP_E_TEST,
        &[],
    ),
    row(
        "sphinx-doc/sphinx",
        &[
            "4.5", "5.0", "5.1", "5.2", "5.3", "6.0", "6.2", "7.0", "7.1", "7.2", "7.3", "7.4",
        ],
        "3.9",
        SPHINX_BASE_PINS,
        &[SPHINX_TOX_SED],
        PIP_E_TEST,
        &[],
    ),
    row(
        "sphinx-doc/sphinx",
        &["8.0", "8.1"],
        "3.10",
        SPHINX_BASE_PINS,
        &[SPHINX_TOX_SED],
        PIP_E_TEST,
        &[],
    ),
    // pytest-dev/pytest
    row(
        "pytest-dev/pytest",
        &["4.4"],
        "3.9",
        PYTEST_V44,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["4.5"],
        "3.9",
        PYTEST_V45,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["4.6"],
        "3.9",
        PYTEST_V46,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["5.0", "5.1", "5.2"],
        "3.9",
        PYTEST_V50,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["5.3"],
        "3.9",
        PYTEST_V53,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["5.4"],
        "3.9",
        PYTEST_V54,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["6.0"],
        "3.9",
        PYTEST_V60,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["6.2"],
        "3.9",
        PYTEST_V62,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["6.3"],
        "3.9",
        PYTEST_V62,
        &[("setup.cfg", "s/>=>=/>=/")],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["7.0"],
        "3.9",
        PYTEST_V70,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["7.1", "7.2"],
        "3.9",
        PYTEST_V71,
        &[],
        PIP_E,
        &[],
    ),
    row(
        "pytest-dev/pytest",
        &["7.4", "8.0", "8.1", "8.2", "8.3", "8.4"],
        "3.9",
        PYTEST_V74,
        &[],
        PIP_E,
        &[],
    ),
    // django/django (`packages: requirements.txt` is tests/requirements/py3.txt)
    row(
        "django/django",
        &["2.0", "2.1", "2.2"],
        "3.5",
        &["setuptools"],
        &[],
        "python setup.py install",
        &["tests/requirements/py3.txt"],
    ),
    row(
        "django/django",
        &["3.0", "3.1", "3.2"],
        "3.6",
        &[],
        &[],
        PIP_E,
        &["tests/requirements/py3.txt"],
    ),
    row(
        "django/django",
        &["4.0"],
        "3.8",
        &[],
        &[],
        PIP_E,
        &["tests/requirements/py3.txt"],
    ),
    row(
        "django/django",
        &["4.1", "4.2"],
        "3.9",
        &[],
        &[],
        PIP_E,
        &["tests/requirements/py3.txt"],
    ),
    row(
        "django/django",
        &["5.0", "5.1", "5.2"],
        "3.11",
        &[],
        &[],
        PIP_E,
        &["tests/requirements/py3.txt"],
    ),
    // sympy/sympy (`packages: mpmath flake8` reduces to the mpmath pin)
    row(
        "sympy/sympy",
        &[
            "0.7", "1.0", "1.1", "1.2", "1.4", "1.5", "1.6", "1.7", "1.8", "1.9", "1.10", "1.11",
            "1.12", "1.13", "1.14",
        ],
        "3.9",
        &["mpmath==1.3.0"],
        &[],
        PIP_E,
        &[],
    ),
    // astropy/astropy (4.1+ upstream seds the build requirement to
    // setuptools==68.0.0: the setuptools pin below is also the build pin)
    row(
        "astropy/astropy",
        &[
            "3.0", "3.1", "3.2", "4.1", "4.2", "4.3", "5.0", "5.1", "5.2",
        ],
        "3.9",
        ASTROPY_PINS,
        &[],
        "python -m pip install -e .[test] --verbose",
        &[],
    ),
    row(
        "astropy/astropy",
        &["5.3", "v5.3"],
        "3.10",
        ASTROPY_PINS,
        &[],
        "python -m pip install -e .[test] --verbose",
        &[],
    ),
    // pylint-dev/pylint (`packages: requirements.txt` is requirements_test.txt)
    row(
        "pylint-dev/pylint",
        &["2.8"],
        "3.9",
        &["pyenchant==3.2"],
        &[],
        PIP_E,
        &["requirements_test.txt"],
    ),
    row(
        "pylint-dev/pylint",
        &[
            "2.9", "2.10", "2.11", "2.13", "2.14", "2.15", "2.16", "2.17",
        ],
        "3.9",
        &[],
        &[],
        PIP_E,
        &["requirements_test.txt"],
    ),
    row(
        "pylint-dev/pylint",
        &["3.0", "3.1", "3.2", "3.3", "4.0"],
        "3.9",
        &["astroid==3.0.0a6", "setuptools"],
        &[],
        PIP_E,
        &["requirements_test.txt"],
    ),
    // psf/requests (upstream `pip install .` is run editable)
    row(
        "psf/requests",
        &[
            "0.7", "0.8", "0.9", "0.11", "0.13", "0.14", "1.1", "1.2", "2.0", "2.2", "2.3", "2.4",
            "2.5", "2.7", "2.8", "2.9", "2.10", "2.11", "2.12", "2.17", "2.18", "2.19", "2.22",
            "2.25", "2.26", "2.27", "2.31", "3.0",
        ],
        "3.9",
        &[],
        &[],
        "python -m pip install .",
        &["requirements-dev.txt"],
    ),
];

fn version_key(version: &str) -> &str {
    let v = version.trim();
    v.strip_prefix('v').unwrap_or(v)
}

/// The official spec for `repo` at `version`, when there is one.
pub fn official_env_spec(repo: &str, version: &str) -> Option<&'static OfficialEnvSpec> {
    let want = version_key(version);
    OFFICIAL_ENV_SPECS.iter().find(|spec| {
        spec.repo.eq_ignore_ascii_case(repo.trim())
            && spec.versions.iter().any(|v| version_key(v) == want)
    })
}

/// The marker the eval materializer writes into a task workspace.
pub const ENV_SPEC_MARKER: &str = ".permagent-env-spec.json";

/// `(repo, version)` from the workspace's marker file, when it has one.
pub fn read_env_spec_marker(dir: &Path) -> Option<(String, String)> {
    let text = fs::read_to_string(dir.join(ENV_SPEC_MARKER)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let repo = value.get("repo")?.as_str()?.trim().to_string();
    let version = value.get("version")?.as_str()?.trim().to_string();
    (!repo.is_empty() && !version.is_empty()).then_some((repo, version))
}

/// The pip arguments the spec's install command becomes: always editable
/// (so the worker's edits take effect), with the command's extras. The
/// bool says whether upstream's command was not editable.
pub fn spec_install_target(install: &str) -> (Vec<String>, bool) {
    if install.trim().is_empty() {
        return (Vec::new(), false); // An environment-only spec does not request a build.
    }
    let target = install
        .split_whitespace()
        .find(|t| *t == "." || t.starts_with(".["))
        .unwrap_or(".");
    let editable = install.split_whitespace().any(|t| t == "-e");
    (vec!["-e".to_string(), target.to_string()], !editable)
}

/// Stable release identity for tagless eval seeds and source archives. The
/// fallback is a valid PEP 440 version, not a guessed git development version.
fn scm_pretend_env(dir: &Path, marker: Option<(&str, &str)>) -> Vec<(String, String)> {
    let owned = read_env_spec_marker(dir);
    let marker = marker.or_else(|| owned.as_ref().map(|(r, v)| (r.as_str(), v.as_str())));
    let version = marker
        .map(|(_, v)| version_key(v))
        .filter(|v| {
            !v.is_empty()
                && v.split('.')
                    .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        })
        .map(|v| {
            let mut parts: Vec<_> = v.split('.').collect();
            while parts.len() < 3 {
                parts.push("0");
            }
            parts.join(".")
        })
        .unwrap_or_else(|| SYNTH_VERSION.into());
    static PACKAGE_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)(?:^name\s*=\s*|name\s*=\s*['"])([A-Za-z0-9_.-]+)"#)
            .expect("static regex")
    });
    static NORMALIZE_NAME_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[-_.]+").expect("static regex"));
    let mut names = BTreeSet::new();
    for file in ["pyproject.toml", "setup.cfg", "setup.py"] {
        if let Ok(text) = fs::read_to_string(dir.join(file)) {
            // A quoted literal or a config value, never a setup.py variable.
            if let Some(capture) = PACKAGE_NAME_RE.captures(&text) {
                names.insert(capture[1].to_string());
            }
        }
    }
    if let Some((repo, _)) = marker {
        if let Some(name) = repo.rsplit('/').next() {
            names.insert(name.to_string());
        }
    }
    let mut env = vec![("SETUPTOOLS_SCM_PRETEND_VERSION".into(), version.clone())];
    for name in names {
        let normalized = NORMALIZE_NAME_RE.replace_all(&name, "_").to_uppercase();
        env.push((
            format!("SETUPTOOLS_SCM_PRETEND_VERSION_FOR_{normalized}"),
            version.clone(),
        ));
    }
    env
}

fn parse_minor(text: &str) -> Option<MinorVersion> {
    let (major, minor) = text.trim().split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Like [`resolve_python`], but a spec's preferred `major.minor` wins when it
/// is installed and satisfies every bound; otherwise the ordinary choice,
/// with a note saying the spec's version is missing.
pub fn resolve_python_preferring(
    runner: &dyn EnvRunner,
    signals: &PythonVersionSignals,
    preferred: &str,
) -> Option<PythonChoice> {
    if let Some(want) = parse_minor(preferred) {
        if let Some((_, path, version)) = available_pythons(runner).into_iter().find(|(_, _, v)| {
            (v.0, v.1) == want && signals.constraints.iter().all(|c| satisfies(*v, c))
        }) {
            return Some(PythonChoice {
                path,
                version,
                note: None,
            });
        }
    }
    let mut choice = resolve_python(runner, signals)?;
    let missing = format!(
        "the official spec's Python {preferred} is not installed (or breaks the project's \
         bounds); using the ordinary choice"
    );
    choice.note = Some(match choice.note.take() {
        Some(note) => format!("{missing}; {note}"),
        None => missing,
    });
    Some(choice)
}

/// A step the spec may carry: a `sed -i` on one build/config file only.
/// Anything else (test files, patches, system packages) is refused.
pub fn spec_step_is_env_only(file: &str, expr: &str) -> bool {
    SPEC_EDITABLE_FILES.contains(&file)
        && !expr.contains(';')
        && !expr.contains('`')
        && !expr.contains('$')
}

const SPEC_CONSTRAINTS_FILE: &str = "spec-constraints.txt";
const PYTHON_CACHE_KEY_FILE: &str = "python-cache-key";
const CACHED_COMPAT_CONSTRAINTS_FILE: &str = "compatibility-constraints.txt";
const CACHED_COMPAT_CONSTRAINTS_LOCK: &str = "compatibility-constraints.lock";

/// The spec's pins as constraint lines: a bare package name constrains
/// nothing, so it is dropped.
fn spec_pin_lines(spec: &OfficialEnvSpec) -> Vec<String> {
    spec.pins
        .iter()
        .filter(|p| p.contains(['=', '<', '>', '!', '~']))
        .map(|p| (*p).to_string())
        .collect()
}

/// Lane E1: the build-environment constraints the legacy-backend attempts use.
const BUILD_CONSTRAINTS_FILE: &str = "build-constraints.txt";
const LEGACY_BUILD_CONSTRAINTS: &str = "setuptools<70\nwheel\n";
const LEGACY_BUILD_NOTE: &str = "installed with a legacy build backend constraint (setuptools<70)";

fn python_install_targets(meta: &PythonMeta, spec: Option<&OfficialEnvSpec>) -> Vec<Vec<String>> {
    let mut targets: Vec<Vec<String>> = Vec::new();
    if meta.installable {
        if let Some(extra) = meta.preferred_extra() {
            targets.push(vec!["-e".into(), format!(".[{extra}]")]);
        }
        targets.push(vec!["-e".to_string(), ".".to_string()]);
    } else if !meta.requirements.is_empty() {
        let mut args = Vec::new();
        for req in &meta.requirements {
            args.push("-r".to_string());
            args.push(req.clone());
        }
        targets.push(args);
    }
    if let Some(spec) = spec {
        let (target, _) = spec_install_target(spec.install);
        if target.is_empty() {
            targets.clear();
        } else if meta.installable && !targets.contains(&target) {
            targets.insert(0, target);
        }
    }
    targets
}

// No-isolation builds need the requirements normally seeded by PEP 517.
// Read literal declarations only; never infer a dependency from a repository name.
fn declared_build_requirements(dir: &Path) -> Vec<String> {
    let strings = Regex::new(r#"['"]([^'"\n]+)['"]"#).unwrap();
    let lists = Regex::new(r"(?s)\bsetup_requires\s*(?:=|\.extend\s*\()\s*\[([^]]*)\]").unwrap();
    let mut requirements = Vec::new();
    if let Ok(text) = fs::read_to_string(dir.join("pyproject.toml")) {
        let section = text
            .split("[build-system]")
            .nth(1)
            .unwrap_or("")
            .lines()
            .take_while(|line| !line.trim_start().starts_with('['))
            .collect::<Vec<_>>()
            .join("\n");
        let array = Regex::new(r"(?ms)^\s*requires\s*=\s*\[([^]]*)\]").unwrap();
        if let Some(caps) = array.captures(&section) {
            let uncommented = caps[1]
                .lines()
                .filter(|line| !line.trim_start().starts_with('#'))
                .collect::<Vec<_>>()
                .join("\n");
            requirements.extend(
                strings
                    .captures_iter(&uncommented)
                    .map(|c| c[1].to_string()),
            );
        }
    }
    if let Ok(text) = fs::read_to_string(dir.join("setup.py")) {
        for list in lists.captures_iter(&text) {
            requirements.extend(strings.captures_iter(&list[1]).map(|c| c[1].to_string()));
        }
    }
    if let Ok(text) = fs::read_to_string(dir.join("setup.cfg")) {
        let mut options = false;
        let mut reading = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                options = trimmed == "[options]";
                reading = false;
            } else if options && trimmed.starts_with("setup_requires") {
                if let Some((key, value)) = trimmed.split_once('=') {
                    reading = key.trim() == "setup_requires";
                    if reading && !value.trim().is_empty() {
                        requirements.push(value.trim().to_string());
                    }
                }
            } else if reading && line.starts_with(char::is_whitespace) {
                if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    requirements.push(trimmed.to_string());
                }
            } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
                reading = false;
            }
        }
    }
    requirements.sort();
    requirements.dedup();
    requirements
}

fn plan_python(ctx: &PlanContext<'_>, project: &DetectedProject) -> Plan {
    let mut plan = Plan::new(Ecosystem::Python, project);
    let meta = read_python_meta(&project.dir);
    // Lane E3: the workspace says which official spec its repo and version
    // map to. Without a marker (or without a spec for it) nothing changes.
    let spec = read_env_spec_marker(ctx.worktree)
        .or_else(|| read_env_spec_marker(&project.dir))
        .and_then(|(repo, version)| {
            official_env_spec(&repo, &version).map(|spec| (spec, repo, version))
        });
    let resolved = match &spec {
        Some((spec, _, _)) => {
            resolve_python_preferring(ctx.runner, &meta.version_signals, spec.python)
        }
        None => resolve_python(ctx.runner, &meta.version_signals),
    };
    let Some(interp) = resolved else {
        plan.blocked = Some("no `python3` interpreter was found on PATH".to_string());
        return plan;
    };
    plan.runtime = Some(format!(
        "Python {} ({})",
        interp.version,
        interp.path.display()
    ));
    plan.notes.extend(interp.note.clone());
    if let Some((_, repo, version)) = &spec {
        plan.notes
            .push(format!("environment from official spec {repo}@{version}"));
        plan.excludes.push(ENV_SPEC_MARKER);
    }

    let uv = ctx.runner.which("uv");
    let extra = meta.preferred_extra();
    let variant = format!(
        "{}{}",
        extra.as_deref().unwrap_or(""),
        spec.as_ref()
            .map(|(spec, repo, version)| format!("|spec:{repo}@{version}:{}", spec.pins.join(",")))
            .unwrap_or_default()
    );
    let key = cache_key(
        Ecosystem::Python,
        &interp.version.to_string(),
        &variant,
        &project.dir,
        PYTHON_KEY_FILES,
    );
    let entry = ctx.layout.cache_entry(Ecosystem::Python, &key);
    let marker = entry.join("ready.json");
    // Reuse is real only through uv's cache; pip reinstalls from its wheel cache.
    plan.cache_hit = uv.is_some() && marker.is_file();
    plan.cache_key = Some(key.clone());
    plan.marker = Some(marker);
    // Collection-time compatibility repair happens after bootstrap. Give it
    // only this already-derived cache identity, never a path supplied by a
    // worker, so a successful known-signature pin can be reused by the next
    // same-environment attempt without sharing the mutable venv itself.
    let _ = fs::write(
        ctx.layout.run_dir(ctx.run_id).join(PYTHON_CACHE_KEY_FILE),
        &key,
    );

    let venv = ctx.layout.venv_dir(ctx.run_id);
    let vpy = venv
        .join("bin")
        .join("python")
        .to_string_lossy()
        .into_owned();
    let venv_s = venv.to_string_lossy().into_owned();
    let interp_s = interp.path.to_string_lossy().into_owned();
    let mut env = hardening_env(ctx.layout);
    env.push(("UV_PYTHON_DOWNLOADS".into(), "never".into()));
    if meta.uses_scm {
        let scm = scm_pretend_env(
            &project.dir,
            spec.as_ref()
                .map(|(_, repo, version)| (repo.as_str(), version.as_str())),
        );
        plan.notes.push(format!(
            "SCM release identity: {}",
            scm.iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
        env.extend(scm);
    }
    if meta.setup_requires {
        // setup_requires invokes `python -m pip`; isolated PEP 517 build
        // environments do not necessarily include pip, even with uv --seed.
        env.push(("PERMAGENT_SETUP_REQUIRES".into(), "1".into()));
        plan.notes
            .push("legacy setup_requires builds use the seeded venv (no build isolation)".into());
    }
    let dir = project.dir.as_path();
    plan.fresh_dirs.push(venv.clone());
    plan.environment_path = Some(venv.clone());

    // Step 0: the venv. `--seed` so the worker's own `pip install` works.
    let mut venv_attempts = Vec::new();
    if let Some(uv) = &uv {
        let uv = uv.to_string_lossy().into_owned();
        venv_attempts.push(Cmd::new(
            vec![
                uv,
                "venv".into(),
                "--seed".into(),
                "--python".into(),
                interp_s.clone(),
                venv_s.clone(),
            ],
            dir,
            &env,
        ));
    }
    venv_attempts.push(Cmd::new(
        vec![interp_s.clone(), "-m".into(), "venv".into(), venv_s.clone()],
        dir,
        &env,
    ));
    plan.steps.push(Step {
        label: "create the virtualenv".into(),
        attempts: venv_attempts,
        required: true,
        skip_if: None,
    });
    plan.activation_after = Some(0);

    let targets = python_install_targets(&meta, spec.as_ref().map(|(spec, _, _)| *spec));
    // Lane E3: the spec's install target leads; its pins are written to a
    // constraints file. Successful host-recognized compatibility repairs for
    // this exact runtime/manifest/spec cache key join them; a worker's own pip
    // commands are never consulted.
    let mut spec_constraints: Option<String> = None;
    let mut spec_requirements: Vec<String> = Vec::new();
    let mut install_constraint_pins = spec
        .as_ref()
        .map(|(spec, _, _)| spec_pin_lines(spec))
        .unwrap_or_default();
    let cached_compatibility = cached_compatibility_pins(&entry);
    for pin in &cached_compatibility {
        if !install_constraint_pins.contains(pin) {
            install_constraint_pins.push(pin.clone());
        }
    }
    if !cached_compatibility.is_empty() {
        plan.notes.push(format!(
            "reused host-recognized compatibility constraints: {}",
            cached_compatibility.join(", ")
        ));
    }
    if let Some((spec, _, _)) = &spec {
        let (target, non_editable) = spec_install_target(spec.install);
        if target.is_empty() {
            plan.notes
                .push("official environment-only spec: project installation omitted".into());
        }
        if non_editable {
            plan.notes.push(format!(
                "the official spec installs with `{}`; the project is installed editable instead                  so your edits take effect",
                spec.install
            ));
        }
        spec_requirements = spec
            .requirements
            .iter()
            .filter(|r| project.dir.join(r).is_file())
            .map(|r| (*r).to_string())
            .collect();
    }
    if !install_constraint_pins.is_empty() {
        let file = ctx.layout.run_dir(ctx.run_id).join(SPEC_CONSTRAINTS_FILE);
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let header = spec.as_ref().map_or_else(
            || "# host-recognized compatibility constraints\n".to_string(),
            |(_, repo, version)| format!("# official spec {repo}@{version} and host-recognized compatibility constraints\n"),
        );
        if let Err(error) = fs::write(
            &file,
            format!("{header}{}\n", install_constraint_pins.join("\n")),
        ) {
            plan.blocked = Some(format!("cannot write environment constraints: {error}"));
            return plan;
        }
        spec_constraints = Some(file.to_string_lossy().into_owned());
    }
    let uv_install = |target: &Vec<String>, offline: bool| -> Option<Cmd> {
        let uv = uv.as_ref()?.to_string_lossy().into_owned();
        let mut argv = vec![
            uv,
            "pip".into(),
            "install".into(),
            "--python".into(),
            vpy.clone(),
        ];
        if offline {
            argv.push("--offline".into());
        }
        if let Some(file) = &spec_constraints {
            argv.extend([
                "-c".into(),
                file.clone(),
                "--build-constraint".into(),
                file.clone(),
            ]);
        }
        if meta.setup_requires && target.iter().any(|arg| arg == "-e") {
            argv.push("--no-build-isolation".into());
        }
        argv.extend(target.iter().cloned());
        let mut cmd = Cmd::new(argv, dir, &env);
        // Nested setup_requires pip subprocesses must inherit the same pins.
        if let Some(file) = &spec_constraints {
            cmd.env.push(("PIP_CONSTRAINT".into(), file.clone()));
        }
        Some(cmd)
    };
    let pip_install = |target: &Vec<String>| -> Cmd {
        let mut argv = vec![vpy.clone(), "-m".into(), "pip".into(), "install".into()];
        if meta.setup_requires && target.iter().any(|arg| arg == "-e") {
            argv.push("--no-build-isolation".into());
        }
        argv.extend(target.iter().cloned());
        let mut cmd = Cmd::new(argv, dir, &env);
        if let Some(file) = &spec_constraints {
            cmd.env.push(("PIP_CONSTRAINT".into(), file.clone()));
        }
        cmd
    };
    // Astra review 2026-10-07: constraints restrict resolution; they do not
    // install the official test dependencies that no project extra requests.
    if let Some((spec, _, _)) = &spec {
        let target: Vec<String> = spec.pins.iter().map(|p| (*p).to_string()).collect();
        if !target.is_empty() {
            let mut attempts: Vec<Cmd> = uv_install(&target, false).into_iter().collect();
            attempts.push(pip_install(&target));
            plan.steps.push(Step {
                label: "install the official environment dependencies".into(),
                attempts,
                required: true,
                skip_if: None,
            });
        }
    }
    if meta.setup_requires && !targets.is_empty() {
        let mut target = vec!["pip".into(), "setuptools<70".into(), "wheel".into()];
        target.extend(declared_build_requirements(dir));
        let mut attempts: Vec<Cmd> = uv_install(&target, false).into_iter().collect();
        attempts.push(pip_install(&target));
        plan.steps.push(Step {
            label: "seed pip and build tools for setup_requires".into(),
            attempts,
            required: true,
            skip_if: None,
        });
    }
    // Spec pre_install steps (sed on build files), with the files backed up
    // first and put back after the install, so the worker's diff never
    // carries them.
    let mut restore_steps: Vec<Step> = Vec::new();
    if let Some((spec, _, _)) = spec.as_ref().filter(|_| !targets.is_empty()) {
        let backup_dir = ctx.layout.run_dir(ctx.run_id).join("spec-backup");
        let _ = fs::create_dir_all(&backup_dir);
        let mut backed_up: Vec<&str> = Vec::new();
        for (file, expr) in spec.pre_install {
            if !spec_step_is_env_only(file, expr) || !project.dir.join(file).is_file() {
                continue;
            }
            let backup = backup_dir.join(file).to_string_lossy().into_owned();
            if !backed_up.contains(file) {
                backed_up.push(*file);
                plan.steps.push(Step {
                    label: format!("back up {file} before the official spec's edit"),
                    attempts: vec![Cmd::new(
                        vec!["cp".into(), "-p".into(), (*file).into(), backup.clone()],
                        dir,
                        &env,
                    )],
                    required: false,
                    skip_if: None,
                });
                restore_steps.push(Step {
                    label: format!("restore {file} after the install"),
                    attempts: vec![Cmd::new(
                        vec!["cp".into(), "-p".into(), backup, (*file).into()],
                        dir,
                        &env,
                    )],
                    required: false,
                    skip_if: None,
                });
            }
            let mut argv = vec!["sed".to_string(), "-i".to_string()];
            if cfg!(target_os = "macos") {
                argv.push(String::new());
            }
            argv.push((*expr).to_string());
            argv.push((*file).to_string());
            plan.steps.push(Step {
                label: format!("apply the official spec's edit to {file}"),
                attempts: vec![Cmd::new(argv, dir, &env)],
                required: false,
                skip_if: None,
            });
        }
    }
    if !targets.is_empty() {
        let mut attempts = Vec::new();
        // Astra review 2026-10-07: every installer above carries the spec's
        // constraints, including offline and pip fallbacks.
        if plan.cache_hit {
            attempts.extend(targets.iter().filter_map(|t| uv_install(t, true)));
        }
        attempts.extend(targets.iter().filter_map(|t| uv_install(t, false)));
        // pip last: covers an interpreter uv's probe rejects.
        attempts.extend(targets.iter().map(&pip_install));
        // Lane E1 (benchmark b11, both astropy tasks): an old checkout's build
        // imports APIs the newest setuptools removed (`setuptools.dep_util`),
        // and the isolated build environment resolves the newest one. As a
        // last resort, once every ordinary attempt has failed, retry with the
        // build backend held below 70. Attempts stop at the first success, so a
        // project whose ordinary install works never reaches these. The file is
        // written at plan time, beside (not inside) the venv, which a run
        // clears; a failed write only makes these attempts fail like the rest.
        if meta.installable && spec_constraints.is_none() {
            let constraints = ctx.layout.run_dir(ctx.run_id).join(BUILD_CONSTRAINTS_FILE);
            if let Some(parent) = constraints.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&constraints, LEGACY_BUILD_CONSTRAINTS);
            let constraints_s = constraints.to_string_lossy().into_owned();
            let legacy_target = vec!["-e".to_string(), ".".to_string()];
            let mut legacy = Vec::new();
            if let Some(mut cmd) = uv_install(&legacy_target, false) {
                // After `pip install`'s `install` and before the target.
                let at = cmd.argv.len() - legacy_target.len();
                cmd.argv.splice(
                    at..at,
                    ["--build-constraint".to_string(), constraints_s.clone()],
                );
                legacy.push(cmd);
            }
            let mut cmd = pip_install(&legacy_target);
            cmd.env.push(("PIP_CONSTRAINT".into(), constraints_s));
            legacy.push(cmd);
            for cmd in legacy {
                plan.attempt_notes
                    .push((cmd.display(), LEGACY_BUILD_NOTE.to_string()));
                attempts.push(cmd);
            }
        }
        plan.legacy = Some(LegacyRepair {
            dir: project.dir.clone(),
            rel: project.rel.clone(),
            vpy: vpy.clone(),
            uv: uv.as_ref().map(|u| u.to_string_lossy().into_owned()),
            env: env.clone(),
            install_step: plan.steps.len(),
            targets: targets.clone(),
            import_name: python_import_name(&project.dir),
            version_files: scm_version_files(&project.dir),
            constraints: ctx.layout.run_dir(ctx.run_id).join(LEGACY_COMPAT_FILE),
            // Any later signature repair must retain both official pins and
            // compatibility pins learned for this exact cache identity.
            spec_pins: install_constraint_pins.clone(),
        });
        plan.install_summary = format!(
            "{} install {}",
            if uv.is_some() { "uv pip" } else { "pip" },
            targets[0].join(" ")
        );
        plan.steps.push(Step {
            label: "install the project and its dependencies".into(),
            attempts,
            required: true,
            skip_if: None,
        });
        plan.steps.append(&mut restore_steps);
    } else {
        plan.install_summary = "environment dependencies only; no project install requested".into();
    }

    if !spec_requirements.is_empty() {
        let target = spec_requirements
            .iter()
            .flat_map(|req| ["-r".to_string(), req.clone()])
            .collect();
        let mut attempts: Vec<Cmd> = uv_install(&target, false).into_iter().collect();
        attempts.push(pip_install(&target));
        plan.steps.push(Step {
            label: format!("install {} (official spec)", spec_requirements.join(", ")),
            attempts,
            required: true,
            skip_if: None,
        });
    }
    // A bare-project fallback must not silently drop metadata or spec extras.
    // Environment-only specs deliberately do not install the project.
    if meta.installable && !targets.is_empty() {
        let mut test_targets = Vec::new();
        if let Some(extra) = &extra {
            test_targets.push(format!(".[{extra}]"));
        }
        if let Some((spec, _, _)) = &spec {
            for target in spec_install_target(spec.install).0 {
                if target.starts_with(".[") && !test_targets.contains(&target) {
                    test_targets.push(target);
                }
            }
        }
        for test_target in test_targets {
            let extra = test_target.trim_start_matches(".[").trim_end_matches(']');
            let target = vec!["-e".into(), test_target.clone()];
            let mut attempts: Vec<Cmd> = uv_install(&target, false).into_iter().collect();
            attempts.push(pip_install(&target));
            plan.steps.push(Step {
                label: format!("install declared test extra {extra}"),
                attempts,
                required: true,
                skip_if: None,
            });
        }
    }

    // Test requirement files can supplement extras and environment-only specs.
    if !meta.test_requirements.is_empty() {
        let mut target = Vec::new();
        for req in &meta.test_requirements {
            target.push("-r".to_string());
            target.push(req.clone());
        }
        let mut attempts = Vec::new();
        if plan.cache_hit {
            attempts.extend(uv_install(&target, true));
        }
        attempts.extend(uv_install(&target, false));
        attempts.push(pip_install(&target));
        plan.steps.push(Step {
            label: format!("install {}", meta.test_requirements.join(", ")),
            attempts,
            required: true,
            skip_if: None,
        });
    }

    // The test runner the project uses.
    if meta.uses_pytest
        || (!dir.join("tests/runtests.py").is_file() && dir.join("setup.py").is_file())
    {
        let target = vec!["pytest".to_string()];
        let mut attempts = Vec::new();
        if plan.cache_hit {
            attempts.extend(uv_install(&target, true));
        }
        attempts.extend(uv_install(&target, false));
        attempts.push(pip_install(&target));
        plan.steps.push(Step {
            label: "make sure pytest is installed".into(),
            attempts,
            required: true,
            skip_if: Some(vec![vpy.clone(), "-c".into(), "import pytest".into()]),
        });
        plan.test_command = Some(match &meta.tests_dir {
            Some(tests) => format!("python -m pytest -q {tests}"),
            None => "python -m pytest -q".to_string(),
        });
    } else if let Some(tests) = &meta.tests_dir {
        plan.test_command = Some(format!("python -m unittest discover -s {tests}"));
    }
    // Astra review 2026-10-07: importing the top-level project misses imports
    // in conftest/plugins. Probe the installed test environment too. The probe
    // succeeds only if pkg_resources exists or no Python source imports it.
    let target = vec!["setuptools<81".to_string()];
    let mut attempts = Vec::new();
    attempts.extend(uv_install(&target, false));
    attempts.push(pip_install(&target));
    plan.steps.push(Step {
        label: "provide pkg_resources for legacy test dependencies".into(),
        attempts,
        required: true,
        skip_if: Some(vec![
            vpy.clone(),
            "-c".into(),
            PKG_RESOURCES_PROBE.into(),
            dir.display().to_string(),
        ]),
    });
    plan.steps.push(Step {
        label: "check legacy test dependency imports".into(),
        attempts: vec![Cmd::new(
            vec![
                vpy.clone(),
                "-c".into(),
                PKG_RESOURCES_PROBE.into(),
                dir.display().to_string(),
            ],
            dir,
            &env,
        )],
        required: true,
        skip_if: None,
    });
    if meta.uses_tox {
        plan.notes.push(
            "tox.ini is present, but tox builds its own environments and needs the network; \
             run the test runner directly in this virtualenv instead"
                .into(),
        );
    }
    if project.rel != "." {
        plan.test_command = plan
            .test_command
            .take()
            .map(|test| format!("cd {} && {test}", project.rel));
    }

    plan.activation = Activation {
        path_prepend: vec![venv.join("bin").to_string_lossy().into_owned()],
        env: vec![("VIRTUAL_ENV".into(), venv_s)],
    };
    plan.activation.env.extend(
        env.iter()
            .filter(|(key, _)| key.starts_with("SETUPTOOLS_SCM_PRETEND_VERSION"))
            .cloned(),
    );
    plan.excludes
        .extend(["*.egg-info/", ".eggs/", "pip-wheel-metadata/"]);
    plan
}

// ── Legacy-compatibility attempt (Lane E2) ───────────────────────────────
//
// Benchmark b28 (sphinx-8056): old checkouts break on today's build tooling.
// The bootstrapped venvs resolve setuptools 82 (no `pkg_resources`), Jinja2 3.1
// (no `jinja2.Markup`, `contextfunction`), MarkupSafe 2.1 (no `soft_unicode`)
// and a new docutils, and pytest's own repository has no
// `_pytest/_version.py` without a setuptools_scm build, so `import pytest`
// fails in its worktree. That worker spent 14 of its first 25 turns writing
// shims for them. When the install or the first import of the project fails
// with one of these signatures, the host pins ONLY the packages the signature
// names (a small explicit matrix) and tells the worker, instead of leaving it
// to the worker.

// Astra review 2026-10-07: inspect source and installed dependencies without
// importing arbitrary modules. Ignore caches and nested environments.
const PKG_RESOURCES_PROBE: &str = r#"import importlib.util, os, pathlib, re, sys, sysconfig
if importlib.util.find_spec('pkg_resources') is not None:
    import pkg_resources
    sys.exit(0)
pattern = re.compile(r'(?m)^\s*(?:from\s+pkg_resources\b|import\s+[^#\n]*\bpkg_resources\b)')
roots = [pathlib.Path(sys.argv[1]), pathlib.Path(sysconfig.get_paths()['purelib'])]
for root in roots:
    for directory, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if d not in {'.git', '.venv', 'venv', 'node_modules', '__pycache__'}]
        for name in files:
            if name.endswith('.py'):
                try:
                    if pattern.search((pathlib.Path(directory) / name).read_text(errors='replace')):
                        sys.exit(1)
                except OSError:
                    pass
"#;

const LEGACY_COMPAT_FILE: &str = "legacy-constraints.txt";
/// Pins, in the order they are applied and reported.
const LEGACY_PINS: [&str; 4] = [
    "setuptools<81",
    "jinja2<3.1",
    "markupsafe<2.1",
    "docutils<0.18",
];
/// A pin can reveal the next failure (setuptools first, then Jinja2); a few
/// passes are enough for the matrix and bound the time spent.
const LEGACY_MAX_PASSES: usize = 4;
const SYNTH_VERSION: &str = "1.0.0";

static PKG_RESOURCES_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"No module named ['"]pkg_resources['"]"#).unwrap());
static JINJA_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"cannot import name ['"](?:Markup|contextfunction)['"] from ['"]jinja2['"]"#)
        .unwrap()
});
static SOFT_UNICODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"cannot import name ['"]soft_unicode['"]"#).unwrap());
// `docutils.utils.roman` is gone from new docutils; 11 of 12 sphinx cards in
// b28 hit it, and it is fixed by the same pin.
static DOCUTILS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"AttributeError: module ['"]docutils['"] has no attribute ['"](?:nodes|frontend)['"]|No module named ['"]docutils\.utils\.roman['"]"#,
    )
    .unwrap()
});
static VERSION_ERR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:ImportError|ModuleNotFoundError)[^\n]*_version\b").unwrap());
static VERSION_MODULE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"['"]([A-Za-z0-9_.]+)\._version['"]"#).unwrap());
static SCM_WRITE_TO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"['"]?(?:write_to|version_file)['"]?\s*[:=]\s*['"]([^'"]+\.py)['"]"#).unwrap()
});
static PROJECT_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)(?:^|[\s,(])name\s*=\s*['"]?([A-Za-z0-9_.\-]+)"#).unwrap());

/// What a failed command's output asks for.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LegacyFindings {
    pub pins: Vec<&'static str>,
    /// A setuptools_scm `_version` module is missing.
    pub version: bool,
    /// The dotted package the missing `_version` belongs to, when named.
    pub version_module: Option<String>,
}

impl LegacyFindings {
    pub fn is_empty(&self) -> bool {
        self.pins.is_empty() && !self.version
    }
}

/// The pins and the `_version.py` synthesis the signatures in `output` imply.
pub fn legacy_findings(output: &str) -> LegacyFindings {
    let mut found = LegacyFindings::default();
    let table: [(&LazyLock<Regex>, &'static str); 4] = [
        (&PKG_RESOURCES_RE, LEGACY_PINS[0]),
        (&JINJA_RE, LEGACY_PINS[1]),
        (&SOFT_UNICODE_RE, LEGACY_PINS[2]),
        (&DOCUTILS_RE, LEGACY_PINS[3]),
    ];
    for (re, pin) in table {
        if re.is_match(output) {
            found.pins.push(pin);
        }
    }
    if let Some(line) = VERSION_ERR_RE.find(output) {
        found.version = true;
        // The signature match stops at `_version`, before the closing quote:
        // read the module from the whole output.
        let _ = line;
        found.version_module = VERSION_MODULE_RE.captures(output).map(|c| c[1].to_string());
    }
    found
}

/// Whether `output` shows one of the legacy-environment errors (Lane E2b:
/// a worker turn spent on one is an environment-repair turn).
pub fn has_legacy_env_signature(output: &str) -> bool {
    !legacy_findings(output).is_empty()
}

/// What the legacy-compatibility attempt needs, kept on the Python plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRepair {
    pub dir: PathBuf,
    pub rel: String,
    pub vpy: String,
    pub uv: Option<String>,
    pub env: Vec<(String, String)>,
    /// Index of the "install the project" step.
    pub install_step: usize,
    /// The ordinary install targets (`-e .[test]`, `-e .`, `-r …`).
    pub targets: Vec<Vec<String>>,
    /// The top-level package to import as the first probe, when the checkout
    /// has one the metadata names.
    pub import_name: Option<String>,
    /// `write_to` / `version_file` paths setuptools_scm is configured with.
    pub version_files: Vec<String>,
    pub constraints: PathBuf,
    /// Lane E3: the official spec's pins, written first in the constraints file.
    pub spec_pins: Vec<String>,
}

/// The importable package the metadata names, only when its directory is in
/// the checkout (a guess that cannot import is no probe).
fn python_import_name(dir: &Path) -> Option<String> {
    for file in ["setup.cfg", "pyproject.toml", "setup.py"] {
        let Ok(text) = fs::read_to_string(dir.join(file)) else {
            continue;
        };
        let Some(captures) = PROJECT_NAME_RE.captures(&text) else {
            continue;
        };
        let name = captures[1].to_lowercase().replace(['-', '.'], "_");
        let present = [dir.join(&name), dir.join("src").join(&name)]
            .iter()
            .any(|p| p.is_dir())
            || dir.join(format!("{name}.py")).is_file()
            || dir.join("src").join(format!("{name}.py")).is_file();
        if present {
            return Some(name);
        }
    }
    None
}

/// Paths setuptools_scm is configured to write, read from the metadata files.
fn scm_version_files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for file in ["setup.py", "setup.cfg", "pyproject.toml"] {
        let Ok(text) = fs::read_to_string(dir.join(file)) else {
            continue;
        };
        for captures in SCM_WRITE_TO_RE.captures_iter(&text) {
            let path = captures[1].to_string();
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

/// Write a minimal `_version.py` where the checkout expects one and none
/// exists. Returns the path written, relative to the project.
fn write_version_file(legacy: &LegacyRepair, module: Option<&str>) -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(module) = module {
        let module_path = module.replace('.', "/");
        candidates.push(format!("{module_path}/_version.py"));
        candidates.push(format!("src/{module_path}/_version.py"));
    }
    candidates.extend(legacy.version_files.iter().cloned());
    if candidates.iter().any(|c| legacy.dir.join(c).is_file()) {
        return None;
    }
    let rel = candidates
        .into_iter()
        .find(|c| legacy.dir.join(c).parent().is_some_and(Path::is_dir))?;
    let scm = scm_pretend_env(&legacy.dir, None);
    let version = legacy
        .env
        .iter()
        .chain(scm.iter())
        .find(|(key, _)| key == "SETUPTOOLS_SCM_PRETEND_VERSION")
        .map(|(_, value)| value.as_str())
        .unwrap_or(SYNTH_VERSION);
    let tuple = version.split('.').collect::<Vec<_>>().join(", ");
    let text = format!(
        "# Written by the permagent environment bootstrap: this checkout builds this file\n\
         # with setuptools_scm, and the worktree has no build.\n\
         version = \"{version}\"\n__version__ = version\n\
         version_tuple = ({tuple})\n"
    );
    fs::write(legacy.dir.join(&rel), text).ok()?;
    // The file is generated, never part of the change: keep it out of git.
    let repo_rel = if legacy.rel == "." {
        rel.clone()
    } else {
        format!("{}/{rel}", legacy.rel)
    };
    let pattern = format!("/{repo_rel}");
    let _ = install_env_excludes(&legacy.dir, &[pattern.as_str()]);
    Some(rel)
}

fn log_since(log: &Path, start: u64) -> String {
    let bytes = fs::read(log).unwrap_or_default();
    let start = usize::try_from(start)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// Run `cmd`, logged; whether it succeeded and what it printed.
fn run_logged(runner: &dyn EnvRunner, cmd: &Cmd, log: &Path, deadline: Instant) -> (bool, String) {
    append_log(
        log,
        &format!("\n$ {} (in {})\n", cmd.display(), cmd.cwd.to_string_lossy()),
    );
    let start = fs::metadata(log).map_or(0, |m| m.len());
    let result = runner.run(cmd, log, deadline);
    (matches!(result, CmdResult::Ok), log_since(log, start))
}

/// The installs that put `pins` in place: the whole project again
/// (`full`: the first install failed) or the pins alone.
fn legacy_attempts(legacy: &LegacyRepair, pins: &[&str], full: bool) -> Vec<Cmd> {
    let file = legacy.constraints.to_string_lossy().into_owned();
    let pins: Vec<String> = pins.iter().map(|p| (*p).to_string()).collect();
    let constrained = !pins.is_empty() || !legacy.spec_pins.is_empty();
    let targets: Vec<Vec<String>> = if full {
        legacy.targets.clone()
    } else {
        vec![Vec::new()]
    };
    let mut out = Vec::new();
    if let Some(uv) = &legacy.uv {
        for target in &targets {
            let mut argv = vec![
                uv.clone(),
                "pip".into(),
                "install".into(),
                "--python".into(),
                legacy.vpy.clone(),
            ];
            if constrained {
                argv.extend(["-c".into(), file.clone()]);
            }
            if full && constrained {
                argv.extend(["--build-constraint".into(), file.clone()]);
            }
            if full
                && legacy
                    .env
                    .iter()
                    .any(|(k, _)| k == "PERMAGENT_SETUP_REQUIRES")
            {
                argv.push("--no-build-isolation".into());
            }
            argv.extend(target.iter().cloned());
            argv.extend(pins.iter().cloned());
            let mut cmd = Cmd::new(argv, &legacy.dir, &legacy.env);
            if constrained {
                cmd.env.retain(|(key, _)| key != "PIP_CONSTRAINT");
                cmd.env.push(("PIP_CONSTRAINT".into(), file.clone()));
            }
            out.push(cmd);
        }
    }
    for target in &targets {
        let mut argv = vec![
            legacy.vpy.clone(),
            "-m".into(),
            "pip".into(),
            "install".into(),
        ];
        if full
            && legacy
                .env
                .iter()
                .any(|(k, _)| k == "PERMAGENT_SETUP_REQUIRES")
        {
            argv.push("--no-build-isolation".into());
        }
        argv.extend(target.iter().cloned());
        argv.extend(pins.iter().cloned());
        let mut cmd = Cmd::new(argv, &legacy.dir, &legacy.env);
        if constrained {
            cmd.env.push(("PIP_CONSTRAINT".into(), file.clone()));
        }
        out.push(cmd);
    }
    out
}

// Astra review 2026-10-07: a successful project repair must also constrain
// subsequent test-dependency installs. Build-only pins stay build-only for uv;
// signature pins include the official spec and constrain runtime packages too.
#[derive(Clone)]
enum PythonInstallConstraints {
    Build(String),
    Legacy(String),
}

impl PythonInstallConstraints {
    fn apply(&self, cmd: &Cmd) -> Cmd {
        let mut cmd = cmd.clone();
        let uv = cmd.argv.get(1).is_some_and(|arg| arg == "pip")
            && cmd.argv.get(2).is_some_and(|arg| arg == "install");
        let pip = cmd.argv.get(1).is_some_and(|arg| arg == "-m")
            && cmd.argv.get(2).is_some_and(|arg| arg == "pip")
            && cmd.argv.get(3).is_some_and(|arg| arg == "install");
        let (Self::Build(file) | Self::Legacy(file)) = self;
        if uv {
            let mut flags = vec!["--build-constraint".into(), file.clone()];
            if matches!(self, Self::Legacy(_)) {
                flags.extend(["-c".into(), file.clone()]);
            }
            cmd.argv.splice(3..3, flags);
            if matches!(self, Self::Legacy(_)) {
                cmd.env.retain(|(key, _)| key != "PIP_CONSTRAINT");
                cmd.env.push(("PIP_CONSTRAINT".into(), file.clone()));
            }
        } else if pip {
            // E1 is only offered without official constraints; E2's file
            // already contains the official pins followed by signature pins.
            // Use argv for runtime constraints so paths with spaces stay whole.
            if matches!(self, Self::Legacy(_)) {
                cmd.argv.splice(4..4, ["-c".into(), file.clone()]);
            }
            cmd.env.retain(|(key, _)| key != "PIP_CONSTRAINT");
            cmd.env.push(("PIP_CONSTRAINT".into(), file.clone()));
        }
        cmd
    }
}

struct LegacyRepairOutcome {
    installed: bool,
    followup_constraints: Option<PythonInstallConstraints>,
}

/// Lane E2a. `seed` is the output of the command that failed; `installed`
/// says whether the project is already installed (the failure was an
/// import, not the install). Returns whether the project ended installed and
/// which successfully applied pins subsequent dependency installs must keep.
/// Single pass per new signature, at most [`LEGACY_MAX_PASSES`]; the notes
/// the worker sees go to `report`.
fn legacy_repair(
    legacy: &LegacyRepair,
    runner: &dyn EnvRunner,
    log: &Path,
    deadline: Instant,
    seed: String,
    mut installed: bool,
    report: &mut ProjectReport,
) -> LegacyRepairOutcome {
    let mut pins: Vec<&'static str> = Vec::new();
    let mut pins_in_place = false;
    let mut pin_install_failed = false;
    let mut wrote: Option<String> = None;
    let mut text = seed;
    for _ in 0..LEGACY_MAX_PASSES {
        if Instant::now() >= deadline {
            break;
        }
        let found = legacy_findings(&text);
        let new_pins: Vec<&'static str> = found
            .pins
            .iter()
            .copied()
            .filter(|p| !pins.contains(p))
            .collect();
        let mut wrote_now = false;
        if found.version && wrote.is_none() {
            wrote = write_version_file(legacy, found.version_module.as_deref());
            wrote_now = wrote.is_some();
        }
        if new_pins.is_empty() && !wrote_now {
            break;
        }
        pins.extend(new_pins.iter().copied());
        pins.sort_by_key(|p| LEGACY_PINS.iter().position(|q| q == p));
        append_log(
            log,
            &format!(
                "[permagent] legacy-environment signature in the output; {}{}\n",
                if pins.is_empty() {
                    String::new()
                } else {
                    format!("pinning {}", pins.join(", "))
                },
                wrote.as_deref().map_or(String::new(), |w| format!(
                    "{}wrote {w}",
                    if pins.is_empty() { "" } else { "; " }
                ))
            ),
        );
        let full = !installed;
        if full || !new_pins.is_empty() {
            if !pins.is_empty() || !legacy.spec_pins.is_empty() {
                if let Some(parent) = legacy.constraints.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let mut lines = legacy.spec_pins.clone();
                lines.extend(pins.iter().map(|p| (*p).to_string()));
                let _ = fs::write(&legacy.constraints, format!("{}\n", lines.join("\n")));
            }
            let mut ok = false;
            for cmd in legacy_attempts(legacy, &pins, full) {
                if let Some(denial) =
                    crate::security::write_jail::host_install_violation(&cmd.display())
                {
                    append_log(
                        log,
                        &format!(
                            "[permagent] `{}` breaks the host-install policy ({}); skipped\n",
                            cmd.display(),
                            denial.rule_id
                        ),
                    );
                    continue;
                }
                report.commands_run.push(cmd.display());
                if run_logged(runner, &cmd, log, deadline).0 {
                    ok = true;
                    break;
                }
            }
            if !ok {
                pin_install_failed = !pins.is_empty();
                break;
            }
            installed = true;
            pins_in_place = !pins.is_empty();
        }
        let Some(name) = &legacy.import_name else {
            break;
        };
        let probe = Cmd::new(
            vec![legacy.vpy.clone(), "-c".into(), format!("import {name}")],
            &legacy.dir,
            &legacy.env,
        );
        let (ok, out) = run_logged(runner, &probe, log, deadline);
        if ok {
            break;
        }
        text = out;
    }
    if pins_in_place {
        report.notes.push(format!(
            "the environment has been pinned to {}; do not write compatibility shims",
            pins.join(", ")
        ));
    } else if pin_install_failed {
        report.notes.push(format!(
            "a legacy-compatibility install pinning {} was tried and did not succeed (see the \
             bootstrap log); the old environment errors may remain",
            pins.join(", ")
        ));
    }
    if let Some(path) = wrote {
        report.notes.push(format!(
            "the checkout reads `{path}` from setuptools_scm and it was missing, so the host \
             wrote one using the bootstrap release identity; do not write your own, and do not commit it"
        ));
    }
    LegacyRepairOutcome {
        installed,
        followup_constraints: (pins_in_place && !pin_install_failed).then(|| {
            PythonInstallConstraints::Legacy(legacy.constraints.to_string_lossy().into_owned())
        }),
    }
}

fn cached_compatibility_pins(cache_entry: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(cache_entry.join(CACHED_COMPAT_CONSTRAINTS_FILE)) else {
        return Vec::new();
    };
    LEGACY_PINS
        .iter()
        .filter(|known| text.lines().any(|line| line.trim() == **known))
        .map(|pin| (*pin).to_string())
        .collect()
}

fn python_cache_entry_for_run(run_dir: &Path) -> Option<PathBuf> {
    let key = fs::read_to_string(run_dir.join(PYTHON_CACHE_KEY_FILE)).ok()?;
    let key = key.trim();
    if key.len() != 16 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let root = run_dir.parent()?.parent()?;
    let entry = root.join("cache").join(format!("python-{key}"));
    let marker = fs::read_to_string(entry.join("ready.json")).ok()?;
    let recorded = serde_json::from_str::<serde_json::Value>(&marker)
        .ok()?
        .get("cache_key")?
        .as_str()?
        .to_string();
    (recorded == key).then_some(entry)
}

/// Persist only pins from the fixed host signature matrix, and only after the
/// host repair actually succeeded. The per-attempt venv remains isolated; the
/// cache carries only deterministic resolution input for the same cache key.
fn persist_successful_collection_repair(run_dir: &Path, pins: &[&str], succeeded: bool) -> bool {
    if !succeeded {
        return false;
    }
    let allowed: Vec<&'static str> = LEGACY_PINS
        .iter()
        .copied()
        .filter(|known| pins.contains(known))
        .collect();
    if allowed.is_empty() {
        return false;
    }
    let Some(entry) = python_cache_entry_for_run(run_dir) else {
        return false;
    };
    let Ok(lock) = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(entry.join(CACHED_COMPAT_CONSTRAINTS_LOCK))
    else {
        return false;
    };
    if lock.lock_exclusive().is_err() {
        return false;
    }
    let mut merged = cached_compatibility_pins(&entry);
    for pin in allowed {
        if !merged.iter().any(|present| present == pin) {
            merged.push(pin.to_string());
        }
    }
    merged.sort_by_key(|pin| {
        LEGACY_PINS
            .iter()
            .position(|known| *known == pin.as_str())
            .unwrap_or(LEGACY_PINS.len())
    });
    let path = entry.join(CACHED_COMPAT_CONSTRAINTS_FILE);
    let tmp = entry.join(format!("{CACHED_COMPAT_CONSTRAINTS_FILE}.tmp"));
    let persisted = fs::write(&tmp, format!("{}\n", merged.join("\n"))).is_ok()
        && fs::rename(&tmp, &path).is_ok();
    let _ = fs2::FileExt::unlock(&lock);
    persisted
}

fn collection_constraint_lines(run_dir: &Path, pins: &[&str]) -> String {
    let mut lines = String::new();
    for file in [
        SPEC_CONSTRAINTS_FILE,
        LEGACY_COMPAT_FILE,
        "collection-constraints.txt",
    ] {
        if let Ok(text) = fs::read_to_string(run_dir.join(file)) {
            lines.push_str(&text);
            lines.push('\n');
        }
    }
    lines.push_str(&pins.join("\n"));
    lines
}

/// Apply the existing signature-driven dependency repair to collection failures.
/// No project edits or invented version files: only dependency pins, constrained
/// by every prior bootstrap constraint file. The caller must collect again.
pub fn repair_collection_dependencies(
    cwd: &Path,
    env: &[(String, String)],
    output: &str,
    secs: u64,
) -> bool {
    let pins = legacy_findings(output).pins;
    if pins.is_empty() || secs == 0 {
        return false;
    }
    let Some((_, venv)) = env.iter().rev().find(|(key, _)| key == "VIRTUAL_ENV") else {
        return false;
    };
    let Some(run_dir) = Path::new(venv).parent() else {
        return false;
    };
    let constraints = run_dir.join("collection-constraints.txt");
    if fs::write(&constraints, collection_constraint_lines(run_dir, &pins)).is_err() {
        return false;
    }
    let mut argv = vec![
        Path::new(venv).join("bin/python").display().to_string(),
        "-m".into(),
        "pip".into(),
        "install".into(),
        "-c".into(),
        constraints.display().to_string(),
    ];
    argv.extend(pins.iter().map(|pin| (*pin).to_string()));
    let mut cmd = Cmd::new(argv, cwd, env);
    cmd.env.retain(|(key, _)| key != "PIP_CONSTRAINT");
    cmd.env
        .push(("PIP_CONSTRAINT".into(), constraints.display().to_string()));
    if crate::security::write_jail::host_install_violation(&cmd.display()).is_some() {
        return false;
    }
    let runner = SystemRunner {
        path: env
            .iter()
            .rev()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.clone()),
    };
    let succeeded = run_logged(
        &runner,
        &cmd,
        &run_dir.join("collection-repair.log"),
        Instant::now() + Duration::from_secs(secs),
    )
    .0;
    if succeeded {
        let persisted = persist_successful_collection_repair(run_dir, &pins, true);
        append_log(
            &run_dir.join("collection-repair.log"),
            if persisted {
                "[permagent] saved host-recognized compatibility pins for the next same-environment attempt\n"
            } else {
                "[permagent] compatibility repair succeeded for this attempt; its pins could not be saved for reuse\n"
            },
        );
    }
    succeeded
}

// ── Node ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeManager {
    Npm,
    Pnpm,
    /// Yarn 1 (`--frozen-lockfile`).
    Yarn,
    /// Yarn 2+ (`--immutable`).
    YarnBerry,
    Bun,
}

impl NodeManager {
    pub fn bin(self) -> &'static str {
        match self {
            NodeManager::Npm => "npm",
            NodeManager::Pnpm => "pnpm",
            NodeManager::Yarn | NodeManager::YarnBerry => "yarn",
            NodeManager::Bun => "bun",
        }
    }

    /// The lockfile-faithful install: never rewrites the lockfile.
    pub fn install_args(self) -> &'static [&'static str] {
        match self {
            NodeManager::Npm => &["ci"],
            NodeManager::Pnpm => &["install", "--frozen-lockfile"],
            NodeManager::Yarn => &["install", "--frozen-lockfile"],
            NodeManager::YarnBerry => &["install", "--immutable"],
            NodeManager::Bun => &["install", "--frozen-lockfile"],
        }
    }
}

const NODE_LOCKFILES: &[(&str, NodeManager)] = &[
    ("pnpm-lock.yaml", NodeManager::Pnpm),
    ("yarn.lock", NodeManager::Yarn),
    ("bun.lock", NodeManager::Bun),
    ("bun.lockb", NodeManager::Bun),
    ("package-lock.json", NodeManager::Npm),
    ("npm-shrinkwrap.json", NodeManager::Npm),
];

/// The package manager a directory's lockfile implies, and that lockfile.
pub fn node_manager_for(dir: &Path) -> Option<(NodeManager, &'static str)> {
    let (lockfile, manager) = NODE_LOCKFILES
        .iter()
        .find(|(name, _)| dir.join(name).is_file())?;
    Some((yarn_flavour(dir, *manager), *lockfile))
}

/// Yarn 1 or Yarn 2+ for a `yarn.lock` directory; other managers unchanged.
fn yarn_flavour(dir: &Path, manager: NodeManager) -> NodeManager {
    if manager != NodeManager::Yarn {
        return manager;
    }
    let berry_rc = dir.join(".yarnrc.yml").is_file();
    let declared_berry = fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("packageManager")?.as_str().map(str::to_string))
        .and_then(|pm| pm.strip_prefix("yarn@").map(PyVersion::parse))
        .flatten()
        .is_some_and(|v| v.0 >= 2);
    if berry_rc || declared_berry {
        NodeManager::YarnBerry
    } else {
        NodeManager::Yarn
    }
}

/// Q2a (2026-09-29): which package manager installs a directory holding the
/// lockfiles of several (CityCircle carried `package-lock.json` AND
/// `pnpm-lock.yaml`; the lockfile order picked pnpm, which failed, where
/// `npm ci` had always worked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeManagerChoice {
    pub manager: NodeManager,
    pub lockfile: &'static str,
    /// The other lockfiles' managers, in lockfile order; the first is tried
    /// once when the chosen manager's install fails.
    pub others: Vec<(NodeManager, &'static str)>,
    /// With several lockfiles: which were found, the choice and its evidence
    /// ("two lockfiles found (…); using npm because …"). `None` with one.
    pub evidence: Option<String>,
}

/// `.npmrc` settings only pnpm reads: an `.npmrc` holding one is a pnpm hint.
const PNPM_ONLY_NPMRC_KEYS: &[&str] = &[
    "auto-install-peers",
    "dedupe-peer-dependents",
    "enable-pre-post-scripts",
    "hoist-pattern",
    "link-workspace-packages",
    "node-linker",
    "public-hoist-pattern",
    "resolution-mode",
    "shamefully-hoist",
    "shared-workspace-lockfile",
    "strict-peer-dependencies",
];

/// Install commands in CI configuration and documentation, counted per
/// manager. `pnpm/action-setup` is the pnpm GitHub Action. `\bnpm` never
/// matches inside `pnpm`.
static INSTALL_COMMAND_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:npm\s+(?:ci|install|i)|pnpm\s+(?:install|i)|pnpm/action-setup|yarn\s+install|bun\s+(?:install|i))\b",
    )
    .unwrap()
});

/// Largest CI or documentation file read for install commands.
const INSTALL_HINT_FILE_MAX_BYTES: u64 = 256 * 1024;

fn manager_by_family(family: &str) -> Option<NodeManager> {
    match family {
        "npm" => Some(NodeManager::Npm),
        "pnpm" => Some(NodeManager::Pnpm),
        "yarn" => Some(NodeManager::Yarn),
        "bun" => Some(NodeManager::Bun),
        _ => None,
    }
}

/// Files whose install commands say how the project is installed: CI
/// workflows (GitHub, GitLab, CircleCI), Dockerfiles, READMEs and
/// CONTRIBUTING guides — at the repository root and in the package dir.
fn install_hint_files(dir: &Path, repo_root: &Path) -> Vec<PathBuf> {
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    let workflows = repo_root.join(".github").join("workflows");
    for name in matching_files(&workflows, &["*.yml", "*.yaml"]) {
        files.insert(workflows.join(name));
    }
    for fixed in [".gitlab-ci.yml", ".circleci/config.yml"] {
        let path = repo_root.join(fixed);
        if path.is_file() {
            files.insert(path);
        }
    }
    for base in [repo_root, dir] {
        for name in matching_files(
            base,
            &[
                "Dockerfile*",
                "dockerfile*",
                "README*",
                "Readme*",
                "readme*",
                "CONTRIBUTING*",
                "Contributing*",
            ],
        ) {
            files.insert(base.join(name));
        }
    }
    files.into_iter().collect()
}

/// How many install commands of each manager family the repo's CI and docs
/// hold.
fn install_command_counts(dir: &Path, repo_root: &Path) -> Vec<(&'static str, usize)> {
    let mut counts: Vec<(&'static str, usize)> =
        vec![("npm", 0), ("pnpm", 0), ("yarn", 0), ("bun", 0)];
    for file in install_hint_files(dir, repo_root) {
        if !fs::metadata(&file).is_ok_and(|m| m.len() <= INSTALL_HINT_FILE_MAX_BYTES) {
            continue;
        }
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        for m in INSTALL_COMMAND_RE.find_iter(&text) {
            let family = m
                .as_str()
                .split(|c: char| c == '/' || c.is_whitespace())
                .next()
                .unwrap_or("");
            if let Some(entry) = counts.iter_mut().find(|(f, _)| *f == family) {
                entry.1 += 1;
            }
        }
    }
    counts
}

/// Direct dependency names in `package.json` a lockfile's text does not name
/// (as a quoted key, `name@…` or `name:`) — a lockfile that misses some was
/// not kept up to date with the manifest. `None` when it cannot be read as
/// text (`bun.lockb`).
fn lockfile_missing_dependencies(package: &serde_json::Value, lockfile: &Path) -> Option<usize> {
    let text = fs::read_to_string(lockfile).ok()?;
    let mut missing = 0;
    for section in ["dependencies", "devDependencies", "optionalDependencies"] {
        let Some(deps) = package.get(section).and_then(|d| d.as_object()) else {
            continue;
        };
        for name in deps.keys() {
            let named = [
                format!("\"{name}\""),
                format!("'{name}'"),
                format!("{name}@"),
                format!("{name}:"),
            ]
            .iter()
            .any(|needle| text.contains(needle.as_str()));
            if !named {
                missing += 1;
            }
        }
    }
    Some(missing)
}

/// The one candidate `pick` singles out: `Some` only when exactly one
/// candidate family is picked.
fn single_candidate(
    candidates: &[(NodeManager, &'static str)],
    picked: &BTreeSet<&'static str>,
) -> Option<usize> {
    let hits: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, (m, _))| picked.contains(m.bin()))
        .map(|(i, _)| i)
        .collect();
    (hits.len() == 1).then(|| hits[0])
}

/// Q2a: the manager for `dir` (`repo_root`: the worktree, where CI files
/// live). With one lockfile, its manager. With several, in order: the
/// `packageManager` field; `engines`/`volta`/`.npmrc`/`.yarnrc(.yml)` hints;
/// the install commands the repo's CI and docs use; the lockfile committed
/// most recently (`git log -1 --format=%ct`, through `runner`); the lockfile
/// that names every dependency in `package.json`; else the lockfile order.
pub fn choose_node_manager(
    dir: &Path,
    repo_root: &Path,
    runner: &dyn EnvRunner,
) -> Option<NodeManagerChoice> {
    let mut candidates: Vec<(NodeManager, &'static str)> = Vec::new();
    for (lockfile, manager) in NODE_LOCKFILES {
        let manager = yarn_flavour(dir, *manager);
        if dir.join(lockfile).is_file() && !candidates.iter().any(|(m, _)| m.bin() == manager.bin())
        {
            candidates.push((manager, *lockfile));
        }
    }
    let (first, _) = candidates.split_first()?;
    let first = *first;
    if candidates.len() == 1 {
        return Some(NodeManagerChoice {
            manager: first.0,
            lockfile: first.1,
            others: Vec::new(),
            evidence: None,
        });
    }
    let package: serde_json::Value = fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);

    let mut decided: Option<(usize, String)> = None;
    // 1. The `packageManager` field (corepack's own declaration).
    if let Some(declared) = package.get("packageManager").and_then(|v| v.as_str()) {
        let family = declared.split('@').next().unwrap_or("").trim();
        if let Some(i) = manager_by_family(family)
            .and_then(|m| single_candidate(&candidates, &BTreeSet::from([m.bin()])))
        {
            decided = Some((i, format!("package.json's packageManager is `{declared}`")));
        }
    }
    // 2. engines / volta / .npmrc / .yarnrc hints.
    if decided.is_none() {
        let mut hinted: BTreeSet<&'static str> = BTreeSet::new();
        let mut why: Vec<String> = Vec::new();
        for field in ["engines", "volta"] {
            for family in ["npm", "pnpm", "yarn", "bun"] {
                if package.pointer(&format!("/{field}/{family}")).is_some() {
                    hinted.insert(family);
                    why.push(format!("package.json's {field} names {family}"));
                }
            }
        }
        for base in [dir, repo_root] {
            let npmrc = fs::read_to_string(base.join(".npmrc")).unwrap_or_default();
            if npmrc.lines().any(|line| {
                let key = line.split('=').next().unwrap_or("").trim();
                PNPM_ONLY_NPMRC_KEYS.contains(&key)
            }) && hinted.insert("pnpm")
            {
                why.push(".npmrc holds pnpm-only settings".to_string());
            }
            if (base.join(".yarnrc.yml").is_file() || base.join(".yarnrc").is_file())
                && hinted.insert("yarn")
            {
                why.push("a .yarnrc is present".to_string());
            }
        }
        if let Some(i) = single_candidate(&candidates, &hinted) {
            decided = Some((i, why.join(", ")));
        }
    }
    // 3. The install commands CI and the docs use.
    if decided.is_none() {
        let counts = install_command_counts(dir, repo_root);
        let count_of = |m: NodeManager| {
            counts
                .iter()
                .find(|(f, _)| *f == m.bin())
                .map_or(0, |(_, n)| *n)
        };
        let mut ranked: Vec<(usize, usize)> = candidates
            .iter()
            .enumerate()
            .map(|(i, (m, _))| (count_of(*m), i))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        if ranked[0].0 > ranked[1].0 {
            let tally: Vec<String> = candidates
                .iter()
                .map(|(m, _)| format!("{} {}", m.bin(), count_of(*m)))
                .collect();
            decided = Some((
                ranked[0].1,
                format!(
                    "the repo's CI/Dockerfile/README install commands use it ({})",
                    tally.join(", ")
                ),
            ));
        }
    }
    // 4. The lockfile committed most recently.
    if decided.is_none() {
        let times: Vec<Option<i64>> = candidates
            .iter()
            .map(|(_, lockfile)| {
                runner
                    .probe(&[
                        "git".to_string(),
                        "-C".to_string(),
                        dir.to_string_lossy().into_owned(),
                        "log".to_string(),
                        "-1".to_string(),
                        "--format=%ct".to_string(),
                        "--".to_string(),
                        (*lockfile).to_string(),
                    ])
                    .and_then(|out| out.trim().parse::<i64>().ok())
            })
            .collect();
        if times.iter().all(Option::is_some) {
            let mut ranked: Vec<(i64, usize)> = times
                .iter()
                .enumerate()
                .map(|(i, t)| (t.unwrap_or_default(), i))
                .collect();
            ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            if ranked[0].0 > ranked[1].0 {
                let days = (ranked[0].0 - ranked[1].0) / 86_400;
                decided = Some((
                    ranked[0].1,
                    format!(
                        "{} was committed most recently ({days} day(s) after {})",
                        candidates[ranked[0].1].1, candidates[ranked[1].1].1
                    ),
                ));
            }
        }
    }
    // 5. The lockfile consistent with package.json.
    if decided.is_none() {
        let missing: Vec<Option<usize>> = candidates
            .iter()
            .map(|(_, lockfile)| lockfile_missing_dependencies(&package, &dir.join(lockfile)))
            .collect();
        if missing.iter().all(Option::is_some) {
            let fewest = missing.iter().flatten().min().copied().unwrap_or(0);
            let at_fewest: Vec<usize> = (0..missing.len())
                .filter(|i| missing[*i] == Some(fewest))
                .collect();
            if at_fewest.len() == 1 {
                let how = if fewest == 0 {
                    "names all the"
                } else {
                    "misses the fewest of the"
                };
                decided = Some((
                    at_fewest[0],
                    format!(
                        "{} {how} dependencies package.json lists, and the other lockfile(s) \
                         do not",
                        candidates[at_fewest[0]].1
                    ),
                ));
            }
        }
    }
    let (index, reason) = decided.unwrap_or((
        0,
        "nothing (packageManager, engines/volta/.npmrc hints, CI or docs commands, commit \
         history, dependency lists) told them apart, so the usual lockfile order decides"
            .to_string(),
    ));
    let (manager, lockfile) = candidates[index];
    let others: Vec<(NodeManager, &'static str)> = candidates
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index)
        .map(|(_, c)| *c)
        .collect();
    let found: Vec<&str> = candidates.iter().map(|(_, l)| *l).collect();
    let evidence = format!(
        "{} lockfiles found ({}); using {} because {reason}",
        candidates.len(),
        found.join(", "),
        manager.bin()
    );
    Some(NodeManagerChoice {
        manager,
        lockfile,
        others,
        evidence: Some(evidence),
    })
}

/// Clone `$1` to `$2`: copy-on-write where `cp -c` works (APFS), a plain
/// recursive copy otherwise. Clears a partial copy before retrying.
const CLONE_SCRIPT: &str =
    r#"rm -rf "$2" && { cp -c -R "$1" "$2" 2>/dev/null || { rm -rf "$2" && cp -R "$1" "$2"; }; }"#;

/// Store `$3` (a fresh node_modules) as `$4` in the cache via a temp copy
/// `$2` under the entry dir `$1`; first writer wins, a racing loser discards.
const STORE_SCRIPT: &str = r#"set -e
mkdir -p "$1"
rm -rf "$2"
cp -c -R "$3" "$2" 2>/dev/null || { rm -rf "$2"; cp -R "$3" "$2"; }
if [ -e "$4" ]; then rm -rf "$2"; else mv "$2" "$4"; fi"#;

/// How to run `manager` here: its own binary, else corepack's shim for it;
/// `None` when neither exists (npm has no corepack shim).
fn manager_argv(ctx: &PlanContext<'_>, manager: NodeManager) -> Option<Vec<String>> {
    if let Some(path) = ctx.runner.which(manager.bin()) {
        return Some(vec![path.to_string_lossy().into_owned()]);
    }
    if manager == NodeManager::Npm {
        return None;
    }
    let corepack = ctx.runner.which("corepack")?;
    Some(vec![
        corepack.to_string_lossy().into_owned(),
        manager.bin().to_string(),
    ])
}

fn plan_node(ctx: &PlanContext<'_>, project: &DetectedProject) -> Plan {
    let mut plan = Plan::new(Ecosystem::Node, project);
    let Some(choice) = choose_node_manager(&project.dir, ctx.worktree, ctx.runner) else {
        plan.blocked = Some("no lockfile".into());
        return plan;
    };
    let dir = project.dir.as_path();
    let target = dir.join("node_modules");
    plan.excludes = vec!["node_modules/"];
    plan.environment_path = Some(target.clone());
    plan.activation = Activation {
        path_prepend: vec![target.join(".bin").to_string_lossy().into_owned()],
        env: Vec::new(),
    };
    let has_test_script = fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .is_some_and(|v| v.pointer("/scripts/test").is_some());
    let test_for = |manager: NodeManager| {
        has_test_script.then(|| {
            let test = format!("{} test", manager.bin());
            if project.rel == "." {
                test
            } else {
                format!("cd {} && {test}", project.rel)
            }
        })
    };
    plan.test_command = test_for(choice.manager);
    let summary_for = |manager: NodeManager, lockfile: &str| {
        format!(
            "`{} {}` (from {lockfile})",
            manager.bin(),
            manager.install_args().join(" ")
        )
    };

    let node_version = ctx.runner.which("node").and_then(|node| {
        ctx.runner
            .probe(&[node.to_string_lossy().into_owned(), "--version".into()])
    });
    let Some(node_version) = node_version else {
        plan.blocked = Some("`node` is not on PATH".into());
        return plan;
    };
    plan.runtime = Some(format!("Node {}", node_version.trim()));

    if target.exists() {
        plan.already_present = Some(format!(
            "`{}/node_modules` is already in the checkout (committed by the project); used as-is",
            project.rel
        ));
        return plan;
    }

    // Q2a: the chosen manager, then the other lockfiles' — each only when it
    // can run here. The first runnable one installs; the second, if any, is
    // tried once when that install fails.
    let mut unavailable: Vec<String> = Vec::new();
    let mut runnable: Vec<(NodeManager, &'static str, Vec<String>)> = Vec::new();
    for (manager, lockfile) in
        std::iter::once((choice.manager, choice.lockfile)).chain(choice.others.iter().copied())
    {
        match manager_argv(ctx, manager) {
            Some(argv) => runnable.push((manager, lockfile, argv)),
            None => unavailable.push(format!(
                "`{}` is not on PATH, and {lockfile} needs it",
                manager.bin()
            )),
        }
    }
    let env = hardening_env(ctx.layout);
    let install_cmd = |manager: NodeManager, argv: &[String]| {
        let mut install_argv = argv.to_vec();
        install_argv.extend(manager.install_args().iter().map(|a| (*a).to_string()));
        Cmd::new(install_argv, dir, &env)
    };
    let Some((manager, lockfile, runner_argv)) = runnable.first().cloned() else {
        if let Some(evidence) = &choice.evidence {
            plan.notes.push(evidence.clone());
        }
        plan.blocked = Some(unavailable.join("; "));
        return plan;
    };
    let install = install_cmd(manager, &runner_argv);
    let fallback = runnable.get(1).map(|(alt, alt_lockfile, alt_argv)| {
        let cmd = install_cmd(*alt, alt_argv);
        let fallback = InstallFallback {
            command: cmd.display(),
            install_summary: summary_for(*alt, alt_lockfile),
            test_command: test_for(*alt),
            note: format!(
                "`{} {}` failed, so `{} {}` ({alt_lockfile}) was tried once, and it installed \
                 the dependencies",
                manager.bin(),
                manager.install_args().join(" "),
                alt.bin(),
                alt.install_args().join(" ")
            ),
        };
        (cmd, fallback)
    });
    if let Some(evidence) = &choice.evidence {
        plan.notes.push(match &fallback {
            Some((_, fb)) => format!(
                "{evidence}; if that install fails, {} is tried once",
                fb.install_summary
            ),
            None => evidence.clone(),
        });
    }
    if manager != choice.manager {
        plan.notes.push(format!(
            "{}; using {} ({lockfile}) instead",
            unavailable.join("; "),
            manager.bin()
        ));
        plan.test_command = test_for(manager);
    }
    plan.install_summary = summary_for(manager, lockfile);
    // A failed install's partial node_modules must not meet the next one.
    plan.retry_clears = vec![target.clone()];
    let (fallback_install, fallback) = match fallback {
        Some((cmd, fb)) => (Some(cmd), Some(fb)),
        None => (None, None),
    };
    plan.fallback = fallback;

    let key = cache_key(
        Ecosystem::Node,
        &format!("{} {:?}", node_version.trim(), manager),
        "",
        dir,
        NODE_KEY_FILES,
    );
    let entry = ctx.layout.cache_entry(Ecosystem::Node, &key);
    let cached = entry.join("node_modules");
    let marker = entry.join("ready.json");
    plan.cache_hit = marker.is_file() && cached.is_dir();
    plan.cache_key = Some(key);
    plan.marker = Some(marker);

    let target_s = target.to_string_lossy().into_owned();
    let cached_s = cached.to_string_lossy().into_owned();
    if plan.cache_hit {
        plan.steps.push(Step {
            label: "clone node_modules from the cache".into(),
            attempts: vec![
                Cmd::new(
                    vec![
                        "sh".into(),
                        "-c".into(),
                        CLONE_SCRIPT.into(),
                        "permagent-env-clone".into(),
                        cached_s,
                        target_s.clone(),
                    ],
                    dir,
                    &env,
                ),
                install,
            ]
            .into_iter()
            .chain(fallback_install)
            .collect(),
            required: true,
            skip_if: None,
        });
    } else {
        plan.steps.push(Step {
            label: "install dependencies".into(),
            attempts: std::iter::once(install).chain(fallback_install).collect(),
            required: true,
            skip_if: None,
        });
        let tmp = entry
            .join(format!(".tmp-{}", sanitize_run_id(ctx.run_id)))
            .to_string_lossy()
            .into_owned();
        plan.steps.push(Step {
            label: "store node_modules in the cache".into(),
            attempts: vec![Cmd::new(
                vec![
                    "sh".into(),
                    "-c".into(),
                    STORE_SCRIPT.into(),
                    "permagent-env-store".into(),
                    entry.to_string_lossy().into_owned(),
                    tmp,
                    target_s,
                    cached_s,
                ],
                dir,
                &env,
            )],
            required: false,
            skip_if: None,
        });
    }
    plan.activation_after = Some(0);
    plan
}

// ── Policy ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapPolicy {
    Allowed,
    Skip(String),
}

/// Installing a package executes third-party code (build scripts,
/// postinstall hooks). The harness's existing policy for a dispatched worker
/// is its permission mode: goal workers run in `GooseMode::Auto`, where the
/// same `pip install`/`npm ci` would run WITHOUT approval from the worker's
/// own shell (and headless runs treat the operator's launch as the approval).
/// So the host bootstraps exactly when that mode would run the commands
/// unattended, never otherwise: a mode that asks a person first is not
/// bypassed by the host doing the install on the worker's behalf.
pub fn bootstrap_policy(
    worker_mode: GooseMode,
    configured: Option<bool>,
    serves_inbox: bool,
) -> BootstrapPolicy {
    if configured == Some(false) {
        return BootstrapPolicy::Skip(format!("{BOOTSTRAP_ENABLED_KEY} is set to false"));
    }
    match worker_mode {
        GooseMode::Auto => BootstrapPolicy::Allowed,
        GooseMode::Chat => {
            BootstrapPolicy::Skip("the worker runs in chat-only mode, where no commands run".into())
        }
        GooseMode::Approve | GooseMode::SmartApprove if serves_inbox => BootstrapPolicy::Skip(
            "the worker's permission mode asks a person before running commands, and the host \
             does not install packages on its behalf without that approval; run the install \
             yourself so it is approved like any other command"
                .into(),
        ),
        GooseMode::Approve | GooseMode::SmartApprove => BootstrapPolicy::Skip(
            "the worker's permission mode requires a person to approve commands, and this \
             process is headless, so no approval can be given"
                .into(),
        ),
    }
}

// ── Execution and the report ──────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectOutcome {
    Prepared,
    Reused,
    AlreadyPresent(String),
    Failed {
        step: String,
        command: String,
        log_tail: String,
    },
    TimedOut {
        step: String,
        log_tail: String,
    },
    Blocked(String),
    NotAttempted(String),
    /// Still installing in the background when the brief was written.
    Pending,
}

impl ProjectOutcome {
    /// One line for the ready marker.
    fn short(&self) -> String {
        match self {
            ProjectOutcome::Prepared | ProjectOutcome::Reused => "ready".into(),
            ProjectOutcome::AlreadyPresent(_) => "already present".into(),
            ProjectOutcome::Failed { step, .. } => format!("failed at \"{step}\""),
            ProjectOutcome::TimedOut { step, .. } => {
                format!("hit the time cap during \"{step}\"")
            }
            ProjectOutcome::Blocked(reason) => format!("not prepared: {reason}"),
            ProjectOutcome::NotAttempted(reason) => format!("not attempted: {reason}"),
            ProjectOutcome::Pending => "still installing".into(),
        }
    }

    fn is_ready(&self) -> bool {
        matches!(
            self,
            ProjectOutcome::Prepared | ProjectOutcome::Reused | ProjectOutcome::AlreadyPresent(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectReport {
    pub ecosystem: Ecosystem,
    pub rel: String,
    pub runtime: Option<String>,
    pub install_summary: String,
    pub test_command: Option<String>,
    pub environment_path: Option<PathBuf>,
    pub activated: bool,
    pub outcome: ProjectOutcome,
    pub notes: Vec<String>,
    /// Q2b: what a ready environment lacks (dependency build scripts the
    /// package manager held back for approval). Shown in the brief and the
    /// summary; the ready marker still says `ok`.
    pub warnings: Vec<String>,
    /// Every command that was started, in order (for receipts and tests).
    pub commands_run: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportState {
    Ran,
    /// The install is still running in the background (K1 follow-up: it no
    /// longer blocks dispatch); the ready marker appears when it finishes.
    Installing,
    NothingDetected,
    Skipped(String),
}

/// What the host prepared for one worktree, rendered into the brief.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentReport {
    pub state: ReportState,
    pub projects: Vec<ProjectReport>,
    pub toolchain_only: Vec<(Ecosystem, String)>,
    pub scratch_dir: PathBuf,
    pub log_path: PathBuf,
    /// `<run dir>/env-ready`: `ok`, `failed: <reason>` or `skipped: <reason>`
    /// once the bootstrap is over.
    pub ready_marker: PathBuf,
    pub timeout: Duration,
}

pub struct BootstrapOptions {
    pub timeout: Duration,
    pub policy: BootstrapPolicy,
}

/// The fast half of a bootstrap: what was detected and planned, before any
/// install ran.
pub struct PlannedBootstrap {
    /// The report so far (no projects yet unless the state is final).
    pub report: EnvironmentReport,
    pub plans: Vec<Plan>,
    deadline_budget: Duration,
    /// The worktree the installs run in (Q2c: what they leave behind in it).
    worktree: PathBuf,
}

impl PlannedBootstrap {
    /// Nothing will be installed: the report is already final.
    pub fn is_final(&self) -> bool {
        self.plans.is_empty() || self.report.state != ReportState::Ran
    }

    /// Cache keys of the environments this bootstrap uses (cleanup keeps them).
    pub fn cache_keys(&self) -> Vec<String> {
        self.plans
            .iter()
            .filter_map(|p| {
                p.cache_key
                    .as_ref()
                    .map(|k| format!("{}-{k}", p.ecosystem.slug()))
            })
            .collect()
    }

    /// K3: the brief for an install still running in the background: every
    /// project with what is being installed, where its environment will be,
    /// and the marker to wait for.
    pub fn pending_report(&self) -> EnvironmentReport {
        let mut report = self.report.clone();
        report.state = ReportState::Installing;
        report.projects = self
            .plans
            .iter()
            .map(|plan| {
                let mut project = project_report_for(plan);
                project.outcome = if let Some(reason) = &plan.blocked {
                    ProjectOutcome::Blocked(reason.clone())
                } else if let Some(present) = &plan.already_present {
                    ProjectOutcome::AlreadyPresent(present.clone())
                } else {
                    ProjectOutcome::Pending
                };
                project
            })
            .collect();
        report
    }
}

fn project_report_for(plan: &Plan) -> ProjectReport {
    ProjectReport {
        ecosystem: plan.ecosystem,
        rel: plan.rel.clone(),
        runtime: plan.runtime.clone(),
        install_summary: plan.install_summary.clone(),
        test_command: plan.test_command.clone(),
        environment_path: plan.environment_path.clone(),
        activated: false,
        outcome: ProjectOutcome::Prepared,
        notes: plan.notes.clone(),
        warnings: Vec::new(),
        commands_run: Vec::new(),
    }
}

/// Persist `activation` plus the hardening variables for the shell tool.
fn publish_activation(layout: &EnvLayout, run_id: &str, activation: &Activation) {
    let mut merged = activation.clone();
    merged.merge(&Activation {
        path_prepend: Vec::new(),
        env: hardening_env(layout),
    });
    let _ = fs::create_dir_all(layout.run_dir(run_id));
    if let Ok(text) = serde_json::to_string_pretty(&merged) {
        // Write-then-rename so a shell call never reads a half-written file.
        let path = layout.activation_path(run_id);
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

fn write_ready_marker(layout: &EnvLayout, run_id: &str, text: &str) {
    let path = layout.ready_marker(run_id);
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, format!("{text}\n")).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

/// 2026-09-29 (M4): persist [`EnvironmentReport::summary`] for the next
/// attempt's brief. Best-effort.
fn write_summary(layout: &EnvLayout, run_id: &str, report: &EnvironmentReport) {
    let path = layout.summary_path(run_id);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("txt.tmp");
    if fs::write(&tmp, report.summary()).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

/// 2026-09-29 (M4): the summary the bootstrap of `run_id` left
/// ([`EnvironmentReport::summary`]), or `None` when there is none (the run
/// directory was reaped, or no bootstrap ran).
pub fn read_environment_summary(run_id: &str) -> Option<String> {
    read_environment_summary_in(&EnvLayout::from_state_root(), run_id)
}

pub fn read_environment_summary_in(layout: &EnvLayout, run_id: &str) -> Option<String> {
    fs::read_to_string(layout.summary_path(run_id))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

// ── Readiness (M1): could re-preparing the environment change anything? ────

/// 2026-09-29 (M1): what the bootstrap of one run left behind, read from its
/// ready marker, and whether preparing a FRESH worktree could change it. A
/// goal whose verification was blocked by the environment is re-dispatched
/// only when [`EnvironmentReadiness::retry_could_change`] holds; otherwise the
/// next attempt would meet the same environment and the same brief.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvironmentReadiness {
    /// No bootstrap ran for this run (no run directory).
    NotAttempted,
    /// Planned, but no ready marker yet: the install was still running.
    Installing,
    /// Every relevant project was prepared (or nothing needed preparing).
    Ready,
    /// Skipped by policy or configuration: a retry would skip again.
    Skipped(String),
    /// Failed in a way a fresh attempt could get past (the time cap, an
    /// interrupted install task).
    FailedRetryable(String),
    /// Failed deterministically (a failing install step, a blocked plan).
    Failed(String),
}

impl EnvironmentReadiness {
    /// Preparing a fresh worktree could leave a different environment.
    pub fn retry_could_change(&self) -> bool {
        matches!(
            self,
            EnvironmentReadiness::NotAttempted
                | EnvironmentReadiness::Installing
                | EnvironmentReadiness::FailedRetryable(_)
        )
    }

    /// One phrase for the brief, the review input and the card.
    pub fn describe(&self) -> String {
        match self {
            EnvironmentReadiness::NotAttempted => {
                "the host did not prepare an environment for that worktree".to_string()
            }
            EnvironmentReadiness::Installing => {
                "the host's environment install had not finished".to_string()
            }
            EnvironmentReadiness::Ready => {
                "the host prepared the environment and it was ready".to_string()
            }
            EnvironmentReadiness::Skipped(why) => {
                format!("the host did not prepare an environment ({why})")
            }
            EnvironmentReadiness::FailedRetryable(why) => {
                format!("the host's environment install did not finish ({why})")
            }
            EnvironmentReadiness::Failed(why) => {
                format!("the host's environment install failed ({why})")
            }
        }
    }

    /// Stable tag stored on the card.
    pub fn tag(&self) -> &'static str {
        match self {
            EnvironmentReadiness::NotAttempted => "not_attempted",
            EnvironmentReadiness::Installing => "installing",
            EnvironmentReadiness::Ready => "ready",
            EnvironmentReadiness::Skipped(_) => "skipped",
            EnvironmentReadiness::FailedRetryable(_) => "failed_retryable",
            EnvironmentReadiness::Failed(_) => "failed",
        }
    }
}

fn ecosystem_by_label(label: &str) -> Option<Ecosystem> {
    ECOSYSTEMS
        .iter()
        .map(|spec| spec.ecosystem)
        .find(|ecosystem| ecosystem.label() == label)
}

/// Pure: classify a ready marker's text (`None`: no marker yet).
/// `run_dir_exists` separates "never bootstrapped" from "still installing".
/// `relevant`, when given, restricts a failure to the ecosystems the goal's
/// changes are in: a Node install that failed does not make a Python-only
/// change's environment "failed".
pub fn readiness_from_marker(
    marker: Option<&str>,
    run_dir_exists: bool,
    relevant: Option<&BTreeSet<Ecosystem>>,
) -> EnvironmentReadiness {
    let Some(marker) = marker.map(str::trim) else {
        return if run_dir_exists {
            EnvironmentReadiness::Installing
        } else {
            EnvironmentReadiness::NotAttempted
        };
    };
    if marker == "ok" {
        return EnvironmentReadiness::Ready;
    }
    if let Some(reason) = marker.strip_prefix("skipped:") {
        return EnvironmentReadiness::Skipped(reason.trim().to_string());
    }
    let Some(rest) = marker.strip_prefix("failed:") else {
        return EnvironmentReadiness::FailedRetryable(marker.to_string());
    };
    let rest = rest.trim();
    let rest = match rest.rfind(" (see ") {
        Some(at) if rest.ends_with(')') => rest.get(..at).unwrap_or(rest),
        _ => rest,
    };
    let mut permanent: Vec<String> = Vec::new();
    let mut retryable: Vec<String> = Vec::new();
    for entry in rest.split("; ").map(str::trim).filter(|e| !e.is_empty()) {
        // "<Label> at <rel>: <short>" — see `run_installs`.
        let parsed = entry.split_once(" at ").and_then(|(label, tail)| {
            let ecosystem = ecosystem_by_label(label)?;
            let (_, short) = tail.split_once(": ")?;
            Some((ecosystem, short))
        });
        match parsed {
            Some((ecosystem, _)) if relevant.is_some_and(|set| !set.contains(&ecosystem)) => {}
            Some((_, short))
                if short.starts_with("hit the time cap")
                    || short.starts_with("still installing")
                    || short.contains("time cap was used up") =>
            {
                retryable.push(entry.to_string())
            }
            Some(_) => permanent.push(entry.to_string()),
            // "planning stopped", "the install task stopped unexpectedly":
            // the host's own task ended, not the project's install.
            None => retryable.push(entry.to_string()),
        }
    }
    if !permanent.is_empty() {
        EnvironmentReadiness::Failed(permanent.join("; "))
    } else if !retryable.is_empty() {
        EnvironmentReadiness::FailedRetryable(retryable.join("; "))
    } else {
        EnvironmentReadiness::Ready
    }
}

/// 2026-09-29 (M1): [`readiness_from_marker`] for `run_id` under the harness
/// state root.
pub fn environment_readiness(
    run_id: &str,
    relevant: Option<&BTreeSet<Ecosystem>>,
) -> EnvironmentReadiness {
    environment_readiness_in(&EnvLayout::from_state_root(), run_id, relevant)
}

pub fn environment_readiness_in(
    layout: &EnvLayout,
    run_id: &str,
    relevant: Option<&BTreeSet<Ecosystem>>,
) -> EnvironmentReadiness {
    let marker = fs::read_to_string(layout.ready_marker(run_id)).ok();
    readiness_from_marker(marker.as_deref(), layout.run_dir(run_id).is_dir(), relevant)
}

fn append_log(log: &Path, text: &str) {
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = file.write_all(text.as_bytes());
    }
}

/// The log's last lines, secret shapes masked.
fn log_tail(log: &Path) -> String {
    let text = fs::read_to_string(log).unwrap_or_default();
    let redacted = super::goal_engine::redact_secrets(&text);
    let lines: Vec<&str> = redacted.lines().collect();
    lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n")
}

/// K1: add the environment's in-tree paths to the exclude file git reads for
/// this worktree (the COMMON `info/exclude` — see
/// `goal_engine::install_generated_artefact_excludes` for why), never the
/// project's own `.gitignore`. Only untracked paths are ever hidden.
pub fn install_env_excludes(worktree: &Path, patterns: &[&str]) -> Result<(), String> {
    if patterns.is_empty() {
        return Ok(());
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git rev-parse --git-path: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git rev-parse --git-path info/exclude failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let reported = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let exclude_path = if reported.is_absolute() {
        reported
    } else {
        worktree.join(reported)
    };
    let existing = match fs::read_to_string(&exclude_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read {}: {e}", exclude_path.display())),
    };
    let present: BTreeSet<&str> = existing.lines().map(str::trim).collect();
    const HEADER: &str = "# permagent goal worktrees: per-worktree environment (K1)";
    let missing: Vec<&str> = patterns
        .iter()
        .copied()
        .filter(|p| !present.contains(p))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut block = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        block.push('\n');
    }
    if !present.contains(HEADER) {
        block.push_str(HEADER);
        block.push('\n');
    }
    for pattern in missing {
        block.push_str(pattern);
        block.push('\n');
    }
    if let Some(parent) = exclude_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude_path)
        .and_then(|mut f| f.write_all(block.as_bytes()))
        .map_err(|e| format!("append {}: {e}", exclude_path.display()))
}

// ── Generated files for a sibling checkout (H8) ──────────────────────────

/// At most this many files are mirrored into one checkout.
pub const MIRROR_MAX_FILES: usize = 5_000;
/// At most this many bytes are mirrored into one checkout.
pub const MIRROR_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// A single generated file larger than this is not mirrored.
pub const MIRROR_MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// Ignored directories that are never mirrored: environments, dependency
/// trees, caches and build scratch (the importable artefacts a build leaves
/// in the source tree — `_version.py`, `*.so` beside their sources — are not
/// under these).
const MIRROR_SKIP_DIRS: &[&str] = &[
    ".git",
    ".venv",
    "venv",
    "node_modules",
    "__pycache__",
    ".tox",
    ".nox",
    ".eggs",
    "build",
    "dist",
    "target",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".hypothesis",
    "htmlcov",
    ".cache",
    ".idea",
    ".vscode",
];

fn mirror_skips_dir(name: &str, dir: &Path) -> bool {
    MIRROR_SKIP_DIRS.contains(&name)
        || name.starts_with(".permagent")
        || name == super::goal_engine::GOAL_WORKTREES_DIR
        // Any virtualenv, whatever it is called.
        || dir.join("pyvenv.cfg").is_file()
}

struct MirrorBudget {
    files: usize,
    bytes: u64,
}

impl MirrorBudget {
    fn spent(&self) -> bool {
        self.files >= MIRROR_MAX_FILES || self.bytes >= MIRROR_MAX_BYTES
    }
}

/// Copy the regular file `from/rel` to `to/rel` unless `to/rel` exists. Never
/// follows or creates symlinks.
fn mirror_file(from: &Path, to: &Path, rel: &Path, budget: &mut MirrorBudget) {
    if budget.spent() {
        return;
    }
    let source = from.join(rel);
    let Ok(meta) = fs::symlink_metadata(&source) else {
        return;
    };
    if !meta.file_type().is_file()
        || meta.len() > MIRROR_MAX_FILE_BYTES
        || budget.bytes.saturating_add(meta.len()) > MIRROR_MAX_BYTES
    {
        return;
    }
    let dest = to.join(rel);
    if fs::symlink_metadata(&dest).is_ok() {
        return;
    }
    if let Some(parent) = dest.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    if fs::copy(&source, &dest).is_ok() {
        budget.files += 1;
        budget.bytes = budget.bytes.saturating_add(meta.len());
    }
}

fn mirror_dir(from: &Path, to: &Path, rel: &Path, budget: &mut MirrorBudget) {
    let Ok(entries) = fs::read_dir(from.join(rel)) else {
        return;
    };
    let mut entries: Vec<fs::DirEntry> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if budget.spent() {
            return;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let child = rel.join(&name);
        if kind.is_dir() {
            if !mirror_skips_dir(&name.to_string_lossy(), &entry.path()) {
                mirror_dir(from, to, &child, budget);
            }
        } else if kind.is_file() {
            mirror_file(from, to, &child, budget);
        }
    }
}

/// H8 (benchmark r44: the dispatch baseline of 4 pytest goals failed on
/// `No module named '_pytest._version'`, astropy's on its missing compiled
/// modules): a fresh `git worktree add` of the seed has the TRACKED files
/// only, while the worker's worktree also holds what the environment
/// bootstrap generated in the source tree — setuptools_scm's `write_to`
/// module (or the host's synthesized one), in-place compiled extensions,
/// `egg-info` metadata. All of those are git-ignored (by the project or by
/// the K1 excludes), so they never show as changes. Copy the ignored files of
/// `from` (the worker's worktree) into `to` (a checkout of the seed), so a
/// test run there imports the same generated modules the worker's does.
///
/// Never overwrites anything in `to` (a tracked file always wins), never
/// copies untracked-but-not-ignored files (those are the worker's own new
/// files), skips environments, dependency trees and caches
/// ([`MIRROR_SKIP_DIRS`], any directory holding a `pyvenv.cfg`), copies no
/// symlinks, and is bounded by [`MIRROR_MAX_FILES`] / [`MIRROR_MAX_BYTES`].
/// Returns how many files were copied. Blocking.
pub fn mirror_generated_files(from: &Path, to: &Path) -> usize {
    let Some(entries) = ignored_entries(from) else {
        return 0;
    };
    let mut budget = MirrorBudget { files: 0, bytes: 0 };
    for rel in &entries {
        if budget.spent() {
            break;
        }
        // Inside a skipped directory at any depth (a nested listing).
        if within_skipped_dir(from, rel) {
            continue;
        }
        match fs::symlink_metadata(from.join(rel)) {
            Ok(meta) if meta.file_type().is_dir() => mirror_dir(from, to, rel, &mut budget),
            Ok(meta) if meta.file_type().is_file() => mirror_file(from, to, rel, &mut budget),
            _ => {}
        }
    }
    budget.files
}

/// The git-ignored entries of `from` (`git ls-files --others --ignored
/// --exclude-standard --directory`: a wholly ignored directory is one entry),
/// sorted, as plain relative paths without the trailing `/`. `None` when git
/// cannot list them.
fn ignored_entries(from: &Path) -> Option<Vec<PathBuf>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(from)
        .args([
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
        ])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let listing = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut entries: Vec<&str> = listing.split('\0').filter(|e| !e.is_empty()).collect();
    entries.sort_unstable();
    Some(
        entries
            .into_iter()
            .map(|entry| PathBuf::from(entry.trim_end_matches('/')))
            .filter(|rel| {
                rel.components().next().is_some()
                    && rel
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
            })
            .collect(),
    )
}

/// Whether `rel` (relative to `from`) is, or is inside, a directory the
/// mirror skips ([`mirror_skips_dir`]), at any depth.
fn within_skipped_dir(from: &Path, rel: &Path) -> bool {
    let mut walked = from.to_path_buf();
    rel.components().any(|component| {
        walked.push(component);
        walked.is_dir() && mirror_skips_dir(&component.as_os_str().to_string_lossy(), &walked)
    })
}

// ── Installed Node packages for a sibling checkout ─────────────────────────

/// At most this many `node_modules` directories get a view in one checkout.
pub const DEPENDENCY_VIEWS_MAX: usize = 16;
/// At most this many links are made across one checkout's views.
const DEPENDENCY_VIEW_LINKS_MAX: usize = 20_000;

/// Node finds a package by walking up from the importing file to a
/// `node_modules` directory, so a checkout of the seed outside the worker's
/// worktree finds none. On GS-1 (2026-11-08, an npm workspace) the dispatch
/// baseline `npm run test` failed in 0 s on "cannot import `vite`", and the
/// goal had no regression check. Python needs nothing like this: its run
/// borrows the worker's virtualenv through the environment.
///
/// Every git-ignored `node_modules` directory of `from` (the worker's
/// worktree, where the bootstrap installed it), at the root or in a
/// workspace package that `to` also has, gets a view at the same place in
/// `to`: a real directory of links to its entries, one level into `@scope`
/// directories. A link that resolves into `from` outside any `node_modules`
/// (a workspace's link to one of its own packages, `node_modules/web ->
/// ../web`) is pointed at that package in `to` when `to` has it. Otherwise a
/// cross-package import would load the worker's edited code into the
/// measurement of the seed.
///
/// Never overwrites anything in `to` (a committed `node_modules` is used as
/// it is) and never writes into `from`. What a test run creates at a view's
/// top (`.vite`, `.cache`) lands in `to`. A view holds only directories and
/// links, so removing the checkout (`git worktree remove`, `remove_dir_all`,
/// neither follows a link) never reaches the worker's packages. Bounded by
/// [`DEPENDENCY_VIEWS_MAX`] views. Returns how many views were made. Blocking.
#[cfg(unix)]
pub fn link_dependency_dirs(from: &Path, to: &Path) -> usize {
    let Some(entries) = ignored_entries(from) else {
        return 0;
    };
    let Ok(root) = fs::canonicalize(from) else {
        return 0;
    };
    let mut links = 0usize;
    let mut views = 0usize;
    for rel in &entries {
        if views >= DEPENDENCY_VIEWS_MAX || links >= DEPENDENCY_VIEW_LINKS_MAX {
            break;
        }
        if rel.file_name().is_none_or(|name| name != "node_modules") {
            continue;
        }
        let parent = rel.parent().unwrap_or_else(|| Path::new(""));
        if within_skipped_dir(from, parent) {
            continue;
        }
        let (source, dest) = (from.join(rel), to.join(rel));
        let Ok(meta) = fs::symlink_metadata(&source) else {
            continue;
        };
        // The package directory must exist in the seed, and nothing may be
        // in the way.
        if fs::symlink_metadata(&dest).is_ok()
            || !fs::symlink_metadata(to.join(parent)).is_ok_and(|m| m.is_dir())
        {
            continue;
        }
        if meta.file_type().is_symlink() {
            if std::os::unix::fs::symlink(&source, &dest).is_ok() {
                views += 1;
                links += 1;
            }
            continue;
        }
        if !meta.is_dir() || fs::create_dir(&dest).is_err() {
            continue;
        }
        fill_dependency_view(&source, &dest, &root, to, true, &mut links);
        views += 1;
    }
    views
}

#[cfg(not(unix))]
pub fn link_dependency_dirs(_from: &Path, _to: &Path) -> usize {
    0
}

/// Link each entry of the `source` directory into `dest`
/// ([`link_dependency_dirs`]). `top`: `source` is a `node_modules` itself,
/// whose `@scope` directories are opened one level.
#[cfg(unix)]
fn fill_dependency_view(
    source: &Path,
    dest: &Path,
    root: &Path,
    to: &Path,
    top: bool,
    links: &mut usize,
) {
    let Ok(entries) = fs::read_dir(source) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if *links >= DEPENDENCY_VIEW_LINKS_MAX {
            return;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let (from_entry, to_entry) = (entry.path(), dest.join(&name));
        if top && kind.is_dir() && name.to_string_lossy().starts_with('@') {
            if fs::create_dir(&to_entry).is_ok() {
                fill_dependency_view(&from_entry, &to_entry, root, to, false, links);
            }
            continue;
        }
        let target = if kind.is_symlink() {
            workspace_package_in_seed(&from_entry, root, to).unwrap_or(from_entry)
        } else {
            from_entry
        };
        if std::os::unix::fs::symlink(&target, &to_entry).is_ok() {
            *links += 1;
        }
    }
}

/// Where the `link` in a worker's `node_modules` should point in the seed
/// checkout `to`: the same package there when the link resolves into the
/// worker's tree (`root`, canonical) outside any `node_modules`, i.e. to one
/// of the workspace's own packages, and `to` has that package. `None`
/// otherwise: the link is kept pointing at the worker's install.
#[cfg(unix)]
fn workspace_package_in_seed(link: &Path, root: &Path, to: &Path) -> Option<PathBuf> {
    let resolved = fs::canonicalize(link).ok()?;
    let rel = resolved.strip_prefix(root).ok()?;
    if rel.components().any(|c| c.as_os_str() == "node_modules") {
        return None;
    }
    let package = to.join(rel);
    fs::symlink_metadata(&package)
        .is_ok_and(|m| m.is_dir())
        .then_some(package)
}

/// Q2b: output saying a package manager installed the packages but held
/// back some dependencies' build scripts for want of approval. An entry
/// matches when all its needles appear (ASCII case-insensitive, colour codes
/// removed). Evidence: in the 2026-09-29 run pnpm 12.6.0 installed all 631
/// packages, then exited 1 with `ERR_PNPM_IGNORED_BUILDS`, "Ignored build
/// scripts: esbuild@0.18.20, …" and `Run "pnpm approve-builds"`; pnpm 10
/// prints the same list as a warning; bun says "Blocked N postinstalls. Run
/// `bun pm untrusted`". The wording differs by version, so several needles.
const BUILD_APPROVAL_SIGNS: &[&[&str]] = &[
    &["ignored_builds"],
    &["ignored build scripts"],
    &["approve-builds"],
    &["postinstall", "untrusted"],
    &["build script", "approv"],
];

/// Headings a manager lists the held-back packages after (comma-separated
/// `name@version`, possibly wrapped over several lines).
const BUILD_APPROVAL_LIST_HEADINGS: &[&str] = &["ignored build scripts:", "blocked build scripts:"];

/// Terminal colour and cursor codes.
static ANSI_ESCAPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap());

/// Q2b: `Some(packages)` when `output` says the install ran but dependency
/// build scripts were held back for approval — the package names it lists,
/// versions dropped, deduplicated (empty when it names none); `None`
/// otherwise.
fn build_approval_held(output: &str) -> Option<Vec<String>> {
    let clean = ANSI_ESCAPE_RE.replace_all(output, "");
    // ASCII lowercasing keeps byte offsets, so `lower`'s indices slice `clean`.
    let lower = clean.to_ascii_lowercase();
    if !BUILD_APPROVAL_SIGNS
        .iter()
        .any(|needles| needles.iter().all(|n| lower.contains(n)))
    {
        return None;
    }
    let decoration = |c: char| c.is_whitespace() || "│┃|╭╮╯╰─▶×•".contains(c);
    let mut names: Vec<String> = Vec::new();
    for heading in BUILD_APPROVAL_LIST_HEADINGS {
        let Some(at) = lower.find(heading) else {
            continue;
        };
        for line in clean.get(at + heading.len()..).unwrap_or("").lines() {
            let line = line.trim_matches(decoration);
            let lower_line = line.to_ascii_lowercase();
            if line.is_empty() || lower_line.starts_with("help") || lower_line.starts_with("run ") {
                break;
            }
            for token in line.split(',') {
                let token = token
                    .trim_matches(|c: char| decoration(c) || c == '.')
                    .trim_end_matches('.');
                let name = match token.strip_prefix('@') {
                    Some(scoped) => scoped
                        .split_once('@')
                        .map_or(token.to_string(), |(n, _)| format!("@{n}")),
                    None => token.split('@').next().unwrap_or("").to_string(),
                };
                let plausible = !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "@/._-".contains(c));
                if plausible && !names.contains(&name) {
                    names.push(name);
                }
            }
            if !line.ends_with(',') {
                break;
            }
        }
    }
    Some(names)
}

/// Q2b: [`build_approval_held`] for the failed command whose output starts
/// at byte `log_start` of `log` — only for a Node plan whose `node_modules`
/// exists and is not empty (the packages really were installed; a Python
/// venv exists before its install step, so it proves nothing).
fn build_approval_held_after(plan: &Plan, log: &Path, log_start: u64) -> Option<Vec<String>> {
    let installed = plan.ecosystem == Ecosystem::Node
        && plan
            .environment_path
            .as_ref()
            .and_then(|env| fs::read_dir(env).ok())
            .is_some_and(|mut entries| entries.next().is_some());
    if !installed {
        return None;
    }
    let bytes = fs::read(log).ok()?;
    let start = usize::try_from(log_start)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    build_approval_held(&String::from_utf8_lossy(&bytes[start..]))
}

/// "esbuild, sharp", or a phrase when the output named no package.
fn held_list(packages: &[String]) -> String {
    if packages.is_empty() {
        "some dependencies (the output did not name them)".to_string()
    } else {
        packages.join(", ")
    }
}

/// Q2c: files a package manager writes into the project by itself during an
/// install (config it generates, debug logs). One the install created — absent
/// before, untracked after — is removed. Evidence: pnpm 12.6.0 wrote
/// `pnpm-workspace.yaml` with an `allowBuilds:` stanza in the 2026-09-29 run.
const MANAGER_ARTEFACTS: &[&str] = &[
    "pnpm-workspace.yaml",
    ".pnpm-debug.log",
    "npm-debug.log",
    "yarn-error.log",
];

/// Q2c: the untracked paths `git status --porcelain` lists for `worktree`
/// (new directories as `dir/`); `None` when git cannot say (not a
/// repository). Excluded and ignored paths are never listed.
fn untracked_paths(worktree: &Path) -> Option<BTreeSet<String>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(super::goal_engine::NO_PROJECT_HOOKS)
        .args(["status", "--porcelain", "-z", "--untracked-files=normal"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        output
            .stdout
            .split(|b| *b == 0)
            .filter_map(|entry| {
                std::str::from_utf8(entry)
                    .ok()?
                    .strip_prefix("?? ")
                    .map(str::to_string)
            })
            .collect(),
    )
}

/// Q2c: every path left untracked in `worktree` while the install ran that
/// was not there before it (`before`, from [`untracked_paths`]): a package
/// manager's own artefact ([`MANAGER_ARTEFACTS`]) is removed; a hidden path
/// (install state and caches such as `.yarn/` or `.pnp.cjs`) is added to the
/// worktree's local git exclude, so a checkpoint commit never sweeps it up;
/// anything else is only listed — the install may run in the background
/// while the worker writes, and a worker's new file must never be hidden
/// from its commit (the checkpoint already sets aside files no tool wrote).
/// Each is listed in the log and in `project`'s notes. Nothing that existed
/// before the install, and nothing tracked, is ever removed.
fn tidy_install_leftovers(
    worktree: &Path,
    before: &BTreeSet<String>,
    log: &Path,
    project: &mut ProjectReport,
) {
    let Some(after) = untracked_paths(worktree) else {
        return;
    };
    let mut exclude: Vec<String> = Vec::new();
    let mut left: Vec<String> = Vec::new();
    for rel in after.difference(before) {
        let path = worktree.join(rel.trim_end_matches('/'));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let artefact = !rel.ends_with('/') && MANAGER_ARTEFACTS.contains(&name.as_str());
        if artefact && path.is_file() && fs::remove_file(&path).is_ok() {
            append_log(
                log,
                &format!("[permagent] removed `{rel}`: the install created it in the worktree\n"),
            );
            project.notes.push(format!(
                "the install created `{rel}` in the worktree (the package manager's own file); \
                 the host removed it"
            ));
        } else if rel.split('/').any(|part| part.starts_with('.')) {
            exclude.push(rel.clone());
        } else {
            left.push(rel.clone());
        }
    }
    if !left.is_empty() {
        let listed = left
            .iter()
            .map(|rel| format!("`{rel}`"))
            .collect::<Vec<_>>()
            .join(", ");
        append_log(
            log,
            &format!(
                "[permagent] new while the install ran, left in place: {listed} (created by the \
                 install or by the worker)\n"
            ),
        );
        project.notes.push(format!(
            "{listed} appeared in the worktree while the install ran; if you did not create it, \
             leave it out of your changes"
        ));
    }
    if exclude.is_empty() {
        return;
    }
    let patterns: Vec<String> = exclude.iter().map(|rel| format!("/{rel}")).collect();
    let pattern_refs: Vec<&str> = patterns.iter().map(String::as_str).collect();
    let listed = exclude
        .iter()
        .map(|rel| format!("`{rel}`"))
        .collect::<Vec<_>>()
        .join(", ");
    match install_env_excludes(worktree, &pattern_refs) {
        Ok(()) => {
            append_log(
                log,
                &format!(
                    "[permagent] the install created {listed} in the worktree; excluded from git\n"
                ),
            );
            project.notes.push(format!(
                "the install created {listed} in the worktree; the host added it to the \
                 worktree's local git exclude, so it is never committed"
            ));
        }
        Err(e) => {
            append_log(
                log,
                &format!(
                    "[permagent] the install created {listed} in the worktree; excluding it \
                     failed: {e}\n"
                ),
            );
            project.notes.push(format!(
                "the install created {listed} in the worktree and the host could not exclude \
                 it from git; do not commit it"
            ));
        }
    }
}

/// Run one plan. `on_activate` is called the moment the plan's environment
/// exists (the venv step succeeded, or `node_modules` is in place), so the
/// shell can use it before the rest of the install finishes.
// Modern clang promotes this legacy C diagnostic to an error. Retry only
// the observed diagnostic, preserving all other errors and official constraints.
fn compiler_compat_retry(cmd: &Cmd, output: &str) -> Option<Cmd> {
    if !output.contains("error: incompatible function pointer types")
        || !output.contains("[-Wincompatible-function-pointer-types]")
        || !output.contains("clang")
    {
        return None;
    }
    let mut retry = cmd.clone();
    let flag = "-Wno-error=incompatible-function-pointer-types";
    let old = retry
        .env
        .iter()
        .rev()
        .find(|(k, _)| k == "CFLAGS")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| std::env::var("CFLAGS").unwrap_or_default());
    if old.split_whitespace().any(|value| value == flag) {
        return None;
    }
    retry.env.retain(|(k, _)| k != "CFLAGS");
    retry
        .env
        .push(("CFLAGS".into(), format!("{old} {flag}").trim().to_string()));
    Some(retry)
}

fn execute_plan(
    plan: &Plan,
    runner: &dyn EnvRunner,
    log: &Path,
    deadline: Instant,
    timeout: Duration,
    on_activate: &mut dyn FnMut(&Activation),
) -> ProjectReport {
    let mut report = project_report_for(plan);
    if let Some(reason) = &plan.blocked {
        report.outcome = ProjectOutcome::Blocked(reason.clone());
        return report;
    }
    if let Some(present) = &plan.already_present {
        report.outcome = ProjectOutcome::AlreadyPresent(present.clone());
        report.activated = true;
        on_activate(&plan.activation);
        return report;
    }
    for note in &plan.notes {
        append_log(
            log,
            &format!(
                "[permagent] {} at {}: {note}\n",
                plan.ecosystem.label(),
                plan.rel
            ),
        );
    }
    if Instant::now() >= deadline {
        report.outcome = ProjectOutcome::NotAttempted(format!(
            "the bootstrap's {} s time cap was used up by an earlier project",
            timeout.as_secs()
        ));
        return report;
    }
    // The bootstrap is held to the same host-install rules as the worker.
    for step in &plan.steps {
        for attempt in &step.attempts {
            if let Some(denial) =
                crate::security::write_jail::host_install_violation(&attempt.display())
            {
                report.outcome = ProjectOutcome::Blocked(format!(
                    "the planned command `{}` breaks the host-install policy ({})",
                    attempt.display(),
                    denial.rule_id
                ));
                return report;
            }
        }
    }
    for dir in &plan.fresh_dirs {
        let _ = fs::remove_dir_all(dir);
    }

    let mut succeeded: BTreeSet<usize> = BTreeSet::new();
    let mut failure: Option<ProjectOutcome> = None;
    let mut fell_back = false;
    let mut legacy_attempted = false;
    let mut followup_constraints: Option<PythonInstallConstraints> = None;
    let mut compiler_flags: Option<String> = None;
    // Q2b: packages whose build scripts the manager held back for approval
    // (`Some` once an install ended that way).
    let mut held_builds: Option<Vec<String>> = None;
    'steps: for (index, step) in plan.steps.iter().enumerate() {
        if held_builds.is_some() && !step.required {
            // An incomplete install is never stored for reuse.
            append_log(
                log,
                &format!(
                    "[permagent] skipped \"{}\": the install is incomplete\n",
                    step.label
                ),
            );
            continue;
        }
        if let Some(probe) = &step.skip_if {
            if runner.probe(probe).is_some() {
                succeeded.insert(index);
                if plan.activation_after == Some(index) {
                    on_activate(&plan.activation);
                }
                continue;
            }
        }
        let mut last_command = String::new();
        let mut ok = false;
        let step_log_start = fs::metadata(log).map_or(0, |m| m.len());
        for (attempt_index, attempt) in step.attempts.iter().enumerate() {
            // A cache hit that had to fall back (the offline install or the
            // clone failed) is not a reuse; the brief must not claim one.
            fell_back |= attempt_index > 0;
            if attempt_index > 0 {
                for dir in &plan.retry_clears {
                    let _ = fs::remove_dir_all(dir);
                }
            }
            let mut attempt = followup_constraints
                .as_ref()
                .map_or_else(|| attempt.clone(), |constraints| constraints.apply(attempt));
            if let Some(flags) = &compiler_flags {
                attempt.env.retain(|(key, _)| key != "CFLAGS");
                attempt.env.push(("CFLAGS".into(), flags.clone()));
            }
            last_command = attempt.display();
            report.commands_run.push(last_command.clone());
            append_log(
                log,
                &format!(
                    "\n$ {} (in {})\n",
                    last_command,
                    attempt.cwd.to_string_lossy()
                ),
            );
            let log_start = fs::metadata(log).map_or(0, |m| m.len());
            match runner.run(&attempt, log, deadline) {
                CmdResult::Ok => {
                    if plan
                        .legacy
                        .as_ref()
                        .is_some_and(|legacy| legacy.install_step == index)
                        && plan.attempt_notes.iter().any(|(command, note)| {
                            command == &last_command && note == LEGACY_BUILD_NOTE
                        })
                    {
                        let file = attempt
                            .argv
                            .windows(2)
                            .find(|args| args[0] == "--build-constraint")
                            .map(|args| args[1].clone())
                            .or_else(|| {
                                attempt
                                    .env
                                    .iter()
                                    .rev()
                                    .find(|(key, _)| key == "PIP_CONSTRAINT")
                                    .map(|(_, value)| value.clone())
                            });
                        followup_constraints = file.map(PythonInstallConstraints::Build);
                    }
                    // Some manager versions hold build scripts back and still
                    // exit 0 (pnpm 10 warns): the same warning applies.
                    if let Some(packages) = build_approval_held_after(plan, log, log_start) {
                        held_builds = Some(packages);
                    }
                    ok = true;
                    break;
                }
                CmdResult::TimedOut => {
                    append_log(log, "[permagent] time cap reached; command killed\n");
                    failure = Some(ProjectOutcome::TimedOut {
                        step: step.label.clone(),
                        log_tail: log_tail(log),
                    });
                    break 'steps;
                }
                CmdResult::Failed(code) => {
                    append_log(
                        log,
                        &format!(
                            "[permagent] exited with {}\n",
                            code.map_or("a signal".to_string(), |c| format!("status {c}"))
                        ),
                    );
                    let output = log_since(log, log_start);
                    if plan.ecosystem == Ecosystem::Python {
                        if let Some(retry) = compiler_compat_retry(&attempt, &output) {
                            append_log(
                                log,
                                "[permagent] retrying observed clang diagnostic as a warning\n",
                            );
                            report.commands_run.push(retry.display());
                            if run_logged(runner, &retry, log, deadline).0 {
                                compiler_flags = retry
                                    .env
                                    .iter()
                                    .find(|(k, _)| k == "CFLAGS")
                                    .map(|(_, v)| v.clone());
                                report.notes.push("legacy C build required -Wno-error=incompatible-function-pointer-types".into());
                                ok = true;
                                break;
                            }
                        }
                    }
                    if plan.ecosystem == Ecosystem::Python
                        && output.contains("LookupError")
                        && output.contains("unable to detect version")
                        && !attempt
                            .env
                            .iter()
                            .any(|(key, _)| key == "SETUPTOOLS_SCM_PRETEND_VERSION")
                    {
                        let mut retry = attempt.clone();
                        let scm = scm_pretend_env(&retry.cwd, None);
                        append_log(
                            log,
                            &format!(
                                "[permagent] SCM LookupError retry: {}\n",
                                scm.iter()
                                    .map(|(k, v)| format!("{k}={v}"))
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            ),
                        );
                        retry.env.extend(scm);
                        report.commands_run.push(retry.display());
                        if run_logged(runner, &retry, log, deadline).0 {
                            ok = true;
                            break;
                        }
                    }
                    // Q2b: the packages are in place and only dependency
                    // build scripts await approval — usable, with a warning.
                    // The host never approves them itself.
                    if let Some(packages) = build_approval_held_after(plan, log, log_start) {
                        append_log(
                            log,
                            &format!(
                                "[permagent] the dependencies were installed, but the build \
                                 scripts of {} were not run (they need approval, which the host \
                                 does not give); the environment is usable, with a warning\n",
                                held_list(&packages)
                            ),
                        );
                        held_builds = Some(packages);
                        ok = true;
                        break;
                    }
                }
                CmdResult::SpawnError(e) => append_log(log, &format!("[permagent] {e}\n")),
            }
        }
        // Lane E2a: the install failed with a legacy-environment signature
        // (no `pkg_resources`, a missing `_version`…): one more install with
        // the pins that signature implies, before the step counts as failed.
        if !ok && step.required {
            if let Some(legacy) = plan.legacy.as_ref().filter(|l| l.install_step == index) {
                let seed = log_since(log, step_log_start);
                if !legacy_findings(&seed).is_empty() {
                    legacy_attempted = true;
                    let repaired =
                        legacy_repair(legacy, runner, log, deadline, seed, false, &mut report);
                    ok = repaired.installed;
                    if ok {
                        followup_constraints = repaired.followup_constraints;
                    }
                }
            }
        }
        if ok {
            for (command, note) in &plan.attempt_notes {
                if *command == last_command {
                    report.notes.push(note.clone());
                }
            }
            if let Some(fallback) = plan
                .fallback
                .as_ref()
                .filter(|fallback| fallback.command == last_command)
            {
                report.install_summary = fallback.install_summary.clone();
                report.test_command = fallback.test_command.clone();
                report.notes.push(fallback.note.clone());
            }
            succeeded.insert(index);
            if plan.activation_after == Some(index) {
                // The environment exists: publish it now, before the rest of
                // the install finishes.
                on_activate(&plan.activation);
            }
        } else if step.required {
            failure = Some(ProjectOutcome::Failed {
                step: step.label.clone(),
                command: last_command,
                log_tail: log_tail(log),
            });
            break;
        } else {
            report
                .notes
                .push(format!("optional step \"{}\" did not succeed", step.label));
        }
    }

    // Lane E2a: the install worked, but the project does not import on
    // today's tooling. Probe once; repair only on a known signature.
    if failure.is_none() && !legacy_attempted {
        if let Some(legacy) = plan.legacy.as_ref() {
            if let (Some(name), true) = (
                &legacy.import_name,
                succeeded.contains(&legacy.install_step),
            ) {
                let probe = Cmd::new(
                    vec![legacy.vpy.clone(), "-c".into(), format!("import {name}")],
                    &legacy.dir,
                    &legacy.env,
                );
                let (imported, out) = run_logged(runner, &probe, log, deadline);
                if !imported && !legacy_findings(&out).is_empty() {
                    legacy_repair(legacy, runner, log, deadline, out, true, &mut report);
                }
            }
        }
    }

    report.activated = plan
        .activation_after
        .is_none_or(|index| succeeded.contains(&index));
    match failure {
        Some(outcome) => report.outcome = outcome,
        None => {
            if plan.activation_after.is_none() {
                on_activate(&plan.activation);
            }
            if let Some(packages) = &held_builds {
                report.warnings.push(format!(
                    "the package manager installed the dependencies but did not run the build \
                     scripts of {} — it wants them approved first, and the host does not \
                     approve third-party install scripts",
                    held_list(packages)
                ));
                report.notes.push(
                    "packages with native parts (compiled add-ons, binaries an install script \
                     downloads) may not work; do not approve or run their build scripts \
                     yourself — if something fails because of one, say so in your report"
                        .to_string(),
                );
            } else if let Some(marker) = &plan.marker {
                if let Some(parent) = marker.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(
                    marker,
                    serde_json::json!({
                        "cache_key": plan.cache_key,
                        "runtime": plan.runtime,
                        "install": report.install_summary,
                    })
                    .to_string(),
                );
            }
            report.outcome = if plan.cache_hit && !fell_back && held_builds.is_none() {
                ProjectOutcome::Reused
            } else {
                ProjectOutcome::Prepared
            };
        }
    }
    report
}

/// K1: detect, plan and prepare `worktree`'s environment, synchronously (both
/// halves). Never fails: every problem ends up in the returned report (and so
/// in the brief). The engines use [`bootstrap_worktree`], which runs the
/// install half in the background.
pub fn bootstrap_with(
    worktree: &Path,
    run_id: &str,
    layout: &EnvLayout,
    runner: &dyn EnvRunner,
    options: BootstrapOptions,
) -> EnvironmentReport {
    let planned = plan_bootstrap(worktree, run_id, layout, runner, options);
    run_installs(planned, run_id, layout, runner)
}

/// K1, fast half: detection, plans (interpreter/runtime probes and the cache
/// lookup), git excludes, the hardening activation and the stamps cleanup
/// reads. Nothing is installed here.
pub fn plan_bootstrap(
    worktree: &Path,
    run_id: &str,
    layout: &EnvLayout,
    runner: &dyn EnvRunner,
    options: BootstrapOptions,
) -> PlannedBootstrap {
    let run_dir = layout.run_dir(run_id);
    let scratch_dir = layout.scratch_dir(run_id);
    let log_path = layout.log_path(run_id);
    let _ = fs::create_dir_all(&scratch_dir);
    let _ = fs::remove_file(layout.ready_marker(run_id));
    let _ = fs::write(
        layout.worktree_stamp(run_id),
        worktree.to_string_lossy().as_bytes(),
    );
    // The shell is hardened from the first moment, whatever happens next.
    publish_activation(layout, run_id, &Activation::default());
    let mut report = EnvironmentReport {
        state: ReportState::Ran,
        projects: Vec::new(),
        toolchain_only: Vec::new(),
        scratch_dir,
        log_path: log_path.clone(),
        ready_marker: layout.ready_marker(run_id),
        timeout: options.timeout,
    };
    let mut plans = Vec::new();

    let projects = detect(worktree);
    if let BootstrapPolicy::Skip(reason) = options.policy {
        write_ready_marker(layout, run_id, &format!("skipped: {reason}"));
        report.state = ReportState::Skipped(reason);
    } else if projects.is_empty() {
        write_ready_marker(layout, run_id, "ok");
        report.state = ReportState::NothingDetected;
    } else {
        let ctx = PlanContext {
            worktree,
            run_id,
            layout,
            runner,
        };
        for project in &projects {
            match spec_for(project.ecosystem).and_then(|spec| spec.planner) {
                Some(planner) => plans.push(planner(&ctx, project)),
                None => report
                    .toolchain_only
                    .push((project.ecosystem, project.rel.clone())),
            }
        }
        let mut excludes: Vec<&str> = Vec::new();
        for plan in &plans {
            for pattern in &plan.excludes {
                if !excludes.contains(pattern) {
                    excludes.push(*pattern);
                }
            }
        }
        if let Err(e) = install_env_excludes(worktree, &excludes) {
            tracing::warn!(
                worktree = %worktree.display(),
                "could not exclude worker-environment paths from the worktree's git status: {e}"
            );
        }
        let _ = fs::create_dir_all(&run_dir);
        append_log(
            &log_path,
            &format!(
                "[permagent] bootstrapping {} (run {run_id})\n",
                worktree.display()
            ),
        );
        if plans.is_empty() {
            write_ready_marker(layout, run_id, "ok");
        }
        // A long-lived external process gets its environment once, at spawn:
        // give it the planned PATH now (entries that do not exist yet become
        // live when the install creates them). See [`process_activation`].
        let mut planned = Activation::default();
        for plan in plans.iter().filter(|p| p.blocked.is_none()) {
            planned.merge(&plan.activation);
        }
        planned.merge(&Activation {
            path_prepend: Vec::new(),
            env: hardening_env(layout),
        });
        if let Ok(text) = serde_json::to_string_pretty(&planned) {
            let _ = fs::write(layout.planned_activation_path(run_id), text);
        }
    }
    // M4: a final state (skipped, nothing detected, nothing to plan) is
    // summarised now; an install writes its summary when it finishes.
    if plans.is_empty() || report.state != ReportState::Ran {
        write_summary(layout, run_id, &report);
    }
    PlannedBootstrap {
        report,
        plans,
        deadline_budget: options.timeout,
        worktree: worktree.to_path_buf(),
    }
}

/// K1, slow half: run the planned installs, publishing each environment's
/// activation the moment it exists (before the rest of its install
/// finishes), then write the ready marker. Returns the final report.
pub fn run_installs(
    planned: PlannedBootstrap,
    run_id: &str,
    layout: &EnvLayout,
    runner: &dyn EnvRunner,
) -> EnvironmentReport {
    let PlannedBootstrap {
        mut report,
        plans,
        deadline_budget,
        worktree,
    } = planned;
    if report.state != ReportState::Ran || plans.is_empty() {
        return report;
    }
    let deadline = Instant::now() + deadline_budget;
    let mut activation = Activation::default();
    for plan in &plans {
        // Q2c: what is untracked before this install, to tell what it leaves.
        let before = (plan.blocked.is_none() && plan.already_present.is_none())
            .then(|| untracked_paths(&worktree))
            .flatten();
        let mut project = {
            let mut publish = |ready: &Activation| {
                activation.merge(ready);
                publish_activation(layout, run_id, &activation);
            };
            execute_plan(
                plan,
                runner,
                &report.log_path,
                deadline,
                deadline_budget,
                &mut publish,
            )
        };
        if let Some(before) = &before {
            tidy_install_leftovers(&worktree, before, &report.log_path, &mut project);
        }
        for warning in &project.warnings {
            append_log(
                &report.log_path,
                &format!(
                    "[permagent] warning: {} at {}: {warning}\n",
                    project.ecosystem.label(),
                    project.rel
                ),
            );
        }
        report.projects.push(project);
    }
    let failures: Vec<String> = report
        .projects
        .iter()
        .filter(|p| !p.outcome.is_ready())
        .map(|p| {
            format!(
                "{} at {}: {}",
                p.ecosystem.label(),
                p.rel,
                p.outcome.short()
            )
        })
        .collect();
    let marker = if failures.is_empty() {
        "ok".to_string()
    } else {
        format!(
            "failed: {} (see {})",
            failures.join("; "),
            report.log_path.display()
        )
    };
    append_log(
        &report.log_path,
        &format!("[permagent] env-ready: {marker}\n"),
    );
    write_ready_marker(layout, run_id, &marker);
    write_summary(layout, run_id, &report);
    report
}

/// Default time the engine waits for the install before starting the worker
/// anyway (a cache hit normally finishes well inside it).
pub const DEFAULT_BOOTSTRAP_WAIT_SECS: u64 = 8;
/// Config key (or env var) overriding [`DEFAULT_BOOTSTRAP_WAIT_SECS`].
pub const BOOTSTRAP_WAIT_KEY: &str = "PERMAGENT_WORKER_ENV_WAIT_SECS";
/// Config key (or env var): the shared caches' size cap in GiB.
pub const CACHE_MAX_GIB_KEY: &str = "PERMAGENT_WORKER_ENV_CACHE_MAX_GIB";
/// Conservative default: this machine runs short of disk.
pub const DEFAULT_CACHE_MAX_GIB: f64 = 5.0;

/// K1 follow-up: plan synchronously (fast), start the installs on a detached
/// blocking task the caller never awaits, and wait at most `wait` for them.
/// Done in time (a cache hit, usually): the final report. Otherwise: the
/// pending report, whose brief tells the worker to wait for the ready
/// marker. The detached task runs the cache cleanup after the install.
pub async fn bootstrap_detached(
    worktree: PathBuf,
    run_id: String,
    layout: EnvLayout,
    runner: Arc<dyn EnvRunner>,
    options: BootstrapOptions,
    wait: Duration,
    cache_max_bytes: u64,
) -> EnvironmentReport {
    let plan_inputs = (
        worktree.clone(),
        run_id.clone(),
        layout.clone(),
        Arc::clone(&runner),
    );
    let planned = tokio::task::spawn_blocking(move || {
        let (worktree, run_id, layout, runner) = plan_inputs;
        plan_bootstrap(&worktree, &run_id, &layout, runner.as_ref(), options)
    })
    .await;
    let planned = match planned {
        Ok(planned) => planned,
        Err(e) => {
            write_ready_marker(&layout, &run_id, &format!("failed: planning stopped: {e}"));
            return EnvironmentReport {
                state: ReportState::Skipped(format!("the bootstrap task failed: {e}")),
                projects: Vec::new(),
                toolchain_only: Vec::new(),
                scratch_dir: layout.scratch_dir(&run_id),
                log_path: layout.log_path(&run_id),
                ready_marker: layout.ready_marker(&run_id),
                timeout: Duration::from_secs(DEFAULT_BOOTSTRAP_TIMEOUT_SECS),
            };
        }
    };
    let keep = planned.cache_keys();
    if planned.is_final() {
        let report = planned.report.clone();
        // Detached: cleanup never delays a dispatch.
        drop(tokio::task::spawn_blocking(move || {
            cleanup_worker_env(&layout, SystemTime::now(), cache_max_bytes, &run_id, &keep);
        }));
        return report;
    }
    let pending = planned.pending_report();
    write_summary(&layout, &run_id, &pending);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let install_layout = layout.clone();
    let install_run = run_id.clone();
    // Detached: the JoinHandle is dropped, so the install keeps running after
    // this function returns and the worker starts.
    drop(tokio::task::spawn_blocking(move || {
        let report = run_installs(planned, &install_run, &install_layout, runner.as_ref());
        let _ = tx.send(report);
        cleanup_worker_env(
            &install_layout,
            SystemTime::now(),
            cache_max_bytes,
            &install_run,
            &keep,
        );
    }));
    match tokio::time::timeout(wait, rx).await {
        Ok(Ok(report)) => report,
        Ok(Err(_)) => {
            write_ready_marker(
                &layout,
                &run_id,
                "failed: the install task stopped unexpectedly",
            );
            pending
        }
        Err(_) => {
            tracing::info!(
                target: "permagentd::brain",
                worktree = %worktree.display(),
                "worker environment still installing; the worker starts now and waits for {}",
                layout.ready_marker(&run_id).display()
            );
            pending
        }
    }
}

// ── Cleanup ───────────────────────────────────────────────────────────────

/// A run directory whose worktree is gone is removed after this long.
const STALE_RUN_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Another run without a ready marker younger than this is still installing.
const IN_PROGRESS_AGE: Duration = Duration::from_secs(60 * 60);
/// Package-manager caches under the root (re-downloadable).
const PACKAGE_CACHES: &[&str] = &[
    "uv-cache",
    "pip-cache",
    "npm-cache",
    "pnpm-store",
    "yarn-cache",
    "corepack",
];

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CleanupSummary {
    pub removed_runs: Vec<String>,
    pub evicted_entries: Vec<String>,
    pub cleared_caches: Vec<String>,
    pub bytes_after: u64,
}

/// Bytes under `path`, never following symlinks.
fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    fs::read_dir(path)
        .map(|rd| rd.filter_map(Result::ok).map(|e| dir_size(&e.path())).sum())
        .unwrap_or(0)
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// Remove `path` only when it is a direct child of `runs/`, `cache/` or the
/// root itself under `layout.root()`. A symlink is unlinked, never followed.
fn remove_inside(layout: &EnvLayout, path: &Path) -> bool {
    let root = layout.root();
    let allowed_parent = path
        .parent()
        .is_some_and(|p| p == root || p == root.join("runs") || p == root.join("cache"));
    if !allowed_parent || path == root || !path.starts_with(root) {
        return false;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || meta.is_file() => {
            fs::remove_file(path).is_ok()
        }
        Ok(_) => fs::remove_dir_all(path).is_ok(),
        Err(_) => false,
    }
}

/// K1 follow-up: bounded cleanup of `worker-env`, and only of it.
/// - `runs/<id>` is removed when its recorded worktree no longer exists and
///   the record is older than 24 h (never the current run; a run with no
///   record is left alone — its worktree cannot be checked).
/// - The shared caches (`cache/<eco>-<key>` entries plus the package
///   managers' caches) are capped at `max_bytes`: least-recently-used entries
///   go first (last use = the entry's `ready.json` mtime, rewritten on every
///   successful use), never one in `keep`; if that is not enough and no other
///   run is mid-install, the package-manager caches go, largest first.
pub fn cleanup_worker_env(
    layout: &EnvLayout,
    now: SystemTime,
    max_bytes: u64,
    current_run: &str,
    keep: &[String],
) -> CleanupSummary {
    let mut summary = CleanupSummary::default();
    let current = sanitize_run_id(current_run);
    let age_of = |path: &Path| modified(path).and_then(|m| now.duration_since(m).ok());

    let mut others_installing = false;
    if let Ok(runs) = fs::read_dir(layout.root().join("runs")) {
        for entry in runs.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == current {
                continue;
            }
            let dir = entry.path();
            let stamp = dir.join("worktree");
            let Ok(target) = fs::read_to_string(&stamp) else {
                continue;
            };
            let age = age_of(&stamp).unwrap_or_default();
            if !dir.join("env-ready").exists() && age < IN_PROGRESS_AGE {
                others_installing = true;
            }
            if !Path::new(target.trim()).exists()
                && age >= STALE_RUN_AGE
                && remove_inside(layout, &dir)
            {
                summary.removed_runs.push(name);
            }
        }
    }

    let mut entries: Vec<(PathBuf, String, u64, SystemTime)> =
        fs::read_dir(layout.root().join("cache"))
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .map(|e| {
                        let path = e.path();
                        let name = e.file_name().to_string_lossy().into_owned();
                        let used = modified(&path.join("ready.json"))
                            .or_else(|| modified(&path))
                            .unwrap_or(SystemTime::UNIX_EPOCH);
                        let size = dir_size(&path);
                        (path, name, size, used)
                    })
                    .collect()
            })
            .unwrap_or_default();
    let mut package: Vec<(PathBuf, String, u64)> = PACKAGE_CACHES
        .iter()
        .map(|name| layout.root().join(name))
        .filter(|path| path.exists())
        .map(|path| {
            let size = dir_size(&path);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            (path, name, size)
        })
        .collect();
    let mut total: u64 =
        entries.iter().map(|e| e.2).sum::<u64>() + package.iter().map(|p| p.2).sum::<u64>();

    entries.sort_by_key(|e| e.3);
    for (path, name, size, _) in &entries {
        if total <= max_bytes {
            break;
        }
        if keep.contains(name) {
            continue;
        }
        if remove_inside(layout, path) {
            total = total.saturating_sub(*size);
            summary.evicted_entries.push(name.clone());
        }
    }
    if total > max_bytes {
        if others_installing {
            tracing::warn!(
                total_bytes = total,
                max_bytes,
                "worker-env caches are over their cap, but another run is installing; \
                 package-manager caches are kept for now"
            );
        } else {
            package.sort_by_key(|a| std::cmp::Reverse(a.2));
            for (path, name, size) in &package {
                if total <= max_bytes {
                    break;
                }
                if remove_inside(layout, path) {
                    total = total.saturating_sub(*size);
                    summary.cleared_caches.push(name.clone());
                }
            }
        }
    }
    summary.bytes_after = total;
    summary
}

/// K1 entry point for the goal engines: reads the config, applies the policy,
/// and runs the bootstrap on a blocking thread with the login-shell PATH.
pub async fn bootstrap_worktree(
    worktree: &Path,
    run_id: &str,
    worker_mode: GooseMode,
) -> EnvironmentReport {
    let config = Config::global();
    let configured = config.get_param::<bool>(BOOTSTRAP_ENABLED_KEY).ok();
    let timeout_secs = config
        .get_param::<u64>(BOOTSTRAP_TIMEOUT_KEY)
        .ok()
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_BOOTSTRAP_TIMEOUT_SECS);
    let mut policy = bootstrap_policy(
        worker_mode,
        configured,
        crate::decisions::process_serves_inbox(),
    );
    // This crate's unit tests dispatch goals on fixture repos; they must never
    // perform a real install unless a test opts in explicitly.
    if cfg!(test) && configured != Some(true) {
        policy = BootstrapPolicy::Skip("real installs are disabled in unit-test builds".into());
    }
    #[cfg(not(windows))]
    let login_path = super::developer::shell::shared_login_path()
        .get()
        .await
        .map(|p| p.to_string());
    #[cfg(windows)]
    let login_path: Option<String> = None;
    let wait_secs = config
        .get_param::<u64>(BOOTSTRAP_WAIT_KEY)
        .unwrap_or(DEFAULT_BOOTSTRAP_WAIT_SECS);
    let max_gib = config
        .get_param::<f64>(CACHE_MAX_GIB_KEY)
        .ok()
        .filter(|gib| gib.is_finite() && *gib > 0.0)
        .unwrap_or(DEFAULT_CACHE_MAX_GIB);
    let timeout = Duration::from_secs(timeout_secs);
    let started = Instant::now();
    let report = bootstrap_detached(
        worktree.to_path_buf(),
        run_id.to_string(),
        EnvLayout::from_state_root(),
        Arc::new(SystemRunner { path: login_path }),
        BootstrapOptions { timeout, policy },
        Duration::from_secs(wait_secs),
        (max_gib * 1024.0 * 1024.0 * 1024.0) as u64,
    )
    .await;
    tracing::info!(
        target: "permagentd::brain",
        worktree = %worktree.display(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        installing = report.state == ReportState::Installing,
        projects = report.projects.len(),
        "worker environment bootstrap returned to the engine"
    );
    report
}

impl ProjectReport {
    fn heading(&self) -> String {
        let what = self
            .runtime
            .clone()
            .unwrap_or_else(|| self.ecosystem.label().to_string());
        format!("{what} project at `{}`", self.rel)
    }

    fn uses_line(&self) -> String {
        match (self.ecosystem, &self.environment_path) {
            (Ecosystem::Python, Some(venv)) => format!(
                "`python`, `pip` and `pytest` on your PATH are this virtualenv's ({}); \
                 `pip install <pkg>` installs into it",
                venv.display()
            ),
            (Ecosystem::Node, Some(modules)) => {
                format!("`{}/.bin` is on your PATH", modules.display())
            }
            _ => String::new(),
        }
    }

    fn render(&self) -> String {
        let mut out = String::new();
        let test = self
            .test_command
            .as_ref()
            .map(|t| format!(" Tests run here with `{t}`."))
            .unwrap_or_default();
        match &self.outcome {
            ProjectOutcome::Prepared | ProjectOutcome::Reused => {
                let how = if self.outcome == ProjectOutcome::Reused {
                    "reused from the harness cache (nothing downloaded or rebuilt)"
                } else {
                    "freshly installed"
                };
                out.push_str(&format!(
                    "\n- {}: prepared with {}, {how}. {}.{test}",
                    self.heading(),
                    self.install_summary,
                    self.uses_line()
                ));
            }
            ProjectOutcome::AlreadyPresent(what) => {
                out.push_str(&format!("\n- {}: {what}.{test}", self.heading()));
            }
            ProjectOutcome::Failed {
                step,
                command,
                log_tail,
            } => {
                out.push_str(&format!(
                    "\n- {}: environment setup FAILED at \"{step}\" (last command: `{command}`). \
                     Last lines of the log:\n```\n{log_tail}\n```",
                    self.heading()
                ));
                out.push_str(&self.failure_meaning());
            }
            ProjectOutcome::TimedOut { step, log_tail } => {
                out.push_str(&format!(
                    "\n- {}: environment setup did not finish within the bootstrap's time cap \
                     (stopped during \"{step}\"). Last lines of the log:\n```\n{log_tail}\n```",
                    self.heading()
                ));
                out.push_str(&self.failure_meaning());
            }
            ProjectOutcome::Blocked(reason) | ProjectOutcome::NotAttempted(reason) => {
                out.push_str(&format!("\n- {}: not prepared — {reason}.", self.heading()));
                out.push_str(&self.failure_meaning());
            }
            ProjectOutcome::Pending => {
                let uses = self.uses_line();
                out.push_str(&format!(
                    "\n- {}: being installed now with {}. Once it is ready, {}.{test}",
                    self.heading(),
                    self.install_summary,
                    if uses.is_empty() {
                        "it is on your PATH".to_string()
                    } else {
                        uses
                    }
                ));
            }
        }
        for warning in &self.warnings {
            out.push_str(&format!("\n  Warning: {warning}."));
        }
        for note in &self.notes {
            out.push_str(&format!("\n  Note: {note}."));
        }
        out
    }

    fn failure_meaning(&self) -> String {
        let mut out = String::from(
            "\n  What this means: the project's dependencies may be missing, so its tests may \
             not be runnable here.",
        );
        if self.activated {
            if let (Ecosystem::Python, Some(venv)) = (self.ecosystem, &self.environment_path) {
                out.push_str(&format!(
                    " The virtualenv {} exists and is first on your PATH: install a missing \
                     package into it with `pip install <pkg>`.",
                    venv.display()
                ));
            }
        }
        out.push_str(
            " Never install anything outside the environment. If you cannot run the code, \
             say so plainly in your report; a syntax or import check is not a test.",
        );
        out
    }
}

impl EnvironmentReport {
    /// True when the root Node project's `node_modules` is ready or being
    /// installed by the host (so the older "run `npm ci` yourself" preflight
    /// must not be added — two installs would race).
    pub fn node_ready(&self) -> bool {
        self.projects.iter().any(|p| {
            p.ecosystem == Ecosystem::Node
                && p.rel == "."
                && (p.outcome.is_ready() || p.outcome == ProjectOutcome::Pending)
        })
    }

    /// 2026-09-29 (M4): a few plain lines on what was prepared — interpreter,
    /// what installed, what failed — persisted for the next attempt's brief
    /// ([`read_environment_summary`]). No log tails, no instructions.
    pub fn summary(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        match &self.state {
            ReportState::Skipped(reason) => {
                lines.push(format!("No environment was prepared: {reason}."))
            }
            ReportState::NothingDetected => lines.push(
                "No Python or Node project manifest was found; only the toolchains already on \
                 PATH were available."
                    .to_string(),
            ),
            ReportState::Installing => lines.push(
                "The install was still running in the background when the worker started."
                    .to_string(),
            ),
            ReportState::Ran => {}
        }
        for (ecosystem, rel) in &self.toolchain_only {
            lines.push(format!(
                "{} project at `{rel}`: toolchain only, nothing to install.",
                ecosystem.label()
            ));
        }
        for project in &self.projects {
            let mut line = format!(
                "{}: {} (install: {})",
                project.heading(),
                project.outcome.short(),
                project.install_summary
            );
            if let (true, Some(env)) = (project.activated, &project.environment_path) {
                line.push_str(&format!("; environment {} first on PATH", env.display()));
                if project.ecosystem == Ecosystem::Python {
                    line.push_str(" (its `python`, `pip` and `pytest`)");
                }
            }
            if let Some(test) = &project.test_command {
                line.push_str(&format!("; tests run with `{test}`"));
            }
            for warning in &project.warnings {
                line.push_str(&format!("; warning: {warning}"));
            }
            line.push('.');
            lines.push(line);
        }
        lines.join("\n")
    }

    /// K3: the brief's ENVIRONMENT section (placed before the codebase map).
    pub fn brief_section(&self) -> String {
        self.brief_section_for(None)
    }

    /// 2026-09-29 (M2): [`Self::brief_section`] for a goal whose likely files
    /// are in `relevant` ecosystems: a project of another ecosystem is named
    /// in one line and not described, so a Python change is never told how
    /// to install (or repair) the repository's Node tooling. `None` (nothing
    /// known about the goal's files yet) describes every project.
    pub fn brief_section_for(&self, relevant: Option<&BTreeSet<Ecosystem>>) -> String {
        let is_relevant =
            |ecosystem: Ecosystem| relevant.is_none_or(|set| set.contains(&ecosystem));
        let mut out = String::from("ENVIRONMENT (prepared by the host for this worktree):");
        match &self.state {
            ReportState::Skipped(reason) => out.push_str(&format!(
                "\n- No environment was prepared: {reason}. The project's dependencies are NOT \
                 installed; you have only the toolchains already on PATH, so the project's \
                 tests may not be runnable here. Do not install packages outside the worktree \
                 to work around that; if you cannot run the code, say so in your report."
            )),
            ReportState::NothingDetected => out.push_str(
                "\n- No Python or Node project manifest was found at the worktree root or one \
                 level below it, so nothing was installed. Use the toolchains already on PATH.",
            ),
            ReportState::Installing => out.push_str(&format!(
                "\n- STILL INSTALLING: the environment below is being installed in the \
                 background (time cap {} s); log: {}. Meanwhile, read the code relevant to the \
                 task (the codebase map's \"Start here\" files, when a map is given). Before running tests or the project's code, \
                 wait for {} to exist (`cat` it): `ok` means ready, `failed: <reason>` names \
                 only the project(s) whose install did not finish (see the log); every other \
                 project is ready and still goes on your PATH, so a failed Node install does \
                 not stop you running a Python project's code and tests. Do not start a \
                 second install of the same dependencies.",
                self.timeout.as_secs(),
                self.log_path.display(),
                self.ready_marker.display()
            )),
            ReportState::Ran => {}
        }
        for (ecosystem, rel) in &self.toolchain_only {
            out.push_str(&format!(
                "\n- {} project at `{rel}`: nothing to prepare; its own toolchain is used as-is.",
                ecosystem.label()
            ));
        }
        for project in &self.projects {
            if is_relevant(project.ecosystem) {
                out.push_str(&project.render());
            } else {
                out.push_str(&format!(
                    "\n- {}: not described here — this goal's changes are not {} files, so \
                     nothing in it needs this project's tooling or its tests.",
                    project.heading(),
                    project.ecosystem.label()
                ));
            }
        }
        out.push_str(
            "\n- Install rules: packages go only into this environment. `pip install --user`, \
             `--break-system-packages`, `sudo`, global npm/pnpm/yarn installs, `brew install` \
             and `gem install` without a local path are refused. Packages in the user's own \
             Python site-packages are hidden on purpose (PYTHONNOUSERSITE=1).",
        );
        out.push_str(&format!(
            "\n- Scratch directory, outside the worktree: {} — already created, and set as \
             ${} in every shell command. It is the one place besides the worktree you may \
             write. Put reproduction scripts, throwaway tests and notes here (for example \
             `${}/repro.py`), never in the repository. For multi-step repo inspection, \
             batch validation, or custom codemods, write a short executable helper script \
             into `${}/tools/` (already on PATH) and run it in one turn instead of many \
             sequential shell/read calls.",
            self.scratch_dir.display(),
            SCRATCH_ENV,
            SCRATCH_ENV,
            SCRATCH_ENV
        ));
        if self.state == ReportState::Ran {
            out.push_str(&format!(
                "\n- Bootstrap log: {} (ready marker: {})",
                self.log_path.display(),
                self.ready_marker.display()
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn h8_git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// H8: a setuptools_scm-shaped package whose import needs a generated,
    /// git-ignored `_version.py`; the seed checkout gets the generated
    /// files, never the environment, caches or the worker's own new files.
    #[test]
    fn h8_generated_ignored_files_are_mirrored_into_the_seed_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let worker = tmp.path().join("worker");
        fs::create_dir_all(worker.join("src/pkg")).unwrap();
        h8_git(&worker, &["init", "-q"]);
        h8_git(&worker, &["config", "user.email", "t@t.t"]);
        h8_git(&worker, &["config", "user.name", "t"]);
        fs::write(
            worker.join(".gitignore"),
            "src/pkg/_version.py\n*.so\nnode_modules/\n.venv/\nenvx/\nbuild/\n__pycache__/\n",
        )
        .unwrap();
        fs::write(
            worker.join("src/pkg/__init__.py"),
            "from ._version import version\n",
        )
        .unwrap();
        h8_git(&worker, &["add", "-A"]);
        h8_git(&worker, &["commit", "-q", "-m", "seed"]);
        // What the bootstrap generated in the source tree.
        fs::write(worker.join("src/pkg/_version.py"), "version = '1.0'\n").unwrap();
        fs::write(worker.join("src/pkg/_speedups.so"), b"\x7fELF").unwrap();
        // Environment, dependency tree, build scratch and caches.
        fs::create_dir_all(worker.join(".venv/lib")).unwrap();
        fs::write(worker.join(".venv/lib/site.py"), "x").unwrap();
        fs::create_dir_all(worker.join("envx")).unwrap();
        fs::write(worker.join("envx/pyvenv.cfg"), "home = /usr\n").unwrap();
        fs::create_dir_all(worker.join("node_modules/a")).unwrap();
        fs::write(worker.join("node_modules/a/index.js"), "x").unwrap();
        fs::create_dir_all(worker.join("build/lib")).unwrap();
        fs::write(worker.join("build/lib/x.so"), "x").unwrap();
        fs::create_dir_all(worker.join("src/pkg/__pycache__")).unwrap();
        fs::write(worker.join("src/pkg/__pycache__/a.pyc"), "x").unwrap();
        // The worker's own new file (untracked, not ignored) and an edit.
        fs::write(worker.join("src/pkg/new_module.py"), "x = 1\n").unwrap();
        fs::write(worker.join("src/pkg/__init__.py"), "EDITED\n").unwrap();

        let seed = tmp.path().join("seed");
        h8_git(
            &worker,
            &[
                "worktree",
                "add",
                "--detach",
                seed.to_str().unwrap(),
                "HEAD",
            ],
        );
        assert!(!seed.join("src/pkg/_version.py").exists());
        let copied = mirror_generated_files(&worker, &seed);
        assert_eq!(copied, 2);
        assert_eq!(
            fs::read_to_string(seed.join("src/pkg/_version.py")).unwrap(),
            "version = '1.0'\n"
        );
        assert!(seed.join("src/pkg/_speedups.so").is_file());
        for absent in [
            ".venv",
            "envx",
            "node_modules",
            "build",
            "src/pkg/__pycache__",
            "src/pkg/new_module.py",
        ] {
            assert!(!seed.join(absent).exists(), "{absent} was mirrored");
        }
        // The seed's tracked file is the seed's, never the worker's edit.
        assert_eq!(
            fs::read_to_string(seed.join("src/pkg/__init__.py")).unwrap(),
            "from ._version import version\n"
        );
        // Mirrored files are ignored: the seed checkout stays clean.
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&seed)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&status.stdout).trim().is_empty());
        // A second pass copies nothing (never overwrites).
        assert_eq!(mirror_generated_files(&worker, &seed), 0);
    }

    /// GS-1 (2026-11-08): an npm workspace's seed checkout gets a view of each
    /// installed `node_modules`, so `npm run test` there finds its packages,
    /// while a workspace link resolves to the seed's own package, never to the
    /// worker's edits. Removing the checkout leaves the worker's install whole.
    #[cfg(unix)]
    #[test]
    fn seed_checkout_gets_node_modules_views_with_workspace_links_into_the_seed() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let worker = tmp.path().join("worker");
        for dir in ["frontend/src", "backend"] {
            fs::create_dir_all(worker.join(dir)).unwrap();
        }
        h8_git(&worker, &["init", "-q"]);
        h8_git(&worker, &["config", "user.email", "t@t.t"]);
        h8_git(&worker, &["config", "user.name", "t"]);
        fs::write(worker.join(".gitignore"), "node_modules/\n").unwrap();
        fs::write(
            worker.join("package.json"),
            r#"{"workspaces": ["frontend", "backend"]}"#,
        )
        .unwrap();
        fs::write(worker.join("frontend/package.json"), "{}").unwrap();
        fs::write(worker.join("frontend/src/a.js"), "x").unwrap();
        fs::write(worker.join("backend/package.json"), "{}").unwrap();
        fs::write(worker.join("backend/index.js"), "SEED\n").unwrap();
        h8_git(&worker, &["add", "-A"]);
        h8_git(&worker, &["commit", "-q", "-m", "seed"]);
        // What the bootstrap installed: hoisted packages, a scope, the bin
        // links, the workspace's links to its own packages, and a package
        // that stayed in one workspace.
        let modules = worker.join("node_modules");
        fs::create_dir_all(modules.join("vite")).unwrap();
        fs::write(modules.join("vite/index.js"), "VITE\n").unwrap();
        fs::create_dir_all(modules.join("@types/node")).unwrap();
        fs::write(modules.join("@types/node/index.d.ts"), "TYPES\n").unwrap();
        fs::create_dir_all(modules.join(".bin")).unwrap();
        symlink("../vite/index.js", modules.join(".bin/vite")).unwrap();
        symlink("../backend", modules.join("app-backend")).unwrap();
        fs::create_dir_all(worker.join("frontend/node_modules/vitest")).unwrap();
        fs::write(
            worker.join("frontend/node_modules/vitest/index.js"),
            "VITEST\n",
        )
        .unwrap();
        // The worker's edit, and a workspace package the seed does not have.
        fs::write(worker.join("backend/index.js"), "EDITED\n").unwrap();
        fs::create_dir_all(worker.join("tools")).unwrap();
        fs::write(worker.join("tools/package.json"), "{}").unwrap();
        symlink("../tools", modules.join("app-tools")).unwrap();

        let seed = tmp.path().join("seed");
        h8_git(
            &worker,
            &[
                "worktree",
                "add",
                "--detach",
                seed.to_str().unwrap(),
                "HEAD",
            ],
        );
        assert_eq!(link_dependency_dirs(&worker, &seed), 2);
        let view = seed.join("node_modules");
        assert!(fs::symlink_metadata(&view).unwrap().is_dir());
        let read = |rel: &str| fs::read_to_string(seed.join(rel)).unwrap();
        assert_eq!(read("node_modules/vite/index.js"), "VITE\n");
        assert_eq!(read("node_modules/@types/node/index.d.ts"), "TYPES\n");
        assert!(fs::symlink_metadata(view.join("@types")).unwrap().is_dir());
        assert_eq!(read("node_modules/.bin/vite"), "VITE\n");
        assert_eq!(read("frontend/node_modules/vitest/index.js"), "VITEST\n");
        // The workspace link reaches the seed's package, not the worker's edit.
        assert_eq!(read("node_modules/app-backend/index.js"), "SEED\n");
        assert_eq!(
            fs::canonicalize(view.join("app-backend")).unwrap(),
            fs::canonicalize(seed.join("backend")).unwrap()
        );
        // A package only the worker has stays the worker's.
        assert!(view.join("app-tools/package.json").is_file());
        // The views are ignored: the seed checkout stays clean.
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&seed)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&status.stdout).trim().is_empty());
        // A cache a run writes at the view's top stays in the seed.
        fs::create_dir(view.join(".vite")).unwrap();
        assert!(!modules.join(".vite").exists());
        // A second pass changes nothing.
        assert_eq!(link_dependency_dirs(&worker, &seed), 0);
        // Removing the checkout never reaches the worker's install.
        h8_git(
            &worker,
            &["worktree", "remove", "--force", seed.to_str().unwrap()],
        );
        assert!(!seed.exists());
        assert_eq!(
            fs::read_to_string(modules.join("vite/index.js")).unwrap(),
            "VITE\n"
        );
        assert!(modules.join("@types/node/index.d.ts").is_file());
        assert!(worker
            .join("frontend/node_modules/vitest/index.js")
            .is_file());
        assert_eq!(
            fs::read_to_string(worker.join("backend/index.js")).unwrap(),
            "EDITED\n"
        );
    }

    /// Records every command; never installs anything.
    #[derive(Default)]
    struct FakeRunner {
        bins: HashMap<String, PathBuf>,
        probes: HashMap<String, String>,
        needs_pkg_resources: bool,
        /// A command whose display contains one of these fails.
        fail: Vec<String>,
        /// A command whose display contains this times out.
        time_out: Option<String>,
        /// Commands containing "install" sleep this long (a slow install).
        delay: Option<Duration>,
        /// `(activation file, ready marker)` to snapshot when each command runs.
        observe: Option<(PathBuf, PathBuf)>,
        /// Per command: (command, activation file text, marker existed).
        seen: Mutex<Vec<(String, String, bool)>>,
        ran: Mutex<Vec<Cmd>>,
        /// Scripted commands (the first whose `when` the command contains).
        scripts: Vec<Script>,
        /// How many times each script (by `when`) has fired.
        script_hits: Mutex<HashMap<String, usize>>,
    }

    /// What a scripted command does: write `output` to the log, create
    /// `files` (relative to its cwd), exit with `exit` (`None`: success).
    #[derive(Default, Clone)]
    struct Script {
        when: String,
        output: String,
        files: Vec<(String, String)>,
        exit: Option<i32>,
        /// Fire at most this many times (`None`: every time).
        times: Option<usize>,
    }

    impl FakeRunner {
        fn with_bins(bins: &[&str]) -> Self {
            let mut runner = Self::default();
            for bin in bins {
                runner.bins.insert(
                    (*bin).to_string(),
                    PathBuf::from(format!("/fake/bin/{bin}")),
                );
            }
            runner
        }

        fn python(mut self, name: &str, version: &str) -> Self {
            let path = format!("/fake/bin/{name}");
            self.bins.insert(name.to_string(), PathBuf::from(&path));
            self.probes.insert(
                format!("{path} -c {PY_VERSION_SCRIPT}"),
                version.to_string(),
            );
            self
        }

        fn node(mut self, version: &str) -> Self {
            self.bins
                .insert("node".into(), PathBuf::from("/fake/bin/node"));
            self.probes
                .insert("/fake/bin/node --version".into(), version.to_string());
            self
        }

        fn ran(&self) -> Vec<String> {
            self.ran
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.argv.join(" "))
                .collect()
        }
    }

    impl EnvRunner for FakeRunner {
        fn which(&self, bin: &str) -> Option<PathBuf> {
            self.bins.get(bin).cloned()
        }

        fn probe(&self, argv: &[String]) -> Option<String> {
            if argv.iter().any(|arg| arg == PKG_RESOURCES_PROBE) {
                return (!self.needs_pkg_resources).then(String::new);
            }
            self.probes.get(&argv.join(" ")).cloned()
        }

        fn run(&self, cmd: &Cmd, log: &Path, _deadline: Instant) -> CmdResult {
            self.ran.lock().unwrap().push(cmd.clone());
            let shown = cmd.argv.join(" ");
            if let Some((activation, marker)) = &self.observe {
                self.seen.lock().unwrap().push((
                    shown.clone(),
                    fs::read_to_string(activation).unwrap_or_default(),
                    marker.exists(),
                ));
            }
            if let Some(delay) = self.delay.filter(|_| shown.contains("install")) {
                std::thread::sleep(delay);
            }
            let fired = {
                let mut hits = self.script_hits.lock().unwrap();
                self.scripts
                    .iter()
                    .enumerate()
                    .find(|(i, s)| {
                        shown.contains(&s.when)
                            && s.times
                                .is_none_or(|n| hits.get(&i.to_string()).copied().unwrap_or(0) < n)
                    })
                    .map(|(i, s)| {
                        *hits.entry(i.to_string()).or_insert(0) += 1;
                        s.clone()
                    })
            };
            if let Some(script) = fired {
                append_log(log, &script.output);
                for (rel, text) in &script.files {
                    write(&cmd.cwd, rel, text);
                }
                return match script.exit {
                    None => CmdResult::Ok,
                    Some(code) => CmdResult::Failed(Some(code)),
                };
            }
            if self.time_out.as_ref().is_some_and(|t| shown.contains(t)) {
                append_log(log, "Resolving dependencies... still going\n");
                return CmdResult::TimedOut;
            }
            if self.fail.iter().any(|f| shown.contains(f)) {
                append_log(
                    log,
                    "error: Failed to build `oldpkg==0.1`\n  Caused by: Build backend failed\n",
                );
                return CmdResult::Failed(Some(1));
            }
            CmdResult::Ok
        }
    }

    fn options() -> BootstrapOptions {
        BootstrapOptions {
            timeout: Duration::from_secs(DEFAULT_BOOTSTRAP_TIMEOUT_SECS),
            policy: BootstrapPolicy::Allowed,
        }
    }

    fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    const PYPROJECT_WITH_TESTS: &str = "[build-system]\nrequires = [\"setuptools\"]\n\n\
        [project]\nname = \"demo\"\nrequires-python = \">=3.9\"\ndependencies = [\n  \"requests>=2\",\n]\n\n\
        [project.optional-dependencies]\ndocs = [\"sphinx\"]\ntests = [\n  \"pytest>=7\",\n]\n\n\
        [tool.pytest.ini_options]\naddopts = \"-q\"\n";

    #[test]
    fn detects_python_from_each_manifest_type() {
        for (name, text) in [
            ("pyproject.toml", PYPROJECT_WITH_TESTS),
            (
                "setup.py",
                "from setuptools import setup\nsetup(name='x')\n",
            ),
            ("setup.cfg", "[metadata]\nname = x\n"),
            ("requirements-dev.txt", "pytest\n"),
            ("requirements.txt", "requests\n"),
            ("tox.ini", "[tox]\nenvlist = py3\n"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path(), name, text);
            let found = detect(dir.path());
            assert_eq!(found.len(), 1, "{name}: {found:?}");
            assert_eq!(found[0].ecosystem, Ecosystem::Python, "{name}");
            assert_eq!(found[0].rel, ".");
            assert_eq!(found[0].markers, vec![name.to_string()]);
        }
    }

    #[test]
    fn detects_node_only_with_a_lockfile_and_picks_the_manager_from_it() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "package.json", "{}");
        assert!(
            detect(dir.path()).is_empty(),
            "package.json alone is not enough"
        );

        for (lockfile, manager) in [
            ("package-lock.json", NodeManager::Npm),
            ("npm-shrinkwrap.json", NodeManager::Npm),
            ("pnpm-lock.yaml", NodeManager::Pnpm),
            ("yarn.lock", NodeManager::Yarn),
            ("bun.lockb", NodeManager::Bun),
            ("bun.lock", NodeManager::Bun),
        ] {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path(), "package.json", "{}");
            write(dir.path(), lockfile, "");
            let found = detect(dir.path());
            assert_eq!(found.len(), 1, "{lockfile}");
            assert_eq!(found[0].ecosystem, Ecosystem::Node);
            assert_eq!(node_manager_for(dir.path()), Some((manager, lockfile)));
        }

        let berry = tempfile::tempdir().unwrap();
        write(
            berry.path(),
            "package.json",
            r#"{"packageManager":"yarn@4.1.0"}"#,
        );
        write(berry.path(), "yarn.lock", "");
        assert_eq!(
            node_manager_for(berry.path()).map(|(m, _)| m),
            Some(NodeManager::YarnBerry)
        );
    }

    #[test]
    fn detects_a_monorepo_frontend_package_one_level_down() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "README.md", "hi");
        write(dir.path(), "frontend/package.json", "{}");
        write(dir.path(), "frontend/package-lock.json", "{}");
        write(dir.path(), "node_modules/junk/package.json", "{}");
        write(dir.path(), "node_modules/junk/package-lock.json", "{}");
        write(dir.path(), "backend/pyproject.toml", PYPROJECT_WITH_TESTS);
        let found = detect(dir.path());
        let summary: Vec<(Ecosystem, &str)> = found
            .iter()
            .map(|p| (p.ecosystem, p.rel.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (Ecosystem::Python, "backend"),
                (Ecosystem::Node, "frontend")
            ]
        );
    }

    #[test]
    fn nothing_detected_means_no_bootstrap_and_the_brief_says_so() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "README.md", "docs only");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let report = bootstrap_with(worktree.path(), "run-none", &layout, &runner, options());
        assert_eq!(report.state, ReportState::NothingDetected);
        assert!(
            runner.ran().is_empty(),
            "nothing may run: {:?}",
            runner.ran()
        );
        let brief = report.brief_section();
        assert!(brief.starts_with("ENVIRONMENT"), "{brief}");
        assert!(
            brief.contains("No Python or Node project manifest"),
            "{brief}"
        );
        assert!(
            brief.contains(&layout.scratch_dir("run-none").display().to_string()),
            "{brief}"
        );
        // The hardening still reaches the shell.
        let activation: Activation =
            serde_json::from_str(&fs::read_to_string(layout.activation_path("run-none")).unwrap())
                .unwrap();
        assert!(activation
            .env
            .contains(&("PIP_REQUIRE_VIRTUALENV".into(), "1".into())));
    }

    #[test]
    fn python_plan_prefers_uv_and_installs_the_declared_test_extra() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        fs::create_dir(worktree.path().join("tests")).unwrap();
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let report = bootstrap_with(worktree.path(), "run-uv", &layout, &runner, options());
        let ran = runner.ran();
        let venv = layout.venv_dir("run-uv").display().to_string();
        assert_eq!(
            ran[0],
            format!("/fake/bin/uv venv --seed --python /fake/bin/python3 {venv}")
        );
        assert_eq!(
            ran[1],
            format!("/fake/bin/uv pip install --python {venv}/bin/python -e .[tests]")
        );
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
        assert_eq!(
            report.projects[0].test_command.as_deref(),
            Some("python -m pytest -q tests")
        );
        assert!(
            !ran.iter().any(|c| c.contains("--user")),
            "never a user-site install: {ran:?}"
        );
    }

    #[test]
    fn python_plan_falls_back_to_venv_and_pip_without_uv() {
        let worktree = tempfile::tempdir().unwrap();
        write(
            worktree.path(),
            "setup.py",
            "from setuptools import setup\nsetup(name='x', python_requires='>=3.6', \
             extras_require={'testing': ['pytest', 'mock'], 'docs': ['sphinx']})\n",
        );
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::default().python("python3", "3.12.4");
        let report = bootstrap_with(worktree.path(), "run-pip", &layout, &runner, options());
        let ran = runner.ran();
        let venv = layout.venv_dir("run-pip").display().to_string();
        assert_eq!(ran[0], format!("/fake/bin/python3 -m venv {venv}"));
        assert_eq!(
            ran[1],
            format!("{venv}/bin/python -m pip install -e .[testing]")
        );
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
    }

    /// The install step of the one Python plan `plan_bootstrap` makes.
    fn e1_install_step(plan: &Plan) -> &Step {
        plan.steps
            .iter()
            .find(|s| s.label == "install the project and its dependencies")
            .expect("install step")
    }

    // Lane E1 (benchmark b11, astropy): ordinary attempts first, the
    // build-constraint attempts last, and the constraints file beside the venv.
    #[test]
    fn e1_install_step_ends_with_the_legacy_build_constraint_attempts() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let planned = plan_bootstrap(worktree.path(), "run-e1", &layout, &runner, options());
        let attempts = &e1_install_step(&planned.plans[0]).attempts;
        let file = layout.run_dir("run-e1").join("build-constraints.txt");
        assert_eq!(fs::read_to_string(&file).unwrap(), "setuptools<70\nwheel\n");
        let file_s = file.display().to_string();
        let flagged: Vec<usize> = attempts
            .iter()
            .enumerate()
            .filter(|(_, c)| c.argv.contains(&"--build-constraint".to_string()))
            .map(|(i, _)| i)
            .collect();
        // uv's legacy attempt is second to last, pip's is last; the ordinary
        // attempts (uv x2, pip x2) all come before.
        assert_eq!(attempts.len(), 6, "{attempts:?}");
        assert_eq!(flagged, vec![4]);
        let uv = &attempts[4];
        let at = uv
            .argv
            .iter()
            .position(|a| a == "--build-constraint")
            .unwrap();
        assert_eq!(uv.argv[at + 1], file_s);
        assert_eq!(&uv.argv[at + 2..], ["-e", "."]);
        assert!(attempts[..4]
            .iter()
            .all(|c| c.env.iter().all(|(k, _)| k != "PIP_CONSTRAINT")));
    }

    #[test]
    fn e1_pip_variant_carries_pip_constraint() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::default().python("python3", "3.12.4");
        let planned = plan_bootstrap(worktree.path(), "run-e1p", &layout, &runner, options());
        let attempts = &e1_install_step(&planned.plans[0]).attempts;
        let last = attempts.last().unwrap();
        let file = layout.run_dir("run-e1p").join("build-constraints.txt");
        assert!(last
            .env
            .contains(&("PIP_CONSTRAINT".into(), file.display().to_string())));
        assert!(last
            .argv
            .ends_with(&["install".into(), "-e".into(), ".".into()]));
        assert!(!last.argv.iter().any(|a| a == "--no-build-isolation"));
    }

    #[test]
    fn e1_a_project_without_installable_metadata_gets_no_such_attempt() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "requirements.txt", "requests\n");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let planned = plan_bootstrap(worktree.path(), "run-e1n", &layout, &runner, options());
        let attempts = &e1_install_step(&planned.plans[0]).attempts;
        assert!(attempts.iter().all(|c| {
            !c.argv.contains(&"--build-constraint".to_string())
                && c.env.iter().all(|(k, _)| k != "PIP_CONSTRAINT")
        }));
        assert!(planned.plans[0].attempt_notes.is_empty());
    }

    // Lane E2a: the legacy-compatibility attempt.
    fn e2_signature(output: &str) -> LegacyFindings {
        legacy_findings(output)
    }

    #[test]
    fn e2_each_signature_implies_exactly_its_constraint() {
        let cases: [(&str, &[&str]); 7] = [
            (
                "ModuleNotFoundError: No module named 'pkg_resources'",
                &["setuptools<81"],
            ),
            (
                "ImportError: cannot import name 'Markup' from 'jinja2' (/v/jinja2/__init__.py)",
                &["jinja2<3.1"],
            ),
            (
                "ImportError: cannot import name 'contextfunction' from 'jinja2'",
                &["jinja2<3.1"],
            ),
            (
                "ImportError: cannot import name 'soft_unicode' from 'markupsafe'",
                &["markupsafe<2.1"],
            ),
            (
                "AttributeError: module 'docutils' has no attribute 'nodes'",
                &["docutils<0.18"],
            ),
            (
                "AttributeError: module 'docutils' has no attribute 'frontend'",
                &["docutils<0.18"],
            ),
            (
                "ModuleNotFoundError: No module named 'docutils.utils.roman'",
                &["docutils<0.18"],
            ),
        ];
        for (output, pins) in cases {
            let found = e2_signature(output);
            assert_eq!(found.pins, pins, "{output}");
            assert!(!found.version, "{output}");
        }
        assert!(e2_signature("TypeError: unrelated\nNo module named 'numpy'").is_empty());
        let both = e2_signature(
            "No module named 'pkg_resources'\ncannot import name 'soft_unicode' from 'markupsafe'",
        );
        assert_eq!(both.pins, ["setuptools<81", "markupsafe<2.1"]);
        assert!(!has_legacy_env_signature("all tests passed"));
        assert!(has_legacy_env_signature("No module named 'pkg_resources'"));
    }

    #[test]
    fn e2_version_signature_names_the_module() {
        let found = e2_signature("ModuleNotFoundError: No module named '_pytest._version'\n");
        assert!(found.version);
        assert_eq!(found.version_module.as_deref(), Some("_pytest"));
        assert!(found.pins.is_empty());
        // `__version__` alone is not the signature.
        assert!(
            e2_signature("ImportError: cannot import name '__version__' from 'foo'").is_empty()
        );
    }

    const E2_SETUP_PY: &str = "from setuptools import setup\nsetup(name=\"mypkg\")\n";

    fn e2_python_tree(dir: &Path) {
        write(dir, "setup.py", E2_SETUP_PY);
        write(dir, "mypkg/__init__.py", "");
    }

    #[test]
    fn e2_import_failure_pins_only_what_the_signature_names_and_tells_the_worker() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        // The first import fails on pkg_resources, the second on jinja2.
        runner.scripts.push(Script {
            when: "-c import mypkg".into(),
            output: "ModuleNotFoundError: No module named 'pkg_resources'\n".into(),
            exit: Some(1),
            times: Some(1),
            ..Script::default()
        });
        runner.scripts.push(Script {
            when: "-c import mypkg".into(),
            output: "ImportError: cannot import name 'Markup' from 'jinja2'\n".into(),
            exit: Some(1),
            times: Some(1),
            ..Script::default()
        });
        let report = bootstrap_with(worktree.path(), "run-e2a", &layout, &runner, options());
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
        let notes = &report.projects[0].notes;
        assert!(
            notes.iter().any(|n| n
                == "the environment has been pinned to setuptools<81, jinja2<3.1; do not write \
                    compatibility shims"),
            "{notes:?}"
        );
        let file = layout.run_dir("run-e2a").join("legacy-constraints.txt");
        assert_eq!(
            fs::read_to_string(file).unwrap(),
            "setuptools<81\njinja2<3.1\n"
        );
        let ran = runner.ran();
        assert!(!ran
            .iter()
            .any(|c| c.contains("markupsafe") || c.contains("docutils")));
        // Pin-only installs, not a second full project install.
        let pin_installs: Vec<&String> = ran
            .iter()
            .filter(|c| c.contains("install") && c.contains("<"))
            .collect();
        assert_eq!(pin_installs.len(), 2, "{ran:?}");
        assert!(pin_installs.iter().all(|c| !c.contains(" -e ")));
    }

    #[test]
    fn e2_an_import_that_works_runs_no_repair_and_adds_no_note() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let report = bootstrap_with(worktree.path(), "run-e2ok", &layout, &runner, options());
        assert!(report.projects[0]
            .notes
            .iter()
            .all(|n| !n.contains("pinned")));
        assert!(!runner.ran().iter().any(|c| c.contains('<')));
    }

    #[test]
    fn e2_an_unrelated_import_failure_is_left_alone() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        runner.scripts.push(Script {
            when: "-c import mypkg".into(),
            output: "ModuleNotFoundError: No module named 'numpy'\n".into(),
            exit: Some(1),
            ..Script::default()
        });
        let report = bootstrap_with(worktree.path(), "run-e2u", &layout, &runner, options());
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
        assert!(report.projects[0]
            .notes
            .iter()
            .all(|n| !n.contains("pinned")));
    }

    #[test]
    fn e2_a_failed_install_with_a_signature_is_reinstalled_with_the_pin() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        // Every ordinary install dies in the build; only the pinned one works.
        runner.scripts.push(Script {
            when: "legacy-constraints.txt".into(),
            ..Script::default()
        });
        runner.scripts.push(Script {
            when: "pip install".into(),
            output: "ModuleNotFoundError: No module named 'pkg_resources'\n".into(),
            exit: Some(1),
            ..Script::default()
        });
        let report = bootstrap_with(worktree.path(), "run-e2i", &layout, &runner, options());
        assert!(
            !matches!(report.projects[0].outcome, ProjectOutcome::Failed { .. }),
            "{:?}",
            report.projects[0].outcome
        );
        assert!(report.projects[0]
            .notes
            .iter()
            .any(|n| n.contains("pinned to setuptools<81; do not write compatibility shims")));
    }

    #[test]
    fn e2_pytest_style_checkout_gets_a_minimal_version_file() {
        let worktree = tempfile::tempdir().unwrap();
        write(
            worktree.path(),
            "setup.py",
            "from setuptools import setup\nsetup(name=\"pytest\", \
             use_scm_version={\"write_to\": \"src/_pytest/_version.py\"})\n",
        );
        write(worktree.path(), "src/pytest/__init__.py", "");
        write(worktree.path(), "src/_pytest/__init__.py", "");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        runner.scripts.push(Script {
            when: "-c import pytest".into(),
            output: "ModuleNotFoundError: No module named '_pytest._version'\n".into(),
            exit: Some(1),
            times: Some(1),
            ..Script::default()
        });
        let report = bootstrap_with(worktree.path(), "run-e2v", &layout, &runner, options());
        let version = worktree.path().join("src/_pytest/_version.py");
        let text = fs::read_to_string(&version).expect("_version.py written");
        assert!(text.contains("version = \"1.0.0\""), "{text}");
        assert!(report.projects[0]
            .notes
            .iter()
            .any(|n| n.contains("src/_pytest/_version.py")
                && n.contains("bootstrap release identity")));
        // No pin was implied, so none is claimed.
        assert!(report.projects[0]
            .notes
            .iter()
            .all(|n| !n.contains("has been pinned")));
    }

    #[test]
    fn e2_an_existing_version_file_is_never_overwritten() {
        let worktree = tempfile::tempdir().unwrap();
        write(
            worktree.path(),
            "setup.py",
            "setup(name=\"mypkg\", use_scm_version={\"write_to\": \"mypkg/_version.py\"})\n",
        );
        write(worktree.path(), "mypkg/__init__.py", "");
        write(worktree.path(), "mypkg/_version.py", "version = \"9.9\"\n");
        let legacy = LegacyRepair {
            dir: worktree.path().to_path_buf(),
            rel: ".".into(),
            vpy: "python".into(),
            uv: None,
            env: Vec::new(),
            install_step: 1,
            targets: Vec::new(),
            import_name: Some("mypkg".into()),
            version_files: scm_version_files(worktree.path()),
            constraints: worktree.path().join("c.txt"),
            spec_pins: Vec::new(),
        };
        assert_eq!(write_version_file(&legacy, Some("mypkg")), None);
        assert_eq!(
            fs::read_to_string(worktree.path().join("mypkg/_version.py")).unwrap(),
            "version = \"9.9\"\n"
        );
    }

    #[test]
    fn e2_import_name_needs_a_directory_in_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "setup.py", "setup(name=\"My-Pkg\")\n");
        assert_eq!(python_import_name(dir.path()), None);
        write(dir.path(), "src/my_pkg/__init__.py", "");
        assert_eq!(python_import_name(dir.path()).as_deref(), Some("my_pkg"));
    }

    #[test]
    fn e1_note_is_reported_only_when_the_legacy_attempt_succeeded() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        // Everything installing fails except the build-constrained attempt.
        runner.scripts.push(Script {
            when: "--build-constraint".into(),
            ..Script::default()
        });
        runner.fail = vec!["pip install".into()];
        let report = bootstrap_with(worktree.path(), "run-e1s", &layout, &runner, options());
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
        assert!(report.projects[0]
            .notes
            .iter()
            .any(|n| n.contains("legacy build backend constraint (setuptools<70)")));

        // The first ordinary attempt succeeds: no note, no constrained attempt.
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let report = bootstrap_with(worktree.path(), "run-e1ok", &layout, &runner, options());
        assert!(report.projects[0]
            .notes
            .iter()
            .all(|n| !n.contains("legacy build")));
        assert!(runner
            .ran()
            .iter()
            .all(|c| !c.contains("--build-constraint")));
    }

    #[test]
    fn extras_and_runners_are_read_from_metadata() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let meta = read_python_meta(dir.path());
        assert_eq!(meta.extras, vec!["docs".to_string(), "tests".to_string()]);
        assert_eq!(meta.preferred_extra().as_deref(), Some("tests"));
        assert_eq!(meta.requires_python.as_deref(), Some(">=3.9"));
        assert!(meta.installable && meta.uses_pytest);

        let cfg = tempfile::tempdir().unwrap();
        write(
            cfg.path(),
            "setup.cfg",
            "[metadata]\nname = x\n[options]\npython_requires = >=3.6.2\n\
             [options.extras_require]\ntestutil =\n    gitpython>3\ntest =\n    pytest\n",
        );
        write(
            cfg.path(),
            "setup.py",
            "from setuptools import setup\nsetup()\n",
        );
        let meta = read_python_meta(cfg.path());
        assert_eq!(
            meta.extras,
            vec!["testutil".to_string(), "test".to_string()]
        );
        assert_eq!(meta.preferred_extra().as_deref(), Some("test"));
        assert_eq!(meta.requires_python.as_deref(), Some(">=3.6.2"));

        let named = tempfile::tempdir().unwrap();
        write(
            named.path(),
            "setup.py",
            "EXTRAS = {\n    'dev': ['black'],\n    'nested': {'x': 1},\n}\n\
             setup(name='x', extras_require=EXTRAS)\n",
        );
        assert_eq!(
            read_python_meta(named.path()).extras,
            vec!["dev".to_string(), "nested".to_string()]
        );

        // No extras: `-e .` then the test requirement files, and pytest ensured.
        let plain = tempfile::tempdir().unwrap();
        write(
            plain.path(),
            "setup.py",
            "from setuptools import setup\nsetup()\n",
        );
        write(
            plain.path(),
            "requirements_test_min.txt",
            "pytest\nastroid\n",
        );
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        bootstrap_with(plain.path(), "run-plain", &layout, &runner, options());
        let venv = layout.venv_dir("run-plain").display().to_string();
        let ran = runner.ran();
        assert_eq!(
            ran[1],
            format!("/fake/bin/uv pip install --python {venv}/bin/python -e .")
        );
        assert_eq!(
            ran[2],
            format!(
                "/fake/bin/uv pip install --python {venv}/bin/python -r requirements_test_min.txt"
            )
        );
        assert_eq!(
            ran[3],
            format!("/fake/bin/uv pip install --python {venv}/bin/python pytest")
        );
    }

    #[test]
    fn requires_python_is_honoured_when_installed_else_the_default_is_used_and_said() {
        let runner = FakeRunner::default()
            .python("python3", "3.14.0")
            .python("python3.12", "3.12.7")
            .python("python3.9", "3.9.6");
        let bounds = |spec: &str| PythonVersionSignals {
            tiers: Vec::new(),
            constraints: vec![spec.to_string()],
        };
        let choice = resolve_python(&runner, &bounds(">=3.8,<3.13")).unwrap();
        assert_eq!(choice.version, PyVersion(3, 12, 7));
        assert!(choice.note.is_none());
        let choice = resolve_python(&runner, &bounds(">=3.8")).unwrap();
        assert_eq!(
            choice.version,
            PyVersion(3, 14, 0),
            "the default satisfies it"
        );
        let choice = resolve_python(&runner, &bounds("~=3.9.0")).unwrap();
        assert_eq!(choice.version, PyVersion(3, 9, 6));
        let choice = resolve_python(&runner, &PythonVersionSignals::default()).unwrap();
        assert_eq!(
            choice.version,
            PyVersion(3, 14, 0),
            "no signals: the default"
        );
        let choice = resolve_python(&runner, &bounds("<3.7")).unwrap();
        assert_eq!(choice.version, PyVersion(3, 14, 0));
        assert!(choice.note.as_deref().unwrap().contains("<3.7"));

        // And the brief says so.
        let worktree = tempfile::tempdir().unwrap();
        write(
            worktree.path(),
            "pyproject.toml",
            "[project]\nname = \"x\"\nrequires-python = \"<3.7\"\n",
        );
        let state = tempfile::tempdir().unwrap();
        let report = bootstrap_with(
            worktree.path(),
            "run-old",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        let brief = report.brief_section();
        assert!(
            brief.contains("no installed interpreter satisfies it"),
            "{brief}"
        );
    }

    #[test]
    fn node_plan_uses_the_lockfiles_package_manager_in_each_package_dir() {
        let worktree = tempfile::tempdir().unwrap();
        write(
            worktree.path(),
            "package.json",
            r#"{"scripts":{"test":"vitest"}}"#,
        );
        write(worktree.path(), "pnpm-lock.yaml", "lockfileVersion: 9");
        write(worktree.path(), "web/package.json", "{}");
        write(worktree.path(), "web/package-lock.json", "{}");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["pnpm", "npm"]).node("v22.3.0");
        let report = bootstrap_with(worktree.path(), "run-node", &layout, &runner, options());
        let installs: Vec<(String, PathBuf)> = runner
            .ran
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.argv[0] != "sh")
            .map(|c| (c.argv.join(" "), c.cwd.clone()))
            .collect();
        assert_eq!(
            installs,
            vec![
                (
                    "/fake/bin/pnpm install --frozen-lockfile".to_string(),
                    worktree.path().to_path_buf()
                ),
                ("/fake/bin/npm ci".to_string(), worktree.path().join("web")),
            ]
        );
        assert_eq!(
            report.projects[0].test_command.as_deref(),
            Some("pnpm test")
        );
        assert!(report.node_ready());
        // Every install runs with the npm prefix/cache inside the state root.
        let cmd = runner.ran.lock().unwrap()[0].clone();
        assert!(cmd.env.contains(&(
            "npm_config_prefix".to_string(),
            state
                .path()
                .join("npm-prefix")
                .to_string_lossy()
                .into_owned()
        )));
    }

    #[test]
    fn missing_package_manager_is_blocked_and_reported_not_fatal() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "package.json", "{}");
        write(worktree.path(), "yarn.lock", "");
        let state = tempfile::tempdir().unwrap();
        let runner = FakeRunner::default().node("v22.3.0");
        let report = bootstrap_with(
            worktree.path(),
            "run-noyarn",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert!(matches!(
            report.projects[0].outcome,
            ProjectOutcome::Blocked(_)
        ));
        assert!(!report.node_ready());
        assert!(report.brief_section().contains("`yarn` is not on PATH"));
    }

    /// A git repository at `dir` with `files` committed.
    fn git_repo(dir: &Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            write(dir, name, text);
        }
        for args in [
            &["init", "-q"][..],
            &["add", "-A"][..],
            &["commit", "-q", "-m", "init"][..],
        ] {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
    }

    fn git_status(dir: &Path) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["status", "--porcelain", "--untracked-files=normal"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Q2a (2026-09-29): two lockfiles — the `packageManager` field decides,
    /// the brief says so and names the manager tried if that install fails.
    #[test]
    fn two_lockfiles_follow_the_package_manager_field() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "package.json",
            r#"{"packageManager":"npm@10.8.2"}"#,
        );
        write(dir.path(), "package-lock.json", "{}");
        write(dir.path(), "pnpm-lock.yaml", "lockfileVersion: 9");
        let choice = choose_node_manager(dir.path(), dir.path(), &FakeRunner::default()).unwrap();
        assert_eq!(
            (choice.manager, choice.lockfile),
            (NodeManager::Npm, "package-lock.json")
        );
        assert_eq!(choice.others, vec![(NodeManager::Pnpm, "pnpm-lock.yaml")]);
        let evidence = choice.evidence.unwrap();
        assert!(
            evidence.starts_with(
                "2 lockfiles found (pnpm-lock.yaml, package-lock.json); using npm because \
                 package.json's packageManager is `npm@10.8.2`"
            ),
            "{evidence}"
        );

        let state = tempfile::tempdir().unwrap();
        let runner = FakeRunner::with_bins(&["npm", "pnpm"]).node("v22.3.0");
        let report = bootstrap_with(
            dir.path(),
            "two-pm",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert_eq!(runner.ran()[0], "/fake/bin/npm ci");
        let brief = report.brief_section();
        assert!(
            brief.contains("using npm because package.json's packageManager"),
            "{brief}"
        );
        assert!(
            brief.contains(
                "if that install fails, `pnpm install --frozen-lockfile` (from pnpm-lock.yaml) \
                 is tried once"
            ),
            "{brief}"
        );
    }

    /// Q2a: two lockfiles, no declaration — the install commands the repo's
    /// CI and Dockerfile use decide (the 2026-09-29 repo's Dockerfile ran
    /// `npm ci`).
    #[test]
    fn two_lockfiles_follow_the_install_command_ci_and_docs_use() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "package.json", "{}");
        write(dir.path(), "package-lock.json", "{}");
        write(dir.path(), "pnpm-lock.yaml", "lockfileVersion: 9");
        write(
            dir.path(),
            ".github/workflows/ci.yml",
            "jobs:\n  test:\n    steps:\n      - run: npm ci\n      - run: npm test\n",
        );
        write(
            dir.path(),
            "Dockerfile.ingest",
            "RUN npm ci --omit=dev && npm install -D tsx\n",
        );
        write(
            dir.path(),
            "README.md",
            "Works with pnpm-compatible tooling.\n",
        );
        let choice = choose_node_manager(dir.path(), dir.path(), &FakeRunner::default()).unwrap();
        assert_eq!(choice.manager, NodeManager::Npm);
        let evidence = choice.evidence.unwrap();
        assert!(
            evidence.contains("CI/Dockerfile/README install commands use it (pnpm 0, npm 3)"),
            "{evidence}"
        );
    }

    /// Q2a: no declaration and no hint — the lockfile committed most recently
    /// decides; without commit history, the one consistent with package.json;
    /// with neither telling them apart, the lockfile order.
    #[test]
    fn two_lockfiles_without_hints_follow_history_then_consistency() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "package.json",
            r#"{"dependencies":{"left-pad":"1"}}"#,
        );
        write(
            dir.path(),
            "package-lock.json",
            r#"{"packages":{"":{"dependencies":{"left-pad":"1"}}}}"#,
        );
        write(dir.path(), "pnpm-lock.yaml", "lockfileVersion: 9\n");
        let mut runner = FakeRunner::default();
        let d = dir.path().to_string_lossy().into_owned();
        runner.probes.insert(
            format!("git -C {d} log -1 --format=%ct -- package-lock.json"),
            "1786663760".into(),
        );
        runner.probes.insert(
            format!("git -C {d} log -1 --format=%ct -- pnpm-lock.yaml"),
            "1787075391\n".into(),
        );
        let choice = choose_node_manager(dir.path(), dir.path(), &runner).unwrap();
        assert_eq!(choice.manager, NodeManager::Pnpm);
        assert!(
            choice.evidence.as_deref().unwrap().contains(
                "pnpm-lock.yaml was committed most recently (4 day(s) after package-lock.json)"
            ),
            "{choice:?}"
        );

        // No history: pnpm-lock.yaml does not name `left-pad`.
        let choice = choose_node_manager(dir.path(), dir.path(), &FakeRunner::default()).unwrap();
        assert_eq!(choice.manager, NodeManager::Npm, "{choice:?}");
        assert!(
            choice
                .evidence
                .as_deref()
                .unwrap()
                .contains("package-lock.json names all the dependencies package.json lists"),
            "{choice:?}"
        );

        // Nothing tells them apart: the lockfile order, said plainly.
        write(
            dir.path(),
            "pnpm-lock.yaml",
            "importers:\n  .:\n    left-pad:\n",
        );
        let choice = choose_node_manager(dir.path(), dir.path(), &FakeRunner::default()).unwrap();
        assert_eq!(choice.manager, NodeManager::Pnpm, "{choice:?}");
        assert!(
            choice
                .evidence
                .as_deref()
                .unwrap()
                .contains("the usual lockfile order decides"),
            "{choice:?}"
        );
    }

    /// Q2a: when the chosen manager's install fails, the other lockfile's
    /// manager is tried once; the report then describes what installed.
    #[test]
    fn a_failed_install_tries_the_other_lockfiles_manager_once() {
        let worktree = tempfile::tempdir().unwrap();
        write(
            worktree.path(),
            "package.json",
            r#"{"scripts":{"test":"vitest"}}"#,
        );
        write(worktree.path(), "pnpm-lock.yaml", "lockfileVersion: 9");
        write(worktree.path(), "package-lock.json", "{}");
        let installs = |runner: &FakeRunner| -> Vec<String> {
            runner
                .ran()
                .into_iter()
                .filter(|c| !c.starts_with("sh "))
                .collect()
        };

        let state = tempfile::tempdir().unwrap();
        let mut runner = FakeRunner::with_bins(&["pnpm", "npm"]).node("v22.3.0");
        runner.fail = vec!["pnpm install".into()];
        let report = bootstrap_with(
            worktree.path(),
            "fallback",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert_eq!(
            installs(&runner),
            vec![
                "/fake/bin/pnpm install --frozen-lockfile".to_string(),
                "/fake/bin/npm ci".to_string()
            ]
        );
        let project = &report.projects[0];
        assert_eq!(project.outcome, ProjectOutcome::Prepared);
        assert_eq!(project.install_summary, "`npm ci` (from package-lock.json)");
        assert_eq!(project.test_command.as_deref(), Some("npm test"));
        assert!(
            project.notes.iter().any(|n| n.contains("was tried once")),
            "{project:?}"
        );

        // Both fail: each is tried exactly once, then the failure is reported.
        let state = tempfile::tempdir().unwrap();
        let mut runner = FakeRunner::with_bins(&["pnpm", "npm"]).node("v22.3.0");
        runner.fail = vec!["pnpm install".into(), "npm ci".into()];
        let report = bootstrap_with(
            worktree.path(),
            "fallback-2",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert_eq!(installs(&runner).len(), 2, "{:?}", runner.ran());
        assert!(matches!(
            &report.projects[0].outcome,
            ProjectOutcome::Failed { command, .. } if command == "/fake/bin/npm ci"
        ));
    }

    /// pnpm 12.6.0's output in the 2026-09-29 run (colour codes kept).
    const PNPM_IGNORED_BUILDS: &str = "Packages: +631\n\nError: \x1b[31mERR_PNPM_IGNORED_BUILDS\
        \x1b[0m\n\n  \x1b[31m×\x1b[0m installing dependencies\n\x1b[31m  ╰─▶ \x1b[0mIgnored build \
        scripts: esbuild@0.18.20, esbuild@0.25.12, esbuild@0.27.4,\n\x1b[31m      \
        \x1b[0mesbuild@0.27.7, sharp@0.34.5, unrs-resolver@1.11.1\n\x1b[36m  help: \x1b[0mRun \
        \"pnpm approve-builds\" to pick which dependencies should be allowed\n        to run \
        scripts.\n";

    /// Q2b: build scripts held back for approval are not an install failure:
    /// the environment is ready with a warning naming the packages, nothing
    /// is approved, the other manager is not tried, nothing is cached.
    #[test]
    fn build_scripts_held_for_approval_leave_a_usable_environment_with_a_warning() {
        assert_eq!(
            build_approval_held(PNPM_IGNORED_BUILDS),
            Some(vec![
                "esbuild".to_string(),
                "sharp".to_string(),
                "unrs-resolver".to_string()
            ])
        );
        assert_eq!(
            build_approval_held(
                "│   Ignored build scripts: @swc/core@1.3.0, esbuild.   │\n\
                 │   Run \"pnpm approve-builds\" to pick which to allow.   │\n"
            ),
            Some(vec!["@swc/core".to_string(), "esbuild".to_string()])
        );
        assert_eq!(
            build_approval_held("Blocked 2 postinstalls. Run `bun pm untrusted` for details.\n"),
            Some(Vec::new())
        );
        assert_eq!(build_approval_held("npm ERR! code E404\nnot found\n"), None);

        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "package.json", "{}");
        write(worktree.path(), "pnpm-lock.yaml", "lockfileVersion: 9");
        write(worktree.path(), "package-lock.json", "{}");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["pnpm", "npm"]).node("v22.3.0");
        runner.scripts = vec![Script {
            when: "pnpm install".into(),
            output: PNPM_IGNORED_BUILDS.into(),
            files: vec![("node_modules/.pnpm/lock.yaml".into(), "x".into())],
            exit: Some(1),
            times: None,
        }];
        let report = bootstrap_with(worktree.path(), "held", &layout, &runner, options());
        let project = &report.projects[0];
        assert_eq!(project.outcome, ProjectOutcome::Prepared, "{project:?}");
        assert!(project.activated);
        assert_eq!(project.warnings.len(), 1, "{project:?}");
        assert!(
            project.warnings[0].contains("esbuild, sharp, unrs-resolver"),
            "{project:?}"
        );
        let ran = runner.ran();
        assert!(
            !ran.iter().any(|c| c.contains("npm ci")),
            "no fallback: {ran:?}"
        );
        assert!(
            !ran.iter().any(|c| c.contains("approve-builds")),
            "never approved: {ran:?}"
        );
        assert!(
            !ran.iter().any(|c| c.contains("permagent-env-store")),
            "an incomplete install is never cached: {ran:?}"
        );
        assert_eq!(
            fs::read_to_string(layout.ready_marker("held"))
                .unwrap()
                .trim(),
            "ok"
        );
        let brief = report.brief_section();
        assert!(
            brief.contains("Warning: the package manager installed the dependencies"),
            "{brief}"
        );
        assert!(
            brief.contains("do not approve or run their build scripts yourself"),
            "{brief}"
        );
        assert!(
            report.summary().contains("warning: the package manager"),
            "{}",
            report.summary()
        );
    }

    /// Q2c: a file the install creates is removed (a manager's own artefact)
    /// or excluded from git (hidden install state), and listed; anything else
    /// new is listed and left alone.
    #[test]
    fn files_the_install_creates_are_removed_or_excluded_and_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        git_repo(
            wt,
            &[
                ("package.json", "{}"),
                ("pnpm-lock.yaml", "lockfileVersion: 9"),
            ],
        );
        let state = tempfile::tempdir().unwrap();
        let mut runner = FakeRunner::with_bins(&["pnpm"]).node("v22.3.0");
        runner.scripts = vec![Script {
            when: "pnpm install".into(),
            files: vec![
                ("node_modules/left-pad/index.js".into(), "x".into()),
                (
                    "pnpm-workspace.yaml".into(),
                    "allowBuilds:\n  esbuild: false\n".into(),
                ),
                (".pnpm-state/state.json".into(), "{}".into()),
                ("install-notes.txt".into(), "x".into()),
            ],
            ..Script::default()
        }];
        let report = bootstrap_with(
            wt,
            "leftovers",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert!(!wt.join("pnpm-workspace.yaml").exists(), "artefact removed");
        assert!(
            wt.join(".pnpm-state/state.json").exists(),
            "excluded, not removed"
        );
        assert_eq!(git_status(wt), "?? install-notes.txt\n");
        let notes = report.projects[0].notes.join("\n");
        assert!(
            notes.contains("`pnpm-workspace.yaml`") && notes.contains("removed"),
            "{notes}"
        );
        assert!(
            notes.contains("`.pnpm-state/`") && notes.contains("local git exclude"),
            "{notes}"
        );
        assert!(notes.contains("`install-notes.txt`"), "{notes}");
        let log = fs::read_to_string(&report.log_path).unwrap();
        assert!(log.contains("removed `pnpm-workspace.yaml`"), "{log}");
        assert!(log.contains("`.pnpm-state/`"), "{log}");
    }

    /// Q2c: a file that existed before the install — untracked or tracked —
    /// is never removed, even when it is a manager's artefact name.
    #[test]
    fn a_file_that_existed_before_the_install_is_never_removed() {
        let script = Script {
            when: "pnpm install".into(),
            files: vec![
                ("node_modules/left-pad/index.js".into(), "x".into()),
                ("pnpm-workspace.yaml".into(), "allowBuilds: {}\n".into()),
            ],
            ..Script::default()
        };
        // Untracked before the install.
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        git_repo(
            wt,
            &[
                ("package.json", "{}"),
                ("pnpm-lock.yaml", "lockfileVersion: 9"),
            ],
        );
        write(wt, "pnpm-workspace.yaml", "packages: []\n");
        let state = tempfile::tempdir().unwrap();
        let mut runner = FakeRunner::with_bins(&["pnpm"]).node("v22.3.0");
        runner.scripts = vec![script.clone()];
        bootstrap_with(
            wt,
            "pre-1",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert!(wt.join("pnpm-workspace.yaml").is_file());

        // Tracked.
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        git_repo(
            wt,
            &[
                ("package.json", "{}"),
                ("pnpm-lock.yaml", "lockfileVersion: 9"),
                ("pnpm-workspace.yaml", "packages: []\n"),
            ],
        );
        let mut runner = FakeRunner::with_bins(&["pnpm"]).node("v22.3.0");
        runner.scripts = vec![script];
        bootstrap_with(
            wt,
            "pre-2",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert!(wt.join("pnpm-workspace.yaml").is_file());
    }

    #[test]
    fn cache_key_changes_with_a_manifest_and_is_stable_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "package.json", "{}");
        write(dir.path(), "package-lock.json", "{\"v\":1}");
        let key = |d: &Path| cache_key(Ecosystem::Node, "v22", "", d, NODE_KEY_FILES);
        let first = key(dir.path());
        assert_eq!(first, key(dir.path()), "stable");
        write(dir.path(), "README.md", "unrelated");
        assert_eq!(first, key(dir.path()), "unrelated files do not matter");
        write(dir.path(), "package-lock.json", "{\"v\":2}");
        assert_ne!(first, key(dir.path()), "a lockfile change is a new key");
        assert_ne!(
            key(dir.path()),
            cache_key(Ecosystem::Node, "v20", "", dir.path(), NODE_KEY_FILES),
            "a runtime change is a new key"
        );

        // A second worktree of the same commit has the same key.
        let other = tempfile::tempdir().unwrap();
        write(other.path(), "package.json", "{}");
        write(other.path(), "package-lock.json", "{\"v\":2}");
        assert_eq!(key(dir.path()), key(other.path()));
    }

    #[test]
    fn a_second_worktree_reuses_the_prepared_python_environment() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        for wt in [first.path(), second.path()] {
            write(wt, "pyproject.toml", PYPROJECT_WITH_TESTS);
        }
        let one = bootstrap_with(first.path(), "attempt-1", &layout, &runner, options());
        assert_eq!(one.projects[0].outcome, ProjectOutcome::Prepared);
        let before = runner.ran().len();
        let two = bootstrap_with(second.path(), "attempt-2", &layout, &runner, options());
        assert_eq!(two.projects[0].outcome, ProjectOutcome::Reused);
        let second_run: Vec<String> = runner.ran()[before..].to_vec();
        assert!(
            second_run[1].contains("--offline"),
            "a cache hit installs offline from uv's cache first: {second_run:?}"
        );
        assert!(two
            .brief_section()
            .contains("reused from the harness cache"));
    }

    #[test]
    fn a_second_worktree_clones_cached_node_modules_instead_of_installing() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["npm"]).node("v22.3.0");
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        for wt in [first.path(), second.path()] {
            write(wt, "package.json", "{}");
            write(wt, "package-lock.json", "{}");
        }
        let one = bootstrap_with(first.path(), "n-1", &layout, &runner, options());
        assert_eq!(one.projects[0].outcome, ProjectOutcome::Prepared);
        let store = runner.ran.lock().unwrap()[1].clone();
        assert_eq!(store.argv[0], "sh");
        assert_eq!(store.argv[3], "permagent-env-store");
        // The fake runner copies nothing; stand in for the stored tree.
        fs::create_dir_all(PathBuf::from(&store.argv[7])).unwrap();

        let before = runner.ran().len();
        let two = bootstrap_with(second.path(), "n-2", &layout, &runner, options());
        assert_eq!(two.projects[0].outcome, ProjectOutcome::Reused);
        let ran = runner.ran.lock().unwrap()[before..].to_vec();
        assert_eq!(ran.len(), 1, "one clone, no install: {ran:?}");
        assert_eq!(ran[0].argv[3], "permagent-env-clone");
        assert!(ran[0].argv[2].contains("cp -c -R"));
        assert_eq!(
            PathBuf::from(&ran[0].argv[5]),
            second.path().join("node_modules")
        );
    }

    #[test]
    fn a_failed_install_is_non_fatal_and_reported_with_the_log_tail() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        runner.fail = vec!["install".into()];
        let report = bootstrap_with(worktree.path(), "run-fail", &layout, &runner, options());
        assert!(matches!(
            &report.projects[0].outcome,
            ProjectOutcome::Failed { step, .. } if step.contains("install the project")
        ));
        assert!(report.projects[0].activated, "the venv itself was made");
        let brief = report.brief_section();
        assert!(brief.contains("FAILED"), "{brief}");
        assert!(brief.contains("Build backend failed"), "log tail: {brief}");
        assert!(brief.contains("tests may not be runnable here"), "{brief}");
        assert!(
            brief.contains("a syntax or import check is not a test"),
            "{brief}"
        );
        assert!(
            !layout.root().join("cache").exists(),
            "a failed environment must never be recorded as ready for reuse"
        );
    }

    #[test]
    fn a_timeout_is_non_fatal_and_reported() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "package.json", "{}");
        write(worktree.path(), "package-lock.json", "{}");
        let state = tempfile::tempdir().unwrap();
        let mut runner = FakeRunner::with_bins(&["npm"]).node("v22.3.0");
        runner.time_out = Some("npm ci".into());
        let report = bootstrap_with(
            worktree.path(),
            "run-slow",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert!(matches!(
            report.projects[0].outcome,
            ProjectOutcome::TimedOut { .. }
        ));
        assert!(!report.projects[0].activated);
        let brief = report.brief_section();
        assert!(
            brief.contains("did not finish within the bootstrap's time cap"),
            "{brief}"
        );
        assert!(brief.contains("still going"), "{brief}");
    }

    #[test]
    fn the_brief_names_the_state_in_all_three_outcomes() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        for wt in [a.path(), b.path()] {
            write(wt, "pyproject.toml", PYPROJECT_WITH_TESTS);
        }
        let prepared = bootstrap_with(a.path(), "b-1", &layout, &runner, options()).brief_section();
        let reused = bootstrap_with(b.path(), "b-2", &layout, &runner, options()).brief_section();
        let skipped = bootstrap_with(
            a.path(),
            "b-3",
            &layout,
            &runner,
            BootstrapOptions {
                timeout: Duration::from_secs(1),
                policy: BootstrapPolicy::Skip("test reason".into()),
            },
        )
        .brief_section();
        for brief in [&prepared, &reused, &skipped] {
            assert!(brief.starts_with("ENVIRONMENT"), "{brief}");
            assert!(brief.contains("Scratch directory"), "{brief}");
        }
        assert!(prepared.contains("freshly installed"), "{prepared}");
        assert!(prepared.contains("Python 3.12.4"), "{prepared}");
        assert!(prepared.contains("python -m pytest -q"), "{prepared}");
        assert!(reused.contains("reused from the harness cache"), "{reused}");
        assert!(
            skipped.contains("No environment was prepared: test reason"),
            "{skipped}"
        );
        assert!(skipped.contains("NOT installed"), "{skipped}");
    }

    #[test]
    fn the_policy_follows_the_workers_permission_mode() {
        assert_eq!(
            bootstrap_policy(GooseMode::Auto, None, false),
            BootstrapPolicy::Allowed
        );
        assert!(matches!(
            bootstrap_policy(GooseMode::Auto, Some(false), false),
            BootstrapPolicy::Skip(r) if r.contains(BOOTSTRAP_ENABLED_KEY)
        ));
        assert!(matches!(
            bootstrap_policy(GooseMode::Approve, None, false),
            BootstrapPolicy::Skip(r) if r.contains("headless")
        ));
        assert!(matches!(
            bootstrap_policy(GooseMode::SmartApprove, None, true),
            BootstrapPolicy::Skip(r) if r.contains("approv")
        ));
        assert!(matches!(
            bootstrap_policy(GooseMode::Chat, None, true),
            BootstrapPolicy::Skip(_)
        ));

        // A skipped bootstrap runs nothing.
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let report = bootstrap_with(
            worktree.path(),
            "run-skip",
            &EnvLayout::at(state.path()),
            &runner,
            BootstrapOptions {
                timeout: Duration::from_secs(1),
                policy: bootstrap_policy(GooseMode::Approve, None, false),
            },
        );
        assert!(runner.ran().is_empty());
        assert!(matches!(report.state, ReportState::Skipped(_)));
    }

    #[test]
    fn planned_commands_pass_the_host_install_policy() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        write(worktree.path(), "requirements_test.txt", "pytest\n");
        write(worktree.path(), "ui/package.json", "{}");
        write(worktree.path(), "ui/yarn.lock", "");
        let state = tempfile::tempdir().unwrap();
        let runner = FakeRunner::with_bins(&["uv", "yarn"])
            .python("python3", "3.12.4")
            .node("v22.3.0");
        let report = bootstrap_with(
            worktree.path(),
            "run-policy",
            &EnvLayout::at(state.path()),
            &runner,
            options(),
        );
        assert_eq!(report.projects.len(), 2);
        for cmd in runner.ran.lock().unwrap().iter() {
            assert!(
                crate::security::write_jail::host_install_violation(&cmd.display()).is_none(),
                "{}",
                cmd.display()
            );
        }
    }

    #[test]
    fn activation_puts_the_environment_first_and_hardens_every_goal_worktree() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let parent = tempfile::tempdir().unwrap();
        let worktree = parent
            .path()
            .join(super::super::goal_engine::GOAL_WORKTREES_DIR)
            .join("act-1");
        write(&worktree, "pyproject.toml", PYPROJECT_WITH_TESTS);
        write(&worktree, "package.json", "{}");
        write(&worktree, "package-lock.json", "{}");
        let runner = FakeRunner::with_bins(&["uv", "npm"])
            .python("python3", "3.12.4")
            .node("v22.3.0");
        bootstrap_with(&worktree, "act-1", &layout, &runner, options());

        let activation = shell_activation_in(&layout, &worktree.join("src")).unwrap();
        let env = activation.child_env(Some("/usr/bin:/bin"));
        let path = &env.iter().find(|(k, _)| k == "PATH").unwrap().1;
        let venv_bin = layout.venv_dir("act-1").join("bin").display().to_string();
        let npm_bin = worktree.join("node_modules/.bin").display().to_string();
        let scratch_tools = layout
            .scratch_dir("act-1")
            .join("tools")
            .display()
            .to_string();
        assert_eq!(
            path,
            &format!("{venv_bin}:{npm_bin}:{scratch_tools}:/usr/bin:/bin")
        );
        let get = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(
            get("VIRTUAL_ENV"),
            Some(layout.venv_dir("act-1").display().to_string())
        );
        assert_eq!(get("PIP_REQUIRE_VIRTUALENV").as_deref(), Some("1"));
        assert_eq!(get("PIP_USER").as_deref(), Some("0"));
        assert_eq!(get("PYTHONNOUSERSITE").as_deref(), Some("1"));
        assert_eq!(get("PYTHONDONTWRITEBYTECODE").as_deref(), Some("1"));
        assert!(get("npm_config_prefix")
            .unwrap()
            .starts_with(&state.path().display().to_string()));
        assert!(get("npm_config_cache")
            .unwrap()
            .starts_with(&state.path().display().to_string()));

        // A goal worktree nothing was prepared for still gets the hardening.
        let bare = parent
            .path()
            .join(super::super::goal_engine::GOAL_WORKTREES_DIR)
            .join("never-bootstrapped");
        let activation = shell_activation_in(&layout, &bare).unwrap();
        assert_eq!(
            activation.path_prepend,
            vec![layout
                .scratch_dir("never-bootstrapped")
                .join("tools")
                .display()
                .to_string()]
        );
        assert!(activation
            .env
            .contains(&("PYTHONNOUSERSITE".into(), "1".into())));
        // Ordinary directories are untouched.
        assert!(shell_activation_in(&layout, Path::new("/some/project")).is_none());
    }

    #[test]
    fn every_goal_worktree_shell_gets_an_existing_scratch_dir_variable() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let parent = tempfile::tempdir().unwrap();
        let worktree = parent
            .path()
            .join(super::super::goal_engine::GOAL_WORKTREES_DIR)
            .join("scr-1");
        fs::create_dir_all(&worktree).unwrap();
        let activation = shell_activation_in(&layout, &worktree).unwrap();
        let scratch = activation
            .env
            .iter()
            .find(|(k, _)| k == SCRATCH_ENV)
            .map(|(_, v)| v.clone())
            .expect("PERMAGENT_SCRATCH is set");
        assert_eq!(scratch, layout.scratch_dir("scr-1").display().to_string());
        assert!(
            Path::new(&scratch).is_dir(),
            "the directory exists before first use"
        );
        let tools_dir = Path::new(&scratch).join("tools");
        let tools_dir_str = tools_dir.display().to_string();
        assert!(
            tools_dir.is_dir(),
            "ephemeral tools directory exists before first use"
        );
        assert!(
            activation.path_prepend.contains(&tools_dir_str),
            "ephemeral tools directory is prepended to PATH"
        );
        // Set once, even when the activation already carries it.
        let mut again = activation.clone();
        with_scratch_env(&mut again, &layout, "scr-1");
        assert_eq!(
            again.env.iter().filter(|(k, _)| k == SCRATCH_ENV).count(),
            1
        );
        assert_eq!(
            again
                .path_prepend
                .iter()
                .filter(|p| *p == &tools_dir_str)
                .count(),
            1
        );
        // The env brief names the variable.
        let report = EnvironmentReport {
            state: ReportState::Ran,
            projects: Vec::new(),
            toolchain_only: Vec::new(),
            scratch_dir: layout.scratch_dir("scr-1"),
            log_path: layout.log_path("scr-1"),
            ready_marker: layout.ready_marker("scr-1"),
            timeout: Duration::from_secs(1),
        };
        assert!(report
            .brief_section_for(None)
            .contains("$PERMAGENT_SCRATCH"));
    }

    #[test]
    fn ab1_the_worker_activation_env_never_writes_bytecode() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        assert!(hardening_env(&layout).contains(&("PYTHONDONTWRITEBYTECODE".into(), "1".into())));
    }

    #[test]
    fn environment_paths_are_excluded_and_never_reach_a_measured_diff() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&repo, &["init", "-q"]);
        write(&repo, "setup.py", "from setuptools import setup\nsetup()\n");
        git(&repo, &["add", "setup.py"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let worktree = tmp.path().join("wt");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "goal/x",
                worktree.to_str().unwrap(),
            ],
        );

        install_env_excludes(&worktree, &["node_modules/", "*.egg-info/", ".eggs/"]).unwrap();
        install_env_excludes(&worktree, &["node_modules/"]).unwrap();
        write(&worktree, "node_modules/left-pad/index.js", "x");
        write(&worktree, "web/node_modules/.bin/vite", "x");
        write(&worktree, "demo.egg-info/PKG-INFO", "x");
        assert_eq!(git(&worktree, &["status", "--porcelain"]), "");
        git(&worktree, &["add", "-A"]);
        assert_eq!(git(&worktree, &["diff", "--cached", "--name-only"]), "");

        let exclude = git(&worktree, &["rev-parse", "--git-path", "info/exclude"]);
        let exclude = worktree.join(exclude.trim());
        let text = fs::read_to_string(exclude).unwrap();
        assert_eq!(
            text.matches("node_modules/").count(),
            1,
            "idempotent: {text}"
        );
        assert!(
            !worktree.join(".gitignore").exists(),
            "the project's .gitignore is untouched"
        );
    }

    #[test]
    fn worker_env_dir_is_the_runs_own_directory() {
        let layout = EnvLayout::at("/state/worker-env");
        let wt = Path::new("/repos")
            .join(super::super::goal_engine::GOAL_WORKTREES_DIR)
            .join("run-7");
        assert_eq!(
            worker_env_dir_for(&layout, &wt),
            Some(PathBuf::from("/state/worker-env/runs/run-7"))
        );
        assert_eq!(worker_env_dir_for(&layout, Path::new("/repos/app")), None);
        assert_eq!(sanitize_run_id("../x"), ".._x");
        assert_eq!(sanitize_run_id(".."), "_");
    }

    // ── Follow-up 1: the interpreter comes from the project's own signals ──

    fn machine(pythons: &[(&str, &str)]) -> FakeRunner {
        pythons
            .iter()
            .fold(FakeRunner::default(), |runner, (name, version)| {
                runner.python(name, version)
            })
    }

    fn choose(dir: &Path, runner: &FakeRunner) -> PythonChoice {
        resolve_python(runner, &read_python_meta(dir).version_signals).unwrap()
    }

    #[test]
    fn a_tox_envlist_narrows_the_interpreter_to_a_tested_version() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "tox.ini",
            "[tox]\nenvlist = py{37,38,39}, lint\n\n[testenv]\ncommands = pytest\n",
        );
        write(
            dir.path(),
            "setup.py",
            "setup(name='x', python_requires='>=3.6')\n",
        );
        let signals = read_python_meta(dir.path()).version_signals;
        assert_eq!(signals.tiers[1].1, BTreeSet::from([(3, 7), (3, 8), (3, 9)]));
        let runner = machine(&[
            ("python3", "3.14.0"),
            ("python3.12", "3.12.7"),
            ("python3.9", "3.9.6"),
        ]);
        let choice = choose(dir.path(), &runner);
        assert_eq!(choice.version, PyVersion(3, 9, 6));
        assert!(choice.note.is_none());
    }

    #[test]
    fn a_ci_matrix_narrows_the_interpreter_to_a_tested_version() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".github/workflows/test.yml",
            "jobs:\n  test:\n    strategy:\n      matrix:\n        python-version:\n          \
             - \"3.8\"\n          - \"3.10\"\n    steps:\n      - uses: actions/setup-python@v5\n        \
             with:\n          python-version: ${{ matrix.python-version }}\n",
        );
        write(dir.path(), "setup.py", "setup(name='x')\n");
        let runner = machine(&[
            ("python3", "3.14.0"),
            ("python3.12", "3.12.7"),
            ("python3.10", "3.10.14"),
        ]);
        assert_eq!(choose(dir.path(), &runner).version, PyVersion(3, 10, 14));

        let travis = tempfile::tempdir().unwrap();
        write(
            travis.path(),
            ".travis.yml",
            "language: python\npython:\n  - \"3.6\"\n  - \"3.9\"\n",
        );
        write(travis.path(), "setup.py", "setup(name='x')\n");
        let runner = machine(&[("python3", "3.14.0"), ("python3.9", "3.9.6")]);
        assert_eq!(choose(travis.path(), &runner).version, PyVersion(3, 9, 6));
    }

    const OLD_CLASSIFIERS: &str = "setup(name='x', python_requires='>=3.6', classifiers=[\n\
        'Programming Language :: Python :: 3',\n\
        'Programming Language :: Python :: 3.6',\n\
        'Programming Language :: Python :: 3.7',\n\
        'Programming Language :: Python :: 3.8',\n\
        'Programming Language :: Python :: 3.9',\n])\n";

    #[test]
    fn classifiers_with_a_lower_bound_only_pick_the_declared_version_incl_the_system_python() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "setup.py", OLD_CLASSIFIERS);
        let mut runner = machine(&[("python3", "3.14.0")]);
        runner.probes.insert(
            format!("{SYSTEM_PYTHON} -c {PY_VERSION_SCRIPT}"),
            "3.9.6".to_string(),
        );
        let choice = choose(dir.path(), &runner);
        assert_eq!(choice.version, PyVersion(3, 9, 6));
        assert_eq!(choice.path, PathBuf::from(SYSTEM_PYTHON));
        assert!(choice.note.is_none());
    }

    #[test]
    fn without_a_declared_version_the_closest_above_is_used_and_said_with_a_uv_hint() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "setup.py", OLD_CLASSIFIERS);
        let runner = FakeRunner::with_bins(&["uv"])
            .python("python3", "3.14.0")
            .python("python3.11", "3.11.9");
        let choice = choose(dir.path(), &runner);
        assert_eq!(choice.version, PyVersion(3, 11, 9));
        let note = choice.note.unwrap();
        assert!(note.contains("3.6–3.9"), "{note}");
        assert!(
            note.contains("using 3.11, the closest available above it"),
            "{note}"
        );
        assert!(note.contains("`uv python install 3.9`"), "{note}");
        assert!(note.contains("not done automatically"), "{note}");

        // The brief and the log both carry it; nothing is downloaded.
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let report = bootstrap_with(dir.path(), "closest", &layout, &runner, options());
        assert!(report
            .brief_section()
            .contains("closest available above it"));
        let log = fs::read_to_string(layout.log_path("closest")).unwrap();
        assert!(log.contains("uv python install 3.9"), "{log}");
        assert!(
            !runner.ran().iter().any(|c| c.contains("python install")),
            "no interpreter download: {:?}",
            runner.ran()
        );
    }

    #[test]
    fn an_exact_pin_outranks_the_tested_versions() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".python-version", "3.12.4\n");
        write(dir.path(), "tox.ini", "[tox]\nenvlist = py39,py310\n");
        let runner = machine(&[
            ("python3", "3.14.0"),
            ("python3.12", "3.12.7"),
            ("python3.9", "3.9.6"),
        ]);
        assert_eq!(choose(dir.path(), &runner).version, PyVersion(3, 12, 7));
    }

    #[test]
    fn poetry_bounds_and_uv_managed_interpreters_are_used() {
        assert_eq!(poetry_python_spec("^3.8").as_deref(), Some(">=3.8,<4.0"));
        assert_eq!(poetry_python_spec("~3.9").as_deref(), Some(">=3.9,<3.10"));
        assert_eq!(
            poetry_python_spec(">=3.8,<3.11").as_deref(),
            Some(">=3.8,<3.11")
        );

        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "pyproject.toml",
            "[tool.poetry.dependencies]\npython = \">=3.8,<3.11\"\n\n[build-system]\n\
             requires = [\"poetry-core\"]\n\n[tool.poetry]\nclassifiers = [\n  \
             \"Programming Language :: Python :: 3.8\",\n  \
             \"Programming Language :: Python :: 3.10\",\n  \
             \"Programming Language :: Python :: 3.12\",\n]\n",
        );
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.14.0");
        runner.probes.insert(
            "/fake/bin/uv python list --only-installed".into(),
            "cpython-3.12.4-macos-aarch64-none    /uv/py312/bin/python3.12\n\
             cpython-3.10.14-macos-aarch64-none   /uv/py310/bin/python3.10 -> ../x\n"
                .into(),
        );
        for (path, version) in [
            ("/uv/py312/bin/python3.12", "3.12.4"),
            ("/uv/py310/bin/python3.10", "3.10.14"),
        ] {
            runner
                .probes
                .insert(format!("{path} -c {PY_VERSION_SCRIPT}"), version.into());
        }
        let choice = choose(dir.path(), &runner);
        assert_eq!(
            choice.version,
            PyVersion(3, 10, 14),
            "3.12 breaks the poetry bound"
        );
        assert_eq!(choice.path, PathBuf::from("/uv/py310/bin/python3.10"));
    }

    // ── Follow-up 2: the install no longer blocks dispatch ──────────────────

    #[test]
    fn the_environment_is_published_before_the_install_finishes_and_the_marker_after() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        runner.observe = Some((
            layout.activation_path("pub-1"),
            layout.ready_marker("pub-1"),
        ));
        bootstrap_with(worktree.path(), "pub-1", &layout, &runner, options());
        let venv = layout.venv_dir("pub-1").display().to_string();
        let seen = runner.seen.lock().unwrap().clone();
        assert!(seen[0].0.contains("uv venv"));
        assert!(
            seen[0].1.contains("PIP_REQUIRE_VIRTUALENV") && !seen[0].1.contains(&venv),
            "hardened from the start, venv not yet published: {}",
            seen[0].1
        );
        assert!(seen[1].0.contains("pip install"));
        assert!(
            seen[1].1.contains(&venv),
            "the venv is on PATH while the install still runs: {}",
            seen[1].1
        );
        assert!(
            seen.iter().all(|(_, _, marker)| !marker),
            "no marker mid-install"
        );
        assert_eq!(
            fs::read_to_string(layout.ready_marker("pub-1"))
                .unwrap()
                .trim(),
            "ok"
        );
    }

    #[test]
    fn the_ready_marker_says_failed_or_skipped() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        runner.fail = vec!["install".into()];
        bootstrap_with(worktree.path(), "m-fail", &layout, &runner, options());
        let marker = fs::read_to_string(layout.ready_marker("m-fail")).unwrap();
        assert!(
            marker.starts_with("failed: Python at .: failed at"),
            "{marker}"
        );

        bootstrap_with(
            worktree.path(),
            "m-skip",
            &layout,
            &runner,
            BootstrapOptions {
                timeout: Duration::from_secs(1),
                policy: BootstrapPolicy::Skip("off".into()),
            },
        );
        assert_eq!(
            fs::read_to_string(layout.ready_marker("m-skip"))
                .unwrap()
                .trim(),
            "skipped: off"
        );
    }

    #[test]
    fn a_pending_brief_names_the_marker_the_log_and_start_here() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        write(worktree.path(), "package.json", "{}");
        write(worktree.path(), "package-lock.json", "{}");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv", "npm"])
            .python("python3", "3.12.4")
            .node("v22.3.0");
        let planned = plan_bootstrap(worktree.path(), "p-1", &layout, &runner, options());
        assert!(runner.ran().is_empty(), "planning installs nothing");
        assert!(!layout.ready_marker("p-1").exists());
        // An external CLI spawned now gets the planned PATH up front.
        let planned_env = fs::read_to_string(layout.planned_activation_path("p-1")).unwrap();
        assert!(planned_env.contains(&layout.venv_dir("p-1").display().to_string()));
        assert!(planned_env.contains("node_modules"));
        // The in-process shell only names what exists: hardening so far.
        let now_env = fs::read_to_string(layout.activation_path("p-1")).unwrap();
        assert!(!now_env.contains(&layout.venv_dir("p-1").display().to_string()));
        let pending = planned.pending_report();
        assert_eq!(pending.state, ReportState::Installing);
        let brief = pending.brief_section();
        assert!(brief.contains("STILL INSTALLING"), "{brief}");
        assert!(
            brief.contains(&layout.ready_marker("p-1").display().to_string()),
            "{brief}"
        );
        assert!(
            brief.contains(&layout.log_path("p-1").display().to_string()),
            "{brief}"
        );
        assert!(brief.contains("Start here"), "{brief}");
        assert!(brief.contains("being installed now"), "{brief}");
        assert!(
            pending.node_ready(),
            "no second, racing npm install in the brief"
        );
        let block = super::super::goal_engine::worker_environment_block(&pending, worktree.path());
        assert!(!block.contains("DEPENDENCY PREFLIGHT"), "{block}");
    }

    #[tokio::test]
    async fn a_slow_install_does_not_hold_the_dispatch() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        runner.delay = Some(Duration::from_millis(1500));
        let started = Instant::now();
        let report = bootstrap_detached(
            worktree.path().to_path_buf(),
            "slow-1".into(),
            layout.clone(),
            Arc::new(runner),
            options(),
            Duration::from_millis(100),
            u64::MAX,
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_millis(1400),
            "dispatch waited for the install: {:?}",
            started.elapsed()
        );
        assert_eq!(report.state, ReportState::Installing);
        let marker = layout.ready_marker("slow-1");
        let give_up = Instant::now() + Duration::from_secs(20);
        while !marker.exists() && Instant::now() < give_up {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(fs::read_to_string(&marker).unwrap().trim(), "ok");
    }

    #[tokio::test]
    async fn a_quick_install_is_reported_in_full() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let report = bootstrap_detached(
            worktree.path().to_path_buf(),
            "quick-1".into(),
            layout.clone(),
            Arc::new(runner),
            options(),
            Duration::from_secs(10),
            u64::MAX,
        )
        .await;
        assert_eq!(report.state, ReportState::Ran);
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
    }

    // ── Follow-up 3: bounded cleanup ────────────────────────────────────────

    fn age(path: &Path, secs: u64) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }

    fn cache_entry(layout: &EnvLayout, name: &str, bytes: usize, age_secs: u64) {
        let dir = layout.root().join("cache").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("blob"), vec![0u8; bytes]).unwrap();
        fs::write(dir.join("ready.json"), "{}").unwrap();
        age(&dir.join("ready.json"), age_secs);
    }

    #[test]
    fn stale_runs_whose_worktree_is_gone_are_removed_after_a_day() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let live = tempfile::tempdir().unwrap();
        for (run, target) in [
            ("old", "/nonexistent/worktree/old".to_string()),
            ("live", live.path().display().to_string()),
            ("cur", "/nonexistent/worktree/cur".to_string()),
        ] {
            fs::create_dir_all(layout.run_dir(run)).unwrap();
            fs::write(layout.worktree_stamp(run), target).unwrap();
        }
        fs::create_dir_all(layout.run_dir("nostamp")).unwrap();

        // Young: nothing goes.
        let summary = cleanup_worker_env(&layout, SystemTime::now(), u64::MAX, "cur", &[]);
        assert!(summary.removed_runs.is_empty());

        let later = SystemTime::now() + Duration::from_secs(25 * 60 * 60);
        let summary = cleanup_worker_env(&layout, later, u64::MAX, "cur", &[]);
        assert_eq!(summary.removed_runs, vec!["old".to_string()]);
        assert!(!layout.run_dir("old").exists());
        for kept in ["live", "cur", "nostamp"] {
            assert!(layout.run_dir(kept).exists(), "{kept} must be kept");
        }
    }

    #[test]
    fn caches_over_the_cap_evict_the_least_recently_used_entry_first() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        cache_entry(&layout, "python-aaa", 600, 7200);
        cache_entry(&layout, "node-bbb", 600, 3600);
        let summary = cleanup_worker_env(&layout, SystemTime::now(), 1000, "x", &[]);
        assert_eq!(summary.evicted_entries, vec!["python-aaa".to_string()]);
        assert!(layout.root().join("cache/node-bbb").exists());
        assert!(summary.bytes_after <= 1000);

        // An entry the current bootstrap uses is never evicted.
        cache_entry(&layout, "python-aaa", 600, 7200);
        let summary = cleanup_worker_env(
            &layout,
            SystemTime::now(),
            1000,
            "x",
            &["python-aaa".to_string()],
        );
        assert_eq!(summary.evicted_entries, vec!["node-bbb".to_string()]);
    }

    #[test]
    fn package_caches_are_cleared_only_when_no_other_run_is_installing() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let uv_cache = layout.root().join("uv-cache");
        fs::create_dir_all(&uv_cache).unwrap();
        fs::write(uv_cache.join("wheel"), vec![0u8; 2000]).unwrap();

        // Another run is mid-install: keep the package caches.
        fs::create_dir_all(layout.run_dir("other")).unwrap();
        fs::write(layout.worktree_stamp("other"), "/somewhere").unwrap();
        let summary = cleanup_worker_env(&layout, SystemTime::now(), 1000, "me", &[]);
        assert!(summary.cleared_caches.is_empty());
        assert!(uv_cache.exists());

        // It finished: now they may go.
        fs::write(layout.ready_marker("other"), "ok").unwrap();
        let summary = cleanup_worker_env(&layout, SystemTime::now(), 1000, "me", &[]);
        assert_eq!(summary.cleared_caches, vec!["uv-cache".to_string()]);
        assert!(!uv_cache.exists());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_never_deletes_outside_worker_env() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path().join("worker-env"));
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("precious"), vec![1u8; 5000]).unwrap();
        fs::write(outside.path().join("ready.json"), "{}").unwrap();
        // Oldest, so the link is the first eviction candidate.
        age(&outside.path().join("ready.json"), 3600);
        fs::create_dir_all(layout.root().join("cache")).unwrap();
        std::os::unix::fs::symlink(outside.path(), layout.root().join("cache/node-link")).unwrap();
        cache_entry(&layout, "python-real", 100, 0);

        let summary = cleanup_worker_env(&layout, SystemTime::now(), 0, "x", &[]);
        assert!(summary.evicted_entries.contains(&"node-link".to_string()));
        assert!(
            !layout.root().join("cache/node-link").exists(),
            "the link goes"
        );
        assert!(
            outside.path().join("precious").exists(),
            "its target, outside worker-env, stays"
        );
        assert!(!remove_inside(&layout, outside.path()));
        assert!(!remove_inside(&layout, layout.root()));
        assert!(outside.path().exists());
    }

    // ── 2026-09-29: ecosystems of a diff, readiness, the persisted summary ──

    #[test]
    fn env_ecosystem_for_path_reads_the_table() {
        assert_eq!(
            ecosystem_for_path("sphinx/directives/code.py"),
            Some(Ecosystem::Python)
        );
        assert_eq!(ecosystem_for_path("web/App.TSX"), Some(Ecosystem::Node));
        assert_eq!(ecosystem_for_path("package.json"), Some(Ecosystem::Node));
        assert_eq!(ecosystem_for_path("setup.cfg"), Some(Ecosystem::Python));
        assert_eq!(
            ecosystem_for_path("requirements-dev.txt"),
            Some(Ecosystem::Python)
        );
        assert_eq!(ecosystem_for_path("src/lib.rs"), Some(Ecosystem::Rust));
        assert_eq!(ecosystem_for_path("README.md"), None);
        assert_eq!(ecosystem_for_path("scripts/run.sh"), None);
        let both = ecosystems_of_paths(["a.py", "b.ts", "notes.md"]);
        assert_eq!(
            both.into_iter().collect::<Vec<_>>(),
            vec![Ecosystem::Python, Ecosystem::Node]
        );
    }

    #[test]
    fn env_readiness_says_whether_a_fresh_worktree_could_change_it() {
        assert_eq!(
            readiness_from_marker(None, false, None),
            EnvironmentReadiness::NotAttempted
        );
        assert_eq!(
            readiness_from_marker(None, true, None),
            EnvironmentReadiness::Installing
        );
        assert_eq!(
            readiness_from_marker(Some("ok\n"), true, None),
            EnvironmentReadiness::Ready
        );
        assert!(matches!(
            readiness_from_marker(Some("skipped: policy"), true, None),
            EnvironmentReadiness::Skipped(why) if why == "policy"
        ));
        let node_failed = "failed: Node at .: failed at \"install\" (see /s/bootstrap.log)";
        assert!(matches!(
            readiness_from_marker(Some(node_failed), true, None),
            EnvironmentReadiness::Failed(_)
        ));
        let python_only: BTreeSet<Ecosystem> = [Ecosystem::Python].into_iter().collect();
        assert_eq!(
            readiness_from_marker(Some(node_failed), true, Some(&python_only)),
            EnvironmentReadiness::Ready,
            "a Node failure is not a Python change's environment"
        );
        let timed_out =
            "failed: Python at .: hit the time cap during \"install\" (see /s/bootstrap.log)";
        let readiness = readiness_from_marker(Some(timed_out), true, Some(&python_only));
        assert!(matches!(
            readiness,
            EnvironmentReadiness::FailedRetryable(_)
        ));
        assert!(readiness.retry_could_change());
        assert!(EnvironmentReadiness::Installing.retry_could_change());
        assert!(EnvironmentReadiness::NotAttempted.retry_could_change());
        assert!(!EnvironmentReadiness::Ready.retry_could_change());
        assert!(!EnvironmentReadiness::Skipped("x".into()).retry_could_change());
        assert!(!EnvironmentReadiness::Failed("x".into()).retry_could_change());
    }

    #[test]
    fn env_the_summary_is_persisted_and_the_brief_leaves_out_other_ecosystems() {
        let worktree = tempfile::tempdir().unwrap();
        write(worktree.path(), "pyproject.toml", PYPROJECT_WITH_TESTS);
        write(worktree.path(), "package.json", "{}");
        write(worktree.path(), "package-lock.json", "{}");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv", "npm"])
            .python("python3", "3.12.4")
            .node("v22.3.0");
        runner.fail = vec!["npm ci".into()];
        let report = bootstrap_with(worktree.path(), "run-mixed", &layout, &runner, options());

        let summary = read_environment_summary_in(&layout, "run-mixed").expect("persisted");
        assert!(summary.contains("Python"), "{summary}");
        assert!(summary.contains("Node"), "{summary}");
        assert!(summary.contains("failed at"), "{summary}");
        assert!(summary.contains(&layout.venv_dir("run-mixed").display().to_string()));

        let python_only: BTreeSet<Ecosystem> = [Ecosystem::Python].into_iter().collect();
        assert_eq!(
            environment_readiness_in(&layout, "run-mixed", Some(&python_only)),
            EnvironmentReadiness::Ready
        );
        assert!(matches!(
            environment_readiness_in(&layout, "run-mixed", None),
            EnvironmentReadiness::Failed(_)
        ));

        let full = report.brief_section();
        assert!(full.contains("environment setup FAILED"), "{full}");
        let python_brief = report.brief_section_for(Some(&python_only));
        assert!(
            !python_brief.contains("environment setup FAILED"),
            "{python_brief}"
        );
        assert!(!python_brief.contains("npm ci"), "{python_brief}");
        assert!(
            python_brief.contains("not described here"),
            "{python_brief}"
        );
        assert!(python_brief.contains("virtualenv"), "{python_brief}");
    }

    #[cfg(unix)]
    #[test]
    fn env_resolve_program_finds_only_executables_on_the_path() {
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().unwrap();
        let tool = bin.path().join("env-tool");
        fs::write(&tool, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(bin.path().join("not-exec"), "").unwrap();
        let path = bin.path().display().to_string();
        assert_eq!(
            resolve_program("env-tool", Some(&path), Path::new("/")),
            Some(tool.clone())
        );
        assert_eq!(
            resolve_program("not-exec", Some(&path), Path::new("/")),
            None
        );
        assert_eq!(resolve_program("env-tool", None, Path::new("/")), None);
        assert_eq!(
            resolve_program("./env-tool", None, bin.path()),
            Some(bin.path().join("./env-tool"))
        );
    }

    // Lane E3: official-spec environment parity.
    fn e3_marker(dir: &Path, repo: &str, version: &str) {
        write(
            dir,
            ENV_SPEC_MARKER,
            &format!("{{\"repo\": \"{repo}\", \"version\": \"{version}\"}}\n"),
        );
    }

    fn e3_runner() -> FakeRunner {
        FakeRunner::with_bins(&["uv"])
            .python("python3", "3.12.4")
            .python("python3.9", "3.9.18")
    }

    #[test]
    fn e3_spec_lookup_covers_sphinx_pytest_and_version_spellings() {
        let sphinx35 = official_env_spec("sphinx-doc/sphinx", "3.5").unwrap();
        assert_eq!(sphinx35.python, "3.9");
        assert!(sphinx35.pins.contains(&"Jinja2<3.0"));
        assert!(sphinx35.pins.contains(&"markupsafe<=2.0.1"));
        let sphinx42 = official_env_spec("sphinx-doc/sphinx", "4.2").unwrap();
        assert!(sphinx42.pins.contains(&"sphinxcontrib-htmlhelp<=2.0.4"));
        let sphinx45 = official_env_spec("sphinx-doc/sphinx", "4.5").unwrap();
        assert!(sphinx45.pins.contains(&"Jinja2==3.0.3"));
        assert_eq!(
            official_env_spec("sphinx-doc/sphinx", "8.0")
                .unwrap()
                .python,
            "3.10"
        );
        let pytest54 = official_env_spec("pytest-dev/pytest", "5.4").unwrap();
        assert!(pytest54.pins.contains(&"pluggy==0.13.1"));
        assert_eq!(pytest54.install, "python -m pip install -e .");
        assert!(official_env_spec("pytest-dev/pytest", "5.0")
            .unwrap()
            .pins
            .contains(&"atomicwrites==1.4.1"));
        assert_eq!(
            official_env_spec("astropy/astropy", "v5.3").unwrap().python,
            "3.10"
        );
        assert_eq!(
            official_env_spec("astropy/astropy", "5.3").unwrap().python,
            "3.10"
        );
        assert!(official_env_spec("sphinx-doc/sphinx", "99.1").is_none());
        assert!(official_env_spec("nobody/nothing", "1.0").is_none());
        for repo in [
            "sphinx-doc/sphinx",
            "pytest-dev/pytest",
            "django/django",
            "sympy/sympy",
            "astropy/astropy",
            "pylint-dev/pylint",
            "psf/requests",
        ] {
            assert!(OFFICIAL_ENV_SPECS.iter().any(|s| s.repo == repo), "{repo}");
        }
    }

    #[test]
    fn e3_marker_is_read_only_when_complete() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_env_spec_marker(dir.path()), None);
        write(dir.path(), ENV_SPEC_MARKER, "{\"repo\": \"a/b\"}");
        assert_eq!(read_env_spec_marker(dir.path()), None);
        e3_marker(dir.path(), "a/b", "1.2");
        assert_eq!(
            read_env_spec_marker(dir.path()),
            Some(("a/b".to_string(), "1.2".to_string()))
        );
    }

    #[test]
    fn e3_install_command_becomes_an_editable_target() {
        assert_eq!(
            spec_install_target("python -m pip install -e .[test]"),
            (vec!["-e".to_string(), ".[test]".to_string()], false)
        );
        assert_eq!(
            spec_install_target("python -m pip install -e .[test] --verbose").0[1],
            ".[test]"
        );
        assert_eq!(
            spec_install_target("python -m pip install ."),
            (vec!["-e".to_string(), ".".to_string()], true)
        );
        assert!(spec_install_target("python setup.py install").1);
    }

    fn e3_sphinx_tree(dir: &Path) {
        write(dir, "setup.py", E2_SETUP_PY);
        write(dir, "mypkg/__init__.py", "");
        write(dir, "tox.ini", "[testenv]\ncommands = pytest {posargs}\n");
    }

    #[test]
    fn e3_marker_drives_the_python_plan() {
        let worktree = tempfile::tempdir().unwrap();
        e3_sphinx_tree(worktree.path());
        e3_marker(worktree.path(), "sphinx-doc/sphinx", "3.5");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();
        let planned = plan_bootstrap(worktree.path(), "run-e3", &layout, &runner, options());
        let plan = &planned.plans[0];
        // Python 3.9 even though 3.12 is the default.
        assert!(plan
            .runtime
            .as_deref()
            .unwrap()
            .starts_with("Python 3.9.18"));
        assert!(plan
            .notes
            .iter()
            .any(|n| n == "environment from official spec sphinx-doc/sphinx@3.5"));
        assert!(plan.excludes.contains(&ENV_SPEC_MARKER));
        // The constraints file holds the spec pins.
        let file = layout.run_dir("run-e3").join("spec-constraints.txt");
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("Jinja2<3.0\n"), "{text}");
        assert!(text.contains("alabaster<0.7.12\n"), "{text}");
        // The install leads with the spec's target, under the constraints.
        let attempts = &e1_install_step(plan).attempts;
        let first = attempts[0].argv.join(" ");
        assert!(first.starts_with("/fake/bin/uv pip install"), "{first}");
        assert!(first.contains(&format!("-c {}", file.display())), "{first}");
        assert!(first.ends_with("-e .[test]"), "{first}");
        assert!(attempts.iter().any(|c| c
            .env
            .contains(&("PIP_CONSTRAINT".into(), file.display().to_string()))));
        // Astra review 2026-10-07: no fallback may discard official pins.
        assert!(attempts.iter().all(|c| c.argv.contains(&"-c".to_string())
            || c.env.iter().any(|(k, _)| k == "PIP_CONSTRAINT")));
        // tox.ini: backed up, edited, installed, restored.
        let labels: Vec<&str> = plan.steps.iter().map(|s| s.label.as_str()).collect();
        let at = |needle: &str| labels.iter().position(|l| l.contains(needle)).unwrap();
        assert!(at("back up tox.ini") < at("apply the official spec's edit to tox.ini"));
        assert!(at("apply the official spec's edit to tox.ini") < at("install the project"));
        assert!(at("install the project") < at("restore tox.ini"));
        let sed = &plan.steps[at("apply the official spec's edit")].attempts[0].argv;
        assert!(sed.iter().any(|a| a == "s/pytest/pytest -rA/"));
        assert_eq!(sed.last().unwrap(), "tox.ini");
        // The legacy repair starts from the spec's pins.
        assert!(plan
            .legacy
            .as_ref()
            .unwrap()
            .spec_pins
            .contains(&"Jinja2<3.0".to_string()));
    }

    #[test]
    fn e3_without_a_marker_nothing_changes() {
        let with = tempfile::tempdir().unwrap();
        let without = tempfile::tempdir().unwrap();
        e3_sphinx_tree(with.path());
        e3_sphinx_tree(without.path());
        e3_marker(with.path(), "no-such/repo", "1.0");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();
        let a = plan_bootstrap(with.path(), "run-e3a", &layout, &runner, options());
        let b = plan_bootstrap(without.path(), "run-e3b", &layout, &runner, options());
        for planned in [&a, &b] {
            let plan = &planned.plans[0];
            assert!(plan
                .runtime
                .as_deref()
                .unwrap()
                .starts_with("Python 3.12.4"));
            assert!(!plan.notes.iter().any(|n| n.contains("official spec")));
            assert!(!plan.excludes.contains(&ENV_SPEC_MARKER));
            assert!(plan
                .steps
                .iter()
                .all(|s| !s.label.contains("official spec")));
            assert!(plan.legacy.as_ref().unwrap().spec_pins.is_empty());
        }
        assert!(!layout
            .run_dir("run-e3a")
            .join("spec-constraints.txt")
            .exists());
        let steps = |p: &PlannedBootstrap| -> Vec<String> {
            p.plans[0]
                .steps
                .iter()
                .map(|s| format!("{}:{}", s.label, s.attempts.len()))
                .collect()
        };
        assert_eq!(steps(&a), steps(&b));
    }

    #[test]
    fn e3_pytest_5x_marker_pins_and_prefers_python_39() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        e3_marker(worktree.path(), "pytest-dev/pytest", "5.4");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();
        let planned = plan_bootstrap(worktree.path(), "run-e3p", &layout, &runner, options());
        assert!(planned.plans[0]
            .runtime
            .as_deref()
            .unwrap()
            .starts_with("Python 3.9.18"));
        let text =
            fs::read_to_string(layout.run_dir("run-e3p").join("spec-constraints.txt")).unwrap();
        assert!(
            text.contains("pluggy==0.13.1\n") && text.contains("py==1.11.0\n"),
            "{text}"
        );
        // No pre_install edit exists for 5.4.
        assert!(planned.plans[0]
            .steps
            .iter()
            .all(|s| !s.label.contains("official spec's edit")));
    }

    #[test]
    fn e3_missing_spec_python_falls_back_with_a_note() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        e3_marker(worktree.path(), "pytest-dev/pytest", "5.4");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        let planned = plan_bootstrap(worktree.path(), "run-e3m", &layout, &runner, options());
        let plan = &planned.plans[0];
        assert!(plan
            .runtime
            .as_deref()
            .unwrap()
            .starts_with("Python 3.12.4"));
        assert!(plan
            .notes
            .iter()
            .any(|n| n.contains("official spec's Python 3.9 is not installed")));
    }

    #[test]
    fn e3_legacy_constraints_put_the_spec_pins_first() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        e3_marker(worktree.path(), "pytest-dev/pytest", "5.4");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = e3_runner();
        runner.scripts.push(Script {
            when: "-c import mypkg".into(),
            output: "ModuleNotFoundError: No module named 'pkg_resources'\n".into(),
            exit: Some(1),
            times: Some(1),
            ..Script::default()
        });
        let report = bootstrap_with(worktree.path(), "run-e3l", &layout, &runner, options());
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
        let text =
            fs::read_to_string(layout.run_dir("run-e3l").join("legacy-constraints.txt")).unwrap();
        assert_eq!(
            text,
            "py==1.11.0\npackaging==23.1\nattrs==23.1.0\nmore-itertools==10.1.0\n\
             pluggy==0.13.1\nsetuptools<81\n"
        );
    }

    #[test]
    fn e3_excluded_step_kinds_never_appear() {
        assert!(!spec_step_is_env_only("tests/test_x.py", "s/a/b/"));
        assert!(!spec_step_is_env_only("setup.py", "s/a/b/; rm -rf /"));
        assert!(!spec_step_is_env_only("setup.py", "s/a/$(id)/"));
        for spec in OFFICIAL_ENV_SPECS {
            for (file, expr) in spec.pre_install {
                assert!(spec_step_is_env_only(file, expr), "{} {file}", spec.repo);
            }
            for text in spec
                .pins
                .iter()
                .chain(spec.requirements.iter())
                .chain(std::iter::once(&spec.install))
            {
                for banned in [
                    "apt-get",
                    "locale",
                    "test_patch",
                    "FAIL_TO_PASS",
                    "PASS_TO_PASS",
                    "git apply",
                    "git checkout",
                    "runtests",
                    "bin/test",
                    "tox --",
                ] {
                    assert!(!text.contains(banned), "{} {text}", spec.repo);
                }
            }
            for req in spec.requirements {
                assert!(req.ends_with(".txt"), "{req}");
            }
        }
    }
    #[test]
    fn e4_all_install_paths_keep_the_official_constraints() {
        let root = tempfile::tempdir().unwrap();
        e3_sphinx_tree(root.path());
        write(root.path(), "requirements_test.txt", "pytest\n");
        e3_marker(root.path(), "sphinx-doc/sphinx", "3.5");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let planned = plan_bootstrap(root.path(), "e4", &layout, &e3_runner(), options());
        let plan = &planned.plans[0];
        let constraints = layout
            .run_dir("e4")
            .join(SPEC_CONSTRAINTS_FILE)
            .display()
            .to_string();
        for step in &plan.steps {
            for cmd in step
                .attempts
                .iter()
                .filter(|c| c.argv.iter().any(|a| a == "install"))
            {
                assert!(
                    cmd.argv
                        .windows(2)
                        .any(|a| a == ["-c", constraints.as_str()])
                        || cmd
                            .env
                            .contains(&("PIP_CONSTRAINT".into(), constraints.clone())),
                    "{}",
                    cmd.display()
                );
            }
        }
        let pins = plan
            .steps
            .iter()
            .find(|s| s.label == "install the official environment dependencies")
            .unwrap();
        assert!(pins.required);
        assert!(pins.attempts[0].argv.contains(&"Jinja2<3.0".into()));
        let legacy = plan
            .steps
            .iter()
            .find(|s| s.label == "provide pkg_resources for legacy test dependencies")
            .unwrap();
        assert!(legacy.required);
        assert!(legacy
            .attempts
            .iter()
            .all(|c| c.argv.contains(&"setuptools<81".into())));
        assert_eq!(
            legacy.skip_if.as_ref().unwrap().last().unwrap(),
            &root.path().display().to_string()
        );
    }

    #[test]
    fn e4_test_dependency_pkg_resources_is_installed_in_the_prepared_venv() {
        let root = tempfile::tempdir().unwrap();
        e2_python_tree(root.path());
        write(root.path(), "tests/conftest.py", "import pkg_resources\n");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        runner.needs_pkg_resources = true;
        let report = bootstrap_with(root.path(), "e4", &layout, &runner, options());
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
        let expected = format!(
            "--python {}/bin/python setuptools<81",
            layout.venv_dir("e4").display()
        );
        assert!(runner.ran().iter().any(|c| c.contains(&expected)));
        assert!(runner.ran().iter().any(|c| c.contains(PKG_RESOURCES_PROBE)));
    }

    #[test]
    fn e4_failed_legacy_dependency_install_is_not_ready() {
        let root = tempfile::tempdir().unwrap();
        e2_python_tree(root.path());
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = FakeRunner::with_bins(&["uv"]).python("python3", "3.12.4");
        runner.needs_pkg_resources = true;
        runner.fail.push("setuptools<81".into());
        let report = bootstrap_with(root.path(), "e4", &layout, &runner, options());
        assert!(matches!(
            report.projects[0].outcome,
            ProjectOutcome::Failed { .. }
        ));
        assert!(matches!(
            environment_readiness_in(&layout, "e4", None),
            EnvironmentReadiness::Failed(_)
        ));
    }

    #[test]
    fn e4_baseline_pytest_is_required_even_without_a_pytest_manifest() {
        let root = tempfile::tempdir().unwrap();
        e2_python_tree(root.path());
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = FakeRunner::default().python("python3", "3.12.4");
        let planned = plan_bootstrap(root.path(), "e4", &layout, &runner, options());
        assert!(planned.plans[0]
            .steps
            .iter()
            .any(|s| s.label == "make sure pytest is installed" && s.required));
    }

    #[test]
    fn e5_scm_release_identity_uses_spec_and_normalizes_distribution_names() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "setup.py",
            "setup(name='my.pkg-name', use_scm_version=True)",
        );
        let env = scm_pretend_env(root.path(), Some(("org/my.pkg-name", "v5.4")));
        assert!(env.contains(&("SETUPTOOLS_SCM_PRETEND_VERSION".into(), "5.4.0".into())));
        assert!(env.contains(&(
            "SETUPTOOLS_SCM_PRETEND_VERSION_FOR_MY_PKG_NAME".into(),
            "5.4.0".into()
        )));
        assert_eq!(scm_pretend_env(root.path(), None)[0].1, "1.0.0");
        assert_eq!(
            scm_pretend_env(root.path(), Some(("org/x", "bad;value")))[0].1,
            "1.0.0"
        );
    }

    #[test]
    fn e5_scm_environment_is_on_installs_activation_and_bootstrap_log() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "setup.py",
            "setup(name='pytest', use_scm_version=True)",
        );
        e3_marker(root.path(), "pytest-dev/pytest", "5.4");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();
        let planned = plan_bootstrap(root.path(), "e5-scm", &layout, &runner, options());
        let plan = &planned.plans[0];
        let expected = (
            "SETUPTOOLS_SCM_PRETEND_VERSION_FOR_PYTEST".into(),
            "5.4.0".into(),
        );
        assert!(e1_install_step(plan)
            .attempts
            .iter()
            .all(|cmd| cmd.env.contains(&expected)));
        assert!(plan.activation.env.contains(&expected));
        bootstrap_with(root.path(), "e5-scm", &layout, &runner, options());
        assert!(fs::read_to_string(layout.log_path("e5-scm"))
            .unwrap()
            .contains("SETUPTOOLS_SCM_PRETEND_VERSION_FOR_PYTEST=5.4.0"));
    }

    #[test]
    fn e5_hidden_scm_lookup_failure_retries_with_release_identity_and_constraints() {
        let root = tempfile::tempdir().unwrap();
        e2_python_tree(root.path());
        e3_marker(root.path(), "pytest-dev/pytest", "5.4");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let mut runner = e3_runner();
        runner.scripts.push(Script {
            when: "-e .".into(),
            output: "LookupError: setuptools-scm was unable to detect version".into(),
            exit: Some(1),
            times: Some(1),
            ..Script::default()
        });
        let report = bootstrap_with(root.path(), "e5-retry", &layout, &runner, options());
        assert_eq!(report.projects[0].outcome, ProjectOutcome::Prepared);
        let ran = runner.ran.lock().unwrap();
        let retry = ran
            .iter()
            .find(|cmd| {
                cmd.env
                    .iter()
                    .any(|(k, _)| k == "SETUPTOOLS_SCM_PRETEND_VERSION")
            })
            .unwrap();
        assert!(retry
            .argv
            .iter()
            .any(|arg| arg.ends_with("spec-constraints.txt")));
        assert!(fs::read_to_string(layout.log_path("e5-retry"))
            .unwrap()
            .contains("SCM LookupError retry"));
    }

    #[test]
    fn e5_environment_only_spec_never_adds_a_project_install() {
        let mut spec = *official_env_spec("pytest-dev/pytest", "5.4").unwrap();
        spec.install = "";
        let meta = PythonMeta {
            installable: true,
            extras: vec!["test".into()],
            ..Default::default()
        };
        assert!(python_install_targets(&meta, Some(&spec)).is_empty());
        assert!(!python_install_targets(&meta, None).is_empty());
        assert!(spec_install_target("").0.is_empty());
    }

    #[test]
    fn e5_setup_requires_installs_pip_before_building_without_isolation() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "setup.py",
            "setup(name='astropy', setup_requires=['astropy-helpers'])",
        );
        e3_marker(root.path(), "astropy/astropy", "3.0");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();
        let planned = plan_bootstrap(root.path(), "e5-pip", &layout, &runner, options());
        let plan = &planned.plans[0];
        let seed = plan
            .steps
            .iter()
            .position(|s| s.label == "seed pip and build tools for setup_requires")
            .unwrap();
        let build = plan
            .steps
            .iter()
            .position(|s| s.label == "install the project and its dependencies")
            .unwrap();
        assert!(seed < build);
        assert!(plan.steps[seed]
            .attempts
            .iter()
            .all(|c| c.argv.contains(&"pip".into())));
        assert!(plan.steps[build]
            .attempts
            .iter()
            .all(|c| c.argv.contains(&"--no-build-isolation".into())));
        assert!(plan.steps[0].attempts[0].argv.contains(&"--seed".into()));
    }

    #[test]
    fn e5_official_requirements_and_declared_test_extras_are_required_steps() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "setup.py",
            "setup(name='requests', extras_require={'test': ['trustme']})",
        );
        write(
            root.path(),
            "requirements-dev.txt",
            "trustme\npytest-httpbin==1.0.0\n",
        );
        e3_marker(root.path(), "psf/requests", "2.27");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();
        let planned = plan_bootstrap(root.path(), "e5-deps", &layout, &runner, options());
        let plan = &planned.plans[0];
        for label in [
            "install requirements-dev.txt (official spec)",
            "install declared test extra test",
        ] {
            let step = plan.steps.iter().find(|s| s.label == label).unwrap();
            assert!(step.required);
        }
        let extra = plan
            .steps
            .iter()
            .find(|s| s.label == "install declared test extra test")
            .unwrap();
        assert!(extra
            .attempts
            .iter()
            .all(|cmd| cmd.argv.contains(&".[test]".into())));
    }

    #[test]
    fn e6_no_isolation_seeds_declared_build_requirements() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "pyproject.toml", "[build-system]\nrequires = [\n  # 'not-a-dependency'\n  'setuptools>=40',\n  'setuptools-scm',\n  'wheel',\n]\n[tool.example]\nrequires = ['not-a-build-dependency']\n");
        write(root.path(), "setup.py", "setup(setup_requires=['setuptools-scm'])\nsetup_requires.extend(['template-engine>=2.7', 'code-generator>=1'])\n");
        write(
            root.path(),
            "setup.cfg",
            "[options]\nsetup_requires =\n    array-lib>=1.13\ninstall_requires = runtime-only\n",
        );
        assert_eq!(
            declared_build_requirements(root.path()),
            [
                "array-lib>=1.13",
                "code-generator>=1",
                "setuptools-scm",
                "setuptools>=40",
                "template-engine>=2.7",
                "wheel",
            ]
        );
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();
        let planned = plan_bootstrap(root.path(), "e6-build", &layout, &runner, options());
        let steps = &planned.plans[0].steps;
        let seed = steps
            .iter()
            .position(|s| s.label == "seed pip and build tools for setup_requires")
            .unwrap();
        let install = steps
            .iter()
            .position(|s| s.label == "install the project and its dependencies")
            .unwrap();
        assert!(seed < install);
        assert!(steps[seed]
            .attempts
            .iter()
            .all(|c| c.argv.contains(&"setuptools-scm".into())
                && c.argv.contains(&"template-engine>=2.7".into())));
    }

    #[test]
    fn e6_nested_pip_inherits_official_constraints_from_uv() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "setup.py",
            "setup(name='sample', setup_requires=['build-helper'])",
        );
        e3_marker(root.path(), "astropy/astropy", "3.0");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();
        let planned = plan_bootstrap(root.path(), "e6-nested", &layout, &runner, options());
        for step in &planned.plans[0].steps {
            for cmd in &step.attempts {
                if cmd.argv.windows(2).any(|args| args == ["pip", "install"]) {
                    assert!(cmd.env.iter().any(|(key, value)| key == "PIP_CONSTRAINT"
                        && value.ends_with(SPEC_CONSTRAINTS_FILE)));
                }
            }
        }
    }

    #[test]
    fn e6_compiler_retry_is_diagnostic_scoped_and_preserves_constraints() {
        let cmd = Cmd::new(
            vec![
                "python".into(),
                "-m".into(),
                "pip".into(),
                "install".into(),
                "-e".into(),
                ".".into(),
            ],
            Path::new("."),
            &[
                ("CFLAGS".into(), "-O2".into()),
                ("PIP_CONSTRAINT".into(), "/tmp/spec.txt".into()),
            ],
        );
        assert!(compiler_compat_retry(&cmd, "clang: error: missing header").is_none());
        let output = "clang: error: incompatible function pointer types [-Wincompatible-function-pointer-types]";
        let retry = compiler_compat_retry(&cmd, output).unwrap();
        assert_eq!(retry.argv, cmd.argv);
        assert!(retry
            .env
            .contains(&("PIP_CONSTRAINT".into(), "/tmp/spec.txt".into())));
        assert!(retry.env.contains(&(
            "CFLAGS".into(),
            "-O2 -Wno-error=incompatible-function-pointer-types".into()
        )));
        assert!(compiler_compat_retry(&retry, output).is_none());
    }

    #[test]
    fn e6_collection_repair_retains_spec_and_prior_constraints() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), SPEC_CONSTRAINTS_FILE, "library==1.2\n");
        write(root.path(), LEGACY_COMPAT_FILE, "backend<70\n");
        write(root.path(), "collection-constraints.txt", "transitive<3\n");
        let lines = collection_constraint_lines(root.path(), &["another<2"]);
        for pin in ["library==1.2", "backend<70", "transitive<3", "another<2"] {
            assert!(lines.contains(pin));
        }
        assert!(!repair_collection_dependencies(
            root.path(),
            &[],
            "unrelated assertion",
            5
        ));
    }

    fn make_python_cache_entry_ready(layout: &EnvLayout, plan: &Plan) -> PathBuf {
        let key = plan.cache_key.as_deref().expect("python cache key");
        let entry = layout.cache_entry(Ecosystem::Python, key);
        fs::create_dir_all(&entry).unwrap();
        write(
            &entry,
            "ready.json",
            &serde_json::json!({"cache_key": key}).to_string(),
        );
        entry
    }

    /// A collection repair is resolution knowledge for this exact environment,
    /// not mutable venv state: the next isolated venv with the same cache key
    /// receives every successfully learned known pin on every install path.
    #[test]
    fn e6_successful_collection_repairs_merge_and_reuse_for_the_same_key() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        write(
            worktree.path(),
            "requirements-dev.txt",
            "pytest\npytest-httpbin\n",
        );
        e3_marker(worktree.path(), "psf/requests", "2.27");
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();

        let first = plan_bootstrap(worktree.path(), "repair-1", &layout, &runner, options());
        let entry = make_python_cache_entry_ready(&layout, &first.plans[0]);
        assert!(persist_successful_collection_repair(
            &layout.run_dir("repair-1"),
            &["markupsafe<2.1"],
            true,
        ));
        assert!(persist_successful_collection_repair(
            &layout.run_dir("repair-1"),
            &["setuptools<81"],
            true,
        ));
        assert_eq!(
            cached_compatibility_pins(&entry),
            vec!["setuptools<81".to_string(), "markupsafe<2.1".to_string()]
        );

        let second = plan_bootstrap(worktree.path(), "repair-2", &layout, &runner, options());
        assert!(
            second.plans[0].cache_hit,
            "same key uses the cached resolution"
        );
        let constraints = layout.run_dir("repair-2").join(SPEC_CONSTRAINTS_FILE);
        let text = fs::read_to_string(&constraints).unwrap();
        assert!(text.contains("setuptools<81\n"), "{text}");
        assert!(text.contains("markupsafe<2.1\n"), "{text}");
        assert!(second.plans[0]
            .notes
            .iter()
            .any(|note| note.contains("reused host-recognized compatibility constraints")));

        let install_commands: Vec<&Cmd> = second.plans[0]
            .steps
            .iter()
            .flat_map(|step| &step.attempts)
            .filter(|cmd| cmd.argv.windows(2).any(|args| args == ["pip", "install"]))
            .collect();
        assert!(!install_commands.is_empty());
        let constraints_s = constraints.to_string_lossy().into_owned();
        for cmd in install_commands {
            assert!(
                cmd.argv
                    .windows(2)
                    .any(|args| { args[0] == "-c" && args[1].as_str() == constraints_s.as_str() })
                    || cmd
                        .env
                        .iter()
                        .any(|(key, value)| { key == "PIP_CONSTRAINT" && value == &constraints_s }),
                "every uv/pip, online/offline, project/dev install keeps the learned pins: {}",
                cmd.display()
            );
        }
    }

    #[test]
    fn e6_failed_or_unrecognized_collection_repairs_are_never_persisted() {
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let run = layout.run_dir("repair-refused");
        fs::create_dir_all(&run).unwrap();
        write(&run, PYTHON_CACHE_KEY_FILE, "0123456789abcdef");
        let entry = layout.cache_entry(Ecosystem::Python, "0123456789abcdef");
        fs::create_dir_all(&entry).unwrap();
        write(&entry, "ready.json", r#"{"cache_key":"0123456789abcdef"}"#);

        assert!(!persist_successful_collection_repair(
            &run,
            &["markupsafe<2.1"],
            false,
        ));
        assert!(!persist_successful_collection_repair(
            &run,
            &["worker-chosen-package==1"],
            true,
        ));
        assert!(cached_compatibility_pins(&entry).is_empty());
        assert!(!entry.join(CACHED_COMPAT_CONSTRAINTS_FILE).exists());
    }

    #[test]
    fn e6_compatibility_repairs_do_not_cross_cache_keys() {
        let worktree = tempfile::tempdir().unwrap();
        e2_python_tree(worktree.path());
        let state = tempfile::tempdir().unwrap();
        let layout = EnvLayout::at(state.path());
        let runner = e3_runner();

        let first = plan_bootstrap(worktree.path(), "key-a", &layout, &runner, options());
        make_python_cache_entry_ready(&layout, &first.plans[0]);
        assert!(persist_successful_collection_repair(
            &layout.run_dir("key-a"),
            &["markupsafe<2.1"],
            true,
        ));

        // setup.py is part of PYTHON_KEY_FILES, so this is a different
        // runtime/manifest/spec identity and must not inherit key A's repair.
        write(
            worktree.path(),
            "setup.py",
            "from setuptools import setup\nsetup(name='mypkg', install_requires=['six'])\n",
        );
        let different = plan_bootstrap(worktree.path(), "key-b", &layout, &runner, options());
        assert_ne!(first.plans[0].cache_key, different.plans[0].cache_key);
        assert!(!layout.run_dir("key-b").join(SPEC_CONSTRAINTS_FILE).exists());
        assert!(different.plans[0]
            .notes
            .iter()
            .all(|note| !note.contains("reused host-recognized")));
    }

    #[test]
    fn e6_src_layout_single_file_module_is_discovered() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "setup.py", "setup(name='sample')");
        write(root.path(), "src/sample.py", "");
        assert_eq!(python_import_name(root.path()).as_deref(), Some("sample"));
    }
}
