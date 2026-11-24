//! Sovereignty — the data-boundary enforcement layer.
//!
//! Permagent's sovereignty guarantee: when a context is marked *sovereign*,
//! inference for that context is constrained to **local models only**, and any
//! attempt to use a **cloud** provider is **blocked** (fail-closed) — sensitive
//! data provably never leaves this machine for cloud inference. Every cloud
//! inference call (blocked or allowed) is recorded in an append-only local
//! egress audit log. An audit-write failure is logged loudly with full
//! context and fails the allowed cloud call itself (fail-closed audit: no
//! unlogged egress).
//!
//! Enforcement is centralized in [`crate::providers::sovereign_guard`], the
//! decorator that wraps *every* provider minted by the factory
//! (`crate::providers::create*`). That is the single choke point: all inference
//! egress in the daemon flows through `Provider::stream` (with `complete` /
//! `complete_fast` / `generate_session_name` funneling into it), so guarding
//! `stream` there guards the whole surface. This module owns the *policy* state
//! (what is sovereign) and the *audit* store (what has left, and when).
//!
//! The local-vs-cloud distinction is [`DataLocality`], surfaced by
//! [`crate::providers::base::Provider::data_locality`]. It is **fail-closed**:
//! any provider that does not *prove* it runs on this machine is treated as
//! cloud egress.

use std::collections::HashSet;
use std::sync::atomic::{AtomicI8, Ordering};
use std::sync::{LazyLock, RwLock};

use sha2::{Digest, Sha256};
use sqlx::{Pool, Row, Sqlite};

use crate::config::{Config, ConfigError};
use crate::conversation::message::Message;

/// Config key for the global sovereign-mode switch. Because `Config::get_param`
/// checks the uppercased env var first, `SOVEREIGN_MODE=true` also works (handy
/// as a kill-switch / for tests).
pub const SOVEREIGN_MODE_KEY: &str = "sovereign_mode";

/// Config key: when true, the egress audit log captures the full prompt text
/// alongside the hash. Default false — only a SHA-256 content hash is stored.
pub const SOVEREIGN_CAPTURE_PROMPTS_KEY: &str = "sovereign_capture_prompts";

/// Legacy config key retained for compatibility. Audit persistence is now a
/// non-disableable precondition for allowed cloud inference, regardless of
/// this setting.
pub const SOVEREIGN_STRICT_AUDIT_KEY: &str = "sovereign_strict_audit";

/// Prefix on the block error message so callers, the UI, and tests can
/// recognize a sovereign refusal without a dedicated `ProviderError` variant.
pub const SOVEREIGN_BLOCK_PREFIX: &str = "[sovereign]";

/// Self-knowledge: the sovereignty boundary as a guardrail the agent is
/// *subject to* and must be able to describe — what sovereign mode does, when
/// it engages, and what to do when a cloud call is refused. Aggregated by
/// `crate::agents::self_knowledge::GUARD_DESCRIPTORS`.
///
/// Always-visible (NOT render-gated on the mode), matching the other guards:
/// this machinery is standing policy, not a flag-gated experiment — the egress
/// audit records cloud inference even with the mode off, so there is no single
/// "off" bit to gate on, and gating on the toggle would hide exactly the
/// knowledge needed to offer the boundary when the user asks for it. Static (no
/// live "currently on/off" line): the guard render path is editorial by design.
/// The live signal is the refusal itself, which carries
/// [`SOVEREIGN_BLOCK_PREFIX`] and reaches the agent exactly when it matters.
///
/// The prose deliberately claims neither per-session sovereignty nor blanket
/// egress auditing. [`mark_session_sovereign`] has no production caller (no
/// route, no UI control, no project flag sets it) and three cloud paths — the
/// Guard's code scanner and the two analytics paths — bypass the audit entirely.
/// If either gap is closed, restore the corresponding sentence here.
pub const SELF_KNOWLEDGE_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "sovereignty_guard",
        display_name: "Sovereignty guard",
        category: crate::agents::self_knowledge::FeatureCategory::Guard,
        what_it_does:
            "A fail-closed data boundary at the provider layer. When sovereign mode is on — Settings → \
             Privacy & data, or SOVEREIGN_MODE=true in config — every cloud \
             inference call is refused before any data leaves this machine, and only local models \
             (the built-in local-inference provider, or Ollama on localhost) may run; the mesh \
             side-path is refused the same way. Independently of the toggle, every cloud \
             inference call — blocked or allowed — is recorded in an append-only local egress \
             audit log the user can read in Settings → Privacy & data, and a strict-audit option \
             (SOVEREIGN_STRICT_AUDIT) refuses an allowed cloud call whose audit write failed \
             rather than let egress go unlogged. Provider inference is all that audit covers \
             today: the Guard's own code scanner, which sends the user's source to a cloud model, \
             and analytics egress both reach the network outside it — they honour the sovereign \
             toggle but write no audit row, so a quiet audit log is not proof nothing left",
        why_it_matters:
            "A refusal starting with [sovereign] is this boundary working, not an outage: tell the user plainly that this context is sovereign so the request stayed on this machine, and offer the local routes — a local model through Ollama or the built-in local-inference provider — or the Settings toggle if they explicitly choose to allow cloud egress again. Never try to work around the block by re-sending the same content through another provider, session, or worker; the boundary is enforced in code at the single choke point every provider call flows through",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[],
    };

/// Self-knowledge descriptor for the **sovereign controls** in Settings.
/// The standalone Governance surface was retired (2026-08 ruling) and its
/// panels folded into Settings: Spend (per-session/per-project cost and the
/// budget ceilings), Sovereignty (the data-boundary toggle and the egress
/// audit log), Models (the worker roster and primary-model readout), and
/// Autonomy (the pending-approvals strip). Co-located with the sovereignty
/// spine because the egress-audit "pull-the-cable" viewer is the headline
/// control. Enforced locally on the user's own machine — not by any cloud
/// admin.
pub const GOVERNANCE_SURFACE_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "governance",
        display_name: "Sovereign controls (Settings)",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does:
            "The controls the user governs about their own machine: the \
             Spend segment of the History tab (per-session and per-project token and dollar consumption drawn from \
             the cost ledger, a running total, and the optional session and per-task budget \
             ceilings that gate through the Decision Inbox), Settings → Privacy & data (the \
             on/off data-boundary 'pull the cable' control plus the append-only egress audit \
             log — every cloud INFERENCE call that was allowed or blocked, when, and of what \
             kind; the Guard's code scanner and analytics egress are not in it, so a quiet log \
             is not proof nothing left), Settings → \
             Models (the active primary model and which model each role dispatches to), \
             Settings → Agents (the worker roster and the Guard's security-sweep toggle), and \
             Settings → Autonomy & guardrails (the \
             pending-approvals strip and the tool-approval trust level itself)",
        why_it_matters:
            "This is where the user answers 'what is this costing me, what has left my machine, \
             what am I running, and what needs my sign-off' — on their own terms. When they ask \
             about spend, want a budget cap, worry about what data left the machine, or ask \
             which model a role uses, bring them to the matching place (History → Spend, \
             Settings → Privacy & data, Models, Agents, or Autonomy & guardrails). These are controls the user owns and enforces \
             locally; they are not org administration and not a place other people manage",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[crate::agents::self_knowledge::TeachingStep {
            title: "Open the sovereign controls",
            body: "Show the user the sovereign controls in Settings → Privacy & data — the \
                   data boundary and egress audit log, with Spend under History and the worker roster \
                   under Models — and point out that everything here is enforced \
                   locally on their machine, not by any cloud admin.",
            open_surface: Some(crate::agents::self_knowledge::SurfaceRef {
                tab: "Settings",
                section: Some("sovereignty"),
            }),
            confirm: None,
        }],
    };

// ── Local vs cloud identity ─────────────────────────────────────────────────

/// Where a model's inference physically runs — the load-bearing local-vs-cloud
/// distinction. **Fail-closed:** anything not *provably* local is [`Cloud`].
///
/// [`Cloud`]: DataLocality::Cloud
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataLocality {
    /// Runs on this machine (in-process llama.cpp, or a loopback Ollama). Data
    /// stays local; using it is never an egress.
    Local,
    /// Runs off this machine (a third-party cloud API, a CLI that ships the
    /// prompt to a vendor, or a non-loopback host). Using it egresses the
    /// prompt.
    Cloud,
}

impl DataLocality {
    pub fn is_local(self) -> bool {
        matches!(self, DataLocality::Local)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DataLocality::Local => "local",
            DataLocality::Cloud => "cloud",
        }
    }
}

// ── Global sovereign mode (cached) ──────────────────────────────────────────

// -1 = not yet loaded, 0 = off, 1 = on. Cached so the provider hot path never
// re-parses config.yaml per inference call (`get_param` is not cached).
static GLOBAL_MODE_CACHE: AtomicI8 = AtomicI8::new(-1);

/// Is process-wide sovereign mode on? Cheap (cached atomic after first read).
/// When on, *all* cloud inference in the process is blocked and audited.
pub fn global_sovereign_mode() -> bool {
    match GLOBAL_MODE_CACHE.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let on = Config::global()
                .get_param::<bool>(SOVEREIGN_MODE_KEY)
                .unwrap_or(false);
            GLOBAL_MODE_CACHE.store(i8::from(on), Ordering::Relaxed);
            on
        }
    }
}

/// Set (and persist) process-wide sovereign mode, updating the cache.
pub fn set_global_sovereign_mode(on: bool) -> Result<(), ConfigError> {
    Config::global().set_param(SOVEREIGN_MODE_KEY, on)?;
    GLOBAL_MODE_CACHE.store(i8::from(on), Ordering::Relaxed);
    Ok(())
}

/// Invalidate the cached global-mode value so the next read reloads from config
/// (used after an external config change, and by tests).
pub fn invalidate_global_mode_cache() {
    GLOBAL_MODE_CACHE.store(-1, Ordering::Relaxed);
}

// ── Session sovereignty registry ────────────────────────────────────────────

// Sessions explicitly marked sovereign (e.g. because their project is
// sovereign) even when global mode is off. Populated at session/agent setup;
// read in the provider hot path by `session_id`.
static SOVEREIGN_SESSIONS: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Mark a session as sovereign (local-only). Idempotent.
pub fn mark_session_sovereign(session_id: &str) {
    if let Ok(mut set) = SOVEREIGN_SESSIONS.write() {
        set.insert(session_id.to_string());
    }
}

/// Clear a session's sovereign mark. Idempotent.
pub fn unmark_session_sovereign(session_id: &str) {
    if let Ok(mut set) = SOVEREIGN_SESSIONS.write() {
        set.remove(session_id);
    }
}

/// Is this specific session marked sovereign?
pub fn is_session_sovereign(session_id: &str) -> bool {
    SOVEREIGN_SESSIONS
        .read()
        .map(|s| s.contains(session_id))
        .unwrap_or(false)
}

/// The load-bearing predicate: is inference for this context constrained to
/// local models? True if global sovereign mode is on **or** the session is
/// marked sovereign.
pub fn is_context_sovereign(session_id: &str) -> bool {
    global_sovereign_mode() || is_session_sovereign(session_id)
}

/// The error message returned when a cloud provider is blocked for a sovereign
/// context. Prefixed with [`SOVEREIGN_BLOCK_PREFIX`] for recognition.
pub fn sovereign_block_message(provider: &str, model: &str) -> String {
    format!(
        "{SOVEREIGN_BLOCK_PREFIX} cloud provider '{provider}' (model '{model}') is blocked: \
         this context is sovereign (local-only). No conversation data will leave this machine \
         for cloud inference. Switch to a local model (Ollama on localhost, or the built-in \
         local-inference provider) to continue."
    )
}

// ── Fail-closed audit errors ────────────────────────────────────────────────

/// Return the legacy strict-audit setting for compatibility with existing
/// configuration/status surfaces. Allowed cloud inference now fails closed on
/// audit errors regardless of this value.
pub fn strict_audit_enabled() -> bool {
    Config::global()
        .get_param::<bool>(SOVEREIGN_STRICT_AUDIT_KEY)
        .unwrap_or(false)
}

/// The error message when a failed audit write refuses an unlogged cloud call.
/// Carries [`SOVEREIGN_BLOCK_PREFIX`] so the UI and callers recognize it as a
/// sovereignty refusal. Honest by construction: the guard writes the audit row
/// *before* delegating to the inner provider, so when this fires no bytes have
/// left the machine.
pub fn audit_block_message(provider: &str, model: &str) -> String {
    format!(
        "{SOVEREIGN_BLOCK_PREFIX} cloud call refused: could not write the required egress audit \
         record for provider '{provider}' (model '{model}'). The request was not sent. Restore \
         the audit store (spectral db) to proceed."
    )
}

// ── Egress audit log ────────────────────────────────────────────────────────

/// What kind of content left (or was blocked from leaving) the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressKind {
    /// A prompt-completion / streaming inference call.
    Inference,
    /// An embedding request.
    Embedding,
    /// A product-analytics telemetry POST (e.g. the session-started event).
    /// Permagent's OWN usage beacon about the user — not the user's analytics.
    Telemetry,
    /// Pulling the USER'S OWN site analytics into Permagent: a project's
    /// first-party analytics drain, or a connected analytics provider's stats
    /// API. Inbound data the user owns, so it must not be counted as
    /// "telemetry" (~74k of 76k "telemetry" audit rows were these drains).
    AnalyticsPull,
    /// An agentic code scanner driving its own cloud model over the user's source.
    CodeScan,
    /// A crash-report upload (no ambient path exists today; a future one must
    /// flow through the same boundary — see [`guard_outbound_egress`]).
    CrashReport,
    /// Fetching the public model price list (models.dev) so cost accounting
    /// does not go stale. Carries no user content — the request is a plain GET
    /// of a public file — but it is still an outbound connection, so it is
    /// audited and suppressed in sovereign mode like the rest.
    PricingRefresh,
    /// Listing a provider's available models (`GET /v1/models`, `api/tags`) so
    /// new models appear without a manual refresh. Sends only the user's own
    /// provider credential to that provider's own endpoint, no prompt content,
    /// but it is still an outbound connection: audited and suppressed in
    /// sovereign mode.
    ModelDiscovery,
    /// A cloud media-generation request (text-to-image today): the user's
    /// prompt text goes to a third-party image model. Not inference through
    /// the provider choke point, so it calls [`guard_session_egress`] itself.
    MediaGeneration,
}

impl EgressKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EgressKind::Inference => "inference",
            EgressKind::Embedding => "embedding",
            EgressKind::Telemetry => "telemetry",
            EgressKind::AnalyticsPull => "analytics_pull",
            EgressKind::CodeScan => "code_scan",
            EgressKind::CrashReport => "crash_report",
            EgressKind::PricingRefresh => "pricing_refresh",
            EgressKind::ModelDiscovery => "model_discovery",
            EgressKind::MediaGeneration => "media_generation",
        }
    }
}

/// A single cloud-egress event to record. Built by the guard at the choke
/// point.
#[derive(Debug, Clone)]
pub struct EgressRecord {
    pub provider: String,
    pub model: String,
    pub session_id: String,
    pub project_id: Option<String>,
    pub kind: EgressKind,
    /// True if this egress was *blocked* (sovereign context); false if allowed.
    pub blocked: bool,
    /// SHA-256 hex of the prompt content (always present).
    pub content_hash: String,
    /// Full prompt text, only when `sovereign_capture_prompts` is enabled.
    pub prompt: Option<String>,
}

/// A row read back from the egress audit log (wire-friendly, camelCase JSON).
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressLogEntry {
    pub id: String,
    pub ts: String,
    pub provider: String,
    pub model: String,
    pub session_id: Option<String>,
    pub project_id: Option<String>,
    pub kind: String,
    pub blocked: bool,
    pub content_hash: String,
    pub prompt: Option<String>,
}

/// Is full-prompt capture enabled? (Default false — hash only.)
pub fn capture_prompts_enabled() -> bool {
    Config::global()
        .get_param::<bool>(SOVEREIGN_CAPTURE_PROMPTS_KEY)
        .unwrap_or(false)
}

/// Render a prompt (system + messages) to a single canonical string for hashing
/// and (optionally) capture.
pub fn render_prompt(system: &str, messages: &[Message]) -> String {
    let mut out = String::with_capacity(system.len() + 32);
    out.push_str("system:\n");
    out.push_str(system);
    for m in messages {
        out.push_str("\n\n");
        // `==` (not `match`) so we never move `role` out of the `&Message`.
        out.push_str(if m.role == rmcp::model::Role::User {
            "user:\n"
        } else {
            "assistant:\n"
        });
        out.push_str(&m.as_concat_text());
    }
    out
}

/// SHA-256 hex of a system+messages prompt.
pub fn hash_prompt(system: &str, messages: &[Message]) -> String {
    hash_str(&render_prompt(system, messages))
}

/// SHA-256 hex of a batch of embedding inputs.
pub fn hash_texts(texts: &[String]) -> String {
    hash_str(&texts.join("\n"))
}

fn hash_str(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    hex::encode(h.finalize())
}

/// Insert one egress event (pure — takes an explicit pool; used by the
/// convenience wrapper and by tests).
pub async fn record_egress_row(pool: &Pool<Sqlite>, rec: &EgressRecord) -> anyhow::Result<()> {
    let id = uuid::Uuid::now_v7().to_string();
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    sqlx::query(
        "INSERT INTO egress_audit \
         (id, ts, provider, model, session_id, project_id, kind, blocked, content_hash, prompt) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(ts)
    .bind(rec.provider.as_str())
    .bind(rec.model.as_str())
    .bind(rec.session_id.as_str())
    .bind(rec.project_id.as_deref())
    .bind(rec.kind.as_str())
    .bind(i64::from(rec.blocked))
    .bind(rec.content_hash.as_str())
    .bind(rec.prompt.as_deref())
    .execute(pool)
    .await?;
    Ok(())
}

/// Read the most recent egress events, newest first (pure — explicit pool).
pub async fn recent_egress_rows(
    pool: &Pool<Sqlite>,
    limit: i64,
) -> anyhow::Result<Vec<EgressLogEntry>> {
    let rows = sqlx::query(
        "SELECT id, ts, provider, model, session_id, project_id, kind, blocked, content_hash, prompt \
         FROM egress_audit ORDER BY ts DESC, id DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| EgressLogEntry {
            id: r.get("id"),
            ts: r.get("ts"),
            provider: r.get("provider"),
            model: r.get("model"),
            session_id: r.get("session_id"),
            project_id: r.get("project_id"),
            kind: r.get("kind"),
            blocked: r.get::<i64, _>("blocked") != 0,
            content_hash: r.get("content_hash"),
            prompt: r.get("prompt"),
        })
        .collect())
}

/// Record a cloud-egress event to the always-on audit log. On write failure
/// (row insert failed, or no db pool at all) the full egress context is logged
/// at `error` under target "sovereignty" — an unlogged cloud call is a lying
/// audit, and it must be loud in the daemon log — and the error is returned.
/// The inference guard treats success as a non-disableable precondition for
/// allowed cloud egress. Obtains the shared spectral pool via the global
/// session manager, so it is callable from anywhere (including the provider
/// layer).
pub async fn record_egress(rec: EgressRecord) -> anyhow::Result<()> {
    let result = match crate::session::SessionManager::instance()
        .pool_clone()
        .await
    {
        Ok(pool) => record_egress_row(&pool, &rec).await,
        Err(e) => Err(e.context("egress audit unavailable (no db pool)")),
    };
    if let Err(e) = &result {
        // `{:#}` keeps the whole context chain on one log line.
        let error_chain = format!("{e:#}");
        tracing::error!(
            target: "sovereignty",
            provider = %rec.provider,
            model = %rec.model,
            session_id = %rec.session_id,
            kind = rec.kind.as_str(),
            blocked = rec.blocked,
            error = %error_chain,
            "failed to write egress audit row — this cloud call is NOT in the egress audit log"
        );
    }
    result
}

/// Read recent egress events via the shared spectral pool.
pub async fn recent_egress(limit: i64) -> anyhow::Result<Vec<EgressLogEntry>> {
    let pool = crate::session::SessionManager::instance()
        .pool_clone()
        .await?;
    recent_egress_rows(&pool, limit).await
}

// ── Non-inference outbound egress ───────────────────────────────────────────

/// Pure policy for non-inference outbound egress (telemetry, crash-report
/// upload, analytics fetch, or code scan) under the sovereign boundary (#327).
/// Given whether the process is in sovereign mode, decide whether the caller
/// MAY send, and build the audit record to write either way. Under sovereign
/// mode the egress is **hard-suppressed** — `allowed = false` and
/// `record.blocked = true` — so non-inference egress fails closed exactly like
/// cloud inference. Split out from [`guard_outbound_egress`] so the decision is
/// unit-testable without touching process-global state.
///
/// `destination` is the endpoint URL or model (recorded as the `provider`),
/// `label` a short label (recorded as the `model`); the audit hashes the
/// destination rather than any payload, so no request content is stored.
pub fn plan_outbound_egress(
    kind: EgressKind,
    destination: &str,
    label: &str,
    sovereign: bool,
) -> (bool, EgressRecord) {
    let rec = EgressRecord {
        provider: destination.to_string(),
        model: label.to_string(),
        session_id: "-".to_string(),
        project_id: None,
        kind,
        blocked: sovereign,
        content_hash: hash_str(destination),
        prompt: None,
    };
    (!sovereign, rec)
}

/// Guard non-inference outbound egress (telemetry, crash-report upload,
/// analytics fetch, or code scan) under the global sovereign boundary and
/// record it to the append-only egress audit log (#327).
///
/// `destination` maps to the record's `provider` column; `label` maps to its
/// `model` column. Returns `true` if the caller may send (not sovereign),
/// `false` if it must **hard-suppress** the egress (sovereign mode on or audit
/// write failure).
/// Either way an audit row is attempted (`blocked = sovereign`), bringing
/// all outbound egress under the same no-unlogged-egress boundary as inference.
pub async fn guard_outbound_egress(kind: EgressKind, destination: &str, label: &str) -> bool {
    let sovereign = global_sovereign_mode();
    let (allowed, rec) = plan_outbound_egress(kind, destination, label, sovereign);
    // Recorded BEFORE the `allowed` test rather than `&&`-ed after it: a
    // blocked call that writes no row is half the audit missing, and "blocked
    // or allowed" is the whole promise. `record_egress` logs failures loudly;
    // suppress rather than crash the caller, but never permit unaudited egress.
    let audited = record_egress(rec).await.is_ok();
    allowed && audited
}

/// Pure policy for an outbound request made ON BEHALF OF A SESSION that is not
/// provider inference (cloud media generation). Unlike
/// [`plan_outbound_egress`] it honours per-session sovereignty as well as the
/// global mode (`sovereign` is [`is_context_sovereign`] for the session), and
/// the record carries the session id and a hash of the user content sent —
/// plus the content itself only when prompt capture is on, exactly like the
/// inference guard.
pub fn plan_session_egress(
    kind: EgressKind,
    session_id: &str,
    destination: &str,
    label: &str,
    content: &str,
    sovereign: bool,
    capture_prompt: bool,
) -> (bool, EgressRecord) {
    let rec = EgressRecord {
        provider: destination.to_string(),
        model: label.to_string(),
        session_id: session_id.to_string(),
        project_id: None,
        kind,
        blocked: sovereign,
        content_hash: hash_str(content),
        prompt: capture_prompt.then(|| content.to_string()),
    };
    (!sovereign, rec)
}

/// Guard a session's non-inference cloud request (media generation) and record
/// it to the append-only egress audit log, blocked or allowed. Returns `true`
/// only when the session is not sovereign AND the audit row was written —
/// fail-closed, like [`guard_outbound_egress`]. Call it as the LAST step before
/// the request leaves, so an "allowed" row means the request was sent.
pub async fn guard_session_egress(
    kind: EgressKind,
    session_id: &str,
    destination: &str,
    label: &str,
    content: &str,
) -> bool {
    let (allowed, rec) = plan_session_egress(
        kind,
        session_id,
        destination,
        label,
        content,
        is_context_sovereign(session_id),
        capture_prompts_enabled(),
    );
    let audited = record_egress(rec).await.is_ok();
    allowed && audited
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn mem_pool() -> Pool<Sqlite> {
        // Mirror the proven in-memory test-pool idiom (see `activity_journal`
        // tests): `init_spectral_db` builds the full schema, which now includes
        // the `egress_audit` table + its append-only triggers.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite pool");
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .expect("spectral schema init");
        pool
    }

    #[test]
    fn data_locality_fail_closed_semantics() {
        assert!(DataLocality::Local.is_local());
        assert!(!DataLocality::Cloud.is_local());
        assert_eq!(DataLocality::Local.as_str(), "local");
        assert_eq!(DataLocality::Cloud.as_str(), "cloud");
    }

    #[test]
    fn session_registry_marks_and_clears() {
        let sid = "sess-registry-unit-test";
        assert!(!is_session_sovereign(sid));
        mark_session_sovereign(sid);
        assert!(is_session_sovereign(sid));
        assert!(is_context_sovereign(sid));
        unmark_session_sovereign(sid);
        assert!(!is_session_sovereign(sid));
    }

    #[test]
    fn content_hash_is_stable_and_sensitive() {
        let a = hash_texts(&["hello".to_string()]);
        let b = hash_texts(&["hello".to_string()]);
        let c = hash_texts(&["world".to_string()]);
        assert_eq!(a, b, "same input hashes identically");
        assert_ne!(a, c, "different input hashes differently");
        assert_eq!(a.len(), 64, "sha256 hex is 64 chars");
    }

    /// The self-knowledge descriptor narrates both halves of the guarantee
    /// (fail-closed local-only inference + always-on egress audit) and teaches
    /// recognition of the REAL refusal prefix — asserted against the constant
    /// itself so the prose cannot drift from the wire format.
    #[test]
    fn self_knowledge_descriptor_narrates_the_boundary() {
        use crate::agents::self_knowledge::{FeatureCategory, StateSource};
        let d = SELF_KNOWLEDGE_FEATURE;
        assert_eq!(d.id, "sovereignty_guard");
        assert_eq!(d.category, FeatureCategory::Guard);
        assert_eq!(
            d.state_source,
            StateSource::Static,
            "guards render editorially; per-context truth cannot be claimed globally"
        );
        assert!(
            d.why_it_matters.contains(SOVEREIGN_BLOCK_PREFIX),
            "the descriptor must teach the agent to recognize a {SOVEREIGN_BLOCK_PREFIX} refusal"
        );
        assert!(
            d.what_it_does.contains("fail-closed") && d.what_it_does.contains("refused"),
            "must narrate fail-closed local-only inference"
        );
        assert!(
            d.what_it_does.contains("egress audit"),
            "must narrate the always-on egress audit"
        );
        assert!(
            d.why_it_matters.contains("Never try to work around"),
            "must instruct the agent to never circumvent the boundary"
        );
    }

    #[test]
    fn block_message_carries_prefix_and_names() {
        let msg = sovereign_block_message("anthropic", "claude-x");
        assert!(msg.starts_with(SOVEREIGN_BLOCK_PREFIX));
        assert!(msg.contains("anthropic"));
        assert!(msg.contains("claude-x"));
    }

    #[test]
    fn audit_failure_message_carries_prefix_and_names() {
        let msg = audit_block_message("openai", "gpt-x");
        assert!(
            msg.starts_with(SOVEREIGN_BLOCK_PREFIX),
            "audit refusal must be recognizable as a sovereignty refusal"
        );
        assert!(msg.contains("openai"));
        assert!(msg.contains("gpt-x"));
        assert!(
            msg.contains("could not write the required egress audit record"),
            "message must explain the non-disableable audit requirement"
        );
    }

    /// A closed pool is the cleanest simulation of "the audit store is gone"
    /// (daemon db wedged/unwritable): the insert must surface an Err — which
    /// the `record_egress` wrapper logs with full context and hands to the
    /// guard — not silently vanish.
    #[tokio::test]
    async fn egress_write_failure_surfaces_an_error() {
        let pool = mem_pool().await;
        pool.close().await;
        let rec = EgressRecord {
            provider: "anthropic".to_string(),
            model: "claude-x".to_string(),
            session_id: "s-closed-pool".to_string(),
            project_id: None,
            kind: EgressKind::Inference,
            blocked: false,
            content_hash: "deadbeef".to_string(),
            prompt: None,
        };
        let result = record_egress_row(&pool, &rec).await;
        assert!(
            result.is_err(),
            "a write against a closed pool must error, not silently succeed"
        );
    }

    #[tokio::test]
    async fn egress_row_roundtrip_and_append_only() {
        let pool = mem_pool().await;
        let rec = EgressRecord {
            provider: "anthropic".to_string(),
            model: "claude-x".to_string(),
            session_id: "s1".to_string(),
            project_id: Some("p1".to_string()),
            kind: EgressKind::Inference,
            blocked: false,
            content_hash: "abc123".to_string(),
            prompt: None,
        };
        record_egress_row(&pool, &rec).await.unwrap();

        let rows = recent_egress_rows(&pool, 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider, "anthropic");
        assert_eq!(rows[0].model, "claude-x");
        assert_eq!(rows[0].kind, "inference");
        assert!(!rows[0].blocked);
        assert_eq!(rows[0].content_hash, "abc123");

        // Append-only: the DB itself must reject UPDATE and DELETE so the audit
        // cannot be quietly rewritten (a deletable log is a lying log).
        let upd = sqlx::query("UPDATE egress_audit SET provider = 'x'")
            .execute(&pool)
            .await;
        assert!(upd.is_err(), "egress_audit must reject UPDATE");
        let del = sqlx::query("DELETE FROM egress_audit").execute(&pool).await;
        assert!(del.is_err(), "egress_audit must reject DELETE");
    }

    /// Media generation sends the user's prompt to a cloud image model. In a
    /// sovereign context it must be refused AND recorded as blocked, with the
    /// session id and only a hash of the prompt (no capture by default).
    #[tokio::test]
    async fn media_generation_is_refused_and_audited_in_a_sovereign_session() {
        let pool = mem_pool().await;
        assert_eq!(EgressKind::MediaGeneration.as_str(), "media_generation");

        let prompt = "a lighthouse at dusk";
        let (allowed, rec) = plan_session_egress(
            EgressKind::MediaGeneration,
            "sess-media",
            "https://api.openai.com/v1/images/generations",
            "openai/gpt-image-2.6-flare",
            prompt,
            /* sovereign */ true,
            /* capture */ false,
        );
        assert!(!allowed, "a sovereign session must refuse cloud media generation");
        assert!(rec.blocked);
        assert_eq!(rec.session_id, "sess-media");
        assert_eq!(rec.content_hash, hash_str(prompt));
        assert!(rec.prompt.is_none(), "the prompt is hashed, not stored, by default");
        record_egress_row(&pool, &rec).await.unwrap();

        let (allowed, rec) = plan_session_egress(
            EgressKind::MediaGeneration,
            "sess-open",
            "https://api.openai.com/v1/images/generations",
            "openai/gpt-image-2.6-flare",
            prompt,
            /* sovereign */ false,
            /* capture */ true,
        );
        assert!(allowed);
        assert!(!rec.blocked);
        assert_eq!(rec.prompt.as_deref(), Some(prompt), "capture on stores the prompt");
        record_egress_row(&pool, &rec).await.unwrap();

        let rows = recent_egress_rows(&pool, 10).await.unwrap();
        let blocked = rows
            .iter()
            .find(|r| r.session_id.as_deref() == Some("sess-media"))
            .unwrap();
        assert_eq!(blocked.kind, "media_generation");
        assert!(blocked.blocked);
    }

    /// Per-session sovereignty reaches the session guard (the global-only
    /// [`guard_outbound_egress`] cannot see it).
    #[test]
    fn a_session_marked_sovereign_is_sovereign_for_the_session_guard() {
        let sid = "sess-media-registry-unit-test";
        mark_session_sovereign(sid);
        assert!(is_context_sovereign(sid));
        unmark_session_sovereign(sid);
    }

    #[test]
    fn telemetry_and_crash_egress_kinds_render_stable_strings() {
        assert_eq!(EgressKind::Telemetry.as_str(), "telemetry");
        assert_eq!(EgressKind::CrashReport.as_str(), "crash_report");
        // The user's own analytics drains are a distinct kind, never "telemetry".
        assert_eq!(EgressKind::AnalyticsPull.as_str(), "analytics_pull");
        assert_ne!(
            EgressKind::AnalyticsPull.as_str(),
            EgressKind::Telemetry.as_str()
        );
    }

    /// The load-bearing #327 guarantee at the policy layer: under sovereign mode
    /// a would-be crash-report upload is HARD-SUPPRESSED and recorded as blocked;
    /// with the mode off the same egress is allowed and recorded as not blocked.
    /// Uses the pure planner + an in-memory audit pool so it is race-free (no
    /// process-global sovereign flag to mutate).
    #[tokio::test]
    async fn sovereign_mode_suppresses_and_audits_a_would_be_upload() {
        let pool = mem_pool().await;

        // Sovereign context: a crash-report upload must be suppressed + audited.
        let (allowed, rec) = plan_outbound_egress(
            EgressKind::CrashReport,
            "https://glitchtip.example/api/store/",
            "crash_report",
            /* sovereign */ true,
        );
        assert!(!allowed, "sovereign mode must hard-suppress the upload");
        assert!(
            rec.blocked,
            "the suppressed upload must be recorded blocked"
        );
        assert!(rec.prompt.is_none(), "no payload/user content is stored");
        record_egress_row(&pool, &rec).await.unwrap();

        // Non-sovereign context: a telemetry POST is allowed + audited (allowed).
        let (allowed2, rec2) = plan_outbound_egress(
            EgressKind::Telemetry,
            "https://us.i.posthog.com/capture/",
            "session_started",
            /* sovereign */ false,
        );
        assert!(allowed2, "with sovereign mode off the POST is allowed");
        assert!(!rec2.blocked, "an allowed egress is recorded not-blocked");
        record_egress_row(&pool, &rec2).await.unwrap();

        // Both attempts are in the append-only audit log — no unlogged egress.
        let rows = recent_egress_rows(&pool, 10).await.unwrap();
        assert_eq!(rows.len(), 2, "both egress attempts were audited");
        let crash = rows.iter().find(|r| r.kind == "crash_report").unwrap();
        assert!(crash.blocked, "the sovereign-suppressed upload is blocked");
        let telem = rows.iter().find(|r| r.kind == "telemetry").unwrap();
        assert!(!telem.blocked, "the allowed telemetry POST is not blocked");
    }

    /// The Guard's scanner drives its OWN cloud model over the user's whole
    /// source tree. That path used to gate on the sovereign flag and record
    /// nothing, so a scan was egress the audit log could not see; both
    /// outcomes must now land in it.
    #[tokio::test]
    async fn a_code_scan_is_audited_whether_blocked_or_allowed() {
        let pool = mem_pool().await;
        assert_eq!(EgressKind::CodeScan.as_str(), "code_scan");

        let (allowed, rec) = plan_outbound_egress(
            EgressKind::CodeScan,
            "anthropic/claude-haiku-4-5-20251001",
            "sovereign-project",
            /* sovereign */ true,
        );
        assert!(!allowed, "sovereign mode must hard-suppress the scan");
        assert!(rec.blocked, "the suppressed scan must be recorded blocked");
        assert!(rec.prompt.is_none(), "no scanned source is stored");
        record_egress_row(&pool, &rec).await.unwrap();

        let (allowed, rec) = plan_outbound_egress(
            EgressKind::CodeScan,
            "anthropic/claude-haiku-4-5-20251001",
            "allowed-project",
            /* sovereign */ false,
        );
        assert!(allowed, "with sovereign mode off the scan is allowed");
        assert!(!rec.blocked, "an allowed scan is recorded not-blocked");
        record_egress_row(&pool, &rec).await.unwrap();

        let rows = recent_egress_rows(&pool, 10).await.unwrap();
        let scans: Vec<_> = rows.iter().filter(|row| row.kind == "code_scan").collect();
        assert_eq!(scans.len(), 2, "both scan decisions were audited");
        assert!(scans.iter().any(|row| row.blocked));
        assert!(scans.iter().any(|row| !row.blocked));
    }
}
