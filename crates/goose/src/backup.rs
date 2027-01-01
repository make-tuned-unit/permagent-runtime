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
//!               permagent-20260609T080000Z-premigration-0001-v55-to-v64.db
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
//! Copies of a `permagent.db` that still has numbered schema steps to run are
//! named, kept and pruned apart from those: see [`request_snapshot`].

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

use crate::session::spectral_schema::{SPECTRAL_LADDER_VERSION, SPECTRAL_SCHEMA_VERSION};
use chrono::{DateTime, Local, TimeZone, Utc};
use rusqlite::OpenFlags;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

// ── Snapshot tiers ──────────────────────────────────────────────────────────

/// Which retention band a snapshot occupies. Descriptive, not a property of the
/// file: tier is recomputed from age on every prune, and every routine snapshot
/// is written with the same filename shape.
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
    /// Only on a pre-migration copy, which the list does not show. Absent, not
    /// null, on every routine one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_migration: Option<PreMigrationCopy>,
}

/// What a pre-migration copy holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreMigrationCopy {
    pub filename: String,
    /// The schema version found inside the copy.
    pub version: i32,
    /// The version the build that took it migrates to.
    pub top: i32,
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
///
/// # Two copies of the current day
///
/// The FIRST copy of today stays beside the newest one. Or somebody who backs up,
/// makes a mistake and backs up again would lose the state from before it. The
/// first copy of a day can also be the automatic one. This is one file more per
/// database (two, when names from a clock that ran ahead fill both daily places),
/// and it goes with the first copy that ends on a later day.
///
/// The window behind "Back up now" promises this for "today", so a day here is a
/// day on this Mac's clock, while the times in the file names are UTC. Weeks and
/// months stay in UTC: they promise nobody a date, and a journey to another time
/// zone does not change which copy ages.
const KEEP_DAILY: usize = 2;
const KEEP_WEEKLY: usize = 2;
const KEEP_MONTHLY: usize = 2;

/// Pre-migration copies are kept apart from the calendar buckets, so neither can
/// push the other out. They cover this many upgrades, told apart by the version
/// they lead to: this build's own, then the most recently copied older one. Each
/// keeps two copies: its earliest, and the earliest at the lowest version other
/// than that one's. These stay as well:
///
///   * the newest of all;
///   * the first one after the newest daily. No daily is taken below the top, so
///     this is normally where the current attempt began. It matters when an
///     attempt was given up, an older build used the database for a while, and the
///     upgrade is then tried again from the same version. (An older build that
///     took no daily, because the copy of the failed attempt was still recent, is
///     not covered: up to 20 hours of its work can be in no clean copy that stays);
///   * the first one of today, as for the dailies (see [`KEEP_DAILY`]).
///
/// That is at most six files, and a seventh for one day.
///
/// Copies for a version ABOVE this build's come on top: they are neither counted
/// nor deleted here. After going back to this build, one of them can be the last
/// state before a newer build's upgrade.
///
/// The second copy of an upgrade is kept because another database can take the
/// first one's place (the real one after a fresh start, or an older backup), and
/// this is then the first copy of that database. That works once, and only at a
/// version of its own: the rule follows one database. A second one that starts at
/// a version already copied, or above the second copy that is kept, can lose its
/// clean copy, and so can a third. Of v55, v55 (another file by then) and v56,
/// the one in the middle goes.
const KEEP_PRE_MIGRATION_TOPS: usize = 2;

/// The version probe runs before every start and every hourly tick, so it gives
/// up quickly on a locked database.
const PROBE_BUSY_TIMEOUT: Duration = Duration::from_secs(1);

/// A temp file this old is abandoned, whoever wrote it.
const TEMP_MAX_AGE: Duration = Duration::from_secs(3600);

/// The UTC time in every file name here.
const STAMP_FORMAT: &str = "%Y%m%dT%H%M%SZ";

/// What SQLite can leave beside a database file.
const SIDE_FILE_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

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
/// (older than 20 hours or absent; [`request_snapshot`] has the full rule).
/// Returns `Ok(true)` if a snapshot was taken, `Ok(false)` if skipped (fresh
/// enough), `Err` on failure.
///
/// Failures are always non-fatal: the caller logs the error, once, and goes on.
pub fn snapshot_if_stale(
    source_db: &Path,
    backup_root: &Path,
    target: DbTarget,
    mode: SnapshotMode,
) -> Result<bool, BackupError> {
    if !source_db.exists() {
        tracing::debug!(
            target: "permagentd::backup",
            db = target.label(),
            "Source DB does not exist — skipping backup"
        );
        return Ok(false);
    }

    let routine_dir = backup_root.join(target.subdir());
    let taken = request_snapshot(source_db, &routine_dir, target, mode, false, None)?;
    Ok(taken.is_some())
}

/// Take an unconditional snapshot (for the POST /api/backups/run endpoint).
/// A failed copy is logged here, because the route only answers its caller.
pub fn force_snapshot(
    source_db: &Path,
    backup_root: &Path,
    target: DbTarget,
    mode: SnapshotMode,
) -> Result<SnapshotInfo, BackupError> {
    if !source_db.exists() {
        return Err(BackupError::SourceMissing(source_db.to_path_buf()));
    }
    let routine_dir = backup_root.join(target.subdir());
    request_snapshot(source_db, &routine_dir, target, mode, true, None)
        .and_then(|taken| {
            taken.ok_or_else(|| BackupError::SnapshotFailed("a forced copy was skipped".into()))
        })
        .inspect_err(|e| {
            tracing::warn!(
                target: "permagentd::backup",
                db = target.label(),
                error = %e,
                "On-demand backup failed"
            );
        })
}

/// Copy `permagent.db` before this store runs numbered schema steps on it, unless
/// a recent copy already serves. `stored_version` is what the store just read.
/// A failed copy is logged and never stops the migration, so an earlier start can
/// have run steps without one, and then this copy holds them.
///
/// The destination comes from the database's own path and never from
/// [`crate::config::paths::Paths`], so a store opened on an explicit folder
/// cannot write into the live profile.
pub(crate) fn snapshot_before_migration(source_db: &Path, stored_version: i32) {
    let dir = pre_migration_dir(source_db);
    if let Err(e) = request_snapshot(
        source_db,
        &dir,
        DbTarget::Spectral,
        SnapshotMode::Fast,
        false,
        Some(stored_version),
    ) {
        tracing::warn!(
            target: "permagentd::backup",
            error = %e,
            stored_version,
            "Pre-migration backup failed (non-fatal); migrating without it"
        );
    }
}

/// Decide whether a copy is needed, and take it. Every copy goes through here:
/// the daemon's start, `SessionStorage::pool`, the hourly loop and "Back up now".
/// Returns `None` when a recent copy already serves; `forced` always copies.
///
/// # What a copy of `permagent.db` is
///
/// The schema version found INSIDE the finished copy decides, never the caller
/// and never a check made before copying:
///
///   * at or above [`SPECTRAL_LADDER_VERSION`] (this build's "top"), or with no
///     version table: a routine copy;
///   * below the top: a pre-migration copy, saved in [`pre_migration_dir`] as
///     `permagent-<UTC>-premigration-<n>-v<version>-to-v<top>.db`. It is never a
///     daily and the list does not show it, so a half-migrated database cannot
///     pass for a good day, whichever process or restart copies it;
///   * unreadable version: the copy fails and nothing is kept.
///
/// `<n>` counts up through all pre-migration copies in the folder, and only it
/// says which came first: a clock can be set back. The time in the name says
/// whether a copy is recent enough to serve instead of a new one, whether it is
/// from today, and whether it came after the newest daily.
///
/// The first copy of a database for a top is normally its state before that
/// upgrade, but the upgrade can have run without one (see the limits below). Later
/// copies record what failed steps had already touched, or another database that
/// was put in this one's place.
///
/// # A brand-new database
///
/// `init_spectral_db` stamps 14 and the numbered steps run on the next open. So
/// for the whole first process of a fresh install the daemon's copies are
/// pre-migration ones (v14): the data is copied at the first hourly tick and then
/// once per 20 hours, but Settings lists no backup of this database, and there is
/// no daily, weekly or monthly tier, until the next start.
///
/// # Accepted limits
///
///   * A build without this rule still takes dailies of whatever it runs on. A
///     build with it must be the installed one before any build adds step 65.
///   * An older build with this rule sees "at or above my top" for a database
///     that a newer build left between the two tops (a rollback), and takes
///     dailies of it. The newer build's copy survives: routine pruning deletes
///     routine names only.
///   * Nothing locks the migration across processes: two that are below the top
///     at once can both copy.
///   * The start waits for the copy, but a failed one does not stop it: that is
///     logged and the upgrade runs. The next copy is then the first for this
///     upgrade, and may already hold its steps.
///   * A daily can overlap the schema and data passes that run on every start.
///   * Restoring a REUSED copy loses what was written after it was taken.
///   * When a database is swapped in by hand, a recent copy of the DIFFERENT one
///     before it can serve for 20 hours. Only a v14 copy, of a brand-new
///     database, is never reused to migrate a later version.
///   * What is kept follows one database: the clean copy of one that is swapped
///     in can be deleted (see [`KEEP_PRE_MIGRATION_TOPS`]).
///   * A volume with neither an exclusive rename nor hard links (exFAT) gets no
///     backups; each attempt warns.
///   * Not covered: a non-empty file without a `users` table, restoring a copy,
///     and showing pre-migration copies in Settings.
fn request_snapshot(
    source_db: &Path,
    routine_dir: &Path,
    target: DbTarget,
    mode: SnapshotMode,
    forced: bool,
    known_version: Option<i32>,
) -> Result<Option<SnapshotInfo>, BackupError> {
    // The Brain files have their own version tables, which mean nothing here.
    if !matches!(target, DbTarget::Spectral) {
        if !forced && routine_copy_is_recent(routine_dir, target) {
            return Ok(None);
        }
        return take_snapshot(source_db, routine_dir, routine_dir, target, mode).map(Some);
    }

    let stored = known_version.or_else(|| probe_schema_version(source_db));
    let below_top = stored.filter(|version| *version < SPECTRAL_LADDER_VERSION);
    let folder = pre_migration_dir(source_db);

    // A folder that cannot be listed counts as one without a recent copy, and that
    // is not logged here: `take_snapshot` lists it again before it writes, and
    // fails with the reason. So there is one warning, not one per look.
    let recent_copy_serves = !forced
        && match (below_top, stored) {
            // A ladder that stalled on the way up is still covered by the copy
            // from before it. But the copy of a brand-new database must not
            // serve the real one, once that is put back.
            (Some(version), _) => has_recent_pre_migration_copy(&folder, |copy| {
                copy.top == SPECTRAL_LADDER_VERSION
                    && copy.version <= version
                    && (copy.version != SPECTRAL_SCHEMA_VERSION
                        || version == SPECTRAL_SCHEMA_VERSION)
            }),
            (None, Some(_)) => {
                has_recent_pre_migration_copy(&folder, |_| true)
                    || routine_copy_is_recent(routine_dir, target)
            }
            (None, None) => routine_copy_is_recent(routine_dir, target),
        };
    if recent_copy_serves {
        // An interrupted prune leaves files that no later copy may come to clear.
        prune_pre_migration_copies(&folder, &Local::now());
        return Ok(None);
    }

    let write_dir = match below_top {
        Some(version) => {
            tracing::info!(
                target: "permagentd::backup",
                path = %source_db.display(),
                size_bytes = std::fs::metadata(source_db).map(|m| m.len()).unwrap_or(0),
                stored_version = version,
                top = SPECTRAL_LADDER_VERSION,
                "Copying the database before its schema migration"
            );
            folder.as_path()
        }
        None => routine_dir,
    };
    let info = take_snapshot(source_db, write_dir, routine_dir, target, mode)?;
    prune_pre_migration_copies(&folder, &Local::now());
    Ok(Some(info))
}

/// Whether the newest routine copy is still within the 20 hours.
fn routine_copy_is_recent(routine_dir: &Path, target: DbTarget) -> bool {
    let existing = list_snapshots_in_dir(routine_dir, target.prefix()).unwrap_or_default();
    if is_stale(&existing, Utc::now()) {
        return false;
    }
    tracing::info!(
        target: "permagentd::backup",
        db = target.label(),
        newest = existing.first().map(|e| e.timestamp.to_rfc3339()).unwrap_or_default(),
        "Recent backup exists — skipping (within 20h)"
    );
    true
}

/// Whether `folder` holds an acceptable pre-migration copy within the 20 hours.
fn has_recent_pre_migration_copy(
    folder: &Path,
    accept: impl Fn(&PreMigrationEntry) -> bool,
) -> bool {
    let now = Utc::now();
    let copies = list_pre_migration_copies(folder).unwrap_or_default();
    let Some(copy) = copies
        .iter()
        .rfind(|copy| is_recent(copy.timestamp, now) && accept(copy))
    else {
        return false;
    };
    tracing::info!(
        target: "permagentd::backup",
        file = %copy.filename,
        age_minutes = now.signed_duration_since(copy.timestamp).num_minutes(),
        "Recent pre-migration copy exists — reusing it (within 20h)"
    );
    true
}

/// The schema version stored in the source, only to decide whether a copy is
/// needed. `None` when it has no version table, or when it cannot be read.
fn probe_schema_version(source_db: &Path) -> Option<i32> {
    read_schema_version(source_db).unwrap_or_else(|e| {
        tracing::warn!(
            target: "permagentd::backup",
            path = %source_db.display(),
            error = %e,
            "Could not read the stored schema version — following the routine backup rules"
        );
        None
    })
}

/// `Ok(None)` only when there is no version table. A table without a version is
/// an error: such a file cannot be told from a half-migrated one.
fn read_schema_version(db_path: &Path) -> rusqlite::Result<Option<i32>> {
    let conn = rusqlite::Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(PROBE_BUSY_TIMEOUT)?;
    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_version')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    conn.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
        row.get(0)
    })
    .map(Some)
}

/// `<root>/backups/spectral` for `<root>/spectral/permagent.db`. A database in
/// any other folder keeps its copies in `backups` inside that folder: going up a
/// level would leave the folder the caller chose, and a stray
/// `<root>/permagent.db` must not mix its copies with the main database's.
fn pre_migration_dir(source_db: &Path) -> PathBuf {
    let dir = source_db.parent().unwrap_or(Path::new(""));
    match dir.parent() {
        Some(root) if dir.ends_with("spectral") => {
            root.join("backups").join(DbTarget::Spectral.subdir())
        }
        _ => dir.join("backups"),
    }
}

/// List all snapshots for a given database target.
pub fn list_snapshot_info(backup_root: &Path, target: DbTarget) -> Vec<SnapshotInfo> {
    let dest_dir = backup_root.join(target.subdir());
    let listed = list_snapshots_in_dir(&dest_dir, target.prefix());
    let entries = or_warn(&dest_dir, listed).unwrap_or_default();
    let promoted = select_retained(entries, &Local::now());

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
                pre_migration: None,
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
    /// Nothing was copied.
    #[error("cannot list the backup folder {0}: {1}")]
    FolderUnreadable(PathBuf, std::io::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

// ── Internal helpers ────────────────────────────────────────────────────────

/// One attempt's private file in the backup folder. Whatever is left of it goes
/// when this is dropped, on success and on every failure.
struct TempCopy(PathBuf);

impl TempCopy {
    /// `<prefix>-<UTC>-<writer's pid>-<unique>.tmp`, read back by
    /// [`parse_temp_filename`].
    fn new(dir: &Path, prefix: &str, now: DateTime<Utc>) -> Self {
        Self(dir.join(format!(
            "{prefix}-{}-{}-{}.tmp",
            now.format(STAMP_FORMAT),
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        )))
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        for suffix in std::iter::once("").chain(SIDE_FILE_SUFFIXES) {
            let mut path = self.0.clone().into_os_string();
            path.push(suffix);
            // Usually there is nothing: the copy was published, or never begun.
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Copy, check, and publish under the name and in the folder that the copy's own
/// content calls for (see [`request_snapshot`]). `write_dir` is where the caller
/// expects it to end up; `routine_dir` is where a routine copy belongs.
fn take_snapshot(
    source_db: &Path,
    write_dir: &Path,
    routine_dir: &Path,
    target: DbTarget,
    mode: SnapshotMode,
) -> Result<SnapshotInfo, BackupError> {
    std::fs::create_dir_all(write_dir)?;
    // Before the first byte. In a folder that cannot be listed no copy ever counts
    // as recent and none can be cleared away, so every pass would add one until the
    // disk is full, or make a numbered one only to throw it away.
    list_snapshots_in_dir(write_dir, target.prefix())
        .map_err(|e| BackupError::FolderUnreadable(write_dir.to_path_buf(), e))?;
    let now = Utc::now();
    sweep_temp_files(write_dir, target.prefix(), now);

    // Check disk headroom: require 1.5x source size free on the destination volume.
    let source_size = std::fs::metadata(source_db)?.len();
    let need = (source_size as f64 * 1.5) as u64;
    let free = free_space_bytes(write_dir)?;
    if free < need {
        return Err(BackupError::InsufficientSpace {
            need_bytes: need,
            free_bytes: free,
        });
    }

    let _copying = crate::start_progress::Activity::copying();
    let tmp = TempCopy::new(write_dir, target.prefix(), now);
    let tmp_path = tmp.0.as_path();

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
        let mut dest_conn = rusqlite::Connection::open(tmp_path)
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
    if !check_integrity(tmp_path) {
        return Err(BackupError::IntegrityFailed(tmp_path.to_path_buf()));
    }

    let version_below_top = match target {
        DbTarget::Spectral => read_schema_version(tmp_path)
            .map_err(|e| {
                BackupError::SnapshotFailed(format!("read the copy's schema version: {e}"))
            })?
            .filter(|version| *version < SPECTRAL_LADDER_VERSION),
        _ => None,
    };
    let dir = match version_below_top {
        Some(_) => pre_migration_dir(source_db),
        None => routine_dir.to_path_buf(),
    };
    let (filename, stamp) = publish(tmp_path, &dir, target.prefix(), version_below_top, now)?;
    let final_path = dir.join(&filename);

    let size_bytes = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    let total_ms = t0.elapsed().as_millis();

    if let Some(version) = version_below_top {
        let copies = list_pre_migration_copies(&dir).unwrap_or_default();
        let is_first = earliest_copy_for_top(&copies, SPECTRAL_LADDER_VERSION)
            .is_some_and(|earliest| earliest.filename == filename);
        tracing::info!(
            target: "permagentd::backup",
            file = %filename,
            seconds = t0.elapsed().as_secs_f64(),
            version,
            "Pre-migration copy saved: {}",
            if is_first {
                "the first for this upgrade"
            } else {
                "not the first for this upgrade, failed steps may already have changed it"
            }
        );
    } else {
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
        if let Some(listed) = or_warn(&dir, list_snapshots_in_dir(&dir, target.prefix())) {
            // The time of the clean-up, not of the copy. One that ends after
            // midnight can find a first copy of the new day here.
            rotate(&dir, &listed, &Local::now());
        }
    }

    Ok(SnapshotInfo {
        db: target.label().to_string(),
        pre_migration: version_below_top.map(|version| PreMigrationCopy {
            filename: filename.clone(),
            version,
            top: SPECTRAL_LADDER_VERSION,
        }),
        filename,
        timestamp: stamp.to_rfc3339(),
        tier: Tier::Daily,
        size_bytes,
        integrity_ok: true,
    })
}

/// Move a finished copy to its name in `dir`, never over an existing file: the
/// move itself fails if the name is taken (an exclusive rename, or a hard link
/// where the volume has none). Then a pre-migration copy takes the next number. A
/// routine name has none, and two of those in one second are normal, so there the
/// time moves on by a second.
///
/// The content reaches the disk before the name does, because a numbered copy is
/// reused by its name, without another check.
fn publish(
    tmp_path: &Path,
    dir: &Path,
    prefix: &str,
    version_below_top: Option<i32>,
    now: DateTime<Utc>,
) -> Result<(String, DateTime<Utc>), BackupError> {
    std::fs::create_dir_all(dir)?;
    sync_to_disk(tmp_path)?;
    // Read only now that the copy is complete: if another process has published
    // one and begun to migrate, this one may hold its steps and must come later.
    // A folder that cannot be read is an error, because numbers that start over
    // would put this copy before the ones in there.
    let last_number = match version_below_top {
        Some(_) => list_pre_migration_copies(dir)?
            .last()
            .map_or(0, |newest| newest.number),
        None => 0,
    };
    let mut tmp = tempfile::TempPath::try_from_path(tmp_path)?;
    for taken in 0..60u64 {
        let (stamp, label) = match version_below_top {
            Some(version) => {
                let number = last_number.saturating_add(1 + taken);
                (
                    now,
                    format!("premigration-{number:04}-v{version}-to-v{SPECTRAL_LADDER_VERSION}"),
                )
            }
            None => (
                now + chrono::Duration::seconds(taken as i64),
                "daily".to_string(),
            ),
        };
        let filename = format!("{prefix}-{}-{label}.db", stamp.format(STAMP_FORMAT));
        match tmp.persist_noclobber(dir.join(&filename)) {
            Ok(()) => {
                // Without this a power cut can undo the rename, and the next copy
                // would sweep the finished file away under its temporary name.
                if let Err(e) = sync_to_disk(dir) {
                    tracing::warn!(
                        target: "permagentd::backup",
                        dir = %dir.display(),
                        error = %e,
                        "The backup is saved, but a power cut in the next moments could still undo it"
                    );
                }
                return Ok((filename, stamp));
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => tmp = e.path,
            Err(e) => return Err(e.error.into()),
        }
    }
    Err(BackupError::SnapshotFailed(format!(
        "no free file name in {}",
        dir.display()
    )))
}

/// Wait until everything written to `path`, a file or a folder, is on the disk. On
/// macOS `sync_all` is `F_FULLFSYNC`. SQLite's own `fsync` stops at the drive's
/// cache there, and is used here only on a volume that has nothing better.
fn sync_to_disk(path: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    let file = std::fs::File::open(path)?;
    let synced = file.sync_all();
    let unsupported = synced.as_ref().is_err_and(|e| {
        matches!(
            e.raw_os_error(),
            Some(libc::ENOTSUP | libc::ENOTTY | libc::EINVAL)
        )
    });
    if !unsupported {
        return synced;
    }
    if (unsafe { libc::fsync(file.as_raw_fd()) }) == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Remove this database's abandoned temp files from `dir` (not below it): those
/// whose writer is gone, and any older than [`TEMP_MAX_AGE`].
fn sweep_temp_files(dir: &Path, prefix: &str, now: DateTime<Utc>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some((stamp, writer)) = parse_temp_filename(&name, prefix) else {
            continue;
        };
        let expired = now
            .signed_duration_since(stamp)
            .to_std()
            .is_ok_and(|age| age > TEMP_MAX_AGE);
        if !expired && writer.is_none_or(process_exists) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => tracing::info!(
                target: "permagentd::backup",
                file = %name,
                "Removed an abandoned temporary backup file"
            ),
            Err(e) => tracing::warn!(
                target: "permagentd::backup",
                file = %name,
                error = %e,
                "Failed to remove an abandoned temporary backup file"
            ),
        }
    }
}

/// Signal 0 delivers nothing, it only looks the process up. Any answer but "no
/// such process" (a permission error, say) means it exists.
fn process_exists(pid: i32) -> bool {
    (unsafe { libc::kill(pid, 0) }) == 0
        || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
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

    Some(SnapshotEntry {
        filename: filename.to_string(),
        timestamp: parse_stamp(ts_str)?,
        tier,
        db_name: expected_prefix.to_string(),
    })
}

fn parse_stamp(stamp: &str) -> Option<DateTime<Utc>> {
    chrono::NaiveDateTime::parse_from_str(stamp, STAMP_FORMAT)
        .ok()
        .map(|time| time.and_utc())
}

/// Metadata read from a pre-migration copy's file name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreMigrationEntry {
    filename: String,
    timestamp: DateTime<Utc>,
    number: u64,
    version: i32,
    top: i32,
}

/// Parse "permagent-20260609T080000Z-premigration-0001-v55-to-v64.db".
/// [`parse_snapshot_filename`] rejects these names, which keeps them out of the
/// staleness check, the listing and the calendar retention.
fn parse_pre_migration_filename(filename: &str, prefix: &str) -> Option<PreMigrationEntry> {
    let stem = filename.strip_suffix(".db")?;
    let rest = stem.strip_prefix(prefix)?.strip_prefix('-')?;
    let (stamp, rest) = rest.split_once("-premigration-")?;
    let (number, versions) = rest.split_once("-v")?;
    let (version, top) = versions.split_once("-to-v")?;
    Some(PreMigrationEntry {
        filename: filename.to_string(),
        timestamp: parse_stamp(stamp)?,
        number: number.parse().ok()?,
        version: version.parse().ok()?,
        top: top.parse().ok()?,
    })
}

/// When a temp file was begun, and by which process. The process is `None` for
/// "memory-20260609T080000Z-daily.db.tmp", the name used before temp names
/// carried one. SQLite's side files count as the file they belong to.
fn parse_temp_filename(filename: &str, prefix: &str) -> Option<(DateTime<Utc>, Option<i32>)> {
    let name = SIDE_FILE_SUFFIXES
        .iter()
        .find_map(|suffix| filename.strip_suffix(*suffix))
        .unwrap_or(filename);
    let stem = name.strip_suffix(".tmp")?;
    if let Some(old) = parse_snapshot_filename(stem, prefix) {
        return Some((old.timestamp, None));
    }
    let mut parts = stem.strip_prefix(prefix)?.strip_prefix('-')?.splitn(3, '-');
    let stamp = parse_stamp(parts.next()?)?;
    // Zero and negative numbers would ask about process groups.
    let writer = parts.next()?.parse::<i32>().ok().filter(|pid| *pid > 0);
    parts.next()?;
    Some((stamp, writer))
}

/// Newest first.
fn list_snapshots_in_dir(dir: &Path, prefix: &str) -> std::io::Result<Vec<SnapshotEntry>> {
    let mut snapshots = parse_dir(dir, prefix, parse_snapshot_filename)?;
    snapshots.sort_by_key(|s| std::cmp::Reverse(s.timestamp));
    Ok(snapshots)
}

/// In the order they were taken, which is by number. Two processes that publish
/// at once can take the same one: then by time, then by name.
fn list_pre_migration_copies(folder: &Path) -> std::io::Result<Vec<PreMigrationEntry>> {
    let mut copies = parse_dir(
        folder,
        DbTarget::Spectral.prefix(),
        parse_pre_migration_filename,
    )?;
    copies.sort_by(|a, b| {
        (a.number, a.timestamp, &a.filename).cmp(&(b.number, b.timestamp, &b.filename))
    });
    Ok(copies)
}

/// Everything in `dir` whose name `parse` accepts. An absent folder holds nothing,
/// which is normal before the first backup. Any other error means that there may
/// be copies which could not be seen, and is returned.
fn parse_dir<T>(
    dir: &Path,
    prefix: &str,
    parse: impl Fn(&str, &str) -> Option<T>,
) -> std::io::Result<Vec<T>> {
    match std::fs::read_dir(dir) {
        Ok(entries) => parse_entries(entries, prefix, parse),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The first entry that cannot be read fails the whole list. Numbering and pruning
/// from half of one would lose copies.
fn parse_entries<T>(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    prefix: &str,
    parse: impl Fn(&str, &str) -> Option<T>,
) -> std::io::Result<Vec<T>> {
    entries
        .filter_map(|entry| {
            entry
                .map(|e| parse(&e.file_name().to_string_lossy(), prefix))
                .transpose()
        })
        .collect()
}

/// What was listed in `dir`, for a caller that can do without. The log is where an
/// unreadable folder can be told from an empty one.
fn or_warn<T>(dir: &Path, listed: std::io::Result<T>) -> Option<T> {
    listed
        .inspect_err(|e| {
            tracing::warn!(
                target: "permagentd::backup",
                dir = %dir.display(),
                error = %e,
                "Could not list the backup folder. It may hold copies; none is shown or deleted now"
            );
        })
        .ok()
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

/// Whether a pre-migration copy is from within 20 hours of now, before or after.
/// One from a clock that ran far ahead is not, or it would serve in place of
/// every new copy until that day. [`is_stale`] cannot simply do the same: such a
/// daily stays the newest, and a new one would be written every hour.
fn is_recent(timestamp: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let apart = now.signed_duration_since(timestamp).abs();
    apart
        .to_std()
        .is_ok_and(|apart| apart <= STALENESS_THRESHOLD)
}

// ── Rotation policy ─────────────────────────────────────────────────────────

/// Whether `time` is on the same day as `now`, in the time zone of `now`.
fn is_today<Tz: TimeZone>(time: DateTime<Utc>, now: &DateTime<Tz>) -> bool {
    time.with_timezone(&now.timezone()).date_naive() == now.date_naive()
}

/// Pure function: choose which snapshots to retain — the first and the newest copy
/// of today, the newest copy of each of the [`KEEP_DAILY`] most recent days, and
/// the oldest copy of each of the [`KEEP_WEEKLY`] most recent ISO weeks and
/// [`KEEP_MONTHLY`] most recent months that have a snapshot. A file claimed by
/// several buckets is kept once, labelled with the widest tier that holds it.
///
/// `now` also says in which time zone a day begins; weeks and months are in UTC.
///
/// The newest snapshot is always kept (it is a daily), so a non-empty directory
/// never prunes to nothing.
pub fn select_retained<Tz: TimeZone>(
    mut entries: Vec<SnapshotEntry>,
    now: &DateTime<Tz>,
) -> Vec<SnapshotEntry> {
    use chrono::Datelike;
    let zone = now.timezone();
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
    let today: Vec<&SnapshotEntry> = entries
        .iter()
        .filter(|e| is_today(e.timestamp, now))
        .collect();
    claim(
        today
            .first()
            .into_iter()
            .chain(today.last())
            .copied()
            .collect(),
        Tier::Daily,
    );
    claim(
        pick_per_bucket(&entries, KEEP_DAILY, false, |e| {
            e.timestamp.with_timezone(&zone).date_naive()
        }),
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

/// Apply the retention policy to `listed`, the routine copies found in `dir`.
/// Nothing else is deleted: another process can have published a copy since.
fn rotate<Tz: TimeZone>(dir: &Path, listed: &[SnapshotEntry], now: &DateTime<Tz>) {
    let keep = select_retained(listed.to_vec(), now);
    let keep_names: std::collections::HashSet<&str> =
        keep.iter().map(|e| e.filename.as_str()).collect();

    for old in listed
        .iter()
        .filter(|e| !keep_names.contains(e.filename.as_str()))
    {
        if let Err(e) = std::fs::remove_file(dir.join(&old.filename)) {
            tracing::warn!(
                target: "permagentd::backup",
                file = %old.filename,
                error = %e,
                "Failed to prune old snapshot"
            );
        } else {
            tracing::info!(
                target: "permagentd::backup",
                file = %old.filename,
                "Pruned old snapshot"
            );
        }
    }
}

/// `copies` in order, as [`list_pre_migration_copies`] returns them.
fn earliest_copy_for_top(copies: &[PreMigrationEntry], top: i32) -> Option<&PreMigrationEntry> {
    copies.iter().find(|copy| copy.top == top)
}

/// Apply [`KEEP_PRE_MIGRATION_TOPS`] to the finished copies in `folder`.
fn prune_pre_migration_copies<Tz: TimeZone>(folder: &Path, now: &DateTime<Tz>) {
    let listed = list_snapshots_in_dir(folder, DbTarget::Spectral.prefix())
        .and_then(|dailies| Ok((dailies, list_pre_migration_copies(folder)?)));
    let Some((dailies, mut copies)) = or_warn(folder, listed) else {
        return;
    };
    // What a newer build has copied is not this build's to judge.
    copies.retain(|copy| copy.top <= SPECTRAL_LADDER_VERSION);
    // This build's own upgrade first, whatever older builds have copied since.
    let own = copies
        .iter()
        .filter(|copy| copy.top == SPECTRAL_LADDER_VERSION);
    let mut tops: Vec<i32> = Vec::new();
    for copy in own.chain(copies.iter().rev()) {
        if tops.len() < KEEP_PRE_MIGRATION_TOPS && !tops.contains(&copy.top) {
            tops.push(copy.top);
        }
    }

    let mut keep: Vec<&PreMigrationEntry> = copies.last().into_iter().collect();
    keep.extend(copies.iter().find(|copy| is_today(copy.timestamp, now)));
    if let Some(newest_daily) = dailies.first() {
        keep.extend(
            copies
                .iter()
                .find(|copy| copy.timestamp > newest_daily.timestamp),
        );
    }
    for earliest in tops
        .iter()
        .filter_map(|top| earliest_copy_for_top(&copies, *top))
    {
        keep.push(earliest);
        // Of equal versions `min_by_key` returns the first one, so the earliest.
        keep.extend(
            copies
                .iter()
                .filter(|copy| copy.top == earliest.top && copy.version != earliest.version)
                .min_by_key(|copy| copy.version),
        );
    }

    for copy in copies.iter().filter(|copy| !keep.contains(copy)) {
        match std::fs::remove_file(folder.join(&copy.filename)) {
            Ok(()) => tracing::info!(
                target: "permagentd::backup",
                file = %copy.filename,
                "Pruned old pre-migration snapshot"
            ),
            Err(e) => tracing::warn!(
                target: "permagentd::backup",
                file = %copy.filename,
                error = %e,
                "Failed to prune old pre-migration snapshot"
            ),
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
        run_backup_pass().await;
    }
}

/// One complete pass of [`backup_scheduler_loop`]: when it returns, every
/// database has been copied, skipped or reported.
pub async fn run_backup_pass() {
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
            Err(e) => tracing::warn!(
                target: "permagentd::backup",
                db = target.label(),
                error = %e,
                "Scheduled backup failed"
            ),
        }
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Timelike};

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
    fn pre_migration_dir_never_leaves_the_folder_the_caller_chose() {
        for (database, copies) in [
            ("/r/spectral/permagent.db", "/r/backups/spectral"),
            ("/r/data/permagent.db", "/r/data/backups"),
            ("/r/permagent.db", "/r/backups"),
        ] {
            assert_eq!(pre_migration_dir(Path::new(database)), Path::new(copies));
        }
    }

    // ── What a copy of permagent.db is ──────────────────────────────────
    //
    // Ages come from the times in made-up file names; nothing here waits.

    const TOP: i32 = SPECTRAL_LADDER_VERSION;

    /// A made-up profile: `spectral/permagent.db` and `backups/spectral`.
    struct Profile(tempfile::TempDir);

    impl Profile {
        fn with(sql: &str) -> Self {
            let profile = Self(tempfile::tempdir().unwrap());
            std::fs::create_dir_all(profile.0.path().join("spectral")).unwrap();
            std::fs::create_dir_all(profile.folder()).unwrap();
            profile.run(sql);
            profile
        }

        fn at(version: i32) -> Self {
            let profile = Self::with("CREATE TABLE schema_version (version INTEGER PRIMARY KEY);");
            profile.stamp(version);
            profile
        }

        fn run(&self, sql: &str) {
            let conn = rusqlite::Connection::open(self.db()).unwrap();
            conn.execute_batch(sql).unwrap();
        }

        fn stamp(&self, version: i32) {
            self.run(&format!("INSERT INTO schema_version VALUES ({version});"));
        }

        /// Put another database, at `version`, where this one was.
        fn replace_db(&self, version: i32) {
            std::fs::copy(Self::at(version).db(), self.db()).unwrap();
        }

        fn db(&self) -> PathBuf {
            self.0.path().join("spectral/permagent.db")
        }

        fn backup_root(&self) -> PathBuf {
            self.0.path().join("backups")
        }

        fn folder(&self) -> PathBuf {
            self.backup_root().join("spectral")
        }

        /// Add a file with the name of a copy taken `hours` ago, or ahead of now
        /// if negative.
        fn add(&self, hours: i64, label: &str) -> String {
            let stamp = (Utc::now() - chrono::Duration::hours(hours)).format(STAMP_FORMAT);
            let name = format!("permagent-{stamp}-{label}.db");
            std::fs::write(self.folder().join(&name), b"made up").unwrap();
            name
        }

        /// Rename a copy as if the clock had shown `hours` ago when it was taken.
        fn restamp(&self, name: &str, hours: i64) -> String {
            let label = name.splitn(3, '-').nth(2).unwrap();
            let renamed = self.add(hours, label.strip_suffix(".db").unwrap());
            std::fs::rename(self.folder().join(name), self.folder().join(&renamed)).unwrap();
            renamed
        }

        fn files(&self) -> Vec<String> {
            files_in(&self.folder())
        }

        fn routine(&self) -> Result<bool, BackupError> {
            snapshot_if_stale(
                &self.db(),
                &self.backup_root(),
                DbTarget::Spectral,
                SnapshotMode::Fast,
            )
        }

        fn forced(&self) -> Result<SnapshotInfo, BackupError> {
            force_snapshot(
                &self.db(),
                &self.backup_root(),
                DbTarget::Spectral,
                SnapshotMode::Compacted,
            )
        }
    }

    /// Every name in `dir`, oldest first where the prefixes match. Nothing but
    /// finished copies may be left there.
    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    fn pre_migration(number: u64, version: i32, top: i32) -> String {
        format!("premigration-{number:04}-v{version}-to-v{top}")
    }

    /// Now, in a time zone where it is noon: a few hours ago is still today, and
    /// 13 hours ago is not, whenever the test runs.
    fn noon() -> DateTime<chrono::FixedOffset> {
        let now = Utc::now();
        let seconds = 12 * 3600 - now.num_seconds_from_midnight() as i32;
        now.with_timezone(&chrono::FixedOffset::east_opt(seconds).unwrap())
    }

    fn assert_only_file(files: &[String], label: &str) {
        assert_eq!(files.len(), 1, "{files:?}");
        assert!(files[0].ends_with(&format!("-{label}.db")), "{files:?}");
    }

    /// What `f` logs, at `level` and above.
    fn logged(level: tracing::Level, f: impl FnOnce()) -> String {
        use std::sync::{Arc, Mutex};
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // While the process has a single subscriber, `tracing` asks the thread that
        // reaches a log line first whether anyone listens, and remembers the answer: a
        // test beside this one, without a subscriber, would switch the line off here too.
        // With two it asks them all.
        let _second = tracing::Dispatch::new(
            tracing_subscriber::fmt()
                .with_max_level(level)
                .with_writer(std::io::sink)
                .finish(),
        );
        let sink = Sink(Arc::new(Mutex::new(Vec::new())));
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(level)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = sink.0.lock().unwrap().clone();
        String::from_utf8_lossy(&bytes).to_string()
    }

    #[test]
    fn the_version_inside_a_copy_decides_what_it_is() {
        let below = Profile::at(55);
        assert!(below.routine().unwrap());
        assert_only_file(&below.files(), &pre_migration(1, 55, TOP));
        assert!(list_snapshot_info(&below.backup_root(), DbTarget::Spectral).is_empty());

        for version in [TOP, TOP + 1] {
            let current = Profile::at(version);
            assert!(current.routine().unwrap());
            assert_only_file(&current.files(), "daily");
        }

        // A Brain file's own version table means nothing here.
        let root = below.backup_root();
        snapshot_if_stale(&below.db(), &root, DbTarget::Brain, SnapshotMode::Fast).unwrap();
        assert_only_file(&files_in(&root.join("brain")), "daily");
    }

    #[test]
    fn the_result_names_a_pre_migration_copy_and_leaves_a_routine_one_as_it_was() {
        let below = Profile::at(55);
        let info = below.forced().unwrap();
        assert_eq!(below.files(), std::slice::from_ref(&info.filename));
        assert_eq!(
            info.pre_migration,
            Some(PreMigrationCopy {
                filename: info.filename,
                version: 55,
                top: TOP,
            })
        );

        let routine = serde_json::to_value(Profile::at(TOP).forced().unwrap()).unwrap();
        assert!(routine.get("pre_migration").is_none(), "{routine}");
    }

    #[test]
    fn a_recent_copy_for_this_upgrade_is_reused_unless_forced() {
        let profile = Profile::at(55);
        profile.add(21, &pre_migration(1, 55, TOP));
        assert!(profile.routine().unwrap());
        assert_eq!(profile.files().len(), 2);
        assert!(!profile.routine().unwrap());
        assert_eq!(profile.files().len(), 2);

        // Neither another upgrade's copy nor one from further up will do.
        for label in [pre_migration(1, 55, TOP + 1), pre_migration(1, 57, TOP)] {
            let profile = Profile::at(55);
            profile.add(1, &label);
            assert!(profile.routine().unwrap(), "{label}");
        }

        // Two forced copies both exist, even from one second. The third removes
        // the second, and that is retention, not a lost file: of one upgrade the
        // earliest and the newest stay.
        let profile = Profile::at(55);
        let first = profile.forced().unwrap().filename;
        let second = profile.forced().unwrap().filename;
        assert_eq!(profile.files(), [first.clone(), second]);
        let third = profile.forced().unwrap().filename;
        assert_eq!(profile.files(), [first, third]);
    }

    /// Or the copy of a fresh start would let the real database, once it is put
    /// back, be migrated without a copy of its own.
    #[test]
    fn the_copy_of_a_brand_new_database_serves_no_other() {
        for (version, copied) in [(SPECTRAL_SCHEMA_VERSION, false), (55, true)] {
            let profile = Profile::at(version);
            profile.add(1, &pre_migration(1, SPECTRAL_SCHEMA_VERSION, TOP));
            assert_eq!(profile.routine().unwrap(), copied, "v{version}");
        }
    }

    /// Both for a request below the top and for the daily of a current database.
    #[test]
    fn a_copy_from_far_ahead_of_now_is_not_recent() {
        for version in [55, TOP] {
            for (hours_ahead, copied) in [(1, false), (21, true), (30 * 24, true)] {
                let profile = Profile::at(version);
                profile.add(-hours_ahead, &pre_migration(1, 55, TOP));
                let taken = profile.routine().unwrap();
                assert_eq!(taken, copied, "v{version}, {hours_ahead} h ahead");
            }
        }
    }

    /// Two copies finished in one second. A pre-migration name keeps the real
    /// time, because its number already differs.
    #[test]
    fn publishing_never_replaces_a_file() {
        let now = utc(2026, 1, 1);
        let numbered = |number| format!("20260101T030000Z-{}", pre_migration(number, 55, TOP));
        for (version_below_top, names) in [
            (
                None,
                ["20260101T030000Z-daily", "20260101T030001Z-daily"].map(String::from),
            ),
            (Some(55), [numbered(1), numbered(2)]),
        ] {
            let dir = tempfile::tempdir().unwrap();
            for content in ["first", "second"] {
                let tmp = dir.path().join("a.tmp");
                std::fs::write(&tmp, content).unwrap();
                publish(&tmp, dir.path(), "permagent", version_below_top, now).unwrap();
            }

            let files = names.map(|name| format!("permagent-{name}.db"));
            assert_eq!(files_in(dir.path()), files);
            let read = |name: &String| std::fs::read_to_string(dir.path().join(name)).unwrap();
            assert_eq!([read(&files[0]), read(&files[1])], ["first", "second"]);
        }
    }

    /// Four digits are the least a number is written with, not the most.
    #[test]
    fn numbers_go_on_past_four_digits() {
        let profile = Profile::at(55);
        // Taken now, not earlier: after midnight the next one would stay as well, as
        // the first of its day.
        let first = profile.add(0, &pre_migration(9999, 55, TOP));
        profile.forced().unwrap();
        profile.forced().unwrap();
        let newest = profile.forced().unwrap().filename;
        assert!(newest.contains("-premigration-10002-v55-"), "{newest}");
        // Within one second the names do not sort by number.
        let mut kept = [first, newest];
        kept.sort();
        assert_eq!(profile.files(), kept);
    }

    /// Run `f` while `dir` can be written to but not listed. Root can list it all
    /// the same. Then `f` does not run, and the test has to stop: it would prove
    /// nothing.
    fn while_unreadable<T>(dir: &Path, f: impl FnOnce() -> T) -> Option<T> {
        use std::os::unix::fs::PermissionsExt;
        let allow = |mode| {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o300);
        let hidden = std::fs::read_dir(dir).is_err();
        let result = hidden.then(f);
        allow(0o700);
        if !hidden {
            eprintln!("skipped: this user can list any folder, as root can");
        }
        result
    }

    /// Below the top and at it. The one warning is from "Back up now"; an automatic
    /// request leaves its own to the caller.
    #[test]
    fn nothing_is_copied_into_a_folder_that_cannot_be_listed() {
        for version in [55, TOP] {
            let profile = Profile::at(version);
            let requests = || {
                logged(tracing::Level::WARN, || {
                    let automatic = profile.routine().map(|_| ());
                    let on_demand = profile.forced().map(|_| ());
                    for taken in [automatic, on_demand] {
                        // Only this error means that no copying was begun.
                        assert!(
                            matches!(taken, Err(BackupError::FolderUnreadable(..))),
                            "v{version}: {taken:?}"
                        );
                    }
                })
            };
            let Some(log) = while_unreadable(&profile.folder(), requests) else {
                return;
            };
            assert_eq!(log.matches("WARN").count(), 1, "v{version}: {log}");
            assert!(log.contains("cannot list the backup folder"), "{log}");
            assert!(profile.files().is_empty(), "v{version}");
        }
    }

    /// Numbers that start over would put a new copy before the ones it cannot see.
    #[test]
    fn a_copy_gets_no_number_when_the_folder_cannot_be_listed() {
        let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let tmp = from.path().join("a.tmp");
        std::fs::write(&tmp, b"made up").unwrap();
        let attempt = || publish(&tmp, to.path(), "permagent", Some(55), Utc::now());

        let Some(published) = while_unreadable(to.path(), attempt) else {
            return;
        };

        assert!(matches!(published, Err(BackupError::Io(_))));
        assert!(files_in(to.path()).is_empty());
    }

    /// The two entries before the error are no list to number or to delete from.
    #[test]
    fn a_listing_that_fails_in_the_middle_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        for day in 1..=3 {
            std::fs::write(dir.path().join(at(utc(2026, 11, day)).filename), b"").unwrap();
        }
        let mut entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 3);
        entries.insert(2, Err(std::io::Error::other("made up")));

        let listed = parse_entries(entries.into_iter(), "memory", parse_snapshot_filename);

        assert_eq!(listed.unwrap_err().to_string(), "made up");
    }

    /// The folder too: a sync that fails there is only logged.
    #[test]
    fn a_file_and_a_folder_can_be_synced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.db");
        std::fs::write(&file, b"made up").unwrap();
        sync_to_disk(&file).unwrap();
        sync_to_disk(dir.path()).unwrap();
        assert!(sync_to_disk(&dir.path().join("absent")).is_err());
    }

    /// Of three alike, either clean-up deletes the middle one, once it can see it.
    #[test]
    fn an_unreadable_folder_loses_no_copy() {
        let profile = Profile::at(55);
        let dir = profile.folder();
        for number in 1..=3u64 {
            let daily = at(utc(2026, 11, 20) + chrono::Duration::hours(number as i64));
            std::fs::write(dir.join(daily.filename), b"made up").unwrap();
            profile.add(30, &pre_migration(number, 55, TOP));
        }
        let before = profile.files();
        let clean_up = || {
            if let Some(listed) = or_warn(&dir, list_snapshots_in_dir(&dir, "memory")) {
                rotate(&dir, &listed, &utc(2026, 11, 20));
            }
            prune_pre_migration_copies(&dir, &noon());
        };

        if while_unreadable(&dir, clean_up).is_none() {
            return;
        }
        assert_eq!(profile.files(), before);
        clean_up();
        assert_eq!(profile.files().len(), 4);
    }

    #[test]
    fn a_migration_that_stalls_higher_takes_no_second_copy() {
        let profile = Profile::at(55);
        assert!(profile.routine().unwrap());
        let first = profile.files();
        for version in [57, 60] {
            profile.stamp(version);
            assert!(!profile.routine().unwrap(), "v{version}");
        }
        assert_eq!(profile.files(), first);
    }

    /// The copies of one upgrade in the order they are taken, and the numbers of
    /// those that stay. The prune runs after each, as in real life.
    #[test]
    fn pruning_keeps_the_first_copy_of_either_database_and_the_newest() {
        let orders: [(&[i32], &[usize]); 7] = [
            // A fresh start, then the real database, whose upgrade fails.
            (&[SPECTRAL_SCHEMA_VERSION, 55, 56, 57], &[1, 2, 4]),
            // The real one, then an older one.
            (&[55, 50, 51], &[1, 2, 3]),
            (&[55, 50, 51, 52], &[1, 2, 4]),
            // One database, stuck at one step, or stalling a little higher.
            (&[55, 55, 55], &[1, 3]),
            (&[55, 57, 60, 61], &[1, 2, 4]),
            // The limit: the second copy is the clean one of another database that
            // starts at the same version, and it is lost.
            (&[54, 54, 56, 57], &[1, 3, 4]),
            (&[55, 55, 56], &[1, 3]),
        ];
        for (versions, kept) in orders {
            let profile = Profile::at(55);
            let mut names = Vec::new();
            for (number, version) in (1..).zip(versions) {
                names.push(profile.add(30, &pre_migration(number, *version, TOP)));
                prune_pre_migration_copies(&profile.folder(), &noon());
            }
            let kept: Vec<String> = kept
                .iter()
                .map(|number| names[number - 1].clone())
                .collect();
            assert_eq!(profile.files(), kept, "{versions:?}");
        }
    }

    /// The most that can stay. In both upgrades a second database took the first
    /// one's place: the real one after a fresh start, and an older one. Then the
    /// last upgrade was given up, an older build took a daily, and it is now being
    /// tried again.
    #[test]
    fn at_most_seven_copies_of_two_upgrades_stay() {
        let profile = Profile::at(60);
        let add =
            |hours, number, version, top| profile.add(hours, &pre_migration(number, version, top));
        add(200, 1, 50, TOP - 2);
        let fresh = add(190, 2, SPECTRAL_SCHEMA_VERSION, TOP - 1);
        let real_after_it = add(185, 3, 55, TOP - 1);
        add(180, 4, 56, TOP - 1);
        let real = add(170, 5, 58, TOP);
        let older_after_it = add(160, 6, 57, TOP);
        // The same number, as two processes at once can take it: the time decides.
        add(150, 6, 57, TOP);
        let daily = profile.add(100, "daily");
        let new_attempt = add(70, 7, 57, TOP);
        add(50, 8, 57, TOP);
        let first_today = add(5, 9, 57, TOP);
        add(3, 10, 57, TOP);
        // Neither one of the seven nor the newest of them.
        let newer_builds = add(2, 12, TOP, TOP + 1);
        let newest = add(1, 11, 60, TOP);

        prune_pre_migration_copies(&profile.folder(), &noon());

        assert_eq!(
            profile.files(),
            [
                fresh,
                real_after_it,
                real,
                older_after_it,
                daily,
                new_attempt,
                first_today,
                newer_builds,
                newest
            ]
        );
    }

    #[test]
    fn the_first_pre_migration_copy_of_today_stays_for_the_day() {
        let profile = Profile::at(55);
        let add = |hours, number| profile.add(hours, &pre_migration(number, 55, TOP));
        let original = add(100, 1);
        add(30, 2);
        let first_today = add(5, 3);
        add(3, 4);
        let newest = add(1, 5);

        prune_pre_migration_copies(&profile.folder(), &noon());
        assert_eq!(
            profile.files(),
            [original.clone(), first_today, newest.clone()]
        );

        let tomorrow = noon() + chrono::Duration::days(1);
        prune_pre_migration_copies(&profile.folder(), &tomorrow);
        assert_eq!(profile.files(), [original, newest]);
    }

    /// An upgrade fails, an older build runs for some days, and the upgrade is
    /// tried again. The first copy of the second attempt has the days in between,
    /// without the steps that failed later.
    #[test]
    fn the_first_copy_after_the_newest_daily_stays() {
        let profile = Profile::at(55);
        let add = |hours, number| profile.add(hours, &pre_migration(number, 55, TOP));
        let first_attempt = add(200, 1);
        let [older_daily, newest_daily] = [100, 80].map(|hours| profile.add(hours, "daily"));
        let second_attempt = add(70, 2);
        add(50, 3);
        let newest = add(30, 4);

        prune_pre_migration_copies(&profile.folder(), &noon());

        assert_eq!(
            profile.files(),
            [
                first_attempt,
                older_daily,
                newest_daily,
                second_attempt,
                newest
            ]
        );
    }

    /// The clean copy says 10:00. The next step changes the file, but fails before
    /// its stamp. The clock is set back, so that a forced copy says 09:00, and one
    /// more is taken later.
    #[test]
    fn a_clock_set_back_does_not_cost_the_clean_copy() {
        let profile = Profile::at(55);
        assert!(profile.routine().unwrap());
        let clean = profile.restamp(&profile.files()[0], 2);
        profile.run("CREATE TABLE half_done (id INTEGER);");
        let half_done = profile.forced().unwrap().filename;
        profile.restamp(&half_done, 3);

        let later = profile.forced().unwrap().filename;

        assert_eq!(profile.files(), [clean, later]);
    }

    /// After a failed upgrade someone starts fresh, or puts an older backup back.
    /// Or the fresh start came first, and then the real database is put back.
    #[test]
    fn a_second_database_costs_neither_first_copy() {
        for (first, second) in [
            (55, SPECTRAL_SCHEMA_VERSION),
            (55, 54),
            (SPECTRAL_SCHEMA_VERSION, 55),
        ] {
            let profile = Profile::at(first);
            let log = logged(tracing::Level::INFO, || {
                assert!(profile.routine().unwrap());
            });
            assert!(log.contains("saved: the first for this upgrade"), "{log}");
            profile.restamp(&profile.files()[0], 2);

            profile.replace_db(second);
            let log = logged(tracing::Level::INFO, || {
                assert!(profile.routine().unwrap(), "v{first}, v{second}");
            });
            assert!(log.contains("saved: not the first"), "{log}");
            let mut kept = profile.files();
            assert_eq!(kept.len(), 2, "v{first}, v{second}: {kept:?}");

            // Later copies replace each other, never those two.
            profile.forced().unwrap();
            kept.push(profile.forced().unwrap().filename);
            assert_eq!(profile.files(), kept, "v{first}, v{second}");
        }
    }

    /// Two other builds' copies are named ahead of now, by a clock that was wrong.
    /// The second request, like the store's own after a start, reuses the copy
    /// from the first, and cleans up as well.
    #[test]
    fn other_builds_copies_do_not_cost_this_builds_own() {
        let profile = Profile::at(55);
        profile.add(-48, &pre_migration(1, 50, TOP - 2));
        let other = profile.add(-24, &pre_migration(2, 52, TOP - 1));
        let own = format!("-{}.db", pre_migration(3, 55, TOP));
        for copied in [true, false] {
            assert_eq!(profile.routine().unwrap(), copied);
            let files = profile.files();
            assert_eq!(files.len(), 2, "{files:?}");
            assert!(files[0].ends_with(&own), "{files:?}");
            assert_eq!(files[1], other);
        }

        // Two newer builds have run since, and this one is back. Their copies stay
        // too, and cost no other its place.
        let newer = [
            profile.add(3, &pre_migration(4, TOP, TOP + 1)),
            profile.add(2, &pre_migration(5, TOP + 1, TOP + 2)),
        ];
        assert!(!profile.routine().unwrap());
        let files = profile.files();
        assert_eq!(files.len(), 4, "{files:?}");
        assert_eq!(files[..2], newer);
        assert!(files[2].ends_with(&own), "{files:?}");
        assert_eq!(files[3], other);
    }

    #[test]
    fn a_recent_pre_migration_copy_counts_as_fresh_after_the_upgrade() {
        let profile = Profile::at(TOP);
        let elsewhere = tempfile::tempdir().unwrap();
        let routine_elsewhere = || {
            snapshot_if_stale(
                &profile.db(),
                elsewhere.path(),
                DbTarget::Spectral,
                SnapshotMode::Fast,
            )
            .unwrap()
        };
        let copy = profile.add(19, &pre_migration(1, 55, TOP));
        assert!(!profile.routine().unwrap());
        assert!(!routine_elsewhere());

        std::fs::remove_file(profile.folder().join(copy)).unwrap();
        profile.add(21, &pre_migration(1, 55, TOP));
        assert!(routine_elsewhere());
        assert_only_file(&files_in(&elsewhere.path().join("spectral")), "daily");
        assert!(profile.routine().unwrap());
    }

    #[test]
    fn a_failed_probe_follows_the_routine_rules_with_one_warning() {
        let profile = Profile::with("CREATE TABLE schema_version (other TEXT);");
        let daily = profile.add(1, "daily");
        let log = logged(tracing::Level::WARN, || {
            assert!(!profile.routine().unwrap());
        });
        assert_eq!(log.matches("WARN").count(), 1, "{log}");
        assert!(log.contains("Could not read the stored schema version"));
        assert_eq!(profile.files(), [daily]);

        let no_version_table = Profile::with("CREATE TABLE made_up (id INTEGER);");
        assert!(no_version_table.routine().unwrap());
        assert_only_file(&no_version_table.files(), "daily");
    }

    #[test]
    fn the_content_wins_over_the_version_the_caller_read() {
        for (inside, caller_read) in [(TOP, 55), (55, TOP)] {
            let profile = Profile::at(inside);
            let routine_dir = profile.0.path().join("routine");
            let taken = request_snapshot(
                &profile.db(),
                &routine_dir,
                DbTarget::Spectral,
                SnapshotMode::Fast,
                false,
                Some(caller_read),
            );

            assert!(taken.unwrap().is_some());
            // The folder a wrong guess wrote to first is left empty.
            if inside == TOP {
                assert_only_file(&files_in(&routine_dir), "daily");
                assert!(profile.files().is_empty());
            } else {
                assert_only_file(&profile.files(), &pre_migration(1, 55, TOP));
                assert!(files_in(&routine_dir).is_empty());
            }
        }
    }

    #[test]
    fn a_copy_whose_version_cannot_be_read_is_not_kept() {
        for table in [
            "CREATE TABLE schema_version (other TEXT);",
            // Empty, so it holds no version either.
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY);",
        ] {
            let profile = Profile::with(table);
            assert!(profile.routine().is_err(), "{table}");
            let log = logged(tracing::Level::WARN, || {
                assert!(profile.forced().is_err(), "{table}");
            });
            assert!(log.contains("On-demand backup failed"), "{log}");
            assert!(profile.files().is_empty(), "{table}");
        }
    }

    #[test]
    fn abandoned_temp_files_are_removed_before_a_copy() {
        let profile = Profile::at(TOP);
        let live = std::process::id();
        // No system hands out a process number this high.
        let dead = i32::MAX;
        let add = |minutes: i64, rest: &str| {
            let stamp = (Utc::now() - chrono::Duration::minutes(minutes)).format(STAMP_FORMAT);
            let name = format!("permagent-{stamp}-{rest}");
            std::fs::write(profile.folder().join(&name), b"made up").unwrap();
            name
        };
        let mut kept = vec![
            add(5, &format!("{live}-a.tmp")),
            // No process to ask about, so only the age counts.
            add(5, "0-b.tmp"),
            add(5, "daily.db.tmp"),
        ];
        for abandoned in [
            (0, format!("{dead}-c.tmp")),
            (5, format!("{dead}-d.tmp-wal")),
            (61, format!("{live}-e.tmp")),
            (61, "0-f.tmp".to_string()),
            (61, "daily.db.tmp".to_string()),
        ] {
            add(abandoned.0, &abandoned.1);
        }

        kept.push(profile.forced().unwrap().filename);

        kept.sort();
        assert_eq!(profile.files(), kept);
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
            rotate(dir, &list_snapshots_in_dir(dir, "memory").unwrap(), &now);

            let kept = list_snapshots_in_dir(dir, "memory").unwrap();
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
        let kept = select_retained(list_snapshots_in_dir(tmp.path(), "memory").unwrap(), &now);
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
        let kept = select_retained(entries, &now);
        // One more for the first copy of today, 20 hours before the newest.
        assert!(kept.len() <= KEEP_DAILY + KEEP_WEEKLY + KEEP_MONTHLY + 1);
        assert_eq!(kept[0].timestamp, now, "newest is always kept");
        assert_eq!(kept[1].timestamp, now - chrono::Duration::hours(20));
        let oldest = now.signed_duration_since(kept.last().unwrap().timestamp);
        assert!(oldest.num_days() >= 30, "{kept:?}");
    }

    /// Four hours behind UTC the date in the file names changes at 20:00, in the
    /// middle of somebody's evening. The two older copies are the first of their
    /// month and week, so none of today's stays for that reason.
    #[test]
    fn the_first_and_the_latest_copy_of_a_day_west_of_greenwich_stay() {
        let zone = chrono::FixedOffset::west_opt(4 * 3600).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let back_up = |day, hour, minute| {
            let now = zone
                .with_ymd_and_hms(2026, 11, day, hour, minute, 0)
                .unwrap();
            let name = at(now.with_timezone(&Utc)).filename;
            std::fs::write(dir.join(&name), b"made up").unwrap();
            rotate(dir, &list_snapshots_in_dir(dir, "memory").unwrap(), &now);
            name
        };
        let month = back_up(2, 9, 0);
        let week = back_up(16, 9, 0);
        let first = back_up(18, 10, 0);
        let mut latest = String::new();
        for (hour, minute) in [(19, 50), (20, 10), (23, 30)] {
            latest = back_up(18, hour, minute);
            assert_eq!(
                files_in(dir),
                [&month, &week, &first, &latest].map(String::clone),
                "{hour}:{minute}"
            );
        }

        // On a later day one copy of this one stays.
        let next_day = back_up(19, 8, 0);
        assert_eq!(files_in(dir), [month, week, latest, next_day]);
    }

    /// Names from a clock that ran ahead fill both daily places.
    #[test]
    fn copies_from_the_future_do_not_cost_those_of_today() {
        let now = utc(2026, 11, 18);
        let hours_ago = |hours| at(now - chrono::Duration::hours(hours));
        let (first, between, newest) = (hours_ago(2), hours_ago(1), hours_ago(0));
        let entries = vec![
            // The first of its month and week.
            at(utc(2026, 11, 2)),
            at(utc(2026, 11, 16)),
            first.clone(),
            between.clone(),
            newest.clone(),
            at(utc(2026, 11, 19)),
            at(utc(2026, 11, 20)),
        ];

        let kept = select_retained(entries, &now);

        assert_eq!(kept.len(), 6, "{kept:?}");
        assert!(kept.contains(&first) && kept.contains(&newest), "{kept:?}");
        assert!(!kept.contains(&between), "{kept:?}");
    }

    /// A young directory keeps what it has rather than pruning to nothing.
    #[test]
    fn a_young_history_keeps_what_it_has() {
        let now = utc(2026, 11, 20);
        let entries = vec![at(now), at(now - chrono::Duration::days(1))];
        let kept = select_retained(entries, &now);
        assert_eq!(kept.len(), 2, "{kept:?}");
    }

    /// One snapshot must not be counted three times.
    #[test]
    fn one_old_snapshot_is_kept_exactly_once() {
        let kept = select_retained(vec![at(utc(2025, 1, 1))], &utc(2026, 11, 20));
        assert_eq!(kept.len(), 1, "{kept:?}");
    }

    /// Buckets count periods that have a snapshot, so a gap in backups does
    /// not prune the last copy from before the gap.
    #[test]
    fn a_gap_in_backups_keeps_the_copy_from_before_it() {
        let now = utc(2026, 11, 20);
        let old = now - chrono::Duration::days(400);
        let entries = vec![at(now), at(now - chrono::Duration::days(9)), at(old)];
        let kept = select_retained(entries, &now);
        assert!(kept.iter().any(|e| e.timestamp == old), "{kept:?}");
    }

    #[test]
    fn an_empty_directory_retains_nothing() {
        assert!(select_retained(vec![], &Utc::now()).is_empty());
    }

    /// Another process publishes a copy after this one has listed the folder.
    #[test]
    fn rotation_deletes_only_what_was_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // Four in one day. The first is also the oldest of its week and month.
        let [first, second, third, unseen] =
            [0, 1, 2, 3].map(|hours| at(utc(2026, 11, 20) + chrono::Duration::hours(hours)));
        for entry in [&first, &second, &third] {
            std::fs::write(dir.join(&entry.filename), b"made up").unwrap();
        }
        let listed = list_snapshots_in_dir(dir, "memory").unwrap();
        std::fs::write(dir.join(&unseen.filename), b"made up").unwrap();

        rotate(dir, &listed, &unseen.timestamp);

        assert_eq!(
            files_in(dir),
            [first.filename, third.filename, unseen.filename]
        );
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
