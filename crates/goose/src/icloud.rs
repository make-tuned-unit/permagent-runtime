//! iCloud "dataless" files: why reads fail with `Resource deadlock avoided`,
//! and how Permagent downloads on purpose.
//!
//! macOS keeps files that are stored only in iCloud as empty placeholders
//! (`SF_DATALESS` in `st_flags`). Reading one makes the system download it, but
//! only when the reading process's `IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES`
//! policy is ON. The system default is OFF, new processes inherit their
//! parent's policy (`setiopolicy_np(3)`), and a launchd job gets it ON only with
//! `MaterializeDatalessFiles` in its plist (`launchd.plist(5)`). With the policy
//! OFF the read fails with `EDEADLK` (11): "Resource deadlock avoided". Nothing
//! is locked; the file is just not on this Mac.
//!
//! ## Policy
//!
//! * Process policy ON ([`init_daemon_policy`]): every child the daemon starts
//!   (shell tool, coding agents, git, uv, Python) can download what it needs.
//! * Thread policy OFF on every runtime thread ([`thread_start_hook`]): the
//!   daemon's own code never stalls on a slow download, and a background
//!   indexer never pulls a whole project out of iCloud. A child spawned from
//!   such a thread still gets the process policy, not the thread's (checked
//!   with `getiopolicy_np` in a child for both `posix_spawn` and fork+exec).
//! * A new thread does NOT inherit its creator's thread policy (measured: it
//!   reads the process policy, ON), so long-lived threads and runtimes started
//!   outside `build_runtime` call [`thread_start_hook`] themselves.
//! * Where the daemon does want a file ([`read_with_download`],
//!   [`download_files`]), a dedicated thread turns its own policy ON, with a
//!   time limit.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// `SF_DATALESS` in `st_flags`: the file's data lives only in iCloud.
pub const SF_DATALESS: u32 = 0x4000_0000;

/// `EDEADLK` on macOS. (Linux numbers it 35 and uses 11 for `EAGAIN`, so the
/// deadlock check below is macOS only.)
pub const EDEADLK: i32 = 11;

/// How long one file download may take before we say "still downloading".
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// What the shell output has to contain for the note to be added.
pub const DEADLOCK_PHRASE: &str = "Resource deadlock avoided";

/// Text inside [`SHELL_NOTE`] that marks a result as already annotated.
const SHELL_NOTE_MARKER: &str = "stored only in iCloud and has not been downloaded";

/// The one short note added to a shell result that shows the deadlock text.
pub const SHELL_NOTE: &str = "[Note: on macOS \"Resource deadlock avoided\" usually means the \
file is stored only in iCloud and has not been downloaded. Nothing is locked. Do not delete or \
rebuild anything because of it; retry, or run `brctl download <path>`.]";

/// Whether `flags` (a file's `st_flags`) marks it as stored only in iCloud.
pub fn flags_are_dataless(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

/// Whether `err` is the "Resource deadlock avoided" read failure.
pub fn is_deadlock_error(err: &io::Error) -> bool {
    cfg!(target_os = "macos") && err.raw_os_error() == Some(EDEADLK)
}

/// The note to append to a shell result whose output contains the deadlock
/// text, or `None` when it is absent or the result already carries the note.
/// Pure: the caller appends it once and leaves the command's output and exit
/// status alone.
pub fn shell_note_for(output: &str) -> Option<&'static str> {
    if output.contains(SHELL_NOTE_MARKER) {
        return None;
    }
    output
        .to_ascii_lowercase()
        .contains(&DEADLOCK_PHRASE.to_ascii_lowercase())
        .then_some(SHELL_NOTE)
}

/// What a tool says when a file is still not readable after a download try.
/// Short on purpose: callers put it after "Failed to read <path>: ".
pub const STILL_DOWNLOADING_DETAIL: &str = "the file is stored only in iCloud and is still \
downloading. It is not locked or damaged; try again shortly";

/// The same message for callers that name the file themselves.
pub fn still_downloading_message(path: &Path) -> String {
    format!(
        "{} is stored only in iCloud and is still downloading. It is not locked or damaged; \
         try again shortly.",
        path.display()
    )
}

/// What the picker says when its checkout is not all downloaded in time.
pub fn checkout_downloading_message(ready: usize, total: usize) -> String {
    format!(
        "The scanner's files are still downloading from iCloud ({ready} of {total} ready). \
         Try again in a minute."
    )
}

/// Directory names never scanned for dataless files in a checkout (the
/// environments, history, logs and caches the scanner does not need).
pub const CHECKOUT_SKIP_DIRS: &[&str] = &[
    ".venv",
    "venv",
    ".git",
    "logs",
    "__pycache__",
    "node_modules",
    ".pytest_cache",
    ".mypy_cache",
];

/// Whether a directory with this name is skipped by [`find_dataless`].
pub fn skip_dir(name: &str, skip: &[&str]) -> bool {
    skip.contains(&name)
}

// ---------------------------------------------------------------------------
// Cloud-synced folder detection (moved from goal_engine).
// ---------------------------------------------------------------------------

/// Detect macOS iCloud Drive / CloudStorage paths where creating git worktrees
/// triggers FileProvider `ECANCELED` / `mmap canceled` errors and 100s+ stalls.
pub fn is_cloud_synced_path(path: &Path) -> bool {
    let check = |p: &Path| {
        let s = p.to_string_lossy();
        s.contains("/Library/Mobile Documents/")
            || s.contains("/Library/CloudStorage/")
            || s.contains("/Documents - ")
    };
    if check(path) {
        return true;
    }
    path.canonicalize().ok().is_some_and(|c| check(&c))
}

/// Pure: whether `path` is under `home/Documents` or `home/Desktop`, which iCloud
/// "Desktop & Documents" syncs even though the path has no iCloud marker.
pub fn is_in_desktop_or_documents(path: &Path, home: &Path) -> bool {
    path.starts_with(home.join("Documents")) || path.starts_with(home.join("Desktop"))
}

/// Whether files under `path` may be iCloud-only: a marked cloud folder, or
/// the user's Desktop or Documents.
pub fn may_be_cloud_only(path: &Path) -> bool {
    if is_cloud_synced_path(path) {
        return true;
    }
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    is_in_desktop_or_documents(path, &home)
        || path
            .canonicalize()
            .ok()
            .is_some_and(|c| is_in_desktop_or_documents(&c, &home))
}

// ---------------------------------------------------------------------------
// The policy itself (macOS only; no-ops elsewhere).
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod sys {
    use std::os::raw::c_int;

    extern "C" {
        // libSystem; see setiopolicy_np(3).
        pub fn setiopolicy_np(iotype: c_int, scope: c_int, policy: c_int) -> c_int;
        pub fn getiopolicy_np(iotype: c_int, scope: c_int) -> c_int;
    }

    pub const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: c_int = 3;
    pub const IOPOL_SCOPE_PROCESS: c_int = 0;
    pub const IOPOL_SCOPE_THREAD: c_int = 1;
    pub const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: c_int = 1;
    pub const IOPOL_MATERIALIZE_DATALESS_FILES_ON: c_int = 2;
}

/// Set the materialize policy for this thread. Returns whether the call
/// succeeded (always false off macOS).
pub fn set_thread_policy(on: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        let policy = if on {
            sys::IOPOL_MATERIALIZE_DATALESS_FILES_ON
        } else {
            sys::IOPOL_MATERIALIZE_DATALESS_FILES_OFF
        };
        // SAFETY: plain syscall wrapper with integer arguments and no pointers.
        unsafe {
            sys::setiopolicy_np(
                sys::IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                sys::IOPOL_SCOPE_THREAD,
                policy,
            ) == 0
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = on;
        false
    }
}

/// The materialize policy currently in force for the whole process: `Some(true)`
/// when ON, `Some(false)` when OFF, `None` when it cannot be read (always off
/// macOS).
pub fn process_policy() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: plain syscall wrapper with integer arguments and no pointers.
        let policy = unsafe {
            sys::getiopolicy_np(
                sys::IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                sys::IOPOL_SCOPE_PROCESS,
            )
        };
        match policy {
            sys::IOPOL_MATERIALIZE_DATALESS_FILES_ON => Some(true),
            sys::IOPOL_MATERIALIZE_DATALESS_FILES_OFF => Some(false),
            _ => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Set the materialize policy for the whole process; children inherit it.
pub fn set_process_policy(on: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        let policy = if on {
            sys::IOPOL_MATERIALIZE_DATALESS_FILES_ON
        } else {
            sys::IOPOL_MATERIALIZE_DATALESS_FILES_OFF
        };
        // SAFETY: plain syscall wrapper with integer arguments and no pointers.
        unsafe {
            sys::setiopolicy_np(
                sys::IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                sys::IOPOL_SCOPE_PROCESS,
                policy,
            ) == 0
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = on;
        false
    }
}

/// Set only by [`init_daemon_policy`]. The command line tool shares the runtime
/// builder but reads files in-process (`permagent run -i ~/Documents/x.md`,
/// hints, document readers), so it must keep downloading on its own threads.
static DAEMON_POLICY: AtomicBool = AtomicBool::new(false);

/// Runtime `on_thread_start` hook: in the daemon, its own threads never
/// download. Does nothing in any other process.
pub fn thread_start_hook() {
    if DAEMON_POLICY.load(Ordering::Relaxed) {
        set_thread_policy(false);
    }
}

/// Called once by `permagentd`, before it builds its runtime, on the thread
/// that runs the root future: process policy ON for children, this thread OFF,
/// and every thread started through [`thread_start_hook`] OFF, including the
/// global rayon pool (code analysis).
pub fn init_daemon_policy() {
    DAEMON_POLICY.store(true, Ordering::Relaxed);
    if !set_process_policy(true) && cfg!(target_os = "macos") {
        // eprintln, not tracing: this runs before logging is set up. launchd
        // sends stderr to daemon.err.
        eprintln!(
            "permagentd: could not allow child processes to download iCloud-only \
             files; reads of such files will fail with `Resource deadlock avoided`"
        );
    }
    set_thread_policy(false);
    #[cfg(target_os = "macos")]
    {
        // Ignore the error: the global pool may already exist (tests).
        let _ = rayon::ThreadPoolBuilder::new()
            .start_handler(|_| thread_start_hook())
            .build_global();
    }
}

// ---------------------------------------------------------------------------
// Flags and downloads.
// ---------------------------------------------------------------------------

/// Whether `path` is stored only in iCloud. Always false off macOS and for
/// paths that cannot be inspected.
pub fn is_dataless(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        std::fs::symlink_metadata(path)
            .map(|m| flags_are_dataless(m.st_flags()))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// Paths with a download thread running right now.
static DOWNLOADS_IN_FLIGHT: std::sync::LazyLock<
    Mutex<std::collections::HashMap<PathBuf, Instant>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// After this long in flight, a download is reported as stuck, not "still
/// downloading".
const STUCK_AFTER: Duration = Duration::from_secs(600);

/// Removes the path from [`DOWNLOADS_IN_FLIGHT`] however the thread ends.
struct InFlightGuard(PathBuf);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        DOWNLOADS_IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.0);
    }
}

/// Whether a download that started `elapsed` ago counts as stuck.
fn is_stuck(elapsed: Duration) -> bool {
    elapsed >= STUCK_AFTER
}

/// Like [`is_dataless`], but follows a symlink to its target.
pub fn is_dataless_following(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        std::fs::metadata(path)
            .map(|m| flags_are_dataless(m.st_flags()))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// Download `path` if it is stored only in iCloud, before the caller takes a
/// lock. Best effort: a failure here is reported by the read that follows.
pub fn download_before_lock(path: &Path) {
    if is_dataless_following(path) {
        let _ = off_async_worker(|| download_file(path, DOWNLOAD_TIMEOUT));
    }
}

/// How one download attempt ended.
#[derive(Debug)]
pub enum Download {
    Ready,
    TimedOut,
    Failed(io::Error),
}

/// Read `path` end to end on a dedicated thread whose own policy is ON, so the
/// system downloads it, waiting at most `timeout`. A thread that outlives the
/// timeout finishes its read in the background and exits.
///
/// A path already being downloaded is not started again: a retry while the
/// first thread is still blocked would only pile up threads, so it reports
/// [`Download::TimedOut`] straight away.
pub fn download_file(path: &Path, timeout: Duration) -> Download {
    let (tx, rx) = mpsc::channel();
    {
        let mut active = DOWNLOADS_IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(started) = active.get(path) {
            return if is_stuck(started.elapsed()) {
                Download::Failed(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "still not downloaded after 10 minutes; check that iCloud is signed in \
                     and the Mac is online",
                ))
            } else {
                Download::TimedOut
            };
        }
        active.insert(path.to_path_buf(), Instant::now());
    }
    // Dropped with the closure if the thread never starts, and when it ends or
    // panics, so the entry cannot outlive the download.
    let guard = InFlightGuard(path.to_path_buf());
    let spawned = std::thread::Builder::new()
        .name("icloud-download".into())
        .spawn(move || {
            set_thread_policy(true);
            let result = drain_path(&guard.0);
            // Cleared before the caller can see the result; unwinding still
            // clears it if the drain panics.
            drop(guard);
            let _ = tx.send(result);
        });
    if let Err(e) = spawned {
        return Download::Failed(e);
    }
    match rx.recv_timeout(timeout) {
        Ok(Ok(())) => Download::Ready,
        Ok(Err(e)) => Download::Failed(e),
        Err(_) => Download::TimedOut,
    }
}

/// Read a file end to end, or list a directory, so the system downloads it.
fn drain_path(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        return std::fs::read_dir(path).map(|entries| entries.for_each(drop));
    }
    drain_file(path)
}

fn drain_file(path: &Path) -> io::Result<()> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 256 * 1024];
    while file.read(&mut buf)? > 0 {}
    Ok(())
}

/// Run a blocking wait without holding a tokio worker: the file tools run
/// directly on the runtime, and a download may take up to a minute.
fn off_async_worker<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// Whether a failed read of `path` is worth a download attempt.
fn should_download(err: &io::Error, path: &Path) -> bool {
    is_deadlock_error(err) || is_dataless(path)
}

/// `std::fs::read`, with one bounded download and one retry when the read fails
/// because the file is stored only in iCloud. If it is still not there the
/// error says so plainly.
pub fn read_with_download(path: &Path) -> io::Result<Vec<u8>> {
    read_with_download_for(path, DOWNLOAD_TIMEOUT)
}

fn read_with_download_for(path: &Path, timeout: Duration) -> io::Result<Vec<u8>> {
    let first = match std::fs::read(path) {
        Ok(bytes) => return Ok(bytes),
        Err(e) => e,
    };
    if !should_download(&first, path) {
        return Err(first);
    }
    let pending = || io::Error::new(io::ErrorKind::WouldBlock, STILL_DOWNLOADING_DETAIL);
    match off_async_worker(|| download_file(path, timeout)) {
        Download::TimedOut => Err(pending()),
        Download::Failed(e) if is_deadlock_error(&e) => Err(pending()),
        // A real failure (offline, server error) is reported as one, not as
        // "still downloading".
        Download::Failed(e) => Err(io::Error::new(
            e.kind(),
            format!("the file is stored only in iCloud and could not be downloaded: {e}"),
        )),
        Download::Ready => match std::fs::read(path) {
            Ok(bytes) => Ok(bytes),
            Err(e) if is_deadlock_error(&e) || is_dataless(path) => Err(pending()),
            Err(e) => Err(e),
        },
    }
}

/// `read_with_download` as text, with `fs::read_to_string`'s error for bytes
/// that are not UTF-8.
pub fn read_to_string_with_download(path: &Path) -> io::Result<String> {
    let bytes = read_with_download(path)?;
    String::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    })
}

/// Paths under `root` stored only in iCloud: files, and directories whose
/// listing is not on this Mac (those cannot be searched until downloaded, so
/// they count as not local). Skips directories named in `skip` at any depth,
/// never follows symlinks, and stops at `cap` results.
pub fn find_dataless(root: &Path, skip: &[&str], cap: usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                if is_deadlock_error(&e) || is_dataless(&dir) {
                    found.push(dir);
                    if found.len() >= cap {
                        return found;
                    }
                }
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let name = entry.file_name();
                if skip_dir(&name.to_string_lossy(), skip) {
                    continue;
                }
                if is_dataless(&path) {
                    found.push(path);
                    if found.len() >= cap {
                        return found;
                    }
                } else {
                    stack.push(path);
                }
            } else if kind.is_file() && is_dataless(&path) {
                found.push(path);
                if found.len() >= cap {
                    return found;
                }
            }
        }
    }
    found
}

/// Most find-then-download rounds [`prefetch_tree`] makes; each round reaches
/// one more level of directories that were not on this Mac.
const MAX_PREFETCH_ROUNDS: usize = 8;

/// Download everything under `root` that is stored only in iCloud (see
/// [`find_dataless`]), `concurrency` at a time, within `budget`. `Ok` when
/// nothing is left; otherwise the progress so far.
pub fn prefetch_tree(
    root: &Path,
    skip: &[&str],
    concurrency: usize,
    budget: Duration,
) -> Result<(), Progress> {
    let deadline = Instant::now() + budget;
    let mut seen = 0usize;
    let mut ready = 0usize;
    for _ in 0..MAX_PREFETCH_ROUNDS {
        let pending = find_dataless(root, skip, usize::MAX);
        if pending.is_empty() {
            return Ok(());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let round = download_files(pending, concurrency, left);
        seen += round.total;
        ready += round.ready;
        if !round.complete() {
            return Err(Progress { ready, total: seen });
        }
    }
    // Still not local after every round: say so rather than claim success.
    Err(Progress {
        ready,
        total: seen + 1,
    })
}

/// Progress of [`download_files`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub ready: usize,
    pub total: usize,
}

impl Progress {
    pub fn complete(&self) -> bool {
        self.ready >= self.total
    }
}

/// Download `files`, `concurrency` at a time, for at most `budget` in all.
/// Returns how many are ready. Workers that are mid-file at the deadline finish
/// that one file in the background and then stop.
pub fn download_files(files: Vec<PathBuf>, concurrency: usize, budget: Duration) -> Progress {
    let total = files.len();
    if total == 0 {
        return Progress { ready: 0, total: 0 };
    }
    let deadline = Instant::now() + budget;
    let queue = Arc::new(Mutex::new(files));
    let ready = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let workers = concurrency.clamp(1, total);
    for _ in 0..workers {
        let (queue, ready, finished, stop) = (
            Arc::clone(&queue),
            Arc::clone(&ready),
            Arc::clone(&finished),
            Arc::clone(&stop),
        );
        let spawned = std::thread::Builder::new()
            .name("icloud-download".into())
            .spawn(move || {
                set_thread_policy(true);
                loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let next = queue.lock().ok().and_then(|mut q| q.pop());
                    let Some(path) = next else { break };
                    if drain_path(&path).is_ok() {
                        ready.fetch_add(1, Ordering::Relaxed);
                    }
                    finished.fetch_add(1, Ordering::Relaxed);
                }
            });
        if spawned.is_err() {
            break;
        }
    }
    while finished.load(Ordering::Relaxed) < total && Instant::now() < deadline {
        // A worker that failed to start leaves files unfinished; the deadline
        // ends the wait rather than a count that can never be reached.
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    Progress {
        ready: ready.load(Ordering::Relaxed),
        total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn test_processes_never_materialize_icloud_files() {
        assert_eq!(
            process_policy(),
            Some(false),
            "the test ctor must turn the iCloud materialize policy OFF"
        );
    }

    #[test]
    fn dataless_flag_is_the_documented_bit() {
        assert_eq!(SF_DATALESS, 0x4000_0000);
        assert!(flags_are_dataless(0x4000_0000));
        assert!(flags_are_dataless(0x4000_0020));
        assert!(!flags_are_dataless(0));
        assert!(!flags_are_dataless(0x0000_0020));
    }

    #[test]
    fn errno_11_is_the_deadlock_error_on_macos_only() {
        assert_eq!(
            is_deadlock_error(&io::Error::from_raw_os_error(11)),
            cfg!(target_os = "macos")
        );
        assert!(!is_deadlock_error(&io::Error::from_raw_os_error(2)));
        assert!(!is_deadlock_error(&io::Error::other("x")));
    }

    #[test]
    fn shell_note_appears_once_for_the_deadlock_text() {
        let out = "cat: .venv/pyvenv.cfg: Resource deadlock avoided\n";
        let note = shell_note_for(out).expect("note");
        assert!(note.contains("iCloud"));
        assert!(note.contains("Nothing is locked"));
        assert!(note.contains("brctl download"));
        assert!(note.contains("Do not delete or rebuild"));
        // Already annotated: no second note.
        let annotated = format!("{out}\n\n{note}");
        assert_eq!(shell_note_for(&annotated), None);
        // Different case still counts; unrelated output does not.
        assert!(shell_note_for("resource deadlock avoided").is_some());
        assert_eq!(shell_note_for("all good"), None);
    }

    #[test]
    fn shell_note_text_does_not_retrigger_itself() {
        assert_eq!(shell_note_for(SHELL_NOTE), None);
    }

    #[test]
    fn user_messages_say_not_locked_and_name_the_cause() {
        let m = still_downloading_message(Path::new("/x/a.py"));
        assert!(m.contains("/x/a.py"));
        assert!(m.contains("stored only in iCloud"));
        assert!(m.contains("not locked or damaged"));
        assert!(STILL_DOWNLOADING_DETAIL.contains("not locked or damaged"));
        assert_eq!(
            checkout_downloading_message(3, 10),
            "The scanner's files are still downloading from iCloud (3 of 10 ready). \
             Try again in a minute."
        );
    }

    #[test]
    fn cloud_folder_detection_matches_the_known_markers() {
        for p in [
            "/Users/t/Library/Mobile Documents/com~apple~CloudDocs/dev/app",
            "/Users/t/Library/CloudStorage/OneDrive/dev/app",
            "/Users/t/Documents/Documents - Mac mini/dev/app",
        ] {
            assert!(is_cloud_synced_path(Path::new(p)), "{p}");
        }
        assert!(!is_cloud_synced_path(Path::new("/Users/t/Developer/app")));
    }

    #[test]
    fn desktop_and_documents_count_as_possibly_cloud_only() {
        let home = Path::new("/Users/t");
        assert!(is_in_desktop_or_documents(
            Path::new("/Users/t/Documents/dev/app"),
            home
        ));
        assert!(is_in_desktop_or_documents(
            Path::new("/Users/t/Desktop/app"),
            home
        ));
        assert!(!is_in_desktop_or_documents(
            Path::new("/Users/t/Developer/app"),
            home
        ));
        assert!(!is_in_desktop_or_documents(
            Path::new("/Users/t/DocumentsX/app"),
            home
        ));
    }

    #[test]
    fn checkout_scan_skips_the_named_folders() {
        for name in CHECKOUT_SKIP_DIRS {
            assert!(skip_dir(name, CHECKOUT_SKIP_DIRS));
        }
        assert!(!skip_dir("src", CHECKOUT_SKIP_DIRS));
    }

    #[test]
    fn ordinary_local_files_are_not_dataless_and_read_normally() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, "hello").unwrap();
        assert!(!is_dataless(&f));
        assert!(find_dataless(dir.path(), CHECKOUT_SKIP_DIRS, 10).is_empty());
        assert_eq!(read_with_download(&f).unwrap(), b"hello");
        assert_eq!(read_to_string_with_download(&f).unwrap(), "hello");
    }

    #[test]
    fn a_local_tree_needs_no_prefetch_and_skipped_folders_are_not_walked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join(".venv/lib")).unwrap();
        std::fs::write(dir.path().join("src/a.py"), "x").unwrap();
        std::fs::write(dir.path().join(".venv/lib/b.py"), "y").unwrap();
        assert!(prefetch_tree(dir.path(), CHECKOUT_SKIP_DIRS, 2, Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn draining_a_directory_lists_it_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "x").unwrap();
        assert!(drain_path(dir.path()).is_ok());
        assert!(drain_path(&dir.path().join("a")).is_ok());
        assert!(drain_path(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn the_thread_hook_is_inert_outside_the_daemon() {
        // Only init_daemon_policy arms it, and no test calls that.
        assert!(!DAEMON_POLICY.load(Ordering::Relaxed));
        thread_start_hook();
    }

    #[test]
    fn a_finished_download_leaves_nothing_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a");
        std::fs::write(&f, "x").unwrap();
        assert!(matches!(
            download_file(&f, Duration::from_secs(5)),
            Download::Ready
        ));
        assert!(!DOWNLOADS_IN_FLIGHT.lock().unwrap().contains_key(&f));
        // A second call for a path already in flight does not start a thread.
        DOWNLOADS_IN_FLIGHT
            .lock()
            .unwrap()
            .insert(f.clone(), Instant::now());
        assert!(matches!(
            download_file(&f, Duration::from_secs(1)),
            Download::TimedOut
        ));
        DOWNLOADS_IN_FLIGHT.lock().unwrap().remove(&f);
    }

    #[test]
    fn a_download_is_stuck_after_ten_minutes() {
        assert!(!is_stuck(Duration::from_secs(599)));
        assert!(is_stuck(Duration::from_secs(600)));
    }

    #[test]
    fn caches_and_dependency_folders_are_not_scanned() {
        for name in [
            "__pycache__",
            "node_modules",
            ".pytest_cache",
            ".mypy_cache",
        ] {
            assert!(skip_dir(name, CHECKOUT_SKIP_DIRS), "{name}");
        }
    }

    #[test]
    fn a_missing_file_keeps_its_not_found_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = read_with_download(&dir.path().join("nope")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn non_utf8_text_reads_report_invalid_data() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("b.bin");
        std::fs::write(&f, [0xff, 0xfe, 0x00]).unwrap();
        let err = read_to_string_with_download(&f).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn download_files_with_nothing_to_do_is_complete() {
        let p = download_files(Vec::new(), 4, Duration::from_secs(1));
        assert!(p.complete());
        assert_eq!(p.total, 0);
    }

    #[test]
    fn download_files_counts_local_files_as_ready_and_missing_as_not() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        std::fs::write(&a, "x").unwrap();
        let missing = dir.path().join("missing");
        let p = download_files(vec![a, missing], 2, Duration::from_secs(5));
        assert_eq!(p, Progress { ready: 1, total: 2 });
        assert!(!p.complete());
    }
}
