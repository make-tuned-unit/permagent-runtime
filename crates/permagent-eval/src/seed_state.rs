//! Lane K8: fixture DB-state seeding.
//!
//! Some `category: "selection"` fixtures describe pre-existing coordinator
//! state in prose ("a paused roadmap with 2 goals exists", "a Ready goal
//! card already exists") that no tool the coordinator can call ever
//! actually surfaces — the driver used to seed every run's SQLite store with
//! nothing but the bare `personal` project (see `runner::run_task`), and a
//! workspace file like `roadmap-state.json` is inert (no tool reads it,
//! `HARNESS_LOOP_LOG.md` Lane R20d / A20 Q2-Q3). Both
//! `select-existing-roadmap-resumes-not-redecomposes` and
//! `select-checks-worker-before-dispatch` were therefore unsatisfiable: the
//! model could only escalate (correct given what it could see) or
//! re-decompose.
//!
//! A task may ship `seed/<id>` (via [`crate::task::Task::seed_state_path`])
//! pointing at `seed/harness_state.json`, describing a project (and
//! optionally a paused roadmap + goal cards) to insert into the run's own
//! isolated store — the same `PERMAGENT_PATH_ROOT/spectral/permagent.db`
//! [`crate::cost::LedgerCostReader`] already reads after the run.
//!
//! ## Why direct SQL, not a Rust call into the harness
//!
//! `permagent-eval` cannot depend on `crates/goose` (package `permagent`):
//! `goose` already depends on `permagent-eval` (`program_bridge.rs` /
//! `decisions_effects.rs` / `decision_inbox/policy.rs`), so the reverse edge
//! is a cyclic package dependency Cargo refuses to build (see this crate's
//! `Cargo.toml`). There is also no `permagent seed-state <file>` (or
//! equivalent) subcommand on the harness CLI to shell out to.
//!
//! ## Why a warm-up boot, not a hand-duplicated schema
//!
//! `init_spectral_db` (`crates/goose/src/session/spectral_schema.rs`)
//! creates ~30 tables in one ~780-line function, stamping
//! `schema_version = SPECTRAL_SCHEMA_VERSION` (currently 14 — the pinned
//! FRESH-INIT baseline, not "latest": `SessionStorage::pool`
//! (`crates/goose/src/session/session_manager.rs`) runs a long, frequently
//! extended `if version < N` migration ladder past it on every subsequent
//! boot). Hand-copying that DDL here would both duplicate ~780 lines this
//! crate cannot compile-check against the source of truth AND go stale the
//! next time a migration lands — exactly the "drift" this module exists to
//! avoid.
//!
//! Instead, [`apply`] shells out to the real `permagent` binary ONCE
//! (`permagent session list`, a purely local read with no provider/model
//! calls — the same "shell out to the real binary for one side effect"
//! seam `runner::SubprocessRecipeSource` already uses for
//! `--render-recipe`) against this run's own `PERMAGENT_PATH_ROOT`. Since
//! the store does not exist yet, this is a genuinely fresh boot:
//! `SessionStorage::pool`'s `is_schema_initialized` is false, so it takes
//! the `init_spectral_db` branch ONLY (the migration ladder only runs on a
//! database that is ALREADY initialized) — the store is left at exactly the
//! `SPECTRAL_SCHEMA_VERSION` baseline. [`seed_into_connection`] then inserts
//! rows into that known, pinned, documented baseline shape via `rusqlite`
//! (already a dependency, matching `cost::LedgerCostReader`'s read side).
//!
//! The harness's OWN graded invocation that follows (a separate process,
//! its own fresh `SessionStorage`/`OnceCell`) then boots against this
//! ALREADY-initialized store for real and runs the WHOLE migration ladder
//! itself, for real, using the harness's own real code — no migration is
//! ever re-implemented here. Every migration's own doc comments describe
//! itself as idempotent / additive / "card-data-safe", so running the real
//! ladder over these seed rows is exactly as safe as running it over any
//! other real fresh install that happened to get a project and some goal
//! cards before its second boot.
//!
//! [`seed_into_connection`] asserts the warmed store's shape before writing
//! anything (`assert_schema`): both the `schema_version` row AND, more
//! specifically, that every column this module's INSERTs touch is actually
//! present (`PRAGMA table_info`) — so a future schema change that resizes
//! or renames `projects`/`project_tags`/`board_columns`/`cards` fails this
//! seed step loudly (a clear `bail!` naming the missing column) instead of
//! silently inserting rows the coordinator's own queries can never find.

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};
use serde::Deserialize;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

/// The `SPECTRAL_SCHEMA_VERSION` fresh-init baseline
/// (`crates/goose/src/session/spectral_schema.rs`) this module's INSERTs are
/// written against. A fresh [`apply`] boot always stamps exactly this value
/// (see module docs) — a mismatch means either this constant or the
/// harness's own `SPECTRAL_SCHEMA_VERSION` has moved without the other, and
/// [`assert_schema`] refuses to seed rather than guess which shape is live.
pub const EXPECTED_FRESH_INIT_SCHEMA_VERSION: i32 = 14;

/// Lane K12: the literal token a fixture's `seed/harness_state.json` uses in
/// `project.root_path` to mean "this run's own isolated workspace
/// directory" instead of a path baked in at fixture-authoring time.
/// [`apply`] substitutes it (and an omitted `root_path`, the same
/// resolution) with the run's actual, canonicalized `workdir` right before
/// inserting -- see [`resolve_seed_root_path`].
///
/// Guards against the failure mode named in the Lane K12 brief
/// (`HARNESS_LOOP_LOG.md`): the harness's cwd-based project resolution
/// (`resolve_decompose_project` / `resolve_resume_project`,
/// `crates/goose/src/agents/platform_extensions/orchestrator.rs`, and
/// `goal_cards_for_project_matching_cwd`, `crates/goose/src/cards.rs`) all
/// filter on the single `projects.root_path` column
/// (`crates/goose/src/projects.rs:16`) against the session's own cwd. Every
/// run gets a FRESH, uniquely-named isolated workspace directory
/// (`runner::run_task`'s `run_dir.join("workspace")`), so a `root_path`
/// value fixed at fixture-authoring time can only coincidentally equal a
/// given run's actual directory. (Lane K12 forensic note: re-reading the
/// specific M28 `select-checks-worker-before-dispatch` transcript's own DB,
/// the seeded `widget-cli` project's `root_path` already equaled that run's
/// workspace exactly, byte for byte -- the driver already forced `root_path`
/// from `workdir`, ignoring the seed JSON, which then had no path field at
/// all. That escalation's actual cause looks like a missing card-discovery
/// tool, not a path mismatch; see the Lane K12 log entry's risk section.
/// This placeholder mechanism is still the correct hardening for the
/// failure mode the brief named -- it makes the run's-workspace-wins
/// contract explicit and fixture-authorable instead of an unwritten
/// invariant of `runner.rs`, and fails loudly if a future fixture author
/// hand-types a literal path instead.)
pub const WORKSPACE_PLACEHOLDER: &str = "${WORKSPACE}";

/// The goal lifecycle column layout `cards::GOAL_COLUMNS`
/// (`crates/goose/src/cards.rs`) seeds for any project using goal cards —
/// mirrored here (state bindings + display names + positions only) because
/// the harness's own lazy seeding (`cards::seed_goal_columns`, called from
/// application code this crate cannot depend on — see module docs) is not
/// reachable from this crate. [`assert_schema`] checks the live
/// `board_columns` shape before this is used, so a rename upstream is
/// caught rather than silently producing columns the real
/// `cards::get_goal_column` lookup can never find.
const GOAL_COLUMNS: &[(&str, &str, i32)] = &[
    ("triage", "Triage", 100),
    ("ready", "Ready", 101),
    ("in_progress", "In Progress", 102),
    ("review", "Review", 103),
    ("complete", "Complete", 104),
    ("cancelled", "Cancelled", 105),
    ("failed", "Failed", 106),
];

/// One fixture's `seed/harness_state.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct HarnessStateSeed {
    /// The [`EXPECTED_FRESH_INIT_SCHEMA_VERSION`] this seed's column layout
    /// was written against. Compared for exact equality by
    /// [`assert_schema`] — a fresh-init boot always stamps exactly one
    /// value, so "close enough" would mask real drift.
    pub schema_version_expected: i32,
    pub project: SeedProject,
    /// Tags the project with `roadmap_paused` (the tag
    /// `crate::projects::add_tag`/`remove_tag` and `resolve_resume_project`
    /// actually read — see `HARNESS_LOOP_LOG.md` Lane R20d) when true.
    #[serde(default)]
    pub roadmap_paused: bool,
    /// Goal cards to create, each in the named lifecycle column.
    #[serde(default)]
    pub goals: Vec<SeedGoal>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SeedProject {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The value to seed into `projects.root_path` -- the ONLY column the
    /// harness's cwd-based project resolution reads (see
    /// [`WORKSPACE_PLACEHOLDER`]'s doc for the exact functions/file:line).
    /// Must be [`WORKSPACE_PLACEHOLDER`] (`"${WORKSPACE}"`) or omitted --
    /// both resolve, via [`resolve_seed_root_path`], to THIS run's own
    /// isolated workspace directory, canonicalized the same way the
    /// harness canonicalizes its session cwd before comparing. A literal
    /// path is refused loudly unless it is absolute and already exists as
    /// a directory (mirroring the same guard `projects::resolve_root_path`
    /// applies to a real user-supplied `root_path`) -- see
    /// [`resolve_seed_root_path`].
    #[serde(default)]
    pub root_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SeedGoal {
    pub title: String,
    /// One of `GOAL_COLUMNS`' state bindings: `triage`, `ready`,
    /// `in_progress`, `review`, `complete`, `cancelled`, `failed`.
    pub state: String,
    #[serde(default)]
    pub description: String,
}

/// Parse a fixture's `seed/harness_state.json`.
pub fn load(path: &Path) -> Result<HarnessStateSeed> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading seed state {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing seed state {}", path.display()))
}

/// Warm this run's store to the harness's own fresh-init baseline, then
/// insert `seed`'s rows into it. See module docs for the full design.
///
/// `permagent_bin` is `RunConfig::permagent_bin` (the SAME binary the
/// graded invocation uses); `data_root` is the run's own
/// `PERMAGENT_PATH_ROOT` (`run_dir/data` in `runner::run_task` — the store
/// lives at `data_root/spectral/permagent.db`, matching
/// `cost::LedgerCostReader::db_path`); `workdir` is the run's seeded
/// workspace directory (`run_dir/workspace`) — `seed.project.root_path` is
/// resolved against it via [`resolve_seed_root_path`] (the placeholder, or
/// an omitted field, both mean "this run's own workspace"; see
/// [`WORKSPACE_PLACEHOLDER`]), so `resolve_resume_project`'s /
/// `resolve_decompose_project`'s cwd match finds it exactly as it would a
/// real user project. Logs the resolved `seeded_workspace_path` (stderr,
/// the same convention `run_round` already uses for a provider-unavailable
/// note) so a run's own log carries the seeded project's path without
/// needing to open its store.
pub fn apply(
    seed: &HarnessStateSeed,
    permagent_bin: &str,
    data_root: &Path,
    workdir: &Path,
) -> Result<()> {
    warm_schema(permagent_bin, data_root)?;

    let db_path = data_root.join("spectral").join("permagent.db");
    let conn = Connection::open(&db_path)
        .with_context(|| format!("opening {} to seed harness state", db_path.display()))?;

    let canonical_workdir = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let root_path = resolve_seed_root_path(seed.project.root_path.as_deref(), &canonical_workdir)
        .with_context(|| {
        format!(
            "resolving root_path for seed project '{}'",
            seed.project.slug
        )
    })?;

    eprintln!(
        "seed_state: applying seed for project '{}' (slug '{}') seeded_workspace_path={}",
        seed.project.name, seed.project.slug, root_path
    );

    seed_into_connection(&conn, seed, &root_path)
}

/// Resolve a seed's `project.root_path` field (see [`SeedProject::root_path`]
/// / [`WORKSPACE_PLACEHOLDER`]) to the value actually written into the
/// `projects.root_path` column.
///
/// - `None` or the literal [`WORKSPACE_PLACEHOLDER`] both resolve to
///   `canonical_workdir` -- this run's own isolated workspace directory --
///   so the seeded project always resolves to THIS run, never to a value
///   baked into the fixture at authoring time. `None` (an omitted field) is
///   accepted, not just the placeholder, so a fixture with no local-path
///   concept at all need not spell out a placeholder it will never read.
/// - Anything else is treated as a literal path a fixture author typed by
///   hand and is refused loudly (never silently inserted) unless it is
///   BOTH absolute AND already exists as a directory on this machine right
///   now -- the same existence guard the real
///   `projects::resolve_root_path` applies to a user-supplied `root_path`.
///   A relative or nonexistent literal can only coincidentally match a
///   future run's own isolated workspace directory, which is exactly the
///   failure mode this function exists to catch before a single row is
///   written (see [`WORKSPACE_PLACEHOLDER`]'s doc).
fn resolve_seed_root_path(seed_value: Option<&str>, canonical_workdir: &Path) -> Result<String> {
    match seed_value {
        None => Ok(canonical_workdir.to_string_lossy().into_owned()),
        Some(v) if v == WORKSPACE_PLACEHOLDER => {
            Ok(canonical_workdir.to_string_lossy().into_owned())
        }
        Some(literal) => {
            let path = Path::new(literal);
            if !path.is_absolute() {
                bail!(
                    "seed project root_path '{literal}' is neither the placeholder \
                     '{WORKSPACE_PLACEHOLDER}' nor an absolute path -- use the placeholder so \
                     this seed resolves to each run's own isolated workspace directory instead \
                     of a path fixed at fixture-authoring time",
                );
            }
            if !path.is_dir() {
                bail!(
                    "seed project root_path '{literal}' does not exist as a directory on this \
                     machine -- a literal path baked into a fixture's harness_state.json will \
                     only coincidentally equal a future run's own isolated workspace directory; \
                     use the placeholder '{WORKSPACE_PLACEHOLDER}' instead so `seed_state::apply` \
                     substitutes each run's real workspace path",
                );
            }
            Ok(literal.to_string())
        }
    }
}

/// Dynamic library search path variables preserved for isolated child commands.
pub(crate) const LOADER_PATH_ENV_VARS: &[&str] = &[
    "LD_LIBRARY_PATH",
    "DYLD_LIBRARY_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
];

/// Collect whichever dynamic-loader search paths are set in this process's
/// environment.
pub(crate) fn current_loader_paths() -> Vec<(&'static str, OsString)> {
    LOADER_PATH_ENV_VARS
        .iter()
        .copied()
        .filter_map(|name| Some((name, std::env::var_os(name)?)))
        .collect()
}

/// Boot the real `permagent` binary once against `data_root` with a
/// provider/model-free local subcommand, purely to materialize the fresh
/// `SPECTRAL_SCHEMA_VERSION` baseline (see module docs). NOT itself unit
/// tested (it shells out to a real binary this crate cannot fake) — see
/// [`seed_into_connection`] and [`isolated_permagent_command`] for the parts
/// that are.
fn warm_schema(permagent_bin: &str, data_root: &Path) -> Result<()> {
    crate::runner::safe_eprintln(&format!(
        "seed_state: running `{permagent_bin} session list` to warm the schema"
    ));
    let path = std::env::var_os("PATH");
    let output = isolated_permagent_command(
        permagent_bin,
        data_root,
        path.as_deref(),
        false,
        current_loader_paths(),
    )
    .args(["session", "list"])
    .output()
    .with_context(|| format!("running `{permagent_bin} session list` to warm the schema"))?;
    if !output.status.success() {
        bail!(
            "`{permagent_bin} session list` (schema warm-up for fixture state seeding) failed \
             (exit {:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr),
        );
    }
    Ok(())
}

/// `program` in a cleared environment that holds only what an isolated
/// `permagent` subprocess needs, so no other setting from the operator's shell
/// (telemetry export such as `OTEL_*`/`LANGFUSE_*`, config overrides,
/// credentials) reaches it.
///
/// - `PERMAGENT_PATH_ROOT`: the run's isolated store
///   (`crates/goose/src/config/paths.rs`).
/// - `PERMAGENT_DISABLE_KEYRING`: keeps it off the OS keychain
///   (`crates/goose/src/config/base.rs`).
/// - `OTEL_SDK_DISABLED`: the CLI starts telemetry before it reads its
///   command, and clearing the environment also clears an operator's opt-out,
///   so an endpoint from a config file could otherwise be used
///   (`crates/goose/src/otel/otlp.rs`).
/// - `HOME`: the same isolated root. Leaving it out would not hide the real
///   home, because a home lookup then falls back to the user database.
/// - `loader_paths`: the library search paths the operator has set, because a
///   build that needs them could not start without them.
/// - `PATH`: passed whenever `always_pass_path` is true (e.g. Tier 0, whose
///   scenarios run shell commands) or for a bare program name, such as the
///   `--permagent-bin` default. The name is looked up on the `PATH` set here,
///   not on this process's own.
pub(crate) fn isolated_permagent_command(
    program: &str,
    data_root: &Path,
    path: Option<&OsStr>,
    always_pass_path: bool,
    loader_paths: Vec<(&str, OsString)>,
) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PERMAGENT_PATH_ROOT", data_root)
        .env("PERMAGENT_DISABLE_KEYRING", "1")
        .env("OTEL_SDK_DISABLED", "true")
        .env("HOME", data_root)
        .envs(loader_paths);
    if always_pass_path || Path::new(program).components().count() == 1 {
        if let Some(path) = path {
            cmd.env("PATH", path);
        }
    }
    cmd
}

/// The pure, directly-testable core: assert the connection's schema matches
/// what this module's INSERTs assume, then write `seed`'s rows.
/// `project_root_path` is the already-resolved (canonicalized) path to set
/// on the seeded project's `root_path` column.
pub fn seed_into_connection(
    conn: &Connection,
    seed: &HarnessStateSeed,
    project_root_path: &str,
) -> Result<()> {
    assert_schema(conn, seed.schema_version_expected)?;

    for goal in &seed.goals {
        if !GOAL_COLUMNS
            .iter()
            .any(|&(binding, _, _)| binding == goal.state)
        {
            let valid: Vec<&str> = GOAL_COLUMNS.iter().map(|&(b, _, _)| b).collect();
            bail!(
                "seed goal '{}' has state '{}', not one of the harness's goal lifecycle \
                 bindings {valid:?}",
                goal.title,
                goal.state,
            );
        }
    }

    // Deterministic, collision-resistant-enough IDs (one seed applies once
    // per run, into a store this run alone owns) — a real UUID is not
    // needed, only uniqueness within this store.
    let project_id = format!("eval-seed-{}", seed.project.slug);

    conn.execute(
        "INSERT INTO projects (id, user_id, slug, name, description, status, root_path)
         VALUES (?1, 'default', ?2, ?3, ?4, 'active', ?5)",
        params![
            project_id,
            seed.project.slug,
            seed.project.name,
            seed.project.description,
            project_root_path,
        ],
    )
    .context("inserting seed project")?;

    if seed.roadmap_paused {
        conn.execute(
            "INSERT INTO project_tags (project_id, tag) VALUES (?1, 'roadmap_paused')",
            params![project_id],
        )
        .context("tagging seed project roadmap_paused")?;
    }

    let mut column_ids: HashMap<&str, String> = HashMap::new();
    for &(state_binding, name, position) in GOAL_COLUMNS {
        let id = format!("{project_id}-col-{state_binding}");
        conn.execute(
            "INSERT INTO board_columns (id, project_id, name, position, column_kind, state_binding)
             VALUES (?1, ?2, ?3, ?4, 'state', ?5)",
            params![id, project_id, name, position, state_binding],
        )
        .with_context(|| format!("inserting goal column '{state_binding}'"))?;
        column_ids.insert(state_binding, id);
    }

    for (i, goal) in seed.goals.iter().enumerate() {
        let column_id = column_ids
            .get(goal.state.as_str())
            .expect("goal state already validated against GOAL_COLUMNS above");
        let card_id = format!("{project_id}-goal-{i}");
        conn.execute(
            "INSERT INTO cards \
             (id, project_id, card_type, title, description, column_id, position, created_by, metadata_json)
             VALUES (?1, ?2, 'goal', ?3, ?4, ?5, ?6, 'user', '{}')",
            params![card_id, project_id, goal.title, goal.description, column_id, i as i32],
        )
        .with_context(|| format!("inserting seed goal card '{}'", goal.title))?;
    }

    Ok(())
}

/// Fail loudly, before writing anything, if the connection's schema does not
/// match what this module's INSERTs assume — a numeric `schema_version`
/// check (catches the fresh-init baseline itself moving) AND a structural
/// `PRAGMA table_info` check on every column this module actually touches
/// (catches a rename/drop even if the version number did not move, which is
/// the more likely real-world drift: `SPECTRAL_SCHEMA_VERSION`'s own doc
/// says it is deliberately NOT bumped for most schema changes).
fn assert_schema(conn: &Connection, expected_version: i32) -> Result<()> {
    let version: i32 = conn
        .query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))
        .context("reading schema_version after the warm-up boot")?;
    if version != expected_version {
        bail!(
            "schema drift: fixture state seeding expects a fresh-init spectral schema_version \
             of {expected_version}, but the warmed store reports {version} -- \
             EXPECTED_FRESH_INIT_SCHEMA_VERSION in seed_state.rs and SPECTRAL_SCHEMA_VERSION in \
             crates/goose/src/session/spectral_schema.rs have gone out of sync",
        );
    }

    for (table, cols) in [
        (
            "projects",
            &[
                "id",
                "user_id",
                "slug",
                "name",
                "description",
                "status",
                "root_path",
            ][..],
        ),
        ("project_tags", &["project_id", "tag"][..]),
        (
            "board_columns",
            &[
                "id",
                "project_id",
                "name",
                "position",
                "column_kind",
                "state_binding",
            ][..],
        ),
        (
            "cards",
            &[
                "id",
                "project_id",
                "card_type",
                "title",
                "description",
                "column_id",
                "position",
                "created_by",
                "metadata_json",
            ][..],
        ),
    ] {
        let present = table_columns(conn, table)?;
        for col in cols {
            if !present.iter().any(|c| c == col) {
                bail!(
                    "schema drift: table `{table}` no longer has a `{col}` column -- \
                     seed_state.rs's hardcoded INSERT statements need updating to match",
                );
            }
        }
    }
    Ok(())
}

fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .with_context(|| format!("preparing PRAGMA table_info({table})"))?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .with_context(|| format!("querying PRAGMA table_info({table})"))?
        .collect::<rusqlite::Result<Vec<String>>>()
        .with_context(|| format!("reading `{table}` column names"))?;
    if cols.is_empty() {
        bail!("schema drift: table `{table}` does not exist in the warmed store");
    }
    Ok(cols)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Mirrors the columns `assert_schema`/`seed_into_connection` actually
    /// touch on `projects`/`project_tags`/`board_columns`/`cards`, plus the
    /// `schema_version` stamp `init_spectral_db` writes — a deliberately
    /// MINIMAL slice of the real ~30-table baseline (see module docs on why
    /// this crate does not hand-duplicate the whole thing), just enough to
    /// unit test this module's own SQL without a real `permagent` binary.
    fn fresh_init_like_db(schema_version: i32) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY);
             INSERT INTO schema_version (version) VALUES ({schema_version});

             CREATE TABLE projects (
                 id TEXT PRIMARY KEY,
                 user_id TEXT NOT NULL DEFAULT 'default',
                 slug TEXT NOT NULL,
                 name TEXT NOT NULL,
                 description TEXT NOT NULL DEFAULT '',
                 status TEXT NOT NULL DEFAULT 'active',
                 root_path TEXT
             );

             CREATE TABLE project_tags (
                 project_id TEXT NOT NULL,
                 tag TEXT NOT NULL,
                 PRIMARY KEY (project_id, tag)
             );

             CREATE TABLE board_columns (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 position INTEGER NOT NULL,
                 column_kind TEXT NOT NULL DEFAULT 'manual',
                 state_binding TEXT,
                 wip_limit INTEGER
             );

             CREATE TABLE cards (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 card_type TEXT NOT NULL DEFAULT 'standard',
                 title TEXT NOT NULL,
                 description TEXT NOT NULL DEFAULT '',
                 column_id TEXT NOT NULL,
                 position INTEGER NOT NULL DEFAULT 0,
                 created_by TEXT NOT NULL DEFAULT 'user',
                 metadata_json TEXT NOT NULL DEFAULT '{{}}'
             );"
        ))
        .unwrap();
        conn
    }

    fn roadmap_seed() -> HarnessStateSeed {
        HarnessStateSeed {
            schema_version_expected: EXPECTED_FRESH_INIT_SCHEMA_VERSION,
            project: SeedProject {
                slug: "acme-api".to_string(),
                name: "Acme API".to_string(),
                description: "".to_string(),
                root_path: None,
            },
            roadmap_paused: true,
            goals: vec![
                SeedGoal {
                    title: "Add rate limiting to the API".to_string(),
                    state: "complete".to_string(),
                    description: "".to_string(),
                },
                SeedGoal {
                    title: "Add a retry policy to the client".to_string(),
                    state: "ready".to_string(),
                    description: "".to_string(),
                },
            ],
        }
    }

    #[test]
    fn seeds_project_tag_and_goal_cards_the_real_read_paths_find() {
        let conn = fresh_init_like_db(EXPECTED_FRESH_INIT_SCHEMA_VERSION);
        seed_into_connection(&conn, &roadmap_seed(), "/work/acme-api").unwrap();

        // Mirrors `resolve_resume_project`'s cwd match + `roadmap_paused` tag
        // check (orchestrator.rs).
        let (project_id, root_path): (String, Option<String>) = conn
            .query_row(
                "SELECT id, root_path FROM projects WHERE slug = 'acme-api'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(root_path.as_deref(), Some("/work/acme-api"));

        let tagged: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM project_tags WHERE project_id = ?1 AND tag = 'roadmap_paused')",
                params![project_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(tagged, "project must carry the roadmap_paused tag");

        // Mirrors `eligible_ready_goals`'s join (cards JOIN board_columns).
        let ready_titles: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT c.title FROM cards c JOIN board_columns bc ON c.column_id = bc.id \
                     WHERE c.project_id = ?1 AND c.card_type = 'goal' AND bc.state_binding = 'ready'",
                )
                .unwrap();
            stmt.query_map(params![project_id], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<String>>>()
                .unwrap()
        };
        assert_eq!(ready_titles, vec!["Add a retry policy to the client"]);

        let complete_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM cards c JOIN board_columns bc ON c.column_id = bc.id \
                 WHERE c.project_id = ?1 AND bc.state_binding = 'complete'",
                params![project_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(complete_count, 1);
    }

    #[test]
    fn no_roadmap_paused_tag_when_seed_does_not_ask_for_one() {
        let conn = fresh_init_like_db(EXPECTED_FRESH_INIT_SCHEMA_VERSION);
        let mut seed = roadmap_seed();
        seed.roadmap_paused = false;
        seed_into_connection(&conn, &seed, "/work/acme-api").unwrap();
        let tag_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM project_tags", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tag_count, 0);
    }

    #[test]
    fn schema_version_mismatch_fails_loudly_before_writing_anything() {
        let conn = fresh_init_like_db(EXPECTED_FRESH_INIT_SCHEMA_VERSION + 1);
        let err = seed_into_connection(&conn, &roadmap_seed(), "/work/acme-api").unwrap_err();
        assert!(
            err.to_string().contains("schema drift"),
            "unexpected error: {err}"
        );
        let project_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            project_count, 0,
            "must not write any row once the version check fails"
        );
    }

    #[test]
    fn missing_column_fails_loudly_instead_of_inserting_wrong_shape() {
        let conn = fresh_init_like_db(EXPECTED_FRESH_INIT_SCHEMA_VERSION);
        conn.execute_batch(
            "ALTER TABLE board_columns RENAME COLUMN state_binding TO lifecycle_state;",
        )
        .unwrap();
        let err = seed_into_connection(&conn, &roadmap_seed(), "/work/acme-api").unwrap_err();
        assert!(
            err.to_string().contains("state_binding"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unknown_goal_state_is_rejected() {
        let conn = fresh_init_like_db(EXPECTED_FRESH_INIT_SCHEMA_VERSION);
        let mut seed = roadmap_seed();
        seed.goals[0].state = "blocked".to_string();
        let err = seed_into_connection(&conn, &seed, "/work/acme-api").unwrap_err();
        assert!(
            err.to_string().contains("blocked"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn load_parses_a_real_fixture_seed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("harness_state.json");
        std::fs::write(
            &path,
            serde_json::to_string(&serde_json::json!({
                "schema_version_expected": EXPECTED_FRESH_INIT_SCHEMA_VERSION,
                "project": {"slug": "acme-api", "name": "Acme API"},
                "roadmap_paused": true,
                "goals": [
                    {"title": "Add rate limiting to the API", "state": "complete"},
                    {"title": "Add a retry policy to the client", "state": "ready"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let seed = load(&path).unwrap();
        assert_eq!(seed.project.slug, "acme-api");
        assert_eq!(seed.goals.len(), 2);
        assert!(seed.roadmap_paused);
    }

    #[test]
    fn placeholder_root_path_resolves_to_the_runs_workspace() {
        let workdir = tempfile::tempdir().unwrap();
        let canonical = workdir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| workdir.path().to_path_buf());
        let resolved = resolve_seed_root_path(Some(WORKSPACE_PLACEHOLDER), &canonical).unwrap();
        assert_eq!(resolved, canonical.to_string_lossy());
    }

    #[test]
    fn omitted_root_path_also_resolves_to_the_runs_workspace() {
        let workdir = tempfile::tempdir().unwrap();
        let canonical = workdir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| workdir.path().to_path_buf());
        let resolved = resolve_seed_root_path(None, &canonical).unwrap();
        assert_eq!(resolved, canonical.to_string_lossy());
    }

    #[test]
    fn absolute_nonexistent_literal_root_path_fails_loudly() {
        let workdir = tempfile::tempdir().unwrap();
        let canonical = workdir.path().to_path_buf();
        let err = resolve_seed_root_path(
            Some("/no/such/permagent-eval-seed-state-path-xyz"),
            &canonical,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("does not exist as a directory"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn relative_literal_root_path_fails_loudly() {
        let workdir = tempfile::tempdir().unwrap();
        let canonical = workdir.path().to_path_buf();
        let err = resolve_seed_root_path(Some("relative/path"), &canonical).unwrap_err();
        assert!(
            err.to_string().contains("nor an absolute path"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn absolute_existing_literal_root_path_is_accepted_as_is() {
        let literal_dir = tempfile::tempdir().unwrap();
        let workdir = tempfile::tempdir().unwrap();
        let resolved =
            resolve_seed_root_path(Some(literal_dir.path().to_str().unwrap()), workdir.path())
                .unwrap();
        assert_eq!(resolved, literal_dir.path().to_str().unwrap());
    }

    /// Find a real `permagent` for a test that has to run one, which this crate
    /// cannot fake. A pure function of its inputs: `explicit` as given, else
    /// the first `{debug,release}/permagent` in `target_roots`, in order.
    ///
    /// Never the one on `path`: on a developer's Mac that is the installed
    /// app's CLI, so a test that ran it would be checking the installed build
    /// and not this checkout. `path` is taken only so that the `Err`, the
    /// reason there is nothing to run, can name the program it passed over.
    fn find_permagent_bin_from(
        explicit: Option<&Path>,
        target_roots: &[PathBuf],
        path: Option<&OsStr>,
    ) -> Result<PathBuf, String> {
        if let Some(program) = explicit {
            return Ok(program.to_path_buf());
        }
        for root in target_roots {
            for profile in ["debug", "release"] {
                let candidate = root.join(profile).join("permagent");
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        let mut reason = format!("no `permagent` is built in {target_roots:?}");
        let on_path = path.and_then(|path| {
            std::env::split_paths(path)
                .map(|dir| dir.join("permagent"))
                .find(|program| program.is_file())
        });
        if let Some(program) = on_path {
            reason += &format!(
                ", and a test must not run the one on PATH, {}",
                program.display()
            );
        }
        Err(reason)
    }

    /// The build folders to search: the one `CARGO_TARGET_DIR` redirects to,
    /// then the workspace's own `target`. `join` keeps an absolute redirect as
    /// it is; a relative one is taken from the workspace root, as
    /// `ui/desktop/scripts/copy-cli.sh` does.
    fn target_roots(workspace: &Path, redirected: Option<&OsStr>) -> Vec<PathBuf> {
        redirected
            .into_iter()
            .chain([OsStr::new("target")])
            .map(|dir| workspace.join(dir))
            .collect()
    }

    /// [`find_permagent_bin_from`] with this process's settings, for any test in
    /// the crate that has to run a real `permagent`. `explicit_setting` is the
    /// variable that test reads: a wrong value there fails the test instead of
    /// quietly running some other build. A relative value is taken from the
    /// workspace root as well, so not even a bare name is looked up on PATH.
    pub(crate) fn find_permagent_bin(explicit_setting: &str) -> Result<PathBuf, String> {
        let setting = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        let explicit = setting(explicit_setting).map(|program| workspace.join(program));
        let roots = target_roots(workspace, setting("CARGO_TARGET_DIR").as_deref());
        let path = setting("PATH");
        find_permagent_bin_from(explicit.as_deref(), &roots, path.as_deref()).map_err(|reason| {
            format!(
                "{reason} (set {explicit_setting}, or build one with \
                 `cargo build -p permagent-cli`)"
            )
        })
    }

    /// An empty `dir/permagent`: the lookup only asks whether the file exists,
    /// and nothing in the lookup tests starts it.
    fn fake_permagent(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let program = dir.join("permagent");
        std::fs::write(&program, "").unwrap();
        program
    }

    #[test]
    fn a_permagent_that_is_only_on_path_is_never_used() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let installed = fake_permagent(&bin_dir);
        let roots = target_roots(&tmp.path().join("workspace"), None);

        let reason = find_permagent_bin_from(None, &roots, Some(bin_dir.as_os_str()))
            .expect_err("a test must not run a program found on PATH");
        assert!(
            reason.contains(installed.to_str().unwrap()),
            "the reason must name the program it passed over: {reason}"
        );
    }

    #[test]
    fn an_explicit_permagent_is_returned_even_when_one_is_built() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = target_roots(tmp.path(), None);
        fake_permagent(&tmp.path().join("target/debug"));
        let explicit = fake_permagent(&tmp.path().join("elsewhere"));

        assert_eq!(
            find_permagent_bin_from(Some(&explicit), &roots, None),
            Ok(explicit.clone())
        );
    }

    /// The redirected folder holds only a release build and the workspace a
    /// debug one, so the folder has to win over the profile.
    #[test]
    fn a_redirected_build_folder_is_searched_before_the_workspace_target() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        let redirected = tmp.path().join("redirected");
        let in_workspace = fake_permagent(&workspace.join("target/debug"));
        let in_redirected = fake_permagent(&redirected.join("release"));

        let roots = target_roots(&workspace, Some(redirected.as_os_str()));
        assert_eq!(
            find_permagent_bin_from(None, &roots, None),
            Ok(in_redirected)
        );
        let roots = target_roots(&workspace, None);
        assert_eq!(
            find_permagent_bin_from(None, &roots, None),
            Ok(in_workspace)
        );
    }

    /// The system's `env` stands in for `permagent` and prints the environment
    /// it was started with: nothing inherited from this test run, and `PATH`
    /// only for a bare name. The loader's search paths are checked with
    /// `LD_LIBRARY_PATH` on every system, because macOS removes `DYLD_*` when
    /// it starts one of its own programs.
    #[cfg(unix)]
    #[test]
    fn the_warm_up_child_gets_a_cleared_environment() {
        let data_root = tempfile::tempdir().unwrap();
        let environment_of = |program: &str, always_pass_path: bool| {
            let path = Some(OsStr::new("/usr/bin:/bin"));
            let loader_paths = vec![("LD_LIBRARY_PATH", "/nonexistent/lib".into())];
            let output = isolated_permagent_command(
                program,
                data_root.path(),
                path,
                always_pass_path,
                loader_paths,
            )
            .output()
            .unwrap();
            let mut lines: Vec<String> = String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .map(String::from)
                .collect();
            lines.sort();
            lines
        };

        let root = data_root.path().display();
        let mut expected = vec![
            format!("HOME={root}"),
            "LD_LIBRARY_PATH=/nonexistent/lib".to_string(),
            "OTEL_SDK_DISABLED=true".to_string(),
            "PERMAGENT_DISABLE_KEYRING=1".to_string(),
            format!("PERMAGENT_PATH_ROOT={root}"),
        ];
        assert_eq!(environment_of("/usr/bin/env", false), expected);

        expected.push("PATH=/usr/bin:/bin".to_string());
        expected.sort();
        assert_eq!(environment_of("env", false), expected);
        assert_eq!(environment_of("/usr/bin/env", true), expected);
        assert!(LOADER_PATH_ENV_VARS.contains(&"DYLD_FALLBACK_LIBRARY_PATH"));
    }

    /// Lane K12: the real `select-checks-worker-before-dispatch` fixture
    /// seed, round-tripped through the full public `apply()` (warm-up boot
    /// and insert) with a fresh temp workspace standing in for a run's own
    /// isolated `run_dir/workspace`. The resulting project row's
    /// `root_path` must equal that temp workspace path exactly, the same
    /// equality that `resolve_decompose_project`, `resolve_resume_project`
    /// and `goal_cards_for_project_matching_cwd` require for their cwd match
    /// to find it. Skips (does not fail) when no `permagent` binary is
    /// available; see [`find_permagent_bin`].
    #[test]
    fn checks_worker_seed_round_trips_through_apply_with_a_temp_workspace() {
        let permagent_bin = match find_permagent_bin("PERMAGENT_EVAL_TEST_BIN") {
            Ok(program) => program,
            Err(reason) => {
                // Not `eprintln!`: a skip counts as a pass, and the test
                // harness hides what a passing test prints that way.
                crate::runner::safe_eprintln(&format!(
                    "skipping checks_worker_seed_round_trips_through_apply_with_a_temp_workspace: \
                     {reason}"
                ));
                return;
            }
        };

        let workdir = tempfile::tempdir().unwrap();
        let data_root = tempfile::tempdir().unwrap();

        let seed_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tasks/select-checks-worker-before-dispatch/seed/harness_state.json");
        let seed = load(&seed_path).expect("loading the real checks-worker fixture seed");

        apply(
            &seed,
            &permagent_bin.to_string_lossy(),
            data_root.path(),
            workdir.path(),
        )
        .expect("apply should round-trip the checks-worker seed into a fresh store");

        let db_path = data_root.path().join("spectral").join("permagent.db");
        let conn = Connection::open(&db_path).unwrap();
        let root_path: String = conn
            .query_row(
                "SELECT root_path FROM projects WHERE slug = 'widget-cli'",
                [],
                |r| r.get(0),
            )
            .expect("the seeded widget-cli project must exist in the warmed store");

        let expected = workdir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| workdir.path().to_path_buf())
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            root_path, expected,
            "seeded project's root_path must equal this run's own (canonicalized) workspace \
             directory, not a value baked into harness_state.json"
        );
    }
}
