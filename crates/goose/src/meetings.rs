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
use std::collections::HashMap;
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
     (transcript IS NOT NULL) AS has_transcript, summary_edit_count, version";

const ATTENDEE_COLS: &str = "id, meeting_id, entity_uuid, suggested_entity_uuid, display_name, \
     email, source, match_kind, confirmed, person_meeting_id, created_at, link_declined";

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
    /// Time of the last change.
    #[serde(rename = "updatedAtTime")]
    pub updated_at: String,
    /// The compare-and-swap token, `<updated_at>#<version>` (see [`version_token`]).
    /// This is what the API exposes as `updatedAt`.
    #[serde(rename = "updatedAt", default)]
    pub version_token: String,
    /// Bumped by every change that moves `updated_at`, so two writes in the same
    /// millisecond still give different tokens.
    #[serde(default, skip_serializing)]
    pub version: i64,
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
    /// The owner unlinked this attendee on purpose; only an explicit pick or a
    /// confirm links the row again.
    #[serde(default)]
    pub link_declined: bool,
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
    /// A timestamp, for display only.
    pub updated_at: String,
    /// The version token (`<updated_at>#<version>`), the same one a full meeting
    /// exposes as `updatedAt`. A summary PUT sends this token, never `updatedAt`.
    #[serde(default)]
    pub version_token: String,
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
    /// Case-insensitive substring over title, attendee names and summary.
    #[serde(default)]
    pub q: Option<String>,
    /// Only meetings that started (or, with no start, were created) before this instant.
    /// Pass the last returned row's `startedAt` (or `createdAt`) with `before_id`.
    #[serde(default)]
    pub before: Option<String>,
    /// With `before`: the last returned row's id, so rows that share the boundary
    /// instant are neither repeated nor skipped (pages on `(instant, id)`).
    #[serde(default)]
    pub before_id: Option<String>,
    /// Only meetings that started (or, with no start, were created) at or after
    /// this instant (RFC-3339; anything else is ignored).
    #[serde(default)]
    pub from: Option<String>,
    /// Only meetings before this instant.
    #[serde(default)]
    pub to: Option<String>,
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
    /// Owner edits only (`set_attendees`): clear the link of an existing row that
    /// has one (`email_exact` or `manual`). Ignored on a save, and ignored when
    /// `entity_uuid` is set. Never guessed: an entry without this flag keeps its link.
    #[serde(default)]
    pub unlink: bool,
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

fn lenient_string(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &'static str,
    dropped: &mut Vec<&'static str>,
) -> Option<String> {
    match object.get(key) {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => {
            dropped.push(key);
            None
        }
    }
}

fn lenient_attendee(
    value: &serde_json::Value,
    dropped: &mut Vec<&'static str>,
) -> Option<NewAttendee> {
    let object = value.as_object()?;
    let unlink = match object.get("unlink") {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(_) => {
            dropped.push("unlink");
            false
        }
    };
    Some(NewAttendee {
        entity_uuid: lenient_string(object, "entityUuid", dropped),
        display_name: lenient_string(object, "displayName", dropped).unwrap_or_default(),
        email: lenient_string(object, "email", dropped),
        source: lenient_string(object, "source", dropped).unwrap_or_else(default_attendee_source),
        unlink,
    })
}

/// Read the `meeting` object of a save request without ever failing the save.
///
/// Each top-level field is read on its own: a field of the wrong type is
/// dropped, the others still apply. Attendees are read one by one, so one bad
/// entry (not an object) is dropped and the rest are kept; a wrong-typed field
/// inside an entry is dropped from that entry only. A value that is not an
/// object at all yields `None`. What was dropped is logged by field name only,
/// never by value (the values are meeting text and names).
pub fn parse_meeting_meta(value: &serde_json::Value) -> Option<NewMeetingMeta> {
    let Some(object) = value.as_object() else {
        tracing::warn!(
            target: "permagent::meetings",
            "meeting metadata ignored: it is not an object"
        );
        return None;
    };
    let mut dropped: Vec<&'static str> = Vec::new();
    let title = lenient_string(object, "title", &mut dropped);
    let title_source = lenient_string(object, "titleSource", &mut dropped);
    let started_at = lenient_string(object, "startedAt", &mut dropped);
    let ended_at = lenient_string(object, "endedAt", &mut dropped);
    let sides = lenient_string(object, "sides", &mut dropped);
    let calendar_uid = lenient_string(object, "calendarUid", &mut dropped);
    let attendees = match object.get("attendees") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Array(items)) => {
            let mut parsed: Vec<NewAttendee> = Vec::new();
            for item in items.iter().take(MAX_ATTENDEES * 2) {
                match lenient_attendee(item, &mut dropped) {
                    Some(attendee) => parsed.push(attendee),
                    None => dropped.push("attendees[]"),
                }
            }
            Some(parsed)
        }
        Some(_) => {
            dropped.push("attendees");
            None
        }
    };
    if !dropped.is_empty() {
        dropped.sort_unstable();
        dropped.dedup();
        tracing::warn!(
            target: "permagent::meetings",
            fields = %dropped.join(","),
            "meeting metadata: fields of the wrong type were ignored"
        );
    }
    Some(NewMeetingMeta {
        title,
        title_source,
        started_at,
        ended_at,
        sides,
        calendar_uid,
        attendees,
    })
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
        "CREATE INDEX IF NOT EXISTS idx_meetings_sort_ts \
         ON meetings(COALESCE(started_at, created_at) DESC, id DESC)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_meetings_project_note \
         ON meetings(project_id, note_id)",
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

    // `link_declined`: the owner unlinked this attendee; only an explicit pick or
    // confirm clears it, so no later list PUT can link the row again.
    let has_declined: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('meeting_attendees') WHERE name = 'link_declined'",
    )
    .fetch_one(pool)
    .await?;
    if has_declined == 0 {
        sqlx::query(
            "ALTER TABLE meeting_attendees ADD COLUMN link_declined INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }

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
        // Who last decided the attendee list: `save` (a client's save request) or
        // `owner` (an edit in the app). A save never overwrites an owner's list.
        (
            "version",
            "ALTER TABLE meetings ADD COLUMN version INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "attendees_source",
            "ALTER TABLE meetings ADD COLUMN attendees_source TEXT NOT NULL DEFAULT 'save'",
        ),
    ] {
        let has_column: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('meetings') WHERE name = ?")
                .bind(column)
                .fetch_one(pool)
                .await?;
        if has_column == 0 {
            sqlx::query(ddl).execute(pool).await?;
        }
    }

    // person_meetings gains meeting_id / note_id. Skip quietly when the table
    // is missing (the ALTER would fail); the startup order creates it first.
    let mut table_columns: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('person_meetings')")
            .fetch_one(pool)
            .await?;
    if table_columns == 0 {
        // A database stamped by another branch may lack the table: create it
        // (idempotent) instead of skipping the columns below.
        crate::session::spectral_schema::apply_person_meetings_schema(pool).await?;
        table_columns =
            sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('person_meetings')")
                .fetch_one(pool)
                .await?;
    }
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
            // `generated` = the follow-up came from a write-up and may be replaced
            // by the next one; NULL = the owner's (or untouched) and kept.
            (
                "follow_up_source",
                "ALTER TABLE person_meetings ADD COLUMN follow_up_source TEXT",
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
    // Recording ids that were deleted on purpose. A replayed save of one is refused,
    // and a retried delete can finish the stores it left (note, memory, session).
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS meeting_tombstones (
            recording_id    TEXT PRIMARY KEY,
            project_id      TEXT NOT NULL,
            note_id         TEXT,
            session_id      TEXT,
            project_slug    TEXT,
            stores_done     INTEGER NOT NULL DEFAULT 0,
            deleted_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        )",
    )
    .execute(pool)
    .await?;
    // A database that ran an earlier shape of the table is upgraded in place, so the
    // tombstone read at the start of every save with a recording id keeps working.
    for (column, ddl) in [
        (
            "stores_done",
            "ALTER TABLE meeting_tombstones ADD COLUMN stores_done INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "project_slug",
            "ALTER TABLE meeting_tombstones ADD COLUMN project_slug TEXT",
        ),
    ] {
        let has_column: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('meeting_tombstones') WHERE name = ?",
        )
        .bind(column)
        .fetch_one(pool)
        .await?;
        if has_column == 0 {
            sqlx::query(ddl).execute(pool).await?;
        }
    }
    collapse_duplicate_attendees_and_index(pool).await?;
    // The note PUT compares a version token; notes get their change counter here
    // because this is the one schema step that already runs after `project_notes`.
    crate::project_notes::apply_version_column(pool).await?;
    Ok(())
}

/// One attendee row per person per meeting. Existing duplicates (a merge, a
/// second confirm) are collapsed first, deterministically: the oldest row
/// (`created_at`, then `id`) is kept and takes over the `person_meeting_id` of a
/// removed row when it has none. Then the partial unique index is created.
async fn collapse_duplicate_attendees_and_index(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    let has_index: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'index' AND name = 'idx_meeting_attendees_meeting_entity'",
    )
    .fetch_one(pool)
    .await?;
    if has_index > 0 {
        return Ok(());
    }
    sqlx::query(
        "UPDATE meeting_attendees SET person_meeting_id = ( \
             SELECT l.person_meeting_id FROM meeting_attendees l \
             WHERE l.meeting_id = meeting_attendees.meeting_id \
               AND l.entity_uuid = meeting_attendees.entity_uuid \
               AND l.id != meeting_attendees.id AND l.person_meeting_id IS NOT NULL \
             ORDER BY l.created_at ASC, l.id ASC LIMIT 1) \
         WHERE entity_uuid IS NOT NULL AND person_meeting_id IS NULL \
           AND NOT EXISTS ( \
             SELECT 1 FROM meeting_attendees k \
             WHERE k.meeting_id = meeting_attendees.meeting_id \
               AND k.entity_uuid = meeting_attendees.entity_uuid \
               AND (k.created_at < meeting_attendees.created_at \
                    OR (k.created_at = meeting_attendees.created_at \
                        AND k.id < meeting_attendees.id)))",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM meeting_attendees WHERE entity_uuid IS NOT NULL AND EXISTS ( \
             SELECT 1 FROM meeting_attendees k \
             WHERE k.meeting_id = meeting_attendees.meeting_id \
               AND k.entity_uuid = meeting_attendees.entity_uuid \
               AND (k.created_at < meeting_attendees.created_at \
                    OR (k.created_at = meeting_attendees.created_at \
                        AND k.id < meeting_attendees.id)))",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_meeting_attendees_meeting_entity \
         ON meeting_attendees(meeting_id, entity_uuid) WHERE entity_uuid IS NOT NULL",
    )
    .execute(pool)
    .await?;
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
        let found: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM people \
             WHERE entity_uuid = ? AND kind = 'person' AND archived_at IS NULL",
        )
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
             WHERE kind = 'person' AND archived_at IS NULL AND email IS NOT NULL \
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
             WHERE kind = 'person' AND archived_at IS NULL \
               AND lower(trim(display_name)) = ? \
             UNION \
             SELECT p.entity_uuid FROM person_aliases a \
             JOIN people p ON p.entity_uuid = a.entity_uuid \
             WHERE p.kind = 'person' AND p.archived_at IS NULL \
               AND a.alias_kind = 'display_name' \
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

/// The one version string of a meeting: its `updated_at` and change counter. Used by
/// the `Meeting` wire struct, by `set_owner_summary_tx` and by its conflict error.
pub fn version_token(updated_at: &str, version: i64) -> String {
    format!("{updated_at}#{version}")
}

fn row_to_meeting(r: &sqlx::sqlite::SqliteRow) -> Meeting {
    let updated_at: String = r.get("updated_at");
    let version: i64 = r.try_get::<i64, _>("version").unwrap_or(0);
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
        version_token: version_token(&updated_at, version),
        updated_at,
        version,
        user_notes: r.try_get::<Option<String>, _>("user_notes").ok().flatten(),
        has_transcript: r.try_get::<i64, _>("has_transcript").unwrap_or(0) != 0,
        summary_edit_count: r.try_get::<i64, _>("summary_edit_count").unwrap_or(0),
    }
}

fn row_to_attendee(r: &sqlx::sqlite::SqliteRow) -> MeetingAttendee {
    // A person delete leaves `confirmed = 1` with a NULL entity and a stale
    // `person_meeting_id` (ON DELETE SET NULL): such a row is not a link, so it
    // never reads as one.
    let entity_uuid: Option<String> = r.get("entity_uuid");
    let linked = entity_uuid.is_some();
    MeetingAttendee {
        id: r.get("id"),
        meeting_id: r.get("meeting_id"),
        entity_uuid,
        suggested_entity_uuid: r.get("suggested_entity_uuid"),
        display_name: r.get("display_name"),
        email: r.get("email"),
        source: r.get("source"),
        match_kind: r.get("match_kind"),
        confirmed: linked && r.get::<i64, _>("confirmed") != 0,
        person_meeting_id: if linked {
            r.get("person_meeting_id")
        } else {
            None
        },
        created_at: r.get("created_at"),
        link_declined: r.try_get::<i64, _>("link_declined").unwrap_or(0) != 0,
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
        version_token: version_token(
            &r.get::<String, _>("updated_at"),
            r.try_get::<i64, _>("version").unwrap_or(0),
        ),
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
/// pages: pass the last returned row's `startedAt` (or `createdAt`) and, with
/// it, `before_id` (its id) so rows sharing that instant are not skipped.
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
        conds.push(
            "(m.title LIKE ? ESCAPE '\\' OR m.summary_markdown LIKE ? ESCAPE '\\' \
             OR EXISTS (SELECT 1 FROM meeting_attendees qa WHERE qa.meeting_id = m.id \
                        AND qa.display_name LIKE ? ESCAPE '\\'))",
        );
        let pattern = format!("%{}%", escape_like(&q));
        binds.push(pattern.clone());
        binds.push(pattern.clone());
        binds.push(pattern);
    }
    if let Some(before) = clean(filter.before.as_deref()) {
        let normalized = norm_instant(Some(&before)).unwrap_or(before);
        match clean(filter.before_id.as_deref()) {
            Some(before_id) => {
                conds.push(
                    "(COALESCE(m.started_at, m.created_at) < ? \
                      OR (COALESCE(m.started_at, m.created_at) = ? AND m.id < ?))",
                );
                binds.push(normalized.clone());
                binds.push(normalized);
                binds.push(before_id);
            }
            None => {
                conds.push("COALESCE(m.started_at, m.created_at) < ?");
                binds.push(normalized);
            }
        }
    }
    if let Some(from) = norm_instant(clean(filter.from.as_deref()).as_deref()) {
        conds.push("COALESCE(m.started_at, m.created_at) >= ?");
        binds.push(from);
    }
    if let Some(to) = norm_instant(clean(filter.to.as_deref()).as_deref()) {
        conds.push("COALESCE(m.started_at, m.created_at) < ?");
        binds.push(to);
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let sql = format!(
        "SELECT m.id, m.project_id, m.note_id, m.title, m.title_source, m.started_at, \
         m.ended_at, m.source, m.summary_edited, m.created_at, m.updated_at, m.version, \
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

/// What the notes list needs to mark a note as a meeting note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteMeetingFields {
    pub recording_id: String,
    pub summary_edited: bool,
}

/// `note_id -> (recording id, summary edited)` for the meeting notes of one
/// project. Derived from `meeting_triage` (one row per saved recording, which
/// exists for every historical meeting note) joined to `meetings` when a row
/// exists, so a note saved before the meetings table existed reads the same as
/// a new one (`summary_edited` is false until the owner edits).
pub async fn note_meeting_fields(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> Result<HashMap<String, NoteMeetingFields>, String> {
    let rows = sqlx::query(
        "SELECT t.note_id AS note_id, t.recording_id AS recording_id, \
                COALESCE(m.summary_edited, 0) AS summary_edited \
         FROM meeting_triage t \
         LEFT JOIN meetings m ON m.id = t.recording_id AND m.project_id = t.project_id \
         WHERE t.project_id = ?",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                r.get::<String, _>("note_id"),
                NoteMeetingFields {
                    recording_id: r.get("recording_id"),
                    summary_edited: r.get::<i64, _>("summary_edited") != 0,
                },
            )
        })
        .collect())
}

/// Rows created per boot by [`backfill_meetings_from_triage`].
const BACKFILL_BATCH: i64 = 500;

/// Create a `meetings` row for every saved recording (`meeting_triage` row) that
/// has none, so history shows in the Meetings list without a replayed save. The
/// title comes from the note, the project and note id from the triage row, the
/// creation time from the triage row; the start is unknown (NULL), so listing
/// falls back to `created_at`. Idempotent (a recording that already has a row is
/// skipped; a recording whose note is gone creates nothing) and bounded per boot:
/// at most [`BACKFILL_BATCH`] rows, oldest first,
/// so a very large history fills over a few boots. Run once at startup, after
/// [`apply_schema`]. Returns the number of rows created.
pub async fn backfill_meetings_from_triage(pool: &Pool<Sqlite>) -> Result<usize, String> {
    let result = sqlx::query(
        "INSERT OR IGNORE INTO meetings \
             (id, project_id, note_id, title, title_source, created_at, updated_at) \
         SELECT t.recording_id, t.project_id, t.note_id, \
                COALESCE(NULLIF(substr(trim(n.title), 1, ?), ''), 'Meeting'), \
                'auto', t.created_at, t.created_at \
         FROM meeting_triage t \
         JOIN project_notes n ON n.id = t.note_id AND n.project_id = t.project_id \
         WHERE NOT EXISTS (SELECT 1 FROM meetings m WHERE m.id = t.recording_id) \
           AND NOT EXISTS (SELECT 1 FROM meeting_tombstones d WHERE d.recording_id = t.recording_id) \
           AND t.id = ( \
             SELECT t2.id FROM meeting_triage t2 WHERE t2.recording_id = t.recording_id \
             ORDER BY t2.created_at ASC, t2.id ASC LIMIT 1) \
         ORDER BY t.created_at ASC, t.id ASC LIMIT ?",
    )
    .bind(MAX_TITLE_CHARS as i64)
    .bind(BACKFILL_BATCH)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() as usize)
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
    // Replays can refresh metadata in a separate transaction after the
    // note was repaired. A delete that won that interval must stay final.
    if recording_deleted_conn(conn, recording_id).await? {
        return Err("this meeting was deleted".to_string());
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
    let first_source = incoming_title.as_ref().map(|(_, s)| *s).unwrap_or("auto");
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

    let inserted = insert.rows_affected() > 0;
    if !inserted {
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
            "UPDATE meetings SET version = version + 1, \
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
        // A save decides the attendee list only for a meeting it just created, or
        // one that has no attendees yet and whose list no owner edit has touched.
        // Otherwise (a retry, a queued replay, a stale draft) the owner's list
        // wins: it may hold confirmations, corrections and removals that the
        // incoming list would silently undo.
        let applies = if inserted {
            true
        } else {
            let (count, source): (i64, String) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM meeting_attendees WHERE meeting_id = ?), \
                        attendees_source FROM meetings WHERE id = ?",
            )
            .bind(recording_id)
            .bind(recording_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
            count == 0 && source == "save"
        };
        if applies {
            set_attendees_conn(&mut *conn, recording_id, attendees, false).await?;
        } else if !attendees.is_empty() {
            tracing::info!(
                target: "permagent::meetings",
                recording = %recording_id,
                "the attendees of a replayed save were ignored: the meeting's list is already set"
            );
        }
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
    // A savepoint, so a failure midway (say, after the meeting row and before its
    // attendees) is undone as a whole and the note transaction around it can
    // still commit without a half-written meeting.
    sqlx::query("SAVEPOINT meeting_upsert")
        .execute(&mut **tx)
        .await
        .map_err(|e| e.to_string())?;
    let result = upsert_meeting_conn(
        &mut *tx,
        project_id,
        recording_id,
        note_id,
        note_title,
        meta,
    )
    .await;
    if result.is_ok() {
        sqlx::query("RELEASE SAVEPOINT meeting_upsert")
            .execute(&mut **tx)
            .await
            .map_err(|e| e.to_string())?;
    } else {
        sqlx::query("ROLLBACK TO SAVEPOINT meeting_upsert")
            .execute(&mut **tx)
            .await
            .map_err(|e| e.to_string())?;
        sqlx::query("RELEASE SAVEPOINT meeting_upsert")
            .execute(&mut **tx)
            .await
            .map_err(|e| e.to_string())?;
    }
    result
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
    /// Matches an existing row by identity key among UNLINKED rows only (an entry
    /// that names a declined attendee must never land on a linked person's row).
    require_unlinked: bool,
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
    owner: bool,
    declined_keys: &[String],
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
            unlink: raw.unlink,
        };
        // An entry that says `unlink`, or that names a declined attendee, is decided
        // `unmatched` BEFORE any lookup or same-person dedupe, so it can neither
        // resolve to the person its email belongs to nor hide that person's own entry.
        if new.entity_uuid.is_none() {
            let cut = owner && raw.unlink;
            let declined =
                declined_keys.contains(&identity_key(new.email.as_deref(), &new.display_name));
            if cut || declined {
                out.push(PreparedAttendee {
                    new,
                    decision: LinkDecision::unmatched(),
                    require_unlinked: declined && !cut,
                });
                continue;
            }
        }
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
        out.push(PreparedAttendee {
            new,
            decision,
            require_unlinked: false,
        });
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
    existing.iter().enumerate().position(|(i, e)| {
        !claimed[i]
            && (!prepared.require_unlinked || e.entity_uuid.is_none())
            && identity_key(e.email.as_deref(), &e.display_name) == key
    })
}

async fn meeting_exists(conn: &mut SqliteConnection, meeting_id: &str) -> Result<bool, String> {
    let found: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings WHERE id = ?")
        .bind(meeting_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    Ok(found > 0)
}

/// Replace (`prune`, the owner's edit) or merge (`!prune`, a save) the attendee
/// set. Rows that match an incoming attendee are updated in place, so their id
/// and `person_meeting_id` survive. A confirmed link is kept unless the incoming
/// attendee is an explicit owner pick. `unlink` is honoured on the owner path only.
/// A person never gets a second row in one meeting: an attendee that resolves to
/// a person another row already holds leaves that row as it is.
async fn set_attendees_conn(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    incoming: &[NewAttendee],
    prune: bool,
) -> Result<SetAttendeesOutcome, String> {
    if !meeting_exists(&mut *conn, meeting_id).await? {
        return Err("Meeting not found".to_string());
    }
    let existing = list_attendees_conn(&mut *conn, meeting_id).await?;
    let mut claimed = vec![false; existing.len()];
    let mut orphaned: Vec<String> = Vec::new();
    let declined_ids: Vec<String> = sqlx::query_scalar::<_, String>(
        "SELECT id FROM meeting_attendees WHERE meeting_id = ? AND link_declined = 1",
    )
    .bind(meeting_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    let declined_keys: Vec<String> = existing
        .iter()
        .filter(|e| declined_ids.contains(&e.id))
        .map(|e| identity_key(e.email.as_deref(), &e.display_name))
        .collect();
    let prepared = prepare_attendees(&mut *conn, incoming, prune, &declined_keys).await?;
    // Explicit picks claim their rows first, so an entry matched by identity key
    // can never take the row a pick is about to claim.
    let mut order: Vec<usize> = (0..prepared.len()).collect();
    order.sort_by_key(|&i| prepared[i].decision.entity_uuid.is_none());

    for &index in &order {
        let p = &prepared[index];
        // The row (if any) that already stands for the person this attendee would
        // be linked to.
        let holder = match p.decision.entity_uuid.as_deref() {
            Some(uuid) => row_holding_entity(&mut *conn, meeting_id, uuid).await?,
            None => None,
        };
        match find_existing(&existing, &claimed, p) {
            Some(i) => {
                claimed[i] = true;
                let e = &existing[i];
                let taken = holder.as_deref().is_some_and(|h| h != e.id);
                let explicit = p.new.entity_uuid.is_some();
                let was_declined = declined_ids.contains(&e.id);
                // `unlink` without a pick cuts the link, whatever the row's state now.
                let cut = prune && p.new.unlink && !explicit;
                // An unlinked row is linked again only by an explicit pick: on the
                // owner path (and for a declined row on any path) email and name
                // decisions apply to new rows only.
                let stay_unlinked =
                    !cut && !explicit && e.entity_uuid.is_none() && (prune || was_declined);
                let declined_flag: i64 = if cut {
                    1
                } else if explicit {
                    0
                } else {
                    was_declined as i64
                };
                let keep = !cut
                    && !stay_unlinked
                    && (taken
                        || (e.confirmed
                            && e.entity_uuid.is_some()
                            && p.decision.match_kind != MatchKind::Manual));
                let (entity_uuid, suggested, match_kind, confirmed, person_meeting_id) = if cut {
                    if let Some(old) = e.person_meeting_id.as_ref() {
                        orphaned.push(old.clone());
                    }
                    let suggestion = p.decision.match_kind == MatchKind::NameSuggestion;
                    (
                        None,
                        p.decision.suggested_entity_uuid.clone(),
                        if suggestion {
                            "name_suggestion".to_string()
                        } else {
                            "unmatched".to_string()
                        },
                        false,
                        None,
                    )
                } else if stay_unlinked {
                    (
                        None,
                        e.suggested_entity_uuid.clone(),
                        e.match_kind.clone(),
                        false,
                        None,
                    )
                } else if keep {
                    (
                        e.entity_uuid.clone(),
                        e.suggested_entity_uuid.clone(),
                        e.match_kind.clone(),
                        e.confirmed,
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
                       person_meeting_id = ?, link_declined = ? \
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
                .bind(declined_flag)
                .bind(&e.id)
                .execute(&mut *conn)
                .await
                .map_err(|e| e.to_string())?;
            }
            None => {
                // A new entry that says `unlink` is created unlinked and declined.
                let cut_new = prune && p.new.unlink && p.new.entity_uuid.is_none();
                if holder.is_some() && !cut_new {
                    // The person is already an attendee through another row.
                    continue;
                }
                let (entity, suggested, kind, confirmed) = if cut_new {
                    (None, None, "unmatched", 0_i64)
                } else {
                    (
                        p.decision.entity_uuid.clone(),
                        p.decision.suggested_entity_uuid.clone(),
                        p.decision.match_kind.as_str(),
                        p.decision.confirmed as i64,
                    )
                };
                sqlx::query(
                    "INSERT INTO meeting_attendees \
                     (id, meeting_id, entity_uuid, suggested_entity_uuid, display_name, email, \
                      source, match_kind, confirmed, person_meeting_id, link_declined, \
                      created_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, \
                             strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                )
                .bind(Uuid::now_v7().to_string())
                .bind(meeting_id)
                .bind(&entity)
                .bind(&suggested)
                .bind(&p.new.display_name)
                .bind(&p.new.email)
                .bind(&p.new.source)
                .bind(kind)
                .bind(confirmed)
                .bind(cut_new as i64)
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

/// The oldest attendee row of a meeting that is linked to this person.
async fn row_holding_entity(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    entity_uuid: &str,
) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM meeting_attendees WHERE meeting_id = ? AND entity_uuid = ? \
         ORDER BY created_at ASC, id ASC LIMIT 1",
    )
    .bind(meeting_id)
    .bind(entity_uuid)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| e.to_string())
}

/// The owner has edited this meeting's attendees: a later save must not apply its
/// own list over them.
async fn mark_attendees_owner(conn: &mut SqliteConnection, meeting_id: &str) -> Result<(), String> {
    sqlx::query("UPDATE meetings SET attendees_source = 'owner' WHERE id = ?")
        .bind(meeting_id)
        .execute(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Replace the attendee list (owner action). Unchanged rows keep their id and
/// `person_meeting_id`; rows missing from `attendees` are removed and their
/// `person_meeting_id`s reported as orphans for the caller to handle. An entry
/// with `unlink: true` (and no `entity_uuid`) clears the link of its row. Marks
/// the list as the owner's, so no later save replaces it.
pub async fn set_attendees(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    attendees: &[NewAttendee],
) -> Result<SetAttendeesOutcome, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let result = async {
        let outcome = set_attendees_conn(&mut tx, meeting_id, attendees, true).await?;
        mark_attendees_owner(&mut tx, meeting_id).await?;
        Ok::<SetAttendeesOutcome, String>(outcome)
    }
    .await;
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
    let person: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM people \
         WHERE entity_uuid = ? AND kind = 'person' AND archived_at IS NULL",
    )
    .bind(entity_uuid)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    if person == 0 {
        return Err("Person not found".to_string());
    }
    mark_attendees_owner(&mut *conn, meeting_id).await?;

    // Another row of this meeting already stands for this person: merge into it
    // (one row per person per meeting) instead of creating a second one.
    if let Some(holder_id) = row_holding_entity(&mut *conn, meeting_id, entity_uuid).await? {
        if holder_id != attendee_id {
            let holder = get_attendee_conn(&mut *conn, meeting_id, &holder_id)
                .await?
                .ok_or_else(|| "Attendee not found".to_string())?;
            sqlx::query(
                "UPDATE meeting_attendees SET suggested_entity_uuid = NULL, \
                   match_kind = 'manual', confirmed = 1, link_declined = 0 \
                 WHERE id = ? AND meeting_id = ?",
            )
            .bind(&holder_id)
            .bind(meeting_id)
            .execute(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
            sqlx::query("DELETE FROM meeting_attendees WHERE id = ? AND meeting_id = ?")
                .bind(attendee_id)
                .bind(meeting_id)
                .execute(&mut *conn)
                .await
                .map_err(|e| e.to_string())?;
            let orphaned = current
                .person_meeting_id
                .clone()
                .filter(|id| holder.person_meeting_id.as_deref() != Some(id.as_str()));
            let attendee = get_attendee_conn(&mut *conn, meeting_id, &holder_id).await?;
            return Ok(AttendeeChange {
                attendee,
                orphaned_person_meeting_id: orphaned,
            });
        }
    }
    let same = current.entity_uuid.as_deref() == Some(entity_uuid);
    let orphaned = if same {
        None
    } else {
        current.person_meeting_id.clone()
    };
    sqlx::query(
        "UPDATE meeting_attendees SET entity_uuid = ?, suggested_entity_uuid = NULL, \
           match_kind = 'manual', confirmed = 1, person_meeting_id = ?, link_declined = 0 \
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
        mark_attendees_owner(&mut tx, meeting_id).await?;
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
        "UPDATE meetings SET version = version + 1, title = ?, title_source = 'user', \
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
            "UPDATE meetings SET version = version + 1, summary_markdown = ?, \
               summary_edited = 1, \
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
            "UPDATE meetings SET version = version + 1, summary_markdown = ?, \
               summary_edited = 0, \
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
    get_parts_conn(&mut *tx, meeting_id).await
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
    store_parts_conn(&mut *tx, project_id, meeting_id, user_notes, transcript).await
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
    get_meeting_conn(&mut *tx, id).await
}

/// [`list_attendees`] inside the caller's transaction (same stable order).
pub async fn list_attendees_tx(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
) -> Result<Vec<MeetingAttendee>, String> {
    list_attendees_conn(&mut *tx, meeting_id).await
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
            "UPDATE meetings SET version = version + 1, summary_markdown = ?, \
               summary_edited = 1, \
               summary_edit_count = summary_edit_count + 1, \
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
             WHERE id = ?",
        )
        .bind(markdown)
        .bind(meeting_id)
    } else {
        sqlx::query(
            "UPDATE meetings SET version = version + 1, summary_markdown = ?, \
               summary_edited = 0, \
               writeup_provider = ?, writeup_model = ?, \
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
             WHERE id = ?",
        )
        .bind(markdown)
        .bind(provider)
        .bind(model)
        .bind(meeting_id)
    };
    let result = query.execute(&mut **tx).await.map_err(|e| e.to_string())?;
    if result.rows_affected() == 0 {
        return Err("Meeting not found".to_string());
    }
    Ok(())
}

/// The owner's own summary, written only when the meeting is still at the
/// version the owner read (`expected_updated_at`, a [`version_token`]). Returns `false`, changing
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
        "UPDATE meetings SET version = version + 1, summary_markdown = ?, \
               summary_edited = 1, \
           summary_edit_count = summary_edit_count + 1, \
           updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
         WHERE id = ? AND updated_at || '#' || version = ?",
    )
    .bind(markdown)
    .bind(meeting_id)
    .bind(expected_updated_at)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() > 0)
}

// ── Reads and small writes for the routes ──────────────────────────────────

/// The meeting of a recording id. When the meetings table has no row yet (a
/// recording saved before meetings existed that the boot backfill has not
/// reached) it is created from the recording's triage row, so a recording the
/// notes list shows as a meeting is never "not found". With `project_id`, only
/// that project's triage row is used. `None` when there is neither a meeting nor
/// a triage row, or when the recording's note is gone (nothing is created for a
/// deleted note). Idempotent.
pub async fn ensure_meeting_for_recording(
    pool: &Pool<Sqlite>,
    recording_id: &str,
    project_id: Option<&str>,
) -> Result<Option<Meeting>, String> {
    let recording_id = recording_id.trim();
    if recording_id.is_empty() {
        return Ok(None);
    }
    if let Some(meeting) = get_meeting(pool, recording_id).await? {
        return Ok(Some(meeting));
    }
    sqlx::query(
        "INSERT OR IGNORE INTO meetings \
             (id, project_id, note_id, title, title_source, created_at, updated_at) \
         SELECT t.recording_id, t.project_id, t.note_id, \
                COALESCE(NULLIF(substr(trim(n.title), 1, ?), ''), 'Meeting'), \
                'auto', t.created_at, t.created_at \
         FROM meeting_triage t \
         JOIN project_notes n ON n.id = t.note_id AND n.project_id = t.project_id \
         WHERE t.recording_id = ? AND (? IS NULL OR t.project_id = ?) \
           AND NOT EXISTS (SELECT 1 FROM meeting_tombstones d WHERE d.recording_id = t.recording_id) \
         ORDER BY t.created_at ASC, t.id ASC LIMIT 1",
    )
    .bind(MAX_TITLE_CHARS as i64)
    .bind(recording_id)
    .bind(project_id)
    .bind(project_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    get_meeting(pool, recording_id).await
}

/// A recording that was deleted on purpose (see [`crate::meeting_triage::delete_meeting`]).
/// Kept so a replayed save is refused and a retried delete can finish the stores
/// the first attempt left (note export, Brain memory and record, hidden session).
/// It holds ids only, never any meeting text: the note's export file is found from
/// the note id alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tombstone {
    pub recording_id: String,
    pub project_id: String,
    pub note_id: Option<String>,
    /// The hidden triage session that held the write-up prompt and reply.
    pub session_id: Option<String>,
    /// The project's slug (an id, not text), so the export folder can still be found
    /// after the project row is gone.
    pub project_slug: Option<String>,
    /// Every store outside the database was verified empty.
    pub stores_done: bool,
}

const TOMBSTONE_COLS: &str =
    "recording_id, project_id, note_id, session_id, project_slug, stores_done";

fn row_to_tombstone(r: &sqlx::sqlite::SqliteRow) -> Tombstone {
    Tombstone {
        recording_id: r.get("recording_id"),
        project_id: r.get("project_id"),
        note_id: r.get("note_id"),
        session_id: r.get("session_id"),
        project_slug: r.get("project_slug"),
        stores_done: r.get::<i64, _>("stores_done") != 0,
    }
}

/// A writer must check on its own connection, under its write lock. A
/// tombstone applies to the recording ID even if another project kept a note.
pub(crate) async fn recording_deleted_conn(
    conn: &mut SqliteConnection,
    recording_id: &str,
) -> Result<bool, String> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM meeting_tombstones WHERE recording_id = ?)")
        .bind(recording_id.trim())
        .fetch_one(conn)
        .await
        .map_err(|e| e.to_string())
}

/// The tombstone of a recording id, if it was deleted.
pub async fn get_tombstone(
    pool: &Pool<Sqlite>,
    recording_id: &str,
) -> Result<Option<Tombstone>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TOMBSTONE_COLS} FROM meeting_tombstones WHERE recording_id = ?"
    )))
    .bind(recording_id.trim())
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_tombstone))
}

/// Tombstones whose outside stores are not known to be empty, oldest first.
pub async fn pending_tombstones(pool: &Pool<Sqlite>, limit: i64) -> Result<Vec<Tombstone>, String> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TOMBSTONE_COLS} FROM meeting_tombstones WHERE stores_done = 0 \
         ORDER BY deleted_at ASC LIMIT ?"
    )))
    .bind(limit.max(1))
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(row_to_tombstone).collect())
}

/// Record that every outside store of a deleted recording was verified empty.
pub async fn mark_tombstone_done(pool: &Pool<Sqlite>, recording_id: &str) -> Result<(), String> {
    sqlx::query("UPDATE meeting_tombstones SET stores_done = 1 WHERE recording_id = ?")
        .bind(recording_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Every recording id of a project: its meetings and its triage rows (a recording
/// saved before meetings existed has only the latter).
pub async fn recording_ids_for_project(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> Result<Vec<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM meetings WHERE project_id = ? \
         UNION SELECT recording_id FROM meeting_triage WHERE project_id = ?",
    )
    .bind(project_id)
    .bind(project_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

/// A recording of this project with a write-up queued or running, if any.
pub async fn running_recording_in_project(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT recording_id FROM meeting_triage \
         WHERE project_id = ? AND status IN ('pending','running') LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())
}

/// The id of the meeting whose note this is (from the triage row or the meeting
/// row), so the note PUT can refuse a meeting note.
pub async fn meeting_id_for_note(
    pool: &Pool<Sqlite>,
    project_id: &str,
    note_id: &str,
) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT recording_id FROM meeting_triage WHERE project_id = ? AND note_id = ? \
         UNION SELECT id FROM meetings WHERE project_id = ? AND note_id = ? LIMIT 1",
    )
    .bind(project_id)
    .bind(note_id)
    .bind(project_id)
    .bind(note_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())
}

/// The owner says no to a suggested person: the suggestion is cleared and the row
/// is marked declined, so only an explicit pick or a confirm links it later. Only
/// an unlinked row can decline (a linked row is unlinked or removed instead).
pub async fn decline_suggestion(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    attendee_id: &str,
) -> Result<MeetingAttendee, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let result = async {
        let current = get_attendee_conn(&mut tx, meeting_id, attendee_id)
            .await?
            .ok_or_else(|| "Attendee not found".to_string())?;
        if current.entity_uuid.is_some() {
            return Err("Attendee is linked to a person; unlink or remove it instead".to_string());
        }
        sqlx::query(
            "UPDATE meeting_attendees SET suggested_entity_uuid = NULL, \
               match_kind = 'unmatched', confirmed = 0, link_declined = 1 \
             WHERE id = ? AND meeting_id = ?",
        )
        .bind(attendee_id)
        .bind(meeting_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        mark_attendees_owner(&mut tx, meeting_id).await?;
        get_attendee_conn(&mut tx, meeting_id, attendee_id)
            .await?
            .ok_or_else(|| "Attendee not found".to_string())
    }
    .await;
    finish(tx, result).await
}

/// A confirmed attendee as the library shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAttendee {
    pub entity_uuid: String,
    pub display_name: String,
}

/// What a library row needs beyond the meeting row itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryExtras {
    pub project_name: String,
    /// Status of the latest write-up run (`pending` .. `skipped`), if any.
    pub run_status: Option<String>,
    /// Open to-do cards of the meeting (not archived, superseded or finished).
    pub open_todo_count: i64,
    /// The open to-dos that are the owner's own: owned by "You" (attendee 0) or by nobody.
    /// A to-do owned by another attendee, linked or not, is not counted.
    pub open_own_todo_count: i64,
    /// Open per-person follow-ups filed from the meeting.
    pub open_follow_up_count: i64,
    /// Confirmed attendees, oldest first, named from the people table.
    pub attendees: Vec<LibraryAttendee>,
}

/// [`LibraryExtras`] for a page of meeting ids, in three batched queries
/// (replacing two correlated 4-table subqueries per meeting row with one
/// grouped aggregation).
pub async fn library_extras(
    pool: &Pool<Sqlite>,
    ids: &[String],
) -> Result<HashMap<String, LibraryExtras>, String> {
    let mut out: HashMap<String, LibraryExtras> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let marks = vec!["?"; ids.len()].join(", ");
    let terminal = crate::cards::terminal_column_sql("bc");
    let sql = format!(
        "SELECT m.id AS id, COALESCE(p.name, m.project_id) AS project_name, \
           (SELECT t.status FROM meeting_triage t \
             WHERE t.recording_id = m.id AND t.project_id = m.project_id) AS run_status, \
           (SELECT COUNT(*) FROM person_meetings pm \
             WHERE pm.meeting_id = m.id AND pm.follow_up_done = 0 \
               AND (TRIM(pm.follow_up_note) != '' OR COALESCE(pm.follow_up_at, '') != '')) \
             AS open_follow_ups \
         FROM meetings m LEFT JOIN projects p ON p.id = m.project_id \
         WHERE m.id IN ({marks})"
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for id in ids {
        query = query.bind(id.clone());
    }
    let rows = query.fetch_all(pool).await.map_err(|e| e.to_string())?;
    for r in &rows {
        out.insert(
            r.get::<String, _>("id"),
            LibraryExtras {
                project_name: r.get("project_name"),
                run_status: r.get("run_status"),
                open_todo_count: 0,
                open_own_todo_count: 0,
                open_follow_up_count: r.get("open_follow_ups"),
                attendees: Vec::new(),
            },
        );
    }
    let todo_sql = format!(
        "SELECT m.id AS id, \
                COUNT(DISTINCT c.id) AS open_todos, \
                COUNT(DISTINCT CASE \
                    WHEN COALESCE(json_extract(c.metadata_json, '$.owner_attendee'), 0) = 0 \
                    THEN c.id END) AS own_todos \
         FROM meetings m \
         JOIN meeting_triage t ON t.recording_id = m.id AND t.project_id = m.project_id \
         JOIN meeting_triage_items i ON i.triage_id = t.id \
         JOIN cards c ON c.id = i.card_id \
         LEFT JOIN board_columns bc ON bc.id = c.column_id \
         WHERE m.id IN ({marks}) \
           AND c.archived_at IS NULL \
           AND json_extract(c.metadata_json, '$.superseded') IS NULL \
           AND NOT {terminal} \
         GROUP BY m.id"
    );
    let mut todo_query = sqlx::query(sqlx::AssertSqlSafe(todo_sql));
    for id in ids {
        todo_query = todo_query.bind(id.clone());
    }
    let todo_rows = todo_query
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    for r in &todo_rows {
        if let Some(extras) = out.get_mut(&r.get::<String, _>("id")) {
            extras.open_todo_count = r.get("open_todos");
            extras.open_own_todo_count = r.get("own_todos");
        }
    }
    let sql = format!(
        "SELECT a.meeting_id AS meeting_id, a.entity_uuid AS entity_uuid, \
                COALESCE(p.display_name, a.display_name) AS display_name \
         FROM meeting_attendees a LEFT JOIN people p ON p.entity_uuid = a.entity_uuid \
         WHERE a.meeting_id IN ({marks}) AND a.confirmed = 1 AND a.entity_uuid IS NOT NULL \
         ORDER BY a.created_at ASC, a.rowid ASC"
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for id in ids {
        query = query.bind(id.clone());
    }
    let rows = query.fetch_all(pool).await.map_err(|e| e.to_string())?;
    for r in &rows {
        if let Some(extras) = out.get_mut(&r.get::<String, _>("meeting_id")) {
            extras.attendees.push(LibraryAttendee {
                entity_uuid: r.get("entity_uuid"),
                display_name: r.get("display_name"),
            });
        }
    }
    Ok(out)
}

/// One to-do card that came from a meeting's write-ups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingCard {
    pub id: String,
    /// Optional first draft for review. Never a sent message or a completed task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preparation: Option<crate::meeting_writeup::OwnerPreparation>,
    pub title: String,
    pub column_name: Option<String>,
    /// `open` or `done`: the card sits in a terminal column (bound to `complete` or
    /// `cancelled`, or named like one), by the board's own rule.
    pub status: String,
    pub owner_label: Option<String>,
    pub owner_entity_uuid: Option<String>,
    pub due: Option<String>,
    pub archived: bool,
    /// A regenerate dropped the to-do but the owner had touched the card.
    pub superseded: bool,
}

/// EVERY card filed from the meeting, whichever write-up made it (the triage
/// receipt lists only the latest write-up's). Archived and superseded cards are
/// included and flagged; the caller decides what to hide.
pub async fn meeting_cards(
    pool: &Pool<Sqlite>,
    meeting: &Meeting,
) -> Result<Vec<MeetingCard>, String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let mut suggestions = crate::meeting_triage::review_drafts(&mut tx, meeting).await?;
    let rows = sqlx::query(
        "SELECT c.id AS id, c.title AS title, bc.name AS column_name, group_concat(i.item_key) AS item_keys, \
                (c.card_type = 'standard' AND c.assigned_to IS NULL AND bc.id IS NOT NULL \
                 AND bc.project_id = c.project_id) AS unassigned, \
                bc.state_binding AS state_binding, \
                c.metadata_json AS metadata_json, (c.archived_at IS NOT NULL) AS archived \
         FROM meeting_triage_items i \
         JOIN meeting_triage t ON t.id = i.triage_id \
         JOIN cards c ON c.id = i.card_id \
         LEFT JOIN board_columns bc ON bc.id = c.column_id \
         WHERE t.recording_id = ? AND t.project_id = ? \
         AND c.project_id = t.project_id
         GROUP BY c.id ORDER BY c.created_at ASC, c.id ASC",
    )
    .bind(&meeting.id)
    .bind(&meeting.project_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| {
            let metadata: serde_json::Value = r
                .get::<Option<String>, _>("metadata_json")
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or(serde_json::Value::Null);
            let text = |key: &str| {
                metadata
                    .get(key)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            let column_name: Option<String> = r.get("column_name");
            let binding: Option<String> = r.get("state_binding");
            let done = crate::cards::is_terminal_column(column_name.as_deref(), binding.as_deref());
            let archived = r.get::<i64, _>("archived") != 0;
            let superseded = metadata["superseded"].as_bool().unwrap_or(false);
            let title: String = r.get("title");
            let id: String = r.get("id");
            let suggestion = suggestions.remove(&id).filter(|item| {
                !archived
                    && !superseded
                    && !done
                    && r.get::<i64, _>("unassigned") != 0
                    && metadata["owner_attendee"].as_u64() == Some(0)
                    && metadata["owner_entity_uuid"].is_null()
                    && metadata["owner_label"].as_str() == Some("You")
                    && metadata["source"].as_str() == Some("meeting_triage")
                    && metadata["source_recording_id"].as_str() == Some(meeting.id.as_str())
                    && metadata["source_note_id"].as_str() == meeting.note_id.as_deref()
                    && metadata["source_triage_id"].as_str() == Some(item.triage_id.as_str())
                    && item.title == title
                    && r.get::<&str, _>("item_keys")
                        .split(',')
                        .any(|key| key == item.key)
            });
            let (draft, preparation) = suggestion
                .map(|item| (item.draft, item.preparation))
                .unwrap_or_default();
            MeetingCard {
                id,
                title,
                draft,
                preparation,
                status: if done { "done" } else { "open" }.to_string(),
                column_name,
                owner_label: text("owner_label"),
                owner_entity_uuid: text("owner_entity_uuid"),
                due: text("dueDate").or_else(|| text("due")),
                archived,
                superseded,
            }
        })
        .collect())
}

/// What the meeting filed under one person (a `person_meetings` row).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingPersonRow {
    pub person_meeting_id: String,
    pub entity_uuid: String,
    pub display_name: String,
    pub notes: String,
    pub follow_up_at: Option<String>,
    pub follow_up_note: String,
    pub follow_up_done: bool,
}

/// The per-person rows filed from one meeting, oldest first.
pub async fn meeting_people(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
) -> Result<Vec<MeetingPersonRow>, String> {
    let rows = sqlx::query(
        "SELECT pm.id AS id, pm.entity_uuid AS entity_uuid, \
                COALESCE(p.display_name, '') AS display_name, pm.notes AS notes, \
                pm.follow_up_at AS follow_up_at, pm.follow_up_note AS follow_up_note, \
                pm.follow_up_done AS follow_up_done \
         FROM person_meetings pm LEFT JOIN people p ON p.entity_uuid = pm.entity_uuid \
         WHERE pm.meeting_id = ? ORDER BY pm.created_at ASC, pm.id ASC",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| MeetingPersonRow {
            person_meeting_id: r.get("id"),
            entity_uuid: r.get("entity_uuid"),
            display_name: r.get("display_name"),
            notes: r.get("notes"),
            follow_up_at: r.get("follow_up_at"),
            follow_up_note: r.get("follow_up_note"),
            follow_up_done: r.get::<i64, _>("follow_up_done") != 0,
        })
        .collect())
}

/// An open to-do owned by a person (what they owe), with the meeting it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwedCard {
    pub id: String,
    pub title: String,
    pub project_id: String,
    pub column_name: String,
    pub due: Option<String>,
    pub meeting_id: Option<String>,
    pub meeting_title: Option<String>,
}

/// Open to-do cards whose owner is this person (`owner_entity_uuid`), soonest due
/// first. Archived, superseded and finished cards are left out.
pub async fn owed_by_person(
    pool: &Pool<Sqlite>,
    entity_uuid: &str,
) -> Result<Vec<OwedCard>, String> {
    let terminal = crate::cards::terminal_column_sql("bc");
    let sql = format!(
        "SELECT c.id AS id, c.title AS title, c.project_id AS project_id, \
                COALESCE(bc.name, '') AS column_name, \
                COALESCE(CAST(json_extract(c.metadata_json, '$.dueDate') AS TEXT), \
                         CAST(json_extract(c.metadata_json, '$.due') AS TEXT)) AS due, \
                (SELECT t.recording_id FROM meeting_triage_items i \
                   JOIN meeting_triage t ON t.id = i.triage_id \
                  WHERE i.card_id = c.id ORDER BY t.created_at ASC, t.id ASC LIMIT 1) \
                  AS meeting_id, \
                (SELECT m.title FROM meetings m WHERE m.id = ( \
                   SELECT t.recording_id FROM meeting_triage_items i \
                     JOIN meeting_triage t ON t.id = i.triage_id \
                    WHERE i.card_id = c.id ORDER BY t.created_at ASC, t.id ASC LIMIT 1)) \
                  AS meeting_title \
         FROM cards c LEFT JOIN board_columns bc ON bc.id = c.column_id \
         WHERE c.archived_at IS NULL \
           AND json_extract(c.metadata_json, '$.owner_entity_uuid') = ? \
           AND json_extract(c.metadata_json, '$.superseded') IS NULL \
           AND NOT {terminal} \
         ORDER BY due IS NULL, due ASC, c.created_at ASC, c.id ASC LIMIT 200"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(entity_uuid)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| OwedCard {
            id: r.get("id"),
            title: r.get("title"),
            project_id: r.get("project_id"),
            column_name: r.get("column_name"),
            due: r.try_get::<Option<String>, _>("due").ok().flatten(),
            meeting_id: r.get("meeting_id"),
            meeting_title: r.get("meeting_title"),
        })
        .collect())
}

// ── People merge ───────────────────────────────────────────────────────────

/// One attendee row a merge re-pointed from the duplicate to the survivor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttendeeLinkMove {
    pub id: String,
    /// The row's `person_meeting_id` before the merge.
    #[serde(default)]
    pub person_meeting_id: Option<String>,
}

/// What [`repoint_person`] changed, so an undo can put it back.
#[derive(Debug, Clone, Default)]
pub struct RepointOutcome {
    /// Rows whose `entity_uuid` moved from the duplicate to the survivor.
    pub links: Vec<AttendeeLinkMove>,
    /// Rows whose `suggested_entity_uuid` moved (ids only; a suggestion is not a link).
    pub suggestion_ids: Vec<String>,
    /// Duplicate-linked rows removed because the survivor already had a row in
    /// that meeting (one row per person per meeting), verbatim.
    pub dropped: Vec<MeetingAttendee>,
    /// Survivor rows that took over a removed row's `person_meeting_id`.
    pub adopted: Vec<String>,
}

/// Re-point attendee links from a merged-away person to the survivor, in the
/// merge's own transaction. Call right after `person_meetings.entity_uuid` has
/// been moved (with `UPDATE OR IGNORE`, because the new `(entity_uuid,
/// meeting_id)` unique index can collide when both people attended the same
/// meeting). An attendee whose `person_meeting_id` pointed at a row that did
/// not move is re-pointed at the survivor's row for that meeting. When both
/// people are attendees of one meeting, the duplicate's attendee row is removed
/// (the survivor's row stands for the person) and reported in the outcome, which
/// the merge stores in its undo snapshot.
pub async fn repoint_person(
    tx: &mut Transaction<'_, Sqlite>,
    survivor_uuid: &str,
    duplicate_uuid: &str,
) -> Result<RepointOutcome, String> {
    let mut outcome = RepointOutcome::default();
    let table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'meeting_attendees'",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    if table == 0 {
        return Ok(outcome);
    }
    outcome.suggestion_ids = sqlx::query_scalar::<_, String>(
        "SELECT id FROM meeting_attendees WHERE suggested_entity_uuid = ?",
    )
    .bind(duplicate_uuid)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;

    // Meetings both people attended: merge the duplicate's row into the survivor's.
    let pairs: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT d.meeting_id, d.id, s.id FROM meeting_attendees d \
         JOIN meeting_attendees s \
           ON s.meeting_id = d.meeting_id AND s.entity_uuid = ? \
         WHERE d.entity_uuid = ?",
    )
    .bind(survivor_uuid)
    .bind(duplicate_uuid)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    for (meeting_id, dup_id, kept_id) in pairs {
        let dropped = get_attendee_conn(&mut *tx, &meeting_id, &dup_id).await?;
        let kept = get_attendee_conn(&mut *tx, &meeting_id, &kept_id).await?;
        let (Some(dropped), Some(kept)) = (dropped, kept) else {
            continue;
        };
        if kept.person_meeting_id.is_none() && dropped.person_meeting_id.is_some() {
            sqlx::query("UPDATE meeting_attendees SET person_meeting_id = ? WHERE id = ?")
                .bind(&dropped.person_meeting_id)
                .bind(&kept.id)
                .execute(&mut **tx)
                .await
                .map_err(|e| e.to_string())?;
            outcome.adopted.push(kept.id.clone());
        }
        sqlx::query("DELETE FROM meeting_attendees WHERE id = ?")
            .bind(&dropped.id)
            .execute(&mut **tx)
            .await
            .map_err(|e| e.to_string())?;
        outcome.dropped.push(dropped);
    }

    let moving: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT id, person_meeting_id FROM meeting_attendees WHERE entity_uuid = ?")
            .bind(duplicate_uuid)
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| e.to_string())?;
    outcome.links = moving
        .into_iter()
        .map(|(id, person_meeting_id)| AttendeeLinkMove {
            id,
            person_meeting_id,
        })
        .collect();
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
    Ok(outcome)
}

// ── Single-row attendee edits ──────────────────────────────────────────────

/// Add ONE attendee (the owner's action), without touching the others. The same
/// linking rule as a new row on the owner path: a pick of an existing person links
/// (`manual`), an exact email links (`email_exact`), a name alone is only a
/// suggestion. Marks the list as the owner's. Errors: "already an attendee" when the
/// person the entry resolves to is already in the meeting, or the same email (or, with
/// no email, name) already has a row; "at most N attendees"; "display name is required".
pub async fn add_attendee(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    new: &NewAttendee,
) -> Result<MeetingAttendee, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let result = async {
        if !meeting_exists(&mut tx, meeting_id).await? {
            return Err("Meeting not found".to_string());
        }
        let existing = list_attendees_conn(&mut tx, meeting_id).await?;
        if existing.len() >= MAX_ATTENDEES {
            return Err(format!("at most {MAX_ATTENDEES} attendees"));
        }
        let prepared = prepare_attendees(&mut tx, std::slice::from_ref(new), true, &[]).await?;
        let Some(one) = prepared.into_iter().next() else {
            return Err("display name is required".to_string());
        };
        let key = identity_key(one.new.email.as_deref(), &one.new.display_name);
        let same_row = existing
            .iter()
            .any(|e| identity_key(e.email.as_deref(), &e.display_name) == key);
        let holder = match one.decision.entity_uuid.as_deref() {
            Some(uuid) => row_holding_entity(&mut tx, meeting_id, uuid).await?,
            None => None,
        };
        if same_row || holder.is_some() {
            return Err("that person is already an attendee of this meeting".to_string());
        }
        let id = Uuid::now_v7().to_string();
        sqlx::query(
            "INSERT INTO meeting_attendees \
             (id, meeting_id, entity_uuid, suggested_entity_uuid, display_name, email, \
              source, match_kind, confirmed, person_meeting_id, link_declined, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, 0, \
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
        )
        .bind(&id)
        .bind(meeting_id)
        .bind(&one.decision.entity_uuid)
        .bind(&one.decision.suggested_entity_uuid)
        .bind(&one.new.display_name)
        .bind(&one.new.email)
        .bind(&one.new.source)
        .bind(one.decision.match_kind.as_str())
        .bind(one.decision.confirmed as i64)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        mark_attendees_owner(&mut tx, meeting_id).await?;
        get_attendee_conn(&mut tx, meeting_id, &id)
            .await?
            .ok_or_else(|| "Attendee not found".to_string())
    }
    .await;
    finish(tx, result).await
}

/// Cut the link of ONE attendee (the owner's action): the person is no longer
/// filed under this meeting, and the row stays declined (only an explicit pick or a
/// confirm links it again). "is not linked" when it has no link. Reports the
/// per-person row it held as orphaned, for the caller to refile.
pub async fn unlink_attendee(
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
        if current.entity_uuid.is_none() {
            return Err("Attendee is not linked to a person".to_string());
        }
        sqlx::query(
            "UPDATE meeting_attendees SET entity_uuid = NULL, suggested_entity_uuid = NULL, \
               match_kind = 'unmatched', confirmed = 0, person_meeting_id = NULL, \
               link_declined = 1 \
             WHERE id = ? AND meeting_id = ?",
        )
        .bind(attendee_id)
        .bind(meeting_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        mark_attendees_owner(&mut tx, meeting_id).await?;
        let attendee = get_attendee_conn(&mut tx, meeting_id, attendee_id).await?;
        Ok::<AttendeeChange, String>(AttendeeChange {
            attendee,
            orphaned_person_meeting_id: current.person_meeting_id,
        })
    }
    .await;
    finish(tx, result).await
}

// ── Read side for the agent's meeting tools ────────────────────────────────

/// Filters of [`list_meetings_for_agent`]. All of them AND together.
#[derive(Debug, Clone, Default)]
pub struct AgentMeetingFilter {
    pub project_id: Option<String>,
    /// Only meetings where this person is a CONFIRMED attendee.
    pub person_entity_uuid: Option<String>,
    /// Meetings that started (or, with no start, were created) at or after this.
    pub since: Option<String>,
    /// Meetings that started (or were created) before this.
    pub until: Option<String>,
    /// Case-insensitive substring over title, summary and attendee names.
    pub q: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMeetingList {
    pub meetings: Vec<MeetingSummary>,
    /// Meetings that matched, before `limit`.
    pub total: usize,
}

/// Newest first, like [`list_meetings`], with a date range, a search that also
/// reads attendee names, and the exact number of matches.
pub async fn list_meetings_for_agent(
    pool: &Pool<Sqlite>,
    filter: &AgentMeetingFilter,
) -> Result<AgentMeetingList, String> {
    let limit = filter.limit.clamp(1, MAX_LIST_LIMIT);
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
    if let Some(since) = clean(filter.since.as_deref()) {
        conds.push("COALESCE(m.started_at, m.created_at) >= ?");
        binds.push(norm_instant(Some(&since)).unwrap_or(since));
    }
    if let Some(until) = clean(filter.until.as_deref()) {
        conds.push("COALESCE(m.started_at, m.created_at) < ?");
        binds.push(norm_instant(Some(&until)).unwrap_or(until));
    }
    if let Some(q) = clean(filter.q.as_deref()) {
        conds.push(
            "(m.title LIKE ? ESCAPE '\\' OR m.summary_markdown LIKE ? ESCAPE '\\' \
             OR EXISTS (SELECT 1 FROM meeting_attendees a \
                WHERE a.meeting_id = m.id AND a.display_name LIKE ? ESCAPE '\\'))",
        );
        let pattern = format!("%{}%", escape_like(&q));
        binds.push(pattern.clone());
        binds.push(pattern.clone());
        binds.push(pattern);
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let count_sql = format!("SELECT COUNT(*) FROM meetings m {where_sql}");
    let mut count_query = sqlx::query(sqlx::AssertSqlSafe(count_sql));
    for value in &binds {
        count_query = count_query.bind(value.clone());
    }
    let total = count_query
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?
        .get::<i64, _>(0)
        .max(0) as usize;
    let sql = format!(
        "SELECT m.id, m.project_id, m.note_id, m.title, m.title_source, m.started_at, \
         m.ended_at, m.source, m.summary_edited, m.created_at, m.updated_at, m.version, \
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
        .bind(limit as i64)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(AgentMeetingList {
        meetings: rows.iter().map(row_to_summary).collect(),
        total,
    })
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
            unlink: false,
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
            &[
                attendee("First", None, None),
                attendee("Second", None, None),
            ],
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
        assert_eq!(
            out.attendees[0].person_meeting_id.as_deref(),
            Some(pm.as_str())
        );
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
        assert_eq!(
            confirmed.entity_uuid.as_deref(),
            Some(dee.entity_uuid.as_str())
        );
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
        assert_eq!(
            linked.entity_uuid.as_deref(),
            Some(dup.entity_uuid.as_str())
        );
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
        assert_eq!(
            linked.entity_uuid.as_deref(),
            Some(survivor.entity_uuid.as_str())
        );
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
            assert_eq!(
                row.entity_uuid.as_deref(),
                Some(survivor.entity_uuid.as_str())
            );
            let pm = row.person_meeting_id.as_deref().unwrap();
            let found: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM person_meetings WHERE id = ?")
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

        let all = list_meetings(&pool, &MeetingFilter::default())
            .await
            .unwrap();
        assert_eq!(all.meetings.len(), 2);
        assert!(!all.truncated);

        let by_person = |uuid: &str| MeetingFilter {
            person_entity_uuid: Some(uuid.to_string()),
            ..Default::default()
        };
        let ada_list = list_meetings(&pool, &by_person(&ada.entity_uuid))
            .await
            .unwrap();
        assert_eq!(ada_list.meetings.len(), 1);
        assert_eq!(ada_list.meetings[0].id, "rec-9");
        assert_eq!(ada_list.meetings[0].attendee_count, 2);
        assert_eq!(ada_list.meetings[0].confirmed_attendee_count, 1);
        let cy_list = list_meetings(&pool, &by_person(&cy.entity_uuid))
            .await
            .unwrap();
        assert_eq!(cy_list.meetings[0].id, "rec-10");
        let dee_list = list_meetings(&pool, &by_person(&dee.entity_uuid))
            .await
            .unwrap();
        assert!(
            dee_list.meetings.is_empty(),
            "a name suggestion is not a link"
        );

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

    /// A database that ran an earlier shape of the tombstone table (ids and times
    /// only) is upgraded by `apply_schema`: reads and inserts of the new shape work.
    #[tokio::test]
    async fn an_older_tombstone_table_is_upgraded_in_place() {
        let pool = fresh().await;
        sqlx::query("DROP TABLE meeting_tombstones")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE meeting_tombstones (
                recording_id    TEXT PRIMARY KEY,
                project_id      TEXT NOT NULL,
                note_id         TEXT,
                note_title      TEXT,
                note_created_at TEXT,
                session_id      TEXT,
                deleted_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO meeting_tombstones (recording_id, project_id) VALUES ('old', 'p')",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            get_tombstone(&pool, "old").await.is_err(),
            "the old shape cannot be read"
        );

        apply_schema(&pool).await.unwrap();
        apply_schema(&pool).await.unwrap(); // idempotent
        let old = get_tombstone(&pool, "old").await.unwrap().unwrap();
        assert!(!old.stores_done);
        assert_eq!(old.project_slug, None);
        sqlx::query(
            "INSERT INTO meeting_tombstones \
             (recording_id, project_id, note_id, session_id, project_slug) \
             VALUES ('new', 'p', 'n', 's', 'slug')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let new = get_tombstone(&pool, "new").await.unwrap().unwrap();
        assert_eq!(new.project_slug.as_deref(), Some("slug"));
        assert_eq!(pending_tombstones(&pool, 10).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn summary_tracks_edits_and_provenance() {
        let pool = fresh().await;
        save(&pool, "rec-11", None).await;
        set_summary(
            &pool,
            "rec-11",
            "## Summary",
            Some("local"),
            Some("m1"),
            false,
        )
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

    // ── Lenient save metadata (R1-B1) ─────────────────────────────────────

    #[test]
    fn meeting_meta_is_read_field_by_field() {
        use serde_json::json;
        let meta = parse_meeting_meta(&json!({
            "title": "Planning",
            "titleSource": null,
            "startedAt": 1731945600000i64,
            "endedAt": "2026-08-20T16:00:00Z",
            "sides": 7,
            "calendarUid": ["x"],
            "attendees": [
                {"displayName": "Ada", "email": "ada@example.com", "source": null},
                {"displayName": null, "email": "x@example.com"},
                "not an object",
                42,
                {"displayName": "Bob", "entityUuid": 5, "unlink": "yes"}
            ]
        }))
        .expect("an object always parses");
        assert_eq!(meta.title.as_deref(), Some("Planning"));
        assert!(meta.title_source.is_none());
        assert!(meta.started_at.is_none(), "a numeric instant is dropped");
        assert_eq!(meta.ended_at.as_deref(), Some("2026-08-20T16:00:00Z"));
        assert!(meta.sides.is_none() && meta.calendar_uid.is_none());
        let attendees = meta.attendees.unwrap();
        let names: Vec<&str> = attendees.iter().map(|a| a.display_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Ada", "", "Bob"],
            "bad entries dropped, the rest kept"
        );
        assert_eq!(attendees[0].source, "manual");
        assert!(attendees[2].entity_uuid.is_none() && !attendees[2].unlink);

        let meta = parse_meeting_meta(&json!({"title": "T", "attendees": {}})).unwrap();
        assert_eq!(meta.title.as_deref(), Some("T"));
        assert!(
            meta.attendees.is_none(),
            "attendees: {{}} is dropped, not fatal"
        );

        for wrong in [json!("text"), json!(5), json!([1, 2]), json!(null)] {
            assert!(parse_meeting_meta(&wrong).is_none());
        }
    }

    #[tokio::test]
    async fn a_malformed_meeting_object_still_saves_the_note_and_applies_the_good_parts() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", Some("ada@example.com")).await;
        let meta = parse_meeting_meta(&serde_json::json!({
            "title": "Planning",
            "startedAt": 1731945600000i64,
            "attendees": [
                {"displayName": "Ada", "email": "ada@example.com"},
                {"displayName": null},
                "junk",
                {"displayName": "Zed"}
            ]
        }))
        .unwrap();
        let saved = save(&pool, "rec-lenient", Some(&meta)).await;
        assert!(saved.triage.created);
        let m = get_meeting(&pool, "rec-lenient").await.unwrap().unwrap();
        assert_eq!(m.title, "Planning");
        assert!(m.started_at.is_none());
        let rows = list_attendees(&pool, "rec-lenient").await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            by_name(&rows, "Ada").entity_uuid.as_deref(),
            Some(ada.entity_uuid.as_str())
        );
        assert_eq!(by_name(&rows, "Zed").match_kind, "unmatched");
    }

    // ── A failing meeting upsert never fails the note save ────────────────

    #[tokio::test]
    async fn a_failing_meeting_upsert_does_not_fail_the_note_save() {
        let pool = fresh().await;
        sqlx::query("DROP TABLE meeting_attendees")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DROP TABLE meetings")
            .execute(&pool)
            .await
            .unwrap();
        let meta = meta_with(vec![attendee("Ada", None, None)]);
        let saved = save(&pool, "rec-gone", Some(&meta)).await;
        assert!(saved.triage.created);
        let notes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_notes WHERE id = ?")
            .bind(&saved.note.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(notes, 1);
    }

    #[tokio::test]
    async fn a_failure_midway_leaves_no_half_written_meeting() {
        let pool = fresh().await;
        sqlx::query(
            "CREATE TRIGGER boom BEFORE INSERT ON meeting_attendees \
             BEGIN SELECT RAISE(ABORT, 'boom'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let meta = meta_with(vec![attendee("Ada", None, None)]);
        let saved = save(&pool, "rec-half", Some(&meta)).await;
        assert!(saved.triage.created, "the note still saved");
        let meetings: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(meetings, 0, "the savepoint undid the meeting row");
    }

    #[tokio::test]
    async fn the_same_recording_in_another_project_keeps_the_first_meeting() {
        let pool = fresh().await;
        save(&pool, "rec-x", None).await;
        let other = crate::projects::create_project(
            &pool,
            crate::projects::CreateProject {
                name: "Other".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;
        let second = crate::meeting_triage::save_meeting_note_with_meta(
            &pool,
            None,
            &other,
            "rec-x",
            true,
            Some("Standup"),
            "the body",
            None,
        )
        .await
        .unwrap();
        assert!(second.triage.created, "the note and triage row still saved");
        let m = get_meeting(&pool, "rec-x").await.unwrap().unwrap();
        assert_eq!(
            m.project_id, PERSONAL_PROJECT_ID,
            "callers compare project_id"
        );
    }

    #[tokio::test]
    async fn a_deleted_global_id_cannot_return_via_metadata_replay_lazy_read_or_backfill() {
        let pool = fresh().await;
        let recording = "shared-deleted";
        let first = save(&pool, recording, None).await;
        let other = crate::projects::create_project(
            &pool,
            crate::projects::CreateProject {
                name: "Separate notes".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;
        let other_note = crate::meeting_triage::save_meeting_note(
            &pool,
            None,
            &other,
            recording,
            true,
            None,
            "Another project's note",
        )
        .await
        .unwrap();
        sqlx::query("UPDATE meeting_triage SET status='skipped' WHERE id=?")
            .bind(&first.triage.id)
            .execute(&pool)
            .await
            .unwrap();
        crate::meeting_triage::delete_meeting(&pool, recording)
            .await
            .unwrap();

        // A note retry completed its catalogue repair just before the delete.
        // Its separate metadata transaction cannot recreate the recording.
        let replay = upsert_meeting_on_save(
            &pool,
            PERSONAL_PROJECT_ID,
            recording,
            Some(&first.note.id),
            first.note.title.as_deref(),
            None,
        )
        .await;
        assert!(replay.unwrap_err().contains("deleted"));
        assert!(ensure_meeting_for_recording(&pool, recording, Some(&other))
            .await
            .unwrap()
            .is_none());
        assert_eq!(backfill_meetings_from_triage(&pool).await.unwrap(), 0);
        assert!(get_meeting(&pool, recording).await.unwrap().is_none());
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_notes WHERE id=?")
            .bind(&other_note.note.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 1, "the second project's note is independent");
    }

    // ── Owner corrections survive a replayed save (R1-B3) ─────────────────

    #[tokio::test]
    async fn a_stale_replay_cannot_undo_an_owner_correction() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", None).await;
        let bea = person(&pool, "person:bea", "Bea Bell", None).await;
        let meta = meta_with(vec![attendee("Dana", None, Some(&ada.entity_uuid))]);
        save(&pool, "rec-r1", Some(&meta)).await;
        let row = list_attendees(&pool, "rec-r1").await.unwrap().remove(0);
        confirm_attendee(&pool, "rec-r1", &row.id, &bea.entity_uuid)
            .await
            .unwrap();

        save(&pool, "rec-r1", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-r1").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].entity_uuid.as_deref(),
            Some(bea.entity_uuid.as_str())
        );
        assert!(rows[0].confirmed);
    }

    #[tokio::test]
    async fn an_attendee_the_owner_removed_stays_removed_after_a_replay() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", None).await;
        let meta = meta_with(vec![
            attendee("Dana", None, Some(&ada.entity_uuid)),
            attendee("Eve", None, None),
        ]);
        save(&pool, "rec-r2", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-r2").await.unwrap();
        remove_attendee(&pool, "rec-r2", &by_name(&rows, "Dana").id)
            .await
            .unwrap();

        save(&pool, "rec-r2", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-r2").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].display_name, "Eve");
    }

    #[tokio::test]
    async fn a_save_fills_an_empty_list_once_and_never_after_an_owner_edit() {
        let pool = fresh().await;
        save(&pool, "rec-r3", None).await;
        let meta = meta_with(vec![attendee("Zed", None, None)]);
        save(&pool, "rec-r3", Some(&meta)).await;
        assert_eq!(list_attendees(&pool, "rec-r3").await.unwrap().len(), 1);

        set_attendees(&pool, "rec-r3", &[]).await.unwrap();
        save(&pool, "rec-r3", Some(&meta)).await;
        assert!(
            list_attendees(&pool, "rec-r3").await.unwrap().is_empty(),
            "the owner emptied the list; a replay does not refill it"
        );
    }

    #[tokio::test]
    async fn unlink_clears_a_link_only_when_the_entry_says_so() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", Some("ada@example.com")).await;
        let meta = meta_with(vec![attendee("Ada", Some("ada@example.com"), None)]);
        save(&pool, "rec-u", Some(&meta)).await;
        let before = list_attendees(&pool, "rec-u").await.unwrap().remove(0);
        assert_eq!(before.match_kind, "email_exact");
        let pm = person_row(&pool, &ada.entity_uuid, "rec-u", "2026-08-20T15:00:00Z").await;
        set_attendee_person_meeting(&pool, "rec-u", &before.id, Some(&pm))
            .await
            .unwrap();

        // The owner re-sends the list without the flag: the link stays.
        let out = set_attendees(
            &pool,
            "rec-u",
            &[attendee("Ada", Some("ada@example.com"), None)],
        )
        .await
        .unwrap();
        assert!(out.attendees[0].confirmed);
        assert_eq!(out.attendees[0].match_kind, "email_exact");
        assert!(out.orphaned_person_meeting_ids.is_empty());

        let mut entry = attendee("Ada", Some("ada@example.com"), None);
        entry.unlink = true;
        let out = set_attendees(&pool, "rec-u", &[entry]).await.unwrap();
        let row = &out.attendees[0];
        assert_eq!(row.id, before.id, "the same row, unlinked");
        assert!(row.entity_uuid.is_none() && !row.confirmed);
        assert_eq!(row.match_kind, "unmatched");
        assert!(row.person_meeting_id.is_none());
        assert_eq!(out.orphaned_person_meeting_ids, vec![pm]);

        // A later PUT that adds someone and omits the flag does not link it again.
        let again = |extra: &[&str], flag: bool| {
            let mut ada_entry = attendee("Ada", Some("ada@example.com"), None);
            ada_entry.unlink = flag;
            let mut list = vec![ada_entry];
            list.extend(extra.iter().map(|n| attendee(n, None, None)));
            list
        };
        let out = set_attendees(&pool, "rec-u", &again(&["Zed"], false))
            .await
            .unwrap();
        let ada_row = by_name(&out.attendees, "Ada");
        assert_eq!(ada_row.id, before.id);
        assert!(ada_row.entity_uuid.is_none() && !ada_row.confirmed);
        let out = set_attendees(&pool, "rec-u", &again(&["Zed", "Yan"], false))
            .await
            .unwrap();
        assert!(by_name(&out.attendees, "Ada").entity_uuid.is_none());
        let out = set_attendees(&pool, "rec-u", &again(&["Zed"], true))
            .await
            .unwrap();
        assert!(by_name(&out.attendees, "Ada").entity_uuid.is_none());
        assert!(confirmed_attendees(&pool, "rec-u")
            .await
            .unwrap()
            .is_empty());

        // Re-filing the meeting files nothing under that person.
        crate::meeting_triage::refresh_meeting_people(&pool, "rec-u")
            .await
            .unwrap();
        let filed: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM person_meetings WHERE meeting_id = 'rec-u'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(filed, 0);

        // An explicit pick links the row again and clears the decision.
        let pick = attendee("Ada", Some("ada@example.com"), Some(&ada.entity_uuid));
        let out = set_attendees(&pool, "rec-u", &[pick]).await.unwrap();
        assert!(out.attendees[0].confirmed);
        assert_eq!(out.attendees[0].match_kind, "manual");
    }

    // ── One row per person per meeting ────────────────────────────────────

    #[tokio::test]
    async fn a_declined_entry_never_cuts_or_overwrites_the_person_it_names_by_email() {
        let pool = fresh().await;
        let pat = person(&pool, "person:pat", "Pat Person", Some("pat@example.com")).await;
        let meta = meta_with(vec![
            attendee("Wrong", Some("pat@example.com"), None),
            attendee("Right", None, None),
        ]);
        save(&pool, "rec-d0", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-d0").await.unwrap();
        let wrong_id = by_name(&rows, "Wrong").id.clone();
        let right_id = by_name(&rows, "Right").id.clone();
        // The owner unlinks the wrong email match, then picks Pat on the other row.
        let mut cut = attendee("Wrong", Some("pat@example.com"), None);
        cut.unlink = true;
        set_attendees(&pool, "rec-d0", &[cut, attendee("Right", None, None)])
            .await
            .unwrap();
        confirm_attendee(&pool, "rec-d0", &right_id, &pat.entity_uuid)
            .await
            .unwrap();

        for flag in [false, true] {
            for reversed in [false, true] {
                let mut wrong = attendee("Wrong", Some("pat@example.com"), None);
                wrong.unlink = flag;
                let right = attendee("Right", None, Some(&pat.entity_uuid));
                let list = if reversed {
                    vec![right, wrong]
                } else {
                    vec![wrong, right]
                };
                let out = set_attendees(&pool, "rec-d0", &list).await.unwrap();
                assert_eq!(out.attendees.len(), 2, "flag {flag} reversed {reversed}");
                let w = out.attendees.iter().find(|a| a.id == wrong_id).unwrap();
                assert!(w.entity_uuid.is_none() && !w.confirmed && w.link_declined);
                let r = out.attendees.iter().find(|a| a.id == right_id).unwrap();
                assert_eq!(r.entity_uuid.as_deref(), Some(pat.entity_uuid.as_str()));
                assert!(r.confirmed && !r.link_declined);
            }
        }
    }

    #[tokio::test]
    async fn confirming_into_a_person_already_in_the_meeting_merges_the_rows() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", None).await;
        let meta = meta_with(vec![
            attendee("Ada", None, Some(&ada.entity_uuid)),
            attendee("A. L.", None, None),
        ]);
        save(&pool, "rec-i", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-i").await.unwrap();
        let (ada_row, other) = (
            by_name(&rows, "Ada").clone(),
            by_name(&rows, "A. L.").clone(),
        );

        let change = confirm_attendee(&pool, "rec-i", &other.id, &ada.entity_uuid)
            .await
            .unwrap();
        assert_eq!(change.attendee.unwrap().id, ada_row.id);
        assert_eq!(list_attendees(&pool, "rec-i").await.unwrap().len(), 1);

        let direct = sqlx::query(
            "INSERT INTO meeting_attendees \
             (id, meeting_id, entity_uuid, display_name, source, match_kind, confirmed, \
              created_at) \
             VALUES ('x', 'rec-i', ?, 'Dup', 'manual', 'manual', 1, 'now')",
        )
        .bind(&ada.entity_uuid)
        .execute(&pool)
        .await;
        assert!(direct.is_err(), "the unique index refuses a second row");
    }

    #[tokio::test]
    async fn existing_duplicate_attendee_rows_collapse_to_the_oldest_when_the_index_is_added() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", None).await;
        save(&pool, "rec-d", None).await;
        sqlx::query("DROP INDEX idx_meeting_attendees_meeting_entity")
            .execute(&pool)
            .await
            .unwrap();
        for (id, name, pm, at) in [
            ("a1", "First", None, "2026-01-01T00:00:00.000Z"),
            ("a2", "Second", Some("pm-9"), "2026-01-02T00:00:00.000Z"),
        ] {
            sqlx::query(
                "INSERT INTO meeting_attendees \
                 (id, meeting_id, entity_uuid, display_name, source, match_kind, confirmed, \
                  person_meeting_id, created_at) \
                 VALUES (?, 'rec-d', ?, ?, 'manual', 'manual', 1, ?, ?)",
            )
            .bind(id)
            .bind(&ada.entity_uuid)
            .bind(name)
            .bind(pm)
            .bind(at)
            .execute(&pool)
            .await
            .unwrap();
        }
        apply_schema(&pool).await.unwrap();
        let rows = list_attendees(&pool, "rec-d").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "a1", "the oldest row is kept");
        assert_eq!(rows[0].person_meeting_id.as_deref(), Some("pm-9"));
    }

    // ── Directory predicate and email normalisation ───────────────────────

    #[tokio::test]
    async fn organisations_and_archived_people_never_link_and_stored_emails_are_normalised() {
        let pool = fresh().await;
        let org = person(&pool, "person:acme", "Acme Corp", Some("hello@acme.test")).await;
        sqlx::query("UPDATE people SET kind = 'organisation' WHERE entity_uuid = ?")
            .bind(&org.entity_uuid)
            .execute(&pool)
            .await
            .unwrap();
        let gone = person(&pool, "person:gone", "Gone Gary", Some("gary@example.com")).await;
        sqlx::query(
            "UPDATE people SET archived_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
             WHERE entity_uuid = ?",
        )
        .bind(&gone.entity_uuid)
        .execute(&pool)
        .await
        .unwrap();
        let padded = person(&pool, "person:pad", "Pat Padded", None).await;
        sqlx::query("UPDATE people SET email = '  PAT@Example.COM  ' WHERE entity_uuid = ?")
            .bind(&padded.entity_uuid)
            .execute(&pool)
            .await
            .unwrap();

        let meta = meta_with(vec![
            attendee("Acme", Some("hello@acme.test"), None),
            attendee("Gary", Some("gary@example.com"), None),
            attendee("Pat", Some("pat@example.com"), None),
            attendee("Pick org", None, Some(&org.entity_uuid)),
            attendee("Pick archived", None, Some(&gone.entity_uuid)),
        ]);
        save(&pool, "rec-dir", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-dir").await.unwrap();
        for name in ["Acme", "Gary", "Pick org", "Pick archived"] {
            let row = by_name(&rows, name);
            assert_eq!(row.match_kind, "unmatched", "{name}");
            assert!(row.entity_uuid.is_none() && !row.confirmed, "{name}");
        }
        let pat = by_name(&rows, "Pat");
        assert_eq!(pat.match_kind, "email_exact");
        assert_eq!(
            pat.entity_uuid.as_deref(),
            Some(padded.entity_uuid.as_str())
        );

        let target = by_name(&rows, "Acme").id.clone();
        for uuid in [&org.entity_uuid, &gone.entity_uuid] {
            let err = confirm_attendee(&pool, "rec-dir", &target, uuid)
                .await
                .unwrap_err();
            assert!(err.contains("Person not found"), "{err}");
        }
    }

    // ── Person delete ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_deleted_person_leaves_an_unlinked_attendee_not_a_confirmed_ghost() {
        let pool = fresh().await;
        let ada = person(&pool, "person:ada", "Ada Lovelace", Some("ada@example.com")).await;
        let meta = meta_with(vec![attendee("Ada", Some("ada@example.com"), None)]);
        save(&pool, "rec-del", Some(&meta)).await;
        let row = list_attendees(&pool, "rec-del").await.unwrap().remove(0);
        let pm = person_row(&pool, &ada.entity_uuid, "rec-del", "2026-08-20T15:00:00Z").await;
        set_attendee_person_meeting(&pool, "rec-del", &row.id, Some(&pm))
            .await
            .unwrap();

        crate::people_merge::delete_person(&pool, None, &ada.entity_uuid)
            .await
            .unwrap();

        let rows = list_attendees(&pool, "rec-del").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].entity_uuid.is_none());
        assert!(!rows[0].confirmed, "a link to nobody is not confirmed");
        assert!(rows[0].person_meeting_id.is_none());
        assert!(confirmed_attendees(&pool, "rec-del")
            .await
            .unwrap()
            .is_empty());
    }

    // ── Paging on (instant, id) ───────────────────────────────────────────

    #[tokio::test]
    async fn paging_does_not_skip_rows_that_share_the_boundary_instant() {
        let pool = fresh().await;
        let meta = NewMeetingMeta {
            started_at: Some("2026-08-20T15:00:00Z".into()),
            ..Default::default()
        };
        for rec in ["rec-p1", "rec-p2", "rec-p3"] {
            save(&pool, rec, Some(&meta)).await;
        }
        let mut seen: Vec<String> = Vec::new();
        let mut filter = MeetingFilter {
            limit: Some(1),
            ..Default::default()
        };
        for _ in 0..5 {
            let page = list_meetings(&pool, &filter).await.unwrap();
            let last = page.meetings.last().unwrap().clone();
            seen.push(last.id.clone());
            if !page.truncated {
                break;
            }
            filter.before = last.started_at.clone();
            filter.before_id = Some(last.id);
        }
        seen.sort();
        assert_eq!(seen, vec!["rec-p1", "rec-p2", "rec-p3"]);
    }

    // ── Backfill of historical recordings ─────────────────────────────────

    #[tokio::test]
    async fn backfill_creates_missing_meetings_once_and_notes_list_fields_are_derivable() {
        let pool = fresh().await;
        let saved = save(&pool, "rec-b1", None).await;
        sqlx::query("DELETE FROM meetings")
            .execute(&pool)
            .await
            .unwrap();

        // Derivable before the backfill, straight from the triage row.
        let fields = note_meeting_fields(&pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let f = &fields[&saved.note.id];
        assert_eq!(f.recording_id, "rec-b1");
        assert!(!f.summary_edited);

        assert_eq!(backfill_meetings_from_triage(&pool).await.unwrap(), 1);
        let m = get_meeting(&pool, "rec-b1").await.unwrap().unwrap();
        assert_eq!(m.title, "Standup");
        assert_eq!(m.title_source, "auto");
        assert_eq!(m.project_id, PERSONAL_PROJECT_ID);
        assert_eq!(m.note_id.as_deref(), Some(saved.note.id.as_str()));
        assert!(m.started_at.is_none());
        assert_eq!(
            backfill_meetings_from_triage(&pool).await.unwrap(),
            0,
            "idempotent"
        );
    }

    // ── Undoing a merge (R1-B2) ───────────────────────────────────────────

    async fn per_person_row(pool: &Pool<Sqlite>, id: &str) -> (String, String, String) {
        sqlx::query_as(
            "SELECT entity_uuid, notes, follow_up_note FROM person_meetings WHERE id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn undoing_a_merge_gives_the_duplicate_its_attendee_links_back() {
        let pool = fresh().await;
        let survivor = person(&pool, "person:sam", "Sam Survivor", None).await;
        let dup = person(&pool, "person:dana", "Dana Dup", Some("dana@example.com")).await;
        let meta = meta_with(vec![
            attendee("Dana", Some("dana@example.com"), None),
            attendee("Dana Dup", None, None),
        ]);
        save(&pool, "rec-undo", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-undo").await.unwrap();
        let linked_id = by_name(&rows, "Dana").id.clone();
        let suggested_id = by_name(&rows, "Dana Dup").id.clone();
        let pm = person_row(&pool, &dup.entity_uuid, "rec-undo", "2026-08-20T15:00:00Z").await;
        set_attendee_person_meeting(&pool, "rec-undo", &linked_id, Some(&pm))
            .await
            .unwrap();

        let report =
            crate::people_merge::merge_people(&pool, None, &survivor.entity_uuid, &dup.entity_uuid)
                .await
                .unwrap();
        let by_survivor = MeetingFilter {
            person_entity_uuid: Some(survivor.entity_uuid.clone()),
            ..Default::default()
        };
        assert_eq!(
            list_meetings(&pool, &by_survivor)
                .await
                .unwrap()
                .meetings
                .len(),
            1
        );

        crate::people_merge::undo_merge(&pool, None, &report.merge_id)
            .await
            .unwrap();

        let rows = list_attendees(&pool, "rec-undo").await.unwrap();
        let linked = rows.iter().find(|a| a.id == linked_id).unwrap();
        assert_eq!(
            linked.entity_uuid.as_deref(),
            Some(dup.entity_uuid.as_str())
        );
        assert!(linked.confirmed);
        assert_eq!(linked.person_meeting_id.as_deref(), Some(pm.as_str()));
        let suggested = rows.iter().find(|a| a.id == suggested_id).unwrap();
        assert_eq!(
            suggested.suggested_entity_uuid.as_deref(),
            Some(dup.entity_uuid.as_str())
        );
        assert_eq!(per_person_row(&pool, &pm).await.0, dup.entity_uuid);
        assert!(list_meetings(&pool, &by_survivor)
            .await
            .unwrap()
            .meetings
            .is_empty());
        let confirmed = confirmed_attendees(&pool, "rec-undo").await.unwrap();
        assert_eq!(confirmed.len(), 1);
        assert_eq!(
            confirmed[0].entity_uuid.as_deref(),
            Some(dup.entity_uuid.as_str())
        );
    }

    #[tokio::test]
    async fn undoing_a_merge_restores_a_meeting_both_people_attended() {
        let pool = fresh().await;
        let survivor = person(&pool, "person:sam", "Sam Survivor", None).await;
        let dup = person(&pool, "person:dana", "Dana Dup", None).await;
        let meta = meta_with(vec![
            attendee("Sam", None, Some(&survivor.entity_uuid)),
            attendee("Dana", None, Some(&dup.entity_uuid)),
        ]);
        save(&pool, "rec-both", Some(&meta)).await;
        let rows = list_attendees(&pool, "rec-both").await.unwrap();
        let sam_attendee = by_name(&rows, "Sam").id.clone();
        let dana_attendee = by_name(&rows, "Dana").id.clone();
        let sam_pm = person_meetings::upsert_for_meeting(
            &pool,
            &NewMeetingLink {
                entity_uuid: survivor.entity_uuid.clone(),
                meeting_id: "rec-both".to_string(),
                title: "Standup".to_string(),
                starts_at: "2026-08-20T15:00:00Z".to_string(),
                notes: "sam notes".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let dana_pm = person_meetings::upsert_for_meeting(
            &pool,
            &NewMeetingLink {
                entity_uuid: dup.entity_uuid.clone(),
                meeting_id: "rec-both".to_string(),
                title: "Standup".to_string(),
                starts_at: "2026-08-20T15:00:00Z".to_string(),
                notes: "dana notes".to_string(),
                follow_up_note: Some("Send Dana the quote".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        set_attendee_person_meeting(&pool, "rec-both", &sam_attendee, Some(&sam_pm))
            .await
            .unwrap();
        set_attendee_person_meeting(&pool, "rec-both", &dana_attendee, Some(&dana_pm))
            .await
            .unwrap();

        let report =
            crate::people_merge::merge_people(&pool, None, &survivor.entity_uuid, &dup.entity_uuid)
                .await
                .unwrap();
        assert_eq!(
            report.meetings_moved, 0,
            "the dropped row is not counted as moved"
        );
        let rows = list_attendees(&pool, "rec-both").await.unwrap();
        assert_eq!(rows.len(), 1, "one row per person per meeting");
        assert_eq!(
            rows[0].entity_uuid.as_deref(),
            Some(survivor.entity_uuid.as_str())
        );
        let merged = per_person_row(&pool, &sam_pm).await;
        assert_eq!(merged.1, "sam notes");
        assert_eq!(
            merged.2, "Send Dana the quote",
            "the follow-up was carried over"
        );

        crate::people_merge::undo_merge(&pool, None, &report.merge_id)
            .await
            .unwrap();

        let rows = list_attendees(&pool, "rec-both").await.unwrap();
        assert_eq!(rows.len(), 2);
        let sam = rows.iter().find(|a| a.id == sam_attendee).unwrap();
        assert_eq!(
            sam.entity_uuid.as_deref(),
            Some(survivor.entity_uuid.as_str())
        );
        assert_eq!(sam.person_meeting_id.as_deref(), Some(sam_pm.as_str()));
        let dana = rows.iter().find(|a| a.id == dana_attendee).unwrap();
        assert_eq!(dana.entity_uuid.as_deref(), Some(dup.entity_uuid.as_str()));
        assert!(dana.confirmed);
        assert_eq!(dana.person_meeting_id.as_deref(), Some(dana_pm.as_str()));

        let sam_row = per_person_row(&pool, &sam_pm).await;
        assert_eq!(sam_row.0, survivor.entity_uuid);
        assert_eq!(sam_row.2, "", "the carried-over follow-up came off again");
        let dana_row = per_person_row(&pool, &dana_pm).await;
        assert_eq!(dana_row.0, dup.entity_uuid);
        assert_eq!(dana_row.1, "dana notes");
        assert_eq!(dana_row.2, "Send Dana the quote");
    }
}
