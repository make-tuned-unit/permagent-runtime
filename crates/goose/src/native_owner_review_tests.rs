use super::*;

#[test]
fn a_legacy_candidate_and_an_unknown_worker_family_are_named_for_the_owner() {
    let legacy = format!(
        "{} (attempt 1)",
        goal_candidates::DISPATCH_COVERAGE_INCOMPLETE
    );
    assert_eq!(evidence_refusal(&legacy), LEGACY_CANDIDATE);
    let unknown = format!(
        "{} (worker route custom_alias/claude-haiku-5-5)",
        goal_candidates::WORKER_FAMILY_UNKNOWN
    );
    let refusal = evidence_refusal(&unknown);
    assert!(refusal.starts_with(&unknown), "{refusal}");
    assert!(refusal.ends_with(WORKER_FAMILY_REMEDY), "{refusal}");
    assert!(
        refusal.contains("redo this work as a new goal"),
        "{refusal}"
    );
    assert!(
        refusal.chars().count() <= VIEW_REASON_MAX_CHARS,
        "{refusal}"
    );
    assert!(evidence_refusal("Paid hold has no matching authorization")
        .starts_with("cannot pick an independent reviewer: "));
}

#[test]
fn only_an_explicit_approve_is_not_a_failure_state() {
    assert_eq!(state_for_outcome("request_changes"), STATE_NOT_APPROVED);
    assert_eq!(state_for_outcome("uncertain"), STATE_UNCERTAIN);
    for outcome in [
        "unreachable",
        "budget",
        "diff_too_large",
        "refused",
        "interrupted",
        "approved",
    ] {
        // `approved` never reaches this mapping: an approval without its
        // binding is a failure, never a landing.
        assert_eq!(state_for_outcome(outcome), STATE_FAILED, "{outcome}");
    }
}

#[test]
fn the_review_time_limit_is_the_reviewer_gate_budget() {
    let limit = review_time_limit();
    assert!(limit.as_secs() > 0);
}

/// Only the owner's HTTP route starts a review job, and only the job runner
/// (and its recovery) lands one: production callers are pinned here.
#[test]
fn only_the_route_and_the_runner_start_or_land_an_owner_review() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let server = src.join("../goose-server/src");
    let needles = [
        "owner_review::request(",
        "owner_review::spawn(",
        "owner_review::run_job(",
        "land_owner_reviewed_candidate(",
    ];
    let allowed = [
        "routes/decisions.rs",
        "native_owner_review.rs",
        "decisions_effects.rs",
    ];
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
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            // Only a file's trailing tests module may call them. Splitting at
            // the first `#[cfg(test)]` item instead once left almost all of
            // the orchestrator unscanned (its first test seam is near the top).
            if shown.ends_with("_tests.rs") {
                continue;
            }
            let production = crate::owner_handoff::production_source(&text);
            if needles.iter().any(|needle| production.contains(needle)) {
                assert!(
                    allowed.iter().any(|ok| shown.ends_with(ok)),
                    "{shown} calls an owner-review entry point"
                );
            }
        }
    }
}

async fn review_fixture_pool() -> Pool<Sqlite> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::session::spectral_schema::init_spectral_db(&pool)
        .await
        .unwrap();
    apply_schema(&pool).await.unwrap();
    pool
}

async fn insert_finished_review(pool: &Pool<Sqlite>, job: &str, head: &str, state: &str) {
    sqlx::query(
        "INSERT INTO native_owner_review_jobs (job_id, decision_id, goal_id, attempt_id, \
         candidate_head, trunk_head, contract_sha256, worktree_path, requested_by, \
         requested_principal, state, boot_id, time_limit_secs, created_at, finished_at) \
         VALUES (?, ?, 'goal-1', 'attempt-1', ?, 'trunk', 'digest', '/tmp/wt', 'jesse', \
         'master', ?, 'boot', 600, ?, ?)",
    )
    .bind(job)
    .bind(format!("decision-{job}"))
    .bind(head)
    .bind(state)
    .bind(format!("2026-11-17T00:00:0{job}.000Z"))
    .bind(format!("2026-11-17T00:01:0{job}.000Z"))
    .execute(pool)
    .await
    .unwrap();
}

async fn view_of_job(pool: &Pool<Sqlite>, job: &str) -> OwnerReviewView {
    let decision = format!("decision-{job}");
    let job = latest_job_for_decision(pool, &decision)
        .await
        .unwrap()
        .unwrap();
    view(pool, &job).await.unwrap()
}

/// The card must never offer a review `request` would refuse: both read the
/// same rule.
#[tokio::test]
async fn the_view_offers_another_review_only_when_a_request_would_be_accepted() {
    let pool = review_fixture_pool().await;

    insert_finished_review(&pool, "1", "head-a", STATE_UNCERTAIN).await;
    assert_eq!(
        review_again_blocked(&pool, "goal-1", "head-a")
            .await
            .unwrap(),
        None
    );
    let uncertain = view_of_job(&pool, "1").await;
    assert!(uncertain.can_review_again);
    assert_eq!(uncertain.review_again_blocked, None);

    // The reviewer then asks for changes: the commit can only be sent back.
    insert_finished_review(&pool, "2", "head-a", STATE_NOT_APPROVED).await;
    assert_eq!(
        review_again_blocked(&pool, "goal-1", "head-a")
            .await
            .unwrap(),
        Some(BLOCKED_CHANGES_REQUESTED)
    );
    let changes = view_of_job(&pool, "2").await;
    assert!(!changes.can_review_again);
    assert_eq!(
        changes.review_again_blocked,
        Some(BLOCKED_CHANGES_REQUESTED)
    );
    assert_eq!(changes.reviews_of_this_commit, 2);

    // A new commit (the send-back's result) starts clean.
    assert_eq!(
        review_again_blocked(&pool, "goal-1", "head-b")
            .await
            .unwrap(),
        None
    );

    // Three answered reviews without an approval reach the cap.
    for job in ["3", "4", "5"] {
        insert_finished_review(&pool, job, "head-c", STATE_UNCERTAIN).await;
    }
    let capped = view_of_job(&pool, "5").await;
    assert!(!capped.can_review_again);
    assert_eq!(capped.review_again_blocked, Some(BLOCKED_CAP_REACHED));

    // An outage does not count, and leaves another review available.
    insert_finished_review(&pool, "6", "head-d", STATE_FAILED).await;
    let failed = view_of_job(&pool, "6").await;
    assert!(failed.can_review_again);
    assert_eq!(failed.review_again_blocked, None);
}
