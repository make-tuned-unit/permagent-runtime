//! What the owner decided to keep, for every list and for every later scan.
//!
//! It is one small file beside the lists. Its lock is the second one: whoever
//! also needs a list takes the lock of that list first (`ledger::ListLock`),
//! and nobody takes one of them twice.

use super::ledger::{lock_beside_lists, write_json, Identity, ListLock};
use serde::{Deserialize, Serialize};
use std::fs::Metadata;
use std::io::ErrorKind;
use std::path::Path;

/// Run ids have no dots, so no list and no lock of a list has these names.
const FILE: &str = ".kept.json";
const LOCK: &str = ".kept.json.lock";

const KEPT: &str = "You decided to keep this.";
const INSIDE: &str = "This lies in a folder you decided to keep.";
const AROUND: &str = "This folder contains something you decided to keep.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptItem {
    pub path: String,
    pub identity: Identity,
    /// The type of the row, for example `stale_file`.
    pub kind: String,
    pub kept_at: String,
}

#[derive(Serialize, Deserialize)]
struct KeptFile {
    kept: Vec<KeptItem>,
}

impl KeptItem {
    /// Remembers what lies at the path when the owner decides. If nothing does,
    /// for example because a drive is not connected, it is what the scan saw.
    /// `None` when there is neither, or when the path does not name one place:
    /// an empty path would protect every file.
    pub fn new(path: &str, kind: &str, scanned: Option<&Identity>, kept_at: &str) -> Option<Self> {
        if !Path::new(path).is_absolute() {
            return None;
        }
        let now = std::fs::symlink_metadata(path).ok();
        let identity = now.as_ref().and_then(Identity::of);
        Some(Self {
            path: path.into(),
            identity: identity.or_else(|| scanned.cloned())?,
            kind: kind.into(),
            kept_at: kept_at.into(),
        })
    }

    /// True while the unchanged file, or the same folder, lies there. A place
    /// that cannot be looked at counts too: nobody knows, so it stays.
    pub fn holds(&self) -> bool {
        match std::fs::symlink_metadata(&self.path) {
            Ok(now) => self.identity.matches(&now),
            Err(error) => error.kind() != ErrorKind::NotFound,
        }
    }

    /// True when `found`, read at some path, is this item. The path can be
    /// spelled another way: a disk may not tell `Film.mov` from `film.mov`.
    fn is(&self, found: Option<&Metadata>) -> bool {
        found.is_some_and(|found| self.identity.matches(found)) && self.holds()
    }

    /// A drive that is not connected takes the folder above along, so an item
    /// on it is not gone.
    fn is_gone(&self) -> bool {
        let path = Path::new(&self.path);
        let missing =
            std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound);
        missing
            && path
                .parent()
                .is_some_and(|above| std::fs::read_dir(above).is_ok())
    }
}

/// Why a decision about `kept` also holds for `path`: it is the same path, or
/// one lies in the other.
pub fn relation(path: &Path, kept: &Path) -> Option<&'static str> {
    if path == kept {
        Some(KEPT)
    } else if path.starts_with(kept) {
        Some(INSIDE)
    } else if kept.starts_with(path) {
        Some(AROUND)
    } else {
        None
    }
}

/// Why a path stays because of something the owner kept in any list. A kept
/// file that has changed is offered again, but a folder around it still stays:
/// nobody has asked the owner about the file in it.
pub fn reason(kept: &[KeptItem], path: &Path) -> Option<&'static str> {
    let found = std::fs::symlink_metadata(path).ok();
    kept.iter().find_map(|item| {
        if item.is(found.as_ref()) {
            return Some(KEPT);
        }
        let place = Path::new(&item.path);
        let why = relation(path, place)?;
        let stays = item.holds() || (why == AROUND && place.symlink_metadata().is_ok());
        stays.then_some(why)
    })
}

fn has_one_name(found: &Metadata) -> bool {
    #[cfg(unix)]
    let names = std::os::unix::fs::MetadataExt::nlink(found);
    #[cfg(not(unix))]
    let names = 1;
    // For a folder the number counts something else.
    found.is_dir() || names == 1
}

/// The owner decides again about what lies at `path`, however it was spelled
/// when they decided to keep it. A file with several names (hard links) is
/// forgotten only by its path: another name of it may be kept as well, and that
/// is a decision of its own.
pub fn forget(kept: &mut Vec<KeptItem>, path: &str) {
    let found = std::fs::symlink_metadata(path).ok().filter(has_one_name);
    kept.retain(|item| item.path != path && !item.is(found.as_ref()));
}

/// No file means that nothing was kept yet. A file that cannot be read is an
/// error, and whoever gets it may not go on as if nothing was kept.
pub fn read(dir: &Path) -> Result<Vec<KeptItem>, String> {
    let path = dir.join(FILE);
    let parsed = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<KeptFile>(&bytes).map_err(|e| e.to_string()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => Err(error.to_string()),
    };
    parsed.map(|file| file.kept).map_err(|error| {
        tracing::error!("Kept items at {} cannot be read: {error}", path.display());
        format!(
            "the file with what you decided to keep cannot be read: {}",
            path.display()
        )
    })
}

/// The kept items, and nobody can add one as long as this lives.
pub struct Kept {
    pub items: Vec<KeptItem>,
    _lock: ListLock,
}

/// Waits for the lock: call it on a blocking thread, and after the lock of the
/// list if you need both.
pub fn open(dir: &Path) -> Result<Kept, String> {
    let lock = lock_beside_lists(dir, LOCK)
        .map_err(|e| format!("the file with what you decided to keep cannot be locked: {e}"))?;
    Ok(Kept {
        items: read(dir)?,
        _lock: lock,
    })
}

fn write(dir: &Path, kept: Vec<KeptItem>) -> Result<(), String> {
    let json = serde_json::to_string_pretty(&KeptFile { kept }).map_err(|e| e.to_string())?;
    write_json(dir, FILE, &json)
}

/// Changes the kept items together with the list the decision was made in: both
/// or none. The caller holds the lock of that list.
pub fn change(
    dir: &Path,
    edit: impl FnOnce(&mut Vec<KeptItem>),
    save_list: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let kept = open(dir)?;
    let mut items = kept.items.clone();
    edit(&mut items);
    let changed = items != kept.items;
    if changed {
        write(dir, items)?;
    }
    let saved = save_list();
    if saved.is_err() && changed {
        if let Err(error) = write(dir, kept.items) {
            tracing::error!("Kept items could not be set back: {error}");
        }
    }
    saved
}

/// The kept items for a new scan. Those whose path is gone are dropped here.
pub(super) fn for_scan(dir: &Path) -> Result<Vec<KeptItem>, String> {
    let kept = read(dir)?;
    if !kept.iter().any(KeptItem::is_gone) {
        return Ok(kept);
    }
    let mut kept = open(dir)?;
    kept.items.retain(|item| !item.is_gone());
    if let Err(error) = write(dir, kept.items.clone()) {
        tracing::warn!("Kept items whose path is gone were not dropped: {error}");
    }
    Ok(kept.items)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn item(path: &Path) -> KeptItem {
        KeptItem::new(path.to_str().unwrap(), "stale_file", None, "today").unwrap()
    }
    fn keep(dir: &Path, path: &Path) {
        change(dir, |items| items.push(item(path)), || Ok(())).unwrap();
    }
    /// A temporary folder for the lists, and one with a file for the owner.
    fn desk() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let lists = temp.path().join("lists");
        let file = temp.path().join("drive/film.mov");
        std::fs::create_dir(temp.path().join("drive")).unwrap();
        std::fs::write(&file, "film").unwrap();
        (temp, lists, file)
    }

    #[test]
    fn a_kept_file_protects_its_path_until_it_changes_and_the_folder_around_it_for_longer() {
        let (_temp, _, file) = desk();
        let folder = file.parent().unwrap();
        let kept = [item(&file)];
        assert_eq!(reason(&kept, &file), Some(KEPT));
        assert_eq!(reason(&kept, folder), Some(AROUND));
        assert_eq!(reason(&kept, &folder.join("other.mov")), None);

        std::fs::write(&file, "another film").unwrap();
        assert_eq!(reason(&kept, &file), None, "offered again");
        assert_eq!(reason(&kept, folder), Some(AROUND));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(reason(&kept, folder), None);
    }

    #[test]
    fn a_kept_folder_protects_what_is_in_it_until_another_folder_takes_its_place() {
        let (_temp, _, file) = desk();
        let folder = file.parent().unwrap();
        let kept = [item(folder)];
        std::fs::write(folder.join("new.mov"), "new").unwrap();
        assert_eq!(reason(&kept, folder), Some(KEPT));
        assert_eq!(reason(&kept, &file), Some(INSIDE));

        std::fs::rename(folder, folder.with_extension("old")).unwrap();
        std::fs::create_dir(folder).unwrap();
        assert_eq!(reason(&kept, folder), None);
        assert_eq!(reason(&kept, &file), None);
    }

    #[test]
    fn a_kept_file_is_protected_and_forgotten_however_it_is_spelled() {
        let (temp, _, file) = desk();
        // Not every disk ignores case. A way through a linked folder is another
        // spelling on each of them.
        let linked = temp.path().join("linked");
        std::os::unix::fs::symlink(file.parent().unwrap(), &linked).unwrap();
        let other = linked.join("film.mov");
        let mut kept = vec![item(&file)];
        assert_eq!(reason(&kept, &other), Some(KEPT));

        forget(&mut kept, other.to_str().unwrap());
        assert!(kept.is_empty());
    }

    #[test]
    fn deciding_again_on_one_name_of_a_file_leaves_its_other_name_kept() {
        let (temp, _, file) = desk();
        let other = temp.path().join("other name.mov");
        std::fs::hard_link(&file, &other).unwrap();
        let mut kept = vec![item(&file), item(&other)];

        forget(&mut kept, other.to_str().unwrap());
        assert_eq!(kept, [item(&file)]);
    }

    #[test]
    fn only_a_path_that_names_one_place_is_remembered() {
        let (_temp, _, file) = desk();
        let seen = item(&file).identity;
        assert_eq!(KeptItem::new("", "stale_file", Some(&seen), "today"), None);
        assert_eq!(KeptItem::new("film", "stale_file", Some(&seen), ""), None);
        std::fs::remove_file(&file).unwrap();
        let path = file.to_str().unwrap();
        assert_eq!(KeptItem::new(path, "stale_file", None, "today"), None);
        let away = KeptItem::new(path, "stale_file", Some(&seen), "today").unwrap();
        assert_eq!(away.identity, seen, "what the scan saw");
    }

    #[test]
    fn items_kept_at_the_same_time_are_all_stored() {
        let (temp, lists, _) = desk();
        let lists = &lists;
        let paths: Vec<_> = (0..8).map(|n| temp.path().join(n.to_string())).collect();
        std::thread::scope(|scope| {
            for path in &paths {
                std::fs::write(path, "content").unwrap();
                scope.spawn(move || keep(lists, path));
            }
        });
        let kept = read(lists).unwrap();
        assert_eq!(kept.len(), paths.len());
        assert!(paths.iter().all(|path| reason(&kept, path) == Some(KEPT)));
    }

    #[test]
    fn a_list_that_cannot_be_saved_leaves_the_kept_items_as_they_were() {
        let (temp, lists, file) = desk();
        let folder = temp.path().join("drive");
        keep(&lists, &file);
        let before = std::fs::read(lists.join(FILE)).unwrap();
        let failed = change(
            &lists,
            |items| items.push(item(&folder)),
            || Err("disk full".into()),
        );
        assert_eq!(failed, Err("disk full".to_string()));
        assert_eq!(std::fs::read(lists.join(FILE)).unwrap(), before);
    }

    #[test]
    fn a_damaged_file_is_an_error_and_stays_as_it_is() {
        let (_temp, lists, file) = desk();
        assert_eq!(read(&lists), Ok(Vec::new()), "nothing was kept yet");
        std::fs::create_dir(&lists).unwrap();
        std::fs::write(lists.join(FILE), "{").unwrap();
        for result in [
            read(&lists).map(|_| ()),
            open(&lists).map(|_| ()),
            for_scan(&lists).map(|_| ()),
            change(&lists, |items| items.push(item(&file)), || Ok(())),
        ] {
            let error = result.unwrap_err();
            assert!(error.contains("cannot be read"), "{error}");
            assert!(error.contains(FILE), "{error}");
        }
        assert_eq!(std::fs::read(lists.join(FILE)).unwrap(), b"{");
    }

    #[test]
    fn a_scan_drops_what_is_gone_but_not_what_lies_on_a_drive_that_is_away() {
        let (temp, lists, file) = desk();
        let drive = temp.path().join("drive");
        let gone = temp.path().join("gone.zip");
        std::fs::write(&gone, "gone").unwrap();
        keep(&lists, &file);
        keep(&lists, &gone);
        assert_eq!(for_scan(&lists).unwrap().len(), 2);

        std::fs::remove_file(&gone).unwrap();
        std::fs::rename(&drive, temp.path().join("away")).unwrap();
        let kept = for_scan(&lists).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].path, file.to_str().unwrap());
        assert_eq!(read(&lists).unwrap(), kept, "written down");
        std::fs::rename(temp.path().join("away"), &drive).unwrap();
        assert_eq!(reason(&kept, &file), Some(KEPT));
    }
}
