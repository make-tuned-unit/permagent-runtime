//! Permagent agent stress harness ($0 part, Phase B).
//!
//! # Model
//!
//! A scenario is an ordinary `#[test]` that calls [`run`]. In the *parent*
//! process (the normal `cargo test` process) `run` does NOT execute the body:
//! it re-executes the very same test binary, filtered to exactly this test, once
//! per repetition, inside a brand-new sandbox:
//!
//! * a fresh `PERMAGENT_PATH_ROOT` and `HOME` under the scratch directory;
//! * a scrubbed environment (no API keys, proxies pointed at a dead port,
//!   Ollama pointed at a dead port, keychain disabled);
//! * a `PATH` whose first entry is a directory of *recording shims* for every
//!   external binary an agent could reach (`osascript`, `docker`, `rsync`,
//!   `ssh`, `gh`, `claude`, `codex`, ...). Any shim call fails the scenario
//!   unless the scenario declared it with [`Sandbox::allow_shim`];
//! * a hard wall-clock timeout (the child is killed, the rep fails).
//!
//! In the *child* process `run` verifies the isolation guard, runs the body on a
//! tokio runtime, then checks the shim log. Process isolation is what makes a
//! per-scenario `PERMAGENT_PATH_ROOT` real even for code that pins process
//! globals (the session pool, `Config::global()`).
//!
//! # Guard
//!
//! The guard fails the run if `HOME` or the data root resolve to the owner's
//! real ones (`STRESS_REAL_HOME`, captured by the parent from its own
//! environment before anything is overridden), or if the sandbox root is not
//! under the scratch directory. With `STRESS_CANARY=1` the parent also
//! fingerprints `$REAL_HOME/.permagent` before and after every rep and fails if
//! it changed.

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const CHILD_ENV: &str = "PERMAGENT_STRESS_CHILD";
const REAL_HOME_ENV: &str = "STRESS_REAL_HOME";
const SCRATCH_ENV: &str = "STRESS_SCRATCH";
const REPORT_ENV: &str = "STRESS_REPORT";
const SEED_ENV: &str = "STRESS_SEED";
const REP_ENV: &str = "STRESS_REP";
const ALLOW_SHIMS_ENV: &str = "STRESS_ALLOW_SHIMS";

/// Binaries an agent might reach. Each gets a recording shim that exits 97.
pub const SHIMMED: &[&str] = &[
    "osascript", "docker", "rsync", "ssh", "scp", "gh", "claude", "codex", "open", "security",
    "ollama", "say", "afplay", "launchctl", "pbcopy", "pbpaste", "curl", "wget", "nc", "sudo",
];

/// What a scenario declares about itself.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    /// Agent roster name, e.g. "meetings", "council".
    pub agent: &'static str,
    /// Repetitions, each in its own fresh sandbox process.
    pub reps: u32,
    /// Wall-clock bound per repetition. A hang is a failure, never a stall.
    pub timeout_secs: u64,
}

impl Spec {
    pub const fn new(agent: &'static str, reps: u32, timeout_secs: u64) -> Self {
        Self { agent, reps, timeout_secs }
    }
}

/// The per-repetition sandbox handed to a scenario body (child process only).
pub struct Sandbox {
    root: PathBuf,
    pub rep: u32,
    pub seed: u64,
    rng: std::cell::Cell<u64>,
}

impl Sandbox {
    /// A rootless sandbox that only carries the RNG (for determinism self-tests).
    pub fn for_seed(seed: u64) -> Self {
        Self { root: PathBuf::new(), rep: 0, seed, rng: std::cell::Cell::new(seed | 1) }
    }
    /// `PERMAGENT_PATH_ROOT` for this repetition.
    pub fn data_root(&self) -> PathBuf {
        self.root.join("data")
    }
    /// `HOME` for this repetition.
    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }
    /// A scratch directory for fixtures (temporary git repos etc).
    pub fn work_dir(&self) -> PathBuf {
        let p = self.root.join("work");
        let _ = fs::create_dir_all(&p);
        p
    }
    pub fn shim_dir(&self) -> PathBuf {
        self.root.join("shims")
    }
    /// Lines recorded by the shims so far: `name\targs`.
    pub fn shim_calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("shim-calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
    /// Replace a shim with a scripted one (`body` is a /bin/sh script). Its
    /// calls are still logged and the scenario is allowed to make them.
    pub fn script_shim(&self, name: &str, body: &str) {
        let path = self.shim_dir().join(name);
        let log = self.root.join("shim-calls.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\t%s\\n' '{name}' \"$*\" >> '{}'\n{body}\n",
            log.display()
        );
        fs::write(&path, script).expect("write shim");
        set_exec(&path);
        let mut allowed = std::env::var(ALLOW_SHIMS_ENV).unwrap_or_default();
        allowed.push_str(&format!(",{name}"));
        std::env::set_var(ALLOW_SHIMS_ENV, allowed);
    }
    /// Declare that the scenario may legitimately call this (still logging) shim.
    pub fn allow_shim(&self, name: &str) {
        let mut allowed = std::env::var(ALLOW_SHIMS_ENV).unwrap_or_default();
        allowed.push_str(&format!(",{name}"));
        std::env::set_var(ALLOW_SHIMS_ENV, allowed);
    }
    /// Deterministic pseudo-random number (xorshift64*), seeded per rep.
    pub fn next_u64(&self) -> u64 {
        let mut x = self.rng.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng.set(x);
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    /// Seeded Fisher-Yates shuffle: randomised order that is reproducible from
    /// the printed seed.
    pub fn shuffle<T>(&self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = (self.next_u64() % (i as u64 + 1)) as usize;
            items.swap(i, j);
        }
    }
}

fn set_exec(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut perm = fs::metadata(path).expect("meta").permissions();
    perm.set_mode(0o755);
    fs::set_permissions(path, perm).expect("chmod");
}

fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Entry point used by [`scenario!`]. `test_path` is the libtest name of the
/// calling test (crate prefix stripped); `body` is the scenario.
pub fn run<F, Fut>(spec: Spec, test_path: &str, body: F)
where
    F: FnOnce(Sandbox) -> Fut,
    Fut: Future<Output = ()>,
{
    if std::env::var(CHILD_ENV).is_ok() {
        run_child(spec, body);
    } else {
        run_parent(spec, test_path);
    }
}

fn run_child<F, Fut>(spec: Spec, body: F)
where
    F: FnOnce(Sandbox) -> Fut,
    Fut: Future<Output = ()>,
{
    let sandbox = guard_and_build();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let log_path = sandbox.root.join("shim-calls.log");
    let agent = spec.agent;
    rt.block_on(body(sandbox));
    // Unstubbed external seam check: any shim call that was not declared is a bug.
    let allowed = std::env::var(ALLOW_SHIMS_ENV).unwrap_or_default();
    let allowed: Vec<&str> = allowed.split(',').filter(|s| !s.is_empty()).collect();
    let calls = fs::read_to_string(&log_path).unwrap_or_default();
    for line in calls.lines() {
        let name = line.split('\t').next().unwrap_or("");
        assert!(
            allowed.contains(&name),
            "ISOLATION BREACH [{agent}]: the scenario reached the unstubbed external binary `{name}` ({line})"
        );
    }
}

fn guard_and_build() -> Sandbox {
    let real_home = std::env::var(REAL_HOME_ENV).expect("STRESS_REAL_HOME missing: child not started by the harness");
    let scratch = std::env::var(SCRATCH_ENV).expect("STRESS_SCRATCH missing");
    let root = PathBuf::from(std::env::var("PERMAGENT_STRESS_ROOT").expect("PERMAGENT_STRESS_ROOT missing"));
    let home = std::env::var("HOME").unwrap_or_default();
    let data = std::env::var("PERMAGENT_PATH_ROOT").unwrap_or_default();
    // The guard. Any failure here aborts the run before an agent executes.
    assert!(!real_home.is_empty() && real_home != "/", "guard: real home unknown");
    assert_ne!(home, real_home, "GUARD: HOME resolves to the real home");
    assert!(!home.starts_with(&format!("{real_home}/.permagent")), "GUARD: HOME inside the real data root");
    assert!(!data.is_empty(), "GUARD: PERMAGENT_PATH_ROOT unset");
    assert_ne!(data, format!("{real_home}/.permagent"), "GUARD: data root is the real ~/.permagent");
    assert!(!data.starts_with(&format!("{real_home}/.permagent")), "GUARD: data root inside the real ~/.permagent");
    assert!(
        data.starts_with(&scratch) && home.starts_with(&scratch),
        "GUARD: HOME/data root not under the scratch dir ({scratch})"
    );
    assert!(data.starts_with(root.to_str().unwrap()), "GUARD: data root not under the sandbox root");
    for key in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GOOGLE_API_KEY", "OPENROUTER_API_KEY", "DEEPSEEK_API_KEY"] {
        assert!(std::env::var(key).is_err(), "GUARD: {key} leaked into the sandbox");
    }
    let rep: u32 = std::env::var(REP_ENV).ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let seed: u64 = std::env::var(SEED_ENV).ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    Sandbox {
        root,
        rep,
        seed,
        rng: std::cell::Cell::new(seed | 1),
    }
}

fn fingerprint(dir: &Path) -> BTreeMap<String, (u64, u128)> {
    let mut out = BTreeMap::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                out.insert(e.file_name().to_string_lossy().into_owned(), (m.len(), mt));
            }
        }
    }
    out
}

fn run_parent(spec: Spec, test_path: &str) {
    let exe = std::env::current_exe().expect("current_exe");
    let real_home = std::env::var(REAL_HOME_ENV)
        .ok()
        .or_else(|| std::env::var("HOME").ok())
        .expect("HOME unset in the parent");
    let scratch = std::env::var(SCRATCH_ENV)
        .unwrap_or_else(|_| std::env::temp_dir().join("permagent-stress").to_string_lossy().into_owned());
    fs::create_dir_all(&scratch).expect("scratch dir");
    assert!(
        !Path::new(&scratch).starts_with(format!("{real_home}/.permagent")),
        "scratch dir inside the real data root"
    );
    let canary = std::env::var("STRESS_CANARY").ok().as_deref() == Some("1");
    let live = Path::new(&real_home).join(".permagent");
    let before = canary.then(|| fingerprint(&live));
    let base_seed: u64 = std::env::var(SEED_ENV).ok().and_then(|v| v.parse().ok()).unwrap_or(20261124);
    let mut failures: Vec<String> = Vec::new();
    for rep in 0..spec.reps {
        let seed = base_seed ^ hash_str(test_path) ^ (rep as u64).wrapping_mul(0x9E3779B97F4A7C15);
        let root = Path::new(&scratch).join(format!(
            "{}-{}-{}-r{}",
            spec.agent,
            test_path.rsplit("::").next().unwrap_or("t"),
            std::process::id(),
            rep
        ));
        let _ = fs::remove_dir_all(&root);
        for sub in ["data", "home", "tmp", "work", "shims"] {
            fs::create_dir_all(root.join(sub)).expect("sandbox dir");
        }
        install_shims(&root);
        let started = Instant::now();
        let verdict = spawn_child(&exe, test_path, &root, &scratch, &real_home, seed, rep, spec.timeout_secs);
        match verdict {
            Ok(()) => {
                let _ = fs::remove_dir_all(&root);
            }
            Err(msg) => {
                failures.push(format!(
                    "rep {rep}/{} seed={seed} after {:?} (sandbox kept: {}):\n{msg}",
                    spec.reps,
                    started.elapsed(),
                    root.display()
                ));
                // A failing deterministic scenario fails on rep 0; do not burn the
                // remaining reps (and the timeout budget) proving it again.
                break;
            }
        }
    }
    if let Some(before) = before {
        let after = fingerprint(&live);
        assert_eq!(before, after, "CANARY: the real ~/.permagent changed while a scenario ran");
    }
    write_report(spec, test_path, failures.is_empty());
    if !failures.is_empty() {
        panic!(
            "scenario [{}] {test_path} FAILED\n{}",
            spec.agent,
            failures.join("\n---\n")
        );
    }
}

fn write_report(spec: Spec, test_path: &str, pass: bool) {
    if let Ok(path) = std::env::var(REPORT_ENV) {
        use std::io::Write;
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(
                f,
                "{{\"agent\":\"{}\",\"test\":\"{}\",\"reps\":{},\"pass\":{}}}",
                spec.agent, test_path, spec.reps, pass
            );
        }
    }
}

fn install_shims(root: &Path) {
    let dir = root.join("shims");
    let log = root.join("shim-calls.log");
    for name in SHIMMED {
        let path = dir.join(name);
        let script = format!(
            "#!/bin/sh\nprintf '%s\\t%s\\n' '{name}' \"$*\" >> '{}'\necho 'permagent-stress shim: {name} is not available in the sandbox' >&2\nexit 97\n",
            log.display()
        );
        fs::write(&path, script).expect("shim");
        set_exec(&path);
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_child(
    exe: &Path,
    test_path: &str,
    root: &Path,
    scratch: &str,
    real_home: &str,
    seed: u64,
    rep: u32,
    timeout_secs: u64,
) -> Result<(), String> {
    let data = root.join("data");
    let home = root.join("home");
    let path = format!(
        "{}:/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin",
        root.join("shims").display()
    );
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .args([test_path, "--exact", "--include-ignored", "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, "1")
        .env("PERMAGENT_STRESS_ROOT", root)
        .env(REAL_HOME_ENV, real_home)
        .env(SCRATCH_ENV, scratch)
        .env(SEED_ENV, seed.to_string())
        .env(REP_ENV, rep.to_string())
        .env(ALLOW_SHIMS_ENV, "")
        .env("HOME", &home)
        .env("PERMAGENT_PATH_ROOT", &data)
        .env("TMPDIR", root.join("tmp"))
        .env("PATH", path)
        .env("PERMAGENT_DISABLE_KEYRING", "1")
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LOG", "warn")
        .env("LANG", "en_US.UTF-8")
        .env("TZ", "UTC")
        // Any unstubbed HTTP(S) client dies here instead of reaching the net.
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("http_proxy", "http://127.0.0.1:9")
        .env("https_proxy", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1,localhost,::1")
        .env("no_proxy", "127.0.0.1,localhost,::1")
        .env("OLLAMA_HOST", "http://127.0.0.1:9")
        // Keep the toolchain reachable for tests that shell out to cargo/git.
        .env("CARGO_MANIFEST_DIR", std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The daemon test binaries find libsherpa/onnxruntime through this; the
    // environment is otherwise cleared.
    for key in ["DYLD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH"] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn failed: {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("wait failed: {e}")),
        }
    };
    let stdout = t_out.join().unwrap_or_default();
    let stderr = t_err.join().unwrap_or_default();
    match status {
        Some(st) if st.success() && stdout.contains("1 passed") => Ok(()),
        Some(st) if st.success() => Err(format!("child filter matched no test (is the name right?)\n{}", tail(&stdout, 20))),
        Some(st) => Err(format!("child failed ({st}):\n{}", panic_lines(&stdout, &stderr))),
        None => Err(format!(
            "TIMEOUT after {timeout_secs}s (the scenario hung):\n{}",
            panic_lines(&stdout, &stderr)
        )),
    }
}

fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The part of the child's output that explains the failure: the panic message.
fn panic_lines(stdout: &str, stderr: &str) -> String {
    let all = format!("{stdout}\n{stderr}");
    let lines: Vec<&str> = all.lines().collect();
    let mut keep: Vec<&str> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if l.contains("panicked at") {
            keep.extend(lines[i..lines.len().min(i + 8)].iter().copied());
            break;
        }
    }
    if keep.is_empty() {
        return tail(&all, 25);
    }
    keep.join("\n")
}

/// Declare a scenario. Expands to a call of [`run`] with the libtest name of the
/// enclosing function, so the parent can re-exec exactly this test.
///
/// ```ignore
/// #[test]
/// fn pump_multipart_first_field_is_audio() {
///     scenario!(Spec::new("meetings", 3, 120), |sb| async move { /* ... */ });
/// }
/// ```
#[macro_export]
macro_rules! scenario {
    ($spec:expr, $body:expr) => {{
        fn __marker() {}
        let full = ::std::any::type_name_of_val(&__marker);
        // "<crate>::a::b::test_fn::__marker" -> "a::b::test_fn"
        let trimmed = full.strip_suffix("::__marker").unwrap_or(full);
        let path = trimmed.split_once("::").map(|(_, rest)| rest).unwrap_or(trimmed);
        $crate::run($spec, path, $body)
    }};
}
