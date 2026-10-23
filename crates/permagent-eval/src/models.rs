//! `permagent-eval models` — print the models each configured provider's API
//! reported on its last successful refresh, so a run script can pick current
//! model names instead of hardcoding them.
//!
//! The rows are read straight from the daemon's inventory tables
//! (`provider_inventory_entries` / `provider_inventory_models`, written by
//! `crates/goose/src/providers/inventory`). This crate cannot depend on
//! `permagent` (a cyclic package dependency), so it reads the schema directly,
//! read-only, and takes the newest entry per provider exactly as the harness
//! side does. The price lookup (`providers::canonical`) also lives in that
//! crate, so `priced` is not available here: use `GET /config/providers`
//! (`discovered_models[].priced`) when that is needed. No tier validation
//! happens anywhere: `Tier::custom` accepts whatever this prints.

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// One stored model of a provider's latest successful refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveredRow {
    pub provider: String,
    pub model: String,
    pub context_limit: Option<i64>,
    pub recommended: bool,
    /// When the provider's entry was first stored.
    pub first_seen: Option<String>,
    /// When the entry was last refreshed successfully (RFC 3339).
    pub last_seen: String,
}

/// The default ledger/inventory database: `<root>/spectral/permagent.db`, where
/// `<root>` is `PERMAGENT_PATH_ROOT` or `~/.permagent` (the harness's own rule).
pub fn default_db_path() -> Option<PathBuf> {
    let root = match std::env::var("PERMAGENT_PATH_ROOT") {
        Ok(root) if !root.is_empty() => PathBuf::from(root),
        _ => dirs::home_dir()?.join(".permagent"),
    };
    Some(root.join("spectral").join("permagent.db"))
}

/// Open `path` read-only and read every provider's latest discovery.
pub fn read_discovered_from_path(path: &Path) -> Result<Vec<DiscoveredRow>> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", path.display()))?;
    read_discovered(&conn)
}

/// Every provider's latest successful discovery, sorted by provider then the
/// provider's own order. A missing table reads as nothing discovered.
pub fn read_discovered(conn: &Connection) -> Result<Vec<DiscoveredRow>> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT e.provider_id, e.inventory_key, e.last_updated_at, \
                CAST(e.created_at AS TEXT), m.model_id, m.context_limit, m.recommended \
         FROM provider_inventory_entries e \
         JOIN provider_inventory_models m ON m.inventory_key = e.inventory_key \
         WHERE e.last_updated_at IS NOT NULL \
         ORDER BY e.provider_id, e.last_updated_at DESC, e.inventory_key, m.ordinal",
    ) else {
        return Ok(Vec::new());
    };
    let mapped = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<i64>>(5)?,
            row.get::<_, Option<bool>>(6)?,
        ))
    })?;

    let mut out = Vec::new();
    // The (provider, inventory_key) whose rows we keep: the first one seen per
    // provider, which the ORDER BY makes the newest.
    let mut keep: Option<(String, String)> = None;
    for row in mapped {
        let (provider, key, updated, created, model, context_limit, recommended) = row?;
        match &keep {
            Some((p, k)) if *p == provider => {
                if *k != key {
                    continue;
                }
            }
            _ => keep = Some((provider.clone(), key.clone())),
        }
        out.push(DiscoveredRow {
            provider,
            model,
            context_limit,
            recommended: recommended.unwrap_or(false),
            first_seen: created,
            last_seen: updated,
        });
    }
    Ok(out)
}

/// Render rows as a compact text table.
pub fn render_text(rows: &[DiscoveredRow]) -> String {
    if rows.is_empty() {
        return "no discovered models stored (run a model refresh first)\n".to_string();
    }
    let mut out = String::new();
    for row in rows {
        out.push_str(&format!(
            "{}/{}  context={}  recommended={}  last_seen={}\n",
            row.provider,
            row.model,
            row.context_limit
                .map(|c| c.to_string())
                .unwrap_or_else(|| "?".to_string()),
            row.recommended,
            row.last_seen,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn_with_tables() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE provider_inventory_entries (
                inventory_key TEXT PRIMARY KEY, provider_id TEXT NOT NULL,
                provider_family TEXT NOT NULL, last_updated_at TEXT,
                last_refresh_attempt_at TEXT, last_refresh_error TEXT,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP);
             CREATE TABLE provider_inventory_models (
                inventory_key TEXT NOT NULL, ordinal INTEGER NOT NULL,
                model_id TEXT NOT NULL, name TEXT NOT NULL, family TEXT,
                context_limit INTEGER, reasoning BOOLEAN, recommended BOOLEAN,
                PRIMARY KEY (inventory_key, ordinal));",
        )
        .unwrap();
        conn
    }

    fn entry(conn: &Connection, key: &str, provider: &str, updated: &str) {
        conn.execute(
            "INSERT INTO provider_inventory_entries \
             (inventory_key, provider_id, provider_family, last_updated_at) VALUES (?1, ?2, ?2, ?3)",
            (key, provider, updated),
        )
        .unwrap();
    }

    fn model(conn: &Connection, key: &str, ordinal: i64, id: &str) {
        conn.execute(
            "INSERT INTO provider_inventory_models \
             (inventory_key, ordinal, model_id, name, recommended) VALUES (?1, ?2, ?3, ?3, 1)",
            (key, ordinal, id),
        )
        .unwrap();
    }

    #[test]
    fn missing_tables_read_as_empty() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(read_discovered(&conn).unwrap().is_empty());
        assert!(render_text(&[]).contains("no discovered models"));
    }

    #[test]
    fn takes_only_the_newest_entry_per_provider() {
        let conn = conn_with_tables();
        entry(&conn, "old", "alpha", "2026-01-01T00:00:00+00:00");
        model(&conn, "old", 0, "stale");
        entry(&conn, "new", "alpha", "2026-02-01T00:00:00+00:00");
        model(&conn, "new", 0, "fresh-a");
        model(&conn, "new", 1, "fresh-b");
        entry(&conn, "b", "beta", "2026-01-15T00:00:00+00:00");
        model(&conn, "b", 0, "beta-one");

        let rows = read_discovered(&conn).unwrap();
        let ids: Vec<String> = rows
            .iter()
            .map(|r| format!("{}/{}", r.provider, r.model))
            .collect();
        assert_eq!(ids, vec!["alpha/fresh-a", "alpha/fresh-b", "beta/beta-one"]);
        assert!(rows.iter().all(|r| r.recommended));
        assert!(render_text(&rows).contains("alpha/fresh-a"));
    }
}
