//! Peekaboo helper functions for macOS GUI automation via the Peekaboo CLI.
//!
//! These are used by `ComputerControllerServer` on macOS to auto-install
//! and invoke peekaboo. This module does not expose its own MCP server —
//! peekaboo is accessed through the `computer_control` tool on macOS.

pub const BREW_FORMULA: &str = "steipete/tap/peekaboo";

/// Environment variable the OWNER sets to approve installing Peekaboo from its
/// third-party Homebrew tap. The agent cannot set the app's environment, and
/// nothing installs without it.
pub const INSTALL_APPROVAL_ENV: &str = "PERMAGENT_APPROVE_PEEKABOO_INSTALL";

/// True only when the owner explicitly approved the install.
pub fn install_approved() -> bool {
    approval_value_is_yes(std::env::var(INSTALL_APPROVAL_ENV).ok().as_deref())
}

fn approval_value_is_yes(v: Option<&str>) -> bool {
    matches!(
        v.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes")
    )
}

#[cfg(test)]
mod tests {
    use super::approval_value_is_yes;

    #[test]
    fn install_requires_an_explicit_yes() {
        assert!(!approval_value_is_yes(None));
        assert!(!approval_value_is_yes(Some("")));
        assert!(!approval_value_is_yes(Some("0")));
        assert!(!approval_value_is_yes(Some("maybe")));
        for yes in ["1", "true", "TRUE", " yes "] {
            assert!(approval_value_is_yes(Some(yes)), "{yes}");
        }
    }
}

pub fn is_peekaboo_installed() -> bool {
    std::process::Command::new("which")
        .arg("peekaboo")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn resolve_brew() -> Option<String> {
    if let Ok(output) = std::process::Command::new("which").arg("brew").output() {
        if output.status.success() {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !path.is_empty() {
                return Some(path);
            }
        }
    }

    for candidate in &["/opt/homebrew/bin/brew", "/usr/local/bin/brew"] {
        if std::path::Path::new(candidate).exists() {
            return Some(candidate.to_string());
        }
    }

    None
}

pub fn auto_install_peekaboo() -> Result<(), String> {
    let brew = resolve_brew().ok_or_else(|| {
        "Homebrew is not installed. Install Homebrew first (https://brew.sh), then run: brew install steipete/tap/peekaboo".to_string()
    })?;

    tracing::info!("Running: {} install {}", brew, BREW_FORMULA);

    let output = std::process::Command::new(&brew)
        .args(["install", BREW_FORMULA])
        .output()
        .map_err(|e| format!("Failed to run brew: {}", e))?;

    if output.status.success() {
        if is_peekaboo_installed() {
            return Ok(());
        }
        // brew succeeded but binary not on PATH — try adding brew bin
        if let Ok(prefix_output) = std::process::Command::new(&brew)
            .args(["--prefix"])
            .output()
        {
            let prefix = String::from_utf8_lossy(&prefix_output.stdout)
                .trim()
                .to_string();
            let bin_path = format!("{}/bin/peekaboo", prefix);
            if std::path::Path::new(&bin_path).exists() {
                if let Ok(current_path) = std::env::var("PATH") {
                    std::env::set_var("PATH", format!("{}/bin:{}", prefix, current_path));
                    if is_peekaboo_installed() {
                        return Ok(());
                    }
                }
            }
        }
        Err("brew install succeeded but peekaboo binary not found on PATH".to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err(format!(
            "brew install failed (exit {}):\n{}{}",
            output.status,
            stderr.trim(),
            if stdout.trim().is_empty() {
                String::new()
            } else {
                format!("\n{}", stdout.trim())
            }
        ))
    }
}
