//! Private media text is available on the local display projection only.
use anyhow::Result;
use permagent::config::GooseMode;
use permagent::conversation::message::Message;
use permagent::session::{
    media_transcript::{append_media_transcript, hydrate, is_private},
    SessionManager,
};

#[tokio::test]
async fn history_survives_restart_obeys_truncation_and_preserves_fork_privacy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = SessionManager::new(dir.path().to_owned());
    let id = manager
        .create_private_media_session(dir.path().into(), GooseMode::Auto)
        .await?
        .id;
    let pool = manager.pool_clone().await?;
    let message = Message::user()
        .with_id("private-turn-1")
        .with_text("Fixture title for private display");
    let mut tx = pool.begin().await?;
    append_media_transcript(&mut tx, &id, &message).await?;
    append_media_transcript(&mut tx, &id, &message).await?;
    tx.commit().await?;

    let conflicting = Message::user()
        .with_id("private-turn-1")
        .with_text("conflict");
    let mut tx = pool.begin().await?;
    assert!(append_media_transcript(&mut tx, &id, &conflicting)
        .await
        .is_err());
    tx.rollback().await?;

    drop(manager);
    drop(pool);
    let manager = SessionManager::new(dir.path().into());
    let pool = manager.pool_clone().await?;
    let mut session = manager.get_session(&id, true).await?;
    let shared = session.conversation.as_ref().unwrap().messages();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].as_concat_text(), "Private conversation update.");
    assert!(!shared[0].is_agent_visible());
    hydrate(&pool, &mut session).await?;
    let private = session.conversation.unwrap();
    assert_eq!(
        private.messages()[0].as_concat_text(),
        message.as_concat_text()
    );
    assert!(!private.messages()[0].is_agent_visible());

    let mut fork = manager.copy_session(&id, "Fork".into()).await?;
    assert!(is_private(&pool, &fork.id).await?);
    hydrate(&pool, &mut fork).await?;
    assert_eq!(
        fork.conversation.unwrap().messages()[0].as_concat_text(),
        "Private conversation update."
    );
    manager.truncate_conversation(&id, message.created).await?;
    let mut truncated = manager.get_session(&id, true).await?;
    hydrate(&pool, &mut truncated).await?;
    assert!(truncated.conversation.unwrap_or_default().is_empty());
    manager.delete_session(&id).await?;
    assert!(!is_private(&pool, &id).await?);
    Ok(())
}
