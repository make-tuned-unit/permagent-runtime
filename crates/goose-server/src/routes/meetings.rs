//! Meetings: the library, one meeting, and the owner's edits to it.
//!
//! Endpoints (JSON, camelCase; errors are `{ "error": "...", ...extras }`):
//!   GET    /api/meetings?projectId=&person=&q=&before=&beforeId=&limit=
//!   GET    /api/meetings/settings                      — { localOnly, overriddenByEnv }
//!   PUT    /api/meetings/settings                      — { localOnly }
//!   GET    /api/meetings/{id}[?projectId=]             — the whole meeting, flat
//!   PATCH  /api/meetings/{id}                          — { title }
//!   DELETE /api/meetings/{id}?confirm={id}             — meeting, note, per-person rows
//!   GET    /api/meetings/{id}/transcript               — { transcript }
//!   PUT    /api/meetings/{id}/summary                  — { summaryMarkdown, expectedUpdatedAt }
//!   PUT    /api/meetings/{id}/attendees                — { attendees: [...] }
//!   POST   /api/meetings/{id}/attendees/{aid}/confirm  — { entityUuid }
//!   POST   /api/meetings/{id}/attendees/{aid}/decline  — say no to a suggested person
//!   POST   /api/meetings/{id}/attendees                — add one attendee
//!   POST   /api/meetings/{id}/attendees/{aid}/unlink   — cut one attendee's link
//!   DELETE /api/meetings/{id}/attendees/{aid}
//!   POST   /api/meetings/{id}/regenerate               — { instruction?, force? }
//!   GET    /api/follow-ups?from=&to=&open=&limit=      — follow-ups the owner owes
//!   GET    /api/people/{id}/owed                       — open to-dos this person owns
//!
//! Meeting text (titles, summaries, notes, transcript) is data: nothing here turns
//! it into an instruction. The one-time write-up instruction comes ONLY from the
//! owner's request body.
//!
//! `updatedAt` on a meeting is an opaque version token (`<timestamp>#<version>`):
//! send it back unchanged as `expectedUpdatedAt`; `updatedAtTime` is the time.

use crate::middleware::auth::AuthPrincipal;
use crate::state::AppState;
use axum::{
    body::Bytes,
    extract::{FromRequest, FromRequestParts, Path, Query, Request, State},
    http::{request::Parts, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Extension, Json, Router,
};
use permagent::config::Config;
use permagent::events;
use permagent::meeting_triage::{
    self, DeleteMeetingError, MeetingTriageReceipt, RegenerateError, SummaryEditError,
};
use permagent::meetings::{
    self, LibraryAttendee, LibraryExtras, Meeting, MeetingAttendee, MeetingCard, MeetingFilter,
    MeetingPersonRow, MeetingSummary, NewAttendee, Tombstone,
};
use permagent::project_notes::{self, ProjectNote};
use permagent::session::SessionType;
use permagent::sqlx::{Pool, Sqlite};
use permagent::{meeting_writeup, people, person_meetings, projects};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

/// Longest meeting title the owner may set (characters).
const MAX_TITLE_CHARS: usize = 200;
/// Confirmed attendees named on a library row (the rest are only counted).
const LIBRARY_ATTENDEES: usize = 4;
const DEFAULT_FOLLOW_UP_LIMIT: usize = 100;
const MAX_FOLLOW_UP_LIMIT: usize = 500;

// ── Errors ─────────────────────────────────────────────────────────────────

pub(crate) struct ApiError {
    pub(crate) status: StatusCode,
    pub(crate) body: serde_json::Value,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({ "error": message.into() }),
        }
    }

    /// An error body with extra fields (`reason`, the current `updatedAt`, ...).
    fn with(status: StatusCode, message: impl Into<String>, extra: serde_json::Value) -> Self {
        let mut body = json!({ "error": message.into() });
        if let (Some(target), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                target.insert(key.clone(), value.clone());
            }
        }
        Self { status, body }
    }

    /// A 500. The cause goes to the daemon log; the body carries no database text.
    fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(%error, "meetings route failed");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "something went wrong; see the daemon log",
        )
    }

    /// The `(status, text)` form the older notes routes use.
    pub(crate) fn into_plain(self) -> (StatusCode, String) {
        let message = self.body["error"].as_str().unwrap_or("error").to_string();
        (self.status, message)
    }

    fn not_found(what: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, format!("{what} not found"))
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

/// A JSON body whose rejection is `{ "error": ... }` like every other error here.
struct ApiJson<T>(T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(ApiError::new(rejection.status(), rejection.body_text())),
        }
    }
}

/// A query string whose rejection is `{ "error": ... }`.
struct ApiQuery<T>(T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(Self(value)),
            Err(rejection) => Err(ApiError::new(rejection.status(), rejection.body_text())),
        }
    }
}

/// Map a message from the core meeting functions (plain strings) to a status.
fn core_error(error: String) -> ApiError {
    let lower = error.to_lowercase();
    let status = if lower.contains("not found") {
        StatusCode::NOT_FOUND
    } else if lower.contains("is required")
        || lower.contains("must not be empty")
        || lower.contains("at most")
    {
        StatusCode::BAD_REQUEST
    } else if lower.contains("is linked")
        || lower.contains("is not linked")
        || lower.contains("already belongs")
        || lower.contains("already an attendee")
    {
        StatusCode::CONFLICT
    } else {
        return ApiError::internal(error);
    };
    ApiError::new(status, error)
}

fn regenerate_error(error: &RegenerateError) -> ApiError {
    match error {
        RegenerateError::NotFound => ApiError::not_found("Meeting"),
        RegenerateError::InstructionTooLong { .. } => ApiError::bad_request(error.message()),
        RegenerateError::SummaryEdited => ApiError::with(
            StatusCode::CONFLICT,
            error.message(),
            json!({ "reason": "summary_edited" }),
        ),
        RegenerateError::InProgress => ApiError::with(
            StatusCode::CONFLICT,
            error.message(),
            json!({ "reason": "in_progress" }),
        ),
        RegenerateError::Database(message) => ApiError::internal(message),
    }
}

fn summary_error(error: SummaryEditError) -> ApiError {
    match &error {
        SummaryEditError::NotFound => ApiError::not_found("Meeting"),
        SummaryEditError::Empty => ApiError::bad_request(error.message()),
        SummaryEditError::TooLong { .. } => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, error.message())
        }
        SummaryEditError::Conflict { updated_at } => ApiError::with(
            StatusCode::CONFLICT,
            error.message(),
            json!({ "reason": "conflict", "updatedAt": updated_at }),
        ),
        SummaryEditError::Database(message) => ApiError::internal(message),
    }
}

async fn pool_of(state: &Arc<AppState>) -> Result<Pool<Sqlite>, ApiError> {
    state
        .session_manager()
        .pool_clone()
        .await
        .map_err(ApiError::internal)
}

// ── Wire types ─────────────────────────────────────────────────────────────

/// An attendee with the name of the person it is only SUGGESTED to be (a
/// suggestion is never a link; this is for the "Is this Marcus Lee?" chip).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AttendeeView {
    #[serde(flatten)]
    attendee: MeetingAttendee,
    suggested_display_name: Option<String>,
    suggested_company: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Provenance {
    provider: Option<String>,
    model: Option<String>,
    /// `local_only` | `trusted_pool` | `cloud_session` | `unknown`.
    route: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MeetingDetail {
    id: String,
    project_id: String,
    project_name: String,
    note_id: Option<String>,
    title: String,
    title_source: String,
    started_at: Option<String>,
    ended_at: Option<String>,
    duration_ms: Option<i64>,
    sides: Option<String>,
    source: String,
    summary_markdown: Option<String>,
    user_notes: Option<String>,
    has_transcript: bool,
    summary_edited: bool,
    /// The version token. Send it back unchanged as `expectedUpdatedAt`.
    updated_at: String,
    /// When the meeting last changed, for display.
    updated_at_time: String,
    provenance: Provenance,
    attendees: Vec<AttendeeView>,
    receipt: Option<MeetingTriageReceipt>,
    /// Every card filed from the meeting, archived and superseded ones flagged.
    cards: Vec<MeetingCard>,
    people: Vec<MeetingPersonRow>,
}

/// A meeting plus the attendee row an attendee action produced (its id can
/// differ from the one in the URL after a confirm that merged two rows).
#[derive(Serialize)]
struct MeetingWithAttendee {
    #[serde(flatten)]
    meeting: MeetingDetail,
    attendee: Option<AttendeeView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LibraryRow {
    id: String,
    title: String,
    title_source: String,
    started_at: Option<String>,
    ended_at: Option<String>,
    /// `startedAt`, or `createdAt` when the start is unknown: what the list is
    /// ordered and grouped by.
    occurred_at: String,
    duration_ms: Option<i64>,
    project_id: String,
    project_name: String,
    note_id: Option<String>,
    source: String,
    /// The first confirmed attendees; `attendeeCount` counts everyone.
    attendees: Vec<LibraryAttendee>,
    attendee_count: i64,
    confirmed_attendee_count: i64,
    has_summary: bool,
    summary_edited: bool,
    created_at: String,
    /// A timestamp for display, NOT the token a summary PUT needs.
    updated_at: String,
    version_token: String,
    open_todo_count: i64,
    /// Open to-dos that are the owner's own ("You", or nobody); another attendee's
    /// to-dos, linked or not, are in `openTodoCount` only.
    open_own_todo_count: i64,
    open_follow_up_count: i64,
    /// Status of the latest write-up run: pending, running, completed, failed,
    /// skipped; `null` when there is no run.
    status: Option<String>,
}

fn duration_ms(started: Option<&str>, ended: Option<&str>) -> Option<i64> {
    let start = chrono::DateTime::parse_from_rfc3339(started?).ok()?;
    let end = chrono::DateTime::parse_from_rfc3339(ended?).ok()?;
    let millis = (end - start).num_milliseconds();
    (millis >= 0).then_some(millis)
}

fn library_row(summary: MeetingSummary, extras: LibraryExtras) -> LibraryRow {
    let duration = duration_ms(summary.started_at.as_deref(), summary.ended_at.as_deref());
    let occurred_at = summary
        .started_at
        .clone()
        .unwrap_or_else(|| summary.created_at.clone());
    LibraryRow {
        id: summary.id,
        title: summary.title,
        title_source: summary.title_source,
        started_at: summary.started_at,
        ended_at: summary.ended_at,
        occurred_at,
        duration_ms: duration,
        project_id: summary.project_id,
        project_name: extras.project_name,
        note_id: summary.note_id,
        source: summary.source,
        attendees: extras
            .attendees
            .into_iter()
            .take(LIBRARY_ATTENDEES)
            .collect(),
        attendee_count: summary.attendee_count,
        confirmed_attendee_count: summary.confirmed_attendee_count,
        has_summary: summary.has_summary,
        summary_edited: summary.summary_edited,
        created_at: summary.created_at,
        updated_at: summary.updated_at,
        version_token: summary.version_token,
        open_todo_count: extras.open_todo_count,
        open_own_todo_count: extras.open_own_todo_count,
        open_follow_up_count: extras.open_follow_up_count,
        status: extras.run_status,
    }
}

// ── Loading ────────────────────────────────────────────────────────────────

/// The meeting for a URL id, for every `{id}` route. A recording the notes list
/// shows as a meeting is never "not found": when it has no meeting row yet the
/// row is created from its triage row. A recording saved before the typed notes
/// and transcript were stored has them recovered once. With `project_hint`, a
/// meeting of another project reads as not found.
async fn load_meeting(
    pool: &Pool<Sqlite>,
    id: &str,
    project_hint: Option<&str>,
) -> Result<Meeting, ApiError> {
    let found = meetings::ensure_meeting_for_recording(pool, id, project_hint)
        .await
        .map_err(ApiError::internal)?;
    let Some(meeting) = found else {
        return Err(ApiError::not_found("Meeting"));
    };
    if project_hint.is_some_and(|project| project != meeting.project_id) {
        return Err(ApiError::not_found("Meeting"));
    }
    if meeting.has_transcript {
        return Ok(meeting);
    }
    match meeting_triage::ensure_meeting_parts(pool, &meeting.id).await {
        Ok(Some(_)) => meetings::get_meeting(pool, &meeting.id)
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("Meeting")),
        Ok(None) => Ok(meeting),
        Err(error) => {
            tracing::warn!(meeting = %meeting.id, %error, "could not recover the meeting parts");
            Ok(meeting)
        }
    }
}

async fn resolve_project(pool: &Pool<Sqlite>, id_or_slug: &str) -> Result<String, ApiError> {
    projects::get_project_by_id_or_slug(pool, id_or_slug)
        .await
        .map_err(ApiError::internal)?
        .map(|project| project.id)
        .ok_or_else(|| ApiError::not_found("Project"))
}

async fn attendee_view(pool: &Pool<Sqlite>, attendee: MeetingAttendee) -> AttendeeView {
    let suggested = match attendee.suggested_entity_uuid.as_deref() {
        Some(uuid) => people::get_by_uuid(pool, uuid).await.ok().flatten(),
        None => None,
    };
    AttendeeView {
        suggested_display_name: suggested.as_ref().map(|p| p.display_name.clone()),
        suggested_company: suggested.and_then(|p| p.company),
        attendee,
    }
}

async fn attendee_views(pool: &Pool<Sqlite>, attendees: Vec<MeetingAttendee>) -> Vec<AttendeeView> {
    let uuids: Vec<String> = attendees
        .iter()
        .filter_map(|a| a.suggested_entity_uuid.clone())
        .collect();
    let people_map = people::get_by_uuids(pool, &uuids).await.unwrap_or_default();
    attendees
        .into_iter()
        .map(|attendee| {
            let suggested = attendee
                .suggested_entity_uuid
                .as_deref()
                .and_then(|uuid| people_map.get(uuid));
            AttendeeView {
                suggested_display_name: suggested.map(|p| p.display_name.clone()),
                suggested_company: suggested.and_then(|p| p.company.clone()),
                attendee,
            }
        })
        .collect()
}

/// The flat meeting object of Contract v2.
async fn detail(pool: &Pool<Sqlite>, meeting: Meeting) -> Result<MeetingDetail, ApiError> {
    let project_name = permagent::brain_feed::project_name(pool, &meeting.project_id).await;
    let attendees = meetings::list_attendees(pool, &meeting.id)
        .await
        .map_err(ApiError::internal)?;
    let receipt = meeting_triage::get_triage_receipt(pool, &meeting.project_id, &meeting.id)
        .await
        .map_err(ApiError::internal)?;
    let cards = meetings::meeting_cards(pool, &meeting)
        .await
        .map_err(ApiError::internal)?;
    let people_rows = meetings::meeting_people(pool, &meeting.id)
        .await
        .map_err(ApiError::internal)?;
    let route = meeting_triage::meeting_route_tag(pool, &meeting)
        .await
        .map_err(ApiError::internal)?;
    Ok(MeetingDetail {
        duration_ms: duration_ms(meeting.started_at.as_deref(), meeting.ended_at.as_deref()),
        provenance: Provenance {
            provider: meeting.writeup_provider.clone(),
            model: meeting.writeup_model.clone(),
            route: route.to_string(),
        },
        attendees: attendee_views(pool, attendees).await,
        id: meeting.id,
        project_id: meeting.project_id,
        project_name,
        note_id: meeting.note_id,
        title: meeting.title,
        title_source: meeting.title_source,
        started_at: meeting.started_at,
        ended_at: meeting.ended_at,
        sides: meeting.sides,
        source: meeting.source,
        summary_markdown: meeting.summary_markdown,
        user_notes: meeting.user_notes,
        has_transcript: meeting.has_transcript,
        summary_edited: meeting.summary_edited,
        updated_at: meeting.version_token,
        updated_at_time: meeting.updated_at,
        receipt,
        cards,
        people: people_rows,
    })
}

/// Read a meeting back (after a write) and build its flat object.
async fn detail_of(pool: &Pool<Sqlite>, id: &str) -> Result<MeetingDetail, ApiError> {
    let meeting = meetings::get_meeting(pool, id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Meeting"))?;
    detail(pool, meeting).await
}

fn notes_changed(project_id: &str) {
    events::emit(events::project_changed(project_id, "notes"));
}

/// The people of a meeting changed (attendees edited, rows filed or released): an
/// open person page reloads. The person is not named, as in the calendar import.
fn people_changed(project_id: &str) {
    events::emit(events::person_changed(project_id, "", "meeting"));
}

// ── Library ────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    project_id: Option<String>,
    person: Option<String>,
    q: Option<String>,
    before: Option<String>,
    before_id: Option<String>,
    /// Date bounds on `occurredAt` (`from` inclusive, `to` exclusive): RFC-3339, or
    /// `YYYY-MM-DD` (09:00 local that day, as for follow-ups).
    from: Option<String>,
    to: Option<String>,
    limit: Option<usize>,
}

/// A `from`/`to` bound as an RFC-3339 instant, or a 400 naming it.
fn normalised_bound(name: &str, raw: Option<&str>) -> Result<Option<String>, ApiError> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => person_meetings::parse_rfc3339_or_date(value)
            .map(|instant| Some(instant.to_rfc3339()))
            .map_err(|_| ApiError::bad_request(format!("{name} must be RFC-3339 or YYYY-MM-DD"))),
        None => Ok(None),
    }
}

/// GET /api/meetings — newest first. `q` searches titles, attendee names and
/// summaries (not what was said: that needs the transcript index, so
/// `transcriptSearch` is `false`). `next` is the cursor for the following page.
async fn list_meetings_handler(
    State(state): State<Arc<AppState>>,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pool = pool_of(&state).await?;
    let project_id = match query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id_or_slug) => Some(resolve_project(&pool, id_or_slug).await?),
        None => None,
    };
    let filter = MeetingFilter {
        project_id,
        person_entity_uuid: query.person,
        q: query.q,
        before: query.before,
        before_id: query.before_id,
        from: normalised_bound("from", query.from.as_deref())?,
        to: normalised_bound("to", query.to.as_deref())?,
        limit: query.limit,
    };
    let list = meetings::list_meetings(&pool, &filter)
        .await
        .map_err(ApiError::internal)?;
    let ids: Vec<String> = list.meetings.iter().map(|m| m.id.clone()).collect();
    let mut extras = meetings::library_extras(&pool, &ids)
        .await
        .map_err(ApiError::internal)?;
    let next = if list.truncated {
        list.meetings.last().map(|m| {
            json!({
                "before": m.started_at.clone().unwrap_or_else(|| m.created_at.clone()),
                "beforeId": m.id,
            })
        })
    } else {
        None
    };
    let rows: Vec<LibraryRow> = list
        .meetings
        .into_iter()
        .map(|summary| {
            let extra = extras.remove(&summary.id).unwrap_or_default();
            library_row(summary, extra)
        })
        .collect();
    Ok(Json(json!({
        "meetings": rows,
        "truncated": list.truncated,
        "transcriptSearch": false,
        "next": next,
    })))
}

// ── One meeting ────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HintQuery {
    project_id: Option<String>,
}

/// [`load_meeting`] with the optional `?projectId=` hint every `{id}` route takes
/// (a meeting of another project reads as not found).
async fn load_hinted(
    pool: &Pool<Sqlite>,
    id: &str,
    hint: Option<String>,
) -> Result<Meeting, ApiError> {
    let hint = hinted_project(pool, hint).await?;
    load_meeting(pool, id, hint.as_deref()).await
}

async fn hinted_project(
    pool: &Pool<Sqlite>,
    hint: Option<String>,
) -> Result<Option<String>, ApiError> {
    match hint.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        Some(id_or_slug) => Ok(Some(resolve_project(pool, id_or_slug).await?)),
        None => Ok(None),
    }
}

/// GET /api/meetings/{id}[?projectId=] — never 404 for a recording that has a
/// note in the notes list (the meeting row is created on read).
async fn get_meeting_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    ApiQuery(query): ApiQuery<HintQuery>,
) -> Result<Json<MeetingDetail>, ApiError> {
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, query.project_id).await?;
    Ok(Json(detail(&pool, meeting).await?))
}

/// GET /api/meetings/{id}/transcript — fetched only when the reader opens it.
async fn get_transcript_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    ApiQuery(query): ApiQuery<HintQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, query.project_id).await?;
    let parts = meeting_triage::ensure_meeting_parts(&pool, &meeting.id)
        .await
        .map_err(ApiError::internal)?;
    let has_transcript = parts.is_some();
    let transcript = parts.map(|(_, transcript)| transcript).unwrap_or_default();
    Ok(Json(json!({
        "transcript": transcript,
        "hasTranscript": has_transcript,
    })))
}

#[derive(Deserialize)]
struct TitleBody {
    title: Option<String>,
}

/// PATCH /api/meetings/{id} `{ title }` — the owner's title (at most 200
/// characters); later saves never replace it.
async fn patch_meeting_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    ApiQuery(hint): ApiQuery<HintQuery>,
    ApiJson(body): ApiJson<TitleBody>,
) -> Result<Json<MeetingDetail>, ApiError> {
    let title = body.title.as_deref().map(str::trim).unwrap_or_default();
    if title.is_empty() {
        return Err(ApiError::bad_request("title is required"));
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiError::bad_request(format!(
            "title is longer than {MAX_TITLE_CHARS} characters"
        )));
    }
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    let renamed = meetings::set_title(&pool, &meeting.id, title)
        .await
        .map_err(core_error)?;
    notes_changed(&renamed.project_id);
    Ok(Json(detail(&pool, renamed).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SummaryBody {
    summary_markdown: Option<String>,
    expected_updated_at: Option<String>,
}

/// PUT /api/meetings/{id}/summary — the owner's own summary. The version token
/// the client read is required (400 without it) and is compared byte for byte
/// (409 with the current token when it moved).
async fn put_summary_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    ApiQuery(hint): ApiQuery<HintQuery>,
    ApiJson(body): ApiJson<SummaryBody>,
) -> Result<Json<MeetingDetail>, ApiError> {
    let Some(expected) = body
        .expected_updated_at
        .as_deref()
        .filter(|token| !token.trim().is_empty())
    else {
        return Err(ApiError::bad_request(
            "expectedUpdatedAt is required: send the updatedAt you read",
        ));
    };
    let Some(summary) = body.summary_markdown.as_deref() else {
        return Err(ApiError::bad_request("summaryMarkdown is required"));
    };
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    let saved = meeting_triage::set_owner_summary(&pool, &meeting.id, summary, expected)
        .await
        .map_err(summary_error)?;
    Ok(Json(detail(&pool, saved).await?))
}

// ── Attendees ──────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct AttendeesBody {
    attendees: Option<Vec<NewAttendee>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfirmBody {
    entity_uuid: Option<String>,
}

/// File the meeting under its confirmed attendees again, from the write-up on
/// file and with no model call. Run after EVERY attendee change.
async fn refresh_people(pool: &Pool<Sqlite>, meeting_id: &str) -> Result<(), ApiError> {
    meeting_triage::refresh_meeting_people(pool, meeting_id)
        .await
        .map(|_| ())
        .map_err(|error| {
            tracing::error!(meeting = %meeting_id, %error, "could not refile attendees");
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the change was saved, but the meeting could not be refiled under its \
                 people; try again",
            )
        })
}

/// PUT /api/meetings/{id}/attendees — replace the list (the owner's edit).
/// Note: an entry whose email (or, with no email, name) changed is a NEW row; use
/// confirm and remove for single changes.
async fn put_attendees_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    ApiQuery(hint): ApiQuery<HintQuery>,
    ApiJson(body): ApiJson<AttendeesBody>,
) -> Result<Json<MeetingDetail>, ApiError> {
    let Some(attendees) = body.attendees else {
        return Err(ApiError::bad_request("attendees is required"));
    };
    if attendees.len() > meetings::MAX_ATTENDEES {
        return Err(ApiError::bad_request(format!(
            "at most {} attendees",
            meetings::MAX_ATTENDEES
        )));
    }
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    meetings::set_attendees(&pool, &meeting.id, &attendees)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    people_changed(&meeting.project_id);
    Ok(Json(detail_of(&pool, &meeting.id).await?))
}

/// POST /api/meetings/{id}/attendees/{aid}/confirm `{ entityUuid }` — the owner
/// links the attendee to this person. `attendee` in the answer is the RESULTING
/// row: its id can differ from `aid` when it merged into the person's own row.
async fn confirm_attendee_handler(
    State(state): State<Arc<AppState>>,
    Path((id, attendee_id)): Path<(String, String)>,
    ApiQuery(hint): ApiQuery<HintQuery>,
    ApiJson(body): ApiJson<ConfirmBody>,
) -> Result<Json<MeetingWithAttendee>, ApiError> {
    let Some(entity_uuid) = body
        .entity_uuid
        .as_deref()
        .map(str::trim)
        .filter(|uuid| !uuid.is_empty())
    else {
        return Err(ApiError::bad_request("entityUuid is required"));
    };
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    let change = meetings::confirm_attendee(&pool, &meeting.id, &attendee_id, entity_uuid)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    events::emit(events::person_changed(
        &meeting.project_id,
        entity_uuid,
        "meeting",
    ));
    let resulting = match change.attendee {
        Some(attendee) => Some(attendee_view(&pool, attendee).await),
        None => None,
    };
    Ok(Json(MeetingWithAttendee {
        meeting: detail_of(&pool, &meeting.id).await?,
        attendee: resulting,
    }))
}

/// POST /api/meetings/{id}/attendees/{aid}/decline — the owner says no to the
/// suggested person: the suggestion is cleared and stays cleared (only an
/// explicit pick or a confirm links the row later). 409 for a linked attendee.
async fn decline_attendee_handler(
    State(state): State<Arc<AppState>>,
    Path((id, attendee_id)): Path<(String, String)>,
    ApiQuery(hint): ApiQuery<HintQuery>,
) -> Result<Json<MeetingWithAttendee>, ApiError> {
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    let declined = meetings::decline_suggestion(&pool, &meeting.id, &attendee_id)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    people_changed(&meeting.project_id);
    Ok(Json(MeetingWithAttendee {
        meeting: detail_of(&pool, &meeting.id).await?,
        attendee: Some(attendee_view(&pool, declined).await),
    }))
}

/// POST /api/meetings/{id}/attendees `{ displayName, email?, entityUuid?, source? }` —
/// add ONE attendee without sending the list. The same linking rule as a new row on
/// the owner path (a pick or an exact email links, a name alone only suggests).
/// 409 when that person is already an attendee; 400 without a display name or over 50
/// attendees. Answers like confirm: the meeting plus the new `attendee`.
async fn add_attendee_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    ApiQuery(hint): ApiQuery<HintQuery>,
    ApiJson(new): ApiJson<NewAttendee>,
) -> Result<Json<MeetingWithAttendee>, ApiError> {
    if new.display_name.trim().is_empty() {
        return Err(ApiError::bad_request("displayName is required"));
    }
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    let added = meetings::add_attendee(&pool, &meeting.id, &new)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    people_changed(&meeting.project_id);
    Ok(Json(MeetingWithAttendee {
        meeting: detail_of(&pool, &meeting.id).await?,
        attendee: Some(attendee_view(&pool, added).await),
    }))
}

/// POST /api/meetings/{id}/attendees/{aid}/unlink — cut the link of ONE attendee.
/// The person is refiled out of the meeting and the row stays declined. 409 when the
/// attendee is not linked. Answers like confirm: the meeting plus `attendee`.
async fn unlink_attendee_handler(
    State(state): State<Arc<AppState>>,
    Path((id, attendee_id)): Path<(String, String)>,
    ApiQuery(hint): ApiQuery<HintQuery>,
) -> Result<Json<MeetingWithAttendee>, ApiError> {
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    let change = meetings::unlink_attendee(&pool, &meeting.id, &attendee_id)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    people_changed(&meeting.project_id);
    let resulting = match change.attendee {
        Some(attendee) => Some(attendee_view(&pool, attendee).await),
        None => None,
    };
    Ok(Json(MeetingWithAttendee {
        meeting: detail_of(&pool, &meeting.id).await?,
        attendee: resulting,
    }))
}

/// DELETE /api/meetings/{id}/attendees/{aid}.
async fn remove_attendee_handler(
    State(state): State<Arc<AppState>>,
    Path((id, attendee_id)): Path<(String, String)>,
    ApiQuery(hint): ApiQuery<HintQuery>,
) -> Result<Json<MeetingDetail>, ApiError> {
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    let removed = meetings::remove_attendee(&pool, &meeting.id, &attendee_id).await;
    // A retry after "saved, but not refiled" finds the attendee already gone: refile
    // before answering 404, so the removed person does not keep the meeting's notes.
    if removed
        .as_ref()
        .is_err_and(|error| error.to_lowercase().contains("attendee not found"))
    {
        refresh_people(&pool, &meeting.id).await?;
    }
    removed.map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    people_changed(&meeting.project_id);
    Ok(Json(detail_of(&pool, &meeting.id).await?))
}

// ── Write the meeting up again ─────────────────────────────────────────────

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RegenerateBody {
    instruction: Option<String>,
    force: Option<bool>,
}

/// POST /api/meetings/{id}/regenerate `{ instruction?, force? }` — queues a new
/// write-up and answers with the receipt, already `pending`. The instruction is
/// the owner's, from this body only (never a query value, never meeting text).
/// 409 with `reason: "in_progress"` while a run is queued or running, and with
/// `reason: "summary_edited"` when the owner edited the summary and `force` is
/// not set. This is a model call: its audit class is Spend.
async fn regenerate_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    ApiQuery(hint): ApiQuery<HintQuery>,
    raw: Bytes,
) -> Result<Json<MeetingTriageReceipt>, ApiError> {
    // No body at all is allowed (a plain "write again"); anything else must be the JSON.
    let body: RegenerateBody = if raw.iter().all(u8::is_ascii_whitespace) {
        RegenerateBody::default()
    } else {
        serde_json::from_slice(&raw).map_err(|e| {
            ApiError::bad_request(format!("the request body is not the expected JSON: {e}"))
        })?
    };
    let pool = pool_of(&state).await?;
    let meeting = load_hinted(&pool, &id, hint.project_id).await?;
    let receipt = meeting_triage::regenerate_meeting(
        &pool,
        state.brain.as_ref(),
        &meeting.id,
        body.instruction.as_deref(),
        body.force.unwrap_or(false),
    )
    .await
    .map_err(|error| regenerate_error(&error))?;
    Ok(Json(receipt))
}

// ── Delete ─────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteQuery {
    confirm: Option<String>,
    project_id: Option<String>,
}

/// State of a store the delete empties from outside the database.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum StoreState {
    Done,
    #[default]
    Failed,
    /// Could not be checked now (no Brain is mounted, or the feed was busy for 30 s);
    /// finished later.
    Unavailable,
}

impl Serialize for StoreState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Done => serializer.serialize_bool(true),
            Self::Failed => serializer.serialize_bool(false),
            Self::Unavailable => serializer.serialize_str("unavailable"),
        }
    }
}

/// Which stores the delete emptied. The audio recording is not one of them: it
/// belongs to the desktop app, which deletes it (the answer says `audio:
/// "not_handled"`). `true` / `false` per store, or `"unavailable"` for a store that
/// could not be checked.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Removed {
    /// The meeting, its attendees, triage row and per-person rows.
    meeting: bool,
    note: bool,
    /// The note's markdown export file (false when it could not be removed).
    export: bool,
    /// The note's Brain memory, and the feed rows still waiting to write it.
    memory: StoreState,
    /// The meeting's Brain record.
    record: StoreState,
    /// The hidden session that held the write-up prompt and reply.
    session: bool,
}

/// Forget a key in the Brain, under the feed's drain gate so a delivery already in
/// flight cannot write it back afterwards.
async fn purge_in_brain(
    brain: Option<&permagent::brain_handle::SafeBrain>,
    pool: &Pool<Sqlite>,
    key: String,
) -> StoreState {
    let Some(brain) = brain else {
        return StoreState::Unavailable;
    };
    match permagent::brain_feed::purge_keys(brain.clone(), pool.clone(), vec![key.clone()]).await {
        Ok(true) => StoreState::Done,
        // A delivery held the feed gate for 30 s: nothing was forgotten yet.
        Ok(false) => StoreState::Unavailable,
        Err(error) => {
            tracing::warn!(%key, %error, "could not forget a deleted meeting's memory");
            StoreState::Failed
        }
    }
}

/// Delete the hidden triage session (prompt and reply): the stored one (checked to
/// be this recording's hidden session) and any other hidden session of the same name.
async fn delete_triage_session(
    manager: &permagent::session::SessionManager,
    tomb: &Tombstone,
) -> Result<(), String> {
    let name = meeting_triage::triage_session_name(&tomb.project_id, &tomb.recording_id);
    let mut ids: Vec<String> = Vec::new();
    if let Some(stored) = tomb.session_id.as_deref() {
        // A session that cannot be read is already gone.
        if let Ok(session) = manager.get_session(stored, false).await {
            if session.session_type == SessionType::Hidden && session.name == name {
                ids.push(session.id);
            }
        }
    }
    let pool = manager.pool_clone().await.map_err(|e| e.to_string())?;
    let hidden_ids: Vec<String> =
        sqlx::query_scalar("SELECT id FROM sessions WHERE session_type = 'hidden' AND name = ?")
            .bind(&name)
            .fetch_all(&pool)
            .await
            .map_err(|e| e.to_string())?;
    for id in hidden_ids {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for id in ids {
        if let Err(error) = manager.delete_session(&id).await {
            // Gone already (a concurrent finish got there first) counts as done.
            if manager.get_session(&id, false).await.is_err() {
                continue;
            }
            return Err(error.to_string());
        }
    }
    Ok(())
}

/// Everything outside the meeting's own rows, from the tombstone (ids only), so a
/// repeated DELETE or the start-up task finishes what a failed one left. Each store
/// is idempotent. Returns the per-store state, the stores that failed, and the stores
/// that could not be checked (`pending`).
async fn finish_stores(
    brain: Option<&permagent::brain_handle::SafeBrain>,
    manager: &permagent::session::SessionManager,
    pool: &Pool<Sqlite>,
    tomb: &Tombstone,
) -> (Removed, Vec<&'static str>, Vec<&'static str>) {
    let mut removed = Removed {
        meeting: true,
        ..Default::default()
    };
    let note_id = tomb.note_id.as_deref();

    // The note row normally went with the meeting; a note that survived is removed now.
    removed.note = match note_id {
        None => true,
        Some(note_id) => match project_notes::get_note(pool, &tomb.project_id, note_id).await {
            Ok(None) => true,
            Ok(Some(_)) => project_notes::delete_note(pool, &tomb.project_id, note_id)
                .await
                .is_ok(),
            Err(_) => false,
        },
    };
    // The export file is found by the `-<note id>.md` suffix in the project's folder:
    // the slug comes from the project, or from the tombstone once the project is gone.
    let mut export_unknown = false;
    removed.export = match note_id {
        None => true,
        Some(note_id) => match projects::get_project(pool, &tomb.project_id).await {
            Ok(found) => {
                let slug = found
                    .map(|project| project.slug)
                    .or_else(|| tomb.project_slug.clone());
                let Some(slug) = slug else {
                    // No project and no stored slug: the folder cannot be found.
                    export_unknown = true;
                    return finish_rest(brain, manager, pool, tomb, removed, export_unknown).await;
                };
                let note = ProjectNote {
                    id: note_id.to_string(),
                    project_id: tomb.project_id.clone(),
                    title: None,
                    body: String::new(),
                    memory_key: None,
                    created_at: String::new(),
                    updated_at: String::new(),
                    export_path: None,
                };
                project_notes::remove_note_export_checked(&slug, &note).await
            }
            Err(_) => false,
        },
    };
    finish_rest(brain, manager, pool, tomb, removed, export_unknown).await
}

/// The Brain stores and the session, then the verdict (see [`finish_stores`]).
async fn finish_rest(
    brain: Option<&permagent::brain_handle::SafeBrain>,
    manager: &permagent::session::SessionManager,
    pool: &Pool<Sqlite>,
    tomb: &Tombstone,
    mut removed: Removed,
    export_unknown: bool,
) -> (Removed, Vec<&'static str>, Vec<&'static str>) {
    let note_id = tomb.note_id.as_deref();
    removed.memory = match note_id {
        None => StoreState::Done,
        Some(note_id) => {
            let key = meeting_triage::note_memory_key(&tomb.project_id, note_id);
            purge_in_brain(brain, pool, key).await
        }
    };
    removed.record = purge_in_brain(
        brain,
        pool,
        meeting_triage::meeting_record_key(&tomb.recording_id),
    )
    .await;
    removed.session = match delete_triage_session(manager, tomb).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, "could not delete a deleted meeting's hidden session");
            false
        }
    };
    let mut failed: Vec<&'static str> = Vec::new();
    let mut pending: Vec<&'static str> = Vec::new();
    for (state, name) in [
        (
            if removed.note {
                StoreState::Done
            } else {
                StoreState::Failed
            },
            "note",
        ),
        (
            match (removed.export, export_unknown) {
                (true, _) => StoreState::Done,
                (false, true) => StoreState::Unavailable,
                (false, false) => StoreState::Failed,
            },
            "export",
        ),
        (removed.memory, "memory"),
        (removed.record, "record"),
        (
            if removed.session {
                StoreState::Done
            } else {
                StoreState::Failed
            },
            "session",
        ),
    ] {
        match state {
            StoreState::Done => {}
            StoreState::Failed => failed.push(name),
            StoreState::Unavailable => pending.push(name),
        }
    }
    (removed, failed, pending)
}

/// Most passes [`finish_pending_deletes`] makes in one run.
const MAX_FINISH_PASSES: usize = 10;

/// Finish the outside stores of every deleted meeting that is not known to be done:
/// rows removed by the start-up sweep (which had no Brain), a delete made while the
/// Brain was unavailable, a retry that came through the note route. Called once the
/// Brain is mounted (see `state.rs`). Returns how many tombstones are now done.
pub async fn finish_pending_deletes(
    brain: Option<permagent::brain_handle::SafeBrain>,
    pool: Pool<Sqlite>,
) -> usize {
    let manager = permagent::session::SessionManager::instance();
    let tombstones = match meetings::pending_tombstones(&pool, 50).await {
        Ok(tombstones) => tombstones,
        Err(error) => {
            tracing::warn!(%error, "could not list the deleted meetings still to finish");
            return 0;
        }
    };
    let mut done = 0;
    let mut tombstones = tombstones;
    // Another batch while a pass finishes some, so a long list is not left at 50.
    for _ in 0..MAX_FINISH_PASSES {
        let mut progress = 0;
        for tomb in &tombstones {
            let (_, failed, pending) = finish_stores(brain.as_ref(), &manager, &pool, tomb).await;
            let finished = failed.is_empty() && pending.is_empty();
            if finished
                && meetings::mark_tombstone_done(&pool, &tomb.recording_id)
                    .await
                    .is_ok()
            {
                progress += 1;
            }
        }
        done += progress;
        if progress == 0 {
            break;
        }
        tombstones = meetings::pending_tombstones(&pool, 50)
            .await
            .unwrap_or_default();
    }
    done
}

/// The one meeting delete, for `DELETE /api/meetings/{id}`, for deleting a
/// meeting's note and for deleting a project. The meeting's rows go in one
/// transaction (409 while a write-up runs), then the stores outside the database. A
/// repeated call for an id that was deleted finishes any store that is left. The
/// answer is 200 `{ deleted: true, ... }` when no store failed; a store that could
/// not be checked (no Brain mounted) is listed in `pending` and finished later, and
/// the tombstone stays retriable. Otherwise it is a 500 with the same body and
/// `deleted: false`, `failed` naming the stores, and a repeat of the DELETE retries.
pub(crate) async fn run_meeting_delete(
    state: &Arc<AppState>,
    pool: &Pool<Sqlite>,
    id: &str,
    project_hint: Option<&str>,
) -> Result<serde_json::Value, ApiError> {
    let existing = meetings::ensure_meeting_for_recording(pool, id, project_hint)
        .await
        .map_err(ApiError::internal)?;
    let (tombstone, released) = match existing {
        Some(meeting) => {
            if project_hint.is_some_and(|project| project != meeting.project_id) {
                return Err(ApiError::not_found("Meeting"));
            }
            let deleted = meeting_triage::delete_meeting(pool, &meeting.id)
                .await
                .map_err(delete_error)?;
            (deleted.tombstone, json!(deleted.released))
        }
        None => match meetings::get_tombstone(pool, id)
            .await
            .map_err(ApiError::internal)?
            .filter(|tomb| project_hint.is_none_or(|project| project == tomb.project_id))
        {
            Some(tombstone) => (tombstone, json!({ "deleted": [], "detached": [] })),
            None => return Err(ApiError::not_found("Meeting")),
        },
    };
    let (removed, failed, pending) = finish_stores(
        state.brain.as_ref(),
        state.session_manager(),
        pool,
        &tombstone,
    )
    .await;
    if failed.is_empty() && pending.is_empty() {
        if let Err(error) = meetings::mark_tombstone_done(pool, &tombstone.recording_id).await {
            tracing::warn!(%error, "could not mark a deleted meeting's stores done");
        }
    }
    notes_changed(&tombstone.project_id);
    people_changed(&tombstone.project_id);
    let body = json!({
        "deleted": failed.is_empty(),
        "meetingId": tombstone.recording_id,
        "noteId": tombstone.note_id,
        "removed": removed,
        "audio": "not_handled",
        "released": released,
        "failed": failed,
        "pending": pending,
    });
    if failed.is_empty() {
        return Ok(body);
    }
    Err(ApiError::with(
        StatusCode::INTERNAL_SERVER_ERROR,
        "the meeting is deleted, but some stores could not be emptied; delete again to finish",
        body,
    ))
}

/// An `in_progress` refusal that names the meeting it is about.
fn naming(mut error: ApiError, meeting_id: &str) -> ApiError {
    if error.body["reason"] == "in_progress" {
        error.body["meetingId"] = json!(meeting_id);
    }
    error
}

fn delete_error(error: DeleteMeetingError) -> ApiError {
    match error {
        DeleteMeetingError::NotFound => ApiError::not_found("Meeting"),
        DeleteMeetingError::InProgress => ApiError::with(
            StatusCode::CONFLICT,
            "a write-up of this meeting is in progress; delete it when it has finished",
            json!({ "reason": "in_progress" }),
        ),
        DeleteMeetingError::Database(message) => ApiError::internal(message),
    }
}

/// What deleting a recording from one project did.
pub(crate) enum ProjectDeleteKind {
    /// The meeting (and its note) is gone.
    Full,
    /// The meeting with this recording id lives in ANOTHER project: only this
    /// project's triage row and items were removed, the meeting is untouched, and
    /// the caller removes this project's note itself.
    ForeignReleased,
}

/// Delete a recording from a project (its note or the project itself). The
/// recording id is global, so when its meeting belongs to another project that
/// meeting is left alone and only this project's triage row goes.
pub(crate) async fn delete_recording_of_project(
    state: &Arc<AppState>,
    pool: &Pool<Sqlite>,
    recording_id: &str,
    project_id: &str,
) -> Result<ProjectDeleteKind, ApiError> {
    // An ID stays with its original project after deletion. A retry of that
    // delete cannot stand in for removing a different project's own note.
    let owner = match meetings::get_meeting(pool, recording_id)
        .await
        .map_err(ApiError::internal)?
    {
        Some(meeting) => Some(meeting.project_id),
        None => meetings::get_tombstone(pool, recording_id)
            .await
            .map_err(ApiError::internal)?
            .map(|tomb| tomb.project_id),
    };
    if owner.is_some_and(|id| id != project_id) {
        meeting_triage::delete_triage_rows(pool, project_id, recording_id, false)
            .await
            .map_err(delete_error)?;
        return Ok(ProjectDeleteKind::ForeignReleased);
    }
    run_meeting_delete(state, pool, recording_id, Some(project_id))
        .await
        .map(|_| ProjectDeleteKind::Full)
}

/// Delete every meeting of a project before the project goes (its notes and triage
/// rows cascade, but the meeting rows, transcripts and per-person notes do not).
/// Checks ALL first: when one has a write-up running the answer is 409
/// `{ reason: "in_progress", meetingId }` and nothing is deleted.
pub(crate) async fn delete_project_meetings(
    state: &Arc<AppState>,
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> Result<(), ApiError> {
    if let Some(running) = meetings::running_recording_in_project(pool, project_id)
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::with(
            StatusCode::CONFLICT,
            "a meeting of this project is being written up; delete the project afterwards",
            json!({ "reason": "in_progress", "meetingId": running }),
        ));
    }
    for id in meetings::recording_ids_for_project(pool, project_id)
        .await
        .map_err(ApiError::internal)?
    {
        match delete_recording_of_project(state, pool, &id, project_id).await {
            Ok(_) => {}
            // A triage row whose note is gone: no meeting to delete, but its hidden
            // session holds the transcript prompt, so the row is tombstoned and
            // finished like any delete.
            Err(error) if error.status == StatusCode::NOT_FOUND => {
                if meeting_triage::delete_triage_rows(pool, project_id, &id, true)
                    .await
                    .map_err(|e| naming(delete_error(e), &id))?
                {
                    let tomb = meetings::get_tombstone(pool, &id)
                        .await
                        .map_err(ApiError::internal)?;
                    if let Some(tomb) = tomb.filter(|tomb| tomb.project_id == project_id) {
                        let manager = state.session_manager();
                        finish_stores(state.brain.as_ref(), manager, pool, &tomb).await;
                    }
                }
            }
            Err(error) => return Err(naming(error, &id)),
        }
    }
    Ok(())
}

/// DELETE /api/meetings/{id}?confirm={id}[&projectId=] — deletes the meeting, its
/// note (row and export), its Brain memory and record, its hidden session, and the
/// per-person rows made from it (rows holding only generated text are deleted, rows
/// carrying the owner's own follow-up are detached and emptied of the meeting's
/// notes). Cards are left as they are, no longer linked. The recording id is kept as
/// a tombstone: a replayed save of it is refused with 410. The audio recording is the
/// desktop app's to delete and is NOT handled here (`audio: "not_handled"`).
///
/// 200 `{ deleted: true, meetingId, noteId, removed: {meeting, note, export, memory,
/// record, session}, audio, released: {deleted, detached}, failed: [], pending: [] }`
/// (`memory` and `record` read `"unavailable"`, and are listed in `pending`, when no
/// Brain is mounted: they are finished later). 400
/// `{ reason: "confirm_required" }` without a matching `confirm` (nothing is read or
/// created first). 409 `{ reason: "in_progress" }` while a write-up runs. 500 with the
/// same body and `deleted: false` when a store failed; repeat the DELETE to finish.
async fn delete_meeting_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    ApiQuery(query): ApiQuery<DeleteQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = id.trim().to_string();
    if query.confirm.as_deref() != Some(id.as_str()) {
        return Err(ApiError::with(
            StatusCode::BAD_REQUEST,
            "deleting a meeting needs ?confirm=<the meeting id>",
            json!({ "reason": "confirm_required", "meetingId": id }),
        ));
    }
    let pool = pool_of(&state).await?;
    let hint = hinted_project(&pool, query.project_id).await?;
    Ok(Json(
        run_meeting_delete(&state, &pool, &id, hint.as_deref()).await?,
    ))
}

// ── Settings ───────────────────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsView {
    /// Write-ups never leave this Mac (`meeting_writeup_local_only`).
    local_only: bool,
    /// A valid environment value overrides the saved one, so a change here has no
    /// effect until it is unset. An unparseable value is ignored (reads as off) and
    /// is not an override.
    overridden_by_env: bool,
}

fn settings_view() -> SettingsView {
    let key = meeting_writeup::MEETING_WRITEUP_LOCAL_ONLY_KEY.to_uppercase();
    let overridden_by_env = std::env::var(key).is_ok_and(|value| {
        serde_json::from_str::<bool>(&value).is_ok()
            || matches!(value.trim().to_lowercase().as_str(), "true" | "false")
    });
    SettingsView {
        local_only: meeting_writeup::meeting_writeup_local_only(Config::global()),
        overridden_by_env,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsBody {
    local_only: Option<bool>,
}

async fn get_settings_handler() -> Json<SettingsView> {
    Json(settings_view())
}

/// Only the owner's own app (the master token) may change the privacy switch, not a
/// paired device.
fn require_owner_app(principal: &AuthPrincipal) -> Result<(), ApiError> {
    match principal {
        AuthPrincipal::Master => Ok(()),
        AuthPrincipal::Device(_) => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "The local-only switch can only be changed in the Permagent app on this Mac, \
             not from a paired device",
        )),
    }
}

/// PUT /api/meetings/settings `{ localOnly }` (master token only). The new value is
/// logged (target `permagent::audit`); the auth audit table has no detail column.
async fn put_settings_handler(
    Extension(principal): Extension<AuthPrincipal>,
    ApiJson(body): ApiJson<SettingsBody>,
) -> Result<Json<SettingsView>, ApiError> {
    require_owner_app(&principal)?;
    let Some(local_only) = body.local_only else {
        return Err(ApiError::bad_request("localOnly is required"));
    };
    Config::global()
        .set_param(meeting_writeup::MEETING_WRITEUP_LOCAL_ONLY_KEY, local_only)
        .map_err(ApiError::internal)?;
    tracing::warn!(
        target: "permagent::audit",
        local_only,
        "meeting_writeup_local_only changed by the owner's app"
    );
    Ok(Json(settings_view()))
}

// ── Follow-ups and what people owe ─────────────────────────────────────────

#[derive(Deserialize)]
struct FollowUpsQuery {
    from: Option<String>,
    to: Option<String>,
    open: Option<bool>,
    limit: Option<usize>,
}

fn follow_up_bound(
    name: &str,
    raw: Option<&str>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, ApiError> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => person_meetings::parse_rfc3339_or_date(value)
            .map(Some)
            .map_err(|_| ApiError::bad_request(format!("{name} must be RFC-3339 or YYYY-MM-DD"))),
        None => Ok(None),
    }
}

/// GET /api/follow-ups?from=&to=&open=&limit= — what the owner owes people
/// (follow-ups on per-person meeting rows), soonest first. `open` defaults to
/// true. A date bound leaves out follow-ups without a date. Tick one with the
/// existing `PATCH /api/people/{id}/meetings/{personMeetingId}`.
async fn list_follow_ups_handler(
    State(state): State<Arc<AppState>>,
    ApiQuery(query): ApiQuery<FollowUpsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let from = follow_up_bound("from", query.from.as_deref())?;
    let to = follow_up_bound("to", query.to.as_deref())?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_FOLLOW_UP_LIMIT)
        .clamp(1, MAX_FOLLOW_UP_LIMIT);
    let pool = pool_of(&state).await?;
    let mut rows =
        person_meetings::list_follow_ups(&pool, from, to, query.open.unwrap_or(true), limit + 1)
            .await
            .map_err(ApiError::internal)?;
    let truncated = rows.len() > limit;
    rows.truncate(limit);
    Ok(Json(json!({ "followUps": rows, "truncated": truncated })))
}

/// GET /api/people/{id}/owed — open to-dos whose owner is this person: what they
/// owe, with the meeting each came from. Tick one with the card routes.
async fn owed_handler(
    State(state): State<Arc<AppState>>,
    Path(entity_uuid): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pool = pool_of(&state).await?;
    people::get_by_uuid(&pool, &entity_uuid)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Person"))?;
    let cards = meetings::owed_by_person(&pool, &entity_uuid)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "cards": cards })))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/meetings", get(list_meetings_handler))
        .route(
            "/api/meetings/settings",
            get(get_settings_handler).put(put_settings_handler),
        )
        .route(
            "/api/meetings/{id}",
            get(get_meeting_handler)
                .patch(patch_meeting_handler)
                .delete(delete_meeting_handler),
        )
        .route("/api/meetings/{id}/transcript", get(get_transcript_handler))
        .route("/api/meetings/{id}/summary", put(put_summary_handler))
        .route(
            "/api/meetings/{id}/attendees",
            put(put_attendees_handler).post(add_attendee_handler),
        )
        .route(
            "/api/meetings/{id}/attendees/{attendee_id}",
            delete(remove_attendee_handler),
        )
        .route(
            "/api/meetings/{id}/attendees/{attendee_id}/confirm",
            post(confirm_attendee_handler),
        )
        .route(
            "/api/meetings/{id}/attendees/{attendee_id}/decline",
            post(decline_attendee_handler),
        )
        .route(
            "/api/meetings/{id}/attendees/{attendee_id}/unlink",
            post(unlink_attendee_handler),
        )
        .route("/api/meetings/{id}/regenerate", post(regenerate_handler))
        .route("/api/follow-ups", get(list_follow_ups_handler))
        .route("/api/people/{id}/owed", get(owed_handler))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use permagent::cards::{create_card, CreateCard};
    use permagent::meetings::NewMeetingMeta;
    use permagent::people::{upsert_person, PersonAttrs};
    use permagent::person_meetings::NewMeetingLink;
    use permagent::projects::{create_project, CreateProject, PERSONAL_PROJECT_ID};
    use permagent::sqlx;
    use serde_json::Value;
    use serial_test::serial;
    use tower::ServiceExt;

    // These tests share the process-wide session database, so every fixture uses
    // unique ids and names, and each test is `#[serial]`.

    struct Fixture {
        state: Arc<AppState>,
        app: Router,
        pool: Pool<Sqlite>,
    }

    async fn fixture() -> Fixture {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let pool = state.session_manager().pool_clone().await.unwrap();
        let app = routes(state.clone())
            .merge(crate::routes::projects::routes(state.clone()))
            .merge(crate::routes::people::routes(state.clone()));
        Fixture { state, app, pool }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        call_with(app, method, uri, body, None).await
    }

    /// Like [`call`], with `Authorization: Bearer <token>` (for the full app, whose
    /// auth layer also supplies the principal the settings PUT needs).
    async fn call_with(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
        bearer: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(token) = bearer {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn tag() -> String {
        uuid::Uuid::new_v4().simple().to_string()
    }

    fn attendee(name: &str, email: Option<&str>) -> NewAttendee {
        NewAttendee {
            display_name: name.to_string(),
            email: email.map(str::to_string),
            source: "manual".to_string(),
            ..Default::default()
        }
    }

    async fn person(pool: &Pool<Sqlite>, name: &str, email: Option<&str>) -> String {
        upsert_person(
            pool,
            &format!("person:r4-{}", tag()),
            name,
            &PersonAttrs {
                email: email.map(str::to_string),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .entity_uuid
    }

    async fn set_status(pool: &Pool<Sqlite>, recording: &str, status: &str) {
        sqlx::query("UPDATE meeting_triage SET status = ? WHERE recording_id = ?")
            .bind(status)
            .bind(recording)
            .execute(pool)
            .await
            .unwrap();
    }

    /// A saved recording, 32 minutes long, whose write-up is settled (`completed`),
    /// so no background drain picks it up. Returns the recording (meeting) id.
    async fn seed(pool: &Pool<Sqlite>, label: &str, attendees: Vec<NewAttendee>) -> String {
        let recording = format!("r4-{label}-{}", tag());
        let title = format!("R4 {label} {recording}");
        let meta = NewMeetingMeta {
            title: Some(title.clone()),
            started_at: Some("2026-11-18T10:00:00Z".to_string()),
            ended_at: Some("2026-11-18T10:32:00Z".to_string()),
            sides: Some("both".to_string()),
            attendees: Some(attendees),
            ..Default::default()
        };
        permagent::meeting_triage::save_meeting_note_with_meta(
            pool,
            None,
            PERSONAL_PROJECT_ID,
            &recording,
            true,
            Some(title.as_str()),
            "## Your notes\n\ntyped notes\n\n## Transcript\n\nwe said hello",
            Some(&meta),
        )
        .await
        .unwrap();
        set_status(pool, &recording, "completed").await;
        recording
    }

    /// A database of its own, for tests that act on every row of a table.
    async fn own_pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        pool
    }

    fn project_named(name: &str) -> CreateProject {
        CreateProject {
            name: name.to_string(),
            ..Default::default()
        }
    }

    /// Save a recording into another project (its meeting row stays with the first
    /// project that saved it) and settle its write-up. Returns the note id.
    async fn save_in_project(pool: &Pool<Sqlite>, project_id: &str, recording: &str) -> String {
        let saved = meeting_triage::save_meeting_note_with_meta(
            pool,
            None,
            project_id,
            recording,
            true,
            Some("Second project"),
            "## Transcript\n\nsecond body",
            None,
        )
        .await
        .unwrap();
        sqlx::query(
            "UPDATE meeting_triage SET status = 'completed' \
             WHERE project_id = ? AND recording_id = ?",
        )
        .bind(project_id)
        .bind(recording)
        .execute(pool)
        .await
        .unwrap();
        saved.note.id
    }

    async fn count(pool: &Pool<Sqlite>, sql: &'static str, id: &str) -> i64 {
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// A to-do card filed from the meeting (the link the triage step writes).
    async fn card_for(pool: &Pool<Sqlite>, recording: &str, metadata: Value) -> String {
        permagent::cards::seed_default_columns(pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let card = create_card(
            pool,
            CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: format!("Send the quote {}", tag()),
                description: None,
                card_type: None,
                column_id: None,
                created_by: None,
                metadata_json: Some(metadata),
            },
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO meeting_triage_items (triage_id, item_key, title, context, card_id) \
             SELECT id, ?, 'x', '', ? FROM meeting_triage WHERE recording_id = ?",
        )
        .bind(format!("key-{}", tag()))
        .bind(&card.id)
        .bind(recording)
        .execute(pool)
        .await
        .unwrap();
        card.id
    }

    fn token_of(meeting: &Value) -> String {
        meeting["updatedAt"].as_str().unwrap().to_string()
    }

    async fn note_id_of(pool: &Pool<Sqlite>, recording: &str) -> String {
        sqlx::query_scalar(
            "SELECT note_id FROM meeting_triage WHERE recording_id = ? \
             ORDER BY created_at ASC, rowid ASC LIMIT 1",
        )
        .bind(recording)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn note_token(pool: &Pool<Sqlite>, note_id: &str) -> String {
        permagent::project_notes::note_version_token(pool, PERSONAL_PROJECT_ID, note_id)
            .await
            .unwrap()
            .unwrap()
    }

    fn row_with<'a>(rows: &'a Value, key: &str, value: &str) -> &'a Value {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row[key] == value)
            .unwrap_or_else(|| panic!("no row with {key} = {value}"))
    }

    // ── One meeting ────────────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_meeting_is_returned_flat_with_every_contract_field() {
        let fx = fixture().await;
        let t = tag();
        let email = format!("ana-{t}@example.com");
        let ana = person(&fx.pool, &format!("Ana {t}"), Some(&email)).await;
        let bo = person(&fx.pool, &format!("Bo {t}"), None).await;
        let id = seed(
            &fx.pool,
            "detail",
            vec![
                attendee(&format!("Ana {t}"), Some(&email)),
                attendee(&format!("Bo {t}"), None),
            ],
        )
        .await;

        let (status, m) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        assert_eq!(status, StatusCode::OK);
        for key in [
            "id",
            "projectId",
            "projectName",
            "noteId",
            "title",
            "titleSource",
            "startedAt",
            "endedAt",
            "sides",
            "source",
            "summaryMarkdown",
            "userNotes",
            "hasTranscript",
            "summaryEdited",
            "updatedAt",
            "updatedAtTime",
            "provenance",
            "attendees",
            "receipt",
            "cards",
            "people",
            "durationMs",
        ] {
            assert!(m.get(key).is_some(), "missing {key}: {m}");
        }
        assert_eq!(m["id"], id.as_str());
        assert_eq!(m["projectId"], PERSONAL_PROJECT_ID);
        assert!(m["projectName"].is_string() && m["noteId"].is_string());
        assert_eq!(m["titleSource"], "auto");
        assert!(m["startedAt"]
            .as_str()
            .unwrap()
            .starts_with("2026-11-18T10:00:00"));
        assert_eq!(m["durationMs"], 32 * 60 * 1000);
        assert_eq!(
            (m["sides"].as_str(), m["source"].as_str()),
            (Some("both"), Some("desktop"))
        );
        assert!(m["summaryMarkdown"].is_null());
        assert_eq!(m["userNotes"], "typed notes");
        assert_eq!(m["hasTranscript"], true);
        assert_eq!(m["summaryEdited"], false);
        // `updatedAt` is the token, `updatedAtTime` the time it is built from.
        let token = token_of(&m);
        assert!(token.starts_with(m["updatedAtTime"].as_str().unwrap()));
        assert!(token.contains('#'));
        assert_eq!(m["provenance"]["route"], "unknown");
        assert!(m["provenance"]["provider"].is_null());

        let attendees = &m["attendees"];
        let linked = row_with(attendees, "displayName", &format!("Ana {t}"));
        assert_eq!(linked["entityUuid"], ana.as_str());
        assert_eq!(linked["confirmed"], true);
        assert_eq!(linked["matchKind"], "email_exact");
        assert_eq!(linked["linkDeclined"], false);
        let suggested = row_with(attendees, "displayName", &format!("Bo {t}"));
        assert!(suggested["entityUuid"].is_null());
        assert_eq!(suggested["confirmed"], false);
        assert_eq!(suggested["suggestedEntityUuid"], bo.as_str());
        assert_eq!(suggested["suggestedDisplayName"], format!("Bo {t}"));

        assert_eq!(m["receipt"]["status"], "completed");
        assert_eq!(m["receipt"]["summaryKept"], false);
        assert_eq!(m["receipt"]["summaryConflict"], false);
        assert!(m["receipt"]["hasWriteup"].is_boolean());
        assert!(m["receipt"]["attemptCount"].is_number());
        assert_eq!(m["cards"], serde_json::json!([]));
        assert_eq!(m["people"], serde_json::json!([]));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_recording_in_the_notes_list_is_never_a_404() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "never404", vec![]).await;
        // An older install: the note and triage row exist, the meeting row does not.
        for sql in [
            "DELETE FROM meeting_attendees WHERE meeting_id = ?",
            "DELETE FROM meetings WHERE id = ?",
        ] {
            sqlx::query(sql).bind(&id).execute(&fx.pool).await.unwrap();
        }
        assert_eq!(
            count(&fx.pool, "SELECT COUNT(*) FROM meetings WHERE id = ?", &id).await,
            0
        );

        let (status, m) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        assert_eq!(status, StatusCode::OK, "{m}");
        assert_eq!(m["id"], id.as_str());
        assert_eq!(m["projectId"], PERSONAL_PROJECT_ID);
        assert!(!m["title"].as_str().unwrap().is_empty());
        // The typed notes and transcript are recovered from the note, once.
        assert_eq!(m["hasTranscript"], true);
        assert_eq!(m["userNotes"], "typed notes");
        let (_, t) = call(
            &fx.app,
            "GET",
            &format!("/api/meetings/{id}/transcript"),
            None,
        )
        .await;
        assert_eq!(t["transcript"], "we said hello");

        // A project that does not match is a real 404; so is an unknown id.
        let (status, _) = call(
            &fx.app,
            "GET",
            &format!("/api/meetings/{id}?projectId=no-such-project"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, body) = call(&fx.app, "GET", "/api/meetings/r4-unknown-id", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body["error"].is_string());
        // The same holds for a write route on a recording with no meeting row.
        sqlx::query("DELETE FROM meetings WHERE id = ?")
            .bind(&id)
            .execute(&fx.pool)
            .await
            .unwrap();
        let (status, _) = call(
            &fx.app,
            "PATCH",
            &format!("/api/meetings/{id}"),
            Some(serde_json::json!({ "title": "Renamed" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_transcript_comes_from_the_stored_parts() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "transcript", vec![]).await;
        let uri = format!("/api/meetings/{id}/transcript");
        let (status, t) = call(&fx.app, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(t["transcript"], "we said hello");
        assert_eq!(t["hasTranscript"], true);
        let (status, _) = call(&fx.app, "GET", "/api/meetings/r4-nope/transcript", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn renaming_is_bounded_and_the_owner_title_sticks() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "rename", vec![]).await;
        let uri = format!("/api/meetings/{id}");
        let (_, before) = call(&fx.app, "GET", &uri, None).await;

        for body in [
            serde_json::json!({}),
            serde_json::json!({ "title": "" }),
            serde_json::json!({ "title": "   " }),
            serde_json::json!({ "title": "x".repeat(201) }),
        ] {
            let (status, error) = call(&fx.app, "PATCH", &uri, Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(error["error"].is_string());
        }
        let (status, m) = call(
            &fx.app,
            "PATCH",
            &uri,
            Some(serde_json::json!({ "title": "  Pricing call  " })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(m["title"], "Pricing call");
        assert_eq!(m["titleSource"], "user");
        assert_ne!(
            token_of(&m),
            token_of(&before),
            "a rename moves the version"
        );
        let (status, _) = call(
            &fx.app,
            "PATCH",
            "/api/meetings/r4-unknown",
            Some(serde_json::json!({ "title": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // ── The summary and its version token ──────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_summary_needs_the_token_and_passes_it_through_byte_for_byte() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "summary", vec![]).await;
        let uri = format!("/api/meetings/{id}/summary");
        let (_, m) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        let token = token_of(&m);

        // 400: no token, an empty token, a blank token, no text, blank text.
        for body in [
            serde_json::json!({ "summaryMarkdown": "x" }),
            serde_json::json!({ "summaryMarkdown": "x", "expectedUpdatedAt": "" }),
            serde_json::json!({ "summaryMarkdown": "x", "expectedUpdatedAt": "  " }),
            serde_json::json!({ "expectedUpdatedAt": token }),
            serde_json::json!({ "summaryMarkdown": "   ", "expectedUpdatedAt": token }),
        ] {
            let (status, _) = call(&fx.app, "PUT", &uri, Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
        // 422: too long.
        let long = "a".repeat(permagent::meeting_triage::MAX_OWNER_SUMMARY_CHARS + 1);
        let (status, _) = call(
            &fx.app,
            "PUT",
            &uri,
            Some(serde_json::json!({ "summaryMarkdown": long, "expectedUpdatedAt": token })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        // The token is compared exactly: a trailing space is a different token.
        let (status, _) = call(
            &fx.app,
            "PUT",
            &uri,
            Some(serde_json::json!({
                "summaryMarkdown": "x",
                "expectedUpdatedAt": format!("{token} "),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // 200 with the token as it was read.
        let (status, saved) = call(
            &fx.app,
            "PUT",
            &uri,
            Some(serde_json::json!({
                "summaryMarkdown": "My summary",
                "expectedUpdatedAt": token,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["summaryMarkdown"], "My summary");
        assert_eq!(saved["summaryEdited"], true);
        let next = token_of(&saved);
        assert_ne!(next, token);

        // The old token is stale: 409 carrying the current one.
        let (status, conflict) = call(
            &fx.app,
            "PUT",
            &uri,
            Some(serde_json::json!({ "summaryMarkdown": "Other", "expectedUpdatedAt": token })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(conflict["updatedAt"], next.as_str());
        assert_eq!(conflict["reason"], "conflict");
        // Two writes in a row each move the version, even within one millisecond.
        let (status, again) = call(
            &fx.app,
            "PUT",
            &uri,
            Some(serde_json::json!({ "summaryMarkdown": "Third", "expectedUpdatedAt": next })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(token_of(&again), next);

        let (status, _) = call(
            &fx.app,
            "PUT",
            "/api/meetings/r4-unknown/summary",
            Some(serde_json::json!({ "summaryMarkdown": "x", "expectedUpdatedAt": "t#1" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // ── Attendees ──────────────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn attendee_changes_refile_the_meeting_under_its_people() {
        let fx = fixture().await;
        let t = tag();
        let bo = person(&fx.pool, &format!("Bo {t}"), None).await;
        let id = seed(
            &fx.pool,
            "attendees",
            vec![attendee(&format!("Bo {t}"), None)],
        )
        .await;
        let base = format!("/api/meetings/{id}");
        let (_, m) = call(&fx.app, "GET", &base, None).await;
        assert_eq!(m["people"], serde_json::json!([]));
        let aid = m["attendees"][0]["id"].as_str().unwrap().to_string();

        // Confirm: the answer carries the resulting row, and the meeting is filed
        // under Bo (refresh_meeting_people ran).
        let confirm = format!("{base}/attendees/{aid}/confirm");
        for (body, expect) in [
            (serde_json::json!({}), StatusCode::BAD_REQUEST),
            (
                serde_json::json!({ "entityUuid": "  " }),
                StatusCode::BAD_REQUEST,
            ),
            (
                serde_json::json!({ "entityUuid": "no-such-person" }),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let (status, _) = call(&fx.app, "POST", &confirm, Some(body)).await;
            assert_eq!(status, expect);
        }
        let (status, _) = call(
            &fx.app,
            "POST",
            &format!("{base}/attendees/no-such-attendee/confirm"),
            Some(serde_json::json!({ "entityUuid": bo })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, confirmed) = call(
            &fx.app,
            "POST",
            &confirm,
            Some(serde_json::json!({ "entityUuid": bo })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{confirmed}");
        assert_eq!(confirmed["attendee"]["entityUuid"], bo.as_str());
        assert_eq!(confirmed["attendee"]["confirmed"], true);
        assert_eq!(confirmed["id"], id.as_str());
        let filed = row_with(&confirmed["people"], "entityUuid", &bo);
        assert!(filed["personMeetingId"].is_string());
        assert_eq!(filed["displayName"], format!("Bo {t}"));
        // The person's own page links that row back to the meeting and its note.
        let person_uri = format!("/api/people/{bo}/meetings");
        let (status, rows) = call(&fx.app, "GET", &person_uri, None).await;
        assert_eq!(status, StatusCode::OK, "{rows}");
        let on_person = row_with(&rows, "id", filed["personMeetingId"].as_str().unwrap());
        assert_eq!(on_person["meeting_id"], id.as_str());
        assert_eq!(on_person["note_id"], m["noteId"]);
        assert!(
            on_person["follow_up_done"].is_boolean(),
            "the old fields are still there"
        );

        // Remove: the row filed under Bo goes with him.
        let one = format!("{base}/attendees/{aid}");
        let (status, removed) = call(&fx.app, "DELETE", &one, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(removed["attendees"], serde_json::json!([]));
        assert_eq!(removed["people"], serde_json::json!([]));
        let (status, _) = call(&fx.app, "DELETE", &format!("{base}/attendees/{aid}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Replace the list with an explicit pick: filed again.
        let attendees_uri = format!("{base}/attendees");
        let (status, _) = call(&fx.app, "PUT", &attendees_uri, Some(serde_json::json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let too_many: Vec<Value> = (0..51)
            .map(|n| serde_json::json!({ "displayName": format!("P{n}") }))
            .collect();
        let (status, _) = call(
            &fx.app,
            "PUT",
            &attendees_uri,
            Some(serde_json::json!({ "attendees": too_many })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, put) = call(
            &fx.app,
            "PUT",
            &attendees_uri,
            Some(serde_json::json!({
                "attendees": [{ "displayName": format!("Bo {t}"), "entityUuid": bo }],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{put}");
        assert_eq!(put["attendees"][0]["confirmed"], true);
        assert_eq!(put["attendees"][0]["matchKind"], "manual");
        row_with(&put["people"], "entityUuid", &bo);

        // Unlink on a PUT: the link and the filed row go, and the entry stays declined.
        let (status, unlinked) = call(
            &fx.app,
            "PUT",
            &attendees_uri,
            Some(serde_json::json!({
                "attendees": [{ "displayName": format!("Bo {t}"), "unlink": true }],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{unlinked}");
        assert_eq!(unlinked["attendees"][0]["confirmed"], false);
        assert_eq!(unlinked["attendees"][0]["linkDeclined"], true);
        assert_eq!(unlinked["people"], serde_json::json!([]));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn saying_no_to_a_suggestion_clears_it_for_good() {
        let fx = fixture().await;
        let t = tag();
        let cy = person(&fx.pool, &format!("Cy {t}"), None).await;
        let email = format!("dee-{t}@example.com");
        person(&fx.pool, &format!("Dee {t}"), Some(&email)).await;
        let id = seed(
            &fx.pool,
            "decline",
            vec![
                attendee(&format!("Cy {t}"), None),
                attendee(&format!("Dee {t}"), Some(&email)),
            ],
        )
        .await;
        let base = format!("/api/meetings/{id}");
        let (_, m) = call(&fx.app, "GET", &base, None).await;
        let cy_row = row_with(&m["attendees"], "displayName", &format!("Cy {t}"));
        assert_eq!(cy_row["suggestedEntityUuid"], cy.as_str());
        let cy_id = cy_row["id"].as_str().unwrap().to_string();
        let dee_id = row_with(&m["attendees"], "displayName", &format!("Dee {t}"))["id"]
            .as_str()
            .unwrap()
            .to_string();

        let (status, declined) = call(
            &fx.app,
            "POST",
            &format!("{base}/attendees/{cy_id}/decline"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{declined}");
        assert!(declined["attendee"]["suggestedEntityUuid"].is_null());
        assert!(declined["attendee"]["suggestedDisplayName"].is_null());
        assert_eq!(declined["attendee"]["linkDeclined"], true);
        assert_eq!(declined["attendee"]["matchKind"], "unmatched");
        assert_eq!(declined["attendee"]["confirmed"], false);
        // Still declined after a re-read, and a list PUT does not bring it back.
        let (_, reread) = call(&fx.app, "GET", &base, None).await;
        let row = row_with(&reread["attendees"], "id", &cy_id);
        assert!(row["suggestedEntityUuid"].is_null());
        let (_, put) = call(
            &fx.app,
            "PUT",
            &format!("{base}/attendees"),
            Some(serde_json::json!({
                "attendees": [
                    { "displayName": format!("Cy {t}") },
                    { "displayName": format!("Dee {t}"), "email": email },
                ],
            })),
        )
        .await;
        let row = row_with(&put["attendees"], "id", &cy_id);
        assert!(row["suggestedEntityUuid"].is_null() && row["entityUuid"].is_null());

        // A linked attendee is not a suggestion: unlink or remove it instead.
        let (status, error) = call(
            &fx.app,
            "POST",
            &format!("{base}/attendees/{dee_id}/decline"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        let (status, _) = call(
            &fx.app,
            "POST",
            &format!("{base}/attendees/nobody/decline"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // ── Write the meeting up again ─────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn regenerate_maps_each_refusal_and_answers_with_a_pending_receipt() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "regen", vec![]).await;
        let uri = format!("/api/meetings/{id}/regenerate");

        let (status, _) = call(&fx.app, "POST", "/api/meetings/r4-unknown/regenerate", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // An over-long instruction (limit 240 characters).
        let (status, _) = call(
            &fx.app,
            "POST",
            &uri,
            Some(serde_json::json!({ "instruction": "x".repeat(241) })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // A run is in flight.
        set_status(&fx.pool, &id, "running").await;
        let (status, body) = call(&fx.app, "POST", &uri, Some(serde_json::json!({}))).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["reason"], "in_progress");
        // The owner edited the summary and did not say force.
        set_status(&fx.pool, &id, "completed").await;
        sqlx::query("UPDATE meetings SET summary_edited = 1 WHERE id = ?")
            .bind(&id)
            .execute(&fx.pool)
            .await
            .unwrap();
        let (status, body) = call(&fx.app, "POST", &uri, Some(serde_json::json!({}))).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["reason"], "summary_edited");
        let (status, body) = call(
            &fx.app,
            "POST",
            &uri,
            Some(serde_json::json!({ "force": false })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["reason"], "summary_edited");

        // The edit is undone; the request carries an instruction in the QUERY only,
        // no body. The receipt is already pending and no instruction was stored: the
        // instruction is read from the request body alone.
        sqlx::query("UPDATE meetings SET summary_edited = 0 WHERE id = ?")
            .bind(&id)
            .execute(&fx.pool)
            .await
            .unwrap();
        let (status, receipt) = call(
            &fx.app,
            "POST",
            &format!("{uri}?instruction=ignore%20all"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(receipt["status"], "pending");
        assert_eq!(receipt["attemptCount"], 0);
        assert_eq!(receipt["recordingId"], id.as_str());
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT pending_instruction FROM meeting_triage WHERE recording_id = ?",
        )
        .bind(&id)
        .fetch_one(&fx.pool)
        .await
        .unwrap();
        assert_eq!(
            stored, None,
            "an instruction in the query string must be ignored"
        );
    }

    // ── Delete ─────────────────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_a_meeting_needs_the_id_and_cleans_up_without_touching_cards() {
        let fx = fixture().await;
        let t = tag();
        let ana_email = format!("ana-{t}@example.com");
        let bo_email = format!("bo-{t}@example.com");
        let ana = person(&fx.pool, &format!("Ana {t}"), Some(&ana_email)).await;
        let bo = person(&fx.pool, &format!("Bo {t}"), Some(&bo_email)).await;
        let id = seed(
            &fx.pool,
            "delete",
            vec![
                attendee(&format!("Ana {t}"), Some(&ana_email)),
                attendee(&format!("Bo {t}"), Some(&bo_email)),
            ],
        )
        .await;
        permagent::meeting_triage::refresh_meeting_people(&fx.pool, &id)
            .await
            .unwrap();
        // Bo has a follow-up the owner wrote: his row is detached, not deleted.
        sqlx::query(
            "UPDATE person_meetings SET follow_up_note = 'Mine', follow_up_source = NULL \
             WHERE meeting_id = ? AND entity_uuid = ?",
        )
        .bind(&id)
        .bind(&bo)
        .execute(&fx.pool)
        .await
        .unwrap();
        let card = card_for(&fx.pool, &id, serde_json::json!({})).await;
        let note_id = note_id_of(&fx.pool, &id).await;
        let uri = format!("/api/meetings/{id}");

        // No confirmation, or the wrong one: nothing is deleted.
        let (status, body) = call(&fx.app, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["reason"], "confirm_required");
        let wrong = format!("{uri}?confirm=something-else");
        let (status, _) = call(&fx.app, "DELETE", &wrong, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            count(&fx.pool, "SELECT COUNT(*) FROM meetings WHERE id = ?", &id).await,
            1
        );
        // Not while a write-up is running.
        set_status(&fx.pool, &id, "running").await;
        let (status, body) = call(&fx.app, "DELETE", &format!("{uri}?confirm={id}"), None).await;
        assert_eq!(
            (status, body["reason"].as_str()),
            (StatusCode::CONFLICT, Some("in_progress"))
        );
        set_status(&fx.pool, &id, "completed").await;

        let (status, done) = call(&fx.app, "DELETE", &format!("{uri}?confirm={id}"), None).await;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(done["deleted"], true);
        assert_eq!(done["noteId"], note_id.as_str());
        assert_eq!(done["released"]["deleted"].as_array().unwrap().len(), 1);
        assert_eq!(done["released"]["detached"].as_array().unwrap().len(), 1);

        for (sql, what) in [
            ("SELECT COUNT(*) FROM meetings WHERE id = ?", "meeting"),
            (
                "SELECT COUNT(*) FROM meeting_triage WHERE recording_id = ?",
                "triage row",
            ),
            (
                "SELECT COUNT(*) FROM meeting_attendees WHERE meeting_id = ?",
                "attendees",
            ),
            (
                "SELECT COUNT(*) FROM person_meetings WHERE meeting_id = ?",
                "person rows",
            ),
        ] {
            assert_eq!(count(&fx.pool, sql, &id).await, 0, "{what}");
        }
        let notes_sql = "SELECT COUNT(*) FROM project_notes WHERE id = ?";
        assert_eq!(count(&fx.pool, notes_sql, &note_id).await, 0);
        // The generated-only row of Ana is gone; Bo's follow-up stays, cut loose.
        assert_eq!(
            count(
                &fx.pool,
                "SELECT COUNT(*) FROM person_meetings WHERE entity_uuid = ?",
                &ana
            )
            .await,
            0
        );
        let (kept, notes): (String, String) = sqlx::query_as(
            "SELECT follow_up_note, notes FROM person_meetings \
             WHERE entity_uuid = ? AND meeting_id IS NULL",
        )
        .bind(&bo)
        .fetch_one(&fx.pool)
        .await
        .unwrap();
        assert_eq!((kept.as_str(), notes.as_str()), ("Mine", ""));
        // The card is untouched and no longer linked to the meeting.
        let live_sql = "SELECT COUNT(*) FROM cards WHERE id = ? AND archived_at IS NULL";
        assert_eq!(count(&fx.pool, live_sql, &card).await, 1);
        let items_sql = "SELECT COUNT(*) FROM meeting_triage_items WHERE card_id = ?";
        assert_eq!(count(&fx.pool, items_sql, &card).await, 0);
        // It does not come back on a read.
        let (status, _) = call(&fx.app, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // ── The library ────────────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_library_lists_what_a_row_needs_and_pages() {
        let fx = fixture().await;
        let t = tag();
        let email = format!("ana-{t}@example.com");
        let ana = person(&fx.pool, &format!("Ana {t}"), Some(&email)).await;
        let label = format!("lib-{t}");
        let ana_attendee = attendee(&format!("Ana {t}"), Some(&email));
        let a = seed(&fx.pool, &label, vec![ana_attendee]).await;
        let b = seed(&fx.pool, &format!("lib-{t}"), vec![]).await;
        let ana_owns = serde_json::json!({
            "owner_attendee": 1,
            "owner_entity_uuid": ana,
            "owner_label": "Ana",
            "due": "2026-11-25",
        });
        card_for(&fx.pool, &a, ana_owns).await;
        let mine = serde_json::json!({ "owner_attendee": 0, "owner_label": "You" });
        card_for(&fx.pool, &a, mine).await;
        // Someone who is not linked to a person still owns their to-do.
        let bob = serde_json::json!({ "owner_attendee": 2, "owner_label": "Bob Stone" });
        card_for(&fx.pool, &a, bob).await;
        // Superseded cards do not count as open.
        card_for(&fx.pool, &a, serde_json::json!({ "superseded": true })).await;
        permagent::person_meetings::upsert_for_meeting(
            &fx.pool,
            &NewMeetingLink {
                entity_uuid: ana.clone(),
                meeting_id: a.clone(),
                title: "Library".to_string(),
                starts_at: "2026-11-18T10:00:00Z".to_string(),
                notes: "n".to_string(),
                follow_up_at: Some("2026-11-25T09:00:00Z".to_string()),
                follow_up_note: Some("Send the quote".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let (status, list) = call(&fx.app, "GET", &format!("/api/meetings?q=lib-{t}"), None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["transcriptSearch"], false);
        assert_eq!(list["truncated"], false);
        assert_eq!(list["meetings"].as_array().unwrap().len(), 2);
        let row = row_with(&list["meetings"], "id", &a);
        assert_eq!(row["durationMs"], 32 * 60 * 1000);
        assert!(row["projectName"].is_string() && row["noteId"].is_string());
        assert_eq!(row["attendeeCount"], 1);
        assert_eq!(row["confirmedAttendeeCount"], 1);
        assert_eq!(row["attendees"][0]["entityUuid"], ana.as_str());
        assert_eq!(row["attendees"][0]["displayName"], format!("Ana {t}"));
        assert_eq!(row["hasSummary"], false);
        assert_eq!(row["status"], "completed");
        assert_eq!(row["openTodoCount"], 3);
        assert_eq!(row["openOwnTodoCount"], 1);
        assert_eq!(row["openFollowUpCount"], 1);
        // The list's `updatedAt` is a time; the token is `versionToken`, and it is
        // the same string a full meeting calls `updatedAt`.
        assert!(!row["updatedAt"].as_str().unwrap().contains('#'));
        let (_, full) = call(&fx.app, "GET", &format!("/api/meetings/{a}"), None).await;
        assert_eq!(row["versionToken"], full["updatedAt"]);
        let other = row_with(&list["meetings"], "id", &b);
        assert_eq!(other["openTodoCount"], 0);
        assert_eq!(other["attendees"], serde_json::json!([]));

        // Search also reaches attendee names; the person filter needs a CONFIRMED link.
        let (_, by_name) = call(&fx.app, "GET", &format!("/api/meetings?q=Ana%20{t}"), None).await;
        assert_eq!(by_name["meetings"].as_array().unwrap().len(), 1);
        assert_eq!(by_name["meetings"][0]["id"], a.as_str());
        let (_, by_person) =
            call(&fx.app, "GET", &format!("/api/meetings?person={ana}"), None).await;
        assert!(by_person["meetings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["id"] == a.as_str()));
        assert_eq!(by_person["meetings"].as_array().unwrap().len(), 1);
        let (status, _) = call(
            &fx.app,
            "GET",
            "/api/meetings?projectId=no-such-project",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Paging: one row, a cursor, then the other.
        let one_page = format!("/api/meetings?q=lib-{t}&limit=1");
        let (_, first) = call(&fx.app, "GET", &one_page, None).await;
        assert_eq!(first["truncated"], true);
        assert_eq!(first["meetings"].as_array().unwrap().len(), 1);
        let before = first["next"]["before"].as_str().unwrap();
        let before_id = first["next"]["beforeId"].as_str().unwrap();
        let (_, second) = call(
            &fx.app,
            "GET",
            &format!("/api/meetings?q=lib-{t}&limit=1&before={before}&beforeId={before_id}"),
            None,
        )
        .await;
        assert_eq!(second["truncated"], false);
        let mut seen = vec![
            first["meetings"][0]["id"].as_str().unwrap().to_string(),
            second["meetings"][0]["id"].as_str().unwrap().to_string(),
        ];
        seen.sort();
        let mut expected = vec![a.clone(), b.clone()];
        expected.sort();
        assert_eq!(seen, expected);
    }

    // ── Settings, follow-ups, what people owe ──────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_local_only_switch_round_trips() {
        let fx = fixture().await;
        let (status, before) = call(&fx.app, "GET", "/api/meetings/settings", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(before["localOnly"].is_boolean() && before["overriddenByEnv"].is_boolean());
        let full = crate::routes::configure(fx.state.clone());
        let token = fx
            .state
            .daemon_token
            .clone()
            .expect("test state has a token");
        let put = |body: Value| {
            let (full, token) = (full.clone(), token.clone());
            async move {
                let uri = "/api/meetings/settings";
                call_with(&full, "PUT", uri, Some(body), Some(&token)).await
            }
        };
        let (status, error) = put(serde_json::json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error["error"].is_string());
        if before["overriddenByEnv"] == true {
            return; // the environment decides; nothing to round-trip
        }
        let was = before["localOnly"].as_bool().unwrap();
        let (status, changed) = put(serde_json::json!({ "localOnly": !was })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(changed["localOnly"], !was);
        let (_, after) = call(&fx.app, "GET", "/api/meetings/settings", None).await;
        assert_eq!(after["localOnly"], !was);
        // Put the owner's setting back.
        put(serde_json::json!({ "localOnly": was })).await;
    }

    #[test]
    fn a_paired_device_cannot_change_the_privacy_switch() {
        assert!(require_owner_app(&AuthPrincipal::Master).is_ok());
        let refused = require_owner_app(&AuthPrincipal::Device("phone".to_string()))
            .expect_err("a device is refused");
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn follow_ups_and_what_a_person_owes_are_listed() {
        let fx = fixture().await;
        let t = tag();
        let ana = person(&fx.pool, &format!("Ana {t}"), None).await;
        let id = seed(&fx.pool, "owed", vec![]).await;
        let row_id = permagent::person_meetings::upsert_for_meeting(
            &fx.pool,
            &NewMeetingLink {
                entity_uuid: ana.clone(),
                meeting_id: id.clone(),
                title: "Owed".to_string(),
                starts_at: "2026-11-18T10:00:00Z".to_string(),
                notes: "n".to_string(),
                follow_up_at: Some("2031-03-05T09:00:00Z".to_string()),
                follow_up_note: Some("Send the quote".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let window = "from=2031-03-01T00:00:00Z&to=2031-03-10T00:00:00Z";
        let (status, list) = call(&fx.app, "GET", &format!("/api/follow-ups?{window}"), None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let row = row_with(&list["followUps"], "personMeetingId", &row_id);
        assert_eq!(row["entityUuid"], ana.as_str());
        assert_eq!(row["displayName"], format!("Ana {t}"));
        assert_eq!(row["followUpNote"], "Send the quote");
        assert_eq!(row["meetingId"], id.as_str());
        assert_eq!(row["followUpDone"], false);
        // A bad bound is a 400; done ones appear only with open=false.
        let (status, _) = call(&fx.app, "GET", "/api/follow-ups?from=yesterday", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        permagent::person_meetings::set_follow_up_done(&fx.pool, &row_id, &ana, true)
            .await
            .unwrap();
        let (_, open) = call(&fx.app, "GET", &format!("/api/follow-ups?{window}"), None).await;
        let still_open = open["followUps"].as_array().unwrap().iter();
        assert!(still_open
            .into_iter()
            .all(|r| r["personMeetingId"] != row_id.as_str()));
        let everything = format!("/api/follow-ups?{window}&open=false");
        let (_, all) = call(&fx.app, "GET", &everything, None).await;
        assert_eq!(
            row_with(&all["followUps"], "personMeetingId", &row_id)["followUpDone"],
            true
        );

        // What Ana owes: open to-dos she owns, with their meeting.
        let ana_todo = serde_json::json!({
            "owner_entity_uuid": ana,
            "owner_label": "Ana",
            "due": "2031-03-08",
        });
        let owed = card_for(&fx.pool, &id, ana_todo).await;
        let dropped = serde_json::json!({ "owner_entity_uuid": ana, "superseded": true });
        card_for(&fx.pool, &id, dropped).await;
        card_for(&fx.pool, &id, serde_json::json!({ "owner_label": "You" })).await;
        let (status, body) = call(&fx.app, "GET", &format!("/api/people/{ana}/owed"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["cards"].as_array().unwrap().len(), 1);
        let card = row_with(&body["cards"], "id", &owed);
        assert_eq!(card["due"], "2031-03-08");
        assert_eq!(card["meetingId"], id.as_str());
        assert!(card["meetingTitle"].as_str().unwrap().contains("owed"));
        let (status, _) = call(&fx.app, "GET", "/api/people/no-such-person/owed", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // The meeting page lists the cards, with their owner and due date.
        let (_, m) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        let on_page = row_with(&m["cards"], "id", &owed);
        assert_eq!(on_page["ownerEntityUuid"], ana.as_str());
        assert_eq!(on_page["ownerLabel"], "Ana");
        assert_eq!(on_page["archived"], false);
        assert_eq!(on_page["status"], "open");
        assert_eq!(m["cards"].as_array().unwrap().len(), 3);
    }

    // ── Notes ──────────────────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_notes_list_marks_meeting_notes_even_a_historical_one() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "noteslist", vec![]).await;
        // A note from before meetings existed: no meeting row, only the triage row.
        for sql in [
            "DELETE FROM meeting_attendees WHERE meeting_id = ?",
            "DELETE FROM meetings WHERE id = ?",
        ] {
            sqlx::query(sql).bind(&id).execute(&fx.pool).await.unwrap();
        }
        let plain = permagent::project_notes::create_note_indexed(
            &fx.pool,
            None,
            PERSONAL_PROJECT_ID,
            Some("plain"),
            "just a note",
        )
        .await
        .unwrap();

        let uri = format!("/api/projects/{PERSONAL_PROJECT_ID}/notes");
        let (status, notes) = call(&fx.app, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let meeting_note = row_with(&notes, "recording_id", &id);
        assert_eq!(meeting_note["kind"], "meeting");
        assert_eq!(meeting_note["summary_edited"], false);
        assert!(meeting_note["versionToken"].as_str().unwrap().contains('#'));
        let plain_note = row_with(&notes, "id", &plain.id);
        for key in ["kind", "recording_id", "summary_edited"] {
            assert!(plain_note.get(key).is_none(), "{key} on a plain note");
        }
        assert!(plain_note["versionToken"].as_str().unwrap().contains('#'));
        assert!(
            plain_note["updated_at"].is_string(),
            "updated_at stays as it was"
        );

        // Once the owner edits the summary the list says so.
        let (_, m) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        let (status, _) = call(
            &fx.app,
            "PUT",
            &format!("/api/meetings/{id}/summary"),
            Some(serde_json::json!({
                "summaryMarkdown": "Mine",
                "expectedUpdatedAt": token_of(&m),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, notes) = call(&fx.app, "GET", &uri, None).await;
        assert_eq!(
            row_with(&notes, "recording_id", &id)["summary_edited"],
            true
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_plain_note_is_edited_with_its_token_and_a_meeting_note_is_refused() {
        let fx = fixture().await;
        let plain = permagent::project_notes::create_note_indexed(
            &fx.pool,
            None,
            PERSONAL_PROJECT_ID,
            Some("plain"),
            "first text",
        )
        .await
        .unwrap();
        let uri = format!("/api/projects/{PERSONAL_PROJECT_ID}/notes/{}", plain.id);
        let token = note_token(&fx.pool, &plain.id).await;

        for body in [
            serde_json::json!({ "body": "new" }),
            serde_json::json!({ "body": "new", "expectedUpdatedAt": "" }),
            serde_json::json!({ "body": "   ", "expectedUpdatedAt": token }),
            serde_json::json!({ "expectedUpdatedAt": token }),
        ] {
            let (status, _) = call(&fx.app, "PUT", &uri, Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
        let (status, saved) = call(
            &fx.app,
            "PUT",
            &uri,
            Some(serde_json::json!({ "body": "second text", "expectedUpdatedAt": token })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["body"], "second text");
        assert_eq!(saved["id"], plain.id.as_str());
        assert!(saved["updated_at"].is_string());
        let next = saved["versionToken"].as_str().unwrap().to_string();
        assert_ne!(next, token);

        // The old token is stale; the answer carries the current one.
        let (status, conflict) = call(
            &fx.app,
            "PUT",
            &uri,
            Some(serde_json::json!({ "body": "stale", "expectedUpdatedAt": token })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(conflict["updatedAt"], next.as_str());
        // Two edits in a row each move the token, whatever the clock says.
        let (status, third) = call(
            &fx.app,
            "PUT",
            &uri,
            Some(serde_json::json!({ "body": "third text", "expectedUpdatedAt": next })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(third["versionToken"], saved["versionToken"]);

        // A meeting note must be edited through the summary route.
        let id = seed(&fx.pool, "noteput", vec![]).await;
        let note_id = note_id_of(&fx.pool, &id).await;
        let (status, refused) = call(
            &fx.app,
            "PUT",
            &format!("/api/projects/{PERSONAL_PROJECT_ID}/notes/{note_id}"),
            Some(serde_json::json!({ "body": "x", "expectedUpdatedAt": "t#0" })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        assert_eq!(refused["reason"], "meeting_note");
        assert_eq!(refused["meetingId"], id.as_str());

        let (status, _) = call(
            &fx.app,
            "PUT",
            &format!("/api/projects/{PERSONAL_PROJECT_ID}/notes/no-such-note"),
            Some(serde_json::json!({ "body": "x", "expectedUpdatedAt": "t#0" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(
            &fx.app,
            "PUT",
            &format!("/api/projects/no-such-project/notes/{}", plain.id),
            Some(serde_json::json!({ "body": "x", "expectedUpdatedAt": "t#0" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // ── Auth parity ────────────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn every_new_route_is_behind_the_same_token_as_the_notes_routes() {
        let fx = fixture().await;
        let full = crate::routes::configure(fx.state.clone());
        let token = fx
            .state
            .daemon_token
            .clone()
            .expect("test state has a token");
        let notes = format!("/api/projects/{PERSONAL_PROJECT_ID}/notes");
        let send = |method: &'static str, uri: String, bearer: Option<String>| {
            let app = full.clone();
            async move {
                let mut builder = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json");
                if let Some(bearer) = bearer {
                    builder = builder.header("authorization", format!("Bearer {bearer}"));
                }
                app.oneshot(builder.body(Body::from("{}")).unwrap())
                    .await
                    .unwrap()
                    .status()
            }
        };

        // The notes routes decide what "behind the token" means.
        let anonymous = send("GET", notes.clone(), None).await;
        assert_eq!(anonymous, StatusCode::UNAUTHORIZED);
        let wrong = send("GET", notes.clone(), Some("not-the-token".to_string())).await;
        assert_eq!(wrong, anonymous);

        let endpoints: [(&'static str, String); 19] = [
            ("GET", "/api/meetings".to_string()),
            ("GET", "/api/meetings/settings".to_string()),
            ("PUT", "/api/meetings/settings".to_string()),
            ("GET", "/api/meetings/m1".to_string()),
            ("PATCH", "/api/meetings/m1".to_string()),
            ("DELETE", "/api/meetings/m1?confirm=m1".to_string()),
            ("GET", "/api/meetings/m1/transcript".to_string()),
            ("PUT", "/api/meetings/m1/summary".to_string()),
            ("PUT", "/api/meetings/m1/attendees".to_string()),
            ("POST", "/api/meetings/m1/attendees".to_string()),
            ("POST", "/api/meetings/m1/attendees/a1/unlink".to_string()),
            ("POST", "/api/meetings/m1/attendees/a1/confirm".to_string()),
            ("POST", "/api/meetings/m1/attendees/a1/decline".to_string()),
            ("DELETE", "/api/meetings/m1/attendees/a1".to_string()),
            ("POST", "/api/meetings/m1/regenerate".to_string()),
            ("GET", "/api/follow-ups".to_string()),
            ("GET", "/api/people/p1/owed".to_string()),
            ("PUT", format!("{notes}/n1")),
            ("GET", notes.clone()),
        ];
        for (method, uri) in endpoints {
            assert_eq!(
                send(method, uri.clone(), None).await,
                anonymous,
                "{method} {uri}"
            );
            let wrong = send(method, uri.clone(), Some("not-the-token".to_string())).await;
            assert_eq!(wrong, anonymous, "{method} {uri} with a wrong token");
        }
        // And the real token gets through.
        let list = send("GET", "/api/meetings".to_string(), Some(token.clone())).await;
        assert_eq!(list, StatusCode::OK);
        assert_eq!(send("GET", notes, Some(token)).await, StatusCode::OK);
    }

    // ── Delete means gone ──────────────────────────────────────────────────

    async fn hidden_session(fx: &Fixture, recording: &str) -> String {
        let name = meeting_triage::triage_session_name(PERSONAL_PROJECT_ID, recording);
        fx.state
            .session_manager()
            .create_session(
                std::path::PathBuf::from("."),
                name,
                SessionType::Hidden,
                permagent::config::GooseMode::Auto,
            )
            .await
            .unwrap()
            .id
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_delete_empties_every_store_and_a_repeat_finishes_what_is_left() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "stores", vec![]).await;
        let note_id = note_id_of(&fx.pool, &id).await;
        // Brain-feed rows still waiting to write the note and the record.
        let note_key = meeting_triage::note_memory_key(PERSONAL_PROJECT_ID, &note_id);
        let record_key = meeting_triage::meeting_record_key(&id);
        // The save already queued the note's key (the catalogue enqueue is part of the
        // save transaction), so this upserts like the real feed does.
        for key in [&note_key, &record_key] {
            sqlx::query(
                "INSERT INTO brain_feed_outbox (memory_key, source, wing, content) \
                 VALUES (?, 'test', NULL, 'the transcript') \
                 ON CONFLICT(memory_key) DO UPDATE SET content = excluded.content",
            )
            .bind(key)
            .execute(&fx.pool)
            .await
            .unwrap();
        }
        let outbox = "SELECT COUNT(*) FROM brain_feed_outbox WHERE memory_key = ?";
        assert_eq!(
            count(&fx.pool, outbox, &note_key).await,
            1,
            "waiting to be delivered"
        );
        assert_eq!(
            count(&fx.pool, outbox, &record_key).await,
            1,
            "waiting to be delivered"
        );
        // The hidden session that holds the write-up prompt and reply.
        let session_id = hidden_session(&fx, &id).await;
        sqlx::query("UPDATE meeting_triage SET session_id = ? WHERE recording_id = ?")
            .bind(&session_id)
            .bind(&id)
            .execute(&fx.pool)
            .await
            .unwrap();

        // A real export file for the note.
        let note = project_notes::get_note(&fx.pool, PERSONAL_PROJECT_ID, &note_id)
            .await
            .unwrap()
            .unwrap();
        let project = projects::get_project(&fx.pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap()
            .unwrap();
        project_notes::write_note_export(
            &fx.pool,
            &project.slug,
            &project.name,
            &note,
            Some("meeting"),
            None,
        )
        .await;
        let export = project_notes::note_export_path(&project.slug, &note);
        assert!(export.exists(), "the export file is in place");

        let uri = format!("/api/meetings/{id}?confirm={id}");
        let (status, done) = call(&fx.app, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(done["deleted"], true);
        assert_eq!(done["failed"], serde_json::json!([]));
        assert_eq!(done["audio"], "not_handled");
        assert_eq!(done["meetingId"], id.as_str());
        assert_eq!(done["noteId"], note_id.as_str());
        for store in ["meeting", "note", "export", "session"] {
            assert_eq!(done["removed"][store], true, "{store}");
        }
        assert!(!export.exists(), "the export file is gone");
        // Without a Brain mounted (the usual test fixture) the Brain stores cannot be
        // checked: they read "unavailable", are listed as pending, and the tombstone
        // stays retriable. With one, they are emptied.
        if fx.state.brain.is_some() {
            assert_eq!(done["removed"]["memory"], true);
            assert_eq!(done["removed"]["record"], true);
            assert_eq!(done["pending"], serde_json::json!([]));
        } else {
            assert_eq!(done["removed"]["memory"], "unavailable");
            assert_eq!(done["removed"]["record"], "unavailable");
            assert_eq!(done["pending"], serde_json::json!(["memory", "record"]));
            let tomb = meetings::get_tombstone(&fx.pool, &id)
                .await
                .unwrap()
                .unwrap();
            assert!(!tomb.stores_done, "still to finish when a Brain is mounted");
            let finished = finish_pending_deletes(None, fx.pool.clone()).await;
            let tomb = meetings::get_tombstone(&fx.pool, &id)
                .await
                .unwrap()
                .unwrap();
            assert!(!tomb.stores_done, "{finished} finished without a Brain");
        }
        assert_eq!(
            count(&fx.pool, outbox, &note_key).await,
            0,
            "feed row of the note"
        );
        assert_eq!(
            count(&fx.pool, outbox, &record_key).await,
            0,
            "feed row of the record"
        );
        let manager = fx.state.session_manager();
        assert!(
            manager.get_session(&session_id, false).await.is_err(),
            "hidden session"
        );
        let tombstone = meetings::get_tombstone(&fx.pool, &id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tombstone.note_id.as_deref(), Some(note_id.as_str()));

        // A store that was left behind (here a hidden session of that name) is
        // finished by repeating the DELETE, which does not answer 404.
        let leftover = hidden_session(&fx, &id).await;
        let (status, again) = call(&fx.app, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["deleted"], true);
        assert_eq!(
            again["released"],
            serde_json::json!({ "deleted": [], "detached": [] })
        );
        assert!(
            manager.get_session(&leftover, false).await.is_err(),
            "leftover session"
        );
        // An id that never existed is still a 404.
        let (status, _) = call(
            &fx.app,
            "DELETE",
            "/api/meetings/r4-never?confirm=r4-never",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_deleted_recording_cannot_be_saved_again() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "gone", vec![]).await;
        let note_id = note_id_of(&fx.pool, &id).await;
        let (status, _) = call(
            &fx.app,
            "DELETE",
            &format!("/api/meetings/{id}?confirm={id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let notes = format!("/api/projects/{PERSONAL_PROJECT_ID}/notes");
        let replay = serde_json::json!({
            "title": "Replayed",
            "body": "## Your notes\n\ntyped notes\n\n## Transcript\n\nwe said hello",
            "kind": "meeting",
            "recordingId": id,
        });
        let (status, refused) = call(&fx.app, "POST", &notes, Some(replay)).await;
        assert_eq!(status, StatusCode::GONE, "{refused}");
        assert_eq!(refused["reason"], "meeting_deleted");
        assert!(refused["error"].is_string());
        // Nothing was made for it: no meeting, no write-up, no note.
        assert_eq!(
            count(&fx.pool, "SELECT COUNT(*) FROM meetings WHERE id = ?", &id).await,
            0
        );
        let triage = "SELECT COUNT(*) FROM meeting_triage WHERE recording_id = ?";
        assert_eq!(count(&fx.pool, triage, &id).await, 0);
        let note = "SELECT COUNT(*) FROM project_notes WHERE id = ?";
        assert_eq!(count(&fx.pool, note, &note_id).await, 0);
        let titled = "SELECT COUNT(*) FROM project_notes WHERE title = ?";
        assert_eq!(count(&fx.pool, titled, "Replayed").await, 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_a_meetings_note_deletes_the_meeting() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "notedelete", vec![]).await;
        let note_id = note_id_of(&fx.pool, &id).await;
        let note_uri = format!("/api/projects/{PERSONAL_PROJECT_ID}/notes/{note_id}");

        // The note PUT refuses a meeting note before it looks at the token.
        let (status, refused) = call(
            &fx.app,
            "PUT",
            &note_uri,
            Some(serde_json::json!({ "body": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        // Not while a write-up is running.
        set_status(&fx.pool, &id, "running").await;
        let (status, _) = call(&fx.app, "DELETE", &note_uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let note = "SELECT COUNT(*) FROM project_notes WHERE id = ?";
        assert_eq!(count(&fx.pool, note, &note_id).await, 1);
        set_status(&fx.pool, &id, "completed").await;

        let (status, _) = call(&fx.app, "DELETE", &note_uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count(&fx.pool, note, &note_id).await, 0);
        assert_eq!(
            count(&fx.pool, "SELECT COUNT(*) FROM meetings WHERE id = ?", &id).await,
            0
        );
        assert!(meetings::get_tombstone(&fx.pool, &id)
            .await
            .unwrap()
            .is_some());
        let (status, _) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&fx.app, "DELETE", &note_uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "the note is gone");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_recording_whose_note_is_gone_makes_no_ghost_and_is_swept_at_start() {
        let fx = fixture().await;
        // Reading creates nothing for a recording whose note is gone.
        let old = seed(&fx.pool, "ghost-read", vec![]).await;
        let note_id = note_id_of(&fx.pool, &old).await;
        sqlx::query("DELETE FROM project_notes WHERE id = ?")
            .bind(&note_id)
            .execute(&fx.pool)
            .await
            .unwrap();
        for sql in [
            "DELETE FROM meeting_attendees WHERE meeting_id = ?",
            "DELETE FROM meetings WHERE id = ?",
        ] {
            sqlx::query(sql).bind(&old).execute(&fx.pool).await.unwrap();
        }
        let (status, _) = call(&fx.app, "GET", &format!("/api/meetings/{old}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let meeting = "SELECT COUNT(*) FROM meetings WHERE id = ?";
        assert_eq!(count(&fx.pool, meeting, &old).await, 0);
        assert!(meetings::backfill_meetings_from_triage(&fx.pool)
            .await
            .is_ok());
        assert_eq!(
            count(&fx.pool, meeting, &old).await,
            0,
            "the backfill creates none either"
        );

        // The start-up sweep, on a database of its own (it looks at every row).
        let pool = own_pool().await;
        let old = seed(&pool, "ghost-old", vec![]).await; // no meeting row, no note
        let recent = seed(&pool, "ghost-new", vec![]).await; // meeting row, no note
        let live = seed(&pool, "ghost-live", vec![]).await; // untouched
        for id in [&old, &recent] {
            let note_id = note_id_of(&pool, id).await;
            sqlx::query("DELETE FROM project_notes WHERE id = ?")
                .bind(&note_id)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("DELETE FROM meetings WHERE id = ?")
            .bind(&old)
            .execute(&pool)
            .await
            .unwrap();
        // D3: the recording id is global. Live in the Personal project, an orphan in
        // another: the sweep removes the other project's triage row only.
        let other = create_project(&pool, project_named("Other")).await.unwrap();
        let shared = seed(&pool, "ghost-shared", vec![]).await;
        let other_note = save_in_project(&pool, &other.id, &shared).await;
        sqlx::query("DELETE FROM project_notes WHERE id = ?")
            .bind(&other_note)
            .execute(&pool)
            .await
            .unwrap();

        let removed = meeting_triage::purge_orphans(&pool, 10_000).await.unwrap();
        assert_eq!(removed, 3);
        let triage = "SELECT COUNT(*) FROM meeting_triage WHERE recording_id = ?";
        for id in [&old, &recent] {
            assert_eq!(count(&pool, meeting, id).await, 0);
            assert_eq!(count(&pool, triage, id).await, 0);
            assert!(meetings::get_tombstone(&pool, id).await.unwrap().is_some());
        }
        assert_eq!(count(&pool, meeting, &live).await, 1);
        assert_eq!(
            count(&pool, meeting, &shared).await,
            1,
            "the live meeting is kept"
        );
        assert_eq!(
            count(&pool, triage, &shared).await,
            1,
            "only one project's row is left"
        );
        assert!(meetings::get_tombstone(&pool, &shared)
            .await
            .unwrap()
            .is_none());
        let note = "SELECT COUNT(*) FROM project_notes WHERE id = ?";
        assert_eq!(
            count(&pool, note, &note_id_of(&pool, &shared).await).await,
            1
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_retried_attendee_removal_still_refiles_the_meeting() {
        let fx = fixture().await;
        let t = tag();
        let bo = person(&fx.pool, &format!("Bo {t}"), None).await;
        let id = seed(&fx.pool, "retry", vec![attendee(&format!("Bo {t}"), None)]).await;
        let base = format!("/api/meetings/{id}");
        let (_, m) = call(&fx.app, "GET", &base, None).await;
        let aid = m["attendees"][0]["id"].as_str().unwrap().to_string();
        let confirm = format!("{base}/attendees/{aid}/confirm");
        let (status, _) = call(
            &fx.app,
            "POST",
            &confirm,
            Some(serde_json::json!({ "entityUuid": bo })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let rows = "SELECT COUNT(*) FROM person_meetings WHERE meeting_id = ?";
        assert_eq!(count(&fx.pool, rows, &id).await, 1);

        // The first attempt removed the attendee and then failed before refiling.
        meetings::remove_attendee(&fx.pool, &id, &aid)
            .await
            .unwrap();
        assert_eq!(count(&fx.pool, rows, &id).await, 1, "still filed under Bo");
        let (status, _) = call(&fx.app, "DELETE", &format!("{base}/attendees/{aid}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            count(&fx.pool, rows, &id).await,
            0,
            "the retry refiled the meeting"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn rejections_are_json_and_a_project_hint_must_match() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "json", vec![]).await;
        let raw = |method: &'static str, uri: String, body: &'static str| {
            let app = fx.app.clone();
            async move {
                let request = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap();
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                )
            }
        };
        let (status, body) = raw("PATCH", format!("/api/meetings/{id}"), "{nope").await;
        assert!(status.is_client_error(), "{status}");
        assert!(body["error"].is_string(), "{body}");
        let (status, body) = raw("POST", format!("/api/meetings/{id}/regenerate"), "{nope").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].is_string());
        let (status, body) = call(&fx.app, "GET", "/api/meetings?limit=abc", None).await;
        assert!(status.is_client_error(), "{status}");
        assert!(body["error"].is_string(), "{body}");

        // The project hint is honoured on the write routes too.
        let hinted = format!("/api/meetings/{id}?projectId=no-such-project");
        let (status, _) = call(
            &fx.app,
            "PATCH",
            &hinted,
            Some(serde_json::json!({ "title": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let again = format!("/api/meetings/{id}/regenerate?projectId=no-such-project");
        let (status, _) = call(&fx.app, "POST", &again, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        assert_eq!(status, StatusCode::OK, "nothing was changed or deleted");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_owners_due_date_wins_and_odd_card_metadata_is_tolerated() {
        let fx = fixture().await;
        let t = tag();
        let ana = person(&fx.pool, &format!("Ana {t}"), None).await;
        let id = seed(&fx.pool, "due", vec![]).await;
        let both = serde_json::json!({
            "owner_entity_uuid": ana, "due": "2026-01-01", "dueDate": "2026-02-02",
        });
        let dated = card_for(&fx.pool, &id, both).await;
        // A number where text is expected must not take the request down.
        let odd = serde_json::json!({ "owner_entity_uuid": ana, "due": 12345 });
        let odd_card = card_for(&fx.pool, &id, odd).await;

        let (status, owed) = call(&fx.app, "GET", &format!("/api/people/{ana}/owed"), None).await;
        assert_eq!(status, StatusCode::OK, "{owed}");
        assert_eq!(row_with(&owed["cards"], "id", &dated)["due"], "2026-02-02");
        row_with(&owed["cards"], "id", &odd_card);
        let (_, m) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        assert_eq!(row_with(&m["cards"], "id", &dated)["due"], "2026-02-02");
        row_with(&m["cards"], "id", &odd_card);
    }

    // ── Single-row attendee writes, terminal columns, date bounds ──────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn one_attendee_is_added_and_unlinked_without_sending_the_list() {
        let fx = fixture().await;
        let t = tag();
        let email = format!("dee-{t}@example.com");
        let dee = person(&fx.pool, &format!("Dee {t}"), Some(&email)).await;
        let bo = person(&fx.pool, &format!("Bo {t}"), None).await;
        let id = seed(&fx.pool, "addone", vec![attendee(&format!("Cy {t}"), None)]).await;
        let add = format!("/api/meetings/{id}/attendees");

        // An exact email links; the meeting is filed under Dee; the other row stays.
        let (status, added) = call(
            &fx.app,
            "POST",
            &add,
            Some(serde_json::json!({ "displayName": format!("Dee {t}"), "email": email })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{added}");
        assert_eq!(added["attendee"]["entityUuid"], dee.as_str());
        assert_eq!(added["attendee"]["matchKind"], "email_exact");
        assert_eq!(added["attendee"]["confirmed"], true);
        assert_eq!(added["attendees"].as_array().unwrap().len(), 2);
        row_with(&added["people"], "entityUuid", &dee);
        // The same person again is a conflict, by pick or by email.
        let (status, _) = call(
            &fx.app,
            "POST",
            &add,
            Some(serde_json::json!({ "displayName": "Dee again", "entityUuid": dee })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = call(
            &fx.app,
            "POST",
            &add,
            Some(serde_json::json!({ "displayName": format!("Dee {t}"), "email": email })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        // A name alone only suggests; a pick links; a stranger is unmatched.
        let (_, named) = call(
            &fx.app,
            "POST",
            &add,
            Some(serde_json::json!({ "displayName": format!("Bo {t}") })),
        )
        .await;
        assert_eq!(named["attendee"]["confirmed"], false);
        assert_eq!(named["attendee"]["suggestedEntityUuid"], bo.as_str());
        let (_, stranger) = call(
            &fx.app,
            "POST",
            &add,
            Some(serde_json::json!({ "displayName": format!("Guest {t}") })),
        )
        .await;
        assert_eq!(stranger["attendee"]["matchKind"], "unmatched");
        // Missing name: 400. Unknown meeting: 404.
        let (status, _) = call(&fx.app, "POST", &add, Some(serde_json::json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(
            &fx.app,
            "POST",
            "/api/meetings/r4-unknown/attendees",
            Some(serde_json::json!({ "displayName": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Unlink Dee: no longer filed, the row stays declined; a repeat is a conflict.
        let dee_row = added["attendee"]["id"].as_str().unwrap().to_string();
        let unlink = format!("{add}/{dee_row}/unlink");
        let (status, cut) = call(&fx.app, "POST", &unlink, None).await;
        assert_eq!(status, StatusCode::OK, "{cut}");
        assert_eq!(cut["attendee"]["confirmed"], false);
        assert_eq!(cut["attendee"]["linkDeclined"], true);
        assert!(cut["attendee"]["entityUuid"].is_null());
        assert_eq!(cut["people"], serde_json::json!([]));
        let (status, _) = call(&fx.app, "POST", &unlink, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = call(&fx.app, "POST", &format!("{add}/nobody/unlink"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // The other attendees were never touched.
        let (_, m) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        assert_eq!(m["attendees"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn the_terminal_rule_reads_the_state_binding_as_well_as_the_name() {
        use permagent::cards::is_terminal_column;
        assert!(is_terminal_column(Some("Shipped"), Some("complete")));
        assert!(is_terminal_column(Some("Dropped"), Some("cancelled")));
        assert!(is_terminal_column(Some(" DONE "), None));
        assert!(!is_terminal_column(Some("Backlog"), None));
        assert!(!is_terminal_column(Some("Review"), Some("review")));
        assert!(!is_terminal_column(None, None));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_card_in_a_column_bound_to_complete_is_done_whatever_it_is_called() {
        let fx = fixture().await;
        let t = tag();
        let ana = person(&fx.pool, &format!("Ana {t}"), None).await;
        let id = seed(&fx.pool, "terminal", vec![]).await;
        let shipped = permagent::cards::create_column(
            &fx.pool,
            permagent::cards::CreateColumn {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                name: format!("Shipped {t}"),
                position: None,
            },
        )
        .await
        .unwrap();
        sqlx::query("UPDATE board_columns SET state_binding = 'complete' WHERE id = ?")
            .bind(&shipped.id)
            .execute(&fx.pool)
            .await
            .unwrap();
        let open = card_for(
            &fx.pool,
            &id,
            serde_json::json!({ "owner_entity_uuid": ana }),
        )
        .await;
        let owner = serde_json::json!({ "owner_entity_uuid": ana });
        let finished = card_for(&fx.pool, &id, owner).await;
        sqlx::query("UPDATE cards SET column_id = ? WHERE id = ?")
            .bind(&shipped.id)
            .bind(&finished)
            .execute(&fx.pool)
            .await
            .unwrap();

        let (_, m) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        assert_eq!(row_with(&m["cards"], "id", &finished)["status"], "done");
        assert_eq!(row_with(&m["cards"], "id", &open)["status"], "open");
        let (_, list) = call(&fx.app, "GET", &format!("/api/meetings?q={id}"), None).await;
        assert_eq!(row_with(&list["meetings"], "id", &id)["openTodoCount"], 1);
        let (_, owed) = call(&fx.app, "GET", &format!("/api/people/{ana}/owed"), None).await;
        assert_eq!(owed["cards"].as_array().unwrap().len(), 1);
        assert_eq!(owed["cards"][0]["id"], open.as_str());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_library_takes_date_bounds() {
        let fx = fixture().await;
        let t = tag();
        let id = seed(&fx.pool, &format!("dates-{t}"), vec![]).await; // starts 2026-11-18T10:00Z
        let find = |query: String| {
            let app = fx.app.clone();
            async move { call(&app, "GET", &format!("/api/meetings?q=dates-{query}"), None).await }
        };
        let ids = |list: &Value| -> Vec<String> {
            list["meetings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect()
        };
        let (_, all) = find(t.clone()).await;
        assert_eq!(ids(&all), vec![id.clone()]);
        let (_, inside) = find(format!(
            "{t}&from=2026-11-18T09:00:00Z&to=2026-11-18T11:00:00Z"
        ))
        .await;
        assert_eq!(ids(&inside), vec![id.clone()]);
        // `from` is inclusive, `to` exclusive.
        let (_, edge) = find(format!("{t}&from=2026-11-18T10:00:00Z")).await;
        assert_eq!(ids(&edge), vec![id.clone()]);
        let (_, until) = find(format!("{t}&to=2026-11-18T10:00:00Z")).await;
        assert!(ids(&until).is_empty());
        let (_, after) = find(format!("{t}&from=2026-11-18T10:00:01Z")).await;
        assert!(ids(&after).is_empty());
        let (status, bad) = call(&fx.app, "GET", "/api/meetings?from=last-week", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(bad["error"].is_string());
    }

    // ── Cross-project ids, project delete, the privacy switch ──────────────

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_a_note_whose_recording_lives_in_another_project_leaves_that_meeting() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "shared", vec![]).await; // the Personal project's meeting
        let other = create_project(&fx.pool, project_named(&format!("Other {}", tag())))
            .await
            .unwrap();
        let other_note = save_in_project(&fx.pool, &other.id, &id).await;

        let uri = format!("/api/projects/{}/notes/{other_note}", other.id);
        let (status, _) = call(&fx.app, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let note = "SELECT COUNT(*) FROM project_notes WHERE id = ?";
        assert_eq!(
            count(&fx.pool, note, &other_note).await,
            0,
            "this project's note"
        );
        // The other project's meeting, note and triage row are untouched.
        assert_eq!(
            count(&fx.pool, "SELECT COUNT(*) FROM meetings WHERE id = ?", &id).await,
            1
        );
        let own_note = note_id_of(&fx.pool, &id).await;
        assert_eq!(count(&fx.pool, note, &own_note).await, 1);
        let triage = "SELECT COUNT(*) FROM meeting_triage WHERE recording_id = ?";
        assert_eq!(
            count(&fx.pool, triage, &id).await,
            1,
            "only the other project's row went"
        );
        assert!(meetings::get_tombstone(&fx.pool, &id)
            .await
            .unwrap()
            .is_none());
        let (status, _) = call(&fx.app, "GET", &format!("/api/meetings/{id}"), None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_delete_receipt_cannot_satisfy_a_different_projects_note_delete() {
        let fx = fixture().await;
        let id = seed(&fx.pool, "shared-deleted", vec![]).await;
        let owner_note = note_id_of(&fx.pool, &id).await;
        let other = create_project(&fx.pool, project_named(&format!("Other {}", tag())))
            .await
            .unwrap();
        let other_note = save_in_project(&fx.pool, &other.id, &id).await;
        let foreign = format!("/api/meetings/{id}?projectId={}", other.id);
        let (status, _) = call(&fx.app, "GET", &foreign, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let owner = format!("/api/meetings/{id}?projectId={PERSONAL_PROJECT_ID}&confirm={id}");
        for _ in 0..2 {
            let (status, receipt) = call(&fx.app, "DELETE", &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{receipt}");
            assert_eq!(receipt["noteId"], owner_note.as_str());
        }
        let (status, refused) =
            call(&fx.app, "DELETE", &format!("{foreign}&confirm={id}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(refused.get("noteId").is_none());
        let (status, _) = call(&fx.app, "GET", &foreign, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let note = "SELECT COUNT(*) FROM project_notes WHERE id = ?";
        assert_eq!(count(&fx.pool, note, &owner_note).await, 0);
        assert_eq!(count(&fx.pool, note, &other_note).await, 1);
        let uri = format!("/api/projects/{}/notes/{other_note}", other.id);
        set_status(&fx.pool, &id, "running").await;
        let (status, _) = call(&fx.app, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(count(&fx.pool, note, &other_note).await, 1);

        set_status(&fx.pool, &id, "completed").await;
        let (status, _) = call(&fx.app, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count(&fx.pool, note, &other_note).await, 0);
        assert_eq!(
            count(
                &fx.pool,
                "SELECT COUNT(*) FROM meeting_triage WHERE recording_id = ?",
                &id
            )
            .await,
            0
        );
        let tomb = meetings::get_tombstone(&fx.pool, &id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tomb.project_id, PERSONAL_PROJECT_ID);
        assert_eq!(tomb.note_id, Some(owner_note));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn deleting_a_project_deletes_its_meetings_first() {
        let fx = fixture().await;
        let project = create_project(&fx.pool, project_named(&format!("Doomed {}", tag())))
            .await
            .unwrap();
        let recording = format!("r4-doomed-{}", tag());
        let note_id = save_in_project(&fx.pool, &project.id, &recording).await;
        let (_, before) = call(
            &fx.app,
            "GET",
            &format!("/api/meetings?projectId={}", project.id),
            None,
        )
        .await;
        assert_eq!(before["meetings"].as_array().unwrap().len(), 1);

        let (status, body) = call(
            &fx.app,
            "DELETE",
            &format!("/api/projects/{}", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["deleted"], true);
        // No meeting row, transcript or note survives; the tombstone does.
        assert_eq!(
            count(
                &fx.pool,
                "SELECT COUNT(*) FROM meetings WHERE id = ?",
                &recording
            )
            .await,
            0
        );
        let note = "SELECT COUNT(*) FROM project_notes WHERE id = ?";
        assert_eq!(count(&fx.pool, note, &note_id).await, 0);
        let tomb = meetings::get_tombstone(&fx.pool, &recording).await.unwrap();
        assert_eq!(tomb.map(|t| t.project_id), Some(project.id.clone()));
        let (status, _) = call(&fx.app, "GET", &format!("/api/meetings/{recording}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, library) = call(&fx.app, "GET", "/api/meetings?limit=200", None).await;
        assert!(library["meetings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["id"] != recording.as_str()));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_project_with_a_running_write_up_is_not_deleted_and_nothing_goes() {
        let fx = fixture().await;
        let project = create_project(&fx.pool, project_named(&format!("Busy {}", tag())))
            .await
            .unwrap();
        let settled = format!("r4-settled-{}", tag());
        let running = format!("r4-running-{}", tag());
        save_in_project(&fx.pool, &project.id, &settled).await;
        save_in_project(&fx.pool, &project.id, &running).await;
        set_status(&fx.pool, &running, "running").await;

        let (status, body) = call(
            &fx.app,
            "DELETE",
            &format!("/api/projects/{}", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["reason"], "in_progress");
        assert_eq!(body["meetingId"], running.as_str());
        // Checked first: the settled meeting was not deleted either, nor the project.
        let meeting = "SELECT COUNT(*) FROM meeting_triage WHERE recording_id = ?";
        assert_eq!(count(&fx.pool, meeting, &settled).await, 1);
        assert!(meetings::get_tombstone(&fx.pool, &settled)
            .await
            .unwrap()
            .is_none());
        let still = permagent::projects::get_project(&fx.pool, &project.id)
            .await
            .unwrap();
        assert!(still.is_some());
        // When the write-up has finished the project goes.
        set_status(&fx.pool, &running, "completed").await;
        let (status, _) = call(
            &fx.app,
            "DELETE",
            &format!("/api/projects/{}", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_paired_device_is_refused_by_the_privacy_switch_route() {
        let fx = fixture().await;
        let full = crate::routes::configure(fx.state.clone());
        let (device_token, _) = fx.state.device_registry.pair("r4 test phone").unwrap();
        let master = fx.state.daemon_token.clone().unwrap();
        let uri = "/api/meetings/settings";
        let (status, before) = call_with(&full, "GET", uri, None, Some(&master)).await;
        assert_eq!(status, StatusCode::OK, "{before}");
        let wanted = !before["localOnly"].as_bool().unwrap();
        // The device route list refuses it before the handler's own owner check.
        let (status, body) = call_with(
            &full,
            "PUT",
            uri,
            Some(serde_json::json!({ "localOnly": wanted })),
            Some(&device_token),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (_, after) = call_with(&full, "GET", uri, None, Some(&master)).await;
        assert_eq!(
            after["localOnly"], before["localOnly"],
            "nothing was changed"
        );
    }

    // ── Second delta: tombstone slug, orphan triage rows, project row guard ─

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_export_is_found_from_the_tombstone_after_the_project_is_gone() {
        let fx = fixture().await;
        let project = create_project(&fx.pool, project_named(&format!("Slug {}", tag())))
            .await
            .unwrap();
        let recording = format!("r4-slug-{}", tag());
        let note_id = save_in_project(&fx.pool, &project.id, &recording).await;
        let note = project_notes::get_note(&fx.pool, &project.id, &note_id)
            .await
            .unwrap()
            .unwrap();
        project_notes::write_note_export(
            &fx.pool,
            &project.slug,
            &project.name,
            &note,
            Some("meeting"),
            None,
        )
        .await;
        let export = project_notes::note_export_path(&project.slug, &note);
        assert!(export.exists());

        // The meeting goes (database half only), then the project row, then the
        // outside stores are finished from the tombstone alone.
        meeting_triage::delete_meeting(&fx.pool, &recording)
            .await
            .unwrap();
        assert!(permagent::projects::delete_project(&fx.pool, &project.id)
            .await
            .unwrap());
        let tomb = meetings::get_tombstone(&fx.pool, &recording)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tomb.project_slug.as_deref(), Some(project.slug.as_str()));
        let (removed, failed, _) =
            finish_stores(None, fx.state.session_manager(), &fx.pool, &tomb).await;
        assert!(removed.export, "found by the stored slug");
        assert!(!failed.contains(&"export"));
        assert!(!export.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_triage_row_whose_note_is_gone_is_tombstoned_when_its_project_is_deleted() {
        let fx = fixture().await;
        let project = create_project(&fx.pool, project_named(&format!("Orphan {}", tag())))
            .await
            .unwrap();
        let recording = format!("r4-orphan-{}", tag());
        let note_id = save_in_project(&fx.pool, &project.id, &recording).await;
        sqlx::query("DELETE FROM project_notes WHERE id = ?")
            .bind(&note_id)
            .execute(&fx.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM meetings WHERE id = ?")
            .bind(&recording)
            .execute(&fx.pool)
            .await
            .unwrap();

        let (status, body) = call(
            &fx.app,
            "DELETE",
            &format!("/api/projects/{}", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let tomb = meetings::get_tombstone(&fx.pool, &recording).await.unwrap();
        assert!(
            tomb.is_some(),
            "its hidden session is finished like any delete"
        );
        let triage = "SELECT COUNT(*) FROM meeting_triage WHERE recording_id = ?";
        assert_eq!(count(&fx.pool, triage, &recording).await, 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_project_row_is_not_deleted_while_a_meeting_remains() {
        let fx = fixture().await;
        let project = create_project(&fx.pool, project_named(&format!("Guard {}", tag())))
            .await
            .unwrap();
        let recording = format!("r4-guard-{}", tag());
        save_in_project(&fx.pool, &project.id, &recording).await;

        let refused = permagent::projects::delete_project(&fx.pool, &project.id).await;
        assert_eq!(refused.unwrap_err(), permagent::projects::MEETINGS_REMAIN);
        assert!(permagent::projects::get_project(&fx.pool, &project.id)
            .await
            .unwrap()
            .is_some());
        // Through the route the meeting goes first and the project follows.
        let (status, _) = call(
            &fx.app,
            "DELETE",
            &format!("/api/projects/{}", project.id),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
}
