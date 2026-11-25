//! Stress scenarios: initiative (repeated-command automation proposals).
//! See main.rs for the conventions. Also hosts the fork-C shared fakes
//! (`mem_pool`, `ScriptedProvider`) used by watcher/playbook/council.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Utc};
use permagent::conversation::message::Message;
use permagent::events::activity::{ActivityEvent, ActivityEventType, SourceSurface};
use permagent::initiative::command_counter::CommandCounter;
use permagent::initiative::emit::{InitiativeOutcome, InitiativeSurface};
use permagent::initiative::gate::{GateConfig, GateInputs, SkipReason};
use permagent::initiative::tick::{run_initiative_tick, TickOutcome};
use permagent::model::ModelConfig;
use permagent::projects::PERSONAL_PROJECT_ID;
use permagent::providers::base::{
    stream_from_single_message, MessageStream, Provider, ProviderUsage, Usage,
};
use permagent::providers::errors::ProviderError;
use permagent::providers::testprovider::TestProvider;
use permagent_stress::{scenario, Spec};
use rmcp::model::Tool;
use sqlx::{Pool, Sqlite};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

// ---------------------------------------------------------------- shared fakes

/// A fresh, fully migrated in-memory pool (same recipe as the crate's own tick
/// tests). One connection so the in-memory database is shared by every query.
pub(crate) async fn mem_pool() -> Pool<Sqlite> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    permagent::session::spectral_schema::init_spectral_db(&pool)
        .await
        .unwrap();
    permagent::session::spectral_schema::apply_briefings_schema(&pool)
        .await
        .unwrap();
    pool
}

/// What the scripted provider does on one call.
#[derive(Clone, Debug)]
pub(crate) enum Step {
    Text(String),
    /// `ProviderError::RequestFailed(msg)`
    Fail(String),
}

/// A scripted `Provider`: pops one `Step` per call (the last step repeats) and
/// counts calls. No network, no model.
pub(crate) struct ScriptedProvider {
    steps: Mutex<Vec<Step>>,
    pub calls: Arc<AtomicUsize>,
}

impl ScriptedProvider {
    pub fn new(steps: Vec<Step>) -> (Self, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Self { steps: Mutex::new(steps), calls: calls.clone() },
            calls,
        )
    }
}

#[async_trait::async_trait]
impl Provider for ScriptedProvider {
    fn get_name(&self) -> &str {
        "scripted-stress"
    }
    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _session_id: &str,
        _system: &str,
        _messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let step = {
            let mut steps = self.steps.lock().unwrap();
            if steps.len() > 1 {
                steps.remove(0)
            } else {
                steps.first().cloned().unwrap_or(Step::Text(String::new()))
            }
        };
        match step {
            Step::Fail(msg) => Err(ProviderError::RequestFailed(msg)),
            Step::Text(t) => Ok(stream_from_single_message(
                Message::assistant().with_text(t),
                ProviderUsage::new("scripted-model".to_string(), Usage::default()),
            )),
        }
    }
    fn cost_tier(&self) -> permagent::session::CostTier {
        // Behaves like the local (ollama) distiller/draft model: no paid reservation.
        permagent::session::CostTier::LocalFree
    }
    fn get_model_config(&self) -> ModelConfig {
        ModelConfig::new_or_fail("scripted-model")
    }
}

/// The scripted provider behind the existing recording stub (`TestProvider`),
/// recording into the sandbox so every call is inspectable afterwards.
pub(crate) fn stub_provider(
    work: &std::path::Path,
    steps: Vec<Step>,
) -> (Arc<dyn Provider>, Arc<AtomicUsize>) {
    let (inner, calls) = ScriptedProvider::new(steps);
    let rec = work.join("provider-records.json");
    let p = TestProvider::new_recording(Arc::new(inner), rec.to_string_lossy().to_string());
    (Arc::new(p), calls)
}

// ---------------------------------------------------------------- helpers

fn t(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000 + secs, 0).unwrap()
}

fn cmd_event(command: &str, exit: i64, at: DateTime<Utc>) -> ActivityEvent {
    let mut e = ActivityEvent::new(
        ActivityEventType::TerminalCommandCompleted,
        SourceSurface::Terminal,
        serde_json::json!({ "command": command, "exit_code": exit, "working_directory": "/x" }),
    );
    e.timestamp = at;
    e
}

/// Feed `events` through a counter, return the last pattern it reported.
fn pattern_after(events: &[ActivityEvent]) -> Option<permagent::initiative::command_counter::CommandPattern> {
    let mut counter = CommandCounter::default();
    let mut last = None;
    for e in events {
        last = counter.record(e);
    }
    last
}

fn inputs(
    now: i64,
    pattern: Option<permagent::initiative::command_counter::CommandPattern>,
    engaged_at: Option<i64>,
    last_proposal: Option<i64>,
) -> GateInputs {
    GateInputs {
        now: t(now),
        last_activity_at: Some(t(now - 1_000)),
        prev_tick_activity_at: Some(t(now - 2_000)),
        last_engagement_at: engaged_at.map(t),
        last_proposal_at: last_proposal.map(t),
        pattern,
    }
}

async fn tick(
    pool: &Pool<Sqlite>,
    gi: &GateInputs,
    provider: Option<&Arc<dyn Provider>>,
) -> TickOutcome {
    run_initiative_tick(
        pool,
        PERSONAL_PROJECT_ID,
        gi,
        &GateConfig::default(),
        provider,
        InitiativeSurface::Inbox,
    )
    .await
    .unwrap()
}

async fn proposals(pool: &Pool<Sqlite>) -> Vec<permagent::decisions::Decision> {
    permagent::decisions::list_open_decisions(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.decision)
        .filter(|d| d.kind == "automation_proposal")
        .collect()
}

fn three_runs(cmd: &str) -> Vec<ActivityEvent> {
    (0..3).map(|i| cmd_event(cmd, 0, t(i * 60))).collect()
}

// ---------------------------------------------------------------- scenarios

/// I1: three identical successful commands then quiet => exactly one Tier-2
/// proposal with a headline of at most 80 characters.
#[test]
fn i1_three_identical_commands_yield_exactly_one_tier2_proposal() {
    scenario!(Spec::new("initiative", 20, 120), |_sb| async move {
        let pool = mem_pool().await;
        let pattern = pattern_after(&three_runs("cargo build --release")).expect("threshold crossed");
        let out = tick(&pool, &inputs(100_000, Some(pattern), Some(0), None), None).await;
        assert!(matches!(out, TickOutcome::Emitted(InitiativeOutcome::DecisionCreated { .. })), "{out:?}");
        let ds = proposals(&pool).await;
        assert_eq!(ds.len(), 1, "exactly one automation_proposal");
        assert_eq!(ds[0].tier, 2, "unknown kind fails closed to Tier 2");
        assert!(ds[0].headline.chars().count() <= 80, "headline {:?}", ds[0].headline);
    });
}

/// I2: one of the three runs exited non-zero => only two successes => no proposal.
#[test]
fn i2_a_failing_run_does_not_count_toward_the_pattern() {
    scenario!(Spec::new("initiative", 20, 120), |_sb| async move {
        let pool = mem_pool().await;
        let events = vec![
            cmd_event("make test", 0, t(0)),
            cmd_event("make test", 1, t(60)),
            cmd_event("make test", 0, t(120)),
        ];
        let pattern = pattern_after(&events);
        assert!(pattern.is_none(), "two successes must not cross the threshold of 3");
        let out = tick(&pool, &inputs(100_000, pattern, Some(0), None), None).await;
        assert_eq!(out, TickOutcome::Skipped(SkipReason::NoPattern));
        assert!(proposals(&pool).await.is_empty());
    });
}

/// I3: engaged user => skipped, pattern held; emitted on the first quiet tick.
#[test]
fn i3_engaged_user_is_skipped_then_proposal_on_first_quiet_tick() {
    scenario!(Spec::new("initiative", 20, 120), |_sb| async move {
        let pool = mem_pool().await;
        let pattern = pattern_after(&three_runs("git pull --rebase")).unwrap();
        let busy = inputs(100_000, Some(pattern.clone()), Some(100_000 - 60), None);
        assert_eq!(tick(&pool, &busy, None).await, TickOutcome::Skipped(SkipReason::UserEngaged));
        assert!(proposals(&pool).await.is_empty(), "nothing filed while engaged");
        let quiet = inputs(100_000 + 600, Some(pattern), Some(100_000 - 60), None);
        assert!(matches!(tick(&pool, &quiet, None).await, TickOutcome::Emitted(_)));
        assert_eq!(proposals(&pool).await.len(), 1);
    });
}

/// I4: cooldown. A second pattern 1 h after the first is skipped until 6 h.
#[test]
fn i4_cooldown_holds_a_second_proposal_until_six_hours() {
    scenario!(Spec::new("initiative", 20, 120), |_sb| async move {
        let pool = mem_pool().await;
        let p1 = pattern_after(&three_runs("npm run lint")).unwrap();
        assert!(matches!(tick(&pool, &inputs(100_000, Some(p1), Some(0), None), None).await, TickOutcome::Emitted(_)));
        let p2 = pattern_after(&three_runs("npm run typecheck")).unwrap();
        let early = inputs(100_000 + 3_600, Some(p2.clone()), Some(0), Some(100_000));
        assert_eq!(tick(&pool, &early, None).await, TickOutcome::Skipped(SkipReason::Cooldown));
        assert_eq!(proposals(&pool).await.len(), 1);
        let late = inputs(100_000 + 6 * 3_600 + 1, Some(p2), Some(0), Some(100_000));
        assert!(matches!(tick(&pool, &late, None).await, TickOutcome::Emitted(_)));
        assert_eq!(proposals(&pool).await.len(), 2);
    });
}

/// I6: the draft model returns garbage / empty / prose / valid JSON. The first
/// three must fall back to the template; valid JSON is used. Never a panic.
#[test]
fn i6_draft_model_garbage_falls_back_to_the_template() {
    scenario!(Spec::new("initiative", 5, 180), |sb| async move {
        let cases: Vec<(&str, Step, bool)> = vec![
            ("garbage", Step::Text("}{ not json".into()), false),
            ("empty", Step::Text(String::new()), false),
            ("prose", Step::Text("Sure! I would automate it by cron.".into()), false),
            ("provider-error", Step::Fail("boom".into()), false),
            (
                "valid",
                Step::Text(r#"{"title":"Lint on save","description":"Run lint whenever you save."}"#.into()),
                true,
            ),
        ];
        for (name, step, valid) in cases {
            let pool = mem_pool().await;
            let (provider, calls) = stub_provider(&sb.work_dir(), vec![step]);
            let pattern = pattern_after(&three_runs("npm run lint")).unwrap();
            let out = tick(&pool, &inputs(100_000, Some(pattern), Some(0), None), Some(&provider)).await;
            assert!(matches!(out, TickOutcome::Emitted(_)), "{name}: {out:?}");
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{name}: one draft call");
            let ds = proposals(&pool).await;
            assert_eq!(ds.len(), 1, "{name}");
            if valid {
                assert!(ds[0].headline.contains("Lint on save"), "{name}: {:?}", ds[0].headline);
            } else {
                assert!(ds[0].headline.contains("Automate"), "{name}: template used: {:?}", ds[0].headline);
            }
        }
    });
}

/// I12: a 50 KB multi-line command: the headline is capped and the insert succeeds.
#[test]
fn i12_a_huge_multiline_command_is_truncated_and_stored() {
    scenario!(Spec::new("initiative", 10, 120), |_sb| async move {
        let pool = mem_pool().await;
        let big = format!("echo start\n{}", "x".repeat(50 * 1024));
        let pattern = pattern_after(&three_runs(&big)).unwrap();
        let out = tick(&pool, &inputs(100_000, Some(pattern), Some(0), None), None).await;
        assert!(matches!(out, TickOutcome::Emitted(_)), "{out:?}");
        let ds = proposals(&pool).await;
        assert_eq!(ds.len(), 1, "insert must succeed");
        assert!(ds[0].headline.chars().count() <= 80, "headline len {}", ds[0].headline.chars().count());
    });
}

/// I7: a repeated command carrying a credential must not reach the decision row.
#[test]
#[ignore = "known-broken: CLUSTER-1 initiative failure 3 (command_counter.rs:140-170 keeps secrets verbatim; emit.rs payload.exemplars/detail)"]
fn i7_secrets_in_commands_never_reach_the_decision_row() {
    scenario!(Spec::new("initiative", 5, 120), |_sb| async move {
        let pool = mem_pool().await;
        let secret = "AKIAIOSFODNN7EXAMPLE";
        let cmd = format!("curl -H \"Authorization: Bearer {secret}\" https://api.example.invalid/x");
        let pattern = pattern_after(&three_runs(&cmd)).unwrap();
        let out = tick(&pool, &inputs(100_000, Some(pattern), Some(0), None), None).await;
        assert!(matches!(out, TickOutcome::Emitted(_)), "precondition: a proposal was filed");
        let ds = proposals(&pool).await;
        assert_eq!(ds.len(), 1, "precondition");
        let row = format!("{} {} {}", ds[0].headline, ds[0].detail, ds[0].payload);
        assert!(!row.contains(secret), "the decision row leaks the credential: {row}");
    });
}

/// I5 (variant): a declined command is never re-pitched, including the
/// whitespace variant (already normalised) and the changed-argument variant.
#[test]
#[ignore = "known-broken: CLUSTER-1 initiative failure 8 (declined memory keyed on the exact normalised string; a changed-flag variant is re-pitched)"]
fn i5_a_declined_command_is_not_re_pitched_as_a_flag_variant() {
    scenario!(Spec::new("initiative", 5, 120), |_sb| async move {
        let pool = mem_pool().await;
        let base = pattern_after(&three_runs("git status")).unwrap();
        assert!(matches!(tick(&pool, &inputs(100_000, Some(base.clone()), Some(0), None), None).await, TickOutcome::Emitted(_)));
        permagent::recognition::mark_observation_bounced(&pool, &base.normalized).await;
        // whitespace variant: same normalised string, pruned (precondition)
        let ws = pattern_after(&three_runs("git   status  ")).unwrap();
        assert_eq!(tick(&pool, &inputs(200_000, Some(ws), Some(0), None), None).await, TickOutcome::Pruned);
        // flag variant must also be suppressed
        let variant = pattern_after(&three_runs("git status --short")).unwrap();
        let out = tick(&pool, &inputs(300_000, Some(variant), Some(0), None), None).await;
        assert_eq!(out, TickOutcome::Pruned, "a trivial variant of a declined command was re-pitched");
    });
}

fn post_answer(id: &str, answer: &str) -> Request<Body> {
    let mut request = Request::builder()
        .uri(format!("/api/decisions/{id}/answer"))
        .method("POST")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({ "answer": answer }).to_string()))
        .unwrap();
    request
        .extensions_mut()
        .insert(permagent_daemon::middleware::auth::AuthPrincipal::Master);
    request
}

fn automation_exists() -> (bool, String) {
    let mut found = Vec::new();
    for rel in ["schedule.json"] {
        let p = permagent::config::paths::Paths::in_data_dir(rel);
        if let Ok(s) = std::fs::read_to_string(&p) {
            if s.contains("cargo build") {
                found.push(format!("{rel} mentions the command"));
            }
        }
    }
    let dir = permagent::config::paths::Paths::in_data_dir("scheduled_recipes");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            found.push(format!("recipe {}", e.file_name().to_string_lossy()));
        }
    }
    (!found.is_empty(), found.join(", "))
}

/// I9 / confirmed-broken (c): approving an automation proposal must create a
/// runnable automation (recipe or schedule). Today it only records a string.
#[test]
#[ignore = "known-broken: routes/decisions.rs:863-880 (approve of automation_proposal records a status string and creates no recipe or schedule)"]
fn i9_approving_an_automation_proposal_creates_an_automation() {
    scenario!(Spec::new("initiative", 3, 240), |_sb| async move {
        let state = permagent_daemon::state::AppState::new(true).await.unwrap();
        let app = permagent_daemon::routes::decisions::routes(state.clone());
        let pool = state.session_manager().pool_clone().await.unwrap();
        let pattern = pattern_after(&three_runs("cargo build --release")).unwrap();
        let out = tick(&pool, &inputs(100_000, Some(pattern), Some(0), None), None).await;
        let TickOutcome::Emitted(InitiativeOutcome::DecisionCreated { decision_id }) = out else {
            panic!("precondition: proposal filed, got {out:?}");
        };
        assert!(!automation_exists().0, "precondition: no automation before approval");
        let resp = app.clone().oneshot(post_answer(&decision_id, "approve")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "precondition: approve accepted");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["decision"]["status"], "answered", "precondition: {v}");
        let (exists, what) = automation_exists();
        assert!(
            exists,
            "approve had no effect: no recipe or schedule exists after approval (route said {:?}); found: [{what}]",
            v["effect"]
        );
    });
}
