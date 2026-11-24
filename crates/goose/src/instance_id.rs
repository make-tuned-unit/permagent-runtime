use crate::config::paths::Paths;
use once_cell::sync::Lazy;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use uuid::Uuid;

static INSTANCE_ID: Lazy<String> = Lazy::new(load_or_create);

fn file_path() -> std::path::PathBuf {
    Paths::state_dir().join("instance_id")
}

fn load_or_create() -> String {
    load_or_create_at(&file_path())
}

/// Read the installation id, minting one ONLY when the file is missing.
///
/// This id is now an identity: every capture on a phone is bound to it, and a phone
/// treats a changed id as "a different Mac". So it must never be replaced because of
/// a transient problem. Any read error other than "not found" (permissions, I/O, the
/// path being a directory) returns a PROCESS-LOCAL id and leaves the file exactly as
/// it is; the real id comes back when the read works again. The file is created with
/// `create_new`, so two racing starts cannot overwrite one another: the loser reads
/// the winner's id.
fn load_or_create_at(path: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(id) if !id.trim().is_empty() => return id.trim().to_string(),
        // An empty file holds no id to lose (a write that died half way): replace it.
        Ok(_) => {
            let id = Uuid::new_v4().to_string();
            let _ = fs::write(path, &id);
            return id;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => return Uuid::new_v4().to_string(),
    }

    let id = Uuid::new_v4().to_string();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            let _ = file.write_all(id.as_bytes());
            id
        }
        // Someone else created it between our read and our create: theirs wins.
        Err(e) if e.kind() == ErrorKind::AlreadyExists => match fs::read_to_string(path) {
            Ok(existing) if !existing.trim().is_empty() => existing.trim().to_string(),
            _ => id,
        },
        // Could not write: a process-local id, as before.
        Err(_) => id,
    }
}

/// Returns a stable, globally unique identifier for this Goose installation.
/// The ID is generated once and persisted to disk, surviving restarts.
pub fn get_instance_id() -> &'static str {
    &INSTANCE_ID
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_instance_id_is_stable() {
        let id1 = get_instance_id();
        let id2 = get_instance_id();
        assert_eq!(id1, id2);
        assert!(!id1.is_empty());
    }

    #[test]
    fn a_missing_file_gets_a_new_id_that_is_then_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("instance_id");
        let first = load_or_create_at(&path);
        assert!(Uuid::parse_str(&first).is_ok());
        assert_eq!(fs::read_to_string(&path).unwrap(), first);
        assert_eq!(load_or_create_at(&path), first);
    }

    #[test]
    fn an_existing_id_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance_id");
        fs::write(&path, "  11111111-2222-3333-4444-555555555555\n").unwrap();
        assert_eq!(
            load_or_create_at(&path),
            "11111111-2222-3333-4444-555555555555"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "  11111111-2222-3333-4444-555555555555\n",
            "the file is untouched"
        );
    }

    #[test]
    fn a_read_error_other_than_not_found_does_not_overwrite_anything() {
        // A directory where the file should be: reading fails with something that is
        // NOT "not found". The old code minted a new id and tried to write it over.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance_id");
        fs::create_dir(&path).unwrap();
        let id = load_or_create_at(&path);
        assert!(
            Uuid::parse_str(&id).is_ok(),
            "a process-local id is still returned"
        );
        assert!(
            path.is_dir(),
            "nothing was written over the unreadable path"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_keeps_its_content_for_when_it_can_be_read_again() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance_id");
        fs::write(&path, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let _transient = load_or_create_at(&path);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "a failed read never replaces the id"
        );
        assert_eq!(
            load_or_create_at(&path),
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        );
    }

    #[test]
    fn an_empty_file_holds_nothing_to_lose_and_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance_id");
        fs::write(&path, "").unwrap();
        let id = load_or_create_at(&path);
        assert_eq!(fs::read_to_string(&path).unwrap(), id);
    }
}
