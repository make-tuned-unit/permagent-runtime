use crate::routes::errors::ErrorResponse;
use crate::routes::recipe_utils::{apply_recipe_to_agent, build_recipe_with_parameter_values};
use crate::state::AppState;
use axum::extract::{DefaultBodyLimit, State};
use axum::routing::post;
use axum::{
    extract::Path,
    http::StatusCode,
    routing::{delete, get, put},
    Json, Router,
};
use permagent::agents::ExtensionConfig;
use permagent::recipe::Recipe;
use permagent::session::session_manager::{SessionInsights, SessionType};
use permagent::session::{EnabledExtensionsState, ParentSessionCost, Session, SessionSummary};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionListResponse {
    /// List of available session summaries (lean LIST projection — see SessionSummary)
    sessions: Vec<SessionSummary>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionNameRequest {
    /// Updated name for the session (max 200 characters)
    name: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionUserRecipeValuesRequest {
    /// Recipe parameter values entered by the user
    user_recipe_values: HashMap<String, String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UpdateSessionUserRecipeValuesResponse {
    recipe: Recipe,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImportSessionRequest {
    json: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ForkRequest {
    timestamp: Option<i64>,
    truncate: bool,
    copy: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ForkResponse {
    session_id: String,
}

const MAX_NAME_LENGTH: usize = 200;

/// `GET /api/sessions?types=user,scheduled,sub_agent` — opt-in session types.
/// Absent, the list is User + Scheduled, exactly as before.
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct ListSessionsQuery {
    /// Comma-separated session types (`user`, `scheduled`, `sub_agent`, …).
    /// `subagent` is accepted for `sub_agent`. Unknown names are a 400, so a
    /// typo cannot silently fall back to the default list.
    types: Option<String>,
}

/// Parse `?types=`. `Ok(None)` means "not given" (use the default list).
fn parse_session_types(raw: Option<&str>) -> Result<Option<Vec<SessionType>>, StatusCode> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else {
        return Ok(None);
    };
    let mut types = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let canonical = match part.to_ascii_lowercase().as_str() {
            "subagent" => "sub_agent".to_string(),
            other => other.to_string(),
        };
        let t: SessionType = canonical.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
        if !types.contains(&t) {
            types.push(t);
        }
    }
    Ok(Some(types))
}

#[utoipa::path(
    get,
    path = "/sessions",
    params(
        ("types" = Option<String>, Query, description = "Comma-separated session types to list (default: user,scheduled)")
    ),
    responses(
        (status = 200, description = "List of available sessions retrieved successfully", body = SessionListResponse),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn list_sessions(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<ListSessionsQuery>,
) -> Result<axum::response::Response, StatusCode> {
    use axum::response::IntoResponse;

    let types = parse_session_types(params.types.as_deref())?;

    // #341 instrumentation: split backend wall-time into fetch (query + per-row
    // deserialize, itself split into pool-acquire/SQL-exec in session_manager)
    // vs. response serialization, and record payload size. PR #340 falsified the
    // DB-layer hypotheses for the 2-5.6s list latency; these logs prove on every
    // real load that the daemon path is ms-scale and the seconds are client-side.
    let fetch_start = std::time::Instant::now();
    let manager = state.session_manager();
    let sessions = match types.as_deref() {
        Some(types) => manager.list_session_summaries_of_types(types).await,
        None => manager.list_session_summaries().await,
    }
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let fetch_ms = fetch_start.elapsed().as_secs_f64() * 1000.0;
    let session_count = sessions.len();

    let ser_start = std::time::Instant::now();
    let body = serde_json::to_vec(&SessionListResponse { sessions })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let ser_ms = ser_start.elapsed().as_secs_f64() * 1000.0;
    let payload_bytes = body.len();

    tracing::info!(
        target: "session_perf",
        session_count,
        fetch_ms,
        ser_ms,
        payload_bytes,
        "GET /sessions: fetch + serialize timing"
    );

    Ok((
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response())
}

#[utoipa::path(
    get,
    path = "/sessions/{session_id}",
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "Session history retrieved successfully", body = Session),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 404, description = "Session not found"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn get_session(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Json<Session>, StatusCode> {
    let session = state
        .session_manager()
        .get_session(&session_id, true)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;

    Ok(Json(session))
}

#[utoipa::path(
    get,
    path = "/sessions/{session_id}/cost",
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "Parent cost rollup (own + direct children)", body = ParentSessionCost),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 404, description = "Session not found"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn get_session_cost(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Json<ParentSessionCost>, StatusCode> {
    // Confirm the session exists so a missing id is 404 rather than an empty rollup.
    state
        .session_manager()
        .get_session(&session_id, false)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;

    let rollup = state
        .session_manager()
        .cost_by_parent_session(&session_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(rollup))
}

#[utoipa::path(
    get,
    path = "/sessions/insights",
    responses(
        (status = 200, description = "Session insights retrieved successfully", body = SessionInsights),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn get_session_insights(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let insights = state
        .session_manager()
        .get_insights()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(insights_wire(&insights)))
}

/// Wire body of `GET /api/sessions/insights`. The struct serialises as
/// camelCase (`totalSessions`), but the shipped History UI reads the
/// snake_case pair (`total_sessions`, `total_tokens`) and calls
/// `.toLocaleString()` on it, so a body without them throws in render and the
/// error boundary replaces the view. Both spellings are emitted: the camelCase
/// keys stay for the generated client, the snake_case keys keep the shipped UI
/// contract.
fn insights_wire(insights: &SessionInsights) -> serde_json::Value {
    serde_json::json!({
        "totalSessions": insights.total_sessions,
        "totalTokens": insights.total_tokens,
        "total_sessions": insights.total_sessions,
        "total_tokens": insights.total_tokens,
    })
}

#[utoipa::path(
    put,
    path = "/sessions/{session_id}/name",
    request_body = UpdateSessionNameRequest,
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "Session name updated successfully"),
        (status = 400, description = "Bad request - Name too long (max 200 characters)"),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 404, description = "Session not found"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn update_session_name(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(request): Json<UpdateSessionNameRequest>,
) -> Result<StatusCode, StatusCode> {
    let name = request.name.trim();
    if name.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if name.len() > MAX_NAME_LENGTH {
        return Err(StatusCode::BAD_REQUEST);
    }

    state
        .session_manager()
        .update(&session_id)
        .user_provided_name(name.to_string())
        .apply()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // #629 multi-client liveness: the other client's sessions list re-reads.
    permagent::events::emit(permagent::events::session_changed(&session_id, "renamed"));

    Ok(StatusCode::OK)
}

#[utoipa::path(
    put,
    path = "/sessions/{session_id}/user_recipe_values",
    request_body = UpdateSessionUserRecipeValuesRequest,
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "Session user recipe values updated successfully", body = UpdateSessionUserRecipeValuesResponse),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 404, description = "Session not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
// Update session user recipe parameter values
async fn update_session_user_recipe_values(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(request): Json<UpdateSessionUserRecipeValuesRequest>,
) -> Result<Json<UpdateSessionUserRecipeValuesResponse>, ErrorResponse> {
    state
        .session_manager()
        .update(&session_id)
        .user_recipe_values(Some(request.user_recipe_values))
        .apply()
        .await
        .map_err(|err| ErrorResponse {
            message: err.to_string(),
            status: StatusCode::INTERNAL_SERVER_ERROR,
        })?;

    let session = state
        .session_manager()
        .get_session(&session_id, false)
        .await
        .map_err(|err| ErrorResponse {
            message: err.to_string(),
            status: StatusCode::INTERNAL_SERVER_ERROR,
        })?;
    let recipe = session.recipe.ok_or_else(|| ErrorResponse {
        message: "Recipe not found".to_string(),
        status: StatusCode::NOT_FOUND,
    })?;

    let user_recipe_values = session.user_recipe_values.unwrap_or_default();
    match build_recipe_with_parameter_values(&recipe, user_recipe_values).await {
        Ok(Some(recipe)) => {
            let agent = state
                .get_agent_for_route(session_id.clone())
                .await
                .map_err(|status| ErrorResponse {
                    message: format!("Failed to get agent: {}", status),
                    status,
                })?;
            if let Some(prompt) = apply_recipe_to_agent(&agent, &recipe, false).await? {
                agent
                    .extend_system_prompt("recipe".to_string(), prompt)
                    .await;
            }
            Ok(Json(UpdateSessionUserRecipeValuesResponse { recipe }))
        }
        Ok(None) => Err(ErrorResponse {
            message: "Missing required parameters".to_string(),
            status: StatusCode::BAD_REQUEST,
        }),
        Err(e) => Err(ErrorResponse {
            message: e.to_string(),
            status: StatusCode::INTERNAL_SERVER_ERROR,
        }),
    }
}

#[utoipa::path(
    delete,
    path = "/sessions/{session_id}",
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "Session deleted successfully"),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 404, description = "Session not found"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn delete_session(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ErrorResponse> {
    state
        .session_manager()
        .delete_session(&session_id)
        .await
        .map_err(|e| delete_session_error(&session_id, &e))?;

    // Cancel any in-flight replies before dropping the bus, so spawned
    // agent tasks stop consuming tokens for a deleted session.
    if let Some(bus) = state.get_event_bus(&session_id).await {
        bus.cancel_all_requests().await;
    }
    state.remove_event_bus(&session_id).await;

    // #629 multi-client liveness: the other client's sessions list re-reads.
    permagent::events::emit(permagent::events::session_changed(&session_id, "deleted"));

    Ok(StatusCode::OK)
}

#[utoipa::path(
    get,
    path = "/sessions/{session_id}/export",
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "Session exported successfully", body = String),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 404, description = "Session not found"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn export_session(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Json<String>, StatusCode> {
    let exported = state
        .session_manager()
        .export_session(&session_id)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;

    Ok(Json(exported))
}

#[utoipa::path(
    post,
    path = "/sessions/import",
    request_body = ImportSessionRequest,
    responses(
        (status = 200, description = "Session imported successfully", body = Session),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 400, description = "Bad request - Invalid JSON"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn import_session(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ImportSessionRequest>,
) -> Result<Json<Session>, StatusCode> {
    let session = state
        .session_manager()
        .import_session(&request.json, Some(SessionType::User))
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    Ok(Json(session))
}

#[utoipa::path(
    post,
    path = "/sessions/{session_id}/fork",
    request_body = ForkRequest,
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "Session forked successfully", body = ForkResponse),
        (status = 400, description = "Bad request - truncate=true requires timestamp"),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 404, description = "Session not found"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn fork_session(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(request): Json<ForkRequest>,
) -> Result<Json<ForkResponse>, ErrorResponse> {
    if request.truncate && request.timestamp.is_none() {
        return Err(ErrorResponse {
            message: "truncate=true requires a timestamp".to_string(),
            status: StatusCode::BAD_REQUEST,
        });
    }

    let session_manager = state.session_manager();

    let target_session_id = if request.copy {
        let original = session_manager
            .get_session(&session_id, false)
            .await
            .map_err(|e| {
                tracing::error!("Failed to get session: {}", e);
                #[cfg(feature = "telemetry")]
                permagent::posthog::emit_error("session_get_failed", &e.to_string());
                ErrorResponse {
                    message: if e.to_string().contains("not found") {
                        format!("Session {} not found", session_id)
                    } else {
                        format!("Failed to get session: {}", e)
                    },
                    status: if e.to_string().contains("not found") {
                        StatusCode::NOT_FOUND
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    },
                }
            })?;

        let copied = session_manager
            .copy_session(&session_id, original.name)
            .await
            .map_err(|e| {
                tracing::error!("Failed to copy session: {}", e);
                #[cfg(feature = "telemetry")]
                permagent::posthog::emit_error("session_copy_failed", &e.to_string());
                ErrorResponse {
                    message: format!("Failed to copy session: {}", e),
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                }
            })?;

        copied.id
    } else {
        session_id.clone()
    };

    if request.truncate {
        session_manager
            .truncate_conversation(&target_session_id, request.timestamp.unwrap_or(0))
            .await
            .map_err(|e| {
                tracing::error!("Failed to truncate conversation: {}", e);
                #[cfg(feature = "telemetry")]
                permagent::posthog::emit_error("session_truncate_failed", &e.to_string());
                ErrorResponse {
                    message: format!("Failed to truncate conversation: {}", e),
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                }
            })?;
    }

    // #629 multi-client liveness: a copy-fork adds a session row the other
    // client's list must show (truncate-in-place edits history, not the list).
    if request.copy {
        permagent::events::emit(permagent::events::session_changed(
            &target_session_id,
            "forked",
        ));
    }

    Ok(Json(ForkResponse {
        session_id: target_session_id,
    }))
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionExtensionsResponse {
    extensions: Vec<ExtensionConfig>,
}

#[utoipa::path(
    get,
    path = "/sessions/{session_id}/extensions",
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "Session extensions retrieved successfully", body = SessionExtensionsResponse),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
        (status = 404, description = "Session not found"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn get_session_extensions(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionExtensionsResponse>, StatusCode> {
    let session = state
        .session_manager()
        .get_session(&session_id, false)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;

    let extensions = EnabledExtensionsState::extensions_or_default(
        Some(&session.extension_data),
        permagent::config::Config::global(),
    );

    Ok(Json(SessionExtensionsResponse { extensions }))
}

/// POST /api/sessions — Create a new empty session.
async fn create_session(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Option<CreateSessionRequest>>,
) -> Result<Json<Session>, StatusCode> {
    let payload = payload.unwrap_or_default();
    let working_dir = payload
        .working_dir
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()));

    let config = permagent::config::Config::global();
    let mode = config.get_goose_mode().unwrap_or_default();

    let session = state
        .session_manager()
        .create_session(
            std::path::PathBuf::from(&working_dir),
            "New Chat".to_string(),
            SessionType::User,
            mode,
        )
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Capture the project the client had open, ONCE, at creation. This is a
    // hypothesis about the conversation's scope, not its wing — see
    // `permagent::session_wing`. A client that sends nothing gets a session
    // with no hint, and its turns stay honestly `general`; nothing is inferred
    // from what was open in some other window five hours ago.
    if let Some(project_id) = payload
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        match state.session_manager().pool_clone().await {
            Ok(pool) => {
                if let Err(e) = permagent::session_wing::set_session_project_hint(
                    &pool,
                    &session.id,
                    project_id,
                )
                .await
                {
                    // Never fail session creation over the hint: a chat without
                    // a project hint works, it is simply unscoped.
                    tracing::warn!(
                        target: "permagentd::session",
                        session = %session.id,
                        project = %project_id,
                        error = %e,
                        "could not record the session project hint"
                    );
                }
            }
            Err(e) => tracing::warn!(
                target: "permagentd::session",
                error = %e,
                "no session pool for the project hint"
            ),
        }
    }

    // #629 multi-client liveness: a session started on the phone appears in the
    // desktop's sessions list without a manual refresh.
    permagent::events::emit(permagent::events::session_changed(&session.id, "created"));

    Ok(Json(session))
}

#[derive(Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    working_dir: Option<String>,
    /// The project the client had open when it started this chat, in canonical
    /// `project:<slug>` form. Optional and never inferred: a global chat sends
    /// nothing, and its memories stay in `general` — honestly.
    project_id: Option<String>,
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        // Canonical /api/ paths (matches /api/workspaces pattern)
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/search", get(search_sessions))
        .route("/api/sessions/{session_id}", get(get_session))
        .route("/api/sessions/{session_id}", delete(delete_session))
        .route("/api/sessions/{session_id}/cost", get(get_session_cost))
        .route("/api/sessions/{session_id}/export", get(export_session))
        .route(
            "/api/sessions/import",
            post(import_session).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/api/sessions/insights", get(get_session_insights))
        .route("/api/sessions/{session_id}/name", put(update_session_name))
        .route(
            "/api/sessions/{session_id}/user_recipe_values",
            put(update_session_user_recipe_values),
        )
        .route("/api/sessions/{session_id}/fork", post(fork_session))
        .route(
            "/api/sessions/{session_id}/extensions",
            get(get_session_extensions),
        )
        // Legacy paths without /api/ prefix (backwards compat)
        .route("/sessions", get(list_sessions))
        .route("/sessions/search", get(search_sessions))
        .route("/sessions/{session_id}", get(get_session))
        .route("/sessions/{session_id}", delete(delete_session))
        .route("/sessions/{session_id}/cost", get(get_session_cost))
        .route("/sessions/{session_id}/export", get(export_session))
        .route(
            "/sessions/import",
            post(import_session).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/sessions/insights", get(get_session_insights))
        .route("/sessions/{session_id}/name", put(update_session_name))
        .route(
            "/sessions/{session_id}/user_recipe_values",
            put(update_session_user_recipe_values),
        )
        .route("/sessions/{session_id}/fork", post(fork_session))
        .route(
            "/sessions/{session_id}/extensions",
            get(get_session_extensions),
        )
        .with_state(state)
}
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchSessionsQuery {
    /// Search query string (keywords separated by spaces)
    query: String,
    /// Maximum number of results to return (default: 10, max: 50)
    #[serde(default = "default_limit")]
    limit: usize,
    /// Filter results to sessions after this date (ISO 8601 format)
    after_date: Option<String>,
    /// Filter results to sessions before this date (ISO 8601 format)
    before_date: Option<String>,
}

fn default_limit() -> usize {
    10
}

#[utoipa::path(
    get,
    path = "/sessions/search",
    params(
        ("query" = String, Query, description = "Search query string"),
        ("limit" = Option<usize>, Query, description = "Maximum results (default: 10, max: 50)"),
        ("after_date" = Option<String>, Query, description = "Filter after date (ISO 8601)"),
        ("before_date" = Option<String>, Query, description = "Filter before date (ISO 8601)")
    ),
    responses(
        (status = 200, description = "Matching sessions", body = Vec<Session>),
        (status = 400, description = "Bad request - Invalid query"),
        (status = 401, description = "Unauthorized"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn search_sessions(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<SearchSessionsQuery>,
) -> Result<Json<Vec<Session>>, StatusCode> {
    let query = params.query.trim();
    if query.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }

    let limit = params.limit.min(50);

    let after_date = params
        .after_date
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));

    let before_date = params
        .before_date
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));

    let search_results = state
        .session_manager()
        .search_chat_history(
            query,
            Some(limit),
            after_date,
            before_date,
            None,
            vec![SessionType::User, SessionType::Scheduled],
        )
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Get full Session objects for matching session IDs
    let session_ids: Vec<String> = search_results
        .results
        .into_iter()
        .map(|r| r.session_id)
        .collect();

    let all_sessions = state
        .session_manager()
        .list_sessions()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let matching_sessions: Vec<Session> = all_sessions
        .into_iter()
        .filter(|s| session_ids.contains(&s.id))
        .collect();

    Ok(Json(matching_sessions))
}

/// The response for a failed session delete. It carries the cause, and
/// `ErrorResponse` logs a 5xx at ERROR, so a failure is never a bare,
/// unlogged 500.
fn delete_session_error(session_id: &str, error: &anyhow::Error) -> ErrorResponse {
    if error.to_string().contains("not found") {
        ErrorResponse::not_found(format!("Session {session_id} not found"))
    } else {
        ErrorResponse::internal(format!("Session {session_id} delete failed: {error:#}"))
    }
}

#[cfg(test)]
mod delete_session_error_tests {
    use super::delete_session_error;
    use axum::http::StatusCode;

    #[test]
    fn a_missing_session_is_a_404_naming_it() {
        let error = delete_session_error("s-1", &anyhow::anyhow!("Session not found"));
        assert_eq!(error.status, StatusCode::NOT_FOUND);
        assert!(error.message.contains("s-1"), "{}", error.message);
    }

    #[test]
    fn any_other_failure_is_a_500_carrying_the_cause() {
        let cause = anyhow::anyhow!("FOREIGN KEY constraint failed");
        let error = delete_session_error("s-1", &cause);
        assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(error.message.contains("s-1"), "{}", error.message);
        assert!(
            error.message.contains("FOREIGN KEY constraint failed"),
            "{}",
            error.message
        );
    }
}

#[cfg(test)]
mod hist_tests {
    use super::*;

    #[test]
    fn hist_insights_wire_carries_both_key_spellings() {
        let v = insights_wire(&SessionInsights {
            total_sessions: 1204,
            total_tokens: 345_694_905,
        });
        assert_eq!(v["total_sessions"], 1204);
        assert_eq!(v["total_tokens"], 345_694_905_i64);
        assert_eq!(v["totalSessions"], 1204);
        assert_eq!(v["totalTokens"], 345_694_905_i64);
    }

    #[test]
    fn hist_insights_wire_zero_is_a_number_never_null() {
        let v = insights_wire(&SessionInsights {
            total_sessions: 0,
            total_tokens: 0,
        });
        assert!(v["total_sessions"].is_u64() && v["total_tokens"].is_i64());
    }
}
