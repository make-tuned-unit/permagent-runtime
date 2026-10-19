//! Server-side session stitching for first-party analytics.
//!
//! The browser snippet keeps its session id in `sessionStorage`, which is
//! per-tab: every new tab (and every cmd-click out of a search result) mints a
//! new id, so sessions are over-counted and bounce rate and pages-per-session
//! are understated. Moving the id to `localStorage` would add a persistent
//! identifier with consent implications, so we stitch on OUR side instead,
//! the way Plausible and Fathom do.
//!
//! The rule: when a row is about to be stored, find the most recent earlier row
//! for the same `project_id` and `visitor_hash` within the last
//! [`SESSION_IDLE_MINUTES`] minutes that has a `session_id`. If there is one,
//! the new row joins that session regardless of the tab id the beacon carried.
//! If there is none, the incoming id is kept; if the relay never sent one, a
//! server-side `srv-` id is minted so those relays get sessions too. Rows with
//! no `visitor_hash` skip stitching entirely. Bot rows are stitched like any
//! other.
//!
//! Known limits: two different browsers with an identical user agent and
//! language share a hash and so merge into one session while they overlap
//! within 30 minutes; `visitor_hash` rotates at midnight UTC, so a session
//! spanning midnight splits in two. Rows already stored are never rewritten;
//! only rows ingested after this lands are stitched.

use sqlx::{Pool, Sqlite};

/// Inactivity window after which a visitor's next row starts a new session.
pub const SESSION_IDLE_MINUTES: i64 = 30;

/// Returns the session id to store for a row about to be inserted.
///
/// `event_time` is the ISO-8601 UTC string the row will store in `created_at`.
/// Comparison goes through `julianday()` so it is correct for the daemon's
/// `...T..:..:...fffZ` format and for a relay's RFC-3339 `+00:00` strings alike
/// (a plain string compare would be skewed by the `T` vs space separator).
pub async fn stitch_session_id(
    pool: &Pool<Sqlite>,
    project_id: &str,
    visitor_hash: Option<&str>,
    event_time: &str,
    incoming: Option<&str>,
) -> Option<String> {
    let Some(visitor_hash) = visitor_hash else {
        return incoming.map(str::to_string);
    };
    let window = format!("-{SESSION_IDLE_MINUTES} minutes");
    let neighbour: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT session_id FROM analytics_events
         WHERE project_id = ?1 AND visitor_hash = ?2 AND session_id IS NOT NULL
           AND julianday(created_at) >= julianday(?3, ?4)
           AND julianday(created_at) <= julianday(?3)
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(project_id)
    .bind(visitor_hash)
    .bind(event_time)
    .bind(&window)
    .fetch_optional(pool)
    .await;
    match neighbour {
        Ok(Some(existing)) => Some(existing),
        // A failed lookup must never drop the event: fall back to the
        // incoming id (or a minted one) as if there were no neighbour.
        Ok(None) | Err(_) => match incoming {
            Some(id) => Some(id.to_string()),
            None => Some(format!("srv-{}", hex::encode(rand::random::<[u8; 8]>()))),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn mem_pool() -> Pool<Sqlite> {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        permagent::session::spectral_schema::apply_analytics_events_schema(&pool)
            .await
            .unwrap();
        pool
    }

    async fn seed(pool: &Pool<Sqlite>, hash: &str, session: Option<&str>, at: &str) {
        sqlx::query(
            "INSERT INTO analytics_events (project_id, visitor_hash, session_id, created_at)
             VALUES ('p1', ?1, ?2, ?3)",
        )
        .bind(hash)
        .bind(session)
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
    }

    const T0: &str = "2026-10-19T10:00:00.000Z";

    #[tokio::test]
    async fn second_tab_five_minutes_later_joins_the_first_session() {
        let pool = mem_pool().await;
        seed(&pool, "h1", Some("tab-a"), T0).await;
        let got = stitch_session_id(
            &pool,
            "p1",
            Some("h1"),
            "2026-10-19T10:05:00.000Z",
            Some("tab-b"),
        )
        .await;
        assert_eq!(got.as_deref(), Some("tab-a"));
    }

    #[tokio::test]
    async fn thirty_one_minutes_later_keeps_its_own_id() {
        let pool = mem_pool().await;
        seed(&pool, "h1", Some("tab-a"), T0).await;
        let got = stitch_session_id(
            &pool,
            "p1",
            Some("h1"),
            "2026-10-19T10:31:00.000Z",
            Some("tab-b"),
        )
        .await;
        assert_eq!(got.as_deref(), Some("tab-b"));
    }

    #[tokio::test]
    async fn a_different_visitor_hash_keeps_its_own_id() {
        let pool = mem_pool().await;
        seed(&pool, "h1", Some("tab-a"), T0).await;
        let got = stitch_session_id(
            &pool,
            "p1",
            Some("h2"),
            "2026-10-19T10:05:00.000Z",
            Some("tab-b"),
        )
        .await;
        assert_eq!(got.as_deref(), Some("tab-b"));
    }

    #[tokio::test]
    async fn no_incoming_id_and_no_neighbour_mints_a_server_id() {
        let pool = mem_pool().await;
        let got = stitch_session_id(&pool, "p1", Some("h1"), T0, None)
            .await
            .unwrap();
        assert!(got.starts_with("srv-"), "got {got}");
        assert_eq!(got.len(), 4 + 16);
    }

    #[tokio::test]
    async fn no_incoming_id_but_a_neighbour_joins_it() {
        let pool = mem_pool().await;
        seed(&pool, "h1", Some("tab-a"), T0).await;
        let got =
            stitch_session_id(&pool, "p1", Some("h1"), "2026-10-19T10:29:00.000Z", None).await;
        assert_eq!(got.as_deref(), Some("tab-a"));
    }

    #[tokio::test]
    async fn null_visitor_hash_returns_the_incoming_id_unchanged() {
        let pool = mem_pool().await;
        seed(&pool, "h1", Some("tab-a"), T0).await;
        let got =
            stitch_session_id(&pool, "p1", None, "2026-10-19T10:05:00.000Z", Some("tab-b")).await;
        assert_eq!(got.as_deref(), Some("tab-b"));
        let none = stitch_session_id(&pool, "p1", None, T0, None).await;
        assert_eq!(none, None);
    }

    #[tokio::test]
    async fn rfc3339_offset_times_compare_correctly_against_stored_z_times() {
        let pool = mem_pool().await;
        seed(&pool, "h1", Some("tab-a"), T0).await;
        let got = stitch_session_id(
            &pool,
            "p1",
            Some("h1"),
            "2026-10-19T10:10:00+00:00",
            Some("tab-b"),
        )
        .await;
        assert_eq!(got.as_deref(), Some("tab-a"));
    }
}
