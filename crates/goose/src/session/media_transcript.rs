//! Private media text is hydrated only for authenticated chat display and local inference.
//! Shared message rows contain a placeholder for history order and existing projections.
use anyhow::{anyhow, ensure, Result};
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::collections::HashMap;

use super::session_manager::{role_to_string, Session};
use crate::conversation::{message::Message, Conversation};

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    sqlx::query("CREATE TABLE IF NOT EXISTS henry_media_private_sessions (session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE)").execute(pool).await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS henry_media_transcript (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            message_id TEXT NOT NULL,
            message_json TEXT NOT NULL,
            PRIMARY KEY(session_id, message_id)
         )",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn is_private(pool: &SqlitePool, session_id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM henry_media_private_sessions WHERE session_id=?)",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await?)
}

/// The caller owns the transaction that records the turn or acknowledges its event.
pub async fn append_media_transcript(
    tx: &mut Transaction<'_, Sqlite>,
    session_id: &str,
    message: &Message,
) -> Result<()> {
    let id = message
        .id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("private message requires an id"))?;
    // A bound milestone may be the first delivery for an existing conversation.
    sqlx::query("INSERT OR IGNORE INTO henry_media_private_sessions(session_id) VALUES (?)")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    let private = message.clone().with_visibility(true, false);
    if let Some(existing) = sqlx::query_scalar::<_, String>(
        "SELECT message_json FROM henry_media_transcript WHERE session_id=? AND message_id=?",
    )
    .bind(session_id)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    {
        let original: Message = serde_json::from_str(&existing)?;
        ensure!(
            original.role == private.role && original.content == private.content,
            "private message identity conflict"
        );
        return Ok(());
    }
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE session_id=? AND message_id=?)",
    )
    .bind(session_id)
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    ensure!(!existing, "message identity already in use");

    sqlx::query(
        "INSERT INTO henry_media_transcript(session_id,message_id,message_json) VALUES (?,?,?)",
    )
    .bind(session_id)
    .bind(id)
    .bind(serde_json::to_string(&private)?)
    .execute(&mut **tx)
    .await?;
    let marker = Message::assistant()
        .with_text("Private conversation update.")
        .with_visibility(true, false);
    sqlx::query("INSERT INTO messages (session_id,message_id,role,content_json,created_timestamp,metadata_json) VALUES (?,?,?,?,?,?)")
        .bind(session_id).bind(id).bind(role_to_string(&private.role))
        .bind(serde_json::to_string(&marker.content)?).bind(private.created)
        .bind(serde_json::to_string(&marker.metadata)?).execute(&mut **tx).await?;
    sqlx::query("UPDATE sessions SET updated_at = datetime('now') WHERE id=?")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn read_media_transcript(pool: &SqlitePool, session_id: &str) -> Result<Vec<Message>> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT message_json FROM henry_media_transcript WHERE session_id=? ORDER BY rowid",
    )
    .bind(session_id)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| Ok(serde_json::from_str::<Message>(&row)?.with_visibility(true, false)))
        .collect()
}

pub async fn hydrate(pool: &SqlitePool, session: &mut Session) -> Result<()> {
    let private = read_media_transcript(pool, &session.id).await?;
    if private.is_empty() {
        return Ok(());
    }
    let mut by_id: HashMap<_, _> = private
        .iter()
        .enumerate()
        .filter_map(|(i, m)| Some((m.id.as_deref()?, i)))
        .collect();
    let mut messages: Vec<_> = session.conversation.take().into_iter().flatten().collect();
    for message in &mut messages {
        if let Some(i) = message.id.as_deref().and_then(|id| by_id.remove(id)) {
            *message = private[i].clone();
        }
    }
    // A concurrent ordinary turn can rewrite the shared history from an older
    // snapshot. Its write must not erase a separately committed private update.
    if !by_id.is_empty() {
        messages.extend(
            private
                .iter()
                .filter(|m| m.id.as_deref().is_some_and(|id| by_id.contains_key(id)))
                .cloned(),
        );
        messages.sort_by_key(|m| m.created);
    }
    session.conversation = Some(Conversation::new_unvalidated(messages));
    Ok(())
}
