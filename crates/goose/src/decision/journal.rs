use super::sites::DecisionEnvelope;
use super::{Answer, FallbackReason};
use chrono::{SecondsFormat, Utc};
use serde_json::Value;
use sqlx::{Pool, Row, Sqlite};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateRef(String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("state id must be 1–64 characters without whitespace or control characters")]
pub struct InvalidStateId;

impl StateRef {
    pub fn from_id(id: impl Into<String>) -> Result<Self, InvalidStateId> {
        let id = id.into();
        if id.is_empty()
            || id.chars().count() > 64
            || id.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(InvalidStateId);
        }
        Ok(Self(id))
    }

    pub fn hashed(state_text: &str) -> Self {
        use sha2::{Digest, Sha256};
        Self(hex::encode(Sha256::digest(state_text.as_bytes())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug)]
pub struct DecisionJournalEntry {
    pub site: String,
    pub question_version: String,
    pub state_ref: StateRef,
    pub backend: String,
    pub distribution: Vec<Answer>,
    pub acted: bool,
    pub fallback_reason: Option<FallbackReason>,
    pub latency_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecisionJournalRow {
    pub id: String,
    pub ts: String,
    pub site: String,
    pub question_version: String,
    pub state_ref: String,
    pub backend: String,
    pub distribution_json: String,
    pub acted: bool,
    pub fallback_reason: Option<String>,
    pub latency_ms: i64,
}

#[derive(Clone, Debug)]
pub struct DecisionJournal {
    pool: Arc<Pool<Sqlite>>,
    /// Set once the additive envelope columns are known to exist.
    envelope_ready: Arc<tokio::sync::OnceCell<()>>,
}

impl DecisionJournal {
    pub fn new(pool: Pool<Sqlite>) -> Self {
        Self {
            pool: Arc::new(pool),
            envelope_ready: Arc::new(tokio::sync::OnceCell::new()),
        }
    }

    /// Records one envelope with its join columns. Unlike `record`, errors are
    /// returned so a shadow caller can map them to `ShadowOutcome::Errored`;
    /// the caller must still never fail or reroute a task on them. The row is
    /// keyed by the unique `decision_id`, never by timestamp.
    pub async fn record_envelope(&self, envelope: &DecisionEnvelope) -> anyhow::Result<()> {
        if envelope.decision_id.is_empty() {
            anyhow::bail!("envelope has an empty decision_id");
        }
        self.ensure_envelope_columns().await?;
        let id = Uuid::now_v7().to_string();
        let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        // Fallback distributions are labelled by `is_fallback_distribution`.
        let distribution_json = serde_json::to_string(
            &envelope.shadow_distribution.clone().unwrap_or_default(),
        )?;
        let mapping_json = envelope
            .action_mapping
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let envelope_json = serde_json::to_string(envelope)?;
        sqlx::query(
            "INSERT INTO decision_journal (
                id, ts, site, question_version, state_ref, backend,
                distribution_json, acted, fallback_reason, latency_ms,
                decision_id, acting_action_id, action_mapping_json, outcome_ref,
                backend_checkpoint, is_fallback_distribution, envelope_json
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(ts)
        .bind(envelope.site.as_str())
        .bind(envelope.question_version.as_str())
        .bind(envelope.state_ref.as_str())
        .bind(envelope.backend.as_str())
        .bind(distribution_json)
        .bind(i64::from(envelope.acted))
        .bind(envelope.fallback_reason.as_deref())
        .bind(envelope.latency_ms.unwrap_or(0))
        .bind(envelope.decision_id.as_str())
        .bind(envelope.acting_action_id.as_str())
        .bind(mapping_json)
        .bind(envelope.outcome_ref.as_deref())
        .bind(envelope.backend_checkpoint.as_deref())
        .bind(i64::from(envelope.is_fallback_distribution))
        .bind(envelope_json)
        .execute(self.pool.as_ref())
        .await?;
        Ok(())
    }

    /// Fills `outcome_ref` for a decision after the fact. Returns whether a
    /// row matched.
    pub async fn set_outcome_ref(
        &self,
        decision_id: &str,
        outcome_ref: &str,
    ) -> anyhow::Result<bool> {
        self.ensure_envelope_columns().await?;
        let result =
            sqlx::query("UPDATE decision_journal SET outcome_ref = ? WHERE decision_id = ?")
                .bind(outcome_ref)
                .bind(decision_id)
                .execute(self.pool.as_ref())
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Reads one envelope back by its unique decision id.
    pub async fn envelope(&self, decision_id: &str) -> anyhow::Result<Option<DecisionEnvelope>> {
        self.ensure_envelope_columns().await?;
        let row = sqlx::query(
            "SELECT envelope_json, outcome_ref FROM decision_journal WHERE decision_id = ?",
        )
        .bind(decision_id)
        .fetch_optional(self.pool.as_ref())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let json: String = row.try_get("envelope_json")?;
        let mut envelope: DecisionEnvelope = serde_json::from_str(&json)?;
        let outcome_ref: Option<String> = row.try_get("outcome_ref")?;
        if outcome_ref.is_some() {
            envelope.outcome_ref = outcome_ref;
        }
        Ok(Some(envelope))
    }

    async fn ensure_envelope_columns(&self) -> anyhow::Result<()> {
        self.envelope_ready
            .get_or_try_init(|| apply_envelope_columns(self.pool.as_ref()))
            .await?;
        Ok(())
    }

    pub async fn record(&self, entry: &DecisionJournalEntry) {
        let id = Uuid::now_v7().to_string();
        let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let fallback_reason = entry.fallback_reason.as_ref().map(fallback_reason_code);
        let distribution_json = match serde_json::to_string(&entry.distribution) {
            Ok(json) => json,
            Err(error) => {
                tracing::warn!(
                    site = entry.site.as_str(),
                    error = %format!("{error:#}"),
                    "failed to serialize decision_journal distribution"
                );
                return;
            }
        };
        let result = sqlx::query(
            "INSERT INTO decision_journal (
                id, ts, site, question_version, state_ref, backend,
                distribution_json, acted, fallback_reason, latency_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(ts)
        .bind(entry.site.as_str())
        .bind(entry.question_version.as_str())
        .bind(entry.state_ref.as_str())
        .bind(entry.backend.as_str())
        .bind(distribution_json)
        .bind(i64::from(entry.acted))
        .bind(fallback_reason)
        .bind(entry.latency_ms)
        .execute(self.pool.as_ref())
        .await;
        if let Err(error) = result {
            tracing::warn!(
                site = entry.site.as_str(),
                error = %format!("{error:#}"),
                "failed to persist decision_journal entry"
            );
        }
    }

    pub async fn recent(&self, site: &str, limit: i64) -> anyhow::Result<Vec<DecisionJournalRow>> {
        let rows = sqlx::query(
            "SELECT id, ts, site, question_version, state_ref, backend,
                    distribution_json, acted, fallback_reason, latency_ms
             FROM decision_journal
             WHERE site = ?
             ORDER BY ts DESC, id DESC
             LIMIT ?",
        )
        .bind(site)
        .bind(limit)
        .fetch_all(self.pool.as_ref())
        .await?;

        rows.into_iter()
            .map(|row| -> anyhow::Result<DecisionJournalRow> {
                let distribution_json: String = row.try_get("distribution_json")?;
                let _: Value = serde_json::from_str(&distribution_json)?;
                Ok(DecisionJournalRow {
                    id: row.try_get("id")?,
                    ts: row.try_get("ts")?,
                    site: row.try_get("site")?,
                    question_version: row.try_get("question_version")?,
                    state_ref: row.try_get("state_ref")?,
                    backend: row.try_get("backend")?,
                    distribution_json,
                    acted: row.try_get::<i64, _>("acted")? != 0,
                    fallback_reason: row.try_get("fallback_reason")?,
                    latency_ms: row.try_get("latency_ms")?,
                })
            })
            .collect()
    }
}

pub fn fallback_reason_code(reason: &FallbackReason) -> String {
    match reason {
        FallbackReason::BudgetRefused(super::BudgetRefusal::NoTaskIdentity) => {
            "budget_refused:no_task_identity".to_string()
        }
        FallbackReason::BudgetRefused(super::BudgetRefusal::CeilingExhausted { .. }) => {
            "budget_refused:ceiling_exhausted".to_string()
        }
        FallbackReason::PrimaryAbsent => "primary_absent".to_string(),
        FallbackReason::Auth => "auth".to_string(),
        FallbackReason::Validation(_) => "validation".to_string(),
        FallbackReason::RateLimited => "rate_limited".to_string(),
        FallbackReason::RateLimitedLocally => "rate_limited_locally".to_string(),
        FallbackReason::PrimaryFailed(_) => "primary_failed".to_string(),
    }
}

/// Additive, idempotent migration: adds the envelope join columns and a
/// partial unique index on `decision_id`. Existing rows and `record` are
/// untouched; legacy rows keep NULL join columns and `is_fallback_distribution`
/// 0. Called lazily by the envelope methods so it needs no schema-version bump;
/// the schema owner may also call it from `apply_decision_journal_schema`.
pub async fn apply_envelope_columns(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    const COLUMNS: [(&str, &str); 7] = [
        ("decision_id", "TEXT"),
        ("acting_action_id", "TEXT"),
        ("action_mapping_json", "TEXT"),
        ("outcome_ref", "TEXT"),
        ("backend_checkpoint", "TEXT"),
        ("is_fallback_distribution", "INTEGER NOT NULL DEFAULT 0"),
        ("envelope_json", "TEXT"),
    ];
    let existing: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('decision_journal')")
            .fetch_all(pool)
            .await?;
    for (name, ty) in COLUMNS {
        if !existing.iter().any(|c| c == name) {
            // column names and types come from the COLUMNS constant above, never from input
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "ALTER TABLE decision_journal ADD COLUMN {name} {ty}"
            )))
                .execute(pool)
                .await?;
        }
    }
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_decision_journal_decision_id
         ON decision_journal(decision_id) WHERE decision_id IS NOT NULL",
    )
    .execute(pool)
    .await?;
    Ok(())
}
