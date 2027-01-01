//! A bounded project-level field sample for the saved phone and Home report.
//! The built-in browser's one measured load is a separate observation.
use futures::TryStreamExt;
use permagent::growth::diagnosis::{p75, MIN_VITALS_LOADS};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::time::Duration;

const MAX_EVENTS: usize = 50_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct FieldVitals {
    truncated: bool,
    lcp_ms: Metric,
    inp_ms: Metric,
    cls: Metric,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Metric {
    samples: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    p75: Option<f64>,
}

impl Metric {
    fn summarize(readings: &[f64]) -> Self {
        let samples = readings.len();
        let p75 = if samples >= MIN_VITALS_LOADS as usize {
            p75(readings).map(|(value, _, _)| value)
        } else {
            None
        };
        Self { samples, p75 }
    }
}

// First bound the indexed project, bot and time range. The extra day on
// either side accommodates RFC3339 offsets; the second check admits only
// timestamps inside the last 30 days. The collector writes three small
// numeric properties. Do not copy an arbitrary event payload into a receipt.
const READ: &str = r#"
    WITH recent AS (
        SELECT CASE WHEN length(CAST(properties AS BLOB)) <= 512 AND json_valid(properties)
                    THEN properties END AS p
          FROM analytics_events
         WHERE project_id = ?1 AND is_bot = 0 AND kind = 'event' AND name = 'web_vitals'
           AND created_at >= date('now','-31 days') AND created_at < date('now','+2 days')
           AND julianday(created_at) BETWEEN julianday('now','-30 days') AND julianday('now')
         ORDER BY created_at DESC, id DESC
         LIMIT ?2
    )
    SELECT CASE WHEN json_type(p,'$.lcp') IN ('integer','real') THEN CAST(json_extract(p,'$.lcp') AS REAL) END,
           CASE WHEN json_type(p,'$.inp') IN ('integer','real') THEN CAST(json_extract(p,'$.inp') AS REAL) END,
           CASE WHEN json_type(p,'$.cls') IN ('integer','real') THEN CAST(json_extract(p,'$.cls') AS REAL) END
      FROM recent"#;

/// A failed read must not discard other traffic measurements or look like
/// a project with zero samples. This never starts a drain or contacts a site.
pub(super) async fn read(pool: &SqlitePool, project_id: &str) -> Option<FieldVitals> {
    tokio::time::timeout(
        Duration::from_secs(2),
        read_capped(pool, project_id, MAX_EVENTS),
    )
    .await
    .ok()?
}

async fn read_capped(pool: &SqlitePool, project_id: &str, cap: usize) -> Option<FieldVitals> {
    let mut rows = sqlx::query_as::<_, (Option<f64>, Option<f64>, Option<f64>)>(READ)
        .bind(project_id)
        .bind(i64::try_from(cap).ok()?.checked_add(1)?)
        .fetch(pool);
    let mut lcp = Vec::new();
    let mut inp = Vec::new();
    let mut cls = Vec::new();
    let mut truncated = false;
    for index in 0..=cap {
        let Some((paint, interaction, shift)) = rows.try_next().await.ok()? else {
            break;
        };
        if index == cap {
            truncated = true;
            break;
        }
        // Match the v3 collector limits, including valid zero. A metric
        // missing on one page does not alter any other metric's denominator.
        lcp.extend(paint.filter(|v| (0.0..=60_000.0).contains(v)));
        inp.extend(interaction.filter(|v| (0.0..=60_000.0).contains(v)));
        cls.extend(shift.filter(|v| (0.0..=10.0).contains(v)));
    }
    drop(rows);
    tokio::task::spawn_blocking(move || FieldVitals {
        truncated,
        lcp_ms: Metric::summarize(&lcp),
        inp_ms: Metric::summarize(&inp),
        cls: Metric::summarize(&cls),
    })
    .await
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE analytics_events (
            id INTEGER PRIMARY KEY, project_id TEXT DEFAULT 'p', is_bot INTEGER DEFAULT 0,
            kind TEXT DEFAULT 'event', name TEXT DEFAULT 'web_vitals', properties TEXT,
            created_at TEXT DEFAULT (datetime('now','-1 hour')))",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn field_sample_excludes_bots_wrong_projects_and_invalid_measurements() {
        let pool = fixture().await;
        sqlx::query(r#"INSERT INTO analytics_events
            (project_id, is_bot, kind, name, created_at, properties) VALUES
            ('p',0,'event','web_vitals',datetime('now','-1 day'),'{"lcp":0,"inp":12.5,"cls":0.013,"text":"private"}'),
            ('p',0,'event','web_vitals',datetime('now','-1 day'),'{"lcp":false,"inp":"9","cls":-1}'),
            ('p',0,'event','web_vitals',datetime('now','-1 day'),'{"lcp":60001,"inp":-1,"cls":10.001}'),
            ('p',0,'event','web_vitals',datetime('now','-1 day'),'not JSON'),
            ('p',0,'event','web_vitals',datetime('now','-31 days'),'{"lcp":6}'),
            ('p',0,'event','web_vitals',datetime('now','+1 hour'),'{"lcp":6}'),
            ('p',0,'event','web_vitals','bad date','{"lcp":6}'),
            ('p',1,'event','web_vitals',datetime('now','-1 day'),'{"lcp":6}'),
            ('q',0,'event','web_vitals',datetime('now','-1 day'),'{"lcp":6}'),
            ('p',0,'pageview','web_vitals',datetime('now','-1 day'),'{"lcp":6}'),
            ('p',0,'event','purchase',datetime('now','-1 day'),'{"lcp":6}')"#)
            .execute(&pool).await.unwrap();
        let report = read(&pool, "p").await.unwrap();
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "lcp_ms":{"samples":1}, "inp_ms":{"samples":1}, "cls":{"samples":1},
                "truncated":false
            })
        );
        assert!(serde_json::from_value::<FieldVitals>(value).is_ok());
        assert_eq!(read(&pool, "empty").await.unwrap().lcp_ms.samples, 0);
        sqlx::query("DROP TABLE analytics_events")
            .execute(&pool)
            .await
            .unwrap();
        assert!(read(&pool, "p").await.is_none());
    }

    #[tokio::test]
    async fn field_sample_uses_independent_denominators_and_marks_a_truncated_read() {
        let pool = fixture().await;
        sqlx::query(
            r#"WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<30)
            INSERT INTO analytics_events (properties)
            SELECT json_object('lcp',i,'inp',CASE WHEN i>1 THEN 20 END,'cls',0) FROM n"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        let report = read_capped(&pool, "p", 30).await.unwrap();
        assert!(!report.truncated);
        assert_eq!(report.lcp_ms.samples, 30);
        assert_eq!(report.lcp_ms.p75, Some(23.0));
        assert_eq!(report.inp_ms.samples, 29);
        assert_eq!(report.inp_ms.p75, None);
        assert_eq!(report.cls.p75, Some(0.0));
        sqlx::query(
            r#"INSERT INTO analytics_events (properties,created_at)
            VALUES ('{"lcp":60000,"inp":1}',strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 minute'))"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        let report = read_capped(&pool, "p", 30).await.unwrap();
        assert!(report.truncated);
        assert_eq!(report.lcp_ms.samples, 30);
        assert_eq!(report.lcp_ms.p75, Some(24.0));
        assert_eq!(report.inp_ms.p75, Some(20.0));
    }
}
