//! Governance surface — the spend read the unified control view needed.
//!
//! The Governance view in the command center consolidates four things the user
//! governs about their OWN machine into one legible surface. Three of the four
//! panels compose endpoints that already exist:
//!
//!   - Models       → `GET /api/agent/workers` + `GET /config` (workers.rs / config_management.rs)
//!   - Sovereignty  → `GET/POST /api/security/sovereignty` + `GET /api/security/egress-log` (security.rs)
//!   - Approvals    → `GET /api/decisions` + `GET /config` effective goose-mode (decisions.rs / config_management.rs)
//!
//! Only **Spend** had no read: per-session and per-project token + dollar
//! consumption with a running total, and the optional user budget. The cost
//! *data* already exists (the `cost_ledger` table + the O(1) `accumulated_*`
//! rollup columns on `sessions`, schema v28); this route only aggregates it and
//! surfaces the budget ceilings the cost-router already enforces through the
//! Decision Inbox. No new tables, no migration — pure consolidation of the
//! existing ledger.
//!
//! Auth is handled by the bearer-token middleware (protected group).
//!
//! Endpoints:
//!   GET  /api/governance/spend    — per-session + per-project spend + running total + budget (?limit=&history=true)
//!   GET  /api/governance/budget   — the current optional budget ceilings
//!   POST /api/governance/budget   — set the budget ceilings { session?, task? }

use axum::{
    extract::{Json, Query, State},
    http::StatusCode,
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use std::collections::BTreeMap;
use std::sync::Arc;

#[allow(unused_imports)]
pub use permagent::app_views::{
    build_spend_snapshot, BudgetView, CeilingsView, ProjectSpend, SessionSpend, SpendRow,
    SpendSnapshot,
};
use permagent::config::{Config, ConfigError};
use permagent::cost_router::budget;
#[cfg(test)]
use permagent::cost_router::budget::BudgetConfig;

use crate::state::AppState;

// ── Spend ────────────────────────────────────────────────────────────────

pub use permagent::app_views::read_spend_rows;

/// Map each project's root path → its name, for friendly per-project labels.
/// Best-effort: a failure (or no projects table rows) yields an empty map and
/// the view falls back to the directory basename.
pub async fn read_project_names(pool: &Pool<Sqlite>) -> BTreeMap<String, String> {
    permagent::app_views::read_project_names(pool)
        .await
        .unwrap_or_default()
}

#[derive(Debug, Deserialize)]
struct SpendQuery {
    #[serde(default = "default_spend_limit")]
    limit: usize,
    #[serde(default)]
    history: bool,
}

fn default_spend_limit() -> usize {
    100
}

#[derive(Serialize)]
#[serde(untagged)]
enum SpendResponse {
    Snapshot(SpendSnapshot),
    WithHistory {
        #[serde(flatten)]
        snapshot: SpendSnapshot,
        history: Option<SpendHistory>,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SpendHistory {
    /// Exclusive end of 24 contiguous one-hour intervals, oldest first.
    through_unix_seconds: i64,
    hours: Vec<SpendHour>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SpendHour {
    calls: i64,
    estimated_calls: i64,
    tokens: i64,
    cost_usd: Option<f64>,
}

const MAX_HISTORY_CALLS: i64 = 50_000;

// All production ledger writers use UTC RFC3339. The bounds stop at whole
// seconds so indexed text comparisons cover both Z and +00:00 with or without
// fractions. Drop the fraction only *after* filtering; SQLite otherwise rounds
// 59.999999 into the next hour. Input tokens already include cache reads/writes.
//
// Only settled calls are represented. An estimated, chargeable zero may mean
// there was no known price. Never graph it as a free call. Unmetered workers
// and pending reservations have no ledger event and are outside this series.
const HISTORY_SQL: &str = "
    WITH recent AS (
        SELECT ts, input_tokens, output_tokens, cost_usd, is_estimated, is_chargeable
          FROM cost_ledger
         WHERE ts >= ? AND ts < ?
         LIMIT ?
    )
    SELECT (unixepoch(substr(ts, 1, 19)) - ?) / 3600 AS slot,
           COUNT(*) AS calls, SUM(is_estimated) AS estimates,
           SUM(input_tokens + output_tokens) AS tokens,
           TOTAL(cost_usd) AS usd,
           MAX(is_estimated = 1 AND is_chargeable = 1 AND cost_usd = 0) AS unknown_price,
           MIN(CASE WHEN julianday(ts) IS NOT NULL
                     AND (substr(ts,-1) = 'Z' OR substr(ts,-6) = '+00:00')
                     AND typeof(cost_usd) IN ('real','integer') AND cost_usd >= 0
                     AND typeof(input_tokens) = 'integer' AND input_tokens >= 0
                     AND typeof(output_tokens) = 'integer' AND output_tokens >= 0
                     AND is_estimated IN (0,1) AND is_chargeable IN (0,1)
                    THEN 1 ELSE 0 END) AS valid
      FROM recent GROUP BY slot";

#[derive(sqlx::FromRow)]
struct LedgerHour {
    slot: Option<i64>,
    calls: i64,
    estimates: i64,
    tokens: i64,
    usd: f64,
    unknown_price: bool,
    valid: bool,
}

/// Optional and independent of the session top-N. A missing ledger, damaged
/// reading or over-limit interval cannot turn into a plausible partial chart.
async fn read_spend_history(
    pool: &Pool<Sqlite>,
    through: chrono::DateTime<chrono::Utc>,
) -> Option<SpendHistory> {
    let start = through.checked_sub_signed(chrono::Duration::hours(24))?;
    let rows = sqlx::query_as::<_, LedgerHour>(HISTORY_SQL)
        .bind(start.format("%Y-%m-%dT%H:%M:%S").to_string())
        .bind(through.format("%Y-%m-%dT%H:%M:%S").to_string())
        .bind(MAX_HISTORY_CALLS + 1)
        .bind(start.timestamp())
        .fetch_all(pool)
        .await
        .ok()?;
    let mut hours = vec![
        SpendHour {
            calls: 0,
            estimated_calls: 0,
            tokens: 0,
            cost_usd: Some(0.0)
        };
        24
    ];
    let mut calls = 0;
    let mut tokens = 0_i64;
    let mut usd = 0.0;
    for row in rows {
        calls += row.calls;
        tokens = tokens.checked_add(row.tokens)?;
        usd += row.usd;
        if !row.valid
            || calls > MAX_HISTORY_CALLS
            || tokens > 9_007_199_254_740_991
            || !usd.is_finite()
        {
            return None;
        }
        *hours.get_mut(usize::try_from(row.slot?).ok()?)? = SpendHour {
            calls: row.calls,
            estimated_calls: row.estimates,
            tokens: row.tokens,
            cost_usd: (!row.unknown_price).then_some(row.usd),
        };
    }
    Some(SpendHistory {
        through_unix_seconds: through.timestamp(),
        hours,
    })
}

async fn get_spend(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SpendQuery>,
) -> Result<Json<SpendResponse>, (StatusCode, String)> {
    let limit = params.limit.clamp(1, 1000);
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let (rows_res, project_names, history) =
        tokio::join!(read_spend_rows(&pool), read_project_names(&pool), async {
            if params.history {
                Some(read_spend_history(&pool, chrono::Utc::now()).await)
            } else {
                None
            }
        });
    let rows = rows_res.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let cfg = budget::load_budget_config();
    let snapshot = build_spend_snapshot(rows, &project_names, &cfg, limit);
    Ok(Json(if let Some(history) = history {
        SpendResponse::WithHistory { snapshot, history }
    } else {
        SpendResponse::Snapshot(snapshot)
    }))
}

// ── Budget ───────────────────────────────────────────────────────────────

async fn get_budget() -> Json<BudgetView> {
    Json(budget::load_budget_config().into())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CeilingsPatch {
    soft: Option<f64>,
    gate: Option<f64>,
    hard: Option<f64>,
}

/// A budget patch — either scope may be omitted (untouched), and within a scope
/// any of the three ceilings may be omitted. The main knob the Governance view
/// exposes is the SESSION ceiling ("spend cap for this machine").
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetBudgetRequest {
    session: Option<CeilingsPatch>,
    task: Option<CeilingsPatch>,
}

/// Apply a budget patch to an explicit `Config` (unit-testable against a temp
/// config, not the process-global one). Only provided keys are written, so an
/// omitted ceiling is left untouched. Negative values are rejected up front.
fn apply_budget_patch(req: &SetBudgetRequest, config: &Config) -> Result<(), ConfigError> {
    let mut updates = Vec::new();
    if let Some(s) = &req.session {
        updates.extend([
            (budget::KEY_SESSION_SOFT, s.soft),
            (budget::KEY_SESSION_GATE, s.gate),
            (budget::KEY_SESSION_HARD, s.hard),
        ]);
    }
    if let Some(t) = &req.task {
        updates.extend([
            (budget::KEY_TASK_SOFT, t.soft),
            (budget::KEY_TASK_GATE, t.gate),
            (budget::KEY_TASK_HARD, t.hard),
        ]);
    }
    config.set_params(
        updates
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key, value))),
    )
}

/// Reject any negative ceiling before writing — a negative cap is nonsense and
/// would only be silently clamped on read.
fn validate_patch(req: &SetBudgetRequest) -> Result<(), String> {
    for scope in [&req.session, &req.task].into_iter().flatten() {
        for v in [scope.soft, scope.gate, scope.hard].into_iter().flatten() {
            if v < 0.0 || !v.is_finite() {
                return Err("budget ceilings must be finite and non-negative".to_string());
            }
        }
    }
    Ok(())
}

async fn set_budget(
    Json(req): Json<SetBudgetRequest>,
) -> Result<Json<BudgetView>, (StatusCode, String)> {
    validate_patch(&req).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    apply_budget_patch(&req, Config::global())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // Read back through the sanitizing loader so the response reflects the
    // enforced (monotone, non-negative) ceilings, not the raw writes.
    Ok(Json(budget::load_budget_config().into()))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/governance/spend", get(get_spend))
        .route("/api/governance/budget", get(get_budget))
        .route("/api/governance/budget", post(set_budget))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn mem_pool() -> Pool<Sqlite> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite pool");
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .expect("spectral schema init");
        pool
    }

    fn row(id: &str, dir: &str, cost: f64, tokens: i64) -> SpendRow {
        SpendRow {
            id: id.to_string(),
            name: format!("session {id}"),
            working_dir: dir.to_string(),
            session_type: "user".to_string(),
            cost_usd: cost,
            tokens,
            updated_at: "2026-07-22T00:00:00Z".to_string(),
        }
    }

    fn history_end() -> chrono::DateTime<chrono::Utc> {
        "2026-12-20T09:04:56Z".parse().unwrap()
    }

    #[tokio::test]
    async fn spend_history_uses_ledger_boundaries_and_never_double_counts_cache_tokens() {
        let pool = mem_pool().await;
        let empty = read_spend_history(&pool, history_end()).await.unwrap();
        assert_eq!(empty.hours.len(), 24);
        assert!(empty
            .hours
            .iter()
            .all(|h| h.calls == 0 && h.tokens == 0 && h.cost_usd == Some(0.0)));

        // No session rows. The chart follows call timestamps and survives
        // session edits, archiving, deletion, and truncation of the top list.
        sqlx::query(
            "INSERT INTO cost_ledger
             (call_id, session_id, ts, input_tokens, output_tokens, cache_read_tokens,
              cache_write_tokens, cost_usd, is_estimated, is_chargeable)
             VALUES
             ('old', 's', '2026-12-19T09:04:55.999999+00:00', 8,2,0,0,50,0,1),
             ('first', 's', '2026-12-19T09:04:56+00:00', 10,3,5,2,0.125,0,1),
             ('estimate', 's', '2026-12-19T10:04:55.999999999Z', 7,1,1,1,0.25,1,1),
             ('unpriced', 's', '2026-12-19T10:04:56Z', 3,4,0,0,0,1,1),
             ('paid', 's', '2026-12-19T10:30:00Z', 1,1,0,0,1,0,1),
             ('local', 's', '2026-12-20T09:04:55.999999+00:00', 3,1,0,0,0,1,0),
             ('later', 's', '2026-12-20T09:04:56.000001+00:00', 1,1,0,0,50,0,1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let reading = read_spend_history(&pool, history_end()).await.unwrap();
        assert_eq!(reading.through_unix_seconds, history_end().timestamp());
        let first = &reading.hours[0];
        assert_eq!(
            (first.calls, first.estimated_calls, first.tokens),
            (2, 1, 21)
        );
        assert_eq!(first.cost_usd, Some(0.375));
        assert_eq!(reading.hours[1].cost_usd, None);
        assert_eq!(reading.hours[1].tokens, 9);
        assert_eq!(reading.hours[23].cost_usd, Some(0.0));
        assert_eq!(reading.hours[23].tokens, 4);
        assert_eq!(reading.hours.iter().map(|h| h.calls).sum::<i64>(), 5);
        let wire = serde_json::to_value(reading).unwrap();
        assert_eq!(wire["throughUnixSeconds"], history_end().timestamp());
        assert_eq!(
            wire["hours"][0],
            serde_json::json!({
                "costUsd": 0.375, "tokens": 21, "calls": 2, "estimatedCalls": 1
            })
        );
        assert!(wire["hours"][1]["costUsd"].is_null());
    }

    #[tokio::test]
    async fn spend_history_omits_damaged_or_truncated_readings_and_preserves_snapshot() {
        let pool = mem_pool().await;
        sqlx::query(
            "INSERT INTO cost_ledger (call_id,session_id,ts,cost_usd)
                     VALUES ('a','s','2026-12-19T10:00:00Z',-1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(read_spend_history(&pool, history_end()).await.is_none());
        sqlx::query("UPDATE cost_ledger SET cost_usd=1, ts='2026-12-19T10:00:XXZ'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(read_spend_history(&pool, history_end()).await.is_none());
        sqlx::query("DELETE FROM cost_ledger")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<?)
                     INSERT INTO cost_ledger (call_id, session_id, ts)
                     SELECT x,'s','2026-12-19T10:30:00Z' FROM n",
        )
        .bind(MAX_HISTORY_CALLS + 1)
        .execute(&pool)
        .await
        .unwrap();
        assert!(read_spend_history(&pool, history_end()).await.is_none());
        sqlx::query("DROP TABLE cost_ledger")
            .execute(&pool)
            .await
            .unwrap();
        let history = read_spend_history(&pool, history_end()).await;
        assert!(history.is_none());
        let snapshot = build_spend_snapshot(
            vec![row("a", "project", 0.25, 2)],
            &BTreeMap::new(),
            &BudgetConfig::default(),
            1,
        );
        let original = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(
            serde_json::to_value(SpendResponse::Snapshot(snapshot.clone())).unwrap(),
            original
        );
        let extended =
            serde_json::to_value(SpendResponse::WithHistory { snapshot, history }).unwrap();
        assert_eq!(extended.get("history"), Some(&serde_json::Value::Null));
        assert_eq!(extended["runningTotalUsd"], 0.25);
    }

    #[test]
    fn snapshot_totals_group_and_cap() {
        let rows = vec![
            row("a", "/proj/one", 1.50, 1000),
            row("b", "/proj/one", 0.50, 400),
            row("c", "/proj/two", 3.00, 2000),
        ];
        let mut names = BTreeMap::new();
        names.insert("/proj/one".to_string(), "One".to_string());
        let cfg = BudgetConfig::default();

        let snap = build_spend_snapshot(rows, &names, &cfg, 2);

        // Running total + tokens span ALL rows, even when the session list caps.
        assert_eq!(snap.session_count, 3);
        assert!((snap.running_total_usd - 5.00).abs() < 1e-9);
        assert_eq!(snap.total_tokens, 3400);

        // Session list sorted by cost desc, capped at 2.
        assert_eq!(snap.sessions.len(), 2);
        assert_eq!(snap.sessions[0].id, "c");
        assert_eq!(snap.sessions[1].id, "a");

        // Projects grouped: two projects, /proj/two first (higher cost), and the
        // named project gets its friendly label; the unnamed one falls back to
        // the directory basename.
        assert_eq!(snap.projects.len(), 2);
        assert_eq!(snap.projects[0].path, "/proj/two");
        assert_eq!(snap.projects[0].label, "two");
        assert!((snap.projects[0].cost_usd - 3.00).abs() < 1e-9);
        let one = snap
            .projects
            .iter()
            .find(|p| p.path == "/proj/one")
            .unwrap();
        assert_eq!(one.label, "One");
        assert_eq!(one.session_count, 2);
        assert!((one.cost_usd - 2.00).abs() < 1e-9);
    }

    #[test]
    fn per_session_band_reflects_session_ceiling() {
        // Read the ceilings rather than restating them: a hardcoded $12 sat
        // exactly on the gate line once the defaults moved to $5/$12/$25.
        let cfg = BudgetConfig::default();
        let c = &cfg.session;
        let rows = vec![
            row("ok", "/d", c.soft / 2.0, 10),
            row("soft", "/d", (c.soft + c.gate) / 2.0, 10),
            row("gate", "/d", (c.gate + c.hard) / 2.0, 10),
            row("hard", "/d", c.hard * 2.0, 10),
        ];
        let snap = build_spend_snapshot(rows, &BTreeMap::new(), &cfg, 100);
        let band = |id: &str| {
            snap.sessions
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.band.as_str())
                .unwrap()
        };
        assert_eq!(band("ok"), "ok");
        assert_eq!(band("soft"), "soft");
        assert_eq!(band("gate"), "gate");
        assert_eq!(band("hard"), "hard");
    }

    #[tokio::test]
    async fn read_spend_rows_only_returns_consuming_sessions() {
        let pool = mem_pool().await;
        // Two consuming sessions + one zero-cost terminal session.
        sqlx::query(
            "INSERT INTO sessions (id, name, session_type, working_dir, accumulated_cost_usd, accumulated_total_tokens) \
             VALUES ('s1', 'build', 'user', '/proj/a', 2.5, 1500)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (id, name, session_type, working_dir, accumulated_cost_usd, accumulated_total_tokens) \
             VALUES ('s2', 'chat', 'user', '/proj/b', 0.0, 800)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (id, name, session_type, working_dir, accumulated_cost_usd, accumulated_total_tokens) \
             VALUES ('s3', 'term', 'terminal', '/proj/c', 0.0, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let rows = read_spend_rows(&pool).await.unwrap();
        // s3 (no spend, no tokens) excluded; s1 + s2 returned, s1 first (cost).
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "s1");
        assert!((rows[0].cost_usd - 2.5).abs() < 1e-9);
        assert_eq!(rows[0].tokens, 1500);
        assert!(rows.iter().all(|r| r.id != "s3"));
    }

    #[tokio::test]
    async fn read_project_names_maps_root_path_to_name() {
        let pool = mem_pool().await;
        sqlx::query(
            "INSERT INTO projects (id, slug, name, root_path) VALUES ('p1', 'alpha', 'Alpha', '/proj/a')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let map = read_project_names(&pool).await;
        assert_eq!(map.get("/proj/a"), Some(&"Alpha".to_string()));
    }

    #[test]
    fn budget_patch_validation_rejects_negative() {
        let bad = SetBudgetRequest {
            session: Some(CeilingsPatch {
                soft: Some(-1.0),
                gate: None,
                hard: None,
            }),
            task: None,
        };
        assert!(validate_patch(&bad).is_err());

        let ok = SetBudgetRequest {
            session: Some(CeilingsPatch {
                soft: Some(5.0),
                gate: Some(20.0),
                hard: Some(40.0),
            }),
            task: None,
        };
        assert!(validate_patch(&ok).is_ok());
    }

    #[test]
    fn budget_patch_writes_only_provided_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let config = Config::new(tmp.path().join("config.yaml"), "permagent-test").unwrap();
        // Isolate from ambient env overrides that get_param checks first.
        let _guard = env_lock::lock_env([
            ("PERMAGENT_BUDGET_SESSION_SOFT_USD", None::<&str>),
            ("PERMAGENT_BUDGET_SESSION_HARD_USD", None::<&str>),
            ("PERMAGENT_BUDGET_TASK_SOFT_USD", None::<&str>),
        ]);

        let req = SetBudgetRequest {
            session: Some(CeilingsPatch {
                soft: Some(8.0),
                gate: None,
                hard: Some(64.0),
            }),
            task: None,
        };
        apply_budget_patch(&req, &config).unwrap();

        assert_eq!(
            config.get_param::<f64>(budget::KEY_SESSION_SOFT).unwrap(),
            8.0
        );
        assert_eq!(
            config.get_param::<f64>(budget::KEY_SESSION_HARD).unwrap(),
            64.0
        );
        // Omitted keys were never written.
        assert!(config.get_param::<f64>(budget::KEY_SESSION_GATE).is_err());
        assert!(config.get_param::<f64>(budget::KEY_TASK_SOFT).is_err());
    }

    #[test]
    fn budget_patch_failure_preserves_the_prior_triplet() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("config.yaml");
        let config = Config::new(&config_path, "permagent-test").unwrap();
        let _guard = env_lock::lock_env([
            ("PERMAGENT_BUDGET_SESSION_SOFT_USD", None::<&str>),
            ("PERMAGENT_BUDGET_SESSION_GATE_USD", None::<&str>),
            ("PERMAGENT_BUDGET_SESSION_HARD_USD", None::<&str>),
        ]);
        config
            .set_params([
                (budget::KEY_SESSION_SOFT, 10.0),
                (budget::KEY_SESSION_GATE, 25.0),
                (budget::KEY_SESSION_HARD, 50.0),
            ])
            .unwrap();

        // A read-only directory stops the atomic save from creating its
        // temporary file (each writer now gets a unique one, so blocking a
        // fixed `config.tmp` no longer injects the failure), so the save fails
        // before the original config can be replaced.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let req = SetBudgetRequest {
            session: Some(CeilingsPatch {
                soft: Some(1.0),
                gate: Some(2.0),
                hard: Some(3.0),
            }),
            task: None,
        };
        let patched = apply_budget_patch(&req, &config);
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(patched.is_err());

        assert_eq!(
            config.get_param::<f64>(budget::KEY_SESSION_SOFT).unwrap(),
            10.0
        );
        assert_eq!(
            config.get_param::<f64>(budget::KEY_SESSION_GATE).unwrap(),
            25.0
        );
        assert_eq!(
            config.get_param::<f64>(budget::KEY_SESSION_HARD).unwrap(),
            50.0
        );
    }
}
