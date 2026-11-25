//! Stress scenarios: scheduler. Public API only (`Scheduler`, `ScheduledJob`).
//!
//! The "shared failing provider" is modelled by pointing `GOOSE_PROVIDER` at a
//! name the factory does not know: every fire of every job fails the same way
//! before any agent turn, which is the common-cause shape (one bad dependency,
//! N jobs). It is the closest provider fault reachable without a provider seam
//! in the scheduler (it resolves the provider from global config).

use permagent::scheduler::{ScheduledJob, Scheduler};
use permagent::session::SessionManager;
use permagent_stress::{scenario, Sandbox, Spec};
use std::sync::Arc;

const RECIPE: &str = "version: 1.0.0\ntitle: Stress job\ndescription: stress fixture\nprompt: say hello\n";

fn failing_provider_env() {
    std::env::set_var("GOOSE_PROVIDER", "stress-unknown-provider");
    std::env::set_var("GOOSE_MODEL", "stress-model");
}

fn recipe(sb: &Sandbox, name: &str) -> String {
    let p = sb.work_dir().join(format!("{name}.yaml"));
    std::fs::write(&p, RECIPE).unwrap();
    p.to_string_lossy().into_owned()
}

fn weekly(id: &str, source: String) -> ScheduledJob {
    ScheduledJob {
        id: id.to_string(),
        source,
        cron: "0 0 10 * * 1".to_string(),
        tz: Some("UTC".to_string()),
        ..Default::default()
    }
}

/// The scheduler plus the very session manager (and so the pool) it writes to.
struct Fx {
    s: Arc<Scheduler>,
    sm: Arc<SessionManager>,
}
impl std::ops::Deref for Fx {
    type Target = Scheduler;
    fn deref(&self) -> &Scheduler {
        &self.s
    }
}

async fn scheduler(sb: &Sandbox) -> Fx {
    let sm = Arc::new(SessionManager::new(sb.data_root()));
    let s = Scheduler::new_without_cron(sb.data_root().join("schedule.json"), sm.clone())
        .await
        .unwrap();
    Fx { s, sm }
}

async fn count(fx: &Fx, sql: &'static str) -> i64 {
    let pool = fx.sm.pool_clone().await.unwrap();
    sqlx::query_scalar(sql).fetch_one(&pool).await.unwrap()
}

async fn job(s: &Scheduler, id: &str) -> ScheduledJob {
    s.list_scheduled_jobs()
        .await
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
}

/// S2: three consecutive failing fires pause the job, one episode, one unblock
/// decision; a fourth manual run does not open a second episode.
#[test]
fn three_failures_pause_one_job_with_one_episode_and_one_unblock_decision() {
    scenario!(Spec::new("scheduler", 5, 180), |sb| async move {
        failing_provider_env();
        let s = scheduler(&sb).await;
        s.add_scheduled_job(weekly("s2", recipe(&sb, "s2")), true).await.unwrap();
        for i in 1..=3 {
            assert!(s.run_now("s2").await.is_err(), "fire {i} must fail");
            let j = job(&s, "s2").await;
            assert_eq!(j.consecutive_failures, i);
            assert_eq!(j.paused, i == 3, "paused only at the third failure");
        }
        let j = job(&s, "s2").await;
        eprintln!("STRESS-EVIDENCE s2 last_error={:?}", j.last_error);
        assert!(j.last_error.as_deref().unwrap_or("").contains("stress-unknown-provider"));
        assert_eq!(count(&s, "SELECT COUNT(*) FROM schedule_pause_episodes").await, 1);
        assert_eq!(count(&s, "SELECT COUNT(*) FROM decisions WHERE kind='unblock'").await, 1);
    });
}

/// Found by the G3 run: a fourth `run_now` on an auto-paused job aborted the
/// process with a stack overflow. Un-ignored until it is classified.
#[test]
fn run_now_on_an_auto_paused_job_errors_without_overflowing_the_stack() {
    scenario!(Spec::new("scheduler", 5, 180), |sb| async move {
        failing_provider_env();
        let s = scheduler(&sb).await;
        s.add_scheduled_job(weekly("s2b", recipe(&sb, "s2b")), true).await.unwrap();
        for _ in 0..3 {
            let _ = s.run_now("s2b").await;
        }
        assert!(job(&s, "s2b").await.paused, "precondition: paused after three failures");
        assert!(s.run_now("s2b").await.is_err());
        assert_eq!(count(&s, "SELECT COUNT(*) FROM schedule_pause_episodes").await, 1, "no second episode");
        assert_eq!(count(&s, "SELECT COUNT(*) FROM decisions WHERE kind='unblock'").await, 1);
    });
}

/// S3 facts (inferred failure 3): one bad dependency pauses the whole fleet.
/// Passing means the common-cause pause REPRODUCES on today's build.
#[test]
fn one_shared_failing_provider_pauses_every_job_with_one_unblock_card_each() {
    scenario!(Spec::new("scheduler", 3, 240), |sb| async move {
        failing_provider_env();
        let s = scheduler(&sb).await;
        let ids = ["fleet-a", "fleet-b", "fleet-c", "fleet-d"];
        for id in ids {
            s.add_scheduled_job(weekly(id, recipe(&sb, id)), true).await.unwrap();
        }
        for id in ids {
            for _ in 0..3 {
                let _ = s.run_now(id).await;
            }
        }
        let jobs: Vec<_> = futures_all(&s, &ids).await;
        assert!(jobs.iter().all(|j| j.paused), "all four paused");
        let errs: std::collections::BTreeSet<_> =
            jobs.iter().map(|j| j.last_error.clone().unwrap_or_default()).collect();
        eprintln!("STRESS-EVIDENCE s3 distinct_errors={errs:?}");
        assert_eq!(errs.len(), 1, "one shared cause: {errs:?}");
        assert_eq!(count(&s, "SELECT COUNT(*) FROM decisions WHERE kind='unblock' AND status='open'").await, 4);
    });
}

async fn futures_all(s: &Fx, ids: &[&str]) -> Vec<ScheduledJob> {
    let mut out = Vec::new();
    for id in ids {
        out.push(job(s, id).await);
    }
    out
}

/// S3 criterion from the plan: after a shared cause, the owner either resumes
/// the whole fleet with one action, or ONE escalation names the shared cause.
#[test]
#[ignore = "known-broken: scheduler.rs:1908-1920 per-job pause, no common-cause detection (CLUSTER-1 S3)"]
fn resuming_one_episode_of_a_common_cause_resumes_the_fleet() {
    scenario!(Spec::new("scheduler", 3, 240), |sb| async move {
        failing_provider_env();
        let s = scheduler(&sb).await;
        let ids = ["fleet-a", "fleet-b", "fleet-c", "fleet-d"];
        for id in ids {
            s.add_scheduled_job(weekly(id, recipe(&sb, id)), true).await.unwrap();
            for _ in 0..3 {
                let _ = s.run_now(id).await;
            }
        }
        let open = count(&s, "SELECT COUNT(*) FROM decisions WHERE kind='unblock' AND status='open'").await;
        s.unpause_schedule("fleet-a").await.unwrap();
        let still_paused = futures_all(&s, &ids).await.iter().filter(|j| j.paused).count();
        assert!(
            still_paused == 0 || open == 1,
            "common cause not handled: {still_paused} of 4 jobs still paused and {open} separate unblock cards"
        );
    });
}

/// S11: the 900 s floor rejects runaway schedules and leaves no job behind.
#[test]
fn schedules_under_the_floor_are_rejected_and_not_stored() {
    scenario!(Spec::new("scheduler", 20, 120), |sb| async move {
        std::env::remove_var("PERMAGENT_MIN_SCHEDULE_INTERVAL_SECS");
        let s = scheduler(&sb).await;
        let mut every_minute_cron = weekly("floor-cron", recipe(&sb, "floor-cron"));
        every_minute_cron.cron = "0 * * * * *".to_string();
        let mut every_60 = weekly("floor-every", recipe(&sb, "floor-every"));
        every_60.cron = String::new();
        every_60.every_seconds = Some(60);
        for j in [every_minute_cron, every_60] {
            let id = j.id.clone();
            let r = s.add_scheduled_job(j, true).await;
            assert!(r.is_err(), "{id} must be rejected");
            assert!(s.list_scheduled_jobs().await.iter().all(|j| j.id != id), "{id} must not be stored");
        }
    });
}

/// S4 (restart, minus SIGKILL): a schedule.json left with `currently_running`
/// by a dead process is reconciled on the next start and is not reported ok.
#[test]
fn a_stale_currently_running_row_is_cleared_on_restart() {
    scenario!(Spec::new("scheduler", 10, 120), |sb| async move {
        let mut j = weekly("stale", recipe(&sb, "stale"));
        j.currently_running = true;
        j.process_start_time = Some(chrono::Utc::now() - chrono::Duration::hours(3));
        j.current_session_id = Some("dead-session".to_string());
        std::fs::write(sb.data_root().join("schedule.json"), serde_json::to_string(&vec![j]).unwrap()).unwrap();
        let s = Scheduler::new(
            sb.data_root().join("schedule.json"),
            Arc::new(SessionManager::new(sb.data_root())),
        )
        .await
        .unwrap();
        let after = job(&s, "stale").await;
        eprintln!("STRESS-EVIDENCE s4 currently_running={} status={:?}", after.currently_running, after.last_status);
        assert!(!after.currently_running, "stale running flag survived the restart");
        assert_ne!(
            after.last_status.map(|s| format!("{s:?}")),
            Some("Ok".to_string()),
            "an interrupted run must not read as ok"
        );
    });
}

/// S13: a recipe wrecked down to `prompt: test` is set aside and the starter
/// reinstalled.
#[test]
fn a_wrecked_starter_recipe_is_reinstalled_with_a_backup() {
    scenario!(Spec::new("scheduler", 5, 180), |sb| async move {
        let s = scheduler(&sb).await;
        permagent_daemon::automation::starters::seed_starter_recipes(&*s.s).await;
        let steward = job(&s, "git-steward").await;
        let original = std::fs::read_to_string(&steward.source).unwrap();
        std::fs::write(&steward.source, "prompt: test\n").unwrap();
        permagent_daemon::automation::starters::seed_starter_recipes(&*s.s).await;
        let now = std::fs::read_to_string(&steward.source).unwrap();
        assert_eq!(now, original, "starter not reinstalled");
        let backup = std::fs::read_to_string(format!("{}.unparseable", steward.source)).unwrap();
        assert_eq!(backup, "prompt: test\n");
    });
}
