//! Integration-wiring proofs for the growth action lifecycle (#1048) through
//! the real HTTP router (`routes::growth_actions::routes`) against an AppState
//! rooted at a throwaway PERMAGENT_PATH_ROOT.
//!
//! These exist because the unit tests in `routes::growth_actions` stop at the
//! pure predicates. `verify_mode` was tested by asserting that a row with a
//! `verified_at` returns `Recheck` — which is its definition, not its effect —
//! and `reject_pointless_archive` the same way. Both guards are enforced at
//! call sites inside handlers, so deleting the `&& !rechecking` from the status
//! write, or the whole `if rechecking { return }` branch, left every test in
//! the crate green while a second Verify click re-stamped `verified_at` and
//! dragged a judged action back into measurement. `verified_at` is the pivot
//! `metrics::pivot_date` measures every comparison window from, so that is a
//! silent, data-visible corruption of a finished experiment.
//!
//! The claim that this could not be written ("the handler needs an `AppState`
//! and there is no such harness in this crate") is false: sixteen files in this
//! directory build exactly this harness. roadmap_wiring.rs is the pattern.
//!
//! Runs as its own integration-test binary (own process): PERMAGENT_PATH_ROOT
//! and the startup singletons are per-process, so this is the single test in
//! the binary (same pattern as decision_wiring.rs).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::path::Path;
use std::process::Command;
use tower::ServiceExt;

use permagent::growth::store::{self as growth_store, ActionSeed};
use permagent::projects::{self, CreateProject};

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

/// Poll the board until its review has ended, for up to a minute. The review runs
/// on its own task, and on a loaded machine it can take far longer than usual.
///
/// The board is then read once more. A response that began while the review was
/// finishing can pair the new review with the counts from before it.
async fn board_after_review(app: &axum::Router, uri: &str) -> serde_json::Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let resp = app.clone().oneshot(req("GET", uri, None)).await.unwrap();
        let board = body_json(resp).await;
        let ended = board["generating"] == serde_json::Value::Bool(false);
        if !ended && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            continue;
        }
        let resp = app.clone().oneshot(req("GET", uri, None)).await.unwrap();
        return body_json(resp).await;
    }
}

fn req(method: &str, uri: &str, body: Option<serde_json::Value>) -> Request<Body> {
    let builder = Request::builder()
        .uri(uri)
        .method(method)
        .header("content-type", "application/json");
    match body {
        Some(b) => builder.body(Body::from(b.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

/// A frozen baseline in the shape `sweep::Baseline` deserialises, so the
/// re-check path can be asserted to hand back THIS one rather than a
/// recomputed one.
fn baseline() -> serde_json::Value {
    serde_json::json!({
        "metric": "sessions",
        "dir": "up",
        "pivot": "2026-08-13",
        "takenAt": "2026-08-12T00:00:00Z",
        "before": {},
        "weekly": [4.0, 6.0],
        "earliestEvent": null
    })
}

fn seed(title: &str) -> ActionSeed {
    ActionSeed {
        title: title.into(),
        recommendation: format!("recommendation for {title}"),
        category: Some("aeo".into()),
        artifact_kind: Some("prompt".into()),
        artifact: None,
        target_metric: Some("sessions".into()),
        target_dir: Some("up".into()),
        detail: None,
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_growth_action_lifecycle_holds_through_the_router() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", tmp.path());

    let state = permagent_daemon::state::AppState::new(true).await.unwrap();
    let app = permagent_daemon::routes::growth_actions::routes(state.clone());
    let pool = state.session_manager().pool_clone().await.unwrap();

    let project = projects::create_project(
        &pool,
        CreateProject {
            name: "GrocerySaver".to_string(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // A failed/cancelled harness exit must not mark unimplemented work done.
    let unfinished = growth_store::upsert_suggested(
        &pool,
        &project.id,
        &seed("Instrument missing CTA visibility"),
    )
    .await
    .unwrap();
    let complete_uri = format!(
        "/api/projects/{}/growth-actions/{}/complete-from-harness",
        project.id, unfinished.id
    );
    let response = app
        .clone()
        .oneshot(req("POST", &complete_uri, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["implemented"], false);
    assert_eq!(body["verified"], false);
    assert_eq!(body["identity"]["status"], growth_store::STATUS_SUGGESTED);
    let stored = growth_store::get(&pool, &project.id, &unfinished.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.status, growth_store::STATUS_SUGGESTED);
    assert!(stored.verified_at.is_none());

    // A later, unrelated commit used to pass the broad git check for an
    // action whose recommendation names no file. Terminal exit did not prove
    // that this action launched a goal or produced that commit.
    let unrelated_repo = tmp.path().join("unrelated-repo");
    std::fs::create_dir_all(&unrelated_repo).unwrap();
    git(&unrelated_repo, &["init", "--initial-branch=main"]);
    git(
        &unrelated_repo,
        &["config", "user.email", "test@permagent.local"],
    );
    git(&unrelated_repo, &["config", "user.name", "Growth Test"]);
    let unrelated_project = projects::create_project(
        &pool,
        CreateProject {
            name: "Unrelated commit".into(),
            root_path: Some(unrelated_repo.to_string_lossy().to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let unrelated_action = growth_store::upsert_suggested(
        &pool,
        &unrelated_project.id,
        &seed("Improve event detail navigation"),
    )
    .await
    .unwrap();
    std::fs::write(
        unrelated_repo.join("README.md"),
        "Unrelated documentation\n",
    )
    .unwrap();
    git(&unrelated_repo, &["add", "README.md"]);
    git(
        &unrelated_repo,
        &["commit", "-m", "Update unrelated documentation"],
    );
    let since = format!("--since={}", unrelated_action.created_at);
    assert!(
        !git(&unrelated_repo, &["log", &since, "--format=%H"]).is_empty(),
        "the later commit must be visible to the old broad git check"
    );
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!(
                "/api/projects/{}/growth-actions/{}/complete-from-harness",
                unrelated_project.id, unrelated_action.id
            ),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let completion = body_json(response).await;
    assert_eq!(completion["implemented"], false, "{completion}");
    assert_eq!(completion["verified"], false, "{completion}");
    assert_eq!(
        completion["identity"]["status"],
        growth_store::STATUS_SUGGESTED
    );
    let unchanged = growth_store::get(&pool, &unrelated_project.id, &unrelated_action.id)
        .await
        .unwrap()
        .unwrap();
    assert!(unchanged.verified_at.is_none());
    assert!(unchanged.verified_commit.is_none());
    assert!(unchanged.baseline_json.is_none());

    // Explicit human status remains deliberate; a later failed verification
    // callback cannot silently undo it either.
    growth_store::set_status(
        &pool,
        &project.id,
        &unfinished.id,
        growth_store::STATUS_DONE,
        None,
    )
    .await
    .unwrap();
    let response = app
        .clone()
        .oneshot(req("POST", &complete_uri, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["verified"], false);
    assert_eq!(body["identity"]["status"], growth_store::STATUS_DONE);

    // ── A finished experiment: verified, measured, judged ──
    let action = growth_store::upsert_suggested(&pool, &project.id, &seed("Add FAQPage schema"))
        .await
        .unwrap();
    let frozen = baseline().to_string();
    growth_store::record_verification(
        &pool,
        &project.id,
        &action.id,
        growth_store::VerificationEvidence {
            baseline_json: Some(&frozen),
            ..growth_store::VerificationEvidence::new("git_commit", "2026-08-12T00:00:00Z")
        },
    )
    .await
    .unwrap();
    let tracked_before = growth_store::get(&pool, &project.id, &action.id)
        .await
        .unwrap()
        .unwrap();
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!(
                "/api/projects/{}/growth-actions/{}/complete-from-harness",
                project.id, action.id
            ),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await["implemented"], true);
    let tracked_after = growth_store::get(&pool, &project.id, &action.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tracked_after, tracked_before,
        "an already-tracked callback is read-only"
    );
    growth_store::set_status(
        &pool,
        &project.id,
        &action.id,
        growth_store::STATUS_JUDGED,
        None,
    )
    .await
    .unwrap();

    let before = growth_store::get(&pool, &project.id, &action.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.verified_at.as_deref(), Some("2026-08-12T00:00:00Z"));

    // ── Re-check: reports, never records ──
    // The body is what the card actually sends: `targetBody()` always supplies
    // the row's own pre-registration, which is what used to drive the
    // `set_status(.., STATUS_DONE, supplied)` write on every click.
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &format!(
                "/api/projects/{}/growth-actions/{}/verify",
                project.id, action.id
            ),
            Some(serde_json::json!({ "targetMetric": "sessions", "targetDir": "up" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let payload = body_json(resp).await;
    assert_eq!(payload["verified"], true, "the stored fact is reported");
    // The frozen baseline is handed back rather than recomputed: `pivot` is the
    // day every comparison window is measured from, and it is still the one
    // stored at first verification.
    assert_eq!(payload["baseline"]["pivot"], "2026-08-13");
    assert_eq!(payload["baseline"]["weekly"], serde_json::json!([4.0, 6.0]));

    let after = growth_store::get(&pool, &project.id, &action.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.verified_at, before.verified_at,
        "the measurement pivot must not move: every comparison window is \
         measured from it, and sliding it forward against a baseline frozen \
         days earlier computes the verdict with the result already in view"
    );
    assert_eq!(
        after.status,
        growth_store::STATUS_JUDGED,
        "a judged action must not be dragged back into measurement"
    );

    // ── Archiving a judged action: allowed, and it leaves the board ──
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &format!(
                "/api/projects/{}/growth-actions/{}/status",
                project.id, action.id
            ),
            Some(serde_json::json!({ "status": "archived" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["status"], "archived");
    let active = growth_store::board(&pool, &project.id).await.unwrap();
    assert_eq!(active.len(), 1, "archiving takes this action off the board");
    assert_eq!(
        active[0].id, unfinished.id,
        "the earlier manually completed action remains on the board"
    );

    // ── Archiving something nothing has happened to: refused, with a reason ──
    let untouched =
        growth_store::upsert_suggested(&pool, &project.id, &seed("Rewrite the homepage"))
            .await
            .unwrap();
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &format!(
                "/api/projects/{}/growth-actions/{}/status",
                project.id, untouched.id
            ),
            Some(serde_json::json!({ "status": "archived" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    // REGRESSION: this body used to be `text/plain`, and the UI parses every
    // error body as JSON — so this carefully worded refusal reached the user as
    // the literal string "Unknown error". `apiFetch` reads `.message`.
    let refusal = body_json(resp).await;
    assert!(
        refusal["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Dismiss it instead"),
        "the refusal has to survive as JSON the UI can read: {refusal}"
    );

    // ── Dismissal is that exit, and it is reachable over the same route ──
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &format!(
                "/api/projects/{}/growth-actions/{}/status",
                project.id, untouched.id
            ),
            Some(serde_json::json!({ "status": "dismissed" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["status"], "dismissed");

    // ── A dismissed action is dismissible from ANY status ──
    //
    // REGRESSION for the user report of 2026-08-19: "some of the actions I am
    // seeing in the Grow tab are stale ones that I already ran. I should be
    // able to dismiss it." The panel used to offer the control only on
    // `suggested`; the route has always accepted it from anywhere, and the
    // panel now keys on the durable row instead of a status allowlist, so this
    // pins that the server half of that pairing is real.
    let already_done = growth_store::upsert_suggested(&pool, &project.id, &seed("Add alt text"))
        .await
        .unwrap();
    growth_store::set_status(
        &pool,
        &project.id,
        &already_done.id,
        growth_store::STATUS_DONE,
        None,
    )
    .await
    .unwrap();
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &format!(
                "/api/projects/{}/growth-actions/{}/status",
                project.id, already_done.id
            ),
            Some(serde_json::json!({ "status": "dismissed" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["status"], "dismissed");

    // ── The board splits Actions from Tracking ──
    //
    // The user, 2026-08-19: "once a verified action was taken it should
    // disappear from the list of Actions and go into a tracker view". It is
    // MOVED, never hidden — #1053 kept in-flight work on the board precisely so
    // the sweep could not measure something the user could no longer see.
    let resp = app
        .clone()
        .oneshot(req(
            "GET",
            &format!("/api/projects/{}/growth-actions", project.id),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let board = body_json(resp).await;
    let titles = |key: &str| -> Vec<String> {
        board[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["title"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    assert_eq!(
        titles("actions"),
        vec!["Instrument missing CTA visibility"],
        "the manually completed action remains available on the active board"
    );
    assert_eq!(
        board["actions"][0]["identity"]["status"],
        growth_store::STATUS_DONE
    );
    // The verified-then-judged action from the top of this test was archived,
    // so it is on the shelf rather than in Tracking — and its frozen baseline
    // travels with it, which is what the Tracking card renders the verdict
    // against.
    assert_eq!(titles("archived"), vec!["Add FAQPage schema"]);
    assert_eq!(
        board["archived"][0]["identity"]["baseline"]["pivot"], "2026-08-13",
        "the frozen baseline has to reach the card: {board}"
    );

    // ── Starting a suggestion: Send / Start mark it in progress ──
    //
    // Before this the server could not tell a card the owner was working on
    // from one they never opened, and a Review that replaces untouched advice
    // must never replace work in flight.
    let to_start = growth_store::upsert_suggested(&pool, &project.id, &seed("Cut the signup form"))
        .await
        .unwrap();
    let status_uri = |id: &str| format!("/api/projects/{}/growth-actions/{id}/status", project.id);
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &status_uri(&to_start.id),
            Some(serde_json::json!({ "status": "in_progress" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let started = body_json(resp).await;
    assert_eq!(started["status"], "in_progress");
    assert!(
        started["startedAt"].is_string(),
        "starting records when: {started}"
    );
    // Starting freezes what it is measured on (phase 4): the claim and the
    // baseline are fixed now, not when the change is later verified.
    assert_eq!(started["tracking"]["frozenAtStart"], true, "{started}");
    assert_eq!(started["tracking"]["metric"], "sessions", "{started}");

    // Only a suggestion can be started: a done action is not dragged back.
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &status_uri(&unfinished.id),
            Some(serde_json::json!({ "status": "in_progress" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(
        growth_store::get(&pool, &project.id, &unfinished.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        growth_store::STATUS_DONE
    );

    // Superseding is a review's write, never a hand-set status.
    let untouched_now =
        growth_store::upsert_suggested(&pool, &project.id, &seed("Put the answer above the fold"))
            .await
            .unwrap();
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &status_uri(&untouched_now.id),
            Some(serde_json::json!({ "status": "superseded" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        growth_store::get(&pool, &project.id, &untouched_now.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        growth_store::STATUS_SUGGESTED
    );

    // ── A review outlives the request that asked for it ──
    //
    // REGRESSION for the user report of 2026-08-19: "I pressed Review my
    // analytics and then clicked another tab, when I went back it looks like it
    // stopped running." The generation used to run inside this handler, so the
    // whole feature was hostage to one HTTP request and the only record that it
    // was happening was a `useState` in the component that issued it.
    //
    // No provider is configured here, so the review fails fast — which is the
    // point: what is asserted is that the POST answers immediately and the work
    // then completes on its own, writing its reason where the next GET finds
    // it, with no client holding anything open.
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/projects/{}/growth-actions/generate", project.id),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let started = body_json(resp).await;
    assert!(
        started.get("actions").is_some(),
        "the POST answers with the board as it stands, not with nothing: {started}"
    );

    // The review is running (or has already finished) on a task of its own.
    // Poll the same surface the panel polls until it reports itself done.
    let settled = board_after_review(
        &app,
        &format!("/api/projects/{}/growth-actions", project.id),
    )
    .await;
    assert_eq!(
        settled["generating"],
        serde_json::Value::Bool(false),
        "the review has to finish on its own: {settled}"
    );
    assert!(
        settled["reason"].is_string(),
        "a review that ran with nobody waiting still records what it found: {settled}"
    );

    // ── A review that could not generate replaces nothing ──
    //
    // This project has no analytics, so the review stops before any model
    // call. Untouched advice is only ever replaced by a review that produced
    // something to replace it with; anything less leaves the board as it was.
    assert_eq!(
        growth_store::get(&pool, &project.id, &untouched_now.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        growth_store::STATUS_SUGGESTED,
        "a review that produced nothing must not wipe the board"
    );
    assert_eq!(
        growth_store::get(&pool, &project.id, &to_start.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        growth_store::STATUS_IN_PROGRESS
    );
    // …and it is still recorded, with what it read and how the fresh pull went,
    // so the header can say why the board did not change.
    let last = &settled["lastReview"];
    assert_eq!(last["outcome"], "not_ready", "{settled}");
    assert_eq!(last["supersededCount"], 0, "{settled}");
    assert!(last["drainStatus"].is_string(), "{settled}");
    assert!(last["windowStart"].is_string(), "{settled}");
    assert!(last["finishedAt"].is_string(), "{settled}");
    assert_eq!(settled["superseded"], serde_json::json!([]), "{settled}");
    assert!(
        settled["untouchedSuggestions"].as_u64().unwrap_or(0) >= 1,
        "the panel can name what the next review would replace: {settled}"
    );
    let reviews = growth_store::reviews_for_project(&pool, &project.id)
        .await
        .unwrap();
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].outcome, growth_store::REVIEW_NOT_READY);

    // ── Phase 2: the diagnosis is stored and named even when nothing ran ──
    //
    // No analytics at all is itself a finding: collection has not started, so
    // measurement is the bottleneck — said, not left blank.
    assert!(
        reviews[0].diagnosis_json.is_some(),
        "the diagnosis is stored"
    );
    assert_eq!(last["bottleneck"], "measurement", "{settled}");
    assert_eq!(
        last["diagnosis"]["bottleneck"]["rule"], "R0_measurement",
        "{settled}"
    );

    // ── The goal: overridable by the owner, handed back on request ──
    let goal_uri = format!("/api/projects/{}/growth-goal", project.id);
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &goal_uri,
            Some(serde_json::json!({ "event": "signup_completed" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let chosen = body_json(resp).await;
    assert_eq!(chosen["goal"]["event"], "signup_completed", "{chosen}");
    assert_eq!(chosen["goal"]["source"], "owner", "{chosen}");
    // Stored exactly as the metadata contract names it.
    let stored = projects::get_project(&pool, &project.id)
        .await
        .unwrap()
        .unwrap()
        .metadata_json["growth_goal"]
        .clone();
    assert_eq!(stored["source"], "owner", "{stored}");
    assert!(stored["inferred_at"].is_string(), "{stored}");

    // A name no site could send is refused with a reason the panel can show.
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &goal_uri,
            Some(serde_json::json!({ "event": "drop table" })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body_json(resp).await["message"].is_string());

    // The board carries it, so the panel needs no second request.
    let resp = app
        .clone()
        .oneshot(req(
            "GET",
            &format!("/api/projects/{}/growth-actions", project.id),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(body_json(resp).await["goal"]["event"], "signup_completed");

    // Handing it back re-infers: nothing here names an outcome, so the goal is
    // an explicit none, not the owner's leftover choice.
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &goal_uri,
            Some(serde_json::json!({ "event": null })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let handed_back = body_json(resp).await;
    assert_eq!(handed_back["goal"]["source"], "inferred", "{handed_back}");
    assert!(handed_back["goal"]["event"].is_null(), "{handed_back}");
    assert!(handed_back["candidates"].is_array(), "{handed_back}");

    // ── A review through the route, behind stub seams (Grow phase 3) ──
    //
    // POST /generate spawns the review and answers at once; GET then reports
    // it running until the spawned task finishes. With the seams installed the
    // analyst is a stub and the Council is off: nothing here can reach a
    // provider, and nothing does. What comes back must be the analyst's
    // validated, ranked set — an invented play ID dropped and counted — with
    // the header naming the model, the spend against the cap, and why the
    // Council did not sit.
    let reviewed = projects::create_project(
        &pool,
        CreateProject {
            name: "Evntally".to_string(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for i in 0..30 {
        sqlx::query(
            "INSERT INTO analytics_events (project_id, kind, path, session_id, is_bot)
             VALUES (?1, 'pageview', '/', ?2, 0)",
        )
        .bind(&reviewed.id)
        .bind(format!("s{}", i % 9))
        .execute(&pool)
        .await
        .unwrap();
    }
    let stale =
        growth_store::upsert_suggested(&pool, &reviewed.id, &seed("Rewrite the homepage hero"))
            .await
            .unwrap();
    let rec = |title: &str, play: &str| {
        serde_json::json!({
            "title": title,
            "bucket": "traffic",
            "category": "acquisition",
            "hypothesis": "The pages that should earn search traffic are not indexable.",
            "change": format!("recommendation for {title}"),
            "evidence": "30 pageviews over 9 sessions",
            "diagnosisRefs": ["D-TREND-sessions"],
            "playbookRefs": [{"id": play, "claim": "make the pages indexable"}],
            "artifactKind": "prompt",
            "artifact": format!("In this repo, {title}."),
            "effort": "S",
            "impact": {"reach": 9, "liftLow": 0.1, "liftHigh": 0.3},
            "measurementPlan": {"metric": "sessions", "dir": "up", "target": 20}
        })
    };
    let reply = serde_json::json!({
        "diagnoses": [{"question": "drop_off", "answer": "Too little traffic to tell.",
                       "refs": ["D-TREND-sessions"]}],
        "recommendations": [
            rec("Make the blog indexable and linked", "ACQ-INDEXATION-FIX"),
            rec("Invented advice", "GEP-UX-04")
        ]
    })
    .to_string();
    use permagent::council::debate::{MemberCallResult, MemberCaller};
    use permagent_daemon::routes::growth_actions::{
        install_review_seams, AnalystRequest, GenerateFuture, Generated, ReviewSeams,
    };
    struct NoSeat;
    #[async_trait::async_trait]
    impl MemberCaller for NoSeat {
        async fn complete(
            &self,
            _provider: &str,
            _model: &str,
            _system: &str,
            _user: &str,
        ) -> Result<MemberCallResult, String> {
            panic!("the Council is off; no seat may be called")
        }
    }
    install_review_seams(Some(ReviewSeams {
        analyst: std::sync::Arc::new(move |_req: AnalystRequest| -> GenerateFuture {
            let text = reply.clone();
            Box::pin(async move {
                Ok(Generated {
                    text,
                    model: Some("anthropic/claude-opus-5-5".into()),
                    input_tokens: Some(2_000),
                    output_tokens: Some(500),
                })
            })
        }),
        route: Ok(permagent::growth::analyst::AnalystRoute {
            route: permagent::growth::analyst::ModelRoute {
                provider: "anthropic".into(),
                model: "claude-opus-5-5".into(),
            },
            requested: permagent::growth::analyst::DEFAULT_ANALYST_MODEL.into(),
            fallback: None,
        }),
        cap_usd: 1.0,
        council: std::sync::Arc::new(NoSeat),
        roster: permagent::council::grow::Roster::default(),
    }));

    // A review replaces only suggestions created BEFORE it started; make sure
    // the clock has moved past the seeded one.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let board_uri = format!("/api/projects/{}/growth-actions", reviewed.id);
    let resp = app
        .clone()
        .oneshot(req("POST", &format!("{board_uri}/generate"), None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let board = board_after_review(&app, &board_uri).await;
    install_review_seams(None);
    let header = &board["lastReview"];
    assert_eq!(header["outcome"], "ok", "{board}");
    assert_eq!(header["model"], "anthropic/claude-opus-5-5", "{board}");
    assert_eq!(header["capUsd"], 1.0, "{board}");
    // 2,000 in at $4/M plus 500 out at $20/M.
    let spent = header["spendUsd"].as_f64().unwrap();
    assert!((spent - 0.018).abs() < 1e-6, "{board}");
    assert_eq!(header["council"]["status"], "not_debated", "{board}");
    assert_eq!(header["validation"]["droppedBadCitation"], 1, "{board}");
    assert_eq!(header["supersededCount"], 1, "{board}");
    assert_eq!(board["droppedByValidation"], 1, "{board}");
    let actions = board["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 1, "{board}");
    let card = &actions[0];
    assert_eq!(card["title"], "Make the blog indexable and linked");
    assert_eq!(card["bucket"], "traffic");
    assert_eq!(card["playbookRefs"][0]["id"], "ACQ-INDEXATION-FIX");
    assert!(card["playbookRefs"][0]["title"].is_string(), "{card}");
    assert_eq!(card["evidenceRefs"][0]["key"], "D-TREND-sessions");
    assert_eq!(card["measurementPlan"]["metric"], "sessions");
    assert_eq!(card["council"]["status"], "not_debated");
    // An analyst card has no admission receipt, so the board renders it as
    // unverified and withholds the impact (a53fa9eac fail-closed evidence;
    // 74dd7d084 left the analyst-action gate to follow).
    assert_eq!(card["evidenceStatus"], "unverified", "{card}");
    assert!(card["impactDetail"].is_null(), "{card}");
    // Withheld on the card, but the analyst's scored impact is still kept on
    // the stored row (it is what a later evidence check will release).
    let stored = growth_store::get(
        &pool,
        &reviewed.id,
        card["identity"]["id"].as_str().expect("card identity id"),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        stored.impact_json.is_some(),
        "the scored impact is kept on the row"
    );
    // Fresh analyst cards are not legacy rows.
    assert!(
        card["evidence"]
            .as_str()
            .unwrap()
            .starts_with("Not checked against the source"),
        "{card}"
    );
    let replaced = growth_store::get(&pool, &reviewed.id, &stale.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replaced.status, growth_store::STATUS_SUPERSEDED);
}
