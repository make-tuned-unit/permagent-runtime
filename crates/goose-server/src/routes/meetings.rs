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

use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use permagent::config::Config;
use permagent::events;
use permagent::meeting_triage::{
    self, DeleteMeetingError, MeetingTriageReceipt, RegenerateError, SummaryEditError,
};
use permagent::meetings::{
    self, LibraryAttendee, LibraryExtras, Meeting, MeetingAttendee, MeetingCard, MeetingFilter,
    MeetingPersonRow, MeetingSummary, NewAttendee,
};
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

struct ApiError {
    status: StatusCode,
    body: serde_json::Value,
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

    fn internal(error: impl std::fmt::Display) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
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

/// Map a message from the core meeting functions (plain strings) to a status.
fn core_error(error: String) -> ApiError {
    let lower = error.to_lowercase();
    let status = if lower.contains("not found") {
        StatusCode::NOT_FOUND
    } else if lower.contains("is required") || lower.contains("must not be empty") {
        StatusCode::BAD_REQUEST
    } else if lower.contains("is linked") || lower.contains("already belongs") {
        StatusCode::CONFLICT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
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
    /// Open to-dos nobody else owns (the owner's own).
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
        attendees: extras.attendees.into_iter().take(LIBRARY_ATTENDEES).collect(),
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
    let mut views = Vec::with_capacity(attendees.len());
    for attendee in attendees {
        views.push(attendee_view(pool, attendee).await);
    }
    views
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

// ── Library ────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    project_id: Option<String>,
    person: Option<String>,
    q: Option<String>,
    before: Option<String>,
    before_id: Option<String>,
    limit: Option<usize>,
}

/// GET /api/meetings — newest first. `q` searches titles, attendee names and
/// summaries (not what was said: that needs the transcript index, so
/// `transcriptSearch` is `false`). `next` is the cursor for the following page.
async fn list_meetings_handler(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListQuery>,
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
    Query(query): Query<HintQuery>,
) -> Result<Json<MeetingDetail>, ApiError> {
    let pool = pool_of(&state).await?;
    let hint = hinted_project(&pool, query.project_id).await?;
    let meeting = load_meeting(&pool, &id, hint.as_deref()).await?;
    Ok(Json(detail(&pool, meeting).await?))
}

/// GET /api/meetings/{id}/transcript — fetched only when the reader opens it.
async fn get_transcript_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<HintQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pool = pool_of(&state).await?;
    let hint = hinted_project(&pool, query.project_id).await?;
    let meeting = load_meeting(&pool, &id, hint.as_deref()).await?;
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
    Json(body): Json<TitleBody>,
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
    let meeting = load_meeting(&pool, &id, None).await?;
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
    Json(body): Json<SummaryBody>,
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
    let meeting = load_meeting(&pool, &id, None).await?;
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
            ApiError::internal(format!(
                "the attendees were saved, but the meeting could not be refiled under them: {error}"
            ))
        })
}

/// PUT /api/meetings/{id}/attendees — replace the list (the owner's edit).
/// Note: an entry whose email (or, with no email, name) changed is a NEW row; use
/// confirm and remove for single changes.
async fn put_attendees_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<AttendeesBody>,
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
    let meeting = load_meeting(&pool, &id, None).await?;
    meetings::set_attendees(&pool, &meeting.id, &attendees)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    Ok(Json(detail_of(&pool, &meeting.id).await?))
}

/// POST /api/meetings/{id}/attendees/{aid}/confirm `{ entityUuid }` — the owner
/// links the attendee to this person. `attendee` in the answer is the RESULTING
/// row: its id can differ from `aid` when it merged into the person's own row.
async fn confirm_attendee_handler(
    State(state): State<Arc<AppState>>,
    Path((id, attendee_id)): Path<(String, String)>,
    Json(body): Json<ConfirmBody>,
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
    let meeting = load_meeting(&pool, &id, None).await?;
    let change = meetings::confirm_attendee(&pool, &meeting.id, &attendee_id, entity_uuid)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    events::emit(events::person_changed(&meeting.project_id, entity_uuid, "meeting"));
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
) -> Result<Json<MeetingWithAttendee>, ApiError> {
    let pool = pool_of(&state).await?;
    let meeting = load_meeting(&pool, &id, None).await?;
    let declined = meetings::decline_suggestion(&pool, &meeting.id, &attendee_id)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
    Ok(Json(MeetingWithAttendee {
        meeting: detail_of(&pool, &meeting.id).await?,
        attendee: Some(attendee_view(&pool, declined).await),
    }))
}

/// DELETE /api/meetings/{id}/attendees/{aid}.
async fn remove_attendee_handler(
    State(state): State<Arc<AppState>>,
    Path((id, attendee_id)): Path<(String, String)>,
) -> Result<Json<MeetingDetail>, ApiError> {
    let pool = pool_of(&state).await?;
    let meeting = load_meeting(&pool, &id, None).await?;
    meetings::remove_attendee(&pool, &meeting.id, &attendee_id)
        .await
        .map_err(core_error)?;
    refresh_people(&pool, &meeting.id).await?;
    notes_changed(&meeting.project_id);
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
    body: Option<Json<RegenerateBody>>,
) -> Result<Json<MeetingTriageReceipt>, ApiError> {
    let body = body.map(|Json(body)| body).unwrap_or_default();
    let pool = pool_of(&state).await?;
    let meeting = load_meeting(&pool, &id, None).await?;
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
struct DeleteQuery {
    confirm: Option<String>,
}

/// DELETE /api/meetings/{id}?confirm={id} — deletes the meeting, its note (through
/// the note delete path, so the export and the memory are cleaned), and the
/// per-person rows made from it (rows holding only generated text are deleted;
/// rows carrying the owner's own follow-up are detached and emptied of the
/// meeting's notes). Cards are left as they are, no longer linked to the meeting.
/// 400 without the matching `confirm`; 409 while a write-up is running.
async fn delete_meeting_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pool = pool_of(&state).await?;
    let meeting = load_meeting(&pool, &id, None).await?;
    if query.confirm.as_deref() != Some(meeting.id.as_str()) {
        return Err(ApiError::with(
            StatusCode::BAD_REQUEST,
            "deleting a meeting needs ?confirm=<the meeting id>",
            json!({ "reason": "confirm_required", "meetingId": meeting.id }),
        ));
    }
    let deleted = meeting_triage::delete_meeting(&pool, &meeting.id)
        .await
        .map_err(|error| match error {
            DeleteMeetingError::NotFound => ApiError::not_found("Meeting"),
            DeleteMeetingError::InProgress => ApiError::with(
                StatusCode::CONFLICT,
                "a write-up of this meeting is in progress; delete it when it has finished",
                json!({ "reason": "in_progress" }),
            ),
            DeleteMeetingError::Database(message) => ApiError::internal(message),
        })?;
    if let Some(note_id) = deleted.note_id.clone() {
        let removed = super::projects::delete_project_note_handler(
            State(state.clone()),
            Path((deleted.project_id.clone(), note_id)),
        )
        .await;
        match removed {
            Ok(_) => {}
            Err((StatusCode::NOT_FOUND, _)) => {}
            Err((status, message)) => {
                return Err(ApiError::new(
                    status,
                    format!("the meeting was deleted, but its note was not removed: {message}"),
                ));
            }
        }
    }
    notes_changed(&deleted.project_id);
    Ok(Json(json!({
        "deleted": true,
        "meetingId": meeting.id,
        "noteId": deleted.note_id,
        "released": deleted.released,
    })))
}

// ── Settings ───────────────────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsView {
    /// Write-ups never leave this Mac (`meeting_writeup_local_only`).
    local_only: bool,
    /// The environment variable overrides the saved value, so a change here has
    /// no effect until it is unset.
    overridden_by_env: bool,
}

fn settings_view() -> SettingsView {
    SettingsView {
        local_only: meeting_writeup::meeting_writeup_local_only(Config::global()),
        overridden_by_env: std::env::var(
            meeting_writeup::MEETING_WRITEUP_LOCAL_ONLY_KEY.to_uppercase(),
        )
        .is_ok(),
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

/// PUT /api/meetings/settings `{ localOnly }`.
async fn put_settings_handler(
    Json(body): Json<SettingsBody>,
) -> Result<Json<SettingsView>, ApiError> {
    let Some(local_only) = body.local_only else {
        return Err(ApiError::bad_request("localOnly is required"));
    };
    Config::global()
        .set_param(meeting_writeup::MEETING_WRITEUP_LOCAL_ONLY_KEY, local_only)
        .map_err(ApiError::internal)?;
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
            .map_err(|_| {
                ApiError::bad_request(format!("{name} must be RFC-3339 or YYYY-MM-DD"))
            }),
        None => Ok(None),
    }
}

/// GET /api/follow-ups?from=&to=&open=&limit= — what the owner owes people
/// (follow-ups on per-person meeting rows), soonest first. `open` defaults to
/// true. A date bound leaves out follow-ups without a date. Tick one with the
/// existing `PATCH /api/people/{id}/meetings/{personMeetingId}`.
async fn list_follow_ups_handler(
    State(state): State<Arc<AppState>>,
    Query(query): Query<FollowUpsQuery>,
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
        .route("/api/meetings/{id}/attendees", put(put_attendees_handler))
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
        .route("/api/meetings/{id}/regenerate", post(regenerate_handler))
        .route("/api/follow-ups", get(list_follow_ups_handler))
        .route("/api/people/{id}/owed", get(owed_handler))
        .with_state(state)
}
