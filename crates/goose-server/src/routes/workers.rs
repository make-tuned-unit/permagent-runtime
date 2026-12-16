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
    /// Local-first usage/quota snapshot for external coding CLIs.
    #[serde(skip_serializing_if = "Option::is_none")]
    quota: Option<WorkerQuota>,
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
            quota,
        }
    }
}

async fn list_workers(State(state): State<Arc<AppState>>) -> Json<HashMap<String, WorkerResponse>> {
    let workers: Vec<(String, WorkerPersona)> = {
        let ac = state.agent_config.read().await;
        ac.workers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    let dispatches_24h = match state.session_manager().pool_clone().await {
        Ok(pool) => permagent::cards::recent_worker_dispatches_24h(&pool)
            .await
            .unwrap_or_default(),
        Err(_) => HashMap::new(),
    };

    // Probe off the async runtime — `model_loaded:` does a blocking HTTP call,
    // and quota readers scan bounded local CLI session logs.
    let map = tokio::task::spawn_blocking(move || {
        let disabled = worker_probe::disabled_worker_keys();
        workers
            .into_iter()
            .map(|(k, w)| {
                let enabled = !disabled.contains(&k);
                let (available, reason) = worker_probe::probe_worker(&w.availability_check);
                let quota = if available && enabled && w.engine.label() == "external_cli" {
                    let count = dispatches_24h.get(&k).copied().unwrap_or(0);
                    Some(worker_quota::probe_worker_quota(&k, count))
                } else {
                    None
                };
                let resp = WorkerResponse::from_entry(&k, &w, available, reason, enabled, quota);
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
    let dispatches_24h = match state.session_manager().pool_clone().await {
        Ok(pool) => permagent::cards::recent_worker_dispatches_24h(&pool)
            .await
            .unwrap_or_default(),
        Err(_) => HashMap::new(),
    };

    let resp = tokio::task::spawn_blocking(move || {
        let enabled = !worker_probe::is_worker_disabled(&key);
        let (available, reason) = worker_probe::probe_worker(&worker.availability_check);
        let quota = if available && enabled && worker.engine.label() == "external_cli" {
            let count = dispatches_24h.get(&key).copied().unwrap_or(0);
            Some(worker_quota::probe_worker_quota(&key, count))
        } else {
            None
        };
        WorkerResponse::from_entry(&key, &worker, available, reason, enabled, quota)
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
    if ac.workers.remove(&key).is_none() {
        return Err(axum::http::StatusCode::NOT_FOUND);
    }

    let disk_config = agent_identity::AgentConfig {
        primary: {
            let p = state.persona.read().await;
            p.clone()
        },
        workers: ac.workers.clone(),
    };
    agent_identity::save_agent_config(&disk_config)
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
    // Without this, the additive default-roster merge re-adds a shipped worker on the next load.
    agent_identity::set_default_worker_removed(&key, true)
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;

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
