//! Backend surface for Settings → Agents.
//!
//! The roster keeps background workers, dispatch personas, and capabilities in
//! separate populations because combining them would imply dispatchability and
//! liveness that those populations do not share.

use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use permagent::agent_health::{
    self, HealthRow, HealthView, LiveFacts, MEETING_WRITEUPS_ID, PIPELINES,
};
use permagent::agents::extension::ExtensionConfig;
use permagent::agents::platform_extensions::{
    RequiredSecretDef, SecretImpact, PLATFORM_EXTENSIONS,
};
use permagent::agents::self_knowledge::{
    self, worker_live_state_for, FeatureDescriptor, FeatureFlags, StateSource, WORKER_DESCRIPTORS,
};
use permagent::config::agent_identity::{self, WorkerPersona};
use permagent::config::extensions::{get_extensions_map, name_to_key};
use permagent::config::worker_probe;
use permagent::config::{extension_is_grantable, Config};
use permagent::{activity_journal, cards, decisions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::HashMap;
use std::sync::Arc;

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;
const MAX_GRANTS: usize = 100;
const MAX_SECRETS: usize = 100;
const MAX_REQUIRED_SECRETS: usize = 100;

type ApiResult<T> = Result<Json<T>, ApiError>;

#[derive(Debug)]
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

#[derive(Serialize, Clone)]
#[serde(tag = "status", rename_all = "snake_case")]
enum LiveState {
    Ok { value: String },
    NotQueryable,
    Unavailable { reason: String },
}

/// The one boolean config key that switches this agent on.
///
/// Serialised on BOTH a worker row and a dispatch persona because a gated agent
/// appears as either — the Guard is both — and a page that shows the agent
/// without its switch is what sent a product owner hunting through five panes.
///
/// `None` serialises as `null` and is NEVER omitted: a client must be able to
/// tell "this agent has no switch" from "the switch is off".
///
/// There is deliberately no write route for it here. The switch is written with
/// the existing `POST /config/upsert`, the same call Settings → Features makes,
/// so a second key for the same flag cannot come into existence.
#[derive(Serialize, Clone)]
struct Gate {
    config_key: &'static str,
    enabled: bool,
}

fn gate_for(descriptor_id: &str, flags: FeatureFlags) -> Option<Gate> {
    self_knowledge::worker_gate(descriptor_id).map(|gate| Gate {
        config_key: gate.key,
        enabled: gate.is_on(flags),
    })
}

#[derive(Serialize, Clone)]
struct BackgroundWorker {
    id: String,
    display_name: String,
    /// One plain sentence, what this does FOR THE USER — the roster's default
    /// line. `what_it_does`/`why_it_matters` below are the full engineering
    /// prose (crate names, config keys, guardrail internals) that used to be
    /// the ONLY text on this row; they now live behind the UI's "Details"
    /// disclosure. See `worker_summary` for the curated table this is drawn
    /// from (dagK settings pass, ST1 round 2 — ruling 2026-09-25, 1440px
    /// review: "the real daemon returns long engineering paragraphs").
    summary: String,
    what_it_does: String,
    why_it_matters: String,
    state_source: &'static str,
    live_state: LiveState,
    dispatchable: bool,
    gate: Option<Gate>,
    /// Whether this agent is actually working: last success, last attempt,
    /// last error class, failure streak, expected cadence and a derived state.
    /// Flattened onto the row; absent only where no health read was made (the
    /// pure builders the tests drive), never from the roster handler.
    #[serde(flatten)]
    health: Option<HealthView>,
}

/// A hand-written, plain-language one-sentence summary per worker id — what it
/// does for the user, no crate names, no config keys, no internal guardrail
/// mechanics. `what_it_does`/`why_it_matters` on [`FeatureDescriptor`] are
/// written for the AGENT'S system prompt (precise, exhaustive, full of the
/// mechanism the agent must respect); they were never meant to be the only
/// sentence a human reads before deciding whether a row is theirs.
///
/// A worker id with no entry here falls back to the first sentence of its
/// `what_it_does` (still better than the whole paragraph) — see
/// `every_worker_summary_is_short_and_present` for the length floor that
/// fallback is held to, and `every_current_worker_has_a_curated_summary` for
/// why it should not be relied on for today's roster.
fn worker_summary_table(id: &str) -> Option<&'static str> {
    // Matched against the descriptors' own id constants (not string literals
    // duplicated a second time) so a renamed descriptor id fails to compile
    // here instead of silently falling through to the generic fallback.
    if id == permagent::playbook::PLAYBOOK_FEATURE_ID {
        return Some("Learns how you tend to decide, from your past decisions.");
    }
    if id == permagent::strix::STRIX_FEATURE_ID {
        return Some("Scans your own projects for security flaws.");
    }
    Some(match id {
        "scheduler" => "Runs your recurring automations and reminders on schedule.",
        "librarian" => "Writes searchable descriptions for new memories overnight.",
        "git_steward" => {
            "Keeps your repos tidy — commit messages, PR descriptions, stale branches."
        }
        "initiative" => "Notices commands you repeat and offers to automate them.",
        "watcher" => {
            "Posts grounded project insights and sends occasional reminders about unfinished work."
        }
        "onboarding_coach" => "Suggests a feature you haven't tried yet, gently and rarely.",
        "growth_measurement" => "Measures whether a shipped growth change actually helped.",
        "concierge" => {
            "Legacy inbox history. To read a message, open it in the Command Center browser."
        }
        "financier" => "Tracks your watchlist, positions, and market research.",
        "forecaster" => "Watches public signals for where a project's market is heading.",
        "council" => "Debates your open decisions across every connected model.",
        _ => return None,
    })
}

/// First sentence of a longer description, trimmed, for a worker id this
/// table does not (yet) cover. Capped at 160 chars so a descriptor with no
/// early period (or one written as a single very long clause) cannot leak the
/// whole paragraph onto the roster row.
fn first_sentence(text: &str) -> String {
    let cut = text.split_once(". ").map_or(text, |(first, _)| first);
    if cut.chars().count() > 160 {
        let truncated: String = cut.chars().take(157).collect();
        format!("{truncated}...")
    } else {
        cut.trim_end_matches('.').to_string() + "."
    }
}

/// The summary this worker's row shows by default — curated if the table has
/// one, else the first sentence of `what_it_does`. Never empty: a worker with
/// an empty `what_it_does` (none exist today; `every_worker_descriptor_reaches_the_roster`
/// would already have said so) would still get an empty string here, which
/// `every_worker_summary_is_short_and_present` exists to catch before it ships.
fn worker_summary(d: &FeatureDescriptor) -> String {
    worker_summary_table(d.id)
        .map(str::to_string)
        .unwrap_or_else(|| first_sentence(d.what_it_does))
}

#[derive(Serialize, Clone)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Availability {
    Available,
    Unavailable { reason: String },
    ProbeFailed { reason: String },
}

#[derive(Serialize, Clone)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum Grants {
    InheritGlobal,
    Explicit {
        extensions: Vec<String>,
        truncated: bool,
    },
}

#[derive(Serialize, Clone)]
struct SecretItem {
    name: String,
    presence: agent_identity::SecretPresence,
}

#[derive(Serialize, Clone)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Secrets {
    Ok {
        items: Vec<SecretItem>,
        truncated: bool,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Serialize, Clone)]
struct DispatchPersona {
    key: String,
    display_name: String,
    role: String,
    engine: String,
    cost_tier: String,
    workflow_role: Option<String>,
    availability: Availability,
    grants: Grants,
    grants_enforced: bool,
    secrets: Secrets,
    gate: Option<Gate>,
}

#[derive(Serialize, Clone)]
struct RequiredSecret {
    name: String,
    present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    impact: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unlocks: Option<String>,
}

/// Three states, and the third is the one that is easy to get wrong.
///
/// * `declared` + `present: true` — the key is set.
/// * `declared` + `present: false` — the source names a key and it is NOT set.
///   This is the actionable state: it is what tells the user which key to fill
///   in. It must never be reported as `not_declared`.
/// * `not_declared` — the source made no statement about secrets at all. Since
///   every platform-registry entry now carries a `required_secrets` field (an
///   empty one being the positive claim "needs none"), this now arises only for
///   a configured extension whose transport enumerates no env keys. It must
///   never be read as "this extension needs no secrets".
#[derive(Serialize, Clone)]
#[serde(tag = "status", rename_all = "snake_case")]
enum RequiredSecrets {
    Declared {
        items: Vec<RequiredSecret>,
        truncated: bool,
    },
    NotDeclared,
}

#[derive(Serialize, Clone)]
struct Capability {
    key: String,
    display_name: String,
    description: String,
    enabled: bool,
    /// `None` means the source declares no default, not that the default is off.
    default_enabled: Option<bool>,
    source: &'static str,
    required_secrets: RequiredSecrets,
}

#[derive(Serialize)]
struct RecentWorkerActivityItem {
    ts: String,
    title: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum RecentWorkerActivity {
    Ok {
        /// Missing actors have no attributed rows in a successful read.
        by_worker: HashMap<String, RecentWorkerActivityItem>,
    },
    Unavailable,
}

// Match the full work review order, including the id tie-breaker for events
// with the same millisecond timestamp. No card joins or other work sections.
const RECENT_WORKER_ACTIVITY_SQL: &str = "
    WITH ranked AS (
        SELECT actor, ts, title,
               ROW_NUMBER() OVER (PARTITION BY actor ORDER BY ts DESC, id DESC) AS rank
        FROM activity_journal
        WHERE actor IN (SELECT value FROM json_each(?))
    )
    SELECT actor, ts, title FROM ranked WHERE rank = 1";

async fn recent_worker_activity(
    pool: &sqlx::SqlitePool,
    workers: &[BackgroundWorker],
) -> RecentWorkerActivity {
    let actors = json!(workers
        .iter()
        .map(|worker| worker.id.as_str())
        .collect::<Vec<_>>());
    match sqlx::query_as::<_, (String, String, String)>(RECENT_WORKER_ACTIVITY_SQL)
        .bind(actors.to_string())
        .fetch_all(pool)
        .await
    {
        Ok(rows) => RecentWorkerActivity::Ok {
            by_worker: rows
                .into_iter()
                .map(|(id, ts, title)| (id, RecentWorkerActivityItem { ts, title }))
                .collect(),
        },
        Err(error) => {
            tracing::debug!(%error, "Could not read roster activity");
            RecentWorkerActivity::Unavailable
        }
    }
}

#[derive(Serialize)]
struct RosterResponse {
    workers: Vec<BackgroundWorker>,
    recent_activity: RecentWorkerActivity,
    dispatch_roster: Vec<DispatchPersona>,
    capabilities: Vec<Capability>,
    /// Pipelines that fail the same way an agent does but are not roster
    /// workers (so they are NOT in `WORKER_DESCRIPTORS`, which feeds the
    /// agent's own brief): transcription, meeting write-ups, briefings.
    pipelines: Vec<PipelineHealth>,
}

#[derive(Serialize, Clone)]
struct PipelineHealth {
    id: &'static str,
    display_name: &'static str,
    #[serde(flatten)]
    health: HealthView,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AgentDetail {
    Worker(BackgroundWorker),
    DispatchPersona(DispatchPersona),
}

fn bounded<T>(mut items: Vec<T>, limit: usize) -> (Vec<T>, bool) {
    let truncated = items.len() > limit;
    items.truncate(limit);
    (items, truncated)
}

/// EVERY worker descriptor, gated or not. The `permagent_self` brief still hides
/// a gated-off worker (`worker_descriptor_visible`, unchanged, at its own call
/// sites) because the brief describes what the agent can DO. This surface must
/// list it, because the switch is HERE: a worker that vanished while its flag
/// was off left the user looking for a control on a page that had removed the
/// row it belongs to.
fn background_workers(
    scheduled_job_count: Option<usize>,
    flags: FeatureFlags,
) -> Vec<BackgroundWorker> {
    WORKER_DESCRIPTORS
        .iter()
        .map(|d| background_worker(d, scheduled_job_count, flags))
        .collect()
}

fn background_worker(
    d: &FeatureDescriptor,
    scheduled_job_count: Option<usize>,
    flags: FeatureFlags,
) -> BackgroundWorker {
    let state_source = match d.state_source {
        StateSource::Queryable => "queryable",
        StateSource::Static => "static",
    };
    let live_state = shape_live_state(Ok(worker_live_state_for(d, scheduled_job_count, flags)));
    BackgroundWorker {
        id: d.id.to_string(),
        display_name: d.display_name.to_string(),
        summary: worker_summary(d),
        what_it_does: d.what_it_does.to_string(),
        why_it_matters: d.why_it_matters.to_string(),
        state_source,
        live_state,
        dispatchable: false,
        gate: gate_for(d.id, flags),
        health: None,
    }
}

fn shape_live_state(read: Result<Option<String>, String>) -> LiveState {
    match read {
        Ok(Some(value)) => LiveState::Ok { value },
        Ok(None) => LiveState::NotQueryable,
        Err(reason) => LiveState::Unavailable { reason },
    }
}

/// Enumeration and presence are separate reads: the flat keyspace is the only
/// way to discover names, while only the presence read can distinguish a
/// resolvable value from a removed or unreadable one. Values are discarded at
/// the keyspace boundary and cannot enter any response-shaping path.
fn secret_names_from_map(id: &str, secrets: HashMap<String, Value>) -> Secrets {
    let prefix = format!("agent_secret.{}.", name_to_key(id));
    let mut names: Vec<String> = secrets
        .into_keys()
        .filter_map(|key| key.strip_prefix(&prefix).map(str::to_string))
        .collect();
    names.sort();
    let (names, truncated) = bounded(names, MAX_SECRETS);
    Secrets::Ok {
        items: names
            .into_iter()
            .map(|name| SecretItem {
                presence: agent_identity::agent_secret_presence(id, &name),
                name,
            })
            .collect(),
        truncated,
    }
}

fn secrets_for_agent(id: &str) -> Secrets {
    match Config::global().all_secrets() {
        Ok(secrets) => secret_names_from_map(id, secrets),
        Err(error) => Secrets::Unavailable {
            reason: error.to_string(),
        },
    }
}

fn dispatch_persona(
    key: String,
    worker: WorkerPersona,
    availability: Availability,
    flags: FeatureFlags,
) -> DispatchPersona {
    let workflow_role = worker.routing_role().map(|role| role.as_str().to_string());
    let grants = match worker.extension_grants.clone() {
        None => Grants::InheritGlobal,
        Some(items) => {
            let (extensions, truncated) = bounded(items, MAX_GRANTS);
            Grants::Explicit {
                extensions,
                truncated,
            }
        }
    };
    DispatchPersona {
        secrets: secrets_for_agent(&key),
        // A persona key and a worker-descriptor id are separate namespaces
        // (`steward` vs `git_steward`), so the gate is looked up through the
        // bridge — without it the Steward's persona page would carry no switch
        // while its worker row did.
        gate: gate_for(agent_identity::descriptor_id_for_worker_key(&key), flags),
        key,
        display_name: worker.display_name(),
        role: worker.role,
        engine: worker.engine.label().to_string(),
        cost_tier: worker.cost_tier,
        workflow_role,
        availability,
        grants,
        grants_enforced: worker.engine.grants_enforced(),
    }
}

async fn dispatch_roster(state: &AppState, flags: FeatureFlags) -> Vec<DispatchPersona> {
    let workers: Vec<(String, WorkerPersona)> = state
        .agent_config
        .read()
        .await
        .workers
        .iter()
        .map(|(key, worker)| (key.clone(), worker.clone()))
        .collect();
    let probed = tokio::task::spawn_blocking(move || {
        workers
            .into_iter()
            .map(|(key, worker)| {
                let (available, reason) =
                    worker_probe::probe_worker_for(&key, &worker.availability_check);
                let availability = if available {
                    Availability::Available
                } else {
                    Availability::Unavailable {
                        reason: reason
                            .unwrap_or_else(|| "availability probe returned no reason".into()),
                    }
                };
                (key, worker, availability)
            })
            .collect::<Vec<_>>()
    })
    .await;
    match probed {
        Ok(rows) => rows
            .into_iter()
            .map(|(key, worker, availability)| dispatch_persona(key, worker, availability, flags))
            .collect(),
        Err(error) => {
            let reason = error.to_string();
            state
                .agent_config
                .read()
                .await
                .workers
                .iter()
                .map(|(key, worker)| {
                    dispatch_persona(
                        key.clone(),
                        worker.clone(),
                        Availability::ProbeFailed {
                            reason: reason.clone(),
                        },
                        flags,
                    )
                })
                .collect()
        }
    }
}

fn extension_fields(config: &ExtensionConfig) -> (String, String, Vec<String>) {
    match config {
        ExtensionConfig::Stdio {
            description,
            env_keys,
            ..
        }
        | ExtensionConfig::StreamableHttp {
            description,
            env_keys,
            ..
        } => (config.name(), description.clone(), env_keys.clone()),
        ExtensionConfig::Sse { description, .. }
        | ExtensionConfig::Builtin { description, .. }
        | ExtensionConfig::Platform { description, .. }
        | ExtensionConfig::Frontend { description, .. }
        | ExtensionConfig::InlinePython { description, .. } => {
            (config.name(), description.clone(), Vec::new())
        }
    }
}

/// Presence, never the value. A blank value is NOT presence: the capabilities
/// that read these keys (see `market_data::FUNDAMENTALS_KEY`) treat an empty
/// string as unset, so reporting it present here would tell the user they are
/// done while the capability still refuses to run.
fn key_is_present(env_value: Option<String>, stored: Option<Value>) -> bool {
    fn meaningful(value: &str) -> bool {
        !value.trim().is_empty()
    }
    if env_value.is_some_and(|value| meaningful(&value)) {
        return true;
    }
    match stored {
        Some(Value::String(value)) => meaningful(&value),
        Some(Value::Null) | None => false,
        // A non-string secret (a structured credential) is present as stored.
        Some(_) => true,
    }
}

fn config_key_present(name: &str) -> bool {
    key_is_present(
        std::env::var(name).ok(),
        Config::global().get_secret::<Value>(name).ok(),
    )
}

/// Secrets a PLATFORM extension declares in the registry. Every declaration
/// carries its impact and its human sentence, which is what separates this
/// from the configured-transport path below.
fn platform_required_secrets(declared: &'static [RequiredSecretDef]) -> RequiredSecrets {
    let items = declared
        .iter()
        .map(|secret| RequiredSecret {
            name: secret.key.to_string(),
            present: config_key_present(secret.key),
            impact: Some(match secret.impact {
                SecretImpact::Degraded => "degraded",
                SecretImpact::Unavailable => "unavailable",
            }),
            unlocks: Some(secret.unlocks.to_string()),
        })
        .collect();
    let (items, truncated) = bounded(items, MAX_REQUIRED_SECRETS);
    RequiredSecrets::Declared { items, truncated }
}

/// Secrets a CONFIGURED extension's transport enumerates. Only Stdio and
/// StreamableHttp carry `env_keys`; for every other transport the config makes
/// no statement at all, which is `not_declared` — reporting an empty
/// declaration would be this surface inventing a "needs nothing" claim the
/// configuration never made. These entries carry no impact or unlocks sentence
/// because the transport does not supply one; absent is honest, "degraded" by
/// default would not be.
fn configured_required_secrets(
    declares_secret_metadata: bool,
    env_keys: Vec<String>,
) -> RequiredSecrets {
    if !declares_secret_metadata {
        return RequiredSecrets::NotDeclared;
    }
    let items = env_keys
        .into_iter()
        .map(|name| RequiredSecret {
            present: config_key_present(&name),
            name,
            impact: None,
            unlocks: None,
        })
        .collect();
    let (items, truncated) = bounded(items, MAX_REQUIRED_SECRETS);
    RequiredSecrets::Declared { items, truncated }
}

fn capabilities() -> Vec<Capability> {
    let configured = get_extensions_map();
    let mut by_key: HashMap<String, Capability> = PLATFORM_EXTENSIONS
        .values()
        .filter(|def| !def.hidden)
        .map(|def| {
            let key = name_to_key(def.name);
            Capability {
                enabled: configured.get(&key).is_some_and(|entry| entry.enabled),
                key,
                display_name: def.display_name.to_string(),
                description: def.description.to_string(),
                default_enabled: Some(def.default_enabled),
                source: "platform",
                required_secrets: platform_required_secrets(def.required_secrets),
            }
        })
        .map(|capability| (capability.key.clone(), capability))
        .collect();
    for entry in configured.into_values() {
        let configured_key = entry.config.key();
        let declares_secret_metadata = matches!(
            entry.config,
            ExtensionConfig::Stdio { .. } | ExtensionConfig::StreamableHttp { .. }
        );
        let (display_name, description, env_keys) = extension_fields(&entry.config);
        let key = name_to_key(&configured_key);
        let capability = Capability {
            key: key.clone(),
            display_name,
            description,
            enabled: entry.enabled,
            default_enabled: None,
            source: "configured",
            required_secrets: configured_required_secrets(declares_secret_metadata, env_keys),
        };
        // A configured transport replaces a bare registry entry because it
        // carries actual secret metadata; otherwise retain the registry's real
        // default rather than manufacturing one from configuration.
        if declares_secret_metadata || !by_key.contains_key(&key) {
            by_key.insert(key, capability);
        }
    }
    let mut result: Vec<_> = by_key.into_values().collect();
    result.sort_by(|a, b| a.key.cmp(&b.key));
    result
}

/// Everything the health derivation needs that is not in the stored row: the
/// scheduler's live job state, the Librarian's schedule switch and the durable
/// sources that predate the health table.
struct HealthInputs {
    rows: HashMap<String, HealthRow>,
    tracking_started: Option<chrono::DateTime<chrono::Utc>>,
    /// When each agent's switch was first seen on. Lateness is measured from
    /// the LATER of tracking start and this, so an agent enabled long after
    /// tracking began is not "late" for a schedule it was never on.
    enabled_at: HashMap<String, chrono::DateTime<chrono::Utc>>,
    /// Series a human has approved. With none, the Forecaster has nothing to do.
    forecaster_active_series: usize,
    scheduler: agent_health::SchedulerRollup,
    librarian_enabled: bool,
    strix_sweep_hours: i64,
    pre: Preconditions,
    council_last_success: Option<String>,
    strix_last_success: Option<String>,
    /// The worst per-project failure streak the Guard already keeps in each
    /// project's metadata; rotation means one project's success would
    /// otherwise clear another project's failures in the single agent row.
    strix_streak: u32,
    strix_streak_error: Option<String>,
    writeups_last_success: Option<String>,
    briefings_last_read: Option<String>,
    oldest_unread_briefing: Option<chrono::DateTime<chrono::Utc>>,
    financier_last_pick: Option<String>,
}

/// What counts as "turned on" for the enable-time baseline: the agent's own
/// switch AND whatever it needs before it can tick at all. Configuring
/// the picker (financier) and approving the first
/// series (forecaster) each stamp it, so the agent cannot read late before its
/// first possible tick.
fn enable_switches(
    flags: FeatureFlags,
    librarian_enabled: bool,
    pre: Preconditions,
    forecaster_active_series: usize,
) -> Vec<(&'static str, bool)> {
    let mut out: Vec<(&'static str, bool)> = WORKER_DESCRIPTORS
        .iter()
        .filter_map(|d| {
            let switch = if d.id == "librarian" {
                Some(librarian_enabled)
            } else {
                gate_for(d.id, flags).map(|g| g.enabled)
            }?;
            Some((d.id, switch && d.id != "concierge"))
        })
        .collect();
    out.push(("financier", pre.picker_enabled && pre.picker_configured));
    out.push(("forecaster", forecaster_active_series > 0));
    out
}

/// Whether an agent's precondition is met. Live reads (config, the secret
/// store), so they are gathered by the handler and passed in; a test passes a
/// fixed value and never touches the host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Preconditions {
    pub picker_configured: bool,
    pub picker_enabled: bool,
    pub sovereign_mode: bool,
}

impl Preconditions {
    pub(crate) fn live() -> Self {
        Self {
            picker_configured: permagent::picker::is_configured(),
            picker_enabled: permagent::picker::is_enabled(),
            sovereign_mode: permagent::sovereignty::global_sovereign_mode(),
        }
    }
}

async fn scalar_text(pool: &sqlx::Pool<sqlx::Sqlite>, sql: &'static str) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>(sql)
        .fetch_one(pool)
        .await
        .ok()
        .flatten()
}

async fn health_inputs(
    state: &AppState,
    jobs: &[permagent::scheduler::ScheduledJob],
    pre: Preconditions,
    flags: FeatureFlags,
) -> HealthInputs {
    let scheduler = agent_health::scheduler_rollup(jobs);
    let librarian_enabled = super::librarian::schedule_enabled();
    let strix_sweep_hours = (crate::strix::sweep_interval().as_secs() / 3600) as i64;
    let Ok(pool) = state.session_manager().pool_clone().await else {
        return HealthInputs {
            rows: HashMap::new(),
            tracking_started: None,
            enabled_at: HashMap::new(),
            forecaster_active_series: 0,
            scheduler,
            librarian_enabled,
            strix_sweep_hours,
            pre,
            council_last_success: None,
            strix_last_success: None,
            strix_streak: 0,
            strix_streak_error: None,
            writeups_last_success: None,
            briefings_last_read: None,
            oldest_unread_briefing: None,
            financier_last_pick: None,
        };
    };
    let rows = agent_health::load_all(&pool).await;
    let tracking_started = agent_health::tracking_started_at(&pool).await;
    // Note which switches are on (stamping the first time, clearing when off),
    // then read the stamps back. This runs on every roster read and every hourly
    // sweep, so a flip is seen within the hour at worst, and an agent already on
    // when tracking began is stamped at the first read.
    let forecaster_active_series = permagent::forecaster::store::active_series(&pool)
        .await
        .map_or(0, |s| s.len());
    agent_health::sync_enabled(
        &pool,
        &enable_switches(flags, librarian_enabled, pre, forecaster_active_series),
    )
    .await;
    let enabled_at = agent_health::enabled_since(&pool).await;
    let council_last_success = permagent::council::store::last_success_started_at(&pool)
        .await
        .ok()
        .flatten();
    let guard_rows = permagent::job_health::guard_sweep_jobs(&pool).await;
    let strix_last_success = guard_rows
        .iter()
        .filter_map(|j| j.last_success.clone())
        .max();
    let worst = guard_rows.iter().max_by_key(|j| j.failure_streak);
    let strix_streak = worst.map_or(0, |j| j.failure_streak as u32);
    let strix_streak_error = worst.and_then(|j| j.detail.clone());
    // Only a write-up whose summary actually landed counts: a row can complete
    // with a NULL meeting summary (both live completions did).
    let writeups_last_success = scalar_text(
        &pool,
        "SELECT MAX(t.completed_at) FROM meeting_triage t
         LEFT JOIN meetings m ON m.id = t.recording_id AND m.project_id = t.project_id
         WHERE t.status = 'completed'
           AND (t.summary_kept = 1 OR m.id IS NULL OR COALESCE(m.summary_markdown, '') <> '')",
    )
    .await;
    // Reads only: `resolve_for_ref` auto-clears briefings when a card resolves,
    // which is not delivery.
    let briefings_last_read = scalar_text(
        &pool,
        "SELECT MAX(acknowledged_at) FROM agent_briefings
         WHERE COALESCE(ack_source, 'read') = 'read'",
    )
    .await;
    let oldest_unread_briefing = scalar_text(
        &pool,
        "SELECT MIN(created_at) FROM agent_briefings WHERE acknowledged_at IS NULL",
    )
    .await
    .and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok())
    .map(|t| t.with_timezone(&chrono::Utc));
    let financier_last_pick = permagent::financier_close::latest(&pool)
        .await
        .ok()
        .flatten()
        .map(|p| p.as_of);
    HealthInputs {
        rows,
        tracking_started,
        enabled_at,
        forecaster_active_series,
        scheduler,
        librarian_enabled,
        strix_sweep_hours,
        pre,
        council_last_success,
        strix_last_success,
        strix_streak,
        strix_streak_error,
        writeups_last_success,
        briefings_last_read,
        oldest_unread_briefing,
        financier_last_pick,
    }
}

/// One agent's health view: its stored row, seeded from a durable source where
/// one predates the table, with the switch and pause derived from live state.
/// Pure over `inputs` and `now`, so every state is testable without a daemon.
fn health_for(
    id: &str,
    inputs: &HealthInputs,
    flags: FeatureFlags,
    now: chrono::DateTime<chrono::Utc>,
) -> HealthView {
    // The Watcher is two loops with two records; the row is the worse of them,
    // so placed insights can never hide dead nudges.
    if id == "watcher" {
        return agent_health::worse_of(
            health_for(agent_health::WATCHER_INSIGHTS_ID, inputs, flags, now),
            health_for(agent_health::WATCHER_NUDGES_ID, inputs, flags, now),
        );
    }
    let mut row = inputs.rows.get(id).cloned().unwrap_or_default();
    let mut live = LiveFacts {
        enabled: gate_for(id, flags).map(|g| g.enabled),
        paused: false,
    };
    let mut off_reason: Option<&'static str> = None;
    match id {
        "scheduler" => {
            live.paused = inputs.scheduler.auto_paused_jobs > 0;
            // Pauses that predate the table still get a date.
            if live.paused && row.paused_at.is_none() {
                row.paused_at = inputs.scheduler.paused_since.clone();
            }
            agent_health::seed_last_success(&mut row, inputs.scheduler.last_success_at.clone());
            if live.paused && row.consecutive_failures == 0 {
                row.consecutive_failures = inputs.scheduler.max_failures_before_pause;
            }
            // One healthy job's success clears the agent row's streak, so a job
            // that keeps failing (and is not paused yet) is overlaid from live
            // job state.
            if inputs.scheduler.failing_jobs > 0
                && row.consecutive_failures < agent_health::FAILING_AFTER
            {
                row.consecutive_failures = inputs.scheduler.max_active_failures;
                row.last_error_class = inputs
                    .scheduler
                    .failing_class
                    .map(|c| c.as_str().to_string());
            }
        }
        "librarian" => live.enabled = Some(inputs.librarian_enabled),
        "council" => agent_health::seed_last_success(&mut row, inputs.council_last_success.clone()),
        "strix" => {
            agent_health::seed_last_success(&mut row, inputs.strix_last_success.clone());
            if inputs.strix_streak >= agent_health::FAILING_AFTER
                && row.consecutive_failures < agent_health::FAILING_AFTER
            {
                row.consecutive_failures = inputs.strix_streak;
                row.last_error_class = Some(
                    inputs
                        .strix_streak_error
                        .as_deref()
                        .map_or(agent_health::ErrorClass::ScanFailed, |e| {
                            match agent_health::classify_error(e) {
                                agent_health::ErrorClass::Other => {
                                    agent_health::ErrorClass::ScanFailed
                                }
                                class => class,
                            }
                        })
                        .as_str()
                        .to_string(),
                );
            }
            // Sovereign mode stops the sweep on purpose: blocked, not late.
            if inputs.pre.sovereign_mode {
                live.enabled = Some(false);
                off_reason = Some("sovereign mode");
            }
        }
        "concierge" => {
            live.enabled = Some(false);
            off_reason = Some("read mail in the Command Center browser");
        }
        "forecaster" => {
            // Nothing approved means nothing to collect or forecast: not late.
            if inputs.forecaster_active_series == 0 {
                live.enabled = Some(false);
                off_reason = Some("no series approved");
            }
        }
        "financier" => {
            agent_health::seed_last_success(&mut row, inputs.financier_last_pick.clone());
            if !inputs.pre.picker_configured {
                live.enabled = Some(false);
                off_reason = Some("not set up");
            } else if !inputs.pre.picker_enabled {
                live.enabled = Some(false);
                off_reason = Some("Picker is off");
            }
        }
        MEETING_WRITEUPS_ID => {
            agent_health::seed_last_success(&mut row, inputs.writeups_last_success.clone())
        }
        agent_health::BRIEFINGS_ID => {
            agent_health::seed_last_success(&mut row, inputs.briefings_last_read.clone());
            agent_health::overlay_briefing_backlog(&mut row, inputs.oldest_unread_briefing, now);
        }
        _ => {}
    }
    let extras = agent_health::ViewExtras {
        // Lateness runs from the later of tracking start and the moment the
        // switch was turned on.
        tracking_started: inputs
            .tracking_started
            .max(inputs.enabled_at.get(id).copied()),
        off_reason,
    };
    if id == permagent::strix::STRIX_FEATURE_ID {
        let hours = inputs.strix_sweep_hours;
        let label = match hours {
            1 => "hourly".to_string(),
            24 => "daily".to_string(),
            168 => "weekly".to_string(),
            _ => format!("every {hours} hours"),
        };
        return agent_health::build_view_with_cadence(
            id,
            &row,
            live,
            &extras,
            Some((hours * 3600, &label)),
            now,
        );
    }
    agent_health::build_view_with(id, &row, live, &extras, now)
}

fn attach_health(
    workers: &mut [BackgroundWorker],
    inputs: &HealthInputs,
    flags: FeatureFlags,
    now: chrono::DateTime<chrono::Utc>,
) {
    for worker in workers {
        worker.health = Some(health_for(&worker.id, inputs, flags, now));
    }
}

fn pipelines_health(
    inputs: &HealthInputs,
    flags: FeatureFlags,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<PipelineHealth> {
    PIPELINES
        .iter()
        .map(|(id, display_name)| PipelineHealth {
            id,
            display_name,
            health: health_for(id, inputs, flags, now),
        })
        .collect()
}

/// `(id, display name, view)` for every worker and pipeline: what the roster
/// shows and what the daily "an agent stopped working" notice reads.
pub(crate) async fn health_snapshot(state: &AppState) -> Vec<(String, String, HealthView)> {
    let jobs = state.scheduler().list_scheduled_jobs().await;
    let flags = FeatureFlags::from_live_config();
    let inputs = health_inputs(state, &jobs, Preconditions::live(), flags).await;
    let now = chrono::Utc::now();
    let mut out: Vec<(String, String, HealthView)> = WORKER_DESCRIPTORS
        .iter()
        .map(|d| {
            (
                d.id.to_string(),
                d.display_name.to_string(),
                health_for(d.id, &inputs, flags, now),
            )
        })
        .collect();
    out.extend(PIPELINES.iter().map(|(id, name)| {
        (
            id.to_string(),
            name.to_string(),
            health_for(id, &inputs, flags, now),
        )
    }));
    out
}

async fn roster(State(state): State<Arc<AppState>>) -> Json<RosterResponse> {
    let jobs = state.scheduler().list_scheduled_jobs().await;
    let flags = FeatureFlags::from_live_config();
    let inputs = health_inputs(&state, &jobs, Preconditions::live(), flags).await;
    let now = chrono::Utc::now();
    let mut workers = background_workers(Some(jobs.len()), flags);
    attach_health(&mut workers, &inputs, flags, now);
    let recent_activity = match state.session_manager().pool_clone().await {
        Ok(pool) => recent_worker_activity(&pool, &workers).await,
        Err(_) => RecentWorkerActivity::Unavailable,
    };
    Json(RosterResponse {
        workers,
        recent_activity,
        dispatch_roster: dispatch_roster(&state, flags).await,
        capabilities: capabilities(),
        pipelines: pipelines_health(&inputs, flags, now),
    })
}

/// The notice a client has not yet acknowledged, or `null`.
async fn pending_health_notice(State(state): State<Arc<AppState>>) -> Json<Value> {
    let Ok(pool) = state.session_manager().pool_clone().await else {
        return Json(json!({ "pending": null }));
    };
    Json(json!({ "pending": agent_health::pending_notice(&pool).await }))
}

/// The owner saw the notice and acted on it: stop re-surfacing it.
async fn ack_health_notice(State(state): State<Arc<AppState>>) -> Json<Value> {
    if let Ok(pool) = state.session_manager().pool_clone().await {
        agent_health::ack_pending(&pool).await;
    }
    Json(json!({ "ok": true }))
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum DetailKind {
    Worker,
    DispatchPersona,
}

#[derive(Deserialize)]
struct DetailQuery {
    kind: Option<DetailKind>,
}

async fn detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<DetailQuery>,
) -> ApiResult<AgentDetail> {
    let persona = if query.kind == Some(DetailKind::Worker) {
        None
    } else {
        state.agent_config.read().await.workers.get(&id).cloned()
    };
    if let Some(worker) = persona {
        let key = id.clone();
        let check = worker.availability_check.clone();
        let probe_key = key.clone();
        let availability = match tokio::task::spawn_blocking(move || {
            worker_probe::probe_worker_for(&probe_key, &check)
        })
        .await
        {
            Ok((true, _)) => Availability::Available,
            Ok((false, reason)) => Availability::Unavailable {
                reason: reason.unwrap_or_else(|| "availability probe returned no reason".into()),
            },
            Err(error) => Availability::ProbeFailed {
                reason: error.to_string(),
            },
        };
        return Ok(Json(AgentDetail::DispatchPersona(dispatch_persona(
            key,
            worker,
            availability,
            FeatureFlags::from_live_config(),
        ))));
    }
    if let Some(d) =
        worker_descriptor(&id).filter(|_| query.kind != Some(DetailKind::DispatchPersona))
    {
        let jobs = state.scheduler().list_scheduled_jobs().await;
        let flags = FeatureFlags::from_live_config();
        let mut worker = background_worker(d, Some(jobs.len()), flags);
        let inputs = health_inputs(&state, &jobs, Preconditions::live(), flags).await;
        worker.health = Some(health_for(&worker.id, &inputs, flags, chrono::Utc::now()));
        return Ok(Json(AgentDetail::Worker(worker)));
    }
    if capabilities()
        .iter()
        .any(|capability| capability.key == name_to_key(&id))
    {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("'{id}' is a capability, not an agent"),
        ));
    }
    Err(ApiError(
        StatusCode::NOT_FOUND,
        format!("agent '{id}' was not found"),
    ))
}

/// A worker descriptor by id, with no flag argument at all. A gated-off worker
/// EXISTS — its page is where its switch lives — so resolving it must not depend
/// on the flag. Reporting an absence as a 404 is what made
/// `GET /api/agents/strix/work` answer "not found" for an agent the daemon ships.
fn worker_descriptor(id: &str) -> Option<&'static FeatureDescriptor> {
    WORKER_DESCRIPTORS.iter().find(|d| d.id == id)
}

#[derive(Deserialize)]
struct LimitQuery {
    limit: Option<i64>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ListSection<T> {
    Ok { items: Vec<T>, truncated: bool },
    Unavailable { reason: String },
}

#[derive(Serialize)]
struct ActivitySection {
    attribution: &'static str,
    #[serde(flatten)]
    result: ListSection<activity_journal::JournalItem>,
}

#[derive(Serialize)]
struct GoalItem {
    id: String,
    title: String,
    project_id: String,
    state: String,
    updated_at: String,
    review_decisions: ListSection<ReviewDecision>,
}

#[derive(Serialize, Clone)]
struct ReviewDecision {
    answer: Option<String>,
    acted_by: Option<String>,
}

#[derive(Serialize)]
struct SpendItem {
    cost_usd: f64,
    call_count: i64,
    estimated_call_count: i64,
    attribution: &'static str,
    note: Option<&'static str>,
}

#[derive(Serialize)]
struct ScheduledJobItem {
    id: String,
    cron: String,
    at: Option<String>,
    every: Option<u64>,
    paused: bool,
    run_count: u64,
    last_run: Option<String>,
    last_status: Option<permagent::scheduler::ScheduleRunStatus>,
    last_error: Option<String>,
    consecutive_failures: u32,
}

#[derive(Serialize)]
struct WorkReview {
    activity: ActivitySection,
    goals: ListSection<GoalItem>,
    spend: ListSection<SpendItem>,
    scheduled_jobs: ListSection<ScheduledJobItem>,
}

/// The Scheduler executes the whole schedule. Other agent pages list only
/// jobs assigned to that agent's persona.
fn reviews_scheduled_job(agent_id: &str, worker_persona: Option<&str>) -> bool {
    agent_id == "scheduler" || worker_persona == Some(agent_id)
}

/// Activity is an exact actor match. Goal moves now carry a real actor — the
/// worker that owns the goal, or the person or policy that authorized the move
/// — so a dispatched agent's rows land under its own id instead of `system`.
///
/// `attribution` still ships, because an empty page is still not proof the
/// agent was idle: rows written before that change keep their old `system`
/// actor, task failures carry no worker at all, and a run that produced no
/// journaled event was never counted. Absence means "nothing is attributed to
/// this id", never "this agent did nothing".
async fn work(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<LimitQuery>,
) -> ApiResult<WorkReview> {
    let known = state.agent_config.read().await.workers.contains_key(&id)
        || worker_descriptor(&id).is_some();
    if !known {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("agent '{id}' was not found"),
        ));
    }
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let pool = state.session_manager().pool_clone().await;
    let (activity, goals, spend) = match pool {
        Err(error) => {
            let reason = error.to_string();
            (
                ListSection::Unavailable {
                    reason: reason.clone(),
                },
                ListSection::Unavailable {
                    reason: reason.clone(),
                },
                ListSection::Unavailable { reason },
            )
        }
        Ok(pool) => {
            let activity =
                match activity_journal::page(&pool, None, limit + 1, None, Some(&id)).await {
                    Ok(items) => {
                        let (items, truncated) = bounded(items, limit as usize);
                        ListSection::Ok { items, truncated }
                    }
                    Err(error) => ListSection::Unavailable {
                        reason: error.to_string(),
                    },
                };
            let goals_read = cards::list_goals_for_worker(&pool, &id, limit + 1).await;
            let goals = match goals_read.as_ref() {
                Err(error) => ListSection::Unavailable {
                    reason: error.clone(),
                },
                Ok(rows) => {
                    let decisions = decisions::decision_history(&pool, MAX_LIMIT, None).await;
                    let history_saturated = decisions
                        .as_ref()
                        .is_ok_and(|history| history.len() >= MAX_LIMIT as usize);
                    let mut by_goal: HashMap<String, Vec<ReviewDecision>> = HashMap::new();
                    if let Ok(history) = &decisions {
                        for item in history {
                            if let Some(goal_id) = &item.decision.goal_id {
                                by_goal
                                    .entry(goal_id.clone())
                                    .or_default()
                                    .push(ReviewDecision {
                                        answer: item.decision.answer.clone(),
                                        acted_by: item.decision.acted_by.clone(),
                                    });
                            }
                        }
                    }
                    let mut items = Vec::new();
                    for goal in rows.iter().take(limit as usize) {
                        let review_decisions = match &decisions {
                            Ok(_) => {
                                let decisions = by_goal.remove(&goal.id).unwrap_or_default();
                                // A clean empty is only knowable when the global
                                // history window was not saturated; otherwise this
                                // goal's decision may simply be older than the read.
                                let truncated = decisions.len() >= MAX_LIMIT as usize
                                    || (decisions.is_empty() && history_saturated);
                                ListSection::Ok {
                                    items: decisions,
                                    truncated,
                                }
                            }
                            Err(error) => ListSection::Unavailable {
                                reason: error.clone(),
                            },
                        };
                        items.push(GoalItem {
                            id: goal.id.clone(),
                            title: goal.title.clone(),
                            project_id: goal.project_id.clone(),
                            state: goal.state.clone(),
                            updated_at: goal.updated_at.clone(),
                            review_decisions,
                        });
                    }
                    ListSection::Ok {
                        items,
                        truncated: rows.len() > limit as usize,
                    }
                }
            };
            let spend = if goals_read.is_err() {
                ListSection::Unavailable {
                    reason: "goals could not be read, so spend attribution could not be resolved"
                        .into(),
                }
            } else if goals_read.as_ref().is_ok_and(|rows| rows.is_empty()) {
                ListSection::Ok {
                    items: vec![SpendItem {
                        cost_usd: 0.0,
                        call_count: 0,
                        estimated_call_count: 0,
                        attribution: "via_goal_id",
                        note: Some("this agent has no attributable goals"),
                    }],
                    truncated: false,
                }
            } else {
                // The visible goals are paginated. Spend covers every matching goal.
                let totals = sqlx::query(
                    "SELECT COALESCE(SUM(l.cost_usd), 0.0) AS total, COUNT(*) AS calls,
                            COALESCE(SUM(CASE WHEN l.is_estimated = 1 THEN 1 ELSE 0 END), 0) AS estimated
                     FROM cost_ledger l WHERE l.goal_id IN (
                         SELECT c.id FROM cards c JOIN board_columns bc ON c.column_id = bc.id
                         WHERE c.card_type = 'goal' AND c.archived_at IS NULL
                           AND (c.assigned_to = ? OR json_extract(c.metadata_json, '$.worker_key') = ?)
                     )",
                )
                .bind(&id)
                .bind(&id)
                .fetch_one(&pool)
                .await;
                match totals {
                    Ok(row) => ListSection::Ok {
                        items: vec![SpendItem {
                            cost_usd: row.get("total"),
                            call_count: row.get("calls"),
                            estimated_call_count: row.get("estimated"),
                            attribution: "via_goal_id",
                            note: None,
                        }],
                        truncated: false,
                    },
                    Err(error) => ListSection::Unavailable {
                        reason: error.to_string(),
                    },
                }
            };
            (activity, goals, spend)
        }
    };
    // Scheduled jobs expose last-fire and aggregate counters only. There is no
    // per-fire history table, so no field here claims to be a run history.
    let jobs: Vec<ScheduledJobItem> = state
        .scheduler()
        .list_scheduled_jobs()
        .await
        .into_iter()
        .filter(|job| reviews_scheduled_job(&id, job.worker_persona.as_deref()))
        .map(|job| ScheduledJobItem {
            id: job.id,
            cron: job.cron,
            at: job.at.map(|v| v.to_rfc3339()),
            every: job.every_seconds,
            paused: job.paused,
            run_count: job.run_count,
            last_run: job.last_run.map(|v| v.to_rfc3339()),
            last_status: job.last_status,
            last_error: job.last_error,
            consecutive_failures: job.consecutive_failures,
        })
        .collect();
    let (jobs, jobs_truncated) = bounded(jobs, limit as usize);
    Ok(Json(WorkReview {
        activity: ActivitySection {
            attribution: "actor_exact_match",
            result: activity,
        },
        goals,
        spend,
        scheduled_jobs: ListSection::Ok {
            items: jobs,
            truncated: jobs_truncated,
        },
    }))
}

#[derive(Deserialize)]
struct GrantsRequest {
    extensions: Option<Vec<String>>,
}

fn validate_grants(extensions: Option<Vec<String>>) -> Result<Option<Vec<String>>, ApiError> {
    let normalized = extensions.map(|items| {
        items
            .into_iter()
            .map(|key| name_to_key(&key))
            .collect::<Vec<_>>()
    });
    if normalized
        .as_ref()
        .is_some_and(|items| items.len() > MAX_GRANTS)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_GRANTS} extension grants are accepted"),
        ));
    }
    if let Some(items) = &normalized {
        let invalid: Vec<&String> = items
            .iter()
            .filter(|key| !extension_is_grantable(key))
            .collect();
        if !invalid.is_empty() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!(
                    "extensions are not grantable: {}",
                    invalid
                        .into_iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
    }
    Ok(normalized)
}

async fn set_grants(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<GrantsRequest>,
) -> ApiResult<DispatchPersona> {
    if id == "roster" {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "'roster' is reserved and cannot be an agent id".into(),
        ));
    }
    let normalized = validate_grants(body.extensions)?;
    let worker = {
        let mut config = state.agent_config.write().await;
        let Some(worker) = config.workers.get_mut(&id) else {
            let message = if WORKER_DESCRIPTORS.iter().any(|d| d.id == id) {
                format!(
                    "background worker '{id}' has no agent.yaml entry and cannot receive grants"
                )
            } else {
                format!("dispatch persona '{id}' was not found")
            };
            return Err(ApiError(StatusCode::NOT_FOUND, message));
        };
        worker.extension_grants = normalized;
        let worker = worker.clone();
        let disk_config = agent_identity::AgentConfig {
            primary: state.persona.read().await.clone(),
            workers: config.workers.clone(),
        };
        agent_identity::save_agent_config(&disk_config)
            .map_err(|error| ApiError(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
        worker
    };
    let check = worker.availability_check.clone();
    let probe_key = id.clone();
    let availability = match tokio::task::spawn_blocking(move || {
        worker_probe::probe_worker_for(&probe_key, &check)
    })
    .await
    {
        Ok((true, _)) => Availability::Available,
        Ok((false, reason)) => Availability::Unavailable {
            reason: reason.unwrap_or_else(|| "availability probe returned no reason".into()),
        },
        Err(error) => Availability::ProbeFailed {
            reason: error.to_string(),
        },
    };
    // Read fresh rather than threaded in: the grants write is unrelated to the
    // gate, and the response must describe the flag as it stands right now.
    Ok(Json(dispatch_persona(
        id,
        worker,
        availability,
        FeatureFlags::from_live_config(),
    )))
}

#[derive(Deserialize)]
struct SecretRequest {
    name: String,
    // No `Debug` derive: request debugging must never expose this value.
    value: Option<String>,
}

#[derive(Serialize)]
struct SecretResponse {
    name: String,
    presence: &'static str,
}

async fn set_secret(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<SecretRequest>,
) -> ApiResult<SecretResponse> {
    if id == "roster" {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "'roster' is reserved and cannot be an agent id".into(),
        ));
    }
    if body.name.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "secret name must not be empty".into(),
        ));
    }
    if body
        .value
        .as_ref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "secret value must not be empty; use null to delete the secret".into(),
        ));
    }
    if !state.agent_config.read().await.workers.contains_key(&id) {
        let message = if WORKER_DESCRIPTORS.iter().any(|d| d.id == id) {
            format!("background worker '{id}' has no agent.yaml entry and cannot store per-agent secrets")
        } else {
            format!("dispatch persona '{id}' was not found")
        };
        return Err(ApiError(StatusCode::NOT_FOUND, message));
    }
    let key = agent_identity::agent_secret_key(&id, &body.name);
    let presence = match body.value {
        Some(value) => {
            Config::global()
                .set_secret(&key, &value)
                .map_err(|error| ApiError(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
            "present"
        }
        None => {
            Config::global()
                .delete_secret(&key)
                .map_err(|error| ApiError(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
            "absent"
        }
    };
    Ok(Json(SecretResponse {
        name: body.name,
        presence,
    }))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        // matchit prefers this static segment over `{id}`. The write handlers
        // also reserve `roster`, preventing a persona from shadowing it.
        .route("/api/agents/roster", get(roster))
        // The daily "an agent stopped working" notice, kept pending until a
        // client acknowledges it (a nudge alone is lost when the app is closed).
        .route("/api/agents/health/notice", get(pending_health_notice))
        .route("/api/agents/health/notice/ack", post(ack_health_notice))
        .route("/api/agents/{id}", get(detail))
        .route("/api/agents/{id}/work", get(work))
        .route("/api/agents/{id}/grants", post(set_grants))
        .route("/api/agents/{id}/secrets", post(set_secret))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::agent_health::HealthState;

    #[test]
    fn scheduler_reviews_all_jobs_and_personas_review_only_assigned_jobs() {
        assert!(reviews_scheduled_job("scheduler", None));
        assert!(reviews_scheduled_job("scheduler", Some("researcher")));
        assert!(reviews_scheduled_job("researcher", Some("researcher")));
        assert!(!reviews_scheduled_job("researcher", Some("writer")));
        assert!(!reviews_scheduled_job("researcher", None));
    }

    /// Every worker gets a plain-language summary short enough to be a roster
    /// row's ONE line — not the agent-facing `what_it_does` paragraph. Ruling
    /// 2026-09-25's 1440px review of the real daemon: the roster was still
    /// printing full engineering paragraphs (Scheduler's guardrail internals, Git Steward's
    /// `steward_scan_enabled`, ...) because nothing pinned a length or a
    /// presence guarantee on the summary shown by default.
    #[test]
    fn every_worker_summary_is_short_and_present() {
        for d in WORKER_DESCRIPTORS {
            let summary = worker_summary(d);
            assert!(!summary.trim().is_empty(), "{} has no summary at all", d.id);
            assert!(
                summary.chars().count() <= 120,
                "{}'s summary is {} chars, over the 120 budget for a roster row: {summary:?}",
                d.id,
                summary.chars().count()
            );
        }
    }

    /// Every CURRENT worker has a hand-written entry in `worker_summary_table`
    /// — the `first_sentence` fallback exists for a worker added later without
    /// one, not as the steady state for today's roster. A new worker landing
    /// with no curated summary should fail loudly here, not silently ship
    /// whatever its `what_it_does` happens to start with.
    #[test]
    fn every_current_worker_has_a_curated_summary() {
        let missing: Vec<&str> = WORKER_DESCRIPTORS
            .iter()
            .map(|d| d.id)
            .filter(|id| worker_summary_table(id).is_none())
            .collect();
        assert!(
            missing.is_empty(),
            "worker(s) with no curated summary, falling back to a truncated \
             what_it_does sentence: {missing:?} — add an entry to \
             worker_summary_table"
        );
    }

    fn health_fixture() -> HealthInputs {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-24T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let days = |n: i64| (now - chrono::Duration::days(n)).to_rfc3339();
        let mut rows = HashMap::new();
        // Council: refused every week since 11-16 (over its ceiling).
        rows.insert(
            "council".to_string(),
            HealthRow {
                last_attempt_at: Some(days(0)),
                last_error_class: Some("over_budget".into()),
                last_error_at: Some(days(0)),
                failing_since: Some(days(6)),
                consecutive_failures: 140,
                ..Default::default()
            },
        );
        // Playbook: worked until its model went missing.
        rows.insert(
            "playbook".to_string(),
            HealthRow {
                last_attempt_at: Some(days(0)),
                last_success_at: Some(days(7)),
                last_error_class: Some("model_missing".into()),
                failing_since: Some(days(6)),
                consecutive_failures: 161,
                ..Default::default()
            },
        );
        // Growth measurement: healthy.
        rows.insert(
            "growth_measurement".to_string(),
            HealthRow {
                last_attempt_at: Some(days(0)),
                last_success_at: Some(days(1)),
                ..Default::default()
            },
        );
        // Forecaster: a weekly agent silent for three weeks.
        rows.insert(
            "forecaster".to_string(),
            HealthRow {
                last_attempt_at: Some(days(21)),
                last_success_at: Some(days(21)),
                ..Default::default()
            },
        );
        HealthInputs {
            rows,
            tracking_started: Some(now - chrono::Duration::days(1)),
            enabled_at: HashMap::new(),
            forecaster_active_series: 2,
            strix_sweep_hours: 24,
            pre: Preconditions {
                picker_configured: true,
                picker_enabled: true,
                sovereign_mode: false,
            },
            strix_streak: 0,
            strix_streak_error: None,
            financier_last_pick: None,
            scheduler: agent_health::SchedulerRollup {
                last_success_at: Some(days(19)),
                last_run_at: Some(days(1)),
                auto_paused_jobs: 4,
                max_failures_before_pause: 3,
                paused_since: Some(days(12)),
                ..Default::default()
            },
            librarian_enabled: false,
            council_last_success: None,
            strix_last_success: Some(days(10)),
            writeups_last_success: None,
            briefings_last_read: None,
            oldest_unread_briefing: Some(now - chrono::Duration::days(40)),
        }
    }

    fn all_on() -> FeatureFlags {
        FeatureFlags {
            playbook_enabled: true,
            concierge_enabled: true,
            strix_enabled: true,
            initiative_enabled: true,
            steward_scan_enabled: true,
            council_enabled: true,
        }
    }

    #[test]
    fn a_gated_off_worker_reads_disabled_even_with_a_failing_record() {
        let inputs = health_fixture();
        let flags = FeatureFlags {
            council_enabled: false,
            ..all_on()
        };
        let view = health_for("council", &inputs, flags, health_now());
        assert_eq!(view.state, HealthState::Disabled);
    }

    /// R4: tracking began 60 days ago; the Librarian was switched on an hour
    /// ago. It must not read late for the schedule it was never on, until two
    /// cadences have passed since it was enabled.
    /// Configuring the picker and approving the first series
    /// each count as switching the agent on, so the baseline starts then.
    #[tokio::test]
    async fn a_precondition_becoming_true_stamps_the_enable_time() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        agent_health::apply_schema(&pool).await.unwrap();
        let flags = all_on();
        let mut pre = Preconditions::default();

        // The retired mailbox reader stays off even for profiles with the legacy switch.
        let before = enable_switches(flags, false, pre, 0);
        assert!(before.contains(&("concierge", false)));
        assert!(before.contains(&("financier", false)));
        assert!(before.contains(&("forecaster", false)));
        agent_health::sync_enabled(&pool, &before).await;
        assert!(!agent_health::enabled_since(&pool)
            .await
            .contains_key("concierge"));

        // The owner approves the first forecaster series.
        let with_series = enable_switches(flags, false, pre, 1);
        assert_eq!(agent_health::sync_enabled(&pool, &with_series).await, 1);
        assert!(agent_health::enabled_since(&pool)
            .await
            .contains_key("forecaster"));

        pre.picker_configured = true;
        assert!(enable_switches(flags, false, pre, 1).contains(&("financier", false)));
        pre.picker_enabled = true;
        let with_picker = enable_switches(flags, false, pre, 1);
        assert!(with_picker.contains(&("financier", true)));
        assert_eq!(agent_health::sync_enabled(&pool, &with_picker).await, 1);
        assert!(agent_health::enabled_since(&pool)
            .await
            .contains_key("financier"));
    }

    #[test]
    fn lateness_runs_from_when_the_agent_was_switched_on_not_from_tracking_start() {
        let mut inputs = health_fixture();
        let now = health_now();
        inputs.tracking_started = Some(now - chrono::Duration::days(60));
        inputs.librarian_enabled = true;
        let flags = all_on();
        // No stamp (switch never seen on): the old baseline applies.
        assert_eq!(
            health_for("librarian", &inputs, flags, now).state,
            HealthState::Late
        );
        // Switched on an hour ago.
        inputs
            .enabled_at
            .insert("librarian".into(), now - chrono::Duration::hours(1));
        assert_eq!(
            health_for("librarian", &inputs, flags, now).state,
            HealthState::NeverRun,
            "enabled an hour ago: not late"
        );
        // Two and a bit nightly cadences later with still nothing recorded.
        let later = now + chrono::Duration::days(3);
        assert_eq!(
            health_for("librarian", &inputs, flags, later).state,
            HealthState::Late
        );
    }

    /// R1: with no approved series the Forecaster has nothing to do. It writes no
    /// record on a tick, so without this it read "late" fourteen days after deploy.
    #[test]
    fn a_forecaster_with_no_approved_series_is_off_not_late() {
        let mut inputs = health_fixture();
        inputs.rows.remove("forecaster");
        inputs.tracking_started = Some(health_now() - chrono::Duration::days(60));
        inputs.forecaster_active_series = 0;
        let v = health_for("forecaster", &inputs, all_on(), health_now());
        assert_eq!(v.state, HealthState::Disabled);
        assert_eq!(v.off_reason.as_deref(), Some("no series approved"));
        inputs.forecaster_active_series = 1;
        assert_eq!(
            health_for("forecaster", &inputs, all_on(), health_now()).state,
            HealthState::Late,
            "with a series approved, silence IS late"
        );
    }

    #[test]
    fn guard_health_uses_the_configured_sweep_cadence() {
        let mut inputs = health_fixture();
        inputs.strix_last_success = Some((health_now() - chrono::Duration::days(3)).to_rfc3339());
        inputs.strix_streak = 0;
        let flags = all_on();
        let daily = health_for("strix", &inputs, flags, health_now());
        assert_eq!(daily.state, HealthState::Late);

        inputs.strix_sweep_hours = 168;
        let weekly = health_for("strix", &inputs, flags, health_now());
        assert_eq!(weekly.state, HealthState::Healthy);
        assert_eq!(weekly.expected_cadence.as_deref(), Some("weekly"));
        assert_eq!(weekly.expected_cadence_secs, Some(7 * 86400));
    }

    #[test]
    fn preconditions_and_sovereign_mode_read_off_with_a_reason_not_late() {
        let mut inputs = health_fixture();
        let flags = all_on();
        inputs.pre = Preconditions {
            picker_configured: false,
            picker_enabled: false,
            sovereign_mode: true,
        };
        let concierge = health_for("concierge", &inputs, flags, health_now());
        assert_eq!(concierge.state, HealthState::Disabled);
        assert_eq!(
            concierge.off_reason.as_deref(),
            Some("read mail in the Command Center browser")
        );
        let financier = health_for("financier", &inputs, flags, health_now());
        assert_eq!(financier.state, HealthState::Disabled);
        assert_eq!(financier.off_reason.as_deref(), Some("not set up"));
        inputs.pre.picker_configured = true;
        let financier = health_for("financier", &inputs, flags, health_now());
        assert_eq!(financier.state, HealthState::Disabled);
        assert_eq!(financier.off_reason.as_deref(), Some("Picker is off"));
        // The Guard under sovereign mode was seeded 10 days ago: blocked, not late.
        let strix = health_for("strix", &inputs, flags, health_now());
        assert_eq!(strix.state, HealthState::Disabled);
        assert_eq!(strix.off_reason.as_deref(), Some("sovereign mode"));
    }

    #[test]
    fn a_cadence_agent_that_never_recorded_anything_goes_late_once_tracking_is_old() {
        let mut inputs = health_fixture();
        inputs.tracking_started = Some(health_now() - chrono::Duration::days(30));
        let flags = all_on();
        // Financier ticks daily but its loop died before the table existed.
        let v = health_for("financier", &inputs, flags, health_now());
        assert_eq!(v.state, HealthState::Late);
        // The Watcher's two loops both silent: the row is late, not "never run".
        let w = health_for("watcher", &inputs, flags, health_now());
        assert_eq!(w.state, HealthState::Late);
    }

    #[test]
    fn a_failing_job_and_a_failing_project_surface_even_when_another_succeeded() {
        let mut inputs = health_fixture();
        let flags = all_on();
        inputs.scheduler.auto_paused_jobs = 0;
        inputs.scheduler.failing_jobs = 1;
        inputs.scheduler.max_active_failures = 2;
        inputs.scheduler.failing_class = Some(agent_health::ErrorClass::ProviderError);
        // The agent row itself looks healthy: some other job just succeeded.
        inputs.rows.insert(
            "scheduler".into(),
            HealthRow {
                last_attempt_at: Some(health_now().to_rfc3339()),
                last_success_at: Some(health_now().to_rfc3339()),
                ..Default::default()
            },
        );
        let v = health_for("scheduler", &inputs, flags, health_now());
        assert_eq!(v.state, HealthState::Failing);
        assert_eq!(v.last_error_class.as_deref(), Some("provider_error"));

        inputs.strix_last_success = Some(health_now().to_rfc3339());
        inputs.strix_streak = 3;
        inputs.strix_streak_error = Some("rsync to m1 timed out".into());
        inputs.rows.insert(
            "strix".into(),
            HealthRow {
                last_attempt_at: Some(health_now().to_rfc3339()),
                last_success_at: Some(health_now().to_rfc3339()),
                ..Default::default()
            },
        );
        let g = health_for("strix", &inputs, flags, health_now());
        assert_eq!(g.state, HealthState::Failing);
        assert_eq!(g.last_error_class.as_deref(), Some("timeout"));
    }

    #[test]
    fn the_watcher_row_is_the_worse_of_insights_and_nudges() {
        let mut inputs = health_fixture();
        let flags = all_on();
        let now = health_now();
        inputs.rows.insert(
            agent_health::WATCHER_INSIGHTS_ID.into(),
            HealthRow {
                last_attempt_at: Some(now.to_rfc3339()),
                last_success_at: Some(now.to_rfc3339()),
                ..Default::default()
            },
        );
        inputs.rows.insert(
            agent_health::WATCHER_NUDGES_ID.into(),
            HealthRow {
                last_attempt_at: Some(now.to_rfc3339()),
                last_error_class: Some("source_unreadable".into()),
                consecutive_failures: 5,
                ..Default::default()
            },
        );
        let v = health_for("watcher", &inputs, flags, now);
        assert_eq!(v.state, HealthState::Failing);
        assert_eq!(v.last_error_class.as_deref(), Some("source_unreadable"));
    }

    fn health_now() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-11-24T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    /// The roster API contract: every worker row carries the health fields and
    /// a derived state, and each of today's silent failures reads as itself.
    #[test]
    fn every_worker_row_carries_health_and_each_known_failure_reads_as_itself() {
        let inputs = health_fixture();
        let flags = all_on();
        let mut workers = background_workers(Some(7), flags);
        attach_health(&mut workers, &inputs, flags, health_now());
        let value = serde_json::to_value(&workers).unwrap();
        let by_id: HashMap<&str, &Value> = value
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["id"].as_str().unwrap(), w))
            .collect();
        for (id, row) in &by_id {
            for key in [
                "health_state",
                "last_success_at",
                "last_attempt_at",
                "last_error_class",
                "last_error_label",
                "consecutive_failures",
                "failing_since",
                "expected_cadence",
                "expected_cadence_secs",
            ] {
                assert!(row.get(key).is_some(), "{id} is missing {key}");
            }
        }
        let state = |id: &str| by_id[id]["health_state"].as_str().unwrap();
        assert_eq!(state("council"), "failing");
        assert_eq!(by_id["council"]["last_error_class"], "over_budget");
        assert_eq!(by_id["council"]["last_error_label"], "refused: over budget");
        assert_eq!(by_id["council"]["expected_cadence"], "weekly");
        assert_eq!(state("playbook"), "failing");
        assert_eq!(by_id["playbook"]["last_error_class"], "model_missing");
        assert_eq!(state("scheduler"), "paused");
        assert_eq!(state("librarian"), "disabled");
        assert_eq!(state("growth_measurement"), "healthy");
        assert_eq!(state("forecaster"), "late");
        assert_eq!(state("concierge"), "disabled");
        assert_eq!(
            state("strix"),
            "late",
            "seeded from the Guard's last scan, 10 days old"
        );
        assert!(by_id["scheduler"]["expected_cadence"].is_null());
    }

    #[test]
    fn pipelines_ride_beside_the_roster_and_briefings_fail_on_an_unread_backlog() {
        let inputs = health_fixture();
        let pipelines =
            serde_json::to_value(pipelines_health(&inputs, all_on(), health_now())).unwrap();
        let ids: Vec<&str> = pipelines
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "transcription",
                "meeting_transcription",
                "meeting_writeups",
                "briefings"
            ]
        );
        let briefings = &pipelines[3];
        assert_eq!(briefings["health_state"], "failing");
        assert_eq!(briefings["last_error_class"], "unread_backlog");
        assert_eq!(pipelines[0]["health_state"], "never_run");
        // They are not workers: the agent's own brief is untouched.
        assert!(WORKER_DESCRIPTORS.iter().all(|d| !ids.contains(&d.id)));
    }

    #[test]
    fn health_is_never_a_secret_carrier() {
        let mut inputs = health_fixture();
        inputs.rows.get_mut("council").unwrap().last_error_class =
            Some("Bearer sk-live-SECRET123".into());
        let flags = all_on();
        let mut workers = background_workers(Some(0), flags);
        attach_health(&mut workers, &inputs, flags, health_now());
        let body = serde_json::to_string(&workers).unwrap();
        assert!(
            !body.contains("SECRET123"),
            "an unrecognised stored class must be dropped, not echoed"
        );
    }

    /// Health recorded at an agent's completion point reaches the roster row
    /// through the same read the route makes (`health_inputs` -> `health_for`),
    /// over a throwaway data root. The full handler is not driven: it also
    /// probes worker binaries and reads the secret store, which a unit test has
    /// no business touching.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial]
    async fn recorded_health_flows_from_the_database_onto_the_worker_row() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let pool = state.session_manager().pool_clone().await.unwrap();
        for _ in 0..3 {
            agent_health::record(
                &pool,
                "council",
                agent_health::Outcome::Failed {
                    class: agent_health::ErrorClass::OverBudget,
                },
            )
            .await;
        }
        let inputs = health_inputs(&state, &[], Preconditions::default(), all_on()).await;
        let flags = all_on();
        let mut workers = background_workers(Some(0), flags);
        attach_health(&mut workers, &inputs, flags, chrono::Utc::now());
        let body = serde_json::to_value(&workers).unwrap();
        let council = body
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == "council")
            .unwrap();
        assert_eq!(council["health_state"], "failing");
        assert_eq!(council["last_error_class"], "over_budget");
        assert_eq!(council["consecutive_failures"], 3);
        assert!(council["last_attempt_at"].is_string());
        assert!(council["last_success_at"].is_null());
        assert_eq!(
            pipelines_health(&inputs, flags, chrono::Utc::now()).len(),
            PIPELINES.len()
        );
    }

    /// The durable notice over the real routes (no worker probes involved): a
    /// sent notice is pending until a client acknowledges it.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial]
    async fn the_health_notice_routes_serve_a_pending_notice_until_it_is_acknowledged() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let pool = state.session_manager().pool_clone().await.unwrap();
        let call = |method: &'static str, uri: &'static str| {
            let app = routes(state.clone());
            async move {
                let response = app
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(uri)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK, "{uri}");
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                serde_json::from_slice::<Value>(&bytes).unwrap()
            }
        };
        agent_health::ack_pending(&pool).await;
        assert!(call("GET", "/api/agents/health/notice").await["pending"].is_null());

        let view = HealthView {
            state: HealthState::Failing,
            last_success_at: None,
            last_attempt_at: None,
            last_error_class: Some("over_budget".into()),
            last_error_label: Some("refused: over budget".into()),
            consecutive_failures: 3,
            failing_since: None,
            paused_at: None,
            paused_reason: None,
            expected_cadence: Some("weekly".into()),
            expected_cadence_secs: Some(604_800),
            last_artifact: None,
            off_reason: None,
        };
        let item = agent_health::notice_item("council", "Council", &view).unwrap();
        let notice = agent_health::build_notice(vec![item]).unwrap();
        agent_health::mark_sent(&pool, &notice, "2026-11-25").await;
        let pending = call("GET", "/api/agents/health/notice").await;
        assert_eq!(pending["pending"]["subject"], "council");
        assert!(pending["pending"]["body"]
            .as_str()
            .unwrap()
            .contains("refused: over budget"));

        assert_eq!(
            call("POST", "/api/agents/health/notice/ack").await["ok"],
            true
        );
        assert!(call("GET", "/api/agents/health/notice").await["pending"].is_null());
    }

    #[test]
    fn workers_are_never_dispatchable_and_have_no_affordance() {
        let value =
            serde_json::to_value(background_workers(Some(3), FeatureFlags::default())).unwrap();
        let workers = value.as_array().unwrap();
        // The roster no longer filters on host config, so the count IS pinnable
        // now — the caveat this comment used to carry ("6 of 9 here, depends on
        // the machine") no longer applies. `every_worker_descriptor_reaches_the_roster`
        // owns that assertion; this one keeps the floor so "never dispatchable"
        // is not vacuously true over an empty list.
        assert_eq!(workers.len(), WORKER_DESCRIPTORS.len());
        assert!(
            !workers.is_empty(),
            "roster returned no workers, so the assertions below inspected nothing"
        );
        let known: Vec<&str> = permagent::agents::self_knowledge::WORKER_DESCRIPTORS
            .iter()
            .map(|d| d.id)
            .collect();
        for worker in workers {
            let id = worker["id"].as_str().expect("worker must carry an id");
            assert!(
                known.contains(&id),
                "roster returned {id:?}, which is not a WORKER_DESCRIPTORS id"
            );
        }
        for worker in workers {
            assert_eq!(worker["dispatchable"], false);
            assert!(worker.get("dispatch").is_none());
        }
    }

    #[test]
    fn unavailable_is_not_an_empty_success() {
        let value =
            serde_json::to_value(shape_live_state(Err("worker state reader failed".into())))
                .unwrap();
        assert_eq!(value["status"], "unavailable");
        assert!(!value["reason"].as_str().unwrap().is_empty());
        assert!(value.get("value").is_none());

        let value = serde_json::to_value(Secrets::Unavailable {
            reason: "keychain locked".into(),
        })
        .unwrap();
        assert_eq!(value["status"], "unavailable");
        assert!(!value["reason"].as_str().unwrap().is_empty());
        assert!(value.get("items").is_none());
    }

    #[test]
    fn bounds_are_explicit() {
        let (items, truncated) = bounded(vec![1, 2, 3], 2);
        assert_eq!(items, vec![1, 2]);
        assert!(truncated);
    }

    #[tokio::test]
    async fn roster_activity_reads_latest_attribution_in_one_batch() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let workers = background_workers(Some(0), FeatureFlags::default());
        assert!(matches!(
            recent_worker_activity(&pool, &workers).await,
            RecentWorkerActivity::Unavailable
        ));

        sqlx::query("CREATE TABLE activity_journal (id TEXT PRIMARY KEY, actor TEXT NOT NULL, ts TEXT NOT NULL, title TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO activity_journal (id, actor, ts, title) VALUES
            ('9', 'scheduler', '2026-11-26T00:00:00.000Z', 'Older'),
            ('1', 'scheduler', '2026-11-27T00:00:00.000Z', 'First on timestamp'),
            ('2', 'scheduler', '2026-11-27T00:00:00.000Z', 'Second on timestamp'),
            ('3', 'watcher', '2026-11-27T00:00:00.000Z', 'Watcher event'),
            ('4', 'system', '2026-11-28T00:00:00.000Z', 'Unattributed')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let activity = serde_json::to_value(recent_worker_activity(&pool, &workers).await).unwrap();
        assert_eq!(
            activity,
            json!({
                "status": "ok",
                "by_worker": {
                    "scheduler": {
                        "ts": "2026-11-27T00:00:00.000Z",
                        "title": "Second on timestamp",
                    },
                    "watcher": {
                        "ts": "2026-11-27T00:00:00.000Z",
                        "title": "Watcher event",
                    },
                },
            })
        );
    }

    #[test]
    fn secret_response_never_serializes_value() {
        let distinctive = "NEVER_LEAK_8d97d55c";
        let seeded = HashMap::from([(
            agent_identity::agent_secret_key("researcher", "token"),
            Value::String(distinctive.into()),
        )]);
        let shaped_secrets = secret_names_from_map("researcher", seeded);
        let roster = RosterResponse {
            workers: background_workers(Some(0), FeatureFlags::default()),
            recent_activity: RecentWorkerActivity::Unavailable,
            dispatch_roster: vec![DispatchPersona {
                key: "researcher".into(),
                display_name: "Researcher".into(),
                role: String::new(),
                engine: "internal_subagent".into(),
                cost_tier: "local_free".into(),
                workflow_role: None,
                availability: Availability::Available,
                grants: Grants::InheritGlobal,
                grants_enforced: true,
                secrets: shaped_secrets,
                gate: None,
            }],
            capabilities: capabilities(),
            pipelines: Vec::new(),
        };
        let detail =
            AgentDetail::Worker(background_workers(Some(0), FeatureFlags::default()).remove(0));
        let work = WorkReview {
            activity: ActivitySection {
                attribution: "actor_exact_match",
                result: ListSection::Ok {
                    items: Vec::new(),
                    truncated: false,
                },
            },
            goals: ListSection::Ok {
                items: Vec::new(),
                truncated: false,
            },
            spend: ListSection::Ok {
                items: Vec::new(),
                truncated: false,
            },
            scheduled_jobs: ListSection::Ok {
                items: Vec::new(),
                truncated: false,
            },
        };
        let response = SecretResponse {
            name: "token".into(),
            presence: "present",
        };
        for body in [
            serde_json::to_string(&roster).unwrap(),
            serde_json::to_string(&detail).unwrap(),
            serde_json::to_string(&work).unwrap(),
            serde_json::to_string(&response).unwrap(),
        ] {
            assert!(!body.contains(distinctive));
        }
    }

    #[test]
    fn globally_disabled_grant_is_rejected_by_validation() {
        let key = "definitely_disabled_agents_surface_extension";
        let error = validate_grants(Some(vec![key.into()])).unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert!(error.1.contains(key));
    }

    #[test]
    fn capabilities_have_unique_keys() {
        let capabilities = capabilities();
        let mut keys: Vec<_> = capabilities.iter().map(|item| &item.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), capabilities.len());
    }

    /// A key that is DECLARED but not set must report `declared` with
    /// `present: false`. Collapsing it into `not_declared` would tell the user
    /// the registry knows of no key to fill in — the opposite of the truth, and
    /// the whole reason this surface distinguishes three states. Both branches
    /// are asserted through the real mapping functions, not hand-built enum
    /// values, so a revert in `capabilities()` cannot pass this.
    #[test]
    fn declared_but_unset_is_absent_not_undeclared() {
        // A key no machine has. `present` is therefore knowably false here,
        // which a real registry key could not guarantee on a dev box.
        static NEVER_SET: &[RequiredSecretDef] = &[RequiredSecretDef {
            key: "PERMAGENT_AGENTS_SURFACE_KEY_THAT_IS_NEVER_SET_4f19c0",
            impact: SecretImpact::Degraded,
            unlocks: "Nothing; this exists only to pin the declared-and-absent state.",
        }];
        let declared = serde_json::to_value(platform_required_secrets(NEVER_SET)).unwrap();
        assert_eq!(declared["status"], "declared");
        assert_eq!(declared["items"][0]["present"], false);
        assert_eq!(declared["items"][0]["impact"], "degraded");
        assert!(!declared["items"][0]["unlocks"].as_str().unwrap().is_empty());

        let undeclared =
            serde_json::to_value(configured_required_secrets(false, Vec::new())).unwrap();
        assert_eq!(undeclared["status"], "not_declared");
        assert!(undeclared.get("items").is_none());
        assert_ne!(declared["status"], undeclared["status"]);
    }

    /// A capability whose registry entry declares nothing is a POSITIVE claim
    /// ("needs no secret"), so it is `declared` with zero items — while a
    /// configured transport that enumerates no env keys made no claim at all.
    /// The two look alike and mean opposite things.
    #[test]
    fn empty_declaration_and_no_declaration_are_not_the_same_answer() {
        let declares_nothing = serde_json::to_value(platform_required_secrets(&[])).unwrap();
        assert_eq!(declares_nothing["status"], "declared");
        assert_eq!(declares_nothing["items"].as_array().unwrap().len(), 0);

        // Sse / Builtin / Platform / Frontend / InlinePython carry no env_keys.
        for config in [
            ExtensionConfig::Sse {
                name: "x".into(),
                description: String::new(),
                uri: Some("http://localhost/x".into()),
            },
            ExtensionConfig::Frontend {
                name: "y".into(),
                description: String::new(),
                tools: Vec::new(),
                instructions: None,
                bundled: None,
                available_tools: Vec::new(),
            },
        ] {
            let declares_secret_metadata = matches!(
                config,
                ExtensionConfig::Stdio { .. } | ExtensionConfig::StreamableHttp { .. }
            );
            let (_, _, env_keys) = extension_fields(&config);
            let value = serde_json::to_value(configured_required_secrets(
                declares_secret_metadata,
                env_keys,
            ))
            .unwrap();
            assert_eq!(value["status"], "not_declared", "{:?}", config.name());
        }
    }

    /// The Financier's declaration must reach the API. This is the wiring the
    /// whole gap was about: without it the roster still answers `not_declared`
    /// and the user is never told which key to fill in.
    #[test]
    fn financier_declaration_reaches_the_roster() {
        let capabilities = serde_json::to_value(capabilities()).unwrap();
        let financier = capabilities
            .as_array()
            .unwrap()
            .iter()
            .find(|capability| capability["key"] == "finance")
            .expect("the Financier is a visible capability");
        let secrets = &financier["required_secrets"];
        assert_eq!(secrets["status"], "declared");
        let item = secrets["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == permagent::market_data::FUNDAMENTALS_KEY)
            .expect("the fundamentals key is declared");
        assert_eq!(item["impact"], "degraded");
        assert!(item["present"].is_boolean());
    }

    /// Presence-only, enforced on the SHAPE. `RequiredSecret` may never grow a
    /// field that could carry a value; the leak test above can only catch a
    /// value it happens to seed, this catches the field itself.
    #[test]
    fn required_secret_exposes_no_value_bearing_field() {
        let value = serde_json::to_value(RequiredSecret {
            name: "SOME_KEY".into(),
            present: true,
            impact: Some("degraded"),
            unlocks: Some("what it unlocks".into()),
        })
        .unwrap();
        let mut fields: Vec<&str> = value.as_object().unwrap().keys().map(|k| &**k).collect();
        fields.sort();
        assert_eq!(fields, vec!["impact", "name", "present", "unlocks"]);
    }

    /// A blank value is not a configured secret. Reporting one as present
    /// would tell the user to stop looking for a key the capability still
    /// refuses to use — `market_data`'s reader applies the same rule, and the
    /// two must not disagree about whether the Financier has its key.
    #[test]
    fn blank_value_is_absent_not_present() {
        assert!(!key_is_present(None, None));
        assert!(!key_is_present(Some("   ".into()), None));
        assert!(!key_is_present(None, Some(Value::String("".into()))));
        assert!(!key_is_present(Some("".into()), Some(Value::Null)));
        assert!(key_is_present(Some("k".into()), None));
        // A blank env var must not shadow a real stored secret.
        assert!(key_is_present(
            Some("".into()),
            Some(Value::String("k".into()))
        ));
    }

    /// REGRESSION. Before this change `background_workers` filtered on
    /// `worker_descriptor_visible`, so with `strix_enabled` off the Guard's row
    /// was absent from Settings → Agents entirely — the user had to switch the
    /// agent on before the page that switches it on would show it. The old code
    /// would return no `strix` row here at all and fail on the `expect`.
    #[test]
    fn gated_worker_is_listed_while_its_flag_is_off() {
        let value =
            serde_json::to_value(background_workers(Some(0), FeatureFlags::default())).unwrap();
        let guard = value
            .as_array()
            .unwrap()
            .iter()
            .find(|worker| worker["id"] == "strix")
            .expect("the Guard is listed while its flag is off");
        assert_eq!(guard["gate"]["config_key"], "strix_enabled");
        assert_eq!(guard["gate"]["enabled"], false);
    }

    /// The roster is now a pure function of WORKER_DESCRIPTORS, not of the
    /// host's config — which is what lets the count be pinned at all.
    #[test]
    fn every_worker_descriptor_reaches_the_roster() {
        let expected: Vec<&str> = WORKER_DESCRIPTORS.iter().map(|d| d.id).collect();
        for flags in [
            FeatureFlags::default(),
            FeatureFlags {
                playbook_enabled: true,
                concierge_enabled: true,
                strix_enabled: true,
                initiative_enabled: true,
                steward_scan_enabled: true,
                council_enabled: true,
            },
        ] {
            let rows = background_workers(Some(0), flags);
            assert_eq!(rows.len(), WORKER_DESCRIPTORS.len());
            let ids: Vec<&str> = rows.iter().map(|w| w.id.as_str()).collect();
            assert_eq!(ids, expected);
        }
    }

    /// REGRESSION. `visible_worker_descriptor(id, FeatureFlags::default())`
    /// returned `None` for a gated-off worker, so `GET /api/agents/playbook` and
    /// `GET /api/agents/strix/work` answered 404 — an absence reported as a
    /// not-found for an agent the daemon actually ships, and the 404 landed on
    /// the very page that carries the switch.
    ///
    /// `detail` and `work` need an `AppState` and are not driven here; what is
    /// driven is the whole of what they consult for a worker id — the lookup
    /// (`worker_descriptor`, which no longer takes flags at all, so the fix is
    /// structural) composed with the body `detail` returns
    /// (`background_worker`). The gated-off Guard must come back with its own
    /// switch attached, because that is what its page renders.
    #[test]
    fn worker_detail_and_work_resolve_while_the_flag_is_off() {
        let off = FeatureFlags::default();
        for id in ["playbook", "strix"] {
            let d = worker_descriptor(id).unwrap_or_else(|| panic!("{id} stopped resolving"));
            let body = serde_json::to_value(background_worker(d, Some(0), off)).unwrap();
            assert_eq!(body["id"], id);
            assert!(
                body["gate"]["config_key"].is_string(),
                "{id} resolved without the switch its page renders: {body}"
            );
            assert_eq!(body["gate"]["enabled"], false);
        }
        // The unknown id still 404s: the fix widened what exists, it did not
        // make every string an agent.
        assert!(worker_descriptor("no_such_worker_9f13").is_none());
    }

    /// REGRESSION. The persona key is `steward` while the descriptor id is
    /// `git_steward`; without the bridge the Steward's persona page — the page
    /// the user actually lands on — would carry no switch at all.
    #[test]
    fn gate_reaches_a_persona_under_its_own_key() {
        let persona = |key: &str| {
            let roster = agent_identity::default_roster();
            serde_json::to_value(dispatch_persona(
                key.to_string(),
                roster[key].clone(),
                Availability::Available,
                FeatureFlags::default(),
            ))
            .unwrap()
        };
        let steward = persona("steward");
        assert_eq!(steward["gate"]["config_key"], "steward_scan_enabled");
        assert_eq!(steward["gate"]["enabled"], false);

        let guard = persona("strix");
        assert_eq!(guard["gate"]["config_key"], "strix_enabled");
        assert_eq!(guard["gate"]["enabled"], false);
    }

    /// The key is PRESENT and null, never omitted: a client must be able to tell
    /// "this agent has no switch" from "the switch is off". An omitted field
    /// reads as `undefined` in the UI, which renders as a toggle claiming off.
    #[test]
    fn an_ungated_persona_serialises_gate_as_null() {
        let roster = agent_identity::default_roster();
        let persona = dispatch_persona(
            "claude_code".to_string(),
            roster["claude_code"].clone(),
            Availability::Available,
            FeatureFlags::default(),
        );
        assert!(persona.gate.is_none());
        let body = serde_json::to_string(&persona).unwrap();
        assert!(body.contains("\"gate\":null"), "{body}");
    }
}
