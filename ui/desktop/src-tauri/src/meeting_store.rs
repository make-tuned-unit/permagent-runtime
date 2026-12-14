//! Where a meeting's audio lives, and the manifest beside it.
//!
//! One folder per meeting id, mode 0700, under `<app data dir>/meetings/` (on macOS
//! `~/Library/Application Support/<bundle id>/meetings/<meeting id>/`). The helper writes
//! `me.m4a` / `them.m4a` there, and `me.<n>.m4a` / `them.<n>.m4a` for each restart part;
//! while it runs it also keeps `.permagent-audiocap.part<n>.lock` there (a leftover lock
//! after a kill is normal and is ignored by everything here).
//!
//! `manifest.json` (written atomically, mode 0600) records what the shell knows: the
//! meeting id, the wall clock and host time of the first `ready`, each part with its
//! `startMs`, what `stopped.captured` reported, the warnings seen (with counts) and the
//! chunks that still need transcription (the backfill list). It holds no transcript text
//! and no audio.
//!
//! RETENTION IS NOT DECIDED HERE. Nothing in this module or in the recorder deletes a
//! meeting's audio except [`discard_meeting_dir`], which runs only for the explicit
//! `meeting_discard` command. The startup reaper in `system_audio.rs` only ever looks at
//! `permagent-audiocap-*` folders directly inside the system temporary directories, so it
//! cannot reach these folders.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::meeting_protocol::{parse_audio_file_name, Track};

pub const MANIFEST_FILE: &str = "manifest.json";
const MANIFEST_TEMP_FILE: &str = "manifest.json.tmp";
pub const MANIFEST_VERSION: u32 = 1;
/// Longest meeting id accepted (the daemon's limit for `meetingId` is the same).
pub const MAX_MEETING_ID_CHARS: usize = 128;

/// A meeting id becomes a folder name and a form field, so it is limited to what the
/// recorder UI generates (a UUID, or `rec-<base36>-<base36>`): ASCII letters, digits,
/// `-`, `_` and `.`, not starting with a dot, at most 128 characters.
pub fn valid_meeting_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_MEETING_ID_CHARS
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// The helper's own lock files: `.permagent-audiocap.part<n>.lock` (and anything else it
/// may add under the same prefix).
pub fn is_helper_lock_name(name: &str) -> bool {
    name.starts_with(".permagent-audiocap.") && name.ends_with(".lock")
}

pub fn meetings_root(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("meetings")
}

pub fn meeting_dir(root: &Path, meeting_id: &str) -> Option<PathBuf> {
    valid_meeting_id(meeting_id).then(|| root.join(meeting_id))
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn is_private_real_dir(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != unsafe { libc::geteuid() } {
            return false;
        }
    }
    true
}

#[cfg(unix)]
fn make_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn make_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// What a meeting folder holds, by name. Helper locks are not listed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FolderContents {
    /// `(track, part, file name)`, sorted by part then track.
    pub audio: Vec<(Track, u32, String)>,
    pub has_manifest: bool,
    /// Anything that is neither audio, manifest nor a helper lock.
    pub other: Vec<String>,
}

impl FolderContents {
    pub fn is_empty(&self) -> bool {
        self.audio.is_empty() && !self.has_manifest && self.other.is_empty()
    }

    /// One more than the highest part that has written a file here; 0 for no audio.
    pub fn first_free_part(&self) -> u32 {
        self.audio
            .iter()
            .map(|(_, part, _)| part + 1)
            .max()
            .unwrap_or(0)
    }
}

pub fn read_folder(dir: &Path) -> std::io::Result<FolderContents> {
    let mut contents = FolderContents::default();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_helper_lock_name(&name) {
            continue;
        }
        if name == MANIFEST_FILE || name == MANIFEST_TEMP_FILE {
            contents.has_manifest |= name == MANIFEST_FILE;
            continue;
        }
        match parse_audio_file_name(&name) {
            Some((track, part)) => contents.audio.push((track, part, name)),
            None => contents.other.push(name),
        }
    }
    contents.audio.sort_by(|a, b| (a.1, a.0).cmp(&(b.1, b.0)));
    contents.other.sort();
    Ok(contents)
}

#[derive(Debug, PartialEq, Eq)]
pub enum CreateError {
    InvalidId,
    /// The folder already holds a recording (audio or a manifest). A meeting id names
    /// one recording; recording into it again could only collide with what is there.
    AlreadyRecorded,
    /// The path exists and is not a private folder of this user.
    NotPrivate,
    Io(String),
}

/// Create (or adopt, when it is empty) the folder for a new recording.
pub fn create_meeting_dir(root: &Path, meeting_id: &str) -> Result<PathBuf, CreateError> {
    let dir = meeting_dir(root, meeting_id).ok_or(CreateError::InvalidId)?;
    create_private_dir(root).map_err(|e| CreateError::Io(e.to_string()))?;
    match std::fs::symlink_metadata(&dir) {
        Ok(_) => {
            if !is_private_real_dir(&dir) {
                return Err(CreateError::NotPrivate);
            }
            let contents = read_folder(&dir).map_err(|e| CreateError::Io(e.to_string()))?;
            if !contents.is_empty() {
                return Err(CreateError::AlreadyRecorded);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            create_private_dir(&dir).map_err(|e| CreateError::Io(e.to_string()))?;
        }
        Err(error) => return Err(CreateError::Io(error.to_string())),
    }
    // An umask can only narrow 0700, but an adopted empty folder may be wider.
    make_private(&dir).map_err(|e| CreateError::Io(e.to_string()))?;
    Ok(dir)
}

// ── manifest ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Captured {
    pub me: bool,
    pub them: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ManifestPart {
    pub n: u32,
    /// `--start-ms` of this part: file time plus this is meeting time.
    pub start_ms: u64,
    /// The sides the helper said it was asked for in this part's `ready`.
    pub tracks: Vec<String>,
    /// From this part's `ready`: host clock (mach absolute time, ns) and wall clock
    /// (ms since 1970) at this part's meeting-time zero. `None` if it never got ready.
    pub host_time_ns: Option<u64>,
    pub wall_clock_ms: Option<i64>,
    /// How long after the shell chose `--start-ms` this part said `ready` (0 for the
    /// first part). The helper counts the part's time from `ready`, so the meeting time
    /// of this part's file time 0 is `startMs + readyDelayMs`; the shell has already
    /// added it to every time it took from this part. `None` if it never got ready.
    pub ready_delay_ms: Option<u64>,
    /// Meeting time at which this part ended: `stopped.durationMs` when the helper said
    /// so, otherwise the shell's own count of where its audio ended.
    pub end_ms: Option<u64>,
    /// `clean` | `unfinished-file` | `terminated` | `crash` | `refused` | `part-taken`.
    pub exit: Option<String>,
    /// Finished files by track as the helper listed them; for a part that did not stop
    /// cleanly, the files found in the folder (their last few seconds may be missing).
    pub files: BTreeMap<String, String>,
    /// Tracks whose file is in the folder but was not listed as finished by the helper
    /// (every track of a part that never said `stopped`).
    pub unfinished: Vec<String>,
    /// What `stopped.captured` reported; `None` when the part never said `stopped`.
    pub captured: Option<Captured>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ManifestWarning {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    pub count: u32,
    /// Meeting time of the first one, when the helper gave it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_ms: Option<u64>,
}

/// A chunk that was cut but not transcribed. Its audio is in the retained file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackfillEntry {
    pub track: String,
    pub offset_ms: u64,
    pub duration_ms: u64,
    pub clear_ms: u64,
    /// `busy` | `not-set-up` | `unreachable` | `unauthorized` | `rejected` | `failed` |
    /// `falling-behind` | `stopped`.
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Manifest {
    pub version: u32,
    pub meeting_id: String,
    /// The sides asked for: `mic` | `system` | `both`.
    pub sides: String,
    pub created_at: String,
    /// `recording` | `stopped` | `failed`.
    pub state: String,
    /// From the first part's `ready`.
    pub started_wall_clock_ms: Option<i64>,
    pub started_host_time_ns: Option<u64>,
    pub include_bundle_id: Option<String>,
    pub parts: Vec<ManifestPart>,
    /// Meeting time at the end, once known.
    pub duration_ms: Option<u64>,
    /// Any part reported it, or the shell itself saw sound on that side.
    pub captured: Captured,
    pub warnings: Vec<ManifestWarning>,
    pub backfill: Vec<BackfillEntry>,
    /// Lines of helper output that could not be used.
    pub malformed_lines: u64,
}

impl Manifest {
    pub fn new(meeting_id: &str, sides: &str, created_at: String) -> Self {
        Self {
            version: MANIFEST_VERSION,
            meeting_id: meeting_id.to_string(),
            sides: sides.to_string(),
            created_at,
            state: "recording".to_string(),
            ..Self::default()
        }
    }

    /// Count a warning: one entry per (code, detail, track).
    pub fn note_warning(
        &mut self,
        code: &str,
        detail: Option<&str>,
        track: Option<Track>,
        ms: Option<u64>,
    ) {
        let track = track.map(|track| track.as_str().to_string());
        if let Some(existing) = self.warnings.iter_mut().find(|warning| {
            warning.code == code && warning.detail.as_deref() == detail && warning.track == track
        }) {
            existing.count = existing.count.saturating_add(1);
            return;
        }
        self.warnings.push(ManifestWarning {
            code: code.to_string(),
            detail: detail.map(str::to_string),
            track,
            count: 1,
            first_ms: ms,
        });
    }

    pub fn part_mut(&mut self, n: u32) -> Option<&mut ManifestPart> {
        self.parts.iter_mut().find(|part| part.n == n)
    }
}

/// Write the manifest atomically: a private temporary file, then a rename over the old.
pub fn write_manifest(dir: &Path, manifest: &Manifest) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(manifest).map_err(std::io::Error::other)?;
    let temp = dir.join(MANIFEST_TEMP_FILE);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&temp)?;
    file.write_all(&json)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, dir.join(MANIFEST_FILE))
}

/// For the backfill and retention nodes; the recorder itself only writes.
#[cfg_attr(not(test), allow(dead_code))]
pub fn read_manifest(dir: &Path) -> Option<Manifest> {
    let bytes = std::fs::read(dir.join(MANIFEST_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A new part needs at least this much room. The retained audio is lossless (Apple Lossless,
/// 24 bit): an hour of both sides is about 0.85 to 1 GB, and 1.55 GB at worst (noise that does
/// not compress). 512 MiB is about 20 minutes of the worst case. The helper's own floor, below
/// which it finishes its files before the disk fills (`DiskGuard`, 128 MiB), MUST stay under this
/// figure, or a part started with this much room would stop at once.
pub const MIN_FREE_BYTES: u64 = 512 * 1024 * 1024;
/// The file the write check creates and removes. Named like a helper lock, so a
/// leftover one is ignored by everything here and removed by a discard.
const WRITE_PROBE_FILE: &str = ".permagent-audiocap.write-probe.lock";

/// Bytes a normal user may still write on the volume that holds `dir`.
#[cfg(unix)]
pub fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `stats` is writable; it is read only after
    // statvfs reported success, which means it filled the structure in.
    let stats = unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        stats.assume_init()
    };
    Some((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}

#[cfg(not(unix))]
pub fn free_bytes(_dir: &Path) -> Option<u64> {
    None
}

/// Whether a new part's files could be written into `dir` now: a file can be created,
/// written, flushed to the disk and removed there, and the volume has room for more
/// than a few minutes of audio. The recorder asks this before it stops a working helper
/// because one of its files failed: on a full disk the next helper could not start at
/// all, and the meeting would lose its transcript as well as its audio.
pub fn can_write_new_part(dir: &Path) -> bool {
    let probe = dir.join(WRITE_PROBE_FILE);
    let _ = std::fs::remove_file(&probe);
    let written = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&probe)?;
        file.write_all(&[0_u8; 64 * 1024])?;
        file.sync_all()
    })();
    let _ = std::fs::remove_file(&probe);
    if written.is_err() {
        return false;
    }
    // A volume whose free space cannot be read is not held against it.
    free_bytes(dir).map_or(true, |free| free >= MIN_FREE_BYTES)
}

/// What `meeting_discard` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DiscardOutcome {
    pub existed: bool,
    pub removed_files: u32,
    /// Names that were not the recorder's and were left where they are (the folder then
    /// stays too).
    pub left: Vec<String>,
}

/// Delete one meeting's folder: its audio, its manifest and the helper's leftover locks.
/// Only regular files with the recorder's own names are removed; nothing is followed and
/// nothing is removed recursively. THE ONLY PLACE IN THE SHELL THAT DELETES MEETING AUDIO.
pub fn discard_meeting_dir(root: &Path, meeting_id: &str) -> std::io::Result<DiscardOutcome> {
    let mut outcome = DiscardOutcome::default();
    let Some(dir) = meeting_dir(root, meeting_id) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid meeting id",
        ));
    };
    match std::fs::symlink_metadata(&dir) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(outcome),
        Err(error) => return Err(error),
    }
    if !is_private_real_dir(&dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the meeting folder is not a private folder of this user",
        ));
    }
    outcome.existed = true;
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = name == MANIFEST_FILE
            || name == MANIFEST_TEMP_FILE
            || is_helper_lock_name(&name)
            || parse_audio_file_name(&name).is_some();
        let regular = std::fs::symlink_metadata(entry.path())
            .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
            .unwrap_or(false);
        if ours && regular {
            std::fs::remove_file(entry.path())?;
            outcome.removed_files += 1;
        } else {
            outcome.left.push(name);
        }
    }
    outcome.left.sort();
    if outcome.left.is_empty() {
        std::fs::remove_dir(&dir)?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root() -> PathBuf {
        let name = format!("permagent-meetings-test-{}", uuid::Uuid::new_v4());
        let root = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn meeting_ids_are_what_the_recorder_generates_and_nothing_path_like() {
        for id in [
            "3f1c2a9e-8f0b-4c56-9d1e-2b7a6c5d4e3f",
            "rec-mhk2j9x1-a8f3k2p0",
            "a",
            "A_b.c-9",
        ] {
            assert!(valid_meeting_id(id), "{id}");
        }
        let too_long = "x".repeat(MAX_MEETING_ID_CHARS + 1);
        for id in [
            "",
            ".",
            "..",
            ".hidden",
            "a/b",
            "a\\b",
            "../x",
            "a b",
            "a\nb",
            "legacy-2026-11-18T10:00:00.000Z",
            "réunion",
            too_long.as_str(),
        ] {
            assert!(!valid_meeting_id(id), "{id:?}");
        }
        assert!(valid_meeting_id(&"x".repeat(MAX_MEETING_ID_CHARS)));
        assert_eq!(meeting_dir(Path::new("/r"), "../x"), None);
        assert_eq!(
            meeting_dir(Path::new("/r"), "rec-1"),
            Some(PathBuf::from("/r/rec-1"))
        );
    }

    #[test]
    fn helper_locks_are_recognised_by_name() {
        assert!(is_helper_lock_name(".permagent-audiocap.part0.lock"));
        assert!(is_helper_lock_name(".permagent-audiocap.part12.lock"));
        assert!(!is_helper_lock_name("permagent-audiocap.part0.lock"));
        assert!(!is_helper_lock_name(".permagent-audiocap.part0.lock.m4a"));
        assert!(!is_helper_lock_name("me.m4a"));
    }

    #[cfg(unix)]
    #[test]
    fn the_meeting_folder_is_private_and_a_recorded_one_is_not_reused() {
        use std::os::unix::fs::PermissionsExt;
        let base = test_root();
        let root = meetings_root(&base);
        let dir = create_meeting_dir(&root, "rec-1").unwrap();
        assert_eq!(dir, root.join("rec-1"));
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&root), 0o700);

        // Empty, or holding only a leftover helper lock: the same recording may start.
        std::fs::write(dir.join(".permagent-audiocap.part0.lock"), b"123\n").unwrap();
        assert_eq!(create_meeting_dir(&root, "rec-1"), Ok(dir.clone()));
        // With audio in it, it is a recording, and is never recorded over.
        std::fs::write(dir.join("me.m4a"), b"audio").unwrap();
        assert_eq!(
            create_meeting_dir(&root, "rec-1"),
            Err(CreateError::AlreadyRecorded)
        );
        assert_eq!(
            create_meeting_dir(&root, "../rec-2"),
            Err(CreateError::InvalidId)
        );

        // A link where the folder should be is refused, not followed.
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("rec-3")).unwrap();
        assert_eq!(
            create_meeting_dir(&root, "rec-3"),
            Err(CreateError::NotPrivate)
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn parts_are_numbered_after_everything_the_folder_holds() {
        let base = test_root();
        let dir = base.join("rec-1");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(read_folder(&dir).unwrap().first_free_part(), 0);
        for name in [
            "me.m4a",
            "them.m4a",
            "them.3.m4a",
            "me.1.m4a",
            "manifest.json",
            ".permagent-audiocap.part3.lock",
            "notes.txt",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let contents = read_folder(&dir).unwrap();
        assert_eq!(
            contents.audio,
            vec![
                (Track::Me, 0, "me.m4a".to_string()),
                (Track::Them, 0, "them.m4a".to_string()),
                (Track::Me, 1, "me.1.m4a".to_string()),
                (Track::Them, 3, "them.3.m4a".to_string()),
            ]
        );
        assert!(contents.has_manifest);
        assert_eq!(contents.other, vec!["notes.txt".to_string()]);
        assert_eq!(contents.first_free_part(), 4);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn the_manifest_round_trips_and_counts_warnings() {
        let base = test_root();
        let mut manifest = Manifest::new("rec-1", "both", "2026-11-18T17:00:00Z".into());
        manifest.started_wall_clock_ms = Some(1_795_000_000_123);
        manifest.started_host_time_ns = Some(987_654_321);
        manifest.parts.push(ManifestPart {
            n: 0,
            start_ms: 0,
            host_time_ns: Some(987_654_321),
            wall_clock_ms: Some(1_795_000_000_123),
            end_ms: Some(61_000),
            exit: Some("crash".into()),
            ..ManifestPart::default()
        });
        manifest.parts.push(ManifestPart {
            n: 1,
            start_ms: 61_000,
            ..ManifestPart::default()
        });
        manifest.note_warning(
            "no-system-audio",
            Some("silent-so-far"),
            Some(Track::Them),
            None,
        );
        manifest.note_warning(
            "no-system-audio",
            Some("silent-so-far"),
            Some(Track::Them),
            None,
        );
        manifest.note_warning("gap", None, Some(Track::Me), Some(9_000));
        manifest.note_warning("gap", None, Some(Track::Them), Some(9_500));
        manifest.backfill.push(BackfillEntry {
            track: "them".into(),
            offset_ms: 30_000,
            duration_ms: 4_200,
            clear_ms: 2_000,
            reason: "not-set-up".into(),
        });
        assert_eq!(manifest.warnings.len(), 3);
        assert_eq!(manifest.warnings[0].count, 2);
        assert_eq!(manifest.warnings[1].first_ms, Some(9_000));
        manifest.part_mut(1).unwrap().exit = Some("clean".into());

        write_manifest(&base, &manifest).unwrap();
        assert!(!base.join(MANIFEST_TEMP_FILE).exists());
        assert_eq!(read_manifest(&base), Some(manifest.clone()));
        let text = std::fs::read_to_string(base.join(MANIFEST_FILE)).unwrap();
        for key in [
            "\"meetingId\": \"rec-1\"",
            "\"startedWallClockMs\": 1795000000123",
            "\"startedHostTimeNs\": 987654321",
            "\"startMs\": 61000",
            "\"offsetMs\": 30000",
            "\"malformedLines\": 0",
        ] {
            assert!(text.contains(key), "{key} missing from {text}");
        }
        // A second write replaces the first.
        manifest.state = "stopped".into();
        write_manifest(&base, &manifest).unwrap();
        assert_eq!(read_manifest(&base).unwrap().state, "stopped");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_new_part_is_only_started_where_it_can_be_written() {
        let base = test_root();
        let root = meetings_root(&base);
        let dir = create_meeting_dir(&root, "rec-1").unwrap();
        std::fs::write(dir.join("me.m4a"), b"audio").unwrap();
        // An ordinary folder on a volume with room.
        #[cfg(unix)]
        assert!(free_bytes(&dir).is_some_and(|free| free > 0));
        assert_eq!(
            can_write_new_part(&dir),
            free_bytes(&dir).map_or(true, |free| free >= MIN_FREE_BYTES)
        );
        // The check leaves nothing behind and touches nothing that was there.
        let contents = read_folder(&dir).unwrap();
        assert_eq!(contents.audio.len(), 1);
        assert!(contents.other.is_empty());
        assert!(!dir.join(WRITE_PROBE_FILE).exists());
        assert_eq!(std::fs::read(dir.join("me.m4a")).unwrap(), b"audio");
        // A leftover probe (a kill in the middle of the check) is no obstacle, and its
        // name is one the folder listing and the discard already know.
        std::fs::write(dir.join(WRITE_PROBE_FILE), b"left over").unwrap();
        assert!(is_helper_lock_name(WRITE_PROBE_FILE));
        assert!(read_folder(&dir).unwrap().other.is_empty());
        let _ = can_write_new_part(&dir);
        assert!(!dir.join(WRITE_PROBE_FILE).exists());

        // Nowhere to write: no folder, or a file where the folder should be.
        assert!(!can_write_new_part(&root.join("never-made")));
        assert!(!can_write_new_part(&dir.join("me.m4a")));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_written_stops_a_new_part() {
        use std::os::unix::fs::PermissionsExt;
        let base = test_root();
        let dir = create_meeting_dir(&meetings_root(&base), "rec-1").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Root may write anywhere; for everyone else a read-only folder is the answer a
        // full disk gives, without needing one.
        let is_root = unsafe { libc::geteuid() } == 0;
        if !is_root {
            assert!(!can_write_new_part(&dir));
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn discard_removes_only_the_recorders_own_files() {
        let base = test_root();
        let root = meetings_root(&base);
        let dir = create_meeting_dir(&root, "rec-1").unwrap();
        for name in [
            "me.m4a",
            "them.2.m4a",
            "manifest.json",
            ".permagent-audiocap.part2.lock",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let outcome = discard_meeting_dir(&root, "rec-1").unwrap();
        assert_eq!(
            outcome,
            DiscardOutcome {
                existed: true,
                removed_files: 4,
                left: Vec::new()
            }
        );
        assert!(!dir.exists());
        // Discarding what is not there is not an error, and an id is never a path.
        assert_eq!(
            discard_meeting_dir(&root, "rec-1").unwrap(),
            DiscardOutcome::default()
        );
        assert!(discard_meeting_dir(&root, "../rec-1").is_err());

        // Something that is not the recorder's stays, and so does the folder.
        let dir = create_meeting_dir(&root, "rec-2").unwrap();
        std::fs::write(dir.join("me.m4a"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"keep").unwrap();
        std::fs::create_dir(dir.join("me.1.m4a")).unwrap();
        let outcome = discard_meeting_dir(&root, "rec-2").unwrap();
        assert_eq!(outcome.removed_files, 1);
        assert_eq!(
            outcome.left,
            vec!["me.1.m4a".to_string(), "notes.txt".to_string()]
        );
        assert!(dir.join("notes.txt").exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_startup_reaper_cannot_name_a_meeting_folder() {
        // The reaper in system_audio.rs takes only `permagent-audiocap-*` entries directly
        // inside the temporary directories. A meeting folder is named by its id, lives
        // under `<app data>/meetings/`, and its own marker file has a different name.
        let base = test_root();
        let root = meetings_root(&base);
        let dir = create_meeting_dir(&root, "permagent-audiocap-rec-1").unwrap();
        std::fs::write(dir.join("me.m4a"), b"audio").unwrap();
        crate::system_audio::reap_stale_captures_under(&root);
        crate::system_audio::reap_stale_captures_under(&base);
        assert!(
            dir.join("me.m4a").exists(),
            "retained audio must survive the reaper"
        );
        std::fs::remove_dir_all(base).unwrap();
    }
}
