//! The daily "an agent stopped working" notice.
//!
//! Agents used to die silently: the Council was refused for weeks, the
//! Playbook's model went missing, jobs auto-paused, and the only trace was a
//! log line. This loop reads the same health the roster shows and, at most once
//! a local day, tells the owner which agents are failing, late or paused, with
//! the reason and a way to open that agent.
//!
//! Visibility only: it never restarts, resumes or fixes anything.
//!
//! * One notice per local day, never the same unchanged set twice (the dedupe
//!   state is in the database, so a daemon restart cannot re-send).
//! * Never during quiet hours (the same 08:00-22:00 window the Concierge and
//!   the Watcher use for their own pings).
//! * Two routes, because a briefing alone can sit unread: a proactive nudge
//!   (the notification path the Concierge uses) and a briefing for the main
//!   agent to mention.

use crate::routes::agents_surface::health_snapshot;
use crate::state::AppState;
use chrono::{DateTime, Local, Timelike};
use permagent::agent_health::{self as health, Notice};
use std::sync::Arc;
use std::time::Duration;

const STARTUP_DELAY: Duration = Duration::from_secs(900);
const TICK: Duration = Duration::from_secs(3600);

/// The kind the client keys on to open the agent instead of a generic tab.
pub const NUDGE_KIND: &str = "agent_health";

pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        loop {
            run_once(&state, Local::now()).await;
            tokio::time::sleep(TICK).await;
        }
    });
}

/// One check. Returns the notice if one was sent.
pub async fn run_once(state: &AppState, now: DateTime<Local>) -> Option<Notice> {
    let pool = state.session_manager().pool_clone().await.ok()?;
    let items = health_snapshot(state)
        .await
        .into_iter()
        .filter_map(|(id, name, view)| health::notice_item(&id, &name, &view))
        .collect();
    let notice = health::build_notice(items);
    let day = now.format("%Y-%m-%d").to_string();

    // Quiet hours hold a notice, they do not consume it.
    if notice.is_some() && !health::within_waking_hours(now.hour()) {
        return None;
    }
    if !health::should_send(&pool, notice.as_ref(), &day).await {
        return None;
    }
    let notice = notice?;
    deliver(&pool, &notice).await;
    health::mark_sent(&pool, &notice, &day).await;
    tracing::info!(
        target: "permagentd::agent_health",
        agents = notice.items.len(),
        "sent the agent-health notice"
    );
    Some(notice)
}

async fn deliver(pool: &sqlx::Pool<sqlx::Sqlite>, notice: &Notice) {
    // `subject` is the first agent's id, which the client turns into a link to
    // that agent's page; the body names every agent.
    let first = notice
        .items
        .first()
        .map(|i| i.agent_id.as_str())
        .unwrap_or("");
    permagent::events::emit(permagent::events::proactive_nudge(
        NUDGE_KIND,
        first,
        &format!("{}\n{}", notice.title, notice.body),
        notice.items.len() as i64,
        &chrono::Utc::now().to_rfc3339(),
        None,
        None,
    ));
    permagent::briefings::file_briefing(
        pool,
        permagent::briefings::NewBriefing {
            from_agent: "system".to_string(),
            kind: NUDGE_KIND.to_string(),
            severity: permagent::briefings::Severity::Attention,
            summary: notice.title.clone(),
            detail: Some(notice.body.clone()),
            ref_kind: Some("agent".to_string()),
            ref_id: Some(first.to_string()),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::agent_health::{HealthState, NoticeItem};

    #[tokio::test]
    async fn a_notice_goes_out_as_one_nudge_keyed_to_the_first_agent_and_one_briefing() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::apply_briefings_schema(&pool)
            .await
            .unwrap();
        let notice = health::build_notice(vec![
            NoticeItem {
                agent_id: "council".into(),
                display_name: "Council".into(),
                state: HealthState::Failing,
                reason: "refused: over budget".into(),
                class_key: "over_budget".into(),
            },
            NoticeItem {
                agent_id: "scheduler".into(),
                display_name: "Scheduler".into(),
                state: HealthState::Paused,
                reason: "paused after 3 failures".into(),
                class_key: String::new(),
            },
        ])
        .unwrap();
        let mut bus = permagent::events::subscribe();
        deliver(&pool, &notice).await;

        let mut nudges = Vec::new();
        while let Ok(evt) = bus.try_recv() {
            if evt.payload["kind"] == NUDGE_KIND {
                nudges.push(evt.payload);
            }
        }
        assert_eq!(nudges.len(), 1);
        assert_eq!(nudges[0]["subject"], "council");
        assert!(nudges[0]["message"]
            .as_str()
            .unwrap()
            .contains("Scheduler: paused after 3 failures"));
        assert_eq!(permagent::briefings::unacknowledged_count(&pool).await, 1);
    }
}
