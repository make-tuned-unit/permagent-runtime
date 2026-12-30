//! Per-goal check-result caching (Round E, coding-harness excellence loop,
//! lane E2a).
//!
//! G7's review of the Z2/Z-fix credit path flagged this directly (HARNESS_LOOP_LOG.md,
//! "LOW — repeated hold/park rechecks re-run the credit-path build/test
//! command"): every `maybe_hold_review` recheck re-executes the project's
//! build/test command via `evaluate_completion_check_locally`'s
//! `command_exit_zero` arm, even when nothing in the worktree changed since
//! the last recheck. F9's forensics on fx07 independently confirmed the same
//! pathology one layer up (inside a worker's own `verify` tool calls — 3
//! effectively-identical `cargo test` invocations back to back).
//!
//! The completion check and trivial-review decision share a process-local
//! cache keyed by goal, command and worktree fingerprint. The fingerprint
//! covers the invocation directory, Git base, index and working tree, plus
//! non-ignored untracked files. Store only when the pre- and post-check
//! snapshots agree. Commands depending on other inputs must not rely on this cache.
//!
//! `git stash create` snapshots tracked edits without pushing a stash or
//! staging changes. Its commit ID includes timestamps and identity, so only
//! the base commit and two *tree* IDs belong in the key. Untracked files are
//! hashed separately. If a snapshot is incomplete, run the check again.

use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use sha2::{Digest, Sha256};

use crate::agents::platform_extensions::goal_engine::NO_PROJECT_HOOKS;

/// The structured result of one check-command execution. Deliberately just
/// `passed` today: every call site this module serves today
/// (`evaluate_completion_check_locally`'s `command_exit_zero` arm,
/// `ReviewerMandate`'s trivial-skip computation) already collapses its own
/// check to a bool/Option before this cache would see it — there is nothing
/// richer to cache yet. Extend this struct, not the cache key shape, if a
/// future caller needs to keep stdout/stderr alongside the verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedCheckResult {
    pub passed: bool,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct CacheKey {
    goal_id: String,
    command: String,
    tree_hash: String,
}

type Cache = Mutex<HashMap<CacheKey, CachedCheckResult>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Serialize only identical requests. Acquire the gate *before* running Git:
/// racing `stash create` calls can contend on the index and disable reuse.
/// A dropped future releases the async lock without publishing a verdict.
#[derive(Default)]
struct InFlight {
    arrivals: AtomicUsize,
    // A cache lookup may cover a batch of queued requests. Executing a
    // command clears this state, even if the command returns successfully.
    lookup: tokio::sync::Mutex<Option<(usize, String)>>,
}

fn in_flight(goal_id: &str, command: &str, working_dir: &Path) -> Arc<InFlight> {
    type Flights = Mutex<HashMap<(String, String, PathBuf), Weak<InFlight>>>;
    static FLIGHTS: OnceLock<Flights> = OnceLock::new();
    let mut flights = FLIGHTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    flights.retain(|_, flight| flight.strong_count() != 0);
    let key = (
        goal_id.to_owned(),
        command.to_owned(),
        working_dir.to_owned(),
    );
    if let Some(flight) = flights.get(&key).and_then(Weak::upgrade) {
        return flight;
    }
    let flight = Arc::new(InFlight::default());
    flights.insert(key, Arc::downgrade(&flight));
    flight
}

/// I1 (harness loop, 2026-09-10): per-goal count of [`get_or_run`] cache
/// HITS this process has recorded — what the CLI's `harness_overhead` line
/// reports as `cache_hits=` (`turn_timing::AttemptContext::cache_hits`, E2c).
/// Kept separate from `cache()` itself so [`hit_count`] never has to guess a
/// count from the cache's own current CONTENTS (which only ever holds the
/// latest result per key, not a running tally of how many times it was
/// reused).
type HitCounts = Mutex<HashMap<String, usize>>;

fn hit_counts() -> &'static HitCounts {
    static COUNTS: OnceLock<HitCounts> = OnceLock::new();
    COUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// How many [`get_or_run`] cache hits `goal_id` has recorded so far this
/// process. `0` for a goal that has never hit the cache — including one
/// that never called `get_or_run` at all — never fabricated, matching this
/// module's own "never claim a hit it cannot prove" discipline.
pub fn hit_count(goal_id: &str) -> usize {
    hit_counts()
        .lock()
        .ok()
        .and_then(|g| g.get(goal_id).copied())
        .unwrap_or(0)
}

/// The output of one Git command, or `None` when it did not succeed.
pub(crate) async fn run_git(working_dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(working_dir)
        .args(args)
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

async fn tracked_identity(working_dir: &Path, stash: &[u8]) -> Option<(usize, Vec<u8>)> {
    let id = std::str::from_utf8(stash).ok()?.trim_end();
    if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let output = if id.is_empty() {
        run_git(working_dir, &["rev-parse", "--show-cdup", "HEAD"]).await?
    } else {
        // A stash's first parent is the base commit. Its second parent records
        // the index, which can change without changing any working-tree bytes.
        run_git(
            working_dir,
            &[
                "rev-parse",
                "--show-cdup",
                &format!("{id}^1"),
                &format!("{id}^2^{{tree}}"),
                &format!("{id}^{{tree}}"),
            ],
        )
        .await?
    };
    // --show-cdup is empty at the root or one "../" per directory. Counting
    // levels avoids parsing a Git-quoted or non-UTF-8 worktree path.
    let mut lines = output.splitn(2, |&b| b == b'\n');
    let up = lines.next()?;
    if !up.chunks(3).all(|part| part == b"../") {
        return None;
    }
    Some((up.len() / 3, lines.next()?.to_vec()))
}

/// Refuse links anywhere below the workspace. Nonblocking opens also let us
/// reject a FIFO before reading rather than hanging the verification loop.
#[cfg(unix)]
pub(crate) fn open_untracked(root: &Path, name: &[u8]) -> Option<std::fs::File> {
    use rustix::fs::{openat, Mode, OFlags, CWD};
    use std::os::unix::ffi::OsStrExt;

    let path = Path::new(std::ffi::OsStr::from_bytes(name));
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW;
    let mut dir = openat(CWD, root, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    for part in path.parent()?.components() {
        let Component::Normal(part) = part else {
            return None;
        };
        dir = openat(&dir, part, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    }
    let fd = openat(&dir, path.file_name()?, flags, Mode::empty()).ok()?;
    Some(fd.into())
}

#[cfg(not(unix))]
pub(crate) fn open_untracked(root: &Path, name: &[u8]) -> Option<std::fs::File> {
    let mut path = root.to_path_buf();
    for part in Path::new(std::str::from_utf8(name).ok()?).components() {
        let Component::Normal(part) = part else {
            return None;
        };
        path.push(part);
        let meta = path.symlink_metadata().ok()?;
        if meta.is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                // FILE_ATTRIBUTE_REPARSE_POINT
                return None;
            }
        }
    }
    std::fs::File::open(path).ok()
}

fn hash_snapshot(
    working_dir: &Path,
    depth: usize,
    tracked: &[u8],
    untracked: &[u8],
) -> Option<String> {
    let mut hasher = Sha256::new();
    // Two packages in one clean repository have the same Git snapshot, but
    // the same command in those directories can exercise different code.
    let cwd = working_dir.canonicalize().ok()?;
    let root = cwd.ancestors().nth(depth)?;
    let cwd_bytes = cwd.as_os_str().as_encoded_bytes();
    hasher.update((cwd_bytes.len() as u64).to_be_bytes());
    hasher.update(cwd_bytes);
    hasher.update((depth as u64).to_be_bytes());
    hasher.update((tracked.len() as u64).to_be_bytes());
    hasher.update(tracked);
    // Length-prefix every variable field. A binary file can itself contain
    // the NUL-separated path and content of another file.
    let mut paths = untracked.split(|&b| b == 0).collect::<Vec<_>>();
    if !paths.pop()?.is_empty() {
        return None; // truncated -z output
    }
    paths.sort_unstable();
    let mut buf = [0u8; 32 * 1024];
    for path in paths {
        let mut file = open_untracked(root, path)?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        hasher.update((path.len() as u64).to_be_bytes());
        hasher.update(path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hasher.update(meta.permissions().mode().to_be_bytes());
        }
        hasher.update(meta.len().to_be_bytes());
        let mut remaining = meta.len();
        while remaining > 0 {
            let len = remaining.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..len]).ok()?;
            hasher.update(&buf[..len]);
            remaining -= len as u64;
        }
        if file.read(&mut buf[..1]).ok()? != 0 {
            return None;
        }
    }
    Some(hex::encode(hasher.finalize()))
}

/// A failed Git command, missing file or unsupported path disables reuse for
/// this call. The caller must run the check instead of caching a partial key.
pub async fn content_fingerprint(working_dir: &Path) -> Option<String> {
    let [flag, no_hooks] = NO_PROJECT_HOOKS;
    let stash = run_git(working_dir, &[flag, no_hooks, "stash", "create"]).await?;
    // Keep untracked names relative to the worktree root. From a nested
    // package, Git otherwise emits "../" paths that must never be opened.
    let (tracked, untracked) = tokio::join!(
        tracked_identity(working_dir, &stash),
        run_git(
            working_dir,
            &[
                "ls-files",
                "--full-name",
                "-z",
                "--others",
                "--exclude-standard",
                "--",
                ":/"
            ],
        )
    );
    let (depth, tracked) = tracked?;
    let untracked = untracked?;
    let cwd = working_dir.to_owned();
    tokio::task::spawn_blocking(move || hash_snapshot(&cwd, depth, &tracked, &untracked))
        .await
        .ok()?
}

/// Look up a cached result for (`goal_id`, `command`, `tree_hash`). Callers
/// normally want [`get_or_run`] instead; this is exposed directly for tests
/// and for a caller that already has the fingerprint from a prior call this
/// turn and wants to avoid recomputing it.
pub fn lookup(goal_id: &str, command: &str, tree_hash: &str) -> Option<CachedCheckResult> {
    let key = CacheKey {
        goal_id: goal_id.to_string(),
        command: command.to_string(),
        tree_hash: tree_hash.to_string(),
    };
    cache().lock().ok()?.get(&key).cloned()
}

fn cached_verdict(goal_id: &str, command: &str, hash: &str) -> Option<CachedCheckResult> {
    let cached = lookup(goal_id, command, hash)?;
    if let Ok(mut counts) = hit_counts().lock() {
        *counts.entry(goal_id.to_string()).or_insert(0) += 1;
    }
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %goal_id,
        "check cache hit: {command} ({hash})"
    );
    Some(cached)
}

/// Store a fresh result for (`goal_id`, `command`, `tree_hash`). Overwrites
/// any prior entry for the same key — a real collision should never happen
/// (the key already includes the content fingerprint), but if the same
/// content somehow produced a different verdict on a re-run (a flaky check),
/// the newest run wins rather than panicking or silently keeping the stale
/// one.
pub fn store(goal_id: &str, command: &str, tree_hash: &str, result: CachedCheckResult) {
    let key = CacheKey {
        goal_id: goal_id.to_string(),
        command: command.to_string(),
        tree_hash: tree_hash.to_string(),
    };
    if let Ok(mut guard) = cache().lock() {
        guard.insert(key, result);
    }
}

/// Drop every cached entry for `goal_id`. Not required for correctness (the
/// tree-hash key already invalidates on any edit, and a goal's own id is
/// never reused) — provided so a caller that wants to bound memory once a
/// goal reaches a terminal state can do so, and so tests can isolate
/// themselves from the shared process-global cache.
pub fn clear_goal(goal_id: &str) {
    if let Ok(mut guard) = cache().lock() {
        guard.retain(|k, _| k.goal_id != goal_id);
    }
    if let Ok(mut counts) = hit_counts().lock() {
        counts.remove(goal_id);
    }
}

/// Run `check` (the actual check-command execution) unless an identical
/// check already ran, unedited, for this goal — reuse that structured result
/// instead of re-running. `command` should be the EXACT invocation text (the
/// same string a receipt/log line would show), never a normalized or
/// best-effort approximation, so two textually different but semantically
/// equivalent commands are never conflated into one cache entry.
///
/// Returns `(result, was_cache_hit)`. On a hit, logs the receipt line E2a's
/// brief asks for: `check cache hit: <cmd> (<hash>)`.
///
/// When `working_dir`'s content cannot be fingerprinted (see
/// [`content_fingerprint`]), caching is disabled for this call: `check`
/// always runs, and its result is never stored, since there would be no
/// reliable key to invalidate it under later. This is fail-open on the side
/// of RUNNING the check, never on the side of trusting a result the module
/// cannot prove is still valid.
pub async fn get_or_run<F, Fut>(
    goal_id: &str,
    command: &str,
    working_dir: &Path,
    check: F,
) -> (CachedCheckResult, bool)
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = CachedCheckResult>,
{
    let flight = in_flight(goal_id, command, working_dir);
    let ticket = flight.arrivals.fetch_add(1, Ordering::Relaxed);
    let mut snapshot = flight.lookup.lock().await;
    // The first waiter after an execution takes a fresh fingerprint. Only
    // callers queued before that lookup began can share its result.
    if let Some(cached) = snapshot
        .as_ref()
        .filter(|(limit, _)| ticket < *limit)
        .and_then(|(_, hash)| cached_verdict(goal_id, command, hash))
    {
        return (cached, true);
    }
    *snapshot = None;
    let through = flight.arrivals.load(Ordering::Relaxed);
    let Some(hash) = content_fingerprint(working_dir).await else {
        drop(snapshot);
        return (check().await, false);
    };
    if let Some(cached) = cached_verdict(goal_id, command, &hash) {
        *snapshot = Some((through, hash));
        return (cached, true);
    }
    let result = check().await;
    // A formatter, generator or parallel worker can change inputs during a
    // check. Do not attach its verdict to either snapshot.
    if content_fingerprint(working_dir).await.as_ref() == Some(&hash) {
        store(goal_id, command, &hash, result.clone());
    }
    (result, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    fn scratch_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success());
        };
        git(&["-c", "init.defaultBranch=main", "init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        std::fs::write(dir.path().join("lib.rs"), "fn main() {}\n").unwrap();
        git(&["add", "lib.rs"]);
        git(&["commit", "--no-gpg-sign", "-qm", "init"]);
        dir
    }

    fn counting_check(
        counter: &Arc<AtomicUsize>,
        passed: bool,
    ) -> impl FnOnce() -> std::future::Ready<CachedCheckResult> {
        let counter = counter.clone();
        move || {
            counter.fetch_add(1, Ordering::SeqCst);
            std::future::ready(CachedCheckResult { passed })
        }
    }

    // ── content_fingerprint itself ──────────────────────────────────────

    #[tokio::test]
    async fn fingerprint_is_stable_across_repeated_calls_with_no_edit() {
        let repo = scratch_git_repo();
        let a = content_fingerprint(repo.path()).await.unwrap();
        let b = content_fingerprint(repo.path()).await.unwrap();
        assert_eq!(a, b, "no edit happened — the fingerprint must not move");
    }

    #[tokio::test]
    async fn dirty_fingerprint_ignores_stash_dates_but_distinguishes_the_index() {
        let repo = scratch_git_repo();
        let root = repo.path();
        std::fs::write(root.join("lib.rs"), "fn main() { println!(\"hello\"); }\n").unwrap();

        // Force two timestamp-distinct snapshots without sleeping or changing
        // the process environment shared with other tests.
        let snapshot = |date: &str| {
            let out = std::process::Command::new("git")
                .current_dir(root)
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date)
                .args(["stash", "create"])
                .output()
                .unwrap();
            assert!(out.status.success());
            out.stdout
        };
        let first = snapshot("2026-01-01T00:00:00Z");
        let second = snapshot("2026-01-02T00:00:00Z");
        assert_ne!(first, second);
        let (depth, tracked) = tracked_identity(root, &first).await.unwrap();
        assert_eq!(
            (depth, tracked.clone()),
            tracked_identity(root, &second).await.unwrap()
        );
        let dirty = content_fingerprint(root).await.unwrap();
        assert_eq!(
            Some(dirty.clone()),
            hash_snapshot(root, depth, &tracked, b"")
        );

        run_git(root, &["add", "lib.rs"]).await.unwrap();
        let staged = content_fingerprint(root).await.unwrap();
        assert_ne!(dirty, staged);
        std::fs::write(root.join("lib.rs"), "fn main() {}\n").unwrap();
        assert_ne!(staged, content_fingerprint(root).await.unwrap());
    }

    #[tokio::test]
    async fn untracked_binary_content_cannot_impersonate_a_second_file() {
        let repo = scratch_git_repo();
        let root = repo.path();
        std::fs::write(root.join("a"), b"one\0b\0two").unwrap();
        let single = content_fingerprint(root).await.unwrap();
        std::fs::write(root.join("a"), b"one").unwrap();
        std::fs::write(root.join("b"), b"two").unwrap();
        assert_ne!(single, content_fingerprint(root).await.unwrap());
        assert!(hash_snapshot(root, 0, b"HEAD", b"missing\0").is_none());
        assert!(hash_snapshot(root, 0, b"HEAD", b"truncated").is_none());
        assert!(hash_snapshot(root, 0, b"HEAD", b"../outside\0").is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn untracked_names_preserve_whitespace_and_git_quoted_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let repo = scratch_git_repo();
        let root = repo.path();
        let names: &[&[u8]] = &[
            b" leading ",
            b"line\nbreak",
            // APFS refuses invalid UTF-8 at file creation.
            #[cfg(target_os = "linux")]
            b"raw-\xff",
        ];
        for name in names {
            let path = root.join(std::ffi::OsStr::from_bytes(name));
            std::fs::write(&path, b"one").unwrap();
            let first = content_fingerprint(root).await.unwrap();
            std::fs::write(path, b"two").unwrap();
            assert_ne!(first, content_fingerprint(root).await.unwrap());
        }
        // Never alias a path that cannot be opened to a lossy replacement.
        assert!(hash_snapshot(root, 0, b"HEAD", b"missing-\xff\0").is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn untracked_symlinks_force_a_real_check_without_following_targets() {
        use std::os::unix::fs::symlink;
        let repo = scratch_git_repo();
        let root = repo.path();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("file"), b"data").unwrap();
        symlink(outside.path(), root.join("linked")).unwrap();
        assert!(hash_snapshot(root, 0, b"HEAD", b"linked/file\0").is_none());
        assert!(content_fingerprint(root).await.is_none());
        std::fs::remove_file(root.join("linked")).unwrap();
        symlink(outside.path().join("file"), root.join("linked")).unwrap();
        let counter = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let (_, hit) = get_or_run(
                "goal-untracked-link",
                "check",
                root,
                counting_check(&counter, true),
            )
            .await;
            assert!(!hit);
        }
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn fingerprint_changes_when_a_tracked_file_is_edited() {
        let repo = scratch_git_repo();
        let before = content_fingerprint(repo.path()).await.unwrap();
        std::fs::write(repo.path().join("lib.rs"), "fn main() { /* edited */ }\n").unwrap();
        let after = content_fingerprint(repo.path()).await.unwrap();
        assert_ne!(before, after);
    }

    #[tokio::test]
    async fn fingerprint_changes_when_an_untracked_file_is_added() {
        let repo = scratch_git_repo();
        let before = content_fingerprint(repo.path()).await.unwrap();
        std::fs::write(repo.path().join("scratch.txt"), "new untracked content\n").unwrap();
        let after = content_fingerprint(repo.path()).await.unwrap();
        assert_ne!(before, after);
    }

    #[tokio::test]
    async fn fingerprint_ignores_gitignored_untracked_files() {
        let repo = scratch_git_repo();
        std::fs::write(repo.path().join(".gitignore"), "ignored.txt\n").unwrap();
        std::process::Command::new("git")
            .args(["add", ".gitignore"])
            .current_dir(repo.path())
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "--no-gpg-sign", "-qm", "add gitignore"])
            .current_dir(repo.path())
            .status()
            .unwrap();
        let before = content_fingerprint(repo.path()).await.unwrap();
        std::fs::write(
            repo.path().join("ignored.txt"),
            "must not affect the hash\n",
        )
        .unwrap();
        let after = content_fingerprint(repo.path()).await.unwrap();
        assert_eq!(
            before, after,
            "a gitignored untracked file must never move the fingerprint"
        );
    }

    #[tokio::test]
    async fn fingerprint_of_a_non_repo_directory_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(content_fingerprint(dir.path()).await.is_none());
    }

    #[tokio::test]
    async fn fingerprint_does_not_mutate_the_working_tree_or_index() {
        let repo = scratch_git_repo();
        std::fs::write(repo.path().join("lib.rs"), "fn main() { /* dirty */ }\n").unwrap();
        let status_before = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(repo.path())
            .output()
            .unwrap();
        let _ = content_fingerprint(repo.path()).await.unwrap();
        let status_after = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert_eq!(
            status_before.stdout, status_after.stdout,
            "computing a fingerprint must never change git status (no stash push, no add)"
        );
        // The stash ref itself must stay empty — `stash create` must never
        // have been followed by a `stash store`.
        let stash_list = std::process::Command::new("git")
            .args(["stash", "list"])
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(
            stash_list.stdout.is_empty(),
            "no stash entry may be created"
        );
    }

    // ── get_or_run: the brief's three pinning tests ─────────────────────

    #[tokio::test]
    async fn nested_package_tracks_untracked_inputs_across_the_whole_repository() {
        let repo = scratch_git_repo();
        let root = repo.path();
        let package = root.join("src/nested");
        std::fs::create_dir_all(&package).unwrap();
        let shared = root.join("fixture");
        let local = package.join("fixture");
        std::fs::write(&shared, "one").unwrap();
        std::fs::write(&local, "two").unwrap();
        let goal = "nested-package-inputs";
        let calls = Arc::new(AtomicUsize::new(0));
        let check = || get_or_run(goal, "test", &package, counting_check(&calls, true));
        assert!(!check().await.1);
        assert!(check().await.1);
        std::fs::write(&shared, "new").unwrap();
        assert!(!check().await.1);
        std::fs::write(root.join("lib.rs"), "tracked change").unwrap();
        assert!(!check().await.1);
        assert!(check().await.1);
        std::fs::write(&local, "new").unwrap();
        assert!(!check().await.1);
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        clear_goal(goal);
    }

    #[tokio::test]
    async fn concurrent_checks_share_one_execution_but_later_edits_are_observed() {
        let repo = scratch_git_repo();
        let goal = "concurrent-cache";
        // Keep the gate alive to simulate another caller still returning.
        let _flight = in_flight(goal, "test", repo.path());
        let calls = Arc::new(AtomicUsize::new(0));
        let check = || get_or_run(goal, "test", repo.path(), counting_check(&calls, false));
        let (a, b, c, d) = tokio::join!(check(), check(), check(), check());
        assert!([a, b, c, d].iter().all(|(result, _)| !result.passed));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(hit_count(goal), 3);
        std::fs::write(repo.path().join("lib.rs"), "new content").unwrap();
        assert!(!check().await.1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        clear_goal(goal);
    }

    /// Pause a real cache miss between its two snapshots, without a timer.
    async fn paused_check(
        goal: &'static str,
        dir: &Path,
    ) -> (
        tokio::task::JoinHandle<(CachedCheckResult, bool)>,
        oneshot::Sender<()>,
    ) {
        let (started, ready) = oneshot::channel();
        let (release, wait) = oneshot::channel();
        let path = dir.to_owned();
        let task = tokio::spawn(async move {
            get_or_run(goal, "test", &path, || async {
                started.send(()).unwrap();
                wait.await.unwrap();
                CachedCheckResult { passed: true }
            })
            .await
        });
        ready.await.unwrap();
        (task, release)
    }

    #[tokio::test]
    async fn a_waiter_rechecks_edits_during_or_just_after_the_first_execution() {
        for edit_during in [true, false] {
            let repo = scratch_git_repo();
            let goal = "concurrent-edit";
            let (leader, release) = paused_check(goal, repo.path()).await;
            let calls = Arc::new(AtomicUsize::new(0));
            let mut waiter = Box::pin(get_or_run(
                goal,
                "test",
                repo.path(),
                counting_check(&calls, false),
            ));
            // Poll once so the waiter joins before the edit.
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(waiter.as_mut().poll(&mut cx).is_pending());
            let edit = || std::fs::write(repo.path().join("lib.rs"), "edit").unwrap();
            if edit_during {
                edit();
            }
            release.send(()).unwrap();
            assert_eq!(
                leader.await.unwrap(),
                (CachedCheckResult { passed: true }, false)
            );
            if !edit_during {
                edit();
            }
            let verdict = timeout(Duration::from_secs(10), waiter).await.unwrap();
            assert_eq!(verdict, (CachedCheckResult { passed: false }, false));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            clear_goal(goal);
        }
    }

    #[tokio::test]
    async fn cancelling_a_check_unblocks_waiters_and_other_commands_run_independently() {
        let repo = scratch_git_repo();
        let goal = "concurrent-cancel";
        let (leader, _release) = paused_check(goal, repo.path()).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let check = |cmd| get_or_run(goal, cmd, repo.path(), counting_check(&calls, false));
        let mut waiter = Box::pin(check("test"));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(waiter.as_mut().poll(&mut cx).is_pending());
        let independent = timeout(Duration::from_secs(10), check("lint"))
            .await
            .unwrap();
        assert!(!independent.1);
        leader.abort();
        assert!(leader.await.unwrap_err().is_cancelled());
        let verdict = timeout(Duration::from_secs(10), waiter).await.unwrap();
        assert_eq!(verdict, (CachedCheckResult { passed: false }, false));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        clear_goal(goal);
    }

    #[tokio::test]
    async fn same_command_in_sibling_packages_cannot_share_a_verdict() {
        let repo = scratch_git_repo();
        let packages = [repo.path().join("one"), repo.path().join("two")];
        let goal = "cache-sibling-packages";
        let counter = Arc::new(AtomicUsize::new(0));
        for package in &packages {
            std::fs::create_dir(package).unwrap();
        }
        for (index, pass) in [true, false].into_iter().enumerate() {
            let dir = &packages[index];
            for hit in [false, true] {
                let (result, cached) =
                    get_or_run(goal, "test", dir, counting_check(&counter, pass)).await;
                assert_eq!((result.passed, cached), (pass, hit));
            }
        }
        assert_eq!(counter.load(Ordering::SeqCst), 2);
        clear_goal(goal);
    }

    #[tokio::test]
    async fn a_check_that_edits_inputs_cannot_seed_the_cache() {
        let repo = scratch_git_repo();
        let root = repo.path();
        let original = std::fs::read(root.join("lib.rs")).unwrap();
        let goal = "cache-changing-inputs";
        let before = content_fingerprint(root).await.unwrap();
        let (result, cached) = get_or_run(goal, "test", root, || async {
            std::fs::write(root.join("lib.rs"), "fn changed() {}").unwrap();
            CachedCheckResult { passed: true }
        })
        .await;
        assert!(result.passed && !cached);
        let after = content_fingerprint(root).await.unwrap();
        assert_ne!(before, after);
        assert!(lookup(goal, "test", &before).is_none());
        assert!(lookup(goal, "test", &after).is_none());
        std::fs::write(root.join("lib.rs"), original).unwrap();
        let counter = Arc::new(AtomicUsize::new(0));
        let (result, cached) =
            get_or_run(goal, "test", root, counting_check(&counter, false)).await;
        assert!(!result.passed && !cached);
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        clear_goal(goal);
    }

    /// Same command twice with no edit in between → one execution, and the
    /// second call reports a cache hit.
    #[tokio::test]
    async fn same_command_twice_with_no_edit_runs_once() {
        let repo = scratch_git_repo();
        let goal_id = "goal-same-cmd-no-edit";
        clear_goal(goal_id);
        let counter = Arc::new(AtomicUsize::new(0));

        let (first, first_hit) = get_or_run(
            goal_id,
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;
        let (second, second_hit) = get_or_run(
            goal_id,
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;

        assert_eq!(
            counter.load(Ordering::SeqCst),
            1,
            "the check must run only once"
        );
        assert!(!first_hit, "the first call has nothing to hit yet");
        assert!(second_hit, "the second call must be served from the cache");
        assert_eq!(first, second);
        assert!(first.passed);
    }

    /// I1 pin (harness loop, 2026-09-10): [`hit_count`] tallies exactly the
    /// HITS a goal recorded (never the misses, never a different goal's
    /// hits), and [`clear_goal`] resets it back to zero.
    #[tokio::test]
    async fn hit_count_tallies_only_this_goals_hits() {
        let repo = scratch_git_repo();
        let goal_id = "goal-hit-count";
        let other_goal_id = "goal-hit-count-other";
        clear_goal(goal_id);
        clear_goal(other_goal_id);
        let counter = Arc::new(AtomicUsize::new(0));

        assert_eq!(hit_count(goal_id), 0, "a goal that never ran has 0 hits");

        let (_, first_hit) = get_or_run(
            goal_id,
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;
        assert!(!first_hit);
        assert_eq!(hit_count(goal_id), 0, "the first (miss) call is not a hit");

        for _ in 0..2 {
            let (_, hit) = get_or_run(
                goal_id,
                "cargo test",
                repo.path(),
                counting_check(&counter, true),
            )
            .await;
            assert!(hit);
        }
        assert_eq!(hit_count(goal_id), 2);
        assert_eq!(
            hit_count(other_goal_id),
            0,
            "a different goal's count must never be shared"
        );

        clear_goal(goal_id);
        assert_eq!(hit_count(goal_id), 0, "clear_goal resets the tally too");
    }

    /// An edit to the worktree between two identical calls → two executions
    /// (the fingerprint moved, so the second call cannot be a hit).
    #[tokio::test]
    async fn edit_between_calls_runs_twice() {
        let repo = scratch_git_repo();
        let goal_id = "goal-edit-between";
        clear_goal(goal_id);
        let counter = Arc::new(AtomicUsize::new(0));

        let (_, first_hit) = get_or_run(
            goal_id,
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;
        std::fs::write(repo.path().join("lib.rs"), "fn main() { /* changed */ }\n").unwrap();
        let (_, second_hit) = get_or_run(
            goal_id,
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;

        assert_eq!(
            counter.load(Ordering::SeqCst),
            2,
            "an edit between calls must force a second real execution"
        );
        assert!(!first_hit);
        assert!(!second_hit, "the edit must invalidate the cache entry");
    }

    /// The identical command against identical, unedited content, but a
    /// different goal — never shares a cache entry.
    #[tokio::test]
    async fn different_goal_never_shares_a_cache_entry() {
        let repo = scratch_git_repo();
        clear_goal("goal-a-distinct");
        clear_goal("goal-b-distinct");
        let counter = Arc::new(AtomicUsize::new(0));

        let (_, hit_a) = get_or_run(
            "goal-a-distinct",
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;
        let (_, hit_b) = get_or_run(
            "goal-b-distinct",
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;

        assert_eq!(
            counter.load(Ordering::SeqCst),
            2,
            "two different goals must never share a cache entry, even for the \
             same command over identical content"
        );
        assert!(!hit_a);
        assert!(!hit_b);
    }

    /// A failing result is cached exactly like a passing one for the SAME
    /// content (a deterministic re-run would report the same failure — this
    /// is not "caching a failure across an edit", which never happens
    /// because an edit always changes the key).
    #[tokio::test]
    async fn a_failing_result_is_also_served_from_cache_for_unedited_content() {
        let repo = scratch_git_repo();
        let goal_id = "goal-failing-result";
        clear_goal(goal_id);
        let counter = Arc::new(AtomicUsize::new(0));

        let (first, _) = get_or_run(
            goal_id,
            "cargo test",
            repo.path(),
            counting_check(&counter, false),
        )
        .await;
        let (second, second_hit) = get_or_run(
            goal_id,
            "cargo test",
            repo.path(),
            counting_check(&counter, true), // would flip the verdict if it ran
        )
        .await;

        assert_eq!(counter.load(Ordering::SeqCst), 1);
        assert!(second_hit);
        assert!(!first.passed);
        assert!(
            !second.passed,
            "the cached (failing) result must be reused verbatim"
        );
    }

    /// Two different commands against the same content and goal are two
    /// independent cache entries.
    #[tokio::test]
    async fn different_commands_are_independent_cache_entries() {
        let repo = scratch_git_repo();
        let goal_id = "goal-different-commands";
        clear_goal(goal_id);
        let counter = Arc::new(AtomicUsize::new(0));

        let (_, hit_a) = get_or_run(
            goal_id,
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;
        let (_, hit_b) = get_or_run(
            goal_id,
            "cargo clippy",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;

        assert_eq!(counter.load(Ordering::SeqCst), 2);
        assert!(!hit_a);
        assert!(!hit_b);
    }

    /// When the working tree cannot be fingerprinted (not a git repo),
    /// caching is disabled outright: the check always runs, never cached.
    #[tokio::test]
    async fn uncacheable_directory_always_runs_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let goal_id = "goal-uncacheable";
        clear_goal(goal_id);
        let counter = Arc::new(AtomicUsize::new(0));

        let (_, first_hit) = get_or_run(
            goal_id,
            "cargo test",
            dir.path(),
            counting_check(&counter, true),
        )
        .await;
        let (_, second_hit) = get_or_run(
            goal_id,
            "cargo test",
            dir.path(),
            counting_check(&counter, true),
        )
        .await;

        assert_eq!(counter.load(Ordering::SeqCst), 2);
        assert!(!first_hit);
        assert!(!second_hit);
    }

    /// `clear_goal` drops every entry for that goal and no other.
    #[tokio::test]
    async fn clear_goal_only_clears_the_named_goal() {
        let repo = scratch_git_repo();
        clear_goal("goal-clear-x");
        clear_goal("goal-clear-y");
        let counter = Arc::new(AtomicUsize::new(0));

        get_or_run(
            "goal-clear-x",
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;
        get_or_run(
            "goal-clear-y",
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;

        clear_goal("goal-clear-x");

        let (_, hit_x) = get_or_run(
            "goal-clear-x",
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;
        let (_, hit_y) = get_or_run(
            "goal-clear-y",
            "cargo test",
            repo.path(),
            counting_check(&counter, true),
        )
        .await;

        assert!(!hit_x, "goal-clear-x's entry must have been dropped");
        assert!(hit_y, "goal-clear-y's entry must have survived");
        assert_eq!(counter.load(Ordering::SeqCst), 3);
    }
}
