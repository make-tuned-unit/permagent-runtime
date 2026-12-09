use super::*;
use crate::projects::CreateProject;
use tempfile::TempDir;

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

struct Fixture {
    _data: TempDir,
    repo: TempDir,
    manager: SessionManager,
    pool: Pool<Sqlite>,
    project_id: String,
    head: String,
}

async fn fixture() -> Fixture {
    let data = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    git(repo.path(), &["init", "-q"]);
    std::fs::write(repo.path().join("page.txt"), "Start free\n").unwrap();
    git(repo.path(), &["add", "page.txt"]);
    git(repo.path(), &["commit", "-q", "-m", "base"]);
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    let manager = SessionManager::new(data.path().to_path_buf());
    let pool = manager.pool_clone().await.unwrap();
    goal_attempts::apply_schema(&pool).await.unwrap();
    let project = crate::projects::create_project(
        &pool,
        CreateProject {
            name: "Hand-off fixture".to_string(),
            root_path: Some(repo.path().to_string_lossy().into_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    Fixture {
        _data: data,
        repo,
        manager,
        pool,
        project_id: project.id,
        head,
    }
}

fn request(fx: &Fixture, action: &str) -> HandoffRequest {
    HandoffRequest {
        action_id: action.to_string(),
        project_id: fx.project_id.clone(),
        principal: "master".to_string(),
        title: "Change the call-to-action text".to_string(),
        brief: "Replace the text \"Start free\" with \"Try it free\" in page.txt.".to_string(),
        acceptance_criteria: vec!["page.txt reads \"Try it free\"".to_string()],
        repository_root: fx.repo.path().to_string_lossy().into_owned(),
        base_commit: fx.head.clone(),
        evidence_sha256: "e".repeat(64),
        write_scope: vec!["page.txt".to_string()],
        completion_checks: vec![serde_json::json!({
            "type": "command_exit_zero",
            "cmd": "grep -F -q -- 'Try it free' 'page.txt'",
            "timeout_secs": 60,
        })],
    }
}

async fn count(pool: &Pool<Sqlite>, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn send_mints_one_native_goal_pinned_to_the_verified_commit() {
    let fx = fixture().await;
    let goal = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-1"))
        .await
        .unwrap();
    assert!(goal.created);
    assert_eq!(goal.base_commit, fx.head);
    assert_eq!(goal.goal_state.as_deref(), Some("ready"));
    assert!(goal.landed_commit.is_none());

    // Native through the real query every downstream check uses.
    assert!(
        crate::goal_candidates::has_native_binding(&fx.pool, &goal.goal_id)
            .await
            .unwrap()
    );
    let binding = sqlx::query(
        "SELECT task_id, coordinator_session_id, contract_json, contract_sha256,
                initial_git_head, root_status
         FROM goal_execution_bindings WHERE goal_id = ?",
    )
    .bind(&goal.goal_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    let session_id: String = binding.try_get("coordinator_session_id").unwrap();
    let task_id: String = binding.try_get("task_id").unwrap();
    let contract_json: String = binding.try_get("contract_json").unwrap();
    let digest: String = binding.try_get("contract_sha256").unwrap();
    let bound_head: String = binding.try_get("initial_git_head").unwrap();
    let root_status: String = binding.try_get("root_status").unwrap();
    assert_eq!(session_id, goal.session_id);
    assert_eq!(digest, goal.contract_sha256);
    assert_eq!(bound_head, fx.head);
    assert_eq!(root_status, "resolved");
    // The contract is the session's own budget-task origin: the brief.
    let contract: serde_json::Value = serde_json::from_str(&contract_json).unwrap();
    let brief = request(&fx, "action-1").brief;
    assert_eq!(contract["text"], brief);
    assert_eq!(contract["task_id"], task_id);
    let session = fx.manager.get_session(&session_id, false).await.unwrap();
    assert_eq!(
        crate::session::budget_task_id(&session.extension_data).as_deref(),
        Some(task_id.as_str())
    );

    // Who sent it, for what, against which repository state.
    let row = sqlx::query(
        "SELECT kind, action_id, requested_by, requested_principal, repository_root,
                base_commit, evidence_sha256, brief_sha256, task_id
         FROM owner_handoff_goals WHERE goal_id = ?",
    )
    .bind(&goal.goal_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    let kind: String = row.try_get("kind").unwrap();
    let requested_by: String = row.try_get("requested_by").unwrap();
    let principal: String = row.try_get("requested_principal").unwrap();
    let brief_sha256: String = row.try_get("brief_sha256").unwrap();
    let row_task: String = row.try_get("task_id").unwrap();
    assert_eq!(kind, KIND_GROW_ACTION);
    assert_eq!(requested_by, "jesse");
    assert_eq!(principal, "master");
    assert_eq!(brief_sha256, sha256_hex(&brief));
    assert_eq!(row_task, task_id);

    // The card carries the brief, the contract and the hand-off tag.
    let card = cards::get_card(&fx.pool, &goal.goal_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(card.card_type, "goal");
    assert_eq!(card.metadata_json[TASK_CONTRACT_KEY]["text"], brief);
    assert_eq!(card.metadata_json["budget_task_id"], task_id);
    assert_eq!(
        card.metadata_json[HANDOFF_METADATA_KEY]["action_id"],
        "action-1"
    );
    // The single admitted file is the goal's write scope, and its checks are
    // declared (so the build-only default is not seeded) with their source.
    assert_eq!(
        card.metadata_json["write_scope"],
        serde_json::json!(["page.txt"])
    );
    let checks = card.metadata_json["completion_checks"]
        .as_array()
        .expect("declared checks");
    assert_eq!(
        checks.len(),
        1,
        "no build command is known for this fixture"
    );
    assert_eq!(checks[0]["type"], "command_exit_zero");
    assert_eq!(
        card.metadata_json["completion_checks_source"],
        HANDOFF_CHECKS_SOURCE
    );

    // The session is marked: no user turn starts in it, lists leave it out,
    // and the goal says what kind of credential sent it.
    assert_eq!(
        session_turn_refusal(&session.extension_data),
        Some(HANDOFF_SESSION_TURN_REFUSAL)
    );
    let hidden = fx.manager.owner_handoff_session_ids().await.unwrap();
    assert!(hidden.contains(&session_id));
    assert_eq!(goal.sent_by, "master");
    let audit: String = sqlx::query_scalar(
        "SELECT outcome FROM decision_audit WHERE goal_id = ? AND acted_by = 'jesse'",
    )
    .bind(&goal.goal_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(audit, "owner_handoff:send:master");

    // A second Send returns the same goal and creates nothing.
    let again = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-1"))
        .await
        .unwrap();
    assert!(!again.created);
    assert_eq!(again.goal_id, goal.goal_id);
    assert_eq!(
        count(&fx.pool, "SELECT COUNT(*) FROM owner_handoff_goals").await,
        1
    );
    assert_eq!(
        count(
            &fx.pool,
            "SELECT COUNT(*) FROM cards WHERE card_type = 'goal'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_repository_that_moved_is_refused_and_nothing_is_created() {
    let fx = fixture().await;
    std::fs::write(fx.repo.path().join("page.txt"), "Start now\n").unwrap();
    git(fx.repo.path(), &["commit", "-q", "-am", "moved"]);
    let error = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-2"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, HandoffError::Refused(reason) if reason.contains("moved")),
        "{error}"
    );
    assert_eq!(
        count(&fx.pool, "SELECT COUNT(*) FROM owner_handoff_goals").await,
        0
    );
    assert_eq!(
        count(
            &fx.pool,
            "SELECT COUNT(*) FROM cards WHERE card_type = 'goal'"
        )
        .await,
        0
    );
    assert_eq!(
        count(&fx.pool, "SELECT COUNT(*) FROM goal_execution_bindings").await,
        0
    );
    assert_eq!(count(&fx.pool, "SELECT COUNT(*) FROM sessions").await, 0);
}

/// A Send that fails after its session exists deletes that session.
#[tokio::test]
async fn a_send_that_creates_no_goal_leaves_no_session_behind() {
    let fx = fixture().await;
    let mut bad = request(&fx, "action-6");
    bad.write_scope = vec!["../outside.txt".to_string()];
    let error = mint_owner_handoff_goal(&fx.manager, &fx.pool, &bad)
        .await
        .unwrap_err();
    assert!(matches!(error, HandoffError::Internal(_)), "{error}");
    assert_eq!(count(&fx.pool, "SELECT COUNT(*) FROM sessions").await, 0);
    assert_eq!(
        count(
            &fx.pool,
            "SELECT COUNT(*) FROM cards WHERE card_type = 'goal'"
        )
        .await,
        0
    );
    // A good Send afterwards keeps exactly its own session.
    let goal = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-6"))
        .await
        .unwrap();
    assert!(goal.created);
    assert_eq!(count(&fx.pool, "SELECT COUNT(*) FROM sessions").await, 1);
    // A second Send of it creates and keeps no further session.
    mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-6"))
        .await
        .unwrap();
    assert_eq!(count(&fx.pool, "SELECT COUNT(*) FROM sessions").await, 1);
}

/// A forked or imported copy is the owner's own chat, not a hand-off session.
#[tokio::test]
async fn a_copy_of_a_handoff_session_is_an_ordinary_chat() {
    let fx = fixture().await;
    let goal = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-7"))
        .await
        .unwrap();
    let copy = fx
        .manager
        .copy_session(&goal.session_id, "Copy".to_string())
        .await
        .unwrap();
    let copy = fx.manager.get_session(&copy.id, false).await.unwrap();
    assert!(session_turn_refusal(&copy.extension_data).is_none());
    let original = fx
        .manager
        .get_session(&goal.session_id, false)
        .await
        .unwrap();
    assert!(session_turn_refusal(&original.extension_data).is_some());
}

#[tokio::test]
async fn a_root_other_than_the_projects_is_refused() {
    let fx = fixture().await;
    let elsewhere = TempDir::new().unwrap();
    let mut wrong = request(&fx, "action-3");
    wrong.repository_root = elsewhere.path().to_string_lossy().into_owned();
    let error = mint_owner_handoff_goal(&fx.manager, &fx.pool, &wrong)
        .await
        .unwrap_err();
    assert!(matches!(error, HandoffError::Refused(_)), "{error}");
    assert_eq!(
        count(&fx.pool, "SELECT COUNT(*) FROM owner_handoff_goals").await,
        0
    );
}

#[tokio::test]
async fn a_cancelled_goal_frees_the_action_to_be_sent_again() {
    let fx = fixture().await;
    let first = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-4"))
        .await
        .unwrap();
    let cancelled = cards::get_goal_column(&fx.pool, &fx.project_id, "cancelled")
        .await
        .unwrap()
        .expect("cancelled column");
    sqlx::query("UPDATE cards SET column_id = ? WHERE id = ?")
        .bind(&cancelled.id)
        .bind(&first.goal_id)
        .execute(&fx.pool)
        .await
        .unwrap();
    assert!(goal_for_action(&fx.pool, "action-4")
        .await
        .unwrap()
        .is_none());
    let second = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-4"))
        .await
        .unwrap();
    assert!(second.created);
    assert_ne!(second.goal_id, first.goal_id);
    let reason: Option<String> =
        sqlx::query_scalar("SELECT released_reason FROM owner_handoff_goals WHERE goal_id = ?")
            .bind(&first.goal_id)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("goal cancelled"));
}

#[tokio::test]
async fn a_failed_goal_frees_the_action_to_be_sent_again() {
    let fx = fixture().await;
    let first = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-8"))
        .await
        .unwrap();
    let failed = cards::get_goal_column(&fx.pool, &fx.project_id, "failed")
        .await
        .unwrap()
        .expect("failed column");
    sqlx::query("UPDATE cards SET column_id = ? WHERE id = ?")
        .bind(&failed.id)
        .bind(&first.goal_id)
        .execute(&fx.pool)
        .await
        .unwrap();
    assert!(goal_for_action(&fx.pool, "action-8")
        .await
        .unwrap()
        .is_none());
    let reason: Option<String> =
        sqlx::query_scalar("SELECT released_reason FROM owner_handoff_goals WHERE goal_id = ?")
            .bind(&first.goal_id)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("goal failed"));
    let second = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-8"))
        .await
        .unwrap();
    assert!(second.created);
}

#[tokio::test]
async fn the_landed_commit_is_recorded_once_and_only_for_a_handoff_goal() {
    let fx = fixture().await;
    let goal = mint_owner_handoff_goal(&fx.manager, &fx.pool, &request(&fx, "action-5"))
        .await
        .unwrap();
    assert!(!record_landing(&fx.pool, "not-a-handoff-goal", "abc")
        .await
        .unwrap());
    assert!(record_landing(&fx.pool, &goal.goal_id, "abc123")
        .await
        .unwrap());
    // A later call cannot rewrite what landed.
    assert!(!record_landing(&fx.pool, &goal.goal_id, "def456")
        .await
        .unwrap());
    let seen = goal_for_action(&fx.pool, "action-5")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seen.landed_commit.as_deref(), Some("abc123"));
}

#[test]
fn the_send_precheck_names_an_unverifiable_route_and_a_gate_that_is_too_small() {
    let unknown = send_precheck(Some(("custom_alias_of_a_vendor", "claude-haiku-5-5")), 3.0)
        .expect("an unverifiable family is refused");
    assert!(
        unknown.starts_with(crate::goal_candidates::WORKER_FAMILY_UNKNOWN),
        "{unknown}"
    );
    assert!(unknown.contains("custom_alias_of_a_vendor/claude-haiku-5-5"));
    assert!(unknown.ends_with(SEND_WORKER_FAMILY_REMEDY), "{unknown}");

    let small = send_precheck(None, 0.5).expect("a gate below the estimate is refused");
    assert!(small.contains("$0.50"), "{small}");
    assert!(small.contains("$0.75"), "{small}");
    assert!(small.contains("estimates, not measured holds"), "{small}");

    assert!(send_precheck(None, 3.0).is_none());
}

#[test]
fn a_send_is_refused_only_when_no_worker_route_could_be_reviewed() {
    let known = Some(("openai".to_string(), "gpt-5.4-mini".to_string()));
    let alias = Some((
        "custom_alias_of_a_vendor".to_string(),
        "claude-haiku-5-5".to_string(),
    ));
    assert_eq!(
        check_worker_routes(std::slice::from_ref(&known)),
        WorkerRouteCheck::Verified
    );
    assert_eq!(
        check_worker_routes(std::slice::from_ref(&alias)),
        WorkerRouteCheck::Unverifiable {
            provider: "custom_alias_of_a_vendor".to_string(),
            model: "claude-haiku-5-5".to_string(),
        }
    );
    // One reviewable route among several, a route that cannot be known
    // before dispatch, or no roster at all: sent, with a warning.
    assert_eq!(
        check_worker_routes(&[known.clone(), alias.clone()]),
        WorkerRouteCheck::Unknown
    );
    assert_eq!(
        check_worker_routes(&[alias, None]),
        WorkerRouteCheck::Unknown
    );
    assert_eq!(
        check_worker_routes(&[known, None]),
        WorkerRouteCheck::Unknown
    );
    assert_eq!(check_worker_routes(&[]), WorkerRouteCheck::Unknown);
}

#[test]
fn production_source_ends_at_the_trailing_tests_module_only() {
    let text = "#[cfg(test)]\nmod seam {}\nfn real() {}\n#[cfg(test)]\nmod tests {\n}\n";
    let production = production_source(text);
    assert!(production.contains("fn real()"));
    assert!(!production.contains("mod tests"));
    assert_eq!(production_source("fn only() {}"), "fn only() {}");
}

/// Only the owner's Send route mints a hand-off goal, only the native landing
/// records a landed commit, and native status is bound in exactly two places.
/// Every production occurrence (definition or call) is pinned per file, so a
/// new caller anywhere, in an allowed file or not, fails here.
#[test]
fn only_the_send_route_mints_and_only_the_landing_records() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let server = src.join("../goose-server/src");
    // (needle, [(file suffix, production occurrences)])
    let pinned: [(&str, &[(&str, usize)]); 3] = [
        (
            "mint_owner_handoff_goal(",
            &[
                ("goose/src/owner_handoff.rs", 1),
                ("routes/growth_actions.rs", 1),
            ],
        ),
        (
            "owner_handoff::record_landing(",
            &[("goose/src/decisions_effects.rs", 1)],
        ),
        (
            "bind_new_goal_tx(",
            &[
                ("goose/src/goal_attempts.rs", 1),
                ("goose/src/owner_handoff.rs", 1),
                ("platform_extensions/orchestrator.rs", 1),
            ],
        ),
    ];
    let mut seen = vec![0usize; pinned.len()];
    let mut stack = vec![src.join("src"), server];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let shown = path.to_string_lossy().replace('\\', "/");
            if shown.ends_with("_tests.rs") || !shown.ends_with(".rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let production = production_source(&text);
            for (index, (needle, allowed)) in pinned.iter().enumerate() {
                let found = production.matches(needle).count();
                let expected = allowed
                    .iter()
                    .find(|(suffix, _)| shown.ends_with(suffix))
                    .map_or(0, |(_, count)| *count);
                assert_eq!(found, expected, "{shown}: occurrences of {needle}");
                seen[index] += found;
            }
        }
    }
    for (index, (needle, allowed)) in pinned.iter().enumerate() {
        let total: usize = allowed.iter().map(|(_, count)| count).sum();
        assert_eq!(seen[index], total, "{needle}: files were not scanned");
    }
}
