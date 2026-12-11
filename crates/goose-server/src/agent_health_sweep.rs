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
use permagent::agent_health::{self as health, Notice, TickAction};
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

/// One check: read the roster's health, then [`tick`].
pub async fn run_once(state: &AppState, now: DateTime<Local>) -> Option<TickAction> {
    let pool = state.session_manager().pool_clone().await.ok()?;
    let items = health_snapshot(state)
        .await
        .into_iter()
        .filter_map(|(id, name, view)| health::notice_item(&id, &name, &view))
        .collect();
    Some(tick(&pool, items, now).await)
}

/// The notice loop's whole decision and its effects, over a pool and the
/// current items, so it is testable without a daemon.
///
/// * Quiet hours hold a notice; they never consume it.
/// * NEW content goes out at most once a local day. It is stored PENDING
///   first (marked before it is delivered, so a failing write cannot resend
///   hourly) and stays pending until a client acknowledges it.
/// * An unacknowledged notice is re-surfaced at most once a day, so a closed
///   app (the nudge is a transient event) cannot lose it.
pub async fn tick(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    items: Vec<health::NoticeItem>,
    now: DateTime<Local>,
) -> TickAction {
    let day = now.format("%Y-%m-%d").to_string();
    let action = health::plan_tick(pool, health::build_notice(items), now.hour(), &day).await;
    match &action {
        TickAction::Send(notice) => {
            // Deliver ONLY if the mark persisted. A notice that cannot be
            // recorded would otherwise be re-sent (nudge and briefing) on every
            // waking tick.
            if health::mark_sent(pool, notice, &day).await {
                deliver(pool, notice).await;
                tracing::info!(
                    target: "permagentd::agent_health",
                    agents = notice.items.len(),
                    "sent the agent-health notice"
                );
            } else {
                tracing::warn!(
                    target: "permagentd::agent_health",
                    "agent-health notice not delivered: it could not be recorded"
                );
            }
        }
        TickAction::Resurface(pending) => {
            if health::mark_resurfaced(pool, &day).await {
                emit_nudge(&pending.subject, &pending.title, &pending.body, 0);
                tracing::info!(
                    target: "permagentd::agent_health",
                    "re-surfaced the unacknowledged agent-health notice"
                );
            }
        }
        TickAction::Idle => {}
    }
    action
}

fn emit_nudge(subject: &str, title: &str, body: &str, count: usize) {
    permagent::events::emit(permagent::events::proactive_nudge(
        NUDGE_KIND,
        subject,
        &format!("{title}\n{body}"),
        count as i64,
        &chrono::Utc::now().to_rfc3339(),
        None,
        None,
    ));
}

async fn deliver(pool: &sqlx::Pool<sqlx::Sqlite>, notice: &Notice) {
    // `subject` links to that agent's page: a worker in preference to a
    // pipeline (pipelines are not agent pages); the body names every agent.
    let subject = notice.subject();
    emit_nudge(subject, &notice.title, &notice.body, notice.items.len());
    permagent::briefings::file_briefing(
        pool,
        permagent::briefings::NewBriefing {
            from_agent: "system".to_string(),
            kind: NUDGE_KIND.to_string(),
            severity: permagent::briefings::Severity::Attention,
            summary: notice.title.clone(),
            detail: Some(notice.body.clone()),
            ref_kind: Some("agent".to_string()),
            ref_id: Some(subject.to_string()),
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
            if evt.payload["kind"] == NUDGE_KIND && evt.payload["subject"] == "council" {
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

    use chrono::TimeZone;

    async fn full_pool() -> sqlx::Pool<sqlx::Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::apply_briefings_schema(&pool)
            .await
            .unwrap();
        health::apply_schema(&pool).await.unwrap();
        pool
    }

    fn local(day: u32, hour: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 11, day, hour, 0, 0).unwrap()
    }

    /// Nudges on the process-wide bus for the loop test's own agent (other
    /// tests emit `agent_health` nudges too).
    fn count_nudges(
        bus: &mut tokio::sync::broadcast::Receiver<permagent::events::PermagentEvent>,
    ) -> usize {
        let mut n = 0;
        while let Ok(evt) = bus.try_recv() {
            if evt.payload["kind"] == NUDGE_KIND && evt.payload["subject"] == LOOP_AGENT {
                n += 1;
            }
        }
        n
    }

    const LOOP_AGENT: &str = "zz_loop_test_agent";

    fn broken() -> Vec<NoticeItem> {
        vec![NoticeItem {
            agent_id: LOOP_AGENT.into(),
            display_name: "Loop test agent".into(),
            state: HealthState::Failing,
            reason: "refused: over budget".into(),
            class_key: "over_budget".into(),
        }]
    }

    /// R5: when the notice cannot be recorded it must not be delivered, or the
    /// same nudge and briefing would go out on every waking tick.
    #[tokio::test]
    async fn a_notice_that_cannot_be_recorded_is_not_delivered() {
        let pool = full_pool().await;
        sqlx::query("DROP TABLE agent_health_notice")
            .execute(&pool)
            .await
            .unwrap();
        let mut bus = permagent::events::subscribe();
        let items = || {
            vec![NoticeItem {
                agent_id: "zz_unrecordable_agent".into(),
                display_name: "Unrecordable".into(),
                state: HealthState::Failing,
                reason: "failed".into(),
                class_key: "other".into(),
            }]
        };
        for hour in [9, 10, 11] {
            let _ = tick(&pool, items(), local(24, hour)).await;
        }
        let mut seen = 0;
        while let Ok(evt) = bus.try_recv() {
            if evt.payload["subject"] == "zz_unrecordable_agent" {
                seen += 1;
            }
        }
        assert_eq!(seen, 0);
        assert_eq!(permagent::briefings::unacknowledged_count(&pool).await, 0);
    }

    /// The loop's real decision and effects: quiet hours hold, one send per day
    /// of new content, and with no client connected the notice stays pending
    /// and comes back instead of being lost.
    #[tokio::test]
    async fn the_loop_holds_at_night_sends_once_and_resurfaces_what_nobody_acknowledged() {
        let pool = full_pool().await;
        let mut bus = permagent::events::subscribe();
        // 03:00: nothing sent, nothing stored.
        assert_eq!(tick(&pool, broken(), local(24, 3)).await, TickAction::Idle);
        assert!(health::pending_notice(&pool).await.is_none());
        assert_eq!(count_nudges(&mut bus), 0);

        // 09:00: one send.
        assert!(matches!(
            tick(&pool, broken(), local(24, 9)).await,
            TickAction::Send(_)
        ));
        assert_eq!(count_nudges(&mut bus), 1);
        assert_eq!(
            health::pending_notice(&pool).await.unwrap().subject,
            LOOP_AGENT
        );

        // A second 09:00-ish tick the same day: no send.
        assert_eq!(tick(&pool, broken(), local(24, 10)).await, TickAction::Idle);
        assert_eq!(count_nudges(&mut bus), 0);

        // Nobody was connected: the next morning it is re-surfaced.
        assert!(matches!(
            tick(&pool, broken(), local(25, 9)).await,
            TickAction::Resurface(_)
        ));
        assert_eq!(count_nudges(&mut bus), 1);
        assert_eq!(tick(&pool, broken(), local(25, 12)).await, TickAction::Idle);

        // Acknowledged: quiet from then on.
        health::ack_pending(&pool).await;
        assert_eq!(tick(&pool, broken(), local(26, 9)).await, TickAction::Idle);
        assert_eq!(count_nudges(&mut bus), 0);
    }
}
