//! What is left of the v1 system-audio capture, and what the meeting recorder shares.
//!
//! THE V1 PATH IS RETIRED. Until helper protocol v2 this module started the
//! `permagent-audiocap` ScreenCaptureKit helper with `--chunk-seconds`, read WAV
//! chunk paths from its stdout and emitted them as `system_audio_chunk` for the
//! webview to transcribe. The helper is now protocol v2 (a Core Audio process tap
//! and the microphone in one process, JSON lines on stdout) and is owned by
//! `meeting_recorder.rs`: see that module for the commands and events, and
//! `audiocap/main.swift` for the protocol. A v2 helper refuses the v1 flags by
//! name, and the shell refuses a helper without the v2 marker, so nothing here
//! starts a helper any more.
//!
//! What stays, and why:
//!   - `start_system_audio` is still registered and always rejects with a clear
//!     message, so a webview that has not been migrated fails visibly instead of
//!     with "command not found". `system_audio_available` answers `false` for the
//!     same reason: the far-side capture those commands offered cannot run. The
//!     new availability check is `meeting_capabilities`.
//!   - `stop_system_audio`, `read_audio_chunk` and `discard_system_audio_chunks`
//!     keep working on whatever a v1 capture left registered (nothing, in a build
//!     with this shell), so an old webview's stop and cleanup paths resolve.
//!   - The startup reaper for stale `permagent-audiocap-*` chunk folders in the
//!     temporary directories, so folders left by an older build are still removed.
//!     It never looks anywhere else: the meeting recorder's audio lives under the
//!     app data directory (`meeting_store.rs`) and is not its business.
//!   - `list_system_audio_apps`, `validate_source_scope` and `sidecar_path`, which
//!     the meeting recorder uses.
//!   - The ownership helpers and their lifecycle tests. They are no longer reached
//!     from a command and are marked as such; they are kept until the webview hook
//!     is migrated and the v1 commands can be deleted together.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tauri::{AppHandle, Manager};

#[path = "system_audio_lifecycle.rs"]
mod lifecycle;

const CAPTURE_OWNER_FILE: &str = ".permagent-capture-owner";
const CAPTURE_OWNER_PREFIX: &str = "PERMAGENT_AUDIOCAP_OWNER_V1";

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemAudioApplication {
    bundle_id: String,
    name: String,
}

fn valid_bundle_id(value: &str) -> bool {
    value.len() <= 255
        && value.contains('.')
        && value.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub(crate) fn validate_source_scope(
    requested: Option<&str>,
    own_bundle_id: &str,
) -> Result<(), String> {
    if let Some(bundle_id) = requested {
        if !valid_bundle_id(bundle_id) {
            return Err("invalid system audio application bundle identifier".into());
        }
        if bundle_id == own_bundle_id {
            return Err("Permagent itself cannot be the call audio source".into());
        }
    }
    Ok(())
}

/// NSWorkspace enumerates running regular applications without ScreenCaptureKit
/// or capture permission. Do not spawn the helper just to populate a picker.
#[tauri::command]
pub async fn list_system_audio_apps(app: AppHandle) -> Result<Vec<SystemAudioApplication>, String> {
    #[cfg(target_os = "macos")]
    {
        let own_bundle_id = app.config().identifier.clone();
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        app.run_on_main_thread(move || {
            let result = list_running_audio_applications(&own_bundle_id);
            let _ = sender.send(result);
        })
        .map_err(|e| e.to_string())?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| "application list did not respond".to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Ok(Vec::new())
    }
}

#[cfg(target_os = "macos")]
fn list_running_audio_applications(
    own_bundle_id: &str,
) -> Result<Vec<SystemAudioApplication>, String> {
    use objc2::{
        msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject},
    };
    use objc2_foundation::{NSArray, NSString};
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
            let class = AnyClass::get(c"NSWorkspace").ok_or("NSWorkspace is unavailable")?;
            let workspace: *mut AnyObject = msg_send![class, sharedWorkspace];
            if workspace.is_null() {
                return Err("NSWorkspace is unavailable");
            }
            let applications: Retained<NSArray<AnyObject>> =
                msg_send![workspace, runningApplications];
            let mut choices = Vec::new();
            let mut bundles = BTreeSet::new();
            for application in applications.iter() {
                let policy: isize = msg_send![&*application, activationPolicy];
                let terminated: bool = msg_send![&*application, isTerminated];
                // NSApplicationActivationPolicyRegular == 0. Accessory/background
                // processes have no useful picker identity and may be OS services.
                if policy != 0 || terminated {
                    continue;
                }
                let bundle: Option<Retained<NSString>> = msg_send![&*application, bundleIdentifier];
                let Some(bundle) = bundle else {
                    continue;
                };
                let bundle_id = bundle.to_string();
                if !valid_bundle_id(&bundle_id)
                    || bundle_id == own_bundle_id
                    || !bundles.insert(bundle_id.clone())
                {
                    continue;
                }
                let name: Option<Retained<NSString>> = msg_send![&*application, localizedName];
                choices.push(SystemAudioApplication {
                    name: name
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| bundle_id.clone()),
                    bundle_id,
                });
            }
            choices.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then(a.bundle_id.cmp(&b.bundle_id))
            });
            Ok(choices)
        }))
    }));
    match result {
        Ok(Ok(value)) => value.map_err(str::to_string),
        _ => Err("macOS could not list running applications".into()),
    }
}

#[derive(Default)]
pub struct SystemAudioState {
    capture: Mutex<Option<CaptureProcess>>,
    // Separate lock: stop holds capture while joining readers, which register paths here.
    chunks: Arc<Mutex<BTreeSet<PathBuf>>>,
    // Lock files stay open after helper shutdown while unread WAVs still belong
    // to this process. A second app process therefore cannot reap live chunks.
    owners: Mutex<HashMap<PathBuf, CaptureDirectoryLease>>,
}

struct CaptureDirectoryLease {
    directory: PathBuf,
    #[cfg(unix)]
    directory_fd: std::fs::File,
    #[cfg(unix)]
    lock_fd: std::fs::File,
}

impl SystemAudioState {
    /// Reap only stale directories created by the lock-aware protocol. Legacy
    /// and unknown directories have no marker and are deliberately untouched.
    pub fn new() -> Self {
        cleanup_stale_capture_directories();
        Self::default()
    }
}

#[cfg(unix)]
mod capture_ownership {
    use super::{
        valid_chunk_name, CaptureDirectoryLease, CAPTURE_OWNER_FILE, CAPTURE_OWNER_PREFIX,
    };
    use std::ffi::CString;
    use std::fs::{self, File, OpenOptions};
    use std::io::Seek;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    fn expected_marker() -> String {
        format!("{CAPTURE_OWNER_PREFIX}\nuid={}\n", unsafe {
            libc::geteuid()
        })
    }

    fn open_directory(path: &Path) -> std::io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
        options.open(path)
    }

    fn openat_file(directory: &File, name: &str, flags: i32, mode: u32) -> std::io::Result<File> {
        let name = CString::new(name)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                flags,
                mode as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn private_owned(metadata: &fs::Metadata) -> bool {
        metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0
    }

    fn owned_by_current_user(metadata: &fs::Metadata) -> bool {
        metadata.uid() == unsafe { libc::geteuid() }
    }

    fn same_directory(path: &Path, opened: &File) -> bool {
        let Ok(path_meta) = fs::symlink_metadata(path) else {
            return false;
        };
        let Ok(open_meta) = opened.metadata() else {
            return false;
        };
        path_meta.is_dir()
            && !path_meta.file_type().is_symlink()
            && path_meta.dev() == open_meta.dev()
            && path_meta.ino() == open_meta.ino()
    }

    fn unlink_at(directory: &File, name: &str, flags: i32) -> std::io::Result<()> {
        let name = CString::new(name)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        let result = unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    fn marker_matches(file: &mut File) -> bool {
        let Ok(meta) = file.metadata() else {
            return false;
        };
        if !meta.is_file() || !private_owned(&meta) {
            return false;
        }
        let mut marker = String::new();
        file.rewind().is_ok()
            && file.read_to_string(&mut marker).is_ok()
            && marker == expected_marker()
    }

    fn safe_contents(directory: &Path, directory_fd: &File) -> Option<Vec<String>> {
        if !same_directory(directory, directory_fd) {
            return None;
        }
        let entries = fs::read_dir(directory).ok()?;
        let mut chunks = Vec::new();
        let mut owner_seen = false;
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            if !meta.is_file() || meta.file_type().is_symlink() || !owned_by_current_user(&meta) {
                return None;
            }
            if name == CAPTURE_OWNER_FILE {
                if owner_seen || !private_owned(&meta) {
                    return None;
                }
                owner_seen = true;
            } else if valid_chunk_name(Path::new(&name)) {
                chunks.push(name);
            } else {
                // Never recursively remove unexpected files or nested content.
                return None;
            }
        }
        owner_seen.then_some(chunks)
    }

    fn remove_owned_directory(lease: &CaptureDirectoryLease) -> bool {
        if !same_directory(&lease.directory, &lease.directory_fd) {
            return false;
        }
        let Some(chunks) = safe_contents(&lease.directory, &lease.directory_fd) else {
            return false;
        };
        for name in chunks {
            let Ok(file) = openat_file(
                &lease.directory_fd,
                &name,
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0,
            ) else {
                return false;
            };
            if !file
                .metadata()
                .is_ok_and(|meta| meta.is_file() && owned_by_current_user(&meta))
            {
                return false;
            }
            if unlink_at(&lease.directory_fd, &name, 0).is_err() {
                return false;
            }
        }
        if unlink_at(&lease.directory_fd, CAPTURE_OWNER_FILE, 0).is_err() {
            return false;
        }
        let Some(parent) = lease.directory.parent() else {
            return false;
        };
        let Some(name) = lease.directory.file_name().and_then(|value| value.to_str()) else {
            return false;
        };
        let Ok(parent_fd) = open_directory(parent) else {
            return false;
        };
        unlink_at(&parent_fd, name, libc::AT_REMOVEDIR).is_ok()
    }

    pub(super) fn create_lease(directory: &Path) -> Result<CaptureDirectoryLease, String> {
        let directory_fd = open_directory(directory).map_err(|e| e.to_string())?;
        let directory_meta = directory_fd.metadata().map_err(|e| e.to_string())?;
        if !directory_meta.is_dir() || !private_owned(&directory_meta) {
            return Err("capture directory is not owned and private".into());
        }
        let lock_fd = openat_file(
            &directory_fd,
            CAPTURE_OWNER_FILE,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
        .map_err(|e| e.to_string())?;
        if unsafe { libc::flock(lock_fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error().to_string();
            let _ = unlink_at(&directory_fd, CAPTURE_OWNER_FILE, 0);
            return Err(error);
        }
        let mut lock_fd = lock_fd;
        if let Err(error) = lock_fd
            .write_all(expected_marker().as_bytes())
            .and_then(|()| lock_fd.sync_all())
        {
            let _ = unlink_at(&directory_fd, CAPTURE_OWNER_FILE, 0);
            return Err(error.to_string());
        }
        Ok(CaptureDirectoryLease {
            directory: directory.to_path_buf(),
            directory_fd,
            lock_fd,
        })
    }

    fn acquire_existing(directory: PathBuf, directory_fd: File) -> Option<CaptureDirectoryLease> {
        let meta = directory_fd.metadata().ok()?;
        if !meta.is_dir() || !private_owned(&meta) || !same_directory(&directory, &directory_fd) {
            return None;
        }
        let lock_fd = openat_file(
            &directory_fd,
            CAPTURE_OWNER_FILE,
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
        .ok()?;
        let lock_meta = lock_fd.metadata().ok()?;
        if !lock_meta.is_file() || !private_owned(&lock_meta) {
            return None;
        }
        if unsafe { libc::flock(lock_fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return None;
        }
        let mut lock_fd = lock_fd;
        if !marker_matches(&mut lock_fd) {
            return None;
        }
        Some(CaptureDirectoryLease {
            directory,
            directory_fd,
            lock_fd,
        })
    }

    pub(super) fn cleanup_stale_under(parent: &Path) {
        let Ok(parent) = fs::canonicalize(parent) else {
            return;
        };
        let Ok(parent_fd) = open_directory(&parent) else {
            return;
        };
        let Ok(entries) = fs::read_dir(&parent) else {
            return;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !name.starts_with("permagent-audiocap-")
                || name.len() > 100
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                continue;
            }
            let Ok(directory_fd) = openat_file(
                &parent_fd,
                &name,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0,
            ) else {
                continue;
            };
            let directory = parent.join(&name);
            let Some(lease) = acquire_existing(directory, directory_fd) else {
                continue;
            };
            if safe_contents(&lease.directory, &lease.directory_fd).is_some() {
                let _ = remove_owned_directory(&lease);
            }
        }
    }

    pub(super) fn cleanup_owned(lease: &CaptureDirectoryLease) -> bool {
        let Ok(mut lock) = lease.lock_fd.try_clone() else {
            return false;
        };
        if !marker_matches(&mut lock) {
            return false;
        }
        remove_owned_directory(lease)
    }

    pub(super) fn read_unlink_chunk(
        lease: &CaptureDirectoryLease,
        name: &str,
    ) -> Result<Vec<u8>, String> {
        if !valid_chunk_name(Path::new(name)) {
            return Err("not an owned capture chunk".into());
        }
        let mut file = openat_file(
            &lease.directory_fd,
            name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
        .map_err(|e| e.to_string())?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() || !owned_by_current_user(&metadata) {
            return Err("capture chunk is not an owned regular file".into());
        }
        if metadata.len() > 10_000_000 {
            return Err("capture chunk exceeds maximum size".into());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        unlink_at(&lease.directory_fd, name, 0).map_err(|e| e.to_string())?;
        Ok(bytes)
    }

    pub(super) fn unlink_chunk(lease: &CaptureDirectoryLease, name: &str) -> Result<(), String> {
        if !valid_chunk_name(Path::new(name)) {
            return Err("not an owned capture chunk".into());
        }
        let file = openat_file(
            &lease.directory_fd,
            name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
        .map_err(|e| e.to_string())?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() || !owned_by_current_user(&metadata) {
            return Err("capture chunk is not an owned regular file".into());
        }
        unlink_at(&lease.directory_fd, name, 0).map_err(|e| e.to_string())
    }
}

#[cfg(unix)]
#[cfg_attr(not(test), allow(dead_code))]
fn create_capture_lease(directory: &Path) -> Result<CaptureDirectoryLease, String> {
    capture_ownership::create_lease(directory)
}

#[cfg(not(unix))]
#[cfg_attr(not(test), allow(dead_code))]
fn create_capture_lease(directory: &Path) -> Result<CaptureDirectoryLease, String> {
    Ok(CaptureDirectoryLease {
        directory: directory.to_path_buf(),
    })
}

#[cfg(unix)]
fn cleanup_owned_capture(lease: &CaptureDirectoryLease) -> bool {
    capture_ownership::cleanup_owned(lease)
}

#[cfg(not(unix))]
fn cleanup_owned_capture(lease: &CaptureDirectoryLease) -> bool {
    let Ok(entries) = std::fs::read_dir(&lease.directory) else {
        return false;
    };
    let mut ok = true;
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .is_some_and(|name| valid_chunk_name(Path::new(name)))
        {
            ok &= std::fs::remove_file(path).is_ok();
        } else {
            return false;
        }
    }
    ok && std::fs::remove_dir(&lease.directory).is_ok()
}

#[cfg(unix)]
fn read_unlink_owned_chunk(lease: &CaptureDirectoryLease, name: &str) -> Result<Vec<u8>, String> {
    capture_ownership::read_unlink_chunk(lease, name)
}

#[cfg(not(unix))]
fn read_unlink_owned_chunk(lease: &CaptureDirectoryLease, name: &str) -> Result<Vec<u8>, String> {
    let path = lease.directory.join(name);
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    Ok(bytes)
}

#[cfg(unix)]
fn unlink_owned_chunk(lease: &CaptureDirectoryLease, name: &str) -> Result<(), String> {
    capture_ownership::unlink_chunk(lease, name)
}

#[cfg(not(unix))]
fn unlink_owned_chunk(lease: &CaptureDirectoryLease, name: &str) -> Result<(), String> {
    std::fs::remove_file(lease.directory.join(name)).map_err(|e| e.to_string())
}

#[cfg(unix)]
fn cleanup_stale_capture_directories() {
    let mut roots = vec![std::env::temp_dir(), PathBuf::from("/tmp")];
    roots.sort();
    roots.dedup();
    for root in roots {
        capture_ownership::cleanup_stale_under(&root);
    }
}

#[cfg(not(unix))]
fn cleanup_stale_capture_directories() {}

/// The startup reaper on one directory, for the test in `meeting_store.rs` that shows
/// it cannot touch a meeting's retained audio.
#[cfg(all(test, unix))]
pub(crate) fn reap_stale_captures_under(root: &Path) {
    capture_ownership::cleanup_stale_under(root);
}

#[cfg_attr(not(test), allow(dead_code))]
struct CaptureProcess {
    child: Child,
    readers: Vec<JoinHandle<()>>,
    directory: PathBuf,
}

impl CaptureProcess {
    fn stop(&mut self) -> Result<lifecycle::StopResult, String> {
        lifecycle::stop_and_drain(&mut self.child, &mut self.readers, |pid| {
            #[cfg(unix)]
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        })
    }
}

impl Drop for CaptureProcess {
    fn drop(&mut self) {
        // Drop is the privacy fallback, not a save operation. Never leave an owned helper recording.
        let _ = self.child.kill();
        let _ = self.child.wait();
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

impl Drop for SystemAudioState {
    fn drop(&mut self) {
        if let Ok(capture) = self.capture.get_mut() {
            drop(capture.take());
        }
        if let Ok(owners) = self.owners.lock() {
            for owner in owners.values() {
                let _ = cleanup_owned_capture(owner);
            }
        }
    }
}

fn valid_chunk_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix("sysaudio_"))
        .and_then(|s| s.strip_suffix(".wav"))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn validate_chunk(path: &Path, directory: &Path) -> Result<(), String> {
    if path.parent() != Some(directory) || !valid_chunk_name(path) {
        return Err("not an owned capture chunk".into());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("capture chunk is not a regular file".into());
    }
    Ok(())
}

/// The renderer suggests a name only. Native code creates the directory exclusively
/// with private permissions; pre-existing directories and non-temp parents are rejected.
#[cfg_attr(not(test), allow(dead_code))]
fn create_capture_directory(requested: &str) -> Result<PathBuf, String> {
    let requested = Path::new(requested);
    let name = requested
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if !name.starts_with("permagent-audiocap-")
        || name.len() > 100
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("invalid capture directory name".into());
    }
    let parent = requested
        .parent()
        .ok_or("capture directory needs a parent")?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    // Existing renderer versions use /tmp; macOS temp_dir() is normally a per-user folder.
    let temp = std::env::temp_dir()
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let conventional_temp = Path::new("/tmp").canonicalize().ok();
    if parent != temp && conventional_temp.as_ref() != Some(&parent) {
        return Err("capture directory must be in the system temporary directory".into());
    }
    let directory = parent.join(name);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&directory)
        .map_err(|e| format!("cannot create private capture directory: {e}"))?;
    Ok(directory)
}

/// Keep the capture directory's advisory lock alive in the helper process.
/// The parent descriptor remains close-on-exec; only this child clears the
/// flag after fork, so unrelated commands cannot inherit capture ownership.
#[cfg(unix)]
#[cfg_attr(not(test), allow(dead_code))]
fn inherit_capture_owner_lock(command: &mut std::process::Command, lock_fd: std::os::fd::RawFd) {
    use std::os::unix::process::CommandExt;

    // SAFETY: the child hook only changes FD_CLOEXEC on the already-open lock
    // descriptor. fcntl is async-signal-safe, and the lock's lifetime is held
    // by SystemAudioState in the parent.
    unsafe {
        command.pre_exec(move || {
            let flags = libc::fcntl(lock_fd, libc::F_GETFD);
            if flags < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::fcntl(lock_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Locate the sidecar. Bundled next to the executable in a packaged app; in a
/// dev run it sits in the source tree where `build-audiocap.sh` compiled it.
pub(crate) fn sidecar_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let bundled = dir.join("permagent-audiocap");
            if bundled.exists() {
                return Some(bundled);
            }
        }
    }
    if let Ok(res) = app.path().resource_dir() {
        let r = res.join("permagent-audiocap");
        if r.exists() {
            return Some(r);
        }
    }
    let dev =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("audiocap/permagent-audiocap");
    dev.exists().then_some(dev)
}

/// RETIRED: always rejects. This command started the v1 ScreenCaptureKit helper
/// (`--chunk-seconds`, WAV chunk paths on stdout). The helper is protocol v2 now and
/// only `meeting_recorder.rs` starts it (`meeting_start`). The command stays
/// registered, with its old arguments, so a webview that has not been migrated gets
/// this message instead of "command not found".
#[tauri::command]
pub async fn start_system_audio(
    app: AppHandle,
    out_dir: String,
    chunk_seconds: f64,
    include_app_bundle_id: Option<String>,
) -> Result<(), String> {
    let _ = (out_dir, chunk_seconds);
    validate_source_scope(include_app_bundle_id.as_deref(), &app.config().identifier)?;
    Err(
        "system audio is recorded by the meeting recorder now (meeting_start); \
         start_system_audio is retired"
            .into(),
    )
}

/// Even a failed final flush may have produced a valid unread tail. Keep paths
/// and failure together so the renderer can preserve it without claiming success.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemAudioStopReceipt {
    unread_paths: Vec<String>,
    shutdown_confirmed: bool,
    tail_complete: bool,
    error: Option<String>,
}

fn stop_capture_with_receipt(
    capture: &mut CaptureProcess,
    chunks: &Mutex<BTreeSet<PathBuf>>,
) -> Result<SystemAudioStopReceipt, String> {
    let stopped = capture.stop();
    let receipt = lifecycle::receipt_after_stop(stopped, &capture.directory, chunks)?;
    Ok(SystemAudioStopReceipt {
        unread_paths: receipt.unread_paths,
        shutdown_confirmed: receipt.shutdown_confirmed,
        tail_complete: receipt.tail_complete,
        error: receipt.error,
    })
}

fn retain_capture_until_shutdown(
    slot: &mut Option<CaptureProcess>,
    capture: CaptureProcess,
    result: Result<SystemAudioStopReceipt, String>,
) -> Result<SystemAudioStopReceipt, String> {
    match result {
        Ok(receipt) if receipt.shutdown_confirmed => Ok(receipt),
        Ok(receipt) => {
            *slot = Some(capture);
            Ok(receipt)
        }
        Err(error) => {
            *slot = Some(capture);
            Err(error)
        }
    }
}

fn release_drained_capture_directory(state: &SystemAudioState, directory: &Path) {
    let active = state.capture.lock().ok().is_some_and(|capture| {
        capture
            .as_ref()
            .is_some_and(|current| current.directory == directory)
    });
    if active {
        return;
    }
    let has_chunks = state
        .chunks
        .lock()
        .ok()
        .is_some_and(|chunks| chunks.iter().any(|path| path.parent() == Some(directory)));
    if has_chunks {
        return;
    }
    if let Ok(mut owners) = state.owners.lock() {
        if let Some(owner) = owners.remove(directory) {
            let _ = cleanup_owned_capture(&owner);
        }
    }
}

/// Flush/join before resolving. Clients deduplicate unread paths against events.
#[tauri::command]
pub async fn stop_system_audio(app: AppHandle) -> Result<SystemAudioStopReceipt, String> {
    let state = app.state::<SystemAudioState>();
    let mut guard = state.capture.lock().map_err(|e| e.to_string())?;
    let Some(mut capture) = guard.take() else {
        let unread_paths = state
            .chunks
            .lock()
            .map_err(|e| e.to_string())?
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        return Ok(SystemAudioStopReceipt {
            unread_paths,
            shutdown_confirmed: true,
            tail_complete: true,
            error: None,
        });
    };
    let directory = capture.directory.clone();
    let result = stop_capture_with_receipt(&mut capture, &state.chunks);
    // Keep the owned child when shutdown cannot be established. Dropping it
    // here would silently erase the only owner while it might still record.
    let result = retain_capture_until_shutdown(&mut guard, capture, result);
    drop(guard);
    if result
        .as_ref()
        .is_ok_and(|receipt| receipt.shutdown_confirmed)
    {
        release_drained_capture_directory(&state, &directory);
    }
    result
}

/// Whether the far-side capture behind `start_system_audio` can run. It cannot: that
/// command is retired (see the module documentation), so the truthful answer for a
/// webview that still asks is `false`, and it then does not offer a toggle that could
/// only fail. Whether THIS build can record a meeting, and its system audio, is
/// `meeting_capabilities` (`meeting_recorder.rs`): helper v2 present and macOS 14.4+.
#[tauri::command]
pub fn system_audio_available(app: AppHandle) -> bool {
    let _ = app;
    false
}

/// Only paths emitted by an owned helper may be read, once. No-follow open
/// closes a symlink substitution race; private directories prevent other users
/// from replacing a chunk between validation and open.
#[tauri::command]
pub fn read_audio_chunk(app: AppHandle, path: String) -> Result<Vec<u8>, String> {
    let state = app.state::<SystemAudioState>();
    let p = PathBuf::from(path);
    let mut chunks = state.chunks.lock().map_err(|e| e.to_string())?;
    if !chunks.contains(&p) {
        return Err("not an owned unread capture chunk".into());
    }
    let directory = p.parent().ok_or("missing capture directory")?;
    validate_chunk(&p, directory)?;
    let name = p
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("invalid capture chunk name")?;
    let owners = state.owners.lock().map_err(|e| e.to_string())?;
    let owner = owners
        .get(directory)
        .ok_or("capture directory ownership is unavailable")?;
    let bytes = read_unlink_owned_chunk(owner, name)?;
    drop(owners);
    chunks.remove(&p);
    drop(chunks);
    // Do not remove an active helper's directory between chunks. Acquire locks
    // in separate scopes so stop's capture -> chunks order cannot deadlock.
    if let Some(dir) = p.parent() {
        release_drained_capture_directory(&state, dir);
    }
    Ok(bytes)
}

/// Discard only unread chunks already registered to an owned helper. Used
/// when the renderer disappears: stop the helper, then remove its exact tail
/// instead of leaving it in `/tmp` until process exit.
#[tauri::command]
pub fn discard_system_audio_chunks(app: AppHandle, paths: Vec<String>) -> Result<(), String> {
    let state = app.state::<SystemAudioState>();
    let supplied = paths.into_iter().map(PathBuf::from).collect::<Vec<_>>();
    let paths = supplied.iter().cloned().collect::<BTreeSet<_>>();
    if supplied.is_empty() {
        return Ok(());
    }
    if paths.len() != supplied.len() {
        return Err("duplicate capture chunk path".into());
    }
    let capture = state.capture.lock().map_err(|e| e.to_string())?;
    if paths.iter().any(|path| {
        capture
            .as_ref()
            .is_some_and(|active| path.parent() == Some(active.directory.as_path()))
    }) {
        return Err("cannot discard chunks while their capture helper is active".into());
    }
    let mut chunks = state.chunks.lock().map_err(|e| e.to_string())?;
    if paths.iter().any(|path| !chunks.contains(path)) {
        return Err("one or more paths are not owned unread capture chunks".into());
    }
    for path in &paths {
        validate_chunk(path, path.parent().ok_or("missing capture directory")?)?;
    }
    let owners = state.owners.lock().map_err(|e| e.to_string())?;
    for path in &paths {
        let directory = path.parent().ok_or("missing capture directory")?;
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or("invalid capture chunk name")?;
        let owner = owners
            .get(directory)
            .ok_or("capture directory ownership is unavailable")?;
        unlink_owned_chunk(owner, name)?;
        chunks.remove(path);
    }
    let directories = paths
        .iter()
        .filter_map(|path| path.parent().map(Path::to_path_buf))
        .collect::<BTreeSet<_>>();
    drop(chunks);
    drop(capture);
    drop(owners);
    for directory in directories {
        release_drained_capture_directory(&state, &directory);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // What only the tests use is imported here, not at the top of the file: the v1
    // spawn that used these is gone.
    use std::io::{BufRead, BufReader, Read};
    #[cfg(unix)]
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};

    #[cfg(unix)]
    fn private_test_dir(path: &Path) {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700).create(path).unwrap();
    }

    #[cfg(unix)]
    fn capture_test_root() -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("permagent-cleanup-test-{}", uuid::Uuid::new_v4()));
        private_test_dir(&root);
        root
    }

    #[cfg(unix)]
    fn marked_test_capture(root: &Path) -> (PathBuf, CaptureDirectoryLease) {
        let directory = root.join(format!("permagent-audiocap-{}", uuid::Uuid::new_v4()));
        private_test_dir(&directory);
        let lease = create_capture_lease(&directory).unwrap();
        (directory, lease)
    }

    #[cfg(unix)]
    #[test]
    fn startup_cleanup_reaps_only_unlocked_marked_direct_chunk_files() {
        let root = capture_test_root();
        let (directory, lease) = marked_test_capture(&root);
        let chunk = directory.join("sysaudio_0001.wav");
        std::fs::write(&chunk, b"synthetic wav").unwrap();

        capture_ownership::cleanup_stale_under(&root);
        assert!(
            chunk.exists(),
            "an active process lock protects its directory"
        );
        drop(lease);
        capture_ownership::cleanup_stale_under(&root);
        assert!(
            !directory.exists(),
            "the unlocked, marked capture directory is removed"
        );
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn helper_inherited_lock_blocks_startup_reaper_until_child_exits() {
        let root = capture_test_root();
        let (directory, lease) = marked_test_capture(&root);
        let chunk = directory.join("sysaudio_0001.wav");
        std::fs::write(&chunk, b"synthetic wav").unwrap();

        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec sleep 30"]);
        inherit_capture_owner_lock(&mut command, lease.lock_fd.as_raw_fd());
        let mut child = command.spawn().unwrap();
        let parent_kept_cloexec = unsafe {
            let flags = libc::fcntl(lease.lock_fd.as_raw_fd(), libc::F_GETFD);
            flags >= 0 && flags & libc::FD_CLOEXEC != 0
        };

        // The app's descriptor may disappear in a crash, but the capture
        // helper keeps the same flock until it exits.
        drop(lease);
        capture_ownership::cleanup_stale_under(&root);
        let survived_while_child_held_lock = directory.exists() && chunk.exists();

        child.kill().unwrap();
        child.wait().unwrap();
        capture_ownership::cleanup_stale_under(&root);
        let removed_after_child_exit = !directory.exists();

        assert!(
            survived_while_child_held_lock,
            "startup cleanup must preserve a directory locked by the helper"
        );
        assert!(
            removed_after_child_exit,
            "the marked directory becomes reapable after the helper exits"
        );
        assert!(
            parent_kept_cloexec,
            "the parent descriptor remains close-on-exec for unrelated children"
        );
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn startup_cleanup_preserves_legacy_symlink_and_unexpected_nested_entries() {
        use std::os::unix::fs::symlink;

        let root = capture_test_root();
        let legacy = root.join(format!(
            "permagent-audiocap-legacy-{}",
            uuid::Uuid::new_v4()
        ));
        private_test_dir(&legacy);
        let legacy_chunk = legacy.join("sysaudio_0001.wav");
        std::fs::write(&legacy_chunk, b"legacy").unwrap();

        let target = root.join("target");
        private_test_dir(&target);
        let target_chunk = target.join("sysaudio_0002.wav");
        std::fs::write(&target_chunk, b"target").unwrap();
        let link = root.join(format!("permagent-audiocap-link-{}", uuid::Uuid::new_v4()));
        symlink(&target, &link).unwrap();

        let (unexpected, lease) = marked_test_capture(&root);
        let nested = unexpected.join("nested");
        private_test_dir(&nested);
        std::fs::write(nested.join("keep.wav"), b"unknown").unwrap();
        drop(lease);

        capture_ownership::cleanup_stale_under(&root);
        assert!(legacy_chunk.exists(), "unmarked legacy data is never swept");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert!(
            nested.join("keep.wav").exists(),
            "unexpected nested content is preserved"
        );

        std::fs::remove_file(link).unwrap();
        std::fs::remove_file(legacy_chunk).unwrap();
        std::fs::remove_dir(legacy).unwrap();
        std::fs::remove_file(target_chunk).unwrap();
        std::fs::remove_dir(target).unwrap();
        std::fs::remove_file(nested.join("keep.wav")).unwrap();
        std::fs::remove_dir(nested).unwrap();
        std::fs::remove_file(unexpected.join(CAPTURE_OWNER_FILE)).unwrap();
        std::fs::remove_dir(unexpected).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn chunk_reads_and_deletes_are_relative_to_the_owned_directory_and_no_follow() {
        use std::os::unix::fs::symlink;

        let root = capture_test_root();
        let (directory, lease) = marked_test_capture(&root);
        let outside = root.join("outside.wav");
        std::fs::write(&outside, b"do not read through link").unwrap();
        let linked = directory.join("sysaudio_0009.wav");
        symlink(&outside, &linked).unwrap();
        assert!(read_unlink_owned_chunk(&lease, "sysaudio_0009.wav").is_err());
        assert!(outside.exists());
        assert!(linked.symlink_metadata().unwrap().file_type().is_symlink());

        std::fs::remove_file(linked).unwrap();
        std::fs::remove_file(outside).unwrap();
        assert!(cleanup_owned_capture(&lease));
        drop(lease);
        assert!(!directory.exists());
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unconfirmed_stop_keeps_the_process_owner_for_a_retry() {
        let directory = create_capture_directory(
            std::env::temp_dir()
                .join(format!("permagent-audiocap-{}", uuid::Uuid::new_v4()))
                .to_str()
                .unwrap(),
        )
        .unwrap();
        let owner = create_capture_lease(&directory).unwrap();
        let capture = CaptureProcess {
            child: std::process::Command::new("/bin/sh")
                .args(["-c", "exec sleep 30"])
                .spawn()
                .unwrap(),
            readers: Vec::new(),
            directory,
        };
        let mut slot = None;
        let receipt = SystemAudioStopReceipt {
            unread_paths: Vec::new(),
            shutdown_confirmed: false,
            tail_complete: false,
            error: Some("synthetic unconfirmed stop".into()),
        };
        let returned = retain_capture_until_shutdown(&mut slot, capture, Ok(receipt)).unwrap();
        assert!(!returned.shutdown_confirmed);
        assert!(
            slot.is_some(),
            "the only process owner must survive an uncertain stop"
        );

        let mut retry = slot.take().unwrap();
        let stopped = retry.stop().unwrap();
        assert!(stopped.shutdown_confirmed);
        assert!(cleanup_owned_capture(&owner));
    }

    #[test]
    fn application_scope_is_explicit_and_cannot_include_parent() {
        let own = "ai.permagent.world-review-20261006";
        assert!(validate_source_scope(None, own).is_ok());
        assert!(validate_source_scope(Some("ai.permagent.record-practice-20261007"), own).is_ok());
        assert!(validate_source_scope(Some(own), own).is_err());
        for invalid in [
            "",
            "*",
            "com.apple.*",
            "com..apple",
            " com.apple.Safari",
            "com.apple.Safari\n",
        ] {
            assert!(
                validate_source_scope(Some(invalid), own).is_err(),
                "accepted {invalid:?}"
            );
        }
    }

    #[test]
    fn chunk_names_require_numeric_indices() {
        for name in ["sysaudio_0000.wav", "sysaudio_12000.wav"] {
            assert!(valid_chunk_name(Path::new(name)));
        }
        for name in ["sysaudio_.wav", "sysaudio_secret.wav", "sysaudio_1.wav.bak"] {
            assert!(!valid_chunk_name(Path::new(name)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn stop_waits_for_final_stdout_before_returning() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let directory = create_capture_directory(
            std::env::temp_dir()
                .join(format!("permagent-audiocap-{}", uuid::Uuid::new_v4()))
                .to_str()
                .unwrap(),
        )
        .unwrap();
        // A deterministic fake helper, no ScreenCaptureKit or permissions.
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                "trap 'printf tail; exit 0' TERM; printf 'ready\n'; while :; do :; done",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        output.read_line(&mut ready).unwrap();
        assert_eq!(ready, "ready\n");
        let tail_seen = Arc::new(AtomicBool::new(false));
        let observed = tail_seen.clone();
        let reader = std::thread::spawn(move || {
            let mut tail = String::new();
            output.read_to_string(&mut tail).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            observed.store(tail == "tail", Ordering::SeqCst);
        });
        let mut capture = CaptureProcess {
            child,
            readers: vec![reader],
            directory,
        };
        capture.stop().unwrap();
        assert!(tail_seen.load(Ordering::SeqCst));
        assert!(capture.child.try_wait().unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn failed_stop_receipt_keeps_owned_tail_after_draining_output() {
        let directory = create_capture_directory(
            std::env::temp_dir()
                .join(format!("permagent-audiocap-{}", uuid::Uuid::new_v4()))
                .to_str()
                .unwrap(),
        )
        .unwrap();
        let tail = directory.join("sysaudio_0000.wav");
        std::fs::write(&tail, b"synthetic WAV fixture").unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", "printf '%s\n' \"$1\"; exit 7", "capture-fixture"])
            .arg(&tail)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(7));
        let chunks = Arc::new(Mutex::new(BTreeSet::from([directory
            .join("different-capture")
            .join("sysaudio_0000.wav")])));
        let owned = chunks.clone();
        let owned_directory = directory.clone();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let path = PathBuf::from(line.unwrap());
                validate_chunk(&path, &owned_directory).unwrap();
                owned.lock().unwrap().insert(path);
            }
        });
        let mut capture = CaptureProcess {
            child,
            readers: vec![reader],
            directory,
        };
        let receipt = stop_capture_with_receipt(&mut capture, &chunks).unwrap();
        let error = receipt.error.unwrap();
        assert!(error.contains("exited unsuccessfully"), "{error}");
        assert!(error.contains('7'), "{error}");
        assert!(error.contains("final audio may be incomplete"), "{error}");
        assert_eq!(
            receipt.unread_paths,
            vec![tail.to_string_lossy().into_owned()]
        );
        assert!(capture.readers.is_empty());
        std::fs::remove_file(tail).unwrap();
    }

    #[test]
    fn capture_directory_is_exclusive_and_rejects_unowned_paths() {
        let requested =
            std::env::temp_dir().join(format!("permagent-audiocap-{}", uuid::Uuid::new_v4()));
        let directory = create_capture_directory(requested.to_str().unwrap()).unwrap();
        assert!(create_capture_directory(requested.to_str().unwrap()).is_err());
        let chunk = directory.join("sysaudio_0000.wav");
        std::fs::write(&chunk, b"test").unwrap();
        assert!(validate_chunk(&chunk, &directory).is_ok());
        assert!(validate_chunk(&chunk, &directory.join("other")).is_err());
        #[cfg(unix)]
        {
            let link = directory.join("sysaudio_0001.wav");
            std::os::unix::fs::symlink(&chunk, &link).unwrap();
            assert!(validate_chunk(&link, &directory).is_err());
            std::fs::remove_file(link).unwrap();
        }
        std::fs::remove_file(chunk).unwrap();
        std::fs::remove_dir(directory).unwrap();
        assert!(create_capture_directory("/var/permagent-audiocap-invalid").is_err());
    }
}
