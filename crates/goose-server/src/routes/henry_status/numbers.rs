//! The numbers of `GET /api/henry/status`, in two groups.
//!
//! [`read_now`] is read on every call: what changes by the second, each through
//! an index. [`count`] goes over the whole history: [`KeptTotals`] runs it in the
//! background while somebody asks, and every caller gets the last result.
//!
//! All statements here are SELECTs. This route writes nothing.

use super::RecentTask;
use chrono::{DateTime, Utc};
use permagent::briefings::Briefing;
use permagent::scheduler::ScheduledJob;
use sqlx::{Pool, Sqlite};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// Below the promised 60 seconds, so that a count has time to finish.
const RECOUNT_AFTER: Duration = Duration::from_secs(50);
/// A count that takes longer hangs. Another one takes its place.
const GIVE_UP_AFTER: Duration = Duration::from_secs(600);
const BRIEFINGS_SHOWN: i64 = 20;

const TASKS_RUNNING: &str = "SELECT COUNT(*) FROM tasks WHERE status = 'running'";

/// Walks `idx_tasks_completed` from its newest end and stops after five. The `+`
/// keeps SQLite off the status index: it would read and sort every finished task.
const RECENT_TASKS: &str = "SELECT id, description, status, tool_used, completed_at FROM tasks \
     WHERE completed_at > '' AND +status IN ('completed', 'failed') \
     ORDER BY completed_at DESC LIMIT 5";

const CHATS: &str = "SELECT COUNT(*), COUNT(DISTINCT date(created_at)), MIN(created_at) \
     FROM sessions WHERE session_type IN ('user', 'scheduled')";

/// `timestamp` (indexed) is when a row was written, `created_timestamp` when the
/// message was made. A summary writes all rows of a chat again, so the first only
/// narrows the search and the second decides. Seconds, but milliseconds in some
/// old and imported rows. The copies a summary makes for the agent alone are not
/// messages to the owner.
const MESSAGES_TODAY: &str = r#"SELECT COUNT(*) FROM messages
     WHERE timestamp >= ?1 AND role = 'assistant'
       AND CASE WHEN created_timestamp > 10000000000 THEN created_timestamp / 1000
                ELSE created_timestamp END >= ?2
       AND (metadata_json IS NULL OR instr(metadata_json, '"userVisible":false') = 0)"#;

/// `created_at` has no index, but a task of today has not ended before today.
const TASKS_TODAY: &str = "SELECT COUNT(*) FROM tasks \
     WHERE created_at >= ?1 AND (completed_at >= ?1 OR completed_at IS NULL)";

/// `datetime()` because the Brain holds two ways of writing the time.
const MEMORIES: &str =
    "SELECT COUNT(*), COUNT(CASE WHEN datetime(created_at) >= ?1 THEN 1 END) FROM memories";

/// What one call reads.
#[derive(Default)]
pub struct Now {
    pub tasks_in_flight: usize,
    pub recent_tasks: Vec<RecentTask>,
    pub briefings: Vec<Briefing>,
}

type TaskRow = (String, String, String, Option<String>, Option<String>);

pub async fn read_now(pool: &Pool<Sqlite>) -> Now {
    let running: i64 = sqlx::query_scalar(TASKS_RUNNING)
        .fetch_one(pool)
        .await
        .unwrap_or(0);
    let recent: Vec<TaskRow> = sqlx::query_as(RECENT_TASKS)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    Now {
        tasks_in_flight: whole(running),
        recent_tasks: recent
            .into_iter()
            .map(
                |(id, description, status, tool_used, completed_at)| RecentTask {
                    id,
                    description,
                    status,
                    tool_used,
                    completed_at,
                },
            )
            .collect(),
        // Same source and order as in Henry's own brief, so that the HUD and the
        // agent never disagree about what is open.
        briefings: permagent::briefings::unacknowledged(pool, BRIEFINGS_SHOWN).await,
    }
}

/// One count of the history. `None`: could not be counted.
#[derive(Default)]
pub struct Totals {
    /// Start of the day that the `_today` counts belong to.
    pub day_start: DateTime<Utc>,
    pub messages_today: Option<usize>,
    pub tasks_today: Option<usize>,
    pub memories_today: Option<usize>,
    pub total_memories: Option<usize>,
    pub total_sessions: Option<usize>,
    pub days_active: Option<usize>,
    pub first_active: Option<String>,
    /// Kept with the counts because listing them reads the schedule file three
    /// times. [`count`] leaves this empty: it only knows the databases.
    pub jobs: Vec<ScheduledJob>,
}

/// Counts everything that is in a database, for the day that began at `day_start`.
pub async fn count(pool: &Pool<Sqlite>, day_start: DateTime<Utc>) -> Totals {
    let stored = day_start.format("%Y-%m-%d %H:%M:%S").to_string();

    let chats: Option<(i64, i64, Option<String>)> =
        known("chats", sqlx::query_as(CHATS).fetch_one(pool).await);
    let messages: Option<i64> = known(
        "messages",
        sqlx::query_scalar(MESSAGES_TODAY)
            .bind(&stored)
            .bind(day_start.timestamp())
            .fetch_one(pool)
            .await,
    );
    let tasks: Option<i64> = known(
        "tasks",
        sqlx::query_scalar(TASKS_TODAY)
            .bind(day_start.format("%Y-%m-%dT%H:%M:%S").to_string())
            .fetch_one(pool)
            .await,
    );
    let memories = tokio::task::spawn_blocking(move || {
        crate::brain_ops::read_only_brain_conn()
            .and_then(|brain| count_memories(&brain, &stored))
            .ok()
    })
    .await
    .ok()
    .flatten();

    let (total_sessions, days_active, first_active) = match chats {
        Some((all, days, first)) => (Some(whole(all)), Some(whole(days)), first),
        None => (None, None, None),
    };
    Totals {
        day_start,
        messages_today: messages.map(whole),
        tasks_today: tasks.map(whole),
        memories_today: memories.map(|(_, today)| today),
        total_memories: memories.map(|(all, _)| all),
        total_sessions,
        days_active,
        first_active,
        jobs: Vec::new(),
    }
}

/// All memories, and those of the day that began at `day_start` (UTC, as stored).
fn count_memories(
    brain: &rusqlite::Connection,
    day_start: &str,
) -> rusqlite::Result<(usize, usize)> {
    brain.query_row(MEMORIES, [day_start], |r| Ok((r.get(0)?, r.get(1)?)))
}

fn known<T>(what: &str, read: sqlx::Result<T>) -> Option<T> {
    read.inspect_err(|error| tracing::warn!(%error, what, "status numbers: could not count"))
        .ok()
}

fn whole(n: i64) -> usize {
    usize::try_from(n).unwrap_or(0)
}

/// The last count, and the one that is running.
#[derive(Default)]
pub struct KeptTotals(Arc<Mutex<Kept>>);

#[derive(Default)]
struct Kept {
    last: Option<Arc<Totals>>,
    /// When the newest count began, and for which day.
    started: Option<(Instant, DateTime<Utc>)>,
    running: Option<JoinHandle<()>>,
}

impl KeptTotals {
    /// The last count, without waiting: `None` until the first one is done. Starts
    /// `count` in the background if the last one is due (old, or of another day)
    /// and none is running.
    pub fn get<F>(&self, day_start: DateTime<Utc>, count: impl FnOnce() -> F) -> Option<Arc<Totals>>
    where
        F: Future<Output = Totals> + Send + 'static,
    {
        let mut kept = lock(&self.0);
        let age = kept.started.map(|(at, _)| at.elapsed());
        let due = age.is_none_or(|age| age >= RECOUNT_AFTER)
            || kept.started.is_some_and(|(_, day)| day != day_start);
        // Asked of the task itself: a count that panicked is not running either.
        let running = age.is_some_and(|age| age < GIVE_UP_AFTER)
            && kept
                .running
                .as_ref()
                .is_some_and(|task| !task.is_finished());
        if due && !running {
            // One that hangs shall not come back with old numbers.
            if let Some(hanging) = kept.running.take() {
                hanging.abort();
            }
            let counting = count();
            let slot = Arc::clone(&self.0);
            kept.started = Some((Instant::now(), day_start));
            kept.running = Some(tokio::spawn(async move {
                let totals = Arc::new(counting.await);
                lock(&slot).last = Some(totals);
            }));
        }
        kept.last.clone()
    }
}

fn lock(kept: &Mutex<Kept>) -> MutexGuard<'_, Kept> {
    kept.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::config::GooseMode;
    use permagent::conversation::message::Message;
    use permagent::conversation::Conversation;
    use permagent::session::session_manager::{SessionManager, SessionType};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 18:00 UTC. In Halifax this day began at 04:00 UTC.
    const NOW: &str = "2026-12-29 18:00:00";

    fn day() -> DateTime<Utc> {
        "2026-12-29T04:00:00Z".parse().unwrap()
    }

    async fn store() -> (tempfile::TempDir, SessionManager, Pool<Sqlite>) {
        let dir = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(dir.path().to_path_buf());
        let pool = sessions.pool_clone().await.unwrap();
        (dir, sessions, pool)
    }

    /// Rows that go back from [`NOW`]: a chat every five hours, a message every
    /// minute, a task every three minutes that takes half an hour.
    const FILL: [&str; 3] = [
        r#"WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 399)
           INSERT INTO sessions (id, working_dir, session_type, created_at)
           SELECT 's' || i, '/tmp',
                  CASE i % 4 WHEN 0 THEN 'scheduled' WHEN 1 THEN 'sub_agent' ELSE 'user' END,
                  datetime(?1, '-' || (i * 5) || ' hours')
           FROM n"#,
        r#"WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 2999),
                row_at(i, t) AS (SELECT i, datetime(?1, '-' || i || ' minutes') FROM n)
           INSERT INTO messages (session_id, role, content_json, metadata_json,
                                 created_timestamp, timestamp, created_at)
           SELECT 's0', CASE i % 2 WHEN 0 THEN 'assistant' ELSE 'user' END, '[]',
                  CASE i % 3 WHEN 0 THEN NULL
                             ELSE '{"userVisible":true,"agentVisible":true}' END,
                  CAST(strftime('%s', t) AS INTEGER) * CASE i % 5 WHEN 0 THEN 1000 ELSE 1 END,
                  t, strftime('%Y-%m-%dT%H:%M:%fZ', t)
           FROM row_at"#,
        r#"WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 1999),
                row_at(i, t) AS (SELECT i, datetime(?1, '-' || (i * 3) || ' minutes') FROM n)
           INSERT INTO tasks (id, user_id, description, tool_used, status, created_at, completed_at)
           SELECT 't' || i, 'default', 'task ' || i, 'shell',
                  CASE i % 10 WHEN 0 THEN 'running' WHEN 1 THEN 'pending'
                              WHEN 2 THEN 'failed' ELSE 'completed' END,
                  strftime('%Y-%m-%dT%H:%M:%fZ', t),
                  CASE WHEN i % 10 > 1
                       THEN strftime('%Y-%m-%dT%H:%M:%fZ', t, '+30 minutes') END
           FROM row_at"#,
    ];

    /// A statement as the route sent it before.
    async fn before(pool: &Pool<Sqlite>, sql: &'static str, today: &str) -> Option<usize> {
        let n: i64 = sqlx::query_scalar(sql)
            .bind(today)
            .fetch_one(pool)
            .await
            .unwrap();
        Some(whole(n))
    }
    const MESSAGES_BEFORE: &str =
        "SELECT COUNT(*) FROM messages WHERE role = 'assistant' AND created_at >= ?1";

    #[tokio::test]
    async fn the_numbers_are_those_of_the_statements_before() {
        let (_dir, _sessions, pool) = store().await;
        for sql in FILL {
            sqlx::query(sql).bind(NOW).execute(&pool).await.unwrap();
        }
        let today = "2026-12-29T04:00:00";
        let totals = count(&pool, day()).await;

        // Every second minute from 04:00 to 18:00, both included.
        assert_eq!(totals.messages_today, Some(421));
        assert_eq!(
            totals.messages_today,
            before(&pool, MESSAGES_BEFORE, today).await
        );
        // Every third minute. One of 03:54 that ended today is not of today.
        assert_eq!(totals.tasks_today, Some(281));
        assert_eq!(
            totals.tasks_today,
            before(
                &pool,
                "SELECT COUNT(*) FROM tasks WHERE created_at >= ?1",
                today
            )
            .await
        );
        assert_eq!(totals.total_sessions, Some(300));
        assert_eq!(
            totals.days_active,
            before(
                &pool,
                "SELECT COUNT(DISTINCT date(created_at)) FROM sessions \
                 WHERE session_type IN ('user', 'scheduled')",
                today
            )
            .await
        );
        // 399 times five hours before.
        assert_eq!(totals.first_active.as_deref(), Some("2026-10-07 15:00:00"));

        let now = read_now(&pool).await;
        assert_eq!(now.tasks_in_flight, 200);
        let recent: Vec<String> = now.recent_tasks.into_iter().map(|t| t.id).collect();
        let recent_before: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE status IN ('completed', 'failed') \
             ORDER BY completed_at DESC LIMIT 5",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(recent, ["t2", "t3", "t4", "t5", "t6"]);
        assert_eq!(recent, recent_before);
    }

    #[tokio::test]
    async fn a_summarized_chat_counts_once() {
        let (_dir, sessions, pool) = store().await;
        let said = |text: &str, hours_ago: i64| {
            let mut message = Message::assistant().with_text(text);
            message.created -= hours_ago * 3600;
            message
        };
        let chat = sessions
            .create_session(
                "/tmp".into(),
                "Chat".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap();
        let messages = [said("yesterday", 10), said("today", 2), said("code", 1)];
        for message in &messages {
            sessions.add_message(&chat.id, message).await.unwrap();
        }
        let day = Utc::now() - chrono::Duration::hours(6);
        assert_eq!(count(&pool, day).await.messages_today, Some(2));

        // As `context_mgmt` leaves a chat: the old messages, the summary, and a
        // second copy of a message with code, both for the agent alone.
        let mut summarized: Vec<Message> = messages
            .iter()
            .map(|m| m.clone().with_metadata(m.metadata.with_agent_invisible()))
            .collect();
        summarized.push(Message::assistant().with_text("summary").agent_only());
        summarized.push(messages[2].clone().agent_only());
        sessions
            .replace_conversation(&chat.id, &Conversation::new_unvalidated(summarized))
            .await
            .unwrap();

        assert_eq!(count(&pool, day).await.messages_today, Some(2));
        let today = day.format("%Y-%m-%dT%H:%M:%S").to_string();
        assert_eq!(before(&pool, MESSAGES_BEFORE, &today).await, Some(5));
    }

    /// The fourth statement of a call, for the active chats, has this test in
    /// `session_manager` (`test_activity_since_query_searches_updated_index`).
    #[tokio::test]
    async fn no_statement_of_a_call_reads_a_whole_table() {
        let (_dir, _sessions, pool) = store().await;
        for (sql, index) in [
            (TASKS_RUNNING, "idx_tasks_status"),
            (RECENT_TASKS, "idx_tasks_completed"),
            (
                permagent::briefings::UNACKNOWLEDGED_SQL,
                "idx_briefings_unacked",
            ),
            // Not of a call, but of the largest table.
            (MESSAGES_TODAY, "idx_messages_timestamp"),
        ] {
            let rows: Vec<(i64, i64, i64, String)> =
                sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            let plan = rows
                .iter()
                .map(|row| row.3.as_str())
                .collect::<Vec<_>>()
                .join(" | ");
            assert!(
                plan.contains("SEARCH") && plan.contains(index) && !plan.contains("SCAN"),
                "{sql}\n{plan}"
            );
            // Five rows are not worth a sort of all finished tasks.
            assert!(
                sql != RECENT_TASKS || !plan.contains("TEMP B-TREE"),
                "{plan}"
            );
        }
    }

    #[test]
    fn a_memory_counts_by_its_moment_in_both_spellings() {
        let brain = rusqlite::Connection::open_in_memory().unwrap();
        brain
            .execute_batch(
                "CREATE TABLE memories (id TEXT PRIMARY KEY, created_at TEXT NOT NULL);
                 INSERT INTO memories VALUES
                     ('a', '2026-12-29 03:59:59'), ('b', '2026-12-29T03:59:59+00:00'),
                     ('c', '2026-12-29 04:00:00'), ('d', '2026-12-29T04:00:00.25+00:00');",
            )
            .unwrap();
        assert_eq!(
            count_memories(&brain, "2026-12-29 04:00:00").unwrap(),
            (4, 2)
        );
    }

    /// The first count hangs, the second panics: neither is the last.
    #[tokio::test(start_paused = true)]
    async fn a_count_that_never_ends_is_replaced() {
        let kept = KeptTotals::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let ask = || {
            let runs = Arc::clone(&runs);
            kept.get(day(), move || async move {
                match runs.fetch_add(1, Ordering::SeqCst) {
                    0 => std::future::pending().await,
                    1 => panic!("made up"),
                    _ => Totals::default(),
                }
            })
            .is_some()
        };
        let wait = |seconds| tokio::time::sleep(Duration::from_secs(seconds));

        assert!(!ask());
        wait(590).await;
        assert!(!ask());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        wait(20).await;
        assert!(!ask());
        wait(1).await;
        // It has panicked by now, and is not tried again on every call.
        assert!(!ask());
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        wait(50).await;
        assert!(!ask());
        wait(1).await;
        assert!(ask());
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_count_holds_no_call_and_runs_once() {
        let kept = KeptTotals::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let ask = |day: DateTime<Utc>| {
            let runs = Arc::clone(&runs);
            kept.get(day, move || async move {
                let run = runs.fetch_add(1, Ordering::SeqCst) + 1;
                tokio::time::sleep(Duration::from_secs(20)).await;
                Totals {
                    day_start: day,
                    total_sessions: Some(run),
                    ..Totals::default()
                }
            })
            .and_then(|totals| totals.total_sessions)
        };
        let wait = |seconds| tokio::time::sleep(Duration::from_secs(seconds));

        assert_eq!((ask(day()), ask(day())), (None, None));
        wait(10).await;
        assert_eq!(ask(day()), None);
        wait(11).await;
        assert_eq!(ask(day()), Some(1));
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // Due again after a minute: the last count is given until the new one is there.
        wait(40).await;
        assert_eq!((ask(day()), ask(day())), (Some(1), Some(1)));
        wait(21).await;
        assert_eq!(ask(day()), Some(2));

        // A new day is counted at once.
        let next = day() + chrono::Duration::days(1);
        assert_eq!(ask(next), Some(2));
        wait(21).await;
        assert_eq!(ask(next), Some(3));
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }
}
