use crate::state::AppState;
use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Extension, Json, Router,
};
use chrono::{NaiveTime, Utc};
use permagent::scheduler::ScheduledJob;
use permagent::session::session_manager::SessionType;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub mod numbers;
use numbers::{KeptTotals, Totals};

#[derive(Serialize)]
struct Identity {
    name: String,
    traits: Vec<String>,
    tone: String,
}

#[derive(Serialize)]
struct ActiveSession {
    id: String,
    name: String,
    started_at: String,
}

#[derive(Serialize)]
pub struct RecentTask {
    id: String,
    description: String,
    status: String,
    tool_used: Option<String>,
    completed_at: Option<String>,
}

// `null` in these two says "not counted yet", where a zero would be believed. Both
// objects are always there: an older page reads their fields without asking.

#[derive(Serialize)]
struct TodayTotals {
    messages_sent: Option<usize>,
    tasks_dispatched: Option<usize>,
    scheduled_fires: Option<usize>,
    memories_formed: Option<usize>,
}

#[derive(Serialize)]
struct LifetimeStats {
    total_memories: Option<usize>,
    total_sessions: Option<usize>,
    days_active: Option<usize>,
    first_active: Option<String>,
}

#[derive(Serialize)]
struct NextScheduled {
    id: String,
    cron: String,
    currently_running: bool,
}

/// One unread report from a worker agent, for the HUD. Mirrors what Henry sees
/// in his own brief, so the user and Henry are looking at the same list.
#[derive(Serialize)]
struct BriefingSummary {
    id: String,
    from: String,
    severity: String,
    summary: String,
    created_at: String,
}

#[derive(Serialize)]
struct HenryStatusResponse {
    identity: Identity,
    current_state: String,
    active_sessions: Vec<ActiveSession>,
    current_tool: Option<String>,
    tasks_in_flight: usize,
    recent_tasks: Vec<RecentTask>,
    today_totals: TodayTotals,
    lifetime_stats: LifetimeStats,
    next_scheduled: Option<NextScheduled>,
    /// What Henry's agents have reported and he has not yet cleared.
    briefings: Vec<BriefingSummary>,
}

async fn henry_status(
    State(state): State<Arc<AppState>>,
    Extension(kept): Extension<Arc<KeptTotals>>,
) -> Json<HenryStatusResponse> {
    let now = Utc::now();
    let today_midnight = day_start(&now.with_timezone(&chrono::Local));
    let two_min_ago = now - chrono::Duration::seconds(120);

    // Identity from persona
    let persona = state.persona.read().await;
    let identity = Identity {
        name: persona.first_name.clone(),
        traits: persona.traits.clone(),
        tone: persona.tone.clone(),
    };
    drop(persona);

    // Sessions active in the last two minutes. The page asks every two seconds,
    // so read only those rows through the `updated_at` index (totals come from
    // the kept count below), not the whole sessions table.
    let sessions = state
        .session_manager()
        .list_session_activity_since(two_min_ago, false)
        .await
        .unwrap_or_default();

    let active: Vec<_> = sessions
        .iter()
        .filter(|s| {
            s.updated_at >= two_min_ago
                && matches!(s.session_type, SessionType::User | SessionType::Scheduled)
        })
        .collect();

    let active_sessions: Vec<ActiveSession> = active
        .iter()
        .take(5)
        .map(|s| ActiveSession {
            id: s.id.clone(),
            name: if s.name.is_empty() || s.name == "New Chat" {
                format!("Session {}", s.id.get(..8).unwrap_or(&s.id))
            } else {
                s.name.clone()
            },
            started_at: s.created_at.to_rfc3339(),
        })
        .collect();

    // Current tool: check active session event buses for in-flight requests
    let current_tool = find_current_tool(&state, &active_sessions).await;

    // Determine state from the in-flight signals only. A session that merely
    // exists, or was touched in the last two minutes (a blank "New Chat"), is
    // NOT activity. See `derive_henry_state`.
    let current_state = derive_henry_state(
        permagent::events::agent_runtime_state("henry"),
        current_tool.is_some(),
    )
    .to_string();

    let pool = state.session_manager().pool_clone().await.ok();
    let numbers::Now {
        tasks_in_flight,
        recent_tasks,
        briefings,
    } = match &pool {
        Some(pool) => numbers::read_now(pool).await,
        None => numbers::Now::default(),
    };

    let counted = pool.and_then(|pool| {
        let scheduler = state.scheduler();
        kept.get(today_midnight, move || async move {
            let mut totals = numbers::count(&pool, today_midnight).await;
            totals.jobs = scheduler.list_scheduled_jobs().await;
            totals
        })
    });

    // Scheduled jobs. This is HENRY's status, so it reports only jobs Henry
    // owns. A job carrying a `worker_persona` belongs to that agent — the
    // Steward's `git-steward` recipe being the case that surfaced this: with no
    // ownership filter, the globally-oldest job won `next_scheduled` regardless
    // of whose it was, and Henry's HUD announced the Steward's cron as his own.
    let jobs = counted
        .as_deref()
        .map(|t| t.jobs.as_slice())
        .unwrap_or_default();
    let henry_owned = || jobs.iter().filter(|j| j.worker_persona.is_none());

    let scheduled_fires_today = henry_owned()
        .filter(|j| j.last_run.map(|lr| lr >= today_midnight).unwrap_or(false))
        .count();

    let next_scheduled = next_scheduled(henry_owned());

    let (today_totals, lifetime_stats) =
        totals_in_answer(counted.as_deref(), today_midnight, scheduled_fires_today);

    let roster = state.agent_config.read().await;
    let briefings = briefings
        .into_iter()
        .map(|b| BriefingSummary {
            from: permagent::briefings::display_name_in(&roster, &b.from_agent),
            id: b.id,
            severity: b.severity.render().to_string(),
            summary: b.summary,
            created_at: b.created_at,
        })
        .collect();
    drop(roster);

    Json(HenryStatusResponse {
        identity,
        current_state,
        active_sessions,
        current_tool,
        tasks_in_flight,
        recent_tasks,
        today_totals,
        lifetime_stats,
        next_scheduled,
        briefings,
    })
}

/// The job the HUD names as next. A paused or held job has no fire of its own
/// ahead, only one that a person starts.
fn next_scheduled<'a>(jobs: impl Iterator<Item = &'a ScheduledJob>) -> Option<NextScheduled> {
    jobs.filter(|j| !j.paused && !j.held)
        .min_by_key(|j| j.last_run)
        .map(|j| NextScheduled {
            id: j.id.clone(),
            cron: j.cron.clone(),
            currently_running: j.currently_running,
        })
}

/// Henry's coarse runtime state, derived ONLY from in-flight work.
///
/// `runtime` is the reply-loop registry (`permagent::events`, a Drop-guarded
/// in-flight count plus a real error latch); `has_in_flight_request` is whether
/// any session event bus holds an active request. Session recency is
/// deliberately not an input: creating an empty chat session must not make an
/// idle agent look busy. Shared by this route and the agent-state tick
/// (`crate::agent_state_tick`) so both derive state identically.
///
/// Returns `tool_call` | `in_conversation` | `idle` | `error`.
pub(crate) fn derive_henry_state(
    runtime: Option<permagent::events::AgentRuntimeState>,
    has_in_flight_request: bool,
) -> &'static str {
    use permagent::events::AgentRuntimeState;
    match (runtime, has_in_flight_request) {
        (_, true) => "tool_call",
        (Some(AgentRuntimeState::Working), false) => "in_conversation",
        (Some(AgentRuntimeState::Error), false) => "error",
        (Some(AgentRuntimeState::Available), false) | (None, false) => "idle",
    }
}

/// Check active session buses for in-flight requests, returning the name of the
/// tool currently executing (#84). Falls back to `"active"` when a request is in
/// flight but no specific tool is running yet (e.g. the model is still
/// generating) — preserving the pre-#84 "is Henry busy" signal.
async fn find_current_tool(state: &AppState, active_sessions: &[ActiveSession]) -> Option<String> {
    for session in active_sessions {
        if let Some(bus) = state.get_event_bus(&session.id).await {
            let request_ids = bus.active_request_ids().await;
            if !request_ids.is_empty() {
                return Some(
                    bus.current_tool()
                        .await
                        .unwrap_or_else(|| "active".to_string()),
                );
            }
        }
    }
    None
}

/// The moment the owner's day began: midnight on the clock of this Mac, or the
/// first moment after it where a change of the clock skips midnight.
fn day_start<Tz: chrono::TimeZone>(now: &chrono::DateTime<Tz>) -> chrono::DateTime<Utc> {
    let midnight = now.date_naive().and_time(NaiveTime::MIN);
    let zone = now.timezone();
    (0..=12)
        .find_map(|quarter| {
            zone.from_local_datetime(&(midnight + chrono::Duration::minutes(15 * quarter)))
                .earliest()
        })
        .map_or_else(
            || now.with_timezone(&Utc),
            |start| start.with_timezone(&Utc),
        )
}

/// The counts as the answer shows them. Those of an earlier day are not of today.
fn totals_in_answer(
    counted: Option<&Totals>,
    today: chrono::DateTime<Utc>,
    scheduled_fires: usize,
) -> (TodayTotals, LifetimeStats) {
    let of_today = counted.filter(|t| t.day_start == today);
    (
        TodayTotals {
            messages_sent: of_today.and_then(|t| t.messages_today),
            tasks_dispatched: of_today.and_then(|t| t.tasks_today),
            scheduled_fires: of_today.map(|_| scheduled_fires),
            memories_formed: of_today.and_then(|t| t.memories_today),
        },
        LifetimeStats {
            total_memories: counted.and_then(|t| t.total_memories),
            total_sessions: counted.and_then(|t| t.total_sessions),
            days_active: counted.and_then(|t| t.days_active),
            first_active: counted.and_then(|t| t.first_active.clone()),
        },
    )
}

#[derive(Deserialize)]
struct AckBriefingsRequest {
    ids: Vec<String>,
}

#[derive(Serialize)]
struct AckBriefingsResponse {
    acknowledged: u64,
}

/// Wave-1 item 5: briefings were un-acknowledgeable — no route, no button —
/// so the unacked list only ever grew. Ack means "seen", never approval
/// (the briefings.rs contract).
async fn ack_briefings(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AckBriefingsRequest>,
) -> Result<Json<AckBriefingsResponse>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let acknowledged = permagent::briefings::acknowledge(&pool, &req.ids)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(AckBriefingsResponse { acknowledged }))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/henry/status", get(henry_status))
        .route("/api/henry/briefings/ack", post(ack_briefings))
        .layer(Extension(Arc::new(KeptTotals::default())))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::{derive_henry_state, next_scheduled};
    use permagent::events::AgentRuntimeState;
    use permagent::scheduler::ScheduledJob;

    #[test]
    fn a_held_job_is_never_next_scheduled() {
        let job = |id: &str, held: bool, ran: i64| ScheduledJob {
            id: id.to_string(),
            held,
            last_run: chrono::DateTime::from_timestamp(ran, 0),
            ..Default::default()
        };
        // The held job ran longest ago, so nothing but the filter passes it over.
        let jobs = [job("held", true, 0), job("next", false, 60)];
        assert_eq!(next_scheduled(jobs.iter()).unwrap().id, "next");
        assert!(next_scheduled(jobs[..1].iter()).is_none());
    }

    #[test]
    fn blank_session_is_not_working() {
        // A freshly created, empty session: no turn ever ran, no request.
        assert_eq!(derive_henry_state(None, false), "idle");
    }

    #[test]
    fn idle_after_a_finished_turn() {
        assert_eq!(
            derive_henry_state(Some(AgentRuntimeState::Available), false),
            "idle"
        );
    }

    #[test]
    fn in_flight_reply_turn_is_working() {
        assert_eq!(
            derive_henry_state(Some(AgentRuntimeState::Working), false),
            "in_conversation"
        );
    }

    #[test]
    fn in_flight_request_is_working_even_without_registry_state() {
        assert_eq!(derive_henry_state(None, true), "tool_call");
        assert_eq!(
            derive_henry_state(Some(AgentRuntimeState::Available), true),
            "tool_call"
        );
    }

    #[test]
    fn real_error_is_reported_until_new_work_starts() {
        assert_eq!(
            derive_henry_state(Some(AgentRuntimeState::Error), false),
            "error"
        );
        assert_eq!(
            derive_henry_state(Some(AgentRuntimeState::Error), true),
            "tool_call"
        );
    }
}

#[cfg(test)]
mod answer_tests {
    use super::*;
    use chrono::{DateTime, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, TimeZone};

    /// A clock `BEFORE` hours from UTC until the second `CHANGE`, then `AFTER` hours.
    #[derive(Clone, Debug)]
    struct Zone<const BEFORE: i32, const AFTER: i32, const CHANGE: i64>;

    impl<const BEFORE: i32, const AFTER: i32, const CHANGE: i64> TimeZone
        for Zone<BEFORE, AFTER, CHANGE>
    {
        type Offset = FixedOffset;

        fn from_offset(_: &FixedOffset) -> Self {
            Zone
        }
        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            let changed = utc.and_utc().timestamp() >= CHANGE;
            let hours = if changed { AFTER } else { BEFORE };
            FixedOffset::east_opt(hours * 3600).unwrap()
        }
        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
            let fits: Vec<FixedOffset> = [BEFORE, AFTER]
                .into_iter()
                .map(|hours| FixedOffset::east_opt(hours * 3600).unwrap())
                .filter(|offset| self.offset_from_utc_datetime(&(*local - *offset)) == *offset)
                .collect();
            match fits[..] {
                [] => LocalResult::None,
                [one] => LocalResult::Single(one),
                [first, second, ..] => LocalResult::Ambiguous(first, second),
            }
        }
        fn offset_from_utc_date(&self, utc: &NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&utc.and_time(NaiveTime::MIN))
        }
        fn offset_from_local_date(&self, local: &NaiveDate) -> LocalResult<FixedOffset> {
            self.offset_from_local_datetime(&local.and_time(NaiveTime::MIN))
        }
    }

    fn utc(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    #[test]
    fn the_day_begins_at_the_owners_midnight() {
        let start = |zone: FixedOffset, now: &str| day_start(&utc(now).with_timezone(&zone));
        let halifax = FixedOffset::west_opt(4 * 3600).unwrap();
        // 21:00 on the 28th, when UTC already has the 29th.
        assert_eq!(
            start(halifax, "2026-12-29T01:00:00Z"),
            utc("2026-12-28T04:00:00Z")
        );
        assert_eq!(
            start(halifax, "2026-12-29T04:00:00Z"),
            utc("2026-12-29T04:00:00Z")
        );
    }

    #[test]
    fn the_day_begins_at_midnight_when_the_clock_changes() {
        // Halifax, 8 March 2026, 02:00 becomes 03:00: a day of 23 hours.
        let spring = Zone::<-4, -3, 1_772_949_600>;
        let noon = utc("2026-03-08T15:00:00Z").with_timezone(&spring);
        assert_eq!(day_start(&noon), utc("2026-03-08T04:00:00Z"));
        let next = utc("2026-03-09T15:00:00Z").with_timezone(&spring);
        assert_eq!(day_start(&next), utc("2026-03-09T03:00:00Z"));

        // Halifax, 1 November 2026, 02:00 becomes 01:00: a day of 25 hours.
        let autumn = Zone::<-3, -4, 1_793_509_200>;
        let evening = utc("2026-11-02T03:30:00Z").with_timezone(&autumn);
        assert_eq!(day_start(&evening), utc("2026-11-01T03:00:00Z"));

        // Santiago, 6 September 2026: midnight becomes 01:00 and does not exist.
        let skipped = Zone::<-4, -3, 1_788_667_200>;
        let noon = utc("2026-09-06T15:00:00Z").with_timezone(&skipped);
        assert_eq!(day_start(&noon), utc("2026-09-06T04:00:00Z"));

        // Havana, 1 November 2026: 01:00 becomes midnight, for the second time.
        let twice = Zone::<-4, -5, 1_793_509_200>;
        let noon = utc("2026-11-01T17:00:00Z").with_timezone(&twice);
        assert_eq!(day_start(&noon), utc("2026-11-01T04:00:00Z"));
    }

    #[test]
    fn yesterdays_counts_are_not_shown_as_todays() {
        let counted = Totals {
            day_start: utc("2026-12-28T04:00:00Z"),
            messages_today: Some(40),
            tasks_today: Some(7),
            memories_today: Some(3),
            total_memories: Some(900),
            ..Totals::default()
        };
        let answer = |today: &str| {
            let (today, lifetime) = totals_in_answer(Some(&counted), utc(today), 2);
            serde_json::json!([today, lifetime])
        };
        let same_day = answer("2026-12-28T04:00:00Z");
        assert_eq!(same_day[0]["messages_sent"], 40);
        assert_eq!(same_day[0]["tasks_dispatched"], 7);
        assert_eq!(same_day[0]["scheduled_fires"], 2);
        let next_day = answer("2026-12-29T04:00:00Z");
        assert!(next_day[0]["messages_sent"].is_null());
        assert!(next_day[0]["tasks_dispatched"].is_null());
        assert!(next_day[0]["memories_formed"].is_null());
        // The list of the jobs is as old as the counts.
        assert!(next_day[0]["scheduled_fires"].is_null());
        assert_eq!(next_day[1]["total_memories"], 900);
    }

    /// The first answer waits for no count: every field is there, the counts are
    /// `null` and not zero. A later answer has them.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial]
    async fn the_first_answer_says_not_counted_yet() {
        use axum::body::{to_bytes, Body};
        use tower::ServiceExt;

        crate::test_support::test_root();
        let root = tempfile::tempdir().unwrap();
        let manager = permagent::execution::manager::AgentManager::new(
            Arc::new(permagent::session::SessionManager::new(
                root.path().to_owned(),
            )),
            root.path().join("schedules.json"),
            None,
            permagent::config::GooseMode::default(),
        )
        .await
        .unwrap();
        let state = AppState::with_agent_manager(true, Some(Arc::new(manager)))
            .await
            .unwrap();
        let app = routes(state);
        let ask = || async {
            let request = axum::http::Request::builder()
                .uri("/api/henry/status")
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), 1_048_576).await.unwrap();
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        };

        let first = ask().await;
        assert!(first["current_state"].is_string());
        assert!(first["recent_tasks"].is_array());
        assert_eq!(
            first["today_totals"],
            serde_json::json!({
                "messages_sent": null, "tasks_dispatched": null,
                "scheduled_fires": null, "memories_formed": null,
            })
        );
        assert_eq!(
            first["lifetime_stats"],
            serde_json::json!({
                "total_memories": null, "total_sessions": null,
                "days_active": null, "first_active": null,
            })
        );

        let mut later = first;
        for _ in 0..200 {
            if later["today_totals"]["messages_sent"].is_number() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            later = ask().await;
        }
        assert_eq!(later["today_totals"]["messages_sent"], 0);
        assert_eq!(later["today_totals"]["scheduled_fires"], 0);
    }
}
