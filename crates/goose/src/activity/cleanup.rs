//! Brain cleanup routines: noise pruning and cluster consolidation.
//!
//! Both functions select rows directly from the Brain's SQLite database via
//! rusqlite and delete them through the Brain, for good. They run at every
//! daemon start (spawn_blocking), after the Brain is mounted.

use super::ingestion::{extract_domain_from_content, navigation_address, web_address};
use anyhow::Result;
use std::collections::BTreeMap;
use tracing::{debug, info, warn};

/// Episode for every consolidated browser-navigation summary (R45). Stable
/// forever, because these summaries are keyed upserts refreshed on each
/// startup sweep — see the write site for why a per-run id would be wrong.
const BROWSER_ROLLUP_EPISODE_ID: &str = "activity:rollup:browser_navigated";

/// How long a cleanup connection will wait to acquire SQLite's write lock
/// before giving up with SQLITE_BUSY.
const CLEANUP_BUSY_TIMEOUT_MS: u64 = 30_000;

/// Open a connection to the Brain's `memory.db` configured for write-lock
/// contention at daemon startup.
///
/// The DB is already in WAL mode (Spectral's `SqliteStore` sets it), but WAL
/// still serializes writers: a second connection issuing `DELETE`/`UPDATE`
/// while the Brain's own connection holds the write lock (auto-migration,
/// health-check recall, annotation backfill, all racing at startup) gets an
/// immediate `SQLITE_BUSY` and the cleanup silently fails (#122).
///
/// Setting `busy_timeout` makes SQLite retry-with-backoff internally for up to
/// [`CLEANUP_BUSY_TIMEOUT_MS`], so the cleanup waits out the startup write
/// window instead of bailing on first contention. This is the minimal robust
/// fix: Spectral exposes no shared-connection accessor, and there is no
/// init-complete signal to await.
fn open_cleanup_conn(db_path: &std::path::Path) -> Result<rusqlite::Connection> {
    let conn = rusqlite::Connection::open(db_path)?;
    conn.busy_timeout(std::time::Duration::from_millis(CLEANUP_BUSY_TIMEOUT_MS))?;
    Ok(conn)
}

/// SQL condition for a browser navigation that the activity recorder wrote
/// (`ingestion.rs`: `brain_key`, `render_content`).
///
/// Every part is needed. `source` says who wrote the row; the key does not,
/// because other writers choose their own. The event type is matched as a key
/// segment of its own, because a `project_selected` key ends in a project id,
/// which may contain any word. The text is matched because the Brain keeps the
/// first `source` of a row when another writer reuses its key.
const RECORDED_NAVIGATION: &str = "(source = 'permagent.activity' \
    AND key GLOB 'activity:[0-9]*:browser_navigated:*' \
    AND content LIKE 'Navigated to %')";

/// The same for a completed chat turn (token counts, not the turn's text).
const RECORDED_CHAT_TURN: &str = "(source = 'permagent.activity' \
    AND key GLOB 'activity:[0-9]*:chat_turn_completed:*' \
    AND content LIKE 'Chat turn completed%')";

/// Whether a key has the recorder's form, `activity:<seconds>:<event type>:...`.
/// The GLOB patterns above only come near: they ask for one digit, and their `*`
/// also takes colons.
fn has_recorder_form(key: &str) -> bool {
    let mut parts = key.split(':').skip(1);
    let is_time = |time: &str| !time.is_empty() && time.bytes().all(|b| b.is_ascii_digit());
    parts.next().is_some_and(is_time)
        && matches!(
            parts.next(),
            Some("browser_navigated" | "chat_turn_completed")
        )
}

/// Words in the addresses of ads, trackers and captchas, in lower case.
const NOISE_WORDS: &[&str] = &[
    "doubleclick",
    "crwdcntrl",
    "recaptcha",
    "adtrafficquality",
    "ogs.google.com",
    "googleads",
];

/// Whether a recorded navigation went to an empty tab or to an address with one
/// of the [`NOISE_WORDS`]. Its title does not count: that may be a page about them.
fn is_noise_address(content: &str) -> bool {
    let Some(address) = navigation_address(content) else {
        return false;
    };
    address.to_ascii_lowercase().starts_with("about:blank")
        || web_address(address).is_some_and(|url| {
            let url = url.as_str().to_ascii_lowercase();
            NOISE_WORDS.iter().any(|word| url.contains(word))
        })
}

/// Keys of the noise among the recorder's own rows. The words name addresses,
/// so they count in browser navigations only: a chat, a document or a terminal
/// command that mentions one is not noise.
fn noise_memory_keys(conn: &rusqlite::Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT key, content, {RECORDED_CHAT_TURN} OR LENGTH(content) < 100 \
         FROM memories \
         WHERE {RECORDED_CHAT_TURN} OR {RECORDED_NAVIGATION}"
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, bool>(2)?,
        ))
    })?;

    let mut keys = Vec::new();
    for row in rows {
        let (key, content, is_noise) = row?;
        if has_recorder_form(&key) && (is_noise || is_noise_address(&content)) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// Delete pure-noise memories from the Brain corpus.
///
/// Targets, all of them rows the activity recorder wrote:
/// - about:blank navigations
/// - ad/tracking URLs (doubleclick, crwdcntrl, etc.)
/// - chat_turn_completed token-count entries
/// - very short browser_navigated entries (< 100 chars)
///
/// Returns the number of memories deleted.
pub fn prune_noise_memories() -> Result<usize> {
    let db_path = crate::config::paths::Paths::brain_dir().join("memory.db");
    // Read-only here: the deletes go through the Brain (see `forget_memories`), so
    // this connection never writes and needs no FK enforcement of its own.
    let conn = open_cleanup_conn(&db_path)?;

    let keys = noise_memory_keys(&conn)?;
    // Release the reader before the Brain writes — SQLite serializes writers
    // and a second live handle only invites SQLITE_BUSY.
    drop(conn);

    if keys.is_empty() {
        info!(target: "permagent::cleanup", "No noise memories to prune");
        return Ok(0);
    }

    info!(
        target: "permagent::cleanup",
        count = keys.len(),
        "Pruning noise memories"
    );

    let report = forget_memories(
        &keys,
        "noise prune",
        std::time::Instant::now() + STARTUP_FORGET_BUDGET,
    );

    info!(
        target: "permagent::cleanup",
        deleted = report.forgotten.len(),
        remaining = report.remaining,
        elapsed_ms = report.elapsed.as_millis() as u64,
        "Noise prune complete"
    );

    Ok(report.forgotten.len())
}

/// How long a startup cleanup pass may spend deleting before it stops and
/// leaves the rest for the next run.
///
/// A budget, not a count, because the per-delete cost is not constant — see
/// [`forget_memories`].
const STARTUP_FORGET_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// What one bounded delete pass did.
pub struct ForgetPassReport {
    /// Keys that were actually removed.
    pub forgotten: Vec<String>,
    /// Of those, how many failed their post-delete verification probe.
    pub residual: usize,
    /// Keys whose storage operation failed.
    pub failed: usize,
    /// Keys the budget did not reach. They stay put for the next pass.
    pub remaining: usize,
    pub elapsed: std::time::Duration,
}

/// Hard-delete memories by key through the Brain, stopping at `deadline`.
///
/// **Why not a raw `DELETE FROM memories`.** Turning `PRAGMA foreign_keys = ON`
/// (#276) makes a raw delete cascade to the child tables of `memories` inside
/// `memory.db`. It cannot do more than that: a foreign key cannot cross a
/// database file, and recognition state lives in its own file
/// (`~/.permagent/brain/recognition.db`). Every raw delete therefore left the
/// memory's whole recognition footprint behind — on this machine's brain, 5
/// memories pruned by a Librarian pass had orphaned 154 recognition rows
/// (5 enrolments, 96 pairs, 5 grams, 5 minhash signatures, 43 minhash bands,
/// ~31 rows each), measured 2026-08-19. An orphaned enrolment is not inert
/// bookkeeping: recognition can return a verdict naming a memory id that no
/// longer resolves.
///
/// [`spectral::Brain::forget`] removes the row, its FTS shadow, fingerprints,
/// spectrogram, annotations, consolidation edges, co-retrieval pairs,
/// retrieval-event references AND the recognition sidecar, then probes recall
/// and recognition to verify.
///
/// **Why the deadline.** That verification is not free and its cost grows with
/// the corpus: on a synthetic corpus of near-identical activity memories
/// (`tests/forget_cost.rs`, unoptimized profile) one delete cost 130 ms at 250
/// memories and 2.1 s at 1,000 — 12x and 65x a raw delete, with the recognition
/// probe the dominant term. An unbounded pass over a large brain would run for
/// a very long time holding the write lock. So the pass is bounded by wall
/// clock and what it does not reach is simply left for the next run: these are
/// periodic sweeps of noise, and finishing late is a far better failure than
/// deleting fast and leaving the recognition index pointing at memories that no
/// longer exist.
///
/// Must be called from a blocking context (all callers are inside
/// `spawn_blocking`).
pub fn forget_memories(
    keys: &[String],
    pass: &str,
    deadline: std::time::Instant,
) -> ForgetPassReport {
    let started = std::time::Instant::now();
    let mut report = ForgetPassReport {
        forgotten: Vec::new(),
        residual: 0,
        failed: 0,
        remaining: keys.len(),
        elapsed: std::time::Duration::ZERO,
    };

    let safe_brain = match crate::agents::platform_extensions::get_global_brain() {
        Some(b) => b,
        None => {
            warn!(
                target: "permagent::cleanup",
                pass,
                "No global brain — deletes skipped rather than done unsafely"
            );
            return report;
        }
    };
    let brain = safe_brain.raw_blocking_handle();

    for (i, key) in keys.iter().enumerate() {
        if std::time::Instant::now() >= deadline {
            report.remaining = keys.len() - i;
            warn!(
                target: "permagent::cleanup",
                pass,
                forgotten = report.forgotten.len(),
                remaining = report.remaining,
                "Delete budget exhausted — the rest is left for the next pass"
            );
            report.elapsed = started.elapsed();
            return report;
        }
        match brain.forget(key) {
            Ok(r) => {
                if !r.store.existed {
                    continue;
                }
                if !r.fully_forgotten() {
                    report.residual += 1;
                }
                report.forgotten.push(key.clone());
            }
            Err(e) => {
                report.failed += 1;
                warn!(
                    target: "permagent::cleanup",
                    pass,
                    key = %key,
                    error = %e,
                    "Forget failed — memory left in place"
                );
            }
        }
    }

    report.remaining = 0;
    report.elapsed = started.elapsed();

    if report.residual > 0 {
        warn!(
            target: "permagent::cleanup",
            pass,
            residual = report.residual,
            "Some forgotten memories failed their verification probe"
        );
    }
    debug!(
        target: "permagent::cleanup",
        pass,
        forgotten = report.forgotten.len(),
        elapsed_ms = report.elapsed.as_millis() as u64,
        "Forget pass complete"
    );

    report
}

/// The recorded navigations to one site.
struct NavigationCluster {
    /// `extract_domain_from_content`: the host, with a port that is not the usual one.
    domain: String,
    /// The rows that were counted, and so the only ones the summary replaces.
    keys: Vec<String>,
    first_seen: String,
    last_seen: String,
}

/// Domains with 3+ recorded navigations, most visited first.
///
/// The keys come from the same read as the count. Looking the rows up again by
/// domain would not find the same set: `x.com` is also part of `netflix.com`,
/// `_` and `%` are wildcards in a LIKE pattern, and the recorder keeps writing.
fn navigation_clusters(conn: &rusqlite::Connection) -> Result<Vec<NavigationCluster>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT key, content, created_at \
         FROM memories \
         WHERE {RECORDED_NAVIGATION} \
         ORDER BY created_at"
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;

    let mut by_domain: BTreeMap<String, NavigationCluster> = BTreeMap::new();
    for (key, content, seen) in rows.filter_map(|r| r.ok()) {
        if !has_recorder_form(&key) {
            continue;
        }
        // A navigation without a web address belongs to no site and stays.
        let Some(domain) = extract_domain_from_content(&content) else {
            continue;
        };
        let cluster = by_domain
            .entry(domain.clone())
            .or_insert_with(|| NavigationCluster {
                domain,
                keys: Vec::new(),
                first_seen: seen.clone(),
                last_seen: String::new(),
            });
        cluster.keys.push(key);
        cluster.last_seen = seen;
    }

    let mut clusters: Vec<NavigationCluster> = by_domain
        .into_values()
        .filter(|c| c.keys.len() > 2)
        .collect();
    clusters.sort_by_key(|c| std::cmp::Reverse(c.keys.len()));
    Ok(clusters)
}

/// Find clusters of redundant browser_navigated memories and consolidate them.
///
/// A cluster is defined as 3+ memories with the same domain in browser_navigated
/// activity events. For each cluster, one summary memory is created and the
/// originals are deleted.
///
/// Returns the number of clusters consolidated.
pub fn consolidate_clusters_blocking() -> Result<usize> {
    let db_path = crate::config::paths::Paths::brain_dir().join("memory.db");
    // Read-only: the originals are deleted through the Brain (`forget_memories`).
    let conn = open_cleanup_conn(&db_path)?;

    let clusters = navigation_clusters(&conn)?;
    // Release the reader before the Brain writes, as in `prune_noise_memories`.
    drop(conn);

    if clusters.is_empty() {
        info!(target: "permagent::cleanup", "No browser navigation clusters to consolidate");
        return Ok(0);
    }

    info!(
        target: "permagent::cleanup",
        clusters = clusters.len(),
        "Consolidating browser navigation clusters"
    );

    // We need the Brain to create consolidated memories via remember_with.
    // Called from spawn_blocking context (state.rs startup cleanup).
    let safe_brain = match crate::agents::platform_extensions::get_global_brain() {
        Some(b) => b,
        None => {
            warn!(target: "permagent::cleanup", "No global brain — skipping cluster consolidation");
            return Ok(0);
        }
    };
    let brain = safe_brain.raw_blocking_handle();

    // One budget for the whole sweep, not one per cluster: what it does not
    // reach stays put and is consolidated on the next startup.
    let deadline = std::time::Instant::now() + STARTUP_FORGET_BUDGET;
    let mut consolidated = 0;

    for (i, cluster) in clusters.iter().enumerate() {
        // A summary without its deletions counts visits that are still there, and
        // the next start would write it again.
        if std::time::Instant::now() >= deadline {
            warn!(
                target: "permagent::cleanup",
                remaining = clusters.len() - i,
                "Delete budget exhausted — the other clusters are left for the next pass"
            );
            break;
        }

        let summary_content = format!(
            "{} — visited {} times between {} and {}. Regular usage pattern.",
            cluster.domain,
            cluster.keys.len(),
            cluster.first_seen,
            cluster.last_seen
        );

        let summary_key = format!("activity:consolidated:browser_navigated:{}", cluster.domain);

        // Create the consolidated memory
        let result = brain.remember_with(
            &summary_key,
            &summary_content,
            spectral::RememberOpts {
                source: Some("permagent.cleanup".to_string()),
                visibility: spectral::Visibility::Private,
                compaction_tier: Some(spectral::ingest::CompactionTier::Raw),
                // The browser-navigation rollup is one episode (R45): every
                // domain summary this sweep writes belongs to it. Deliberately
                // a constant and not a per-sweep id — these summaries are
                // keyed upserts (`activity:consolidated:browser_navigated:*`),
                // so a fresh id each startup would keep migrating the SAME
                // memory into a new episode, which is worse than no episode.
                episode_id: Some(BROWSER_ROLLUP_EPISODE_ID.to_string()),
                ..Default::default()
            },
        );

        match result {
            Ok(_) => {
                let originals_deleted =
                    forget_memories(&cluster.keys, "cluster consolidation", deadline)
                        .forgotten
                        .len();

                debug!(
                    target: "permagent::cleanup",
                    domain = %cluster.domain,
                    originals_deleted = originals_deleted,
                    "Consolidated cluster"
                );
                consolidated += 1;
            }
            Err(e) => {
                warn!(
                    target: "permagent::cleanup",
                    domain = %cluster.domain,
                    error = %e,
                    "Failed to create consolidated memory — skipping cluster"
                );
            }
        }
    }

    info!(
        target: "permagent::cleanup",
        consolidated = consolidated,
        "Cluster consolidation complete"
    );

    Ok(consolidated)
}

// ── Part A: one-shot FK orphan cleanup ───────────────────────────

const MIGRATION_FK_ORPHAN_CLEANUP: &str = "fk_orphan_cleanup_v1";

/// One-shot cleanup of orphaned FK children in the Brain DB.
///
/// Deletes `constellation_fingerprints` and `memory_spectrogram` rows whose
/// parent memory no longer exists. These orphans accumulated while Spectral's
/// FK constraints were defined but never enforced (`PRAGMA foreign_keys` was
/// off). Now that cleanup.rs enforces FKs, these stale rows block legitimate
/// `DELETE FROM memories` operations.
///
/// Backs up memory.db before any data change. Gated by `_pm_migrations_applied`.
pub fn cleanup_orphaned_fk_children() -> Result<FkOrphanCleanupStats> {
    let db_path = crate::config::paths::Paths::brain_dir().join("memory.db");
    if !db_path.exists() {
        debug!(target: "permagent::cleanup", "FK orphan cleanup: no memory.db, skipping");
        return Ok(FkOrphanCleanupStats::default());
    }

    let conn = open_cleanup_conn(&db_path)?;
    ensure_migrations_table(&conn)?;

    if is_migration_applied(&conn, MIGRATION_FK_ORPHAN_CLEANUP)? {
        debug!(target: "permagent::cleanup", "FK orphan cleanup: already applied, skipping");
        return Ok(FkOrphanCleanupStats::default());
    }

    // Back up memory.db before any destructive operation.
    let backup_name = format!(
        "memory.db.pre-fk-cleanup-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    );
    let backup_path = db_path.with_file_name(&backup_name);
    std::fs::copy(&db_path, &backup_path)?;

    // Verify the backup exists and is non-zero.
    let backup_meta = std::fs::metadata(&backup_path)?;
    anyhow::ensure!(
        backup_meta.len() > 0,
        "FK orphan cleanup: backup file is empty — aborting"
    );
    info!(
        target: "permagent::cleanup",
        backup = %backup_path.display(),
        size_bytes = backup_meta.len(),
        "Brain DB backed up before FK orphan cleanup"
    );

    // Count orphans before cleanup (for logging).
    let fp_anchor_orphans: usize = conn.query_row(
        "SELECT COUNT(*) FROM constellation_fingerprints \
         WHERE anchor_memory_id NOT IN (SELECT id FROM memories)",
        [],
        |r| r.get(0),
    )?;
    let fp_target_orphans: usize = conn.query_row(
        "SELECT COUNT(*) FROM constellation_fingerprints \
         WHERE target_memory_id NOT IN (SELECT id FROM memories)",
        [],
        |r| r.get(0),
    )?;
    let spec_orphans: usize = conn.query_row(
        "SELECT COUNT(*) FROM memory_spectrogram \
         WHERE memory_id NOT IN (SELECT id FROM memories)",
        [],
        |r| r.get(0),
    )?;

    if fp_anchor_orphans == 0 && fp_target_orphans == 0 && spec_orphans == 0 {
        info!(target: "permagent::cleanup", "FK orphan cleanup: no orphans found");
        mark_migration_applied(&conn, MIGRATION_FK_ORPHAN_CLEANUP)?;
        return Ok(FkOrphanCleanupStats::default());
    }

    info!(
        target: "permagent::cleanup",
        fp_anchor_orphans,
        fp_target_orphans,
        spec_orphans,
        "Cleaning up orphaned FK children"
    );

    // Delete orphaned constellation_fingerprints (anchor or target missing).
    let fp_deleted_anchor: usize = conn.execute(
        "DELETE FROM constellation_fingerprints \
         WHERE anchor_memory_id NOT IN (SELECT id FROM memories)",
        [],
    )?;
    let fp_deleted_target: usize = conn.execute(
        "DELETE FROM constellation_fingerprints \
         WHERE target_memory_id NOT IN (SELECT id FROM memories)",
        [],
    )?;

    // Delete orphaned memory_spectrogram rows.
    let spec_deleted: usize = conn.execute(
        "DELETE FROM memory_spectrogram \
         WHERE memory_id NOT IN (SELECT id FROM memories)",
        [],
    )?;

    mark_migration_applied(&conn, MIGRATION_FK_ORPHAN_CLEANUP)?;

    let stats = FkOrphanCleanupStats {
        fingerprints_deleted: fp_deleted_anchor + fp_deleted_target,
        spectrograms_deleted: spec_deleted,
        backup_path: backup_path.to_string_lossy().into_owned(),
    };

    info!(
        target: "permagent::cleanup",
        fingerprints_deleted = stats.fingerprints_deleted,
        spectrograms_deleted = stats.spectrograms_deleted,
        "FK orphan cleanup complete"
    );

    Ok(stats)
}

#[derive(Debug, Default)]
pub struct FkOrphanCleanupStats {
    pub fingerprints_deleted: usize,
    pub spectrograms_deleted: usize,
    pub backup_path: String,
}

const MIGRATION_DOMAIN_CLUSTER_CLEANUP: &str = "domain_cluster_cleanup_v1";

/// One-shot cleanup for buggy domain cluster consolidation.
///
/// A substring offset bug in `find_domain_clusters` caused all https URLs to be
/// grouped under "tps:" and all http URLs under "ttp:" instead of actual domains.
/// This un-consolidates the victims and deletes the catchall cluster memories.
///
/// Idempotent: tracked via `_pm_migrations_applied` table in the brain DB.
pub fn cleanup_buggy_domain_clusters() -> Result<(usize, usize)> {
    let db_path = crate::config::paths::Paths::brain_dir().join("memory.db");
    if !db_path.exists() {
        debug!(target: "permagent::cleanup", "domain-cluster cleanup: no memory.db, skipping");
        return Ok((0, 0));
    }

    let conn = open_cleanup_conn(&db_path)?;

    ensure_migrations_table(&conn)?;

    if is_migration_applied(&conn, MIGRATION_DOMAIN_CLUSTER_CLEANUP)? {
        debug!(target: "permagent::cleanup", "domain-cluster cleanup: already applied, skipping");
        return Ok((0, 0));
    }

    let (un_consolidated, catchall_keys) = run_domain_cluster_cleanup_sql(&conn)?;
    // The catchall summaries are deleted through the Brain, not on this
    // connection — see `forget_memories`. Do it before marking the migration
    // applied so a Brain-less run retries rather than silently skipping.
    let deleted = forget_memories(
        &catchall_keys,
        "domain-cluster cleanup",
        std::time::Instant::now() + STARTUP_FORGET_BUDGET,
    )
    .forgotten
    .len();
    if deleted < catchall_keys.len() {
        warn!(
            target: "permagent::cleanup",
            deleted,
            expected = catchall_keys.len(),
            "domain-cluster cleanup: not every catchall summary was forgotten — leaving the migration unmarked so it retries"
        );
        return Ok((un_consolidated, deleted));
    }
    mark_migration_applied(&conn, MIGRATION_DOMAIN_CLUSTER_CLEANUP)?;

    info!(
        target: "permagent::cleanup",
        un_consolidated,
        deleted,
        "domain-cluster cleanup: un-consolidated {} memories, deleted {} catchall clusters",
        un_consolidated,
        deleted
    );

    Ok((un_consolidated, deleted))
}

/// Un-consolidate the victims of the buggy catchall clusters and return the
/// KEYS of the catchall summaries to delete.
///
/// Deliberately does not delete them: a raw `DELETE FROM memories` cannot reach
/// the recognition sidecar in the other database file (see [`forget_memories`]),
/// and these summaries were enrolled there like any other memory. The caller
/// forgets the returned keys through the Brain.
///
/// Exposed for testing — the production entrypoint is `cleanup_buggy_domain_clusters`.
pub fn run_domain_cluster_cleanup_sql(conn: &rusqlite::Connection) -> Result<(usize, Vec<String>)> {
    let un_consolidated: usize = conn.execute(
        "UPDATE memories SET _pm_consolidated_into = NULL \
         WHERE _pm_consolidated_into IN ( \
           SELECT id FROM memories WHERE key LIKE 'consolidated:browser:tps:%' \
              OR key LIKE 'consolidated:browser:ttp:%' \
         )",
        [],
    )?;

    let catchall_keys = {
        let mut stmt = conn.prepare(
            "SELECT key FROM memories \
             WHERE key LIKE 'consolidated:browser:tps:%' \
                OR key LIKE 'consolidated:browser:ttp:%'",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    Ok((un_consolidated, catchall_keys))
}

// ── Permagent-side migration tracking ────────────────────────────
// Lightweight table in the Brain DB for one-shot Permagent migrations.
// Prefixed `_pm_` to signal it's Permagent-owned, not Spectral-owned.

fn ensure_migrations_table(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS _pm_migrations_applied ( \
           name TEXT PRIMARY KEY, \
           applied_at TEXT NOT NULL DEFAULT (datetime('now')) \
         );",
    )?;
    Ok(())
}

fn is_migration_applied(conn: &rusqlite::Connection, name: &str) -> Result<bool> {
    let count: usize = conn.query_row(
        "SELECT COUNT(*) FROM _pm_migrations_applied WHERE name = ?1",
        [name],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

fn mark_migration_applied(conn: &rusqlite::Connection, name: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO _pm_migrations_applied (name) VALUES (?1)",
        [name],
    )?;
    Ok(())
}

/// Check and mark a migration in the `_pm_migrations_applied` table.
/// Exposed for testing.
pub fn ensure_and_check_migration(conn: &rusqlite::Connection, name: &str) -> Result<bool> {
    ensure_migrations_table(conn)?;
    is_migration_applied(conn, name)
}

/// Mark a migration as applied. Exposed for testing.
pub fn mark_migration(conn: &rusqlite::Connection, name: &str) -> Result<()> {
    ensure_migrations_table(conn)?;
    mark_migration_applied(conn, name)
}

// Note: what prune_noise_memories and consolidate_clusters_blocking select is
// tested below on an in-memory database (`noise_memory_keys`,
// `navigation_clusters` take the connection). The two functions themselves need
// the process-wide Brain and have no unit test.

// ── Consolidation migration ─────────────────────────────────────

const MIGRATION_CONSOLIDATE_INTO: &str = "consolidate_into_migration_v1";

/// Stats returned by the consolidation migration.
#[derive(Debug)]
pub struct ConsolidateMigrationStats {
    pub rows_migrated: usize,
    pub distinct_targets: usize,
    pub orphans_skipped: usize,
    pub column_dropped: bool,
}

/// Migrate `_pm_consolidated_into` column data to Spectral's `consolidation_edges` table.
///
/// One-shot, idempotent (gated by `_pm_migrations_applied`).
/// Direct SQL INSERT (Option B) — no consolidate_into() calls, no score merging.
///
/// Steps:
/// 1. Check if already applied
/// 2. Resolve id→key via JOIN, INSERT OR IGNORE into consolidation_edges
/// 3. Cross-check: row count + API verification via list_consolidated()
/// 4. DROP COLUMN _pm_consolidated_into (gated on cross-check)
/// 5. Mark migration applied
///
/// Migrate _pm_consolidated_into column to Spectral's consolidation_edges.
/// Caller MUST be inside spawn_blocking — uses raw_blocking_handle() internally.
pub fn migrate_consolidated_into_to_spectral_blocking(
    brain: &crate::brain_handle::SafeBrain,
) -> Result<ConsolidateMigrationStats> {
    let brain = brain.raw_blocking_handle();
    let db_path = crate::config::paths::Paths::brain_dir().join("memory.db");
    if !db_path.exists() {
        debug!(target: "permagent::cleanup", "consolidate_into migration: no memory.db, skipping");
        return Ok(ConsolidateMigrationStats {
            rows_migrated: 0,
            distinct_targets: 0,
            orphans_skipped: 0,
            column_dropped: false,
        });
    }

    let conn = open_cleanup_conn(&db_path)?;
    ensure_migrations_table(&conn)?;

    if is_migration_applied(&conn, MIGRATION_CONSOLIDATE_INTO)? {
        debug!(target: "permagent::cleanup", "consolidate_into migration: already applied, skipping");
        return Ok(ConsolidateMigrationStats {
            rows_migrated: 0,
            distinct_targets: 0,
            orphans_skipped: 0,
            column_dropped: false,
        });
    }

    // Check if _pm_consolidated_into column exists
    let has_column: bool = conn
        .prepare("SELECT _pm_consolidated_into FROM memories LIMIT 0")
        .is_ok();

    if !has_column {
        // Column already gone (maybe a partial previous run) — just mark and return
        info!(target: "permagent::cleanup", "consolidate_into migration: column already absent, marking applied");
        mark_migration_applied(&conn, MIGRATION_CONSOLIDATE_INTO)?;
        return Ok(ConsolidateMigrationStats {
            rows_migrated: 0,
            distinct_targets: 0,
            orphans_skipped: 0,
            column_dropped: false,
        });
    }

    // Step 3a: Read mapping with id→key JOIN
    let mut stmt = conn.prepare(
        "SELECT src.key AS source_key, tgt.key AS target_key \
         FROM memories src \
         JOIN memories tgt ON tgt.id = src._pm_consolidated_into \
         WHERE src._pm_consolidated_into IS NOT NULL",
    )?;
    let mappings: Vec<(String, String)> = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    // Step 3b: Count orphans (dangling references)
    let orphans: usize = conn.query_row(
        "SELECT COUNT(*) FROM memories \
         WHERE _pm_consolidated_into IS NOT NULL \
           AND _pm_consolidated_into NOT IN (SELECT id FROM memories)",
        [],
        |r| r.get(0),
    )?;
    if orphans > 0 {
        warn!(
            target: "permagent::cleanup",
            orphans,
            "consolidate_into migration: {} orphan references skipped (target id not found)",
            orphans
        );
    }

    // Distinct targets
    let distinct_targets = {
        let mut targets = std::collections::HashSet::new();
        for (_, t) in &mappings {
            targets.insert(t.clone());
        }
        targets.len()
    };

    // Step 3c: INSERT OR IGNORE into consolidation_edges (single transaction)
    conn.execute_batch("BEGIN TRANSACTION;")?;

    // Ensure consolidation_edges table exists (Spectral's init_schema creates it,
    // but be defensive for the migration path)
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS consolidation_edges ( \
             source_key TEXT PRIMARY KEY, \
             target_key TEXT NOT NULL, \
             consolidated_at TEXT NOT NULL DEFAULT (datetime('now')), \
             UNIQUE(source_key, target_key) \
         ); \
         CREATE INDEX IF NOT EXISTS idx_consolidation_target \
             ON consolidation_edges(target_key);",
    )?;

    for (source_key, target_key) in &mappings {
        conn.execute(
            "INSERT OR IGNORE INTO consolidation_edges (source_key, target_key) VALUES (?1, ?2)",
            rusqlite::params![source_key, target_key],
        )?;
    }

    conn.execute_batch("COMMIT;")?;

    // Step 3d: Cross-check via direct SQL
    let edge_count: usize =
        conn.query_row("SELECT COUNT(*) FROM consolidation_edges", [], |r| r.get(0))?;

    // We expect edge_count >= mappings.len() (could be > if some edges were already
    // present from a partial previous run or from Spectral's own consolidation calls).
    // The critical check: every mapping we inserted should be present.
    let missing: usize = conn.query_row(
        "SELECT COUNT(*) FROM memories src \
         JOIN memories tgt ON tgt.id = src._pm_consolidated_into \
         WHERE src._pm_consolidated_into IS NOT NULL \
           AND NOT EXISTS ( \
               SELECT 1 FROM consolidation_edges ce \
               WHERE ce.source_key = src.key AND ce.target_key = tgt.key \
           )",
        [],
        |r| r.get(0),
    )?;

    if missing > 0 {
        warn!(
            target: "permagent::cleanup",
            missing,
            edge_count,
            expected = mappings.len(),
            "consolidate_into migration: cross-check FAILED — {} mappings missing from consolidation_edges. \
             Aborting column drop. Column left in place for triage.",
            missing
        );
        return Ok(ConsolidateMigrationStats {
            rows_migrated: mappings.len(),
            distinct_targets,
            orphans_skipped: orphans,
            column_dropped: false,
        });
    }

    // Cross-check via Spectral API: list_consolidated(None) should see the edges
    let api_edges = brain.list_consolidated(None);
    match api_edges {
        Ok(edges) => {
            if edges.len() < mappings.len() {
                warn!(
                    target: "permagent::cleanup",
                    api_count = edges.len(),
                    sql_count = mappings.len(),
                    "consolidate_into migration: API cross-check mismatch — \
                     list_consolidated() returned fewer edges than expected. \
                     Aborting column drop.",
                );
                return Ok(ConsolidateMigrationStats {
                    rows_migrated: mappings.len(),
                    distinct_targets,
                    orphans_skipped: orphans,
                    column_dropped: false,
                });
            }
            info!(
                target: "permagent::cleanup",
                api_count = edges.len(),
                "consolidate_into migration: API cross-check passed"
            );
        }
        Err(e) => {
            warn!(
                target: "permagent::cleanup",
                error = %e,
                "consolidate_into migration: API cross-check failed — \
                 list_consolidated() returned error. Aborting column drop.",
            );
            return Ok(ConsolidateMigrationStats {
                rows_migrated: mappings.len(),
                distinct_targets,
                orphans_skipped: orphans,
                column_dropped: false,
            });
        }
    }

    // Step 3e: Drop the column
    let column_dropped = match conn
        .execute_batch("ALTER TABLE memories DROP COLUMN _pm_consolidated_into;")
    {
        Ok(()) => {
            info!(target: "permagent::cleanup", "consolidate_into migration: _pm_consolidated_into column dropped");
            true
        }
        Err(e) => {
            warn!(
                target: "permagent::cleanup",
                error = %e,
                "consolidate_into migration: DROP COLUMN failed (vestigial column remains)"
            );
            false
        }
    };

    mark_migration_applied(&conn, MIGRATION_CONSOLIDATE_INTO)?;

    info!(
        target: "permagent::cleanup",
        rows_migrated = mappings.len(),
        distinct_targets,
        orphans_skipped = orphans,
        column_dropped,
        "consolidate_into migration complete"
    );

    Ok(ConsolidateMigrationStats {
        rows_migrated: mappings.len(),
        distinct_targets,
        orphans_skipped: orphans,
        column_dropped,
    })
}

/// Run the consolidation migration on an arbitrary connection (for testing).
/// Does not use Paths::brain_dir() — operates on the provided connection.
pub fn run_consolidate_into_migration_sql(
    conn: &rusqlite::Connection,
) -> Result<ConsolidateMigrationStats> {
    ensure_migrations_table(conn)?;

    if is_migration_applied(conn, MIGRATION_CONSOLIDATE_INTO)? {
        return Ok(ConsolidateMigrationStats {
            rows_migrated: 0,
            distinct_targets: 0,
            orphans_skipped: 0,
            column_dropped: false,
        });
    }

    // Check if column exists
    let has_column: bool = conn
        .prepare("SELECT _pm_consolidated_into FROM memories LIMIT 0")
        .is_ok();

    if !has_column {
        mark_migration_applied(conn, MIGRATION_CONSOLIDATE_INTO)?;
        return Ok(ConsolidateMigrationStats {
            rows_migrated: 0,
            distinct_targets: 0,
            orphans_skipped: 0,
            column_dropped: false,
        });
    }

    // Read mappings with id→key JOIN
    let mut stmt = conn.prepare(
        "SELECT src.key AS source_key, tgt.key AS target_key \
         FROM memories src \
         JOIN memories tgt ON tgt.id = src._pm_consolidated_into \
         WHERE src._pm_consolidated_into IS NOT NULL",
    )?;
    let mappings: Vec<(String, String)> = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .filter_map(|r| r.ok())
        .collect();
    drop(stmt);

    let orphans: usize = conn.query_row(
        "SELECT COUNT(*) FROM memories \
         WHERE _pm_consolidated_into IS NOT NULL \
           AND _pm_consolidated_into NOT IN (SELECT id FROM memories)",
        [],
        |r| r.get(0),
    )?;

    let distinct_targets = {
        let mut targets = std::collections::HashSet::new();
        for (_, t) in &mappings {
            targets.insert(t.clone());
        }
        targets.len()
    };

    // Ensure consolidation_edges table
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS consolidation_edges ( \
             source_key TEXT PRIMARY KEY, \
             target_key TEXT NOT NULL, \
             consolidated_at TEXT NOT NULL DEFAULT (datetime('now')), \
             UNIQUE(source_key, target_key) \
         ); \
         CREATE INDEX IF NOT EXISTS idx_consolidation_target \
             ON consolidation_edges(target_key);",
    )?;

    for (source_key, target_key) in &mappings {
        conn.execute(
            "INSERT OR IGNORE INTO consolidation_edges (source_key, target_key) VALUES (?1, ?2)",
            rusqlite::params![source_key, target_key],
        )?;
    }

    // Cross-check
    let missing: usize = conn.query_row(
        "SELECT COUNT(*) FROM memories src \
         JOIN memories tgt ON tgt.id = src._pm_consolidated_into \
         WHERE src._pm_consolidated_into IS NOT NULL \
           AND NOT EXISTS ( \
               SELECT 1 FROM consolidation_edges ce \
               WHERE ce.source_key = src.key AND ce.target_key = tgt.key \
           )",
        [],
        |r| r.get(0),
    )?;

    if missing > 0 {
        return Ok(ConsolidateMigrationStats {
            rows_migrated: mappings.len(),
            distinct_targets,
            orphans_skipped: orphans,
            column_dropped: false,
        });
    }

    // Drop column
    let column_dropped = conn
        .execute_batch("ALTER TABLE memories DROP COLUMN _pm_consolidated_into;")
        .is_ok();

    mark_migration_applied(conn, MIGRATION_CONSOLIDATE_INTO)?;

    Ok(ConsolidateMigrationStats {
        rows_migrated: mappings.len(),
        distinct_targets,
        orphans_skipped: orphans,
        column_dropped,
    })
}

#[cfg(test)]
mod tests {
    use super::super::ingestion::{brain_key, render_content};
    use super::*;
    use crate::events::activity::{ActivityEvent, ActivityEventType, SourceSurface};
    use serde_json::json;
    use std::collections::BTreeSet;

    /// Key, source and text of a memory.
    type Row = (String, Option<&'static str>, String);

    fn row(key: &str, source: Option<&'static str>, content: &str) -> Row {
        (key.to_string(), source, content.to_string())
    }

    /// A row as the activity recorder writes it.
    fn recorded(event_type: ActivityEventType, payload: serde_json::Value) -> Row {
        let mut event = ActivityEvent::new(event_type, SourceSurface::External, payload);
        // The key holds the first 8 characters of the id, and those of the
        // default (time-ordered) id are the same for a minute.
        event.event_id = uuid::Uuid::new_v4().to_string();
        (
            brain_key(&event),
            Some("permagent.activity"),
            render_content(&event),
        )
    }

    /// Long enough that a visit is not noise for being short.
    const LONG_TITLE: &str = "A page whose title is long enough that its row is \
        not noise for being short, about city gardens";

    fn navigation(title: &str, url: &str) -> Row {
        recorded(
            ActivityEventType::BrowserNavigated,
            json!({ "title": title, "url": url, "tab_id": "tab-1" }),
        )
    }

    fn visits<const N: usize>(urls: [&str; N]) -> Vec<Row> {
        urls.map(|url| navigation(LONG_TITLE, url)).to_vec()
    }

    /// Domain and rows of every cluster, in order. The rows must also outlive
    /// the noise prune, which runs first at a start.
    fn clusters_of(conn: &rusqlite::Connection) -> Vec<(String, BTreeSet<String>)> {
        assert!(noise_memory_keys(conn).unwrap().is_empty());
        navigation_clusters(conn)
            .unwrap()
            .into_iter()
            .map(|c| (c.domain, c.keys.into_iter().collect()))
            .collect()
    }

    /// The columns of the Brain's `memories` table that the startup passes
    /// read. Rows are one minute apart, in the order given.
    fn memories(rows: &[Row]) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (
                 key TEXT NOT NULL UNIQUE,
                 source TEXT DEFAULT NULL,
                 content TEXT NOT NULL,
                 created_at TEXT NOT NULL
             );",
        )
        .unwrap();
        for (minute, (key, source, content)) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO memories (key, source, content, created_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    key,
                    source,
                    content,
                    format!("2026-01-01T00:{minute:02}:00Z")
                ],
            )
            .unwrap();
        }
        conn
    }

    fn keys(rows: &[Row]) -> BTreeSet<String> {
        rows.iter().map(|row| row.0.clone()).collect()
    }

    /// The prune runs at every start and deletes for good, so it may take only
    /// the recorder's own noise, whatever words other memories contain.
    #[test]
    fn noise_is_only_the_recorders_own_rows() {
        let mut noise = visits([
            "about:blank",
            "ABOUT:BLANK#2",
            "https://ad.doubleclick.net/1",
            "https://sync.crwdcntrl.net/1",
            "https://www.google.com/recaptcha/1",
            "https://www.google.com/reCAPTCHA/2",
            "https://ep1.adtrafficquality.google/1",
            "https://ogs.google.com/1",
            "https://www.googleadservices.com/googleads/1",
        ]);
        assert!(noise.iter().all(|row| row.2.len() >= 100));
        noise.push(navigation("Short", "https://example.com/"));
        noise.push(recorded(
            ActivityEventType::ChatTurnCompleted,
            json!({ "duration_ms": 500, "input_tokens": 100, "output_tokens": 50 }),
        ));

        let kept = vec![
            row("chat-s1-1", Some("chat"), "How do I add recaptcha?"),
            row("chat-s1-2", Some("chat"), "Chat turn completed, it says."),
            row(
                "doc:project:acme:docs/ads.md",
                Some("permagent.reader"),
                "We pay googleads per click.",
            ),
            row(
                "reader:file:0a1b2c3d",
                Some("permagent.reader"),
                "The report names doubleclick.",
            ),
            row(
                "meeting:m1:record",
                Some("permagent.meeting"),
                "The shared tab showed about:blank.",
            ),
            row(
                "note:project:acme:n1",
                Some("permagent.note"),
                "Block ogs.google.com and crwdcntrl.",
            ),
            navigation(LONG_TITLE, "https://example.com/"),
            // Pages about the words: only the title has them.
            navigation(
                "reCAPTCHA or not? What doubleclick, googleads and about:blank do to a page",
                "https://blog.example/captcha",
            ),
            navigation(
                "How to open (https://ad.doubleclick.net/1) in tab 2, or (about:blank) in tab 3",
                "https://blog.example/tabs",
            ),
            // No address can be read from this one.
            row(
                "activity:1767000002:browser_navigated:0a1b2c3d",
                Some("permagent.activity"),
                &format!("Navigated to recaptcha. {LONG_TITLE}"),
            ),
            // The second part of a recorder key is a number.
            row(
                "activity:2026-review:browser_navigated:0a1b2c3d",
                Some("permagent.activity"),
                "Navigated to Test (https://www.google.com/recaptcha/1) in tab 1.",
            ),
            row(
                "activity:2026-review:chat_turn_completed:0a1b2c3d",
                Some("permagent.activity"),
                "Chat turn completed.",
            ),
            // The third part is the event type.
            row(
                "activity:1767000003:other:browser_navigated:0a1b2c3d",
                Some("permagent.activity"),
                "Navigated to my appointment.",
            ),
            // The recorder's rows about something else.
            recorded(
                ActivityEventType::TerminalCommandCompleted,
                json!({ "command": "rg recaptcha", "working_directory": "/src", "exit_code": 0 }),
            ),
            recorded(
                ActivityEventType::FileEdited,
                json!({ "path": "src/googleads.rs", "lines_changed": 3 }),
            ),
            recorded(
                ActivityEventType::ProjectSelected,
                json!({ "project_id": "browser_navigated", "project_name": "recaptcha" }),
            ),
            // Keys that another writer chose to look like the recorder's.
            row(
                "activity:1767000000:browser_navigated:0a1b2c3d",
                Some("rlm"),
                "Navigated to the recaptcha page (https://example.com/).",
            ),
            row(
                "activity:1767000000:chat_turn_completed:0a1b2c3d",
                None,
                "Chat turn completed.",
            ),
            row(
                "activity:errands",
                Some("import-daily"),
                "Navigated to the harbour.",
            ),
            // A recorder key that another writer reused: the source stays.
            row(
                "activity:1767000001:browser_navigated:0a1b2c3d",
                Some("permagent.activity"),
                "The recaptcha key expires in May.",
            ),
        ];

        let conn = memories(&[noise.clone(), kept].concat());
        let found: BTreeSet<String> = noise_memory_keys(&conn).unwrap().into_iter().collect();
        assert_eq!(found, keys(&noise));
    }

    /// A summary replaces the rows it counted. Any other row that goes with
    /// them is a visit, or a whole summary, that is lost without a trace.
    #[test]
    fn a_cluster_is_exactly_the_rows_that_were_counted() {
        let x = visits(["https://x.com/1", "https://x.com/2", "https://x.com/3"]);
        let netflix = visits([
            "https://netflix.com/1",
            "https://netflix.com/2",
            "https://netflix.com/3",
            "https://netflix.com/4",
        ]);
        let underscore = visits([
            "https://a_b.example/1",
            "https://a_b.example/2",
            "https://a_b.example/3",
        ]);
        let rest = vec![
            // Two visits are no cluster; as a LIKE pattern `a_b` finds them.
            navigation(LONG_TITLE, "https://axb.example/1"),
            navigation(LONG_TITLE, "https://axb.example/2"),
            navigation(LONG_TITLE, "https://blog.example/x.com"),
            row(
                "activity:consolidated:browser_navigated:netflix.com",
                Some("permagent.cleanup"),
                "netflix.com — visited 9 times between 2025-12-01 and 2025-12-31. \
                 Regular usage pattern.",
            ),
        ];

        let conn = memories(&[x.clone(), netflix.clone(), underscore.clone(), rest].concat());
        assert_eq!(
            clusters_of(&conn),
            [
                ("netflix.com".to_string(), keys(&netflix)),
                ("a_b.example".to_string(), keys(&underscore)),
                ("x.com".to_string(), keys(&x)),
            ]
        );
        // The netflix.com rows are the fourth to the seventh.
        let clusters = navigation_clusters(&conn).unwrap();
        assert_eq!(clusters[0].first_seen, "2026-01-01T00:03:00Z");
        assert_eq!(clusters[0].last_seen, "2026-01-01T00:06:00Z");
    }

    /// Three pages on three sites that name the same address in their titles are
    /// not three visits to it.
    #[test]
    fn an_address_in_a_title_groups_nothing() {
        for title in [
            "Guide https://docs.example/ and more",
            "Guide (https://docs.example/) in tab 1, and more",
        ] {
            let title = format!("{title}. {LONG_TITLE}");
            let conn = memories(&[
                navigation(&title, "https://one.example/"),
                navigation(&title, "https://two.example/"),
                navigation(&title, "https://three.example/"),
            ]);
            assert!(clusters_of(&conn).is_empty(), "{title}");
        }
    }

    #[test]
    fn visits_are_grouped_by_host_and_port() {
        let no_path = visits([
            "https://bare.example",
            "https://bare.example?q=1",
            "http://BARE.example#top",
        ]);
        let user = visits([
            "https://ada:secret@login.example/1",
            "https://ada@login.example/2",
            "https://login.example:443/3",
        ]);
        let port = visits([
            "http://localhost:3000/1",
            "http://localhost:3000/2",
            "http://localhost:3000/3",
        ]);
        let rest = visits([
            "http://localhost:8080/1",
            "http://localhost:8080/2",
            // Not the web: these belong to no site.
            "chrome://settings/1",
            "chrome://settings/2",
            "chrome://settings/3",
        ]);

        let conn = memories(&[no_path.clone(), user.clone(), port.clone(), rest].concat());
        assert_eq!(
            clusters_of(&conn),
            [
                ("bare.example".to_string(), keys(&no_path)),
                ("localhost:3000".to_string(), keys(&port)),
                ("login.example".to_string(), keys(&user)),
            ]
        );
    }

    /// #122 regression: a cleanup connection must wait out the write lock held
    /// by another connection (the Brain at startup) instead of failing
    /// instantly with SQLITE_BUSY. `open_cleanup_conn` sets `busy_timeout`,
    /// so a write that begins while a competing write lock is held briefly
    /// must still succeed once that lock releases.
    #[test]
    fn busy_timeout_lets_writer_wait_out_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("memory.db");

        // Initialize the DB in WAL mode (mirrors Spectral's store) and a table.
        let setup = rusqlite::Connection::open(&db_path).unwrap();
        setup
            .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t (id INTEGER);")
            .unwrap();
        drop(setup);

        // Connection A holds an EXCLUSIVE write lock for a short window.
        let holder = rusqlite::Connection::open(&db_path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE;").unwrap();

        // Release the lock after ~300ms from a background thread.
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            holder.execute_batch("COMMIT;").unwrap();
        });

        // Connection B (via the cleanup opener) must wait, not fail instantly.
        let conn = open_cleanup_conn(&db_path).unwrap();
        let start = std::time::Instant::now();
        let res = conn.execute("INSERT INTO t (id) VALUES (1)", []);
        let waited = start.elapsed();

        handle.join().unwrap();

        assert!(
            res.is_ok(),
            "write should succeed after the competing lock releases, got: {res:?}"
        );
        // It must have actually waited for the lock (proves busy_timeout engaged),
        // and far less than the full 30s timeout (proves it didn't just spin).
        assert!(
            waited >= std::time::Duration::from_millis(150),
            "expected the writer to block on the lock, waited only {waited:?}"
        );
    }

    /// #230 root cause: a bare `DELETE FROM memories` on a connection with
    /// `PRAGMA foreign_keys = ON` fails with "FOREIGN KEY constraint failed"
    /// when a child row references the victim through a **legacy NO ACTION** FK
    /// (RESTRICT semantics). This is exactly the consolidation-time abort the
    /// issue reported.
    #[test]
    fn no_action_fk_makes_delete_fail_under_enforcement() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (id TEXT PRIMARY KEY, content TEXT);
             CREATE TABLE constellation_fingerprints (
                 id TEXT PRIMARY KEY,
                 anchor_memory_id TEXT NOT NULL,
                 FOREIGN KEY (anchor_memory_id) REFERENCES memories(id)
             );
             INSERT INTO memories (id, content) VALUES ('m1', 'x');
             INSERT INTO constellation_fingerprints (id, anchor_memory_id) VALUES ('fp1', 'm1');",
        )
        .unwrap();

        let res = conn.execute("DELETE FROM memories WHERE id = 'm1'", []);
        assert!(
            res.is_err(),
            "NO ACTION FK + enforcement must reject the delete (reproduces #230)"
        );
    }

    /// #230 fix (via the pinned Spectral CASCADE schema / migration): the same
    /// delete succeeds and cascades to the child when the FK is
    /// `ON DELETE CASCADE`. No explicit child cleanup, no FK violation.
    #[test]
    fn cascade_fk_makes_delete_succeed_and_clean_children() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (id TEXT PRIMARY KEY, content TEXT);
             CREATE TABLE constellation_fingerprints (
                 id TEXT PRIMARY KEY,
                 anchor_memory_id TEXT NOT NULL,
                 FOREIGN KEY (anchor_memory_id) REFERENCES memories(id) ON DELETE CASCADE
             );
             INSERT INTO memories (id, content) VALUES ('m1', 'x');
             INSERT INTO constellation_fingerprints (id, anchor_memory_id) VALUES ('fp1', 'm1');",
        )
        .unwrap();

        conn.execute("DELETE FROM memories WHERE id = 'm1'", [])
            .expect("CASCADE FK allows the delete (fixes #230)");

        let children: usize = conn
            .query_row("SELECT COUNT(*) FROM constellation_fingerprints", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(children, 0, "child row cascaded — no orphan, no FK failure");
    }

    /// Control: a plain connection with no busy_timeout fails immediately under
    /// the same contention — demonstrating the bug `open_cleanup_conn` fixes.
    #[test]
    fn plain_conn_fails_fast_under_contention() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("memory.db");

        let setup = rusqlite::Connection::open(&db_path).unwrap();
        setup
            .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t (id INTEGER);")
            .unwrap();
        drop(setup);

        let holder = rusqlite::Connection::open(&db_path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE;").unwrap();

        // No busy_timeout: write while the lock is held must error immediately.
        let plain = rusqlite::Connection::open(&db_path).unwrap();
        let res = plain.execute("INSERT INTO t (id) VALUES (1)", []);
        assert!(
            res.is_err(),
            "expected SQLITE_BUSY without busy_timeout, but write succeeded"
        );

        holder.execute_batch("COMMIT;").unwrap();
    }
}
