//! A plain "no" never cancels a goal or declines a security fix for good.
//! `POST /api/decisions/{id}/answer` refuses a `reject` that would, unless the
//! body says `endGoal: true`; from a phone that needs Face ID like an approval.
//!
//! Its own test binary: `PERMAGENT_PATH_ROOT` is set for the whole process.

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use permagent::cards::{self, CreateCard};
use permagent::decisions::{self, NewDecision};
use permagent::projects::PERSONAL_PROJECT_ID;
use permagent::scheduler::ScheduledJob;
use permagent::security_autopatch as autopatch;
use permagent::sqlx::{Pool, Sqlite};
use serde_json::{json, Value};
use tower::ServiceExt;

use permagent_daemon as daemon;
#[path = "support/phone.rs"]
mod phone;

const REASON: &str = "This goal is stuck, not finished. Saying no would cancel it for good, so \
                      nothing was changed. Cancel it on your Mac, or update the phone app.";
const FIX_REASON: &str = "Saying no would decline this security fix for good, so nothing was \
                          changed. Decline it on your Mac, or update the phone app.";

struct Rig {
    app: Router,
    pool: Pool<Sqlite>,
}

impl Rig {
    async fn send(&self, request: Request<Body>) -> (StatusCode, Value) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Answer a decision. `face_id` adds the phone's proof for this request.
    async fn answer(
        &self,
        id: &str,
        token: &str,
        body: Value,
        face_id: bool,
    ) -> (StatusCode, Value) {
        let uri = format!("/api/decisions/{id}/answer");
        let body = body.to_string();
        let mut request = Request::builder()
            .uri(&uri)
            .method("POST")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json");
        if face_id {
            for (name, value) in phone::sign(&self.app, token, "POST", &uri, body.as_bytes()).await
            {
                request = request.header(name, value);
            }
        }
        self.send(request.body(Body::from(body)).unwrap()).await
    }

    /// The open decision `id` as the list gives it.
    async fn listed(&self, token: &str, id: &str) -> Value {
        let list = Request::builder()
            .uri("/api/decisions?all=true")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let (status, list) = self.send(list).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == json!(id))
            .expect("the open decision is listed")
            .clone()
    }

    /// A goal in `state` with an open decision about it: `(goal, decision)`.
    async fn file(&self, state: &str, kind: &str, payload: Value) -> (String, String) {
        let goal = self.goal(state, json!({ "goal_state": state })).await;
        let decision = decisions::create_decision(
            &self.pool,
            NewDecision {
                kind: kind.to_string(),
                goal_id: Some(goal.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Needs your answer".to_string()),
                detail: Some("What happened".to_string()),
                payload,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(decision.kind, kind);
        (goal, decision.id)
    }

    /// A security fix that waits in Review with its ship card open.
    async fn security_fix(&self, short_id: &str) -> (String, String) {
        let metadata = json!({
            "goal_state": "review",
            "tags": [autopatch::GOAL_TAG],
            autopatch::META_KEY: {
                "finding_id": format!("CWE-79:src/{short_id}.rs"),
                "short_id": short_id,
                "fingerprint": format!("CWE-79|src/{short_id}.rs"),
                "severity": "high",
                "title": "Unescaped value",
                "branch_alias": autopatch::branch_alias(short_id),
                "stage": "ready",
            },
        });
        assert!(autopatch::state_of(&metadata).is_some());
        let goal = self.goal("review", metadata).await;
        let decision = decisions::create_decision(
            &self.pool,
            NewDecision {
                kind: "approve_review".to_string(),
                goal_id: Some(goal.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some(autopatch::SHIP_HEADLINE.to_string()),
                detail: Some("What was checked".to_string()),
                payload: json!({}),
                action_class: Some(autopatch::SHIP_ACTION_CLASS.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(decision.kind, "approve_review");
        (goal, decision.id)
    }

    /// Whether the fix is remembered as declined and so never offered again.
    async fn never_again(&self, short_id: &str) -> bool {
        let project = permagent::projects::get_project(&self.pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap()
            .unwrap();
        autopatch::ledger_entry(&project.metadata_json, short_id)
            .is_some_and(|entry| entry.state == autopatch::LedgerState::Rejected)
    }

    async fn goal(&self, state: &str, metadata: Value) -> String {
        cards::seed_goal_columns(&self.pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let column = cards::get_goal_column(&self.pool, PERSONAL_PROJECT_ID, state)
            .await
            .unwrap()
            .unwrap();
        cards::create_card(
            &self.pool,
            CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: format!("A goal in {state}"),
                description: None,
                card_type: Some("goal".to_string()),
                column_id: Some(column.id),
                created_by: None,
                metadata_json: Some(metadata),
            },
        )
        .await
        .unwrap()
        .id
    }

    async fn stuck_goal(&self) -> (String, String) {
        self.file("failed", "unblock", json!({"reason": "stuck"}))
            .await
    }

    async fn goal_state(&self, goal: &str) -> String {
        let card = cards::get_card(&self.pool, goal).await.unwrap().unwrap();
        cards::get_column(&self.pool, &card.column_id)
            .await
            .unwrap()
            .unwrap()
            .state_binding
            .unwrap()
    }

    async fn decision_status(&self, id: &str) -> String {
        decisions::get_decision(&self.pool, id)
            .await
            .unwrap()
            .unwrap()
            .status
    }

    async fn assert_untouched(&self, (goal, decision): &(String, String), state: &str, case: &str) {
        assert_eq!(self.decision_status(decision).await, "open", "{case}");
        assert_eq!(self.goal_state(goal).await, state, "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_no_never_cancels_a_goal() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", tmp.path());
    std::env::set_var("PERMAGENT_DISABLE_KEYRING", "1");

    let state = daemon::state::AppState::new(true).await.unwrap();
    let master = state.daemon_token.clone().unwrap();
    let (device, _) = phone::pair(&state.device_registry, "Plain no test phone");
    let scheduler = state.scheduler();
    let rig = Rig {
        pool: state.session_manager().pool_clone().await.unwrap(),
        app: daemon::routes::configure(state),
    };
    let everyone = [("master", &master), ("phone", &device)];
    let plain = || json!({"answer": "reject"});
    let end = || json!({"answer": "reject", "endGoal": true});
    // What the daemon stores when the owner agreed: not a client's to send. A
    // phone needs Face ID to send any choice.
    let named = || json!({"answer": "reject", "choiceId": "end_goal"});
    let face_id = |who: &str, body: &Value| who == "phone" && body["choiceId"].is_string();

    // ── A stuck goal ─────────────────────────────────────────────────────────
    let stuck = rig.stuck_goal().await;
    for (who, token) in everyone {
        for body in [
            plain(),
            json!({"answer": "reject", "endGoal": false}),
            named(),
        ] {
            let case = format!("{who} {body}");
            let face_id = face_id(who, &body);
            let (status, answer) = rig.answer(&stuck.1, token, body, face_id).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{case}: {answer}");
            assert_eq!(answer["refused"], json!(true), "{case}: {answer}");
            assert_eq!(answer["reason"], json!(REASON), "{case}");
            assert_eq!(answer["decision"]["id"], json!(stuck.1), "{case}");
            assert_eq!(answer["decision"]["status"], json!("open"), "{case}");
            rig.assert_untouched(&stuck, "failed", &case).await;
        }
    }

    // The phone can tell before it asks.
    let item = rig.listed(&device, &stuck.1).await;
    assert_eq!(item["reject_ends_goal"], json!(true), "{item}");

    // Agreed, but by a phone without Face ID: asked for it, nothing changed.
    let (status, answer) = rig.answer(&stuck.1, &device, end(), false).await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{answer}");
    assert_eq!(answer["code"], json!("face_id_required"));
    rig.assert_untouched(&stuck, "failed", "a phone without Face ID")
        .await;

    // Agreed on the Mac, or on the phone with Face ID: cancelled.
    let another = rig.stuck_goal().await;
    for (stuck, (who, token)) in [&stuck, &another].into_iter().zip(everyone) {
        let (status, answer) = rig.answer(&stuck.1, token, end(), who == "phone").await;
        assert_eq!(status, StatusCode::OK, "{who}: {answer}");
        assert_eq!(answer["decision"]["answer"], json!("reject"), "{who}");
        let stored = &answer["decision"]["answer_choice_id"];
        assert_eq!(stored, &json!("end_goal"), "{who}");
        assert_eq!(rig.decision_status(&stuck.1).await, "answered", "{who}");
        assert_eq!(rig.goal_state(&stuck.0).await, "cancelled", "{who}");
        // A second no is late, not refused.
        let (status, _) = rig.answer(&stuck.1, token, plain(), false).await;
        assert_eq!(status, StatusCode::CONFLICT, "{who}");
    }

    // ── The review of a security fix: a no declines it for good ──────────────
    let fix = rig.security_fix("f1a0bac0").await;
    for (who, token) in everyone {
        for body in [
            plain(),
            json!({"answer": "reject", "endGoal": false}),
            named(),
        ] {
            let case = format!("fix, {who} {body}");
            let face_id = face_id(who, &body);
            let (status, answer) = rig.answer(&fix.1, token, body, face_id).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{case}: {answer}");
            assert_eq!(answer["refused"], json!(true), "{case}: {answer}");
            assert_eq!(answer["reason"], json!(FIX_REASON), "{case}");
            assert_eq!(answer["decision"]["status"], json!("open"), "{case}");
            rig.assert_untouched(&fix, "review", &case).await;
            assert!(!rig.never_again("f1a0bac0").await, "{case}");
        }
    }
    let item = rig.listed(&device, &fix.1).await;
    assert_eq!(item["reject_ends_goal"], json!(true), "{item}");
    assert_eq!(
        item["effects"]["reject"],
        json!(
            "Declines this security fix for good. It won't be offered again. The branch stays \
             on your Mac."
        )
    );
    let (status, answer) = rig.answer(&fix.1, &device, end(), false).await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{answer}");
    assert_eq!(answer["code"], json!("face_id_required"));
    rig.assert_untouched(&fix, "review", "a phone without Face ID")
        .await;

    let another = rig.security_fix("f1a07e10").await;
    let fixes = [(&fix, "f1a0bac0"), (&another, "f1a07e10")];
    for ((fix, short_id), (who, token)) in fixes.into_iter().zip(everyone) {
        let (status, answer) = rig.answer(&fix.1, token, end(), who == "phone").await;
        assert_eq!(status, StatusCode::OK, "{who}: {answer}");
        assert_eq!(
            answer["effect"],
            json!("security fix declined: archived, and it will not be offered again"),
            "{who}: {answer}"
        );
        let stored = &answer["decision"]["answer_choice_id"];
        assert_eq!(stored, &json!("end_goal"), "{who}");
        assert_eq!(rig.decision_status(&fix.1).await, "answered", "{who}");
        assert_eq!(rig.goal_state(&fix.0).await, "cancelled", "{who}");
        assert!(rig.never_again(short_id).await, "{who}");
    }

    // An ordinary review says and does what it always did.
    let review = rig.file("review", "approve_review", json!({})).await;
    let item = rig.listed(&device, &review.1).await;
    assert_eq!(item["reject_ends_goal"], json!(false), "{item}");
    assert_eq!(
        item["effects"]["reject"],
        json!(
            "Sends the work back for another attempt, with your note as the reason. If it has \
             no attempts left, the goal is paused for you instead."
        )
    );
    let reasoned = json!({"answer": "reject", "note": "Missing tests"});
    let (status, answer) = rig.answer(&review.1, &master, reasoned, false).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["decision"]["answer_note"], json!("Missing tests"));
    assert_eq!(rig.decision_status(&review.1).await, "answered");
    assert!(!["review", "cancelled"].contains(&rig.goal_state(&review.0).await.as_str()));

    // ── Every other no works as before, and stores no consent ────────────────
    for (who, token) in everyone {
        for body in [plain(), end(), named()] {
            let case = format!("{who} {body}");
            let face_id = face_id(who, &body);
            for (state, kind, payload) in [
                ("review", "approve_review", json!({})),
                ("in_progress", "unblock", json!({"reason": "stuck"})),
            ] {
                let (goal, decision) = rig.file(state, kind, payload).await;
                let (status, answer) = rig.answer(&decision, token, body.clone(), face_id).await;
                assert_eq!(status, StatusCode::OK, "{case} {kind}: {answer}");
                let stored = &answer["decision"]["answer_choice_id"];
                assert_eq!(stored, &Value::Null, "{case} {kind}");
                assert_eq!(
                    rig.decision_status(&decision).await,
                    "answered",
                    "{case} {kind}"
                );
                assert_ne!(rig.goal_state(&goal).await, "cancelled", "{case} {kind}");
            }
        }
    }

    // ── A scheduled job's unblock: no keeps the job paused ───────────────────
    for (who, token) in everyone {
        let job = format!("plain-no-{who}");
        scheduler
            .add_scheduled_job(
                ScheduledJob {
                    id: job.clone(),
                    source: tmp.path().join("missing-recipe.yaml").display().to_string(),
                    cron: "0 0 10 * * 1".to_string(),
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap();
        // Three failures in a row pause the job and file its unblock.
        for _ in 0..3 {
            assert!(scheduler.run_now(&job).await.is_err(), "{who}");
        }
        let find = || async {
            let jobs = scheduler.list_scheduled_jobs().await;
            jobs.into_iter().find(|j| j.id == job).unwrap()
        };
        let decision = find().await.pause_episode.expect("paused").decision_id;
        assert_eq!(rig.decision_status(&decision).await, "open", "{who}");
        let (status, answer) = rig.answer(&decision, token, plain(), false).await;
        assert_eq!(status, StatusCode::OK, "{who}: {answer}");
        assert_eq!(answer["effect"], json!("keep_paused"), "{who}");
        assert_eq!(rig.decision_status(&decision).await, "answered", "{who}");
        assert!(find().await.paused, "{who}");
    }
}
