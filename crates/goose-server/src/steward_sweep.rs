//! The Steward's git-health sweep loop (shape cloned from `strix.rs`).
//!
//! Every pass surveys ONE of the user's active projects (least-recently-scanned
//! first) read-only, and turns detections into exactly two kinds of output:
//!
//!  * **Proposals** — reapable worktrees (merged + clean + fully pushed) and
//!    deletable branches (merged + unprotected + not checked out) become
//!    Tier-2 (user-only) `risk_gate` decisions via
//!    `permagent::steward::hygiene::propose_repo_hygiene`. The sweep itself
//!    NEVER mutates a repository — the only mutation path is the Decision
//!    Inbox effect arm, which re-verifies every predicate at apply time.
//!  * **Alert-only** — failing CI and a dirty primary tree have no effect arm,
//!    so they become a briefing plus a repo-health board card, never a
//!    decision (no fake approve buttons).
//!
//! Honesty laws, inherited from the Guard's loop: no findings → silence, never
//! filler; `gh` being unavailable is a stated fact, not a pretend-clean CI.

use crate::state::AppState;
use permagent::agent_health::{ErrorClass, Outcome as HealthOutcome};
use permagent::projects::{self, Project, UpdateProject};
use permagent::steward::{self, git_health, hygiene};
use sqlx::{Pool, Sqlite};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

/// The Steward's id on the roster (`GIT_STEWARD_FEATURE_ID`).
const STEWARD_AGENT_ID: &str = "git_steward";
/// Config flag (`~/.permagent/config.yaml`). DEFAULT OFF — the sweep files
/// approval items and runs `gh`, so it must be an explicit opt-in.
pub const STEWARD_SCAN_ENABLED_KEY: &str = "steward_scan_enabled";
/// When this project was last swept (ISO-8601), for the one-per-sweep
/// rotation: the least-recently-scanned active project goes next.
const LAST_SCAN_KEY: &str = "steward_last_scan";
const DIRTY_PRIMARY_FLAG: &str = "primary working tree has uncommitted changes";
const CI_FAILURE_PREFIX: &str = "failing CI: ";
/// How often the loop wakes to check the flag and whether a sweep is due.
const CHECK_EVERY: Duration = Duration::from_secs(15 * 60);
/// Sweep cadence config key, in hours.
const SWEEP_HOURS_KEY: &str = "steward_sweep_hours";
/// Repo hygiene does not change four times a day. Clamped to [1h, 1 week].
const DEFAULT_SWEEP_HOURS: u64 = 24;
/// Let boot (and any in-flight goal work) settle before the first sweep.
const STARTUP_DELAY: Duration = Duration::from_secs(300);
/// The default bucket is not a project the Steward sweeps.
const PERSONAL_PROJECT_ID: &str = "00000000-0000-0000-0000-000000000001";

fn is_enabled() -> bool {
    permagent::config::Config::global()
        .get_param::<bool>(STEWARD_SCAN_ENABLED_KEY)
        .unwrap_or(false)
}

fn sweep_interval() -> Duration {
    let hours = permagent::config::Config::global()
        .get_param::<u64>(SWEEP_HOURS_KEY)
        .unwrap_or(DEFAULT_SWEEP_HOURS)
        .clamp(1, 168);
    Duration::from_secs(hours * 3600)
}

pub fn spawn(state: Arc<AppState>) {
    // The loop always spawns and re-reads the flag every tick, so flipping
    // `steward_scan_enabled` takes effect at the next tick — no daemon
    // restart, and no silently-absent loop either way.
    if is_enabled() {
        tracing::info!(
            target: "permagentd::steward",
            "Steward git-health sweep enabled — one repo per sweep, every {}h; detects only, \
             cleanup goes through user-only decisions",
            sweep_interval().as_secs() / 3600
        );
    } else {
        tracing::info!(
            target: "permagentd::steward",
            "Steward git-health sweep is off ({STEWARD_SCAN_ENABLED_KEY}=false) — loop idle \
             until enabled"
        );
    }
    tokio::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        let mut last_sweep: Option<tokio::time::Instant> = None;
        loop {
            let due = last_sweep.is_none_or(|t| t.elapsed() >= sweep_interval());
            if is_enabled() && due {
                last_sweep = Some(tokio::time::Instant::now());
                if let Err(e) = sweep_once(&state).await {
                    tracing::debug!(target: "permagentd::steward", "sweep skipped: {e}");
                    permagent::agent_health::record_global(
                        STEWARD_AGENT_ID,
                        HealthOutcome::failed_from(&e),
                    );
                }
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// The World shows the Steward working only while it genuinely is (same
/// honesty clamp as the Guard's loop — `agentStatus.ts`).
fn announce(state_label: &str) {
    permagent::events::emit(permagent::events::agent_state_changed(
        steward::SELF_KNOWLEDGE_FEATURE.id,
        steward::SELF_KNOWLEDGE_FEATURE.display_name,
        state_label,
    ));
}

async fn sweep_once(state: &Arc<AppState>) -> Result<(), String> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| e.to_string())?;
    let projects = projects::list_projects(&pool, Some("active")).await?;

    // ONE project per sweep, rotating least-recently-scanned first — same
    // shape as the Guard: one focused pass per interval, predictable cycle,
    // and a never-scanned project sorts first (empty stamp).
    let mut candidates: Vec<&Project> = projects
        .iter()
        .filter(|p| p.id != PERSONAL_PROJECT_ID && p.root_path.is_some())
        .collect();
    candidates.sort_by_key(|p| last_scan_stamp(p));
    let Some(project) = candidates.first().copied() else {
        return Ok(());
    };
    let root = PathBuf::from(project.root_path.clone().unwrap_or_default());

    announce("working");
    let health = git_health::collect_repo_health(&root).await;
    // The rotation advances on every attempt — survey, skip, or error — so
    // one broken project can never starve the rest of the cycle.
    if let Err(e) = stamp_last_scan(&pool, project).await {
        tracing::warn!(target: "permagentd::steward", "last-scan stamp failed: {e}");
    }
    // Growth actions the generator keeps reprinting because it never looks
    // at the checkout. The Steward does: if the change is already in this
    // repo, the card comes off the board so Review cannot propose it again.
    let dismissed = crate::routes::growth_verify::dismiss_already_present(&pool, project).await;
    if !dismissed.is_empty() {
        tracing::info!(
            target: "permagentd::steward",
            dismissed = dismissed.len(),
            project = %project.name,
            "dismissed growth actions already present in the repo"
        );
        permagent::events::emit(permagent::events::project_changed(
            &project.id,
            "growth_actions",
        ));
    }
    let Some(health) = health else {
        // A non-repo root is a stated fact, not a degraded pretend-survey.
        tracing::info!(
            target: "permagentd::steward",
            project = %project.name,
            root = %root.display(),
            "root is not a readable git repository — nothing surveyed"
        );
        permagent::agent_health::record(
            &pool,
            STEWARD_AGENT_ID,
            HealthOutcome::Failed {
                class: ErrorClass::SourceUnreadable,
            },
        )
        .await;
        announce("available");
        return Ok(());
    };

    // ── Proposals: detections WITH an effect arm ──
    let mut proposed = 0usize;
    for w in health.worktrees.iter().filter(|w| git_health::reapable(w)) {
        let name = Path::new(&w.entry.path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| w.entry.path.clone());
        let mut evidence = vec![
            format!("worktree: {}", w.entry.path),
            format!(
                "branch: {}",
                w.entry.branch.as_deref().unwrap_or("(detached)")
            ),
            format!("sha: {}", w.entry.head.as_deref().unwrap_or("unknown")),
            "working tree: clean; all commits on a remote".to_string(),
        ];
        if let Some(via) = &w.merged_via {
            evidence.push(format!("merged via: {via}"));
        }
        match hygiene::propose_repo_hygiene(
            &pool,
            hygiene::RepoHygieneProposal {
                action_class: hygiene::ACTION_REPO_WORKTREE_REAP.to_string(),
                repo_path: health.repo_path.clone(),
                worktree_path: Some(w.entry.path.clone()),
                branch: w.entry.branch.clone(),
                evidence,
                headline: format!("Tidy up: remove the finished worktree {name}?"),
                project_id: Some(project.id.clone()),
            },
        )
        .await
        {
            Ok(Some(_)) => proposed += 1,
            Ok(None) => {} // anti-nag: open or previously-rejected — silence
            Err(e) => tracing::warn!(
                target: "permagentd::steward",
                "worktree-reap proposal failed to file: {e}"
            ),
        }
    }
    for b in health.branches.iter().filter(|b| git_health::deletable(b)) {
        let mut evidence = vec![
            format!("branch: {}", b.branch.name),
            format!("sha: {}", b.branch.sha),
            format!("last commit: {}", b.branch.committer_date),
        ];
        if let Some(via) = &b.merged_via {
            evidence.push(format!("merged via: {via}"));
        }
        match hygiene::propose_repo_hygiene(
            &pool,
            hygiene::RepoHygieneProposal {
                action_class: hygiene::ACTION_REPO_BRANCH_DELETE.to_string(),
                repo_path: health.repo_path.clone(),
                worktree_path: None,
                branch: Some(b.branch.name.clone()),
                evidence,
                headline: format!("Tidy up: delete the merged branch {}?", b.branch.name),
                project_id: Some(project.id.clone()),
            },
        )
        .await
        {
            Ok(Some(_)) => proposed += 1,
            Ok(None) => {}
            Err(e) => tracing::warn!(
                target: "permagentd::steward",
                "branch-delete proposal failed to file: {e}"
            ),
        }
    }

    // ── Alert-only: detections WITHOUT an effect arm. A briefing + a
    //    repo-health card — NEVER a decision (no fake approve buttons). ──
    let alert_result = surface_changed_repo_alert(
        &pool,
        project,
        &health.repo_path,
        health.dirty_primary,
        failing_ci_runs(&root).await,
    )
    .await;
    if alert_result.is_err() {
        announce("available");
        return alert_result;
    }

    tracing::info!(
        target: "permagentd::steward",
        project = %project.name,
        proposed,
        "git-health sweep complete — next sweep takes the next least-recently-scanned project"
    );
    // The survey ran end to end on a real repository: that is this agent's
    // artifact, whether or not it had anything to propose.
    permagent::agent_health::record(
        &pool,
        STEWARD_AGENT_ID,
        HealthOutcome::Produced {
            artifact: "repo survey",
        },
    )
    .await;
    announce("available");
    Ok(())
}

/// Compute the observed alert state. An unreadable CI check preserves the
/// last known CI facts. A successful clean check clears the episode so a
/// recurrence can be announced.
fn observed_flags(dirty: bool, ci: Option<&[String]>, previous: &[String]) -> Vec<String> {
    let mut flags: Vec<String> = match ci {
        Some(runs) => runs
            .iter()
            .map(|run| format!("{CI_FAILURE_PREFIX}{run}"))
            .collect(),
        None => previous
            .iter()
            .filter(|flag| flag.starts_with(CI_FAILURE_PREFIX))
            .cloned()
            .collect(),
    };
    if dirty {
        flags.push(DIRTY_PRIMARY_FLAG.to_string());
    }
    flags.sort();
    flags.dedup();
    flags
}

async fn surface_changed_repo_alert(
    pool: &Pool<Sqlite>,
    project: &Project,
    repo_path: &str,
    dirty: bool,
    ci: Option<Vec<String>>,
) -> Result<(), String> {
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT json_extract(metadata_json, '$.steward_alert') FROM projects WHERE id = ?",
    )
    .bind(&project.id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?
    .flatten();
    let mut stored = stored
        .as_deref()
        .map(serde_json::from_str::<RepoAlertState>)
        .transpose()
        .map_err(|e| e.to_string())?;
    if let Some(state) = &stored {
        ensure_repo_alert_briefing(pool, project, state).await?;
    }
    // The creation marker is written in the same insert as the card. It
    // identifies the preceding observation, including a clean observation,
    // so interruption recovery cannot merge two occurrences of the same flag.
    let preceding = alert_checkpoint(stored.as_ref());
    if let Some((card_id, alert_repo, flags)) = sqlx::query_as::<_, (String, String, String)>(
        "SELECT id, json_extract(metadata_json, '$.repo_path'), json_extract(metadata_json, '$.health_flags')
         FROM cards WHERE project_id = ? AND json_extract(metadata_json, '$.steward_alert_after') = ?
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(&project.id)
    .bind(preceding)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?
    {
        let state = RepoAlertState {
            repo_path: alert_repo,
            flags: serde_json::from_str(&flags).map_err(|error| error.to_string())?,
            checkpoint: Some(card_id.clone()),
            card_id: Some(card_id),
        };
        save_repo_alert_state(pool, project, &state).await?;
        ensure_repo_alert_briefing(pool, project, &state).await?;
        stored = Some(state);
    }
    // Seed upgrades from the latest existing repo card, so the first new
    // sweep does not re-announce the same findings after updating.
    let current = stored.as_ref().filter(|state| state.repo_path == repo_path);
    let previous = if let Some(state) = current {
        state.flags.clone()
    } else {
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT json_extract(metadata_json, '$.health_flags') FROM cards
             WHERE project_id = ? AND json_extract(metadata_json, '$.steward_report') = 1
               AND json_extract(metadata_json, '$.repo_path') = ?
               AND json_type(metadata_json, '$.steward_alert_after') IS NULL
             ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(&project.id)
        .bind(repo_path)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?
        .flatten();
        existing
            .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
            .unwrap_or_default()
    };
    let flags = observed_flags(dirty, ci.as_deref(), &previous);
    if current.is_some() && flags == previous {
        return Ok(());
    }
    let card_id = if flags.iter().any(|flag| !previous.contains(flag)) {
        Some(
            create_repo_alert_card(
                pool,
                project,
                repo_path,
                &flags,
                alert_checkpoint(stored.as_ref()),
            )
            .await?,
        )
    } else {
        None
    };
    let state = RepoAlertState {
        repo_path: repo_path.to_string(),
        flags,
        checkpoint: Some(
            card_id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
        ),
        card_id,
    };
    save_repo_alert_state(pool, project, &state).await?;
    ensure_repo_alert_briefing(pool, project, &state).await
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RepoAlertState {
    repo_path: String,
    flags: Vec<String>,
    card_id: Option<String>,
    #[serde(default)]
    checkpoint: Option<String>,
}

fn alert_checkpoint(state: Option<&RepoAlertState>) -> &str {
    match state {
        Some(state) => state
            .checkpoint
            .as_deref()
            .or(state.card_id.as_deref())
            .unwrap_or("legacy"),
        None => "initial",
    }
}

async fn create_repo_alert_card(
    pool: &Pool<Sqlite>,
    project: &Project,
    repo_path: &str,
    flags: &[String],
    preceding: &str,
) -> Result<String, String> {
    let summary = flags.join("; ");
    let card = permagent::cards::create_card(pool, permagent::cards::CreateCard {
        project_id: project.id.clone(),
        title: format!("Steward: repo-health report — {summary}"),
        description: Some(format!(
            "The Git Steward swept the repository. This report is informational.\n\n**Repo:** {repo_path}\n\n**Repo health:**\n- {}",
            flags.join("\n- ")
        )),
        card_type: Some("standard".to_string()),
        column_id: None,
        created_by: Some("henry".to_string()),
        metadata_json: Some(serde_json::json!({
            "steward_report": true,
            "created_by_agent": "steward",
            "repo_path": repo_path,
            "summary": summary,
            "stale_merged_branches": [],
            "orphaned_worktrees": [],
            "health_flags": flags,
            "needs_human_attention": false,
            "steward_alert_after": preceding,
        })),
    }).await?;
    Ok(card.id)
}

async fn save_repo_alert_state(
    pool: &Pool<Sqlite>,
    project: &Project,
    state: &RepoAlertState,
) -> Result<(), String> {
    let encoded = serde_json::to_string(state).map_err(|error| error.to_string())?;
    sqlx::query("UPDATE projects SET metadata_json = json_set(metadata_json, '$.steward_alert', json(?)) WHERE id = ?")
        .bind(encoded).bind(&project.id).execute(pool).await
        .map_err(|error| error.to_string())?;
    Ok(())
}

async fn ensure_repo_alert_briefing(
    pool: &Pool<Sqlite>,
    project: &Project,
    state: &RepoAlertState,
) -> Result<(), String> {
    let Some(card_id) = &state.card_id else {
        return Ok(());
    };
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_briefings WHERE from_agent = 'steward'
          AND kind = 'repo_health_alert' AND ref_kind = 'card' AND ref_id = ?)",
    )
    .bind(card_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    if exists {
        return Ok(());
    }
    permagent::briefings::file_briefing(
        pool,
        permagent::briefings::NewBriefing {
            from_agent: "steward".to_string(),
            kind: "repo_health_alert".to_string(),
            severity: permagent::briefings::Severity::Attention,
            summary: format!("{}: {}", project.name, state.flags.join("; ")),
            detail: Some(format!(
                "Repo: {}\n- {}",
                state.repo_path,
                state.flags.join("\n- ")
            )),
            ref_kind: Some("card".to_string()),
            ref_id: Some(card_id.clone()),
        },
    )
    .await
    .map(|_| ())
    .ok_or_else(|| "failed to file the Steward repo alert briefing".to_string())
}

/// Recent failing CI runs via `gh run list --limit 3`. `None` when gh is
/// unavailable/unauthenticated or the remote isn't GitHub — a stated absence,
/// never a pretend-clean result. `Some(vec![])` = checked and green.
async fn failing_ci_runs(repo: &Path) -> Option<Vec<String>> {
    let mut cmd = tokio::process::Command::new("gh");
    cmd.current_dir(repo)
        .args([
            "run",
            "list",
            "--limit",
            "3",
            "--json",
            "conclusion,workflowName,headBranch",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = cmd.output().await.ok()?;
    if !out.status.success() {
        tracing::info!(
            target: "permagentd::steward",
            repo = %repo.display(),
            "gh unavailable for this repo — CI state not checked (stated, not pretended clean)"
        );
        return None;
    }
    let runs: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(
        runs.as_array()?
            .iter()
            .filter(|r| r.get("conclusion").and_then(|c| c.as_str()) == Some("failure"))
            .map(|r| {
                format!(
                    "{} on {}",
                    r.get("workflowName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("workflow"),
                    r.get("headBranch").and_then(|v| v.as_str()).unwrap_or("?")
                )
            })
            .collect(),
    )
}

/// The project's last-sweep stamp, empty if never swept (sorts first).
fn last_scan_stamp(project: &Project) -> String {
    project
        .metadata_json
        .as_object()
        .and_then(|m| m.get(LAST_SCAN_KEY))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// Advance the rotation. Re-reads the project first (same reason as the
/// Guard's `stamp_last_scan`): the snapshot predates a survey that can take
/// minutes, and `update_project` replaces `metadata_json` wholesale.
async fn stamp_last_scan(pool: &Pool<Sqlite>, project: &Project) -> Result<(), String> {
    let fresh = projects::get_project_by_id_or_slug(pool, &project.id)
        .await
        .ok()
        .flatten();
    let mut meta = fresh
        .as_ref()
        .unwrap_or(project)
        .metadata_json
        .as_object()
        .cloned()
        .unwrap_or_default();
    meta.insert(
        LAST_SCAN_KEY.to_string(),
        serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
    );
    projects::update_project(
        pool,
        &project.id,
        UpdateProject {
            metadata_json: Some(serde_json::Value::Object(meta)),
            ..Default::default()
        },
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repeated_observations_and_recovered_briefings_reuse_the_report() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        permagent::session::spectral_schema::apply_briefings_schema(&pool)
            .await
            .unwrap();
        let project = projects::create_project(
            &pool,
            projects::CreateProject {
                name: "Steward test repo".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let report_count = || {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM cards WHERE project_id = ?")
                .bind(&project.id)
                .fetch_one(&pool)
        };
        let briefing_count = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM agent_briefings WHERE kind = 'repo_health_alert'",
            )
            .fetch_one(&pool)
        };
        let repo = "/fixture/repo";
        let flags = vec![DIRTY_PRIMARY_FLAG.to_string()];
        // The report insert committed before the first project checkpoint.
        let first_card = create_repo_alert_card(&pool, &project, repo, &flags, "initial")
            .await
            .unwrap();
        assert_eq!(briefing_count().await.unwrap(), 0);
        surface_changed_repo_alert(&pool, &project, repo, true, Some(vec![]))
            .await
            .unwrap();
        surface_changed_repo_alert(&pool, &project, repo, true, Some(vec![]))
            .await
            .unwrap();
        assert_eq!(report_count().await.unwrap(), 1);
        assert_eq!(briefing_count().await.unwrap(), 1);
        let first_ref: String = sqlx::query_scalar(
            "SELECT ref_id FROM agent_briefings WHERE kind = 'repo_health_alert'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(first_ref, first_card);

        // Simulate restarting after the checkpoint landed without its briefing.
        sqlx::query("DELETE FROM agent_briefings WHERE kind = 'repo_health_alert'")
            .execute(&pool)
            .await
            .unwrap();
        surface_changed_repo_alert(&pool, &project, repo, true, Some(vec![]))
            .await
            .unwrap();
        assert_eq!(report_count().await.unwrap(), 1);
        assert_eq!(briefing_count().await.unwrap(), 1);

        surface_changed_repo_alert(&pool, &project, repo, false, Some(vec![]))
            .await
            .unwrap();
        let clean_checkpoint: String = sqlx::query_scalar(
            "SELECT json_extract(metadata_json, '$.steward_alert.checkpoint') FROM projects WHERE id = ?",
        ).bind(&project.id).fetch_one(&pool).await.unwrap();
        let recurrent_card =
            create_repo_alert_card(&pool, &project, repo, &flags, &clean_checkpoint)
                .await
                .unwrap();
        assert_ne!(recurrent_card, first_card);
        surface_changed_repo_alert(&pool, &project, repo, true, Some(vec![]))
            .await
            .unwrap();
        assert_eq!(report_count().await.unwrap(), 2);
        assert_eq!(briefing_count().await.unwrap(), 2);
        let new_ref: String =
            sqlx::query_scalar("SELECT ref_id FROM agent_briefings WHERE ref_id = ?")
                .bind(&recurrent_card)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(new_ref, recurrent_card);
    }

    #[test]
    fn unchanged_ci_and_dirty_flags_do_not_form_a_new_alert() {
        let failed = vec!["checks on main".to_string(), "checks on main".to_string()];
        let first = observed_flags(true, Some(&failed), &[]);
        assert_eq!(first.len(), 2);
        assert_eq!(observed_flags(true, Some(&failed), &first), first);
        assert_eq!(observed_flags(true, None, &first), first);
        let cleared = observed_flags(false, Some(&[]), &first);
        assert!(cleared.is_empty());
        assert_eq!(observed_flags(true, Some(&failed), &cleared), first);
    }
}
