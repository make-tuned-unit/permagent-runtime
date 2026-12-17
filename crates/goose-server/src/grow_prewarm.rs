//! Warm Grow's slow figures shortly after the daemon starts.
//!
//! The Analytics tab and the Actions board answer from the last computation
//! (`first_party_analytics::STATS_FLIGHT`, `growth::swr`), so the only open that
//! can still be slow is the first one after a restart. This runs that first
//! computation in the background instead, for the projects that have recent
//! traffic: one project and one figure at a time, each holding the shared
//! analytics read permit while it reads, so it can queue behind a request but
//! never adds to a pile of scans.
//!
//! Never runs under test. It ends with the daemon: the task is dropped with the
//! runtime and holds nothing across an await but that permit.

use crate::state::AppState;
use permagent::projects;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Let the daemon finish starting, and the owner's first screens load, first.
const START_DELAY: Duration = Duration::from_secs(120);

/// The window and bot setting the Analytics tab asks for first (the panel sends
/// neither parameter, so the server's defaults apply).
const DEFAULT_DAYS: u32 = 30;
const DEFAULT_INCLUDING_BOTS: bool = false;

pub fn spawn(state: Arc<AppState>) {
    if cfg!(test) {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(START_DELAY).await;
        run(&state).await;
    });
}

async fn run(state: &AppState) {
    let started = Instant::now();
    let Ok(pool) = state.session_manager().pool_clone().await else {
        return;
    };
    let Ok(active) = projects::list_projects(&pool, Some("active")).await else {
        return;
    };
    let mut warmed = 0usize;
    for project in active {
        // Index range on (project_id, created_at); a superset bound is enough
        // to decide whether a project has recent traffic worth warming.
        let recent: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM analytics_events
              WHERE project_id = ?1
                AND created_at >= strftime('%Y-%m-%dT%H:%M:%S', 'now', '-30 days', '-14 hours'))",
        )
        .bind(&project.id)
        .fetch_one(&pool)
        .await
        .unwrap_or(false);
        if !recent {
            continue;
        }
        crate::routes::first_party_analytics::prewarm_stats(
            pool.clone(),
            project.clone(),
            DEFAULT_DAYS,
            DEFAULT_INCLUDING_BOTS,
        )
        .await;
        crate::routes::growth_actions::prewarm_board_figures(&pool, &project.id).await;
        warmed += 1;
    }
    tracing::info!(
        target: "grow_prewarm",
        projects = warmed,
        "warmed Grow's analytics figures in {:.1?}",
        started.elapsed()
    );
}
