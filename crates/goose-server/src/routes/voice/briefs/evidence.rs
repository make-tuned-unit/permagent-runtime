//! Phone-safe projection of one goal already linked to an authorized brief.
//! A card can select or invalidate an attempt. Only the daemon journals can
//! supply commit evidence. No worker text, commands, receipts or paths leave here.
use permagent::{
    agents::platform_extensions::orchestrator,
    goal_state::GoalState,
    security_autopatch::{GateStatus, SecurityFixState, Stage},
};
use serde::Serialize;
use serde_json::Value;
use sqlx::{Row, SqlitePool};

#[derive(Debug, Clone, Serialize)]
pub(super) struct Goal {
    pub(super) id: String,
    pub(super) stage: &'static str,
    pub(super) verified_commit: Option<String>,
    pub(super) landed_commit: Option<String>,
    pub(super) live_commit: Option<String>,
    pub(super) guard_recheck: Option<&'static str>,
}

impl Goal {
    fn unknown(id: &str, guard: bool) -> Self {
        Self {
            id: id.to_owned(),
            stage: "unknown",
            verified_commit: None,
            landed_commit: None,
            // Neither approval nor landing attests deployment to a live site.
            live_commit: None,
            guard_recheck: guard.then_some("pending"),
        }
    }
}

/// Batched projection for up to `MAX_GOALS` goal IDs in a single SQLite query,
/// preserving exact caller order and fail-closed `Goal::unknown` semantics.
pub(super) async fn goals(
    pool: &SqlitePool,
    project_id: &str,
    goal_ids: &[String],
    guard: bool,
) -> Vec<Goal> {
    if goal_ids.is_empty() {
        return Vec::new();
    }
    read_batch(
        pool,
        project_id,
        goal_ids,
        guard,
        orchestrator::live_goal_worker_card_for_session,
    )
    .await
    .unwrap_or_else(|_| goal_ids.iter().map(|id| Goal::unknown(id, guard)).collect())
}

async fn read_batch(
    pool: &SqlitePool,
    project_id: &str,
    goal_ids: &[String],
    guard: bool,
    live_worker: fn(&str) -> Option<String>,
) -> Result<Vec<Goal>, sqlx::Error> {
    let marks = vec!["?"; goal_ids.len()].join(", ");
    let sql = format!(
        r#"SELECT c.id AS goal_id, bc.state_binding,
            p.status='paused' OR coalesce(json_extract(c.metadata_json,'$.needs_human_attention'),0) != 0 AS blocked,
            json_extract(c.metadata_json,'$.security_fix') AS fix,
            CASE WHEN a.execution_state='started' AND a.started_at IS NOT NULL
                AND a.ended_at IS NULL AND a.lifecycle_id=? THEN a.worker_session_id END AS running,
            o.candidate_head, r.receipt_json,
            EXISTS (
                SELECT 1 FROM native_owner_review_jobs j
                JOIN decisions d ON d.id=j.decision_id AND d.goal_id=j.goal_id AND d.project_id=c.project_id
                WHERE j.goal_id=c.id AND j.attempt_id=a.attempt_id AND j.candidate_head=o.candidate_head
                  AND j.worktree_path=o.worktree_path AND j.contract_sha256=b.contract_sha256
                  AND j.state='approved' AND j.outcome='approved' AND j.finished_at IS NOT NULL
                  AND d.kind='approve_review' AND d.status='answered' AND d.answer='approve' AND d.acted_by='jesse'
            ) AS landed
        FROM cards c
        JOIN projects p ON p.id=c.project_id AND p.status IN ('active','paused')
        JOIN board_columns bc ON bc.id=c.column_id AND bc.project_id=c.project_id
        LEFT JOIN goal_execution_bindings b ON b.goal_id=c.id AND b.project_id=c.project_id
        LEFT JOIN goal_attempts a ON a.goal_id=b.goal_id
            AND a.ordinal=(SELECT max(ordinal) FROM goal_attempts WHERE goal_id=c.id)
            AND a.claim_id=json_extract(c.metadata_json,'$.dispatch_claim_id')
            AND a.worker_session_id=json_extract(c.metadata_json,'$.worker_session_id')
        LEFT JOIN goal_candidate_observations o ON o.attempt_id=a.attempt_id AND o.goal_id=a.goal_id
            AND b.authority='native' AND b.root_status='resolved' AND b.canonical_root=a.execution_root
            AND length(b.contract_sha256)=64 AND a.baseline_authority='native'
            AND a.execution_state='succeeded' AND a.started_at IS NOT NULL AND a.ended_at IS NOT NULL
            AND o.provenance_state='verified' AND o.substantive=1
            AND o.worktree_path=a.worktree_path AND o.input_head=a.input_head AND o.candidate_head!=o.input_head
        LEFT JOIN goal_native_completion_receipts r ON r.attempt_id=a.attempt_id AND r.candidate_head=o.candidate_head
            AND json_extract(r.receipt_json,'$.attempt_id')=a.attempt_id
            AND json_extract(r.receipt_json,'$.worker_session_id')=a.worker_session_id
            AND json_extract(r.receipt_json,'$.worktree_path')=o.worktree_path
            AND json_extract(r.receipt_json,'$.expected_head')=o.candidate_head
            AND json_extract(r.receipt_json,'$.observed_head_before')=o.candidate_head
            AND json_extract(r.receipt_json,'$.observed_head_after')=o.candidate_head
        WHERE c.project_id=? AND c.id IN ({marks}) AND c.card_type='goal' AND c.archived_at IS NULL
          AND (?=0 OR (b.authority='native' AND b.task_id=c.id
            AND json_extract(b.contract_json,'$.source')='owner_selected_passive_advisory'
            AND json_extract(b.contract_json,'$.finding_id')=json_extract(c.metadata_json,'$.security_fix.finding_id')))"#
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(orchestrator::daemon_lifecycle_id())
        .bind(project_id);
    for id in goal_ids {
        query = query.bind(id);
    }
    let rows = query.bind(guard).fetch_all(pool).await?;
    let mut by_id = std::collections::HashMap::with_capacity(rows.len());
    for row in rows {
        let id: String = row.try_get("goal_id")?;
        let projected = project_row(&row, &id, guard, live_worker)?;
        by_id.insert(id, projected);
    }
    Ok(goal_ids
        .iter()
        .map(|id| {
            by_id
                .get(id)
                .cloned()
                .unwrap_or_else(|| Goal::unknown(id, guard))
        })
        .collect())
}

fn project_row(
    row: &sqlx::sqlite::SqliteRow,
    goal_id: &str,
    guard: bool,
    live_worker: fn(&str) -> Option<String>,
) -> Result<Goal, sqlx::Error> {
    let mut result = Goal::unknown(goal_id, guard);
    let binding: Option<String> = row.try_get("state_binding")?;
    let Some(board) = binding.as_deref().and_then(GoalState::from_binding) else {
        return Ok(result);
    };
    let raw: Option<String> = row.try_get("fix")?;
    let fix = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<SecurityFixState>(s).ok());
    if guard != raw.is_some() || guard != fix.is_some() {
        return Ok(result);
    }
    let stopped = matches!(
        fix.as_ref().map(|f| f.stage),
        Some(Stage::Failed | Stage::Rejected)
    );
    result.stage = match board {
        GoalState::Failed | GoalState::Cancelled => "stopped",
        GoalState::Complete if stopped => "unknown",
        GoalState::Complete => "complete",
        _ if stopped => "stopped",
        _ if row.try_get::<bool, _>("blocked")? => "blocked",
        GoalState::Triage | GoalState::Ready => "queued",
        GoalState::Review => "review",
        GoalState::InProgress => {
            let session: Option<String> = row.try_get("running")?;
            if session.as_deref().and_then(live_worker).as_deref() == Some(goal_id) {
                "running"
            } else {
                "unknown"
            }
        }
    };
    if !matches!(result.stage, "review" | "complete") {
        return Ok(result);
    }

    let head: Option<String> = row.try_get("candidate_head")?;
    let Some(head) =
        head.filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return Ok(result);
    };
    let receipt: Option<String> = row.try_get("receipt_json")?;
    if let Some(check) = receipt.and_then(|r| serde_json::from_str::<Value>(&r).ok()) {
        if check["source"] == "permagent_native_verify"
            && check["outcome"] == "pass"
            && check["exercising_check_count"]
                .as_u64()
                .is_some_and(|n| n > 0)
            && check["changed_check_count"].as_u64() == Some(0)
        {
            result.verified_commit = Some(head.clone());
        }
    }
    // Passive advisory gates can clear with a missing re-check. Require
    // affirmative evidence from the protected record for this exact head.
    if let Some(gates) = fix.and_then(|f| f.gates) {
        if gates.passed
            && gates.head_commit == head
            && gates.gates.iter().all(|g| g.status == GateStatus::Pass)
            && gates.gates.iter().any(|g| g.name == "re-check")
        {
            result.guard_recheck = Some("passed");
        }
    }
    // The owner-review transaction commits the answered decision and job
    // only after landing and checking final HEAD. This is historical evidence.
    if board == GoalState::Complete && row.try_get::<bool, _>("landed")? {
        result.landed_commit = Some(head);
    }
    Ok(result)
}

// Keep the board, current attempt, native observation and independent receipts
// in one SQLite snapshot. Choose the latest attempt *before* matching the claim
// so a retry can never fall back to an older success. The receipt fence mirrors
// verification::guard_evidence::sealed_candidate, without trusting a card SHA.
#[cfg(test)]
async fn read(
    pool: &SqlitePool,
    project_id: &str,
    goal_id: &str,
    guard: bool,
    live_worker: fn(&str) -> Option<String>,
) -> Result<Goal, sqlx::Error> {
    let mut batch = read_batch(pool, project_id, &[goal_id.to_owned()], guard, live_worker).await?;
    Ok(batch.pop().unwrap_or_else(|| Goal::unknown(goal_id, guard)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    async fn fixture() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        for stmt in [
            "INSERT INTO projects(id,slug,name,root_path) VALUES ('p','test','Test','/repo')",
            "INSERT INTO board_columns(id,project_id,name,position,column_kind,state_binding)
                VALUES ('column','p','Review',1,'state','review')",
            "INSERT INTO cards(id,project_id,column_id,title,card_type) VALUES ('g','p','column','Private title','goal')",
            "INSERT INTO goal_execution_bindings(goal_id,project_id,authority,canonical_root,root_status,task_id,contract_json,contract_sha256)
                VALUES ('g','p','native','/repo','resolved','g','{}',hex(zeroblob(32)))",
        ] {
            sqlx::query(stmt).execute(&pool).await.unwrap();
        }
        let meta = json!({
            "dispatch_claim_id":"claim","worker_session_id":"session","goal_state":"complete",
            "dispatch_evidence":{"head_commit":HEAD, "worktree_path":"/work","verdict":"pass",
                "landing":{"outcome":"landed","landed_head":HEAD},"worker_summary":"private"},
            "native_completion_verification":{"outcome":"pass","expected_head":HEAD}
        });
        sqlx::query("UPDATE cards SET metadata_json=? WHERE id='g'")
            .bind(meta.to_string())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO goal_attempts(attempt_id,goal_id,ordinal,claim_id,lifecycle_id,worker_key,
                worker_session_id,execution_root,worktree_path,input_head,baseline_authority,execution_state,started_at,ended_at)
                VALUES ('a','g',1,'claim',?,'internal','session','/repo','/work','base','native','succeeded','start','end')")
            .bind(orchestrator::daemon_lifecycle_id()).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO goal_candidate_observations(attempt_id,goal_id,input_head,candidate_head,worktree_path,substantive,provenance_state)
            VALUES ('a','g','base',?,'/work',1,'verified')")
            .bind(HEAD).execute(&pool).await.unwrap();
        pool
    }

    async fn status(pool: &SqlitePool) -> Goal {
        read(pool, "p", "g", false, |_| None).await.unwrap()
    }

    #[tokio::test]
    async fn current_board_and_live_session_control_progress() {
        let pool = fixture().await;
        for (binding, expected) in [
            ("triage", "queued"),
            ("ready", "queued"),
            ("failed", "stopped"),
            ("cancelled", "stopped"),
            ("in_progress", "unknown"),
        ] {
            sqlx::query("UPDATE board_columns SET state_binding=? WHERE id='column'")
                .bind(binding)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(status(&pool).await.stage, expected);
        }
        sqlx::query("UPDATE goal_attempts SET execution_state='started',ended_at=NULL")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(status(&pool).await.stage, "unknown");
        let live = |session: &str| (session == "session").then(|| "g".to_owned());
        assert_eq!(
            read(&pool, "p", "g", false, live).await.unwrap().stage,
            "running"
        );
        assert_eq!(
            read(&pool, "other", "g", false, live).await.unwrap().stage,
            "unknown"
        );
        sqlx::query("UPDATE cards SET metadata_json=json_set(metadata_json,'$.needs_human_attention',1) WHERE id='g'")
            .execute(&pool).await.unwrap();
        assert_eq!(
            read(&pool, "p", "g", false, live).await.unwrap().stage,
            "blocked"
        );
        sqlx::query("UPDATE cards SET archived_at='gone' WHERE id='g'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(status(&pool).await.stage, "unknown");
    }

    #[tokio::test]
    async fn a_duplicated_goal_id_gets_the_same_projection_each_time() {
        let pool = fixture().await;
        let ids = ["g".to_owned(), "missing".to_owned(), "g".to_owned()];
        let batch = read_batch(&pool, "p", &ids, false, |_| None).await.unwrap();
        assert_eq!(batch.len(), 3);
        assert_eq!(batch[0].stage, batch[2].stage);
        assert_eq!(batch[0].id, "g");
        assert_eq!(batch[2].id, "g");
        assert_ne!(batch[0].stage, "unknown");
        assert_eq!(batch[1].stage, "unknown");
    }

    #[tokio::test]
    async fn verification_requires_the_latest_sealed_exercising_receipt() {
        let pool = fixture().await;
        let projected = status(&pool).await;
        assert_eq!(
            serde_json::to_value(projected).unwrap(),
            json!({
                "id":"g","stage":"review","verified_commit":null,"landed_commit":null,
                "live_commit":null,"guard_recheck":null
            })
        );
        let receipt = json!({"source":"permagent_native_verify","outcome":"pass",
            "attempt_id":"a","worker_session_id":"session","worktree_path":"/work",
            "expected_head":HEAD,"observed_head_before":HEAD,"observed_head_after":HEAD,
            "exercising_check_count":1,"changed_check_count":0});
        sqlx::query("INSERT INTO goal_native_completion_receipts VALUES ('a',?,?)")
            .bind(HEAD)
            .bind(receipt.to_string())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(status(&pool).await.verified_commit.as_deref(), Some(HEAD));
        for (key, value) in [
            ("observed_head_after", json!("different")),
            ("worker_session_id", json!("other")),
            ("changed_check_count", json!(1)),
            ("exercising_check_count", json!(0)),
            ("outcome", json!("fail")),
        ] {
            let mut wrong = receipt.clone();
            wrong[key] = value;
            sqlx::query("UPDATE goal_native_completion_receipts SET receipt_json=?")
                .bind(wrong.to_string())
                .execute(&pool)
                .await
                .unwrap();
            assert!(status(&pool).await.verified_commit.is_none(), "{key}");
        }
        sqlx::query("UPDATE goal_native_completion_receipts SET receipt_json=?")
            .bind(receipt.to_string())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO goal_attempts(attempt_id,goal_id,ordinal,claim_id,lifecycle_id,worker_key,execution_state)
            VALUES ('later','g',2,'next','life','worker','claimed')").execute(&pool).await.unwrap();
        assert!(status(&pool).await.verified_commit.is_none());
    }

    #[tokio::test]
    async fn only_a_committed_owner_review_attests_landing_and_never_deployment() {
        let pool = fixture().await;
        sqlx::query("UPDATE board_columns SET state_binding='complete' WHERE id='column'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO decisions(id,kind,goal_id,project_id,tier,headline,detail,status,answer,acted_by,resolved_at)
            VALUES ('d','approve_review','g','p',2,'Review','Review','answered','approve','jesse','now')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO native_owner_review_jobs(job_id,decision_id,goal_id,attempt_id,candidate_head,trunk_head,
            contract_sha256,worktree_path,requested_by,requested_principal,state,landing_started_at,approved_by,boot_id,time_limit_secs)
            VALUES ('j','d','g','a',?,'base',hex(zeroblob(32)),'/work','jesse','owner','running','start','reviewer','boot',60)")
            .bind(HEAD).execute(&pool).await.unwrap();
        assert!(status(&pool).await.landed_commit.is_none());
        sqlx::query("UPDATE native_owner_review_jobs SET state='approved',outcome='approved',finished_at='end'")
            .execute(&pool).await.unwrap();
        let result = status(&pool).await;
        assert_eq!(result.stage, "complete");
        assert_eq!(result.landed_commit.as_deref(), Some(HEAD));
        assert!(result.verified_commit.is_none() && result.live_commit.is_none());
        sqlx::query("UPDATE native_owner_review_jobs SET candidate_head='another'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(status(&pool).await.landed_commit.is_none());
    }

    #[tokio::test]
    async fn guard_requires_a_bound_finding_and_explicit_recheck_on_the_exact_head() {
        let pool = fixture().await;
        sqlx::query("UPDATE goal_execution_bindings SET contract_json=json_object('source','owner_selected_passive_advisory','finding_id','f')")
            .execute(&pool).await.unwrap();
        let mut fix = json!({"stage":"ready","finding_id":"f","source":"local-sarif:report",
        "short_id":"id","fingerprint":"secret","severity":"high","title":"private","branch_alias":"branch",
        "gates":{"passed":true,"head_commit":HEAD,"evaluated_at":"now","gates":[
            {"name":"re-check","status":"missing","detail":"private"}
        ]}});
        for (finding, head, gate, expected) in [
            ("f", HEAD, "missing", "pending"),
            ("f", "wrong", "pass", "pending"),
            ("other", HEAD, "pass", "pending"),
            ("f", HEAD, "pass", "passed"),
        ] {
            fix["finding_id"] = json!(finding);
            fix["gates"]["head_commit"] = json!(head);
            fix["gates"]["gates"][0]["status"] = json!(gate);
            sqlx::query("UPDATE cards SET metadata_json=json_set(metadata_json,'$.security_fix',json(?)) WHERE id='g'")
                .bind(fix.to_string()).execute(&pool).await.unwrap();
            let projected = read(&pool, "p", "g", true, |_| None).await.unwrap();
            assert_eq!(projected.guard_recheck, Some(expected));
            assert!(projected.verified_commit.is_none() && projected.landed_commit.is_none());
        }
    }
}
