//! Automated backup snapshots for Spectral's `memory.db`, `graph.sqlite`, and
//! `recognition.db`, plus `permagent.db`.
//!
//! Two write modes, chosen by the caller's latency budget (see [`SnapshotMode`]):
//! the startup pre-migration snapshot uses SQLite's online backup API (fast,
//! uncompacted); the hourly background scheduler uses VACUUM INTO (compacted,
//! ~10x slower, invisible where it runs). Both produce a consistent copy of a
//! live WAL database including rows not yet checkpointed.
//!
//! Layout:
//!   ~/.permagent/backups/
//!     brain/    memory-20260609T080000Z-daily.db
//!               graph-20260609T080000Z-daily.db
//!               recognition-20260609T080000Z-daily.db
//!     spectral/ permagent-20260609T080000Z-daily.db
//!
//! Spectral has no cross-database transaction spanning its three brain files.
//! They are captured independently and can therefore be momentarily
//! inconsistent: at snapshot time, a memory may have landed in one file but
//! not yet the others. Reconciling that skew after restore belongs to Spectral,
//! not this backup layer. `Brain::repair_derivations` rebuilds derived state,
//! including the case where a memory is recallable but not recognizable; this
//! is a repair path, not a guarantee that every restored state is consistent.
//! At the pinned revision, `memory.db` and `recognition.db` use WAL while
//! `graph.sqlite` does not yet, so all three use SQLite's online backup API
//! rather than file copies.
//!
//! Retention is daily/weekly/monthly calendar buckets with a fixed count each,
//! so the kept set SPANS history and stays bounded. See [`KEEP_DAILY`] for why
//! span beats count, and why keeping exactly one snapshot is the worst option.

/// Self-knowledge descriptor for the backup surface (Settings → Privacy & data →
/// Backups and export). The snapshots were taken and listed by the daemon with
/// no descriptor, so the agent could not say whether the user's memory was
/// backed up. Static: editorial, no live status claim.
pub const BACKUPS_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "backups",
        display_name: "Backups",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does:
            "Permagent snapshots its own databases in the background — Brain memory, graph and \
             recognition, plus sessions and projects — into ~/.permagent/backups on this Mac, \
             keeping daily, weekly and monthly copies. Settings → Privacy & data → Backups and \
             export lists the latest snapshot of each and offers Back up now. The separate \
             permagentd profile-backup and profile-restore commands recover the stopped filesystem \
             profile, including attachments and settings, at its original path",
        why_it_matters:
            "When the user asks whether their memory or history is safe, point them here and \
             read what the list shows; the copies are local to this Mac, and you cannot run or \
             restore a backup yourself",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[],
    };

use chrono::{DateTime, Utc};
use rusqlite::OpenFlags;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

// ── Snapshot tiers ──────────────────────────────────────────────────────────

/// Which retention band a snapshot occupies. Descriptive, not a property of the
/// file: tier is recomputed from age on every prune, and every snapshot is
/// written with the same filename shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Daily,
    Weekly,
    Monthly,
}

/// A parsed snapshot filename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotEntry {
    pub filename: String,
    pub timestamp: DateTime<Utc>,
    pub tier: Tier,
    pub db_name: String,
}

/// Info returned by the list API.
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotInfo {
    pub db: String,
    pub filename: String,
    pub timestamp: String,
    pub tier: Tier,
    pub size_bytes: u64,
    pub integrity_ok: bool,
}

// ── Constants ───────────────────────────────────────────────────────────────

const STALENESS_THRESHOLD: Duration = Duration::from_secs(20 * 3600); // 20 hours

/// Retention buckets: how many calendar days, ISO weeks and months keep a copy.
///
/// # Why buckets instead of "keep the last N"
///
/// A backup is only useful if it predates the damage, so what matters is the
/// SPAN of history covered, not the count of files. Different failures surface
/// on very different timescales:
///
///   * a bad schema migration — seconds
///   * SQLite or disk corruption — hours to days
///   * bad data (a wrong consolidation, garbage memories) — days to weeks
///
/// Keeping exactly one copy is worse than it looks: tonight's backup faithfully
/// overwrites the last good copy with the corrupted state.
///
/// 2026-11-06 (QA flow-tests Area 1, "Backups"): the previous policy kept "the
/// newest snapshot at least 0/7/30 days old". Run daily, yesterday's file was
/// never 7 days old at prune time, so it was deleted and the 7- and 30-day
/// copies could never exist — the live install held exactly one snapshot per
/// database. Buckets fix that because the weekly and monthly picks are the
/// OLDEST snapshot in their week/month: that file stays put while newer ones
/// come and go, so it genuinely ages.
///
/// Dense daily history therefore keeps: today and yesterday; the first copy of
/// this ISO week and of last week (the latter 7–13 days old); the first copy of
/// this month and of last month (the latter 28–61 days old). At most
/// `KEEP_DAILY + KEEP_WEEKLY + KEEP_MONTHLY` files, fewer where buckets share one.
/// Buckets count periods that HAVE a snapshot, so a gap in backups never
/// prunes the last copies from before the gap.
const KEEP_DAILY: usize = 2;
const KEEP_WEEKLY: usize = 2;
const KEEP_MONTHLY: usize = 2;

// ── Public API ──────────────────────────────────────────────────────────────

/// How to write the snapshot.
///
/// Both modes produce a consistent copy of a live WAL database. The difference
/// is compaction, and therefore an order of magnitude in time — measured on a
/// 209 MB brain/memory.db: 1.3 s uncompacted, 12.5 s compacted (178 MB).
///
/// The split exists because the two callers have opposite constraints. The
/// startup snapshot is a pre-migration safety net on the path between launching
/// the app and serving requests, where 12.5 s pushed daemon startup past the
/// desktop shell's health-wait budget and produced a daily "backend slow to
/// start". The scheduled snapshot runs hourly in the background, where the same
/// 12.5 s is invisible and the 15% saved is worth having.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotMode {
    /// SQLite online backup API. Fast, uncompacted. For latency-sensitive paths.
    Fast,
    /// VACUUM INTO. Compacts, and costs roughly 10x. For background work.
    Compacted,
}

/// Which database to back up.
#[derive(Debug, Clone, Copy)]
pub enum DbTarget {
    Brain,
    BrainGraph,
    BrainRecognition,
    Spectral,
}

impl DbTarget {
    fn subdir(&self) -> &str {
        match self {
            DbTarget::Brain | DbTarget::BrainGraph | DbTarget::BrainRecognition => "brain",
            DbTarget::Spectral => "spectral",
        }
    }

    fn prefix(&self) -> &str {
        match self {
            DbTarget::Brain => "memory",
            DbTarget::BrainGraph => "graph",
            DbTarget::BrainRecognition => "recognition",
            DbTarget::Spectral => "permagent",
        }
    }

    /// Human-facing `"<subdir>/<file>"` label for this database.
    ///
    /// `pub` rather than `pub(crate)`: this module moved from the daemon crate
    /// into the library, and `permagent-daemon`'s backup routes render this
    /// label in their responses.
    pub fn label(&self) -> &str {
        match self {
            DbTarget::Brain => "brain/memory.db",
            DbTarget::BrainGraph => "brain/graph.sqlite",
            DbTarget::BrainRecognition => "brain/recognition.db",
            DbTarget::Spectral => "spectral/permagent.db",
        }
    }
}

/// Take a snapshot of the given database if the most recent one is stale
/// (older than 20 hours or absent). Returns `Ok(true)` if a snapshot was
/// taken, `Ok(false)` if skipped (fresh enough), `Err` on failure.
///
/// Failures are always non-fatal to the caller — this function logs errors
/// internally but the caller should catch and continue on Err.
pub fn snapshot_if_stale(
    source_db: &Path,
    backup_root: &Path,
    target: DbTarget,
    mode: SnapshotMode,
) -> Result<bool, BackupError> {
    let dest_dir = backup_root.join(target.subdir());

    if !source_db.exists() {
        tracing::debug!(
            target: "permagentd::backup",
            db = target.label(),
            "Source DB does not exist — skipping backup"
        );
        return Ok(false);
    }

    let existing = list_snapshots_in_dir(&dest_dir, target.prefix());
    if !is_stale(&existing, Utc::now()) {
        tracing::info!(
            target: "permagentd::backup",
            db = target.label(),
            newest = existing.first().map(|e| e.timestamp.to_rfc3339()).unwrap_or_default(),
            "Recent backup exists — skipping (within 20h)"
        );
        return Ok(false);
    }

    take_snapshot(source_db, &dest_dir, target, mode)?;
    Ok(true)
}

/// Take an unconditional snapshot (for the POST /api/backups/run endpoint).
pub fn force_snapshot(
    source_db: &Path,
    backup_root: &Path,
    target: DbTarget,
    mode: SnapshotMode,
) -> Result<SnapshotInfo, BackupError> {
    if !source_db.exists() {
        return Err(BackupError::SourceMissing(source_db.to_path_buf()));
    }
    let dest_dir = backup_root.join(target.subdir());
    take_snapshot(source_db, &dest_dir, target, mode)
}

/// List all snapshots for a given database target.
pub fn list_snapshot_info(backup_root: &Path, target: DbTarget) -> Vec<SnapshotInfo> {
    let dest_dir = backup_root.join(target.subdir());
    let entries = list_snapshots_in_dir(&dest_dir, target.prefix());
    let promoted = select_retained(entries);

    promoted
        .into_iter()
        .map(|e| {
            let path = dest_dir.join(&e.filename);
            let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let integrity_ok = check_integrity(&path);
            SnapshotInfo {
                db: target.label().to_string(),
                filename: e.filename,
                timestamp: e.timestamp.to_rfc3339(),
                tier: e.tier,
                size_bytes,
                integrity_ok,
            }
        })
        .collect()
}

// ── Error type ──────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("source database missing: {0}")]
    SourceMissing(PathBuf),
    #[error("insufficient disk space: need {need_bytes} bytes, have {free_bytes}")]
    InsufficientSpace { need_bytes: u64, free_bytes: u64 },
    #[error("snapshot copy failed: {0}")]
    SnapshotFailed(String),
    #[error("integrity check failed on snapshot: {0}")]
    IntegrityFailed(PathBuf),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

// ── Internal helpers ────────────────────────────────────────────────────────

fn take_snapshot(
    source_db: &Path,
    dest_dir: &Path,
    target: DbTarget,
    mode: SnapshotMode,
) -> Result<SnapshotInfo, BackupError> {
    std::fs::create_dir_all(dest_dir)?;

    // Check disk headroom: require 1.5x source size free on the destination volume.
    let source_size = std::fs::metadata(source_db)?.len();
    let need = (source_size as f64 * 1.5) as u64;
    let free = free_space_bytes(dest_dir)?;
    if free < need {
        tracing::warn!(
            target: "permagentd::backup",
            db = target.label(),
            need_bytes = need,
            free_bytes = free,
            "Insufficient disk space for backup — skipping"
        );
        return Err(BackupError::InsufficientSpace {
            need_bytes: need,
            free_bytes: free,
        });
    }

    let now = Utc::now();
    let ts = now.format("%Y%m%dT%H%M%SZ");
    let filename = format!("{}-{}-daily.db", target.prefix(), ts);
    let tmp_path = dest_dir.join(format!("{}.tmp", filename));
    let final_path = dest_dir.join(&filename);

    // SQLite's online backup API via a read-only connection. Safe under WAL.
    //
    // This was `VACUUM INTO` until 2026-08-14. Both produce a consistent
    // snapshot of a live database; the difference is that VACUUM also COMPACTS,
    // rebuilding every page. On a 209 MB brain/memory.db that cost 12.5 s of a
    // 15.4 s snapshot — and this runs on the STARTUP path, because the snapshot
    // is a pre-migration safety net and has to precede schema migration.
    //
    // Measured on the user's machine: process start to `listening on :3001` was
    // 21.4 s, against the desktop shell's 20 s health-wait budget. The app
    // reported "backend slow to start" once a day, on the one launch where the
    // 20-hour staleness check fired, for work that was proceeding correctly.
    //
    // Compaction is not what a safety net is for. It buys ~15% on disk (209 MB
    // -> 178 MB per snapshot) and costs an order of magnitude in the one place
    // where latency is visible to the user. Fidelity is unchanged: the backup
    // API copies page by page under a read transaction, and the integrity check
    // below still gates every snapshot.
    let t0 = std::time::Instant::now();

    let source_conn = rusqlite::Connection::open_with_flags(
        source_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| BackupError::SnapshotFailed(format!("open source: {e}")))?;

    if mode == SnapshotMode::Compacted {
        // VACUUM INTO: consistent AND compacted, at roughly 10x the cost. Only
        // reached from the background scheduler, where the wait is invisible.
        source_conn
            .execute_batch(&format!(
                "VACUUM INTO '{}';",
                tmp_path.to_string_lossy().replace('\'', "''")
            ))
            .map_err(|e| BackupError::SnapshotFailed(format!("{e}")))?;
    } else {
        let mut dest_conn = rusqlite::Connection::open(&tmp_path)
            .map_err(|e| BackupError::SnapshotFailed(format!("open destination: {e}")))?;
        let backup = rusqlite::backup::Backup::new(&source_conn, &mut dest_conn)
            .map_err(|e| BackupError::SnapshotFailed(format!("start backup: {e}")))?;

        // `step(-1)` is SQLite's documented "copy all remaining pages" form.
        // Stepping in chunks exists to yield to concurrent writers mid-copy;
        // this call blocks startup, so finishing promptly matters more than
        // interleaving. The loop is belt-and-braces — one step should reach
        // Done — and it must not spin: Busy and Locked are returned as errors
        // rather than retried forever on the startup path.
        loop {
            match backup
                .step(-1)
                .map_err(|e| BackupError::SnapshotFailed(format!("{e}")))?
            {
                rusqlite::backup::StepResult::Done => break,
                rusqlite::backup::StepResult::More => continue,
                rusqlite::backup::StepResult::Busy => {
                    return Err(BackupError::SnapshotFailed(
                        "source database busy during snapshot".into(),
                    ))
                }
                rusqlite::backup::StepResult::Locked => {
                    return Err(BackupError::SnapshotFailed(
                        "source database locked during snapshot".into(),
                    ))
                }
                // StepResult is #[non_exhaustive]. An outcome this code does
                // not recognise must not be read as success — a backup that
                // silently isn't one is worse than a loud failure, and the
                // caller already treats Err as non-fatal.
                other => {
                    return Err(BackupError::SnapshotFailed(format!(
                        "unrecognised backup step result: {other:?}"
                    )))
                }
            }
        }
    }

    drop(source_conn);

    let copy_ms = t0.elapsed().as_millis();

    // Integrity check on the snapshot.
    if !check_integrity(&tmp_path) {
        let _ = std::fs::remove_file(&tmp_path);
        tracing::error!(
            target: "permagentd::backup",
            db = target.label(),
            path = %tmp_path.display(),
            "Snapshot failed integrity check — deleted"
        );
        return Err(BackupError::IntegrityFailed(tmp_path));
    }

    // Atomic rename.
    std::fs::rename(&tmp_path, &final_path)?;

    let size_bytes = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    let total_ms = t0.elapsed().as_millis();

    tracing::info!(
        target: "permagentd::backup",
        db = target.label(),
        path = %final_path.display(),
        source_bytes = source_size,
        size_bytes,
        copy_ms,
        total_ms,
        "Backup snapshot created"
    );

    rotate(dest_dir, target.prefix());

    Ok(SnapshotInfo {
        db: target.label().to_string(),
        filename,
        timestamp: now.to_rfc3339(),
        tier: Tier::Daily,
        size_bytes,
        integrity_ok: true,
    })
}

fn check_integrity(db_path: &Path) -> bool {
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return false;
    };
    let result: Result<String, _> = conn.query_row("PRAGMA integrity_check;", [], |row| row.get(0));
    matches!(result, Ok(ref s) if s == "ok")
}

/// Get free space on the volume containing `path` using statvfs.
/// On macOS, queries the actual data volume (not the sealed system volume).
fn free_space_bytes(path: &Path) -> Result<u64, std::io::Error> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;

    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c_path.as_ptr(), &mut stat) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // f_bavail is u64 on Linux, u32 on macOS — cast required cross-platform
        #[allow(clippy::unnecessary_cast)]
        let free_bytes = stat.f_bavail as u64 * stat.f_frsize;
        Ok(free_bytes)
    }
}

// ── Filename parsing ────────────────────────────────────────────────────────

/// Parse "memory-20260609T080000Z-daily.db" → SnapshotEntry.
fn parse_snapshot_filename(filename: &str, expected_prefix: &str) -> Option<SnapshotEntry> {
    // Format: {prefix}-{YYYYMMDDTHHMMSSZ}-{tier}.db
    let stem = filename.strip_suffix(".db")?;
    let rest = stem.strip_prefix(expected_prefix)?.strip_prefix('-')?;

    let (ts_str, tier_str) = rest.rsplit_once('-')?;

    let tier = match tier_str {
        "daily" => Tier::Daily,
        "weekly" => Tier::Weekly,
        _ => return None,
    };

    let timestamp = chrono::NaiveDateTime::parse_from_str(ts_str, "%Y%m%dT%H%M%SZ")
        .ok()?
        .and_utc();

    Some(SnapshotEntry {
        filename: filename.to_string(),
        timestamp,
        tier,
        db_name: expected_prefix.to_string(),
    })
}

fn list_snapshots_in_dir(dir: &Path, prefix: &str) -> Vec<SnapshotEntry> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // An absent directory means "no snapshots yet" — normal before the
        // first backup. Any other error means the snapshots may exist and we
        // simply could not see them, which must not be reported as zero: the
        // caller returns an empty list either way, so this log is the only
        // place the two are distinguishable.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!(
                target: "permagentd::backup",
                dir = %dir.display(),
                prefix,
                error = %e,
                "Could not read backup directory — reporting no snapshots, but this is not proof there are none"
            );
            return Vec::new();
        }
    };

    let mut snapshots: Vec<SnapshotEntry> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            parse_snapshot_filename(&name, prefix)
        })
        .collect();

    // Newest first.
    snapshots.sort_by_key(|s| std::cmp::Reverse(s.timestamp));
    snapshots
}

// ── Staleness check ─────────────────────────────────────────────────────────

fn is_stale(snapshots: &[SnapshotEntry], now: DateTime<Utc>) -> bool {
    match snapshots.first() {
        None => true,
        Some(newest) => {
            let age = now.signed_duration_since(newest.timestamp);
            age.to_std().unwrap_or(Duration::ZERO) > STALENESS_THRESHOLD
        }
    }
}

// ── Rotation policy ─────────────────────────────────────────────────────────

/// Pure function: choose which snapshots to retain — the newest copy of each of
/// the [`KEEP_DAILY`] most recent days, and the oldest copy of each of the
/// [`KEEP_WEEKLY`] most recent ISO weeks and [`KEEP_MONTHLY`] most recent
/// months that have a snapshot. A file claimed by several buckets is kept once,
/// labelled with the widest tier that holds it.
///
/// The newest snapshot is always kept (it is today's daily), so a non-empty
/// directory never prunes to nothing.
pub fn select_retained(mut entries: Vec<SnapshotEntry>) -> Vec<SnapshotEntry> {
    use chrono::Datelike;
    // Newest first, so each bucket's entries are contiguous.
    entries.sort_by_key(|e| std::cmp::Reverse(e.timestamp));

    let mut keep: Vec<SnapshotEntry> = Vec::new();
    let mut claim = |picked: Vec<&SnapshotEntry>, tier: Tier| {
        for e in picked {
            match keep.iter_mut().find(|k| k.filename == e.filename) {
                Some(k) => k.tier = k.tier.max(tier),
                None => {
                    let mut e = e.clone();
                    e.tier = tier;
                    keep.push(e);
                }
            }
        }
    };
    claim(
        pick_per_bucket(&entries, KEEP_DAILY, false, |e| e.timestamp.date_naive()),
        Tier::Daily,
    );
    claim(
        pick_per_bucket(&entries, KEEP_WEEKLY, true, |e| e.timestamp.iso_week()),
        Tier::Weekly,
    );
    claim(
        pick_per_bucket(&entries, KEEP_MONTHLY, true, |e| {
            (e.timestamp.year(), e.timestamp.month())
        }),
        Tier::Monthly,
    );

    keep.sort_by_key(|e| std::cmp::Reverse(e.timestamp));
    keep
}

/// One entry per bucket for the `n` most recent buckets of `newest_first`:
/// the newest in the bucket, or the oldest when `oldest` is set.
fn pick_per_bucket<K: PartialEq>(
    newest_first: &[SnapshotEntry],
    n: usize,
    oldest: bool,
    key: impl Fn(&SnapshotEntry) -> K,
) -> Vec<&SnapshotEntry> {
    let mut out: Vec<(K, &SnapshotEntry)> = Vec::new();
    for e in newest_first {
        let k = key(e);
        match out.last_mut() {
            Some((last, slot)) if *last == k => {
                if oldest {
                    *slot = e;
                }
            }
            _ => {
                if out.len() == n {
                    break;
                }
                out.push((k, e));
            }
        }
    }
    out.into_iter().map(|(_, e)| e).collect()
}

/// Apply the retention policy to one target's snapshot directory.
fn rotate(dest_dir: &Path, prefix: &str) {
    let entries = list_snapshots_in_dir(dest_dir, prefix);
    let keep = select_retained(entries);
    prune_files(dest_dir, prefix, &keep);
}

/// Delete snapshot files not in the keep list.
fn prune_files(dir: &Path, prefix: &str, keep: &[SnapshotEntry]) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let keep_names: std::collections::HashSet<&str> =
        keep.iter().map(|e| e.filename.as_str()).collect();

    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().to_string();
        if parse_snapshot_filename(&name, prefix).is_some() && !keep_names.contains(name.as_str()) {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                tracing::warn!(
                    target: "permagentd::backup",
                    file = %name,
                    error = %e,
                    "Failed to prune old snapshot"
                );
            } else {
                tracing::info!(
                    target: "permagentd::backup",
                    file = %name,
                    "Pruned old snapshot"
                );
            }
        }
    }
}

// ── Background scheduler ────────────────────────────────────────────────────

/// Background loop: ticks once per hour, runs daily backups if stale.
/// Same pattern as the librarian scheduler loop.
pub async fn backup_scheduler_loop() {
    let mut interval = tokio::time::interval(Duration::from_secs(3600));
    loop {
        interval.tick().await;

        let base = crate::config::paths::Paths::data_dir();
        let backup_root = base.join("backups");

        for (source, target) in [
            (
                crate::config::paths::Paths::brain_dir().join("memory.db"),
                DbTarget::Brain,
            ),
            (
                crate::config::paths::Paths::brain_dir().join("graph.sqlite"),
                DbTarget::BrainGraph,
            ),
            (
                crate::config::paths::Paths::brain_dir().join("recognition.db"),
                DbTarget::BrainRecognition,
            ),
            (
                crate::config::paths::Paths::spectral_db(),
                DbTarget::Spectral,
            ),
        ] {
            // Compacted here on purpose: this loop runs hourly in the
            // background, where the ~10x cost is invisible and the ~15% saved
            // is worth having. The startup path uses Fast for the opposite
            // reason.
            match snapshot_if_stale(&source, &backup_root, target, SnapshotMode::Compacted) {
                Ok(true) => tracing::info!(
                    target: "permagentd::backup",
                    db = target.label(),
                    "Scheduled backup completed"
                ),
                Ok(false) => {}
                Err(e) => tracing::error!(
                    target: "permagentd::backup",
                    db = target.label(),
                    error = %e,
                    "Scheduled backup failed"
                ),
            }
        }
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Datelike;

    #[test]
    fn test_parse_snapshot_filename_daily() {
        let e = parse_snapshot_filename("memory-20260609T080000Z-daily.db", "memory").unwrap();
        assert_eq!(e.tier, Tier::Daily);
        assert_eq!(e.db_name, "memory");
        assert_eq!(e.timestamp.year(), 2026);
    }

    #[test]
    fn test_parse_snapshot_filename_weekly() {
        let e =
            parse_snapshot_filename("permagent-20260601T120000Z-weekly.db", "permagent").unwrap();
        assert_eq!(e.tier, Tier::Weekly);
        assert_eq!(e.db_name, "permagent");
    }

    #[test]
    fn test_parse_snapshot_filename_rejects_malformed() {
        assert!(parse_snapshot_filename("memory.db", "memory").is_none());
        assert!(parse_snapshot_filename("memory-baddate-daily.db", "memory").is_none());
        assert!(parse_snapshot_filename("other-20260609T080000Z-daily.db", "memory").is_none());
        assert!(parse_snapshot_filename("memory-20260609T080000Z-hourly.db", "memory").is_none());
    }

    #[test]
    fn test_staleness_empty_is_stale() {
        assert!(is_stale(&[], Utc::now()));
    }

    #[test]
    fn test_staleness_recent_not_stale() {
        let now = Utc::now();
        let recent = SnapshotEntry {
            filename: "memory-test-daily.db".to_string(),
            timestamp: now - chrono::Duration::hours(10),
            tier: Tier::Daily,
            db_name: "memory".to_string(),
        };
        assert!(!is_stale(&[recent], now));
    }

    #[test]
    fn test_staleness_old_is_stale() {
        let now = Utc::now();
        let old = SnapshotEntry {
            filename: "memory-test-daily.db".to_string(),
            timestamp: now - chrono::Duration::hours(21),
            tier: Tier::Daily,
            db_name: "memory".to_string(),
        };
        assert!(is_stale(&[old], now));
    }

    // ── Retention buckets ───────────────────────────────────────────────
    //
    // 2026-11-06 (QA Area 1): the old age-band tests only used pre-aged
    // fixtures, which is how they missed that daily pruning stops anything
    // from ever ageing into the 7- and 30-day bands. The simulation below is
    // the test that matters; the fixtures pin the edges.

    fn at(ts: DateTime<Utc>) -> SnapshotEntry {
        SnapshotEntry {
            filename: format!("memory-{}-daily.db", ts.format("%Y%m%dT%H%M%SZ")),
            timestamp: ts,
            tier: Tier::Daily,
            db_name: "memory".to_string(),
        }
    }

    fn utc(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        chrono::NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(3, 0, 0)
            .unwrap()
            .and_utc()
    }

    /// Run `days` sequential daily create+prune cycles through the real file
    /// rotation, checking coverage after every cycle.
    fn simulate_daily_runs(start: DateTime<Utc>, days: i64) -> (tempfile::TempDir, DateTime<Utc>) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let max_files = KEEP_DAILY + KEEP_WEEKLY + KEEP_MONTHLY;
        for day in 0..days {
            let now = start + chrono::Duration::days(day);
            std::fs::write(dir.join(at(now).filename), b"").unwrap();
            rotate(dir, "memory");

            let kept = list_snapshots_in_dir(dir, "memory");
            assert!(kept.len() <= max_files, "day {day}: unbounded {kept:?}");
            let oldest_age = kept
                .iter()
                .map(|e| now.signed_duration_since(e.timestamp).num_days())
                .max()
                .unwrap();
            if day >= 7 {
                assert!(oldest_age >= 7, "day {day} ({now}): no 7-day copy {kept:?}");
            }
            if day >= 35 {
                assert!(
                    oldest_age >= 28,
                    "day {day} ({now}): no month-old copy {kept:?}"
                );
            }
        }
        (tmp, start + chrono::Duration::days(days - 1))
    }

    #[test]
    fn sixty_daily_cycles_keep_a_weekly_and_a_monthly_copy() {
        let (tmp, now) = simulate_daily_runs(utc(2026, 9, 1), 60);
        let kept = select_retained(list_snapshots_in_dir(tmp.path(), "memory"));
        let aged = |tier: Tier| {
            kept.iter()
                .filter(|e| e.tier == tier)
                .map(|e| now.signed_duration_since(e.timestamp).num_days())
                .max()
                .unwrap_or(-1)
        };
        assert_eq!(aged(Tier::Daily), 1, "{kept:?}");
        assert!(aged(Tier::Weekly) >= 7, "{kept:?}");
        assert!(aged(Tier::Monthly) >= 30, "{kept:?}");
        assert_eq!(kept.len(), KEEP_DAILY + KEEP_WEEKLY + KEEP_MONTHLY);
    }

    /// Coverage must not depend on where in the week/month backups started.
    #[test]
    fn coverage_holds_from_any_start_date() {
        for start in [
            utc(2026, 1, 15),
            utc(2026, 2, 1),
            utc(2026, 3, 31),
            utc(2026, 12, 28),
        ] {
            simulate_daily_runs(start, 75);
        }
    }

    #[test]
    fn several_snapshots_a_day_do_not_crowd_out_older_buckets() {
        let start = utc(2026, 9, 1);
        let entries: Vec<SnapshotEntry> = (0..40 * 6)
            .map(|i| at(start + chrono::Duration::hours(4 * i)))
            .collect();
        let now = entries.last().unwrap().timestamp;
        let kept = select_retained(entries);
        assert!(kept.len() <= KEEP_DAILY + KEEP_WEEKLY + KEEP_MONTHLY);
        assert_eq!(kept[0].timestamp, now, "newest is always kept");
        let oldest = now.signed_duration_since(kept.last().unwrap().timestamp);
        assert!(oldest.num_days() >= 30, "{kept:?}");
    }

    /// A young directory keeps what it has rather than pruning to nothing.
    #[test]
    fn a_young_history_keeps_what_it_has() {
        let now = utc(2026, 11, 20);
        let kept = select_retained(vec![at(now), at(now - chrono::Duration::days(1))]);
        assert_eq!(kept.len(), 2, "{kept:?}");
    }

    /// One snapshot must not be counted three times.
    #[test]
    fn one_old_snapshot_is_kept_exactly_once() {
        let kept = select_retained(vec![at(utc(2025, 1, 1))]);
        assert_eq!(kept.len(), 1, "{kept:?}");
    }

    /// Buckets count periods that have a snapshot, so a gap in backups does
    /// not prune the last copy from before the gap.
    #[test]
    fn a_gap_in_backups_keeps_the_copy_from_before_it() {
        let now = utc(2026, 11, 20);
        let old = now - chrono::Duration::days(400);
        let kept = select_retained(vec![at(now), at(now - chrono::Duration::days(9)), at(old)]);
        assert!(kept.iter().any(|e| e.timestamp == old), "{kept:?}");
    }

    #[test]
    fn an_empty_directory_retains_nothing() {
        assert!(select_retained(vec![]).is_empty());
    }

    #[test]
    fn test_list_snapshots_returns_sorted() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("test.db");
        let backup_root = tmp.path().join("backups");

        {
            let conn = rusqlite::Connection::open(&source).unwrap();
            conn.execute_batch("CREATE TABLE t (id INTEGER);").unwrap();
        }

        // Create two snapshots (we need to manipulate time, so just create files directly).
        let brain_dir = backup_root.join("brain");
        std::fs::create_dir_all(&brain_dir).unwrap();

        // Copy source as two differently-named snapshots.
        std::fs::copy(&source, brain_dir.join("memory-20260608T080000Z-daily.db")).unwrap();
        std::fs::copy(&source, brain_dir.join("memory-20260609T080000Z-daily.db")).unwrap();

        let infos = list_snapshot_info(&backup_root, DbTarget::Brain);
        assert_eq!(infos.len(), 2);
        // Newest first.
        assert!(infos[0].timestamp > infos[1].timestamp);
    }

    #[test]
    fn fast_snapshot_captures_uncheckpointed_wal_rows() {
        let tmp = tempfile::tempdir().unwrap();
        // recognition.db is WAL at the pinned Spectral revision.
        let source = tmp.path().join("recognition.db");
        let backup_root = tmp.path().join("backups");

        let conn = rusqlite::Connection::open(&source).unwrap();
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode=WAL;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal_mode, "wal");
        conn.execute_batch(
            "CREATE TABLE memories (id INTEGER PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO memories (value) VALUES ('still in wal');",
        )
        .unwrap();
        // SQLite appends "-wal" to the full filename, so this is not
        // `with_extension` — that would replace ".db" and look for a file
        // SQLite never creates.
        let wal = {
            let mut p = source.clone().into_os_string();
            p.push("-wal");
            PathBuf::from(p)
        };
        assert!(wal.exists(), "row should still be sitting in the WAL");

        let info = force_snapshot(
            &source,
            &backup_root,
            DbTarget::BrainRecognition,
            SnapshotMode::Fast,
        )
        .unwrap();
        let snapshot = backup_root.join("brain").join(&info.filename);

        assert!(snapshot.exists());
        assert!(check_integrity(&snapshot));
        let snapshot_conn = rusqlite::Connection::open(snapshot).unwrap();
        let value: String = snapshot_conn
            .query_row("SELECT value FROM memories WHERE id = 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(value, "still in wal");
    }

    #[test]
    fn brain_snapshot_prefixes_do_not_cross_match() {
        let tmp = tempfile::tempdir().unwrap();
        let backup_root = tmp.path().join("backups");
        let brain_dir = backup_root.join("brain");
        std::fs::create_dir_all(&brain_dir).unwrap();

        let source = tmp.path().join("source.db");
        let conn = rusqlite::Connection::open(&source).unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER);").unwrap();
        drop(conn);

        for prefix in ["memory", "graph", "recognition"] {
            std::fs::copy(
                &source,
                brain_dir.join(format!("{prefix}-20260609T080000Z-daily.db")),
            )
            .unwrap();
        }

        let memory = list_snapshot_info(&backup_root, DbTarget::Brain);
        let graph = list_snapshot_info(&backup_root, DbTarget::BrainGraph);
        let recognition = list_snapshot_info(&backup_root, DbTarget::BrainRecognition);

        assert_eq!(memory.len(), 1);
        assert_eq!(graph.len(), 1);
        assert_eq!(recognition.len(), 1);
        assert!(memory[0].filename.starts_with("memory-"));
        assert!(graph[0].filename.starts_with("graph-"));
        assert!(recognition[0].filename.starts_with("recognition-"));
        assert_ne!(memory[0].db, graph[0].db);
        assert_ne!(memory[0].db, recognition[0].db);
        assert_ne!(graph[0].db, recognition[0].db);
    }
}
