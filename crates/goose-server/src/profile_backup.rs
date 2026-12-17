//! Cold, same-path recovery for the full local profile. The recorded path matters:
//! existing session attachments and project records can contain absolute paths.
use anyhow::{ensure, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: u32,
    profile: PathBuf,
    sha256: String,
}

/// The directory inode itself is the lock. Another daemon can share it, and a
/// cold backup can take it exclusively without creating a file in the profile.
pub fn daemon_lock(root: &Path) -> Result<File> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)?;
    let directory = File::open(root)?;
    FileExt::try_lock_shared(&directory).context("profile backup is in progress")?;
    Ok(directory)
}

fn new_path(path: &Path) -> Result<PathBuf> {
    let name = path.file_name().context("expected a new directory name")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dest = parent.canonicalize()?.join(name);
    match dest.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(dest),
        Err(e) => Err(e.into()),
        Ok(_) => anyhow::bail!("destination already exists: {}", dest.display()),
    }
}

fn staging(destination: &Path) -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(".permagent-recovery-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(destination.parent().context("expected parent directory")?)?)
}

fn publish(stage: tempfile::TempDir, destination: &Path) -> Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    // An empty directory created by a simultaneous restore or daemon startup
    // must also win over this restore. Plain rename would replace it.
    renameat_with(CWD, stage.path(), CWD, destination, RenameFlags::NOREPLACE)?;
    let _ = stage.keep();
    Ok(())
}

struct HashReader {
    file: File,
    hash: Sha256,
}

impl Read for HashReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.file.read(buffer)?;
        self.hash.update(&buffer[..count]);
        Ok(count)
    }
}

impl HashReader {
    fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            file: File::open(path)?,
            hash: Sha256::new(),
        })
    }

    fn finish(mut self) -> Result<String> {
        io::copy(&mut self, &mut io::sink())?;
        Ok(hex::encode(self.hash.finalize()))
    }
}

pub fn create(root: &Path, output: &Path) -> Result<()> {
    let root = root.canonicalize().context("open the profile to back up")?;
    let lock = File::open(&root)?;
    FileExt::try_lock_exclusive(&lock).context("stop the daemon before taking a profile backup")?;
    ensure!(
        root.join("spectral/permagent.db").is_file(),
        "missing session database in {}",
        root.display()
    );

    // Refuse now what a restore would refuse later.
    vet_symlinks(&root, false).context("this profile could not be restored")?;
    write_backup(&root, output)
}

/// The archive-writing half of [`create`], for a canonical, locked, vetted
/// profile root.
fn write_backup(root: &Path, output: &Path) -> Result<()> {
    let destination = new_path(output)?;
    ensure!(
        !destination.starts_with(root),
        "choose a backup destination outside the profile"
    );
    let stage = staging(&destination)?;
    let tar_path = stage.path().join("profile.tar");
    let private_file = |path: &Path| {
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    };
    let mut archive = tar::Builder::new(BufWriter::new(private_file(&tar_path)?));
    archive.follow_symlinks(false);
    archive.append_dir_all("", root)?;
    let writer = archive.into_inner()?;
    writer.into_inner()?.sync_all()?;

    let manifest = Manifest {
        version: 1,
        profile: root.to_path_buf(),
        sha256: HashReader::open(&tar_path)?.finish()?,
    };
    let mut file = private_file(&stage.path().join("manifest.json"))?;
    serde_json::to_writer_pretty(&mut file, &manifest)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    publish(stage, &destination)
}

/// What a restore changed on its way to publishing the profile.
#[derive(Debug, Default)]
pub struct RestoreReport {
    /// Links under `worker-env/` that were left out because they pointed at an
    /// absolute path (relative to the profile). They are disposable: worker
    /// environments are rebuilt on demand.
    pub dropped_links: Vec<PathBuf>,
}

fn names_folder(component: Option<Component<'_>>, folder: &str) -> bool {
    // Case-insensitive: the default APFS volume is, so `Spectral` and
    // `spectral` are one folder there.
    matches!(component, Some(Component::Normal(name))
        if name.to_str().is_some_and(|n| n.eq_ignore_ascii_case(folder)))
}

/// Symbolic links in a profile are checked before anything else looks at it,
/// because everything later (the SQLite checks here and Permagent itself)
/// follows them. The same classification runs when a backup is taken, so a
/// backup never holds a link that restore would refuse.
///
/// * No link may sit under `spectral/`, or be `spectral` itself: that folder
///   holds the session database and SQLite opens `<database>-wal` next to
///   whatever the database path points at. Strict, whatever the target.
/// * Under `worker-env/` a link with an absolute target is disposable: worker
///   virtual environments (`runs/<id>/venv`) get absolute interpreter links
///   from both `uv venv` and `python -m venv`, and are rebuilt on demand.
///   With `drop_disposable` such a link is removed (restore); otherwise it is
///   left alone (backup, where it simply will not survive the restore).
/// * Elsewhere an absolute target is allowed: a profile archive is already
///   trusted code, since `config.yaml` can start commands.
/// * A relative target must climb (`..`) only at the start, and stay inside
///   the root when resolved against the link's own folder. Permagent's own
///   profile has such links (pnpm caches under `worker-env/cache`). Targets
///   that leave the profile, and targets that climb after naming a folder
///   (which could pass through another link), are refused.
///
/// The walk never follows a link, so a link's folder is always a real folder
/// inside the root and the lexical resolution below is exact.
fn vet_symlinks(root: &Path, drop_disposable: bool) -> Result<Vec<PathBuf>> {
    fn walk(
        root: &Path,
        dir: &Path,
        depth: usize,
        drop_disposable: bool,
        dropped: &mut Vec<PathBuf>,
    ) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                walk(root, &path, depth + 1, drop_disposable, dropped)?;
                continue;
            }
            if !kind.is_symlink() {
                continue;
            }
            let relative = path.strip_prefix(root)?;
            ensure!(
                !names_folder(relative.components().next(), "spectral"),
                "profile contains a symbolic link in the session database folder: {}",
                relative.display()
            );
            let target = fs::read_link(&path)?;
            if target.is_absolute() {
                if names_folder(relative.components().next(), "worker-env") && drop_disposable {
                    tracing::warn!(
                        "dropping the absolute symbolic link {} -> {} from the restored profile; worker environments are rebuilt on demand",
                        relative.display(),
                        target.display()
                    );
                    fs::remove_file(&path)?;
                    dropped.push(relative.to_path_buf());
                }
                continue;
            }
            let mut below_root = depth; // folders between the root and the link
            let mut climbing = true;
            for component in target.components() {
                match component {
                    Component::CurDir => {}
                    Component::ParentDir => {
                        ensure!(
                            climbing,
                            "profile contains a symbolic link that climbs out of a folder it entered: {}",
                            relative.display()
                        );
                        ensure!(
                            below_root > 0,
                            "profile contains a symbolic link that leaves the profile: {}",
                            relative.display()
                        );
                        below_root -= 1;
                    }
                    Component::Normal(_) => climbing = false,
                    Component::RootDir | Component::Prefix(_) => {
                        unreachable!("absolute targets are handled above")
                    }
                }
            }
        }
        Ok(())
    }
    let mut dropped = Vec::new();
    walk(root, root, 0, drop_disposable, &mut dropped)?;
    Ok(dropped)
}

/// SQLite older than 3.54 can hand back uninitialised page-cache memory when a
/// database is opened next to a write-ahead log whose page size differs from
/// the database's (RUSTSEC-2026-0459, CVE-2026-119375). Libsqlite3-sys cannot
/// be upgraded yet (Spectral still pins rusqlite 0.37), so every restored
/// profile is checked before it is published:
///
/// * a `-wal` whose page size disagrees with its database is refused;
/// * a symlinked `-wal`, `-shm` or database is refused, because the check
///   could not read what SQLite would later open (links as such are vetted
///   first by `check_restored_symlinks`);
/// * a `-wal` with no database cannot be paired with anything. Rather than
///   failing the whole restore it is removed (with its `-shm`), so it can
///   never attach to a database created at that path later.
///
/// Nothing is followed through a link; entries are classified from the
/// directory listing itself.
fn check_restored_sqlite_files(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            // A link standing in for one of the SQLite files defeats the
            // header comparison.
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let is_sqlite_sidecar = name.ends_with("-wal") || name.ends_with("-shm");
            let has_wal = ["-wal", "-WAL"].iter().any(|suffix| {
                let mut wal = entry.file_name();
                wal.push(suffix);
                fs::symlink_metadata(path.with_file_name(wal)).is_ok()
            });
            ensure!(
                !(is_sqlite_sidecar || has_wal),
                "profile archive contains a symbolic link where a database or its write-ahead log is expected: {}",
                path.display()
            );
            continue;
        }
        if kind.is_dir() {
            check_restored_sqlite_files(&path)?;
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // SQLite on a case-insensitive volume (default APFS) opens `x.db-WAL`
        // as the log of `x.db`, so the suffix is matched without case.
        let Some(stem_len) = name
            .len()
            .checked_sub("-wal".len())
            .filter(|at| name.is_char_boundary(*at) && name[*at..].eq_ignore_ascii_case("-wal"))
        else {
            continue;
        };
        let db_name = &name[..stem_len];
        if !kind.is_file() {
            continue;
        }
        // Only something that is a write-ahead log by its magic is ever
        // removed or compared; any other file that happens to end in `-wal`
        // is left alone.
        let mut wal_header = Vec::with_capacity(32);
        File::open(&path)?.take(32).read_to_end(&mut wal_header)?;
        let magic = match wal_header.get(..4) {
            Some(m) => u32::from_be_bytes([m[0], m[1], m[2], m[3]]),
            None => continue,
        };
        if magic != 0x377f_0682 && magic != 0x377f_0683 {
            continue;
        }
        let database = path.with_file_name(db_name);
        // `symlink_metadata`, and checked here as well as in the symlink
        // branch above: the directory listing may reach the log before the
        // link, and a link must never be mistaken for a missing database.
        let database_len = match fs::symlink_metadata(&database) {
            Ok(meta) if meta.file_type().is_symlink() => anyhow::bail!(
                "profile archive contains a symbolic link where a database or its write-ahead log is expected: {}",
                database.display()
            ),
            Ok(meta) if meta.is_file() => Some(meta.len()),
            _ => None,
        };
        let Some(database_len) = database_len else {
            tracing::warn!(
                "removing the write-ahead log {} from the restored profile: it has no database",
                path.display()
            );
            fs::remove_file(&path)?;
            // Both spellings, for a case-sensitive volume; on a
            // case-insensitive one they are the same file.
            for suffix in ["-shm", "-SHM"] {
                match fs::remove_file(path.with_file_name(format!("{db_name}{suffix}"))) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            continue;
        };
        if wal_header.len() < 32 {
            // Shorter than a WAL header: SQLite ignores it.
            continue;
        }
        let wal_page_size =
            u32::from_be_bytes([wal_header[8], wal_header[9], wal_header[10], wal_header[11]]);
        if database_len == 0 {
            // SQLite deletes the log of an empty database when it opens it, so
            // there is nothing left to disagree with.
            continue;
        }
        let mut db_header = [0u8; 100];
        File::open(&database)
            .and_then(|mut f| f.read_exact(&mut db_header))
            .with_context(|| format!("read the database header of {}", database.display()))?;
        let db_page_size = match u16::from_be_bytes([db_header[16], db_header[17]]) {
            1 => 65_536,
            n => u32::from(n),
        };
        ensure!(
            wal_page_size == db_page_size,
            "profile archive has a write-ahead log whose page size ({wal_page_size}) differs from its database ({db_page_size}): {}",
            path.display()
        );
    }
    Ok(())
}

pub fn restore(backup: &Path, root: &Path) -> Result<RestoreReport> {
    let destination =
        new_path(root).context("move the existing stopped profile aside before restoring")?;
    let manifest: Manifest = serde_json::from_reader(File::open(backup.join("manifest.json"))?)?;
    ensure!(
        manifest.version == 1,
        "unsupported profile backup version {}",
        manifest.version
    );
    ensure!(
        manifest.profile == destination,
        "backup belongs at its original path {}",
        manifest.profile.display()
    );

    let stage = staging(&destination)?;
    let reader = HashReader::open(&backup.join("profile.tar"))?;
    let mut archive = tar::Archive::new(BufReader::new(reader));
    archive.set_overwrite(false);
    archive.unpack(stage.path())?;
    // The buffered reader may have consumed part of the tar trailer. Those
    // bytes have already been hashed. Hash the unread tail on the same handle.
    let digest = archive.into_inner().into_inner().finish()?;
    ensure!(
        digest == manifest.sha256,
        "profile archive checksum mismatch"
    );
    let dropped_links = vet_symlinks(stage.path(), true)?;
    ensure!(
        fs::symlink_metadata(stage.path().join("spectral/permagent.db")).is_ok_and(|m| m.is_file()),
        "profile archive is missing its session database"
    );
    check_restored_sqlite_files(stage.path())?;
    publish(stage, &destination)?;
    Ok(RestoreReport { dropped_links })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Seek;

    #[test]
    fn cold_profile_round_trip_is_private_and_rejects_unsafe_destinations() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = work.path().join("profile");
        fs::create_dir_all(root.join("spectral"))?;
        let database = root.join("spectral/permagent.db");
        let conn = rusqlite::Connection::open(&database)?;
        conn.execute_batch(
            "CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES ('restored')",
        )?;
        drop(conn);
        fs::create_dir_all(root.join("uploads/session"))?;
        fs::write(root.join("uploads/session/attachment"), [0, 255, 1])?;
        fs::write(root.join("config.yaml"), "fixture: restored\n")?;
        let output = work.path().join("backup");
        ensure!(create(&root, &root.join("bad")).is_err());
        let serving = daemon_lock(&root)?;
        ensure!(create(&root, &output).is_err());
        ensure!(!output.exists());
        drop(serving);
        create(&root, &output)?;
        ensure!(create(&root, &output).is_err());
        ensure!(fs::metadata(&output)?.permissions().mode() & 0o777 == 0o700);
        ensure!(restore(&output, &root).is_err());
        fs::rename(&root, work.path().join("saved"))?;
        ensure!(restore(&output, &work.path().join("wrong")).is_err());
        restore(&output, &root)?;
        assert_eq!(
            fs::read(root.join("uploads/session/attachment"))?,
            [0, 255, 1]
        );
        assert_eq!(fs::read(root.join("config.yaml"))?, b"fixture: restored\n");
        let conn = rusqlite::Connection::open(&database)?;
        assert_eq!(
            conn.query_row("SELECT value FROM fixture", [], |r| r.get::<_, String>(0))?,
            "restored"
        );
        drop(conn);

        fs::rename(&root, work.path().join("verified"))?;
        let mut tar = fs::OpenOptions::new()
            .write(true)
            .open(output.join("profile.tar"))?;
        tar.seek(io::SeekFrom::End(-1))?;
        tar.write_all(b"!")?;
        ensure!(restore(&output, &root)
            .unwrap_err()
            .to_string()
            .contains("checksum mismatch"));
        ensure!(!root.exists());
        Ok(())
    }

    fn wal_header(page_size: u32) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend_from_slice(&0x377f_0682u32.to_be_bytes());
        header.extend_from_slice(&3_007_000u32.to_be_bytes());
        header.extend_from_slice(&page_size.to_be_bytes());
        header.extend_from_slice(&[0u8; 20]);
        header
    }

    #[test]
    fn restore_refuses_a_wal_whose_page_size_differs_from_its_database() -> Result<()> {
        let work = tempfile::tempdir()?;
        let database = work.path().join("sessions.db");
        let conn = rusqlite::Connection::open(&database)?;
        conn.pragma_update(None, "page_size", 4096)?;
        conn.execute_batch("CREATE TABLE fixture(value TEXT)")?;
        drop(conn);
        let wal = work.path().join("sessions.db-wal");

        // Matching page size: accepted.
        fs::write(&wal, wal_header(4096))?;
        check_restored_sqlite_files(work.path())?;

        // Mismatched page size: refused, in a nested directory too.
        fs::write(&wal, wal_header(8192))?;
        let error = check_restored_sqlite_files(work.path()).unwrap_err();
        assert!(error.to_string().contains("page size"), "{error:#}");
        let nested = work.path().join("nested");
        fs::create_dir(&nested)?;
        fs::rename(&database, nested.join("sessions.db"))?;
        fs::rename(&wal, nested.join("sessions.db-wal"))?;
        assert!(check_restored_sqlite_files(work.path()).is_err());

        // An empty WAL is ignored by SQLite and stays acceptable.
        fs::write(nested.join("sessions.db-wal"), [])?;
        check_restored_sqlite_files(work.path())?;

        // A real WAL written by SQLite for this database round-trips.
        let conn = rusqlite::Connection::open(nested.join("sessions.db"))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute("INSERT INTO fixture VALUES ('x')", [])?;
        check_restored_sqlite_files(work.path())?;
        drop(conn);
        Ok(())
    }

    /// A profile with one database of the given page size and a hand-made WAL.
    fn profile_with_wal(work: &Path, db_page: u32, wal_page: u32) -> Result<PathBuf> {
        let root = work.join("profile");
        fs::create_dir_all(root.join("spectral"))?;
        let database = root.join("spectral/permagent.db");
        let conn = rusqlite::Connection::open(&database)?;
        conn.pragma_update(None, "page_size", db_page)?;
        conn.execute_batch(
            "CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES ('kept')",
        )?;
        drop(conn);
        fs::write(root.join("spectral/permagent.db-wal"), wal_header(wal_page))?;
        Ok(root)
    }

    #[test]
    fn restore_refuses_a_mismatched_wal_end_to_end() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 8192)?;
        let output = work.path().join("backup");
        create(&root, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        let error = restore(&output, &root).unwrap_err();
        assert!(error.to_string().contains("page size"), "{error:#}");
        assert!(!root.exists(), "a refused restore must publish nothing");
        Ok(())
    }

    #[test]
    fn restore_accepts_a_matching_wal_end_to_end() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        let output = work.path().join("backup");
        create(&root, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        restore(&output, &root)?;
        assert!(root.join("spectral/permagent.db-wal").is_file());
        Ok(())
    }

    #[test]
    fn restore_refuses_a_symlinked_wal() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        // The real log lives elsewhere and disagrees with the database.
        let elsewhere = work.path().join("elsewhere-wal");
        fs::write(&elsewhere, wal_header(8192))?;
        let wal = root.join("spectral/permagent.db-wal");
        fs::remove_file(&wal)?;
        std::os::unix::fs::symlink(&elsewhere, &wal)?;
        let output = work.path().join("backup");
        write_backup(&root.canonicalize()?, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        let error = restore(&output, &root).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error:#}");
        assert!(!root.exists());
        Ok(())
    }

    #[test]
    fn restore_refuses_a_symlinked_database_and_a_symlinked_shm() -> Result<()> {
        for victim in ["permagent.db", "permagent.db-shm"] {
            let work = tempfile::tempdir()?;
            let root = profile_with_wal(work.path(), 4096, 4096)?;
            let link = root.join("spectral").join(victim);
            let target = work.path().join("elsewhere");
            if victim == "permagent.db" {
                fs::rename(&link, &target)?;
            } else {
                fs::write(&target, [0u8; 32])?;
            }
            std::os::unix::fs::symlink(&target, &link)?;
            let output = work.path().join("backup");
            write_backup(&root.canonicalize()?, &output)?;
            fs::rename(&root, work.path().join("saved"))?;
            let error = restore(&output, &root).unwrap_err();
            assert!(
                error.to_string().contains("symbolic link"),
                "{victim}: {error:#}"
            );
            assert!(!root.exists());
        }
        Ok(())
    }

    #[test]
    fn restore_keeps_pnpm_style_relative_folder_links() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        let modules = root.join("worker-env/cache/node_modules");
        fs::create_dir_all(modules.join(".pnpm/pkg@1.0.0/node_modules/pkg"))?;
        fs::write(
            modules.join(".pnpm/pkg@1.0.0/node_modules/pkg/index.js"),
            "module.exports = 1\n",
        )?;
        std::os::unix::fs::symlink(".pnpm/pkg@1.0.0/node_modules/pkg", modules.join("pkg"))?;
        let output = work.path().join("backup");
        create(&root, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        restore(&output, &root)?;
        let link = root.join("worker-env/cache/node_modules/pkg");
        assert!(link.is_symlink());
        assert_eq!(
            fs::read_to_string(link.join("index.js"))?,
            "module.exports = 1\n"
        );
        Ok(())
    }

    #[test]
    fn restore_refuses_an_entry_written_through_a_link_that_leaves_the_stage() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = work.path().join("profile");
        let outside = work.path().join("outside");
        fs::create_dir(&outside)?;

        // A hand-made backup: `escape` is a link to a folder outside the
        // profile, followed by a file that would be written through it.
        let tar_path = work.path().join("profile.tar");
        {
            let mut builder = tar::Builder::new(File::create(&tar_path)?);
            let mut link = tar::Header::new_gnu();
            link.set_entry_type(tar::EntryType::Symlink);
            link.set_size(0);
            link.set_mode(0o755);
            builder.append_link(&mut link, "escape", &outside)?;
            let body = b"owned";
            let mut file = tar::Header::new_gnu();
            file.set_size(body.len() as u64);
            file.set_mode(0o644);
            builder.append_data(&mut file, "escape/evil.txt", &body[..])?;
            builder.finish()?;
        }
        let manifest = Manifest {
            version: 1,
            profile: new_path(&root)?,
            sha256: HashReader::open(&tar_path)?.finish()?,
        };
        let backup = work.path().join("backup");
        fs::create_dir(&backup)?;
        fs::rename(&tar_path, backup.join("profile.tar"))?;
        serde_json::to_writer(File::create(backup.join("manifest.json"))?, &manifest)?;

        assert!(restore(&backup, &root).is_err());
        assert!(
            !outside.join("evil.txt").exists(),
            "nothing may escape the stage"
        );
        assert!(!root.exists());
        Ok(())
    }

    #[test]
    fn a_symlinked_database_is_refused_even_when_the_log_is_listed_first() -> Result<()> {
        // Call the check directly on a stage whose log and database link both
        // exist; whichever the listing reaches first, the link is refused.
        for _ in 0..3 {
            let work = tempfile::tempdir()?;
            fs::write(work.path().join("real.db"), [0u8; 4096])?;
            std::os::unix::fs::symlink(work.path().join("real.db"), work.path().join("a.db"))?;
            fs::write(work.path().join("a.db-wal"), wal_header(4096))?;
            let error = check_restored_sqlite_files(work.path()).unwrap_err();
            assert!(error.to_string().contains("symbolic link"), "{error:#}");
            assert!(
                work.path().join("a.db-wal").exists(),
                "a link must not make the log look orphaned"
            );
        }
        Ok(())
    }

    #[test]
    fn restore_keeps_harmless_symlinks() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        fs::write(root.join("notes.txt"), "hello")?;
        std::os::unix::fs::symlink("notes.txt", root.join("latest"))?;
        let output = work.path().join("backup");
        create(&root, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        restore(&output, &root)?;
        assert!(root.join("latest").is_symlink());
        Ok(())
    }

    #[test]
    fn an_orphan_wal_is_dropped_with_its_shm_and_the_rest_is_restored() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        fs::write(root.join("cache.db-wal"), wal_header(8192))?;
        fs::write(root.join("cache.db-shm"), [0u8; 32])?;
        let output = work.path().join("backup");
        create(&root, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        restore(&output, &root)?;
        assert!(!root.join("cache.db-wal").exists());
        assert!(!root.join("cache.db-shm").exists());
        // The paired log and the data survived.
        assert!(root.join("spectral/permagent.db-wal").is_file());
        // A database created at that path later cannot pick the old log up.
        let conn = rusqlite::Connection::open(root.join("cache.db"))?;
        conn.pragma_update(None, "page_size", 4096)?;
        conn.execute_batch("CREATE TABLE t(v)")?;
        Ok(())
    }

    /// Back up a good profile after `tweak`, then restore it; return the error
    /// (or None) and whether the profile now exists.
    fn restore_after(
        tweak: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<(Option<anyhow::Error>, bool)> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        tweak(&root, work.path())?;
        let output = work.path().join("backup");
        // The backup is written without the check `create` makes, as an older
        // build or a hand-made archive would have.
        write_backup(&root.canonicalize()?, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        let result = restore(&output, &root).err();
        Ok((result, root.exists()))
    }

    #[test]
    fn restore_refuses_a_database_link_to_a_database_inside_or_outside_the_profile() -> Result<()> {
        // (a) no `-wal` beside the link: SQLite would open `<target>-wal`.
        // The targets are RELATIVE and stay in the profile, so only the rule
        // for the `spectral` folder can refuse them.
        let (error, published) = restore_after(|root, _| {
            fs::rename(root.join("spectral/permagent.db"), root.join("moved.db"))?;
            fs::remove_file(root.join("spectral/permagent.db-wal"))?;
            fs::remove_file(root.join("spectral/permagent.db-shm")).ok();
            std::os::unix::fs::symlink("../moved.db", root.join("spectral/permagent.db"))?;
            Ok(())
        })?;
        let error = error.expect("restore must refuse");
        assert!(
            error.to_string().contains("session database folder"),
            "{error:#}"
        );
        assert!(!published);
        Ok(())
    }

    #[test]
    fn restore_refuses_a_spectral_folder_that_is_a_link() -> Result<()> {
        // (b) the whole folder is a relative link to another folder inside
        // the profile, which holds the database.
        let (error, published) = restore_after(|root, _| {
            fs::rename(root.join("spectral"), root.join("other"))?;
            std::os::unix::fs::symlink("other", root.join("spectral"))?;
            Ok(())
        })?;
        let error = error.expect("restore must refuse");
        assert!(
            error.to_string().contains("session database folder"),
            "{error:#}"
        );
        assert!(!published);
        Ok(())
    }

    #[test]
    fn restore_refuses_any_link_under_spectral_whatever_its_target() -> Result<()> {
        // Relative and absolute, directly under it, nested, and spelled with
        // another case (the default APFS volume is case-insensitive).
        for (at, target) in [
            ("spectral/notes", "permagent.db"),
            ("spectral/sub/deep", "../permagent.db"),
            ("spectral/abs", "/etc/hosts"),
            ("Spectral/notes", "x"),
            ("SPECTRAL/notes", "x"),
        ] {
            let (error, published) = restore_after(|root, _| {
                let link = root.join(at);
                fs::create_dir_all(link.parent().unwrap())?;
                std::os::unix::fs::symlink(target, link)?;
                Ok(())
            })?;
            let error = error.unwrap_or_else(|| panic!("{at} -> {target}: must refuse"));
            assert!(
                error.to_string().contains("session database folder"),
                "{at}: {error:#}"
            );
            assert!(!published);
        }
        Ok(())
    }

    #[test]
    fn create_refuses_a_profile_that_restore_would_refuse() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        std::os::unix::fs::symlink("permagent.db", root.join("spectral/notes"))?;
        let output = work.path().join("backup");
        let error = create(&root, &output).unwrap_err();
        assert!(
            format!("{error:#}").contains("session database folder"),
            "{error:#}"
        );
        assert!(!output.exists());
        Ok(())
    }

    #[test]
    fn restore_refuses_relative_folder_links_that_leave_the_profile() -> Result<()> {
        // (c) climbing out, and climbing through another link.
        let cases: [(&str, &str); 3] = [
            ("worker-env", "../../outside"),
            ("deep/er/link", "../../../outside"),
            ("deep/er/link", "../../er/../../.."),
        ];
        for (link, target) in cases {
            let (error, published) = restore_after(|root, _| {
                let at = root.join(link);
                fs::create_dir_all(at.parent().unwrap())?;
                std::os::unix::fs::symlink(target, &at)?;
                Ok(())
            })?;
            let error = error.unwrap_or_else(|| panic!("{link} -> {target}: must refuse"));
            assert!(error.to_string().contains("symbolic link"), "{error:#}");
            assert!(!published);
        }
        Ok(())
    }

    #[test]
    fn restore_refuses_a_link_that_climbs_out_through_a_link_that_reaches_the_root() -> Result<()> {
        // `x` is depth-legal: three folders down, three `..` up, so it
        // resolves to the profile root. `L -> x/..` then resolves one folder
        // ABOVE the root, but a lexical check that ignores `x` being a link
        // would count it as an ordinary folder and let it through. Only the
        // rule "climb only at the start" stops it.
        let (error, published) = restore_after(|root, _| {
            fs::create_dir_all(root.join("a/b/c"))?;
            std::os::unix::fs::symlink("../../..", root.join("a/b/c/x"))?;
            std::os::unix::fs::symlink("x/..", root.join("a/b/c/L"))?;
            Ok(())
        })?;
        let error = error.expect("restore must refuse");
        assert!(
            error
                .to_string()
                .contains("climbs out of a folder it entered"),
            "{error:#}"
        );
        assert!(!published);

        // The first link alone is fine.
        let (error, published) = restore_after(|root, _| {
            fs::create_dir_all(root.join("a/b/c"))?;
            std::os::unix::fs::symlink("../../..", root.join("a/b/c/x"))?;
            Ok(())
        })?;
        assert!(error.is_none(), "{error:#?}");
        assert!(published);
        Ok(())
    }

    /// A virtual environment the way `python3 -m venv` makes it: interpreter
    /// links with ABSOLUTE targets. Falls back to a hand-made link when there
    /// is no python3 here.
    fn make_venv(venv: &Path) -> Result<()> {
        let made = std::process::Command::new("python3")
            .args(["-m", "venv", "--without-pip"])
            .arg(venv)
            .output()
            .is_ok_and(|out| out.status.success());
        if !made {
            fs::create_dir_all(venv.join("bin"))?;
            let interpreter = venv.parent().unwrap().join("python-real");
            fs::write(&interpreter, "#!/bin/sh\n")?;
            std::os::unix::fs::symlink(&interpreter, venv.join("bin/python3"))?;
            fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n")?;
        }
        Ok(())
    }

    fn absolute_links_under(dir: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                absolute_links_under(&entry.path(), found)?;
            } else if entry.file_type()?.is_symlink() && fs::read_link(entry.path())?.is_absolute()
            {
                found.push(entry.path());
            }
        }
        Ok(())
    }

    #[test]
    fn a_worker_venv_with_absolute_links_is_backed_up_and_restored_without_them() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        let venv = root.join("worker-env/runs/run-1/venv");
        fs::create_dir_all(venv.parent().unwrap())?;
        make_venv(&venv)?;
        let mut before = Vec::new();
        absolute_links_under(&venv, &mut before)?;
        assert!(!before.is_empty(), "the venv must have an absolute link");
        // A relative link next to it must survive.
        std::os::unix::fs::symlink("venv", root.join("worker-env/runs/run-1/current"))?;

        let output = work.path().join("backup");
        create(&root, &output)?; // not refused at backup time
        fs::rename(&root, work.path().join("saved"))?;
        let report = restore(&output, &root)?;

        let mut after = Vec::new();
        absolute_links_under(&root, &mut after)?;
        assert!(after.is_empty(), "absolute links survived: {after:?}");
        assert_eq!(report.dropped_links.len(), before.len());
        for link in &report.dropped_links {
            assert!(link.starts_with("worker-env"), "{link:?}");
            assert!(!root.join(link).exists() && root.join(link).symlink_metadata().is_err());
        }
        assert!(root.join("worker-env/runs/run-1/current").is_symlink());
        assert!(venv.join("pyvenv.cfg").is_file());
        assert!(root.join("spectral/permagent.db").is_file());
        Ok(())
    }

    #[test]
    fn absolute_links_outside_worker_env_and_spectral_are_kept() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        fs::create_dir_all(root.join("tools"))?;
        std::os::unix::fs::symlink("/usr/bin/env", root.join("tools/env"))?;
        std::os::unix::fs::symlink("/usr", root.join("usr-link"))?;
        let output = work.path().join("backup");
        create(&root, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        let report = restore(&output, &root)?;
        assert!(report.dropped_links.is_empty());
        assert_eq!(
            fs::read_link(root.join("tools/env"))?,
            Path::new("/usr/bin/env")
        );
        assert!(root.join("usr-link").is_symlink());
        Ok(())
    }

    #[test]
    fn a_wal_with_another_case_is_still_a_wal() -> Result<()> {
        // `x.db-WAL` is the log of `x.db` for SQLite on a case-insensitive
        // volume (probed: it reads the rows out of it).
        for spelling in ["permagent.db-WAL", "permagent.db-Wal"] {
            let work = tempfile::tempdir()?;
            let root = profile_with_wal(work.path(), 4096, 8192)?;
            fs::rename(
                root.join("spectral/permagent.db-wal"),
                root.join("spectral").join(spelling),
            )?;
            let error = check_restored_sqlite_files(&root).unwrap_err();
            assert!(
                error.to_string().contains("page size"),
                "{spelling}: {error:#}"
            );
        }
        Ok(())
    }

    #[test]
    fn an_orphan_wal_with_another_case_is_dropped_with_its_shm() -> Result<()> {
        let work = tempfile::tempdir()?;
        fs::write(work.path().join("cache.db-WAL"), wal_header(8192))?;
        fs::write(work.path().join("cache.db-SHM"), [0u8; 32])?;
        check_restored_sqlite_files(work.path())?;
        assert!(fs::read_dir(work.path())?.next().is_none());
        Ok(())
    }

    #[test]
    fn a_symlinked_wal_with_another_case_is_refused() -> Result<()> {
        let work = tempfile::tempdir()?;
        fs::write(work.path().join("real"), wal_header(8192))?;
        std::os::unix::fs::symlink("real", work.path().join("a.db-WAL"))?;
        let error = check_restored_sqlite_files(work.path()).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error:#}");
        Ok(())
    }

    #[test]
    fn restore_keeps_relative_links_that_stay_inside() -> Result<()> {
        let (error, published) = restore_after(|root, _| {
            fs::create_dir_all(root.join("a/b"))?;
            fs::create_dir_all(root.join("c"))?;
            std::os::unix::fs::symlink("../../c", root.join("a/b/up"))?;
            std::os::unix::fs::symlink("./c", root.join("here"))?;
            Ok(())
        })?;
        assert!(error.is_none(), "{error:#?}");
        assert!(published);
        Ok(())
    }

    #[test]
    fn a_file_that_only_looks_like_a_wal_is_not_deleted() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = profile_with_wal(work.path(), 4096, 4096)?;
        fs::write(root.join("notes-wal"), b"my own notes, not a log")?;
        let output = work.path().join("backup");
        create(&root, &output)?;
        fs::rename(&root, work.path().join("saved"))?;
        restore(&output, &root)?;
        assert_eq!(
            fs::read(root.join("notes-wal"))?,
            b"my own notes, not a log"
        );
        Ok(())
    }
}
