//! Cold, same-path recovery for the full local profile. The recorded path matters:
//! existing session attachments and project records can contain absolute paths.
use anyhow::{ensure, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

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

    let destination = new_path(output)?;
    ensure!(
        !destination.starts_with(&root),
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
    archive.append_dir_all("", &root)?;
    let writer = archive.into_inner()?;
    writer.into_inner()?.sync_all()?;

    let manifest = Manifest {
        version: 1,
        profile: root,
        sha256: HashReader::open(&tar_path)?.finish()?,
    };
    let mut file = private_file(&stage.path().join("manifest.json"))?;
    serde_json::to_writer_pretty(&mut file, &manifest)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    publish(stage, &destination)
}

pub fn restore(backup: &Path, root: &Path) -> Result<()> {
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
    ensure!(
        stage.path().join("spectral/permagent.db").is_file(),
        "profile archive is missing its session database"
    );
    publish(stage, &destination)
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
}
