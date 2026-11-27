//! `GET /api/job-health` — the daily digest's data source.
//!
//! One endpoint, one job: hand back the table of everything the runtime has
//! promised to do on a cadence, with what actually happened to each. It is the
//! answer to "is anything quietly not working", and it answers even when the
//! answer is "no" — see `permagent::job_health` for why a green report still
//! has to be a report.
//!
//! Rendering is not here. The notification and UI layers decide what a row
//! looks like; this returns the truth table they render.

use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use permagent::job_health::{self, JobHealthDigest};
use serde::Deserialize;
use std::sync::Arc;

use crate::state::AppState;

async fn job_health_digest(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let Ok(pool) = state.session_manager().pool_clone().await else {
        // Honest failure: an empty table would read as "everything is fine".
        return Json(serde_json::json!({
            "error": "the runtime database is not available, so job health is unknown",
        }));
    };
    let scheduled = state.scheduler().list_scheduled_jobs().await;
    let digest: JobHealthDigest = job_health::collect(&pool, &scheduled).await;
    Json(serde_json::to_value(&digest).unwrap_or_else(
        |e| serde_json::json!({ "error": format!("job health could not be encoded: {e}") }),
    ))
}

#[derive(Deserialize)]
struct AcknowledgeRequest {
    id: String,
    failure_at: String,
}

async fn acknowledge_job_failure(
    State(state): State<Arc<AppState>>,
    Json(request): Json<AcknowledgeRequest>,
) -> Result<Json<serde_json::Value>, (axum::http::StatusCode, Json<serde_json::Value>)> {
    let pool = state.session_manager().pool_clone().await.map_err(|_| {
        (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "runtime database unavailable"})),
        )
    })?;
    let scheduled = state.scheduler().list_scheduled_jobs().await;
    let digest = job_health::collect(&pool, &scheduled).await;
    let observed = if request.id == "dead-letters" {
        digest.dead_letters.failure_fingerprint.as_deref()
    } else {
        digest
            .jobs
            .iter()
            .find(|row| row.id == request.id)
            .filter(|row| {
                matches!(
                    row.outcome,
                    permagent::job_health::Outcome::Failed | permagent::job_health::Outcome::Missed
                )
            })
            .and_then(|row| row.last_run.as_deref())
    };
    if observed != Some(request.failure_at.as_str()) {
        return Err((
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "that failure is no longer current; refresh Automate to review the latest state"
            })),
        ));
    }
    job_health::acknowledge_failure(&pool, &request.id, &request.failure_at)
        .await
        .map_err(|_| {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failure acknowledgement could not be saved"})),
            )
        })?;
    Ok(Json(serde_json::json!({"ok": true})))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/job-health", get(job_health_digest))
        .route("/api/job-health/acknowledge", post(acknowledge_job_failure))
        .with_state(state)
}
