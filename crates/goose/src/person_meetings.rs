//! Person-keyed meetings — the CRM log of time spent with someone.
//!
//! Name-search over notes is not a meeting record: a transcript that happens
//! to mention a display name is incidental. These rows are the first-class
//! log the person profile, the project People panel, and the Home calendar
//! card all read. Creating one best-effort writes Calendar.app; importing
//! matches Calendar.app titles back onto directory people.

use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};
use serde::Serialize;
use sqlx::{Pool, Row, Sqlite};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const MEETING_COLS: &str = "id, entity_uuid, title, starts_at, ends_at, notes, calendar_synced, \
     project_id, follow_up_at, follow_up_note, follow_up_done, calendar_uid, \
     created_at, updated_at";

/// Days without contact after which a person is "quiet" on the People tab
/// and in observe_app. Never-contacted counts as quiet.
pub const QUIET_AFTER_DAYS: i64 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersonMeeting {
    pub id: String,
    pub entity_uuid: String,
    pub title: String,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub notes: String,
    pub calendar_synced: bool,
    pub project_id: Option<String>,
    pub follow_up_at: Option<String>,
    pub follow_up_note: String,
    pub follow_up_done: bool,
    pub calendar_uid: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Small agent-facing view of a recent meeting. Notes are intentionally
/// excluded; titles and follow-up notes are bounded at query time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersonMeetingSummary {
    pub id: String,
    pub title: String,
    pub title_truncated: bool,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub calendar_synced: bool,
    pub project_id: Option<String>,
    pub follow_up_at: Option<String>,
    pub follow_up_note: String,
    pub follow_up_note_truncated: bool,
    pub follow_up_done: bool,
}

/// A meeting plus the person's display name — Home calendar and project lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersonMeetingWithName {
    pub id: String,
    pub entity_uuid: String,
    pub display_name: String,
    pub title: String,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub notes: String,
    pub calendar_synced: bool,
    pub project_id: Option<String>,
    pub follow_up_at: Option<String>,
    pub follow_up_note: String,
    pub follow_up_done: bool,
}

#[derive(Debug, Clone)]
pub struct NewMeeting {
    pub entity_uuid: String,
    pub title: String,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub notes: String,
    pub project_id: Option<String>,
    pub follow_up_at: Option<String>,
    pub follow_up_note: Option<String>,
    pub calendar_uid: Option<String>,
    /// Write-through to Calendar.app. Imported events set this false.
    pub sync_calendar: bool,
}

impl Default for NewMeeting {
    fn default() -> Self {
        Self {
            entity_uuid: String::new(),
            title: String::new(),
            starts_at: String::new(),
            ends_at: None,
            notes: String::new(),
            project_id: None,
            follow_up_at: None,
            follow_up_note: None,
            calendar_uid: None,
            sync_calendar: false,
        }
    }
}

/// An event read from Calendar.app (or a test double).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    pub uid: String,
    pub title: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
}

/// Parse an RFC-3339 instant. Reject anything else so a local `datetime-local`
/// value cannot silently become UTC midnight.
pub fn parse_rfc3339(value: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(value.trim())
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| format!("starts_at/ends_at must be RFC-3339 (got {value:?})"))
}

/// RFC-3339, or a calendar date `YYYY-MM-DD` which means 09:00 that local day.
pub fn parse_rfc3339_or_date(value: &str) -> Result<DateTime<Utc>, String> {
    let trimmed = value.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    let date = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        .map_err(|_| format!("follow_up_at must be RFC-3339 or YYYY-MM-DD (got {value:?})"))?;
    let local = date
        .and_hms_opt(9, 0, 0)
        .ok_or_else(|| "follow_up_at date has no 09:00".to_string())?;
    Ok(Local
        .from_local_datetime(&local)
        .single()
        .unwrap_or_else(|| Local.from_utc_datetime(&local))
        .with_timezone(&Utc))
}

fn row_to_meeting(r: &sqlx::sqlite::SqliteRow) -> PersonMeeting {
    PersonMeeting {
        id: r.get("id"),
        entity_uuid: r.get("entity_uuid"),
        title: r.get("title"),
        starts_at: r.get("starts_at"),
        ends_at: r.get("ends_at"),
        notes: r.get("notes"),
        calendar_synced: r.get::<i64, _>("calendar_synced") != 0,
        project_id: r.get("project_id"),
        follow_up_at: r.get("follow_up_at"),
        follow_up_note: r.get("follow_up_note"),
        follow_up_done: r.get::<i64, _>("follow_up_done") != 0,
        calendar_uid: r.get("calendar_uid"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }
}

fn row_to_named(r: &sqlx::sqlite::SqliteRow) -> PersonMeetingWithName {
    PersonMeetingWithName {
        id: r.get("id"),
        entity_uuid: r.get("entity_uuid"),
        display_name: r.get("display_name"),
        title: r.get("title"),
        starts_at: r.get("starts_at"),
        ends_at: r.get("ends_at"),
        notes: r.get("notes"),
        calendar_synced: r.get::<i64, _>("calendar_synced") != 0,
        project_id: r.get("project_id"),
        follow_up_at: r.get("follow_up_at"),
        follow_up_note: r.get("follow_up_note"),
        follow_up_done: r.get::<i64, _>("follow_up_done") != 0,
    }
}

pub async fn list_for_person(
    pool: &Pool<Sqlite>,
    entity_uuid: &str,
) -> Result<Vec<PersonMeeting>, String> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {MEETING_COLS} FROM person_meetings WHERE entity_uuid = ? \
         ORDER BY starts_at DESC"
    )))
    .bind(entity_uuid)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(row_to_meeting).collect())
}

/// A bounded meeting history for one person. `total` covers all rows while
/// `meetings` contains only the newest `limit` rows, so callers can report
/// truncation without loading unbounded notes into an agent context.
pub async fn list_recent_summaries_for_person(
    pool: &Pool<Sqlite>,
    entity_uuid: &str,
    limit: usize,
) -> Result<(Vec<PersonMeetingSummary>, usize), String> {
    let limit = limit.clamp(1, 50) as i64;
    let rows = sqlx::query(
        "SELECT id, substr(title, 1, 300) AS title, length(title) > 300 AS title_truncated, \
         starts_at, ends_at, calendar_synced, project_id, follow_up_at, \
         substr(follow_up_note, 1, 300) AS follow_up_note, \
         length(follow_up_note) > 300 AS follow_up_note_truncated, follow_up_done, \
         COUNT(*) OVER() AS total_count \
         FROM person_meetings WHERE entity_uuid = ? \
         ORDER BY starts_at DESC, created_at DESC, id DESC LIMIT ?"
    )
    .bind(entity_uuid)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let total = rows
        .first()
        .map(|row| row.get::<i64, _>("total_count").max(0) as usize)
        .unwrap_or(0);
    let summaries = rows
        .iter()
        .map(|row| PersonMeetingSummary {
            id: row.get("id"),
            title: row.get("title"),
            title_truncated: row.get::<i64, _>("title_truncated") != 0,
            starts_at: row.get("starts_at"),
            ends_at: row.get("ends_at"),
            calendar_synced: row.get::<i64, _>("calendar_synced") != 0,
            project_id: row.get("project_id"),
            follow_up_at: row.get("follow_up_at"),
            follow_up_note: row.get("follow_up_note"),
            follow_up_note_truncated: row.get::<i64, _>("follow_up_note_truncated") != 0,
            follow_up_done: row.get::<i64, _>("follow_up_done") != 0,
        })
        .collect();
    Ok((summaries, total))
}

pub async fn list_for_project(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> Result<Vec<PersonMeetingWithName>, String> {
    let rows = sqlx::query(
        "SELECT m.id, m.entity_uuid, p.display_name, m.title, m.starts_at, m.ends_at, \
         m.notes, m.calendar_synced, m.project_id, m.follow_up_at, m.follow_up_note, \
         m.follow_up_done \
         FROM person_meetings m \
         JOIN people p ON p.entity_uuid = m.entity_uuid \
         WHERE m.project_id = ? \
         ORDER BY m.starts_at DESC \
         LIMIT 40",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(row_to_named).collect())
}

/// Meetings whose start falls in `[start, end)` (RFC-3339, UTC). Used by the
/// Home Calendar card to show today's people meetings alongside Calendar.app.
pub async fn list_in_range(
    pool: &Pool<Sqlite>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<PersonMeetingWithName>, String> {
    let rows = sqlx::query(
        "SELECT m.id, m.entity_uuid, p.display_name, m.title, m.starts_at, m.ends_at, \
         m.notes, m.calendar_synced, m.project_id, m.follow_up_at, m.follow_up_note, \
         m.follow_up_done \
         FROM person_meetings m \
         JOIN people p ON p.entity_uuid = m.entity_uuid \
         WHERE m.starts_at >= ? AND m.starts_at < ? \
         ORDER BY m.starts_at ASC",
    )
    .bind(start.to_rfc3339())
    .bind(end.to_rfc3339())
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(row_to_named).collect())
}

/// Open follow-ups whose due instant falls in `[start, end)`.
pub async fn list_follow_ups_in_range(
    pool: &Pool<Sqlite>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<PersonMeetingWithName>, String> {
    let rows = sqlx::query(
        "SELECT m.id, m.entity_uuid, p.display_name, m.title, m.starts_at, m.ends_at, \
         m.notes, m.calendar_synced, m.project_id, m.follow_up_at, m.follow_up_note, \
         m.follow_up_done \
         FROM person_meetings m \
         JOIN people p ON p.entity_uuid = m.entity_uuid \
         WHERE m.follow_up_done = 0 \
           AND m.follow_up_at IS NOT NULL AND m.follow_up_at != '' \
           AND m.follow_up_at >= ? AND m.follow_up_at < ? \
         ORDER BY m.follow_up_at ASC",
    )
    .bind(start.to_rfc3339())
    .bind(end.to_rfc3339())
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(row_to_named).collect())
}

/// A follow-up the owner owes someone, with the meeting it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUpRow {
    pub person_meeting_id: String,
    pub entity_uuid: String,
    pub display_name: String,
    /// Title of the meeting the follow-up belongs to.
    pub title: String,
    pub starts_at: String,
    pub follow_up_at: Option<String>,
    pub follow_up_note: String,
    pub follow_up_done: bool,
    /// The recorded meeting (`meetings.id`), when the row came from a recording.
    pub meeting_id: Option<String>,
    pub note_id: Option<String>,
    pub project_id: Option<String>,
}

/// Follow-ups across all people. `from`/`to` bound `follow_up_at` (`[from, to)`);
/// a bound drops follow-ups without a date. `open_only` leaves out finished ones.
/// Dated ones first (soonest first), then undated, newest meeting first. Returns at
/// most `limit` rows (1 to 1000); ask for one more than you will show to learn
/// whether there are more.
pub async fn list_follow_ups(
    pool: &Pool<Sqlite>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    open_only: bool,
    limit: usize,
) -> Result<Vec<FollowUpRow>, String> {
    let mut sql = String::from(
        "SELECT m.id AS id, m.entity_uuid AS entity_uuid, p.display_name AS display_name, \
                m.title AS title, m.starts_at AS starts_at, m.follow_up_at AS follow_up_at, \
                m.follow_up_note AS follow_up_note, m.follow_up_done AS follow_up_done, \
                m.meeting_id AS meeting_id, m.note_id AS note_id, m.project_id AS project_id \
         FROM person_meetings m JOIN people p ON p.entity_uuid = m.entity_uuid \
         WHERE (TRIM(m.follow_up_note) != '' OR COALESCE(m.follow_up_at, '') != '')",
    );
    if open_only {
        sql.push_str(" AND m.follow_up_done = 0");
    }
    if from.is_some() {
        sql.push_str(" AND m.follow_up_at >= ?");
    }
    if to.is_some() {
        sql.push_str(" AND m.follow_up_at < ?");
    }
    sql.push_str(
        " ORDER BY (COALESCE(m.follow_up_at, '') = ''), m.follow_up_at ASC, \
          m.starts_at DESC, m.id ASC LIMIT ?",
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    if let Some(from) = from {
        query = query.bind(from.to_rfc3339());
    }
    if let Some(to) = to {
        query = query.bind(to.to_rfc3339());
    }
    let rows = query
        .bind(limit.clamp(1, 1000) as i64)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| FollowUpRow {
            person_meeting_id: r.get("id"),
            entity_uuid: r.get("entity_uuid"),
            display_name: r.get("display_name"),
            title: r.get("title"),
            starts_at: r.get("starts_at"),
            follow_up_at: r.get("follow_up_at"),
            follow_up_note: r.get("follow_up_note"),
            follow_up_done: r.get::<i64, _>("follow_up_done") != 0,
            meeting_id: r.get("meeting_id"),
            note_id: r.get("note_id"),
            project_id: r.get("project_id"),
        })
        .collect())
}

/// `person_meetings.id -> (meeting id, note id)` for a person's rows that came
/// from a recording, so the person page can link a row to its meeting.
pub async fn meeting_ids_for_person(
    pool: &Pool<Sqlite>,
    entity_uuid: &str,
) -> Result<HashMap<String, (Option<String>, Option<String>)>, String> {
    let rows = sqlx::query(
        "SELECT id, meeting_id, note_id FROM person_meetings \
         WHERE entity_uuid = ? AND meeting_id IS NOT NULL",
    )
    .bind(entity_uuid)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                r.get::<String, _>("id"),
                (
                    r.get::<Option<String>, _>("meeting_id"),
                    r.get::<Option<String>, _>("note_id"),
                ),
            )
        })
        .collect())
}

/// Next open follow-up per person (soonest). Used by the directory chips.
pub async fn next_follow_up_by_person(
    pool: &Pool<Sqlite>,
) -> Result<HashMap<String, String>, String> {
    let rows = sqlx::query(
        "SELECT entity_uuid, MIN(follow_up_at) AS next_at \
         FROM person_meetings \
         WHERE follow_up_done = 0 AND follow_up_at IS NOT NULL AND follow_up_at != '' \
         GROUP BY entity_uuid",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let uuid: String = r.get("entity_uuid");
            let at: Option<String> = r.get("next_at");
            at.map(|at| (uuid, at))
        })
        .collect())
}

/// Latest meeting start per person, for last-contact overlay after Decision A
/// clears the people-table column.
pub async fn latest_starts_by_person(
    pool: &Pool<Sqlite>,
) -> Result<HashMap<String, String>, String> {
    let rows = sqlx::query(
        "SELECT entity_uuid, MAX(starts_at) AS latest \
         FROM person_meetings GROUP BY entity_uuid",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let uuid: String = r.get("entity_uuid");
            let latest: Option<String> = r.get("latest");
            latest.map(|t| (uuid, t))
        })
        .collect())
}

/// If a meeting is more recent than the (graph-overlaid) last_contact, use it.
/// Manual last_contact still wins when it is newer than any meeting.
pub fn merge_last_contact(people: &mut [crate::people::Person], latest: &HashMap<String, String>) {
    for person in people {
        let Some(meeting_at) = latest.get(&person.entity_uuid) else {
            continue;
        };
        let meeting_dt = parse_rfc3339(meeting_at).ok();
        let current_dt = person
            .last_contact_at
            .as_deref()
            .and_then(|s| parse_rfc3339_or_date(s).ok());
        let take_meeting = match (current_dt, meeting_dt) {
            (None, Some(_)) => true,
            (Some(cur), Some(meet)) => meet >= cur,
            _ => false,
        };
        if take_meeting {
            person.last_contact_at = Some(meeting_at.clone());
        }
    }
}

/// Local-calendar today, as a UTC `[start, end)` window.
pub fn local_today_utc_range() -> (DateTime<Utc>, DateTime<Utc>) {
    let now = Local::now();
    let midnight = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight exists");
    let start_local = Local.from_local_datetime(&midnight).single().unwrap_or(now);
    let start = start_local.with_timezone(&Utc);
    (start, start + Duration::days(1))
}

pub fn local_import_window() -> (DateTime<Utc>, DateTime<Utc>) {
    let (today, tomorrow) = local_today_utc_range();
    (today - Duration::days(14), tomorrow + Duration::days(7))
}

pub async fn create_meeting(pool: &Pool<Sqlite>, new: NewMeeting) -> Result<PersonMeeting, String> {
    let title = new.title.trim();
    if title.is_empty() {
        return Err("title must not be empty".into());
    }
    let start = parse_rfc3339(&new.starts_at)?;
    let end = match new
        .ends_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => parse_rfc3339(raw)?,
        None => start + Duration::hours(1),
    };
    if end <= start {
        return Err("ends_at must be after starts_at".into());
    }

    let exists: Option<String> =
        sqlx::query_scalar("SELECT entity_uuid FROM people WHERE entity_uuid = ?")
            .bind(&new.entity_uuid)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
    if exists.is_none() {
        return Err("Person not found".into());
    }

    let project_id = match new
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(pid) => {
            let found: Option<String> = sqlx::query_scalar("SELECT id FROM projects WHERE id = ?")
                .bind(pid)
                .fetch_optional(pool)
                .await
                .map_err(|e| e.to_string())?;
            if found.is_none() {
                return Err("Project not found".into());
            }
            Some(pid.to_string())
        }
        None => None,
    };

    let follow_up_at = match new
        .follow_up_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(parse_rfc3339_or_date(raw)?.to_rfc3339()),
        None => None,
    };
    let follow_up_note = new
        .follow_up_note
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let calendar_uid = new
        .calendar_uid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let id = Uuid::now_v7().to_string();
    let notes = new.notes.trim().to_string();
    sqlx::query(
        "INSERT INTO person_meetings \
         (id, entity_uuid, title, starts_at, ends_at, notes, calendar_synced, \
          project_id, follow_up_at, follow_up_note, follow_up_done, calendar_uid) \
         VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?, ?, 0, ?)",
    )
    .bind(&id)
    .bind(&new.entity_uuid)
    .bind(title)
    .bind(start.to_rfc3339())
    .bind(end.to_rfc3339())
    .bind(&notes)
    .bind(&project_id)
    .bind(&follow_up_at)
    .bind(&follow_up_note)
    .bind(&calendar_uid)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;

    let mut synced = calendar_uid.is_some();
    if new.sync_calendar && calendar_uid.is_none() {
        synced = sync_to_calendar(title, start, end, &notes).await;
    }
    if synced {
        let _ = sqlx::query("UPDATE person_meetings SET calendar_synced = 1 WHERE id = ?")
            .bind(&id)
            .execute(pool)
            .await;
    }

    bump_last_contact(pool, &new.entity_uuid, &start).await?;

    let content = if notes.is_empty() {
        format!("Meeting '{}' on {}.", title, start.to_rfc3339())
    } else {
        format!("Meeting '{}' on {}: {}", title, start.to_rfc3339(), notes)
    };
    match &project_id {
        Some(pid) => {
            crate::brain_feed::feed_for_project(
                pool,
                crate::brain_feed::FeedSource::Meeting,
                crate::brain_feed::feed_key("meeting", &id, "summary"),
                pid,
                content,
            )
            .await;
        }
        None => {
            crate::brain_feed::feed(
                pool,
                crate::brain_feed::FeedSource::Meeting,
                crate::brain_feed::feed_key("meeting", &id, "summary"),
                None,
                content,
            )
            .await;
        }
    }

    fetch_meeting(pool, &id).await
}

async fn fetch_meeting(pool: &Pool<Sqlite>, id: &str) -> Result<PersonMeeting, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {MEETING_COLS} FROM person_meetings WHERE id = ?"
    )))
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row_to_meeting(&row))
}

pub async fn set_follow_up_done(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    entity_uuid: &str,
    done: bool,
) -> Result<PersonMeeting, String> {
    // Any owner change to the follow-up makes it the owner's: the next write-up
    // keeps it (`follow_up_source` NULL), whatever it said before.
    let result = sqlx::query(
        "UPDATE person_meetings SET follow_up_done = ?, follow_up_source = NULL \
         WHERE id = ? AND entity_uuid = ?",
    )
    .bind(if done { 1 } else { 0 })
    .bind(meeting_id)
    .bind(entity_uuid)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    if result.rows_affected() == 0 {
        return Err("Meeting not found".into());
    }
    fetch_meeting(pool, meeting_id).await
}

/// Input for [`upsert_for_meeting`]: the per-person row written for one
/// attendee of one recorded meeting.
#[derive(Debug, Clone, Default)]
pub struct NewMeetingLink {
    pub entity_uuid: String,
    /// `meetings.id` (the recording id). With `entity_uuid` this is the
    /// idempotency key.
    pub meeting_id: String,
    pub note_id: Option<String>,
    pub title: String,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub notes: String,
    pub project_id: Option<String>,
    pub follow_up_at: Option<String>,
    pub follow_up_note: Option<String>,
}

/// Create or update the per-person row for a recorded meeting. Idempotent on
/// `(entity_uuid, meeting_id)`; returns the row id. Validation matches
/// [`create_meeting`]. No Calendar.app write-through and no Brain feed (the
/// caller records the meeting once, not once per attendee), and `calendar_uid`
/// is left empty because it is unique across the table.
///
/// Follow-ups are conservative. `follow_up_source = 'generated'` marks a
/// follow-up this function wrote from a write-up; only such a follow-up, and
/// only while it is not done, is replaced (or cleared, when the new write-up has
/// none) by the next call, so a regenerate can correct a wrong one. A follow-up
/// without the marker (written by the owner, or changed by the owner since:
/// `set_follow_up_done` and any edit path clear it) and a finished one are never
/// touched. A row with no follow-up gets the new one. Title, times, notes,
/// project and note id are refreshed.
pub async fn upsert_for_meeting(
    pool: &Pool<Sqlite>,
    new: &NewMeetingLink,
) -> Result<String, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    match upsert_for_meeting_conn(&mut tx, new).await {
        Ok(id) => {
            tx.commit().await.map_err(|e| e.to_string())?;
            Ok(id)
        }
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

/// [`upsert_for_meeting`] inside the caller's transaction.
pub async fn upsert_for_meeting_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    new: &NewMeetingLink,
) -> Result<String, String> {
    upsert_for_meeting_conn(&mut **tx, new).await
}

async fn upsert_for_meeting_conn(
    conn: &mut sqlx::SqliteConnection,
    new: &NewMeetingLink,
) -> Result<String, String> {
    let title = new.title.trim();
    if title.is_empty() {
        return Err("title must not be empty".into());
    }
    let meeting_id = new.meeting_id.trim();
    if meeting_id.is_empty() {
        return Err("meeting_id must not be empty".into());
    }
    let start = parse_rfc3339(&new.starts_at)?;
    let end = match new
        .ends_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => parse_rfc3339(raw)?,
        None => start + Duration::hours(1),
    };
    if end <= start {
        return Err("ends_at must be after starts_at".into());
    }

    let exists: Option<String> =
        sqlx::query_scalar("SELECT entity_uuid FROM people WHERE entity_uuid = ?")
            .bind(&new.entity_uuid)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
    if exists.is_none() {
        return Err("Person not found".into());
    }

    let project_id = match new
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(pid) => {
            let found: Option<String> = sqlx::query_scalar("SELECT id FROM projects WHERE id = ?")
                .bind(pid)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|e| e.to_string())?;
            if found.is_none() {
                return Err("Project not found".into());
            }
            Some(pid.to_string())
        }
        None => None,
    };

    let follow_up_at = match new
        .follow_up_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(parse_rfc3339_or_date(raw)?.to_rfc3339()),
        None => None,
    };
    let follow_up_note = new
        .follow_up_note
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let note_id = new
        .note_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let notes = new.notes.trim().to_string();
    // A follow-up written here comes from a write-up.
    let follow_up_source = if follow_up_at.is_some() || !follow_up_note.is_empty() {
        Some("generated")
    } else {
        None
    };

    let existing = sqlx::query(
        "SELECT id, follow_up_at, follow_up_note, follow_up_done, follow_up_source \
         FROM person_meetings WHERE entity_uuid = ? AND meeting_id = ?",
    )
    .bind(&new.entity_uuid)
    .bind(meeting_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;

    let id = match existing {
        Some(row) => {
            let id: String = row.get("id");
            let done = row.get::<i64, _>("follow_up_done") != 0;
            let current_at: Option<String> = row.get("follow_up_at");
            let current_note: String = row.get("follow_up_note");
            let has_follow_up = current_at.as_deref().is_some_and(|s| !s.trim().is_empty())
                || !current_note.trim().is_empty();
            let generated = row
                .get::<Option<String>, _>("follow_up_source")
                .as_deref()
                == Some("generated");
            sqlx::query(
                "UPDATE person_meetings SET title = ?, starts_at = ?, ends_at = ?, notes = ?, \
                 project_id = ?, note_id = COALESCE(?, note_id) WHERE id = ?",
            )
            .bind(title)
            .bind(start.to_rfc3339())
            .bind(end.to_rfc3339())
            .bind(&notes)
            .bind(&project_id)
            .bind(&note_id)
            .bind(&id)
            .execute(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
            if !done && (generated || !has_follow_up) {
                sqlx::query(
                    "UPDATE person_meetings SET follow_up_at = ?, follow_up_note = ?, \
                     follow_up_source = ? WHERE id = ?",
                )
                .bind(&follow_up_at)
                .bind(&follow_up_note)
                .bind(follow_up_source)
                .bind(&id)
                .execute(&mut *conn)
                .await
                .map_err(|e| e.to_string())?;
            }
            id
        }
        None => {
            let id = Uuid::now_v7().to_string();
            sqlx::query(
                "INSERT INTO person_meetings \
                 (id, entity_uuid, title, starts_at, ends_at, notes, calendar_synced, \
                  project_id, follow_up_at, follow_up_note, follow_up_done, meeting_id, note_id, \
                  follow_up_source) \
                 VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?, ?, 0, ?, ?, ?)",
            )
            .bind(&id)
            .bind(&new.entity_uuid)
            .bind(title)
            .bind(start.to_rfc3339())
            .bind(end.to_rfc3339())
            .bind(&notes)
            .bind(&project_id)
            .bind(&follow_up_at)
            .bind(&follow_up_note)
            .bind(meeting_id)
            .bind(&note_id)
            .bind(follow_up_source)
            .execute(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
            id
        }
    };

    // Same last-contact bump as `create_meeting`: only ever moves it forward.
    let at = start.to_rfc3339();
    sqlx::query(
        "UPDATE people SET last_contact_at = ? \
         WHERE entity_uuid = ? \
           AND (last_contact_at IS NULL OR last_contact_at < ?)",
    )
    .bind(&at)
    .bind(&new.entity_uuid)
    .bind(&at)
    .execute(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;

    Ok(id)
}

/// The id of the per-person row for one person and one recorded meeting, if it
/// exists. Inside the caller's transaction.
pub async fn id_for_meeting_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    entity_uuid: &str,
    meeting_id: &str,
) -> Result<Option<String>, String> {
    let id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM person_meetings WHERE entity_uuid = ? AND meeting_id = ?",
    )
    .bind(entity_uuid)
    .bind(meeting_id.trim())
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(id)
}

/// `(row id, entity_uuid)` of every per-person row written for one recorded
/// meeting. Inside the caller's transaction.
pub async fn rows_for_meeting_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    meeting_id: &str,
) -> Result<Vec<(String, String)>, String> {
    let rows = sqlx::query("SELECT id, entity_uuid FROM person_meetings WHERE meeting_id = ?")
        .bind(meeting_id.trim())
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| (r.get("id"), r.get("entity_uuid")))
        .collect())
}

/// What [`release_from_meeting_tx`] did with a per-person row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleasedRow {
    /// The row came from this meeting and carried nothing of the owner's: removed.
    Deleted,
    /// The row carried a follow-up the owner finished or wrote: kept for that
    /// follow-up, but cut loose from the meeting and emptied of its notes.
    Detached,
    /// Not a row of this meeting (or already gone): untouched.
    NotFromMeeting,
}

/// Take a per-person row away from a recorded meeting, because its person is no
/// longer a confirmed attendee (the owner removed or re-pointed the link).
///
/// Only a row whose `meeting_id` is this meeting is ever touched, so a meeting
/// logged by hand or imported from the calendar is safe. The row is deleted
/// when its follow-up is empty, or is one a write-up generated (marked
/// `follow_up_source = 'generated'`, or, for a row written before the marker,
/// still exactly one of `generated_follow_ups`) and is not marked done.
/// Otherwise the follow-up is
/// the owner's work: the row stays, but `meeting_id` and `note_id` are cleared
/// and the meeting's notes are removed from it, so nothing the meeting said is
/// left filed under a person who was not in it.
pub async fn release_from_meeting_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    meeting_id: &str,
    person_meeting_id: &str,
    generated_follow_ups: &[String],
) -> Result<ReleasedRow, String> {
    let meeting_id = meeting_id.trim();
    if meeting_id.is_empty() {
        return Ok(ReleasedRow::NotFromMeeting);
    }
    let row = sqlx::query(
        "SELECT follow_up_at, follow_up_note, follow_up_done, follow_up_source \
         FROM person_meetings WHERE id = ? AND meeting_id = ?",
    )
    .bind(person_meeting_id)
    .bind(meeting_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    let Some(row) = row else {
        return Ok(ReleasedRow::NotFromMeeting);
    };
    let done = row.get::<i64, _>("follow_up_done") != 0;
    let at: Option<String> = row.get("follow_up_at");
    let note: String = row.get("follow_up_note");
    let note = note.trim();
    let has_date = at.as_deref().is_some_and(|s| !s.trim().is_empty());
    let empty = note.is_empty() && !has_date;
    let marked = row
        .get::<Option<String>, _>("follow_up_source")
        .as_deref()
        == Some("generated");
    let generated =
        marked || (!note.is_empty() && generated_follow_ups.iter().any(|g| g.trim() == note));
    if !done && (empty || generated) {
        sqlx::query("DELETE FROM person_meetings WHERE id = ? AND meeting_id = ?")
            .bind(person_meeting_id)
            .bind(meeting_id)
            .execute(&mut **tx)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(ReleasedRow::Deleted);
    }
    sqlx::query(
        "UPDATE person_meetings SET meeting_id = NULL, note_id = NULL, notes = '' \
         WHERE id = ? AND meeting_id = ?",
    )
    .bind(person_meeting_id)
    .bind(meeting_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(ReleasedRow::Detached)
}

async fn bump_last_contact(
    pool: &Pool<Sqlite>,
    entity_uuid: &str,
    at: &DateTime<Utc>,
) -> Result<(), String> {
    let at_s = at.to_rfc3339();
    sqlx::query(
        "UPDATE people SET last_contact_at = ? \
         WHERE entity_uuid = ? \
           AND (last_contact_at IS NULL OR last_contact_at < ?)",
    )
    .bind(&at_s)
    .bind(entity_uuid)
    .bind(&at_s)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Write the meeting into Calendar.app. Best-effort: a permission prompt, a
/// missing calendar, or a non-macOS host must not fail the CRM write.
async fn sync_to_calendar(
    title: &str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    notes: &str,
) -> bool {
    // Unit tests must not hit Calendar.app: CI has none, and a local run
    // would otherwise leave fixture events on the developer's calendar.
    if cfg!(test) || !cfg!(target_os = "macos") {
        return false;
    }
    const JXA: &str = r#"
function run(argv) {
  var title = argv[0];
  var startIso = argv[1];
  var endIso = argv[2];
  var notes = argv[3] || "";
  var Calendar = Application("Calendar");
  var cals = Calendar.calendars();
  if (!cals || cals.length === 0) {
    throw new Error("no calendars");
  }
  var cal = cals[0];
  cal.events.push(Calendar.Event({
    summary: title,
    startDate: new Date(startIso),
    endDate: new Date(endIso),
    description: notes
  }));
  return "ok";
}
"#;
    let fut = tokio::process::Command::new("osascript")
        .arg("-l")
        .arg("JavaScript")
        .arg("-e")
        .arg(JXA)
        .arg("--")
        .arg(title)
        .arg(start.to_rfc3339())
        .arg(end.to_rfc3339())
        .arg(notes)
        .output();
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(8), fut).await,
        Ok(Ok(out)) if out.status.success()
    )
}

/// Normalize for name matching: letters/digits stay, everything else is space.
fn normalize_words(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// True when `title` contains the full display name as consecutive tokens.
/// Single-token names shorter than 4 characters never match (too many hits).
pub fn title_mentions_name(title: &str, display_name: &str) -> bool {
    let name = normalize_words(display_name);
    if name.is_empty() {
        return false;
    }
    let name_tokens: Vec<&str> = name.split_whitespace().collect();
    if name_tokens.len() == 1 && name_tokens[0].chars().count() < 4 {
        return false;
    }
    let title_n = normalize_words(title);
    let title_tokens: Vec<&str> = title_n.split_whitespace().collect();
    if title_tokens.len() < name_tokens.len() {
        return false;
    }
    title_tokens
        .windows(name_tokens.len())
        .any(|w| w == name_tokens.as_slice())
}

/// Unique directory person whose full name appears in the event title.
/// Ambiguous (two people match) or none → None. Never guess.
pub fn match_title_to_person<'a>(title: &str, people: &'a [(String, String)]) -> Option<&'a str> {
    let mut hits: Vec<&str> = Vec::new();
    for (uuid, name) in people {
        if title_mentions_name(title, name) {
            hits.push(uuid.as_str());
        }
    }
    if hits.len() == 1 {
        Some(hits[0])
    } else {
        None
    }
}

pub fn parse_calendar_tsv(out: &str) -> Vec<CalendarEvent> {
    out.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            let uid = parts.next()?.trim();
            let title = parts.next()?.trim();
            let start = parse_rfc3339(parts.next()?.trim()).ok()?;
            let end = parse_rfc3339(parts.next()?.trim()).ok()?;
            if uid.is_empty() || title.is_empty() {
                return None;
            }
            Some(CalendarEvent {
                uid: uid.to_string(),
                title: title.to_string(),
                starts_at: start,
                ends_at: if end > start {
                    end
                } else {
                    start + Duration::hours(1)
                },
            })
        })
        .collect()
}

/// Apply already-parsed Calendar.app events onto matching people. Idempotent
/// on `calendar_uid` and on (person, title, start-minute).
pub async fn import_parsed_events(
    pool: &Pool<Sqlite>,
    events: &[CalendarEvent],
    people: &[(String, String)],
) -> Result<usize, String> {
    if events.is_empty() || people.is_empty() {
        return Ok(0);
    }
    let existing_uids: HashSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT calendar_uid FROM person_meetings WHERE calendar_uid IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .collect();

    let mut imported = 0usize;
    for event in events {
        if existing_uids.contains(&event.uid) {
            continue;
        }
        let Some(uuid) = match_title_to_person(&event.title, people) else {
            continue;
        };
        let start_s = event.starts_at.to_rfc3339();
        let dup: Option<String> = sqlx::query_scalar(
            "SELECT id FROM person_meetings \
             WHERE entity_uuid = ? AND lower(title) = lower(?) AND starts_at = ?",
        )
        .bind(uuid)
        .bind(&event.title)
        .bind(&start_s)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
        if dup.is_some() {
            continue;
        }
        create_meeting(
            pool,
            NewMeeting {
                entity_uuid: uuid.to_string(),
                title: event.title.clone(),
                starts_at: start_s,
                ends_at: Some(event.ends_at.to_rfc3339()),
                notes: "Imported from Apple Calendar".into(),
                calendar_uid: Some(event.uid.clone()),
                sync_calendar: false,
                ..Default::default()
            },
        )
        .await?;
        imported += 1;
    }
    Ok(imported)
}

async fn read_calendar_range(
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<CalendarEvent>, String> {
    if cfg!(test) || !cfg!(target_os = "macos") {
        return Ok(Vec::new());
    }
    const JXA: &str = r#"
function run(argv) {
  var start = new Date(argv[0]);
  var end = new Date(argv[1]);
  var Calendar = Application("Calendar");
  var lines = [];
  var cals = Calendar.calendars();
  for (var i = 0; i < cals.length; i++) {
    var evs;
    try {
      evs = cals[i].events.whose({
        _and: [
          { startDate: { '>=': start } },
          { startDate: { '<': end } }
        ]
      })();
    } catch (e) {
      evs = [];
    }
    for (var j = 0; j < evs.length; j++) {
      var e = evs[j];
      var uid = "";
      try { uid = String(e.uid()); } catch (ex) { uid = ""; }
      var summary = "";
      try { summary = String(e.summary()); } catch (ex) { summary = ""; }
      var s = e.startDate();
      var en = e.endDate();
      if (!uid) uid = summary + "|" + s.toISOString();
      lines.push([uid, summary, s.toISOString(), en.toISOString()].join("\t"));
    }
  }
  return lines.join("\n");
}
"#;
    let fut = tokio::process::Command::new("osascript")
        .arg("-l")
        .arg("JavaScript")
        .arg("-e")
        .arg(JXA)
        .arg("--")
        .arg(start.to_rfc3339())
        .arg(end.to_rfc3339())
        .output();
    let output = match tokio::time::timeout(std::time::Duration::from_secs(8), fut).await {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).to_string(),
        _ => return Ok(Vec::new()),
    };
    Ok(parse_calendar_tsv(&output))
}

/// Pull Calendar.app events whose titles uniquely mention a directory person.
/// Best-effort: permission failure returns 0, never an error the UI must handle.
pub async fn import_matching_events(
    pool: &Pool<Sqlite>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<usize, String> {
    let events = read_calendar_range(start, end).await?;
    if events.is_empty() {
        return Ok(0);
    }
    let rows = sqlx::query("SELECT entity_uuid, display_name FROM people")
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let people: Vec<(String, String)> = rows
        .iter()
        .map(|r| (r.get("entity_uuid"), r.get("display_name")))
        .collect();
    import_parsed_events(pool, &events, &people).await
}

pub fn is_quiet(last_contact_at: Option<&str>, now: DateTime<Utc>) -> bool {
    match last_contact_at.and_then(|s| parse_rfc3339(s).ok()) {
        None => true,
        Some(at) => (now - at).num_days() >= QUIET_AFTER_DAYS,
    }
}

// ── Read side for the agent's meeting tools ────────────────────────────────

/// A per-person row filed from a recorded meeting. Notes and the follow-up text
/// are clipped in the query; the flags say so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordedMeetingRow {
    pub id: String,
    pub entity_uuid: String,
    pub display_name: String,
    pub meeting_id: String,
    pub notes: String,
    pub notes_truncated: bool,
    pub follow_up_at: Option<String>,
    pub follow_up_note: String,
    pub follow_up_note_truncated: bool,
    pub follow_up_done: bool,
}

/// Every per-person row written for one recorded meeting (`meeting_id` is the
/// recording id), oldest first. `notes` is clipped to `max_notes_chars`.
pub async fn rows_for_recording(
    pool: &Pool<Sqlite>,
    meeting_id: &str,
    max_notes_chars: usize,
) -> Result<Vec<RecordedMeetingRow>, String> {
    let max = max_notes_chars.clamp(1, 20_000) as i64;
    let rows = sqlx::query(
        "SELECT m.id, m.entity_uuid, p.display_name, m.meeting_id, \
         substr(m.notes, 1, ?) AS notes, length(m.notes) > ? AS notes_truncated, \
         m.follow_up_at, substr(m.follow_up_note, 1, 600) AS follow_up_note, \
         length(m.follow_up_note) > 600 AS follow_up_note_truncated, m.follow_up_done \
         FROM person_meetings m \
         JOIN people p ON p.entity_uuid = m.entity_uuid \
         WHERE m.meeting_id = ? \
         ORDER BY m.rowid ASC",
    )
    .bind(max)
    .bind(max)
    .bind(meeting_id.trim())
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| RecordedMeetingRow {
            id: r.get("id"),
            entity_uuid: r.get("entity_uuid"),
            display_name: r.get("display_name"),
            meeting_id: r.get("meeting_id"),
            notes: r.get("notes"),
            notes_truncated: r.get::<i64, _>("notes_truncated") != 0,
            follow_up_at: r.get("follow_up_at"),
            follow_up_note: r.get("follow_up_note"),
            follow_up_note_truncated: r.get::<i64, _>("follow_up_note_truncated") != 0,
            follow_up_done: r.get::<i64, _>("follow_up_done") != 0,
        })
        .collect())
}

/// One row of [`list_open_follow_ups_for_agent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentFollowUp {
    /// `person_meetings.id`: what `set_follow_up_done` is keyed by.
    pub id: String,
    pub entity_uuid: String,
    pub display_name: String,
    pub follow_up_at: Option<String>,
    pub follow_up_note: String,
    pub follow_up_note_truncated: bool,
    /// The recording the follow-up came from; `None` for a row the owner logged
    /// by hand or one detached from its meeting.
    pub meeting_id: Option<String>,
    pub meeting_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentFollowUps {
    pub rows: Vec<AgentFollowUp>,
    /// Open follow-ups with a due date that match, before `limit`.
    pub total: usize,
    /// Open follow-ups that have text but no due date (never in `rows`).
    pub undated_open: usize,
}

/// Open follow-ups with a due date before `until` (and, when given, at or after
/// `since`). Overdue ones (due before `now`) come first, newest first, then the
/// upcoming ones soonest first.
/// `person` restricts to one directory person.
pub async fn list_open_follow_ups_for_agent(
    pool: &Pool<Sqlite>,
    since: Option<DateTime<Utc>>,
    until: DateTime<Utc>,
    now: DateTime<Utc>,
    person: Option<&str>,
    limit: usize,
) -> Result<AgentFollowUps, String> {
    let mut conds = String::from(
        "m.follow_up_done = 0 AND m.follow_up_at IS NOT NULL AND m.follow_up_at != '' \
         AND m.follow_up_at < ?",
    );
    if since.is_some() {
        conds.push_str(" AND m.follow_up_at >= ?");
    }
    if person.is_some() {
        conds.push_str(" AND m.entity_uuid = ?");
    }
    let sql = format!(
        "SELECT m.id, m.entity_uuid, p.display_name, m.follow_up_at, \
         substr(m.follow_up_note, 1, 600) AS follow_up_note, \
         length(m.follow_up_note) > 600 AS follow_up_note_truncated, \
         m.meeting_id, r.title AS meeting_title, COUNT(*) OVER() AS total_count \
         FROM person_meetings m \
         JOIN people p ON p.entity_uuid = m.entity_uuid \
         LEFT JOIN meetings r ON r.id = m.meeting_id \
         WHERE {conds} \
         ORDER BY CASE WHEN m.follow_up_at < ? THEN 0 ELSE 1 END ASC, \
                  CASE WHEN m.follow_up_at < ? THEN m.follow_up_at END DESC, \
                  CASE WHEN m.follow_up_at >= ? THEN m.follow_up_at END ASC, m.id ASC LIMIT ?"
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(until.to_rfc3339());
    if let Some(since) = since {
        query = query.bind(since.to_rfc3339());
    }
    if let Some(person) = person {
        query = query.bind(person.to_string());
    }
    let now_text = now.to_rfc3339();
    let rows = query
        .bind(now_text.clone())
        .bind(now_text.clone())
        .bind(now_text)
        .bind(limit.clamp(1, 200) as i64)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let total = rows
        .first()
        .map(|row| row.get::<i64, _>("total_count").max(0) as usize)
        .unwrap_or(0);
    let undated: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM person_meetings \
         WHERE follow_up_done = 0 AND (follow_up_at IS NULL OR follow_up_at = '') \
           AND follow_up_note != '' AND (? IS NULL OR entity_uuid = ?)",
    )
    .bind(person)
    .bind(person)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(AgentFollowUps {
        rows: rows
            .iter()
            .map(|r| AgentFollowUp {
                id: r.get("id"),
                entity_uuid: r.get("entity_uuid"),
                display_name: r.get("display_name"),
                follow_up_at: r.get("follow_up_at"),
                follow_up_note: r.get("follow_up_note"),
                follow_up_note_truncated: r.get::<i64, _>("follow_up_note_truncated") != 0,
                meeting_id: r.get("meeting_id"),
                meeting_title: r.get("meeting_title"),
            })
            .collect(),
        total,
        undated_open: undated.max(0) as usize,
    })
}

/// One person's row by its own id, whatever its origin.
pub async fn get_row_by_id(
    pool: &Pool<Sqlite>,
    row_id: &str,
) -> Result<Option<PersonMeeting>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {MEETING_COLS} FROM person_meetings WHERE id = ?"
    )))
    .bind(row_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_meeting))
}

/// What ties one of a person's recent rows to a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingLink {
    /// `person_meetings.id`.
    pub id: String,
    /// The recording id; `None` for a row that did not come from a recording.
    pub meeting_id: Option<String>,
    /// The per-person notes (empty when `meeting_id` is `None`), clipped.
    pub notes: String,
    pub notes_truncated: bool,
}

/// The recording link and per-person notes of the newest `limit` rows of one
/// person, in the same order and with the same cut as
/// [`list_recent_summaries_for_person`], so the two lists line up by id.
pub async fn recording_links_for_person(
    pool: &Pool<Sqlite>,
    entity_uuid: &str,
    limit: usize,
    max_notes_chars: usize,
) -> Result<Vec<RecordingLink>, String> {
    let max = max_notes_chars.clamp(1, 20_000) as i64;
    let rows = sqlx::query(
        "SELECT id, meeting_id, \
         CASE WHEN meeting_id IS NULL THEN '' ELSE substr(notes, 1, ?) END AS notes, \
         (meeting_id IS NOT NULL AND length(notes) > ?) AS notes_truncated \
         FROM person_meetings WHERE entity_uuid = ? \
         ORDER BY starts_at DESC, created_at DESC, id DESC LIMIT ?",
    )
    .bind(max)
    .bind(max)
    .bind(entity_uuid)
    .bind(limit.clamp(1, 50) as i64)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| RecordingLink {
            id: r.get("id"),
            meeting_id: r.get("meeting_id"),
            notes: r.get("notes"),
            notes_truncated: r.get::<i64, _>("notes_truncated") != 0,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::people::{upsert_person, PersonAttrs};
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

    async fn ada(pool: &Pool<Sqlite>) -> crate::people::Person {
        upsert_person(
            pool,
            "person:ada-lovelace",
            "Ada Lovelace",
            &PersonAttrs::default(),
        )
        .await
        .unwrap()
    }

    #[test]
    fn title_match_requires_the_full_name() {
        assert!(title_mentions_name(
            "Coffee with Ada Lovelace",
            "Ada Lovelace"
        ));
        assert!(title_mentions_name("Ada Lovelace / 1:1", "Ada Lovelace"));
        assert!(!title_mentions_name("Coffee with Ada", "Ada Lovelace"));
        assert!(!title_mentions_name("standup", "Ada Lovelace"));
        assert!(!title_mentions_name("Lunch with Ada", "Ada"));
    }

    #[test]
    fn calendar_write_defaults_to_opted_out() {
        assert!(!NewMeeting::default().sync_calendar);
    }

    #[test]
    fn unique_match_skips_ambiguous_names() {
        let people = vec![
            ("u-ada".into(), "Ada Lovelace".into()),
            ("u-bea".into(), "Bea King".into()),
        ];
        assert_eq!(
            match_title_to_person("Coffee with Ada Lovelace", &people),
            Some("u-ada")
        );
        assert_eq!(match_title_to_person("Team standup", &people), None);
        let two_adas = vec![
            ("u-ada".into(), "Ada Lovelace".into()),
            ("u-ada2".into(), "Ada Lovelace Smith".into()),
        ];
        assert_eq!(
            match_title_to_person("Coffee with Ada Lovelace Smith", &two_adas),
            None
        );
    }

    #[tokio::test]
    async fn create_lists_against_the_person() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        let meeting = create_meeting(
            &pool,
            NewMeeting {
                entity_uuid: person.entity_uuid.clone(),
                title: "Coffee".into(),
                starts_at: "2026-08-20T15:00:00Z".into(),
                notes: "Follow up on the graph".into(),
                follow_up_at: Some("2026-08-27".into()),
                follow_up_note: Some("Send recap".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(meeting.title, "Coffee");
        assert_eq!(
            meeting.ends_at.as_deref(),
            Some("2026-08-20T16:00:00+00:00")
        );
        assert!(!meeting.calendar_synced, "CI has no Calendar.app");
        assert!(meeting.follow_up_at.is_some());
        assert_eq!(meeting.follow_up_note, "Send recap");
        assert!(!meeting.follow_up_done);

        let listed = list_for_person(&pool, &person.entity_uuid).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, meeting.id);

        let row: Option<String> =
            sqlx::query_scalar("SELECT last_contact_at FROM people WHERE entity_uuid = ?")
                .bind(&person.entity_uuid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(row.unwrap().starts_with("2026-08-20T15:00:00"));
    }

    #[tokio::test]
    async fn recent_person_history_is_bounded_newest_first_and_reports_total() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        for day in 1..=12 {
            create_meeting(
                &pool,
                NewMeeting {
                    entity_uuid: person.entity_uuid.clone(),
                    title: format!("Fixture meeting {day}"),
                    starts_at: format!("2026-08-{day:02}T15:00:00Z"),
                    notes: "synthetic meeting fixture".into(),
                    sync_calendar: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }

        let (recent, total) = list_recent_summaries_for_person(&pool, &person.entity_uuid, 10)
            .await
            .unwrap();
        assert_eq!(total, 12);
        assert_eq!(recent.len(), 10);
        assert_eq!(recent.first().unwrap().title, "Fixture meeting 12");
        assert_eq!(recent.last().unwrap().title, "Fixture meeting 3");
        assert!(recent.windows(2).all(|pair| pair[0].starts_at > pair[1].starts_at));
    }

    #[tokio::test]
    async fn recent_person_summary_bounds_titles_and_follow_up_text_without_loading_notes() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        create_meeting(
            &pool,
            NewMeeting {
                entity_uuid: person.entity_uuid.clone(),
                title: "t".repeat(301),
                starts_at: "2026-08-20T15:00:00Z".into(),
                notes: "x".repeat(1_000_000),
                follow_up_at: Some("2026-08-27".into()),
                follow_up_note: Some("f".repeat(301)),
                sync_calendar: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let (summaries, total) = list_recent_summaries_for_person(&pool, &person.entity_uuid, 10)
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].title.len(), 300);
        assert!(summaries[0].title_truncated);
        assert_eq!(summaries[0].follow_up_note.len(), 300);
        assert!(summaries[0].follow_up_note_truncated);
        let serialized = serde_json::to_value(&summaries[0]).unwrap();
        assert!(serialized.get("notes").is_none());
    }

    #[tokio::test]
    async fn meeting_contact_overlay_preserves_a_newer_manual_graph_date() {
        let pool = fresh().await;
        let mut person = ada(&pool).await;
        person.last_contact_at = Some("2026-08-20".into());
        let earlier = HashMap::from([(person.entity_uuid.clone(), "2026-08-19T15:00:00Z".into())]);
        merge_last_contact(std::slice::from_mut(&mut person), &earlier);
        assert_eq!(person.last_contact_at.as_deref(), Some("2026-08-20"));

        let later = HashMap::from([(person.entity_uuid.clone(), "2026-08-21T15:00:00Z".into())]);
        merge_last_contact(std::slice::from_mut(&mut person), &later);
        assert_eq!(person.last_contact_at.as_deref(), Some("2026-08-21T15:00:00Z"));
    }

    #[tokio::test]
    async fn rejects_unknown_person_and_bad_times() {
        let pool = fresh().await;
        let err = create_meeting(
            &pool,
            NewMeeting {
                entity_uuid: "00000000-0000-0000-0000-000000000000".into(),
                title: "Ghost".into(),
                starts_at: "2026-08-20T15:00:00Z".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("Person not found"), "{err}");

        let person = ada(&pool).await;
        let err = create_meeting(
            &pool,
            NewMeeting {
                entity_uuid: person.entity_uuid,
                title: "Backwards".into(),
                starts_at: "2026-08-20T16:00:00Z".into(),
                ends_at: Some("2026-08-20T15:00:00Z".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("ends_at"), "{err}");
    }

    #[tokio::test]
    async fn range_query_joins_the_display_name() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        create_meeting(
            &pool,
            NewMeeting {
                entity_uuid: person.entity_uuid,
                title: "Coffee".into(),
                starts_at: "2026-08-20T15:00:00Z".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let start = parse_rfc3339("2026-08-20T00:00:00Z").unwrap();
        let end = parse_rfc3339("2026-08-21T00:00:00Z").unwrap();
        let rows = list_in_range(&pool, start, end).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].display_name, "Ada Lovelace");
        assert_eq!(rows[0].title, "Coffee");
    }

    #[tokio::test]
    async fn import_attaches_unique_titles_and_skips_duplicates() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        let events = vec![CalendarEvent {
            uid: "cal-1".into(),
            title: "Coffee with Ada Lovelace".into(),
            starts_at: parse_rfc3339("2026-08-19T14:00:00Z").unwrap(),
            ends_at: parse_rfc3339("2026-08-19T15:00:00Z").unwrap(),
        }];
        let people = vec![(person.entity_uuid.clone(), person.display_name.clone())];
        let n = import_parsed_events(&pool, &events, &people).await.unwrap();
        assert_eq!(n, 1);
        let n = import_parsed_events(&pool, &events, &people).await.unwrap();
        assert_eq!(n, 0);
        let listed = list_for_person(&pool, &person.entity_uuid).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].calendar_uid.as_deref(), Some("cal-1"));
        assert!(listed[0].calendar_synced);
    }

    #[tokio::test]
    async fn follow_up_can_be_marked_done() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        let meeting = create_meeting(
            &pool,
            NewMeeting {
                entity_uuid: person.entity_uuid.clone(),
                title: "Coffee".into(),
                starts_at: "2026-08-20T15:00:00Z".into(),
                follow_up_at: Some("2026-08-27T12:00:00Z".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let updated = set_follow_up_done(&pool, &meeting.id, &person.entity_uuid, true)
            .await
            .unwrap();
        assert!(updated.follow_up_done);
        let start = parse_rfc3339("2026-08-27T00:00:00Z").unwrap();
        let end = parse_rfc3339("2026-08-28T00:00:00Z").unwrap();
        assert!(list_follow_ups_in_range(&pool, start, end)
            .await
            .unwrap()
            .is_empty());
    }

    #[test]
    fn quiet_is_never_or_older_than_thirty_days() {
        let now = parse_rfc3339("2026-08-20T12:00:00Z").unwrap();
        assert!(is_quiet(None, now));
        assert!(is_quiet(Some("2026-07-01T12:00:00Z"), now));
        assert!(!is_quiet(Some("2026-08-18T12:00:00Z"), now));
    }

    fn link(
        entity_uuid: &str,
        follow_up_at: Option<&str>,
        follow_up_note: Option<&str>,
    ) -> NewMeetingLink {
        NewMeetingLink {
            entity_uuid: entity_uuid.to_string(),
            meeting_id: "rec-1".to_string(),
            note_id: Some("note-1".to_string()),
            title: "Standup".to_string(),
            starts_at: "2026-08-20T15:00:00Z".to_string(),
            notes: "Discussed the graph".to_string(),
            follow_up_at: follow_up_at.map(str::to_string),
            follow_up_note: follow_up_note.map(str::to_string),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn upsert_for_meeting_is_idempotent_on_person_and_meeting() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        let first = upsert_for_meeting(&pool, &link(&person.entity_uuid, None, None))
            .await
            .unwrap();
        let mut changed = link(&person.entity_uuid, None, None);
        changed.notes = "Updated notes".to_string();
        let second = upsert_for_meeting(&pool, &changed).await.unwrap();
        assert_eq!(first, second);

        let rows = list_for_person(&pool, &person.entity_uuid).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].notes, "Updated notes");
        assert!(rows[0].calendar_uid.is_none());
        let stored: (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT meeting_id, note_id FROM person_meetings WHERE id = ?",
        )
        .bind(&first)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored.0.as_deref(), Some("rec-1"));
        assert_eq!(stored.1.as_deref(), Some("note-1"));

        let other_meeting = NewMeetingLink {
            meeting_id: "rec-2".to_string(),
            ..link(&person.entity_uuid, None, None)
        };
        let third = upsert_for_meeting(&pool, &other_meeting).await.unwrap();
        assert_ne!(first, third);
    }

    #[tokio::test]
    async fn upsert_for_meeting_keeps_finished_and_existing_follow_ups() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        let id = upsert_for_meeting(
            &pool,
            &link(&person.entity_uuid, Some("2026-08-27"), Some("Send recap")),
        )
        .await
        .unwrap();
        let row = list_for_person(&pool, &person.entity_uuid).await.unwrap();
        assert_eq!(row[0].follow_up_note, "Send recap");

        // The owner edits the follow-up by hand, then the write-up runs again.
        sqlx::query(
            "UPDATE person_meetings SET follow_up_note = 'My own wording', \
             follow_up_source = NULL WHERE id = ?",
        )
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
        upsert_for_meeting(
            &pool,
            &link(&person.entity_uuid, Some("2026-09-01"), Some("Generated again")),
        )
        .await
        .unwrap();
        let row = list_for_person(&pool, &person.entity_uuid).await.unwrap();
        assert_eq!(row[0].follow_up_note, "My own wording");

        // A finished follow-up is never reopened or replaced.
        set_follow_up_done(&pool, &id, &person.entity_uuid, true)
            .await
            .unwrap();
        upsert_for_meeting(
            &pool,
            &link(&person.entity_uuid, Some("2026-09-05"), Some("Again")),
        )
        .await
        .unwrap();
        let row = list_for_person(&pool, &person.entity_uuid).await.unwrap();
        assert!(row[0].follow_up_done);
        assert_eq!(row[0].follow_up_note, "My own wording");
    }

    #[tokio::test]
    async fn upsert_for_meeting_replaces_or_clears_only_a_generated_follow_up() {
        let pool = fresh().await;
        let person = ada(&pool).await;
        let uuid = person.entity_uuid.clone();
        let id = upsert_for_meeting(&pool, &link(&uuid, Some("2026-08-27"), Some("Send recap")))
            .await
            .unwrap();

        // A regenerate corrects the generated follow-up.
        upsert_for_meeting(&pool, &link(&uuid, Some("2026-09-01"), Some("Send the deck")))
            .await
            .unwrap();
        let row = list_for_person(&pool, &uuid).await.unwrap();
        assert_eq!(row[0].follow_up_note, "Send the deck");
        let expected = parse_rfc3339_or_date("2026-09-01").unwrap().to_rfc3339();
        assert_eq!(row[0].follow_up_at.as_deref(), Some(expected.as_str()));

        // ...and clears it when the new write-up has none.
        upsert_for_meeting(&pool, &link(&uuid, None, None)).await.unwrap();
        let row = list_for_person(&pool, &uuid).await.unwrap();
        assert_eq!(row[0].follow_up_note, "");
        assert!(row[0].follow_up_at.is_none());

        // The owner touches it (reopening counts): from then on it is theirs.
        upsert_for_meeting(&pool, &link(&uuid, None, Some("Call Ada")))
            .await
            .unwrap();
        set_follow_up_done(&pool, &id, &uuid, false).await.unwrap();
        upsert_for_meeting(&pool, &link(&uuid, None, Some("Something else")))
            .await
            .unwrap();
        let row = list_for_person(&pool, &uuid).await.unwrap();
        assert_eq!(row[0].follow_up_note, "Call Ada");
    }

    #[tokio::test]
    async fn upsert_for_meeting_rejects_unknown_people_and_bad_times() {
        let pool = fresh().await;
        let ghost = link("00000000-0000-0000-0000-000000000000", None, None);
        let err = upsert_for_meeting(&pool, &ghost).await.unwrap_err();
        assert!(err.contains("Person not found"), "{err}");
        let person = ada(&pool).await;
        let mut bad = link(&person.entity_uuid, None, None);
        bad.ends_at = Some("2026-08-20T14:00:00Z".to_string());
        let err = upsert_for_meeting(&pool, &bad).await.unwrap_err();
        assert!(err.contains("ends_at"), "{err}");
    }
}
