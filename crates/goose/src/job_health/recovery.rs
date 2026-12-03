//! Owner recovery for the idempotent project-note effect. Every other effect
//! remains inspectable, including an outbox row whose decision was deleted.
use crate::decisions::{self, FileToProjectPayload};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Executor, Row, Sqlite, SqlitePool, sqlite::SqliteRow};

const RETRY_AUDIT: &str = "effect_owner_retry_requested";

#[derive(Debug, Clone, Serialize)]
pub struct DeadLetterDetail {
    pub id: String,
    pub decision_id: Option<String>,
    pub kind: String,
    pub headline: String,
    pub last_error: String,
    pub attempts: i64,
    pub updated_at: String,
    pub recovery_detail: String,
    pub retry_revision: Option<String>,
}

async fn dead_rows<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: Option<&str>,
) -> Result<Vec<SqliteRow>, sqlx::Error> {
    sqlx::query("SELECT o.id, o.claim_key, o.decision_id, o.kind, o.attempts, o.max_attempts,
        o.last_error, o.updated_at, d.headline, d.kind AS decision_kind, d.status, d.answer,
        d.payload_json, d.resolved_at, d.goal_id, d.tier, p.id AS project_id,
        (SELECT a.row_hash FROM decision_audit a WHERE a.decision_id = d.id
          AND a.acted_by = d.acted_by AND a.acted_by = 'jesse' AND a.outcome = 'approve'
          ORDER BY a.seq DESC LIMIT 1) AS approval_hash,
        EXISTS(SELECT 1 FROM decision_audit a WHERE a.decision_id = d.id AND instr(a.outcome, ?) = 1) AS retried
        FROM effect_outbox o LEFT JOIN decisions d ON d.id = o.decision_id
        LEFT JOIN projects p ON p.id = d.project_id
        WHERE o.status = 'dead' AND (? IS NULL OR o.id = ?) ORDER BY o.updated_at, o.id")
        .bind(RETRY_AUDIT).bind(id).bind(id).fetch_all(executor).await
}

impl DeadLetterDetail {
    fn from_row(row: &SqliteRow) -> Self {
        let id: String = row.get("id");
        let decision_id: Option<String> = row.get("decision_id");
        let kind: String = row.get("kind");
        let headline: Option<String> = row.get("headline");
        let updated_at: String = row.get("updated_at");
        let last_error = row
            .get::<Option<String>, _>("last_error")
            .unwrap_or_default();
        let attempts: i64 = row.get("attempts");
        let claim: String = row.get("claim_key");
        let approval: Option<String> = row.get("approval_hash");
        let payload: Option<String> = row.get("payload_json");
        let note = payload
            .as_deref()
            .and_then(|s| serde_json::from_str::<FileToProjectPayload>(s).ok());
        let project: Option<String> = row.get("project_id");
        let max_attempts: i64 = row.get("max_attempts");
        let blocked = if headline.is_none() {
            Some(
                "The original decision is gone. Create a new proposal for the current project if the action is still needed.",
            )
        } else if kind != "file_to_project"
            || row.get::<Option<String>, _>("decision_kind").as_deref() != Some("file_to_project")
        {
            Some(
                "Review the original decision and its failure. This kind of effect needs a fresh proposal before it can run again.",
            )
        } else if approval.is_none()
            || row.get::<Option<String>, _>("status").as_deref() != Some("answered")
            || row.get::<Option<String>, _>("answer").as_deref() != Some("approve")
            || decision_id
                .as_deref()
                .and_then(|id| decisions::effect_outbox_claim_key(id, &kind))
                .as_deref()
                != Some(&claim)
        {
            Some(
                "The original owner approval could not be verified. Review the decision and create a new proposal.",
            )
        } else if !note
            .as_ref()
            .is_some_and(|n| Some(&n.project_id) == project.as_ref() && n.people.is_empty())
        {
            Some(
                "Retry requires a note-only proposal for the original project. Review its target and create a fresh proposal.",
            )
        } else if row.get::<bool, _>("retried")
            || attempts < max_attempts
            || attempts.checked_add(1).is_none()
        {
            Some(
                "Review the recorded attempts and correct the underlying failure. A fresh proposal is needed for another attempt.",
            )
        } else {
            None
        };
        let retry_revision = if blocked.is_none() {
            let material = serde_json::json!([
                id,
                claim,
                kind,
                decision_id,
                approval,
                payload,
                updated_at,
                attempts,
                max_attempts,
                last_error,
                row.get::<Option<String>, _>("resolved_at")
            ]);
            Some(hex::encode(Sha256::digest(material.to_string().as_bytes())))
        } else {
            None
        };
        Self {
            id,
            decision_id,
            kind,
            headline: headline.unwrap_or_else(|| "Deleted decision".into()),
            last_error,
            attempts,
            updated_at,
            recovery_detail: blocked
                .unwrap_or("Retry filing the approved note to its original project once.")
                .into(),
            retry_revision,
        }
    }
}

pub async fn details(pool: &SqlitePool) -> Result<Vec<DeadLetterDetail>, sqlx::Error> {
    Ok(dead_rows(pool, None)
        .await?
        .iter()
        .map(DeadLetterDetail::from_row)
        .collect())
}

/// Recheck the displayed revision while holding the SQLite writer transaction.
/// The existing worker owns execution and reuses the decision-scoped note id.
/// Preserve all attempts, errors in audit, and the original answered decision.
pub async fn retry_note(
    pool: &SqlitePool,
    id: &str,
    revision: &str,
    principal: &str,
) -> Result<bool, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let rows = dead_rows(&mut *tx, Some(id))
        .await
        .map_err(|e| e.to_string())?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let entry = DeadLetterDetail::from_row(row);
    if entry.retry_revision.as_deref() != Some(revision) {
        return Ok(false);
    }
    let changed = sqlx::query("UPDATE effect_outbox SET status = 'pending', max_attempts = attempts + 1,
        next_attempt_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'), updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE id = ? AND status = 'dead'").bind(id).execute(&mut *tx).await.map_err(|e| e.to_string())?;
    if changed.rows_affected() != 1 {
        return Ok(false);
    }
    decisions::append_audit_tx_with_principal(
        &mut tx,
        &row.get::<String, _>("decision_id"),
        row.get::<Option<String>, _>("goal_id").as_deref(),
        decisions::ACTOR_JESSE,
        row.get("tier"),
        &format!(
            "{RETRY_AUDIT} after {} attempts: {}",
            entry.attempts, entry.last_error
        ),
        Some(revision),
        Some(principal),
    )
    .await?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::PERSONAL_PROJECT_ID;

    #[tokio::test]
    async fn a_racing_retry_preserves_original_note_authority_and_error_history() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        let decision = decisions::create_decision(&pool, decisions::NewDecision {
            kind: "file_to_project".into(), project_id: Some(PERSONAL_PROJECT_ID.into()),
            headline: Some("File one note".into()), detail: Some("A local test note".into()),
            payload: serde_json::json!({"project_id": PERSONAL_PROJECT_ID, "project_name": "Personal",
                "title": "Test", "body": "Keep this note", "people": [], "content_origin": "local test"}),
            ..Default::default()
        }).await.unwrap();
        decisions::answer_decision_with_principal(
            &pool,
            &decision.id,
            &decisions::DecisionAnswer {
                answer: "approve".into(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
            "original-device",
        )
        .await
        .unwrap();
        sqlx::query("UPDATE effect_outbox SET attempts=max_attempts,status='dead',last_error='fixture lock' WHERE decision_id=?")
            .bind(&decision.id).execute(&pool).await.unwrap();
        let entry = details(&pool).await.unwrap().pop().unwrap();
        let revision = entry.retry_revision.unwrap();
        assert!(
            !retry_note(&pool, &entry.id, "stale", "owner")
                .await
                .unwrap()
        );
        let (a, b) = tokio::join!(
            retry_note(&pool, &entry.id, &revision, "owner"),
            retry_note(&pool, &entry.id, &revision, "owner")
        );
        assert_ne!(a.unwrap(), b.unwrap());
        let (status, attempts, max, last_error): (String, i64, i64, String) = sqlx::query_as(
            "SELECT status,attempts,max_attempts,last_error FROM effect_outbox WHERE id=?",
        )
        .bind(&entry.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (status.as_str(), attempts, max, last_error.as_str()),
            ("pending", 5, 6, "fixture lock")
        );
        crate::decisions_effects::drain_effect_outbox(&pool)
            .await
            .unwrap();
        let applied: bool = sqlx::query_scalar(
            "SELECT status='applied' AND attempts=6 FROM effect_outbox WHERE id=?",
        )
        .bind(&entry.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(applied);
        let notes: i64 = sqlx::query_scalar("SELECT count(*) FROM project_notes WHERE id=?")
            .bind(format!("decision-note:{}", decision.id))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(notes, 1);
        let principals: Vec<String> = sqlx::query_scalar("SELECT principal FROM decision_audit WHERE decision_id=? AND (outcome='approve' OR outcome LIKE 'effect_owner_retry_requested%fixture lock') ORDER BY seq").bind(&decision.id).fetch_all(&pool).await.unwrap();
        assert_eq!(principals, ["original-device", "owner"]);
        sqlx::query("UPDATE effect_outbox SET status='dead' WHERE id=?")
            .bind(&entry.id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(details(&pool).await.unwrap()[0].retry_revision.is_none());
    }
}
