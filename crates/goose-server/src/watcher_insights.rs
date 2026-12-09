//! Watcher project insights: at most one per day across the active projects,
//! placed onto the project's Overview and surfaced on Home.
//!
//! Honesty law: an insight is composed ONLY from real per-project signals
//! (notes, kanban movement, recorded stack changes). No signals
//! or no LLM provider → silence, never filler. Storage rides
//! `projects.metadata_json.watcher_insights` (newest first, capped) — no
//! schema migration; the Overview card reads it straight off ProjectResponse.

use crate::state::AppState;
use permagent::agent_health::{ErrorClass, Outcome as HealthOutcome};
use permagent::conversation::message::Message;
use permagent::projects::{self, Project};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Sqlite};
use std::sync::Arc;
use std::time::Duration;

const METADATA_KEY: &str = "watcher_insights";
const MAX_KEPT: usize = 14;
const PER_DAY: usize = 1;
const TICK: Duration = Duration::from_secs(4 * 3600);
static RUN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        // Let boot settle before the first pass.
        tokio::time::sleep(Duration::from_secs(180)).await;
        loop {
            if let Err(error) = run_once(&state).await {
                tracing::debug!("watcher insights pass failed: {error}");
                permagent::agent_health::record_global(
                    permagent::agent_health::WATCHER_INSIGHTS_ID,
                    HealthOutcome::failed_from(&error),
                );
            }
            tokio::time::sleep(TICK).await;
        }
    });
}

pub(crate) fn watches_project(project: &Project) -> bool {
    project.user_id == "default"
        && project.status == "active"
        && project.id != projects::PERSONAL_PROJECT_ID
}

async fn run_once(state: &Arc<AppState>) -> Result<(), String> {
    // Prevent overlapping retry/manual invocations within this daemon.
    let _run_guard = RUN_LOCK.lock().await;
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| e.to_string())?;
    let mut projects = projects::list_projects(&pool, Some("active")).await?;
    projects.retain(watches_project);
    let gate_time = chrono::Utc::now();
    let today = gate_time.format("%Y-%m-%d").to_string();
    order_fairly(&mut projects, gate_time);
    // A unique durable day key also arbitrates between two daemon instances
    // sharing the same database. Existing project metadata remains the source
    // of truth for historical insight cards and pre-gate days.
    ensure_publication_table(&pool).await?;
    let already_claimed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM watcher_daily_publications WHERE day = ?1")
            .bind(&today)
            .fetch_one(&pool)
            .await
            .map_err(|e| e.to_string())?;
    // One daily insight across the portfolio, rather than one for every
    // project. Home can then make a truthful daily promise without a burst of
    // six observations on a busy day.
    if already_claimed > 0
        || projects
            .iter()
            .map(|project| insights_on_day(project, gate_time))
            .sum::<usize>()
            >= PER_DAY
    {
        permagent::agent_health::record(
            &pool,
            permagent::agent_health::WATCHER_INSIGHTS_ID,
            HealthOutcome::NothingDue,
        )
        .await;
        return Ok(());
    }
    let (mut placed, mut model_down, mut evidence_failed, mut composed_empty) =
        (0usize, 0usize, 0usize, 0usize);

    for project in projects {
        let evidence = match gather_signals(&pool, &project).await {
            Ok(evidence) => evidence,
            Err(e) => {
                evidence_failed += 1;
                record_check(&pool, &project.id, "failed").await?;
                tracing::debug!(project_id = %project.id, "watcher evidence unavailable: {e}");
                continue;
            }
        };
        let evidence_key = evidence_key(&evidence.signals, &evidence.card_refs);
        if evidence.signals.is_empty() || already_observed(&evidence.metadata, &evidence_key) {
            record_check(&pool, &project.id, "unchanged").await?;
            continue; // no model call, memory entry or briefing for unchanged evidence
        }
        let Some(text) = compose(&project.name, &evidence.signals).await else {
            model_down += 1;
            record_check(&pool, &project.id, "unavailable").await?;
            continue;
        };
        if text.is_empty() {
            // A successful review can find nothing worth interrupting the user
            // for. Remember it so the next tick does not ask the model again.
            composed_empty += 1;
            let previous_key = evidence
                .metadata
                .get("watcher_evidence_key")
                .and_then(serde_json::Value::as_str);
            record_reviewed(&pool, &project.id, &evidence_key, previous_key).await?;
            continue;
        }
        match publish_insight(
            &pool,
            &project.id,
            &text,
            &evidence.card_refs,
            &evidence_key,
        )
        .await
        {
            Ok(PublishResult::Published { name }) => {
                placed += 1;
                tracing::info!(
                    target: "permagentd::watcher",
                    project = %name,
                    "watcher insight placed on the project overview"
                );

                // Report up to Henry as well as onto the project overview. The
                // overview waits to be looked at; a briefing reaches Henry on his
                // next turn, so he can mention it without the user going hunting.
                //
                // `Info`, not `Attention`: the honesty law above means an insight
                // only exists when real signals fired, but it still asks nothing of
                // anyone. Severity is about what is REQUIRED, not how interesting
                // the Watcher found it.
                permagent::briefings::file_briefing(
                    &pool,
                    permagent::briefings::NewBriefing {
                        from_agent: "watcher".to_string(),
                        kind: "insight".to_string(),
                        severity: permagent::briefings::Severity::Info,
                        summary: format!("{}: {}", name, text),
                        detail: None,
                        ref_kind: Some("project".to_string()),
                        ref_id: Some(project.id.clone()),
                    },
                )
                .await;
                // One grounded observation completes the portfolio's daily slot.
                break;
            }
            Ok(PublishResult::AlreadyPublished) => break,
            Ok(PublishResult::ProjectChanged | PublishResult::AlreadyObserved) => {
                // Concurrent publication, an inactive/deleted project, or a
                // refreshed metadata row makes this candidate ineligible.
                continue;
            }
            Err(e) => {
                evidence_failed += 1;
                record_check(&pool, &project.id, "failed").await?;
                tracing::debug!(project = %project.name, "watcher insight write failed: {e}");
            }
        }
    }
    permagent::agent_health::record(
        &pool,
        permagent::agent_health::WATCHER_INSIGHTS_ID,
        insight_outcome(placed, model_down, evidence_failed, composed_empty),
    )
    .await;
    Ok(())
}

/// How one insights pass ended. An insight placed is the artifact. A pass that
/// wanted to write one and had no model, or could not read its evidence, is a
/// failure: before this, both were `debug` lines and the Watcher simply went
/// quiet. A pass over unchanged evidence is idle.
fn insight_outcome(
    placed: usize,
    model_down: usize,
    evidence_failed: usize,
    composed_empty: usize,
) -> HealthOutcome {
    if placed > 0 {
        HealthOutcome::Produced {
            artifact: "project insight",
        }
    } else if model_down > 0 {
        HealthOutcome::Failed {
            class: ErrorClass::ModelUnavailable,
        }
    } else if evidence_failed > 0 {
        HealthOutcome::Failed {
            class: ErrorClass::SourceUnreadable,
        }
    } else if composed_empty > 0 {
        // The model answered and had nothing worth saying: it works.
        HealthOutcome::CleanPass
    } else {
        HealthOutcome::NothingDue
    }
}

fn parse_utc_timestamp(
    raw: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let parsed = chrono::DateTime::parse_from_rfc3339(raw)
        .ok()?
        .with_timezone(&chrono::Utc);
    (parsed <= now).then_some(parsed)
}

fn observation_time(
    value: &serde_json::Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    if value
        .get("text")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return None;
    }
    let raw = value.get("created_at")?.as_str()?;
    parse_utc_timestamp(raw, now)
}

async fn latest_human_analytics_at(
    pool: &Pool<Sqlite>,
    project_id: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
    let now_wire = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let latest: Option<String> = sqlx::query_scalar(
        "SELECT MAX(created_at) FROM analytics_events \
         WHERE project_id = ?1 AND is_bot = 0 AND kind IN ('pageview', 'event') \
           AND created_at <= ?2",
    )
    .bind(project_id)
    .bind(now_wire)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(latest.as_deref().and_then(|s| parse_utc_timestamp(s, now)))
}

fn analytics_watermark(
    metadata: &serde_json::Value,
    observed: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> (Option<chrono::DateTime<chrono::Utc>>, bool) {
    let stored = metadata
        .get("watcher_analytics_latest_at")
        .and_then(serde_json::Value::as_str)
        .and_then(|raw| parse_utc_timestamp(raw, now));
    let should_cache = match (&observed, &stored) {
        (Some(new), Some(old)) => new > old,
        (Some(_), None) => true,
        _ => false,
    };
    (observed.into_iter().chain(stored).max(), should_cache)
}

async fn cache_analytics_watermark(
    pool: &Pool<Sqlite>,
    project_id: &str,
    expected_metadata: &str,
    latest: &str,
) -> Result<bool, String> {
    // Compare-and-set prevents a slower pass from replacing a newer cached
    // timestamp after another pass has refreshed the project metadata. Requiring
    // the exact valid object snapshot also avoids replacing malformed metadata.
    let result = sqlx::query("UPDATE projects SET metadata_json = json_set(metadata_json, '$.watcher_analytics_latest_at', ?1) WHERE id = ?2 AND status = 'active' AND metadata_json = ?3 AND CASE WHEN json_valid(metadata_json) THEN json_type(metadata_json) = 'object' ELSE 0 END")
        .bind(latest)
        .bind(project_id)
        .bind(expected_metadata)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() == 1)
}

fn insight_times(
    metadata: &serde_json::Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<chrono::DateTime<chrono::Utc>> {
    metadata
        .get(METADATA_KEY)
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| observation_time(entry, now))
        .collect()
}

fn insights_on_day(project: &Project, now: chrono::DateTime<chrono::Utc>) -> usize {
    insight_times(&project.metadata_json, now)
        .into_iter()
        .filter(|at| at.date_naive() == now.date_naive())
        .count()
}

fn last_published_at(
    project: &Project,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    insight_times(&project.metadata_json, now).into_iter().max()
}

fn order_fairly(projects: &mut [Project], now: chrono::DateTime<chrono::Utc>) {
    projects.sort_by(|a, b| {
        last_published_at(a, now)
            .cmp(&last_published_at(b, now))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Cumulative counts and latest revisions stay stable as time passes. Rolling
/// windows alone changed when old events expired, manufacturing "new" evidence.
struct GatheredEvidence {
    signals: Vec<String>,
    card_refs: Vec<CardRef>,
    metadata: serde_json::Value,
}

async fn gather_signals(
    pool: &Pool<Sqlite>,
    project: &Project,
) -> Result<GatheredEvidence, String> {
    let project_id = &project.id;
    let metadata_raw: Option<String> = sqlx::query_scalar(
        "SELECT metadata_json FROM projects WHERE id = ?1 AND status = 'active'",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let metadata_raw = metadata_raw.ok_or_else(|| "project is no longer active".to_string())?;
    let metadata: serde_json::Value = serde_json::from_str(&metadata_raw)
        .map_err(|e| format!("project metadata is invalid JSON: {e}"))?;
    if !metadata.is_object() {
        return Err("project metadata must be a JSON object".to_string());
    }
    let mut out = Vec::new();
    for (label, sql) in [
        ("Notes", "SELECT count(*), max(updated_at) FROM project_notes WHERE project_id = ?1"),
        ("Cards", "SELECT count(*), max(updated_at) FROM cards WHERE project_id = ?1 AND archived_at IS NULL"),
        ("Recorded stack services", "SELECT count(*), max(updated_at) FROM project_stack_entries WHERE project_id = ?1"),
    ] {
        let (count, latest): (i64, Option<String>) = sqlx::query_as(sql)
            .bind(project_id).fetch_one(pool).await.map_err(|e| e.to_string())?;
        if count > 0 {
            out.push(format!("{label}: {count}; latest recorded change {}", latest.as_deref().unwrap_or("unknown")));
        }
    }
    // A single indexed high-water timestamp is stable across the rolling
    // retention window: pruning older rows cannot make the signal disappear.
    // Only non-bot pageviews and events are counted; paths, properties,
    // referrers and visitor identifiers never reach the composer.
    let analytics_now = chrono::Utc::now();
    let observed = latest_human_analytics_at(pool, project_id, analytics_now).await?;
    let (latest_analytics, should_cache) = analytics_watermark(&metadata, observed, analytics_now);
    if let Some(latest) = latest_analytics {
        let latest_wire = latest.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if should_cache {
            // Cache only this safe high-water mark. A later cleanup of raw
            // analytics rows then leaves the evidence key stable.
            if !cache_analytics_watermark(pool, project_id, &metadata_raw, &latest_wire).await? {
                return Err("project metadata changed during analytics refresh".to_string());
            }
        }
        out.push(format!(
            "Site analytics recorded human activity through {latest_wire}"
        ));
    }
    let stale_cards: Vec<(String, String)> = sqlx::query_as(STALE_CARDS_SQL)
        .bind(project_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(signal) = format_stale_signal(&stale_cards) {
        out.push(signal);
    }
    let refs = stale_cards
        .into_iter()
        .map(|(id, title)| CardRef { id, title })
        .collect();
    Ok(GatheredEvidence {
        signals: out,
        card_refs: refs,
        metadata,
    })
}

// Julian dates normalize both SQLite timestamps and RFC3339 timestamps. A
// textual comparison misclassifies same-day timestamps because of 'T' vs ' '.
const STALE_CARDS_SQL: &str = "SELECT c.id, c.title FROM cards c
    JOIN board_columns b ON b.id = c.column_id
    WHERE c.project_id = ?1 AND julianday(c.updated_at) < julianday('now', '-14 days')
      AND c.archived_at IS NULL
      AND coalesce(b.state_binding, '') NOT IN ('complete', 'cancelled')
      AND lower(b.name) NOT IN ('done', 'complete', 'completed', 'cancelled', 'canceled')
    ORDER BY julianday(c.updated_at) ASC, c.id ASC LIMIT 3";

fn evidence_key(signals: &[String], cards: &[CardRef]) -> String {
    let bytes = serde_json::to_vec(&(signals, cards)).expect("serializable evidence");
    hex::encode(Sha256::digest(bytes))
}

fn already_observed(metadata: &serde_json::Value, key: &str) -> bool {
    if metadata
        .get("watcher_evidence_key")
        .and_then(serde_json::Value::as_str)
        == Some(key)
    {
        return true;
    }
    metadata
        .get(METADATA_KEY)
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .any(|entry| {
            entry.get("id").and_then(serde_json::Value::as_str) == Some(key)
                || entry
                    .get("evidence_key")
                    .and_then(serde_json::Value::as_str)
                    == Some(key)
        })
}

async fn record_check(pool: &Pool<Sqlite>, project_id: &str, status: &str) -> Result<(), String> {
    let check =
        serde_json::json!({"status": status, "checked_at": chrono::Utc::now().to_rfc3339()});
    sqlx::query("UPDATE projects SET metadata_json = CASE WHEN json_valid(metadata_json) THEN CASE WHEN json_type(metadata_json) = 'object' THEN json_set(metadata_json, '$.watcher_check', json(?1)) ELSE metadata_json END ELSE metadata_json END WHERE id = ?2")
        .bind(check.to_string()).bind(project_id).execute(pool).await.map_err(|e| e.to_string())?;
    Ok(())
}

async fn record_reviewed(
    pool: &Pool<Sqlite>,
    project_id: &str,
    evidence_key: &str,
    expected_previous_key: Option<&str>,
) -> Result<bool, String> {
    let check =
        serde_json::json!({"status": "reviewed", "checked_at": chrono::Utc::now().to_rfc3339()});
    let result = sqlx::query("UPDATE projects SET metadata_json = json_set(metadata_json, '$.watcher_check', json(?1), '$.watcher_evidence_key', ?2) WHERE id = ?3 AND status = 'active' AND CASE WHEN json_valid(metadata_json) THEN json_type(metadata_json) = 'object' ELSE 0 END AND json_extract(metadata_json, '$.watcher_evidence_key') IS ?4")
        .bind(check.to_string())
        .bind(evidence_key)
        .bind(project_id)
        .bind(expected_previous_key)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() == 1)
}

/// Phrase the stalled-card signal so the composer can NAME what stalled.
///
/// Pure, so the one property that matters is testable without a pool: the
/// signal must carry titles, never just a number. A bare count is what produced
/// "One card stalled 14+ days" — true, unactionable, and indistinguishable from
/// the same sentence the day before.
fn format_stale_signal(cards: &[(String, String)]) -> Option<String> {
    if cards.is_empty() {
        return None;
    }
    let titles = cards
        .iter()
        .map(|(_, t)| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "{} card(s) untouched for 14+ days, oldest first: {titles}",
        cards.len()
    ))
}

/// A card an insight is ABOUT. Carried on the insight so the Overview can link
/// straight to it — the difference between "one card stalled" and a row the
/// reader can click.
#[derive(Clone, serde::Serialize)]
struct CardRef {
    id: String,
    title: String,
}

/// One short observation via the configured provider's fast model. None on
/// no-provider or malformed response; an empty string is a successful quiet review.
async fn compose(project_name: &str, signals: &[String]) -> Option<String> {
    let config = permagent::config::Config::global();
    let provider_name = config.get_goose_provider().ok()?;
    let model_name = config.get_goose_model().ok()?;
    if provider_name.trim().is_empty() || model_name.trim().is_empty() {
        return None;
    }
    let provider =
        permagent::providers::create_with_named_model(&provider_name, &model_name, Vec::new())
            .await
            .ok()?;

    let system = "You are the Watcher — a quiet observer who leaves one useful note a day on a \
                  project's overview. Given real activity signals, write ONE specific, grounded \
                  observation or gentle suggestion (max 25 words). Never invent facts beyond the \
                  signals.\n\
                  \n\
                  NAME THE THING. When a signal quotes a card title, use that title in your \
                  sentence. \"One card stalled 14+ days\" is useless — the reader cannot tell \
                  which card, so there is nothing they can do. \"Onboarding copy has sat 3 weeks\" \
                  is the same length and actually actionable. Never write \"one card\", \"a card\" \
                  or \"some cards\" when you were given titles.\n\
                  \n\
                  Reply ONLY as JSON: {\"insight\": \"<text, or empty if nothing worth saying>\"}";
    let user = Message::user().with_text(format!(
        "Project: {project_name}\nRecorded evidence:\n- {}",
        signals.join("\n- ")
    ));
    let (response, _usage) = provider
        .complete_fast("watcher-insights", system, std::slice::from_ref(&user), &[])
        .await
        .ok()?;
    parse_insight(&response.as_concat_text())
}

fn parse_insight(text: &str) -> Option<String> {
    let (start, end) = (text.find('{')?, text.rfind('}')?);
    let v: serde_json::Value = serde_json::from_str(text.get(start..=end)?).ok()?;
    Some(bound_insight_text(v.get("insight")?.as_str()?))
}

/// Bound text at every presentation boundary, including legacy metadata that
/// predates the composer limit. Preserve stored history; callers project this
/// bounded value without rewriting the source record.
pub(crate) fn bound_insight_text(text: &str) -> String {
    text.split_whitespace()
        .take(25)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(280)
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum PublishResult {
    Published { name: String },
    AlreadyPublished,
    AlreadyObserved,
    ProjectChanged,
}

async fn ensure_publication_table(pool: &Pool<Sqlite>) -> Result<(), String> {
    sqlx::query("CREATE TABLE IF NOT EXISTS watcher_daily_publications (day TEXT PRIMARY KEY)")
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

async fn publish_insight(
    pool: &Pool<Sqlite>,
    project_id: &str,
    text: &str,
    cards: &[CardRef],
    evidence_key: &str,
) -> Result<PublishResult, String> {
    let published = chrono::Utc::now();
    publish_insight_at(pool, project_id, text, cards, evidence_key, published).await
}

async fn publish_insight_at(
    pool: &Pool<Sqlite>,
    project_id: &str,
    text: &str,
    cards: &[CardRef],
    evidence_key: &str,
    published: chrono::DateTime<chrono::Utc>,
) -> Result<PublishResult, String> {
    // The day key and stored timestamp always come from this one instant.
    let day = published.format("%Y-%m-%d").to_string();
    let published_at = published.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let claim = sqlx::query("INSERT OR IGNORE INTO watcher_daily_publications(day) VALUES (?1)")
        .bind(&day)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    if claim.rows_affected() != 1 {
        tx.rollback().await.map_err(|e| e.to_string())?;
        return Ok(PublishResult::AlreadyPublished);
    }

    // Model generation can take time. Re-read the current row after claiming
    // the day, inside the same write transaction, before merging metadata.
    let current: Option<(String, String)> = sqlx::query_as(
        "SELECT name, metadata_json FROM projects WHERE id = ?1 AND status = 'active'",
    )
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let Some((name, metadata_raw)) = current else {
        tx.rollback().await.map_err(|e| e.to_string())?;
        return Ok(PublishResult::ProjectChanged);
    };
    let mut metadata = match serde_json::from_str::<serde_json::Value>(&metadata_raw) {
        Ok(value) if value.is_object() => value,
        Ok(_) => {
            tx.rollback().await.map_err(|e| e.to_string())?;
            return Err("project metadata must be a JSON object".to_string());
        }
        Err(e) => {
            tx.rollback().await.map_err(|e| e.to_string())?;
            return Err(format!("project metadata is invalid JSON: {e}"));
        }
    };
    if insight_times(&metadata, published)
        .into_iter()
        .any(|at| at.date_naive() == published.date_naive())
    {
        tx.rollback().await.map_err(|e| e.to_string())?;
        return Ok(PublishResult::AlreadyPublished);
    }
    if already_observed(&metadata, evidence_key) {
        tx.rollback().await.map_err(|e| e.to_string())?;
        return Ok(PublishResult::AlreadyObserved);
    }

    let obj = metadata.as_object_mut().expect("object ensured");
    let mut list = obj
        .get(METADATA_KEY)
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    list.insert(
        0,
        serde_json::json!({
            "id": evidence_key,
            "evidence": cards,
            "text": text,
            "created_at": published_at,
            // Historical entries without `cards` remain readable by Overview.
            "cards": cards,
        }),
    );
    list.truncate(MAX_KEPT);
    obj.insert(METADATA_KEY.to_string(), serde_json::Value::Array(list));
    obj.insert("watcher_evidence_key".to_string(), evidence_key.into());
    obj.insert(
        "watcher_check".to_string(),
        serde_json::json!({"status": "changed", "checked_at": published_at}),
    );
    let update =
        sqlx::query("UPDATE projects SET metadata_json = ?1 WHERE id = ?2 AND status = 'active'")
            .bind(metadata.to_string())
            .bind(project_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    if update.rows_affected() != 1 {
        tx.rollback().await.map_err(|e| e.to_string())?;
        return Ok(PublishResult::ProjectChanged);
    }
    tx.commit().await.map_err(|e| e.to_string())?;

    permagent::brain_feed::feed_for_project(
        pool,
        permagent::brain_feed::FeedSource::WatcherInsight,
        permagent::brain_feed::feed_key("watcher_insight", project_id, evidence_key),
        project_id,
        format!("Watcher insight for '{name}': {text}"),
    )
    .await;

    Ok(PublishResult::Published { name })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_fixture(id: &str, metadata_json: serde_json::Value) -> Project {
        Project {
            id: id.to_string(),
            user_id: "u".to_string(),
            slug: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            status: "active".to_string(),
            root_path: None,
            site_url: None,
            repo_url: None,
            notes: String::new(),
            metadata_json,
            graph_entity_id: None,
            tags: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            last_opened_at: String::new(),
        }
    }

    fn utc(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    #[test]
    fn insight_timestamps_normalize_offsets_and_ignore_invalid_or_future_dates() {
        let now = utc("2026-11-27T12:00:00Z");
        let project = project_fixture(
            "p",
            serde_json::json!({"watcher_insights": [
                {"text":"valid", "created_at": "2026-11-27T02:00:00+02:00"},
                {"text":"valid", "created_at": "2026-11-26T23:30:00-02:00"},
                {"text":"future", "created_at": "2026-11-27T12:01:00Z"},
                {"text":"invalid", "created_at": "not a timestamp"},
                {}
            ]}),
        );
        assert_eq!(insights_on_day(&project, now), 2);
        assert_eq!(
            last_published_at(&project, now),
            Some(utc("2026-11-27T01:30:00Z"))
        );
    }

    #[test]
    fn fairness_orders_oldest_first_then_id_and_ignores_invalid_future_dates() {
        let now = utc("2026-11-27T12:00:00Z");
        let mut projects = vec![
            project_fixture(
                "b",
                serde_json::json!({"watcher_insights": [{"text":"x", "created_at": "2026-11-20T00:00:00Z"}]}),
            ),
            project_fixture(
                "z",
                serde_json::json!({"watcher_insights": [{"text":"x", "created_at": "not valid"}]}),
            ),
            project_fixture(
                "a",
                serde_json::json!({"watcher_insights": [{"text":"x", "created_at": "2026-11-21T00:00:00Z"}]}),
            ),
            project_fixture(
                "y",
                serde_json::json!({"watcher_insights": [{"text":"x", "created_at": "2027-01-01T00:00:00Z"}]}),
            ),
        ];
        order_fairly(&mut projects, now);
        assert_eq!(
            projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["y", "z", "b", "a"]
        );
    }

    #[test]
    fn analytics_high_water_mark_survives_raw_event_pruning_without_rotating_evidence() {
        let now = utc("2026-11-27T12:00:00Z");
        let cached = serde_json::json!({"watcher_analytics_latest_at":"2026-11-20T08:00:00Z"});
        let (pruned, should_cache) = analytics_watermark(&cached, None, now);
        assert_eq!(pruned, Some(utc("2026-11-20T08:00:00Z")));
        assert!(!should_cache);
        let (newer, should_cache) =
            analytics_watermark(&cached, Some(utc("2026-11-26T09:00:00Z")), now);
        assert_eq!(newer, Some(utc("2026-11-26T09:00:00Z")));
        assert!(should_cache);
    }

    #[tokio::test]
    async fn analytics_high_water_mark_counts_only_human_events_not_future_rows() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE analytics_events(id INTEGER PRIMARY KEY, project_id TEXT, kind TEXT, is_bot INTEGER, created_at TEXT)").execute(&pool).await.unwrap();
        for (project, kind, bot, at) in [
            ("p", "pageview", 0, "2026-11-27T10:00:00Z"),
            ("p", "event", 1, "2026-11-27T11:00:00Z"),
            ("p", "pageview", 0, "2026-11-27T13:00:00Z"),
            ("other", "pageview", 0, "2026-11-27T11:30:00Z"),
        ] {
            sqlx::query("INSERT INTO analytics_events(project_id,kind,is_bot,created_at) VALUES (?1,?2,?3,?4)")
                .bind(project).bind(kind).bind(bot).bind(at).execute(&pool).await.unwrap();
        }
        assert_eq!(
            latest_human_analytics_at(&pool, "p", utc("2026-11-27T12:00:00Z"))
                .await
                .unwrap(),
            Some(utc("2026-11-27T10:00:00Z"))
        );
    }

    #[tokio::test]
    async fn delayed_analytics_refresh_cannot_regress_or_replace_invalid_metadata() {
        let pool = publication_pool(
            "active",
            r#"{"watcher_analytics_latest_at":"2026-11-27T11:00:00Z"}"#,
        )
        .await;
        let stale_snapshot = r#"{"watcher_analytics_latest_at":"2026-11-27T10:00:00Z"}"#;
        assert!(
            !cache_analytics_watermark(&pool, "p", stale_snapshot, "2026-11-27T10:00:00.000Z")
                .await
                .unwrap()
        );
        let current: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            current,
            r#"{"watcher_analytics_latest_at":"2026-11-27T11:00:00Z"}"#
        );
        sqlx::query("UPDATE projects SET metadata_json='not json' WHERE id='p'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            !cache_analytics_watermark(&pool, "p", "not json", "2026-11-27T12:00:00.000Z")
                .await
                .unwrap()
        );
        let current: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(current, "not json");
    }

    async fn publication_pool(status: &str, metadata: &str) -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE projects(id TEXT PRIMARY KEY, name TEXT, status TEXT, metadata_json TEXT)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO projects VALUES ('p', 'Project', ?1, ?2)")
            .bind(status)
            .bind(metadata)
            .execute(&pool)
            .await
            .unwrap();
        ensure_publication_table(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn concurrent_publications_claim_one_day_and_write_one_row() {
        let dir = tempfile::tempdir().unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("watcher-concurrency.sqlite"))
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE projects(id TEXT PRIMARY KEY, name TEXT, status TEXT, metadata_json TEXT)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO projects VALUES ('p', 'Project', 'active', '{}')")
            .execute(&pool)
            .await
            .unwrap();
        ensure_publication_table(&pool).await.unwrap();
        let now = utc("2026-11-27T12:00:00Z");
        let (a, b) = tokio::join!(
            publish_insight_at(&pool, "p", "A grounded note.", &[], "key-a", now),
            publish_insight_at(&pool, "p", "Another grounded note.", &[], "key-b", now),
        );
        let results = [a.unwrap(), b.unwrap()];
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, PublishResult::Published { .. }))
                .count(),
            1
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM watcher_daily_publications WHERE day='2026-11-27'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1);
        let raw: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let metadata: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(metadata[METADATA_KEY].as_array().unwrap().len(), 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn project_change_rolls_back_claim_and_a_later_retry_can_publish() {
        let pool = publication_pool("paused", "malformed json").await;
        let now = utc("2026-11-27T12:00:00Z");
        let skipped = publish_insight_at(&pool, "p", "Grounded.", &[], "key", now)
            .await
            .unwrap();
        assert_eq!(skipped, PublishResult::ProjectChanged);
        let claimed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM watcher_daily_publications WHERE day='2026-11-27'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(claimed, 0, "a skipped publish must roll the claim back");
        sqlx::query("UPDATE projects SET status='active' WHERE id='p'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(publish_insight_at(&pool, "p", "Grounded.", &[], "key", now)
            .await
            .is_err());
        let claimed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM watcher_daily_publications WHERE day='2026-11-27'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(claimed, 0, "malformed metadata must not claim the day");
        let untouched: String =
            sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            untouched, "malformed json",
            "invalid project data must be preserved"
        );
        sqlx::query("UPDATE projects SET metadata_json='[]' WHERE id='p'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(publish_insight_at(&pool, "p", "Grounded.", &[], "key", now)
            .await
            .is_err());
        let untouched: String =
            sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            untouched, "[]",
            "scalar-shaped project data must be preserved"
        );
        sqlx::query("UPDATE projects SET metadata_json='{}' WHERE id='p'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            publish_insight_at(&pool, "p", "Grounded.", &[], "key", now)
                .await
                .unwrap(),
            PublishResult::Published {
                name: "Project".to_string()
            }
        );
        let raw: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let metadata: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            metadata[METADATA_KEY][0]["created_at"],
            "2026-11-27T12:00:00.000Z"
        );
        assert_eq!(
            metadata["watcher_check"]["checked_at"],
            metadata[METADATA_KEY][0]["created_at"]
        );
    }

    #[tokio::test]
    async fn same_evidence_is_skipped_without_claiming_the_day() {
        let pool = publication_pool("active", r#"{"watcher_evidence_key":"key"}"#).await;
        let now = utc("2026-11-27T12:00:00Z");
        assert_eq!(
            publish_insight_at(&pool, "p", "Grounded.", &[], "key", now)
                .await
                .unwrap(),
            PublishResult::AlreadyObserved
        );
        let claimed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM watcher_daily_publications")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(claimed, 0);
    }

    #[tokio::test]
    async fn delayed_quiet_review_cannot_replace_a_newer_published_evidence_key() {
        let pool = publication_pool("active", r#"{"watcher_evidence_key":"key-old"}"#).await;
        let now = utc("2026-11-27T12:00:00Z");
        assert_eq!(
            publish_insight_at(&pool, "p", "Newer Y.", &[], "key-y", now)
                .await
                .unwrap(),
            PublishResult::Published {
                name: "Project".to_string()
            }
        );

        // X was reviewed against key-old before Y finished composing. Its
        // delayed quiet write must lose the compare-and-set.
        assert!(!record_reviewed(&pool, "p", "key-x", Some("key-old"))
            .await
            .unwrap());
        let raw: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let metadata: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(metadata["watcher_evidence_key"], "key-y");
        assert_eq!(metadata[METADATA_KEY][0]["id"], "key-y");

        // A later pass still sees Y's retained publication identity, even if
        // a different reviewed key has since become the latest check key.
        sqlx::query("UPDATE projects SET metadata_json=json_set(metadata_json, '$.watcher_evidence_key', 'key-reviewed-later') WHERE id='p'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            publish_insight_at(
                &pool,
                "p",
                "Duplicate Y.",
                &[],
                "key-y",
                utc("2026-11-28T12:00:00Z")
            )
            .await
            .unwrap(),
            PublishResult::AlreadyObserved
        );
        let claimed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM watcher_daily_publications WHERE day='2026-11-28'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(claimed, 0);
    }

    #[test]
    fn an_insight_pass_is_produced_failed_or_idle() {
        assert!(matches!(
            insight_outcome(1, 3, 0, 0),
            HealthOutcome::Produced { .. }
        ));
        assert_eq!(
            insight_outcome(0, 2, 0, 0),
            HealthOutcome::Failed {
                class: ErrorClass::ModelUnavailable
            }
        );
        assert_eq!(
            insight_outcome(0, 0, 1, 0),
            HealthOutcome::Failed {
                class: ErrorClass::SourceUnreadable
            }
        );
        assert_eq!(insight_outcome(0, 0, 0, 0), HealthOutcome::NothingDue);
        assert_eq!(insight_outcome(0, 0, 0, 2), HealthOutcome::CleanPass);
    }

    fn card(id: &str, title: &str) -> (String, String) {
        (id.to_string(), title.to_string())
    }

    /// The regression this file exists to prevent: the signal used to be a bare
    /// `count(*)`, so the composer had nothing to name and could only ever
    /// write "One card stalled 14+ days".
    #[test]
    fn stale_signal_names_the_cards_it_counts() {
        let signal =
            format_stale_signal(&[card("c1", "Onboarding copy"), card("c2", "Pricing page")])
                .expect("two stale cards produce a signal");

        assert!(
            signal.contains("Onboarding copy"),
            "signal must name the card: {signal}"
        );
        assert!(
            signal.contains("Pricing page"),
            "signal must name every card: {signal}"
        );
        assert!(
            signal.contains('2'),
            "the count is still useful alongside the names"
        );
    }

    /// A single stalled card is the case that produced the useless message, so
    /// it gets its own assertion rather than riding on the plural one.
    #[test]
    fn a_single_stale_card_is_still_named() {
        let signal = format_stale_signal(&[card("c1", "Ship the changelog")]).unwrap();
        assert!(signal.contains("Ship the changelog"));
    }

    /// Nothing stalled means no signal at all — the Watcher's honesty law is
    /// silence over filler, so an empty list must not produce "0 card(s)".
    #[test]
    fn no_stale_cards_produces_no_signal() {
        assert!(format_stale_signal(&[]).is_none());
    }

    #[test]
    fn quiet_review_is_distinct_from_an_unavailable_or_malformed_response() {
        assert_eq!(parse_insight(r#"{"insight":""}"#), Some(String::new()));
        assert_eq!(
            parse_insight(r#"{"insight":" Check the launch task. "}"#),
            Some("Check the launch task.".into())
        );
        assert_eq!(parse_insight("provider unavailable"), None);
        assert_eq!(parse_insight(r#"{"other":"text"}"#), None);
    }

    #[test]
    fn composer_output_is_capped_to_twenty_five_words_and_280_characters() {
        let many_words = (0..40)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            parse_insight(&format!(r#"{{"insight":"{many_words}"}}"#))
                .unwrap()
                .split_whitespace()
                .count(),
            25
        );
        let long_token = "x".repeat(500);
        assert_eq!(
            parse_insight(&format!(r#"{{"insight":"{long_token}"}}"#))
                .unwrap()
                .len(),
            280
        );
    }

    #[test]
    fn unchanged_evidence_is_silent_but_a_revision_is_new() {
        let signals = vec!["Notes: 2; latest recorded change 2026-10-15".to_string()];
        let key = evidence_key(&signals, &[]);
        let metadata = serde_json::json!({"watcher_evidence_key": key});
        assert!(already_observed(&metadata, &evidence_key(&signals, &[])));
        assert!(!already_observed(
            &metadata,
            &evidence_key(
                &["Notes: 2; latest recorded change 2026-10-16".to_string()],
                &[]
            )
        ));
        assert!(!already_observed(&serde_json::json!({}), &key));
        let revisited = serde_json::json!({
            "watcher_evidence_key": "another-quiet-review",
            "watcher_insights": [{"id": key}]
        });
        assert!(already_observed(&revisited, &key));
    }

    #[tokio::test]
    async fn stale_query_excludes_terminal_archived_recent_and_other_projects() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE board_columns(id TEXT, name TEXT, state_binding TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE cards(id TEXT, title TEXT, project_id TEXT, column_id TEXT, updated_at TEXT, archived_at TEXT)").execute(&pool).await.unwrap();
        for (id, name, state) in [
            ("active", "Ready", "ready"),
            ("complete", "Complete", "complete"),
            ("cancelled", "Cancelled", "cancelled"),
            ("legacy", "Done", ""),
        ] {
            sqlx::query("INSERT INTO board_columns VALUES (?1, ?2, ?3)")
                .bind(id)
                .bind(name)
                .bind(state)
                .execute(&pool)
                .await
                .unwrap();
        }
        for (id, column, project, date, archived) in [
            ("stale", "active", "p", "2000-01-01T12:00:00Z", None),
            ("done", "complete", "p", "2000-01-01", None),
            ("cancelled", "cancelled", "p", "2000-01-01", None),
            ("legacy", "legacy", "p", "2000-01-01", None),
            ("archived", "active", "p", "2000-01-01", Some("2000-02-01")),
            ("recent", "active", "p", "2999-01-01", None),
            ("other", "active", "elsewhere", "2000-01-01", None),
        ] {
            sqlx::query("INSERT INTO cards VALUES (?1, ?1, ?2, ?3, ?4, ?5)")
                .bind(id)
                .bind(project)
                .bind(column)
                .bind(date)
                .bind(archived)
                .execute(&pool)
                .await
                .unwrap();
        }
        let rows: Vec<(String, String)> = sqlx::query_as(STALE_CARDS_SQL)
            .bind("p")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(rows, vec![card("stale", "stale")]);
    }

    #[tokio::test]
    async fn failed_checks_preserve_manual_metadata_and_do_not_claim_clear() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE projects(id TEXT, status TEXT, metadata_json TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(r#"INSERT INTO projects VALUES ('p', 'active', '{"manual":"keep"}')"#)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            gather_signals(&pool, &project_fixture("p", serde_json::json!({})))
                .await
                .is_err()
        );
        record_check(&pool, "p", "failed").await.unwrap();
        let raw: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(data["manual"], "keep");
        assert_eq!(data["watcher_check"]["status"], "failed");
        assert!(data.get("watcher_insights").is_none());
        assert!(record_reviewed(&pool, "p", "quiet-evidence", None)
            .await
            .unwrap());
        let raw: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE id='p'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(data["manual"], "keep");
        assert_eq!(data["watcher_check"]["status"], "reviewed");
        assert!(already_observed(&data, "quiet-evidence"));
        assert!(data.get("watcher_insights").is_none());
    }
}
