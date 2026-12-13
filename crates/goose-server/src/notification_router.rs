//! Per-user notification routing (#66).
//!
//! Workflow code emits facts (`goal_state_changed`, `decision_created`, ...).
//! This daemon-side consumer is the single policy boundary which classifies a
//! fact and chooses delivery channels. Critical events can reach phone push,
//! warnings surface in-app, and informational events wait in a durable daily
//! digest. Channel thresholds are stored per user; NULL disables a channel.

use chrono::{Local, NaiveDate, SecondsFormat, Timelike, Utc};
use permagent::events::{self, PermagentEvent, PermagentEventType};
use sqlx::{Pool, Row, Sqlite};
use std::sync::Arc;
use std::time::Duration;

use crate::state::AppState;

const DEFAULT_USER: &str = "default";
const DIGEST_TICK: Duration = Duration::from_secs(60);
const DIGEST_RETENTION_DAYS: i64 = 90;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info = 1,
    Warning = 2,
    Critical = 3,
}

impl Severity {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Push,
    InApp,
    Digest,
}

impl Channel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::InApp => "in_app",
            Self::Digest => "digest",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Preferences {
    push_min: Option<i64>,
    in_app_min: Option<i64>,
    digest_min: Option<i64>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            push_min: Some(3),
            in_app_min: Some(2),
            digest_min: Some(1),
        }
    }
}

impl Preferences {
    fn channels(self, severity: Severity) -> Vec<Channel> {
        let level = severity as i64;
        let mut channels = Vec::new();
        if self.push_min.is_some_and(|minimum| level >= minimum) {
            channels.push(Channel::Push);
        }
        if self.in_app_min.is_some_and(|minimum| level >= minimum) {
            channels.push(Channel::InApp);
        }
        if self.digest_min.is_some_and(|minimum| level >= minimum) {
            channels.push(Channel::Digest);
        }
        channels
    }
}

/// Deterministic severity policy. Events absent from this match are ordinary
/// liveness/telemetry and must never interrupt the user.
pub fn classify(event: &PermagentEvent) -> Option<Severity> {
    match &event.event_type {
        PermagentEventType::TaskFailed | PermagentEventType::IntegrationError => {
            Some(Severity::Critical)
        }
        // Severity describes the interruption, independently of execution risk.
        PermagentEventType::DecisionCreated
            if event.payload["reason"] == permagent::decisions::CONSECUTIVE_FAILURE_LIMIT =>
        {
            Some(Severity::Warning)
        }
        PermagentEventType::DecisionCreated => match event.payload["tier"].as_i64() {
            Some(2..) => Some(Severity::Critical),
            Some(_) => Some(Severity::Warning),
            None => Some(Severity::Critical), // malformed approval fails noisy
        },
        PermagentEventType::GoalStateChanged => match event.payload["to"].as_str() {
            Some("failed" | "parked") => Some(Severity::Critical),
            Some("review" | "needs_attention" | "blocked") => Some(Severity::Warning),
            Some("complete" | "completed" | "deleted") => Some(Severity::Info),
            _ => None,
        },
        // "An agent stopped working" is not ambient chatter: it must reach the
        // in-app channel, not the digest alone.
        PermagentEventType::ProactiveNudge if event.payload["kind"] == "agent_health" => {
            Some(Severity::Warning)
        }
        PermagentEventType::ProactiveNudge | PermagentEventType::TaskCompleted => {
            Some(Severity::Info)
        }
        // Routed events are deliberately ignored, preventing an event-bus loop.
        _ => None,
    }
}

pub fn spawn(state: Arc<AppState>) {
    // Subscribe synchronously before spawning so startup cannot lose an event
    // in the gap between task creation and its first poll.
    let mut receiver = events::subscribe();
    tokio::spawn(async move {
        let pool = match permagent::session::SessionManager::instance()
            .pool_clone()
            .await
        {
            Ok(pool) => pool,
            Err(error) => {
                tracing::error!(target: "permagentd::notifications", %error, "notification router could not open the session database");
                return;
            }
        };
        // Rehydrate durable in-app events before maintenance. A crash between
        // receipt commit and emit is recovered with the same logical event ID.
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT notification_json FROM schedule_pause_episodes WHERE notification_json IS NOT NULL AND resolved_at IS NULL",
        ).fetch_all(&pool).await.unwrap_or_default();
        for raw in stored {
            if let Ok(event) = serde_json::from_str::<PermagentEvent>(&raw) {
                if event.event_type == PermagentEventType::NotificationRouted {
                    events::emit(event);
                }
            }
        }
        let mut digest_tick = tokio::time::interval(DIGEST_TICK);
        loop {
            tokio::select! {
                received = receiver.recv() => match received {
                    Ok(event) => {
                        if let Err(error) = route(&pool, event).await {
                            tracing::warn!(target: "permagentd::notifications", %error, "notification routing failed");
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                        tracing::warn!(target: "permagentd::notifications", count, "notification router lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                _ = digest_tick.tick() => {
                    // Listing reconciles schedule-file pause intents before routing.
                    let scheduler = state.scheduler();
                    let jobs = scheduler.list_scheduled_jobs().await;
                    for job in jobs {
                        if let Some(episode) = &job.pause_episode {
                            let pending: Option<(String, String, String)> = sqlx::query_as(
                                "SELECT answer, principal, decision_id FROM schedule_pause_episodes WHERE job_id = ? AND pause_episode_id = ?
                                 AND answer IS NOT NULL AND resolved_at IS NULL",
                            ).bind(&job.id).bind(&episode.id).fetch_optional(&pool).await.ok().flatten();
                            if let Some((answer, principal, decision_id)) = pending {
                                if let Err(error) = permagent::scheduler::scheduled_job_resume(
                                    scheduler.as_ref(), &pool, &job.id, &episode.id,
                                    permagent::scheduler::SchedulePauseAnswer {
                                        decision_id: &decision_id, answer: &answer, acted_by: permagent::decisions::ACTOR_JESSE,
                                        principal: &principal, from_automate: false,
                                    },
                                ).await {
                                    tracing::warn!(%error, "scheduler answer remains pending");
                                }
                            }
                        }
                    }
                    if let Err(error) = reconcile_pause_notifications(&pool).await {
                        tracing::warn!(%error, "scheduler notification remains pending");
                    }

                    if let Err(error) = permagent::decisions_effects::drain_effect_outbox(&pool).await {
                        tracing::warn!(target: "permagentd::notifications", %error, "decision effect outbox drain failed");
                    }
                    // Option A: an owner review left by an earlier process (or
                    // one that stopped reporting) is marked interrupted, never
                    // re-run; its decision is still open.
                    match permagent::native_owner_review::recover(&pool).await {
                        Ok(0) => {}
                        Ok(count) => tracing::warn!(
                            target: "permagentd::notifications",
                            count,
                            "interrupted owner review jobs"
                        ),
                        Err(error) => tracing::warn!(
                            target: "permagentd::notifications",
                            %error,
                            "owner review recovery failed"
                        ),
                    }
                    // Program-DAG continuation uses the same durable daemon
                    // maintenance cadence, but remains a separate exact
                    // handoff rail. It never turns a program transition into
                    // a decision effect or sweeps generic Ready goals.
                    let recovery = permagent::agents::platform_extensions::orchestrator::recover_pending_registered_dispatches(&pool).await;
                    if recovery.examined > 0 || recovery.unscanned > 0 || recovery.errors > 0 {
                        tracing::info!(
                            target: "permagentd::brain",
                            examined = recovery.examined,
                            auto_dispatched = recovery.auto_dispatched,
                            already_applied = recovery.already_applied,
                            approval_required = recovery.approval_required,
                            deferred = recovery.deferred,
                            unscanned = recovery.unscanned,
                            errors = recovery.errors,
                            "registered program continuation maintenance pass"
                        );
                    }
                    if let Err(error) = deliver_due_digests(&pool).await {
                        tracing::warn!(target: "permagentd::notifications", %error, "daily digest delivery failed");
                    }
                }
            }
        }
    });
}

async fn preferences(pool: &Pool<Sqlite>, user_id: &str) -> anyhow::Result<Preferences> {
    sqlx::query(
        "INSERT OR IGNORE INTO notification_preferences
         (user_id, push_min_severity, in_app_min_severity, digest_min_severity)
         VALUES (?, 3, 2, 1)",
    )
    .bind(user_id)
    .execute(pool)
    .await?;
    let row = sqlx::query(
        "SELECT push_min_severity, in_app_min_severity, digest_min_severity
         FROM notification_preferences WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map_or_else(Preferences::default, |row| Preferences {
        push_min: row.get(0),
        in_app_min: row.get(1),
        digest_min: row.get(2),
    }))
}

async fn route(pool: &Pool<Sqlite>, event: PermagentEvent) -> anyhow::Result<()> {
    route_with_push_outcome(pool, event, None).await
}

async fn route_with_push_outcome(
    pool: &Pool<Sqlite>,
    event: PermagentEvent,
    forced_push_outcome: Option<bool>,
) -> anyhow::Result<()> {
    let Some(severity) = classify(&event) else {
        return Ok(());
    };
    let pause = event.payload["reason"] == permagent::decisions::CONSECUTIVE_FAILURE_LIMIT;
    if pause {
        let materialized: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM schedule_pause_episodes e JOIN decisions d ON d.id = e.decision_id
             WHERE e.decision_id = ?)",
        ).bind(event.payload["decision_id"].as_str().unwrap_or_default()).fetch_one(pool).await?;
        if !materialized {
            return Ok(());
        }
        let recorded: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM schedule_pause_episodes WHERE decision_id = ? AND notification_json IS NOT NULL)",
        ).bind(event.payload["decision_id"].as_str().unwrap_or_default()).fetch_one(pool).await?;
        if recorded {
            return Ok(());
        }
    }
    let user_id = event.payload["user_id"].as_str().unwrap_or(DEFAULT_USER);
    let source_type = serde_json::to_value(&event.event_type)?
        .as_str()
        .unwrap_or("unknown")
        .to_owned();
    for channel in preferences(pool, user_id).await?.channels(severity) {
        match channel {
            Channel::Push => {
                let delivered = match forced_push_outcome {
                    Some(delivered) => delivered,
                    None => push(&source_type, severity, &event.payload).await,
                };
                if delivered {
                    break;
                }
            }
            Channel::InApp => {
                let mut routed = events::notification_routed(
                    &event.id,
                    user_id,
                    severity.as_str(),
                    channel.as_str(),
                    &source_type,
                    &event.payload,
                );
                if pause {
                    routed.id = format!("{}:in_app", event.id);
                    let changed = sqlx::query(
                        "UPDATE schedule_pause_episodes SET notification_json = ?
                        WHERE decision_id = ? AND notification_json IS NULL",
                    )
                    .bind(serde_json::to_string(&routed)?)
                    .bind(event.payload["decision_id"].as_str().unwrap_or_default())
                    .execute(pool)
                    .await?
                    .rows_affected();
                    if changed == 0 {
                        return Ok(());
                    }
                }
                events::emit(routed);
                break;
            }
            Channel::Digest => {
                sqlx::query(
                    "INSERT OR IGNORE INTO notification_digest_entries
                     (user_id, source_event_id, severity, source_type, payload_json)
                     VALUES (?, ?, ?, ?, ?)",
                )
                .bind(user_id)
                .bind(&event.id)
                .bind(severity as i64)
                .bind(&source_type)
                .bind(serde_json::to_string(&event.payload)?)
                .execute(pool)
                .await?;
                break;
            }
        }
    }
    if pause {
        sqlx::query(
            "UPDATE schedule_pause_episodes SET notification_json = ?
            WHERE decision_id = ? AND notification_json IS NULL",
        )
        .bind(serde_json::to_string(&event)?)
        .bind(event.payload["decision_id"].as_str().unwrap_or_default())
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn reconcile_pause_notifications(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    let pending: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT job_id, pause_episode_id, decision_id FROM schedule_pause_episodes WHERE notification_json IS NULL
         AND EXISTS (SELECT 1 FROM decisions WHERE id = decision_id)",
    ).fetch_all(pool).await?;
    for (job, episode, decision) in pending {
        route(
            pool,
            permagent::decisions::schedule_pause_event(&job, &episode, &decision),
        )
        .await?;
    }
    Ok(())
}

async fn deliver_due_digests(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    let now = Local::now();
    deliver_due_digests_at(pool, now.hour() as i64, now.date_naive()).await
}

async fn deliver_due_digests_at(
    pool: &Pool<Sqlite>,
    hour: i64,
    today: NaiveDate,
) -> anyhow::Result<()> {
    let retention_cutoff = (Utc::now() - chrono::Duration::days(DIGEST_RETENTION_DAYS))
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    sqlx::query(
        "DELETE FROM notification_digest_entries
         WHERE delivered_at IS NOT NULL AND delivered_at < ?",
    )
    .bind(retention_cutoff)
    .execute(pool)
    .await?;

    sqlx::query(
        "INSERT OR IGNORE INTO notification_preferences
         (user_id, push_min_severity, in_app_min_severity, digest_min_severity)
         SELECT DISTINCT user_id, 3, 2, 1 FROM notification_digest_entries
         WHERE delivered_at IS NULL",
    )
    .execute(pool)
    .await?;
    let today = today.format("%Y-%m-%d").to_string();
    let users = sqlx::query(
        "SELECT p.user_id FROM notification_preferences p
         WHERE p.digest_min_severity IS NOT NULL AND p.digest_hour_local <= ?
           AND (p.last_digest_delivery_date IS NULL
                OR p.last_digest_delivery_date <> ?)
           AND EXISTS (SELECT 1 FROM notification_digest_entries d
                       WHERE d.user_id = p.user_id AND d.delivered_at IS NULL)",
    )
    .bind(hour)
    .bind(&today)
    .fetch_all(pool)
    .await?;
    for user in users {
        let user_id: String = user.get(0);
        let mut tx = pool.begin().await?;
        let rows = sqlx::query(
            "SELECT id, source_event_id, severity, source_type, payload_json
             FROM notification_digest_entries
             WHERE user_id = ? AND delivered_at IS NULL ORDER BY created_at, id",
        )
        .bind(&user_id)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            tx.rollback().await?;
            continue;
        }
        let mut routed_events = Vec::with_capacity(rows.len());
        for row in &rows {
            let payload_json: String = row.get(4);
            let payload: serde_json::Value =
                serde_json::from_str(&payload_json).unwrap_or_default();
            let severity = match row.get::<i64, _>(2) {
                3 => "critical",
                2 => "warning",
                _ => "info",
            };
            routed_events.push(events::notification_routed(
                &row.get::<String, _>(1),
                &user_id,
                severity,
                "digest",
                &row.get::<String, _>(3),
                &payload,
            ));
        }
        sqlx::query(
            "UPDATE notification_digest_entries
             SET delivered_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE user_id = ? AND delivered_at IS NULL",
        )
        .bind(&user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE notification_preferences
             SET last_digest_delivery_date = ?,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE user_id = ?",
        )
        .bind(&today)
        .bind(&user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        for event in routed_events {
            events::emit(event);
        }
        events::emit(events::notification_digest_ready(
            &user_id,
            rows.len() as i64,
        ));
    }
    Ok(())
}

async fn push(source_type: &str, severity: Severity, payload: &serde_json::Value) -> bool {
    let Ok(topic) = std::env::var("PERMAGENT_NTFY_TOPIC") else {
        return false;
    };
    if topic.trim().is_empty() {
        return false;
    }
    let server =
        std::env::var("PERMAGENT_NTFY_SERVER").unwrap_or_else(|_| "https://ntfy.sh".to_owned());
    let url = format!("{}/{}", server.trim_end_matches('/'), topic.trim());
    let body = match source_type {
        "decision_created" => format!(
            "A decision needs your attention ({})",
            payload["kind"].as_str().unwrap_or("approval")
        ),
        "goal_state_changed" => format!(
            "Goal {} is {}",
            payload["goal_id"].as_str().unwrap_or(""),
            payload["to"].as_str().unwrap_or("waiting")
        ),
        _ => format!("Permagent reported {source_type}"),
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    else {
        return false;
    };
    match client
        .post(url)
        .header("Title", format!("Permagent {}", severity.as_str()))
        .header(
            "Priority",
            if severity == Severity::Critical {
                "urgent"
            } else {
                "default"
            },
        )
        .body(body)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => true,
        Ok(response) => {
            tracing::warn!(target: "permagentd::notifications", status = %response.status(), "phone push rejected");
            false
        }
        Err(error) => {
            tracing::warn!(target: "permagentd::notifications", %error, "phone push failed");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: PermagentEventType, payload: serde_json::Value) -> PermagentEvent {
        PermagentEvent::new(kind, payload)
    }

    #[test]
    fn classifies_decisions_and_goal_outcomes() {
        assert_eq!(
            classify(&event(
                PermagentEventType::DecisionCreated,
                serde_json::json!({"tier": 2})
            )),
            Some(Severity::Critical)
        );
        assert_eq!(
            classify(&event(
                PermagentEventType::DecisionCreated,
                serde_json::json!({"tier": 1})
            )),
            Some(Severity::Warning)
        );
        assert_eq!(
            classify(&event(
                PermagentEventType::GoalStateChanged,
                serde_json::json!({"to": "failed"})
            )),
            Some(Severity::Critical)
        );
        assert_eq!(
            classify(&event(
                PermagentEventType::GoalStateChanged,
                serde_json::json!({"to": "review"})
            )),
            Some(Severity::Warning)
        );
        assert_eq!(
            classify(&event(
                PermagentEventType::GoalStateChanged,
                serde_json::json!({"to": "complete"})
            )),
            Some(Severity::Info)
        );
    }

    #[test]
    fn ignores_routed_and_liveness_events() {
        assert_eq!(
            classify(&event(
                PermagentEventType::NotificationRouted,
                serde_json::json!({})
            )),
            None
        );
        assert_eq!(
            classify(&event(
                PermagentEventType::AgentStateChanged,
                serde_json::json!({})
            )),
            None
        );
    }

    #[test]
    fn an_agent_health_nudge_is_a_warning_and_other_nudges_stay_info() {
        assert_eq!(
            classify(&event(
                PermagentEventType::ProactiveNudge,
                serde_json::json!({"kind": "agent_health"})
            )),
            Some(Severity::Warning)
        );
        assert_eq!(
            classify(&event(
                PermagentEventType::ProactiveNudge,
                serde_json::json!({"kind": "dormant_thread"})
            )),
            Some(Severity::Info)
        );
    }

    #[test]
    fn default_thresholds_route_by_urgency() {
        let prefs = Preferences::default();
        assert_eq!(prefs.channels(Severity::Info), vec![Channel::Digest]);
        assert_eq!(
            prefs.channels(Severity::Warning),
            vec![Channel::InApp, Channel::Digest]
        );
        assert_eq!(
            prefs.channels(Severity::Critical),
            vec![Channel::Push, Channel::InApp, Channel::Digest]
        );
    }

    async fn routing_pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE users (id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO users VALUES ('default')")
            .execute(&pool)
            .await
            .unwrap();
        permagent::session::spectral_schema::apply_notification_routing_schema(&pool)
            .await
            .unwrap();
        pool
    }

    #[tokio::test]
    async fn wiring_emits_in_app_instruction_for_warning() {
        let pool = routing_pool().await;
        let mut receiver = events::subscribe();
        let source = event(
            PermagentEventType::DecisionCreated,
            serde_json::json!({"decision_id": "d-1", "kind": "choice", "tier": 1}),
        );
        route(&pool, source.clone()).await.unwrap();

        let routed = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let candidate = receiver.recv().await.unwrap();
                if candidate.event_type == PermagentEventType::NotificationRouted
                    && candidate.payload["source_event_id"] == source.id
                {
                    break candidate;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(routed.event_type, PermagentEventType::NotificationRouted);
        assert_eq!(routed.payload["source_event_id"], source.id);
        assert_eq!(routed.payload["severity"], "warning");
        assert_eq!(routed.payload["channel"], "in_app");
    }

    #[tokio::test]
    async fn unavailable_or_rejected_push_falls_through_to_in_app() {
        let pool = routing_pool().await;
        let mut receiver = events::subscribe();
        let source = event(
            PermagentEventType::TaskFailed,
            serde_json::json!({"task_id": "t-critical"}),
        );
        route_with_push_outcome(&pool, source.clone(), Some(false))
            .await
            .unwrap();
        let routed = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let candidate = receiver.recv().await.unwrap();
                if candidate.event_type == PermagentEventType::NotificationRouted
                    && candidate.payload["source_event_id"] == source.id
                {
                    break candidate;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(routed.payload["source_event_id"], source.id);
        assert_eq!(routed.payload["channel"], "in_app");
        assert_eq!(routed.payload["severity"], "critical");
    }

    #[tokio::test]
    async fn replayed_info_event_queues_digest_once() {
        let pool = routing_pool().await;
        let source = event(
            PermagentEventType::TaskCompleted,
            serde_json::json!({"task_id": "t-1"}),
        );
        route(&pool, source.clone()).await.unwrap();
        route(&pool, source.clone()).await.unwrap();
        let queued: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_digest_entries WHERE source_event_id = ?",
        )
        .bind(source.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(queued, 1, "event replay cannot duplicate a digest entry");
    }

    #[tokio::test]
    async fn per_user_null_threshold_disables_channel() {
        let pool = routing_pool().await;
        sqlx::query(
            "UPDATE notification_preferences
             SET push_min_severity = NULL, in_app_min_severity = NULL
             WHERE user_id = 'default'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let prefs = preferences(&pool, "default").await.unwrap();
        assert_eq!(prefs.channels(Severity::Critical), vec![Channel::Digest]);
    }

    #[tokio::test]
    async fn user_created_after_migration_gets_defaults_and_digest_delivery() {
        let pool = routing_pool().await;
        sqlx::query("INSERT INTO users VALUES ('later-user')")
            .execute(&pool)
            .await
            .unwrap();
        let source = event(
            PermagentEventType::TaskCompleted,
            serde_json::json!({"task_id": "late", "user_id": "later-user"}),
        );
        route(&pool, source).await.unwrap();
        let preference_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_preferences WHERE user_id = 'later-user'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(preference_count, 1);

        deliver_due_digests_at(&pool, 23, NaiveDate::from_ymd_opt(2026, 7, 22).unwrap())
            .await
            .unwrap();
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_digest_entries
             WHERE user_id = 'later-user' AND delivered_at IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pending, 0);
    }

    #[tokio::test]
    async fn due_digest_emits_entries_once_and_marks_them_delivered() {
        let pool = routing_pool().await;
        sqlx::query(
            "UPDATE notification_preferences SET digest_hour_local = ?
             WHERE user_id = 'default'",
        )
        .bind(Local::now().hour() as i64)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO notification_digest_entries
             (user_id, source_event_id, severity, source_type, payload_json)
             VALUES ('default', 'digest-source', 1, 'task_completed', '{\"task_id\":\"t-1\"}')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut receiver = events::subscribe();
        deliver_due_digests(&pool).await.unwrap();

        let delivered = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let candidate = receiver.recv().await.unwrap();
                if candidate.event_type == PermagentEventType::NotificationRouted
                    && candidate.payload["source_event_id"] == "digest-source"
                {
                    break candidate;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(delivered.payload["channel"], "digest");
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_digest_entries WHERE delivered_at IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pending, 0);

        deliver_due_digests(&pool).await.unwrap();
        let delivered_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_digest_entries WHERE delivered_at IS NOT NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(delivered_count, 1, "a later tick cannot redeliver the row");
    }

    #[tokio::test]
    async fn digest_tick_prunes_only_delivered_rows_older_than_retention_window() {
        let pool = routing_pool().await;
        sqlx::query(
            "INSERT INTO notification_digest_entries
             (user_id, source_event_id, severity, source_type, payload_json, created_at,
              delivered_at)
             VALUES
               ('default', 'old-delivered', 1, 'task_completed', '{}',
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-91 days'),
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-91 days')),
               ('default', 'recent-delivered', 1, 'task_completed', '{}',
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-89 days'),
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-89 days')),
               ('default', 'old-pending', 1, 'task_completed', '{}',
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-91 days'), NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();

        deliver_due_digests_at(&pool, 0, Local::now().date_naive())
            .await
            .unwrap();

        let remaining: Vec<String> = sqlx::query_scalar(
            "SELECT source_event_id FROM notification_digest_entries
             ORDER BY source_event_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            remaining,
            vec!["old-pending".to_owned(), "recent-delivered".to_owned()]
        );
    }

    #[tokio::test]
    async fn overdue_digest_delivers_once_per_local_date() {
        let pool = routing_pool().await;
        sqlx::query(
            "UPDATE notification_preferences SET digest_hour_local = 8
             WHERE user_id = 'default'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO notification_digest_entries
             (user_id, source_event_id, severity, source_type, payload_json)
             VALUES ('default', 'overdue', 1, 'task_completed', '{}')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 7, 22).unwrap();
        deliver_due_digests_at(&pool, 10, today).await.unwrap();
        let delivered: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_digest_entries
             WHERE source_event_id = 'overdue' AND delivered_at IS NOT NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let last_date: String = sqlx::query_scalar(
            "SELECT last_digest_delivery_date FROM notification_preferences
             WHERE user_id = 'default'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(delivered, 1);
        assert_eq!(last_date, "2026-07-22");

        sqlx::query(
            "INSERT INTO notification_digest_entries
             (user_id, source_event_id, severity, source_type, payload_json)
             VALUES ('default', 'same-day', 1, 'task_completed', '{}')",
        )
        .execute(&pool)
        .await
        .unwrap();
        deliver_due_digests_at(&pool, 12, today).await.unwrap();
        let still_pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_digest_entries
             WHERE source_event_id = 'same-day' AND delivered_at IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            still_pending, 1,
            "only one digest is delivered per local date"
        );
    }

    #[tokio::test]
    async fn failed_delivery_transaction_emits_no_digest_entry() {
        let pool = routing_pool().await;
        sqlx::query(
            "UPDATE notification_preferences SET digest_hour_local = 0
             WHERE user_id = 'default'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO notification_digest_entries
             (user_id, source_event_id, severity, source_type, payload_json)
             VALUES ('default', 'must-not-emit', 1, 'task_completed', '{}')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_digest_delivery BEFORE UPDATE OF delivered_at
             ON notification_digest_entries BEGIN SELECT RAISE(ABORT, 'test failure'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut receiver = events::subscribe();
        let result =
            deliver_due_digests_at(&pool, 23, NaiveDate::from_ymd_opt(2026, 7, 22).unwrap()).await;
        assert!(result.is_err());
        let emitted = tokio::time::timeout(Duration::from_millis(50), async {
            loop {
                let candidate = receiver.recv().await.unwrap();
                if candidate.event_type == PermagentEventType::NotificationRouted
                    && candidate.payload["source_event_id"] == "must-not-emit"
                {
                    break;
                }
            }
        })
        .await;
        assert!(emitted.is_err(), "rolled-back rows must not be emitted");
    }
    async fn pause_routing_pool() -> Pool<Sqlite> {
        let pool = routing_pool().await;
        sqlx::query(
            "CREATE TABLE risk_policy(action_class TEXT PRIMARY KEY, tier INTEGER, rationale TEXT)",
        )
        .execute(&pool)
        .await
        .unwrap();
        permagent::session::spectral_schema::apply_schedule_pause_schema(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE decisions(id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO decisions(id) VALUES ('decision')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO schedule_pause_episodes(job_id, pause_episode_id, decision_id, payload_json, headline, job_json)
            VALUES ('job', 'episode', 'decision', '{}', 'pause', '{}')").execute(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn pending_pause_intent_cannot_deliver_before_decision_materializes() {
        let pool = pause_routing_pool().await;
        sqlx::query("DELETE FROM decisions")
            .execute(&pool)
            .await
            .unwrap();
        reconcile_pause_notifications(&pool).await.unwrap();
        let receipt: Option<String> =
            sqlx::query_scalar("SELECT notification_json FROM schedule_pause_episodes")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(receipt.is_none());
        sqlx::query("INSERT INTO decisions(id) VALUES ('decision')")
            .execute(&pool)
            .await
            .unwrap();
        reconcile_pause_notifications(&pool).await.unwrap();
        let receipt: Option<String> =
            sqlx::query_scalar("SELECT notification_json FROM schedule_pause_episodes")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(receipt.is_some());
    }

    #[tokio::test]
    async fn correction_pending_pause_cannot_notify_until_decision_materializes() {
        let pool = pause_routing_pool().await;
        sqlx::query("DELETE FROM decisions")
            .execute(&pool)
            .await
            .unwrap();
        reconcile_pause_notifications(&pool).await.unwrap();
        route(
            &pool,
            permagent::decisions::schedule_pause_event("job", "episode", "decision"),
        )
        .await
        .unwrap();
        let receipt: Option<String> =
            sqlx::query_scalar("SELECT notification_json FROM schedule_pause_episodes")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(receipt.is_none());
        sqlx::query("INSERT INTO decisions VALUES ('decision')")
            .execute(&pool)
            .await
            .unwrap();
        reconcile_pause_notifications(&pool).await.unwrap();
        let first: String =
            sqlx::query_scalar("SELECT notification_json FROM schedule_pause_episodes")
                .fetch_one(&pool)
                .await
                .unwrap();
        reconcile_pause_notifications(&pool).await.unwrap();
        let second: String =
            sqlx::query_scalar("SELECT notification_json FROM schedule_pause_episodes")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn acceptance_01_and_08_pause_routes_one_in_app_warning_independent_of_risk() {
        let pool = pause_routing_pool().await;
        let source = permagent::decisions::schedule_pause_event("job", "episode", "decision");
        assert_eq!(source.payload["tier"], 2);
        assert_eq!(classify(&source), Some(Severity::Warning));
        route(&pool, source.clone()).await.unwrap();
        let first: String =
            sqlx::query_scalar("SELECT notification_json FROM schedule_pause_episodes")
                .fetch_one(&pool)
                .await
                .unwrap();
        let routed: PermagentEvent = serde_json::from_str(&first).unwrap();
        // Expected values copied from Severity::as_str and Channel::as_str.
        assert_eq!(routed.payload["severity"], "warning");
        assert_eq!(routed.payload["channel"], "in_app");
        assert_eq!(routed.payload["source_event_id"], source.id);
        route(&pool, source).await.unwrap();
        reconcile_pause_notifications(&pool).await.unwrap();
        let second: String =
            sqlx::query_scalar("SELECT notification_json FROM schedule_pause_episodes")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(first, second);
        assert_eq!(
            classify(&event(
                PermagentEventType::Activity,
                serde_json::json!({"event": {"event_type": "automation_job_auto_paused"}})
            )),
            None
        );
    }

    #[tokio::test]
    async fn acceptance_06_notification_failure_reconciles_durable_pending_row() {
        let pool = pause_routing_pool().await;
        sqlx::query("CREATE TRIGGER s2n_reject_receipt BEFORE UPDATE OF notification_json ON schedule_pause_episodes
            BEGIN SELECT RAISE(ABORT, 'test failure'); END").execute(&pool).await.unwrap();
        let source = permagent::decisions::schedule_pause_event("job", "episode", "decision");
        assert!(route(&pool, source).await.is_err());
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM schedule_pause_episodes WHERE notification_json IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pending, 1);
        sqlx::query("DROP TRIGGER s2n_reject_receipt")
            .execute(&pool)
            .await
            .unwrap();
        reconcile_pause_notifications(&pool).await.unwrap();
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM schedule_pause_episodes WHERE notification_json IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pending, 0);
    }

    #[tokio::test]
    async fn acceptance_08_pause_respects_channel_override() {
        let pool = pause_routing_pool().await;
        sqlx::query("UPDATE notification_preferences SET push_min_severity = NULL, in_app_min_severity = NULL WHERE user_id = 'default'")
            .execute(&pool).await.unwrap();
        let source = permagent::decisions::schedule_pause_event("job", "episode", "decision");
        route(&pool, source.clone()).await.unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_digest_entries WHERE source_event_id = ?",
        )
        .bind(source.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1);
    }
}
