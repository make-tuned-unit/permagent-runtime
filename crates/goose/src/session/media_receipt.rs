//! Durable delivery identity for the paired HomeServer. The private message and the
//! receipt commit together, including under concurrent delivery and daemon restart.

use super::media_transcript::append_media_transcript;
use crate::conversation::message::Message;
use sqlx::SqlitePool;

pub(super) async fn ensure_schema(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS henry_media_event_receipts (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            message_id TEXT NOT NULL,
            event_id INTEGER NOT NULL CHECK (event_id > 0),
            payload_sha256 TEXT NOT NULL,
            PRIMARY KEY(session_id, message_id),
            UNIQUE(event_id)
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS henry_media_alert_outbox (
            session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            generation TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// A restarted sender can recover these coalesced notifications before trying APNs.
pub async fn pending_alerts(pool: &SqlitePool) -> anyhow::Result<Vec<(String, String)>> {
    Ok(
        sqlx::query_as(
            "SELECT session_id, generation FROM henry_media_alert_outbox ORDER BY rowid",
        )
        .fetch_all(pool)
        .await?,
    )
}

/// Retire only the generation safely transferred to the device registry. A newer
/// chat update may have arrived while the worker was writing its device record.
pub async fn clear_alert(pool: &SqlitePool, session: &str, generation: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM henry_media_alert_outbox WHERE session_id = ? AND generation = ?")
        .bind(session)
        .bind(generation)
        .execute(pool)
        .await?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Appended,
    Replayed,
    Conflict,
    UnknownSession,
}

/// Commit a validated packet from an authenticated, bound local deliverer. Event
/// IDs belong to the single paired source's ordered journal. Message IDs bind
/// session, job and milestone. Both identities must agree on replay.
pub async fn record(
    pool: &SqlitePool,
    session_id: &str,
    event_id: i64,
    message_id: &str,
    payload_sha256: &str,
    body: String,
    notify: bool,
) -> anyhow::Result<Delivery> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let existing = sqlx::query_as::<_, (String, String, i64, String)>(
        "SELECT session_id, message_id, event_id, payload_sha256 FROM henry_media_event_receipts
         WHERE (session_id = ? AND message_id = ?) OR event_id = ? LIMIT 1",
    )
    .bind(session_id)
    .bind(message_id)
    .bind(event_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((session, message, event, digest)) = existing {
        return Ok(
            if session == session_id
                && message == message_id
                && event == event_id
                && digest == payload_sha256
            {
                Delivery::Replayed
            } else {
                Delivery::Conflict
            },
        );
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?)")
        .bind(session_id)
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        return Ok(Delivery::UnknownSession);
    }

    let message = Message::assistant()
        .with_id(message_id)
        .with_text(body)
        .user_only();
    append_media_transcript(&mut tx, session_id, &message).await?;
    sqlx::query(
        "INSERT INTO henry_media_event_receipts(session_id, message_id, event_id, payload_sha256)
         VALUES (?, ?, ?, ?)",
    )
    .bind(session_id)
    .bind(message_id)
    .bind(event_id)
    .bind(payload_sha256)
    .execute(&mut *tx)
    .await?;
    if notify {
        sqlx::query(
            "INSERT INTO henry_media_alert_outbox(session_id,generation) VALUES (?,?)
             ON CONFLICT(session_id) DO UPDATE SET generation=excluded.generation",
        )
        .bind(session_id)
        .bind(uuid::Uuid::new_v4().to_string())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Delivery::Appended)
}
