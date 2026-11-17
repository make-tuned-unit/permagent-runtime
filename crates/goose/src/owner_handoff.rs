//! Owner hand-off goals: work the owner sends to the coding harness from a
//! product surface (today: a Grow action's Send) instead of from a chat.
//!
//! The owner's click, carried by the owner credential, is the same authority
//! that answers an `approve-roadmap` decision. It creates WORK and nothing
//! else: the goal minted here is native, so it can land only through the
//! owner's Approve and the independent review that follows it
//! (`native_owner_review`). Nothing in this module approves, completes or
//! lands anything.
//!
//! Provenance is made the same way a chat-created goal's is: a real owner
//! session whose budget task carries the brief as its contract, bound with
//! [`goal_attempts::bind_new_goal_tx`]. No downstream native check is
//! special-cased. The hand-off's own facts (who sent it, for which action,
//! against which verified repository state) are kept in
//! `owner_handoff_goals`.

use crate::cards;
use crate::config::GooseMode;
use crate::conversation::message::Message;
use crate::decisions;
use crate::goal_attempts;
use crate::goal_state::GoalAction;
use crate::goal_transition::{self, TransitionEffects};
use crate::session::{SessionManager, SessionType};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Row, Sqlite};
use std::path::PathBuf;

/// The only kind of hand-off that exists today.
pub const KIND_GROW_ACTION: &str = "grow_action";

/// Goal-card metadata key naming the hand-off a goal came from. Protected
/// (`goal_transition::PROTECTED_GOAL_METADATA_KEYS`); the table is the record.
pub const HANDOFF_METADATA_KEY: &str = "owner_handoff";

/// Card metadata key the roadmap path uses for the original task contract.
const TASK_CONTRACT_KEY: &str = "original_task_contract";

/// What a worker run is assumed to cost when checking that a review can
/// still be paid for afterwards. The five Grow test tasks of 2026-11-17
/// settled between $0.02 and $0.21.
pub const WORKER_ESTIMATE_USD: f64 = 0.25;

/// What the first independent-review call is assumed to hold. The app's
/// reviewer holds were computed at $0.10 to $0.47 for the first two rungs.
pub const REVIEW_RESERVE_USD: f64 = 0.50;

/// Shown when the worker route cannot be given an independent reviewer.
pub const SEND_WORKER_FAMILY_REMEDY: &str = "Work sent from here lands only after an \
     independent review by a model from a different family than the worker, and the app \
     cannot verify the model family of this route. Run goals on a built-in provider route, \
     then send this again";

/// Additive schema, created with the native execution journal.
pub(crate) async fn apply_schema(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS owner_handoff_goals (
            goal_id TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            action_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            requested_by TEXT NOT NULL CHECK (requested_by = 'jesse'),
            requested_principal TEXT NOT NULL,
            session_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            repository_root TEXT NOT NULL,
            base_commit TEXT NOT NULL,
            evidence_sha256 TEXT NOT NULL,
            brief_sha256 TEXT NOT NULL,
            contract_sha256 TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
            landed_commit TEXT,
            landed_at TEXT,
            released_at TEXT,
            released_reason TEXT
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS owner_handoff_goals_active
         ON owner_handoff_goals (kind, action_id) WHERE released_at IS NULL",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Everything a Send must have verified before it asks for a goal.
#[derive(Debug, Clone)]
pub struct HandoffRequest {
    /// The Grow action being sent.
    pub action_id: String,
    pub project_id: String,
    /// The credential that admitted the request: `master` or a device id.
    pub principal: String,
    pub title: String,
    /// The worker's brief, built by the server from stored action fields.
    pub brief: String,
    pub acceptance_criteria: Vec<String>,
    /// Verified by the hand-off check in the same request.
    pub repository_root: String,
    pub base_commit: String,
    /// Digest of the evidence the hand-off check accepted.
    pub evidence_sha256: String,
}

/// A hand-off goal as the owner sees it.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffGoal {
    pub goal_id: String,
    pub action_id: String,
    pub project_id: String,
    pub session_id: String,
    pub base_commit: String,
    pub contract_sha256: String,
    /// `triage`, `ready`, `in_progress`, `review`, `complete` or `failed`.
    pub goal_state: Option<String>,
    /// Set only by the landing itself.
    pub landed_commit: Option<String>,
    pub created_at: String,
    /// False when an earlier Send's goal was returned.
    pub created: bool,
}

/// Why a Send produced no goal.
#[derive(Debug)]
pub enum HandoffError {
    /// The owner can read and act on this.
    Refused(String),
    Internal(String),
}

impl std::fmt::Display for HandoffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) | Self::Internal(reason) => f.write_str(reason),
        }
    }
}

fn internal(error: impl std::fmt::Display) -> HandoffError {
    HandoffError::Internal(error.to_string())
}

/// SHA-256 of `text`, lower-case hex: the digest recorded for the brief and
/// for the evidence a Send was verified against.
pub fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Pure: a reason a goal sent now could not be reviewed later, if one is
/// knowable at Send time. A pre-check only: it places no hold and widens no
/// limit. `worker_route` is the provider and model a worker would run on.
pub fn send_precheck(worker_route: Option<(&str, &str)>, task_gate_usd: f64) -> Option<String> {
    if let Some((provider, model)) = worker_route {
        let known = crate::cost_router::reviewer_pick::known_physical_family_of(provider, model);
        if known.is_none() {
            return Some(format!(
                "{} (worker route {provider}/{model}). {SEND_WORKER_FAMILY_REMEDY}",
                crate::goal_candidates::WORKER_FAMILY_UNKNOWN
            ));
        }
    }
    let needed = WORKER_ESTIMATE_USD + REVIEW_RESERVE_USD;
    if task_gate_usd < needed {
        return Some(format!(
            "the task budget gate is ${task_gate_usd:.2}, below the ${needed:.2} this needs \
             (about ${WORKER_ESTIMATE_USD:.2} for the worker and ${REVIEW_RESERVE_USD:.2} held \
             for the first independent-review call), so the work could be done and then not \
             reviewed; raise the task budget gate before sending"
        ));
    }
    None
}

/// The current hand-off goal for an action, if any. A goal the owner
/// abandoned (cancelled, archived or deleted) is released here, which frees
/// the action to be sent again.
pub async fn goal_for_action(
    pool: &Pool<Sqlite>,
    action_id: &str,
) -> Result<Option<HandoffGoal>, String> {
    let row = sqlx::query(
        "SELECT h.goal_id, h.action_id, h.project_id, h.session_id, h.base_commit,
                h.contract_sha256, h.landed_commit, h.created_at,
                c.id AS card_id, c.archived_at AS archived_at,
                bc.state_binding AS goal_state
         FROM owner_handoff_goals h
         LEFT JOIN cards c ON c.id = h.goal_id
         LEFT JOIN board_columns bc ON bc.id = c.column_id
         WHERE h.kind = 'grow_action' AND h.action_id = ? AND h.released_at IS NULL",
    )
    .bind(action_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let Some(row) = row else {
        return Ok(None);
    };
    let goal_id: String = row.try_get("goal_id").map_err(|e| e.to_string())?;
    let card_id: Option<String> = row.try_get("card_id").map_err(|e| e.to_string())?;
    let archived_at: Option<String> = row.try_get("archived_at").map_err(|e| e.to_string())?;
    let goal_state: Option<String> = row.try_get("goal_state").map_err(|e| e.to_string())?;
    let abandoned = if card_id.is_none() {
        Some("goal deleted")
    } else if archived_at.is_some() {
        Some("goal archived")
    } else if goal_state.as_deref() == Some("cancelled") {
        Some("goal cancelled")
    } else {
        None
    };
    if let Some(reason) = abandoned {
        sqlx::query(
            "UPDATE owner_handoff_goals
             SET released_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'), released_reason = ?
             WHERE goal_id = ? AND released_at IS NULL",
        )
        .bind(reason)
        .bind(&goal_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
        return Ok(None);
    }
    Ok(Some(HandoffGoal {
        goal_id,
        action_id: row.try_get("action_id").map_err(|e| e.to_string())?,
        project_id: row.try_get("project_id").map_err(|e| e.to_string())?,
        session_id: row.try_get("session_id").map_err(|e| e.to_string())?,
        base_commit: row.try_get("base_commit").map_err(|e| e.to_string())?,
        contract_sha256: row.try_get("contract_sha256").map_err(|e| e.to_string())?,
        goal_state,
        landed_commit: row.try_get("landed_commit").map_err(|e| e.to_string())?,
        created_at: row.try_get("created_at").map_err(|e| e.to_string())?,
        created: false,
    }))
}

/// Record that a hand-off goal's candidate reached trunk. Called by the
/// native landing only (`decisions_effects::land_native_review_binding`),
/// after its transaction committed; a goal that is not a hand-off is a no-op.
pub(crate) async fn record_landing(
    pool: &Pool<Sqlite>,
    goal_id: &str,
    landed_commit: &str,
) -> Result<bool, String> {
    let done = sqlx::query(
        "UPDATE owner_handoff_goals
         SET landed_commit = ?, landed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE goal_id = ? AND landed_commit IS NULL AND released_at IS NULL",
    )
    .bind(landed_commit)
    .bind(goal_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(done.rows_affected() == 1)
}

async fn git_head(root: &str) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!head.is_empty()).then_some(head)
}

fn canonical(path: &str) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// Mint ONE native goal for an owner hand-off, or return the goal an earlier
/// Send of the same action created.
///
/// The single production caller is the owner-only Send route
/// (`goose-server` `routes/growth_actions.rs`); a source-guard test pins it.
/// The caller has already verified the repository evidence and built the
/// brief; this function re-checks the two facts it pins the goal to (the
/// project root and its HEAD) and refuses when they have moved.
pub async fn mint_owner_handoff_goal(
    manager: &SessionManager,
    pool: &Pool<Sqlite>,
    request: &HandoffRequest,
) -> Result<HandoffGoal, HandoffError> {
    let refused = |reason: &str| HandoffError::Refused(reason.to_string());
    if request.action_id.trim().is_empty() || request.principal.trim().is_empty() {
        return Err(internal("hand-off needs an action and a principal"));
    }
    let brief = request.brief.trim();
    if brief.is_empty() {
        return Err(refused("this action has no brief to send"));
    }
    if brief.len() > crate::session::session_manager::MAX_BUDGET_TASK_CONTRACT_BYTES {
        return Err(refused(
            "this action's brief is too large to send as one goal; nothing was truncated",
        ));
    }
    if let Some(existing) = goal_for_action(pool, &request.action_id)
        .await
        .map_err(internal)?
    {
        return Ok(existing);
    }

    let project = crate::projects::get_project_by_id_or_slug(pool, &request.project_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| refused("unknown project"))?;
    let configured = project.root_path.as_deref().and_then(canonical);
    let verified = canonical(&request.repository_root);
    if configured.is_none() || configured != verified {
        return Err(refused(
            "the project's repository root is not the one this action was verified against; \
             refresh Grow before sending",
        ));
    }
    if git_head(&request.repository_root).await.as_deref() != Some(request.base_commit.as_str()) {
        return Err(refused(
            "the repository has moved since this action was verified; refresh Grow before \
             sending",
        ));
    }

    cards::seed_goal_columns(pool, &project.id)
        .await
        .map_err(internal)?;
    let triage = cards::get_goal_column(pool, &project.id, "triage")
        .await
        .map_err(internal)?
        .ok_or_else(|| internal("Triage column not found"))?;

    // A real owner session whose budget task carries the brief: the same
    // origin a typed chat message gives a chat-created goal.
    let session = manager
        .create_session(
            PathBuf::from(&request.repository_root),
            format!("Grow hand-off: {}", project.name),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .map_err(internal)?;
    let message = Message::user().with_text(brief);
    manager
        .begin_budget_task_with_contract(&session.id, &message)
        .await
        .map_err(internal)?;
    let session = manager
        .get_session(&session.id, false)
        .await
        .map_err(internal)?;
    let task_id = crate::session::budget_task_id(&session.extension_data)
        .ok_or_else(|| internal("hand-off session has no budget task"))?;
    let contract =
        crate::agents::platform_extensions::orchestrator::owner_handoff_task_contract(&session)
            .map_err(internal)?;

    let mut meta = serde_json::Map::new();
    meta.insert("depends_on".to_string(), serde_json::json!([]));
    meta.insert("goal_state".to_string(), serde_json::json!("triage"));
    meta.insert("attempt_count".to_string(), serde_json::json!(0));
    meta.insert(
        "created_by_session_id".to_string(),
        serde_json::json!(session.id),
    );
    meta.insert("budget_task_id".to_string(), serde_json::json!(task_id));
    meta.insert(TASK_CONTRACT_KEY.to_string(), contract.clone());
    if !request.acceptance_criteria.is_empty() {
        meta.insert(
            "acceptance_criteria".to_string(),
            serde_json::json!(request.acceptance_criteria),
        );
    }
    meta.insert(
        crate::cost_router::hold_done::EXPECTS_CHANGE_METADATA_KEY.to_string(),
        serde_json::json!(true),
    );
    meta.insert(
        HANDOFF_METADATA_KEY.to_string(),
        serde_json::json!({ "kind": KIND_GROW_ACTION, "action_id": request.action_id }),
    );

    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(internal)?;
    // Two Sends racing: the loser returns the winner's goal.
    let taken: Option<String> = sqlx::query_scalar(
        "SELECT goal_id FROM owner_handoff_goals
         WHERE kind = 'grow_action' AND action_id = ? AND released_at IS NULL",
    )
    .bind(&request.action_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    if taken.is_some() {
        drop(tx);
        return goal_for_action(pool, &request.action_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| internal("hand-off goal disappeared while sending"));
    }
    let goal_id = cards::create_goal_card_in_tx(
        &mut tx,
        &project.id,
        request.title.trim(),
        brief,
        &triage.id,
        &serde_json::Value::Object(meta),
    )
    .await
    .map_err(internal)?;
    goal_attempts::bind_new_goal_tx(
        &mut tx,
        &goal_id,
        &project.id,
        Some(&task_id),
        Some(&session.id),
        Some(&contract),
    )
    .await
    .map_err(internal)?;
    let binding = sqlx::query(
        "SELECT authority, initial_git_head, contract_sha256
         FROM goal_execution_bindings WHERE goal_id = ?",
    )
    .bind(&goal_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(internal)?;
    let authority: String = binding.try_get("authority").map_err(internal)?;
    let bound_head: Option<String> = binding.try_get("initial_git_head").map_err(internal)?;
    let contract_sha256: Option<String> = binding.try_get("contract_sha256").map_err(internal)?;
    // Dropping the transaction rolls the card and its binding back.
    if authority != "native" {
        return Err(internal(
            "hand-off goal could not be given native provenance; nothing was created",
        ));
    }
    if bound_head.as_deref() != Some(request.base_commit.as_str()) {
        return Err(refused(
            "the repository moved while this was being sent; refresh Grow and send again",
        ));
    }
    let contract_sha256 =
        contract_sha256.ok_or_else(|| internal("native binding has no contract digest"))?;
    sqlx::query(
        "INSERT INTO owner_handoff_goals (goal_id, kind, action_id, project_id, requested_by,
            requested_principal, session_id, task_id, repository_root, base_commit,
            evidence_sha256, brief_sha256, contract_sha256)
         VALUES (?, 'grow_action', ?, ?, 'jesse', ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&goal_id)
    .bind(&request.action_id)
    .bind(&project.id)
    .bind(&request.principal)
    .bind(&session.id)
    .bind(&task_id)
    .bind(&request.repository_root)
    .bind(&request.base_commit)
    .bind(&request.evidence_sha256)
    .bind(sha256_hex(brief))
    .bind(&contract_sha256)
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    decisions::append_audit_tx(
        &mut tx,
        "none",
        Some(&goal_id),
        decisions::ACTOR_JESSE,
        0,
        "owner_handoff:send",
        Some(&request.evidence_sha256),
    )
    .await
    .map_err(internal)?;
    goal_transition::advance_goal_checked_in_tx(
        &mut tx,
        &goal_id,
        GoalAction::Ready,
        decisions::ACTOR_SYSTEM,
        None,
        TransitionEffects::default(),
    )
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    let mut goal = goal_for_action(pool, &request.action_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal("hand-off goal missing after commit"))?;
    goal.created = true;
    Ok(goal)
}

#[cfg(test)]
#[path = "owner_handoff_tests.rs"]
mod tests;
