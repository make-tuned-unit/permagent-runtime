use anyhow::{Context, Result};
use serde_json;
use std::path::PathBuf;
use std::process::Command;

pub(super) const PLIST_LABEL: &str = "ai.permagent.daemon";
const DEFAULT_PORT: u16 = 3001;

fn plist_path() -> PathBuf {
    let home = dirs::home_dir().expect("could not determine home directory");
    home.join("Library/LaunchAgents/ai.permagent.daemon.plist")
}

/// The wedge watchdog `permagent setup` installs beside the daemon agent. It
/// has to be loaded and unloaded with the daemon: left loaded against a stopped
/// service it logs an unreachable tick forever and files a bogus wedge capture.
fn watchdog_plist_path() -> PathBuf {
    let home = dirs::home_dir().expect("could not determine home directory");
    home.join("Library/LaunchAgents/ai.permagent.daemon-watchdog.plist")
}

fn logs_dir() -> PathBuf {
    let home = dirs::home_dir().expect("could not determine home directory");
    home.join(".permagent/logs")
}

/// The config the daemon port is read from.
///
/// Resolved through `Paths`, NOT `$HOME`, so a process running under
/// `PERMAGENT_PATH_ROOT` (every eval run gets a fresh one) reads its own root's
/// config and never the operator's. Unrooted it is `~/.permagent/config.yaml`,
/// exactly as before.
fn config_path() -> PathBuf {
    permagent::config::paths::Paths::in_config_dir("config.yaml")
}

/// Where the daemon's bearer token lives.
///
/// The daemon WRITES it at `Paths::data_dir()/secrets/daemon_token.json`
/// (`goose-server/src/state.rs`, `load_or_create_daemon_token`) and `permagent
/// doctor` already reads it there. This reader used to join `$HOME` by hand,
/// which ignored `PERMAGENT_PATH_ROOT`: an eval run with a fresh root still
/// picked up the operator's real token, reached the operator's live daemon over
/// loopback, and `brain_sync` injected the operator's private Brain recall into
/// the eval model's prompt (and wrote eval turns and spend back into it). Rooted
/// here, a fresh root holds no token, so every daemon bridge fails closed.
fn daemon_token_path() -> PathBuf {
    permagent::config::paths::Paths::in_data_dir("secrets").join("daemon_token.json")
}

pub fn read_daemon_port() -> u16 {
    let path = config_path();
    if let Ok(contents) = std::fs::read_to_string(&path) {
        if let Ok(yaml) = serde_yaml::from_str::<serde_yaml::Value>(&contents) {
            if let Some(port) = yaml
                .get("daemon")
                .and_then(|d| d.get("port"))
                .and_then(|p| p.as_u64())
            {
                return port as u16;
            }
        }
    }
    DEFAULT_PORT
}

/// Returns the daemon WebSocket URL (ws://127.0.0.1:<port>).
pub fn daemon_ws_url() -> Result<String> {
    let port = read_daemon_port();
    Ok(format!("ws://127.0.0.1:{}", port))
}

/// Loads the daemon token from `<path root>/secrets/daemon_token.json`
/// (`~/.permagent/secrets/daemon_token.json` when no root is set) — see
/// `daemon_token_path`.
pub fn load_daemon_token() -> Result<String> {
    let path = daemon_token_path();
    let contents = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read daemon token from {}", path.display()))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&contents).context("failed to parse daemon_token.json")?;
    parsed
        .get("token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .context("daemon_token.json missing 'token' field")
}

fn find_permagentd_binary() -> Result<String> {
    // Try `which permagentd` first
    let output = Command::new("which")
        .arg("permagentd")
        .output()
        .context("failed to run `which permagentd`")?;

    if output.status.success() {
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !path.is_empty() {
            return Ok(path);
        }
    }

    // Fallback: cargo build output
    let home = dirs::home_dir().expect("could not determine home directory");
    let cargo_path = home.join(".cargo/bin/permagentd");
    if cargo_path.exists() {
        return Ok(cargo_path.to_string_lossy().to_string());
    }

    anyhow::bail!(
        "permagentd binary not found. Build with `cargo install --path crates/goose-server` or ensure it is on PATH."
    )
}

fn generate_plist(binary_path: &str, port: u16) -> String {
    let home = dirs::home_dir().expect("could not determine home directory");
    let home_str = home.to_string_lossy();
    let cargo_bin = home.join(".cargo/bin").to_string_lossy().to_string();

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{PLIST_LABEL}</string>

    <key>ProgramArguments</key>
    <array>
        <string>{binary_path}</string>
        <string>agent</string>
        <string>--host</string>
        <string>127.0.0.1</string>
        <string>--port</string>
        <string>{port}</string>
    </array>

    <key>RunAtLoad</key>
    <true/>

    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>

    <key>StandardOutPath</key>
    <string>{home_str}/.permagent/logs/daemon.log</string>

    <key>StandardErrorPath</key>
    <string>{home_str}/.permagent/logs/daemon.err</string>

    <key>EnvironmentVariables</key>
    <dict>
        <key>HOME</key>
        <string>{home_str}</string>
        <key>PATH</key>
        <string>{cargo_bin}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
        <key>PERMAGENT_CONFIG</key>
        <string>{home_str}/.permagent/config.yaml</string>
        <key>PERMAGENT_SPECTRAL_DB</key>
        <string>{home_str}/.permagent/spectral/permagent.db</string>
    </dict>

    <key>ProcessType</key>
    <string>Standard</string>
</dict>
</plist>
"#
    )
}

pub fn handle_start() -> Result<()> {
    let plist = plist_path();
    let port = read_daemon_port();

    // Ensure logs directory exists
    let logs = logs_dir();
    std::fs::create_dir_all(&logs).context("failed to create logs directory")?;

    // Generate plist if it doesn't exist
    if !plist.exists() {
        let binary_path = find_permagentd_binary()?;
        let content = generate_plist(&binary_path, port);

        // Ensure LaunchAgents directory exists
        if let Some(parent) = plist.parent() {
            std::fs::create_dir_all(parent).context("failed to create LaunchAgents directory")?;
        }

        std::fs::write(&plist, &content)
            .with_context(|| format!("failed to write plist to {}", plist.display()))?;
        println!("Generated plist at {}", plist.display());
    }

    // Load via launchctl
    let status = Command::new("launchctl")
        .args(["load", &plist.to_string_lossy()])
        .status()
        .context("failed to run launchctl load")?;

    let watchdog = watchdog_plist_path();
    if watchdog.exists() {
        let _ = Command::new("launchctl")
            .args(["load", &watchdog.to_string_lossy()])
            .status();
    }

    if status.success() {
        println!("Permagent daemon started (port {port})");
    } else {
        eprintln!("launchctl load exited with status {status}");
        eprintln!("The daemon may already be loaded. Try: permagent restart");
    }

    Ok(())
}

pub fn handle_stop() -> Result<()> {
    let plist = plist_path();

    if !plist.exists() {
        println!(
            "Daemon plist not found at {}. Nothing to stop.",
            plist.display()
        );
        return Ok(());
    }

    // Watchdog first, so it cannot see the shutdown as a wedge.
    let watchdog = watchdog_plist_path();
    if watchdog.exists() {
        let _ = Command::new("launchctl")
            .args(["unload", &watchdog.to_string_lossy()])
            .status();
    }

    let status = Command::new("launchctl")
        .args(["unload", &plist.to_string_lossy()])
        .status()
        .context("failed to run launchctl unload")?;

    if status.success() {
        println!("Permagent daemon stopped.");
    } else {
        eprintln!("launchctl unload exited with status {status}. Daemon may not be running.");
    }

    Ok(())
}

pub fn handle_restart() -> Result<()> {
    println!("Stopping daemon...");
    let _ = handle_stop();
    println!("Starting daemon...");
    handle_start()
}

pub fn handle_status() -> Result<()> {
    let port = read_daemon_port();
    // The desktop app can own the daemon without a launch agent. Check the
    // listener before deciding whether starting another daemon is appropriate.
    let listening = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output()
        .ok()
        .and_then(|o| listener_probe_result(o.status.code(), !o.stderr.is_empty()));

    // Check launchctl list
    let output = Command::new("launchctl")
        .args(["list"])
        .output()
        .context("failed to run launchctl list")?;

    anyhow::ensure!(
        output.status.success(),
        "launchctl list failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Some((pid, exit_code)) = daemon_job(&stdout) {
        if pid == "-" {
            println!("Status:    not running (exit code: {exit_code})");
            println!("Port:      {port} (configured)");
        } else {
            println!("Status:    running");
            println!("PID:       {pid}");
            println!("Port:      {port}");
            if let Ok(ps_out) = Command::new("ps")
                .args(["-o", "etime=", "-p", pid])
                .output()
            {
                let stdout = String::from_utf8_lossy(&ps_out.stdout);
                let etime = stdout.trim();
                if !etime.is_empty() {
                    println!("Uptime:    {etime}");
                }
            }
        }
    } else {
        println!("Launch agent: not loaded");
        println!("Port:      {port} (configured)");
        println!("{}", unloaded_status_guidance(listening));
    }

    println!(
        "Listening:  {}",
        match listening {
            Some(true) => format!("yes (port {port}; listener identity not verified)"),
            Some(false) => format!("no (port {port} not open)"),
            None => "unknown (listener probe unavailable)".to_string(),
        }
    );

    Ok(())
}

fn daemon_job(listing: &str) -> Option<(&str, &str)> {
    listing.lines().find_map(|line| {
        let mut columns = line.split_whitespace();
        let pid = columns.next()?;
        let exit_code = columns.next()?;
        (columns.next()? == PLIST_LABEL).then_some((pid, exit_code))
    })
}

fn listener_probe_result(exit_code: Option<i32>, has_diagnostics: bool) -> Option<bool> {
    match (exit_code, has_diagnostics) {
        (Some(0), _) => Some(true),
        (Some(1), false) => Some(false),
        _ => None,
    }
}

fn unloaded_status_guidance(listening: Option<bool>) -> &'static str {
    match listening {
        Some(true) => "Port is occupied; the daemon may be managed by the desktop app. Run `permagent doctor` to verify its identity and health before starting another instance.",
        Some(false) => "Run `permagent start` to start the daemon.",
        None => "Listener state is unknown. Run `permagent doctor` before starting another instance.",
    }
}

pub fn handle_logs(err: bool) -> Result<()> {
    let logs = logs_dir();
    let file = if err {
        logs.join("daemon.err")
    } else {
        logs.join("daemon.log")
    };

    if !file.exists() {
        println!("Log file not found: {}", file.display());
        println!("Start the daemon first with `permagent start`.");
        return Ok(());
    }

    println!("Tailing {} (Ctrl+C to stop)...", file.display());

    let status = Command::new("tail")
        .args(["-f", &file.to_string_lossy()])
        .status()
        .context("failed to tail log file")?;

    if !status.success() {
        eprintln!("tail exited with status {status}");
    }

    Ok(())
}

pub fn handle_open() -> Result<()> {
    // Try to launch the Tauri desktop app first
    let app_path = "/Applications/Permagent.app";
    if std::path::Path::new(app_path).exists() {
        println!("Launching Permagent desktop app");
        Command::new("open")
            .arg("-a")
            .arg(app_path)
            .status()
            .context("failed to launch Permagent desktop app")?;
        return Ok(());
    }

    // Fall back to browser
    let port = read_daemon_port();
    let url = format!("http://localhost:{port}/ui/");

    println!("Opening {url}");

    Command::new("open")
        .arg(&url)
        .status()
        .context("failed to open browser")?;

    Ok(())
}

#[cfg(test)]
mod status_tests {
    use super::{daemon_job, listener_probe_result, unloaded_status_guidance};

    #[test]
    fn watchdog_is_a_different_launch_agent() {
        let watchdog = "38\t0\tai.permagent.daemon-watchdog\n";
        assert_eq!(daemon_job(watchdog), None);
        assert_eq!(
            daemon_job(&format!("{watchdog}-\t78\tai.permagent.daemon\n")),
            Some(("-", "78"))
        );
    }

    #[test]
    fn failed_listener_probe_is_not_an_absent_listener() {
        assert_eq!(listener_probe_result(Some(0), false), Some(true));
        assert_eq!(listener_probe_result(Some(1), false), Some(false));
        assert_eq!(listener_probe_result(Some(1), true), None);
        assert_eq!(listener_probe_result(None, false), None);
    }

    #[test]
    fn desktop_owned_listener_is_not_reported_as_a_stopped_daemon() {
        let guidance = unloaded_status_guidance(Some(true));
        assert!(guidance.contains("desktop app"));
        assert!(guidance.contains("verify its identity"));
        assert!(!guidance.contains("Run `permagent start`"));
    }

    #[test]
    fn unavailable_probe_does_not_recommend_a_duplicate_start() {
        assert!(unloaded_status_guidance(None).contains("unknown"));
        assert!(!unloaded_status_guidance(None).contains("Run `permagent start`"));
        assert!(unloaded_status_guidance(Some(false)).contains("Run `permagent start`"));
    }
}
