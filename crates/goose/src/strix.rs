//! The Guard — the security character agent, born of Strix.
//!
//! The Guard continuously probes the user's OWN projects for security flaws
//! and keeps a living fix checklist. It wraps the Strix pentest engine
//! (github.com/usestrix/strix, Apache-2.0) as an external scanner and ingests
//! its SARIF output; the agent layer here is the standing character: the
//! enable flag, the scope guard, and the identity Henry can describe. All
//! internal ids, config keys and log targets keep the `strix` spelling — only
//! the display name is "The Guard".
//!
//! Two rules are in CODE, not in a prompt, because a security agent that runs
//! live exploit tooling must not be able to talk itself out of them:
//!
//! 1. **Scope.** Only paths inside the user's own registered project roots are
//!    scannable. Anything else — a URL, a neighbour's checkout, a system
//!    directory — is refused before the scanner is invoked.
//! 2. **Reporting, not remediation.** The Guard files findings. It never edits
//!    code to "fix" what it found. Sweeps are instructed static-only (no live
//!    traffic, no target modification) via the engine's instruction channel —
//!    an instruction, not an enforced code path. `classify`/`ScanPosture`
//!    exist for a future active-scan gate but are not wired at runtime, so no
//!    claim of "intrusive ops are proposed for approval" is made anywhere.

use std::path::{Path, PathBuf};

use crate::config::Config;

/// Config key in `~/.permagent/config.yaml`. Off by default: a scanner that
/// runs live exploit tooling is switched on deliberately, never by upgrade.
pub const STRIX_ENABLED_KEY: &str = "strix_enabled";
/// Optional `user@host`. When set, sweeps rsync the project there, run `strix`
/// against that machine's Docker (Colima), and pull `.strix` back. A forwarded
/// Docker socket is not enough: the engine bind-mounts the local path, which
/// does not exist on the remote daemon. Empty / unset = scan on this Mac.
pub const STRIX_DOCKER_SSH_KEY: &str = "strix_docker_ssh";
/// Optional identity file for the remote host (`ssh -i`). Also read from the
/// `STRIX_DOCKER_SSH_IDENTITY` env var so launchd does not need a key path in
/// config.yaml. Default SSH config (`Host m1`, agent, etc.) is enough when
/// this is unset.
pub const STRIX_DOCKER_SSH_IDENTITY_KEY: &str = "strix_docker_ssh_identity";
/// Self-knowledge id (also the World roster id and the agent.yaml worker key).
pub const STRIX_FEATURE_ID: &str = "strix";
/// The character's name. The engine underneath stays Strix; the character the
/// user meets is The Guard.
pub const STRIX_NAME: &str = "The Guard";

pub fn is_enabled() -> bool {
    Config::global()
        .get_param::<bool>(STRIX_ENABLED_KEY)
        .unwrap_or(false)
}

/// The remote scanner host, if configured. Whitespace-only is treated as unset
/// so a leftover blank key cannot send rsync to an empty `user@`.
pub fn docker_ssh_target() -> Option<String> {
    Config::global()
        .get_param::<String>(STRIX_DOCKER_SSH_KEY)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Optional `ssh -i` path for the remote host.
pub fn docker_ssh_identity() -> Option<String> {
    if let Ok(env) = std::env::var("STRIX_DOCKER_SSH_IDENTITY") {
        let trimmed = env.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    Config::global()
        .get_param::<String>(STRIX_DOCKER_SSH_IDENTITY_KEY)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// What a proposed operation is allowed to do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanPosture {
    /// Read-only inspection of source and configuration — runs autonomously.
    Passive,
    /// Live traffic against a locally-running target — proposes first.
    Active,
    /// Anything that would modify the target or reach outside it — refused.
    Forbidden,
}

/// Classify a scan mode. Deliberately conservative: an unknown mode is
/// `Forbidden`, never "probably fine".
pub fn classify(mode: &str) -> ScanPosture {
    match mode.trim().to_ascii_lowercase().as_str() {
        "source" | "sast" | "secrets" | "deps" | "config" => ScanPosture::Passive,
        "dast" | "fuzz" | "probe" => ScanPosture::Active,
        _ => ScanPosture::Forbidden,
    }
}

/// Why a target was refused. Carried into the log/report so a refusal is never
/// silent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeRefusal {
    /// Not a filesystem path (a URL, a hostname).
    NotAPath,
    /// A real path, but outside every registered project root.
    OutsideProjectRoots,
}

/// The scope guard. `roots` is the set of the user's own project roots.
///
/// Canonicalizes before comparing so `..` traversal cannot escape a root, and
/// requires a genuine path-component boundary so `/work/app-evil` does not pass
/// as a child of `/work/app`.
///
/// A target that will not canonicalize is REFUSED, never approximated. The
/// fallback to the raw path was the whole guarantee undone: `starts_with` is
/// purely lexical over components and does not resolve `..`, so
/// `/work/app/../../../etc/nope` — which does not exist, so does not resolve —
/// "started with" `/work/app` and was handed back as an approved scan root. A
/// path the Guard cannot resolve is not a path it may scan, and a directory
/// that is not there is no use to the scanner regardless.
pub fn check_scope(target: &str, roots: &[PathBuf]) -> Result<PathBuf, ScopeRefusal> {
    let raw = target.trim();
    if raw.is_empty() || raw.contains("://") {
        return Err(ScopeRefusal::NotAPath);
    }
    let candidate = Path::new(raw);
    let Ok(resolved) = candidate.canonicalize() else {
        return Err(ScopeRefusal::NotAPath);
    };
    for root in roots {
        let root_resolved = root.canonicalize().unwrap_or_else(|_| root.clone());
        if resolved == root_resolved || resolved.starts_with(&root_resolved) {
            return Ok(resolved);
        }
    }
    Err(ScopeRefusal::OutsideProjectRoots)
}

/// Directories rsync skips and the empty-tree preflight skips. Keep the two
/// lists the same: a path that never reaches the scanner must not count as
/// scannable, or a tree looks populated locally and empty to Strix.
pub const SCAN_EXCLUDES: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    "__pycache__",
];

/// One rule for a secret-bearing file or directory, matched against a single
/// path component (a basename) and never against a path with a `/` in it.
/// GNU rsync and macOS's openrsync disagree on how an unanchored `a/b` pattern
/// is matched (end of path vs. from the transfer root), but both match a
/// slash-free pattern against the basename at every depth — so nesting cannot
/// slip a secret past these rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretName {
    /// The whole name, e.g. `.env`.
    Exact(&'static str),
    /// Names starting with this, e.g. `id_rsa` for `id_rsa*`.
    Prefix(&'static str),
    /// Names ending with this, e.g. `.pem` for `*.pem`.
    Suffix(&'static str),
    /// Names containing this, e.g. `.tfstate` for `*.tfstate*`.
    Contains(&'static str),
}

impl SecretName {
    /// Whether `name` (one path component) is covered by this rule.
    pub fn matches(self, name: &str) -> bool {
        match self {
            SecretName::Exact(s) => name == s,
            SecretName::Prefix(p) => name.starts_with(p),
            SecretName::Suffix(s) => name.ends_with(s),
            SecretName::Contains(c) => name.contains(c),
        }
    }

    /// The same rule as an rsync `--exclude` pattern.
    pub fn rsync_pattern(self) -> String {
        match self {
            SecretName::Exact(s) => s.to_string(),
            SecretName::Prefix(p) => format!("{p}*"),
            SecretName::Suffix(s) => format!("*{s}"),
            SecretName::Contains(c) => format!("*{c}*"),
        }
    }
}

/// Secret-bearing names that never leave this machine for the scanner host:
/// excluded from every rsync of a scan and skipped by the empty-tree
/// preflight. One table drives both, so they cannot drift.
///
/// Until 2026-11-17 only [`SCAN_EXCLUDES`] (build folders) applied, so `.env*`
/// files, keys and cloud credentials in a project were copied to the
/// `strix_docker_ssh` host, where a model-driven scanner reads the tree.
///
/// Each entry matches files AND directories of that name (a superset of a
/// directory-only rule), so `.aws`, `.ssh`, `.gnupg`, `.kube`, `.docker` and
/// `secrets` go whole; `.docker` is excluded whole rather than just
/// `.docker/config.json` because a pattern with a `/` in it is matched
/// differently by the two rsync implementations. `.git` is already excluded
/// whole by [`SCAN_EXCLUDES`] (basename rule, every depth, file or directory),
/// which covers its credential-bearing `config` and the secrets in its history.
/// `.permagent` is the app's own default state root.
///
/// Lost coverage, deliberately and with no opt-in: the Guard can no longer
/// report a live secret sitting in a `.env*`/`.envrc` file, a private key or
/// certificate committed into the tree, a token in `.npmrc`/`.pypirc`/`.netrc`,
/// Terraform variables or state, Dockerfiles kept under `.docker/`, or flaws in
/// source files named `credentials*` / `secrets.*` — the scanner never sees
/// them. Shipping the secrets themselves to another host and a cloud model is
/// the larger harm.
pub const SECRET_NAMES: &[SecretName] = &[
    SecretName::Exact(".env"),
    SecretName::Prefix(".env."),
    SecretName::Exact(".envrc"),
    SecretName::Suffix(".pem"),
    SecretName::Suffix(".key"),
    SecretName::Suffix(".p12"),
    SecretName::Suffix(".pfx"),
    SecretName::Suffix(".keystore"),
    SecretName::Suffix(".jks"),
    SecretName::Prefix("id_rsa"),
    SecretName::Prefix("id_ed25519"),
    SecretName::Prefix("id_ecdsa"),
    SecretName::Exact(".netrc"),
    SecretName::Exact(".npmrc"),
    SecretName::Exact(".pypirc"),
    SecretName::Exact(".aws"),
    SecretName::Exact(".ssh"),
    SecretName::Exact(".gnupg"),
    SecretName::Exact(".kube"),
    SecretName::Exact(".docker"),
    SecretName::Exact("secrets"),
    SecretName::Prefix("secrets."),
    SecretName::Prefix("credentials"),
    SecretName::Suffix(".tfvars"),
    SecretName::Contains(".tfstate"),
    SecretName::Exact(".permagent"),
];

/// Whether one path component names secret-bearing material.
pub fn is_secret_name(name: &str) -> bool {
    SECRET_NAMES.iter().any(|rule| rule.matches(name))
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// The anchored rsync exclude (`/<relative path>`) for the app's state root
/// when it sits strictly inside the transfer root `target`. `None` when it is
/// not inside, or when its relative path cannot be written as a literal rsync
/// pattern (not UTF-8, or it holds a wildcard character) — the caller refuses
/// such a target instead of guessing.
fn state_root_exclude(target: &Path, state_root: &Path) -> Option<String> {
    let rel = state_root.strip_prefix(target).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    let rel = rel.to_str()?;
    if rel.chars().any(|c| matches!(c, '*' | '?' | '[' | '\\')) {
        return None;
    }
    Some(format!("/{rel}"))
}

/// Why a scan target is refused outright, or `None` when it may be scanned.
///
/// rsync's excludes apply to entries BELOW the transfer root, never to the
/// root itself, so a project whose root is `~/.ssh` or `<repo>/secrets` would
/// otherwise be copied whole. Refused: a target with any secret-bearing path
/// component, a target inside (or equal to) the app's state root, and a target
/// containing the state root at a path no literal rsync rule can exclude.
/// Expects the canonical target from [`check_scope`]. The text never says
/// "no scannable files", so the sweep reports a refusal as a failure.
pub fn secret_target_refusal(target: &Path, state_root: &Path) -> Option<String> {
    let target = canonical_or_raw(target);
    for component in target.components() {
        if let std::path::Component::Normal(name) = component {
            let name = name.to_string_lossy();
            if is_secret_name(&name) {
                return Some(format!(
                    "refused: scan target {} is secret-bearing material (`{name}`) and is \
                     never copied to the scanner",
                    target.display()
                ));
            }
        }
    }
    let state_root = canonical_or_raw(state_root);
    if target.starts_with(&state_root) {
        return Some(format!(
            "refused: scan target {} is inside Permagent's own state directory",
            target.display()
        ));
    }
    if state_root.starts_with(&target) && state_root_exclude(&target, &state_root).is_none() {
        return Some(format!(
            "refused: scan target {} contains Permagent's state directory at a path rsync \
             cannot exclude literally",
            target.display()
        ));
    }
    None
}

/// The rsync filter arguments for one scan transfer of `target`.
///
/// rsync applies the FIRST rule that matches and every rule here is an
/// exclude, so nothing can re-include a secret; the secret rules still come
/// first so that an `--include` added after them later could not override
/// them. No per-directory merge (`-F`, `-C`, `--filter=dir-merge`) is ever
/// added, so a `.rsync-filter` inside a project cannot inject an include.
pub fn rsync_filter_args(target: &Path, state_root: &Path) -> Vec<String> {
    let target = canonical_or_raw(target);
    let state_root = canonical_or_raw(state_root);
    let mut args: Vec<String> = SECRET_NAMES
        .iter()
        .map(|rule| format!("--exclude={}", rule.rsync_pattern()))
        .collect();
    if let Some(anchored) = state_root_exclude(&target, &state_root) {
        args.push(format!("--exclude={anchored}"));
    }
    args.extend(SCAN_EXCLUDES.iter().map(|ex| format!("--exclude={ex}")));
    args
}

/// The scanner's last-gasp error when the Agents SDK has rewound a conversation
/// so many times that nothing is left to send.
pub const EMPTY_MODEL_INPUT_MARKER: &str = "Prepared model input is empty";

/// True when the sweep found nothing it can send to the model — i.e. our OWN
/// pre-spawn `has_scannable_files` check refused the tree.
///
/// This deliberately does NOT include the scanner's `Prepared model input is
/// empty`. That reading was a guess made from a log line (health-watch
/// 2026-08-27, Kinrows) and it was wrong: m1's own `strix.log` for those runs
/// shows the agent enumerating real source files, then dozens of
/// `Rate limit reached for … tokens per min (TPM): Limit 200000` errors, then
/// `Unable to fully rewind session`, and only then the empty input. Treating an
/// upstream rate-limit failure as "this project has nothing to scan" logged it
/// at INFO, skipped the error announce, and is the single reason the Guard
/// could attempt a scan every day for twenty days, complete none, and look
/// healthy the whole time.
pub fn is_empty_input_skip(err: &str) -> bool {
    err.contains("no scannable files")
}

/// Strix's exit code when a scan COMPLETED and reported vulnerabilities
/// (`strix/interface/main.py`: `if report_state.vulnerability_reports:
/// sys.exit(2)`, verified in strix 1.4.1 on 2026-09-25). A finding is the
/// scan's product, not a failure: treating 2 as a crash dropped every scan
/// that found something (Plekk, 2026-09-25: a complete SARIF with a CVSS 9.8
/// auth finding was discarded as "scanner exited exit status: 2").
pub const SCANNER_EXIT_FINDINGS: i32 = 2;

/// Whether the scanner's exit means "the scan ran": clean (0) or with
/// findings ([`SCANNER_EXIT_FINDINGS`]). The caller still requires the SARIF.
pub fn scanner_completed(status: std::process::ExitStatus) -> bool {
    status.success() || status.code() == Some(SCANNER_EXIT_FINDINGS)
}

pub fn classify_scanner_failure(status: std::process::ExitStatus, detail: &str) -> String {
    if detail.contains(EMPTY_MODEL_INPUT_MARKER) {
        // Named, not blamed on the project: the tree already passed
        // `has_scannable_files` before the scanner was spawned, so an empty
        // model input can only have come from the model side.
        "scanner aborted with an empty model input — the model API rate-limited the scan and \
         the retry/rewind left nothing to send. Lower the scan cadence or raise the \
         tokens-per-minute limit for the `strix_llm` model"
            .to_string()
    } else {
        format!("scanner exited {status}: {detail}")
    }
}

/// Any regular file under `root` that rsync would copy. Empty after excludes
/// means Strix will crash with empty model input — refuse before spawning it.
pub fn has_scannable_files(root: &Path) -> bool {
    fn walk(dir: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if SCAN_EXCLUDES.iter().any(|ex| *ex == name.as_ref()) || is_secret_name(&name) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                if walk(&path) {
                    return true;
                }
            } else if path.is_file() {
                return true;
            }
        }
        false
    }
    walk(root)
}

/// Self-knowledge descriptor. Rendered into `<permagent_self>` only while the
/// flag is on (see `self_knowledge::worker_descriptor_visible`), so the brief —
/// and its snapshots — are byte-identical until the Guard is deliberately enabled.
pub const SELF_KNOWLEDGE_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: STRIX_FEATURE_ID,
        display_name: "The Guard",
        category: crate::agents::self_knowledge::FeatureCategory::Worker,
        what_it_does:
            "Continuously probes the user's own projects for security flaws — exposed secrets, \
             vulnerable dependencies, injection and access-control weaknesses, risky \
             configuration — and keeps a living checklist of what to fix, each item carrying \
             its severity, CWE, location, and remediation. Powered by the Strix pentest engine. \
             This daemon scan service is separate from the goal worker: that worker's \
             engine-pending label is not scan health. Project Guard supports a requested rescan; \
             dependency preflight is not a completed scan",
        why_it_matters:
            "Security review that happens on its own cadence instead of when someone remembers \
             to ask. When the user asks what is wrong with a project, the Guard's findings are the \
             standing answer — and it only ever reports: it never edits code to fix what it \
             found, and every sweep is instructed to stay static-only, sending no live traffic \
             at the target and modifying nothing",
        state_source: crate::agents::self_knowledge::StateSource::Queryable,
        // The setup lesson: run it FOR the user through the shell — nobody
        // should have to visit a website or edit a plist to arm the Guard.
        // The scanner's model and API key come from Permagent's own config
        // (strix_llm, default Haiku on the provider key already stored), so
        // install + enable is genuinely the whole job.
        teaching: &[
            crate::agents::self_knowledge::TeachingStep {
                title: "Check the ground",
                body: "If `strix_docker_ssh` is set in ~/.permagent/config.yaml, Docker and the \
                       scanner live on THAT host (Colima), not this Mac — a forwarded Docker \
                       socket is not enough because Strix bind-mounts the local path. Check with \
                       `ssh <host> 'PATH=/opt/homebrew/bin:$PATH \
                       DOCKER_HOST=unix://$HOME/.colima/default/docker.sock docker info'` and \
                       `ssh <host> ~/.local/bin/strix --version`. After a reboot of that host, \
                       `ssh <host> 'PATH=/opt/homebrew/bin:$PATH colima start'`. If the key is \
                       unset, Docker and Python 3.12+ must be installed and running here. Report \
                       what you found in one plain sentence before going further. The read-only \
                       /api/guard/preflight endpoint checks those exact dependencies and reports a \
                       timestamp. Project Guard's Rescan action uses \
                       POST /api/projects/{id}/guard/rescan; queued is not completed. \
                       Scans use the configured paid scanner model and retain all existing gates.",
                open_surface: None,
                confirm: None,
            },
            crate::agents::self_knowledge::TeachingStep {
                title: "Install the scanner for them",
                body: "Install `strix-agent` on the machine that runs Docker. With \
                       `strix_docker_ssh` set: `ssh <host> 'pipx install strix-agent'` (if pipx \
                       is missing there, brew-install pipx on that host first). Verify with \
                       `ssh <host> ~/.local/bin/strix --help`. This Mac does not need a local \
                       strix or a local Docker VM when that key is set. Without the key: \
                       `pipx install strix-agent` here and verify `~/.local/bin/strix --help`.",
                open_surface: None,
                confirm: None,
            },
            crate::agents::self_knowledge::TeachingStep {
                title: "Costs, stated plainly",
                body: "Tell them: each sweep is a real AI scan of ONE active project (rotating, \
                       least-recently-scanned first) on their API credits, defaulting to a \
                       small fast model (Haiku) on the key they already stored, once a day. \
                       Each scan files a security report with a fix plan as a note on that \
                       project — they can ask you to read it and dispatch a fix goal. The \
                       cadence has a 'Sweep every' picker in Settings; the model can be \
                       changed for them via the strix_llm entry in ~/.permagent/config.yaml. \
                       Never imply it is free.",
                open_surface: None,
                confirm: None,
            },
            crate::agents::self_knowledge::TeachingStep {
                title: "Arm the Guard",
                body: "Bring them to Settings → Models and have them flip 'Enable the Guard' \
                       themselves — a scanner that runs exploit tooling is switched on by the \
                       user, never by you. The first sweep starts within about 15 minutes; \
                       findings land on each project's Overview.",
                open_surface: Some(crate::agents::self_knowledge::SurfaceRef {
                    tab: "Settings",
                    section: Some("models"),
                }),
                confirm: None,
            },
        ],
    };

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn exit_two_is_a_completed_scan_with_findings_not_a_crash() {
        use std::os::unix::process::ExitStatusExt;
        // ExitStatus::from_raw takes a wait(2) status: exit code << 8.
        assert!(scanner_completed(std::process::ExitStatus::from_raw(0)));
        assert!(scanner_completed(std::process::ExitStatus::from_raw(
            2 << 8
        )));
        assert!(!scanner_completed(std::process::ExitStatus::from_raw(
            1 << 8
        )));
        assert!(!scanner_completed(std::process::ExitStatus::from_raw(
            3 << 8
        )));
    }

    use super::*;

    #[test]
    fn unknown_scan_modes_are_forbidden_not_assumed_safe() {
        assert_eq!(classify("source"), ScanPosture::Passive);
        assert_eq!(classify("SECRETS"), ScanPosture::Passive);
        assert_eq!(classify("dast"), ScanPosture::Active);
        assert_eq!(classify("rm -rf"), ScanPosture::Forbidden);
        assert_eq!(classify(""), ScanPosture::Forbidden);
    }

    #[test]
    fn scope_guard_refuses_urls_and_foreign_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("myapp");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let roots = vec![root.clone()];

        // In scope: the root itself and anything beneath it.
        assert!(check_scope(root.to_str().unwrap(), &roots).is_ok());
        assert!(check_scope(root.join("src").to_str().unwrap(), &roots).is_ok());

        // Refused: remote targets — the Guard scans the user's own code, not hosts.
        assert_eq!(
            check_scope("https://example.com", &roots),
            Err(ScopeRefusal::NotAPath)
        );
        // Refused: outside every root.
        assert_eq!(
            check_scope("/etc", &roots),
            Err(ScopeRefusal::OutsideProjectRoots)
        );
        // Refused: a sibling that merely shares a name prefix.
        let sibling = tmp.path().join("myapp-other");
        std::fs::create_dir_all(&sibling).unwrap();
        assert_eq!(
            check_scope(sibling.to_str().unwrap(), &roots),
            Err(ScopeRefusal::OutsideProjectRoots)
        );
        // Refused: traversal out of a root cannot escape via `..`.
        let escape = root.join("..").join("elsewhere");
        std::fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
        assert_eq!(
            check_scope(escape.to_str().unwrap(), &roots),
            Err(ScopeRefusal::OutsideProjectRoots)
        );
        // Refused: traversal that does NOT exist on disk. This is the case the
        // guard used to approve — `starts_with` is lexical, so an unresolvable
        // `<root>/../../..` still "started with" the root and came back as an
        // approved scan target.
        let phantom = root.join("..").join("..").join("nowhere-at-all");
        assert_eq!(
            check_scope(phantom.to_str().unwrap(), &roots),
            Err(ScopeRefusal::NotAPath)
        );
        // Refused: a plain path inside the root that is simply not there.
        assert_eq!(
            check_scope(root.join("no-such-dir").to_str().unwrap(), &roots),
            Err(ScopeRefusal::NotAPath)
        );
    }

    #[test]
    fn empty_model_input_is_a_scanner_failure_not_an_empty_project() {
        // 2026-08-31, live from m1's own `strix.log`: this error is the Agents
        // SDK giving up after a storm of `Rate limit reached ... tokens per min
        // (TPM): Limit 200000` rewinds — the tree was full of source. Calling
        // it a skip is what hid twenty days of zero completed scans.
        let rate_limited =
            "scanner exited exit status: 1: RuntimeError: Prepared model input is empty";
        assert!(
            !is_empty_input_skip(rate_limited),
            "an empty model input is an upstream API failure, never an empty project"
        );
        assert!(is_empty_input_skip("no scannable files"));
        assert!(!is_empty_input_skip(
            "scanner exited exit status: 2: Authentication Error, Model not found"
        ));

        let status = std::os::unix::process::ExitStatusExt::from_raw(1 << 8);
        let classified = classify_scanner_failure(status, EMPTY_MODEL_INPUT_MARKER);
        assert!(
            classified.contains("rate-limit"),
            "the message must name the real cause, not blame the project: {classified}"
        );
        assert!(
            !is_empty_input_skip(&classified),
            "the classified message must not round-trip back into the skip arm"
        );
        assert_eq!(
            classify_scanner_failure(status, "Authentication Error, Model not found"),
            format!("scanner exited {status}: Authentication Error, Model not found")
        );
    }

    #[test]
    fn empty_tree_and_excluded_only_trees_are_not_scannable() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            !has_scannable_files(tmp.path()),
            "empty directory must skip"
        );

        std::fs::create_dir_all(tmp.path().join("node_modules")).unwrap();
        std::fs::write(tmp.path().join("node_modules").join("pkg.js"), "x").unwrap();
        std::fs::create_dir_all(tmp.path().join("target")).unwrap();
        std::fs::write(tmp.path().join("target").join("app"), "x").unwrap();
        assert!(
            !has_scannable_files(tmp.path()),
            "rsync-excluded files must not count as scannable"
        );

        std::fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
        assert!(
            has_scannable_files(tmp.path()),
            "a real source file must be scannable"
        );
    }

    #[test]
    fn secret_names_are_matched_and_ordinary_source_is_not() {
        for name in [
            ".env",
            ".env.local",
            ".env.production",
            ".envrc",
            "server.pem",
            "tls.key",
            "cert.p12",
            "cert.pfx",
            "release.keystore",
            "upload.jks",
            "id_rsa",
            "id_rsa.pub",
            "id_ed25519",
            "id_ecdsa_sk",
            ".netrc",
            ".npmrc",
            ".pypirc",
            ".aws",
            ".ssh",
            ".gnupg",
            ".kube",
            ".docker",
            "secrets",
            "secrets.yaml",
            "credentials",
            "credentials.json",
            "prod.tfvars",
            "terraform.tfstate",
            "terraform.tfstate.backup",
            ".permagent",
        ] {
            assert!(is_secret_name(name), "{name} must be secret-bearing");
        }
        for name in [
            "main.rs",
            "env.rs",
            ".environment.md",
            "Cargo.toml",
            "package.json",
            "keys.rs",
            "secret_handler.py",
            "docker-compose.yml",
            "Dockerfile",
            "README.md",
        ] {
            assert!(!is_secret_name(name), "{name} must stay scannable");
        }
    }

    #[test]
    fn secret_rules_are_literal_basenames_so_depth_cannot_defeat_them() {
        for rule in SECRET_NAMES {
            let literal = match *rule {
                SecretName::Exact(s)
                | SecretName::Prefix(s)
                | SecretName::Suffix(s)
                | SecretName::Contains(s) => s,
            };
            assert!(!literal.is_empty());
            assert!(
                !literal
                    .chars()
                    .any(|c| matches!(c, '/' | '*' | '?' | '[' | '\\')),
                "{literal:?} must be a literal basename: a `/` changes how rsync anchors it"
            );
            let pattern = rule.rsync_pattern();
            assert!(!pattern.contains('/'), "{pattern} must match at any depth");
        }
        assert_eq!(SecretName::Exact(".env").rsync_pattern(), ".env");
        assert_eq!(SecretName::Prefix(".env.").rsync_pattern(), ".env.*");
        assert_eq!(SecretName::Suffix(".pem").rsync_pattern(), "*.pem");
        assert_eq!(
            SecretName::Contains(".tfstate").rsync_pattern(),
            "*.tfstate*"
        );

        // A tree whose only files are secrets, however deeply nested, has
        // nothing the scanner may see.
        let tmp = tempfile::tempdir().unwrap();
        let deep = tmp.path().join("a").join("b").join("c");
        std::fs::create_dir_all(deep.join(".ssh")).unwrap();
        std::fs::write(deep.join(".env"), "x").unwrap();
        std::fs::write(deep.join(".env.production"), "x").unwrap();
        std::fs::write(deep.join(".ssh").join("config"), "x").unwrap();
        let other = tmp.path().join("x");
        std::fs::create_dir_all(other.join(".docker")).unwrap();
        std::fs::write(other.join(".docker").join("config.json"), "x").unwrap();
        std::fs::write(other.join("prod.tfstate.backup"), "x").unwrap();
        assert!(
            !has_scannable_files(tmp.path()),
            "secret-only trees must not count as scannable"
        );
        std::fs::write(deep.join("main.rs"), "fn main() {}").unwrap();
        assert!(has_scannable_files(tmp.path()));
    }

    #[test]
    fn rsync_filter_args_exclude_secrets_first_and_never_include() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("proj");
        std::fs::create_dir_all(&target).unwrap();
        let elsewhere = tmp.path().join("state");
        std::fs::create_dir_all(&elsewhere).unwrap();

        let args = rsync_filter_args(&target, &elsewhere);
        assert_eq!(args.len(), SECRET_NAMES.len() + SCAN_EXCLUDES.len());
        for (arg, rule) in args.iter().zip(SECRET_NAMES) {
            assert_eq!(arg, &format!("--exclude={}", rule.rsync_pattern()));
        }
        for arg in &args {
            assert!(arg.starts_with("--exclude="), "only excludes, got {arg}");
        }
        for expected in [
            "--exclude=.env",
            "--exclude=.env.*",
            "--exclude=*.pem",
            "--exclude=id_rsa*",
            "--exclude=.ssh",
            "--exclude=*.tfstate*",
            "--exclude=.permagent",
            "--exclude=.git",
        ] {
            assert!(args.iter().any(|a| a == expected), "missing {expected}");
        }
    }

    #[test]
    fn a_state_root_inside_the_target_gets_an_anchored_exclude() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("proj");
        let state = target.join("sub").join("custom-state");
        std::fs::create_dir_all(&state).unwrap();

        let args = rsync_filter_args(&target, &state);
        assert!(
            args.iter().any(|a| a == "--exclude=/sub/custom-state"),
            "state root inside the transfer must be excluded at its own path: {args:?}"
        );
        assert!(secret_target_refusal(&target, &state).is_none());

        let odd = target.join("we*ird");
        std::fs::create_dir_all(&odd).unwrap();
        let odd_args = rsync_filter_args(&target, &odd);
        assert!(!odd_args.iter().any(|a| a.contains("we*ird")));
        assert!(
            secret_target_refusal(&target, &odd).is_some(),
            "a state root no literal rule can exclude must refuse the target"
        );
    }

    #[test]
    fn secret_targets_and_the_state_root_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let proj = tmp.path().join("proj");
        for dir in [
            state.join("inner"),
            proj.join(".ssh"),
            proj.join("secrets"),
            proj.join("config").join(".aws").join("nested"),
            proj.join("src"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }

        for refused in [
            proj.join(".ssh"),
            proj.join("secrets"),
            proj.join("config").join(".aws").join("nested"),
            state.clone(),
            state.join("inner"),
        ] {
            let reason = secret_target_refusal(&refused, &state)
                .unwrap_or_else(|| panic!("{} must be refused", refused.display()));
            assert!(
                !is_empty_input_skip(&reason),
                "a refusal is a failure, never the empty-tree skip: {reason}"
            );
        }
        assert!(secret_target_refusal(&proj, &state).is_none());
        assert!(secret_target_refusal(&proj.join("src"), &state).is_none());
    }
}
