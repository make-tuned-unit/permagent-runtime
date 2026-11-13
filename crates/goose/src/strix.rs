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
            if SCAN_EXCLUDES.iter().any(|ex| *ex == name.as_ref()) {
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
                       POST /api/projects/{project_id}/guard/rescan; queued is not completed. \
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
}
