//! File operations for an owner-selected local dependency advisory.
//! Walk descriptor-relative from the journaled checkout. Never follow links.
//! Write by replacement so an existing inode is never modified through an alias.
use super::{CallToolResult, Content, JsonObject};
use anyhow::{bail, Result};
use std::path::Path;

#[cfg(not(unix))]
pub(super) fn call(_: &Path, _: &str, _: &str, _: Option<JsonObject>) -> Result<CallToolResult> {
    bail!("Worktree-confined passive editing is unavailable on this platform")
}

#[cfg(unix)]
pub(super) fn call(
    root: &Path,
    manifest: &str,
    tool: &str,
    args: Option<JsonObject>,
) -> Result<CallToolResult> {
    use super::{edit, DeveloperClient, FileEditParams, FileReadParams, FileWriteParams};
    use anyhow::Context;
    use rustix::fs::{openat, renameat, unlinkat, AtFlags, Mode, OFlags, CWD};
    use std::{
        fs::File,
        io::{Read, Write},
        os::unix::fs::MetadataExt,
        path::Component,
    };

    let args = args.context("Missing file arguments")?;
    let raw = args
        .get("path")
        .and_then(|v| v.as_str())
        .context("Name a file inside the goal worktree")?;
    let named = std::path::PathBuf::from(raw);
    let relative = if named.is_absolute() {
        named.strip_prefix(root)?
    } else {
        named.as_path()
    };
    let name = relative.file_name().context("Name a file")?;
    let writing = match tool {
        "write" | "edit" => true,
        "read" => false,
        _ => bail!("Passive advisory workers have only local read, write and edit tools"),
    };
    for component in relative.components() {
        let Component::Normal(part) = component else {
            bail!("Use a normal checkout-relative path");
        };
        let part = part.to_str().context("Invalid filename")?;
        if part.starts_with('.')
            || crate::strix::is_secret_name(part)
            || crate::strix::SECRET_DIRS
                .iter()
                .any(|name| part.eq_ignore_ascii_case(name))
        {
            bail!("Repository controls and credential paths are outside this advisory");
        }
    }
    let manifest_or_test = relative == Path::new(manifest)
        || crate::tool_monitor::is_test_path(relative.to_str().context("Invalid filename")?);
    let project_readme = relative.parent() == Some(Path::new(""))
        && name.to_str().is_some_and(|name| {
            ["README", "README.md", "README.rst", "README.txt"]
                .iter()
                .any(|known| name.eq_ignore_ascii_case(known))
        });
    if !manifest_or_test && (writing || !project_readme) {
        bail!(
            "Use the validated manifest, focused local tests, or the root README for instructions"
        );
    }

    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut dir = openat(CWD, "/", dir_flags, Mode::empty())?;
    if !root.is_absolute() {
        bail!("The native attempt did not bind an absolute checkout");
    }
    for component in root
        .join(relative.parent().context("Missing parent")?)
        .components()
    {
        match component {
            Component::RootDir => (),
            Component::Normal(part) => dir = openat(&dir, part, dir_flags, Mode::empty())?,
            _ => bail!("Invalid checkout directory"),
        }
    }

    // Keep reads and replacement writes bounded even for non-text fixtures.
    const LIMIT: usize = 4 * 1024 * 1024;
    let mut original = String::new();
    let read_flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let (mode, existed) = match openat(&dir, name, read_flags, Mode::empty()) {
        Ok(fd) => {
            let file = File::from(fd);
            let meta = file.metadata()?;
            if !meta.is_file() || meta.nlink() != 1 || meta.len() > LIMIT as u64 {
                bail!("Expected one bounded, regular worktree text file");
            }
            file.take(LIMIT as u64 + 1).read_to_string(&mut original)?;
            if original.len() > LIMIT {
                bail!("File exceeds the passive editing size limit");
            }
            (Mode::from_bits_truncate((meta.mode() & 0o777) as _), true)
        }
        Err(rustix::io::Errno::NOENT) if tool == "write" => {
            (Mode::from_bits_truncate(0o644), false)
        }
        Err(e) => return Err(e.into()),
    };
    let content = match tool {
        "read" => {
            let p = DeveloperClient::parse_args::<FileReadParams>(Some(args))
                .map_err(anyhow::Error::msg)?;
            let body = if p.start_line.is_none() && p.end_line.is_none() {
                edit::cap_unpaged(&original)
            } else {
                edit::apply_line_range(&original, p.start_line, p.end_line)
            };
            return Ok(CallToolResult::success(vec![Content::text(body)]));
        }
        "write" => {
            DeveloperClient::parse_args::<FileWriteParams>(Some(args))
                .map_err(anyhow::Error::msg)?
                .content
        }
        "edit" => {
            let p = DeveloperClient::parse_args::<FileEditParams>(Some(args))
                .map_err(anyhow::Error::msg)?;
            edit::flexible_replace(&original, &p.before, &p.after)
                .map_err(anyhow::Error::msg)?
                .new_content
        }
        _ => unreachable!(),
    };
    if content.len() > LIMIT {
        bail!("Change exceeds the passive editing size limit");
    }
    const FINISH: &str = "When your requested edits are complete, return a short final text report. The host checkpoints the worktree and runs its offline checks.";
    if existed && content == original {
        return Ok(CallToolResult::success(vec![Content::text(format!(
            "The file already contains this content. {FINISH}"
        ))]));
    }
    let staging = format!(".permagent-write-{}", uuid::Uuid::new_v4());
    let fd = openat(
        &dir,
        staging.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    let mut file = File::from(fd);
    let result: Result<()> = (|| {
        file.write_all(content.as_bytes())?;
        rustix::fs::fchmod(&file, mode)?;
        file.sync_all()?;
        renameat(&dir, staging.as_str(), &dir, name)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(&dir, staging.as_str(), AtFlags::empty());
    }
    result?;
    Ok(CallToolResult::success(vec![Content::text(format!(
        "Saved the local worktree file. {FINISH}"
    ))]))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn passive_worker_files_are_local_bounded_and_keep_repository_controls_private() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("fixture");
        fs::create_dir(&root).unwrap();
        let pin = "requirements.txt";
        fs::write(root.join(pin), "benign==1.0\n").unwrap();
        let run = |tool, args: Value| call(&root, pin, tool, args.as_object().cloned());
        assert!(run("read", json!({"path":pin})).is_ok());
        run("edit", json!({"path":pin, "before":"1.0", "after":"1.1"})).unwrap();
        assert_eq!(fs::read_to_string(root.join(pin)).unwrap(), "benign==1.1\n");
        run(
            "write",
            json!({"path":"test_pin.py", "content":"# focused regression"}),
        )
        .unwrap();
        use std::os::unix::fs::MetadataExt;
        let saved_inode = root.join("test_pin.py").metadata().unwrap().ino();
        let repeated = run(
            "write",
            json!({"path":"test_pin.py","content":"# focused regression"}),
        )
        .unwrap();
        let repeated = serde_json::to_string(&repeated).unwrap();
        assert!(repeated.contains("already contains") && repeated.contains("final text report"));
        assert_eq!(
            saved_inode,
            root.join("test_pin.py").metadata().unwrap().ino()
        );
        run("write", json!({"path":"test_empty.py","content":""})).unwrap();
        assert!(root.join("test_empty.py").is_file());
        let outside = tmp.path().join("unchanged");
        fs::write(&outside, "isolated").unwrap();
        symlink(&outside, root.join("test_link.py")).unwrap();
        fs::hard_link(&outside, root.join("test_alias.py")).unwrap();
        symlink(tmp.path(), root.join("tests")).unwrap();
        for file in [
            "../unchanged",
            ".git/config",
            "test_link.py",
            "test_alias.py",
            "tests/unchanged",
        ] {
            assert!(run("read", json!({"path":file})).is_err());
            assert!(run("write", json!({"path":file, "content":"unavailable"})).is_err());
        }
        fs::write(root.join("README.md"), "Project instructions").unwrap();
        assert!(run("read", json!({"path":"README.md"})).is_ok());
        fs::create_dir(root.join("test")).unwrap();
        fs::write(root.join("test/credentials.json"), "private fixture").unwrap();
        assert!(run("read", json!({"path":"test/credentials.json"})).is_err());
        fs::write(root.join("notes.txt"), "unrelated").unwrap();
        assert!(run("read", json!({"path":"notes.txt"})).is_err());
        assert!(run("read", json!({"path":outside})).is_err());
        assert!(run(
            "write",
            json!({"path":"README.md", "content":"unavailable"})
        )
        .is_err());
        assert!(run("shell", json!({"path":pin})).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "isolated");
    }
}
