//! Librarian scheduling, warm-load loop, schedule config persistence,
//! status endpoint, and the "run now" manual trigger.

use crate::routes::errors::ErrorResponse;
use axum::{http::StatusCode, Json};
use serde::{Deserialize, Serialize};

use super::consolidation::run_consolidation_scan_blocking;
use super::pruning::run_pruning_pass;

// ── Librarian schedule config ───────────────────────────────────────

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct LibrarianSchedule {
    pub enabled: bool,
    /// Daily start time in "HH:MM" 24-hour local format
    pub start_time: String,
    /// Window duration in minutes (15..=720)
    pub duration_minutes: u32,
    /// Model name to warm-load for the Librarian
    pub model: String,
    /// If true, start Librarian if app launches mid-window
    pub run_if_launched_in_window: bool,
    /// If true, the daily consolidation pass also prunes noise memories.
    /// Off by default — consolidation preserves signal, pruning deletes.
    /// Different risk profiles, different defaults.
    #[serde(default)]
    pub pruning_enabled: bool,
}

impl Default for LibrarianSchedule {
    fn default() -> Self {
        Self {
            enabled: true,
            start_time: "02:00".to_string(),
            duration_minutes: 240,
            model: permagent::config::local_default_model(),
            run_if_launched_in_window: true,
            pruning_enabled: false,
        }
    }
}

fn schedule_path() -> std::path::PathBuf {
    permagent::config::paths::Paths::in_data_dir("librarian_schedule.json")
}

/// Whether the Librarian's schedule is switched on. Read by the agent-health
/// roster to derive `disabled` (the loop itself ticks either way).
pub fn schedule_enabled() -> bool {
    load_schedule().is_ok_and(|schedule| schedule.enabled)
}

fn read_schedule(path: &std::path::Path) -> Result<LibrarianSchedule, String> {
    let mut schedule: LibrarianSchedule = match std::fs::read_to_string(path) {
        Ok(contents) => serde_json::from_str(&contents)
            .map_err(|error| format!("Invalid Librarian schedule: {error}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => LibrarianSchedule::default(),
        Err(error) => return Err(format!("Could not read the Librarian schedule: {error}")),
    };
    // Earlier versions accepted an empty model in an otherwise valid schedule.
    if schedule.model.trim().is_empty() {
        schedule.model = permagent::config::local_default_model();
    }
    validate_schedule(&schedule)?;
    Ok(schedule)
}

fn load_schedule() -> Result<LibrarianSchedule, String> {
    read_schedule(&schedule_path())
}

fn save_schedule(schedule: &LibrarianSchedule) -> Result<(), String> {
    let path = schedule_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_vec_pretty(schedule).map_err(|e| e.to_string())?;
    permagent::config::secure_fs::write_private_file(&path, &json).map_err(|e| e.to_string())
}

fn validate_schedule(schedule: &LibrarianSchedule) -> Result<(), String> {
    if !(15..=720).contains(&schedule.duration_minutes) {
        return Err("Duration must be between 15 and 720 minutes".into());
    }
    if parse_schedule_time(schedule).is_none() {
        return Err("Start time must be a valid HH:MM time".into());
    }
    if schedule.model.trim().is_empty() {
        return Err("Librarian model must not be empty".into());
    }
    Ok(())
}

/// GET /api/librarian/schedule
pub(super) async fn get_librarian_schedule() -> Result<Json<LibrarianSchedule>, ErrorResponse> {
    load_schedule().map(Json).map_err(ErrorResponse::internal)
}

/// PUT /api/librarian/schedule
pub(super) async fn set_librarian_schedule(
    Json(schedule): Json<LibrarianSchedule>,
) -> Result<Json<LibrarianSchedule>, ErrorResponse> {
    validate_schedule(&schedule).map_err(ErrorResponse::bad_request)?;
    save_schedule(&schedule)
        .map_err(|e| ErrorResponse::internal(format!("Failed to save: {}", e)))?;
    tracing::info!(
        enabled = schedule.enabled,
        start = %schedule.start_time,
        duration = schedule.duration_minutes,
        model = %schedule.model,
        "Librarian schedule updated"
    );
    Ok(Json(schedule))
}

// ── Librarian warm-load scheduler ────────────────────────────────────
// Behavior A: warm for the full window duration, then let Ollama unload.
// TODO(Behavior C): Once the Librarian exposes a "queue empty / done"
// signal, switch to: warm at window start, run jobs, unload as soon as
// queue is empty. Tracked as Librarian Phase 2 work.

/// Mutex serializing batch runs. Both the scheduled window and "Run now"
/// acquire this before calling run_batch. Second caller awaits the first.
static BATCH_MUTEX: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

#[derive(Clone, Default, serde::Serialize)]
pub(super) struct LibrarianRunStatus {
    pub running: bool,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub described: Option<usize>,
    pub last_error: Option<String>,
}

static RUN_STATUS: std::sync::LazyLock<std::sync::Mutex<LibrarianRunStatus>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LibrarianRunStatus::default()));

fn parse_schedule_time(schedule: &LibrarianSchedule) -> Option<chrono::NaiveTime> {
    let (hours, minutes) = schedule.start_time.split_once(':')?;
    chrono::NaiveTime::from_hms_opt(hours.parse().ok()?, minutes.parse().ok()?, 0)
}

fn window_start<Tz: chrono::TimeZone>(
    schedule: &LibrarianSchedule,
    date: chrono::NaiveDate,
    timezone: &Tz,
) -> Option<chrono::DateTime<Tz>> {
    // Run once at the first occurrence of an ambiguous local time.
    timezone
        .from_local_datetime(&date.and_time(parse_schedule_time(schedule)?))
        .earliest()
}

fn active_window<Tz: chrono::TimeZone>(
    schedule: &LibrarianSchedule,
    now: &chrono::DateTime<Tz>,
) -> Option<chrono::DateTime<Tz>> {
    let today = now.date_naive();
    let timezone = now.timezone();
    [Some(today), today.pred_opt()]
        .into_iter()
        .flatten()
        .filter_map(|date| window_start(schedule, date, &timezone))
        .find(|start| {
            let end = start.clone() + chrono::Duration::minutes(schedule.duration_minutes.into());
            &end > now && start <= now
        })
}

fn skips_launch_window<Tz: chrono::TimeZone>(
    schedule: &LibrarianSchedule,
    start: &chrono::DateTime<Tz>,
    launched_at: &chrono::DateTime<Tz>,
) -> bool {
    !schedule.run_if_launched_in_window && launched_at > start
}

// ── Persisted warm date ─────────────────────────────────────────────
// Replaces the old AtomicBool which reset on daemon restart. The warm
// date is stored in ~/.permagent/data/librarian_state.json so the
// scheduler knows not to re-warm if the daemon restarts mid-window.

fn state_path() -> std::path::PathBuf {
    permagent::config::paths::Paths::in_data_dir("librarian_state.json")
}

/// Persisted scheduler state. Extends beyond the original warmed_date to track
/// timestamps for co-retrieval rebuild and consolidation jobs.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct SchedulerState {
    #[serde(default)]
    last_warmed_date: Option<String>,
    #[serde(default)]
    last_co_retrieval_rebuild: Option<String>,
    #[serde(default)]
    last_consolidated: Option<String>,
    #[serde(default)]
    last_consolidated_window: Option<chrono::NaiveDate>,
}

fn load_scheduler_state() -> SchedulerState {
    let path = state_path();
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_scheduler_state(state: &SchedulerState) {
    let path = state_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(
        &tmp,
        serde_json::to_string_pretty(state).unwrap_or_default(),
    )
    .is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn load_last_warmed_date() -> Option<chrono::NaiveDate> {
    let state = load_scheduler_state();
    state
        .last_warmed_date
        .and_then(|s| chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok())
}

fn mark_window_warmed(window_date: chrono::NaiveDate) {
    let mut state = load_scheduler_state();
    state.last_warmed_date = Some(window_date.format("%Y-%m-%d").to_string());
    save_scheduler_state(&state);
}

fn co_retrieval_rebuild_due() -> bool {
    let state = load_scheduler_state();
    match state.last_co_retrieval_rebuild {
        None => true,
        Some(ts) => chrono::DateTime::parse_from_rfc3339(&ts)
            .map(|dt| {
                chrono::Utc::now() - dt.with_timezone(&chrono::Utc) > chrono::Duration::hours(1)
            })
            .unwrap_or(true),
    }
}

fn mark_co_retrieval_rebuilt() {
    let mut state = load_scheduler_state();
    state.last_co_retrieval_rebuild = Some(chrono::Utc::now().to_rfc3339());
    save_scheduler_state(&state);
}

fn consolidation_due(window_date: chrono::NaiveDate) -> bool {
    let state = load_scheduler_state();
    if let Some(date) = state.last_consolidated_window {
        return date != window_date;
    }
    // Preserve the old daily guard while migrating an existing state file.
    state
        .last_consolidated
        .as_deref()
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .is_none_or(|last| {
            chrono::Utc::now() - last.with_timezone(&chrono::Utc) > chrono::Duration::days(1)
        })
}

fn mark_consolidated(window_date: chrono::NaiveDate) {
    let mut state = load_scheduler_state();
    state.last_consolidated = Some(chrono::Utc::now().to_rfc3339());
    state.last_consolidated_window = Some(window_date);
    save_scheduler_state(&state);
}

fn run_nightly_maintenance(
    consolidate: impl FnOnce() -> Result<(usize, usize), String>,
    prune: Option<impl FnOnce() -> Result<usize, String>>,
) -> Result<(usize, usize, usize), String> {
    let (clusters, originals) =
        consolidate().map_err(|error| format!("Consolidation failed: {error}"))?;
    let pruned = prune
        .map(|run| run().map_err(|error| format!("Pruning failed: {error}")))
        .transpose()?
        .unwrap_or(0);
    Ok((clusters, originals, pruned))
}

/// Read-only query against the Brain's SQLite for total and described memory counts.
fn query_memory_counts() -> Result<(usize, usize), String> {
    let conn = crate::brain_ops::read_only_brain_conn()
        .map_err(|e| format!("Failed to open brain DB: {}", e))?;

    let total: usize = conn
        .query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))
        .map_err(|e| format!("Count query failed: {}", e))?;
    let described: usize = conn
        .query_row(
            "SELECT COUNT(*) FROM memories WHERE description IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("Described count query failed: {}", e))?;

    Ok((total, described))
}

/// Warm-load a model then run the batch. Callers hold BATCH_MUTEX.
/// How long Ollama should hold the Librarian's model after its last request.
///
/// This was the whole window (`duration_minutes * 60`, i.e. four hours), on the
/// reasoning that the batch should never pay to reload a 4.6 GB model. That
/// created a deadlock with the nightly Qwen3.8-27B split, which needs the M4's
/// GPU to be free: the split refuses to start while Ollama holds a model, so
/// ONE transient refusal (a build running, say) sent the Librarian to its
/// Ollama fallback, which then pinned the GPU past the end of the window and
/// locked the split out of every remaining retry slot. Observed 2026-08-19:
/// five scheduled attempts, three refused for exactly this reason.
///
/// Five minutes keeps the model warm across the gaps *inside* a batch — calls
/// land tens of seconds apart and every one resets the timer — while releasing
/// the GPU soon after the batch goes idle, so a later slot finds it free. The
/// reload cost this risks is bounded and rare; the deadlock it removes was
/// total. `call_ollama_streaming_pooled` re-checks the split endpoint on every
/// call, so the moment the split does come up the Librarian moves back to it
/// mid-window without waiting for tomorrow.
const BATCH_KEEP_ALIVE_SECS: u64 = 300;

async fn warm_and_run(schedule: &LibrarianSchedule, keep_alive_secs: u64) -> Result<usize, String> {
    use permagent::agents::platform_extensions::librarian_state;

    let brain =
        permagent::agents::platform_extensions::get_global_brain().ok_or("Brain not available")?;

    // Query actual memory counts from the Brain's SQLite DB.
    let (total, described) = query_memory_counts()?;
    librarian_state::set_warming(total, described);

    // Every batch — scheduled or manual — lands here, so this is where the
    // dedicated endpoint gets re-probed: clear the previous batch's circuit,
    // then take ONE readiness probe at the loopback endpoint before any memory
    // is processed. A dead or still-loading `127.0.0.1:8081` now costs a single
    // WARN line for the batch instead of one per memory (2026-08-22: 281
    // identical failures) or the three the per-call circuit still allowed.
    //
    // Re-probing per batch rather than once per night is what lets a split that
    // only came up at the 03:20 retry slot actually get used: the batch that
    // starts after it asks again instead of inheriting a "down" verdict.
    librarian_state::reset_dedicated_endpoint_gate();
    let endpoint_ready =
        permagent::agents::platform_extensions::librarian::probe_dedicated_endpoint().await;
    tracing::info!(
        endpoint_ready,
        "Librarian dedicated-endpoint readiness settled for this batch"
    );

    // Warm-load through the mesh pool ladder so the warm follows EXACTLY the
    // routing the batch itself will follow: with the pool engine on, this
    // warms the trusted healthy peer the scheduler would pick (falling back
    // to local); with it off, it warms `resolve_route(Batch)` — the
    // configured pool or localhost. The old hardcoded-localhost warm aborted
    // every scheduled pass whenever localhost had no Ollama even though a
    // trusted pool was up (and warmed the wrong host when both ran). Now a
    // warm failure means every rung the batch could use is down — the only
    // case where aborting is correct.
    let warm = permagent::mesh::pool::generate(permagent::mesh::pool::GenerateRequest {
        model: schedule.model.clone(),
        prompt: "ok".to_string(),
        system: None,
        options: Some(serde_json::json!({ "num_predict": 1 })),
        keep_alive: Some(format!("{}s", keep_alive_secs)),
        // A cold load of a large model legitimately exceeds the engine's 60s
        // rung budget — keep the 120s this warm has always had.
        timeout: Some(std::time::Duration::from_secs(120)),
        workload: permagent::mesh::Workload::Batch,
        // Scheduler warm-up (no user session) — background requests observe
        // process-wide sovereign mode, so no per-session context to thread.
        session_id: None,
    })
    .await
    .map_err(|e| {
        let msg = format!("Warm-load failed on every batch endpoint: {}", e.message);
        librarian_state::set_error(&msg);
        msg
    })?;

    tracing::info!(
        model = %schedule.model,
        keep_alive = keep_alive_secs,
        served_by = ?warm.served_by,
        "Librarian model warm-loaded on the batch route"
    );

    // Annotation backfill runs at daemon startup (state.rs), not here.

    // #68 — batch size / per-run cap / checkpoint interval are now read from
    // the environment inside run_batch (BatchConfig::from_env), and progress is
    // checkpointed to disk so a bounded run resumes on the next call. Map the
    // richer BatchOutcome back to the described count this fn has always
    // returned; surface the "more pending" signal in the log.
    let outcome =
        permagent::agents::platform_extensions::librarian::run_batch(&brain, &schedule.model)
            .await
            .inspect_err(|error| librarian_state::set_error(error))?;
    if outcome.described == 0 && outcome.failed > 0 {
        let error = outcome
            .last_error
            .unwrap_or_else(|| "Librarian could not describe queued memories".into());
        librarian_state::set_error(&error);
        return Err(error);
    }
    permagent::agent_health::record_global(
        "librarian",
        batch_health_outcome(
            outcome.described,
            outcome.failed,
            outcome.last_error.as_deref(),
        ),
    );
    if outcome.more_pending {
        tracing::info!(
            described = outcome.described,
            stopped_at_cap = outcome.stopped_at_cap,
            "Librarian batch paused with memories still pending"
        );
    }

    // #387 v2 — the entity sweep rides the same warm model: ALL knowledge-graph
    // items (people, projects, topics/terms, categories, locations) get
    // evidence-grounded descriptions, stale ones get refreshed, and entities
    // whose evidence is too thin to describe truthfully land in the
    // ask-the-user queue (see librarian_entities.rs). Replaces the v1
    // neighborhood-only `describe_entities_batch`.
    match permagent::agents::platform_extensions::librarian_entities::run_entity_sweep(
        &brain,
        &schedule.model,
    )
    .await
    {
        Ok(s) => tracing::info!(
            worklist = s.worklist,
            described = s.described,
            redescribed = s.redescribed,
            insufficient = s.insufficient,
            skipped_no_graph_identity = s.skipped_no_graph_identity,
            skipped_not_in_graph = s.skipped_not_in_graph,
            unresolved_terms = s.unresolved_terms,
            awaiting_context = s.awaiting_context,
            "Librarian entity sweep complete (#387 v2)"
        ),
        Err(e) => tracing::warn!(error = %e, "Librarian entity sweep failed (#387 v2)"),
    }

    // ── Consolidation-atom pass (layered store) ──────────────────────────
    // Write-time, strong-model, provenance-linked atoms over recurring
    // clusters. GATED default-OFF behind LIBRARIAN_ATOMS_ENABLED — default-ON
    // is gated on the mac-mini paired Arm A/B eval, which is NOT part of this
    // change. Until the flag flips this pass is inert, so actor behavior is
    // unchanged. Best-effort: a failure here never fails the warm-run.
    if atoms_enabled() {
        let provider = resolve_atom_provider().await;
        if provider.is_none() {
            tracing::info!(
                target: "permagentd::librarian",
                "atom pass: no strong-model provider resolved — using extractive fallback"
            );
        }
        match permagent::agents::platform_extensions::librarian_atoms::run_atom_consolidation(
            &brain,
            ATOMS_PER_SWEEP,
            provider,
        )
        .await
        {
            Ok(0) => {}
            Ok(n) => tracing::info!(
                target: "permagentd::librarian",
                atoms = n,
                "Librarian consolidation-atom pass complete"
            ),
            Err(e) => tracing::warn!(
                target: "permagentd::librarian",
                error = %e,
                "Librarian consolidation-atom pass failed"
            ),
        }
    }

    Ok(outcome.described)
}

/// Per-sweep cap on consolidation atoms written, so one warm window can't run
/// an unbounded number of strong-model calls.
const ATOMS_PER_SWEEP: usize = 10;

/// Feature flag gating the entire consolidation-atom mechanism. Default OFF:
/// default-ON is gated on the mac-mini paired eval (Arm B > Arm A). Read via
/// `Config::global().get_param`; any error/absence is treated as OFF.
fn atoms_enabled() -> bool {
    permagent::config::Config::global()
        .get_param::<bool>("LIBRARIAN_ATOMS_ENABLED")
        .unwrap_or(false)
}

/// Resolve the strong-model provider for atom generation. Mirrors
/// `proactive::resolve_provider`, but atoms call `provider.complete` (the
/// lead/actor model) rather than `complete_fast` — the quality contract demands
/// actor-tier or better. `None` → the extractive `$0` fallback still yields
/// layered recall.
async fn resolve_atom_provider() -> Option<std::sync::Arc<dyn permagent::providers::base::Provider>>
{
    let config = permagent::config::Config::global();
    let provider_name = config.get_goose_provider().ok()?;
    let model_name = config.get_goose_model().ok()?;
    if provider_name.trim().is_empty() || model_name.trim().is_empty() {
        return None;
    }
    permagent::providers::create_with_named_model(&provider_name, &model_name, Vec::new())
        .await
        .ok()
}

/// How a batch ended, for the agent-health record. The record is written only
/// when the window opens and a batch actually runs; the "off" state is derived
/// from the schedule's `enabled` flag at read time, so a disabled Librarian
/// (it ticks every 60 s) writes nothing.
///
/// A page in which every describe failed returns `Ok` with `described == 0`;
/// that is a failure, not a clean pass, and it must not clear a failure streak.
fn batch_health_outcome(
    described: usize,
    failed: usize,
    last_error: Option<&str>,
) -> permagent::agent_health::Outcome {
    use permagent::agent_health::{classify_error, ErrorClass, Outcome};
    if described > 0 {
        Outcome::Produced {
            artifact: "memory descriptions",
        }
    } else if failed > 0 {
        Outcome::Failed {
            class: match last_error.map(classify_error) {
                Some(ErrorClass::Other) | None => ErrorClass::ProviderError,
                Some(class) => class,
            },
        }
    } else {
        Outcome::CleanPass
    }
}

/// A batch that could not start (warm-load or batch error).
fn librarian_failure_outcome(error: &str) -> permagent::agent_health::Outcome {
    permagent::agent_health::Outcome::failed_from(error)
}

/// Backoff after `n` consecutive failed Librarian batch runs.
///
/// Doubles from one minute and caps at 30, so a window with a dead endpoint
/// costs a handful of attempts instead of one per minute for four hours, while
/// an endpoint that returns mid-window is still picked up the same day.
fn librarian_retry_backoff(consecutive_failures: u32) -> std::time::Duration {
    const BASE_SECS: u64 = 60;
    const MAX_SECS: u64 = 30 * 60;
    let shift = consecutive_failures.saturating_sub(1).min(20);
    let secs = BASE_SECS.saturating_mul(1u64 << shift).min(MAX_SECS);
    std::time::Duration::from_secs(secs)
}

/// Background loop: ticks once per minute, warm-loads if in window.
pub async fn librarian_scheduler_loop() {
    // #387 v2 — re-seed the "entities awaiting your context" live count from
    // the sidecar ledger, so the ask-seam in the capabilities brief survives
    // daemon restarts instead of waiting for the next nightly sweep.
    permagent::agents::platform_extensions::librarian_entities::restore_awaiting_context_state();

    let launched_at = chrono::Local::now();
    tracing::info!("Librarian scheduler started");

    let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));

    // Bounded backoff after a failed warm+run.
    //
    // The loop ticks every 60s and only marks the window warmed on SUCCESS, so a
    // persistently unreachable batch endpoint used to be re-dialled once a
    // minute for the entire window. Observed 2026-08-13: 82 consecutive
    // failures against a localhost Ollama that was not running — no work done,
    // and 82 WARN lines that buried everything else in the log.
    //
    // Retrying is still right (the endpoint may come back mid-window), but it
    // has to decay. Resets on success and whenever the window closes, so each
    // day starts clean.
    let mut consecutive_failures: u32 = 0;
    let mut next_attempt: Option<tokio::time::Instant> = None;

    let mut maintenance_failures = 0u32;
    let mut next_maintenance = None;
    let mut previous_window = None;
    let mut schedule_error = None;
    loop {
        interval.tick().await;

        let schedule = match load_schedule() {
            Ok(schedule) => {
                schedule_error = None;
                schedule
            }
            Err(error) => {
                if schedule_error.as_ref() != Some(&error) {
                    tracing::warn!(%error, "Librarian schedule unavailable");
                    schedule_error = Some(error);
                }
                continue;
            }
        };
        if !schedule.enabled {
            previous_window = None;
            continue;
        }

        let now = chrono::Local::now();
        let window = active_window(&schedule, &now);
        let window_date = window.as_ref().map(|start| start.date_naive());
        if window_date != previous_window {
            consecutive_failures = 0;
            next_attempt = None;
            maintenance_failures = 0;
            next_maintenance = None;
            previous_window = window_date;
        }

        let window = window.filter(|start| !skips_launch_window(&schedule, start, &launched_at));
        let maintenance_window = window
            .as_ref()
            .map(|start| start.date_naive())
            .filter(|&date| {
                next_maintenance.is_none_or(|retry| tokio::time::Instant::now() >= retry)
                    && consolidation_due(date)
            });
        let mut maintenance_failed = false;
        if let Some((date, _guard)) = maintenance_window
            .and_then(|date| BATCH_MUTEX.try_lock().ok().map(|guard| (date, guard)))
        {
            let pruning_enabled = schedule.pruning_enabled;
            let result = tokio::task::spawn_blocking(move || {
                let brain = permagent::agents::platform_extensions::get_global_brain()
                    .ok_or_else(|| "Brain unavailable".to_owned())?;
                run_nightly_maintenance(
                    || run_consolidation_scan_blocking(&brain),
                    pruning_enabled.then_some(run_pruning_pass),
                )
            })
            .await
            .map_err(|error| format!("Nightly maintenance task failed: {error}"))
            .and_then(|result| result);
            match result {
                Ok((clusters, originals, pruned)) => {
                    mark_consolidated(date);
                    tracing::info!(
                        clusters,
                        originals,
                        pruned,
                        "Librarian nightly maintenance complete"
                    );
                }
                Err(error) => {
                    permagent::agent_health::record_global(
                        "librarian",
                        librarian_failure_outcome(&error),
                    );
                    maintenance_failures = maintenance_failures.saturating_add(1);
                    let delay = librarian_retry_backoff(maintenance_failures);
                    next_maintenance = Some(tokio::time::Instant::now() + delay);
                    tracing::warn!(%error, retry_in_secs = delay.as_secs(), "Librarian nightly maintenance failed");
                    maintenance_failed = true;
                }
            }
        }

        // Recheck the window after maintenance before starting a model batch.
        let window = window.filter(|start| {
            chrono::Local::now()
                < *start + chrono::Duration::minutes(schedule.duration_minutes.into())
        });
        // Give a new maintenance failure a tick to surface before another
        // batch writes a success event for the same agent.
        let backoff_elapsed =
            !maintenance_failed && next_attempt.is_none_or(|t| tokio::time::Instant::now() >= t);

        let eligible_window = window
            .filter(|start| backoff_elapsed && load_last_warmed_date() != Some(start.date_naive()));
        if let Some((start, _guard)) = eligible_window
            .and_then(|start| BATCH_MUTEX.try_lock().ok().map(|guard| (start, guard)))
        {
            tracing::info!(
                model = %schedule.model,
                duration = schedule.duration_minutes,
                "Librarian window active — warm-loading model and running batch"
            );

            let keep_alive_secs = BATCH_KEEP_ALIVE_SECS;
            match warm_and_run(&schedule, keep_alive_secs).await {
                Ok(n) => {
                    mark_window_warmed(start.date_naive());
                    consecutive_failures = 0;
                    next_attempt = None;
                    tracing::info!(described = n, "Librarian scheduled batch complete");
                }
                Err(e) => {
                    permagent::agent_health::record_global(
                        "librarian",
                        librarian_failure_outcome(&e.to_string()),
                    );
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    let delay = librarian_retry_backoff(consecutive_failures);
                    next_attempt = Some(tokio::time::Instant::now() + delay);
                    tracing::warn!(
                        error = %e,
                        consecutive_failures,
                        retry_in_secs = delay.as_secs(),
                        "Librarian scheduled batch failed — backing off"
                    );
                }
            }
        }

        // ── Co-retrieval rebuild (hourly) ───────────────────────────────
        // Converts accumulated retrieval_events into co_retrieval_pairs.
        // Full recompute, atomic replace, idempotent. No Ollama needed.
        if co_retrieval_rebuild_due() {
            if let Some(brain) = permagent::agents::platform_extensions::get_global_brain() {
                match brain.rebuild_co_retrieval_index().await {
                    Ok(n) => {
                        mark_co_retrieval_rebuilt();
                        tracing::info!(
                            target: "permagentd::librarian",
                            pairs = n,
                            "Co-retrieval index rebuilt"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            target: "permagentd::librarian",
                            error = %e,
                            "Co-retrieval index rebuild failed"
                        );
                    }
                }
            }
        }
    }
}

// ── Librarian status endpoint ────────────────────────────────────────

#[derive(Debug, Serialize)]
pub(super) struct LibrarianStatusResponse {
    state: String,
    current_task: String,
    current_memory: Option<serde_json::Value>,
    schedule: serde_json::Value,
    session_stats: serde_json::Value,
    lifetime_stats: serde_json::Value,
    model: String,
    provider: String,
    error_message: Option<String>,
    /// Entities the Librarian described but could not place with confidence —
    /// it needs the user to say who/what one of them is before it can
    /// describe them truthfully (librarian_state::entities_awaiting_context).
    /// Added for the Settings → Agents → Librarian UI (dagK settings pass,
    /// ST1): the daemon has tracked this count since #387 v2, but nothing
    /// outside the agent's own capabilities brief ever read it — there was no
    /// route surfacing it, so the operator-facing "K awaiting your context"
    /// line existed only in the system prompt, never in the UI.
    entities_awaiting_context: usize,
}

/// GET /api/librarian/status
pub(super) async fn get_librarian_status() -> Result<Json<LibrarianStatusResponse>, ErrorResponse> {
    use permagent::agents::platform_extensions::librarian_state;

    let rt_state = librarian_state::get_state();
    let schedule = load_schedule().map_err(ErrorResponse::internal)?;

    let current_memory = rt_state
        .current_memory
        .map(|m| serde_json::json!({ "key": m.key, "content_preview": m.content_preview }));

    let next_window = compute_next_window_start(&schedule);

    // Always read real counts from the DB for lifetime stats.
    let (total, described) = query_memory_counts().unwrap_or((0, 0));
    let pending = total.saturating_sub(described);

    Ok(Json(LibrarianStatusResponse {
        state: serde_json::to_value(&rt_state.phase)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "unknown".to_string()),
        current_task: rt_state.current_task,
        current_memory,
        schedule: serde_json::json!({
            "next_window_start": next_window,
            "window_duration_min": schedule.duration_minutes,
        }),
        session_stats: serde_json::json!({
            "batch_started_at": rt_state.session_stats.batch_started_at,
            "memories_described_this_session": rt_state.session_stats.memories_described_this_session,
            "avg_seconds_per_memory": rt_state.session_stats.avg_seconds_per_memory,
        }),
        lifetime_stats: serde_json::json!({
            "total_memories": total,
            "described": described,
            "pending": pending,
        }),
        model: schedule.model,
        provider: "ollama".to_string(),
        error_message: rt_state.error_message,
        entities_awaiting_context: rt_state.entities_awaiting_context,
    }))
}

#[utoipa::path(
    get,
    path = "/api/librarian/run-status",
    responses((status = 200, description = "Current manual Librarian run status"))
)]
pub(super) async fn librarian_run_status() -> Json<LibrarianRunStatus> {
    Json(RUN_STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

/// Compute the next window start time as ISO 8601 string.
fn compute_next_window_start(schedule: &LibrarianSchedule) -> Option<String> {
    if !schedule.enabled {
        return None;
    }
    let now = chrono::Local::now();
    let today = now.date_naive();
    let timezone = now.timezone();
    (0..=2)
        .filter_map(|days| today.checked_add_days(chrono::Days::new(days)))
        .filter_map(|date| window_start(schedule, date, &timezone))
        .find(|start| *start > now)
        .map(|start| start.to_rfc3339())
}

/// POST /api/librarian/run-now — manual trigger for warm-load + run.
/// Returns immediately with 409 if a batch is already running.
#[derive(Debug, Serialize)]
pub(super) struct LibrarianRunStarted {
    status: &'static str,
}

#[utoipa::path(
    post,
    path = "/api/librarian/run-now",
    responses(
        (status = 202, description = "Librarian batch started"),
        (status = 409, description = "A Librarian batch is already running")
    )
)]
pub(super) async fn run_librarian_now(
) -> Result<(StatusCode, Json<LibrarianRunStarted>), ErrorResponse> {
    let guard = match BATCH_MUTEX.try_lock() {
        Ok(guard) => guard,
        Err(_) => {
            return Err(ErrorResponse::conflict(
                "A Librarian batch is already running. Try again later.".to_string(),
            ));
        }
    };

    let schedule = load_schedule().map_err(ErrorResponse::internal)?;
    let keep_alive_secs: u64 = 1800;

    {
        let mut status = RUN_STATUS.lock().unwrap_or_else(|e| e.into_inner());
        status.running = true;
        status.started_at = Some(chrono::Local::now().to_rfc3339());
        status.finished_at = None;
        status.described = None;
        status.last_error = None;
    }

    tracing::info!(model = %schedule.model, "Librarian manual run triggered");

    tokio::spawn(async move {
        let _guard = guard;
        let result = warm_and_run(&schedule, keep_alive_secs).await;
        let mut status = RUN_STATUS.lock().unwrap_or_else(|e| e.into_inner());
        match result {
            Ok(described) => {
                tracing::info!(described, "Librarian manual batch complete");
                status.described = Some(described);
            }
            Err(error) => {
                permagent::agent_health::record_global(
                    "librarian",
                    librarian_failure_outcome(&error),
                );
                tracing::warn!(error = %error, "Librarian manual batch failed");
                status.last_error = Some(error);
            }
        }
        status.running = false;
        status.finished_at = Some(chrono::Local::now().to_rfc3339());
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(LibrarianRunStarted { status: "started" }),
    ))
}

#[cfg(test)]
mod backoff_tests {
    use super::librarian_retry_backoff;

    /// Regression, 2026-08-13: the loop ticks every 60s and only marks success,
    /// so an unreachable batch endpoint was re-dialled once a minute for the
    /// whole window — 82 consecutive failures in one night, no work done, and
    /// the log buried under identical warnings.
    #[test]
    fn backoff_doubles_then_caps() {
        let secs = |n| librarian_retry_backoff(n).as_secs();
        assert_eq!(secs(1), 60, "first retry after a minute");
        assert_eq!(secs(2), 120);
        assert_eq!(secs(3), 240);
        assert_eq!(secs(5), 960);
        assert_eq!(secs(6), 1800, "caps at 30 minutes");
        assert_eq!(secs(50), 1800, "stays capped, and never overflows");
    }

    /// A four-hour window with a dead endpoint should cost a handful of
    /// attempts, not one per minute.
    #[test]
    fn a_dead_window_costs_far_fewer_attempts() {
        let window = 240 * 60u64;
        let (mut elapsed, mut attempts) = (0u64, 0u32);
        while elapsed < window {
            attempts += 1;
            elapsed += librarian_retry_backoff(attempts).as_secs();
        }
        assert!(
            attempts <= 12,
            "expected roughly a dozen attempts across the window, got {attempts}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_is_produced_clean_or_failed_by_what_it_described_and_what_failed() {
        use permagent::agent_health::{ErrorClass, Outcome};
        assert_eq!(
            batch_health_outcome(12, 3, None),
            Outcome::Produced {
                artifact: "memory descriptions"
            }
        );
        assert_eq!(batch_health_outcome(0, 0, None), Outcome::CleanPass);
        // Every describe on the page failed: Ok(0) from the batch, FAILED here.
        assert_eq!(
            batch_health_outcome(0, 20, Some("connection refused: 127.0.0.1:11434")),
            Outcome::Failed {
                class: ErrorClass::Unreachable
            }
        );
        assert_eq!(
            batch_health_outcome(0, 1, Some("malformed output")),
            Outcome::Failed {
                class: ErrorClass::ProviderError
            }
        );
        assert_eq!(
            librarian_failure_outcome("connection refused"),
            Outcome::Failed {
                class: ErrorClass::Unreachable
            }
        );
    }

    /// The live state: the Librarian's schedule is off (disabled in config) and
    /// 3,500 memories sit undescribed. The state is derived from the switch, so
    /// no row is written while the loop ticks every minute.
    #[test]
    fn a_disabled_librarian_reads_disabled_whatever_its_history() {
        use permagent::agent_health::{build_view, HealthRow, HealthState, LiveFacts};
        let live = LiveFacts {
            enabled: Some(false),
            paused: false,
        };
        let view = build_view("librarian", &HealthRow::default(), live, chrono::Utc::now());
        assert_eq!(view.state, HealthState::Disabled);
    }

    /// The keep_alive the batch asks Ollama for must NOT scale with the window.
    /// At `duration_minutes * 60` a 240-minute window pinned the model on the
    /// GPU for four hours, which outlived the window itself and locked the
    /// Qwen3.8-27B split out of every retry slot (2026-08-19: five scheduled
    /// attempts, three refused because Ollama still held the GPU). Bounding it
    /// is what lets the split and the fallback share one machine.
    #[test]
    fn batch_keep_alive_does_not_scale_with_the_window() {
        // The value the old code would have computed for the real schedule.
        let window_derived = 240u64 * 60;
        assert!(
            BATCH_KEEP_ALIVE_SECS < window_derived,
            "keep_alive must not follow the window length"
        );
        // Long enough to stay warm between calls in a batch (tens of seconds
        // apart), short enough to release well inside the 30-minute gap
        // between the split's retry slots.
        assert!((60..=600).contains(&BATCH_KEEP_ALIVE_SECS));
    }

    #[test]
    fn corrupt_librarian_schedule_does_not_enable_defaults() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("schedule.json");
        assert!(super::read_schedule(&path).unwrap().enabled);
        std::fs::write(&path, b"{truncated").unwrap();
        assert!(super::read_schedule(&path).is_err());
        let invalid = super::LibrarianSchedule {
            start_time: "24:01".into(),
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(super::read_schedule(&path).is_err());
        assert!(super::read_schedule(root.path()).is_err());
    }

    #[test]
    fn legacy_blank_model_preserves_owner_schedule() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("schedule.json");
        let legacy = super::LibrarianSchedule {
            model: "  ".into(),
            enabled: false,
            start_time: "23:45".into(),
            run_if_launched_in_window: false,
            ..Default::default()
        };
        let bytes = serde_json::to_vec(&legacy).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let schedule = super::read_schedule(&path).unwrap();
        assert_eq!(schedule.model, permagent::config::local_default_model());
        assert_eq!(schedule.start_time, "23:45");
        assert!(!schedule.enabled);
        assert!(!schedule.run_if_launched_in_window);
        assert!(!schedule.pruning_enabled);
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn overnight_librarian_window_keeps_its_start_date_and_launch_policy() {
        use chrono::{TimeZone, Utc};
        let mut schedule = super::LibrarianSchedule {
            start_time: "23:30".into(),
            duration_minutes: 120,
            run_if_launched_in_window: false,
            ..Default::default()
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 0, 15, 0).unwrap();
        let start = super::active_window(&schedule, &now).unwrap();
        assert_eq!(
            start,
            Utc.with_ymd_and_hms(2026, 11, 26, 23, 30, 0).unwrap()
        );
        assert!(super::skips_launch_window(&schedule, &start, &now));
        let before_open = start - chrono::Duration::minutes(1);
        assert!(!super::skips_launch_window(&schedule, &start, &before_open));
        schedule.run_if_launched_in_window = true;
        assert!(!super::skips_launch_window(&schedule, &start, &now));
        let end = start + chrono::Duration::minutes(120);
        assert!(super::active_window(&schedule, &end).is_none());
    }

    #[test]
    fn nightly_maintenance_propagates_pruning_errors_and_honors_opt_in() {
        use super::run_nightly_maintenance;
        let consolidate = || Ok((2, 4));
        let no_pruning: Option<fn() -> Result<usize, String>> = None;
        assert_eq!(
            run_nightly_maintenance(consolidate, no_pruning),
            Ok((2, 4, 0))
        );
        assert_eq!(
            run_nightly_maintenance(consolidate, Some(|| Err("database busy".into()))),
            Err("Pruning failed: database busy".into()),
        );
        assert_eq!(
            run_nightly_maintenance(
                || Err("cannot read".into()),
                Some(|| panic!("pruning must not follow failed consolidation")),
            ),
            Err("Consolidation failed: cannot read".into()),
        );
    }

    // Both tests touch the shared `BATCH_MUTEX` / `RUN_STATUS` statics, so they
    // must not run concurrently with each other (default `cargo test` parallelism
    // would otherwise let the held-lock test hand the idle test a spurious 409).
    #[tokio::test]
    #[serial_test::serial]
    async fn run_now_returns_conflict_when_batch_already_running() {
        let _held = BATCH_MUTEX.lock().await;
        let error = run_librarian_now().await.unwrap_err();
        assert_eq!(error.status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn run_now_returns_immediately_when_idle() {
        // PR #35 review feedback: only verify dispatch here; the background
        // batch deliberately has no Brain/Ollama dependency in this test.
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), run_librarian_now())
            .await
            .expect("run-now handler should return promptly")
            .expect("idle run should start");

        assert_eq!(result.0, StatusCode::ACCEPTED);
        assert_eq!(result.1.status, "started");
    }
}
