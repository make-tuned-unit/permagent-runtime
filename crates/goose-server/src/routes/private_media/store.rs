use super::{local::MediaCall, releases::Candidate, unavailable, ErrorResponse};
use permagent::conversation::message::Message;
use permagent::session::media_transcript::append_media_transcript;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};

pub(super) struct Turn {
    pub same_server: bool,
    pub reply: Option<Message>,
    pub call: Option<MediaCall>,
}

pub(super) async fn is_private(pool: &SqlitePool, session: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM henry_media_private_sessions WHERE session_id=?)",
    )
    .bind(session)
    .fetch_one(pool)
    .await
}

/// Freeze the first admitted caller even when it is the daemon's master credential
/// (no paired device). Subsequent devices cannot register for an existing conversation.
pub(super) async fn origin(
    pool: &SqlitePool,
    session: &str,
    device: Option<&str>,
) -> sqlx::Result<Option<String>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS henry_media_origins(session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE, device_id TEXT)").execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO henry_media_origins(session_id,device_id) VALUES (?,?) ON CONFLICT DO NOTHING",
    )
    .bind(session)
    .bind(device)
    .execute(&mut *tx)
    .await?;
    let origin = sqlx::query_scalar("SELECT device_id FROM henry_media_origins WHERE session_id=?")
        .bind(session)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(origin)
}
pub(super) async fn mark_private(pool: &SqlitePool, session: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO henry_media_private_sessions(session_id) VALUES (?) ON CONFLICT DO NOTHING",
    )
    .bind(session)
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) fn message_id(session: &str, request: &str, part: &str) -> String {
    let identity = serde_json::json!([session, request, part]).to_string();
    format!("private-turn-{}", hex::encode(Sha256::digest(identity)))
}

pub(super) async fn begin(
    pool: &SqlitePool,
    session: &str,
    request: &str,
    text: &str,
    text_only: bool,
    server: Option<&str>,
) -> Result<Turn, ErrorResponse> {
    let digest = hex::encode(Sha256::digest(
        serde_json::json!([text, text_only]).to_string(),
    ));
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| unavailable())?;
    sqlx::query("CREATE TABLE IF NOT EXISTS henry_media_turns (
        turn_order INTEGER PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        request_id TEXT NOT NULL, input_digest TEXT NOT NULL, user_message_id TEXT NOT NULL, tool_json TEXT, proposal_json TEXT, reply_json TEXT, accepted_job_id TEXT,
        UNIQUE(session_id, request_id))").execute(&mut *tx).await.map_err(|_| unavailable())?;
    sqlx::query("CREATE INDEX IF NOT EXISTS henry_media_turn_order ON henry_media_turns(session_id,turn_order)")
        .execute(&mut *tx).await.map_err(|_| unavailable())?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS henry_media_choices(
        session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
        request_id TEXT NOT NULL, choices_json TEXT NOT NULL)",
    )
    .execute(&mut *tx)
    .await
    .map_err(|_| unavailable())?;
    // Pin the destination before saving the first input or dispatching a tool. A replay,
    // proposed title or saved candidate must never cross a household connection change.
    sqlx::query("CREATE TABLE IF NOT EXISTS private_media_connections(
        session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE, server TEXT NOT NULL)")
        .execute(&mut *tx).await.map_err(|_| unavailable())?;
    let server = server.unwrap_or("disconnected");
    sqlx::query(
        "INSERT OR IGNORE INTO private_media_connections(session_id,server)
        SELECT ?, CASE WHEN EXISTS(SELECT 1 FROM henry_media_transcript WHERE session_id=?)
            THEN 'legacy' ELSE ? END",
    )
    .bind(session)
    .bind(session)
    .bind(server)
    .execute(&mut *tx)
    .await
    .map_err(|_| unavailable())?;
    let same_server =
        sqlx::query_scalar("SELECT server=? FROM private_media_connections WHERE session_id=?")
            .bind(server)
            .bind(session)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| unavailable())?;
    let inserted = sqlx::query(
        "INSERT INTO henry_media_turns(session_id,request_id,input_digest,user_message_id)
        VALUES (?,?,?,?) ON CONFLICT DO NOTHING",
    )
    .bind(session)
    .bind(request)
    .bind(&digest)
    .bind(message_id(session, request, "user"))
    .execute(&mut *tx)
    .await
    .map_err(|_| unavailable())?
    .rows_affected()
        == 1;
    if inserted {
        let user = Message::user()
            .with_id(message_id(session, request, "user"))
            .with_text(if text_only {
                text
            } else {
                "Private media attachment or unsupported message."
            })
            .user_only();
        append_media_transcript(&mut tx, session, &user)
            .await
            .map_err(|_| unavailable())?;
    }
    let row = sqlx::query("SELECT input_digest,tool_json,reply_json FROM henry_media_turns WHERE session_id=? AND request_id=?")
        .bind(session).bind(request).fetch_one(&mut *tx).await.map_err(|_| unavailable())?;
    if row.get::<String, _>("input_digest") != digest {
        return Err(ErrorResponse::conflict(
            "This request ID was already used for another message.",
        ));
    }
    let call = row
        .get::<Option<String>, _>("tool_json")
        .map(|json| serde_json::from_str(&json))
        .transpose()
        .map_err(|_| unavailable())?;
    let reply = row
        .get::<Option<String>, _>("reply_json")
        .map(|json| serde_json::from_str(&json))
        .transpose()
        .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(Turn {
        call,
        reply,
        same_server,
    })
}

/// Store the exact authorized name and arguments before invoking MCP. After a crash
/// or lost receipt, retries use these arguments and the same tool-call-id.
pub(super) async fn remember_call(
    pool: &SqlitePool,
    session: &str,
    request: &str,
    call: &MediaCall,
) -> anyhow::Result<MediaCall> {
    let json: String = sqlx::query_scalar(
        "UPDATE henry_media_turns SET tool_json=COALESCE(tool_json,?)
        WHERE session_id=? AND request_id=? RETURNING tool_json",
    )
    .bind(serde_json::to_string(call)?)
    .bind(session)
    .bind(request)
    .fetch_one(pool)
    .await?;
    Ok(serde_json::from_str(&json)?)
}

pub(super) async fn finish(
    pool: &SqlitePool,
    session: &str,
    request: &str,
    answer: super::Answer,
) -> Result<Message, ErrorResponse> {
    let (text, held) = match answer {
        super::Answer::Done(text) => (text, false),
        super::Answer::Held(text) => (text, true),
    };
    let part = if held {
        format!("hold-{}", hex::encode(Sha256::digest(text.as_bytes())))
    } else {
        "answer".into()
    };
    let message = Message::assistant()
        .with_text(text)
        .user_only()
        .with_id(message_id(session, request, &part));
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| unavailable())?;
    append_media_transcript(&mut tx, session, &message)
        .await
        .map_err(|_| unavailable())?;
    if !held {
        sqlx::query(
            "UPDATE henry_media_turns SET reply_json=? WHERE session_id=? AND request_id=?",
        )
        .bind(serde_json::to_string(&message).map_err(|_| unavailable())?)
        .bind(session)
        .bind(request)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    }
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(message)
}

pub(super) async fn propose(
    pool: &SqlitePool,
    session: &str,
    request: &str,
    call: &MediaCall,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE henry_media_turns SET proposal_json=? WHERE session_id=? AND request_id=?")
        .bind(serde_json::to_string(call)?)
        .bind(session)
        .bind(request)
        .execute(pool)
        .await?;
    Ok(())
}

pub(super) async fn previous_proposal(
    pool: &SqlitePool,
    session: &str,
    request: &str,
) -> anyhow::Result<Option<MediaCall>> {
    let proposal: Option<Option<String>> = sqlx::query_scalar("SELECT proposal_json FROM henry_media_turns
        WHERE session_id=? AND turn_order < (SELECT turn_order FROM henry_media_turns WHERE session_id=? AND request_id=?)
        ORDER BY turn_order DESC LIMIT 1")
        .bind(session).bind(session).bind(request).fetch_optional(pool).await?;
    Ok(proposal
        .flatten()
        .map(|s| serde_json::from_str(&s))
        .transpose()?)
}

/// Only the most recent list is retained. Selection requires the immediately
/// preceding turn to have displayed the list successfully in this conversation.
pub(super) async fn save_choices(
    pool: &SqlitePool,
    session: &str,
    request: &str,
    choices: &[Candidate],
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO henry_media_choices(session_id,request_id,choices_json) VALUES (?,?,?)
        ON CONFLICT(session_id) DO UPDATE SET request_id=excluded.request_id,choices_json=excluded.choices_json")
        .bind(session).bind(request).bind(serde_json::to_string(choices)?).execute(pool).await?;
    Ok(())
}

pub(super) async fn select_choice(
    pool: &SqlitePool,
    session: &str,
    request: &str,
    number: usize,
) -> anyhow::Result<Option<MediaCall>> {
    let choices: Option<String> = sqlx::query_scalar("SELECT c.choices_json FROM henry_media_choices c
        JOIN henry_media_turns t ON t.session_id=c.session_id AND t.request_id=c.request_id
        WHERE c.session_id=? AND t.reply_json IS NOT NULL AND t.turn_order=(
            SELECT MAX(p.turn_order) FROM henry_media_turns p WHERE p.session_id=c.session_id AND p.turn_order<(
                SELECT turn_order FROM henry_media_turns WHERE session_id=c.session_id AND request_id=?))")
        .bind(session).bind(request).fetch_optional(pool).await?;
    let choices: Vec<Candidate> = choices
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default();
    Ok(number
        .checked_sub(1)
        .and_then(|index| choices.into_iter().nth(index))
        .map(Candidate::into_request))
}

pub(super) async fn record_job(
    pool: &SqlitePool,
    session: &str,
    request: &str,
    job_id: uuid::Uuid,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE henry_media_turns SET accepted_job_id=? WHERE session_id=? AND request_id=?",
    )
    .bind(job_id.to_string())
    .bind(session)
    .bind(request)
    .execute(pool)
    .await?;
    Ok(())
}
pub(super) async fn owns_job(
    pool: &SqlitePool,
    session: &str,
    id: uuid::Uuid,
) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM henry_media_turns WHERE session_id=? AND accepted_job_id=?)",
    )
    .bind(session)
    .bind(id.to_string())
    .fetch_one(pool)
    .await?)
}

/// Only locally admitted user turns have this durable join key. Delivery events,
/// catalogue titles, playback URLs and model responses never enter the prompt.
pub(super) async fn local_context(
    pool: &SqlitePool,
    session: &str,
    request: &str,
) -> anyhow::Result<(Vec<Message>, Option<uuid::Uuid>)> {
    let json:Vec<String>=sqlx::query_scalar("SELECT m.message_json FROM henry_media_turns t
        JOIN henry_media_transcript m ON m.session_id=t.session_id AND m.message_id=t.user_message_id
        WHERE t.session_id=? AND t.turn_order <= (SELECT turn_order FROM henry_media_turns WHERE session_id=? AND request_id=?)
        ORDER BY t.turn_order DESC LIMIT 12")
        .bind(session).bind(session).bind(request).fetch_all(pool).await?;
    let messages = json
        .into_iter()
        .rev()
        .map(|s| serde_json::from_str(&s))
        .collect::<serde_json::Result<Vec<Message>>>()?;
    let id:Option<String>=sqlx::query_scalar("SELECT accepted_job_id FROM henry_media_turns WHERE session_id=?
        AND accepted_job_id IS NOT NULL AND turn_order <= (SELECT turn_order FROM henry_media_turns WHERE session_id=? AND request_id=?)
        ORDER BY turn_order DESC LIMIT 1").bind(session).bind(session).bind(request).fetch_optional(pool).await?;
    Ok((messages, id.map(|s| uuid::Uuid::parse_str(&s)).transpose()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::private_media::Answer;
    use permagent::session::media_transcript::ensure_schema;
    use serde_json::json;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn private_turn_ledger_replays_only_confirmed_results_and_never_exposes_milestones_to_inference(
    ) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for ddl in ["CREATE TABLE sessions(id TEXT PRIMARY KEY, updated_at TEXT)",
            "CREATE TABLE messages(session_id TEXT,message_id TEXT,role TEXT,content_json TEXT,created_timestamp INTEGER,metadata_json TEXT)",
            "INSERT INTO sessions(id) VALUES('A'),('B')"] {
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        ensure_schema(&pool).await.unwrap();
        assert!(!is_private(&pool, "A").await.unwrap());
        mark_private(&pool, "A").await.unwrap();
        assert!(is_private(&pool, "A").await.unwrap());
        assert!(!is_private(&pool, "B").await.unwrap());
        assert_eq!(origin(&pool, "A", None).await.unwrap(), None);
        assert_eq!(origin(&pool, "A", Some("late-device")).await.unwrap(), None);
        assert_eq!(
            origin(&pool, "B", Some("first")).await.unwrap().as_deref(),
            Some("first")
        );
        assert_eq!(
            origin(&pool, "B", Some("second")).await.unwrap().as_deref(),
            Some("first")
        );

        let first = begin(
            &pool,
            "A",
            "one",
            "Request Example (2008)",
            true,
            Some("legacy"),
        )
        .await
        .unwrap();
        assert!(first.same_server && first.call.is_none() && first.reply.is_none());
        // A resumed hold may contain a saved mutation or release choice.
        let other = begin(
            &pool,
            "A",
            "one",
            "Request Example (2008)",
            true,
            Some("new-home"),
        )
        .await
        .unwrap();
        assert!(!other.same_server);
        let call: MediaCall = serde_json::from_value(
            json!({"name":"media_request","arguments":{"title":"Example","year":2008}}),
        )
        .unwrap();
        remember_call(&pool, "A", "one", &call).await.unwrap();
        finish(
            &pool,
            "A",
            "one",
            Answer::Held("Waiting for receipt.".into()),
        )
        .await
        .unwrap();
        let retry = begin(
            &pool,
            "A",
            "one",
            "Request Example (2008)",
            true,
            Some("legacy"),
        )
        .await
        .unwrap();
        assert_eq!(retry.call.unwrap().arguments, call.arguments);
        assert!(retry.reply.is_none());
        assert!(
            begin(&pool, "A", "one", "Another title", true, Some("legacy"))
                .await
                .is_err()
        );
        let returned = uuid::Uuid::new_v4();
        record_job(&pool, "A", "one", returned).await.unwrap();
        assert!(owns_job(&pool, "A", returned).await.unwrap());
        assert!(!owns_job(&pool, "B", returned).await.unwrap());
        finish(&pool, "A", "one", "Confirmed receipt".into())
            .await
            .unwrap();
        assert!(begin(
            &pool,
            "A",
            "one",
            "Request Example (2008)",
            true,
            Some("legacy")
        )
        .await
        .unwrap()
        .reply
        .is_some());

        let mut tx = pool.begin().await.unwrap();
        let callback = Message::assistant()
            .with_id("henry-media-synthetic")
            .with_text("Untrusted remote title and https://private.test/play")
            .user_only();
        append_media_transcript(&mut tx, "A", &callback)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        begin(&pool, "A", "two", "Check status.", true, Some("legacy"))
            .await
            .unwrap();
        begin(
            &pool,
            "A",
            "three",
            "Later private title",
            true,
            Some("legacy"),
        )
        .await
        .unwrap();
        let (history, job) = local_context(&pool, "A", "two").await.unwrap();
        assert_eq!(
            history
                .iter()
                .map(Message::as_concat_text)
                .collect::<Vec<_>>(),
            ["Request Example (2008)", "Check status."]
        );
        assert_eq!(job, Some(returned));
        let (_, candidates) =
            super::super::releases::read(&json!({"ok":true,"result":{"status":"ready",
            "untrusted_provider_data":true, "results":[{"candidate_id":"a".repeat(64),
                "title":"Private search", "acquisition_authorized":false}]}}))
            .unwrap();
        save_choices(&pool, "A", "two", &candidates).await.unwrap();
        assert!(select_choice(&pool, "A", "three", 1)
            .await
            .unwrap()
            .is_none());
        finish(&pool, "A", "two", "Displayed search options".into())
            .await
            .unwrap();
        assert_eq!(
            select_choice(&pool, "A", "three", 1)
                .await
                .unwrap()
                .unwrap()
                .arguments["candidate_id"],
            "a".repeat(64)
        );
        assert!(select_choice(&pool, "A", "three", 2)
            .await
            .unwrap()
            .is_none());
        begin(
            &pool,
            "B",
            "three",
            "Request option 1",
            true,
            Some("legacy"),
        )
        .await
        .unwrap();
        assert!(select_choice(&pool, "B", "three", 1)
            .await
            .unwrap()
            .is_none());
        begin(
            &pool,
            "A",
            "later",
            "Request option 1",
            true,
            Some("legacy"),
        )
        .await
        .unwrap();
        assert!(select_choice(&pool, "A", "later", 1)
            .await
            .unwrap()
            .is_none());
        let shared: String = sqlx::query_scalar("SELECT group_concat(content_json) FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        for private in [
            "Example",
            "Later private title",
            "private.test",
            "Untrusted",
            "Confirmed receipt",
        ] {
            assert!(!shared.contains(private));
        }
    }
}
