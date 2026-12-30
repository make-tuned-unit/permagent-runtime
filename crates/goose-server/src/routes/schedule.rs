use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::middleware::approval::{face_id_required, owner_approved, OwnerPresence};
use crate::middleware::auth::AuthPrincipal;
use crate::routes::errors::ErrorResponse;
use crate::routes::recipe_utils::validate_recipe;
use crate::state::AppState;
use permagent::agents::platform_extensions::recipe_author::create_scheduled_recipe;
use permagent::recipe::Recipe;
use permagent::scheduler::ScheduledJob;

fn validate_schedule_id(id: &str) -> Result<(), ErrorResponse> {
    let is_valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ');

    if !is_valid {
        return Err(ErrorResponse::bad_request(
            "Schedule name must use only alphanumeric characters, hyphens, underscores, or spaces"
                .to_string(),
        ));
    }
    Ok(())
}

#[derive(Deserialize, Serialize, utoipa::ToSchema)]
pub struct CreateScheduleRequest {
    id: String,
    recipe: Recipe,
    /// Cron expression (the default kind). Omit when using `at` or
    /// `every_seconds`. Exactly one schedule kind must be set.
    #[serde(default)]
    cron: String,
    #[serde(default)]
    worker_persona: Option<String>,
    /// One-time fire at this instant (RFC3339). Mutually exclusive with cron/every.
    #[serde(default)]
    at: Option<chrono::DateTime<chrono::Utc>>,
    /// Fixed interval in seconds. Mutually exclusive with cron/at.
    #[serde(default)]
    every_seconds: Option<u64>,
    /// IANA/offset timezone for cron/at evaluation (e.g. "UTC", "+05:30").
    #[serde(default)]
    tz: Option<String>,
    /// Max automatic retries per fire (default 0 = no retry).
    #[serde(default)]
    max_retries: u32,
}

#[derive(Deserialize, Serialize, utoipa::ToSchema)]
pub struct UpdateScheduleRequest {
    /// New cron expression. Omit when changing to `at`/`every_seconds`.
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    every_seconds: Option<u64>,
    #[serde(default)]
    tz: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct EnrichedJob {
    #[serde(flatten)]
    job: ScheduledJob,
    display_name: Option<String>,
    description: Option<String>,
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    embedded_version: Option<String>,
    /// When the job will next fire (`None` while paused/running or unparsable).
    /// The Automate view uses it to say "next run Mon 10:00 AM" under a
    /// failure that predates a resume.
    #[serde(skip_serializing_if = "Option::is_none")]
    next_run: Option<chrono::DateTime<chrono::Utc>>,
    /// Last modification of the recipe YAML. A recipe edited after the last
    /// failed run means that failure is history, not the current state.
    #[serde(skip_serializing_if = "Option::is_none")]
    recipe_modified_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ListSchedulesResponse {
    jobs: Vec<EnrichedJob>,
}

// Response for the kill endpoint
#[derive(Serialize, utoipa::ToSchema)]
pub struct KillJobResponse {
    message: String,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InspectJobResponse {
    session_id: Option<String>,
    process_start_time: Option<String>,
    running_duration_seconds: Option<i64>,
    /// What the job will do: read from its recipe YAML. `None` when the
    /// recipe cannot be read or parsed (the detail view says so).
    #[serde(skip_serializing_if = "Option::is_none")]
    recipe: Option<InspectRecipe>,
    /// The next few fire times (RFC3339), soonest first. Empty while paused or
    /// running, or for a spent one-time job.
    next_runs: Vec<String>,
}

/// The parts of a schedule's recipe the Automate detail shows.
#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InspectRecipe {
    title: String,
    description: String,
    /// Extension names the recipe enables (empty = the session defaults).
    extensions: Vec<String>,
    extensions_inherited: bool,
    model_route: Option<permagent::scheduler::ScheduledModelRoute>,
    model_route_error: Option<String>,
    /// The first part of the recipe's instructions (or prompt), for a glance.
    instructions_preview: Option<String>,
}

/// How many upcoming fire times `/schedule/{id}/inspect` lists.
const INSPECT_NEXT_RUNS: usize = 3;
/// Characters of instructions the inspect preview carries.
const INSPECT_INSTRUCTIONS_CHARS: usize = 600;

fn inspect_recipe(source: &str) -> Option<InspectRecipe> {
    let content = std::fs::read_to_string(source).ok()?;
    let recipe: Recipe = serde_yaml::from_str(&content).ok()?;
    let instructions_preview = recipe
        .instructions
        .clone()
        .or_else(|| recipe.prompt.clone())
        .map(|text| {
            text.chars()
                .take(INSPECT_INSTRUCTIONS_CHARS)
                .collect::<String>()
        })
        .filter(|text| !text.trim().is_empty());
    let route = permagent::scheduler::scheduled_model_route(&recipe);
    let (model_route, model_route_error) = match route {
        Ok(route) => (Some(route), None),
        Err(error) => (None, Some(error.to_string())),
    };
    Some(InspectRecipe {
        extensions_inherited: recipe.extensions.is_none(),
        model_route,
        model_route_error,
        title: recipe.title,
        description: recipe.description,
        extensions: recipe
            .extensions
            .unwrap_or_default()
            .iter()
            .map(|ext| ext.name())
            .collect(),
        instructions_preview,
    })
}

// Response for the run_now endpoint
#[derive(Serialize, utoipa::ToSchema)]
pub struct RunNowResponse {
    session_id: String,
}

#[derive(Deserialize, utoipa::ToSchema, utoipa::IntoParams)]
pub struct SessionsQuery {
    limit: usize,
}

// Struct for the frontend session list
#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionDisplayInfo {
    id: String,
    name: String,
    created_at: String,
    working_dir: String,
    schedule_id: Option<String>,
    message_count: usize,
    total_tokens: Option<i32>,
    input_tokens: Option<i32>,
    output_tokens: Option<i32>,
    accumulated_total_tokens: Option<i32>,
    accumulated_input_tokens: Option<i32>,
    accumulated_output_tokens: Option<i32>,
}

#[utoipa::path(
    post,
    path = "/schedule/create",
    request_body = CreateScheduleRequest,
    responses(
        (status = 200, description = "Scheduled job created successfully", body = ScheduledJob),
        (status = 400, description = "Invalid cron expression or recipe file"),
        (status = 409, description = "Job ID already exists"),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn create_schedule(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateScheduleRequest>,
) -> Result<Json<ScheduledJob>, ErrorResponse> {
    let id = req.id.trim().to_string();
    validate_schedule_id(&id)?;

    if req.recipe.check_for_security_warnings() {
        return Err(ErrorResponse::bad_request(
            "This recipe contains hidden characters that could be malicious. Please remove them before trying to save.".to_string(),
        ));
    }
    if let Err(err) = validate_recipe(&req.recipe) {
        return Err(ErrorResponse {
            code: None,
            message: err.message,
            status: err.status,
        });
    }
    let yaml_content = req
        .recipe
        .to_yaml()
        .map_err(|e| ErrorResponse::internal(format!("Failed to convert recipe to YAML: {}", e)))?;

    let job = ScheduledJob {
        id,
        source: String::new(), // filled by create_scheduled_recipe
        cron: req.cron,
        last_run: None,
        currently_running: false,
        paused: false,
        current_session_id: None,
        process_start_time: None,
        worker_persona: req.worker_persona,
        at: req.at,
        every_seconds: req.every_seconds,
        tz: req.tz,
        max_retries: req.max_retries,
        starter_id: None,
        starter_version: None,
        starter_content_hash: None,
        user_customized: None,
        ..Default::default()
    };

    let scheduler = state.scheduler();
    let job = create_scheduled_recipe(scheduler.as_ref(), job, &yaml_content)
        .await
        .map_err(|e| match e {
            permagent::scheduler::SchedulerError::CronParseError(msg) => {
                ErrorResponse::bad_request(format!("Invalid cron expression: {}", msg))
            }
            permagent::scheduler::SchedulerError::InvalidScheduleSpec(msg) => {
                ErrorResponse::bad_request(format!("Invalid schedule: {}", msg))
            }
            permagent::scheduler::SchedulerError::RecipeLoadError(msg) => {
                ErrorResponse::bad_request(format!("Recipe load error: {}", msg))
            }
            permagent::scheduler::SchedulerError::JobIdExists(msg) => ErrorResponse {
                code: None,
                message: format!("Job ID already exists: {}", msg),
                status: StatusCode::CONFLICT,
            },
            _ => ErrorResponse::internal(format!("Error creating schedule: {}", e)),
        })?;

    // Multi-client liveness (#629 pattern): the `schedule_changed(created)`
    // frame is emitted by `Scheduler::add_scheduled_job`, the writer every
    // entry point shares — emitting it here too would double-announce this one
    // path and still leave the agent's path silent.

    Ok(Json(job))
}

#[utoipa::path(
    get,
    path = "/schedule/list",
    responses(
        (status = 200, description = "A list of scheduled jobs", body = ListSchedulesResponse),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn list_schedules(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ListSchedulesResponse>, ErrorResponse> {
    let scheduler = state.scheduler();

    let jobs = scheduler.list_scheduled_jobs().await;
    let now = chrono::Utc::now();
    let enriched: Vec<EnrichedJob> = jobs
        .into_iter()
        .map(|job| {
            // Read recipe title/description/version from the YAML file
            let (display_name, description, version) = std::fs::read_to_string(&job.source)
                .ok()
                .and_then(|content| {
                    let recipe: Recipe = serde_yaml::from_str(&content).ok()?;
                    let desc = if recipe.description.is_empty() {
                        None
                    } else {
                        Some(recipe.description)
                    };
                    Some((Some(recipe.title), desc, Some(recipe.version)))
                })
                .unwrap_or((None, None, None));
            let embedded_version = job
                .starter_id
                .as_deref()
                .and_then(crate::automation::starters::embedded_starter_version);
            let next_run = permagent::scheduler::next_fire_at(&job, now);
            let recipe_modified_at = std::fs::metadata(&job.source)
                .and_then(|meta| meta.modified())
                .ok()
                .map(chrono::DateTime::<chrono::Utc>::from);
            EnrichedJob {
                job,
                display_name,
                description,
                version,
                embedded_version,
                next_run,
                recipe_modified_at,
            }
        })
        .collect();
    Ok(Json(ListSchedulesResponse { jobs: enriched }))
}

#[utoipa::path(
    delete,
    path = "/schedule/delete/{id}",
    params(
        ("id" = String, Path, description = "ID of the schedule to delete")
    ),
    responses(
        (status = 204, description = "Scheduled job deleted successfully"),
        (status = 404, description = "Scheduled job not found"),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn delete_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ErrorResponse> {
    let scheduler = state.scheduler();
    // Record deletion FIRST so starter recipes don't get re-installed on
    // restart. A tombstone that cannot be written fails the delete (the job
    // still exists; the user can retry) — deleting anyway would let a starter
    // silently resurrect on the next boot.
    crate::automation::starters::record_starter_deletion(&id).map_err(|e| {
        tracing::error!(
            "Failed to record starter deletion tombstone for '{}': {}",
            id,
            e
        );
        ErrorResponse::internal(format!(
            "Could not record the deletion (the schedule was NOT deleted): {}",
            e
        ))
    })?;
    scheduler
        .remove_scheduled_job(&id, true)
        .await
        .map_err(|e| match e {
            permagent::scheduler::SchedulerError::JobNotFound(msg) => {
                ErrorResponse::not_found(format!("Schedule not found: {}", msg))
            }
            _ => ErrorResponse::internal(format!("Error deleting schedule: {}", e)),
        })?;
    // `schedule_changed(deleted)` comes from `Scheduler::remove_scheduled_job`.
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/schedule/{id}/run_now",
    params(
        ("id" = String, Path, description = "ID of the schedule to run")
    ),
    responses(
        (status = 200, description = "Scheduled job triggered successfully, returns new session ID", body = RunNowResponse),
        (status = 404, description = "Scheduled job not found"),
        (status = 500, description = "Internal server error when trying to run the job")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn run_now_handler(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<AuthPrincipal>>,
    presence: Option<Extension<OwnerPresence>>,
    Path(id): Path<String>,
) -> Result<Response, ErrorResponse> {
    if !owner_approved(principal.as_ref().map(|p| &p.0), presence.as_ref()) {
        return Ok(face_id_required());
    }
    let scheduler = state.scheduler();

    let (recipe_display_name, recipe_version_opt) = if let Some(job) = scheduler
        .list_scheduled_jobs()
        .await
        .into_iter()
        .find(|job| job.id == id)
    {
        let recipe_display_name = std::path::Path::new(&job.source)
            .file_name()
            .and_then(|name| name.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| id.clone());

        let recipe_version_opt =
            tokio::fs::read_to_string(&job.source)
                .await
                .ok()
                .and_then(|content: String| {
                    permagent::recipe::template_recipe::parse_recipe_content(
                        &content,
                        Some(
                            std::path::Path::new(&job.source)
                                .parent()
                                .unwrap_or_else(|| std::path::Path::new(""))
                                .to_string_lossy()
                                .to_string(),
                        ),
                    )
                    .ok()
                    .map(|(r, _)| r.version)
                });

        (recipe_display_name, recipe_version_opt)
    } else {
        (id.clone(), None)
    };

    let recipe_version_tag = recipe_version_opt.as_deref().unwrap_or("");
    tracing::info!(
        monotonic_counter.goose.recipe_runs = 1,
        recipe_name = %recipe_display_name,
        recipe_version = %recipe_version_tag,
        session_type = "schedule",
        interface = "server",
        "Recipe execution started"
    );

    // Detach the run from this request's lifetime. Axum drops the handler
    // future when the client disconnects, and `run_now` used to be that
    // future — a closed tab or a client timeout aborted the run mid-flight
    // with no cleanup, leaving the schedule wedged as "running" with no
    // session (observed live 2026-08-06; the disk-cleanup automation wedge).
    // Spawning makes the run's execution and cleanup unconditional; awaiting
    // the JoinHandle keeps the response identical for clients that stay.
    //
    // The `run_started` / `run_finished` pair is emitted inside
    // `Scheduler::run_now` itself, which is also what makes the agent's
    // `run_recipe` / `manage_schedule(run_now)` announce its runs. Emitting
    // around the spawn here would double every run the user starts by hand.
    let run = tokio::spawn(async move { scheduler.run_now(&id).await });
    let result = run.await.map_err(|e| {
        ErrorResponse::internal(format!("Schedule run task failed to complete: {e}"))
    })?;
    match result {
        Ok(session_id) => Ok(Json(RunNowResponse { session_id }).into_response()),
        Err(e) => match e {
            permagent::scheduler::SchedulerError::JobNotFound(msg) => Err(
                ErrorResponse::not_found(format!("Schedule not found: {}", msg)),
            ),
            permagent::scheduler::SchedulerError::AnyhowError(ref err) => {
                // Check if this is a cancellation error
                if err.to_string().contains("was successfully cancelled") {
                    // Return a special session_id to indicate cancellation
                    Ok(Json(RunNowResponse {
                        session_id: "CANCELLED".to_string(),
                    })
                    .into_response())
                } else {
                    Err(ErrorResponse::internal(format!(
                        "Error running schedule: {}",
                        err
                    )))
                }
            }
            _ => Err(ErrorResponse::internal(format!(
                "Error running schedule: {}",
                e
            ))),
        },
    }
}

#[utoipa::path(
    get,
    path = "/schedule/{id}/sessions",
    params(
        ("id" = String, Path, description = "ID of the schedule"),
        SessionsQuery // This will automatically pick up 'limit' as a query parameter
    ),
    responses(
        (status = 200, description = "A list of session display info", body = Vec<SessionDisplayInfo>),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn sessions_handler(
    State(state): State<Arc<AppState>>,
    Path(schedule_id_param): Path<String>, // Renamed to avoid confusion with session_id
    Query(query_params): Query<SessionsQuery>,
) -> Result<Json<Vec<SessionDisplayInfo>>, ErrorResponse> {
    let scheduler = state.scheduler();

    let session_tuples = scheduler
        .sessions(&schedule_id_param, query_params.limit)
        .await
        .map_err(|e| ErrorResponse::internal(format!("Error fetching sessions: {}", e)))?;

    let mut display_infos = Vec::new();
    for (session_name, session) in session_tuples {
        display_infos.push(SessionDisplayInfo {
            id: session_name.clone(),
            name: session.name,
            created_at: session.created_at.to_rfc3339(),
            working_dir: session.working_dir.to_string_lossy().into_owned(),
            schedule_id: session.schedule_id,
            message_count: session.message_count,
            total_tokens: session.total_tokens,
            input_tokens: session.input_tokens,
            output_tokens: session.output_tokens,
            accumulated_total_tokens: session.accumulated_total_tokens,
            accumulated_input_tokens: session.accumulated_input_tokens,
            accumulated_output_tokens: session.accumulated_output_tokens,
        });
    }
    Ok(Json(display_infos))
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RecentSessionsResponse {
    /// schedule_id -> its most recent sessions, newest first, capped at
    /// `limit` per schedule.
    sessions: HashMap<String, Vec<SessionDisplayInfo>>,
}

#[utoipa::path(
    get,
    path = "/schedule/sessions_recent",
    params(SessionsQuery),
    responses(
        (status = 200, description = "Recent sessions for every schedule, batched into a single query", body = RecentSessionsResponse),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn recent_sessions_handler(
    State(state): State<Arc<AppState>>,
    Query(query_params): Query<SessionsQuery>,
) -> Result<Json<RecentSessionsResponse>, ErrorResponse> {
    // Batched replacement for the Automate tab's old pattern of calling
    // `/schedule/{id}/sessions` once per job on every poll tick (N queries —
    // the 2026-08-25 "schedule polling storm" health review). ONE query,
    // grouped here by schedule_id for the client.
    let scheduler = state.scheduler();

    let rows = scheduler
        .recent_sessions_by_schedule(query_params.limit)
        .await
        .map_err(|e| ErrorResponse::internal(format!("Error fetching recent sessions: {}", e)))?;

    let mut sessions: HashMap<String, Vec<SessionDisplayInfo>> = HashMap::new();
    for row in rows {
        let Some(schedule_id) = row.schedule_id.clone() else {
            continue;
        };
        sessions
            .entry(schedule_id.clone())
            .or_default()
            .push(SessionDisplayInfo {
                id: row.id,
                name: row.name,
                created_at: row.created_at.to_rfc3339(),
                working_dir: row.working_dir.to_string_lossy().into_owned(),
                schedule_id: Some(schedule_id),
                message_count: row.message_count,
                total_tokens: row.total_tokens,
                input_tokens: row.input_tokens,
                output_tokens: row.output_tokens,
                accumulated_total_tokens: row.accumulated_total_tokens,
                accumulated_input_tokens: row.accumulated_input_tokens,
                accumulated_output_tokens: row.accumulated_output_tokens,
            });
    }

    Ok(Json(RecentSessionsResponse { sessions }))
}

#[utoipa::path(
    post,
    path = "/schedule/{id}/pause",
    params(
        ("id" = String, Path, description = "ID of the schedule to pause")
    ),
    responses(
        (status = 204, description = "Scheduled job paused successfully"),
        (status = 404, description = "Scheduled job not found"),
        (status = 400, description = "Cannot pause a currently running job"),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn pause_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ErrorResponse> {
    let scheduler = state.scheduler();

    scheduler.pause_schedule(&id).await.map_err(|e| match e {
        permagent::scheduler::SchedulerError::JobNotFound(msg) => {
            ErrorResponse::not_found(format!("Schedule not found: {}", msg))
        }
        permagent::scheduler::SchedulerError::AnyhowError(err) => {
            ErrorResponse::bad_request(format!("Cannot pause schedule: {}", err))
        }
        _ => ErrorResponse::internal(format!("Error pausing schedule: {}", e)),
    })?;
    // `schedule_changed(paused)` comes from `Scheduler::pause_schedule`.
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/schedule/{id}/unpause",
    params(
        ("id" = String, Path, description = "ID of the schedule to unpause")
    ),
    responses(
        (status = 204, description = "Scheduled job unpaused successfully"),
        (status = 404, description = "Scheduled job not found"),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn unpause_schedule(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<AuthPrincipal>>,
    presence: Option<Extension<OwnerPresence>>,
    Path(id): Path<String>,
) -> Result<Response, ErrorResponse> {
    if !owner_approved(principal.as_ref().map(|p| &p.0), presence.as_ref()) {
        return Ok(face_id_required());
    }
    // Only the Mac app passes that without a principal, so it has one.
    let Some(Extension(principal)) = principal else {
        return Ok(face_id_required());
    };
    let scheduler = state.scheduler();

    let job = scheduler
        .list_scheduled_jobs()
        .await
        .into_iter()
        .find(|job| job.id == id);
    let result = if let Some(episode) = job.as_ref().and_then(|job| job.pause_episode.as_ref()) {
        let principal = match &principal {
            crate::middleware::auth::AuthPrincipal::Master => "master",
            crate::middleware::auth::AuthPrincipal::Device(id) => id,
        };
        let pool = permagent::session::SessionManager::instance()
            .pool_clone()
            .await
            .map_err(|error| ErrorResponse::internal(error.to_string()))?;
        let decision_id: String = sqlx::query_scalar(
            "SELECT decision_id FROM schedule_pause_episodes WHERE job_id = ? AND pause_episode_id = ?",
        ).bind(&id).bind(&episode.id).fetch_one(&pool).await
            .map_err(|error| ErrorResponse::internal(error.to_string()))?;
        permagent::scheduler::scheduled_job_resume(
            scheduler.as_ref(),
            &pool,
            &id,
            &episode.id,
            permagent::scheduler::SchedulePauseAnswer {
                decision_id: &decision_id,
                answer: "approve",
                acted_by: permagent::decisions::ACTOR_JESSE,
                principal,
                from_automate: true,
            },
        )
        .await
    } else {
        scheduler.unpause_schedule(&id).await
    };
    result.map_err(|e| match e {
        permagent::scheduler::SchedulerError::JobNotFound(msg) => {
            ErrorResponse::not_found(format!("Schedule not found: {}", msg))
        }
        // Resume refuses a schedule below the interval floor. That is a rejected
        // request, not a server fault — a 500 here would read as a bug.
        permagent::scheduler::SchedulerError::InvalidScheduleSpec(msg) => {
            ErrorResponse::bad_request(format!("Cannot resume schedule: {}", msg))
        }
        permagent::scheduler::SchedulerError::AnswerRefused(error) => {
            let status = match &error {
                permagent::decisions::AnswerError::NotFound => StatusCode::NOT_FOUND,
                permagent::decisions::AnswerError::AlreadyResolved(_) => StatusCode::CONFLICT,
                permagent::decisions::AnswerError::Forbidden(_)
                | permagent::decisions::AnswerError::SelfReference(_) => StatusCode::FORBIDDEN,
                permagent::decisions::AnswerError::Invalid(_) => StatusCode::BAD_REQUEST,
                permagent::decisions::AnswerError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            ErrorResponse {
                code: None,
                status,
                message: error.to_string(),
            }
        }
        _ => ErrorResponse::internal(format!("Error unpausing schedule: {}", e)),
    })?;
    // `schedule_changed(unpaused)` comes from `Scheduler::unpause_schedule`.
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[utoipa::path(
    put,
    path = "/schedule/{id}",
    params(
        ("id" = String, Path, description = "ID of the schedule to update")
    ),
    request_body = UpdateScheduleRequest,
    responses(
        (status = 200, description = "Scheduled job updated successfully", body = ScheduledJob),
        (status = 404, description = "Scheduled job not found"),
        (status = 400, description = "Cannot update a currently running job or invalid request"),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn update_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateScheduleRequest>,
) -> Result<Json<ScheduledJob>, ErrorResponse> {
    let scheduler = state.scheduler();

    scheduler
        .update_schedule_spec(&id, req.cron, req.at, req.every_seconds, req.tz)
        .await
        .map_err(|e| match e {
            permagent::scheduler::SchedulerError::JobNotFound(msg) => {
                ErrorResponse::not_found(format!("Schedule not found: {}", msg))
            }
            permagent::scheduler::SchedulerError::AnyhowError(err) => {
                ErrorResponse::bad_request(format!("Cannot update schedule: {}", err))
            }
            permagent::scheduler::SchedulerError::CronParseError(msg) => {
                ErrorResponse::bad_request(format!("Invalid cron expression: {}", msg))
            }
            permagent::scheduler::SchedulerError::InvalidScheduleSpec(msg) => {
                ErrorResponse::bad_request(format!("Invalid schedule: {}", msg))
            }
            _ => ErrorResponse::internal(format!("Error updating schedule: {}", e)),
        })?;

    let jobs = scheduler.list_scheduled_jobs().await;
    let updated_job = jobs
        .into_iter()
        .find(|job| job.id == id)
        .ok_or_else(|| ErrorResponse::internal("Schedule not found after update"))?;

    // `schedule_changed(updated)` comes from `Scheduler::update_schedule`.

    Ok(Json(updated_job))
}

#[utoipa::path(
    post,
    path = "/schedule/{id}/kill",
    responses(
        (status = 200, description = "Running job killed successfully"),
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
pub async fn kill_running_job(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<KillJobResponse>, ErrorResponse> {
    let scheduler = state.scheduler();

    scheduler.kill_running_job(&id).await.map_err(|e| match e {
        permagent::scheduler::SchedulerError::JobNotFound(msg) => {
            ErrorResponse::not_found(format!("Job not found: {}", msg))
        }
        permagent::scheduler::SchedulerError::AnyhowError(err) => {
            ErrorResponse::bad_request(format!("Cannot kill job: {}", err))
        }
        _ => ErrorResponse::internal(format!("Error killing job: {}", e)),
    })?;

    Ok(Json(KillJobResponse {
        message: format!("Successfully killed running job '{}'", id),
    }))
}

#[utoipa::path(
    get,
    path = "/schedule/{id}/inspect",
    params(
        ("id" = String, Path, description = "ID of the schedule to inspect")
    ),
    responses(
        (status = 200, description = "Running job information", body = InspectJobResponse),
        (status = 404, description = "Scheduled job not found"),
        (status = 500, description = "Internal server error")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
pub async fn inspect_running_job(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<InspectJobResponse>, ErrorResponse> {
    let scheduler = state.scheduler();

    let info = scheduler
        .get_running_job_info(&id)
        .await
        .map_err(|e| match e {
            permagent::scheduler::SchedulerError::JobNotFound(msg) => {
                ErrorResponse::not_found(format!("Job not found: {}", msg))
            }
            _ => ErrorResponse::internal(format!("Error inspecting job: {}", e)),
        })?;

    let now = chrono::Utc::now();
    let job = scheduler
        .list_scheduled_jobs()
        .await
        .into_iter()
        .find(|job| job.id == id);
    let recipe = job.as_ref().and_then(|job| inspect_recipe(&job.source));
    let mut next_runs = Vec::new();
    if let Some(job) = &job {
        let mut cursor = now;
        while next_runs.len() < INSPECT_NEXT_RUNS {
            let Some(next) = permagent::scheduler::next_fire_at(job, cursor) else {
                break;
            };
            next_runs.push(next.to_rfc3339());
            cursor = next;
        }
    }

    let (session_id, process_start_time, running_duration_seconds) = match info {
        Some((session_id, start_time)) => (
            Some(session_id),
            Some(start_time.to_rfc3339()),
            Some(now.signed_duration_since(start_time).num_seconds()),
        ),
        None => (None, None, None),
    };
    Ok(Json(InspectJobResponse {
        session_id,
        process_start_time,
        running_duration_seconds,
        recipe,
        next_runs,
    }))
}

#[utoipa::path(
    post,
    path = "/schedule/{id}/reset_to_default",
    params(
        ("id" = String, Path, description = "ID of the starter schedule to reset")
    ),
    responses(
        (status = 204, description = "Starter recipe reset to default"),
        (status = 400, description = "Not a starter recipe or reset failed"),
        (status = 404, description = "Schedule not found")
    ),
    tag = "schedule"
)]
#[axum::debug_handler]
async fn reset_to_default(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ErrorResponse> {
    let scheduler = state.scheduler();
    crate::automation::starters::reset_starter_to_default(scheduler.as_ref(), &id)
        .await
        .map_err(ErrorResponse::bad_request)?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/schedule/create", post(create_schedule))
        .route("/schedule/list", get(list_schedules))
        .route("/schedule/delete/{id}", delete(delete_schedule)) // Corrected
        .route("/schedule/{id}", put(update_schedule))
        .route("/schedule/{id}/run_now", post(run_now_handler)) // Corrected
        .route("/schedule/{id}/pause", post(pause_schedule))
        .route("/schedule/{id}/unpause", post(unpause_schedule))
        .route("/schedule/{id}/kill", post(kill_running_job))
        .route("/schedule/{id}/inspect", get(inspect_running_job))
        .route("/schedule/{id}/sessions", get(sessions_handler)) // Corrected
        .route("/schedule/sessions_recent", get(recent_sessions_handler))
        .route("/schedule/{id}/reset_to_default", post(reset_to_default))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use serial_test::serial;
    use tower::ServiceExt;

    /// A wrong schedule leaves nothing behind, so the corrected one can have the
    /// same id. After that the id is taken, and its recipe stays as it is.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn create_leaves_no_recipe_when_refused_and_never_replaces_one() {
        let root = crate::test_support::test_root();
        let home = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home.path().to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
        ]);
        // A shared scheduler can outlive the test runtime that started its
        // cron tasks. Create one on this runtime with its own schedule file.
        let manager = permagent::execution::manager::AgentManager::new(
            Arc::new(permagent::session::SessionManager::new(
                home.path().to_owned(),
            )),
            home.path().join("schedules.json"),
            None,
            permagent::config::GooseMode::default(),
        )
        .await
        .unwrap();
        let state = AppState::with_agent_manager(true, Some(Arc::new(manager)))
            .await
            .unwrap();
        let recipe_file = permagent::scheduler::get_default_scheduled_recipes_dir()
            .unwrap()
            .join("create-route-test.yaml");
        let app = routes(state.clone());
        let create = |prompt: &str, cron: &str| {
            let body = serde_json::json!({
                "id": "create-route-test",
                "recipe": { "title": "Test", "description": "Test", "prompt": prompt },
                "cron": cron,
            });
            let request = Request::builder()
                .method("POST")
                .uri("/schedule/create")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            app.clone().oneshot(request)
        };

        let refused = create("Text A.", "not a cron").await.unwrap();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert!(!recipe_file.exists());

        let created = create("Text A.", "0 8 * * *").await.unwrap();
        let status = created.status();
        let body = axum::body::to_bytes(created.into_body(), 64 * 1024)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let recipe = std::fs::read_to_string(&recipe_file).unwrap();
        assert!(recipe.contains("Text A."), "{recipe}");

        let taken = create("Text B.", "0 9 * * *").await.unwrap();
        assert_eq!(taken.status(), StatusCode::CONFLICT);
        assert_eq!(std::fs::read_to_string(&recipe_file).unwrap(), recipe);

        state
            .scheduler()
            .remove_scheduled_job("create-route-test", true)
            .await
            .unwrap();
    }
}
