//! Native goal execution identities. Card metadata is a display projection,
//! never authority for this journal. Existing goals are not backfilled.
use anyhow::{anyhow, bail, Result};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Row, Sqlite, Transaction};
use std::path::Path;

/// Trusted native dispatch input; not deserializable from tool/HTTP arguments.
#[derive(Debug, Clone)]
pub struct ClaimInput {
    pub(crate) claim_id: String,
    pub(crate) lifecycle_id: String,
    pub(crate) worker_key: String,
    pub(crate) execution_root: Option<String>,
    pub(crate) input_head: Option<String>,
}

/// Engine start capability issued only after the atomic native claim.
#[derive(Clone)]
pub struct StartPermit {
    pub(crate) pool: Pool<Sqlite>,
    pub(crate) goal_id: String,
    pub(crate) claim_id: String,
}

pub(crate) async fn apply_schema(pool: &Pool<Sqlite>) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS goal_execution_bindings (
        goal_id TEXT PRIMARY KEY REFERENCES cards(id), project_id TEXT NOT NULL,
        task_id TEXT, coordinator_session_id TEXT, contract_json TEXT,
        contract_sha256 TEXT, authority TEXT NOT NULL, canonical_root TEXT, initial_git_head TEXT, root_status TEXT NOT NULL DEFAULT 'absent',
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')))",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS goal_attempts (
        attempt_id TEXT PRIMARY KEY, goal_id TEXT NOT NULL REFERENCES goal_execution_bindings(goal_id),
        ordinal INTEGER NOT NULL, claim_id TEXT NOT NULL UNIQUE, lifecycle_id TEXT NOT NULL,
        worker_key TEXT NOT NULL, execution_root TEXT, input_head TEXT,
        worker_session_id TEXT UNIQUE, worktree_path TEXT, process_id INTEGER,
        execution_state TEXT NOT NULL CHECK(execution_state IN ('claimed','prepared','started','spawn_failed','succeeded','failed','cancelled','lost')),
        claimed_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
        started_at TEXT, finalized_at TEXT, ended_at TEXT, terminal_reason TEXT,
        UNIQUE(goal_id, ordinal))").execute(pool).await?;
    crate::goal_candidates::apply_schema(pool).await?;
    crate::goal_recovery::apply_schema(pool).await?;
    // CLI activity is read frequently on Home. Index only journaled launches,
    // after the recovery migration has added execution_kind to older databases.
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_goal_attempts_cli_starts
         ON goal_attempts(worker_key, started_at)
         WHERE execution_kind='external' AND process_id > 0
           AND started_at IS NOT NULL AND finalized_at IS NOT NULL",
    )
    .execute(pool)
    .await?;
    crate::native_provider_calls::apply_schema(pool).await?;
    crate::native_owner_review::apply_schema(pool).await?;
    crate::owner_handoff::apply_schema(pool).await?;
    Ok(())
}

/// The orchestrator supplies a *derived* contract (`text`, `source`,
/// `session_id`, `budget_task_id`, ...) while the session stores the raw
/// native one (`task_id`, `source_message_id`, `text`), so whole-object
/// equality can never hold. Compare only what the guard protects: the exact
/// task text, the originating message and the task identity.
fn contract_matches_native(supplied: &serde_json::Value, native: &serde_json::Value) -> bool {
    if supplied.get("text") != native.get("text") {
        return false;
    }
    for (supplied_key, native_key) in [
        ("source_message_id", "source_message_id"),
        ("budget_task_id", "task_id"),
        ("task_id", "task_id"),
    ] {
        match supplied.get(supplied_key).filter(|v| !v.is_null()) {
            Some(value) if Some(value) != native.get(native_key) => return false,
            _ => {}
        }
    }
    true
}

/// Only called while materializing a newly approved native goal. Missing
/// source evidence stays explicitly unverified, including non-coding goals.
pub(crate) async fn bind_new_goal_tx(
    tx: &mut Transaction<'_, Sqlite>,
    goal_id: &str,
    project_id: &str,
    task_id: Option<&str>,
    coordinator: Option<&str>,
    contract: Option<&serde_json::Value>,
) -> Result<()> {
    let source = if let Some(coordinator) = coordinator {
        sqlx::query("SELECT extension_data,working_dir FROM sessions WHERE id=?")
            .bind(coordinator)
            .fetch_optional(&mut **tx)
            .await?
    } else {
        None
    };
    let source_data: Option<crate::session::ExtensionData> = source
        .as_ref()
        .map(|row| row.try_get::<Option<String>, _>("extension_data"))
        .transpose()?
        .flatten()
        .map(|s| serde_json::from_str(&s))
        .transpose()?;
    let native_task = source_data
        .as_ref()
        .and_then(crate::session::budget_task_id);
    let native_contract = source_data
        .as_ref()
        .and_then(crate::session::session_manager::budget_task_contract);
    if native_task.is_some() && native_task.as_deref() != task_id {
        bail!("Native task identity differs from roadmap binding");
    }
    if let (Some(supplied), Some(native)) = (contract, native_contract) {
        if !contract_matches_native(supplied, native) {
            bail!("Original contract differs from native task origin");
        }
    }
    let session_root = source
        .as_ref()
        .and_then(|r| r.try_get::<String, _>("working_dir").ok());
    insert_original_binding_tx(
        tx,
        goal_id,
        project_id,
        native_task.as_deref(),
        coordinator,
        native_contract,
        session_root.as_deref(),
    )
    .await
}

/// Both callers own the transaction that created the goal. A session supplies
/// its recorded task origin; a passive advisory supplies the system's bounded
/// original task and uses its new goal ID as the standalone worker budget.
pub(crate) async fn insert_original_binding_tx(
    tx: &mut Transaction<'_, Sqlite>,
    goal_id: &str,
    project_id: &str,
    native_task: Option<&str>,
    coordinator: Option<&str>,
    native_contract: Option<&serde_json::Value>,
    session_root: Option<&str>,
) -> Result<()> {
    insert_original_binding_tx_with_head(
        tx,
        goal_id,
        project_id,
        native_task,
        coordinator,
        native_contract,
        session_root,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_original_binding_tx_with_head(
    tx: &mut Transaction<'_, Sqlite>,
    goal_id: &str,
    project_id: &str,
    native_task: Option<&str>,
    coordinator: Option<&str>,
    native_contract: Option<&serde_json::Value>,
    session_root: Option<&str>,
    pinned_head: Option<&str>,
) -> Result<()> {
    let known = native_task.is_some()
        && native_contract
            .and_then(|v| v.get("text"))
            .and_then(|v| v.as_str())
            .is_some_and(|text| {
                !text.trim().is_empty()
                    && text.len() <= crate::session::session_manager::MAX_BUDGET_TASK_CONTRACT_BYTES
            });
    let exact = native_contract.map(serde_json::to_string).transpose()?;
    let digest = exact
        .as_ref()
        .map(|s| hex::encode(Sha256::digest(s.as_bytes())));
    let project_root: Option<String> =
        sqlx::query_scalar("SELECT root_path FROM projects WHERE id=?")
            .bind(project_id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    let selected_root = project_root.or_else(|| session_root.map(str::to_owned));
    let root = selected_root
        .as_ref()
        .and_then(|r| std::fs::canonicalize(r).ok())
        .map(|p| p.to_string_lossy().into_owned());
    let root_status = match (&selected_root, &root) {
        (None, _) => "absent",
        (_, Some(_)) => "resolved",
        _ => "invalid",
    };
    let head = if let Some(pinned) = pinned_head {
        Some(pinned.to_owned())
    } else if let Some(root) = root.as_ref() {
        tokio::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "HEAD"])
            .output()
            .await
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    } else {
        None
    };
    sqlx::query("INSERT INTO goal_execution_bindings
        (goal_id,project_id,task_id,coordinator_session_id,contract_json,contract_sha256,authority,canonical_root,initial_git_head,root_status)
        VALUES (?,?,?,?,?,?,?,?,?,?)")
        .bind(goal_id).bind(project_id).bind(native_task).bind(coordinator).bind(exact).bind(digest)
        .bind(if known { "native" } else { "unverified" }).bind(root).bind(head).bind(root_status).execute(&mut **tx).await?;
    Ok(())
}

/// Only the passive-import creation transaction issues this standalone task.
pub async fn passive_advisory_task(pool: &Pool<Sqlite>, goal: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT task_id FROM goal_execution_bindings WHERE goal_id=? AND task_id=goal_id
         AND authority='native' AND json_extract(contract_json,'$.source')='owner_selected_passive_advisory'",
    ).bind(goal).fetch_optional(pool).await?)
}

/// What an owner-approved project-code goal may change: any file in its
/// project. Creation records it in the contract and as the card's
/// `declared_paths`, which verification grades the diff against. Without it
/// the verdict can never be better than uncertain, and Approve needs a pass.
pub const OWNER_CODE_DECLARED_PATHS: [&str; 1] = ["**"];

/// Only the owner-approved project-code creation boundary issues this standalone task.
pub async fn owner_project_code_task(pool: &Pool<Sqlite>, goal: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(OWNER_PROJECT_CODE_TASK_SQL)
        .bind(goal)
        .fetch_optional(pool)
        .await?)
}

/// Same lookup on an open transaction, for writers that must decide under
/// their own write lock.
pub(crate) async fn owner_project_code_task_in_tx(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    goal: &str,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(OWNER_PROJECT_CODE_TASK_SQL)
        .bind(goal)
        .fetch_optional(&mut **tx)
        .await?)
}

const OWNER_PROJECT_CODE_TASK_SQL: &str =
    "SELECT task_id FROM goal_execution_bindings WHERE goal_id=? AND task_id=goal_id
     AND authority='native' AND json_extract(contract_json,'$.source')='owner_approved_project_code'";

/// Verify an owner-approved project-code goal card against its immutable
/// creation-time contract before dispatching any paid route.
pub async fn check_owner_project_code_card(
    pool: &Pool<Sqlite>,
    card: &crate::cards::Card,
) -> Result<()> {
    check_owner_project_code_scope(pool, &card.id, &card.project_id, Some(card)).await
}

/// Card-metadata half of the owner project-code projection check, shared by
/// the claim-time and landing-time guards so they cannot drift apart.
/// `acceptance_criteria` must be missing/null (empty) or an array equal to the
/// contract's. `declared_paths` must equal the contract's exactly.
/// `original_task_contract` may be absent; when present it must be an object
/// whose `text` equals the contract's `text`. Any other shape fails.
pub(crate) fn owner_code_card_metadata_matches(
    contract: &serde_json::Value,
    meta: &serde_json::Value,
) -> bool {
    use serde_json::Value;
    fn criteria(v: Option<&Value>) -> Option<&[Value]> {
        match v {
            None | Some(Value::Null) => Some(&[]),
            Some(Value::Array(a)) => Some(a.as_slice()),
            Some(_) => None,
        }
    }
    let (Some(expected), Some(actual)) = (
        criteria(contract.get("acceptance_criteria")),
        criteria(meta.get("acceptance_criteria")),
    ) else {
        return false;
    };
    if expected != actual || contract.get("declared_paths") != meta.get("declared_paths") {
        return false;
    }
    match meta.get("original_task_contract") {
        None => true,
        Some(Value::Object(record)) => {
            let text = record.get("text").and_then(Value::as_str);
            text.is_some() && text == contract.get("text").and_then(Value::as_str)
        }
        Some(_) => false,
    }
}

async fn check_owner_project_code_scope<'e>(
    executor: impl sqlx::Executor<'e, Database = Sqlite>,
    goal: &str,
    project: &str,
    snapshot: Option<&crate::cards::Card>,
) -> Result<()> {
    use serde_json::Value;
    let row = sqlx::query(
        "SELECT b.contract_json, b.contract_sha256, b.canonical_root, b.initial_git_head,
                b.coordinator_session_id, p.status AS project_status, p.root_path,
                c.project_id AS card_project, c.title, c.description, c.metadata_json, c.archived_at
         FROM goal_execution_bindings b
         JOIN projects p ON p.id=b.project_id
         JOIN cards c ON c.id=b.goal_id AND c.card_type='goal'
         WHERE b.goal_id=? AND b.project_id=? AND b.task_id=b.goal_id AND b.authority='native'",
    )
    .bind(goal)
    .bind(project)
    .fetch_optional(executor)
    .await?
    .ok_or_else(|| anyhow!("Owner project-code binding is missing"))?;

    let raw_contract: String = row.try_get("contract_json")?;
    let sha: String = row.try_get("contract_sha256")?;
    if hex::encode(Sha256::digest(raw_contract.as_bytes())) != sha {
        bail!("Owner project-code contract digest mismatch");
    }
    if row
        .try_get::<Option<String>, _>("coordinator_session_id")?
        .is_some()
    {
        bail!("Owner project-code binding carries an unexpected coordinator session");
    }
    let contract: Value = serde_json::from_str(&raw_contract)?;
    let bound_root: String = row
        .try_get::<Option<String>, _>("canonical_root")?
        .ok_or_else(|| anyhow!("Owner project-code goal has no frozen root"))?;
    let initial_head: String = row
        .try_get::<Option<String>, _>("initial_git_head")?
        .ok_or_else(|| anyhow!("Owner project-code goal has no pinned base revision"))?;
    let project_status: String = row.try_get("project_status")?;
    if project_status != "active" {
        bail!("Project is no longer active for this owner project-code contract");
    }
    let live_root = row
        .try_get::<Option<String>, _>("root_path")?
        .and_then(|r| std::fs::canonicalize(r).ok())
        .map(|p| p.to_string_lossy().into_owned());
    if live_root.as_deref() != Some(bound_root.as_str()) {
        bail!("Project root changed after the owner project-code contract was created");
    }
    if row.try_get::<Option<String>, _>("archived_at")?.is_some()
        || row.try_get::<String, _>("card_project")? != project
    {
        bail!("Owner project-code goal card is archived or moved");
    }
    let live_title: String = row.try_get("title")?;
    let live_desc: String = row.try_get("description")?;
    let live_meta: Value = serde_json::from_str(&row.try_get::<String, _>("metadata_json")?)?;
    let check_projection = |title: &str, desc: &str, meta: &Value| -> Result<()> {
        if contract["source"] != "owner_approved_project_code"
            || contract["task_id"].as_str() != Some(goal)
            || contract["project_id"].as_str() != Some(project)
            || contract["canonical_root"].as_str() != Some(bound_root.as_str())
            || contract["base_revision"].as_str() != Some(initial_head.as_str())
            || contract["title"].as_str() != Some(title)
            || contract["text"].as_str() != Some(desc)
            || !owner_code_card_metadata_matches(&contract, meta)
        {
            bail!("Owner project-code goal changed after creation and cannot be dispatched");
        }
        Ok(())
    };
    check_projection(&live_title, &live_desc, &live_meta)?;
    if let Some(card) = snapshot {
        if card.project_id != project {
            bail!("Owner project-code snapshot project mismatch");
        }
        check_projection(&card.title, &card.description, &card.metadata_json)?;
    }
    Ok(())
}

/// The attempt owns its worktree. An ended attempt cannot reuse this client.
pub(crate) async fn passive_file_scope(
    pool: &Pool<Sqlite>,
    session: &str,
) -> Result<Option<(std::path::PathBuf, String)>> {
    let row = sqlx::query(
        "SELECT a.worktree_path, a.execution_state, a.execution_kind,
            json_extract(b.contract_json,'$.manifest') AS manifest
        FROM goal_attempts a JOIN goal_execution_bindings b ON b.goal_id=a.goal_id
        WHERE a.worker_session_id=? AND b.authority='native' AND b.task_id=b.goal_id
          AND json_extract(b.contract_json,'$.source')='owner_selected_passive_advisory'",
    )
    .bind(session)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    if row.try_get::<String, _>("execution_state")? != "started"
        || row.try_get::<String, _>("execution_kind")? != "internal"
    {
        bail!("This passive advisory attempt is not a running native worker");
    }
    Ok(Some((
        row.try_get::<String, _>("worktree_path")?.into(),
        row.try_get("manifest")?,
    )))
}

/// The dispatcher assembles the worker's instructions before it opens the
/// claim transaction. Compare that exact snapshot as well as the live row
/// during the claim. A stale or subsequently edited card must not broaden
/// the original assignment. Normal roadmap goals never use this path.
pub async fn check_passive_card(pool: &Pool<Sqlite>, card: &crate::cards::Card) -> Result<()> {
    check_passive_scope(pool, &card.id, &card.project_id, Some(card)).await?;
    Ok(())
}

async fn check_passive_scope<'e>(
    executor: impl sqlx::Executor<'e, Database = Sqlite>,
    goal: &str,
    project: &str,
    snapshot: Option<&crate::cards::Card>,
) -> Result<usize> {
    use crate::security_autopatch as sa;
    use serde_json::Value;

    let row = sqlx::query(
        "SELECT b.contract_json, b.contract_sha256, b.canonical_root, p.root_path,
                COALESCE(NULLIF(p.metadata_json,''),'{}') AS policy,
                c.title, c.description, c.metadata_json
         FROM goal_execution_bindings b
         JOIN projects p ON p.id=b.project_id
         JOIN cards c ON c.id=b.goal_id AND c.project_id=b.project_id
         WHERE b.goal_id=? AND b.project_id=? AND b.task_id=b.goal_id
           AND b.authority='native' AND b.coordinator_session_id IS NULL
           AND json_extract(b.contract_json,'$.source')='owner_selected_passive_advisory'
           AND p.status='active' AND c.card_type='goal' AND c.archived_at IS NULL",
    )
    .bind(goal)
    .bind(project)
    .fetch_one(executor)
    .await?;
    let root: String = row.try_get("root_path")?;
    let bound: &str = row.try_get("canonical_root")?;
    if std::fs::canonicalize(root)? != Path::new(bound) {
        bail!("The project root changed after the advisory was approved");
    }
    let raw: &str = row.try_get("contract_json")?;
    if row.try_get::<&str, _>("contract_sha256")? != hex::encode(Sha256::digest(raw.as_bytes())) {
        bail!("The original advisory assignment cannot be confirmed");
    }
    let contract: Value = serde_json::from_str(raw)?;
    let title: &str = row.try_get("title")?;
    let text: &str = row.try_get("description")?;
    let metadata: Value = serde_json::from_str(row.try_get("metadata_json")?)?;
    // A planner contract, when present, is also sent to the worker and the
    // reviewer. A standalone task cannot acquire a second assignment there.
    let matches_task = |meta: &Value| {
        meta["acceptance_criteria"] == contract["acceptance_criteria"]
            && meta
                .get("original_task_contract")
                .is_none_or(|record| record["text"] == contract["text"])
    };
    if contract["task_id"] != goal
        || contract["text"] != text
        || contract
            .get("title")
            .is_some_and(|original| original != title)
        || !contract["acceptance_criteria"].is_array()
        || !matches_task(&metadata)
        || snapshot.is_some_and(|c| {
            c.title != title || c.description != text || !matches_task(&c.metadata_json)
        })
    {
        bail!("The advisory task changed. Restore the approved scope before dispatch");
    }

    // Prior versions recorded severity in the frozen, system-generated text.
    // Do not infer it from an editable field or reject a valid earlier import.
    let severity = contract["severity"]
        .as_str()
        .or_else(|| {
            text.lines()
                .find_map(|line| line.strip_prefix("Severity: "))
        })
        .ok_or_else(|| anyhow!("The advisory severity cannot be confirmed"))?;
    if let Some(data) = metadata.get(sa::META_KEY) {
        if contract["finding_id"] != data["finding_id"] || data["severity"] != severity {
            bail!("Advisory metadata differs from the original finding");
        }
        // Earlier contracts omitted the title. The protected Guard state
        // still carries the normalized original title on completed imports.
        if contract.get("title").is_none() {
            if let Some(original) = data["title"].as_str() {
                let finding = sa::FindingInput {
                    title: original.into(),
                    ..Default::default()
                };
                if sa::goal_title(&finding).trim() != title {
                    bail!("The advisory title changed after approval");
                }
            }
        }
    }
    let policy: Value = serde_json::from_str(row.try_get("policy")?)?;
    let settings = sa::Settings::from_project_meta(&policy);
    if !settings.enabled
        || settings.excluded
        || sa::severity_rank(severity) < sa::severity_rank(&settings.min_severity)
        || contract
            .get("max_files")
            .is_some_and(|n| n.as_u64() != Some(settings.max_files as u64))
        || contract
            .get("max_lines")
            .is_some_and(|n| n.as_u64() != Some(settings.max_lines as u64))
    {
        bail!("Current project settings do not authorize this advisory assignment");
    }
    Ok(settings.max_in_flight)
}

/// The writer lock is held until the caller moves this goal to In Progress.
/// The selection-time capacity snapshot can be stale by the time a worker
/// claims a card. Never turn a failed count into an available slot.
async fn reserve_passive_slot(
    tx: &mut Transaction<'_, Sqlite>,
    project_id: &str,
    per_project: usize,
    global: usize,
) -> Result<()> {
    let (here, all): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(CASE WHEN c.project_id=? THEN 1 END), COUNT(*)
         FROM cards c WHERE c.card_type='goal' AND c.archived_at IS NULL
           AND json_extract(c.metadata_json,'$.goal_state')='in_progress'
           AND (c.metadata_json LIKE '%\"security_fix\"%' OR EXISTS (
               SELECT 1 FROM goal_execution_bindings b
               WHERE b.goal_id=c.id AND b.task_id=b.goal_id AND b.authority='native'
               AND json_extract(b.contract_json,'$.source')='owner_selected_passive_advisory'
           ))",
    )
    .bind(project_id)
    .fetch_one(&mut **tx)
    .await?;
    if crate::security_autopatch::free_slots(per_project, global, here.try_into()?, all.try_into()?)
        == 0
    {
        bail!("No dependency fix slots are free. This goal stays ready");
    }
    Ok(())
}

pub(crate) async fn claim_tx(
    tx: &mut Transaction<'_, Sqlite>,
    goal_id: &str,
    project_id: &str,
    input: &ClaimInput,
) -> Result<()> {
    // Record legacy execution without manufacturing original task authority.
    sqlx::query(
        "INSERT OR IGNORE INTO goal_execution_bindings
        (goal_id,project_id,authority) VALUES (?,?,'legacy_unverified')",
    )
    .bind(goal_id)
    .bind(project_id)
    .execute(&mut **tx)
    .await?;
    let (binding_project, root_status, bound_root, passive, owner_code): (
        String,
        String,
        Option<String>,
        bool,
        bool,
    ) = sqlx::query_as(
        "SELECT project_id, root_status, canonical_root,
            CASE WHEN task_id=goal_id AND authority='native'
            THEN COALESCE(json_extract(contract_json,'$.source')='owner_selected_passive_advisory',0)
            ELSE 0 END,
            CASE WHEN task_id=goal_id AND authority='native'
            THEN COALESCE(json_extract(contract_json,'$.source')='owner_approved_project_code',0)
            ELSE 0 END
         FROM goal_execution_bindings WHERE goal_id=?",
    )
    .bind(goal_id)
    .fetch_one(&mut **tx)
    .await?;
    if binding_project != project_id {
        bail!("Goal journal project mismatch");
    }
    if root_status == "invalid" {
        bail!("Selected native execution root could not be resolved");
    }
    if passive {
        let cap = check_passive_scope(&mut **tx, goal_id, project_id, None).await?;
        reserve_passive_slot(tx, project_id, cap, crate::security_autopatch::global_cap()).await?;
    } else if owner_code {
        check_owner_project_code_scope(&mut **tx, goal_id, project_id, None).await?;
    }
    if bound_root
        .as_ref()
        .is_some_and(|root| input.execution_root.as_ref() != Some(root))
    {
        bail!("Native execution root differs from frozen goal root");
    }
    let baseline = if let Some(root) = input.execution_root.as_ref() {
        crate::goal_candidates::dispatch_baseline_tx(tx, goal_id, Path::new(root)).await?
    } else {
        None
    };
    let (parent, baseline_authority) = if let Some((native_head, parent)) = baseline {
        if input.input_head != native_head {
            bail!("Dispatch baseline differs from native observed input");
        }
        (parent, "native")
    } else {
        let native_no_root:i64=sqlx::query_scalar("SELECT COUNT(*) FROM goal_execution_bindings WHERE goal_id=? AND authority='native' AND root_status='absent'")
            .bind(goal_id).fetch_one(&mut **tx).await?;
        if native_no_root == 1 && input.execution_root.is_none() && input.input_head.is_none() {
            (None, "native")
        } else {
            (None, "unverified")
        }
    };
    let ordinal: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(ordinal),0)+1 FROM goal_attempts WHERE goal_id=?")
            .bind(goal_id)
            .fetch_one(&mut **tx)
            .await?;
    sqlx::query("INSERT INTO goal_attempts
        (attempt_id,goal_id,ordinal,claim_id,lifecycle_id,worker_key,execution_root,input_head,parent_candidate_attempt_id,baseline_authority,owner_process_id,execution_state)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,'claimed')")
        .bind(uuid::Uuid::now_v7().to_string()).bind(goal_id).bind(ordinal).bind(&input.claim_id)
        .bind(&input.lifecycle_id).bind(&input.worker_key).bind(&input.execution_root).bind(&input.input_head).bind(parent).bind(baseline_authority).bind(i64::from(std::process::id()))
        .execute(&mut **tx).await?;
    Ok(())
}

impl StartPermit {
    /// Actual start gate: engine awaits this before entering its provider loop
    /// or spawning an external child. No model/configured route is inferred.
    pub(crate) async fn start(&self) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let changed = sqlx::query("UPDATE goal_attempts SET execution_state='started', started_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
            WHERE goal_id=? AND claim_id=? AND execution_state='prepared' AND finalized_at IS NOT NULL
            AND EXISTS (SELECT 1 FROM cards c JOIN board_columns bc ON bc.id=c.column_id
                WHERE c.id=goal_attempts.goal_id AND json_extract(c.metadata_json,'$.dispatch_claim_id')=? AND bc.state_binding='in_progress')")
            .bind(&self.goal_id).bind(&self.claim_id).bind(&self.claim_id).execute(&mut *tx).await?.rows_affected();
        if changed != 1 {
            bail!("Worker cannot start before native finalization or after losing its claim");
        }
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn mark_provider_accounting(&self, session: &str) -> Result<()> {
        let changed=sqlx::query("UPDATE goal_attempts SET accounting_authority=?,execution_kind='internal' WHERE goal_id=? AND claim_id=? AND worker_session_id=? AND execution_state='prepared' AND (execution_kind IS NULL OR execution_kind='internal')")
            .bind(crate::native_provider_calls::COVERAGE_VERSION).bind(&self.goal_id).bind(&self.claim_id).bind(session).execute(&self.pool).await?.rows_affected();
        if changed != 1 {
            bail!("Provider accounting cannot bind a different native worker");
        }
        Ok(())
    }

    pub(crate) async fn mark_external_execution(&self, session: &str) -> Result<()> {
        let changed=sqlx::query("UPDATE goal_attempts SET execution_kind='external' WHERE goal_id=? AND claim_id=? AND worker_session_id=? AND execution_state='prepared' AND (execution_kind IS NULL OR execution_kind='external')")
            .bind(&self.goal_id).bind(&self.claim_id).bind(session).execute(&self.pool).await?.rows_affected();
        if changed != 1 {
            bail!("External execution cannot bind a different prepared worker");
        }
        Ok(())
    }

    pub(crate) async fn prepare_worker(
        &self,
        session: &str,
        worktree: &Path,
        task: Option<&str>,
    ) -> Result<()> {
        let path = std::fs::canonicalize(worktree)?
            .to_string_lossy()
            .into_owned();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query("SELECT a.execution_state,a.worker_session_id,a.execution_root,a.input_head,b.task_id,
            json_extract(c.metadata_json,'$.dispatch_claim_id') AS active_claim,
            bc.state_binding FROM goal_attempts a JOIN goal_execution_bindings b ON b.goal_id=a.goal_id
            JOIN cards c ON c.id=a.goal_id JOIN board_columns bc ON bc.id=c.column_id
            WHERE a.goal_id=? AND a.claim_id=?")
            .bind(&self.goal_id).bind(&self.claim_id).fetch_optional(&mut *tx).await?
            .ok_or_else(|| anyhow!("No native attempt claim exists"))?;
        if row.try_get::<Option<String>, _>("active_claim")?.as_deref() != Some(&self.claim_id)
            || row
                .try_get::<Option<String>, _>("state_binding")?
                .as_deref()
                != Some("in_progress")
        {
            bail!("Native claim no longer owns this goal");
        }
        let root: Option<String> = row.try_get("execution_root")?;
        if let Some(root) = root {
            let root = std::path::PathBuf::from(root);
            let expected = if row.try_get::<Option<String>, _>("input_head")?.is_some() {
                root.parent()
                    .ok_or_else(|| anyhow!("Git goal has no worktree parent"))?
                    .join(".permagent-goal-worktrees")
                    .join(session)
            } else {
                root
            };
            if std::fs::canonicalize(expected)?.to_string_lossy() != path {
                bail!("Prepared worker root does not match native claim");
            }
        }
        crate::goal_candidates::validate_prepared_head(
            Path::new(&path),
            row.try_get::<Option<String>, _>("input_head")?.as_deref(),
        )
        .await?;
        let bound_task: Option<String> = row.try_get("task_id")?;
        if bound_task.as_deref().is_some_and(|t| Some(t) != task) {
            bail!("Native worker task mismatch");
        }
        if row.try_get::<String, _>("execution_state")? != "claimed" {
            bail!("Native attempt already prepared or ended");
        }
        sqlx::query("UPDATE goal_attempts SET worker_session_id=?,worktree_path=?,execution_state='prepared' WHERE goal_id=? AND claim_id=? AND execution_state='claimed'")
            .bind(session).bind(path).bind(&self.goal_id).bind(&self.claim_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(crate) async fn finalize_tx(
    tx: &mut Transaction<'_, Sqlite>,
    goal: &str,
    claim: &str,
    session: Option<&str>,
    pid: Option<i64>,
) -> Result<()> {
    let row = sqlx::query("SELECT worker_session_id,execution_state,process_id,finalized_at FROM goal_attempts WHERE goal_id=? AND claim_id=?")
        .bind(goal).bind(claim).fetch_optional(&mut **tx).await?;
    let row = row.ok_or_else(|| anyhow!("Native dispatch attempt is missing"))?;
    {
        if !matches!(
            row.try_get::<String, _>("execution_state")?.as_str(),
            "prepared" | "started"
        ) || row
            .try_get::<Option<String>, _>("worker_session_id")?
            .as_deref()
            != session
        {
            bail!("Started worker does not match native dispatch finalization");
        }
        if row.try_get::<Option<String>, _>("finalized_at")?.is_some() {
            if row.try_get::<Option<i64>, _>("process_id")? != pid {
                bail!("Repeated finalization differs from native identity");
            }
            return Ok(());
        }
        sqlx::query("UPDATE goal_attempts SET process_id=?,finalized_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE goal_id=? AND claim_id=?")
            .bind(pid).bind(goal).bind(claim).execute(&mut **tx).await?;
    }
    Ok(())
}

pub(crate) async fn release_tx(
    tx: &mut Transaction<'_, Sqlite>,
    goal: &str,
    claim: &str,
    reason: &str,
) -> Result<()> {
    sqlx::query("UPDATE goal_attempts SET execution_state=CASE WHEN execution_state='started' THEN 'failed' ELSE 'spawn_failed' END,ended_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),terminal_reason=? WHERE goal_id=? AND claim_id=? AND execution_state IN ('claimed','prepared','started')")
        .bind(reason).bind(goal).bind(claim).execute(&mut **tx).await?;
    Ok(())
}

/// Late callbacks must match the active native claim and exact worker identity.
pub(crate) async fn is_current_worker(
    pool: &Pool<Sqlite>,
    goal: &str,
    claim: &str,
    session: &str,
) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM goal_attempts a JOIN cards c ON c.id=a.goal_id
        JOIN board_columns bc ON bc.id=c.column_id
        WHERE bc.state_binding='in_progress' AND a.goal_id=? AND a.claim_id=? AND a.worker_session_id=? AND a.execution_state='started'
        AND json_extract(c.metadata_json,'$.dispatch_claim_id')=?",
    )
    .bind(goal)
    .bind(claim)
    .bind(session)
    .bind(claim)
    .fetch_one(pool)
    .await?
        == 1)
}

pub(crate) async fn record_pid(
    pool: &Pool<Sqlite>,
    goal: &str,
    claim: &str,
    pid: u32,
) -> Result<()> {
    let changed = sqlx::query("UPDATE goal_attempts SET process_id=? WHERE goal_id=? AND claim_id=? AND execution_state='started' AND finalized_at IS NOT NULL AND (process_id IS NULL OR process_id=?)")
        .bind(i64::from(pid)).bind(goal).bind(claim).bind(i64::from(pid)).execute(pool).await?.rows_affected();
    if changed != 1 {
        bail!("PID does not belong to a started native attempt");
    }
    Ok(())
}

pub(crate) async fn cancel_tx(
    tx: &mut Transaction<'_, Sqlite>,
    goal: &str,
    claim: &str,
) -> Result<()> {
    sqlx::query("UPDATE goal_attempts SET execution_state='cancelled',ended_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),terminal_reason='Worker start cancelled' WHERE goal_id=? AND claim_id=? AND execution_state IN ('claimed','prepared','started')")
        .bind(goal).bind(claim).execute(&mut **tx).await?;
    Ok(())
}

/// Native-only lookup used by physical accounting. Parent/reviewer sessions
/// are never matched or inherited here. Legacy/unverified bindings are None.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerBinding {
    pub attempt_id: String,
    pub goal_id: String,
    pub task_id: String,
    pub worker_session_id: String,
}

pub(crate) async fn worker_binding(
    pool: &Pool<Sqlite>,
    session: &str,
) -> Result<Option<WorkerBinding>> {
    let row = sqlx::query("SELECT a.attempt_id,a.goal_id,b.task_id,a.worker_session_id
        FROM goal_attempts a JOIN goal_execution_bindings b ON b.goal_id=a.goal_id
        WHERE a.worker_session_id=? AND a.execution_state='started' AND b.authority='native' AND b.task_id IS NOT NULL")
        .bind(session).fetch_optional(pool).await?;
    row.map(|row| {
        Ok(WorkerBinding {
            attempt_id: row.try_get("attempt_id")?,
            goal_id: row.try_get("goal_id")?,
            task_id: row.try_get("task_id")?,
            worker_session_id: row.try_get("worker_session_id")?,
        })
    })
    .transpose()
}

/// A known model-capable delegation outside the universal native invocation
/// journal permanently invalidates this editor's coverage. No child/parent
/// inference or reviewer-persona metadata can restore automatic authority.
pub(crate) async fn mark_unreported_delegation(pool: &Pool<Sqlite>, session: &str) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let native: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM goal_attempts a JOIN goal_execution_bindings b ON b.goal_id=a.goal_id WHERE a.worker_session_id=? AND b.authority='native'")
        .bind(session).fetch_one(&mut *tx).await?;
    if native == 0 {
        tx.commit().await?;
        return Ok(());
    }
    if native != 1 {
        bail!("Model-capable delegation has ambiguous native editor identity");
    }
    let changed = sqlx::query(
        "UPDATE goal_attempts SET accounting_authority='unreported_delegation'
        WHERE worker_session_id=? AND execution_state='started' AND EXISTS (
          SELECT 1 FROM cards c JOIN board_columns col ON col.id=c.column_id
          WHERE c.id=goal_attempts.goal_id AND col.state_binding='in_progress'
          AND json_extract(c.metadata_json,'$.dispatch_claim_id')=goal_attempts.claim_id)",
    )
    .bind(session)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed != 1 {
        bail!("Model-capable delegation no longer owns the native editing attempt");
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod passive_tests {
    use super::*;
    use crate::{
        cards::Card,
        goal_state::GoalAction,
        goal_transition::{self, TransitionEffects},
        projects::PERSONAL_PROJECT_ID as PROJECT,
        security_autopatch::{FindingInput, Settings},
    };
    use serde_json::{json, Value};
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn fixture() -> (tempfile::TempDir, Pool<Sqlite>, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(3)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(root.join("fixture.db"))
                    .create_if_missing(true)
                    .busy_timeout(std::time::Duration::from_secs(5)),
            )
            .await
            .unwrap();
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE projects SET root_path=? WHERE id=?")
            .bind(root.to_str().unwrap())
            .bind(PROJECT)
            .execute(&pool)
            .await
            .unwrap();
        (dir, pool, root)
    }

    async fn issued(pool: &Pool<Sqlite>, root: &Path, id: &str) -> Card {
        let finding = FindingInput {
            id: id.into(),
            title: format!("Fixture {id}"),
            location: Some("Cargo.lock".into()),
            severity: "high".into(),
            source: Some("local-sarif:fixture".into()),
            ..Default::default()
        };
        goal_transition::insert_passive_advisory_goal(
            pool,
            PROJECT,
            &finding,
            &Settings::default(),
            root,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn two_ready_advisories_compete_for_one_live_project_slot() {
        let (_dir, pool, root) = fixture().await;
        let first = issued(&pool, &root, "one").await;
        let second = issued(&pool, &root, "two").await;
        let dispatch = |card: &Card| {
            let effects = TransitionEffects {
                attempt_claim: Some(ClaimInput {
                    claim_id: card.id.clone(),
                    lifecycle_id: "fixture".into(),
                    worker_key: "permagent".into(),
                    execution_root: Some(root.display().to_string()),
                    input_head: None,
                }),
                ..Default::default()
            };
            let id = card.id.clone();
            let pool = pool.clone();
            async move {
                goal_transition::advance_goal_checked(
                    &pool,
                    &id,
                    GoalAction::Dispatch,
                    crate::decisions::ACTOR_SYSTEM,
                    None,
                    effects,
                )
                .await
            }
        };
        let (a, b) = tokio::join!(dispatch(&first), dispatch(&second));
        let outcomes = [a, b];
        assert_eq!(
            outcomes.iter().filter(|r| r.is_ok()).count(),
            1,
            "{outcomes:?}"
        );
        assert!(
            outcomes
                .iter()
                .filter_map(|r| r.as_ref().err())
                .any(|e| e.to_string().contains("No dependency fix slots are free")),
            "{outcomes:?}"
        );
        let attempts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM goal_attempts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(attempts, 1);
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        // A different project is blocked only by the global limit. A larger
        // project allowance is respected when a global slot is available.
        assert!(reserve_passive_slot(&mut tx, "other", 1, 1).await.is_err());
        reserve_passive_slot(&mut tx, "other", 1, 2).await.unwrap();
        reserve_passive_slot(&mut tx, PROJECT, 2, 2).await.unwrap();
        assert!(reserve_passive_slot(&mut tx, PROJECT, 1, 2).await.is_err());
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn an_advisory_cannot_reuse_an_edited_snapshot_or_revoked_policy() {
        let (_dir, pool, root) = fixture().await;
        let card = issued(&pool, &root, "bound").await;
        check_passive_card(&pool, &card).await.unwrap();
        let mut stale = card.clone();
        stale.description.push_str("additional work");
        assert!(check_passive_card(&pool, &stale).await.is_err());
        let mut injected = card.clone();
        injected.metadata_json["original_task_contract"] = json!({"text":"a second assignment"});
        assert!(check_passive_card(&pool, &injected).await.is_err());
        for settings in [
            json!({"enabled": false}),
            json!({"excluded": true}),
            json!({"min_severity":"critical"}),
            json!({"max_files":1}),
            json!({"max_lines": 1}),
        ] {
            sqlx::query("UPDATE projects SET metadata_json=? WHERE id=?")
                .bind(json!({"security_autopatch": settings}).to_string())
                .bind(PROJECT)
                .execute(&pool)
                .await
                .unwrap();
            assert!(check_passive_card(&pool, &card).await.is_err());
        }
        sqlx::query("UPDATE projects SET metadata_json='{}', status='paused' WHERE id=?")
            .bind(PROJECT)
            .execute(&pool)
            .await
            .unwrap();
        assert!(check_passive_card(&pool, &card).await.is_err());
        sqlx::query("UPDATE projects SET status='active' WHERE id=?")
            .bind(PROJECT)
            .execute(&pool)
            .await
            .unwrap();

        // Recreate the earlier native contract shape. The earlier task
        // remains usable, including its ordinary retry metadata.
        let raw: String =
            sqlx::query_scalar("SELECT contract_json FROM goal_execution_bindings WHERE goal_id=?")
                .bind(&card.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let mut contract: Value = serde_json::from_str(&raw).unwrap();
        for key in ["title", "severity", "max_files", "max_lines"] {
            contract.as_object_mut().unwrap().remove(key);
        }
        let earlier = contract.to_string();
        sqlx::query(
            "UPDATE goal_execution_bindings SET contract_json=?,contract_sha256=? WHERE goal_id=?",
        )
        .bind(&earlier)
        .bind(hex::encode(Sha256::digest(earlier.as_bytes())))
        .bind(&card.id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE cards SET metadata_json=json_set(metadata_json,'$.attempt_count',1,'$.review_notes','retry') WHERE id=?")
            .bind(&card.id).execute(&pool).await.unwrap();
        check_passive_card(&pool, &card).await.unwrap();
        sqlx::query("UPDATE cards SET metadata_json=json_set(metadata_json,'$.security_fix', json(?)) WHERE id=?")
            .bind(json!({"title":"Fixture bound","severity":"high","finding_id":"bound"}).to_string())
            .bind(&card.id).execute(&pool).await.unwrap();
        check_passive_card(&pool, &card).await.unwrap();
        sqlx::query(
            "UPDATE goal_execution_bindings SET contract_sha256='unconfirmed' WHERE goal_id=?",
        )
        .bind(&card.id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(check_passive_card(&pool, &card).await.is_err());
    }

    #[test]
    fn owner_code_metadata_rejects_injected_contract_shapes() {
        let contract = json!({"text":"fix it","acceptance_criteria":["a"]});
        let ok = |meta: Value| owner_code_card_metadata_matches(&contract, &meta);
        assert!(ok(json!({"acceptance_criteria":["a"]})));
        assert!(ok(
            json!({"acceptance_criteria":["a"],"original_task_contract":{"text":"fix it"}})
        ));
        assert!(!ok(
            json!({"acceptance_criteria":["a"],"original_task_contract":{"text":"other"}})
        ));
        assert!(!ok(
            json!({"acceptance_criteria":["a"],"original_task_contract":"other"})
        ));
        assert!(!ok(
            json!({"acceptance_criteria":["a"],"original_task_contract":"fix it"})
        ));
        assert!(!ok(
            json!({"acceptance_criteria":["a"],"original_task_contract":7})
        ));
        assert!(!ok(
            json!({"acceptance_criteria":["a"],"original_task_contract":{}})
        ));
        assert!(!ok(
            json!({"acceptance_criteria":["a"],"original_task_contract":null})
        ));
        assert!(!ok(json!({"acceptance_criteria":["b"]})));
        assert!(!ok(json!({"acceptance_criteria":"a"})));
        assert!(!ok(json!({})));
        let none = json!({"text":"fix it"});
        assert!(owner_code_card_metadata_matches(&none, &json!({})));
        assert!(owner_code_card_metadata_matches(
            &none,
            &json!({"acceptance_criteria":null})
        ));
        assert!(!owner_code_card_metadata_matches(
            &none,
            &json!({"acceptance_criteria":"x"})
        ));
    }

    #[tokio::test]
    async fn failed_capacity_read_does_not_authorize_a_claim() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        assert!(reserve_passive_slot(&mut tx, PROJECT, 2, 2).await.is_err());
    }
}

#[cfg(test)]
#[path = "goal_attempts_tests.rs"]
mod tests;
