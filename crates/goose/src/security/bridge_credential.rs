//! Local bridge credential for the daemon's loopback-only routes.
//!
//! 2026-11-06 (QA flow-tests, Area 6 S1 / SUMMARY P0 #1): `require_loopback`
//! trusted the socket peer address, but remote access is `tailscale serve`, a
//! local reverse proxy — every tailnet request reaches the daemon from
//! 127.0.0.1. Peer address and forwarding headers cannot tell a same-box caller
//! from a proxied one, so the bridge routes (`/api/browser/{navigate,
//! content/read, snapshot/read, act}`, `/api/desktop/*`) now also require a
//! credential no tailnet peer holds.
//!
//! The daemon mints a fresh random token at startup ([`install_for_daemon`]),
//! keeps it in-process for its own agent tools, and writes it 0600 to
//! `<data_dir>/secrets/bridge_token` (never the Keychain) for same-user,
//! out-of-process callers such as a CLI session. Callers send it in
//! [`HEADER`]; [`for_client`] finds it.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::config::paths::Paths;

/// Request header that carries the bridge credential.
pub const HEADER: &str = "x-permagent-bridge-token";

/// The token this process minted, if it is the daemon.
static PROCESS_TOKEN: OnceLock<String> = OnceLock::new();

/// Where the daemon publishes the token for out-of-process local callers.
pub fn default_path() -> PathBuf {
    Paths::data_dir().join("secrets").join("bridge_token")
}

/// Daemon startup: mint (once per process) the bridge credential, publish it
/// to [`default_path`] and return it. A failed write is logged, not fatal: the
/// daemon's own in-process tools still get the token from memory.
pub fn install_for_daemon() -> &'static str {
    let token = PROCESS_TOKEN.get_or_init(|| hex::encode(rand::random::<[u8; 32]>()));
    if let Err(e) = publish(&default_path(), token) {
        tracing::error!(
            target: "permagentd::auth",
            "failed to write bridge token file: {e}; only in-process callers can use the bridge"
        );
    }
    token
}

/// The credential the daemon expects, or `None` if this process never
/// installed one (the guard then fails closed for bridge-token callers).
pub fn expected() -> Option<&'static str> {
    PROCESS_TOKEN.get().map(String::as_str)
}

/// The credential a local caller should send: this process's own token when
/// running inside the daemon, otherwise the published file.
pub fn for_client() -> Option<String> {
    if let Some(t) = PROCESS_TOKEN.get() {
        return Some(t.clone());
    }
    read(&default_path())
}

fn publish(path: &Path, token: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        crate::config::secure_fs::ensure_private_dir(dir)?;
    }
    crate::config::secure_fs::write_private_file(path, token.as_bytes())
}

fn read(path: &Path) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_token_round_trips_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets").join("bridge_token");
        publish(&path, "abc123").unwrap();
        assert_eq!(read(&path).as_deref(), Some("abc123"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn missing_or_empty_file_yields_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bridge_token");
        assert_eq!(read(&path), None);
        std::fs::write(&path, "  \n").unwrap();
        assert_eq!(read(&path), None);
    }
}
