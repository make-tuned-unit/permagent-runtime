//! G5b-1 / G5b-2 wiring (default OFF): the checkpoint capture hook and the
//! resume dispatch. The pure/IO core is `platform_extensions::checkpoint`.
//!
//! # F1: where the capture hook sits
//!
//! `record_last_attempt_end` runs at attempt teardown BEFORE `record_attempt_tip`
//! and before any filter result exists, so it is only a lifecycle signal. The
//! hook is [`capture_at_boundary`], called from `acceptance_wiring`:
//!
//! 1. `plan_landing`, step 4, right before the landing rule runs. By then the
//!    attempt's tip is recorded (`record_attempt_tip` at teardown), its
//!    candidate diff is measured, its execution filters have run and written
//!    their result on the candidate log (`record_acceptance`), any earlier tips
//!    were judged, and any scoring the accepted policy performs (none in
//!    single-owner) is complete. Nothing has landed, been sent back, escalated
//!    or redispatched: `acceptance_landing_decision` is a pure function and the
//!    callers (`settle_by_filter`, `settle_single_owner_attempt`,
//!    `salvage_by_filter`) act on the returned plan afterwards. Both the
//!    full-pipeline and the single-owner path reach this one site.
//! 2. `settle_single_owner_attempt`, just before `fail_attempt(NoDiff)`: an
//!    observed empty candidate diff returns before `plan_landing`, so it needs
//!    its own call.
//!
//! Not covered (a coverage gap, logged by the census when it matters): the
//! write-scope refusal at the top of `settle_by_filter` and the early
//! `return false` when the candidate cannot be read (both precede any
//! evaluated candidate).
//!
//! With `PERMAGENT_CHECKPOINT_CAPTURE` unset, [`capture_at_boundary`] is one
//! environment read and returns. A capture failure is a warning plus a census
//! line (missing data); it never changes an acting decision.

use super::*;

use crate::agents::platform_extensions::acceptance_landing::{
    self as al, CandidateAcceptance, LandingTier,
};
use crate::agents::platform_extensions::checkpoint as ck;
use crate::agents::platform_extensions::step_journal as sj;

/// Which decision boundary the hook sits at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Boundary {
    /// `plan_landing` step 4 (candidate judged, landing rule not yet run).
    PlanLanding,
    /// Single-owner: the completed attempt produced an empty candidate diff.
    SingleOwnerNoDiff,
}

impl Boundary {
    fn site(self) -> &'static str {
        match self {
            Boundary::PlanLanding => "plan_landing",
            Boundary::SingleOwnerNoDiff => "single_owner_no_diff",
        }
    }
}

/// What the hook knows at the boundary.
pub(super) struct BoundaryFacts<'a> {
    pub boundary: Boundary,
    /// The attempt's worker session.
    pub session: Option<&'a str>,
    pub tip: &'a str,
    /// A checkout of the tip (the attempt's worktree).
    pub dir: &'a std::path::Path,
    /// The measured candidate diff (empty for [`Boundary::SingleOwnerNoDiff`]).
    pub diff: &'a str,
    /// The candidate's filter result, when one exists.
    pub acceptance: Option<&'a CandidateAcceptance>,
}

fn filter_tier(tier: LandingTier) -> ck::FilterTier {
    match tier {
        LandingTier::Pass => ck::FilterTier::Pass,
        LandingTier::Unverified => ck::FilterTier::Unverified,
        LandingTier::Fail => ck::FilterTier::Fail,
    }
}

/// Append one census line (every reached boundary, selected or not) to
/// `<root>/boundaries.jsonl`. Best effort.
fn append_census(root: &std::path::Path, line: serde_json::Value) {
    use std::io::Write;
    if std::fs::create_dir_all(root).is_err() {
        return;
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("boundaries.jsonl"))
    {
        let _ = writeln!(file, "{line}");
    }
}

/// G5b-1: capture the checkpoint for this boundary when the mode and the
/// observable strata select it. Never fails the caller.
pub(super) async fn capture_at_boundary(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    facts: BoundaryFacts<'_>,
) {
    if ck::CaptureMode::from_env() == ck::CaptureMode::Off {
        return;
    }
    if let Err(why) = capture_inner(pool, card_id, &facts).await {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card_id,
            "checkpoint capture failed (missing data; acting behaviour unchanged): {why}"
        );
        if let Some(root) = std::env::var(ck::DIR_ENV)
            .ok()
            .filter(|v| !v.trim().is_empty())
        {
            append_census(
                std::path::Path::new(&root),
                serde_json::json!({
                    "at": chrono::Utc::now().to_rfc3339(),
                    "goal_id": card_id,
                    "boundary_site": facts.boundary.site(),
                    "capture_failed": why,
                }),
            );
        }
    }
}

async fn capture_inner(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    facts: &BoundaryFacts<'_>,
) -> Result<(), String> {
    let mode = ck::CaptureMode::from_env();
    let root = std::env::var(ck::DIR_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            format!(
                "{} is not set; checkpoints are written under <task-run>/checkpoints",
                ck::DIR_ENV
            )
        })?;
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let card = cards::get_card(pool, card_id)
        .await?
        .ok_or_else(|| format!("goal card '{card_id}' not found"))?;
    let meta = &card.metadata_json;
    let now = chrono::Utc::now();

    // -- the observation, the stratum and the sampling decision -------------------
    let task_text = goal_task_contract_text(meta).unwrap_or_default();
    let experiment = sj::Experiment::from_lookup(|key| std::env::var(key).ok());
    let task_key = ck::task_key(
        &task_text,
        experiment.arm.as_deref().unwrap_or(""),
        experiment.block.as_deref().unwrap_or(""),
        &experiment
            .repetition
            .map(|r| r.to_string())
            .unwrap_or_default(),
    );
    let attempt_end = meta
        .pointer("/last_attempt_end/reason")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let operational_invalid = match attempt_end.as_deref() {
        Some("provider_error") => Some("provider_error".to_string()),
        Some("credential_blocked") => Some("credential_blocked".to_string()),
        Some(CANCELLED_BY_USER_ATTEMPT_END) => Some("cancelled_by_user".to_string()),
        Some(WORKER_LOST_ATTEMPT_END) => Some("worker_lost".to_string()),
        _ => None,
    };
    let observation = ck::TriggerObservation {
        operational_invalid,
        filter_tier: facts.acceptance.map(|a| filter_tier(a.tier())),
        empty_candidate_diff: al::changed_paths_from_diff(facts.diff).is_empty(),
        attempt_end: attempt_end.clone(),
        review_score: facts.acceptance.and_then(|a| a.score),
        score_bar: al::ACCEPTANCE_UNVERIFIED_LAND_SCORE,
    };
    let class = ck::classify(&observation);
    let decision = ck::decide(
        mode,
        &class,
        experiment.task_order_seed.as_deref(),
        &task_key,
    );
    let first_boundary = ck::claim_first_boundary(&task_key);
    let census = |captured: Option<&str>| {
        serde_json::json!({
            "at": now.to_rfc3339(),
            "goal_id": card_id,
            "task_key": task_key,
            "boundary": ck::BOUNDARY_VERSION,
            "boundary_site": facts.boundary.site(),
            "first_boundary": first_boundary,
            "stratum": class.stratum.as_str(),
            "reasons": class.reasons,
            "flags": class.flags,
            "mode": mode.as_str(),
            "capture": decision.capture && first_boundary,
            "skip_reason": if first_boundary { decision.skip_reason.clone() } else { Some("not_the_first_boundary".to_string()) },
            "audit_sample": decision.audit_sample,
            "audit_draw": decision.audit_draw,
            "cohort_inclusion_probability": decision.cohort_inclusion_probability,
            "attempt_end": attempt_end,
            "checkpoint_id": captured,
        })
    };
    if !first_boundary || !decision.capture {
        append_census(&root, census(None));
        return Ok(());
    }

    // -- the repository, the pool and the card ---------------------------------------
    let context = goal_diff_context(pool, &card, facts.dir, false).await;
    let base_commit = context
        .baseline
        .clone()
        .or_else(|| {
            meta.get("baseline_commit")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .ok_or("no base commit is known for this goal")?;
    let pool_entries = al::candidates_from_log(meta);
    let mut branches: Vec<String> = pool_entries
        .iter()
        .filter_map(|c| c.session.as_deref())
        .map(goal_engine::goal_branch_name)
        .collect();
    for session in [
        facts.session,
        meta.get("worker_session_id")
            .and_then(serde_json::Value::as_str),
    ]
    .into_iter()
    .flatten()
    {
        branches.push(goal_engine::goal_branch_name(session));
    }
    branches.sort();
    branches.dedup();

    let occurrence = uuid::Uuid::new_v4().to_string();
    let tmp = root.join(format!(".tmp-{occurrence}"));
    std::fs::create_dir_all(tmp.join("pool")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(tmp.join("inputs")).map_err(|e| e.to_string())?;
    let built = build_and_seal(
        pool,
        card_id,
        facts,
        &card,
        &class,
        &decision,
        mode,
        &experiment,
        &task_key,
        &task_text,
        &base_commit,
        &branches,
        &pool_entries,
        &root,
        &tmp,
        &occurrence,
        now,
    )
    .await;
    let sealed = match built {
        Ok(sealed) => sealed,
        Err(why) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(why);
        }
    };

    // The journal: one `Checkpoint` line whose group id is the checkpoint, and
    // every later line of this (source) run carries the checkpoint identity.
    let mut line = sj::StepRecord::new(sj::StepType::Checkpoint, sj::StepOutcome::Captured)
        .with_goal(card_id)
        .with_detail(&format!(
            "{}:{}",
            sealed.stratum.as_str(),
            facts.boundary.site()
        ));
    line.counterfactual.counterfactual_group_id = Some(sealed.checkpoint_id.clone());
    line.counterfactual.checkpoint_id = Some(sealed.checkpoint_id.clone());
    line.counterfactual.cohort_inclusion_probability = Some(sealed.cohort_inclusion_probability);
    sj::record(line);
    sj::set_checkpoint_context(Some(sj::CheckpointContext {
        checkpoint_id: sealed.checkpoint_id.clone(),
        branch_id: None,
        cohort_inclusion_probability: Some(sealed.cohort_inclusion_probability),
    }));
    append_census(&root, census(Some(sealed.checkpoint_id.as_str())));
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %card_id,
        checkpoint_id = %sealed.checkpoint_id,
        stratum = sealed.stratum.as_str(),
        "checkpoint captured at the {} boundary",
        facts.boundary.site()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn build_and_seal(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    facts: &BoundaryFacts<'_>,
    card: &cards::Card,
    class: &ck::Classification,
    decision: &ck::CaptureDecision,
    mode: ck::CaptureMode,
    experiment: &sj::Experiment,
    task_key: &str,
    task_text: &str,
    base_commit: &str,
    branches: &[String],
    pool_entries: &[al::LogCandidate],
    root: &std::path::Path,
    tmp: &std::path::Path,
    occurrence: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<ck::CheckpointMeta, String> {
    let meta = &card.metadata_json;
    let mut files: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();

    // Repository payloads: the exact-commit bundle and the workspace delta.
    let repo = ck::write_repo_payloads(tmp, facts.dir, branches).await?;
    files.insert("repo_bundle".into(), "repo.bundle".into());
    files.insert("tree".into(), "tree.tar.zst".into());

    // The card, key-scrubbed and secret-redacted (the task text is public
    // benchmark text and is exempt from redaction so the branch runs the same
    // task).
    let column = cards::get_column(pool, &card.column_id)
        .await
        .ok()
        .flatten();
    let goal_state = column.as_ref().and_then(|c| c.state_binding.clone());
    let mut metadata = meta.clone();
    let scrub = ck::scrub_value(
        &mut metadata,
        &|s: &str| goal_engine::redact_secrets(s),
        &ck::REDACTION_EXEMPT_KEYS,
    );
    let card_json = serde_json::json!({
        "id": card.id,
        "project_id": card.project_id,
        "title": card.title,
        "description": card.description,
        "card_type": card.card_type,
        "created_by": card.created_by,
        "state_binding": goal_state,
        "metadata_json": metadata,
    });
    write_json(tmp, "card.json", &card_json)?;
    files.insert("card".into(), "card.json".into());

    // The candidate pool: every candidate's byte-exact patch against the base
    // and its recorded check results.
    let mut pool_json: Vec<serde_json::Value> = Vec::new();
    let mut seen_tips: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    #[allow(clippy::type_complexity)]
    let mut entries: Vec<(String, Option<String>, u32, u8, Option<serde_json::Value>)> =
        pool_entries
            .iter()
            .map(|c| {
                (
                    c.tip.clone(),
                    c.session.clone(),
                    c.attempt,
                    c.standing_rank,
                    c.acceptance.as_ref().map(|a| a.to_value()),
                )
            })
            .collect();
    if !entries.iter().any(|(tip, ..)| tip == facts.tip) {
        entries.push((
            facts.tip.to_string(),
            facts.session.map(str::to_string),
            entries.len() as u32 + 1,
            0,
            facts.acceptance.map(|a| a.to_value()),
        ));
    }
    for (tip, session, attempt, standing_rank, acceptance) in entries {
        if !seen_tips.insert(tip.clone()) {
            continue;
        }
        let mut entry = serde_json::json!({
            "tip": tip,
            "session": session,
            "attempt": attempt,
            "standing_rank": standing_rank,
            "acceptance": acceptance,
            "patch": serde_json::Value::Null,
        });
        if ck::is_object_id(&tip) {
            match ck::diff_binary(facts.dir, base_commit, &tip).await {
                Ok(patch) => {
                    let rel = format!("pool/{tip}.patch");
                    std::fs::write(tmp.join(&rel), &patch).map_err(|e| e.to_string())?;
                    entry["patch"] = serde_json::json!(rel);
                    files.insert(format!("patch_{tip}"), rel);
                }
                Err(why) => entry["patch_error"] = serde_json::json!(why),
            }
        }
        pool_json.push(entry);
    }
    write_json(tmp, "pool/candidates.json", &serde_json::json!(pool_json))?;
    files.insert("pool".into(), "pool/candidates.json".into());

    // Inputs: the task text and the reproducer record.
    std::fs::write(tmp.join("inputs/task_contract.txt"), task_text.as_bytes())
        .map_err(|e| e.to_string())?;
    files.insert("task_contract".into(), "inputs/task_contract.txt".into());
    if let Some(reproducer) = meta.get(super::super::reproduce_step::GENERATED_REPRODUCER_CARD_KEY)
    {
        if !reproducer.is_null() {
            let mut reproducer = reproducer.clone();
            ck::scrub_value(
                &mut reproducer,
                &|s: &str| goal_engine::redact_secrets(s),
                &[],
            );
            write_json(tmp, "inputs/reproducer.json", &reproducer)?;
            files.insert("reproducer".into(), "inputs/reproducer.json".into());
        }
    }

    // The journal prefix (seq <= k), taken before the Checkpoint line exists.
    let cutoff = sj::current_seq();
    let (journal_lines, journal_malformed, journal_run) = sj::read_run_prefix(cutoff)
        .unwrap_or_else(|why| {
            tracing::debug!(target: "permagentd::brain", "no journal prefix: {why}");
            (Vec::new(), 0, String::new())
        });
    std::fs::write(
        tmp.join("journal-prefix.jsonl"),
        journal_lines.join("\n").as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    files.insert("journal_prefix".into(), "journal-prefix.jsonl".into());

    // The allowances: exact remaining balances, counters and elapsed time.
    let spent_tokens = goal_transition::goal_spent_tokens(pool, meta).await;
    let ledger = sj::ledger_slice(&sj::LedgerFilter {
        goal_id: Some(card_id),
        ..Default::default()
    })
    .await;
    let prefix_ledger = match ledger {
        Some(slice) => serde_json::json!({
            "cost_usd": slice.cost_usd,
            "calls": slice.calls,
            "estimated": slice.estimated,
            "call_ids": slice.call_ids,
        }),
        None => serde_json::json!({
            "cost_usd": null,
            "reason": "ledger_unavailable_or_not_a_harness_run",
        }),
    };
    let allowances = ck::allowances_from_meta(meta, now, spent_tokens, prefix_ledger);
    write_json(
        tmp,
        "allowances.json",
        &serde_json::to_value(&allowances).map_err(|e| e.to_string())?,
    )?;
    files.insert("allowances".into(), "allowances.json".into());

    // The pins in force, and the model the first attempt ran on.
    let config = Config::global();
    let mut pins = ck::RecordedPins::from_lookup(|key| config.get_param::<String>(key).ok());
    if let Some((provider, model)) = previous_worker_identity(meta) {
        pins.first_attempt_worker = Some(ck::RolePin {
            provider: provider.to_string(),
            model: model.to_string(),
        });
    }
    pins.first_attempt_role = previous_worker_route(meta)
        .and_then(|r| r.get("role"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);

    // What this boundary supports.
    let single = single_owner_mode();
    let attempts = single_owner::attempts(meta);
    let continuation_evidence = match facts.boundary {
        Boundary::SingleOwnerNoDiff => Some(serde_json::json!({
            "kind": "no_candidate_diff",
            "summary": "The completed attempt produced no candidate diff against the goal base.",
        })),
        Boundary::PlanLanding => facts
            .acceptance
            .filter(|a| a.tier() == LandingTier::Fail)
            .map(single_owner::execution_facts)
            .filter(|f| !f.is_empty())
            .map(|f| {
                let summary: String = f.join("\n").chars().take(2400).collect();
                serde_json::json!({"kind": "failed_execution_checks", "summary": summary})
            }),
    };
    let mut reasons: Vec<String> = Vec::new();
    let mut resumable = true;
    if !single {
        resumable = false;
        reasons.push("pipeline_is_not_single_owner".into());
    }
    if repo.trunk_branch.is_none() {
        resumable = false;
        reasons.push("trunk_is_a_detached_head".into());
    }
    let mut continuation_blockers: Vec<String> = Vec::new();
    if attempts != 1 {
        continuation_blockers.push(format!("single_owner_attempts_is_{attempts}_not_1"));
    }
    if meta.get("worker_escalated").is_some_and(|v| !v.is_null()) {
        continuation_blockers.push("the_escalation_was_already_spent".into());
    }
    if continuation_evidence.is_none() {
        continuation_blockers
            .push("no_execution_failure_evidence_so_the_second_slot_is_not_open".into());
    }
    if pins.first_attempt_worker.is_none() {
        continuation_blockers.push("the_first_attempts_worker_is_unknown".into());
    }
    if let Some(blocker) = allowances.continuation_blocker() {
        continuation_blockers.push(blocker);
    }
    let mut branches_supported: Vec<String> = Vec::new();
    if resumable {
        branches_supported.push("stop".into());
        if continuation_blockers.is_empty() {
            branches_supported.push("continue_same".into());
            branches_supported.push("continue_with".into());
            if ck::fallback_is_distinct(&pins, None) {
                branches_supported.push("fallback".into());
            }
        } else {
            reasons.push(format!("stop_only: {}", continuation_blockers.join("; ")));
        }
    }

    let policy_version = format!(
        "{}/{}/acceptance={}",
        pipeline_mode().as_str(),
        env!("CARGO_PKG_VERSION"),
        al::acceptance_mode().label()
    );
    let ids = crate::cost_router::inventory::current_snapshot_ids();
    let repetition = experiment
        .repetition
        .map(|r| r.to_string())
        .unwrap_or_default();
    let identity = serde_json::json!({
        "task_key": task_key,
        "arm": experiment.arm,
        "block": experiment.block,
        "repetition": repetition,
        "base_commit": base_commit,
        "boundary": ck::BOUNDARY_VERSION,
        "boundary_site": facts.boundary.site(),
        "policy_version": policy_version,
    });
    let meta_out = ck::CheckpointMeta {
        schema: ck::SCHEMA.into(),
        checkpoint_id: String::new(),
        source_occurrence_id: occurrence.to_string(),
        created_at: now.to_rfc3339(),
        boundary: ck::BOUNDARY_VERSION.into(),
        boundary_site: facts.boundary.site().into(),
        stratum: class.stratum,
        trigger_reasons: class.reasons.clone(),
        trigger_flags: class.flags.clone(),
        audit_sample: decision.audit_sample,
        audit_draw: decision.audit_draw,
        cohort_inclusion_probability: decision.cohort_inclusion_probability,
        capture_mode: mode,
        task_key: task_key.to_string(),
        identity: serde_json::Value::Null,
        goal_id: card_id.to_string(),
        experiment: serde_json::to_value(experiment).unwrap_or_default(),
        pipeline_mode: pipeline_mode().as_str().to_string(),
        policy_version,
        inventory_snapshot_id: ids.inventory_snapshot_id,
        price_snapshot_id: ids.price_snapshot_id,
        provider_rng_seed: experiment.provider_rng_seed.clone(),
        provider_rng_seed_reason: experiment
            .provider_rng_seed
            .is_none()
            .then(|| "env_not_set_by_the_eval".to_string()),
        base_commit: base_commit.to_string(),
        trunk_branch: repo.trunk_branch.clone(),
        trunk_tip: repo.trunk_tip.clone(),
        workspace_root: repo.repo_root.to_string_lossy().into_owned(),
        goal_worktree: facts.dir.to_string_lossy().into_owned(),
        goal_branch: repo.goal_branch.clone(),
        goal_head: repo.goal_head.clone(),
        goal_branches: repo.goal_branches.clone(),
        uncommitted_patch_sha256: repo.uncommitted_patch_sha256.clone(),
        untracked_files: repo.untracked_files.clone(),
        untracked_skipped: repo.untracked_skipped.clone(),
        journal_cutoff: serde_json::json!({
            "run_id": journal_run,
            "seq": cutoff,
            "malformed_lines": journal_malformed,
        }),
        session_provider: config.get_param::<String>("GOOSE_PROVIDER").ok(),
        session_model: config.get_param::<String>("GOOSE_MODEL").ok(),
        goal_state,
        fallback_action_id: ck::fallback_action_id(&pins),
        continuation_evidence,
        resumable,
        resumable_reasons: reasons,
        branches_supported,
        pins,
        scrub,
        payloads: std::collections::BTreeMap::new(),
    };
    let max_bytes = ck::max_bytes_from(|key| std::env::var(key).ok());
    ck::seal(
        ck::SealInput {
            tmp_dir: tmp.to_path_buf(),
            root: root.to_path_buf(),
            payload_files: files,
            meta: meta_out,
            identity,
        },
        max_bytes,
    )
}

fn write_json(dir: &std::path::Path, rel: &str, value: &serde_json::Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(rel), text).map_err(|e| format!("{rel}: {e}"))
}

// -- G5b-2: resume -----------------------------------------------------------------

/// G5b-2: resume a single-owner trajectory from a checkpoint under `branch`.
///
/// Fresh state only: the workspace is rebuilt from the checkpoint's bundle and
/// delta, a fresh goal card is created from the captured card (paths remapped,
/// elapsed time rebased, dispatch usage re-scoped, counters NOT reset), the
/// pins were applied by `prepare_branch_run` and are re-verified here, and then:
///
/// - `stop`: only the landing path runs (`settle_single_owner_attempt` over the
///   restored in-progress goal). Single-owner never scores with a reviewer, and
///   the escalation worker is unset so a failed settlement parks instead of
///   requeueing. Afterwards the branch's own ledger must hold zero rows.
/// - `continue_*` / `fallback`: the goal is put back where single-owner's
///   failure settlement leaves it (Ready, failure evidence recorded, one
///   attempt used) and `dispatch_goal_fn` runs the one continuation attempt;
///   the completion path then settles it exactly as in an ordinary run.
pub async fn resume_single_owner(
    session_manager: Arc<crate::session::SessionManager>,
    session_id: &str,
    checkpoint_dir: &std::path::Path,
    branch_text: &str,
) -> Result<(), String> {
    if pipeline_mode() != PipelineMode::SingleOwner {
        return Err("checkpoint resume requires the single_owner pipeline".into());
    }
    let meta = ck::verify_dir(checkpoint_dir)?;
    let branch = ck::Branch::parse(branch_text)?;
    if !meta.resumable || !meta.branches_supported.iter().any(|b| b == branch.kind()) {
        return Err(format!(
            "branch '{}' is not supported at checkpoint {} (supported: {})",
            branch.id(),
            meta.checkpoint_id,
            meta.branches_supported.join(", ")
        ));
    }
    let pins = ck::effective_pins(&branch, &meta.pins)?;
    let config = Config::global();
    ck::verify_pins_applied(&pins, |key| config.get_param::<String>(key).ok())?;

    let card_json = ck::load_card(checkpoint_dir)?;
    let allowances = ck::load_allowances(checkpoint_dir)?;
    let task_text = std::fs::read_to_string(checkpoint_dir.join("inputs/task_contract.txt"))
        .map_err(|e| format!("cannot read the task contract: {e}"))?;

    let message = Message::user().with_text(&task_text);
    let prior = session_manager
        .get_session(session_id, false)
        .await
        .map_err(|e| e.to_string())?;
    if crate::session::budget_task_id(&prior.extension_data).is_none() {
        session_manager
            .begin_budget_task_with_contract(session_id, &message)
            .await
            .map_err(|e| e.to_string())?;
    }
    session_manager
        .add_message(session_id, &message)
        .await
        .map_err(|e| e.to_string())?;
    let session = session_manager
        .get_session(session_id, true)
        .await
        .map_err(|e| e.to_string())?;
    let pool = session_manager
        .pool_clone()
        .await
        .map_err(|e| e.to_string())?;
    let policy = current_headless_dispatch_policy(&session_manager)
        .await
        .ok_or("checkpoint resume requires a headless dispatch policy")?;
    let policy_config = headless_dispatch_policy_config()
        .ok_or("checkpoint resume requires a headless dispatch policy")?;

    // The workspace.
    let restored =
        ck::restore_workspace(checkpoint_dir, &meta, session.working_dir.as_path()).await?;

    // The card: captured metadata, remapped and with the allowances restored.
    let mut metadata = card_json
        .get("metadata_json")
        .cloned()
        .ok_or("card.json has no metadata_json")?;
    ck::remap_strings(&mut metadata, &restored.remap);
    let notes = ck::apply_allowances(
        &mut metadata,
        &allowances,
        chrono::Utc::now(),
        &policy_config.coordinator_session_id,
    );
    let (project, _) = resolve_decompose_project(&pool, Some(&session.working_dir), None).await?;
    let budget_task_id =
        durable_dispatch_budget_task_id(&session_manager, &serde_json::json!({}), Some(session_id))
            .await?;
    if let Some(obj) = metadata.as_object_mut() {
        obj.insert(
            "created_by_session_id".into(),
            serde_json::json!(session_id),
        );
        obj.insert("budget_task_id".into(), serde_json::json!(budget_task_id));
        // A capture taken inside the settle carries its once-per-attempt
        // marker; the restored goal settles that attempt afresh.
        obj.remove(single_owner::SETTLED_SESSION_KEY);
        obj.insert(
            "restored_from_checkpoint".into(),
            serde_json::json!({
                "checkpoint_id": meta.checkpoint_id,
                "branch_id": branch.id(),
                "allowance_notes": notes,
                "pins": pins.notes,
            }),
        );
        if branch.continues() {
            // Where single-owner's failure settlement leaves the goal before
            // its one continuation attempt.
            if let Some(evidence) = &meta.continuation_evidence {
                obj.insert(single_owner::FAILURE_KEY.into(), evidence.clone());
            }
        }
    }
    let card = cards::create_card(
        &pool,
        cards::CreateCard {
            project_id: project.id,
            title: card_json
                .get("title")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Resolve the original issue")
                .to_string(),
            description: card_json
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            card_type: Some("goal".into()),
            column_id: None,
            created_by: Some("henry".into()),
            metadata_json: Some(metadata),
        },
    )
    .await?;
    goal_transition::advance_goal_checked(
        &pool,
        &card.id,
        GoalAction::Ready,
        decisions::ACTOR_SYSTEM,
        None,
        TransitionEffects::default(),
    )
    .await
    .map_err(String::from)?;

    if let ck::Branch::Stop = branch {
        // Back to where the first attempt stood when the landing path ran.
        goal_transition::advance_goal_checked(
            &pool,
            &card.id,
            GoalAction::Dispatch,
            decisions::ACTOR_SYSTEM,
            None,
            TransitionEffects::default(),
        )
        .await
        .map_err(String::from)?;
        let in_progress = cards::get_card(&pool, &card.id)
            .await?
            .ok_or("restored goal disappeared")?;
        acceptance_wiring::settle_single_owner_attempt(&pool, &in_progress, policy.auto_land)
            .await?;
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cost_ledger")
            .fetch_one(&pool)
            .await
            .map_err(|e| e.to_string())?;
        ck::assert_stop_made_no_model_calls(rows.max(0) as u64)?;
        return Ok(());
    }

    let context = PlatformExtensionContext {
        extension_manager: None,
        session: Some(Arc::new(session)),
        session_manager,
    };
    let continue_same = if branch == ck::Branch::ContinueSame {
        Some(
            pins.edit
                .as_ref()
                .ok_or("continue_same requires an edit pin")?,
        )
    } else {
        None
    };
    dispatch_goal_with_checkpoint_pin(
        &context,
        &ProbeCache::new(),
        &card.id,
        None,
        Some(&policy),
        continue_same,
    )
    .await?;
    Ok(())
}
