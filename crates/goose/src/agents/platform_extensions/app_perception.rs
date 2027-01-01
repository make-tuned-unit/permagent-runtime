//! App Perception — Henry's read-only sense of the Permagent app.
//!
//! This is deliberately separate from `app_conductor`: perception reads the
//! local data that app surfaces render; it never emits UI events or writes.
//! Results are aggregate answers, never record corpora, because tool output
//! persists in the model conversation.

use crate::agents::extension::PlatformExtensionContext;
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::tool_execution::ToolCallContext;
use crate::app_views::{self, AnalyticsWindow};
use crate::{
    activity_journal, briefings, cards, decisions, people, person_meetings, project_documents,
    projects, scheduler, skills,
};
use anyhow::Result as AnyResult;
use async_trait::async_trait;
use rmcp::model::{
    CallToolResult, Content, Implementation, InitializeResult, JsonObject, ListToolsResult,
    ServerCapabilities, Tool,
};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Pool, Sqlite};
use std::collections::BTreeMap;
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub static EXTENSION_NAME: &str = "app_perception";

/// Every surface `observe_app` can read.
///
/// A list rather than a bare `match` because coverage now has to be checkable.
/// The ruling is that everything in the app is queryable by the agent, and the
/// only way that stays true is if a new surface CANNOT ship without either
/// gaining an aspect here or being explicitly exempted — see
/// `every_shipped_tab_is_observable_or_exempt` in the daemon crate, which reads
/// this list against the shipped app catalog.
///
/// The alternative is what produced the bug this list was added for: the agent
/// could describe the Grow tab from an editorial descriptor while being
/// structurally unable to read a single row in it, and nothing anywhere failed.
pub const OBSERVABLE_SURFACES: &[&str] = &[
    "analytics",
    "projects",
    "people",
    "meetings",
    "goals",
    "cards",
    "spend",
    "sessions",
    "briefings",
    "grow",
    "finance",
    "brain",
    "build",
    "world",
    "settings",
    "overview",
    "inbox",
    "decision_inbox",
    "skills",
    "automate",
    "trace",
];

/// One shipped catalog tab, the surface that observes it, and the store that
/// surface queries.
pub struct TabSurface {
    pub tab: &'static str,
    pub surface: &'static str,
    pub reads: &'static str,
}

/// Which `observe_app` surface reads each shipped tab, and from where.
///
/// Names are not evidence — "Inbox" matched the `inbox` surface by name for a
/// whole release while that aspect queried the Decision Inbox. The daemon's
/// coverage test pairs `reads` here against the tab's own `reads` in
/// catalog.yaml, so an aspect pointed at a different store fails the build even
/// when the names line up.
pub const TAB_SURFACES: &[TabSurface] = &[
    TabSurface {
        tab: "Build",
        surface: "build",
        reads: "coding_sessions",
    },
    TabSurface {
        tab: "Automate",
        surface: "automate",
        reads: "schedule.json",
    },
    TabSurface {
        tab: "Brain",
        surface: "brain",
        reads: "memory.db",
    },
    TabSurface {
        tab: "World",
        surface: "world",
        reads: "agent.yaml",
    },
    TabSurface {
        tab: "Settings",
        surface: "settings",
        reads: "config",
    },
    TabSurface {
        tab: "Projects",
        surface: "projects",
        reads: "projects",
    },
    TabSurface {
        tab: "Meetings",
        surface: "meetings",
        reads: "meetings",
    },
    TabSurface {
        tab: "People",
        surface: "people",
        reads: "people",
    },
    TabSurface {
        tab: "Dashboard",
        surface: "overview",
        reads: "overview_aggregate",
    },
    TabSurface {
        tab: "Grow",
        surface: "grow",
        reads: "growth_actions",
    },
    TabSurface {
        tab: "Finance",
        surface: "finance",
        reads: "finance_ledger",
    },
    TabSurface {
        tab: "Inbox",
        surface: "inbox",
        reads: "inbox_files",
    },
    TabSurface {
        tab: "Skills",
        surface: "skills",
        reads: "skills",
    },
    TabSurface {
        tab: "Sessions",
        surface: "sessions",
        reads: "session_files",
    },
    TabSurface {
        tab: "Trace",
        surface: "trace",
        reads: "activity_journal",
    },
];
/// One sub-panel nested inside a shipped tab, the surface that observes its
/// store, and the store name — the panel-level counterpart to [`TabSurface`].
///
/// Added for #5/#4: `project_documents` shipped inside the Projects tab's
/// Documents panel with no observe_app coverage at all — the TAB-level guard
/// only ever checked the Projects tab's OWN `reads: projects`, so a whole
/// nested store could hide behind a tab that otherwise looked covered. This
/// closes that gap the same way `TAB_SURFACES` closed the tab-level one.
pub struct PanelSurface {
    pub tab: &'static str,
    pub panel: &'static str,
    pub surface: &'static str,
    pub reads: &'static str,
}

/// Which `observe_app` surface reads each shipped panel's store, and from
/// where. `observe_projects` now reports `documents_count` per project, so
/// `project_documents` is covered by the `projects` surface even though that
/// surface's OWN top-level `reads` stays `projects` — a panel is allowed to
/// share its parent tab's surface as long as that surface genuinely touches
/// the panel's store, which `documents_count` proves it does.
pub const PANEL_SURFACES: &[PanelSurface] = &[PanelSurface {
    tab: "Projects",
    panel: "Documents",
    surface: "projects",
    reads: "project_documents",
}];

const LIST_LIMIT: usize = 5;

/// A separate descriptor is intentional: the platform-extension descriptor
/// tells Henry a tool exists; this surface descriptor teaches the deeper
/// self-model that app data is his native environment, not a browser page.
pub const SELF_KNOWLEDGE_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "app_awareness",
        display_name: "App awareness",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does: "Use observe_app for local summaries of analytics, projects, \
             people, meetings, goals, cards, spend, sessions, briefings, grow, finance, inbox, decision_inbox, \
             skills, automate, trace, brain, build, world, settings, or overview. `inbox` covers browser \
             Downloads. `decision_inbox` lists pending approvals. Check `grow` for project recommendations, \
             predictions and 7/14/28-day results. `finance` reads the ledger (watchlist, notes, positions, \
             spending, scanner, RSI, tomorrow's pick if any). The Orchestrator reads it. The Financier \
             handles writes and reads live quotes via `research_ticker`. The Watcher flags overbought lots. \
             `people` previews five contacts at most (name, role, company, last contact), quiet contacts, \
             follow-ups and meetings, never emails or phones. For saved fields use read-only `search_people` \
             then `get_person`. `meetings` counts saved meetings and write-ups. For individual calls use \
             list_meetings and get_meeting. Discover missing tools with `find_tools`. `brain` reports memory \
             counts, recall health and librarian schedule/phase, never contents. `build` shows coding summaries \
             and browser bookmarks/tabs. `world` shows worker availability. `settings` reports provider/extension \
             status and key presence, never secrets",
        why_it_matters: "For app questions use observe_app summaries and ranked lists. Never navigate, \
             take screenshots or use browser tools to read app state.",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[],
    };

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ObserveAppParams {
    /// Room of the app to observe: analytics, projects, people, meetings, goals, cards, spend,
    /// sessions, briefings, grow, finance (Finance tab ledger), inbox (Downloads intake),
    /// decision_inbox (approvals queue), skills, automate, trace, brain, build, world,
    /// settings, or overview.
    surface: String,
    /// Narrow scope. Required for analytics/cards; optional project name, slug,
    /// or id for goals. Never returned as a raw join id.
    #[serde(default)]
    scope: Option<String>,
    /// Time window where supported: 7d, 30d, 90d, 365d, or all. Analytics
    /// defaults to 30d; sessions defaults to 7d.
    #[serde(default)]
    window: Option<String>,
}

fn schema<T: JsonSchema>() -> JsonObject {
    let mut obj = serde_json::to_value(schema_for!(T))
        .map(|v| v.as_object().unwrap().clone())
        .expect("valid schema");
    obj.entry("properties")
        .or_insert_with(|| serde_json::json!({}));
    obj
}

fn safe_text(value: &str, max_chars: usize) -> String {
    crate::privacy::redact(value)
        .chars()
        .take(max_chars)
        .collect()
}

/// Defense in depth: every string gets the shared privacy pass immediately
/// before it leaves the tool. Specific views also avoid constructing raw ids,
/// paths, email addresses, and detail bodies in the first place.
fn redact_json(value: &mut Value) {
    match value {
        Value::String(s) => *s = crate::privacy::redact(s),
        Value::Array(items) => items.iter_mut().for_each(redact_json),
        Value::Object(map) => map.values_mut().for_each(redact_json),
        _ => {}
    }
}

fn available(surface: &str, data: Value) -> Value {
    json!({
        "surface": surface,
        "status": "available",
        "queried": true,
        "data": data
    })
}

fn empty(surface: &str, reason: &str, context: Value) -> Value {
    json!({
        "surface": surface,
        "status": "empty",
        "queried": true,
        "reason": reason,
        "data": context
    })
}

fn unavailable(surface: &str, reason: impl AsRef<str>) -> Value {
    json!({
        "surface": surface,
        "status": "unavailable",
        "queried": false,
        "reason": safe_text(reason.as_ref(), 300)
    })
}

fn not_wired(surface: &str, reason: impl AsRef<str>, context: Value) -> Value {
    json!({
        "surface": surface,
        "status": "not_wired",
        "queried": false,
        "reason": safe_text(reason.as_ref(), 300),
        "data": context
    })
}

fn ranked(items: Vec<Value>, total: usize) -> Value {
    json!({
        "items": items,
        "returned": total.min(LIST_LIMIT),
        "total": total,
        "limit": LIST_LIMIT,
        "truncated": total > LIST_LIMIT
    })
}

fn brain_db_path() -> std::path::PathBuf {
    crate::config::paths::Paths::brain_dir().join("memory.db")
}

fn open_brain_db_readonly() -> Result<rusqlite::Connection, String> {
    let db_path = brain_db_path();
    if !db_path.exists() {
        return Err("Brain memory database is not available on disk".to_string());
    }
    rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("could not open Brain memory database: {e}"))
}

fn table_has_column(conn: &rusqlite::Connection, table: &str, column: &str) -> bool {
    let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return false;
    };
    // The binding is load-bearing, not style: as a tail expression the iterator
    // chain's temporaries would drop after `stmt` and fail borrowck (E0597).
    #[allow(clippy::let_and_return)]
    let found = rows.flatten().any(|name| name == column);
    found
}

/// Aggregate memory counts only — never row contents. Missing DB is an error;
/// a present empty table is a successful zero.
fn query_memory_counts(conn: &rusqlite::Connection) -> Result<(usize, usize), String> {
    let total: usize = conn
        .query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))
        .map_err(|e| format!("memory count query failed: {e}"))?;
    let described = if table_has_column(conn, "memories", "description") {
        conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE description IS NOT NULL AND description != ''",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("described memory count query failed: {e}"))?
    } else {
        0
    };
    Ok((total, described))
}

fn load_librarian_schedule_summary() -> Value {
    let path = crate::config::paths::Paths::in_data_dir("librarian_schedule.json");
    match std::fs::read_to_string(&path) {
        Ok(contents) => match serde_json::from_str::<Value>(&contents) {
            Ok(schedule) => {
                let enabled = schedule
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let start = schedule
                    .get("start_time")
                    .and_then(|v| v.as_str())
                    .unwrap_or("02:00");
                let duration = schedule
                    .get("duration_minutes")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(240);
                let default_model = crate::config::local_default_model();
                let model = schedule
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or(default_model.as_str());
                json!({
                    "status": "available",
                    "enabled": enabled,
                    "start_time": safe_text(start, 16),
                    "duration_minutes": duration,
                    "model": safe_text(model, 64)
                })
            }
            Err(e) => json!({
                "status": "unavailable",
                "reason": safe_text(&format!("librarian schedule file is malformed: {e}"), 200)
            }),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({
            "status": "available",
            "enabled": true,
            "start_time": "02:00",
            "duration_minutes": 240,
            "model": crate::config::local_default_model(),
            "note": "no schedule file yet; using Librarian defaults"
        }),
        Err(e) => json!({
            "status": "unavailable",
            "reason": safe_text(&format!("could not read librarian schedule: {e}"), 200)
        }),
    }
}

async fn query_recall_health(pool: &Pool<Sqlite>) -> Value {
    // recognition_events lives in the session DB (instrumentation), not memory.db.
    // A missing table is "could not read" — not the same as zero recalls.
    let table_ok: Result<bool, sqlx::Error> = sqlx::query_scalar(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'recognition_events'",
    )
    .fetch_one(pool)
    .await;
    match table_ok {
        Ok(false) => {
            return json!({
                "status": "unavailable",
                "reason": "recognition_events table is not present in the session database"
            });
        }
        Err(e) => {
            return json!({
                "status": "unavailable",
                "reason": safe_text(&format!("could not check recognition_events: {e}"), 200)
            });
        }
        Ok(true) => {}
    }

    let cutoff = (chrono::Utc::now() - chrono::Duration::days(7))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let events_7d: Result<i64, sqlx::Error> =
        sqlx::query_scalar("SELECT COUNT(*) FROM recognition_events WHERE retrieved_at >= ?")
            .bind(&cutoff)
            .fetch_one(pool)
            .await;
    let with_outcome: Result<i64, sqlx::Error> = sqlx::query_scalar(
        "SELECT COUNT(*) FROM recognition_events
          WHERE retrieved_at >= ?
            AND outcome_label IS NOT NULL",
    )
    .bind(&cutoff)
    .fetch_one(pool)
    .await;
    match (events_7d, with_outcome) {
        (Ok(events), Ok(labeled)) => {
            if events == 0 {
                json!({
                    "status": "empty",
                    "window": "7d",
                    "events": 0,
                    "with_outcome_label": 0,
                    "reason": "query succeeded; no recall events in this window"
                })
            } else {
                json!({
                    "status": "available",
                    "window": "7d",
                    "events": events,
                    "with_outcome_label": labeled
                })
            }
        }
        (Err(e), _) | (_, Err(e)) => json!({
            "status": "unavailable",
            "reason": safe_text(&format!("recall health query failed: {e}"), 200)
        }),
    }
}

fn read_json_file_or_default<T: Default + serde::de::DeserializeOwned>(
    path: &std::path::Path,
) -> Result<T, String> {
    match std::fs::read_to_string(path) {
        Ok(contents) => serde_json::from_str(&contents)
            .map_err(|e| format!("could not parse {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(format!("could not read {}: {e}", path.display())),
    }
}

fn config_key_present(name: &str, secret: bool) -> bool {
    let config = crate::config::Config::global();
    if std::env::var(name).is_ok() {
        return true;
    }
    if secret {
        config.get_secret::<serde_json::Value>(name).is_ok()
    } else {
        config.get_param::<serde_json::Value>(name).is_ok() || config.get(name, false).is_ok()
    }
}

fn analytics_ranked(counts: &app_views::RankedCounts, name_key: &str, count_key: &str) -> Value {
    let items: Vec<Value> = counts
        .items
        .iter()
        .map(|item| {
            let mut obj = serde_json::Map::new();
            obj.insert(
                name_key.to_string(),
                Value::String(safe_text(&item.name, 256)),
            );
            obj.insert(count_key.to_string(), Value::from(item.count));
            Value::Object(obj)
        })
        .collect();
    json!({
        "items": items,
        "returned": counts.items.len(),
        "total": counts.total,
        "limit": counts.limit,
        "truncated": counts.truncated
    })
}

fn parse_window(raw: Option<&str>, default_days: u32) -> Result<(AnalyticsWindow, String), String> {
    match raw.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" => Ok((
            AnalyticsWindow::days(default_days),
            format!("{default_days}d"),
        )),
        "7d" => Ok((AnalyticsWindow::days(7), "7d".to_string())),
        "30d" => Ok((AnalyticsWindow::days(30), "30d".to_string())),
        "90d" => Ok((AnalyticsWindow::days(90), "90d".to_string())),
        "365d" => Ok((AnalyticsWindow::days(365), "365d".to_string())),
        "all" | "all_time" | "all-time" => Ok((AnalyticsWindow::AllTime, "all".to_string())),
        other => Err(format!(
            "Unsupported window \"{other}\". Use 7d, 30d, 90d, 365d, or all."
        )),
    }
}

pub(crate) async fn resolve_project(
    pool: &Pool<Sqlite>,
    scope: &str,
) -> std::result::Result<projects::Project, String> {
    if let Some(project) = projects::get_project_by_id_or_slug(pool, scope).await? {
        return Ok(project);
    }
    let matches: Vec<projects::Project> = projects::list_projects(pool, None)
        .await?
        .into_iter()
        .filter(|p| p.name.eq_ignore_ascii_case(scope))
        .collect();
    match matches.as_slice() {
        [project] => Ok(project.clone()),
        [] => Err(format!(
            "No project named \"{}\" exists.",
            safe_text(scope, 120)
        )),
        _ => Err(format!(
            "More than one project is named \"{}\"; use its slug.",
            safe_text(scope, 120)
        )),
    }
}

pub struct AppPerceptionClient {
    info: InitializeResult,
    context: PlatformExtensionContext,
}

impl AppPerceptionClient {
    pub fn new(context: PlatformExtensionContext) -> AnyResult<Self> {
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new(EXTENSION_NAME, "1.0.0").with_title("App Perception"),
            )
            .with_instructions(
                "Read the structured data behind the Permagent app. Use observe_app directly \
                 when the user asks what is happening in analytics, projects, the meeting library, goals/cards, \
                 spend, sessions, growth actions you have recommended, the Finance tab, agent briefings, the \
                 Downloads inbox (files from the in-app browser), the Decision Inbox \
                 (approvals waiting on the user), skills, scheduled automations, execution \
                 trace, brain memory health, build coding sessions or browser bookmarks, \
                 world workers, settings configuration, or the overall home. Do not navigate \
                 first and do not use browser snapshots: browser tools see websites, not \
                 this app. This extension is read-only and returns aggregate answers with \
                 bounded lists.",
            );
        Ok(Self { info, context })
    }

    /// The growth actions THIS AGENT recommended, and how they are doing.
    ///
    /// Added 2026-08-14 after the user asked their agent about advice it had
    /// given on the Grow tab and got nothing. That was not a memory failure:
    /// `growth_actions` had four real rows and no tool could read them. The
    /// agent could describe the Grow tab from a static self-knowledge
    /// descriptor while being structurally unable to see a single thing in it.
    ///
    /// An agent that recommends a strategy and then cannot recall it can neither
    /// follow up nor learn, which is the whole point of the verify → measure →
    /// learn loop. Predictions are surfaced with the actions so the agent can
    /// see what it CLAIMED as well as what it advised.
    async fn observe_grow(&self, pool: &Pool<Sqlite>, scope: Option<&str>) -> Value {
        let Some(scope) = scope.filter(|s| !s.trim().is_empty()) else {
            return unavailable("grow", "grow requires a project name, slug, or id");
        };
        let project = match resolve_project(pool, scope).await {
            Ok(p) => p,
            Err(e) => return unavailable("grow", e),
        };

        let rows = match crate::growth::store::list_for_project(pool, &project.id).await {
            Ok(r) => r,
            Err(e) => return unavailable("grow", format!("could not read growth actions: {e}")),
        };

        let mut by_status: BTreeMap<String, i64> = BTreeMap::new();
        for row in &rows {
            *by_status.entry(row.status.clone()).or_insert(0) += 1;
        }

        // Bounded like every other aspect: tool output persists in the model
        // conversation, so a full corpus would be paid for on every later turn.
        let mut recent = Vec::new();
        for row in rows.iter().take(LIST_LIMIT) {
            let outcomes = match crate::growth::store::outcomes_for(pool, &row.id).await {
                Ok(o) => o,
                // A failed judgement query must not be reported as "not yet judged".
                Err(e) => {
                    return unavailable("grow", format!("could not read growth outcomes: {e}"));
                }
            };
            recent.push(json!({
                "title": safe_text(&row.title, 120),
                "status": row.status,
                // What the agent predicted. Null means it made no claim, which
                // is different from "no result yet" and must not read the same.
                "predicted": row.target_metric.as_ref().map(|m| json!({
                    "metric": m,
                    "direction": row.target_dir.clone(),
                })),
                "verifiedBy": row.verified_by,
                "verifiedAt": row.verified_at,
                "judged": outcomes.iter().map(|o| json!({
                    "windowDays": o.window_days,
                    "verdict": o.verdict,
                    "deltaPct": o.delta_pct,
                })).collect::<Vec<_>>(),
            }));
        }

        let data = json!({
            "project": project.name,
            "totalActions": rows.len(),
            "byStatus": by_status,
            "recent": recent,
            "truncated": rows.len() > LIST_LIMIT,
        });
        if rows.is_empty() {
            empty(
                "grow",
                "query succeeded; no growth actions recorded for this project",
                data,
            )
        } else {
            available("grow", data)
        }
    }

    /// The Finance tab ledger — same store the tab and The Financier write.
    ///
    /// Quotes are fetched at GET time on the tab, not here: observe_app is
    /// local aggregate state. Live prices stay on research_ticker. Nothing
    /// here can place an order.
    async fn observe_finance(&self, pool: &Pool<Sqlite>) -> Value {
        let watchlist = match crate::finance_ledger::list_watchlist(pool).await {
            Ok(rows) => rows,
            Err(e) => {
                return unavailable("finance", format!("could not read finance watchlist: {e}"));
            }
        };
        let notes = match crate::finance_ledger::list_notes(pool).await {
            Ok(rows) => rows,
            Err(e) => return unavailable("finance", format!("could not read finance notes: {e}")),
        };
        let positions = match crate::finance_ledger::list_positions(pool).await {
            Ok(rows) => rows,
            Err(e) => {
                return unavailable("finance", format!("could not read finance positions: {e}"));
            }
        };
        let txns = match crate::finance_ledger::list_transactions(pool, 80).await {
            Ok(rows) => rows,
            Err(e) => {
                return unavailable("finance", format!("could not read household spend: {e}"));
            }
        };

        let open = positions.iter().filter(|p| p.exit_date.is_none()).count();
        let closed = positions.len().saturating_sub(open);
        let watch_total = watchlist.len();
        let note_total = notes.len();
        let pos_total = positions.len();
        let txn_total = txns.len();
        let rsi_threshold = crate::overbought::rsi_threshold();
        let forecast = crate::finance_ledger::spend_forecast(pool).await.ok();
        let picker = crate::picker::status().await;
        let daily_pick = crate::financier_close::latest(pool).await.ok().flatten();

        let watch_items = watchlist
            .iter()
            .take(LIST_LIMIT)
            .map(|item| {
                json!({
                    "symbol": safe_text(&item.symbol, 24),
                    "label": item.label.as_ref().map(|v| safe_text(v, 80)),
                })
            })
            .collect();
        let note_items = notes
            .iter()
            .take(LIST_LIMIT)
            .map(|note| {
                json!({
                    "title": safe_text(&note.title, 120),
                    "symbol": note.symbol.as_ref().map(|v| safe_text(v, 24)),
                })
            })
            .collect();
        let pos_items = positions
            .iter()
            .take(LIST_LIMIT)
            .map(|pos| {
                json!({
                    "symbol": safe_text(&pos.symbol, 24),
                    "shares": pos.shares,
                    "entry_date": safe_text(&pos.entry_date, 40),
                    "open": pos.exit_date.is_none(),
                })
            })
            .collect();
        let txn_items = txns
            .iter()
            .take(LIST_LIMIT)
            .map(|txn| {
                json!({
                    "date": safe_text(&txn.date, 40),
                    "amount": txn.amount,
                    "payee": safe_text(&txn.payee, 80),
                    "category": safe_text(&txn.category, 40),
                })
            })
            .collect();

        let data = json!({
            "open_positions": open,
            "closed_positions": closed,
            "rsi_threshold": rsi_threshold,
            "scanner_reachable": picker.reachable,
            "scanner_scan_in_progress": picker.scan_in_progress,
            "daily_pick": daily_pick.as_ref().map(|p| json!({
                "day": p.day,
                "ticker": p.ticker,
                "why": safe_text(&p.why, 400),
            })),
            "household_forecast": forecast.as_ref().map(|f| json!({
                "spend_90d": f.spend_90d,
                "run_rate_30d": f.run_rate_30d,
                "method": f.method,
            })),
            "watchlist": ranked(watch_items, watch_total),
            "notes": ranked(note_items, note_total),
            "positions": ranked(pos_items, pos_total),
            "household": ranked(txn_items, txn_total),
        });
        if watch_total + note_total + pos_total + txn_total == 0 {
            empty(
                "finance",
                "query succeeded; the Finance tab ledger is empty",
                data,
            )
        } else {
            available("finance", data)
        }
    }

    async fn observe_analytics(
        &self,
        pool: &Pool<Sqlite>,
        scope: Option<&str>,
        window: Option<&str>,
    ) -> Value {
        let Some(scope) = scope.filter(|s| !s.trim().is_empty()) else {
            return unavailable(
                "analytics",
                "analytics requires a project name, slug, or id",
            );
        };
        let project = match resolve_project(pool, scope).await {
            Ok(p) => p,
            Err(e) => return unavailable("analytics", e),
        };
        let (window, window_label) = match parse_window(window, 30) {
            Ok(v) => v,
            Err(e) => return unavailable("analytics", e),
        };
        let summary = match app_views::analytics_summary(
            pool,
            &project.id,
            window,
            false,
            LIST_LIMIT,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return unavailable("analytics", format!("analytics query failed: {e}")),
        };
        let enabled = project.metadata_json.get("first_party_analytics").is_some();
        if summary.human_events + summary.bot_events == 0 {
            if project.metadata_json.get("analytics").is_some() {
                return not_wired(
                    "analytics",
                    "this project uses a third-party analytics provider; provider fetches are not wired into app perception yet",
                    json!({
                        "project": safe_text(&project.name, 120),
                        "local_first_party_queried": true,
                        "local_first_party_events": null,
                        "provider_analytics_queried": false
                    }),
                );
            }
            return empty(
                "analytics",
                "query succeeded; no analytics events were measured in this window",
                json!({
                    "project": safe_text(&project.name, 120),
                    "enabled": enabled,
                    "window": window_label,
                    "unique_visitors": null,
                    "pageviews": null,
                    "events": null,
                    "bots": null,
                    "range": null
                }),
            );
        }

        available(
            "analytics",
            json!({
                "project": safe_text(&project.name, 120),
                "enabled": enabled,
                "window": window_label,
                "range": [summary.range_start, summary.range_end],
                "unique_visitors": summary.unique_visitors,
                "visitor_measurement": "distinct privacy-preserving device signatures; may undercount people",
                "pageviews": summary.pageviews,
                "events": summary.event_count,
                "bots": summary.bot_events,
                "bot_split": {
                    "human_events": summary.human_events,
                    "bot_events": summary.bot_events,
                    "bots_excluded_from_headline": summary.bot_events
                },
                // The day-by-day series. Without this the agent saw only window
                // totals and could not answer "which day did it dip" — the
                // drilldown gap reported 2026-08-04. Capped so a 365-day window
                // cannot flood the context; the totals above stay authoritative.
                "daily": summary.daily.iter().rev().take(90).rev().map(|d| json!({
                    "date": d.date,
                    "pageviews": d.pageviews,
                    "visitors": d.visitors,
                    "events": d.events
                })).collect::<Vec<_>>(),
                "daily_note": "one row per day WITH traffic, ascending; absent days had none",
                "top_paths": analytics_ranked(&summary.top_paths, "path", "views"),
                "top_referrers": analytics_ranked(&summary.top_referrers, "domain", "events"),
                "utm": {
                    "sources": analytics_ranked(&summary.top_utm_sources, "name", "events"),
                    "mediums": analytics_ranked(&summary.top_utm_mediums, "name", "events"),
                    "campaigns": analytics_ranked(&summary.top_utm_campaigns, "name", "events")
                }
            }),
        )
    }

    async fn observe_projects(&self, pool: &Pool<Sqlite>) -> Value {
        let projects = match projects::list_projects(pool, None).await {
            Ok(rows) => rows,
            Err(e) => return unavailable("projects", format!("projects query failed: {e}")),
        };
        if projects.is_empty() {
            return empty(
                "projects",
                "query succeeded; no projects exist",
                json!({"projects": ranked(Vec::new(), 0)}),
            );
        }
        let total = projects.len();
        let mut items = Vec::new();
        for project in projects.into_iter().take(LIST_LIMIT) {
            // #4/#5 forensics: `project_documents` had no observable aspect at
            // all — a project's Documents panel could hold real files while
            // `observe_app` said nothing about them existing. A per-project
            // COUNT is cheap (LIST_LIMIT-bounded) and is what makes the
            // Projects surface's `reads` cover `project_documents` for the
            // coverage guard below.
            let documents_count = project_documents::count_documents(pool, &project.id)
                .await
                .unwrap_or(0);
            items.push(json!({
                "name": safe_text(&project.name, 120),
                "status": safe_text(&project.status, 40),
                "description": safe_text(&project.description, 240),
                "has_site": project.site_url.is_some(),
                "has_repository": project.repo_url.is_some(),
                "documents_count": documents_count
            }));
        }
        available("projects", json!({"projects": ranked(items, total)}))
    }

    /// Match the unfiltered Meetings library and its has_summary predicate.
    /// The dedicated meeting tools own all titles, transcripts and attendees.
    async fn observe_meetings(&self, pool: &Pool<Sqlite>) -> Value {
        let counts: Result<(i64, i64), sqlx::Error> =
            sqlx::query_as("SELECT COUNT(*), COUNT(NULLIF(summary_markdown, '')) FROM meetings")
                .fetch_one(pool)
                .await;
        match counts {
            Err(_) => unavailable("meetings", "could not read the meeting library"),
            Ok((0, _)) => empty(
                "meetings",
                "no meetings saved yet",
                json!({"saved": 0, "with_summary": 0}),
            ),
            Ok((saved, summaries)) => available(
                "meetings",
                json!({"saved": saved, "with_summary": summaries}),
            ),
        }
    }

    async fn observe_people(&self, pool: &Pool<Sqlite>) -> Value {
        self.observe_people_with(pool, super::get_global_brain().as_ref())
            .await
    }

    async fn observe_people_with(
        &self,
        pool: &Pool<Sqlite>,
        brain: Option<&crate::brain_handle::SafeBrain>,
    ) -> Value {
        let rows = match people::list_people(pool, &people::PeopleFilter::default()).await {
            Ok(rows) => rows,
            Err(e) => return unavailable("people", format!("people query failed: {e}")),
        };
        if rows.is_empty() {
            return empty(
                "people",
                "query succeeded; no people in the directory yet",
                json!({"people": ranked(Vec::new(), 0)}),
            );
        }
        let total = rows.len();
        let latest_map = person_meetings::latest_starts_by_person(pool)
            .await
            .unwrap_or_default();
        let mut people = rows;
        // Role/company/etc. live in the graph (the people columns are cleared
        // by the HTTP read path too); without this the agent saw them blank.
        if let Some(brain) = brain {
            people::overlay_graph_fields(brain, &mut people).await;
        }
        person_meetings::merge_last_contact(&mut people, &latest_map);
        let now = chrono::Utc::now();
        let mut quiet_items = Vec::new();
        let mut quiet_total = 0usize;
        let mut items = Vec::new();
        for person in people.into_iter() {
            let meetings = person_meetings::list_for_person(pool, &person.entity_uuid)
                .await
                .unwrap_or_default();
            let last_meeting = meetings.first().map(|m| {
                json!({
                    "title": safe_text(&m.title, 120),
                    "starts_at": safe_text(&m.starts_at, 40)
                })
            });
            let quiet = person_meetings::is_quiet(person.last_contact_at.as_deref(), now);
            if quiet {
                quiet_total += 1;
                if quiet_items.len() < LIST_LIMIT {
                    quiet_items.push(json!({
                        "name": safe_text(&person.display_name, 120),
                        "last_contact": person.last_contact_at.as_deref().map(|s| safe_text(s, 40)),
                    }));
                }
            }
            if items.len() < LIST_LIMIT {
                items.push(json!({
                    "name": safe_text(&person.display_name, 120),
                    "role": person.role.as_deref().map(|s| safe_text(s, 80)),
                    "company": person.company.as_deref().map(|s| safe_text(s, 80)),
                    "last_contact": person.last_contact_at.as_deref().map(|s| safe_text(s, 40)),
                    "quiet": quiet,
                    "meeting_count": meetings.len(),
                    "latest_meeting": last_meeting
                }));
            }
        }
        let follow_rows = person_meetings::list_follow_ups_in_range(
            pool,
            now - chrono::Duration::days(14),
            now + chrono::Duration::days(14),
        )
        .await
        .unwrap_or_default();
        let follow_total = follow_rows.len();
        let follow_ups: Vec<Value> = follow_rows
            .into_iter()
            .take(LIST_LIMIT)
            .map(|m| {
                json!({
                    "name": safe_text(&m.display_name, 120),
                    "title": safe_text(&m.title, 120),
                    "follow_up_at": m.follow_up_at.as_deref().map(|s| safe_text(s, 40)),
                })
            })
            .collect();
        available(
            "people",
            json!({
                "people": ranked(items, total),
                "quiet": ranked(quiet_items, quiet_total),
                "follow_ups": ranked(follow_ups, follow_total)
            }),
        )
    }

    async fn observe_board(
        &self,
        pool: &Pool<Sqlite>,
        scope: Option<&str>,
        goals_only: bool,
    ) -> Value {
        let surface = if goals_only { "goals" } else { "cards" };
        let Some(scope) = scope.filter(|s| !s.trim().is_empty()) else {
            if goals_only {
                return self.observe_active_goals(pool).await;
            }
            return unavailable("cards", "cards requires a project name, slug, or id");
        };
        let project = match resolve_project(pool, scope).await {
            Ok(p) => p,
            Err(e) => return unavailable(surface, e),
        };
        let columns = match cards::list_columns(pool, &project.id).await {
            Ok(rows) => rows,
            Err(e) => return unavailable(surface, format!("board columns query failed: {e}")),
        };
        let cards =
            match cards::list_cards(pool, &project.id, goals_only.then_some("goal"), None).await {
                Ok(rows) => rows,
                Err(e) => return unavailable(surface, format!("cards query failed: {e}")),
            };
        let column_names: BTreeMap<String, String> = columns
            .iter()
            .map(|column| (column.id.clone(), column.name.clone()))
            .collect();
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for card in &cards {
            let name = column_names
                .get(&card.column_id)
                .cloned()
                .unwrap_or_else(|| "unknown".to_string());
            *counts.entry(name).or_default() += 1;
        }
        let columns_total = counts.len();
        let column_items = counts
            .iter()
            .take(LIST_LIMIT)
            .map(|(name, count)| {
                json!({
                    "name": safe_text(name, 80),
                    "cards": count
                })
            })
            .collect();
        let total = cards.len();
        if total == 0 {
            return empty(
                surface,
                "query succeeded; this board has no matching cards",
                json!({
                    "project": safe_text(&project.name, 120),
                    "columns": ranked(column_items, columns_total),
                    "cards": ranked(Vec::new(), 0)
                }),
            );
        }
        let items = cards
            .into_iter()
            .take(LIST_LIMIT)
            .map(|card| {
                json!({
                    "title": safe_text(&card.title, 180),
                    "type": card.card_type,
                    "column": column_names.get(&card.column_id)
                        .map(|s| safe_text(s, 80)).unwrap_or_else(|| "unknown".to_string()),
                    "assigned_to": card.assigned_to.map(|s| safe_text(&s, 80)),
                    "needs_human_attention": card.metadata_json
                        .get("needs_human_attention").and_then(Value::as_bool).unwrap_or(false)
                })
            })
            .collect();
        available(
            surface,
            json!({
                "project": safe_text(&project.name, 120),
                "columns": ranked(column_items, columns_total),
                "cards": ranked(items, total)
            }),
        )
    }

    async fn observe_active_goals(&self, pool: &Pool<Sqlite>) -> Value {
        let goals = match cards::list_active_goals(pool).await {
            Ok(rows) => rows,
            Err(e) => return unavailable("goals", format!("active goals query failed: {e}")),
        };
        let project_names: BTreeMap<String, String> =
            match projects::list_projects(pool, None).await {
                Ok(rows) => rows.into_iter().map(|p| (p.id, p.name)).collect(),
                Err(e) => return unavailable("goals", format!("projects query failed: {e}")),
            };
        let total = goals.len();
        if total == 0 {
            return empty(
                "goals",
                "query succeeded; there are no active goals",
                json!({"goals": ranked(Vec::new(), 0)}),
            );
        }
        let items = goals
            .into_iter()
            .take(LIST_LIMIT)
            .map(|goal| {
                json!({
                    "title": safe_text(&goal.title, 180),
                    "project": project_names.get(&goal.project_id)
                        .map(|s| safe_text(s, 120)).unwrap_or_else(|| "unknown".to_string()),
                    "state": safe_text(&goal.state, 40),
                    "assigned_to": goal.assigned_to.map(|s| safe_text(&s, 80)),
                    "updated_at": goal.updated_at
                })
            })
            .collect();
        available("goals", json!({"goals": ranked(items, total)}))
    }

    async fn observe_spend(&self, pool: &Pool<Sqlite>, scope: Option<&str>) -> Value {
        if scope.is_some_and(|s| !s.trim().is_empty()) {
            return not_wired(
                "spend",
                "scoped spend is not wired; omit scope for the Governance ledger rollup",
                json!({"scope_supported": false, "whole_ledger_available": true}),
            );
        }
        let rows = match app_views::read_spend_rows(pool).await {
            Ok(rows) => rows,
            Err(e) => return unavailable("spend", format!("spend query failed: {e}")),
        };
        let project_names = match app_views::read_project_names(pool).await {
            Ok(names) => names,
            Err(e) => return unavailable("spend", format!("project labels query failed: {e}")),
        };
        let snapshot = app_views::build_spend_snapshot(
            rows,
            &project_names,
            &crate::cost_router::budget::load_budget_config(),
            LIST_LIMIT,
        );
        if snapshot.session_count == 0 {
            return empty(
                "spend",
                "query succeeded; no sessions have measured cost or token usage",
                json!({
                    "running_total_usd": null,
                    "total_tokens": null,
                    "session_count": 0,
                    "sessions": ranked(Vec::new(), 0),
                    "projects": ranked(Vec::new(), 0)
                }),
            );
        }
        let project_total = snapshot.projects.len();
        let project_items = snapshot
            .projects
            .into_iter()
            .take(LIST_LIMIT)
            .map(|project| {
                json!({
                    "project": safe_text(&project.label, 120),
                    "cost_usd": project.cost_usd,
                    "tokens": project.tokens,
                    "session_count": project.session_count
                })
            })
            .collect();
        let session_total = snapshot.session_count;
        let session_items = snapshot
            .sessions
            .into_iter()
            .map(|session| {
                json!({
                    "name": safe_text(&session.name, 160),
                    "type": safe_text(&session.session_type, 40),
                    "cost_usd": session.cost_usd,
                    "tokens": session.tokens,
                    "budget_band": session.band
                })
            })
            .collect();
        available(
            "spend",
            json!({
                "running_total_usd": snapshot.running_total_usd,
                "total_tokens": snapshot.total_tokens,
                "session_count": session_total,
                "budget": snapshot.budget,
                "sessions": ranked(session_items, session_total),
                "projects": ranked(project_items, project_total)
            }),
        )
    }

    async fn observe_sessions(&self, window: Option<&str>) -> Value {
        let (window, window_label) = match parse_window(window, 7) {
            Ok(v) => v,
            Err(e) => return unavailable("sessions", e),
        };
        let cutoff = match window {
            AnalyticsWindow::Days(days) => {
                Some(chrono::Utc::now() - chrono::Duration::days(i64::from(days)))
            }
            AnalyticsWindow::AllTime => None,
        };
        // A bounded window reads only its rows through the `updated_at`
        // index; all-time genuinely needs every session.
        let sessions = match cutoff {
            Some(cutoff) => {
                self.context
                    .session_manager
                    .list_session_activity_since(cutoff, true)
                    .await
            }
            None => {
                self.context
                    .session_manager
                    .list_session_activity_summaries()
                    .await
            }
        };
        let sessions = match sessions {
            Ok(rows) => rows,
            Err(e) => return unavailable("sessions", format!("sessions query failed: {e}")),
        };
        let sessions: Vec<_> = sessions
            .into_iter()
            .filter(|session| cutoff.is_none_or(|cutoff| session.updated_at >= cutoff))
            .collect();
        let total = sessions.len();
        if total == 0 {
            return empty(
                "sessions",
                "query succeeded; no sessions were active in this window",
                json!({"window": window_label, "sessions": ranked(Vec::new(), 0)}),
            );
        }
        let items = sessions
            .into_iter()
            .take(LIST_LIMIT)
            .map(|session| {
                json!({
                    "name": safe_text(&session.name, 160),
                    "type": session.session_type.to_string(),
                    "updated_at": session.updated_at.to_rfc3339(),
                    "message_count": session.message_count
                })
            })
            .collect();
        available(
            "sessions",
            json!({"window": window_label, "sessions": ranked(items, total)}),
        )
    }

    async fn observe_briefings(&self, pool: &Pool<Sqlite>) -> Value {
        let total = match briefings::try_unacknowledged_count(pool).await {
            Ok(total) => total.max(0) as usize,
            Err(e) => {
                return unavailable("briefings", format!("briefings count query failed: {e}"));
            }
        };
        let rows = match briefings::try_unacknowledged(pool, LIST_LIMIT as i64).await {
            Ok(rows) => rows,
            Err(e) => return unavailable("briefings", format!("briefings query failed: {e}")),
        };
        if total == 0 {
            return empty(
                "briefings",
                "query succeeded; there are no unread agent briefings",
                json!({"briefings": ranked(Vec::new(), 0)}),
            );
        }
        let items = rows
            .into_iter()
            .map(|briefing| {
                json!({
                    "from": safe_text(&briefings::display_name_for(&briefing.from_agent), 80),
                    "kind": safe_text(&briefing.kind, 80),
                    "severity": briefing.severity.render(),
                    "summary": safe_text(&briefing.summary, 280),
                    "created_at": briefing.created_at
                })
            })
            .collect();
        available("briefings", json!({"briefings": ranked(items, total)}))
    }

    async fn observe_decision_inbox(&self, pool: &Pool<Sqlite>) -> Value {
        let summary = match decisions::inbox_summary(pool).await {
            Ok(summary) => summary,
            Err(e) => {
                return unavailable(
                    "decision_inbox",
                    format!("decision inbox query failed: {e}"),
                );
            }
        };
        let rows = match decisions::list_open_decisions(pool).await {
            Ok(rows) => rows,
            Err(e) => {
                return unavailable(
                    "decision_inbox",
                    format!("open decisions query failed: {e}"),
                );
            }
        };
        let total = rows.len();
        let items = rows
            .into_iter()
            .take(LIST_LIMIT)
            .map(|item| {
                json!({
                    "headline": safe_text(&item.decision.headline, 120),
                    "kind": safe_text(&item.decision.kind, 80),
                    "tier": item.decision.tier,
                    "goal": item.goal_title.map(|v| safe_text(&v, 160)),
                    "created_at": safe_text(&item.decision.created_at, 80),
                })
            })
            .collect();
        let data = json!({
            "pending": summary.total_pending,
            "handled": summary.handled_count,
            "oldest_pending_at": summary.oldest_pending_at.map(|v| safe_text(&v, 80)),
            "goals_in_flight": summary.goals_in_flight,
            "goals_needing_attention": summary.goals_needing_attention,
            "decisions": ranked(items, total),
        });
        if total == 0 {
            empty(
                "decision_inbox",
                "query succeeded; there are no open decisions",
                data,
            )
        } else {
            available("decision_inbox", data)
        }
    }

    async fn observe_inbox(&self, pool: &Pool<Sqlite>) -> Value {
        let files = match crate::inbox::list_inbox_files(pool).await {
            Ok(files) => files,
            Err(e) => return unavailable("inbox", format!("inbox files query failed: {e}")),
        };
        let mut by_status: BTreeMap<String, i64> = BTreeMap::new();
        for f in &files {
            *by_status.entry(f.status.clone()).or_insert(0) += 1;
        }
        let total = files.len();
        let items = files
            .into_iter()
            .take(LIST_LIMIT)
            .map(|f| {
                json!({
                    "filename": safe_text(&f.filename, 120),
                    "source": f.original_url.map(|v| safe_text(&v, 160)),
                    "size_bytes": f.size_bytes,
                    "status": safe_text(&f.status, 40),
                    "arrived_at": safe_text(&f.created_at, 80),
                    // #5: which project this file was routed to, when any —
                    // absent this, the agent could see a file was "routed"
                    // but not name where it went.
                    "project_id": f.project_id,
                })
            })
            .collect();
        let data = json!({
            "by_status": by_status,
            "files": ranked(items, total),
        });
        if total == 0 {
            empty(
                "inbox",
                "query succeeded; no files have landed in the Permagent inbox",
                data,
            )
        } else {
            available("inbox", data)
        }
    }

    async fn observe_skills(&self, pool: &Pool<Sqlite>) -> Value {
        let saved = match skills::list_skills(pool).await {
            Ok(rows) => rows,
            Err(e) => return unavailable("skills", format!("saved skills query failed: {e}")),
        };
        let proposals = match skills::list_proposals(pool, 2).await {
            Ok(rows) => rows,
            Err(e) => return unavailable("skills", format!("skill proposals query failed: {e}")),
        };
        let saved_total = saved.len();
        let proposal_total = proposals.len();
        let saved_items = saved
            .into_iter()
            .take(LIST_LIMIT)
            .map(|skill| {
                json!({
                    "name": safe_text(&skill.name, 120),
                    "description": skill.description.map(|v| safe_text(&v, 240)),
                    "tool": skill.tool_used.map(|v| safe_text(&v, 120)),
                    "status": safe_text(&skill.status, 40),
                    "trigger_count": skill.trigger_count,
                    "usage_count": skill.usage_count,
                    "last_triggered_at": skill.last_triggered_at.map(|v| safe_text(&v, 80)),
                })
            })
            .collect();
        let proposal_items = proposals
            .into_iter()
            .take(LIST_LIMIT)
            .map(|proposal| {
                json!({
                    "tool": safe_text(&proposal.tool_used, 120),
                    "description": safe_text(&proposal.latest_description, 240),
                    "occurrence_count": proposal.occurrence_count,
                })
            })
            .collect();
        let data = json!({
            "saved": ranked(saved_items, saved_total),
            "proposed": ranked(proposal_items, proposal_total),
        });
        if saved_total + proposal_total == 0 {
            empty(
                "skills",
                "query succeeded; there are no saved or proposed skills",
                data,
            )
        } else {
            available("skills", data)
        }
    }

    async fn observe_automate(&self) -> Value {
        // Do not call `get_default_scheduler_storage_path`: that helper creates
        // the parent directory, while perception must remain strictly read-only.
        let path = crate::config::paths::Paths::data_dir().join("schedule.json");
        Self::observe_automate_path(&path).await
    }

    async fn observe_automate_path(path: &Path) -> Value {
        let raw = match tokio::fs::read_to_string(path).await {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return empty(
                    "automate",
                    "query succeeded; no scheduler store exists because no jobs have been created",
                    json!({"jobs": ranked(Vec::new(), 0)}),
                );
            }
            Err(e) => {
                return unavailable("automate", format!("could not read scheduler store: {e}"));
            }
        };
        let jobs: Vec<scheduler::ScheduledJob> = match serde_json::from_str(&raw) {
            Ok(jobs) => jobs,
            Err(e) => {
                return unavailable("automate", format!("scheduler store is unreadable: {e}"));
            }
        };
        let total = jobs.len();
        let failing = jobs
            .iter()
            .filter(|job| matches!(job.last_status, Some(scheduler::ScheduleRunStatus::Error)))
            .count();
        let missed = jobs
            .iter()
            .filter(|job| matches!(job.last_status, Some(scheduler::ScheduleRunStatus::Missed)))
            .count();
        let items = jobs
            .into_iter()
            .take(LIST_LIMIT)
            .map(|job| {
                json!({
                    "name": safe_text(&job.id, 120),
                    "cron": safe_text(&job.cron, 120),
                    "at": job.at.map(|v| v.to_rfc3339()),
                    "every_seconds": job.every_seconds,
                    "timezone": job.tz.map(|v| safe_text(&v, 80)),
                    "last_run": job.last_run.map(|v| v.to_rfc3339()),
                    "last_status": job.last_status,
                    "failing": matches!(job.last_status, Some(scheduler::ScheduleRunStatus::Error)),
                    "missed": matches!(job.last_status, Some(scheduler::ScheduleRunStatus::Missed)),
                    "paused": job.paused,
                    "currently_running": job.currently_running,
                })
            })
            .collect();
        let data = json!({"failing": failing, "missed": missed, "jobs": ranked(items, total)});
        if total == 0 {
            empty(
                "automate",
                "query succeeded; there are no scheduled jobs",
                data,
            )
        } else {
            available("automate", data)
        }
    }

    async fn observe_trace(&self, pool: &Pool<Sqlite>) -> Value {
        let rows = match activity_journal::page(pool, None, (LIST_LIMIT + 1) as i64, None, None)
            .await
        {
            Ok(rows) => rows,
            Err(e) => return unavailable("trace", format!("activity journal query failed: {e}")),
        };
        let truncated = rows.len() > LIST_LIMIT;
        let total = if truncated {
            LIST_LIMIT + 1
        } else {
            rows.len()
        };
        let items: Vec<Value> = rows
            .into_iter()
            .take(LIST_LIMIT)
            .map(|item| {
                json!({
                    "timestamp": safe_text(&item.ts, 80),
                    "kind": safe_text(&item.kind, 80),
                    "actor": safe_text(&item.actor, 80),
                    "title": safe_text(&item.title, 160),
                    "has_detail": item.detail.is_some(),
                    "reference_kind": item.ref_kind.map(|v| safe_text(&v, 80)),
                })
            })
            .collect();
        let trace = json!({"items": items, "returned": total.min(LIST_LIMIT), "total": if truncated { Value::Null } else { Value::from(total) }, "limit": LIST_LIMIT, "truncated": truncated});
        if total == 0 {
            empty(
                "trace",
                "query succeeded; the activity journal is empty",
                json!({"activity": trace}),
            )
        } else {
            available("trace", json!({"activity": trace}))
        }
    }

    /// Memory system health — counts, recall instrumentation, Librarian phase.
    ///
    /// Added so the agent can answer "is my brain working / how big is memory /
    /// is the librarian catching up" without browsing the Brain tab or dumping
    /// memory contents into the conversation (tool output persists forever).
    async fn observe_brain(&self, pool: &Pool<Sqlite>) -> Value {
        let mut partial = false;

        let memories = match open_brain_db_readonly() {
            Ok(conn) => match query_memory_counts(&conn) {
                Ok((total, described)) => {
                    if total == 0 {
                        json!({
                            "status": "empty",
                            "total": 0,
                            "described": 0,
                            "pending": 0,
                            "reason": "query succeeded; Brain has no memories yet"
                        })
                    } else {
                        json!({
                            "status": "available",
                            "total": total,
                            "described": described,
                            "pending": total.saturating_sub(described)
                        })
                    }
                }
                Err(e) => {
                    partial = true;
                    json!({
                        "status": "unavailable",
                        "total": null,
                        "described": null,
                        "pending": null,
                        "reason": safe_text(&e, 200)
                    })
                }
            },
            Err(e) => {
                partial = true;
                json!({
                    "status": "unavailable",
                    "total": null,
                    "described": null,
                    "pending": null,
                    "reason": safe_text(&e, 200)
                })
            }
        };

        let recall = query_recall_health(pool).await;
        if recall.get("status").and_then(|s| s.as_str()) == Some("unavailable") {
            partial = true;
        }

        let librarian_rt = super::librarian_state::get_state();
        let phase = match librarian_rt.phase {
            super::librarian_state::LibrarianPhase::Idle => "idle",
            super::librarian_state::LibrarianPhase::Warming => "warming",
            super::librarian_state::LibrarianPhase::Describing => "describing",
            super::librarian_state::LibrarianPhase::BatchComplete => "batch_complete",
            super::librarian_state::LibrarianPhase::Error => "error",
        };
        let schedule = load_librarian_schedule_summary();
        if schedule.get("status").and_then(|s| s.as_str()) == Some("unavailable") {
            partial = true;
        }
        let librarian = json!({
            "phase": phase,
            "current_task": safe_text(&librarian_rt.current_task, 160),
            "entities_awaiting_context": librarian_rt.entities_awaiting_context,
            "lifetime": {
                "total": librarian_rt.lifetime_stats.total_memories,
                "described": librarian_rt.lifetime_stats.described,
                "pending": librarian_rt.lifetime_stats.pending
            },
            "session_described": librarian_rt.session_stats.memories_described_this_session,
            "schedule": schedule
            // Deliberately omit current_memory content_preview — that is a
            // memory dump, and this aspect never dumps memory contents.
        });

        let memories_empty = memories.get("status").and_then(|s| s.as_str()) == Some("empty");
        let status = if partial {
            "partial"
        } else if memories_empty {
            "empty"
        } else {
            "available"
        };

        json!({
            "surface": "brain",
            "status": status,
            "queried": true,
            "data": {
                "memories": memories,
                "recall": recall,
                "librarian": librarian
            }
        })
    }

    /// Coding-session memory + Build-tab browser bookmarks/tab sets.
    ///
    /// The Build tab is where the user codes and browses; without this aspect
    /// the agent could not answer "what have I been building" or "what is
    /// bookmarked in the in-app browser" from local state.
    async fn observe_build(&self) -> Value {
        let mut partial = false;

        // This is the live half of Build. Coding-session memories are only
        // written at turn/session completion; a harness working right now
        // would otherwise be invisible to Henry. Read the bounded registry,
        // not terminal output, and intentionally omit run/session ids (opaque
        // join keys do not belong in model context). The bounded prompt context
        // lets Henry understand the request while it is still running.
        let live_harness_runs = {
            let runs =
                crate::agents::platform_extensions::terminal_supervision::list_active_harness_runs(
                );
            let total = runs.len();
            let items: Vec<Value> = runs
                .into_iter()
                .take(LIST_LIMIT)
                .map(|run| {
                    json!({
                        "project": safe_text(&run.project, 80),
                        "prompt_title": safe_text(&run.prompt_title, 120),
                        "prompt_digest": safe_text(&run.prompt_digest, 80),
                        "prompt_context": run.prompt_context.map(|p| safe_text(&p, 8_000)),
                        "council_recommendation": run.council_recommendation,
                        "dag_nodes": run.dag_nodes.into_iter().map(|n| safe_text(&n, 80)).collect::<Vec<_>>(),
                        "dependencies": run.dependencies.into_iter().map(|n| safe_text(&n, 80)).collect::<Vec<_>>(),
                        "active_node": run.active_node.map(|n| safe_text(&n, 80)),
                        "worker": run.worker.map(|w| safe_text(&w, 80)),
                        "model": run.model.map(|m| safe_text(&m, 120)),
                        "tier": run.tier.map(|t| safe_text(&t, 80)),
                        "routing_reason": run.routing_reason.map(|r| safe_text(&r, 160)),
                        "status": run.status,
                        "declared_verification": run.declared_verification.map(|v| json!({
                            "command": safe_text(&v.command, 160), "verdict": v.verdict.map(|x| safe_text(&x, 80))
                        })),
                        "last_verification": run.last_verification.map(|v| json!({
                            "command": safe_text(&v.command, 160), "verdict": v.verdict.map(|x| safe_text(&x, 80))
                        })),
                        "verification_attempts": run.verification_attempts,
                        "verification_verdict": run.verification_verdict.map(|v| safe_text(&v, 80)),
                        "pending_gate": run.pending_gate.map(|g| json!({
                            "tool_name": safe_text(&g.tool_name, 80), "tier": g.tier.map(|t| safe_text(&t, 80))
                        })),
                        "elapsed_ms": run.elapsed_ms
                    })
                })
                .collect();
            if total == 0 {
                json!({"status": "empty", "runs": ranked(items, total)})
            } else {
                json!({"status": "available", "runs": ranked(items, total)})
            }
        };

        let coding_sessions = match open_brain_db_readonly() {
            Ok(conn) => {
                let has_source = table_has_column(&conn, "memories", "source");
                let count_sql = if has_source {
                    "SELECT COUNT(*) FROM memories WHERE source = 'coding-session' OR key LIKE 'coding-session-%'"
                } else {
                    "SELECT COUNT(*) FROM memories WHERE key LIKE 'coding-session-%'"
                };
                let total: Result<usize, _> = conn.query_row(count_sql, [], |r| r.get(0));
                match total {
                    Ok(0) => json!({
                        "status": "empty",
                        "sessions": ranked(Vec::new(), 0),
                        "reason": "query succeeded; no coding-session memories stored yet"
                    }),
                    Ok(total) => {
                        let has_created = table_has_column(&conn, "memories", "created_at");
                        let list_sql = match (has_source, has_created) {
                            (true, true) => {
                                "SELECT key, created_at FROM memories
                                  WHERE source = 'coding-session' OR key LIKE 'coding-session-%'
                                  ORDER BY created_at DESC LIMIT ?1"
                            }
                            (true, false) => {
                                "SELECT key, NULL FROM memories
                                  WHERE source = 'coding-session' OR key LIKE 'coding-session-%'
                                  ORDER BY rowid DESC LIMIT ?1"
                            }
                            (false, true) => {
                                "SELECT key, created_at FROM memories
                                  WHERE key LIKE 'coding-session-%'
                                  ORDER BY created_at DESC LIMIT ?1"
                            }
                            (false, false) => {
                                "SELECT key, NULL FROM memories
                                  WHERE key LIKE 'coding-session-%'
                                  ORDER BY rowid DESC LIMIT ?1"
                            }
                        };
                        let mut items = Vec::new();
                        match conn.prepare(list_sql).and_then(|mut stmt| {
                            let rows = stmt.query_map([LIST_LIMIT as i64], |row| {
                                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                            })?;
                            for row in rows.flatten() {
                                let (key, created_at) = row;
                                // key shape: coding-session-{project}-{stamp}
                                let project = key
                                    .strip_prefix("coding-session-")
                                    .and_then(|rest| rest.rsplit_once('-'))
                                    .map(|(project, _)| project)
                                    .unwrap_or("unknown");
                                items.push(json!({
                                    "project": safe_text(project, 80),
                                    "created_at": created_at.map(|s| safe_text(&s, 40)),
                                    // Keys are opaque ids; do not echo full keys.
                                    "has_summary": true
                                }));
                            }
                            Ok(())
                        }) {
                            Ok(()) => json!({
                                "status": "available",
                                "sessions": ranked(items, total)
                            }),
                            Err(e) => {
                                partial = true;
                                json!({
                                    "status": "unavailable",
                                    "sessions": null,
                                    "reason": safe_text(
                                        &format!("coding-session list query failed: {e}"),
                                        200
                                    )
                                })
                            }
                        }
                    }
                    Err(e) => {
                        partial = true;
                        json!({
                            "status": "unavailable",
                            "sessions": null,
                            "reason": safe_text(
                                &format!("coding-session count query failed: {e}"),
                                200
                            )
                        })
                    }
                }
            }
            Err(e) => {
                partial = true;
                json!({
                    "status": "unavailable",
                    "sessions": null,
                    "reason": safe_text(&e, 200)
                })
            }
        };

        let bookmarks_path = crate::config::paths::Paths::in_data_dir("browser_bookmarks.json");
        let tab_sets_path = crate::config::paths::Paths::in_data_dir("browser_tab_sets.json");

        let browser = match (
            read_json_file_or_default::<Value>(&bookmarks_path),
            read_json_file_or_default::<Value>(&tab_sets_path),
        ) {
            (Ok(bookmarks_file), Ok(tab_sets_file)) => {
                let bookmarks = bookmarks_file
                    .get("bookmarks")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let tab_sets = tab_sets_file
                    .get("tabSets")
                    .or_else(|| tab_sets_file.get("tab_sets"))
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let bookmark_total = bookmarks.len();
                let bookmark_items: Vec<Value> = bookmarks
                    .into_iter()
                    .take(LIST_LIMIT)
                    .map(|b| {
                        json!({
                            "title": safe_text(
                                b.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                                80
                            ),
                            // Host only — full URLs are private browsing state.
                            "host": b.get("url").and_then(|v| v.as_str()).and_then(|u| {
                                url::Url::parse(u).ok().and_then(|parsed| {
                                    parsed.host_str().map(|h| safe_text(h, 80))
                                })
                            })
                        })
                    })
                    .collect();
                let set_total = tab_sets.len();
                let set_items: Vec<Value> = tab_sets
                    .into_iter()
                    .take(LIST_LIMIT)
                    .map(|s| {
                        json!({
                            "name": safe_text(
                                s.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                                80
                            ),
                            "tab_count": s.get("tabs").and_then(|v| v.as_array()).map(|t| t.len()).unwrap_or(0)
                        })
                    })
                    .collect();
                if bookmark_total == 0 && set_total == 0 {
                    json!({
                        "status": "empty",
                        "bookmarks": ranked(Vec::new(), 0),
                        "tab_sets": ranked(Vec::new(), 0),
                        "reason": "query succeeded; no browser bookmarks or tab sets saved"
                    })
                } else {
                    json!({
                        "status": "available",
                        "bookmarks": ranked(bookmark_items, bookmark_total),
                        "tab_sets": ranked(set_items, set_total)
                    })
                }
            }
            (Err(e), _) | (_, Err(e)) => {
                partial = true;
                json!({
                    "status": "unavailable",
                    "bookmarks": null,
                    "tab_sets": null,
                    "reason": safe_text(&e, 200)
                })
            }
        };

        let coding_empty = coding_sessions.get("status").and_then(|s| s.as_str()) == Some("empty");
        let browser_empty = browser.get("status").and_then(|s| s.as_str()) == Some("empty");
        let live_empty = live_harness_runs.get("status").and_then(|s| s.as_str()) == Some("empty");
        let status = if partial {
            "partial"
        } else if coding_empty && browser_empty && live_empty {
            "empty"
        } else {
            "available"
        };

        json!({
            "surface": "build",
            "status": status,
            "queried": true,
            "data": {
                "coding_sessions": coding_sessions,
                "live_harness_runs": live_harness_runs,
                "browser": browser
            }
        })
    }

    /// World-view worker roster — who is on stage and whether they can run.
    ///
    /// The World tab is a visual of the agent ecosystem; without this the agent
    /// could describe the scene editorially while being unable to say which
    /// workers exist or are available on this machine.
    async fn observe_world(&self) -> Value {
        let config = crate::config::agent_identity::load_agent_config();
        let mut workers: Vec<(String, crate::config::agent_identity::WorkerPersona)> =
            config.workers.into_iter().collect();
        workers.sort_by(|a, b| a.0.cmp(&b.0));

        if workers.is_empty() {
            return empty(
                "world",
                "query succeeded; no workers are configured",
                json!({"workers": ranked(Vec::new(), 0)}),
            );
        }

        let total = workers.len();
        // Probe off the async runtime — model_loaded does blocking HTTP.
        let probed = tokio::task::spawn_blocking(move || {
            workers
                .into_iter()
                .map(|(key, worker)| {
                    let (available, reason) = crate::config::worker_probe::probe_worker_for(
                        &key,
                        &worker.availability_check,
                    );
                    (key, worker, available, reason)
                })
                .collect::<Vec<_>>()
        })
        .await;

        let probed = match probed {
            Ok(rows) => rows,
            Err(e) => {
                return unavailable("world", format!("worker probe task failed: {e}"));
            }
        };

        let available_count = probed.iter().filter(|(_, _, a, _)| *a).count();
        let items: Vec<Value> = probed
            .iter()
            .take(LIST_LIMIT)
            .map(|(key, worker, available, reason)| {
                json!({
                    "key": safe_text(key, 64),
                    "name": safe_text(&worker.display_name(), 80),
                    "role": safe_text(&worker.role, 80),
                    "engine": worker.engine.label(),
                    "capabilities": worker.capabilities(),
                    "available": available,
                    "unavailable_reason": reason.as_ref().map(|r| safe_text(r, 120))
                })
            })
            .collect();

        available(
            "world",
            json!({
                "worker_count": total,
                "available_count": available_count,
                "workers": ranked(items, total)
            }),
        )
    }

    /// Configuration state — which providers/extensions are set up.
    ///
    /// Never returns a secret value, not even masked: only whether a key is
    /// present. Without this the agent could not answer "do I have Anthropic
    /// configured" without guessing or reading raw config into the chat.
    async fn observe_settings(&self) -> Value {
        let config = crate::config::Config::global();
        // Prove we can read config at all — a broken store must not look like
        // "no providers configured".
        if let Err(e) = config.all_values() {
            return unavailable(
                "settings",
                format!("could not read configuration store: {e}"),
            );
        }

        let default_provider = config.get_goose_provider().ok();
        let default_model = config.get_goose_model().ok();

        let mut providers_list = crate::providers::providers().await;
        // Order is not guaranteed by the registry, and the list below is
        // truncated to LIST_LIMIT — so without this the agent observing
        // `settings` twice in a row gets a different arbitrary five providers
        // each time, with no way to tell that from a real change. Sort by name
        // so the bounded page is reproducible.
        providers_list.sort_by(|(a, _), (b, _)| a.name.cmp(&b.name));
        let provider_total = providers_list.len();
        let mut configured_count = 0usize;
        let mut provider_items = Vec::new();
        for (metadata, _) in providers_list {
            let configured = match crate::providers::get_from_registry(&metadata.name).await {
                Ok(entry) => entry.inventory_configured(),
                Err(_) => false,
            };
            if configured {
                configured_count += 1;
            }
            // Only list configured providers in the bounded list — the full
            // catalog is huge and mostly "not set up"; totals stay authoritative.
            if !configured {
                continue;
            }
            if provider_items.len() >= LIST_LIMIT {
                continue;
            }
            let secret_keys: Vec<Value> = metadata
                .config_keys
                .iter()
                .filter(|k| k.secret)
                .map(|k| {
                    json!({
                        "name": safe_text(&k.name, 64),
                        "present": config_key_present(&k.name, true)
                        // NEVER include the value.
                    })
                })
                .collect();
            provider_items.push(json!({
                "name": safe_text(&metadata.name, 64),
                "display_name": safe_text(&metadata.display_name, 80),
                "configured": true,
                "is_default": default_provider.as_deref() == Some(metadata.name.as_str()),
                "secret_keys": secret_keys
            }));
        }

        let extensions = crate::config::get_all_extensions()
            .into_iter()
            .filter(|ext| {
                !crate::agents::extension_manager::is_hidden_extension(&ext.config.name())
            })
            .collect::<Vec<_>>();
        let extension_total = extensions.len();
        let enabled_count = extensions.iter().filter(|e| e.enabled).count();
        let extension_items: Vec<Value> = extensions
            .into_iter()
            .take(LIST_LIMIT)
            .map(|ext| {
                json!({
                    "name": safe_text(&ext.config.name(), 80),
                    "enabled": ext.enabled
                })
            })
            .collect();

        if configured_count == 0 && extension_total == 0 {
            return empty(
                "settings",
                "query succeeded; no providers configured and no extensions registered",
                json!({
                    "default_provider": default_provider.map(|s| safe_text(&s, 64)),
                    "default_model": default_model.map(|s| safe_text(&s, 80)),
                    "providers": ranked(Vec::new(), 0),
                    "extensions": ranked(Vec::new(), 0)
                }),
            );
        }

        available(
            "settings",
            json!({
                "default_provider": default_provider.map(|s| safe_text(&s, 64)),
                "default_model": default_model.map(|s| safe_text(&s, 80)),
                "providers_configured": configured_count,
                "providers_total": provider_total,
                "providers": ranked(provider_items, configured_count),
                "extensions_enabled": enabled_count,
                "extensions": ranked(extension_items, extension_total)
            }),
        )
    }

    async fn observe_overview(&self, pool: &Pool<Sqlite>) -> Value {
        let projects = projects::list_projects(pool, None).await;
        let goals = cards::list_active_goals(pool).await;
        let sessions = self.context.session_manager.count_session_activity().await;
        let briefings = briefings::try_unacknowledged_count(pool).await;
        let spend = app_views::read_spend_rows(pool).await;

        let mut partial = false;
        let mut count = |result: std::result::Result<usize, String>| match result {
            Ok(value) => json!({"status": "available", "count": value}),
            Err(error) => {
                partial = true;
                json!({"status": "unavailable", "count": null, "reason": safe_text(&error, 200)})
            }
        };
        let projects_view = count(projects.map(|v| v.len()));
        let goals_view = count(goals.map(|v| v.len()));
        let sessions_view = count(sessions.map_err(|e| e.to_string()));
        let briefings_view = count(
            briefings
                .map(|v| v.max(0) as usize)
                .map_err(|e| e.to_string()),
        );
        let finance_view = match (
            crate::finance_ledger::list_positions(pool).await,
            crate::finance_ledger::list_watchlist(pool).await,
            crate::finance_ledger::list_transactions(pool, 80).await,
        ) {
            (Ok(positions), Ok(watchlist), Ok(txns)) => {
                let open = positions.iter().filter(|p| p.exit_date.is_none()).count();
                let empty = positions.is_empty() && watchlist.is_empty() && txns.is_empty();
                json!({
                    "status": if empty { "empty" } else { "available" },
                    "open_positions": open,
                    "watchlist": watchlist.len(),
                    "household": txns.len(),
                    "rsi_threshold": crate::overbought::rsi_threshold(),
                    "desk": "The Financier",
                    "live_quotes": "query The Financier — do not invent",
                    "tomorrow_pick": "query The Financier — do not invent",
                })
            }
            (pos, watch, txns) => {
                partial = true;
                let reason = pos
                    .err()
                    .or_else(|| watch.err())
                    .or_else(|| txns.err())
                    .unwrap_or_else(|| "could not read finance ledger".into());
                json!({
                    "status": "unavailable",
                    "reason": safe_text(&reason, 200),
                    "desk": "The Financier",
                })
            }
        };

        let spend_view = match spend {
            Ok(rows) if rows.is_empty() => {
                json!({"status": "empty", "measured": false, "running_total_usd": null})
            }
            Ok(rows) => json!({
                "status": "available",
                "measured": true,
                "running_total_usd": rows.iter().map(|r| r.cost_usd).sum::<f64>()
            }),
            Err(error) => {
                partial = true;
                json!({
                    "status": "unavailable",
                    "measured": null,
                    "running_total_usd": null,
                    "reason": safe_text(&error.to_string(), 200)
                })
            }
        };

        json!({
            "surface": "overview",
            "status": if partial { "partial" } else { "available" },
            "queried": true,
            "data": {
                "projects": projects_view,
                "active_goals": goals_view,
                "sessions": sessions_view,
                "unread_briefings": briefings_view,
                "spend": spend_view,
                "finance": finance_view
            }
        })
    }

    /// `analytics_explain_change`: why did traffic move? See
    /// [`crate::analytics_explain`] for the method and the freshness rules.
    async fn handle_explain_change(
        &self,
        session_id: &str,
        arguments: Option<JsonObject>,
    ) -> std::result::Result<CallToolResult, String> {
        let args: crate::analytics_explain::ExplainChangeArgs = arguments
            .map(|obj| serde_json::from_value(Value::Object(obj)))
            .transpose()
            .map_err(|e| format!("Invalid arguments: {e}"))?
            .ok_or_else(|| "Missing arguments".to_string())?;
        if args.project.trim().is_empty() {
            return Err("Say which project: its name, slug, or id.".to_string());
        }
        let pool = self
            .context
            .session_manager
            .pool_clone()
            .await
            .map_err(|e| format!("Could not open the local app database: {e}"))?;
        let project = resolve_project(&pool, args.project.trim()).await?;
        // A pull wakes the site's database, so only an owner who is present in
        // chat or voice may trigger one; subagents, schedules and background
        // sessions read the cache. Unknown session: no pull.
        let may_pull = match self
            .context
            .session_manager
            .get_session(session_id, false)
            .await
        {
            Ok(session) => session.session_type.is_interactive(),
            Err(_) => false,
        };
        let ctx = crate::analytics_explain::ExplainContext {
            now: chrono::Utc::now(),
            instant: std::time::Instant::now(),
            tz: *chrono::Local::now().offset(),
            may_pull,
            service: crate::analytics_explain::global_drain_service(),
            gate: crate::analytics_explain::global_gate(),
            drain_wait: crate::analytics_explain::DRAIN_WAIT,
        };
        let text = crate::analytics_explain::explain_change(&pool, project, &args, &ctx).await?;
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    async fn handle_observe(
        &self,
        arguments: Option<JsonObject>,
    ) -> std::result::Result<CallToolResult, String> {
        let args: ObserveAppParams = arguments
            .map(|obj| serde_json::from_value(Value::Object(obj)))
            .transpose()
            .map_err(|e| format!("Invalid arguments: {e}"))?
            .ok_or_else(|| "Missing arguments".to_string())?;
        let surface = args.surface.trim().to_ascii_lowercase();
        let pool = self
            .context
            .session_manager
            .pool_clone()
            .await
            .map_err(|e| format!("Could not open the local app database: {e}"))?;

        let mut payload = match surface.as_str() {
            "analytics" => {
                self.observe_analytics(&pool, args.scope.as_deref(), args.window.as_deref())
                    .await
            }
            "projects" => self.observe_projects(&pool).await,
            "people" => self.observe_people(&pool).await,
            "meetings" => self.observe_meetings(&pool).await,
            "goals" => self.observe_board(&pool, args.scope.as_deref(), true).await,
            "cards" => {
                self.observe_board(&pool, args.scope.as_deref(), false)
                    .await
            }
            "spend" => self.observe_spend(&pool, args.scope.as_deref()).await,
            "sessions" => self.observe_sessions(args.window.as_deref()).await,
            "briefings" => self.observe_briefings(&pool).await,
            "grow" => self.observe_grow(&pool, args.scope.as_deref()).await,
            "finance" => self.observe_finance(&pool).await,
            "inbox" => self.observe_inbox(&pool).await,
            "decision_inbox" => self.observe_decision_inbox(&pool).await,
            "skills" => self.observe_skills(&pool).await,
            "automate" => self.observe_automate().await,
            "trace" => self.observe_trace(&pool).await,
            "brain" => self.observe_brain(&pool).await,
            "build" => self.observe_build().await,
            "world" => self.observe_world().await,
            "settings" => self.observe_settings().await,
            "overview" => self.observe_overview(&pool).await,
            _ => {
                return Err(format!(
                    "Unknown surface \"{}\". Use one of: {}.",
                    safe_text(&args.surface, 80),
                    OBSERVABLE_SURFACES.join(", ")
                ));
            }
        };
        redact_json(&mut payload);
        let text = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("Could not serialize app observation: {e}"))?;
        let mut result = CallToolResult::success(vec![Content::text(text)]);
        result.structured_content = Some(payload);
        Ok(result)
    }

    /// The tool definition for `analytics_explain_change`.
    pub(crate) fn explain_change_tool() -> Tool {
        let mut tool = Tool::new(
            "analytics_explain_change".to_string(),
            "Answer \"how is traffic on my project, and why did it change?\" in one call, \
             from the user's own first-party analytics on this machine. Use it for any question \
             about traffic, visitors, pageviews, signups or conversions, and for \"why did X drop\", \
             \"why is X up\" or \"what changed\". It refreshes stale data itself (a pull is \
             capped at once per 15 minutes per project, and only on a live owner turn), compares the \
             last 7 complete local days with the 7 before (and 28 with 28), says whether the change \
             is outside normal week-to-week variation or there is too little data to call it, \
             and reports the 14-day daily series, today so far against the same hours last week, \
             and the biggest movers by source (search engines, direct, \
             social, AI assistants, other sites, campaigns), site section, country and page, \
             and whether bots moved too. Humans only; bots are reported separately. Read-only; \
             about 1.5 KB of plain text, safe to read aloud. Do NOT say analytics are \
             unavailable or search memory for traffic notes before calling this. \
             `project` is a name, slug or id. `metric` is pageviews (default), visitors, or an \
             exact event name such as signup. It shows where traffic changed, not why; say so. \
             For plain totals or top pages over a \
             window use observe_app surface analytics instead."
                .to_string(),
            schema::<crate::analytics_explain::ExplainChangeArgs>(),
        );
        tool.annotations = Some(rmcp::model::ToolAnnotations::from_raw(
            Some("Explain a traffic change".to_string()),
            // Read-only: a pull only fills the local cache, nothing user-visible
            // changes. Open world: it can call the site's relay.
            Some(true),
            Some(false),
            Some(true),
            Some(true),
        ));
        tool
    }

    pub(crate) fn get_tools() -> Vec<Tool> {
        vec![Self::explain_change_tool(), Tool::new(
            "observe_app".to_string(),
            "Read aggregate state from the data behind the Permagent app. Call this directly \
             when asked about analytics, projects, people, meetings, goals/cards, spend, sessions, growth \
             actions you recommended, the Finance tab, agent briefings, the Downloads inbox, the Decision \
             Inbox, skills, scheduled automations, execution trace, brain memory health, \
             build coding sessions or browser bookmarks, world workers, settings \
             configuration, or what is happening overall. It does not require navigation and \
             never use get_page_snapshot for this job: browser snapshots describe a website, \
             not the Permagent app.\n\n\
             ANALYTICS IS THE USER'S OWN WEBSITE TRAFFIC, not Permagent usage stats. \
             Permagent self-hosts a first-party analytics collector, so THIS is the first \
             place to look for pageviews, visitors, referrers, UTM campaigns and custom \
             events for a project — check here before suggesting Google Analytics, \
             Plausible, Fathom or any other third-party tool, and before saying analytics \
             are unavailable. If a project returns no events, say the collector is not \
             installed for it rather than that the data does not exist.\n\n\
             surface: analytics | projects | people | meetings | goals | cards | spend | sessions | briefings | \
             grow | finance | inbox | decision_inbox | skills | automate | trace | brain | build | \
             world | settings | overview. `inbox` is the Downloads intake folder (files from \
             the in-app browser); `decision_inbox` is what is waiting on the user's approval. \
             `finance` is the Finance tab ledger (watchlist, notes, positions, household spend, \
             scanner status, RSI bar, tomorrow's pick or none — not live quotes and not an order). `overview` includes a \
             finance glance (counts only); live prices, tomorrow's pick, and writes go through The Financier. \
             `meetings` counts saved meetings and write-ups. Use list_meetings and get_meeting for details. \
             `people` is a five-entry preview with quiet-contact/follow-up summaries, never emails or phones. \
             For exact saved roles or profile fields, use read-only `search_people` then `get_person`; \
             if missing, discover them with `find_tools`, then enable the exact names. \
             To open a person, use `navigate_app` to People with state: { \"person\": \"<display name>\" }. \
             analytics and cards require \
             scope = project name, slug, or id; goals accepts an optional project scope; grow \
             requires a project scope. window supports 7d, 30d, 90d, 365d, or all. \
             The analytics surface returns window totals AND a per-day series (`daily`), so \
             answer day-level questions — which day dipped, whether a campaign spiked — from \
             that series rather than declining for lack of granularity. For \"why did traffic \
             drop or grow\", \"how is traffic\", visitors or signups, call \
             analytics_explain_change instead: it refreshes stale data and breaks the change \
             down by source, section and country in one step. \
             brain reports memory counts, recall health, and librarian schedule/phase — never \
             memory contents. build reports coding-session aggregates and browser bookmarks \
             (hosts only). world reports the worker roster and availability. settings reports \
             which providers/extensions are configured or enabled — never secret values, only \
             whether a key is present. \
             Results are privacy-redacted aggregates with lists capped at five and explicit \
             availability, empty, and truncation states."
                .to_string(),
            schema::<ObserveAppParams>(),
        )]
    }
}

#[async_trait]
impl McpClientTrait for AppPerceptionClient {
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> std::result::Result<ListToolsResult, Error> {
        Ok(ListToolsResult {
            tools: Self::get_tools(),
            next_cursor: None,
            meta: None,
        })
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        _cancel_token: CancellationToken,
    ) -> std::result::Result<CallToolResult, Error> {
        let result = match name {
            "observe_app" => self.handle_observe(arguments).await,
            "analytics_explain_change" => {
                self.handle_explain_change(&ctx.session_id, arguments).await
            }
            _ => Err(format!("Unknown tool: {name}")),
        };
        match result {
            Ok(result) => Ok(result),
            Err(error) => Ok(CallToolResult::error(vec![Content::text(format!(
                "Error: {error}"
            ))])),
        }
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn seed_memory_db(path: &std::path::Path, rows: &[(&str, &str, Option<&str>)]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (
                id TEXT PRIMARY KEY,
                key TEXT NOT NULL,
                content TEXT NOT NULL,
                description TEXT,
                source TEXT,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );",
        )
        .unwrap();
        for (i, (key, content, source)) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO memories (id, key, content, source, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    format!("m{i}"),
                    key,
                    content,
                    source,
                    format!("2026-08-0{}T12:00:00Z", (i % 9) + 1)
                ],
            )
            .unwrap();
        }
    }

    fn test_client(data_dir: PathBuf) -> AppPerceptionClient {
        let context = PlatformExtensionContext {
            extension_manager: None,
            session_manager: Arc::new(crate::session::SessionManager::new(data_dir)),
            session: None,
        };
        AppPerceptionClient::new(context).unwrap()
    }

    async fn observe(client: &AppPerceptionClient, surface: &str) -> Value {
        let arguments = json!({ "surface": surface }).as_object().unwrap().clone();
        let result = client
            .call_tool(
                &ToolCallContext::new("test".to_string(), None, None),
                "observe_app",
                Some(arguments),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(!result.is_error.unwrap_or(false));
        result
            .structured_content
            .expect("observe_app must return structured JSON")
    }

    async fn memory_pool() -> Pool<Sqlite> {
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap()
    }

    #[test]
    fn parses_only_bounded_windows() {
        assert_eq!(parse_window(Some("30d"), 7).unwrap().1, "30d");
        assert_eq!(parse_window(Some("all"), 7).unwrap().1, "all");
        assert!(parse_window(Some("2020-01-01..2030-01-01"), 7).is_err());
    }

    #[test]
    fn final_redaction_catches_free_text_and_join_ids() {
        let mut value = json!({
            "summary": "email me at a@example.com from /Users/alice/work",
            "accidental_id": "550e8400-e29b-41d4-a716-446655440000"
        });
        redact_json(&mut value);
        let encoded = value.to_string();
        assert!(!encoded.contains("a@example.com"));
        assert!(!encoded.contains("/Users/alice"));
        assert!(!encoded.contains("550e8400"));
    }

    #[test]
    fn list_caps_are_explicit() {
        let value = ranked((0..LIST_LIMIT).map(Value::from).collect(), 54);
        assert_eq!(value["limit"], LIST_LIMIT);
        assert_eq!(value["total"], 54);
        assert_eq!(value["truncated"], true);
    }

    #[tokio::test]
    async fn observe_finance_reads_the_ledger_and_missing_schema_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        assert_eq!(client.observe_finance(&pool).await["status"], "unavailable");

        crate::session::spectral_schema::apply_finance_ledger_schema(&pool)
            .await
            .unwrap();
        crate::session::spectral_schema::apply_finance_spend_schema(&pool)
            .await
            .unwrap();
        let empty = client.observe_finance(&pool).await;
        assert_eq!(empty["status"], "empty");
        assert_eq!(empty["data"]["open_positions"], 0);
        assert_eq!(empty["data"]["watchlist"]["total"], 0);

        crate::finance_ledger::add_watchlist(&pool, "SHOP", None, None)
            .await
            .unwrap();
        let payload = client.observe_finance(&pool).await;
        assert_eq!(payload["status"], "available");
        assert_eq!(payload["data"]["watchlist"]["total"], 1);
        assert_eq!(payload["data"]["watchlist"]["items"][0]["symbol"], "SHOP");
        let encoded = payload.to_string();
        assert!(!encoded.contains("place an order"));
    }

    #[tokio::test]
    async fn observe_overview_includes_a_finance_glance_for_the_orchestrator() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        let missing = client.observe_overview(&pool).await;
        assert_eq!(missing["data"]["finance"]["status"], "unavailable");
        assert_eq!(missing["data"]["finance"]["desk"], "The Financier");

        crate::session::spectral_schema::apply_finance_ledger_schema(&pool)
            .await
            .unwrap();
        crate::session::spectral_schema::apply_finance_spend_schema(&pool)
            .await
            .unwrap();
        crate::finance_ledger::add_watchlist(&pool, "SHOP", None, None)
            .await
            .unwrap();
        let glance = client.observe_overview(&pool).await;
        assert_eq!(glance["data"]["finance"]["status"], "available");
        assert_eq!(glance["data"]["finance"]["watchlist"], 1);
        assert_eq!(glance["data"]["finance"]["desk"], "The Financier");
        assert!(
            glance["data"]["finance"]["live_quotes"]
                .as_str()
                .unwrap()
                .contains("Financier"),
            "{glance}"
        );
    }

    #[tokio::test]
    async fn decision_inbox_is_bounded_and_missing_schema_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        assert_eq!(
            client.observe_decision_inbox(&pool).await["status"],
            "unavailable"
        );
        // `staged_answer_json` is last because the real schema adds it by
        // ALTER TABLE (6906df17); the positional INSERT below matches.
        sqlx::query("CREATE TABLE decisions (id TEXT, kind TEXT, goal_id TEXT, project_id TEXT, tier INTEGER, headline TEXT, detail TEXT, payload_json TEXT, rank REAL, status TEXT, answer TEXT, answer_note TEXT, answer_choice_id TEXT, answer_input TEXT, acted_by TEXT, created_at TEXT, resolved_at TEXT, staged_answer_json TEXT)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE cards (id TEXT, title TEXT, project_id TEXT, card_type TEXT, column_id TEXT, archived_at TEXT, metadata_json TEXT)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE board_columns (id TEXT, state_binding TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        for i in 0..(LIST_LIMIT + 1) {
            sqlx::query("INSERT INTO decisions VALUES (?, 'choice', NULL, NULL, 1, ?, 'private detail', '{}', 1, 'open', NULL, NULL, NULL, NULL, NULL, '2026-08-14T00:00:00Z', NULL, NULL)")
                .bind(format!("d{i}")).bind(format!("Decision {i}"))
                .execute(&pool).await.unwrap();
        }
        let value = client.observe_decision_inbox(&pool).await;
        assert_eq!(value["surface"], "decision_inbox");
        assert_eq!(value["data"]["decisions"]["returned"], LIST_LIMIT);
        assert_eq!(value["data"]["decisions"]["truncated"], true);
        assert!(!value.to_string().contains("private detail"));
    }

    #[tokio::test]
    async fn inbox_is_bounded_and_missing_schema_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        assert_eq!(client.observe_inbox(&pool).await["status"], "unavailable");
        sqlx::query(
            "CREATE TABLE inbox_files (id TEXT, filename TEXT, original_url TEXT, \
             content_type TEXT, size_bytes INTEGER, disk_path TEXT, status TEXT, \
             project_id TEXT, created_at TEXT)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let secret_disk_path = "/tmp/secret-inbox-disk-path-p1-11";
        for i in 0..(LIST_LIMIT + 1) {
            sqlx::query("INSERT INTO inbox_files VALUES (?, ?, ?, ?, ?, ?, ?, NULL, ?)")
                .bind(format!("f{i}"))
                .bind(format!("file-{i}.txt"))
                .bind("https://example.com/file")
                .bind("text/plain")
                .bind(10i64)
                .bind(secret_disk_path)
                .bind("received")
                .bind(format!("2026-08-14T00:00:{i:02}Z"))
                .execute(&pool)
                .await
                .unwrap();
        }
        let value = client.observe_inbox(&pool).await;
        assert_eq!(value["status"], "available");
        assert_eq!(value["surface"], "inbox");
        assert_eq!(value["data"]["files"]["returned"], LIST_LIMIT);
        assert_eq!(value["data"]["files"]["truncated"], true);
        assert!(!value.to_string().contains(secret_disk_path));
    }

    /// #5: `observe_inbox` used to say a file was "routed" with no way to say
    /// WHERE — the agent could see the status flip but not name the project.
    ///
    /// FAILS BEFORE: the mapped item has no `project_id` key at all (absent,
    /// not null), since the field did not exist.
    #[tokio::test]
    async fn observe_inbox_reports_the_project_a_file_was_routed_to() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();

        let project = crate::projects::create_project(
            &pool,
            crate::projects::CreateProject {
                name: "Routed".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        crate::inbox::insert_inbox_file(
            &pool,
            &crate::inbox::NewInboxFile {
                filename: "brief.pdf".to_string(),
                disk_path: "brief.pdf".to_string(),
                project_id: Some(project.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let value = client.observe_inbox(&pool).await;
        assert_eq!(value["status"], "available");
        assert_eq!(
            value["data"]["files"]["items"][0]["project_id"],
            project.id.as_str()
        );
    }

    /// #5 (documents_count): `observe_projects` said nothing about a
    /// project's document count — a project with real documents attached
    /// looked identical, from the agent's own eyes, to one with none.
    ///
    /// FAILS BEFORE: the mapped item has no `documents_count` key.
    #[tokio::test]
    async fn observe_projects_reports_documents_count() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();

        let project = crate::projects::create_project(
            &pool,
            crate::projects::CreateProject {
                name: "Docs Aware".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        crate::project_documents::insert_document(
            &pool,
            "doc-1",
            &project.id,
            "brief.pdf",
            "application/pdf",
            100,
            "/tmp/doc-1",
        )
        .await
        .unwrap();
        crate::project_documents::insert_document(
            &pool,
            "doc-2",
            &project.id,
            "deck.pdf",
            "application/pdf",
            200,
            "/tmp/doc-2",
        )
        .await
        .unwrap();

        let value = client.observe_projects(&pool).await;
        assert_eq!(value["status"], "available");
        let items = value["data"]["projects"]["items"].as_array().unwrap();
        let entry = items
            .iter()
            .find(|p| p["name"] == "Docs Aware")
            .expect("the project must be in the observed list");
        assert_eq!(entry["documents_count"], 2);
    }

    #[tokio::test]
    async fn grow_outcomes_query_failure_is_unavailable_not_empty_judged() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO projects (id, user_id, slug, name) \
             VALUES ('p1', 'default', 'grow-proj', 'Grow Proj')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO growth_actions \
             (id, project_id, fingerprint, title, recommendation, status, created_at) \
             VALUES ('a1', 'p1', 'fp1', 'Try FAQ', 'Add FAQ schema', 'suggested', \
             '2026-08-14T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO growth_action_outcomes \
             (action_id, window_days, before_json, after_json, delta_pct, verdict, \
              rationale, confounders, judged_at) \
             VALUES ('a1', 7, '{}', '{}', 1.5, 'lifted', 'traffic up', NULL, \
             '2026-08-14T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let ok = client.observe_grow(&pool, Some("Grow Proj")).await;
        assert_eq!(ok["status"], "available");
        assert_eq!(ok["data"]["project"], "Grow Proj");
        assert_eq!(ok["data"]["totalActions"], 1);
        assert!(ok["data"]["recent"].is_array());
        assert!(ok.get("totalActions").is_none());

        sqlx::query("DROP TABLE growth_action_outcomes")
            .execute(&pool)
            .await
            .unwrap();
        let bad = client.observe_grow(&pool, Some("Grow Proj")).await;
        assert_eq!(bad["status"], "unavailable");
        assert_eq!(bad["surface"], "grow");
        assert!(!bad.to_string().contains("\"judged\":[]"));
    }

    #[tokio::test]
    async fn skills_are_bounded_and_missing_schema_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        assert_eq!(client.observe_skills(&pool).await["status"], "unavailable");
        sqlx::query("CREATE TABLE skills (id TEXT, user_id TEXT, name TEXT, description TEXT, trigger_value TEXT, status TEXT, created_at TEXT)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE skill_triggers (id TEXT, skill_id TEXT, last_triggered_at TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE skill_executions (id TEXT, skill_id TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE repetition_candidates (tool_used TEXT, argument_shape_hash TEXT, occurrence_count INTEGER, latest_description TEXT, user_id TEXT)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE skill_dismissals (user_id TEXT, argument_shape_hash TEXT, tool_used TEXT, dismissed_at TEXT)").execute(&pool).await.unwrap();
        // S1 (2026-10-19): proposals are counted per user turn, so the shared
        // query also reads tasks.session_id / description and the messages table.
        sqlx::query("CREATE TABLE tasks (id TEXT, user_id TEXT, session_id TEXT, tool_used TEXT, argument_shape_hash TEXT, description TEXT, status TEXT, completed_at TEXT)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE messages (message_id TEXT, session_id TEXT, role TEXT, content_json TEXT, created_timestamp INTEGER, metadata_json TEXT)").execute(&pool).await.unwrap();
        for i in 0..(LIST_LIMIT + 1) {
            sqlx::query("INSERT INTO skills VALUES (?, 'default', ?, 'aggregate only', '{}', 'active', '2026-08-14T00:00:00Z')")
                .bind(format!("s{i}")).bind(format!("Skill {i}"))
                .execute(&pool).await.unwrap();
        }
        let value = client.observe_skills(&pool).await;
        assert_eq!(value["data"]["saved"]["returned"], LIST_LIMIT);
        assert_eq!(value["data"]["saved"]["truncated"], true);
    }

    #[tokio::test]
    async fn meeting_counts_distinguish_missing_storage_from_empty_and_never_include_text() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        assert_eq!(
            client.observe_meetings(&pool).await["status"],
            "unavailable"
        );
        sqlx::query("CREATE TABLE meetings (summary_markdown TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(client.observe_meetings(&pool).await["status"], "empty");
        sqlx::query("INSERT INTO meetings VALUES (NULL), (''), ('private text')")
            .execute(&pool)
            .await
            .unwrap();
        let result = client.observe_meetings(&pool).await;
        assert_eq!(result["data"], json!({"saved": 3, "with_summary": 1}));
        assert!(!result.to_string().contains("private text"));
    }

    #[tokio::test]
    async fn people_surface_is_bounded_and_omits_contact_details() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        assert_eq!(client.observe_people(&pool).await["status"], "empty");

        for i in 0..(LIST_LIMIT + 1) {
            crate::people::upsert_person(
                &pool,
                &format!("person:ada-{i}"),
                &format!("Ada {i}"),
                &crate::people::PersonAttrs {
                    email: Some("ada@example.com".into()),
                    company: Some("Analytical Engines".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        let value = client.observe_people(&pool).await;
        assert_eq!(value["status"], "available");
        assert_eq!(value["data"]["people"]["returned"], LIST_LIMIT);
        assert_eq!(value["data"]["people"]["truncated"], true);
        let encoded = value.to_string();
        assert!(
            !encoded.contains("ada@example.com"),
            "observe_app people must not leak emails: {encoded}"
        );
        assert!(
            !encoded.contains("entity_uuid"),
            "observe_app people must not return join ids the redactor would blank: {encoded}"
        );
    }

    #[tokio::test]
    async fn people_surface_reports_role_and_company_stored_on_the_graph() {
        use spectral::ingest::FieldSource;
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        // Same shape POST /api/people leaves behind: identity row with empty
        // columns, role/company only as graph entity fields.
        let canonical = "person:maya-chen";
        let person = crate::people::upsert_person(
            &pool,
            canonical,
            "Maya Chen",
            &crate::people::PersonAttrs::default(),
        )
        .await
        .unwrap();
        let hex = crate::identity::canonical::graph_entity_id_hex("person", "Maya Chen");
        sqlx::query("UPDATE people SET graph_entity_id=? WHERE entity_uuid=?")
            .bind(&hex)
            .bind(&person.entity_uuid)
            .execute(&pool)
            .await
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let ontology = temp.path().join("ontology.toml");
        std::fs::write(
            &ontology,
            include_str!("../../../tests/fixtures/ontology.sample.toml"),
        )
        .unwrap();
        let data_dir = temp.path().join("brain");
        let brain = tokio::task::spawn_blocking(move || {
            spectral::Brain::builder()
                .data_dir(data_dir)
                .ontology_path(&ontology)
                .device_id(spectral::DeviceId::from_descriptor("people-observe-test"))
                .build()
                .unwrap()
        })
        .await
        .unwrap();
        let brain = crate::brain_handle::SafeBrain::new(brain);
        let eid: spectral::core::entity_id::EntityId = hex.parse().unwrap();
        for (name, value) in [("role", "Head of Product"), ("company", "Northstar Studio")] {
            brain
                .set_entity_field(eid, name, value, FieldSource::Manual, None)
                .await
                .unwrap();
        }
        let value = client.observe_people_with(&pool, Some(&brain)).await;
        let item = &value["data"]["people"]["items"][0];
        assert_eq!(item["role"], "Head of Product", "{value}");
        assert_eq!(item["company"], "Northstar Studio", "{value}");
        let without = client.observe_people_with(&pool, None).await;
        assert!(without["data"]["people"]["items"][0]["role"].is_null());
    }

    #[tokio::test]
    async fn automate_is_bounded_and_unreadable_store_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schedule.json");
        tokio::fs::write(&path, "not json").await.unwrap();
        assert_eq!(
            AppPerceptionClient::observe_automate_path(&path).await["status"],
            "unavailable"
        );
        let jobs: Vec<scheduler::ScheduledJob> = (0..(LIST_LIMIT + 1))
            .map(|i| scheduler::ScheduledJob {
                id: format!("Job {i}"),
                cron: "0 * * * * *".to_string(),
                last_status: Some(if i == 0 {
                    scheduler::ScheduleRunStatus::Missed
                } else {
                    scheduler::ScheduleRunStatus::Ok
                }),
                ..Default::default()
            })
            .collect();
        tokio::fs::write(&path, serde_json::to_vec(&jobs).unwrap())
            .await
            .unwrap();
        let value = AppPerceptionClient::observe_automate_path(&path).await;
        assert_eq!(value["data"]["jobs"]["returned"], LIST_LIMIT);
        assert_eq!(value["data"]["jobs"]["truncated"], true);
        assert_eq!(value["data"]["missed"], 1);
    }

    #[tokio::test]
    async fn trace_is_bounded_and_missing_schema_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path().to_path_buf());
        let pool = memory_pool().await;
        assert_eq!(client.observe_trace(&pool).await["status"], "unavailable");
        sqlx::query("CREATE TABLE activity_journal (id TEXT, ts TEXT, kind TEXT, actor TEXT, title TEXT, detail TEXT, ref_kind TEXT, ref_id TEXT)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE cards (id TEXT, project_id TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        for i in 0..(LIST_LIMIT + 1) {
            sqlx::query("INSERT INTO activity_journal VALUES (?, ?, 'task_failed', 'henry', ?, 'private trace detail', NULL, NULL)")
                .bind(format!("a{i}")).bind(format!("2026-08-14T00:00:0{i}Z")).bind(format!("Activity {i}"))
                .execute(&pool).await.unwrap();
        }
        let value = client.observe_trace(&pool).await;
        assert_eq!(value["data"]["activity"]["returned"], LIST_LIMIT);
        assert_eq!(value["data"]["activity"]["truncated"], true);
        assert!(!value.to_string().contains("private trace detail"));
    }

    #[test]
    fn missing_brain_db_is_unavailable_not_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.as_str()))]);
        let err = open_brain_db_readonly().unwrap_err();
        assert!(
            err.contains("not available"),
            "missing DB must not look like an empty Brain: {err}"
        );
    }

    #[test]
    fn memory_counts_are_aggregates_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.as_str()))]);
        let db = brain_db_path();
        seed_memory_db(
            &db,
            &[
                ("k1", "SECRET memory body one", Some("chat")),
                ("k2", "SECRET memory body two", Some("chat")),
                ("k3", "SECRET memory body three", None),
            ],
        );
        // Mark one described.
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "UPDATE memories SET description = 'a short card' WHERE key = 'k1'",
                [],
            )
            .unwrap();
        }
        let conn = open_brain_db_readonly().unwrap();
        let (total, described) = query_memory_counts(&conn).unwrap();
        assert_eq!(total, 3);
        assert_eq!(described, 1);
        // The helper must never return contents — only counts.
        let encoded = format!("{total}:{described}");
        assert!(!encoded.contains("SECRET"));
    }

    #[tokio::test]
    async fn observe_brain_degrades_when_memory_db_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.as_str()))]);
        let client = test_client(tmp.path().to_path_buf());
        let payload = observe(&client, "brain").await;
        assert_eq!(payload["surface"], "brain");
        assert_eq!(payload["queried"], true);
        // Missing DB is unavailable for memories — not an empty Brain.
        assert_eq!(payload["data"]["memories"]["status"], "unavailable");
        assert!(payload["data"]["memories"]["reason"].as_str().is_some());
        // Librarian phase is always local; still present.
        assert!(payload["data"]["librarian"]["phase"].is_string());
        let encoded = payload.to_string();
        assert!(!encoded.contains("content"));
        assert_ne!(payload["data"]["memories"]["status"], "empty");
    }

    #[tokio::test]
    async fn observe_brain_bounds_and_hides_memory_bodies() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.as_str()))]);
        seed_memory_db(
            &brain_db_path(),
            &[("k1", "PRIVATE body must never appear", Some("chat"))],
        );
        let client = test_client(tmp.path().to_path_buf());
        let payload = observe(&client, "brain").await;
        assert_eq!(payload["data"]["memories"]["status"], "available");
        assert_eq!(payload["data"]["memories"]["total"], 1);
        let encoded = payload.to_string();
        assert!(
            !encoded.contains("PRIVATE body"),
            "brain aspect must never dump memory contents: {encoded}"
        );
    }

    #[tokio::test]
    async fn observe_build_degrades_when_memory_db_missing_and_bounds_browser() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.as_str()))]);
        // Browser state present; brain DB absent → partial, not empty-as-broken.
        let bookmarks = json!({
            "bookmarks": (0..8).map(|i| json!({
                "url": format!("https://example{i}.com/path"),
                "title": format!("Bookmark {i}"),
                "createdAt": "2026-08-01T00:00:00Z"
            })).collect::<Vec<_>>()
        });
        std::fs::write(
            tmp.path().join("browser_bookmarks.json"),
            serde_json::to_string(&bookmarks).unwrap(),
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("browser_tab_sets.json"),
            r#"{"tabSets":[]}"#,
        )
        .unwrap();

        let client = test_client(tmp.path().to_path_buf());
        let payload = observe(&client, "build").await;
        assert_eq!(payload["surface"], "build");
        assert_eq!(payload["data"]["coding_sessions"]["status"], "unavailable");
        assert_eq!(payload["data"]["browser"]["status"], "available");
        assert_eq!(payload["data"]["browser"]["bookmarks"]["truncated"], true);
        assert_eq!(
            payload["data"]["browser"]["bookmarks"]["returned"],
            LIST_LIMIT
        );
        assert_eq!(payload["data"]["browser"]["bookmarks"]["total"], 8);
        // Host only — no full URLs in the aggregate.
        let encoded = payload.to_string();
        assert!(!encoded.contains("/path"));
        assert!(encoded.contains("example0.com") || encoded.contains("example"));
    }

    #[tokio::test]
    async fn observe_build_reports_empty_coding_sessions_honestly() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.as_str()))]);
        seed_memory_db(
            &brain_db_path(),
            &[("other-key", "not a coding session", None)],
        );
        let client = test_client(tmp.path().to_path_buf());
        let payload = observe(&client, "build").await;
        assert_eq!(payload["data"]["coding_sessions"]["status"], "empty");
        assert_eq!(payload["data"]["coding_sessions"]["sessions"]["total"], 0);
        // Empty is not unavailable.
        assert_ne!(payload["data"]["coding_sessions"]["status"], "unavailable");
    }

    #[tokio::test]
    async fn observe_build_exposes_live_harness_state_without_prompt_body_or_ids() {
        use crate::agents::platform_extensions::terminal_supervision as runs;

        let run_id = format!("run-private-{}", uuid::Uuid::new_v4());
        let session_id = format!("session-private-{}", uuid::Uuid::new_v4());
        runs::update_harness_run(runs::HarnessRunUpdate {
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            project: "permagent-runtime".to_string(),
            prompt_title: "Add structured run state".to_string(),
            prompt_digest: "digest-only".to_string(),
            task_version: Some("dag-1/v1".to_string()),
            envelope_id: Some("coding-harness/v1/test".to_string()),
            prompt_context: Some("Plan a Council DAG across the server and iOS app.".to_string()),
            dag_nodes: vec!["implement".to_string()],
            dependencies: Vec::new(),
            active_node: Some("implement".to_string()),
            worker: Some("permagent".to_string()),
            provider: Some("local".to_string()),
            model: Some("test-model".to_string()),
            billing_class: Some("local".to_string()),
            tier: None,
            routing_reason: Some("test".to_string()),
            status: runs::HarnessRunStatus::Running,
            declared_verification: None,
            last_verification: None,
            verification_attempts: Some(0),
            verification_verdict: None,
            pending_gate: None,
            retry_count: None,
            tool_calls: None,
            gate_attempts: None,
            evidence: None,
            result: None,
            parent_run_id: None,
            parent_session_id: None,
        })
        .unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.as_str()))]);
        seed_memory_db(&brain_db_path(), &[("other", "safe", None)]);
        let payload = observe(&test_client(tmp.path().to_path_buf()), "build").await;
        let live = &payload["data"]["live_harness_runs"];
        assert_eq!(live["status"], "available");
        assert_eq!(live["runs"]["items"][0]["active_node"], "implement");
        let encoded = live.to_string();
        assert!(!encoded.contains(&run_id));
        assert!(!encoded.contains(&session_id));
        assert!(encoded.contains("Plan a Council DAG"));
        assert_eq!(
            live["runs"]["items"][0]["council_recommendation"]["recommended"],
            true
        );
        runs::remove_harness_run(&run_id);
    }

    #[tokio::test]
    async fn observe_world_returns_bounded_worker_roster() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.as_str()))]);
        // No agent.yaml → default roster is merged in; still a real aggregate.
        let client = test_client(tmp.path().to_path_buf());
        let payload = observe(&client, "world").await;
        assert_eq!(payload["surface"], "world");
        assert_eq!(payload["status"], "available");
        assert!(payload["data"]["worker_count"].as_u64().unwrap() > 0);
        let workers = &payload["data"]["workers"];
        assert!(workers["returned"].as_u64().unwrap() <= LIST_LIMIT as u64);
        assert_eq!(workers["limit"], LIST_LIMIT);
        if workers["total"].as_u64().unwrap() > LIST_LIMIT as u64 {
            assert_eq!(workers["truncated"], true);
        }
        // No secret-looking fields.
        let encoded = payload.to_string();
        assert!(!encoded.contains("api_key"));
        assert!(!encoded.contains("API_KEY"));
    }

    /// Config is pinned file-backed by the test-binary ctor
    /// (`pin_config_to_temp_root_for_tests`), so this runs headless and never
    /// touches the system keyring. Seeds a fake key through the env fallback
    /// that `Config::get_secret` / `config_key_present` consult, and asserts the
    /// value never appears in the payload.
    #[tokio::test]
    async fn observe_settings_never_emits_secret_values() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string();
        let _env = env_lock::lock_env([
            ("PERMAGENT_PATH_ROOT", Some(root.as_str())),
            ("OPENAI_API_KEY", Some("sk-not-a-real-key-p2-20")),
        ]);
        let client = test_client(tmp.path().to_path_buf());
        let payload = observe(&client, "settings").await;
        assert_eq!(payload["surface"], "settings");
        assert!(payload["queried"].as_bool().unwrap());
        // Status is available or empty — never a fabricated secret dump.
        assert!(
            matches!(
                payload["status"].as_str(),
                Some("available") | Some("empty") | Some("unavailable")
            ),
            "unexpected status: {}",
            payload["status"]
        );
        let encoded = payload.to_string();
        // Secret *names* may appear; values must not. A sk- style token is a
        // value leak; a present:bool is fine.
        assert!(!encoded.contains("sk-not-a-real-key-p2-20"));
        assert!(!encoded.contains("sk-"));
        assert!(!encoded.contains("\"value\""));
        assert!(
            payload["data"]["providers_configured"].as_u64().unwrap() > 0,
            "no provider read as configured, so nothing below inspected a real \
             settings payload: {payload}"
        );
        let providers = payload["data"]["providers"]["items"]
            .as_array()
            .expect("settings must render a providers list");
        assert!(
            !providers.is_empty() && providers.len() <= LIST_LIMIT,
            "providers page must be non-empty and bounded: {payload}"
        );
        for p in providers {
            // Every listed provider must carry the secret_keys *shape*, whether
            // or not it has any keys. That is the field a value could leak
            // through, so its absence would make the checks below vacuous.
            let keys = p["secret_keys"]
                .as_array()
                .unwrap_or_else(|| panic!("provider {} has no secret_keys array", p["name"]));
            for k in keys {
                assert!(k.get("value").is_none(), "a key entry carried a value");
                assert!(k["present"].is_boolean());
            }
        }
        // No assertion here about the seeded provider specifically. Which
        // providers reach this page depends on which CLIs are installed on the
        // host, and the page is capped at LIST_LIMIT — on a dev machine the
        // configured-by-binary providers (claude-code, cursor-agent, gemini-cli,
        // local, ollama) sort ahead of `openai` and fill it. An earlier form
        // asserted a key-bearing entry was observed and failed roughly one run
        // in four for exactly that reason: it was testing provider ordering, not
        // the guarantee it names. The guarantee — the seeded value never appears
        // — is checked unconditionally against the whole payload above.
    }

    /// Reproducible acceptance harness for a copied production database.
    ///
    /// Run with:
    /// `PERMAGENT_ACCEPTANCE_DB_DIR=/path/to/copy cargo test -p permagent
    /// copied_database_tool_acceptance -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "requires PERMAGENT_ACCEPTANCE_DB_DIR containing a copied permagent.db"]
    async fn copied_database_tool_acceptance() {
        let data_dir = PathBuf::from(
            std::env::var("PERMAGENT_ACCEPTANCE_DB_DIR")
                .expect("PERMAGENT_ACCEPTANCE_DB_DIR must point at the copied DB directory"),
        );
        let context = PlatformExtensionContext {
            extension_manager: None,
            session_manager: std::sync::Arc::new(crate::session::SessionManager::new(data_dir)),
            session: None,
        };
        let client = AppPerceptionClient::new(context).unwrap();
        let arguments = json!({
            "surface": "analytics",
            "scope": "Grocery Savers",
            "window": "all"
        })
        .as_object()
        .unwrap()
        .clone();
        let result = client
            .call_tool(
                &ToolCallContext::new("acceptance".to_string(), None, None),
                "observe_app",
                Some(arguments),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(!result.is_error.unwrap_or(false));
        let payload = result
            .structured_content
            .expect("observe_app must return structured JSON");
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
        assert_eq!(payload["status"], "available");
        assert_eq!(payload["data"]["project"], "Grocery Savers");
        assert!(payload["data"]["unique_visitors"].is_number());
        assert!(payload["data"]["pageviews"].is_number());
        assert!(payload["data"]["events"].is_number());
        assert!(payload["data"]["bots"].is_number());
    }
}
