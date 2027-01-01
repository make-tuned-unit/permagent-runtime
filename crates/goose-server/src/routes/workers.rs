use crate::state::AppState;
use axum::{
    extract::{Path, State},
    routing::{delete, get, put},
    Json, Router,
};
use permagent::config::agent_identity::{self, WorkerPersona};
use permagent::config::worker_probe;
use permagent::config::worker_quota::{self, WorkerQuota};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Serialize)]
struct WorkerResponse {
    key: String,
    first_name: String,
    last_name: Option<String>,
    nickname: Option<String>,
    display_name: String,
    role: String,
    traits: Vec<String>,
    tone: String,
    /// How this worker is run: "internal_subagent" | "external_cli" | "pending".
    engine: String,
    /// Cost tier ("local_free" | "subscription" | "cheap_api" | "paid_api").
    cost_tier: String,
    /// Live availability from the worker's probe (e.g. is the CLI on PATH).
    available: bool,
    /// Why unavailable; `None` when available.
    reason: Option<String>,
    /// `false` when the owner turned this tool off (Permagent will not give it
    /// work). Independent of `available`, which only says whether it is installed.
    enabled: bool,
    /// The turned-off setting could not be read (and nothing is known), so no
    /// external coding tool is being started. `enabled` is `false` for them, but
    /// the owner has not turned anything off: the card says so and locks the switches.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    settings_unreadable: bool,
    /// Local-first usage/quota snapshot for external coding CLIs.
    #[serde(skip_serializing_if = "Option::is_none")]
    quota: Option<WorkerQuota>,
    /// Recorded external goal launches, oldest hour first. Null when unknown.
    starts_by_hour_24h: Option<[u32; 24]>,
}

impl WorkerResponse {
    fn from_entry(
        key: &str,
        w: &WorkerPersona,
        available: bool,
        reason: Option<String>,
        enabled: bool,
        quota: Option<WorkerQuota>,
    ) -> Self {
        Self {
            key: key.to_string(),
            first_name: w.first_name.clone(),
            last_name: w.last_name.clone(),
            nickname: w.nickname.clone(),
            display_name: w.display_name(),
            role: w.role.clone(),
            traits: w.traits.clone(),
            tone: w.tone.clone(),
            engine: w.engine.label().to_string(),
            cost_tier: w.cost_tier.clone(),
            available,
            reason,
            enabled,
            settings_unreadable: false,
            quota,
            starts_by_hour_24h: None,
        }
    }
}

/// Quota readers retain their card-based signal. For usage graphs, an actual
/// CLI start requires the PID persisted after a successful child spawn. The
/// journal's start permit alone fires before spawn, even for failed launches.
#[derive(Default)]
struct WorkerUsage {
    dispatches: HashMap<String, usize>,
    starts: HashMap<String, [u32; 24]>,
}

static WORKER_ROUTE_PROBE_CACHE: std::sync::LazyLock<worker_probe::ProbeCache> =
    std::sync::LazyLock::new(worker_probe::ProbeCache::new);

fn worker_cli_bin(engine: &agent_identity::WorkerEngineKind) -> Option<&str> {
    match engine {
        agent_identity::WorkerEngineKind::ExternalCli { bin, .. }
        | agent_identity::WorkerEngineKind::SupervisedCli { bin } => Some(bin.as_str()),
        _ => None,
    }
}

impl WorkerUsage {
    async fn read(state: &AppState, keys: &[&str]) -> Self {
        if keys.is_empty() {
            return Self::default();
        }
        let Ok(pool) = state.session_manager().pool_clone().await else {
            return Self::default();
        };
        let (dispatches, starts) = tokio::join!(
            permagent::cards::recent_worker_dispatches_24h(&pool),
            cli_starts(&pool, keys, chrono::Utc::now()),
        );
        Self {
            dispatches: dispatches.unwrap_or_default(),
            starts: starts.unwrap_or_default(),
        }
    }
}

/// The journal writes fixed-width UTC timestamps with millisecond precision.
/// Adjacent (prior, edge] bins avoid rounding at subsecond boundaries. Loop
/// over the 24 slots and requested keys first so the partial index supports
/// a range seek per slot. Pin it because some SQLite plans otherwise build
/// a temporary index on execution_kind and rescan all launches per bin.
/// At most 24 rows per configured CLI leave SQLite.
/// An empty journal yields zeroes. A failed query yields no readings.
async fn cli_starts(
    pool: &sqlx::SqlitePool,
    keys: &[&str],
    now: chrono::DateTime<chrono::Utc>,
) -> Option<HashMap<String, [u32; 24]>> {
    let mut starts: HashMap<_, _> = keys.iter().map(|&k| (k.to_owned(), [0_u32; 24])).collect();
    let requested = serde_json::to_string(&starts.keys().collect::<Vec<_>>()).ok()?;
    let rows = sqlx::query_as::<_, (String, i64, i64)>(
        "WITH RECURSIVE bins(slot, edge, prior) AS (
             SELECT 23, ?1, strftime('%Y-%m-%dT%H:%M:%fZ', ?1, '-1 hour')
             UNION ALL
             SELECT slot - 1, prior, strftime('%Y-%m-%dT%H:%M:%fZ', prior, '-1 hour')
             FROM bins WHERE slot > 0
         )
         SELECT a.worker_key, bins.slot, COUNT(*)
           FROM bins CROSS JOIN json_each(?2) k
                CROSS JOIN goal_attempts a INDEXED BY idx_goal_attempts_cli_starts
          WHERE a.execution_kind='external' AND a.process_id > 0
            AND a.started_at IS NOT NULL AND a.finalized_at IS NOT NULL
            AND a.worker_key=k.value
            AND a.started_at > bins.prior AND a.started_at <= bins.edge
            AND a.started_at = strftime('%Y-%m-%dT%H:%M:%fZ', a.started_at)
          GROUP BY a.worker_key, bins.slot",
    )
    .bind(now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    .bind(requested)
    .fetch_all(pool)
    .await
    .ok()?;
    for (key, slot, count) in rows {
        let bucket = starts.get_mut(&key)?.get_mut(usize::try_from(slot).ok()?)?;
        *bucket = u32::try_from(count).ok()?;
    }
    Some(starts)
}

async fn list_workers(State(state): State<Arc<AppState>>) -> Json<HashMap<String, WorkerResponse>> {
    let workers: Vec<(String, WorkerPersona)> = {
        let ac = state.agent_config.read().await;
        ac.workers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    let keys = workers
        .iter()
        .filter(|(_, worker)| worker.engine.label() == "external_cli")
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>();
    let usage = WorkerUsage::read(&state, &keys).await;

    // Probe off the async runtime — `model_loaded:` does a blocking HTTP call,
    // and quota readers scan bounded local CLI session logs.
    let map = tokio::task::spawn_blocking(move || {
        let off = worker_probe::off_snapshot();
        workers
            .into_iter()
            .map(|(k, w)| {
                let enabled = !off.is_disabled(&k);
                let (available, reason) =
                    WORKER_ROUTE_PROBE_CACHE.probe_availability(&k, &w.availability_check);
                let quota = if available && enabled && w.engine.label() == "external_cli" {
                    let count = usage.dispatches.get(&k).copied().unwrap_or(0);
                    Some(worker_quota::probe_worker_quota_nonblocking_with_bin(
                        &k,
                        worker_cli_bin(&w.engine),
                        count,
                    ))
                } else {
                    None
                };
                let mut resp =
                    WorkerResponse::from_entry(&k, &w, available, reason, enabled, quota);
                resp.starts_by_hour_24h = usage.starts.get(&k).copied();
                resp.settings_unreadable =
                    off.is_unreadable() && w.engine.label() == "external_cli";
                (k, resp)
            })
            .collect::<HashMap<_, _>>()
    })
    .await
    .unwrap_or_default();

    Json(map)
}

async fn get_worker(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
) -> Result<Json<WorkerResponse>, axum::http::StatusCode> {
    let worker = {
        let ac = state.agent_config.read().await;
        ac.workers.get(&key).cloned()
    }
    .ok_or(axum::http::StatusCode::NOT_FOUND)?;
    let usage = if worker.engine.label() == "external_cli" {
        WorkerUsage::read(&state, &[key.as_str()]).await
    } else {
        WorkerUsage::default()
    };

    let resp = tokio::task::spawn_blocking(move || {
        let off = worker_probe::off_snapshot();
        let enabled = !off.is_disabled(&key);
        let (available, reason) =
            WORKER_ROUTE_PROBE_CACHE.probe_availability(&key, &worker.availability_check);
        let quota = if available && enabled && worker.engine.label() == "external_cli" {
            let count = usage.dispatches.get(&key).copied().unwrap_or(0);
            Some(worker_quota::probe_worker_quota_nonblocking_with_bin(
                &key,
                worker_cli_bin(&worker.engine),
                count,
            ))
        } else {
            None
        };
        let mut resp = WorkerResponse::from_entry(&key, &worker, available, reason, enabled, quota);
        resp.starts_by_hour_24h = usage.starts.get(&key).copied();
        resp.settings_unreadable = off.is_unreadable() && worker.engine.label() == "external_cli";
        resp
    })
    .await
    .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(resp))
}

async fn put_worker(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    Json(worker): Json<WorkerPersona>,
) -> Result<Json<WorkerResponse>, axum::http::StatusCode> {
    let check = worker.availability_check.clone();
    let (available, reason) =
        tokio::task::spawn_blocking(move || worker_probe::probe_worker(&check))
            .await
            .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
    let enabled = !worker_probe::is_worker_disabled(&key);
    let response = WorkerResponse::from_entry(&key, &worker, available, reason, enabled, None);

    // Update in-memory config
    {
        let mut ac = state.agent_config.write().await;
        ac.workers.insert(key.clone(), worker);
        // Persist to disk
        let disk_config = agent_identity::AgentConfig {
            primary: {
                let p = state.persona.read().await;
                p.clone()
            },
            workers: ac.workers.clone(),
        };
        agent_identity::save_agent_config(&disk_config)
            .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    // Saving a worker under a key the owner deleted earlier brings it back.
    let _ = agent_identity::set_default_worker_removed(&key, false);
    WORKER_ROUTE_PROBE_CACHE.clear();

    tracing::info!(
        target: "permagentd::agent",
        "Worker '{}' updated: {}",
        key,
        response.display_name
    );

    Ok(Json(response))
}

async fn delete_worker(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
) -> Result<axum::http::StatusCode, axum::http::StatusCode> {
    let mut ac = state.agent_config.write().await;
    if !ac.workers.contains_key(&key) {
        return Err(axum::http::StatusCode::NOT_FOUND);
    }
    // Record the deletion FIRST. If the second write then fails, the worker
    // stays deleted from the owner's point of view (the merge will not re-add a
    // shipped default); the other order could bring it back.
    agent_identity::set_default_worker_removed(&key, true)
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
    let removed = ac.workers.remove(&key);

    let disk_config = agent_identity::AgentConfig {
        primary: {
            let p = state.persona.read().await;
            p.clone()
        },
        workers: ac.workers.clone(),
    };
    if agent_identity::save_agent_config(&disk_config).is_err() {
        // Nothing was removed on disk: put it back in memory and forget the record.
        if let Some(worker) = removed {
            ac.workers.insert(key.clone(), worker);
        }
        let _ = agent_identity::set_default_worker_removed(&key, false);
        return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }

    WORKER_ROUTE_PROBE_CACHE.clear();
    tracing::info!(target: "permagentd::agent", "Worker '{}' removed", key);
    Ok(axum::http::StatusCode::OK)
}

#[derive(Deserialize)]
struct SetEnabledBody {
    enabled: bool,
}

/// Turn an external CLI tool on or off. Persisted as a list of turned-off keys in
/// `config.yaml`; takes effect on the next dispatch. Work already running is not
/// touched. 404 for an unknown key, 400 for a worker that is not an external CLI.
async fn put_worker_enabled(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    Json(body): Json<SetEnabledBody>,
) -> Result<Json<WorkerResponse>, axum::http::StatusCode> {
    let worker = {
        let ac = state.agent_config.read().await;
        ac.workers.get(&key).cloned()
    }
    .ok_or(axum::http::StatusCode::NOT_FOUND)?;
    if worker.engine.label() != "external_cli" {
        return Err(axum::http::StatusCode::BAD_REQUEST);
    }
    let toggle_key = key.clone();
    tokio::task::spawn_blocking(move || {
        worker_probe::set_worker_enabled(&toggle_key, body.enabled)
    })
    .await
    .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|e| {
        tracing::warn!(target: "permagentd::agent", "Could not save worker '{}' setting: {}", key, e);
        axum::http::StatusCode::INTERNAL_SERVER_ERROR
    })?;
    WORKER_ROUTE_PROBE_CACHE.clear();
    tracing::info!(
        target: "permagentd::agent",
        "Worker '{}' turned {}",
        key,
        if body.enabled { "on" } else { "off" }
    );
    let enabled = body.enabled;
    let resp = tokio::task::spawn_blocking(move || {
        let (available, reason) = worker_probe::probe_worker(&worker.availability_check);
        WorkerResponse::from_entry(&key, &worker, available, reason, enabled, None)
    })
    .await
    .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(resp))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/agent/workers", get(list_workers))
        .route("/api/agent/workers/{key}", get(get_worker))
        .route("/api/agent/workers/{key}/enabled", put(put_worker_enabled))
        .route("/api/agent/workers/{key}", put(put_worker))
        .route("/api/agent/workers/{key}", delete(delete_worker))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use serial_test::serial;
    use tower::ServiceExt;

    async fn call(
        app: &Router,
        method: Method,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    async fn state_with_external(key: &str) -> Arc<AppState> {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let mut worker = WorkerPersona {
            first_name: "Route Test".to_string(),
            availability_check: "always".to_string(),
            ..Default::default()
        };
        worker.engine = agent_identity::WorkerEngineKind::ExternalCli {
            bin: "zz-route-test-cli".to_string(),
            args: vec!["{prompt}".to_string()],
        };
        state
            .agent_config
            .write()
            .await
            .workers
            .insert(key.to_string(), worker);
        state
    }

    #[tokio::test]
    async fn cli_launches_require_post_spawn_evidence_and_count_retries_by_time() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let now: chrono::DateTime<chrono::Utc> = "2026-03-01T01:02:03.456Z".parse().unwrap();
        let keys = ["a", "b", "idle", "a"];
        // A failed journal read cannot be projected as a quiet day.
        assert!(cli_starts(&pool, &keys, now).await.is_none());
        sqlx::query(
            "CREATE TABLE goal_attempts (
                worker_key TEXT, started_at TEXT, execution_kind TEXT,
                process_id INTEGER, finalized_at TEXT
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        // A hub without the activity migration should also report unknown.
        assert!(cli_starts(&pool, &keys, now).await.is_none());
        sqlx::query(
            "CREATE INDEX idx_goal_attempts_cli_starts ON goal_attempts(worker_key,started_at)
             WHERE execution_kind='external' AND process_id > 0
               AND started_at IS NOT NULL AND finalized_at IS NOT NULL",
        )
        .execute(&pool)
        .await
        .unwrap();
        let quiet = cli_starts(&pool, &keys, now).await.unwrap();
        assert_eq!(quiet["a"], [0; 24]);
        // Two separate attempts can have the same millisecond timestamp.
        // There is no dependency on current cards, archived flags or edits.
        sqlx::query(
            "INSERT INTO goal_attempts VALUES
             ('a','2026-02-28T01:02:03.456Z','external',1,'ok'),
             ('a','2026-02-28T01:02:03.457Z','external',2,'ok'),
             ('a','2026-03-01T00:02:03.456Z','external',3,'ok'),
             ('a','2026-03-01T00:02:03.457Z','external',4,'ok'),
             ('a','2026-03-01T01:02:03.456Z','external',5,'ok'),
             ('a','2026-03-01T01:02:03.456Z','external',6,'ok'),
             ('a','2026-03-01T01:02:03.457Z','external',7,'ok'),
             ('a','2026-03-01T01:00:00.000Z','external',NULL,'ok'),
             ('a','2026-03-01T01:00:00.000Z','external',0,'ok'),
             ('a','2026-03-01T01:00:00.000Z','external',8,NULL),
             ('a','2026-03-01T01:00:00.000Z','internal',9,'ok'),
             ('a','2026-03-01T01:00:00.000Z',NULL,10,'ok'),
             ('a',NULL,'external',11,'ok'),
             ('a','2026-03-01T01:00:00.badZ','external',12,'ok'),
             ('b','2026-03-01T01:00:00.000Z','external',13,'ok'),
             ('unknown','2026-03-01T01:00:00.000Z','external',14,'ok')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let starts = cli_starts(&pool, &keys, now).await.unwrap();
        let mut expected = [0; 24];
        expected[0] = 1;
        expected[22] = 1;
        expected[23] = 3;
        assert_eq!(starts["a"], expected);
        assert_eq!(starts["b"][23], 1);
        assert_eq!(starts["idle"], [0; 24]);
        assert_eq!(starts.len(), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn enabled_route_turns_a_tool_off_and_on_and_it_persists() {
        let key = "zz_route_cli";
        let state = state_with_external(key).await;
        let app = routes(state.clone());
        let uri = format!("/api/agent/workers/{key}/enabled");

        let (status, body) = call(
            &app,
            Method::PUT,
            &uri,
            Some(serde_json::json!({"enabled": false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["enabled"], false);
        // Persisted in config.yaml (read back through the global config, not memory).
        assert!(worker_probe::disabled_worker_keys().contains(&key.to_string()));
        assert!(worker_probe::is_worker_disabled(key));

        let (_, list) = call(&app, Method::GET, "/api/agent/workers", None).await;
        assert_eq!(list[key]["enabled"], false);
        let (detail_status, detail) = call(
            &app,
            Method::GET,
            &format!("/api/agent/workers/{key}"),
            None,
        )
        .await;
        assert_eq!(detail_status, StatusCode::OK);
        assert_eq!(
            list[key]["starts_by_hour_24h"],
            serde_json::json!(vec![0; 24])
        );
        assert_eq!(
            detail["starts_by_hour_24h"],
            list[key]["starts_by_hour_24h"]
        );
        assert!(detail["quota"].is_null());
        assert!(
            list[key]["quota"].is_null(),
            "no quota scan for a tool that is off"
        );

        let (status, body) = call(
            &app,
            Method::PUT,
            &uri,
            Some(serde_json::json!({"enabled": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["enabled"], true);
        assert!(!worker_probe::is_worker_disabled(key));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn enabled_route_is_404_for_unknown_and_400_for_non_cli_workers() {
        let state = state_with_external("zz_route_cli2").await;
        let internal_key = {
            let ac = state.agent_config.read().await;
            ac.workers
                .iter()
                .find(|(_, w)| w.engine.label() != "external_cli")
                .map(|(k, _)| k.clone())
        };
        let app = routes(state);
        let on = serde_json::json!({"enabled": false});
        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/agent/workers/zz_no_such_worker/enabled",
            Some(on.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let k = internal_key.expect("the default roster has an in-process worker");
        {
            let (status, _) = call(
                &app,
                Method::PUT,
                &format!("/api/agent/workers/{k}/enabled"),
                Some(on),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(!worker_probe::is_worker_disabled(&k));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleted_default_worker_stays_deleted_on_the_next_load() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let key = "cursor";
        // The shipped default is in the roster to begin with.
        assert!(agent_identity::load_agent_config()
            .workers
            .contains_key(key));
        state.agent_config.write().await.workers.insert(
            key.to_string(),
            agent_identity::default_roster()[key].clone(),
        );
        let app = routes(state.clone());
        let uri = format!("/api/agent/workers/{key}");

        let (status, _) = call(&app, Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !agent_identity::load_agent_config()
                .workers
                .contains_key(key),
            "the shipped default must not be merged back after the owner deleted it"
        );
        let (status, _) = call(&app, Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Saving it again brings it back.
        let persona = serde_json::to_value(&agent_identity::default_roster()[key]).unwrap();
        let (status, _) = call(&app, Method::PUT, &uri, Some(persona)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(agent_identity::load_agent_config()
            .workers
            .contains_key(key));
    }
}
