use crate::middleware::approval::{face_id_required, owner_approved, OwnerPresence};
use crate::middleware::auth::{is_mac_app, AuthPrincipal};
use crate::routes::device_turn::chat_state;
use crate::routes::errors::ErrorResponse;
use crate::routes::recipe_utils::{apply_recipe_to_agent, build_recipe_with_parameter_values};
use crate::state::AppState;
use axum::extract::{DefaultBodyLimit, Extension, State};
use axum::routing::post;
use axum::{
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, put},
    Json, Router,
};
use permagent::agents::ExtensionConfig;
use permagent::recipe::Recipe;
use permagent::session::session_manager::{SessionDeleteRefused, SessionInsights, SessionType};
use permagent::session::{EnabledExtensionsState, ParentSessionCost, Session, SessionSummary};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use utoipa::ToSchema;

/// `GET /sessions/{id}`: the session plus whether a turn is running in it right
/// now, so a window that opens or reloads mid-turn knows from its very first
/// load (before any events stream is up) to hold the running turn's text.
#[derive(Serialize, ToSchema)]
pub struct SessionWithActivity {
    #[serde(flatten)]
    session: Session,
    /// Request ids of this session's in-flight turns (empty when idle). Read
    /// from the session's existing event bus; none is created for it.
    active_request_ids: Vec<String>,
}

/// A session as a paired device receives it, built from these fields only: the
/// others carry extension settings (`extension_data`, `recipe`).
#[derive(Serialize)]
struct DeviceSession {
    id: String,
    name: String,
    user_set_name: bool,
    session_type: SessionType,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    message_count: usize,
    conversation: Option<permagent::conversation::Conversation>,
}

impl From<Session> for DeviceSession {
    fn from(session: Session) -> Self {
        Self {
            id: session.id,
            name: session.name,
            user_set_name: session.user_set_name,
            session_type: session.session_type,
            created_at: session.created_at,
            updated_at: session.updated_at,
            message_count: session.message_count,
            conversation: session.conversation,
        }
    }
}

#[derive(Serialize)]
struct DeviceSessionWithActivity {
    #[serde(flatten)]
    session: DeviceSession,
    active_request_ids: Vec<String>,
}

/// A chat as `GET /api/sessions/{id}` returns it, private media rows included,
/// and whether it is private.
pub(super) async fn read_chat(
    state: &AppState,
    session_id: &str,
) -> Result<(Session, bool), StatusCode> {
    let mut session = state
        .session_manager()
        .get_session(session_id, true)
        .await
        // A phone takes 404 to mean the chat is gone.
        .map_err(|e| match e.is::<permagent::session::SessionNotFound>() {
            true => StatusCode::NOT_FOUND,
            false => StatusCode::INTERNAL_SERVER_ERROR,
        })?;
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let private = permagent::session::media_transcript::is_private(&pool, &session.id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if private {
        permagent::session::media_transcript::hydrate(&pool, &mut session)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    Ok((session, private))
}

/// The in-flight request ids of a session's bus, if it has one.
async fn in_flight_request_ids(
    bus: Option<&crate::session_event_bus::SessionEventBus>,
) -> Vec<String> {
    match bus {
        Some(bus) => bus.active_request_ids().await,
        None => Vec::new(),
    }
}

/// `GET /sessions/{id}/active`: only whether a turn is running, for a client that
/// polls it and must not pull the whole conversation (inline images included).
#[derive(Serialize, ToSchema)]
pub struct SessionActivity {
    /// Request ids of this session's in-flight turns (empty when idle).
    active_request_ids: Vec<String>,
}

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
    let mut sessions = match types.as_deref() {
        Some(types) => manager.list_session_summaries_of_types(types).await,
        None => manager.list_session_summaries().await,
    }
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // An owner hand-off's session is not a chat: it only carries its goal's
    // contract, so list views leave it out.
    match manager.owner_handoff_session_ids().await {
        Ok(hidden) if !hidden.is_empty() => {
            sessions.retain(|session| !hidden.contains(&session.id));
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(error = %error, "could not read owner hand-off sessions");
        }
    }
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
        (status = 200, description = "Session history retrieved successfully", body = SessionWithActivity),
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
    principal: Option<Extension<AuthPrincipal>>,
    Path(session_id): Path<String>,
) -> Result<Response, StatusCode> {
    let (session, private) = read_chat(&state, &session_id).await?;

    let bus = state.get_event_bus(&session.id).await;
    let active_request_ids = in_flight_request_ids(bus.as_deref()).await;
    let mut headers = axum::http::HeaderMap::new();
    if private {
        headers.insert(
            "x-permagent-private-media",
            axum::http::HeaderValue::from_static("1"),
        );
    }
    // Of the same read as the messages below: a message planted between two
    // reads would be covered by the state and never shown.
    let seen = chat_state(
        session
            .conversation
            .as_ref()
            .map_or(&[][..], |c| c.messages()),
    );
    headers.insert(
        "x-permagent-chat-state",
        axum::http::HeaderValue::from_str(&seen).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    );
    let body = if is_mac_app(principal.as_ref().map(|p| &p.0)) {
        Json(SessionWithActivity {
            session,
            active_request_ids,
        })
        .into_response()
    } else {
        Json(DeviceSessionWithActivity {
            session: session.into(),
            active_request_ids,
        })
        .into_response()
    };
    Ok((headers, body).into_response())
}

/// Which requests are running in this session right now, without reading the
/// conversation. A session the daemon has never heard of answers 200 with an
/// empty list (nothing is running there), not 404.
#[utoipa::path(
    get,
    path = "/sessions/{session_id}/active",
    params(
        ("session_id" = String, Path, description = "Unique identifier for the session")
    ),
    responses(
        (status = 200, description = "The session's in-flight request ids", body = SessionActivity),
        (status = 401, description = "Unauthorized - missing or invalid bearer token"),
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn get_session_activity(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Json<SessionActivity> {
    // Reads the session's existing bus; none is created for an idle session.
    let bus = state.get_event_bus(&session_id).await;
    Json(SessionActivity {
        active_request_ids: in_flight_request_ids(bus.as_deref()).await,
    })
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
            code: None,
            message: err.to_string(),
            status: StatusCode::INTERNAL_SERVER_ERROR,
        })?;

    let session = state
        .session_manager()
        .get_session(&session_id, false)
        .await
        .map_err(|err| ErrorResponse {
            code: None,
            message: err.to_string(),
            status: StatusCode::INTERNAL_SERVER_ERROR,
        })?;
    let recipe = session.recipe.ok_or_else(|| ErrorResponse {
        code: None,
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
                    code: None,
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
            code: None,
            message: "Missing required parameters".to_string(),
            status: StatusCode::BAD_REQUEST,
        }),
        Err(e) => Err(ErrorResponse {
            code: None,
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
        (status = 409, description = "A live goal's worker, or a turn that did not stop in time"),
        (status = 500, description = "Internal server error")
    ),
    security(
        ("api_key" = [])
    ),
    tag = "Session Management"
)]
async fn delete_session(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<AuthPrincipal>>,
    presence: Option<Extension<OwnerPresence>>,
    Path(session_id): Path<String>,
) -> Result<Response, ErrorResponse> {
    if !owner_approved(principal.as_ref().map(|p| &p.0), presence.as_ref()) {
        return Ok(face_id_required());
    }
    delete_detached(state, session_id, DELETE_STOP_WAIT).await?;
    Ok(StatusCode::OK.into_response())
}

/// Run a delete in a task of its own and wait for its result. The server drops
/// a handler whose client has gone, and a delete that stopped with it would
/// cut off the chat's turns but keep the chat, or leave the bus and agent of a
/// deleted one.
async fn delete_detached(
    state: Arc<AppState>,
    session_id: String,
    stop_wait: Duration,
) -> Result<(), ErrorResponse> {
    let task = tokio::spawn(run_delete(state, session_id, stop_wait));
    task.await.map_err(|e| {
        ErrorResponse::internal(format!("Session delete task failed to complete: {e}"))
    })?
}

/// Everything a delete does after the owner check, and one log line for its
/// result: once the client has gone, nothing else tells it.
async fn run_delete(
    state: Arc<AppState>,
    session_id: String,
    stop_wait: Duration,
) -> Result<(), ErrorResponse> {
    let result: Result<(), ErrorResponse> = async {
        // Refuse before stopping anything: a live goal's worker keeps running.
        let refusal = state
            .session_manager()
            .session_delete_refusal(&session_id)
            .await
            .map_err(|e| delete_session_error(&session_id, &e))?;
        if let Some(reason) = refusal {
            return Err(ErrorResponse::conflict(reason));
        }

        // A chat that nobody has opened since the daemon started has no bus. It
        // gets one here to close, or a reply would make an open one.
        let bus = state.get_or_create_event_bus(&session_id).await;
        // Unless the delete succeeds, dropping this lets the chat take replies
        // again, whichever way this block ends.
        let closed = bus.cancel_all_requests_for_delete().await;
        let deleted = stop_and_delete(&state, &session_id, &bus, stop_wait).await?;
        closed.disarm();

        for id in &deleted {
            state.remove_event_bus(id).await;
            // A deleted session's resident agent must not be reused.
            let _ = state.agent_manager.remove_session(id).await;
            // #629 multi-client liveness: the other client's sessions list re-reads.
            permagent::events::emit(permagent::events::session_changed(id, "deleted"));
        }

        Ok(())
    }
    .await;

    match &result {
        Ok(()) => tracing::info!(session_id = %session_id, "Session deleted"),
        Err(e) => tracing::warn!(
            session_id = %session_id,
            status = %e.status,
            error = %e.message,
            "Session delete failed"
        ),
    }
    result
}

/// Stop the session's turns first and wait for their tasks to end, so none
/// of them writes rows for a session that is gone and a dropped stream's
/// paid hold is concluded while its session still exists; then delete.
///
/// The chats below it that go too get their buses closed first, like its own:
/// no reply may start a turn for one that is about to go. Only the closed ones
/// may be deleted, so a chat with a running turn is kept, and so is one that
/// was created after the list was read. The buses of those that were not
/// deleted, all of them after a failure, open again when their guards drop.
async fn stop_and_delete(
    state: &AppState,
    session_id: &str,
    bus: &crate::session_event_bus::SessionEventBus,
    stop_wait: Duration,
) -> Result<Vec<String>, ErrorResponse> {
    stop_session_turns(state, session_id, bus, stop_wait).await?;
    let below = descendant_buses(state, session_id).await?;
    let mut closed = HashMap::new();
    for (id, bus) in &below {
        let Some(guard) = bus.close_if_idle().await else {
            continue;
        };
        // A turn that runs outside the bus.
        if !state.agent_manager.is_session_busy(id).await {
            closed.insert(id.clone(), guard);
        }
    }
    let idle: HashSet<String> = closed.keys().cloned().collect();
    let deleted = state
        .session_manager()
        .delete_session_tree(session_id, &idle)
        .await
        .map_err(|e| delete_session_error(session_id, &e))?;
    for id in &deleted {
        if let Some(guard) = closed.remove(id) {
            guard.disarm();
        }
    }
    Ok(deleted)
}

/// How long a delete waits for the session's reply tasks to end. A
/// cancelled task only runs its short tail now, so this is a safety net.
const DELETE_STOP_WAIT: Duration = Duration::from_secs(10);

/// Wait, at most `limit`, until the tasks of the session's running turns have
/// ended. The primary stop is the event-bus cancel, which comes with closing
/// the bus, before this. The agent manager's cancel covers a turn driven
/// outside the bus and may refuse; the wait below, not that call, decides.
async fn stop_session_turns(
    state: &AppState,
    session_id: &str,
    bus: &crate::session_event_bus::SessionEventBus,
    limit: Duration,
) -> Result<(), ErrorResponse> {
    let _ = state.agent_manager.cancel_session(session_id).await;
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if !bus.has_unfinished_requests().await
            && !state.agent_manager.is_session_busy(session_id).await
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ErrorResponse::conflict(format!(
                "Session {session_id} is still stopping its running turn; retry the delete"
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Every chat below `session_id`, with its bus. One without a bus gets one:
/// without it a delete could not close the chat.
async fn descendant_buses(
    state: &AppState,
    session_id: &str,
) -> Result<Vec<(String, Arc<crate::session_event_bus::SessionEventBus>)>, ErrorResponse> {
    let descendants = state
        .session_manager()
        .descendant_session_ids(session_id)
        .await
        .map_err(|e| delete_session_error(session_id, &e))?;
    let mut buses = Vec::with_capacity(descendants.len());
    for id in descendants {
        let bus = state.get_or_create_event_bus(&id).await;
        buses.push((id, bus));
    }
    Ok(buses)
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
            code: None,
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
                    code: None,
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
                    code: None,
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
                    code: None,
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

fn session_response(session: Session, private: bool, mac: bool) -> Response {
    let mut headers = axum::http::HeaderMap::new();
    if private {
        headers.insert(
            "x-permagent-private-media",
            axum::http::HeaderValue::from_static("1"),
        );
    }
    if mac {
        (headers, Json(session)).into_response()
    } else {
        (headers, Json(DeviceSession::from(session))).into_response()
    }
}

/// POST /api/sessions — Create a new empty session.
async fn create_session(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<AuthPrincipal>>,
    Json(payload): Json<Option<CreateSessionRequest>>,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    let payload = payload.unwrap_or_default();
    // A paired device does not choose where a chat works: the app sends /tmp.
    let chosen_dir = payload.working_dir.as_deref().unwrap_or_default();
    let mac = is_mac_app(principal.as_ref().map(|p| &p.0));
    if !mac && !(chosen_dir.trim().is_empty() || chosen_dir == "/tmp") {
        return Err(StatusCode::FORBIDDEN);
    }
    let working_dir = payload
        .working_dir
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()));

    let config = permagent::config::Config::global();
    let mode = config.get_goose_mode().unwrap_or_default();

    if payload.private_media {
        let session = state
            .session_manager()
            .create_private_media_session(working_dir.into(), mode)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        permagent::events::emit(permagent::events::session_changed(&session.id, "created"));
        return Ok(session_response(session, true, mac));
    }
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

    Ok(session_response(session, false, mac))
}

#[derive(Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    #[serde(default)]
    private_media: bool,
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
        .route(
            "/api/sessions/{session_id}/active",
            get(get_session_activity),
        )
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
        .route("/sessions/{session_id}/active", get(get_session_activity))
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
    if let Some(refused) = error.downcast_ref::<SessionDeleteRefused>() {
        return ErrorResponse::conflict(refused.to_string());
    }
    if error.to_string().contains("not found") {
        ErrorResponse::not_found(format!("Session {session_id} not found"))
    } else {
        ErrorResponse::internal(format!("Session {session_id} delete failed: {error:#}"))
    }
}

#[cfg(test)]
mod in_flight_request_tests {
    use super::in_flight_request_ids;
    use crate::session_event_bus::SessionEventBus;

    #[tokio::test]
    async fn ids_are_present_while_a_request_is_registered_and_empty_after_cleanup() {
        let bus = SessionEventBus::new();
        assert!(in_flight_request_ids(Some(&bus)).await.is_empty());
        let (_, registration) = bus.register_request("r1".to_string()).await;
        assert_eq!(
            in_flight_request_ids(Some(&bus)).await,
            vec!["r1".to_string()]
        );
        bus.cleanup_request("r1", registration).await;
        assert!(in_flight_request_ids(Some(&bus)).await.is_empty());
    }

    #[tokio::test]
    async fn a_session_with_no_bus_has_no_in_flight_ids() {
        assert!(in_flight_request_ids(None).await.is_empty());
    }
}

#[cfg(test)]
mod activity_route_tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use permagent::config::GooseMode;
    use serial_test::serial;
    use tower::ServiceExt;

    async fn get_json(state: &Arc<AppState>, uri: String) -> serde_json::Value {
        // The Mac's answer: without a principal the route gives a device's.
        let request = Request::builder().uri(uri).extension(AuthPrincipal::Master);
        let response = routes(state.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn chat_session(state: &AppState) -> String {
        state
            .session_manager()
            .create_session(
                crate::test_support::test_root(),
                "activity route".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap()
            .id
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_light_route_reports_in_flight_ids_and_creates_no_bus() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let id = chat_session(&state).await;
        let uri = format!("/api/sessions/{id}/active");
        assert_eq!(
            get_json(&state, uri.clone()).await,
            serde_json::json!({ "active_request_ids": [] })
        );
        assert!(state.get_event_bus(&id).await.is_none());
        let bus = state.get_or_create_event_bus(&id).await;
        let (_, registration) = bus.register_request("r1".to_string()).await;
        assert_eq!(
            get_json(&state, uri.clone()).await,
            serde_json::json!({ "active_request_ids": ["r1"] })
        );
        bus.cleanup_request("r1", registration).await;
        assert_eq!(
            get_json(&state, uri).await,
            serde_json::json!({ "active_request_ids": [] })
        );
    }

    /// The session read is the serialized `Session` plus `active_request_ids`.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_session_read_is_the_session_plus_its_active_ids() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let id = chat_session(&state).await;
        let bus = state.get_or_create_event_bus(&id).await;
        bus.register_request("r9".to_string()).await;
        let session = state
            .session_manager()
            .get_session(&id, true)
            .await
            .unwrap();
        let mut expected = serde_json::to_value(&session).unwrap();
        expected["active_request_ids"] = serde_json::json!(["r9"]);
        assert_eq!(
            get_json(&state, format!("/api/sessions/{id}")).await,
            expected
        );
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
mod delete_route_tests {
    use super::*;
    use crate::routes::session_events::{session_reply_with_principal, SessionReplyRequest};
    use crate::session_event_bus::SESSION_CLOSING;
    use axum::{body::Body, http::Request};
    use permagent::config::GooseMode;
    use permagent::conversation::message::Message;
    use serial_test::serial;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    async fn chat_session(state: &AppState) -> String {
        let root = crate::test_support::test_root();
        state
            .session_manager()
            .create_session(
                root,
                "delete route".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap()
            .id
    }

    fn delete_request(session_id: &str) -> Request<Body> {
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/sessions/{session_id}"))
            // The bare router authenticates nobody; this is the Mac app.
            .extension(AuthPrincipal::Master)
            .body(Body::empty())
            .unwrap()
    }

    async fn session_exists(state: &AppState, session_id: &str) -> bool {
        state
            .session_manager()
            .get_session(session_id, false)
            .await
            .is_ok()
    }

    /// The Mac's app, and a phone without a Face ID proof.
    fn senders() -> [AuthPrincipal; 2] {
        [
            AuthPrincipal::Master,
            AuthPrincipal::Device("phone".to_string()),
        ]
    }

    /// Send the chat a message and return how it was refused. The Mac's never
    /// starts an agent, even with a turn slot: its attachment does not exist.
    async fn refused_reply(
        state: &Arc<AppState>,
        session_id: &str,
        sender: AuthPrincipal,
    ) -> ErrorResponse {
        let request = SessionReplyRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            user_message: Message::user().with_text("hello"),
            origin: Default::default(),
            override_conversation: None,
            app_context: None,
            attachment_ids: vec!["no-such-attachment".to_string()],
            expected_chat_route: None,
            chat_state: None,
            approved_actions: None,
        };
        session_reply_with_principal(
            State(state.clone()),
            Path(session_id.to_string()),
            Some(Extension(sender)),
            None,
            Json(request),
        )
        .await
        .expect_err("the reply was accepted")
    }

    /// Live E2E 2026-11-17: a chat that had run a tool answered DELETE with a
    /// bare 500 (`tasks.session_id` has no ON DELETE).
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_a_chat_that_ran_tools_succeeds() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let pool = state.session_manager().pool_clone().await.unwrap();
        sqlx::query(
            "INSERT INTO tasks (id, user_id, session_id, description, status)
             VALUES (?, 'default', ?, 'tool call', 'completed')",
        )
        .bind(format!("task-{session_id}"))
        .bind(&session_id)
        .execute(&pool)
        .await
        .unwrap();

        let response = routes(state.clone())
            .oneshot(delete_request(&session_id))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!session_exists(&state, &session_id).await);
    }

    /// A running turn is cancelled first, marked as cancelled by a delete,
    /// and waited for; only then is the session deleted.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_a_busy_session_stops_its_turn_first() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (token, registration) = bus
            .try_register_request("turn-1".to_string())
            .await
            .unwrap();
        // The reply task: it ends a moment after its cancel and reads its mark
        // before its cleanup, as a real one does.
        let ender = {
            let bus = Arc::clone(&bus);
            let token = token.clone();
            tokio::spawn(async move {
                token.cancelled().await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                let marked = bus.is_cancelled_for_delete(registration).await;
                bus.cleanup_request("turn-1", registration).await;
                marked
            })
        };

        let response = routes(state.clone())
            .oneshot(delete_request(&session_id))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(token.is_cancelled());
        assert!(!session_exists(&state, &session_id).await);
        assert!(ender.await.unwrap(), "marked as cancelled by a delete");
    }

    /// The delete also waits for a cancelled turn that a newer one replaced,
    /// and that turn is told to skip its Brain capture.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_a_session_waits_for_a_replaced_turn_too() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (_, old) = bus.try_register_request("old".to_string()).await.unwrap();
        bus.cancel_request("old").await;
        // Only then may a newer turn replace it.
        bus.record_stored(old).await;
        let (token, new) = bus.try_register_request("new".to_string()).await.unwrap();
        // The two reply tasks: the newer one ends first, and the older one
        // reads its mark before its cleanup, as a real one does.
        let ender = {
            let bus = Arc::clone(&bus);
            tokio::spawn(async move {
                token.cancelled().await;
                bus.cleanup_request("new", new).await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                let marked = bus.is_cancelled_for_delete(old).await;
                bus.cleanup_request("old", old).await;
                marked
            })
        };

        let response = routes(state.clone())
            .oneshot(delete_request(&session_id))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!bus.has_unfinished_requests().await, "it was waited for");
        assert!(!session_exists(&state, &session_id).await);
        assert!(ender.await.unwrap(), "the replaced turn skips its capture");
    }

    /// A turn that does not stop in time makes the delete a 409 and leaves
    /// the session in place.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_turn_that_will_not_stop_makes_the_delete_a_conflict() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (_token, registration) = bus.try_register_request("stuck".to_string()).await.unwrap();

        let limit = Duration::from_millis(200);
        let stopped = delete_detached(state.clone(), session_id.clone(), limit).await;
        let error = stopped.unwrap_err();
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert!(session_exists(&state, &session_id).await);
        bus.cleanup_request("stuck", registration).await;
    }

    /// The server drops a handler whose client has gone. The delete goes on
    /// and takes all of its steps.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_delete_finishes_after_its_client_hangs_up() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        state.get_agent(session_id.clone()).await.unwrap();
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (token, registration) = bus
            .try_register_request("turn-1".to_string())
            .await
            .unwrap();
        let mut events = permagent::events::subscribe();

        // The client leaves while the delete waits for the turn to end.
        tokio::select! {
            biased;
            () = token.cancelled() => {}
            _ = routes(state.clone()).oneshot(delete_request(&session_id)) => {
                panic!("the delete did not wait for the turn")
            }
            () = tokio::time::sleep(Duration::from_secs(30)) => {
                panic!("the delete never stopped the turn")
            }
        }
        bus.cleanup_request("turn-1", registration).await;

        // The event is a delete's last step.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.payload["session_id"] == session_id && event.payload["change"] == "deleted"
                {
                    break;
                }
            }
        })
        .await
        .expect("the delete stopped with its client");
        assert!(!session_exists(&state, &session_id).await);
        assert!(state.get_event_bus(&session_id).await.is_none());
        assert!(!state.agent_manager.has_session(&session_id).await);
    }

    /// A delete that gives up after its client has gone still opens the chat
    /// again. Without the route, whose wait is too long for a test.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_failed_delete_reopens_the_chat_after_its_client_hangs_up() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (token, registration) = bus.try_register_request("stuck".to_string()).await.unwrap();

        let limit = Duration::from_millis(200);
        tokio::select! {
            biased;
            () = token.cancelled() => {}
            _ = delete_detached(state.clone(), session_id.clone(), limit) => {
                panic!("the delete did not wait for the turn")
            }
            () = tokio::time::sleep(Duration::from_secs(30)) => {
                panic!("the delete never stopped the turn")
            }
        }

        // It has nothing to store, only its task does not end.
        bus.record_stored(registration).await;
        // The turn was cancelled after the bus closed, so a reply can only
        // register once the delete has reopened it.
        let next = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match bus.try_register_request("next".to_string()).await {
                    Ok((_, next)) => break next,
                    Err(refused) => assert_eq!(refused, SESSION_CLOSING),
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the chat stays closed");
        assert!(session_exists(&state, &session_id).await);
        bus.cleanup_request("stuck", registration).await;
        bus.cleanup_request("next", next).await;
    }

    /// A delete that panics after it closed the chat opens it again.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_delete_that_panics_reopens_the_chat() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (_, registration) = bus
            .try_register_request("turn-1".to_string())
            .await
            .unwrap();

        // No clock can hold the end of this wait: `stop_session_turns` panics
        // on it, and the chat is closed by then.
        let delete = delete_detached(state.clone(), session_id.clone(), Duration::MAX);
        let error = tokio::time::timeout(Duration::from_secs(30), delete)
            .await
            .expect("the delete did not panic")
            .unwrap_err();
        assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(error.message.contains("panicked"), "{}", error.message);
        // Only the step that closes the chat sets this mark.
        assert!(bus.is_cancelled_for_delete(registration).await);

        bus.record_stored(registration).await;
        let next = bus.try_register_request("next".to_string()).await;
        assert!(next.is_ok(), "the chat stays closed");
        assert!(session_exists(&state, &session_id).await);
    }

    /// A client that hangs up and retries has two deletes running. The one
    /// that gives up must not open the chat under the other.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_failed_delete_keeps_the_chat_closed_for_another() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (token, registration) = bus
            .try_register_request("turn-1".to_string())
            .await
            .unwrap();

        let limit = Duration::from_secs(30);
        let waiting = tokio::spawn(delete_detached(state.clone(), session_id.clone(), limit));
        tokio::time::timeout(limit, token.cancelled())
            .await
            .expect("the first delete never stopped the turn");
        let failed = delete_detached(state.clone(), session_id.clone(), Duration::ZERO).await;
        assert_eq!(failed.unwrap_err().status, StatusCode::CONFLICT);
        let refused = bus.try_register_request("late".to_string()).await;
        assert_eq!(refused.unwrap_err(), SESSION_CLOSING);

        bus.cleanup_request("turn-1", registration).await;
        waiting.await.unwrap().unwrap();
        assert!(!session_exists(&state, &session_id).await);
    }

    /// Two deletes wait for the same turn: one deletes the chat, and the other
    /// finds it gone.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn of_two_waiting_deletes_one_finds_the_chat_gone() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (_, registration) = bus
            .try_register_request("turn-1".to_string())
            .await
            .unwrap();

        let limit = Duration::from_secs(30);
        let first = tokio::spawn(delete_detached(state.clone(), session_id.clone(), limit));
        let second = tokio::spawn(delete_detached(state.clone(), session_id.clone(), limit));
        tokio::time::timeout(limit, async {
            while bus.closing_deletes() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("one of the deletes never closed the chat");
        bus.cleanup_request("turn-1", registration).await;

        let results = [first.await.unwrap(), second.await.unwrap()];
        let failed: Vec<_> = results.into_iter().filter_map(Result::err).collect();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].status, StatusCode::NOT_FOUND);
        assert!(!session_exists(&state, &session_id).await);
        // The failed one does not open the bus of the deleted chat again.
        let late = bus.try_register_request("late".to_string()).await;
        assert_eq!(late.unwrap_err(), SESSION_CLOSING);
    }

    /// Nobody has opened this chat since the daemon started, so it has no bus.
    /// Its delete still refuses a reply, here while it waits for a turn that
    /// runs outside the bus.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_chat_without_a_bus_refuses_a_reply_during_its_delete() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        assert!(state.get_event_bus(&session_id).await.is_none());
        let token = CancellationToken::new();
        state
            .agent_manager
            .try_register_cancel_token(&session_id, token.clone())
            .await
            .unwrap();

        let limit = Duration::from_secs(30);
        let delete = tokio::spawn(delete_detached(state.clone(), session_id.clone(), limit));
        // The delete cancels this turn right after it has closed the chat.
        tokio::time::timeout(limit, token.cancelled())
            .await
            .expect("the delete never stopped the turn");
        for sender in senders() {
            let refusal = refused_reply(&state, &session_id, sender).await;
            assert_eq!(refusal.message, SESSION_CLOSING);
            assert_eq!(refusal.status, StatusCode::CONFLICT);
        }
        assert!(!state.agent_manager.has_session(&session_id).await);

        state
            .agent_manager
            .unregister_cancel_token(&session_id)
            .await;
        delete.await.unwrap().unwrap();
        assert!(!session_exists(&state, &session_id).await);
        assert!(state.get_event_bus(&session_id).await.is_none());
    }

    async fn child_chat(state: &AppState, parent: &str) -> String {
        state
            .session_manager()
            .create_session_with_parent(
                Some(parent),
                crate::test_support::test_root(),
                "delegation".to_string(),
                SessionType::SubAgent,
                GooseMode::Auto,
            )
            .await
            .unwrap()
            .id
    }

    /// The parent's delete takes the child along, so a message to the child
    /// gets no turn from the moment the delete counts on that.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_child_chat_gets_no_turn_while_its_parent_is_deleted() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let parent = chat_session(&state).await;
        let child = child_chat(&state, &parent).await;
        let bus = state.get_or_create_event_bus(&child).await;

        // Holds the delete at its transaction.
        let pool = state.session_manager().pool_clone().await.unwrap();
        let writing = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let limit = Duration::from_secs(25);
        let delete = tokio::spawn(delete_detached(state.clone(), parent.clone(), limit));
        tokio::time::timeout(limit, async {
            while bus.closing_deletes() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the delete never closed the child");
        let refusal = refused_reply(&state, &child, AuthPrincipal::Master).await;
        assert_eq!(refusal.message, SESSION_CLOSING);
        assert_eq!(refusal.status, StatusCode::CONFLICT);

        writing.rollback().await.unwrap();
        delete.await.unwrap().unwrap();
        assert!(!session_exists(&state, &child).await);
        // Also for a reply that has had the bus since before the delete.
        let late = bus.try_register_request("late".to_string()).await;
        assert_eq!(late.unwrap_err(), SESSION_CLOSING);
        drop(bus);
        assert!(state.get_event_bus(&child).await.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_failed_delete_opens_the_parent_and_its_children_again() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let parent = chat_session(&state).await;
        let child = child_chat(&state, &parent).await;
        let parent_bus = state.get_or_create_event_bus(&parent).await;
        let child_bus = state.get_or_create_event_bus(&child).await;
        let pool = state.session_manager().pool_clone().await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER keep_this_chat BEFORE DELETE ON sessions
             WHEN OLD.id = '{child}' BEGIN SELECT RAISE(ABORT, 'kept'); END"
        )))
        .execute(&pool)
        .await
        .unwrap();

        let limit = Duration::from_secs(30);
        let failed = delete_detached(state.clone(), parent.clone(), limit).await;
        sqlx::query("DROP TRIGGER keep_this_chat")
            .execute(&pool)
            .await
            .unwrap();
        let error = failed.unwrap_err();
        assert!(error.message.contains("kept"), "{}", error.message);
        for (id, bus) in [(&parent, &parent_bus), (&child, &child_bus)] {
            assert!(session_exists(&state, id).await);
            assert_eq!(bus.closing_deletes(), 0);
            assert!(bus.try_register_request("next".to_string()).await.is_ok());
        }
    }

    /// A child with a turn of its own is kept, and that turn goes on.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_child_with_a_running_turn_outlives_its_parent() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let parent = chat_session(&state).await;
        let child = child_chat(&state, &parent).await;
        let bus = state.get_or_create_event_bus(&child).await;
        let (token, registration) = bus.try_register_request("own".to_string()).await.unwrap();

        let limit = Duration::from_secs(30);
        let deleted = delete_detached(state.clone(), parent.clone(), limit).await;
        deleted.unwrap();
        assert!(!session_exists(&state, &parent).await);
        assert!(session_exists(&state, &child).await);
        assert!(!token.is_cancelled());
        bus.cleanup_request("own", registration).await;
        assert!(bus.try_register_request("next".to_string()).await.is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_reply_to_a_deleted_chat_leaves_no_bus_and_no_agent() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let limit = Duration::from_secs(30);
        let deleted = delete_detached(state.clone(), session_id.clone(), limit).await;
        deleted.unwrap();

        for sender in senders() {
            let refusal = refused_reply(&state, &session_id, sender).await;
            assert_eq!(refusal.status, StatusCode::NOT_FOUND);
            assert!(state.get_event_bus(&session_id).await.is_none());
            assert!(!state.agent_manager.has_session(&session_id).await);
        }
    }

    /// Unless another request has the bus: a chat of that id may be created
    /// before that one looks, and then all must use the same bus.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_an_unknown_chat_leaves_no_bus() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = "20000101_1";
        let held = state.get_or_create_event_bus(session_id).await;
        let response = routes(state.clone())
            .oneshot(delete_request(session_id))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let known = state.get_event_bus(session_id).await;
        assert!(known.is_some_and(|bus| Arc::ptr_eq(&bus, &held)));
        assert_eq!(held.closing_deletes(), 0);
        drop(held);

        let response = routes(state.clone())
            .oneshot(delete_request(session_id))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(state.get_event_bus(session_id).await.is_none());
    }

    /// A live goal's worker is refused before anything is cancelled.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_a_live_goal_worker_stops_nothing() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session_id = chat_session(&state).await;
        let pool = state.session_manager().pool_clone().await.unwrap();
        let card_id = format!("card-{session_id}");
        let mut conn = pool.acquire().await.unwrap();
        // An open goal card naming this session as its worker; the card's
        // project and column do not exist in this fixture.
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO cards (id, project_id, title, column_id, metadata_json)
             VALUES (?, 'project-delete-route', 'goal', 'column-delete-route',
                     json_object('worker_session_id', ?))",
        )
        .bind(&card_id)
        .bind(&session_id)
        .execute(&mut *conn)
        .await
        .unwrap();
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (token, registration) = bus
            .try_register_request("worker-turn".to_string())
            .await
            .unwrap();

        let response = routes(state.clone())
            .oneshot(delete_request(&session_id))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(!token.is_cancelled(), "a refused delete stops nothing");
        assert!(session_exists(&state, &session_id).await);

        bus.cleanup_request("worker-turn", registration).await;
        sqlx::query("DELETE FROM cards WHERE id = ?")
            .bind(&card_id)
            .execute(&pool)
            .await
            .unwrap();
        state
            .session_manager()
            .delete_session(&session_id)
            .await
            .unwrap();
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
