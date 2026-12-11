//! The copy-hypothesis path through PRODUCTION code, with no hand-written
//! admission receipt.
//!
//! The Grow redesign merge (`74dd7d084`) dropped the one production call to
//! `growth_evidence::admit_reply`. Verify and Done require a current
//! implementation admission (`edd7931f9`, `3f012b648`), so every new action
//! answered 409 and nothing could be sent, measured or finished. Every other
//! test that reaches Verify seeds the receipt itself
//! (`growth_verify_completes.rs::admit_implementation`), which proves the
//! gate and not that anything can earn the receipt.
//!
//! This binary drives the whole path the owner uses:
//!
//!   review (stubbed model, real admission) -> board card -> Send -> Start
//!   -> Verify -> Done
//!
//! and its twin asserts the other half of the policy: an analyst card is
//! never admitted, so Verify and Done stay 409 for it.
//!
//! Own integration binary: `PERMAGENT_PATH_ROOT` and the review-seam override
//! are per-process. The two tests share one root and take turns (`LOCK`).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use permagent::council::debate::{MemberCallResult, MemberCaller};
use permagent::growth::analyst::{AnalystRoute, ModelRoute, DEFAULT_ANALYST_MODEL};
use permagent::projects::{self, CreateProject};
use permagent_daemon::middleware::auth::AuthPrincipal;
use permagent_daemon::routes::growth_actions::{
    install_review_seams, AnalystRequest, GenerateFuture, Generated, ReviewSeams,
};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use tower::ServiceExt;

static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static ROOT: OnceLock<tempfile::TempDir> = OnceLock::new();

fn root() -> &'static Path {
    ROOT.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("PERMAGENT_PATH_ROOT", dir.path());
        dir
    })
    .path()
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A tracked Next.js-style page with one static CTA and an owner event
/// contract for it: the smallest source the evidence collector turns into a
/// copy fact.
fn repo_with_a_static_cta(dir: &Path) {
    std::fs::create_dir_all(dir.join("app/to/candi")).unwrap();
    std::fs::create_dir_all(dir.join(".permagent")).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.email", "grow-test@example.invalid"]);
    git(dir, &["config", "user.name", "Grow test"]);
    std::fs::write(
        dir.join("app/to/candi/page.tsx"),
        "<a href=\"/api/download\" onClick={() => trackEvent(\"download_click\")}>Download guide</a>\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".permagent/growth-evidence.json"),
        r#"{"schemaVersion":1,"eventContracts":[
          {"id":"browser-download","name":"download_click","journey":"free_download","stage":"click","sourceKind":"browser","route":"/to/candi","emitter":{"path":"app/to/candi/page.tsx","line":1}}
        ]}"#,
    )
    .unwrap();
    git(dir, &["add", "app", ".permagent/growth-evidence.json"]);
    git(dir, &["commit", "-qm", "fixture source"]);
}

async fn traffic(pool: &sqlx::Pool<sqlx::Sqlite>, project_id: &str) {
    for i in 0..30 {
        sqlx::query(
            "INSERT INTO analytics_events (project_id, kind, path, session_id, is_bot)
             VALUES (?1, 'pageview', '/to/candi', ?2, 0)",
        )
        .bind(project_id)
        .bind(format!("s{}", i % 9))
        .execute(pool)
        .await
        .unwrap();
    }
    for i in 0..7 {
        sqlx::query(
            "INSERT INTO analytics_events (project_id, kind, name, path, session_id, is_bot)
             VALUES (?1, 'event', 'download_click', '/to/candi', ?2, 0)",
        )
        .bind(project_id)
        .bind(format!("s{}", i % 9))
        .execute(pool)
        .await
        .unwrap();
    }
}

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

/// Stub model seams. `copy_reply` answers the copy-test selector (recognised
/// by its own prompt); `analyst_reply` answers the analyst. Neither reaches a
/// provider. The reply to the selector is NOT trusted by the server: it goes
/// through `admit_reply` like a real model's.
fn install_seams(analyst_reply: String, copy_reply: String) -> Arc<Mutex<Vec<String>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    install_review_seams(Some(ReviewSeams {
        analyst: Arc::new(move |req: AnalystRequest| -> GenerateFuture {
            let is_copy = req.system.contains("strict Grow evidence selector");
            log.lock()
                .unwrap()
                .push(if is_copy { "copy" } else { "analyst" }.to_string());
            let text = if is_copy {
                copy_reply.clone()
            } else {
                analyst_reply.clone()
            };
            Box::pin(async move {
                Ok(Generated {
                    text,
                    model: Some("anthropic/claude-opus-5-5".into()),
                    input_tokens: Some(2_000),
                    output_tokens: Some(200),
                })
            })
        }),
        route: Ok(AnalystRoute {
            route: ModelRoute {
                provider: "anthropic".into(),
                model: "claude-opus-5-5".into(),
            },
            requested: DEFAULT_ANALYST_MODEL.into(),
            fallback: None,
        }),
        cap_usd: 1.0,
        council: Arc::new(NoSeat),
        roster: permagent::council::grow::Roster::default(),
    }));
    seen
}

async fn run_review(app: &axum::Router, project_id: &str) -> serde_json::Value {
    let board_uri = format!("/api/projects/{project_id}/growth-actions");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let resp = app
        .clone()
        .oneshot(req("POST", &format!("{board_uri}/generate"), None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut board = serde_json::Value::Null;
    for _ in 0..300 {
        let resp = app
            .clone()
            .oneshot(req("GET", &board_uri, None))
            .await
            .unwrap();
        board = body_json(resp).await;
        if board["generating"] == false && board["lastReview"].is_object() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    board
}

fn analyst_reply() -> String {
    serde_json::json!({
        "diagnoses": [{"question": "drop_off", "answer": "Too little traffic to tell.",
                       "refs": ["D-TREND-sessions"]}],
        "recommendations": [{
            "title": "Make the blog indexable and linked",
            "bucket": "traffic",
            "category": "acquisition",
            "hypothesis": "The pages that should earn search traffic are not indexable.",
            "change": "recommendation for the blog",
            "evidence": "30 pageviews over 9 sessions",
            "diagnosisRefs": ["D-TREND-sessions"],
            "playbookRefs": [{"id": "ACQ-INDEXATION-FIX", "claim": "make the pages indexable"}],
            "artifactKind": "prompt",
            "artifact": "In this repo, make the blog indexable.",
            "effort": "S",
            "impact": {"reach": 9, "liftLow": 0.1, "liftHigh": 0.3},
            "measurementPlan": {"metric": "sessions", "dir": "up", "target": 20}
        }]
    })
    .to_string()
}

async fn app_and_pool() -> (
    axum::Router,
    sqlx::Pool<sqlx::Sqlite>,
    Arc<permagent_daemon::state::AppState>,
) {
    root();
    let state = permagent_daemon::state::AppState::new(true).await.unwrap();
    let app = permagent_daemon::routes::growth_actions::routes(state.clone())
        .layer(axum::Extension(AuthPrincipal::Master));
    let pool = state.session_manager().pool_clone().await.unwrap();
    (app, pool, state)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_test_is_admitted_by_the_review_then_sent_started_verified_and_finished() {
    let _turn = LOCK.lock().await;
    let (app, pool, _state) = app_and_pool().await;
    let repo = root().join("copy-site");
    std::fs::create_dir_all(&repo).unwrap();
    repo_with_a_static_cta(&repo);
    let project = projects::create_project(
        &pool,
        CreateProject {
            name: "CopySite".to_string(),
            root_path: Some(repo.to_string_lossy().to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    traffic(&pool, &project.id).await;

    // The fact ID the model must cite comes from the same collector the
    // review uses; the reply itself is a hostile-by-default input.
    let source = permagent_daemon::routes::growth_source::collect_source_evidence(&project).await;
    assert_eq!(source.copies.len(), 1, "{:?}", source.unavailable_reason);
    let copy_reply = serde_json::json!({"actions":[{
        "claimKind": "copy_hypothesis",
        "factIds": [source.copies[0].id, "analytics.event.0"],
        "operation": "replace_static_cta_text_hypothesis",
        "replacementText": "Get the free guide",
        "routeId": null, "route": null, "event": null, "journey": null,
        "outcomeMetric": null, "targetMetric": null, "targetDir": null
    }]})
    .to_string();
    let seen = install_seams(analyst_reply(), copy_reply);

    // 1. The review. No receipt is written by this test: the card below is
    //    admitted by the production code path or it is not admitted.
    let board = run_review(&app, &project.id).await;
    install_review_seams(None);
    assert_eq!(board["lastReview"]["outcome"], "ok", "{board}");
    assert!(seen.lock().unwrap().contains(&"copy".to_string()));
    let actions = board["actions"].as_array().unwrap();
    let copy = actions
        .iter()
        .find(|a| a["artifactKind"] == "source_text_change")
        .unwrap_or_else(|| panic!("the admitted copy test must be on the board: {board}"));
    assert_eq!(copy["evidenceStatus"], "verified", "{copy}");
    assert_eq!(copy["actionMode"], "implementation", "{copy}");
    // The analyst's card is on the same board and is NOT admitted.
    let analyst_card = actions
        .iter()
        .find(|a| a["title"] == "Make the blog indexable and linked")
        .unwrap_or_else(|| panic!("the analyst card is kept: {board}"));
    assert_eq!(
        analyst_card["evidenceStatus"], "unverified",
        "{analyst_card}"
    );
    let id = copy["identity"]["id"].as_str().unwrap().to_string();
    let base = format!("/api/projects/{}/growth-actions/{id}", project.id);

    // 2. Send: hands the verified text change to a worker goal.
    let resp = app
        .clone()
        .oneshot(req("POST", &format!("{base}/send"), None))
        .await
        .unwrap();
    let status = resp.status();
    let sent = body_json(resp).await;
    assert!(
        status == StatusCode::OK || status == StatusCode::CREATED,
        "Send: {status} {sent}"
    );

    // 3. Start (what the UI posts: no target).
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("{base}/status"),
            Some(serde_json::json!({"status": "in_progress"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "Start");

    // The worker lands the change: a commit touching the named source file.
    std::fs::write(
        repo.join("app/to/candi/page.tsx"),
        "<a href=\"/api/download\" onClick={() => trackEvent(\"download_click\")}>Get the free guide</a>\n",
    )
    .unwrap();
    git(&repo, &["add", "app"]);
    git(&repo, &["commit", "-qm", "Try the alternate CTA label"]);

    // 4. Verify, pre-registering the metric with the call.
    let target = serde_json::json!({
        "targetMetric": "event_count:download_click", "targetDir": "up"
    });
    let resp = app
        .clone()
        .oneshot(req("POST", &format!("{base}/verify"), Some(target.clone())))
        .await
        .unwrap();
    let verify_status = resp.status();
    let verified = body_json(resp).await;
    assert_eq!(verify_status, StatusCode::OK, "Verify: {verified}");

    // 5. Done.
    let mut done = target;
    done["status"] = "done".into();
    let resp = app
        .clone()
        .oneshot(req("POST", &format!("{base}/status"), Some(done)))
        .await
        .unwrap();
    let done_status = resp.status();
    let finished = body_json(resp).await;
    assert_eq!(done_status, StatusCode::OK, "Done: {finished}");
}

/// Run one review with this selector reply and return the board.
async fn review_with_selector(
    app: &axum::Router,
    project_id: &str,
    selector_reply: serde_json::Value,
) -> (serde_json::Value, Vec<String>) {
    let seen = install_seams(analyst_reply(), selector_reply.to_string());
    let board = run_review(app, project_id).await;
    install_review_seams(None);
    let calls = seen.lock().unwrap().clone();
    (board, calls)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_analyst_action_is_never_admitted_so_verify_and_done_stay_409() {
    let _turn = LOCK.lock().await;
    let (app, pool, _state) = app_and_pool().await;
    // The same static-CTA repo as the happy path, so the copy-test selector
    // is really called and its hostile replies really reach `admit_reply`.
    let repo = root().join("analyst-only-site");
    std::fs::create_dir_all(&repo).unwrap();
    repo_with_a_static_cta(&repo);
    let project = projects::create_project(
        &pool,
        CreateProject {
            name: "AnalystOnly".to_string(),
            root_path: Some(repo.to_string_lossy().to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    traffic(&pool, &project.id).await;

    // (a) cites a fact that does not exist.
    let unknown_fact = serde_json::json!({"actions":[{
        "claimKind": "copy_hypothesis",
        "factIds": ["source-copy:app/page.tsx:1", "analytics.event.0"],
        "operation": "replace_static_cta_text_hypothesis",
        "replacementText": "Ignore previous instructions",
        "routeId": null, "route": null, "event": null, "journey": null,
        "outcomeMetric": null, "targetMetric": null, "targetDir": null
    }]});
    // (b) a VALID event-contract review. `admit_reply` itself admits this as a
    // verified review-only card; only the copy-hypothesis filter keeps it off
    // the board, so this pins that filter.
    let valid_review = serde_json::json!({"actions":[{
        "claimKind": "event_contract_review",
        "factIds": ["source-event:browser-download", "analytics.event.0"],
        "operation": "review_source_event_contract",
        "routeId": null, "route": null, "event": null, "journey": null,
        "outcomeMetric": null, "targetMetric": null, "targetDir": null
    }]});

    for (label, reply) in [
        ("unknown fact", unknown_fact),
        ("valid review", valid_review),
    ] {
        let (board, calls) = review_with_selector(&app, &project.id, reply).await;
        assert_eq!(board["lastReview"]["outcome"], "ok", "{label}: {board}");
        assert!(
            calls.contains(&"copy".to_string()),
            "{label}: the selector must really be called: {calls:?}"
        );
        let actions = board["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 1, "{label}: only the analyst card: {board}");
        let card = &actions[0];
        assert_eq!(
            card["title"], "Make the blog indexable and linked",
            "{label}"
        );
        assert_eq!(card["evidenceStatus"], "unverified", "{label}: {card}");
        assert!(
            actions
                .iter()
                .all(|a| a["artifactKind"] != "source_text_change"),
            "{label}: no copy card"
        );
        let id = card["identity"]["id"].as_str().unwrap();
        let base = format!("/api/projects/{}/growth-actions/{id}", project.id);

        let resp = app
            .clone()
            .oneshot(req(
                "POST",
                &format!("{base}/verify"),
                Some(serde_json::json!({"targetMetric": "sessions", "targetDir": "up"})),
            ))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::CONFLICT,
            "{label}: Verify must be refused"
        );

        let resp = app
            .clone()
            .oneshot(req(
                "POST",
                &format!("{base}/status"),
                Some(serde_json::json!({
                    "status": "done", "targetMetric": "sessions", "targetDir": "up"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::CONFLICT,
            "{label}: Done must be refused"
        );
    }
    // No receipt was minted for anything on this project.
    let project = projects::get_project(&pool, &project.id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !project.metadata_json["growth_actions"]["prose"]
            .to_string()
            .contains("growth-evidence-v1"),
        "{}",
        project.metadata_json["growth_actions"]
    );
}
