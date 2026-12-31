//! Stress scenarios: watcher project insights (`watcher_insights::run_pass`).
//! The nudge loop (`proactive.rs`) is inline/private and is NOT BUILT (see report).

use crate::initiative::mem_pool;
use permagent::projects::{self, CreateProject};
use permagent_daemon::watcher_insights::run_pass;
use permagent_stress::{scenario, Spec};
use sqlx::{Pool, Sqlite};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

async fn project(pool: &Pool<Sqlite>, name: &str) -> String {
    projects::create_project(
        pool,
        CreateProject { name: name.to_string(), ..Default::default() },
    )
    .await
    .unwrap()
    .id
}

async fn note(pool: &Pool<Sqlite>, pid: &str, body: &str) {
    permagent::project_notes::create_note_indexed(pool, None, pid, None, body)
        .await
        .unwrap();
}

/// Run one pass with a compose stub returning `reply`; returns the number of
/// compose calls made.
async fn pass(pool: &Pool<Sqlite>, reply: Option<String>) -> usize {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    run_pass(pool, move |_name: String, _signals: Vec<String>| {
        c.fetch_add(1, Ordering::SeqCst);
        let r = reply.clone();
        async move { r }
    })
    .await
    .unwrap();
    calls.load(Ordering::SeqCst)
}

async fn watcher_briefings(pool: &Pool<Sqlite>) -> Vec<(String, String)> {
    sqlx::query_as("SELECT severity, summary FROM agent_briefings WHERE from_agent = 'watcher' AND kind = 'insight'")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn metadata(pool: &Pool<Sqlite>, pid: &str) -> serde_json::Value {
    let raw: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id = ?")
        .bind(pid)
        .fetch_one(pool)
        .await
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// W1: fresh evidence + valid judge => one insight, one Info briefing, other
/// metadata keys untouched.
#[test]
fn w1_fresh_evidence_yields_one_insight_one_info_briefing() {
    scenario!(Spec::new("watcher", 20, 120), |_sb| async move {
        let pool = mem_pool().await;
        let pid = project(&pool, "Alpha").await;
        sqlx::query("UPDATE projects SET metadata_json = json_set(coalesce(metadata_json,'{}'), '$.manual', 'keep') WHERE id = ?")
            .bind(&pid).execute(&pool).await.unwrap();
        note(&pool, &pid, "Decided to ship the beta on Friday").await;
        let calls = pass(&pool, Some("Beta ship date is set; confirm the changelog.".into())).await;
        assert_eq!(calls, 1);
        let md = metadata(&pool, &pid).await;
        assert_eq!(md["watcher_insights"].as_array().unwrap().len(), 1);
        assert_eq!(md["manual"], "keep", "other metadata keys untouched");
        let b = watcher_briefings(&pool).await;
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].0, "info");
        assert!(b[0].1.contains("Alpha"));
    });
}

/// W2: same evidence next tick => zero model calls, zero new rows.
#[test]
fn w2_unchanged_evidence_makes_no_model_call_and_no_rows() {
    scenario!(Spec::new("watcher", 20, 120), |_sb| async move {
        let pool = mem_pool().await;
        let pid = project(&pool, "Alpha").await;
        note(&pool, &pid, "First note").await;
        assert_eq!(pass(&pool, Some("An insight.".into())).await, 1);
        assert_eq!(pass(&pool, Some("A different insight.".into())).await, 0, "no second model call");
        assert_eq!(watcher_briefings(&pool).await.len(), 1);
        assert_eq!(metadata(&pool, &pid).await["watcher_insights"].as_array().unwrap().len(), 1);
    });
}

/// W4: judge replies empty / unavailable / 5 KB. Empty => reviewed, no row.
/// Unavailable => 'unavailable', no row. (The parse step lives inside `compose`
/// and is not injectable; garbage-text parsing is NOT BUILT here.)
#[test]
fn w4_empty_and_unavailable_judge_replies_file_nothing() {
    scenario!(Spec::new("watcher", 20, 120), |_sb| async move {
        let pool = mem_pool().await;
        let a = project(&pool, "Quiet").await;
        note(&pool, &a, "n1").await;
        assert_eq!(pass(&pool, Some(String::new())).await, 1);
        let md = metadata(&pool, &a).await;
        assert_eq!(md["watcher_check"]["status"], "reviewed");
        assert!(md.get("watcher_insights").is_none());
        let b = project(&pool, "Dark").await;
        note(&pool, &b, "n1").await;
        assert_eq!(pass(&pool, None).await, 1, "only the new project asks the model");
        assert_eq!(metadata(&pool, &b).await["watcher_check"]["status"], "unavailable");
        assert!(watcher_briefings(&pool).await.is_empty());
    });
}

/// W5: no provider (compose unavailable) => silence: no insight, no briefing.
#[test]
fn w5_no_provider_means_silence() {
    scenario!(Spec::new("watcher", 20, 120), |_sb| async move {
        let pool = mem_pool().await;
        for n in ["A", "B", "C"] {
            let p = project(&pool, n).await;
            note(&pool, &p, "something happened").await;
        }
        pass(&pool, None).await;
        assert!(watcher_briefings(&pool).await.is_empty());
    });
}

/// W4 (length): the prompt promises <= 25 words; a 5 KB reply must be rejected or truncated.
#[test]
#[ignore = "known-broken: CLUSTER-1 watcher failure 4 (watcher_insights.rs:272-277 parse_insight has no length cap)"]
fn w4_a_five_kilobyte_insight_is_capped_to_the_word_contract() {
    scenario!(Spec::new("watcher", 5, 120), |_sb| async move {
        let pool = mem_pool().await;
        let pid = project(&pool, "Alpha").await;
        note(&pool, &pid, "n").await;
        let long = "word ".repeat(1000);
        pass(&pool, Some(long)).await;
        let md = metadata(&pool, &pid).await;
        let text = md["watcher_insights"][0]["text"].as_str().unwrap_or("");
        assert!(text.split_whitespace().count() <= 25, "stored insight has {} words", text.split_whitespace().count());
    });
}

/// Confirmed-broken (f): the promise is "at most once a day". Three active
/// projects whose evidence changes between ticks must produce at most ONE
/// user-visible watcher output for the UTC day.
#[test]
#[ignore = "known-broken: watcher_insights.rs:21,51 (PER_DAY = 2 per project, every active project; promise is at most once a day)"]
fn w3_at_most_one_user_visible_insight_per_day() {
    scenario!(Spec::new("watcher", 5, 180), |_sb| async move {
        let pool = mem_pool().await;
        let mut ids = Vec::new();
        for n in ["Alpha", "Beta", "Gamma"] {
            ids.push(project(&pool, n).await);
        }
        for tick in 0..4 {
            for id in &ids {
                note(&pool, id, &format!("update {tick} for {id}")).await;
            }
            pass(&pool, Some(format!("Insight number {tick}."))).await;
        }
        let rows = watcher_briefings(&pool).await;
        // precondition: the watcher did produce output
        assert!(!rows.is_empty(), "precondition: at least one insight placed");
        assert!(
            rows.len() <= 1,
            "{} user-visible watcher insights were filed for one UTC day (promise: at most once a day)",
            rows.len()
        );
    });
}
