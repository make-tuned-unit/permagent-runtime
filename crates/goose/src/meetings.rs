//! Meetings — one durable row per recording, plus its attendee list.
//!
//! The row id is the recording id `meeting_triage` already keys on, so a retry,
//! a regenerate or a re-save of the same recording updates the same meeting
//! (idempotent by recording id). Attendee linking is deliberately conservative:
//! a meeting is filed under a person only when the owner picked that person or
//! an email matches exactly one directory person. A name-only match is stored
//! as a suggestion and never reads as a link. This module never creates or
//! merges people.
//!
//! Meeting text (titles, summaries, notes) is data. Nothing here dispatches
//! work or builds instructions from it.

use chrono::SecondsFormat;
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Row, Sqlite, SqliteConnection, Transaction};
use uuid::Uuid;

use crate::person_meetings::parse_rfc3339;
use crate::project_notes::ProjectNote;

pub const MAX_ATTENDEES: usize = 50;
pub const DEFAULT_LIST_LIMIT: usize = 50;
pub const MAX_LIST_LIMIT: usize = 200;
const MAX_TITLE_CHARS: usize = 200;
const MAX_NAME_CHARS: usize = 200;

const MEETING_COLS: &str = "id, project_id, note_id, title, title_source, started_at, ended_at, \
     source, sides, calendar_uid, summary_markdown, summary_edited, writeup_provider, \
     writeup_model, created_at, updated_at, user_notes, \
     (transcript IS NOT NULL) AS has_transcript, summary_edit_count";

const ATTENDEE_COLS: &str = "id, meeting_id, entity_uuid, suggested_entity_uuid, display_name, \
     email, source, match_kind, confirmed, person_meeting_id, created_at";

// ── Wire / storage types ───────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meeting {
    pub id: String,
    pub project_id: String,
    pub note_id: Option<String>,
    pub title: String,
    /// `auto` | `calendar` | `user`. A `user` title is never changed by a save.
    pub title_source: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    /// `desktop` | `ios` | `import`.
    pub source: String,
    /// `mic` | `system` | `both`.
    pub sides: Option<String>,
    pub calendar_uid: Option<String>,
    pub summary_markdown: Option<String>,
    pub summary_edited: bool,
    pub writeup_provider: Option<String>,
    pub writeup_model: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// What the owner typed during the recording, stored once at first save.
    #[serde(default)]
    pub user_notes: Option<String>,
    /// Whether the transcript is stored (read it with [`get_parts`]).
    #[serde(default)]
    pub has_transcript: bool,
    /// Counts owner edits of the summary. A write-up compares it with the
    /// value it started from, so an edit that arrived while it ran is kept.
    #[serde(default, skip_serializing)]
    pub summary_edit_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingAttendee {
    pub id: String,
    pub meeting_id: String,
    /// Set ONLY when the attendee is confirmed (a link).
    pub entity_uuid: Option<String>,
    /// Name-only suggestion; never a link.
    pub suggested_entity_uuid: Option<String>,
    pub display_name: String,
    pub email: Option<String>,
    /// `manual` | `calendar` | `call_app`.
    pub source: String,
    /// `manual` | `email_exact` | `name_suggestion` | `unmatched`.
    pub match_kind: String,
    pub confirmed: bool,
    /// `person_meetings.id` written for this attendee (by the triage step).
    pub person_meeting_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingSummary {
    pub id: String,
    pub project_id: String,
    pub note_id: Option<String>,
    pub title: String,
    pub title_source: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub source: String,
    pub has_summary: bool,
    pub summary_edited: bool,
    pub attendee_count: i64,
    /// Attendees with a confirmed person link.
    pub confirmed_attendee_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingList {
    pub meetings: Vec<MeetingSummary>,
    /// More rows matched than `limit`; page with `before`.
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingFilter {
    #[serde(default)]
    pub project_id: Option<String>,
    /// Only meetings where this person is a CONFIRMED attendee.
    #[serde(default, alias = "person")]
    pub person_entity_uuid: Option<String>,
    /// Case-insensitive substring over title and summary.
    #[serde(default)]
    pub q: Option<String>,
    /// Only meetings that started (or, with no start, were created) before this instant.
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

fn default_attendee_source() -> String {
    "manual".to_string()
}

/// One attendee as supplied by a client (save request, picker, calendar).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewAttendee {
    /// The owner's explicit pick of a directory person.
    #[serde(default)]
    pub entity_uuid: Option<String>,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub email: Option<String>,
    /// `manual` | `calendar` | `call_app`.
    #[serde(default = "default_attendee_source")]
    pub source: String,
}

/// The optional `meeting` object of `POST /api/projects/{id}/notes`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewMeetingMeta {
    #[serde(default)]
    pub title: Option<String>,
    /// `auto` | `calendar` | `user`; anything else reads as `auto`.
    #[serde(default)]
    pub title_source: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
    #[serde(default)]
    pub sides: Option<String>,
    #[serde(default)]
    pub calendar_uid: Option<String>,
    #[serde(default)]
    pub attendees: Option<Vec<NewAttendee>>,
}

/// What changed for the per-person rows when attendees were replaced,
/// re-linked or removed. R1 never deletes `person_meetings` rows itself; the
/// triage step decides what to do with the orphans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetAttendeesOutcome {
    pub attendees: Vec<MeetingAttendee>,
    /// `person_meetings.id` values that no attendee points at any more.
    pub orphaned_person_meeting_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttendeeChange {
    /// The attendee after the change; `None` after a removal.
    pub attendee: Option<MeetingAttendee>,
    pub orphaned_person_meeting_id: Option<String>,
}

// ── Schema ─────────────────────────────────────────────────────────────────

/// Additive and idempotent. Must run after the people and person_meetings
/// tables exist (it adds columns to `person_meetings`).
pub async fn apply_schema(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS meetings (
            id               TEXT PRIMARY KEY,
            project_id       TEXT NOT NULL,
            note_id          TEXT,
            title            TEXT NOT NULL,
            title_source     TEXT NOT NULL DEFAULT 'auto'
                             CHECK (title_source IN ('auto','calendar','user')),
            started_at       TEXT,
            ended_at         TEXT,
            source           TEXT NOT NULL DEFAULT 'desktop'
                             CHECK (source IN ('desktop','ios','import')),
            sides            TEXT CHECK (sides IN ('mic','system','both')),
            calendar_uid     TEXT,
            summary_markdown TEXT,
            summary_edited   INTEGER NOT NULL DEFAULT 0,
            writeup_provider TEXT,
            writeup_model    TEXT,
            created_at       TEXT NOT NULL,
            updated_at       TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_meetings_project_started \
         ON meetings(project_id, started_at DESC)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS meeting_attendees (
            id                    TEXT PRIMARY KEY,
            meeting_id            TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
            entity_uuid           TEXT REFERENCES people(entity_uuid) ON DELETE SET NULL,
            suggested_entity_uuid TEXT,
            display_name          TEXT NOT NULL,
            email                 TEXT,
            source                TEXT NOT NULL
                                  CHECK (source IN ('manual','calendar','call_app')),
            match_kind            TEXT NOT NULL
                                  CHECK (match_kind IN
                                      ('manual','email_exact','name_suggestion','unmatched')),
            confirmed             INTEGER NOT NULL DEFAULT 0,
            person_meeting_id     TEXT,
            created_at            TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_meeting_attendees_meeting \
         ON meeting_attendees(meeting_id)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_meeting_attendees_entity \
         ON meeting_attendees(entity_uuid)",
    )
    .execute(pool)
    .await?;

    // Later additions to `meetings` (additive, behind a table_info check): the
    // parts of the recording as first saved, and the owner-edit counter.
    for (column, ddl) in [
        (
            "user_notes",
            "ALTER TABLE meetings ADD COLUMN user_notes TEXT",
        ),
        (
            "transcript",
            "ALTER TABLE meetings ADD COLUMN transcript TEXT",
        ),
        (
            "summary_edit_count",
            "ALTER TABLE meetings ADD COLUMN summary_edit_count INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        let has_column: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('meetings') WHERE name = ?",
        )
        .bind(column)
        .fetch_one(pool)
        .await?;
        if has_column == 0 {
            sqlx::query(ddl).execute(pool).await?;
        }
    }

    // person_meetings gains meeting_id / note_id. Skip quietly when the table
    // is missing (the ALTER would fail); the startup order creates it first.
    let table_columns: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('person_meetings')")
            .fetch_one(pool)
            .await?;
    if table_columns > 0 {
        for (column, ddl) in [
            (
                "meeting_id",
                "ALTER TABLE person_meetings ADD COLUMN meeting_id TEXT",
            ),
            (
                "note_id",
                "ALTER TABLE person_meetings ADD COLUMN note_id TEXT",
            ),
        ] {
            let has_column: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pragma_table_info('person_meetings') WHERE name = ?",
            )
            .bind(column)
            .fetch_one(pool)
            .await?;
            if has_column == 0 {
                sqlx::query(ddl).execute(pool).await?;
            }
        }
        sqlx::query(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_person_meetings_entity_meeting \
             ON person_meetings(entity_uuid, meeting_id) WHERE meeting_id IS NOT NULL",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_person_meetings_meeting \
             ON person_meetings(meeting_id) WHERE meeting_id IS NOT NULL",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

// ── Normalisers ────────────────────────────────────────────────────────────

fn clean(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn clip_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// RFC-3339 in the same shape as the table defaults (`...T..:..:...mmmZ`), so
/// text comparison orders instants correctly. Unparseable input is dropped.
fn norm_instant(value: Option<&str>) -> Option<String> {
    let raw = value.map(str::trim).filter(|s| !s.is_empty())?;
    parse_rfc3339(raw)
        .ok()
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// A meeting cannot end before it starts: when both instants are present and
/// out of order neither is trusted, and both are dropped.
fn ordered_instants(
    started_at: Option<String>,
    ended_at: Option<String>,
) -> (Option<String>, Option<String>) {
    if let (Some(start), Some(end)) = (started_at.as_deref(), ended_at.as_deref()) {
        // Both are normalised to one fixed-width UTC form: text order is time order.
        if end < start {
            return (None, None);
        }
    }
    (started_at, ended_at)
}

fn norm_sides(value: Option<&str>) -> Option<String> {
    match value.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("mic") => Some("mic".to_string()),
        Some("system") => Some("system".to_string()),
        Some("both") => Some("both".to_string()),
        _ => None,
    }
}

fn norm_title_source(value: Option<&str>) -> &'static str {
    match value.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("user") => "user",
        Some("calendar") => "calendar",
        _ => "auto",
    }
}

fn norm_attendee_source(value: &str) -> &'static str {
    match value.trim().to_ascii_lowercase().as_str() {
        "calendar" => "calendar",
        "call_app" => "call_app",
        _ => "manual",
    }
}

fn title_rank(source: &str) -> u8 {
    match source {
        "user" => 3,
        "calendar" => 2,
        _ => 1,
    }
}

/// Decide the title after a save. An incoming title replaces the stored one
/// only when it is more authoritative; a stored `user` title is immutable from
/// the save path (only `set_title` changes it), so a retried save cannot undo
/// an owner rename.
fn merge_title(
    existing_title: &str,
    existing_source: &str,
    incoming: Option<(&str, &str)>,
) -> (String, String) {
    if let Some((title, source)) = incoming {
        let new_rank = title_rank(source);
        let old_rank = title_rank(existing_source);
        let wins = new_rank > old_rank || (new_rank == old_rank && existing_source != "user");
        if wins {
            return (title.to_string(), source.to_string());
        }
    }
    (existing_title.to_string(), existing_source.to_string())
}

// ── Linking rule (invariant 2) ─────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Manual,
    EmailExact,
    NameSuggestion,
    Unmatched,
}

impl MatchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::EmailExact => "email_exact",
            Self::NameSuggestion => "name_suggestion",
            Self::Unmatched => "unmatched",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkDecision {
    pub match_kind: MatchKind,
    /// Set only when `confirmed`.
    pub entity_uuid: Option<String>,
    /// Set only for a name-only suggestion.
    pub suggested_entity_uuid: Option<String>,
    pub confirmed: bool,
}

impl LinkDecision {
    fn unmatched() -> Self {
        Self {
            match_kind: MatchKind::Unmatched,
            entity_uuid: None,
            suggested_entity_uuid: None,
            confirmed: false,
        }
    }
}

/// What the database says about one attendee. Filled by `lookup_for`; the
/// decision itself is the pure `decide_link`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkLookups {
    /// The picked `entity_uuid` names an existing `people` row.
    pub picked_exists: bool,
    /// `entity_uuid` of every `kind='person'` row whose email equals the
    /// attendee email (case-insensitive, trimmed).
    pub email_matches: Vec<String>,
    /// `entity_uuid` of every `kind='person'` row whose display name or
    /// `display_name` alias equals the attendee name (case-insensitive, trimmed).
    pub name_matches: Vec<String>,
}

fn unique_sorted(values: &[String]) -> Vec<String> {
    let mut out = values.to_vec();
    out.sort();
    out.dedup();
    out
}

/// The one linking rule.
///
/// 1. The owner's pick (`entity_uuid`) of an existing person: `manual`, confirmed.
///    A pick that names no person is `unmatched` (no fallback to email or name).
/// 2. Else a non-empty email matching exactly one person: `email_exact`,
///    confirmed. Two or more people with that email: `unmatched`.
/// 3. Else a name matching exactly one person: `name_suggestion`, with
///    `suggested_entity_uuid` set, `entity_uuid` empty and not confirmed.
/// 4. Else `unmatched`.
pub fn decide_link(attendee: &NewAttendee, lookups: &LinkLookups) -> LinkDecision {
    let picked = attendee
        .entity_uuid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(uuid) = picked {
        if lookups.picked_exists {
            return LinkDecision {
                match_kind: MatchKind::Manual,
                entity_uuid: Some(uuid.to_string()),
                suggested_entity_uuid: None,
                confirmed: true,
            };
        }
        return LinkDecision::unmatched();
    }

    let has_email = attendee
        .email
        .as_deref()
        .is_some_and(|e| !e.trim().is_empty());
    if has_email {
        let emails = unique_sorted(&lookups.email_matches);
        if emails.len() == 1 {
            return LinkDecision {
                match_kind: MatchKind::EmailExact,
                entity_uuid: Some(emails[0].clone()),
                suggested_entity_uuid: None,
                confirmed: true,
            };
        }
        if emails.len() > 1 {
            return LinkDecision::unmatched();
        }
    }

    let names = unique_sorted(&lookups.name_matches);
    if names.len() == 1 {
        return LinkDecision {
            match_kind: MatchKind::NameSuggestion,
            entity_uuid: None,
            suggested_entity_uuid: Some(names[0].clone()),
            confirmed: false,
        };
    }
    LinkDecision::unmatched()
}

async fn lookup_for(
    conn: &mut SqliteConnection,
    attendee: &NewAttendee,
) -> Result<LinkLookups, String> {
    let mut lookups = LinkLookups::default();
    if let Some(uuid) = clean(attendee.entity_uuid.as_deref()) {
        let found: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE entity_uuid = ?")
            .bind(&uuid)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
        lookups.picked_exists = found > 0;
        return Ok(lookups);
    }
    if let Some(email) = clean(attendee.email.as_deref()) {
        let email = email.to_ascii_lowercase();
        lookups.email_matches = sqlx::query_scalar(
            "SELECT entity_uuid FROM people \
             WHERE kind = 'person' AND email IS NOT NULL \
               AND lower(trim(email)) = ?",
        )
        .bind(&email)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    }
    let name = attendee.display_name.trim().to_lowercase();
    if !name.is_empty() {
        lookups.name_matches = sqlx::query_scalar(
            "SELECT entity_uuid FROM people \
             WHERE kind = 'person' AND lower(trim(display_name)) = ? \
             UNION \
             SELECT p.entity_uuid FROM person_aliases a \
             JOIN people p ON p.entity_uuid = a.entity_uuid \
             WHERE p.kind = 'person' AND a.alias_kind = 'display_name' \
               AND lower(trim(a.alias_value)) = ?",
        )
        .bind(&name)
        .bind(&name)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(lookups)
}

// ── Row mapping ────────────────────────────────────────────────────────────

fn row_to_meeting(r: &sqlx::sqlite::SqliteRow) -> Meeting {
    Meeting {
        id: r.get("id"),
        project_id: r.get("project_id"),
        note_id: r.get("note_id"),
        title: r.get("title"),
        title_source: r.get("title_source"),
        started_at: r.get("started_at"),
        ended_at: r.get("ended_at"),
        source: r.get("source"),
        sides: r.get("sides"),
        calendar_uid: r.get("calendar_uid"),
        summary_markdown: r.get("summary_markdown"),
        summary_edited: r.get::<i64, _>("summary_edited") != 0,
        writeup_provider: r.get("writeup_provider"),
        writeup_model: r.get("writeup_model"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
        user_notes: r
            .try_get::<Option<String>, _>("user_notes")
            .ok()
            .flatten(),
        has_transcript: r.try_get::<i64, _>("has_transcript").unwrap_or(0) != 0,
        summary_edit_count: r.try_get::<i64, _>("summary_edit_count").unwrap_or(0),
    }
}

fn row_to_attendee(r: &sqlx::sqlite::SqliteRow) -> MeetingAttendee {
    MeetingAttendee {
        id: r.get("id"),
        meeting_id: r.get("meeting_id"),
        entity_uuid: r.get("entity_uuid"),
        suggested_entity_uuid: r.get("suggested_entity_uuid"),
        display_name: r.get("display_name"),
        email: r.get("email"),
        source: r.get("source"),
        match_kind: r.get("match_kind"),
        confirmed: r.get::<i64, _>("confirmed") != 0,
        person_meeting_id: r.get("person_meeting_id"),
        created_at: r.get("created_at"),
    }
}

fn row_to_summary(r: &sqlx::sqlite::SqliteRow) -> MeetingSummary {
    MeetingSummary {
        id: r.get("id"),
        project_id: r.get("project_id"),
        note_id: r.get("note_id"),
        title: r.get("title"),
        title_source: r.get("title_source"),
        started_at: r.get("started_at"),
        ended_at: r.get("ended_at"),
        source: r.get("source"),
        has_summary: r.get::<i64, _>("has_summary") != 0,
        summary_edited: r.get::<i64, _>("summary_edited") != 0,
        attendee_count: r.get("attendee_count"),
        confirmed_attendee_count: r.get("confirmed_attendee_count"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }
}

// ── Reads ──────────────────────────────────────────────────────────────────

async fn get_meeting_conn(
    conn: &mut SqliteConnection,
    id: &str,
) -> Result<Option<Meeting>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {MEETING_COLS} FROM meetings WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_meeting))
}

async fn list_attendees_conn(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<Vec<MeetingAttendee>, String> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ATTENDEE_COLS} FROM meeting_attendees WHERE meeting_id = ? \
         ORDER BY created_at ASC, rowid ASC"
    )))
    .bind(meeting_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(row_to_attendee).collect())
}

pub async fn get_meeting(pool: &Pool<Sqlite>, id: &str) -> Result<Option<Meeting>, String> {
    let mut conn = pool.acquire().await.map_err(|e| e.to_string())?;
    get_meeting_conn(&mut conn, id).await
}

/// All attendees in a stable order (insertion order). The order is what a
/// numbered prompt list indexes into, so it never changes for existing rows.
pub async fn list_attendees(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
) -> Result<Vec<MeetingAttendee>, String> {
    let mut conn = pool.acquire().await.map_err(|e| e.to_string())?;
    list_attendees_conn(&mut conn, meeting_id).await
}

/// Attendees that carry a confirmed person link (`entity_uuid` set). The only
/// list per-person notes may be keyed by (invariant 3).
pub async fn confirmed_attendees(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
) -> Result<Vec<MeetingAttendee>, String> {
    let all = list_attendees(pool, meeting_id).await?;
    Ok(all
        .into_iter()
        .filter(|a| a.confirmed && a.entity_uuid.is_some())
        .collect())
}

fn escape_like(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Newest first by start (creation time when a start is unknown). `before`
/// pages: pass the last returned row's `startedAt` (or `createdAt`).
pub async fn list_meetings(
    pool: &Pool<Sqlite>,
    filter: &MeetingFilter,
) -> Result<MeetingList, String> {
    let limit = filter
        .limit
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);
    let mut conds: Vec<&str> = Vec::new();
    let mut binds: Vec<String> = Vec::new();
    if let Some(project_id) = clean(filter.project_id.as_deref()) {
        conds.push("m.project_id = ?");
        binds.push(project_id);
    }
    if let Some(person) = clean(filter.person_entity_uuid.as_deref()) {
        conds.push(
            "EXISTS (SELECT 1 FROM meeting_attendees a \
             WHERE a.meeting_id = m.id AND a.entity_uuid = ? AND a.confirmed = 1)",
        );
        binds.push(person);
    }
    if let Some(q) = clean(filter.q.as_deref()) {
        conds.push("(m.title LIKE ? ESCAPE '\\' OR m.summary_markdown LIKE ? ESCAPE '\\')");
        let pattern = format!("%{}%", escape_like(&q));
        binds.push(pattern.clone());
        binds.push(pattern);
    }
    if let Some(before) = clean(filter.before.as_deref()) {
        conds.push("COALESCE(m.started_at, m.created_at) < ?");
        let normalized = norm_instant(Some(&before)).unwrap_or(before);
        binds.push(normalized);
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let sql = format!(
        "SELECT m.id, m.project_id, m.note_id, m.title, m.title_source, m.started_at, \
         m.ended_at, m.source, m.summary_edited, m.created_at, m.updated_at, \
         (m.summary_markdown IS NOT NULL AND m.summary_markdown != '') AS has_summary, \
         (SELECT COUNT(*) FROM meeting_attendees a WHERE a.meeting_id = m.id) \
             AS attendee_count, \
         (SELECT COUNT(*) FROM meeting_attendees a \
             WHERE a.meeting_id = m.id AND a.confirmed = 1 AND a.entity_uuid IS NOT NULL) \
             AS confirmed_attendee_count \
         FROM meetings m {where_sql} \
         ORDER BY COALESCE(m.started_at, m.created_at) DESC, m.id DESC LIMIT ?"
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for value in &binds {
        query = query.bind(value.clone());
    }
    let rows = query
        .bind((limit + 1) as i64)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let truncated = rows.len() > limit;
    let meetings = rows.iter().take(limit).map(row_to_summary).collect();
    Ok(MeetingList {
        meetings,
        truncated,
    })
}

async fn finish<T>(tx: Transaction<'_, Sqlite>, result: Result<T, String>) -> Result<T, String> {
    match result {
        Ok(value) => {
            tx.commit().await.map_err(|e| e.to_string())?;
            Ok(value)
        }
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

// ── Save path ──────────────────────────────────────────────────────────────

async fn upsert_meeting_conn(
    conn: &mut SqliteConnection,
    project_id: &str,
    recording_id: &str,
    note_id: Option<&str>,
    note_title: Option<&str>,
    meta: Option<&NewMeetingMeta>,
) -> Result<Meeting, String> {
    let recording_id = recording_id.trim();
    if recording_id.is_empty() {
        return Err("recording id must not be empty".to_string());
    }
    let project_id = project_id.trim();
    if project_id.is_empty() {
        return Err("project id must not be empty".to_string());
    }
    let note_id = clean(note_id);
    let incoming_title = meta
        .and_then(|m| clean(m.title.as_deref()))
        .map(|t| clip_chars(&t, MAX_TITLE_CHARS))
        .map(|t| {
            let source = norm_title_source(meta.and_then(|m| m.title_source.as_deref()));
            (t, source)
        });
    let first_title = incoming_title
        .as_ref()
        .map(|(t, _)| t.clone())
        .or_else(|| clean(note_title).map(|t| clip_chars(&t, MAX_TITLE_CHARS)))
        .unwrap_or_else(|| "Meeting".to_string());
    let first_source = incoming_title
        .as_ref()
        .map(|(_, s)| *s)
        .unwrap_or("auto");
    let (started_at, ended_at) = ordered_instants(
        norm_instant(meta.and_then(|m| m.started_at.as_deref())),
        norm_instant(meta.and_then(|m| m.ended_at.as_deref())),
    );
    let sides = norm_sides(meta.and_then(|m| m.sides.as_deref()));
    let calendar_uid = clean(meta.and_then(|m| m.calendar_uid.as_deref()));

    let insert = sqlx::query(
        "INSERT INTO meetings \
         (id, project_id, note_id, title, title_source, started_at, ended_at, sides, \
          calendar_uid, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, \
                 strftime('%Y-%m-%dT%H:%M:%fZ','now'), strftime('%Y-%m-%dT%H:%M:%fZ','now')) \
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(recording_id)
    .bind(project_id)
    .bind(&note_id)
    .bind(&first_title)
    .bind(first_source)
    .bind(&started_at)
    .bind(&ended_at)
    .bind(&sides)
    .bind(&calendar_uid)
    .execute(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;

    if insert.rows_affected() == 0 {
        let existing = get_meeting_conn(&mut *conn, recording_id)
            .await?
            .ok_or_else(|| "meeting row missing after conflict".to_string())?;
        if existing.project_id != project_id {
            return Err(format!(
                "recording id {recording_id} already belongs to another project"
            ));
        }
        let (title, title_source) = merge_title(
            &existing.title,
            &existing.title_source,
            incoming_title.as_ref().map(|(t, s)| (t.as_str(), *s)),
        );
        sqlx::query(
            "UPDATE meetings SET \
               note_id = COALESCE(?, note_id), title = ?, title_source = ?, \
               started_at = COALESCE(?, started_at), ended_at = COALESCE(?, ended_at), \
               sides = COALESCE(?, sides), calendar_uid = COALESCE(?, calendar_uid), \
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
             WHERE id = ?",
        )
        .bind(&note_id)
        .bind(&title)
        .bind(&title_source)
        .bind(&started_at)
        .bind(&ended_at)
        .bind(&sides)
        .bind(&calendar_uid)
        .bind(recording_id)
        .execute(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    }

    if let Some(attendees) = meta.and_then(|m| m.attendees.as_deref()) {
        // A save only ever adds or refreshes attendees; removal is the owner's
        // explicit `set_attendees` / `remove_attendee`. Otherwise a retried
        // save would undo attendees the owner added later.
        set_attendees_conn(&mut *conn, recording_id, attendees, false).await?;
    }

    get_meeting_conn(&mut *conn, recording_id)
        .await?
        .ok_or_else(|| "meeting row missing after upsert".to_string())
}

/// Create or update the meeting for a saved recording, inside the caller's
/// transaction. Idempotent by recording id (`meetings.id`). The title keeps
/// its source: a `user` title is never replaced by a save.
pub async fn upsert_meeting_on_save_tx(
    tx: &mut Transaction<'_, Sqlite>,
    project_id: &str,
    recording_id: &str,
    note_id: Option<&str>,
    note_title: Option<&str>,
    meta: Option<&NewMeetingMeta>,
) -> Result<Meeting, String> {
    upsert_meeting_conn(&mut **tx, project_id, recording_id, note_id, note_title, meta).await
}

/// Same as [`upsert_meeting_on_save_tx`] in its own transaction.
pub async fn upsert_meeting_on_save(
    pool: &Pool<Sqlite>,
    project_id: &str,
    recording_id: &str,
    note_id: Option<&str>,
    note_title: Option<&str>,
    meta: Option<&NewMeetingMeta>,
) -> Result<Meeting, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let result =
        upsert_meeting_conn(&mut tx, project_id, recording_id, note_id, note_title, meta).await;
    finish(tx, result).await
}

/// Called when a save finds the recording already stored (a retry or replay).
/// Makes sure the meeting row exists (recordings saved before meetings existed
/// get one lazily) and applies any new meta. Never fails the save: the meeting
/// is derived data, so an error is logged and dropped.
pub async fn ensure_meeting_for_note(
    pool: &Pool<Sqlite>,
    project_id: &str,
    recording_id: &str,
    note: &ProjectNote,
    meta: Option<&NewMeetingMeta>,
) {
    if let Err(e) = upsert_meeting_on_save(
        pool,
        project_id,
        recording_id,
        Some(note.id.as_str()),
        note.title.as_deref(),
        meta,
    )
    .await
    {
        tracing::warn!(
            target: "permagent::meetings",
            recording = %recording_id,
            error = %e,
            "could not refresh the meeting row for a replayed save"
        );
    }
}

// ── Attendees ──────────────────────────────────────────────────────────────

struct PreparedAttendee {
    new: NewAttendee,
    decision: LinkDecision,
}

/// A picked `entity_uuid` that no longer names a person because that person
/// was merged away is followed through the merge alias
/// (`person_aliases.alias_kind = 'entity_uuid'`) to the surviving person. An id
/// with no person and no alias is returned unchanged: `decide_link` then stores
/// the attendee as `unmatched` with no link, so a stale or made-up id can
/// neither fail the save (the link column stays NULL, no foreign key is
/// involved) nor drop the other attendees. A failed lookup reads as "no alias".
async fn resolve_picked_person(conn: &mut SqliteConnection, uuid: String) -> String {
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE entity_uuid = ?")
        .bind(&uuid)
        .fetch_one(&mut *conn)
        .await
        .unwrap_or(0);
    if exists > 0 {
        return uuid;
    }
    let survivor: Option<String> = sqlx::query_scalar(
        "SELECT a.entity_uuid FROM person_aliases a \
         JOIN people p ON p.entity_uuid = a.entity_uuid \
         WHERE a.alias_kind = 'entity_uuid' AND a.alias_value = ?",
    )
    .bind(&uuid)
    .fetch_optional(&mut *conn)
    .await
    .ok()
    .flatten();
    survivor.unwrap_or(uuid)
}

async fn prepare_attendees(
    conn: &mut SqliteConnection,
    incoming: &[NewAttendee],
) -> Result<Vec<PreparedAttendee>, String> {
    let mut out: Vec<PreparedAttendee> = Vec::new();
    for raw in incoming.iter().take(MAX_ATTENDEES) {
        let display_name = clip_chars(raw.display_name.trim(), MAX_NAME_CHARS);
        if display_name.is_empty() {
            continue;
        }
        let picked = match clean(raw.entity_uuid.as_deref()) {
            Some(uuid) => Some(resolve_picked_person(&mut *conn, uuid).await),
            None => None,
        };
        let new = NewAttendee {
            entity_uuid: picked,
            display_name,
            email: clean(raw.email.as_deref()),
            source: norm_attendee_source(&raw.source).to_string(),
        };
        let lookups = lookup_for(&mut *conn, &new).await?;
        let decision = decide_link(&new, &lookups);
        if let Some(uuid) = decision.entity_uuid.as_deref() {
            // The same person twice in one list is one attendee.
            if out
                .iter()
                .any(|p| p.decision.entity_uuid.as_deref() == Some(uuid))
            {
                continue;
            }
        }
        out.push(PreparedAttendee { new, decision });
    }
    Ok(out)
}

/// Stable identity of an attendee row for replace-in-place: email when there
/// is one, otherwise the lower-cased name.
fn identity_key(email: Option<&str>, display_name: &str) -> String {
    match email
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty())
    {
        Some(e) => format!("e:{e}"),
        None => format!("n:{}", display_name.trim().to_lowercase()),
    }
}

fn find_existing(
    existing: &[MeetingAttendee],
    claimed: &[bool],
    prepared: &PreparedAttendee,
) -> Option<usize> {
    if let Some(uuid) = prepared.decision.entity_uuid.as_deref() {
        let by_entity = existing
            .iter()
            .enumerate()
            .position(|(i, e)| !claimed[i] && e.entity_uuid.as_deref() == Some(uuid));
        if by_entity.is_some() {
            return by_entity;
        }
    }
    let key = identity_key(prepared.new.email.as_deref(), &prepared.new.display_name);
    existing
        .iter()
        .enumerate()
        .position(|(i, e)| !claimed[i] && identity_key(e.email.as_deref(), &e.display_name) == key)
}

async fn meeting_exists(conn: &mut SqliteConnection, meeting_id: &str) -> Result<bool, String> {
    let found: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings WHERE id = ?")
        .bind(meeting_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    Ok(found > 0)
}

/// Replace (`prune`) or merge (`!prune`) the attendee set. Rows that match an
/// incoming attendee are updated in place, so their id and `person_meeting_id`
/// survive. A confirmed link is kept unless the incoming attendee is an
/// explicit owner pick.
async fn set_attendees_conn(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    incoming: &[NewAttendee],
    prune: bool,
) -> Result<SetAttendeesOutcome, String> {
    if !meeting_exists(&mut *conn, meeting_id).await? {
        return Err("Meeting not found".to_string());
    }
    let prepared = prepare_attendees(&mut *conn, incoming).await?;
    let existing = list_attendees_conn(&mut *conn, meeting_id).await?;
    let mut claimed = vec![false; existing.len()];
    let mut orphaned: Vec<String> = Vec::new();

    for p in &prepared {
        match find_existing(&existing, &claimed, p) {
            Some(i) => {
                claimed[i] = true;
                let e = &existing[i];
                let keep = e.confirmed
                    && e.entity_uuid.is_some()
                    && p.decision.match_kind != MatchKind::Manual;
                let (entity_uuid, suggested, match_kind, confirmed, person_meeting_id) = if keep {
                    (
                        e.entity_uuid.clone(),
                        e.suggested_entity_uuid.clone(),
                        e.match_kind.clone(),
                        true,
                        e.person_meeting_id.clone(),
                    )
                } else {
                    let same = e.entity_uuid == p.decision.entity_uuid;
                    if !same {
                        if let Some(old) = e.person_meeting_id.as_ref() {
                            orphaned.push(old.clone());
                        }
                    }
                    (
                        p.decision.entity_uuid.clone(),
                        p.decision.suggested_entity_uuid.clone(),
                        p.decision.match_kind.as_str().to_string(),
                        p.decision.confirmed,
                        if same {
                            e.person_meeting_id.clone()
                        } else {
                            None
                        },
                    )
                };
                sqlx::query(
                    "UPDATE meeting_attendees SET \
                       entity_uuid = ?, suggested_entity_uuid = ?, display_name = ?, \
                       email = ?, source = ?, match_kind = ?, confirmed = ?, \
                       person_meeting_id = ? \
                     WHERE id = ?",
                )
                .bind(&entity_uuid)
                .bind(&suggested)
                .bind(&p.new.display_name)
                .bind(&p.new.email)
                .bind(&p.new.source)
                .bind(&match_kind)
                .bind(confirmed as i64)
                .bind(&person_meeting_id)
                .bind(&e.id)
                .execute(&mut *conn)
                .await
                .map_err(|e| e.to_string())?;
            }
            None => {
                sqlx::query(
                    "INSERT INTO meeting_attendees \
                     (id, meeting_id, entity_uuid, suggested_entity_uuid, display_name, email, \
                      source, match_kind, confirmed, person_meeting_id, created_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, \
                             strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                )
                .bind(Uuid::now_v7().to_string())
                .bind(meeting_id)
                .bind(&p.decision.entity_uuid)
                .bind(&p.decision.suggested_entity_uuid)
                .bind(&p.new.display_name)
                .bind(&p.new.email)
                .bind(&p.new.source)
                .bind(p.decision.match_kind.as_str())
                .bind(p.decision.confirmed as i64)
                .execute(&mut *conn)
                .await
                .map_err(|e| e.to_string())?;
            }
        }
    }

    if prune {
        for (i, e) in existing.iter().enumerate() {
            if claimed[i] {
                continue;
            }
            sqlx::query("DELETE FROM meeting_attendees WHERE id = ?")
                .bind(&e.id)
                .execute(&mut *conn)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(old) = e.person_meeting_id.as_ref() {
                orphaned.push(old.clone());
            }
        }
    }

    // A pm id still referenced by a surviving attendee is not an orphan.
    let attendees = list_attendees_conn(&mut *conn, meeting_id).await?;
    orphaned.retain(|id| {
        !attendees
            .iter()
            .any(|a| a.person_meeting_id.as_deref() == Some(id.as_str()))
    });
    orphaned.sort();
    orphaned.dedup();
    Ok(SetAttendeesOutcome {
        attendees,
        orphaned_person_meeting_ids: orphaned,
    })
}

/// Replace the attendee list (owner action). Unchanged rows keep their id and
/// `person_meeting_id`; rows missing from `attendees` are removed and their
/// `person_meeting_id`s reported as orphans for the caller to handle.
pub async fn set_attendees(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    attendees: &[NewAttendee],
) -> Result<SetAttendeesOutcome, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let result = set_attendees_conn(&mut tx, meeting_id, attendees, true).await;
    finish(tx, result).await
}

async fn get_attendee_conn(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    attendee_id: &str,
) -> Result<Option<MeetingAttendee>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ATTENDEE_COLS} FROM meeting_attendees WHERE id = ? AND meeting_id = ?"
    )))
    .bind(attendee_id)
    .bind(meeting_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_attendee))
}

async fn confirm_attendee_conn(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    attendee_id: &str,
    entity_uuid: &str,
) -> Result<AttendeeChange, String> {
    let current = get_attendee_conn(&mut *conn, meeting_id, attendee_id)
        .await?
        .ok_or_else(|| "Attendee not found".to_string())?;
    let person: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE entity_uuid = ?")
        .bind(entity_uuid)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    if person == 0 {
        return Err("Person not found".to_string());
    }
    let same = current.entity_uuid.as_deref() == Some(entity_uuid);
    let orphaned = if same {
        None
    } else {
        current.person_meeting_id.clone()
    };
    sqlx::query(
        "UPDATE meeting_attendees SET entity_uuid = ?, suggested_entity_uuid = NULL, \
           match_kind = 'manual', confirmed = 1, person_meeting_id = ? \
         WHERE id = ? AND meeting_id = ?",
    )
    .bind(entity_uuid)
    .bind(if same {
        current.person_meeting_id.as_deref()
    } else {
        None
    })
    .bind(attendee_id)
    .bind(meeting_id)
    .execute(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    let attendee = get_attendee_conn(&mut *conn, meeting_id, attendee_id).await?;
    Ok(AttendeeChange {
        attendee,
        orphaned_person_meeting_id: orphaned,
    })
}

/// The owner confirms an attendee as a specific directory person
/// (`match_kind='manual'`, confirmed). Re-pointing an attendee that already had
/// a per-person row reports that row as orphaned.
pub async fn confirm_attendee(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    attendee_id: &str,
    entity_uuid: &str,
) -> Result<AttendeeChange, String> {
    let entity_uuid = entity_uuid.trim();
    if entity_uuid.is_empty() {
        return Err("entity_uuid is required".to_string());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let result = confirm_attendee_conn(&mut tx, meeting_id, attendee_id, entity_uuid).await;
    finish(tx, result).await
}

/// Remove one attendee. Reports its `person_meeting_id` (if any) as orphaned;
/// the per-person row itself is left for the caller to decide on.
pub async fn remove_attendee(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    attendee_id: &str,
) -> Result<AttendeeChange, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let result = async {
        let current = get_attendee_conn(&mut tx, meeting_id, attendee_id)
            .await?
            .ok_or_else(|| "Attendee not found".to_string())?;
        sqlx::query("DELETE FROM meeting_attendees WHERE id = ? AND meeting_id = ?")
            .bind(attendee_id)
            .bind(meeting_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<AttendeeChange, String>(AttendeeChange {
            attendee: None,
            orphaned_person_meeting_id: current.person_meeting_id,
        })
    }
    .await;
    finish(tx, result).await
}

/// Record which `person_meetings` row was written for an attendee.
pub async fn set_attendee_person_meeting(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    attendee_id: &str,
    person_meeting_id: Option<&str>,
) -> Result<(), String> {
    let result = sqlx::query(
        "UPDATE meeting_attendees SET person_meeting_id = ? WHERE id = ? AND meeting_id = ?",
    )
    .bind(person_meeting_id)
    .bind(attendee_id)
    .bind(meeting_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    if result.rows_affected() == 0 {
        return Err("Attendee not found".to_string());
    }
    Ok(())
}

// ── Owner edits ────────────────────────────────────────────────────────────

/// Owner rename: sets `title_source='user'`, after which saves never change it.
pub async fn set_title(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    title: &str,
) -> Result<Meeting, String> {
    let title = clip_chars(title.trim(), MAX_TITLE_CHARS);
    if title.is_empty() {
        return Err("title must not be empty".to_string());
    }
    let result = sqlx::query(
        "UPDATE meetings SET title = ?, title_source = 'user', \
           updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
         WHERE id = ?",
    )
    .bind(&title)
    .bind(meeting_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    if result.rows_affected() == 0 {
        return Err("Meeting not found".to_string());
    }
    get_meeting(pool, meeting_id)
        .await?
        .ok_or_else(|| "Meeting not found".to_string())
}

/// Store the write-up summary. `edited = true` is an owner edit: it sets
/// `summary_edited=1` and leaves provider/model alone (they describe who wrote
/// the generated text). `edited = false` is a generated summary: it records
/// provider/model and clears `summary_edited`. Whether a generated summary may
/// overwrite an edited one is the caller's decision (read `summary_edited`).
pub async fn set_summary(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    markdown: &str,
    provider: Option<&str>,
    model: Option<&str>,
    edited: bool,
) -> Result<(), String> {
    let result = if edited {
        sqlx::query(
            "UPDATE meetings SET summary_markdown = ?, summary_edited = 1, \
               summary_edit_count = summary_edit_count + 1, \
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
             WHERE id = ?",
        )
        .bind(markdown)
        .bind(meeting_id)
        .execute(pool)
        .await
    } else {
        sqlx::query(
            "UPDATE meetings SET summary_markdown = ?, summary_edited = 0, \
               writeup_provider = ?, writeup_model = ?, \
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
             WHERE id = ?",
        )
        .bind(markdown)
        .bind(provider)
        .bind(model)
        .bind(meeting_id)
        .execute(pool)
        .await
    }
    .map_err(|e| e.to_string())?;
    if result.rows_affected() == 0 {
        return Err("Meeting not found".to_string());
    }
    Ok(())
}

// ── Stored parts ───────────────────────────────────────────────────────────
//
// The typed notes and the transcript are kept as they were FIRST saved, before
// any model text exists. Every later write-up and every rebuilt note body
// reads them from here; a note body is never split again (it may have been
// edited, and a model summary can contain the heading lines).

/// Typed notes and transcript of a recording, as first saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingParts {
    pub user_notes: Option<String>,
    pub transcript: String,
}

async fn get_parts_conn(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<Option<MeetingParts>, String> {
    let row = sqlx::query(
        "SELECT user_notes, transcript FROM meetings WHERE id = ? AND transcript IS NOT NULL",
    )
    .bind(meeting_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.map(|r| MeetingParts {
        user_notes: r.get("user_notes"),
        transcript: r.get("transcript"),
    }))
}

/// The stored parts; `None` when the meeting is unknown or was saved before
/// parts were stored (the caller then recovers them once and stores them).
pub async fn get_parts(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
) -> Result<Option<MeetingParts>, String> {
    let mut conn = pool.acquire().await.map_err(|e| e.to_string())?;
    get_parts_conn(&mut conn, meeting_id).await
}

/// [`get_parts`] inside the caller's transaction.
pub async fn get_parts_tx(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
) -> Result<Option<MeetingParts>, String> {
    get_parts_conn(&mut **tx, meeting_id).await
}

async fn store_parts_conn(
    conn: &mut SqliteConnection,
    project_id: &str,
    meeting_id: &str,
    user_notes: Option<&str>,
    transcript: &str,
) -> Result<bool, String> {
    let notes = user_notes.map(str::trim).filter(|n| !n.is_empty());
    // `updated_at` is left alone: storing the parts is not a change the owner
    // made, and clients use `updated_at` as their edit version.
    let result = sqlx::query(
        "UPDATE meetings SET user_notes = ?, transcript = ? \
         WHERE id = ? AND project_id = ? AND transcript IS NULL",
    )
    .bind(notes)
    .bind(transcript)
    .bind(meeting_id)
    .bind(project_id)
    .execute(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() > 0)
}

/// Store the parts of a recording ONCE. Returns whether they were stored; a
/// meeting that already has them (or belongs to another project) is untouched.
pub async fn store_parts_if_absent(
    pool: &Pool<Sqlite>,
    project_id: &str,
    meeting_id: &str,
    user_notes: Option<&str>,
    transcript: &str,
) -> Result<bool, String> {
    let mut conn = pool.acquire().await.map_err(|e| e.to_string())?;
    store_parts_conn(&mut conn, project_id, meeting_id, user_notes, transcript).await
}

/// [`store_parts_if_absent`] inside the caller's transaction.
pub async fn store_parts_if_absent_tx(
    tx: &mut Transaction<'_, Sqlite>,
    project_id: &str,
    meeting_id: &str,
    user_notes: Option<&str>,
    transcript: &str,
) -> Result<bool, String> {
    store_parts_conn(&mut **tx, project_id, meeting_id, user_notes, transcript).await
}

// ── In-transaction variants for the triage step ────────────────────────────
//
// A finished write-up files the note body, the summary, the per-person rows and
// the cards in ONE transaction; these let it read and write the meeting there.

/// [`get_meeting`] inside the caller's transaction.
pub async fn get_meeting_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
) -> Result<Option<Meeting>, String> {
    get_meeting_conn(&mut **tx, id).await
}

/// [`list_attendees`] inside the caller's transaction (same stable order).
pub async fn list_attendees_tx(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
) -> Result<Vec<MeetingAttendee>, String> {
    list_attendees_conn(&mut **tx, meeting_id).await
}

/// [`set_attendee_person_meeting`] inside the caller's transaction.
pub async fn set_attendee_person_meeting_tx(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    attendee_id: &str,
    person_meeting_id: Option<&str>,
) -> Result<(), String> {
    let result = sqlx::query(
        "UPDATE meeting_attendees SET person_meeting_id = ? WHERE id = ? AND meeting_id = ?",
    )
    .bind(person_meeting_id)
    .bind(attendee_id)
    .bind(meeting_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    if result.rows_affected() == 0 {
        return Err("Attendee not found".to_string());
    }
    Ok(())
}

/// [`set_summary`] inside the caller's transaction. Like it, this does not
/// refuse to overwrite an edited summary: the caller reads `summary_edited`
/// and `summary_edit_count` first.
pub async fn set_summary_tx(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    markdown: &str,
    provider: Option<&str>,
    model: Option<&str>,
    edited: bool,
) -> Result<(), String> {
    let query = if edited {
        sqlx::query(
            "UPDATE meetings SET summary_markdown = ?, summary_edited = 1, \
               summary_edit_count = summary_edit_count + 1, \
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
             WHERE id = ?",
        )
        .bind(markdown)
        .bind(meeting_id)
    } else {
        sqlx::query(
            "UPDATE meetings SET summary_markdown = ?, summary_edited = 0, \
               writeup_provider = ?, writeup_model = ?, \
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
             WHERE id = ?",
        )
        .bind(markdown)
        .bind(provider)
        .bind(model)
        .bind(meeting_id)
    };
    let result = query
        .execute(&mut **tx)
        .await
        .map_err(|e| e.to_string())?;
    if result.rows_affected() == 0 {
        return Err("Meeting not found".to_string());
    }
    Ok(())
}

/// The owner's own summary, written only when the meeting is still at the
/// version the owner read (`expected_updated_at`). Returns `false`, changing
/// nothing, when the meeting moved or does not exist. Sets `summary_edited`
/// and bumps `summary_edit_count`, which is how a write-up that was running
/// meanwhile learns it must not replace this text.
pub async fn set_owner_summary_tx(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    markdown: &str,
    expected_updated_at: &str,
) -> Result<bool, String> {
    let result = sqlx::query(
        "UPDATE meetings SET summary_markdown = ?, summary_edited = 1, \
           summary_edit_count = summary_edit_count + 1, \
           updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
         WHERE id = ? AND updated_at = ?",
    )
    .bind(markdown)
    .bind(meeting_id)
    .bind(expected_updated_at)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() > 0)
}

// ── People merge ───────────────────────────────────────────────────────────

/// Re-point attendee links from a merged-away person to the survivor, in the
/// merge's own transaction. Call right after `person_meetings.entity_uuid` has
/// been moved (with `UPDATE OR IGNORE`, because the new `(entity_uuid,
/// meeting_id)` unique index can collide when both people attended the same
/// meeting). An attendee whose `person_meeting_id` pointed at a row that did
/// not move is re-pointed at the survivor's row for that meeting.
pub async fn repoint_person(
    tx: &mut Transaction<'_, Sqlite>,
    survivor_uuid: &str,
    duplicate_uuid: &str,
) -> Result<(), String> {
    let table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'meeting_attendees'",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    if table == 0 {
        return Ok(());
    }
    sqlx::query("UPDATE meeting_attendees SET entity_uuid = ? WHERE entity_uuid = ?")
        .bind(survivor_uuid)
        .bind(duplicate_uuid)
        .execute(&mut **tx)
        .await
        .map_err(|e| e.to_string())?;
    sqlx::query(
        "UPDATE meeting_attendees SET suggested_entity_uuid = ? WHERE suggested_entity_uuid = ?",
    )
    .bind(survivor_uuid)
    .bind(duplicate_uuid)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    sqlx::query(
        "UPDATE meeting_attendees SET person_meeting_id = ( \
             SELECT pm.id FROM person_meetings pm \
             WHERE pm.entity_uuid = meeting_attendees.entity_uuid \
               AND pm.meeting_id = meeting_attendees.meeting_id) \
         WHERE entity_uuid = ? AND person_meeting_id IS NOT NULL \
           AND NOT EXISTS ( \
             SELECT 1 FROM person_meetings x \
             WHERE x.id = meeting_attendees.person_meeting_id \
               AND x.entity_uuid = meeting_attendees.entity_uuid)",
    )
    .bind(survivor_uuid)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::people::{upsert_person, Person, PersonAttrs};
    use crate::person_meetings::{self, NewMeetingLink};
    use crate::projects::PERSONAL_PROJECT_ID;
    use crate::session::spectral_schema;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn fresh() -> Pool<Sqlite> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        spectral_schema::init_spectral_db(&pool).await.unwrap();
        pool
    }

    async fn person(
        pool: &Pool<Sqlite>,
        canonical: &str,
        name: &str,
        email: Option<&str>,
    ) -> Person {
        upsert_person(
            pool,
            canonical,
            name,
            &PersonAttrs {
                email: email.map(str::to_string),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    fn attendee(name: &str, email: Option<&str>, pick: Option<&str>) -> NewAttendee {
        NewAttendee {
            entity_uuid: pick.map(str::to_string),
            display_name: name.to_string(),
            email: email.map(str::to_string),
            source: "manual".to_string(),
        }
    }

    fn meta_with(attendees: Vec<NewAttendee>) -> NewMeetingMeta {
        NewMeetingMeta {
            attendees: Some(attendees),
            ..Default::default()
        }
    }

    async fn save(
        pool: &Pool<Sqlite>,
        recording: &str,
        meta: Option<&NewMeetingMeta>,
    ) -> crate::meeting_triage::MeetingSaveResult {
        crate::meeting_triage::save_meeting_note_with_meta(
            pool,
            None,
            PERSONAL_PROJECT_ID,
            recording,
            true,
            Some("Standup"),
            "the body",
            meta,
        )
        .await
        .unwrap()
    }

    fn by_name<'a>(rows: &'a [MeetingAttendee], name: &str) -> &'a MeetingAttendee {
        rows.iter().find(|a| a.display_name == name).unwrap()
    }

    // ── Pure linking rule ─────────────────────────────────────────────────

    fn lookups(picked: bool, emails: &[&str], names: &[&str]) -> LinkLookups {
        LinkLookups {
            picked_exists: picked,
            email_matches: emails.iter().map(|s| s.to_string()).collect(),
            name_matches: names.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn owner_pick_is_manual_and_confirmed_only_when_the_person_exists() {
        let a = attendee("Whoever", Some("x@example.com"), Some("u-1"));
        let d = decide_link(&a, &lookups(true, &["u-2"], &["u-3"]));
        assert_eq!(d.match_kind, MatchKind::Manual);
        assert_eq!(d.entity_uuid.as_deref(), Some("u-1"));
        assert!(d.confirmed);

        let d = decide_link(&a, &lookups(false, &["u-2"], &["u-3"]));
        assert_eq!(d.match_kind, MatchKind::Unmatched);
        assert!(d.entity_uuid.is_none() && !d.confirmed);
    }

    #[test]
    fn exactly_one_email_match_links_and_two_do_not() {
        let a = attendee("Ada", Some("ada@example.com"), None);
        let d = decide_link(&a, &lookups(false, &["u-ada"], &["u-other"]));
        assert_eq!(d.match_kind, MatchKind::EmailExact);
        assert_eq!(d.entity_uuid.as_deref(), Some("u-ada"));
        assert!(d.confirmed);

        let d = decide_link(&a, &lookups(false, &["u-1", "u-2"], &["u-1"]));
        assert_eq!(d.match_kind, MatchKind::Unmatched);
        assert!(d.entity_uuid.is_none());
        assert!(d.suggested_entity_uuid.is_none());
        assert!(!d.confirmed);
    }

    #[test]
    fn name_only_match_is_a_suggestion_never_a_link() {
        let a = attendee("Ada Lovelace", None, None);
        let d = decide_link(&a, &lookups(false, &[], &["u-ada"]));
        assert_eq!(d.match_kind, MatchKind::NameSuggestion);
        assert_eq!(d.suggested_entity_uuid.as_deref(), Some("u-ada"));
        assert!(d.entity_uuid.is_none());
        assert!(!d.confirmed);

        // Two people with that name: no suggestion at all.
        let d = decide_link(&a, &lookups(false, &[], &["u-1", "u-2"]));
        assert_eq!(d.match_kind, MatchKind::Unmatched);

        // The same person found twice (name + alias) is still one person.
        let d = decide_link(&a, &lookups(false, &[], &["u-1", "u-1"]));
        assert_eq!(d.match_kind, MatchKind::NameSuggestion);

        let d = decide_link(&a, &lookups(false, &[], &[]));
        assert_eq!(d.match_kind, MatchKind::Unmatched);
    }

    #[test]
    fn title_merge_never_lets_a_save_replace_a_user_title() {
        assert_eq!(
            merge_title("Mine", "user", Some(("Auto", "auto"))),
            ("Mine".to_string(), "user".to_string())
        );
        assert_eq!(
            merge_title("Mine", "user", Some(("Other", "user"))),
            ("Mine".to_string(), "user".to_string())
        );
        assert_eq!(
            merge_title("Cal", "calendar", Some(("Auto", "auto"))),
            ("Cal".to_string(), "calendar".to_string())
        );
        assert_eq!(
            merge_title("Auto", "auto", Some(("Cal", "calendar"))),
            ("Cal".to_string(), "calendar".to_string())
        );
        assert_eq!(
            merge_title("Auto", "auto", None),
            ("Auto".to_string(), "auto".to_string())
        );
    }

    // ── Schema ────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn schema_applies_twice_and_adds_the_person_meeting_columns() {
        let pool = fresh().await;
        apply_schema(&pool).await.unwrap();
        apply_schema(&pool).await.unwrap();
        for column in ["meeting_id", "note_id"] {
            let n: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pragma_table_info('person_meetings') WHERE name = ?",
            )
            .bind(column)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(n, 1, "{column}");
        }
    }

    // ── Save path ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn save_creates_one_meeting_per_recording_and_a_second_save_updates_it() {
        let pool = fresh().await;
        let first = save(&pool, "rec-1", None).await;
        let m = get_meeting(&pool, "rec-1").await.unwrap().unwrap();
        assert_eq!(m.title, "Standup");
        assert_eq!(m.title_source, "auto");
        assert_eq!(m.project_id, PERSONAL_PROJECT_ID);
        assert_eq!(m.note_id.as_deref(), Some(first.note.id.as_str()));
        assert!(m.started_at.is_none());

        let meta = NewMeetingMeta {
            title: Some("Planning".into()),
            title_source: Some("calendar".into()),
            started_at: Some("2026-08-20T15:00:00Z".into()),
            sides: Some("both".into()),
            ..Default::default()
        };
        let second = save(&pool, "rec-1", Some(&meta)).await;
        assert!(!second.triage.created);

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let m = get_meeting(&pool, "rec-1").await.unwrap().unwrap();
        assert_eq!(m.title, "Planning");
        assert_eq!(m.title_source, "calendar");
        assert_eq!(m.started_at.as_deref(), Some("2026-08-20T15:00:00.000Z"));
        assert_eq!(m.sides.as_deref(), Some("both"));
        assert_eq!(m.note_id.as_deref(), Some(first.note.id.as_str()));
    }

    #[tokio::test]
    async fn a_user_title_is_not_overwritten_by_a_later_save() {
        let pool = fresh().await;
        save(&pool, "rec-2", None).await;
        let renamed = set_title(&pool, "rec-2", "  My name  ").await.unwrap();
        assert_eq!(renamed.title, "My name");
        assert_eq!(renamed.title_source, "user");

        let meta = NewMeetingMeta {
            title: Some("Auto name".into()),
            title_source: Some("user".into()),
            ..Default::default()
        };
        save(&pool, "rec-2", Some(&meta)).await;
        let m = get_meeting(&pool, "rec-2").await.unwrap().unwrap();
        assert_eq!(m.title, "My name");
        assert_eq!(m.title_source, "user");
    }

    #[tokio::test]
    async fn save_links_attendees_by_the_conservative_rule() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", Some("ada@example.com")).await;
        person(&pool, "person:bea1", "Bea One", Some("bea@example.com")).await;
        person(&pool, "person:bea2", "Bea Two", Some("bea@example.com")).await;
        let cy = person(&pool, "person:cy", "Cy Young", None).await;
        let dee = person(&pool, "person:dee", "Dee Dunn", None).await;

        let meta = meta_with(vec![
            attendee("Picked", None, Some(&cy.entity_uuid)),
            attendee("A. Lovelace", Some(" ADA@Example.com "), None),
            attendee("Bea", Some("bea@example.com"), None),
            attendee("  dee dunn ", None, None),
            attendee("Zed Nobody", Some("zed@nowhere.test"), None),
            attendee("Ghost", None, Some("no-such-uuid")),
            attendee("   ", None, None),
        ]);
        save(&pool, "rec-3", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-3").await.unwrap();
        assert_eq!(rows.len(), 6, "blank names are dropped");

        let picked = by_name(&rows, "Picked");
        assert_eq!(picked.match_kind, "manual");
        assert_eq!(picked.entity_uuid.as_deref(), Some(cy.entity_uuid.as_str()));
        assert!(picked.confirmed);

        let email = by_name(&rows, "A. Lovelace");
        assert_eq!(email.match_kind, "email_exact");
        assert_eq!(email.entity_uuid.as_deref(), Some(ada.entity_uuid.as_str()));
        assert!(email.confirmed);

        let dup = by_name(&rows, "Bea");
        assert_eq!(dup.match_kind, "unmatched");
        assert!(dup.entity_uuid.is_none() && !dup.confirmed);

        let name_only = by_name(&rows, "dee dunn");
        assert_eq!(name_only.match_kind, "name_suggestion");
        assert!(name_only.entity_uuid.is_none() && !name_only.confirmed);
        assert_eq!(
            name_only.suggested_entity_uuid.as_deref(),
            Some(dee.entity_uuid.as_str())
        );

        for name in ["Zed Nobody", "Ghost"] {
            let row = by_name(&rows, name);
            assert_eq!(row.match_kind, "unmatched", "{name}");
            assert!(row.entity_uuid.is_none() && !row.confirmed, "{name}");
        }

        let confirmed = confirmed_attendees(&pool, "rec-3").await.unwrap();
        assert_eq!(confirmed.len(), 2);
    }

    #[tokio::test]
    async fn a_name_alias_is_a_suggestion_too() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", None).await;
        sqlx::query(
            "INSERT INTO person_aliases (id, entity_uuid, alias_kind, alias_value) \
             VALUES ('al-1', ?, 'display_name', 'Countess Lovelace')",
        )
        .bind(&ada.entity_uuid)
        .execute(&pool)
        .await
        .unwrap();
        let meta = meta_with(vec![attendee("countess lovelace", None, None)]);
        save(&pool, "rec-alias", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-alias").await.unwrap();
        assert_eq!(rows[0].match_kind, "name_suggestion");
        assert_eq!(
            rows[0].suggested_entity_uuid.as_deref(),
            Some(ada.entity_uuid.as_str())
        );
        assert!(rows[0].entity_uuid.is_none());
    }

    #[tokio::test]
    async fn a_resave_does_not_drop_attendees_the_owner_added() {
        let pool = fresh().await;
        let meta = meta_with(vec![attendee("First", None, None)]);
        save(&pool, "rec-4", Some(&meta)).await;
        set_attendees(
            &pool,
            "rec-4",
            &[attendee("First", None, None), attendee("Second", None, None)],
        )
        .await
        .unwrap();
        save(&pool, "rec-4", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-4").await.unwrap();
        assert_eq!(rows.len(), 2);
    }

    // ── Attendee edits ────────────────────────────────────────────────────

    async fn person_row(
        pool: &Pool<Sqlite>,
        entity_uuid: &str,
        meeting_id: &str,
        starts_at: &str,
    ) -> String {
        person_meetings::upsert_for_meeting(
            pool,
            &NewMeetingLink {
                entity_uuid: entity_uuid.to_string(),
                meeting_id: meeting_id.to_string(),
                title: "Standup".to_string(),
                starts_at: starts_at.to_string(),
                notes: "notes".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn set_attendees_keeps_unchanged_rows_and_their_person_meeting_id() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", Some("ada@example.com")).await;
        let meta = meta_with(vec![attendee("Ada", Some("ada@example.com"), None)]);
        save(&pool, "rec-5", Some(&meta)).await;
        let before = list_attendees(&pool, "rec-5").await.unwrap();
        let pm = person_row(&pool, &ada.entity_uuid, "rec-5", "2026-08-20T15:00:00Z").await;
        set_attendee_person_meeting(&pool, "rec-5", &before[0].id, Some(&pm))
            .await
            .unwrap();

        let out = set_attendees(
            &pool,
            "rec-5",
            &[
                attendee("Ada L", Some("ADA@example.com"), None),
                attendee("New Guy", None, None),
            ],
        )
        .await
        .unwrap();
        assert_eq!(out.attendees.len(), 2);
        assert!(out.orphaned_person_meeting_ids.is_empty());
        assert_eq!(out.attendees[0].id, before[0].id);
        assert_eq!(out.attendees[0].display_name, "Ada L");
        assert_eq!(out.attendees[0].person_meeting_id.as_deref(), Some(pm.as_str()));
        assert!(out.attendees[0].confirmed);

        let out = set_attendees(&pool, "rec-5", &[attendee("New Guy", None, None)])
            .await
            .unwrap();
        assert_eq!(out.attendees.len(), 1);
        assert_eq!(out.orphaned_person_meeting_ids, vec![pm]);
    }

    #[tokio::test]
    async fn confirm_and_remove_attendee() {
        let pool = fresh().await;
        let dee = person(&pool, "person:dee", "Dee Dunn", None).await;
        let meta = meta_with(vec![attendee("Dee", None, None)]);
        save(&pool, "rec-6", Some(&meta)).await;
        let row = list_attendees(&pool, "rec-6").await.unwrap().remove(0);
        assert!(!row.confirmed);

        let err = confirm_attendee(&pool, "rec-6", &row.id, "no-such-uuid")
            .await
            .unwrap_err();
        assert!(err.contains("Person not found"), "{err}");

        let change = confirm_attendee(&pool, "rec-6", &row.id, &dee.entity_uuid)
            .await
            .unwrap();
        let confirmed = change.attendee.unwrap();
        assert!(confirmed.confirmed);
        assert_eq!(confirmed.match_kind, "manual");
        assert_eq!(confirmed.entity_uuid.as_deref(), Some(dee.entity_uuid.as_str()));
        assert!(confirmed.suggested_entity_uuid.is_none());

        let gone = remove_attendee(&pool, "rec-6", &row.id).await.unwrap();
        assert!(gone.attendee.is_none());
        assert!(list_attendees(&pool, "rec-6").await.unwrap().is_empty());
    }

    // ── Merge ─────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn merging_two_people_keeps_attendee_links() {
        let pool = fresh().await;
        let survivor = person(&pool, "person:sam", "Sam Survivor", None).await;
        let dup = person(&pool, "person:dana", "Dana Dup", Some("dana@example.com")).await;
        let meta = meta_with(vec![
            attendee("Dana", Some("dana@example.com"), None),
            attendee("Dana Dup", None, None),
        ]);
        save(&pool, "rec-7", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-7").await.unwrap();
        let linked = by_name(&rows, "Dana");
        assert_eq!(linked.entity_uuid.as_deref(), Some(dup.entity_uuid.as_str()));
        let suggested = by_name(&rows, "Dana Dup");
        assert_eq!(
            suggested.suggested_entity_uuid.as_deref(),
            Some(dup.entity_uuid.as_str())
        );
        let pm = person_row(&pool, &dup.entity_uuid, "rec-7", "2026-08-20T15:00:00Z").await;
        set_attendee_person_meeting(&pool, "rec-7", &linked.id, Some(&pm))
            .await
            .unwrap();

        crate::people_merge::merge_people(&pool, None, &survivor.entity_uuid, &dup.entity_uuid)
            .await
            .unwrap();

        let rows = list_attendees(&pool, "rec-7").await.unwrap();
        let linked = by_name(&rows, "Dana");
        assert_eq!(linked.entity_uuid.as_deref(), Some(survivor.entity_uuid.as_str()));
        assert!(linked.confirmed);
        let suggested = by_name(&rows, "Dana Dup");
        assert_eq!(
            suggested.suggested_entity_uuid.as_deref(),
            Some(survivor.entity_uuid.as_str())
        );
        let owner: String =
            sqlx::query_scalar("SELECT entity_uuid FROM person_meetings WHERE id = ?")
                .bind(linked.person_meeting_id.as_deref().unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(owner, survivor.entity_uuid);
    }

    #[tokio::test]
    async fn merging_two_attendees_of_the_same_meeting_does_not_break_the_merge() {
        let pool = fresh().await;
        let survivor = person(&pool, "person:sam", "Sam Survivor", None).await;
        let dup = person(&pool, "person:dana", "Dana Dup", None).await;
        let meta = meta_with(vec![
            attendee("Sam", None, Some(&survivor.entity_uuid)),
            attendee("Dana", None, Some(&dup.entity_uuid)),
        ]);
        save(&pool, "rec-8", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-8").await.unwrap();
        for (name, uuid) in [("Sam", &survivor.entity_uuid), ("Dana", &dup.entity_uuid)] {
            let pm = person_row(&pool, uuid, "rec-8", "2026-08-20T15:00:00Z").await;
            set_attendee_person_meeting(&pool, "rec-8", &by_name(&rows, name).id, Some(&pm))
                .await
                .unwrap();
        }

        crate::people_merge::merge_people(&pool, None, &survivor.entity_uuid, &dup.entity_uuid)
            .await
            .unwrap();

        let per_person_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM person_meetings WHERE meeting_id = 'rec-8'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(per_person_rows, 1);
        let rows = list_attendees(&pool, "rec-8").await.unwrap();
        for row in &rows {
            assert_eq!(row.entity_uuid.as_deref(), Some(survivor.entity_uuid.as_str()));
            let pm = row.person_meeting_id.as_deref().unwrap();
            let found: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM person_meetings WHERE id = ?")
                .bind(pm)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(found, 1, "attendee points at a live per-person row");
        }
    }

    // ── Listing ───────────────────────────────────────────────────────────

    #[tokio::test]
    async fn list_filters_by_confirmed_person_only_and_flags_truncation() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", Some("ada@example.com")).await;
        let cy = person(&pool, "person:cy", "Cy Young", None).await;
        let dee = person(&pool, "person:dee", "Dee Dunn", None).await;
        let one = meta_with(vec![
            attendee("Ada", Some("ada@example.com"), None),
            attendee("Dee Dunn", None, None),
        ]);
        let two = meta_with(vec![attendee("Cy", None, Some(&cy.entity_uuid))]);
        save(&pool, "rec-9", Some(&one)).await;
        save(&pool, "rec-10", Some(&two)).await;

        let all = list_meetings(&pool, &MeetingFilter::default()).await.unwrap();
        assert_eq!(all.meetings.len(), 2);
        assert!(!all.truncated);

        let by_person = |uuid: &str| MeetingFilter {
            person_entity_uuid: Some(uuid.to_string()),
            ..Default::default()
        };
        let ada_list = list_meetings(&pool, &by_person(&ada.entity_uuid)).await.unwrap();
        assert_eq!(ada_list.meetings.len(), 1);
        assert_eq!(ada_list.meetings[0].id, "rec-9");
        assert_eq!(ada_list.meetings[0].attendee_count, 2);
        assert_eq!(ada_list.meetings[0].confirmed_attendee_count, 1);
        let cy_list = list_meetings(&pool, &by_person(&cy.entity_uuid)).await.unwrap();
        assert_eq!(cy_list.meetings[0].id, "rec-10");
        let dee_list = list_meetings(&pool, &by_person(&dee.entity_uuid)).await.unwrap();
        assert!(dee_list.meetings.is_empty(), "a name suggestion is not a link");

        let page = list_meetings(
            &pool,
            &MeetingFilter {
                limit: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(page.meetings.len(), 1);
        assert!(page.truncated);

        let found = list_meetings(
            &pool,
            &MeetingFilter {
                q: Some("stand".into()),
                project_id: Some(PERSONAL_PROJECT_ID.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(found.meetings.len(), 2);
    }

    #[tokio::test]
    async fn summary_tracks_edits_and_provenance() {
        let pool = fresh().await;
        save(&pool, "rec-11", None).await;
        set_summary(&pool, "rec-11", "## Summary", Some("local"), Some("m1"), false)
            .await
            .unwrap();
        let m = get_meeting(&pool, "rec-11").await.unwrap().unwrap();
        assert_eq!(m.summary_markdown.as_deref(), Some("## Summary"));
        assert!(!m.summary_edited);
        assert_eq!(m.writeup_provider.as_deref(), Some("local"));

        set_summary(&pool, "rec-11", "Edited", None, None, true)
            .await
            .unwrap();
        let m = get_meeting(&pool, "rec-11").await.unwrap().unwrap();
        assert!(m.summary_edited);
        assert_eq!(m.writeup_provider.as_deref(), Some("local"));
        assert!(set_summary(&pool, "missing", "x", None, None, false)
            .await
            .is_err());
    }
}
