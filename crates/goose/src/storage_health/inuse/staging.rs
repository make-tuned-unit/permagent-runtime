//! Trash only a verified entry staged on the same volume. Native Trash will
//! record the staging path; callers retain the original path in the ledger.
//!
//! Every item waits under its own name (`waiting_name`) in a private folder, so
//! it can be recognised in the Trash and names cannot collide. A note beside it
//! says where the item belongs, for the case that the process ends in between.
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// The folders and names one clean-up works with.
pub struct Waiting<'a> {
    pub home: &'a Path,
    /// Permagent's data folder. The waiting folder lies in it and must be on
    /// the volume of the item: a move across volumes would be a copy.
    pub data: &'a Path,
    pub run: &'a str,
    pub id: &'a str,
}

#[derive(Serialize, Deserialize)]
struct Origin {
    path: PathBuf,
    inode: u64,
}

/// Something an interrupted clean-up left in the waiting folder and that could
/// not go back to its place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stranded {
    pub waiting_path: String,
    /// Absent for items left by versions that wrote no note.
    pub original_path: Option<String>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The name an item has while it waits, and so in the Trash. A name that begins
/// with a dot is hidden there, and the owner could not find the item again.
/// The note beside the folder keeps the real name.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn waiting_name(name: &std::ffi::OsStr) -> &std::ffi::OsStr {
    use std::os::unix::ffi::OsStrExt;
    let mut visible = name.as_bytes();
    while let Some(rest) = visible.strip_prefix(b".") {
        visible = rest;
    }
    if visible.is_empty() {
        return std::ffi::OsStr::new("item");
    }
    std::ffi::OsStr::from_bytes(visible)
}

/// The data folder with the folders above it resolved, because `/tmp` and
/// `/var` are links. The data folder itself and all below it may not be links;
/// `directory` refuses them.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn resolved(data: &Path) -> Result<PathBuf, String> {
    let above = data.parent().ok_or("Missing data folder")?;
    let name = data.file_name().ok_or("Missing data folder")?;
    Ok(above.canonicalize().map_err(|e| e.to_string())?.join(name))
}

/// Inside the data folder: one folder for each list with waiting items.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const WAITING_PLACE: &str = "automation/trash-staging";

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn waiting_folder(data: &Path, run: &str) -> Result<PathBuf, String> {
    Ok(resolved(data)?.join(WAITING_PLACE).join(safe_name(run)))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn directory(path: &Path) -> Result<std::fs::File, String> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let mut parent = std::fs::File::open("/").map_err(|e| e.to_string())?;
    for component in path.components() {
        match component {
            Component::RootDir => continue,
            Component::Normal(name) => {
                let name = CString::new(name.as_bytes()).map_err(|e| e.to_string())?;
                // SAFETY: valid descriptor/name; each ancestor is opened without
                // following links, so an ancestor substitution cannot redirect us.
                let fd = unsafe {
                    libc::openat(
                        parent.as_raw_fd(),
                        name.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                parent = unsafe { std::fs::File::from_raw_fd(fd) };
            }
            _ => return Err("Non-normal staging path".into()),
        }
    }
    Ok(parent)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn rename_exclusive(
    from: &std::fs::File,
    name: &std::ffi::CStr,
    to: &std::fs::File,
    dest: &std::ffi::CStr,
) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    // No replacement, including during rollback. Never overwrite a new entry
    // a concurrent writer installed at the original location.
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            from.as_raw_fd(),
            name.as_ptr(),
            to.as_raw_fd(),
            dest.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            from.as_raw_fd(),
            name.as_ptr(),
            to.as_raw_fd(),
            dest.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

/// `before_rename` supplies the deterministic race barrier used by acceptance 6.
/// Production supplies an empty closure. The caller validates scanner scope;
/// this layer independently checks resolved-parent containment at rename time.
/// A final-entry substitution moves only that entry, never a symlink's target.
/// Staged dev/ino mismatch, or for a file another size or time, triggers a
/// no-overwrite rollback, never Trash. If a concurrent writer occupies the
/// rollback path, retain the staged entry with its note and report its
/// location. This is not an unconditional no-op: the substituted entry is
/// briefly staged, and hostile same-user directory renames cannot be
/// transactionally excluded by advisory Cargo locks or Unix pathname APIs.
///
/// The caller holds the lock of the list: `put_back` takes everything it finds
/// in the waiting folder for a leftover.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn with_staged<T>(
    waiting: &Waiting<'_>,
    source: &Path,
    expected: &std::fs::Metadata,
    before_rename: impl FnOnce(),
    trash: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    use crate::storage_health::ledger::{write_json, Identity};
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let parent = source.parent().ok_or("Missing source parent")?;
    let allowed_parent = parent.canonicalize().map_err(|e| e.to_string())?;
    let cursor_root = std::env::temp_dir()
        .canonicalize()
        .ok()
        .map(|p| p.join("cursor-sandbox-cache"));
    if !allowed_parent.starts_with(waiting.home)
        && !cursor_root
            .as_ref()
            .is_some_and(|p| allowed_parent.starts_with(p))
    {
        return Err("Resolved parent is outside allowed cleanup roots".into());
    }
    if allowed_parent != parent {
        return Err("Resolved parent changed outside allowed cleanup roots".into());
    }
    let source_dir = directory(parent)?;
    let name = source.file_name().ok_or("Missing source name")?;
    let source_name = CString::new(name.as_bytes()).map_err(|e| e.to_string())?;
    let staged_name = CString::new(waiting_name(name).as_bytes()).map_err(|e| e.to_string())?;
    if waiting.run.is_empty() {
        return Err("Missing staging run identity".into());
    }
    let base = waiting_folder(waiting.data, waiting.run)?;
    let mut folders: Vec<&Path> = base.ancestors().take(4).collect();
    folders.reverse();
    for folder in folders {
        match std::fs::DirBuilder::new().mode(0o700).create(folder) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.to_string()),
        }
        let opened = directory(folder)?;
        let metadata = opened.metadata().map_err(|e| e.to_string())?;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
            return Err(
                "Staging directory must be owned by this user and not writable by others".into(),
            );
        }
    }
    let staging = tempfile::Builder::new()
        .prefix(&format!("{}-", safe_name(waiting.id)))
        .tempdir_in(&base)
        .map_err(|e| e.to_string())?;
    let stage_dir = directory(staging.path())?;
    if stage_dir.metadata().map_err(|e| e.to_string())?.dev() != expected.dev() {
        return Err("Staging is on a different volume; cleanup skipped".into());
    }
    before_rename();
    // Validate the resolved parent again immediately before rename. openat's
    // anchored fd closes the later pathname-symlink window as well.
    if parent.canonicalize().map_err(|e| e.to_string())? != allowed_parent {
        return Err("Resolved parent changed outside allowed cleanup roots".into());
    }
    let current_parent = directory(parent)?.metadata().map_err(|e| e.to_string())?;
    let opened_parent = source_dir.metadata().map_err(|e| e.to_string())?;
    if current_parent.dev() != opened_parent.dev() || current_parent.ino() != opened_parent.ino() {
        return Err("Source parent identity changed".into());
    }
    let origin = serde_json::to_string(&Origin {
        path: source.to_path_buf(),
        inode: expected.ino(),
    })
    .map_err(|e| e.to_string())?;
    let note = staging.path().with_extension("json");
    let note_name = note.file_name().and_then(|n| n.to_str());
    write_json(&base, note_name.ok_or("Missing note name")?, &origin)?;
    if let Err(error) = rename_exclusive(&source_dir, &source_name, &stage_dir, &staged_name) {
        let _ = std::fs::remove_file(&note);
        return Err(error);
    }
    // Keep the private directory on failure: TempDir drop must never delete a
    // substituted item or a verified item that native Trash failed to move.
    let staging = staging.keep();
    let staged = staging.join(waiting_name(name));
    let result = (|| {
        let actual = std::fs::symlink_metadata(&staged).map_err(|e| e.to_string())?;
        let same = Identity::of(expected).is_some_and(|before| before.matches(&actual));
        if !same || actual.file_type().is_symlink() {
            return Err("Path changed between validation and staging; nothing trashed".into());
        }
        trash(&staged)
    })();
    if let Err(reason) = &result {
        if let Err(restore) = rename_exclusive(&stage_dir, &staged_name, &source_dir, &source_name)
        {
            return Err(format!(
                "{reason}. It could not go back to its place ({restore}). It lies in {}",
                staged.display()
            ));
        }
    }
    let _ = std::fs::remove_file(&note);
    let _ = std::fs::remove_dir(staging);
    result
}

/// True when the waiting folder of this list exists: a clean-up runs right now,
/// has just ended, or was interrupted.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn may_be_waiting(data: &Path, run: &str) -> bool {
    waiting_folder(data, run).is_ok_and(|folder| folder.is_dir())
}

/// Returns what an interrupted clean-up left behind to its place, and lists
/// what could not go back because the place is taken, gone or unknown. Never
/// overwrites, and removes nothing but empty folders and their notes. Hold the
/// lock of the list.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn put_back(data: &Path, run: &str) -> Vec<Stranded> {
    put_back_and_count(data, run).1
}

/// Does `put_back` for every list, for the start of the daemon: otherwise an
/// item would wait until somebody opens the very list it was taken from. What
/// belongs to no list that can be read stays as it is. It waits for the lock of
/// each list, so it needs a thread of its own.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn put_back_all(data: &Path, lists: &Path) {
    use crate::storage_health::ledger;
    let folders = resolved(data)
        .ok()
        .and_then(|data| std::fs::read_dir(data.join(WAITING_PLACE)).ok());
    for folder in folders.into_iter().flatten().flatten() {
        if !folder.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let name = folder.file_name();
        let Some(run) = name.to_str().filter(|run| ledger::is_list(lists, run)) else {
            log_without_list(&folder.path());
            continue;
        };
        match ledger::lock_list(lists, run) {
            // It can have been deleted while this waited for the lock.
            Ok(_lock) if !ledger::is_list(lists, run) => log_without_list(&folder.path()),
            Ok(_lock) => {
                let (returned, stranded) = put_back_and_count(data, run);
                tracing::info!(
                    target: "storage_cleanup",
                    run,
                    returned,
                    still_waiting = stranded.len(),
                    "put back what an interrupted clean-up had taken"
                );
            }
            Err(error) => {
                tracing::warn!(target: "storage_cleanup", run, %error, "waiting items were left")
            }
        }
    }
}

/// Nobody can open the list these items came from, but they are the owner's.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn log_without_list(folder: &Path) {
    let items: usize = entries(folder).iter().map(|item| entries(item).len()).sum();
    if items > 0 {
        tracing::warn!(
            target: "storage_cleanup",
            folder = %folder.display(),
            items,
            "items of a clean-up wait here, and their list cannot be read"
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn entries(folder: &Path) -> Vec<PathBuf> {
    let found = std::fs::read_dir(folder).into_iter().flatten().flatten();
    found
        .map(|entry| entry.path())
        // Finder leaves this file in every folder somebody looks into.
        .filter(|path| !path.ends_with(".DS_Store"))
        .collect()
}

/// How many items went back, and those that did not.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn put_back_and_count(data: &Path, run: &str) -> (usize, Vec<Stranded>) {
    let mut returned_items = 0;
    let mut stranded = Vec::new();
    let Ok(base) = waiting_folder(data, run) else {
        return (returned_items, stranded);
    };
    for folder in entries(&base) {
        if !std::fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        let note = folder.with_extension("json");
        let origin = std::fs::read(&note)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Origin>(&bytes).ok());
        for item in entries(&folder) {
            let returned = origin
                .as_ref()
                .is_some_and(|origin| return_item(&folder, &item, origin).is_ok());
            if returned {
                returned_items += 1;
            } else {
                stranded.push(Stranded {
                    waiting_path: item.to_string_lossy().into_owned(),
                    original_path: origin
                        .as_ref()
                        .map(|origin| origin.path.to_string_lossy().into_owned()),
                });
            }
        }
        // Fails while anything is left in the folder; the note stays with it.
        if std::fs::remove_dir(&folder).is_ok() {
            let _ = std::fs::remove_file(&note);
        }
    }
    let _ = std::fs::remove_dir(&base);
    (returned_items, stranded)
}

/// The device number is not compared: it can change when the Mac restarts, and
/// this is the first thing that happens after a restart.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn return_item(folder: &Path, item: &Path, origin: &Origin) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let parent = origin.path.parent().ok_or("Missing source parent")?;
    let name = origin.path.file_name().ok_or("Missing source name")?;
    let found = std::fs::symlink_metadata(item).map_err(|e| e.to_string())?;
    let staged = waiting_name(name);
    if item.file_name() != Some(staged) || found.ino() != origin.inode {
        return Err("Not the item of the note".into());
    }
    let staged = std::ffi::CString::new(staged.as_bytes()).map_err(|e| e.to_string())?;
    let name = std::ffi::CString::new(name.as_bytes()).map_err(|e| e.to_string())?;
    rename_exclusive(&directory(folder)?, &staged, &directory(parent)?, &name)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn with_staged<T>(
    _: &Waiting<'_>,
    _: &Path,
    _: &std::fs::Metadata,
    _: impl FnOnce(),
    _: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    Err("Verified atomic Trash staging is unsupported on this platform".into())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn may_be_waiting(_: &Path, _: &str) -> bool {
    false
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn put_back(_: &Path, _: &str) -> Vec<Stranded> {
    Vec::new()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn put_back_all(_: &Path, _: &Path) {}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    fn waiting<'a>(home: &'a Path, data: &'a Path) -> Waiting<'a> {
        Waiting {
            home,
            data,
            run: "run",
            id: "id",
        }
    }

    #[test]
    fn acceptance_6_final_entry_symlink_swap_is_restored_without_trashing_outside_data() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        std::fs::create_dir(home.join("Downloads")).unwrap();
        let source = home.join("Downloads/item");
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("private");
        std::fs::write(&victim, "outside roots").unwrap();
        std::fs::write(&source, "expected").unwrap();
        let expected = std::fs::symlink_metadata(&source).unwrap();
        let result = with_staged(
            &waiting(&home, &home.join(".permagent")),
            &source,
            &expected,
            || {
                std::fs::rename(&source, home.join("Downloads/saved")).unwrap();
                std::os::unix::fs::symlink(&victim, &source).unwrap();
            },
            |_| -> Result<(), String> { panic!("substitution must not reach Trash") },
        );
        assert!(result
            .unwrap_err()
            .contains("Path changed between validation and staging"));
        assert!(std::fs::symlink_metadata(&source)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(victim).unwrap(), "outside roots");
        assert_eq!(
            std::fs::read_to_string(home.join("Downloads/saved")).unwrap(),
            "expected"
        );
    }

    #[test]
    fn acceptance_6_parent_symlink_swap_cannot_move_outside_entry() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        std::fs::create_dir(home.join("Downloads")).unwrap();
        let source = home.join("Downloads/item");
        std::fs::write(&source, "expected").unwrap();
        let expected = std::fs::symlink_metadata(&source).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("item"), "outside roots").unwrap();
        let result = with_staged(
            &waiting(&home, &home.join(".permagent")),
            &source,
            &expected,
            || {
                std::fs::rename(home.join("Downloads"), home.join("saved")).unwrap();
                std::os::unix::fs::symlink(outside.path(), home.join("Downloads")).unwrap();
            },
            |_| -> Result<(), String> { panic!("parent substitution must not reach Trash") },
        );
        assert!(result.unwrap_err().contains("Resolved parent changed"));
        assert_eq!(
            std::fs::read_to_string(outside.path().join("item")).unwrap(),
            "outside roots"
        );
    }

    /// A temporary home with one download, and the data folder inside it.
    fn download(name: &str) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        std::fs::create_dir(home.join("Downloads")).unwrap();
        let source = home.join("Downloads").join(name);
        std::fs::write(&source, "the owner's").unwrap();
        let data = home.join(".permagent");
        (dir, home, data, source)
    }

    /// The process ends while the item is in the waiting folder.
    fn interrupt(home: &Path, data: &Path, source: &Path) {
        interrupt_run("run", home, data, source);
    }

    fn interrupt_run(run: &str, home: &Path, data: &Path, source: &Path) {
        let expected = std::fs::symlink_metadata(source).unwrap();
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_staged(
                &Waiting {
                    run,
                    ..waiting(home, data)
                },
                source,
                &expected,
                || {},
                |_| -> Result<(), String> { panic!("the process ends here") },
            )
        }));
        assert!(ended.is_err());
        assert!(!source.exists());
    }

    #[test]
    fn the_trash_receives_the_item_under_its_own_name() {
        let (_dir, home, data, source) = download("My \"film\" (1).mov");
        let expected = std::fs::symlink_metadata(&source).unwrap();
        with_staged(
            &waiting(&home, &data),
            &source,
            &expected,
            || {},
            |staged| {
                assert_eq!(staged.file_name(), source.file_name());
                std::fs::remove_file(staged).map_err(|e| e.to_string())
            },
        )
        .unwrap();
        assert!(!source.exists());
        assert_eq!(put_back(&data, "run"), Vec::new());
        assert!(!may_be_waiting(&data, "run"), "nothing is left behind");
    }

    #[test]
    fn a_waiting_name_is_never_hidden() {
        for (name, waits_as) in [
            (".npm", "npm"),
            ("..fingerprint", "fingerprint"),
            ("...", "item"),
            ("film.mov", "film.mov"),
            ("My film (1).tar.gz", "My film (1).tar.gz"),
        ] {
            assert_eq!(waiting_name(name.as_ref()), waits_as, "{name}");
        }
    }

    #[test]
    fn a_hidden_item_waits_visibly_and_goes_back_under_its_real_name() {
        let (_dir, home, data, source) = download(".npm");
        let expected = std::fs::symlink_metadata(&source).unwrap();
        let result = with_staged(
            &waiting(&home, &data),
            &source,
            &expected,
            || {},
            |staged| -> Result<(), String> {
                assert!(staged.ends_with("npm"), "{}", staged.display());
                Err("No Trash".into())
            },
        );
        assert_eq!(result.unwrap_err(), "No Trash");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "the owner's");

        interrupt(&home, &data, &source);
        std::fs::write(&source, "a new file").unwrap();
        let left = put_back(&data, "run");
        assert_eq!(left.len(), 1);
        assert!(left[0].waiting_path.ends_with("/npm"), "{left:?}");
        assert_eq!(left[0].original_path.as_deref(), source.to_str());
        std::fs::remove_file(&source).unwrap();
        assert_eq!(put_back(&data, "run"), Vec::new());
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "the owner's");
        assert!(!home.join("Downloads/npm").exists());
    }

    #[test]
    fn a_file_rewritten_just_before_the_move_goes_back() {
        let (_dir, home, data, source) = download("notes.zip");
        let expected = std::fs::symlink_metadata(&source).unwrap();
        let result = with_staged(
            &waiting(&home, &data),
            &source,
            &expected,
            || std::fs::write(&source, "rewritten in place").unwrap(),
            |_| -> Result<(), String> { panic!("a changed file must not reach the Trash") },
        );
        assert!(result.unwrap_err().contains("nothing trashed"));
        assert_eq!(
            std::fs::read_to_string(&source).unwrap(),
            "rewritten in place"
        );
    }

    #[test]
    fn an_item_that_cannot_go_back_is_named_with_the_place_where_it_lies() {
        let (_dir, home, data, source) = download("film.mov");
        let expected = std::fs::symlink_metadata(&source).unwrap();
        let error = with_staged(
            &waiting(&home, &data),
            &source,
            &expected,
            || {},
            |_| -> Result<(), String> {
                std::fs::write(&source, "a new file").unwrap();
                Err("No Trash".into())
            },
        )
        .unwrap_err();
        let left = put_back(&data, "run");
        assert_eq!(left.len(), 1);
        assert!(error.contains("It could not go back to its place"));
        assert!(error.contains(&left[0].waiting_path), "{error}");
    }

    #[test]
    fn an_interrupted_clean_up_goes_back_to_its_free_place() {
        let (_dir, home, data, source) = download("film.mov");
        interrupt(&home, &data, &source);
        assert!(may_be_waiting(&data, "run"));
        assert_eq!(put_back(&data, "run"), Vec::new());
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "the owner's");
        assert!(!may_be_waiting(&data, "run"));
    }

    #[test]
    fn an_interrupted_clean_up_never_overwrites_a_taken_place() {
        let (_dir, home, data, source) = download("film.mov");
        interrupt(&home, &data, &source);
        std::fs::write(&source, "a new file").unwrap();
        let left = put_back(&data, "run");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].original_path.as_deref(), source.to_str());
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "a new file");
        assert_eq!(
            std::fs::read_to_string(&left[0].waiting_path).unwrap(),
            "the owner's"
        );

        std::fs::rename(&source, home.join("Downloads/new.mov")).unwrap();
        assert_eq!(put_back(&data, "run"), Vec::new());
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "the owner's");
    }

    #[test]
    fn an_item_without_a_note_is_shown_and_stays() {
        let (_dir, _home, data, _source) = download("film.mov");
        let folder = data.join("automation/trash-staging/run/old-1");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("item"), "from an older version").unwrap();
        let left = put_back(&data, "run");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].original_path, None);
        assert!(Path::new(&left[0].waiting_path).is_file());
    }

    fn write_lists(lists: &Path, runs: &[&str]) {
        std::fs::create_dir_all(lists).unwrap();
        for run in runs {
            let list = format!(r#"{{"run_id":"{run}","findings":[]}}"#);
            std::fs::write(lists.join(format!("{run}.json")), list).unwrap();
        }
    }

    #[test]
    fn the_start_returns_the_items_of_every_list_and_touches_nothing_else() {
        let (_dir, home, data, film) = download("film.mov");
        let lists = home.join("lists");
        put_back_all(&data, &lists);
        assert!(!data.exists() && !lists.exists(), "a look, and no more");

        write_lists(&lists, &["a", "b"]);
        std::fs::write(lists.join("damaged.json"), "{").unwrap();
        let [letter, taken, listless, damaged] =
            ["letter.zip", "notes.pdf", "listless.iso", "damaged.iso"].map(|name| {
                let path = home.join("Downloads").join(name);
                std::fs::write(&path, "the owner's").unwrap();
                path
            });
        for (run, source) in [
            ("a", &film),
            ("b", &letter),
            ("b", &taken),
            ("gone", &listless),
            ("damaged", &damaged),
        ] {
            interrupt_run(run, &home, &data, source);
        }
        std::fs::write(&taken, "a new file").unwrap();
        let odd = data.join(WAITING_PLACE).join("a/odd-1");
        std::fs::create_dir(&odd).unwrap();
        std::fs::write(odd.join("item"), "whose is it").unwrap();
        std::fs::write(odd.with_extension("json"), "{").unwrap();

        put_back_all(&data, &lists);
        for source in [&film, &letter] {
            assert_eq!(std::fs::read_to_string(source).unwrap(), "the owner's");
        }
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "a new file");
        let left = put_back(&data, "b");
        assert_eq!(left.len(), 1, "shown when its list is opened");
        assert_eq!(left[0].original_path.as_deref(), taken.to_str());
        assert!(odd.join("item").is_file() && odd.with_extension("json").is_file());
        for (run, source) in [("gone", &listless), ("damaged", &damaged)] {
            assert!(!source.exists());
            assert!(may_be_waiting(&data, run));
        }
    }

    #[test]
    fn the_start_waits_for_a_clean_up_that_still_runs() {
        let (_dir, home, data, film) = download("film.mov");
        let lists = home.join("lists");
        write_lists(&lists, &["run"]);
        interrupt(&home, &data, &film);
        let running = crate::storage_health::ledger::lock_list(&lists, "run").unwrap();
        std::thread::scope(|scope| {
            let start = scope.spawn(|| put_back_all(&data, &lists));
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!film.exists());
            drop(running);
            start.join().unwrap();
        });
        assert!(film.is_file());
    }
}
