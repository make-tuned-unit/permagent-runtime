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
    extract::{Path, State},
    routing::{get, post},
    Extension, Json, Router,
};
use permagent::job_health::{self, FailureAcknowledgement, JobHealthDigest, Outcome};
use serde::Deserialize;
use std::sync::Arc;

use crate::middleware::auth::AuthPrincipal;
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
    failures: Vec<FailureAcknowledgement>,
}

fn matches_current_incidents(
    digest: &JobHealthDigest,
    requested: &[FailureAcknowledgement],
) -> bool {
    let current: std::collections::HashMap<_, _> = digest
        .jobs
        .iter()
        .filter(|row| row.outcome == Outcome::Failed)
        .filter_map(|row| {
            row.failure_id
                .as_ref()
                .map(|failure_id| (row.id.as_str(), failure_id.as_str()))
        })
        .collect();
    requested
        .iter()
        .all(|failure| current.get(failure.id.as_str()) == Some(&failure.failure_id.as_str()))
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
    if request.failures.is_empty()
        || request.failures.len() > 100
        || request.failures.iter().any(|failure| {
            failure.id.is_empty()
                || failure.id.len() > 256
                || failure.failure_id.len() != 64
                || !failure.failure_id.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "provide between 1 and 100 failures with bounded job ids and 64-character occurrence ids"
            })),
        ));
    }
    let mut requested_ids = std::collections::HashSet::new();
    if request
        .failures
        .iter()
        .any(|failure| !requested_ids.insert(failure.id.as_str()))
    {
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "each job may appear only once per acknowledgement request"
            })),
        ));
    }
    let scheduled = state.scheduler().list_scheduled_jobs().await;
    let digest = job_health::collect(&pool, &scheduled).await;
    if !matches_current_incidents(&digest, &request.failures) {
        return Err((
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "one or more failures changed or are no longer eligible; refresh Automate to review current incidents"
            })),
        ));
    }
    job_health::acknowledge_failures(&pool, &request.failures)
        .await
        .map_err(|_| {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failure acknowledgement could not be saved"})),
            )
        })?;
    Ok(Json(
        serde_json::json!({"ok": true, "acknowledged": request.failures.len()}),
    ))
}

#[derive(Deserialize)]
struct EffectRetry {
    revision: String,
}

async fn retry_effect(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    Path(id): Path<String>,
    Json(request): Json<EffectRetry>,
) -> Result<(axum::http::StatusCode, Json<serde_json::Value>), (axum::http::StatusCode, &'static str)>
{
    use axum::http::StatusCode;
    if id.is_empty()
        || id.len() > 256
        || request.revision.len() != 64
        || !request.revision.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "A valid effect id and retry revision are required.",
        ));
    }
    let principal = match &principal {
        AuthPrincipal::Master => "master",
        AuthPrincipal::Device(id) => id,
    };
    let pool = state.session_manager().pool_clone().await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Job health is unavailable.",
        )
    })?;
    match job_health::recovery::retry_note(&pool, &id, &request.revision, principal).await {
        Ok(true) => Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"status": "queued", "effect_id": id})),
        )),
        Ok(false) => Err((
            StatusCode::CONFLICT,
            "This effect changed or cannot be retried. Refresh Automate for its current status.",
        )),
        Err(error) => {
            tracing::error!(%error, "failed to queue the owner-requested note retry");
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "The retry could not be queued.",
            ))
        }
    }
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/job-health", get(job_health_digest))
        .route("/api/job-health/acknowledge", post(acknowledge_job_failure))
        .route(
            "/api/job-health/dead-letters/{id}/retry",
            post(retry_effect),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::job_health::{DeadLetters, ExpectedJob};

    fn digest(failure_id: Option<&str>) -> JobHealthDigest {
        JobHealthDigest {
            generated_at: String::new(),
            all_green: false,
            jobs: vec![ExpectedJob {
                id: "job-a".into(),
                label: "A".into(),
                cadence: "daily".into(),
                outcome: Outcome::Failed,
                last_run: Some("same timestamp".into()),
                last_success: None,
                failure_streak: 1,
                failure_id: failure_id.map(str::to_string),
                was_catch_up: false,
                detail: Some("failure".into()),
            }],
            dead_letters: DeadLetters::default(),
            acknowledged_failures: vec![],
        }
    }

    #[test]
    fn request_after_a_new_occurrence_renders_as_conflict_and_batch_is_atomic() {
        let old = FailureAcknowledgement {
            id: "job-a".into(),
            failure_id: "a".repeat(64),
        };
        let current = FailureAcknowledgement {
            id: "job-a".into(),
            failure_id: "b".repeat(64),
        };
        assert!(!matches_current_incidents(
            &digest(Some(&current.failure_id)),
            std::slice::from_ref(&old)
        ));
        assert!(matches_current_incidents(
            &digest(Some(&current.failure_id)),
            std::slice::from_ref(&current)
        ));
        let another = FailureAcknowledgement {
            id: "job-b".into(),
            failure_id: "c".repeat(64),
        };
        assert!(
            !matches_current_incidents(&digest(Some(&current.failure_id)), &[current, another]),
            "a mixed batch with one stale/non-current item is rejected before any insert"
        );
    }

    #[test]
    fn synthetic_or_unproven_failures_never_match_clear_requests() {
        let request = FailureAcknowledgement {
            id: "job-a".into(),
            failure_id: "d".repeat(64),
        };
        assert!(!matches_current_incidents(&digest(None), &[request]));
    }
}
