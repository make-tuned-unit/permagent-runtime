//! Set-up shared by the pre-migration backup tests. Each of those is its own
//! test binary: the daemon's session store and agent manager are per process.
use permagent::session::spectral_schema::SPECTRAL_LADDER_VERSION;
use permagent::session::SessionManager;
use permagent_daemon::state::AppState;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Point the whole process at a temporary profile and home.
pub fn isolated_root() -> tempfile::TempDir {
    permagent::config::base::preserve_real_toolchain_homes();
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", root.path());
    std::env::set_var("PERMAGENT_DISABLE_KEYRING", "1");
    // Voice models are found through HOME, not the profile root.
    std::env::set_var("HOME", root.path());
    root
}

/// Create the profile's database, then make it look like schema v55.
pub async fn create_v55_profile(root: &Path) {
    let manager = SessionManager::new(root.join("spectral"));
    let pool = manager.pool_clone().await.unwrap();
    for statement in [
        "DROP TABLE schedule_fire_claims",
        "DELETE FROM schema_version",
        "INSERT INTO schema_version (version) VALUES (55)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    pool.close().await;
}

/// Start the daemon and run `check`, then one complete pass of the hourly backup
/// loop, and `check` again.
///
/// The first check comes before the pass, which would take a copy that the start
/// had missed. The start also begins the loop itself, whose own first pass may run
/// at any time from then on, so a check that has to tell the two apart needs more
/// than the number of files. After the start's copy no pass can add one: it only
/// finds that recent copy. That holds while a test starts the daemon once and
/// removes no copy afterwards.
pub async fn check_start_and_backup_pass(check: impl Fn()) -> Arc<AppState> {
    let state = AppState::new(false).await.unwrap();
    check();
    permagent_daemon::backup::run_backup_pass().await;
    check();
    state
}

/// The finished copies of `permagent.db`: the dailies, then all others.
pub fn spectral_copies(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    std::fs::read_dir(root.join("backups/spectral"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "db"))
        .partition(|path| path.to_string_lossy().ends_with("-daily.db"))
}

pub fn stored_version(path: &Path) -> i32 {
    rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })
        .unwrap()
}

pub fn has_table(path: &Path, name: &str) -> bool {
    rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
        .unwrap()
}

/// Named as the v55 pre-migration copy, and really from before the v56 step.
#[allow(dead_code)]
pub fn assert_is_v55_copy(path: &Path) {
    let expected = format!("-premigration-0001-v55-to-v{SPECTRAL_LADDER_VERSION}.db");
    assert!(
        path.to_string_lossy().ends_with(&expected),
        "{}",
        path.display()
    );
    assert_eq!(stored_version(path), 55, "{}", path.display());
    assert!(
        !has_table(path, "schedule_fire_claims"),
        "{}",
        path.display()
    );
}
