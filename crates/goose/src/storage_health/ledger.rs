//! Where the clean-up lists live, how they are written, and what a row
//! remembers about the file it names.
//!
//! A list is the only record of what was moved out of the owner's folders.
//! Whoever changes one holds its lock from reading it to writing it.

use serde::{Deserialize, Serialize};
use std::fs::{File, Metadata, OpenOptions};
use std::path::{Path, PathBuf};

pub const FILE_CHANGED: &str = "This file has changed since the scan. Scan again.";
pub const FOLDER_CHANGED: &str = "This folder has changed since the scan. Scan again.";
pub const OLD_LIST: &str = "This list is from an older version of Permagent. Scan again.";

/// The folder of every clean-up list: `~/.permagent/automation/findings`, or
/// the same place inside the configured data folder. Resolve it where a
/// request or a scan starts and pass it on; nothing below reads it again.
pub fn findings_dir() -> PathBuf {
    crate::config::paths::Paths::in_state_dir("automation/findings")
}

/// Held from reading a list to writing it. It is a system lock on a file beside
/// the list, so the daemon and the command line exclude each other, and the
/// system releases it when a process dies. The lock file is never removed:
/// two holders could otherwise lock two different files.
///
/// This is the first lock. Whoever also needs what the owner kept takes that
/// lock second (`kept::open`), never the other way round: two requests could
/// otherwise wait for each other for ever. Nobody may take one of them twice.
pub struct ListLock {
    _file: File,
}

fn open_lock(dir: &Path, run_id: &str) -> std::io::Result<File> {
    if !super::scanner::valid_run_id(run_id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid run id",
        ));
    }
    open_lock_file(dir, &format!(".{run_id}.lock"))
}

fn open_lock_file(dir: &Path, name: &str) -> std::io::Result<File> {
    std::fs::create_dir_all(dir)?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))
}

/// Waits until the list is free. Call it on a blocking thread only: a clean-up
/// can hold a list for seconds.
pub fn lock_list(dir: &Path, run_id: &str) -> std::io::Result<ListLock> {
    lock(open_lock(dir, run_id)?)
}

/// The same for a file in this folder that is not a list.
pub(super) fn lock_beside_lists(dir: &Path, name: &str) -> std::io::Result<ListLock> {
    lock(open_lock_file(dir, name)?)
}

fn lock(file: File) -> std::io::Result<ListLock> {
    fs2::FileExt::lock_exclusive(&file)?;
    Ok(ListLock { _file: file })
}

/// `None` while somebody else holds the list.
pub fn try_lock_list(dir: &Path, run_id: &str) -> Option<ListLock> {
    let file = open_lock(dir, run_id).ok()?;
    fs2::FileExt::try_lock_exclusive(&file).ok()?;
    Some(ListLock { _file: file })
}

/// True when there is a list of this run and it can be read.
pub fn is_list(dir: &Path, run_id: &str) -> bool {
    std::fs::read(dir.join(format!("{run_id}.json")))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|list| list["run_id"] == run_id)
}

/// Writes the whole file or leaves the old one: a temporary file of its own in
/// the same folder, then a rename.
pub fn write_json(dir: &Path, file_name: &str, json: &str) -> Result<(), String> {
    use std::io::Write;
    let path = dir.join(file_name);
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut pending = tempfile::NamedTempFile::new_in(dir)?;
        pending.write_all(json.as_bytes())?;
        pending.as_file().sync_all()?;
        pending.persist(&path).map_err(|e| e.error)?;
        Ok(())
    };
    write().map_err(|e| format!("write {}: {e}", path.display()))
}

/// Saves rows an automation wrote itself. No scan stands behind them, so a list
/// the scanner made for the same run stays, with every decision in it.
pub fn save_unverified(dir: &Path, run_id: &str, list: &serde_json::Value) -> Result<(), String> {
    let _lock = lock_list(dir, run_id).map_err(|e| e.to_string())?;
    if super::scanner::validated_ledger_count(dir, run_id).is_some() {
        return Ok(());
    }
    let json = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    write_json(dir, &format!("{run_id}.json"), &json)
}

/// What the scan saw at a path. Only the scan fills it in: a value taken later
/// would vouch for whatever lies there by then.
///
/// The number of the volume is not part of it: it can change when the Mac
/// restarts, and every row would then be refused for ever. Another volume at
/// the same place is refused by `staging::with_staged`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub folder: bool,
    pub inode: u64,
    pub size: u64,
    /// Nanoseconds since 1970, as text: too large for a JavaScript number.
    pub modified_ns: String,
}

impl Identity {
    #[cfg(unix)]
    pub fn of(meta: &Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let modified = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        Some(Self {
            folder: meta.is_dir(),
            inode: meta.ino(),
            size: meta.len(),
            modified_ns: modified.to_string(),
        })
    }

    #[cfg(not(unix))]
    pub fn of(_meta: &Metadata) -> Option<Self> {
        None
    }

    pub fn matches(&self, now: &Metadata) -> bool {
        Self::of(now).is_some_and(|now| self.same_as(&now))
    }

    /// A folder is the same folder while its contents change; a file is the
    /// same only while its size and time are.
    pub fn same_as(&self, other: &Self) -> bool {
        self.folder == other.folder
            && self.inode == other.inode
            && (self.folder || (self.size == other.size && self.modified_ns == other.modified_ns))
    }
}

/// Why this path may not be moved on the word of an earlier scan. Rows without
/// an identity come from older lists: their files are refused, their folders
/// are judged by the other checks alone.
pub fn changed_since_scan(saved: Option<&Identity>, now: &Metadata) -> Option<&'static str> {
    match saved {
        Some(saved) if saved.matches(now) => None,
        None if now.is_dir() => None,
        None => Some(OLD_LIST),
        Some(_) if now.is_dir() => Some(FOLDER_CHANGED),
        Some(_) => Some(FILE_CHANGED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_has_one_holder_and_other_lists_stay_free() {
        let temp = tempfile::tempdir().unwrap();
        let held = lock_list(temp.path(), "run").unwrap();
        assert!(try_lock_list(temp.path(), "run").is_none());
        assert!(try_lock_list(temp.path(), "other").is_some());
        drop(held);
        assert!(try_lock_list(temp.path(), "run").is_some());
        assert!(lock_list(temp.path(), "../run").is_err());
    }

    #[test]
    fn writers_at_the_same_time_do_not_share_a_temporary_file() {
        let temp = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for n in 0..8 {
                let dir = temp.path();
                scope.spawn(move || {
                    for _ in 0..20 {
                        write_json(dir, "run.json", &format!("[{n}]")).unwrap();
                    }
                });
            }
        });
        let list = std::fs::read(temp.path().join("run.json")).unwrap();
        assert!(serde_json::from_slice::<Vec<u8>>(&list).is_ok());
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn rows_of_an_automation_never_replace_a_list_of_the_scanner() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("run.json");
        let scanned = r#"{"run_id":"run","validated":true,"findings":[]}"#;
        std::fs::write(&path, scanned).unwrap();
        let list = serde_json::json!({ "run_id": "run", "findings": [{ "id": "a" }] });
        save_unverified(temp.path(), "run", &list).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), scanned);
        save_unverified(temp.path(), "own", &list).unwrap();
        assert!(temp.path().join("own.json").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_the_same_only_while_place_size_and_time_are() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("film.mov");
        std::fs::write(&path, "first").unwrap();
        let meta = || std::fs::symlink_metadata(&path).unwrap();
        let time = meta().modified().unwrap();
        let set_time = |time| {
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(time).unwrap();
        };
        let seen = Identity::of(&meta());
        assert_eq!(changed_since_scan(seen.as_ref(), &meta()), None);
        assert_eq!(changed_since_scan(None, &meta()), Some(OLD_LIST));

        std::fs::write(&path, "longer").unwrap();
        set_time(time);
        assert_eq!(
            changed_since_scan(seen.as_ref(), &meta()),
            Some(FILE_CHANGED)
        );

        std::fs::write(&path, "other").unwrap();
        set_time(time + std::time::Duration::from_secs(1));
        assert_eq!(
            changed_since_scan(seen.as_ref(), &meta()),
            Some(FILE_CHANGED)
        );

        set_time(time);
        assert_eq!(changed_since_scan(seen.as_ref(), &meta()), None);
        std::fs::rename(&path, temp.path().join("kept.mov")).unwrap();
        std::fs::write(&path, "first").unwrap();
        set_time(time);
        assert_eq!(
            changed_since_scan(seen.as_ref(), &meta()),
            Some(FILE_CHANGED)
        );
    }

    /// A number that changes with a restart would refuse every row of every list.
    #[cfg(unix)]
    #[test]
    fn an_identity_does_not_depend_on_the_number_of_the_volume() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("film.mov");
        std::fs::write(&path, "film").unwrap();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let stored = serde_json::to_value(Identity::of(&meta).unwrap()).unwrap();
        let mut fields: Vec<_> = stored.as_object().unwrap().keys().cloned().collect();
        fields.sort();
        assert_eq!(fields, ["folder", "inode", "modified_ns", "size"]);
        let read: Identity = serde_json::from_value(stored).unwrap();
        assert!(read.matches(&meta));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_stays_the_same_while_its_contents_change() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cache");
        std::fs::create_dir(&path).unwrap();
        let meta = || std::fs::symlink_metadata(&path).unwrap();
        let seen = Identity::of(&meta());
        std::fs::write(path.join("new"), "content").unwrap();
        assert_eq!(changed_since_scan(seen.as_ref(), &meta()), None);
        assert_eq!(changed_since_scan(None, &meta()), None);
        std::fs::rename(&path, temp.path().join("old")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            changed_since_scan(seen.as_ref(), &meta()),
            Some(FOLDER_CHANGED)
        );
    }
}
