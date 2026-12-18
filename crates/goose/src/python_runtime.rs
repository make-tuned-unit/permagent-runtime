//! Venv + pip for user checkouts we start (Picker, Polybot).
//!
//! Homebrew Python on this machine returns an empty `platform.mac_ver()`,
//! which breaks `ensurepip` and `uv`'s interpreter probe. Prefer `uv` and
//! let it pick a managed CPython. Fall back to `python3 -m venv` only when
//! `uv` is not on PATH.

use std::path::{Path, PathBuf};

/// Create `venv` if it does not already have a `bin/python`.
pub async fn ensure_venv(venv: &Path) -> Result<PathBuf, String> {
    let python = venv.join("bin/python");
    if python.is_file() {
        return Ok(python);
    }
    if which("uv").is_some() {
        run("uv", &["venv", &venv.to_string_lossy()]).await?;
        if python.is_file() {
            return Ok(python);
        }
    }
    let interpreter = which("python3.12")
        .or_else(|| which("python3"))
        .ok_or("python3 is not on PATH")?;
    run(
        &interpreter.to_string_lossy(),
        &["-m", "venv", &venv.to_string_lossy()],
    )
    .await?;
    if python.is_file() {
        Ok(python)
    } else {
        Err(format!(
            "created {} but bin/python is missing",
            venv.display()
        ))
    }
}

/// `pip install` into an existing venv. `extra` is appended after
/// `pip install` (package names, or `-r requirements.txt`).
pub async fn pip_install(venv: &Path, extra: &[&str]) -> Result<(), String> {
    let python = venv.join("bin/python");
    if !python.is_file() {
        return Err(format!("no python in {}", venv.display()));
    }
    if which("uv").is_some() {
        let mut args = vec![
            "pip".into(),
            "install".into(),
            "--python".into(),
            python.display().to_string(),
        ];
        args.extend(extra.iter().map(|s| (*s).to_string()));
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        return run("uv", &refs).await.map(|_| ());
    }
    let mut args = vec!["-m".into(), "pip".into(), "install".into()];
    args.extend(extra.iter().map(|s| (*s).to_string()));
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    run(&python.to_string_lossy(), &refs).await.map(|_| ())
}

fn which(bin: &str) -> Option<PathBuf> {
    let Ok(out) = std::process::Command::new("which").arg(bin).output() else {
        return None;
    };
    if !out.status.success() {
        return None;
    }
    let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    p.is_file().then_some(p)
}

async fn run(bin: &str, args: &[&str]) -> Result<String, String> {
    // A caller that times out drops this future; the install must not keep
    // running unseen (and race the next attempt on the same environment).
    let out = tokio::process::Command::new(bin)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("{bin} could not run: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod kill_on_drop_tests {
    use super::*;

    /// A timed-out `run` must take its process with it.
    #[tokio::test]
    async fn a_timed_out_run_kills_its_process() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("echo $$ > {}; exec sleep 30", pid_file.display());
        let r = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            run("sh", &["-c", &script]),
        )
        .await;
        assert!(r.is_err(), "the stub should still have been running");
        let pid = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .to_string();
        let alive = || {
            std::process::Command::new("kill")
                .args(["-0", &pid])
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        for _ in 0..50 {
            if !alive() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("process {pid} survived the timeout");
    }
}
