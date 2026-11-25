//! Stress scenarios: decisions + effect outbox (risk_gate), the part of the goal
//! engine's lifecycle that is reachable through public API.
//!
//! The worker-preparation scenarios ("Prepared worktree is not pristine") live
//! in-crate in `crates/goose/src/stress_scenarios_d/` because
//! `goal_candidates::validate_prepared_head` is `pub(crate)`.

use permagent::decisions::{self, AnswerError, DecisionAnswer, ACTOR_JESSE};
use permagent::session::spectral_schema::init_spectral_db;
use permagent::steward::hygiene::{self, RepoHygieneProposal};
use permagent_stress::{scenario, Spec};
use sqlx::{Pool, Sqlite};

async fn fresh_pool() -> Pool<Sqlite> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(4)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    // A shared in-memory DB per connection would be a different DB; use one conn.
    drop(pool);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    init_spectral_db(&pool).await.unwrap();
    permagent::session::spectral_schema::apply_briefings_schema(&pool).await.unwrap();
    pool
}

async fn approved_hygiene_decision(
    pool: &Pool<Sqlite>,
    class: &str,
    repo: &std::path::Path,
    worktree: Option<&std::path::Path>,
    branch: Option<&str>,
) -> String {
    let id = hygiene::propose_repo_hygiene(
        pool,
        RepoHygieneProposal {
            action_class: class.to_string(),
            repo_path: repo.to_string_lossy().to_string(),
            worktree_path: worktree.map(|w| w.to_string_lossy().to_string()),
            branch: branch.map(str::to_string),
            evidence: vec!["stress fixture".to_string()],
            headline: "Tidy up: stress".to_string(),
            project_id: None,
        },
    )
    .await
    .unwrap()
    .expect("proposal files");
    decisions::answer_decision(
        pool,
        &id,
        &DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        },
        ACTOR_JESSE,
    )
    .await
    .map_err(|e| format!("{e:?}"))
    .unwrap();
    id
}

/// Drain until the effect settles, forcing the retry backoff to be due.
async fn drain_until_settled(pool: &Pool<Sqlite>, decision_id: &str) -> (String, i64, String) {
    for _ in 0..8 {
        permagent::decisions_effects::drain_effect_outbox(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE effect_outbox SET next_attempt_at = '1970-01-01T00:00:00.000Z' WHERE status = 'pending'")
            .execute(pool)
            .await
            .unwrap();
    }
    let row: (String, i64, Option<String>) = sqlx::query_as(
        "SELECT status, attempts, last_error FROM effect_outbox WHERE decision_id = ?",
    )
    .bind(decision_id)
    .fetch_one(pool)
    .await
    .unwrap();
    (row.0, row.1, row.2.unwrap_or_default())
}

/// B-8 (inferred failure 2). Live: 7 approved risk_gate effects died with
/// "cannot read <path> as a git ...". Correct behaviour: <= 5 attempts, then
/// `dead`, AND an owner-visible notice within the drain cycle.
#[test]
fn approved_branch_delete_on_a_non_git_path_dies_loudly_not_silently() {
    scenario!(Spec::new("goal_engine", 5, 120), |sb| async move {
        let pool = fresh_pool().await;
        let plain = sb.work_dir().join("not-a-repo");
        std::fs::create_dir_all(&plain).unwrap();
        let id = approved_hygiene_decision(
            &pool,
            hygiene::ACTION_REPO_BRANCH_DELETE,
            &plain,
            None,
            Some("feature/old"),
        )
        .await;
        let (status, attempts, err) = drain_until_settled(&pool, &id).await;
        // Evidence line for the report.
        eprintln!("STRESS-EVIDENCE b8 branch_delete: status={status} attempts={attempts} err={err}");
        assert!(err.contains("git"), "live error class not reproduced: {err}");
        assert_eq!(status, "dead", "effect must end dead, got {status} ({attempts} attempts)");
        assert!(attempts <= 5, "attempts {attempts} > 5");
        let notices = permagent::briefings::unacknowledged(&pool, 50).await;
        assert!(
            notices.iter().any(|b| b.kind == "effect_dead_letter"),
            "no owner-visible dead-letter notice; briefings: {:?}",
            notices.iter().map(|b| b.kind.clone()).collect::<Vec<_>>()
        );
    });
}

#[test]
fn approved_worktree_reap_on_a_non_git_path_dies_loudly_not_silently() {
    scenario!(Spec::new("goal_engine", 5, 120), |sb| async move {
        let pool = fresh_pool().await;
        let plain = sb.work_dir().join("not-a-repo");
        let wt = sb.work_dir().join("a-worktree");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let id = approved_hygiene_decision(
            &pool,
            hygiene::ACTION_REPO_WORKTREE_REAP,
            &plain,
            Some(&wt),
            None,
        )
        .await;
        let (status, attempts, err) = drain_until_settled(&pool, &id).await;
        eprintln!("STRESS-EVIDENCE b8 worktree_reap: status={status} attempts={attempts} err={err}");
        assert_eq!(status, "dead", "got {status} after {attempts} attempts: {err}");
        assert!(attempts <= 5);
        assert!(wt.exists(), "a non-repo worktree dir must never be removed");
        let notices = permagent::briefings::unacknowledged(&pool, 50).await;
        assert!(notices.iter().any(|b| b.kind == "effect_dead_letter"));
    });
}

/// Second dead effect later: the notice fires only on the 0 -> non-zero
/// transition (by design). Pin that a SECOND dead effect while one is already
/// dead is still reachable through the daily digest, not silent: the dead list
/// must show both.
#[test]
fn a_second_dead_effect_is_listed_by_dead_effects() {
    scenario!(Spec::new("goal_engine", 3, 120), |sb| async move {
        let pool = fresh_pool().await;
        let plain = sb.work_dir().join("not-a-repo");
        std::fs::create_dir_all(&plain).unwrap();
        let a = approved_hygiene_decision(&pool, hygiene::ACTION_REPO_BRANCH_DELETE, &plain, None, Some("a")).await;
        let _ = drain_until_settled(&pool, &a).await;
        let b = approved_hygiene_decision(&pool, hygiene::ACTION_REPO_BRANCH_DELETE, &plain, None, Some("b")).await;
        let _ = drain_until_settled(&pool, &b).await;
        let dead = permagent::decisions_effects::dead_effects(&pool).await.unwrap();
        assert_eq!(dead.len(), 2, "{dead:?}");
        assert!(dead.iter().all(|d| d.last_error.contains("git")));
    });
}

/// B-10: answering the same decision from two devices at once.
#[test]
fn answering_a_decision_twice_concurrently_creates_exactly_one_effect() {
    scenario!(Spec::new("goal_engine", 20, 120), |sb| async move {
        let pool = fresh_pool().await;
        let plain = sb.work_dir().join("proj");
        std::fs::create_dir_all(&plain).unwrap();
        let id = hygiene::propose_repo_hygiene(
            &pool,
            RepoHygieneProposal {
                action_class: hygiene::ACTION_REPO_BRANCH_DELETE.to_string(),
                repo_path: plain.to_string_lossy().to_string(),
                worktree_path: None,
                branch: Some("x".to_string()),
                evidence: vec![],
                headline: "Tidy up: x".to_string(),
                project_id: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        let ans = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        let (a, b) = tokio::join!(
            decisions::answer_decision(&pool, &id, &ans, ACTOR_JESSE),
            decisions::answer_decision(&pool, &id, &ans, ACTOR_JESSE)
        );
        let oks = [a.is_ok(), b.is_ok()].iter().filter(|x| **x).count();
        assert_eq!(oks, 1, "exactly one answer must win");
        let loser = if a.is_err() { a } else { b };
        assert!(
            matches!(loser, Err(AnswerError::AlreadyResolved(_))),
            "the loser must get a clear already-answered error"
        );
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM effect_outbox WHERE decision_id = ?")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1, "exactly one effect row");
    });
}
