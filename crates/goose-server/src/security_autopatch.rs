//! Security finding -> verified fix -> one tap to ship: the daemon half.
//!
//! The policy (what earns a goal, what the worker is told, which gates must
//! pass) is `permagent::security_autopatch`. This module wires it to the
//! Guard's sweep and to the goal board, runs the gates that need a process,
//! and mints the ship card. It adds no merge or push path: the ship card is an
//! ordinary `approve_review` decision, so approval lands through the project's
//! existing landing path.

use crate::state::AppState;
use async_trait::async_trait;
use permagent::agents::platform_extensions::goal_engine::NO_PROJECT_HOOKS;
use permagent::security_autopatch as sa;
use sa::{DiffStats, FindingInput, GateInputs, NewTestEvidence, Recheck, TestRun};
use serde_json::{json, Value};
use sqlx::{Pool, Sqlite};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

const TICK: Duration = Duration::from_secs(60);
const TEST_TIMEOUT: Duration = Duration::from_secs(25 * 60);
/// A goal that has not left Ready (paused, no worker, spend stop) is said out
/// loud after this long.
const WAITING_AFTER_MINUTES: i64 = 30;
/// A worker that has run this long without finishing is called stuck.
const STUCK_AFTER_HOURS: i64 = 4;
/// Review reached, but the verifier never produced a verdict.
const VERDICT_WAIT_MINUTES: i64 = 45;

// ── Gate runner ────────────────────────────────────────────────────────────

/// Everything that needs a process. Stubbed in tests; the real one never runs
/// a coding agent, only the project's own test command, git and the Guard.
#[async_trait]
pub trait GateRunner: Send + Sync {
    async fn run_tests(&self, project_meta: &Value, worktree: &Path) -> Option<TestRun>;
    /// Run the suite on `base` with only the branch's test files overlaid.
    async fn tests_fail_on_base(
        &self,
        project_meta: &Value,
        worktree: &Path,
        base: &str,
        head: &str,
        test_files: &[String],
    ) -> Option<bool>;
    async fn changed_files(&self, worktree: &Path, base: &str, head: &str) -> Option<Vec<String>>;
    async fn diff_stats(&self, worktree: &Path, base: &str, head: &str) -> Option<DiffStats>;
    async fn recheck(
        &self,
        project_name: &str,
        worktree: &Path,
        fingerprint: &str,
        source: Option<&str>,
    ) -> Recheck;
    /// A local branch name for the fix. Never pushed.
    async fn alias_branch(&self, worktree: &Path, alias: &str, head: &str) -> Result<(), String>;
}

pub struct LiveRunner;

fn looks_like_test(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.contains("/tests/")
        || p.starts_with("tests/")
        || p.contains("/test/")
        || p.starts_with("test/")
        || p.contains("__tests__")
        || p.contains(".test.")
        || p.contains(".spec.")
        || p.contains("_test.")
        || p.rsplit('/').next().is_some_and(|f| f.starts_with("test_"))
}

fn test_command(project_meta: &Value, dir: &Path) -> Option<String> {
    if let Some(c) = project_meta.get("test_command").and_then(Value::as_str) {
        if !c.trim().is_empty() {
            return Some(c.trim().to_string());
        }
    }
    if dir.join("Cargo.toml").exists() {
        Some("cargo test".into())
    } else if dir.join("package.json").exists() {
        Some("npm test --silent".into())
    } else if dir.join("pyproject.toml").exists() || dir.join("pytest.ini").exists() {
        Some("python -m pytest -q".into())
    } else {
        None
    }
}

/// Run branch code the way a goal worker's shell runs: a scrubbed environment,
/// and the existing no-outbound-network sandbox when the platform has one.
fn gate_command(dir: &Path, cmd: &str) -> tokio::process::Command {
    use permagent::agents::platform_extensions::developer::shell;
    let mut c = match (
        cfg!(target_os = "macos"),
        Path::new("/usr/bin/sandbox-exec").exists(),
    ) {
        (true, true) => {
            let mut c = tokio::process::Command::new("/usr/bin/sandbox-exec");
            c.args(["-p", shell::NETWORK_FENCE_PROFILE, "/bin/sh", "-c", cmd]);
            c
        }
        _ => {
            let mut c = tokio::process::Command::new("/bin/sh");
            c.arg("-c").arg(cmd);
            c
        }
    };
    c.current_dir(dir)
        .env_clear()
        .envs(sa::gate_env(std::env::vars()))
        .kill_on_drop(true);
    c
}

async fn sh(dir: &Path, cmd: &str, limit: Duration) -> Option<(bool, String)> {
    let out = tokio::time::timeout(limit, gate_command(dir, cmd).output())
        .await
        .ok()?
        .ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let tail: String = text
        .chars()
        .rev()
        .take(600)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Some((out.status.success(), tail))
}

/// Without the project's hooks ([`NO_PROJECT_HOOKS`]): `dir` holds the worker's code.
async fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(NO_PROJECT_HOOKS)
        .args(args)
        .output()
        .await
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

#[async_trait]
impl GateRunner for LiveRunner {
    async fn run_tests(&self, project_meta: &Value, worktree: &Path) -> Option<TestRun> {
        let cmd = test_command(project_meta, worktree)?;
        let (passed, tail) = sh(worktree, &cmd, TEST_TIMEOUT).await?;
        Some(TestRun {
            passed,
            command: cmd,
            summary: tail,
        })
    }

    async fn tests_fail_on_base(
        &self,
        project_meta: &Value,
        worktree: &Path,
        base: &str,
        head: &str,
        test_files: &[String],
    ) -> Option<bool> {
        let tmp = worktree.parent()?.join(format!(
            ".secfix-base-{}",
            head.chars().take(10).collect::<String>()
        ));
        let tmp_s = tmp.to_str()?.to_string();
        // A crash can leave the directory behind; clear it or the add fails forever.
        let _ = git(worktree, &["worktree", "remove", "--force", &tmp_s]).await;
        let _ = std::fs::remove_dir_all(&tmp);
        git(worktree, &["worktree", "prune"]).await;
        git(worktree, &["worktree", "add", "--detach", &tmp_s, base]).await?;
        let result = async {
            let mut args = vec!["checkout", head, "--"];
            args.extend(test_files.iter().map(String::as_str));
            git(&tmp, &args).await?;
            // Only the new tests: a suite that is already red on the base must
            // not let a test look like it proves the fix.
            let full = test_command(project_meta, &tmp)?;
            let cmd = sa::targeted_test_command(&full, test_files)?;
            let (passed, _) = sh(&tmp, &cmd, TEST_TIMEOUT).await?;
            Some(!passed)
        }
        .await;
        let _ = git(worktree, &["worktree", "remove", "--force", &tmp_s]).await;
        result
    }

    async fn changed_files(&self, worktree: &Path, base: &str, head: &str) -> Option<Vec<String>> {
        let out = git(
            worktree,
            &["diff", "--name-only", &format!("{base}..{head}")],
        )
        .await?;
        Some(
            out.lines()
                .map(str::to_string)
                .filter(|l| !l.is_empty())
                .collect(),
        )
    }

    async fn diff_stats(&self, worktree: &Path, base: &str, head: &str) -> Option<DiffStats> {
        let out = git(worktree, &["diff", "--numstat", &format!("{base}..{head}")]).await?;
        let mut s = DiffStats::default();
        for l in out.lines() {
            let mut it = l.split_whitespace();
            let (a, d) = (it.next()?, it.next()?);
            s.files += 1;
            s.lines += a.parse::<usize>().unwrap_or(0) + d.parse::<usize>().unwrap_or(0);
        }
        Some(s)
    }

    async fn recheck(
        &self,
        project_name: &str,
        worktree: &Path,
        fingerprint: &str,
        source: Option<&str>,
    ) -> Recheck {
        if source.is_some_and(|s| s.starts_with("local-sarif:")) {
            return Recheck {
                ran: false,
                still_reported: true,
                detail: "passive SARIF has no local advisory database".into(),
            };
        }
        crate::strix::recheck_clear(project_name, worktree, fingerprint).await
    }

    async fn alias_branch(&self, worktree: &Path, alias: &str, head: &str) -> Result<(), String> {
        git(worktree, &["branch", "-f", alias, head])
            .await
            .map(|_| ())
            .ok_or_else(|| format!("could not create the local branch {alias}"))
    }
}

// ── Trigger ────────────────────────────────────────────────────────────────

pub fn finding_input(f: &crate::strix::Finding) -> FindingInput {
    FindingInput {
        id: f.id.clone(),
        source: f.source.clone(),
        title: f.title.clone(),
        severity: f.severity.clone(),
        cwe: f.cwe.clone(),
        location: f.location.clone(),
        remediation: f.remediation.clone(),
    }
}

// A scan and an operator-triggered rescan can overlap. Serialize the short
// find/claim/write sequence per project so duplicate findings cannot both
// observe an empty ledger and create goals.
static PITCH_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn pitch_lock(project_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = PITCH_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    locks
        .entry(project_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn initial_state(f: &FindingInput) -> sa::SecurityFixState {
    let short = sa::short_id(f);
    sa::SecurityFixState {
        finding_id: f.id.clone(),
        source: f.source.clone(),
        short_id: short.clone(),
        fingerprint: sa::fingerprint(f),
        severity: f.severity.clone(),
        title: f
            .title
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect(),
        branch_alias: sa::branch_alias(&short),
        stage: sa::Stage::Created,
        stage_at: chrono::Utc::now().to_rfc3339(),
        retries: 0,
        gates: None,
        stopped_reason: None,
        retry_context: None,
        last_failed_head: None,
        notified: false,
    }
}

fn state_ledger_state(stage: sa::Stage) -> sa::LedgerState {
    match stage {
        sa::Stage::Shipped => sa::LedgerState::Shipped,
        sa::Stage::Rejected => sa::LedgerState::Rejected,
        sa::Stage::Failed => sa::LedgerState::Failed,
        _ => sa::LedgerState::Pitched,
    }
}

fn goal_matches_finding(card: &permagent::cards::Card, project_id: &str, f: &FindingInput) -> bool {
    if card.project_id != project_id || !sa::is_security_goal(&card.metadata_json) {
        return false;
    }
    if sa::state_of(&card.metadata_json)
        .is_some_and(|state| state.fingerprint == sa::fingerprint(f))
    {
        return true;
    }

    // Recover the crash window after roadmap insertion but before the
    // protected state/ledger writes. The short reference plus exact finding id
    // binds the incomplete goal.
    let marker = format!("(Fix reference: {}.)", sa::short_id(f));
    let mut facts = format!("Finding id: {}\nSeverity: {}\n", f.id, f.severity);
    if let Some(cwe) = &f.cwe {
        facts.push_str(&format!("Class: {cwe}\n"));
    }
    if let Some(location) = &f.location {
        facts.push_str(&format!("Location: {location}\n"));
    }
    card.description.contains(&marker)
        && card
            .description
            .contains(&sa::untrusted_block("finding facts", &facts))
}

async fn recover_goal(
    pool: &Pool<Sqlite>,
    project: &permagent::projects::Project,
    card: &permagent::cards::Card,
    f: &FindingInput,
) -> Result<(), String> {
    let state = sa::state_of(&card.metadata_json).unwrap_or_else(|| initial_state(f));
    sa::write_state(pool, &card.id, &state).await?;
    // Repeatable writes repair a crash after goal insertion without creating
    // another goal or consuming another worker slot.
    permagent::cards::merge_card_metadata(pool, &card.id, json!({ "refinement_budget": 1 }), false)
        .await
        .map_err(|e| e.to_string())?;
    sa::record_ledger(
        pool,
        &project.id,
        &state.short_id,
        &sa::LedgerEntry {
            finding_id: state.finding_id.clone(),
            state: state_ledger_state(state.stage),
            goal_id: Some(card.id.clone()),
            at: chrono::Utc::now().to_rfc3339(),
        },
    )
    .await?;
    if f.source
        .as_deref()
        .is_some_and(|s| s.starts_with("local-sarif:"))
    {
        // Repair only. This path never has an owner-selected worker.
        return Ok(());
    }
    if let Ok(Some(card)) = permagent::cards::get_card(pool, &card.id).await {
        permagent::agents::platform_extensions::orchestrator::dispatch_single_ready_goal(
            pool,
            &project.id,
            &card,
        )
        .await;
    }
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PitchSummary {
    pub created: Vec<String>,
    pub skipped: usize,
    pub failed: usize,
}

/// A scan reported these findings as NEW. Create at most one fix goal per
/// finding, never for an excluded project, never again for one handled.
pub async fn pitch(
    pool: &Pool<Sqlite>,
    project: &permagent::projects::Project,
    fresh: &[FindingInput],
) -> PitchSummary {
    pitch_goals(pool, project, fresh, None).await
}

/// Only paths that parsed a passive report and checked the manifest under
/// this owner-selected project root can issue an original advisory task.
pub(crate) async fn pitch_passive_advisories(
    pool: &Pool<Sqlite>,
    project: &permagent::projects::Project,
    fresh: &[FindingInput],
    validated_root: &Path,
) -> PitchSummary {
    pitch_goals(pool, project, fresh, Some(validated_root)).await
}

async fn pitch_goals(
    pool: &Pool<Sqlite>,
    project: &permagent::projects::Project,
    fresh: &[FindingInput],
    validated_root: Option<&Path>,
) -> PitchSummary {
    let lock = pitch_lock(&project.id);
    let _pitch = lock.lock().await;
    let mut summary = PitchSummary::default();
    for f in fresh {
        let short = sa::short_id(f);
        // Re-read each time: an earlier finding in this batch may share a file,
        // and a concurrent settings edit must not keep authorization stale.
        let meta = match permagent::projects::get_project(pool, &project.id).await {
            Ok(Some(p)) => p.metadata_json,
            Ok(None) => {
                summary.failed += 1;
                tracing::warn!(target: "permagentd::security_autopatch", project = %project.name, "project disappeared before security-fix authorization; skipped");
                continue;
            }
            Err(e) => {
                summary.failed += 1;
                tracing::warn!(target: "permagentd::security_autopatch", project = %project.name, "could not reload live security-fix settings; skipped: {e}");
                continue;
            }
        };
        let settings = sa::Settings::from_project_meta(&meta);
        let ledger = sa::ledger_entry(&meta, &short);
        if sa::decide_trigger(&settings, f, ledger.as_ref()).is_err() {
            summary.skipped += 1;
            continue;
        }
        let existing = match permagent::cards::list_cards(pool, &project.id, Some("goal"), None)
            .await
        {
            Ok(cards) => cards
                .into_iter()
                .find(|card| goal_matches_finding(card, &project.id, f)),
            Err(e) => {
                summary.failed += 1;
                tracing::warn!(target: "permagentd::security_autopatch", project = %project.name, "could not reconcile an existing fix goal: {e}");
                continue;
            }
        };
        if let Some(card) = existing {
            match recover_goal(pool, project, &card, f).await {
                Ok(()) => summary.skipped += 1,
                Err(e) => {
                    summary.failed += 1;
                    tracing::warn!(target: "permagentd::security_autopatch", project = %project.name, card_id = %card.id, "could not recover existing fix goal: {e}");
                }
            }
            continue;
        }
        match create_goal(pool, project, f, &settings, validated_root).await {
            Ok(id) => summary.created.push(id),
            Err(e) => {
                summary.failed += 1;
                tracing::warn!(target: "permagentd::security_autopatch", project = %project.name, "could not create the fix goal: {e}");
                permagent::agent_health::record(
                    pool,
                    permagent::strix::STRIX_FEATURE_ID,
                    permagent::agent_health::Outcome::failed_from(&format!(
                        "security fix goal not created: {e}"
                    )),
                )
                .await;
            }
        }
    }
    summary
}

async fn create_goal(
    pool: &Pool<Sqlite>,
    project: &permagent::projects::Project,
    f: &FindingInput,
    settings: &sa::Settings,
    validated_root: Option<&Path>,
) -> Result<String, String> {
    let card = if let Some(root) = validated_root {
        permagent::goal_transition::insert_passive_advisory_goal(
            pool,
            &project.id,
            f,
            settings,
            root,
        )
        .await
    } else {
        permagent::goal_transition::insert_roadmap_goal(
            pool,
            &project.id,
            permagent::goal_transition::NewRoadmapGoal {
                title: sa::goal_title(f),
                description: Some(
                    if f.source
                        .as_deref()
                        .is_some_and(|s| s.starts_with("local-sarif:"))
                    {
                        sa::passive_advisory_task_description(f, settings)
                    } else {
                        sa::task_description(f, settings)
                    },
                ),
                acceptance_criteria: sa::acceptance_criteria(),
                tags: vec![sa::GOAL_TAG.to_string()],
                depends_on: vec![],
            },
            permagent::decisions::ACTOR_SYSTEM,
        )
        .await
    }
    .map_err(|e| format!("{e:?}"))?;
    let state = initial_state(f);
    sa::write_state(pool, &card.id, &state).await?;
    // The one retry the pipeline owns: the verifier's own rework budget is one.
    permagent::cards::merge_card_metadata(pool, &card.id, json!({ "refinement_budget": 1 }), false)
        .await
        .map_err(|e| e.to_string())?;
    sa::record_ledger(
        pool,
        &project.id,
        &state.short_id,
        &sa::LedgerEntry {
            finding_id: f.id.clone(),
            state: sa::LedgerState::Pitched,
            goal_id: Some(card.id.clone()),
            at: chrono::Utc::now().to_rfc3339(),
        },
    )
    .await?;
    if let Some(card) = permagent::cards::get_card(pool, &card.id)
        .await
        .ok()
        .flatten()
    {
        // Same arbiter as every other trigger: pause, spend and column gates apply.
        permagent::agents::platform_extensions::orchestrator::dispatch_single_ready_goal(
            pool,
            &project.id,
            &card,
        )
        .await;
    }
    Ok(card.id)
}

// ── Pipeline ───────────────────────────────────────────────────────────────

static IN_FLIGHT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

struct FlightGuard(String);
impl FlightGuard {
    fn take(id: &str) -> Option<Self> {
        IN_FLIGHT
            .lock()
            .ok()?
            .insert(id.to_string())
            .then(|| FlightGuard(id.to_string()))
    }
}
impl Drop for FlightGuard {
    fn drop(&mut self) {
        if let Ok(mut s) = IN_FLIGHT.lock() {
            s.remove(&self.0);
        }
    }
}

fn minutes_since(stamp: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(stamp)
        .map(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_minutes())
        .unwrap_or(0)
}

async fn set_stage(
    pool: &Pool<Sqlite>,
    card_id: &str,
    st: &mut sa::SecurityFixState,
    stage: sa::Stage,
) -> bool {
    if st.stage != stage {
        st.stage = stage;
        st.stage_at = chrono::Utc::now().to_rfc3339();
        st.notified = false;
    }
    if let Err(e) = sa::write_state(pool, card_id, st).await {
        tracing::warn!(target: "permagentd::security_autopatch", card_id, "stage not recorded: {e}");
        return false;
    }
    true
}

async fn tell_owner(
    pool: &Pool<Sqlite>,
    card: &permagent::cards::Card,
    event_id: String,
    summary: String,
    detail: String,
) -> bool {
    permagent::briefings::file_briefing_with_id(
        pool,
        event_id,
        permagent::briefings::NewBriefing {
            from_agent: permagent::strix::STRIX_FEATURE_ID.to_string(),
            kind: "security_fix_stopped".to_string(),
            severity: permagent::briefings::Severity::Attention,
            summary,
            detail: Some(detail),
            ref_kind: Some("project".to_string()),
            ref_id: Some(card.project_id.clone()),
        },
    )
    .await
    .is_some()
}

fn notice_event_id(card: &permagent::cards::Card, event: &str, stage_at: &str) -> String {
    // Each stage occurrence gets its own notice identity. This lets retries
    // survive a failed card-state write without suppressing another finding
    // or a later waiting/stuck episode with the same human-readable summary.
    format!("guard:{}:{}:{}", card.id, event, stage_at)
}

/// Stop, once: stage, ledger, briefing and a failed health outcome on the Guard.
async fn stop(
    pool: &Pool<Sqlite>,
    card: &permagent::cards::Card,
    st: &mut sa::SecurityFixState,
    reason: String,
) {
    st.stopped_reason = Some(reason.clone());
    let first = st.stage != sa::Stage::Failed;
    if first {
        let stage_persisted = set_stage(pool, &card.id, st, sa::Stage::Failed).await;
        if stage_persisted {
            let _ = sa::record_ledger(
                pool,
                &card.project_id,
                &st.short_id,
                &sa::LedgerEntry {
                    finding_id: st.finding_id.clone(),
                    state: sa::LedgerState::Failed,
                    goal_id: Some(card.id.clone()),
                    at: chrono::Utc::now().to_rfc3339(),
                },
            )
            .await;
            permagent::agent_health::record(
                pool,
                permagent::strix::STRIX_FEATURE_ID,
                permagent::agent_health::Outcome::failed_from(&format!(
                    "security fix stopped: {reason}"
                )),
            )
            .await;
        }
    }
    if !st.notified {
        let delivered = tell_owner(
            pool,
            card,
            notice_event_id(card, "stopped", "terminal"),
            format!("Security fix stopped: {}", st.title),
            format!("{reason} Nothing was merged or pushed. The finding is still open on the project's Overview."),
        )
        .await;
        if delivered {
            st.notified = true;
            set_stage(pool, &card.id, st, sa::Stage::Failed).await;
        }
    }
}

/// One pass over one security goal. Idempotent: every branch checks the stage.
pub async fn advance(pool: &Pool<Sqlite>, runner: &dyn GateRunner, card_id: &str) {
    let Some(_flight) = FlightGuard::take(card_id) else {
        return;
    };
    let Ok(Some(card)) = permagent::cards::get_card(pool, card_id).await else {
        return;
    };
    let Some(mut st) = sa::state_of(&card.metadata_json) else {
        return;
    };
    let goal_state = card
        .metadata_json
        .get("goal_state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    match goal_state.as_str() {
        "triage" | "ready" => waiting(pool, &card, &mut st).await,
        "in_progress" => {
            if matches!(
                st.stage,
                sa::Stage::Created | sa::Stage::Retrying | sa::Stage::Verifying
            ) {
                set_stage(pool, &card.id, &mut st, sa::Stage::Working).await;
            } else if st.stage == sa::Stage::Working
                && !st.notified
                && minutes_since(&st.stage_at) > STUCK_AFTER_HOURS * 60
            {
                let delivered = tell_owner(
                    pool,
                    &card,
                    notice_event_id(&card, "stuck", &st.stage_at),
                    format!("Security fix looks stuck: {}", st.title),
                    "The coding agent has been working for hours without finishing. Nothing was merged. Check the worker session, then resume this project's roadmap if it was paused.".into(),
                ).await;
                if delivered {
                    st.notified = true;
                    if set_stage(pool, &card.id, &mut st, sa::Stage::Working).await {
                        permagent::agent_health::record(
                            pool,
                            permagent::strix::STRIX_FEATURE_ID,
                            permagent::agent_health::Outcome::failed_from(
                                "security fix is stuck: the worker has run for hours without finishing",
                            ),
                        )
                        .await;
                    }
                }
            }
        }
        "review" => review(pool, runner, &card, &mut st).await,
        "failed" => {
            let why = card
                .metadata_json
                .get("last_error")
                .and_then(Value::as_str)
                .unwrap_or(
                    "the worker and its one retry did not produce a fix that passes the checks.",
                );
            let message = format!(
                "The automatic fix for \"{}\" did not pass after a second try: {why}",
                st.title
            );
            stop(pool, &card, &mut st, message).await;
        }
        "complete" if st.stage != sa::Stage::Shipped => {
            set_stage(pool, &card.id, &mut st, sa::Stage::Shipped).await;
            let _ = sa::record_ledger(
                pool,
                &card.project_id,
                &st.short_id,
                &sa::LedgerEntry {
                    finding_id: st.finding_id.clone(),
                    state: sa::LedgerState::Shipped,
                    goal_id: Some(card.id.clone()),
                    at: chrono::Utc::now().to_rfc3339(),
                },
            )
            .await;
        }
        "cancelled" if st.stage != sa::Stage::Rejected => {
            // Cancelled from the board is as final as declining the card.
            set_stage(pool, &card.id, &mut st, sa::Stage::Rejected).await;
            let _ = sa::record_ledger(
                pool,
                &card.project_id,
                &st.short_id,
                &sa::LedgerEntry {
                    finding_id: st.finding_id.clone(),
                    state: sa::LedgerState::Rejected,
                    goal_id: Some(card.id.clone()),
                    at: chrono::Utc::now().to_rfc3339(),
                },
            )
            .await;
        }
        _ => {}
    }
}

async fn waiting(
    pool: &Pool<Sqlite>,
    card: &permagent::cards::Card,
    st: &mut sa::SecurityFixState,
) {
    // Keep nudging the one dispatch arbiter; it applies pause and spend rules.
    permagent::agents::platform_extensions::orchestrator::dispatch_single_ready_goal(
        pool,
        &card.project_id,
        card,
    )
    .await;
    if st.notified {
        return;
    }
    let passive = match permagent::goal_attempts::passive_advisory_task(pool, &card.id).await {
        Ok(task) => task.is_some(),
        Err(error) => {
            tracing::warn!(goal = %card.id, %error, "cannot identify security goal dispatch policy");
            return;
        }
    };
    let paused = permagent::projects::list_tags(pool, &card.project_id)
        .await
        .map(|t| t.iter().any(|x| x == "roadmap_paused"))
        .unwrap_or(false);
    if (!passive || paused) && minutes_since(&st.stage_at) < WAITING_AFTER_MINUTES {
        return;
    }
    let owner_action;
    let (why, action) = if passive {
        let resume = if paused {
            "Resume the project roadmap, then open project Chat."
        } else {
            "Open project Chat."
        };
        owner_action = format!("{resume} Ask to dispatch goal {} to the Permagent worker. The native worker records which model edited the local manifest for independent review.", card.id);
        (
            "waiting for the owner to select the native worker",
            owner_action.as_str(),
        )
    } else if paused {
        (
            "waiting: this project's roadmap is paused",
            "Resume this project's roadmap from its project settings; Guard will retry automatically.",
        )
    } else {
        (
            "waiting: no coding agent (Claude Code or Codex) has been able to start it",
            "Install or configure Codex or Claude Code for the daemon and make its executable available on the worker PATH; Guard will retry automatically.",
        )
    };
    let summary = if passive {
        let step = if paused {
            "Resume the roadmap. In"
        } else {
            "In"
        };
        format!("Security fix is waiting: {step} project Chat, dispatch goal {} to the Permagent worker for {}.", card.id, st.title)
    } else {
        format!("Security fix is waiting: {}", st.title)
    };
    let delivered = tell_owner(
        pool,
        card,
        notice_event_id(card, "waiting", &st.stage_at),
        summary,
        format!("{why}. {action}"),
    )
    .await;
    if delivered {
        st.notified = true;
        let stage = st.stage;
        if set_stage(pool, &card.id, st, stage).await && !passive {
            permagent::agent_health::record(
                pool,
                permagent::strix::STRIX_FEATURE_ID,
                permagent::agent_health::Outcome::failed_from(why),
            )
            .await;
        }
    }
}

/// A verdict counts only for the head it was produced for. A verdict that
/// names no head (written before heads were recorded) is treated as stale.
pub fn verdict_is_for_head(verdict: &Value, head: Option<&str>) -> bool {
    match (verdict.get("head_commit").and_then(Value::as_str), head) {
        (Some(v), Some(h)) => v == h,
        _ => false,
    }
}

/// Does the worker's report explain a change larger than the bound?
pub fn explains_size(report: &str) -> bool {
    let lower = report.to_ascii_lowercase();
    lower
        .find("why this is larger")
        .map(|i| {
            report
                .get(i..)
                .unwrap_or("")
                .lines()
                .skip(1)
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .chars()
                .count()
                >= 40
        })
        .unwrap_or(false)
}

fn review_input(verdict: &Value) -> Option<sa::ReviewInput> {
    let ir = verdict.get("independent_review")?;
    let decision = ir.get("decision").and_then(Value::as_str).unwrap_or("");
    let status = verdict.get("status").and_then(Value::as_str).unwrap_or("");
    let reviewer = ir
        .pointer("/reviewer/model")
        .or_else(|| ir.get("reviewer"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(sa::ReviewInput {
        approved: decision == "passed" && status == "pass",
        cross_family: ir
            .get("cross_family")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        reviewer,
        reason: ir
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or(decision)
            .to_string(),
    })
}

async fn review(
    pool: &Pool<Sqlite>,
    runner: &dyn GateRunner,
    card: &permagent::cards::Card,
    st: &mut sa::SecurityFixState,
) {
    if matches!(
        st.stage,
        sa::Stage::Ready | sa::Stage::Failed | sa::Stage::Shipped | sa::Stage::Rejected
    ) {
        return;
    }
    let ev = card
        .metadata_json
        .get("dispatch_evidence")
        .cloned()
        .unwrap_or(Value::Null);
    let verdict = ev.get("verdict").cloned().unwrap_or(Value::Null);
    if st.stage != sa::Stage::Verifying {
        set_stage(pool, &card.id, st, sa::Stage::Verifying).await;
    }
    if verdict.is_null() {
        if minutes_since(&st.stage_at) > VERDICT_WAIT_MINUTES {
            stop(
                pool,
                card,
                st,
                "The independent check never finished, so the fix was not offered to you.".into(),
            )
            .await;
        }
        return;
    }
    let s = |k: &str| ev.get(k).and_then(Value::as_str).map(str::to_string);
    if !verdict_is_for_head(&verdict, s("head_commit").as_deref()) {
        // A verdict for another commit (the round before a retry) proves nothing
        // about this one. Wait for the verifier to run again.
        if minutes_since(&st.stage_at) > VERDICT_WAIT_MINUTES {
            stop(pool, card, st, "The independent check never finished for the final commit, so the fix was not offered to you.".into()).await;
        }
        return;
    }
    let (Some(wt), Some(head)) = (s("worktree_path"), s("head_commit")) else {
        stop(pool, card, st, "The worker left no commit to check.".into()).await;
        return;
    };
    let base = s("work_base_commit")
        .or_else(|| s("baseline_commit"))
        .unwrap_or_default();
    if st.last_failed_head.as_deref() == Some(head.as_str()) {
        stop(pool, card, st, "The retry added no new commit.".into()).await;
        return;
    }
    let review = review_input(&verdict);
    // A missing or truncated patch needs a person. Trying the same change
    // again cannot give the reviewer the absent source.
    let not_shown = verdict
        .get("independent_review")
        .map_or(0, sa::source_files_not_shown);
    if not_shown > 0 {
        let files = match not_shown {
            1 => "1 source file".to_string(),
            n => format!("{n} source files"),
        };
        let reason = if review.as_ref().is_some_and(|r| r.approved) {
            format!("The independent reviewer approved only part of the fix. {files} did not fit into the review. The fix was not offered to you.")
        } else {
            format!("The independent review could not cover the whole fix. It missed all or part of {files}. The fix was not offered to you.")
        };
        stop(pool, card, st, reason).await;
        return;
    }
    let project = permagent::projects::get_project(pool, &card.project_id)
        .await
        .ok()
        .flatten();
    let pmeta = project
        .as_ref()
        .map(|p| p.metadata_json.clone())
        .unwrap_or(Value::Null);
    let pname = project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
    let settings = sa::Settings::from_project_meta(&pmeta);
    let passive_advisory = st
        .source
        .as_deref()
        .is_some_and(|source| source.starts_with("local-sarif:"));
    let wt = PathBuf::from(wt);

    let mut inputs = GateInputs {
        review,
        passive_advisory,
        ..Default::default()
    };
    inputs.tests = runner.run_tests(&pmeta, &wt).await;
    inputs.diff = runner.diff_stats(&wt, &base, &head).await;
    inputs.size_explanation = ev
        .get("worker_summary")
        .and_then(Value::as_str)
        .is_some_and(explains_size);
    if let Some(files) = runner.changed_files(&wt, &base, &head).await {
        let test_files: Vec<String> = files.into_iter().filter(|f| looks_like_test(f)).collect();
        let on_branch = inputs.tests.as_ref().map(|t| t.passed);
        let fails = if test_files.is_empty() {
            None
        } else {
            runner
                .tests_fail_on_base(&pmeta, &wt, &base, &head, &test_files)
                .await
        };
        inputs.new_test = Some(NewTestEvidence {
            test_files,
            fails_on_base: fails,
            passes_on_branch: on_branch,
        });
    }
    inputs.recheck = Some(
        runner
            .recheck(&pname, &wt, &st.fingerprint, st.source.as_deref())
            .await,
    );

    let report = sa::evaluate_gates(&settings, &inputs);
    let record = sa::GateRecord {
        passed: report.passed,
        head_commit: head.clone(),
        evaluated_at: chrono::Utc::now().to_rfc3339(),
        not_surgical: report.not_surgical,
        gates: report.gates.clone(),
    };
    st.gates = Some(record);

    if report.passed {
        if let Err(e) = runner.alias_branch(&wt, &st.branch_alias, &head).await {
            tracing::warn!(target: "permagentd::security_autopatch", "{e}");
        }
        let worker = card
            .metadata_json
            .get("worker_key")
            .and_then(Value::as_str)
            .unwrap_or("the coding agent")
            .to_string();
        mint_ship_card(pool, card, st, &report, inputs.diff, &worker).await;
        return;
    }

    st.last_failed_head = Some(head);
    st.retry_context = Some(sa::retry_instruction(&report));
    match permagent::goal_refinement::apply(
        pool,
        &card.id,
        &card.project_id,
        &card.title,
        &card.metadata_json,
        &sa::retry_instruction(&report),
        1,
    )
    .await
    {
        Ok(permagent::goal_refinement::Applied::Requeued { .. }) => {
            st.retries += 1;
            set_stage(pool, &card.id, st, sa::Stage::Retrying).await;
            if let Ok(Some(c)) = permagent::cards::get_card(pool, &card.id).await {
                permagent::agents::platform_extensions::orchestrator::dispatch_single_ready_goal(
                    pool,
                    &card.project_id,
                    &c,
                )
                .await;
            }
        }
        _ => {
            let msg = sa::stopped_message(&st.title, &report);
            stop(pool, card, st, msg).await;
        }
    }
}

async fn mint_ship_card(
    pool: &Pool<Sqlite>,
    card: &permagent::cards::Card,
    st: &mut sa::SecurityFixState,
    report: &sa::GateReport,
    diff: Option<DiffStats>,
    worker: &str,
) {
    let expected_detail = sa::ship_detail(st, report, diff, worker);
    let expected_payload = json!({
        "completion_check": report
            .gates
            .iter()
            .map(|g| format!("{}: {}", g.name, g.detail))
            .collect::<Vec<_>>()
            .join("; ")
    });
    let open = match permagent::decisions::list_open_decisions_for_goal(
        pool,
        &card.id,
        "approve_review",
    )
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            stop(
                pool,
                card,
                st,
                format!(
                    "The fix passed its checks but existing review decisions could not be checked: {e}"
                ),
            )
            .await;
            return;
        }
    };
    let mut kept_exact = false;
    for existing in open {
        let exact_match = !kept_exact
            && existing.tier >= 2
            && existing.headline == sa::SHIP_HEADLINE
            && existing.project_id.as_deref() == Some(card.project_id.as_str())
            && existing.detail == expected_detail
            && existing.payload == expected_payload;
        if exact_match {
            kept_exact = true;
            continue;
        }
        if let Err(e) = permagent::decisions::supersede_decision(
            pool,
            &existing.id,
            "replaced stale or non-Ship review decision with Tier-2 security Ship card",
        )
        .await
        {
            stop(
                pool,
                card,
                st,
                format!(
                    "The fix passed its checks but a non-Ship review decision could not be replaced: {e}"
                ),
            )
            .await;
            return;
        }
    }
    if kept_exact {
        set_stage(pool, &card.id, st, sa::Stage::Ready).await;
        return;
    }
    let made = permagent::decisions::create_decision(
        pool,
        permagent::decisions::NewDecision {
            kind: "approve_review".to_string(),
            goal_id: Some(card.id.clone()),
            project_id: Some(card.project_id.clone()),
            headline: Some(sa::SHIP_HEADLINE.to_string()),
            detail: Some(expected_detail),
            payload: expected_payload,
            // Not a seeded class: resolves fail-closed to tier 2, the owner alone.
            action_class: Some(sa::SHIP_ACTION_CLASS.to_string()),
            ..Default::default()
        },
    )
    .await;
    match made {
        Ok(_) => {
            set_stage(pool, &card.id, st, sa::Stage::Ready).await;
            permagent::agent_health::record(
                pool,
                permagent::strix::STRIX_FEATURE_ID,
                permagent::agent_health::Outcome::Produced {
                    artifact: "security fix",
                },
            )
            .await;
        }
        Err(e) => {
            stop(
                pool,
                card,
                st,
                format!("The fix passed its checks but the ship card could not be created: {e}"),
            )
            .await
        }
    }
}

/// One tick: every live security goal, in order.
pub async fn tick(pool: &Pool<Sqlite>, runner: &dyn GateRunner) {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM cards WHERE card_type='goal' AND archived_at IS NULL \
         AND json_extract(metadata_json,'$.security_fix') IS NOT NULL \
         AND COALESCE(json_extract(metadata_json,'$.security_fix.stage'),'') NOT IN ('shipped','rejected','failed') \
         ORDER BY created_at",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    for id in ids {
        advance(pool, runner, &id).await;
    }
}

pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            if let Ok(pool) = state.session_manager().pool_clone().await {
                tick(&pool, &LiveRunner).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Stub {
        tests_pass: bool,
        fails_on_base: Option<bool>,
        files: Vec<String>,
        stats: Option<DiffStats>,
        recheck_clear: bool,
        aliased: AtomicUsize,
    }

    /// Real Git/test evidence with only the Guard recheck injected. The human
    /// review verdict is also supplied deterministically by `into_review`.
    struct LiveFixtureRunner;

    #[async_trait]
    impl GateRunner for LiveFixtureRunner {
        async fn run_tests(&self, meta: &Value, path: &Path) -> Option<TestRun> {
            LiveRunner.run_tests(meta, path).await
        }
        async fn tests_fail_on_base(
            &self,
            meta: &Value,
            path: &Path,
            base: &str,
            head: &str,
            files: &[String],
        ) -> Option<bool> {
            LiveRunner
                .tests_fail_on_base(meta, path, base, head, files)
                .await
        }
        async fn changed_files(&self, path: &Path, base: &str, head: &str) -> Option<Vec<String>> {
            LiveRunner.changed_files(path, base, head).await
        }
        async fn diff_stats(&self, path: &Path, base: &str, head: &str) -> Option<DiffStats> {
            LiveRunner.diff_stats(path, base, head).await
        }
        async fn recheck(&self, _: &str, _: &Path, _: &str, _: Option<&str>) -> Recheck {
            Recheck {
                ran: true,
                still_reported: false,
                detail: "synthetic benign fixture; live Guard scanner not run".into(),
            }
        }
        async fn alias_branch(&self, path: &Path, alias: &str, head: &str) -> Result<(), String> {
            LiveRunner.alias_branch(path, alias, head).await
        }
    }

    impl Stub {
        fn good() -> Self {
            Stub {
                tests_pass: true,
                fails_on_base: Some(true),
                files: vec!["src/a.rs".into(), "tests/a_test.rs".into()],
                stats: Some(DiffStats {
                    files: 2,
                    lines: 30,
                }),
                recheck_clear: true,
                aliased: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl GateRunner for Stub {
        async fn run_tests(&self, _: &Value, _: &Path) -> Option<TestRun> {
            Some(TestRun {
                passed: self.tests_pass,
                command: "stub test".into(),
                summary: "stub".into(),
            })
        }
        async fn tests_fail_on_base(
            &self,
            _: &Value,
            _: &Path,
            _: &str,
            _: &str,
            _: &[String],
        ) -> Option<bool> {
            self.fails_on_base
        }
        async fn changed_files(&self, _: &Path, _: &str, _: &str) -> Option<Vec<String>> {
            Some(self.files.clone())
        }
        async fn diff_stats(&self, _: &Path, _: &str, _: &str) -> Option<DiffStats> {
            self.stats
        }
        async fn recheck(&self, _: &str, _: &Path, _: &str, source: Option<&str>) -> Recheck {
            if source.is_some_and(|s| s.starts_with("local-sarif:")) {
                return LiveRunner.recheck("", Path::new(""), "", source).await;
            }
            Recheck {
                ran: true,
                still_reported: !self.recheck_clear,
                detail: String::new(),
            }
        }
        async fn alias_branch(&self, _: &Path, _: &str, _: &str) -> Result<(), String> {
            self.aliased.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn passive_advisory_gate_never_starts_strix_recheck() {
        let recheck = LiveRunner
            .recheck(
                "synthetic",
                Path::new("/does/not/exist"),
                "fingerprint",
                Some("local-sarif:osv"),
            )
            .await;
        assert!(!recheck.ran);
        assert!(recheck.detail.contains("no local advisory database"));
    }

    async fn pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        permagent::agent_health::apply_schema(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn owner_briefing_retry_is_idempotent_per_goal_not_per_summary() {
        let pool = pool().await;
        sqlx::query("DROP TABLE agent_briefings")
            .execute(&pool)
            .await
            .unwrap();
        let card = permagent::cards::Card {
            id: "synthetic-guard-goal".into(),
            project_id: "synthetic-project".into(),
            card_type: "goal".into(),
            title: "Synthetic advisory fix".into(),
            description: String::new(),
            column_id: "ready".into(),
            position: 0,
            created_by: "test".into(),
            assigned_to: None,
            metadata_json: Value::Null,
            created_at: String::new(),
            updated_at: String::new(),
            archived_at: None,
        };

        let summary = "Security fix is waiting: Synthetic advisory fix";
        let detail = "Install or configure a local worker.";
        let first_event = "guard:synthetic-guard-goal:Created:stage-1";
        assert!(
            !tell_owner(
                &pool,
                &card,
                first_event.into(),
                summary.into(),
                detail.into()
            )
            .await,
            "a missing briefing table must not count as a delivered notice"
        );

        permagent::session::spectral_schema::apply_briefings_schema(&pool)
            .await
            .unwrap();
        assert!(
            tell_owner(
                &pool,
                &card,
                first_event.into(),
                summary.into(),
                detail.into()
            )
            .await
        );
        assert!(
            tell_owner(
                &pool,
                &card,
                first_event.into(),
                summary.into(),
                detail.into()
            )
            .await
        );

        let mut second_card = card.clone();
        second_card.id = "synthetic-guard-goal-2".into();
        assert!(
            tell_owner(
                &pool,
                &second_card,
                "guard:synthetic-guard-goal-2:Created:stage-1".into(),
                summary.into(),
                detail.into(),
            )
            .await
        );

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_briefings
             WHERE from_agent=? AND summary=? AND detail=? AND ref_id=?",
        )
        .bind(permagent::strix::STRIX_FEATURE_ID)
        .bind(summary)
        .bind(detail)
        .bind(&card.project_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 2, "same-title goals each need an owner briefing");
        assert_eq!(
            permagent::briefings::try_unacknowledged(&pool, 20)
                .await
                .unwrap()
                .len(),
            2,
            "both durable notifications must appear in the ordinary owner read path"
        );
    }

    async fn project(pool: &Pool<Sqlite>, name: &str, meta: Value) -> permagent::projects::Project {
        let dir = tempfile::tempdir().unwrap().keep();
        let p = permagent::projects::create_project(
            pool,
            permagent::projects::CreateProject {
                name: name.into(),
                root_path: Some(dir.to_string_lossy().to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        if !meta.is_null() {
            permagent::projects::update_project(
                pool,
                &p.id,
                permagent::projects::UpdateProject {
                    metadata_json: Some(meta),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        permagent::projects::get_project(pool, &p.id)
            .await
            .unwrap()
            .unwrap()
    }

    fn finding(id: &str, sev: &str, loc: &str) -> FindingInput {
        FindingInput {
            id: id.into(),
            source: None,
            title: "Unescaped value in a template".into(),
            severity: sev.into(),
            cwe: Some("CWE-79".into()),
            location: Some(loc.into()),
            remediation: None,
        }
    }

    async fn goal_count(pool: &Pool<Sqlite>) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM cards WHERE card_type='goal'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// Put a freshly pitched goal in Review with the worker's evidence and a
    /// verifier verdict, as the completion path and verifier would.
    async fn into_review(pool: &Pool<Sqlite>, card_id: &str, head: &str, review_passed: bool) {
        let ev = json!({
            "worktree_path": "/nonexistent/secfix", "baseline_commit": "base0", "work_base_commit": "base0",
            "head_commit": head, "commits": ["x fix"],
            "worker_summary": "What changed: one line.",
            "verdict": {"head_commit": head, "status": if review_passed {"pass"} else {"fail"},
                "independent_review": {"decision": if review_passed {"passed"} else {"rejected"},
                    "cross_family": true, "reviewer": {"model": "other-family-model"}, "reason": "blocked"}}
        });
        let project_id: String = sqlx::query_scalar("SELECT project_id FROM cards WHERE id=?")
            .bind(card_id)
            .fetch_one(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE cards SET column_id=(SELECT id FROM board_columns WHERE project_id=? AND state_binding='review'), metadata_json=json_set(metadata_json,'$.goal_state','review','$.dispatch_evidence',json(?)) WHERE id=?")
            .bind(project_id).bind(ev.to_string()).bind(card_id).execute(pool).await.unwrap();
    }

    async fn ship_cards(pool: &Pool<Sqlite>, card_id: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM decisions WHERE goal_id=? AND kind='approve_review' AND status='open'")
            .bind(card_id).fetch_one(pool).await.unwrap()
    }

    #[tokio::test]
    async fn one_goal_per_finding_and_no_duplicate_on_rescan() {
        let pool = pool().await;
        let p = project(&pool, "Dedupe", Value::Null).await;
        let f = finding("CWE-79:src/a.rs", "high", "src/a.rs");
        let first = pitch(&pool, &p, std::slice::from_ref(&f)).await;
        assert_eq!(first.created.len(), 1);
        // Same finding again, and the same file with a drifted line.
        let again = pitch(
            &pool,
            &p,
            &[
                f.clone(),
                finding("CWE-79:src/a.rs:44", "high", "src/a.rs:44"),
            ],
        )
        .await;
        assert!(again.created.is_empty() && again.skipped == 2);
        assert_eq!(goal_count(&pool).await, 1);
        let card = permagent::cards::get_card(&pool, &first.created[0])
            .await
            .unwrap()
            .unwrap();
        assert!(sa::is_security_goal(&card.metadata_json));
        assert!(
            card.description.contains("RUN THE FULL TEST SUITE"),
            "task template is the description"
        );
        // Another file is another finding.
        let other = pitch(&pool, &p, &[finding("CWE-79:src/b.rs", "high", "src/b.rs")]).await;
        assert_eq!(other.created.len(), 1);
    }

    #[tokio::test]
    async fn only_a_new_validated_passive_import_can_issue_an_original_task() {
        let pool = pool().await;
        let project = project(&pool, "Passive origin", Value::Null).await;
        let root = Path::new(project.root_path.as_ref().unwrap())
            .canonicalize()
            .unwrap();
        let mut finding = finding("fixture-pin", "high", "requirements.txt");
        finding.source = Some("local-sarif:fixture".into());
        let ordinary = pitch(&pool, &project, std::slice::from_ref(&finding))
            .await
            .created
            .remove(0);
        let count = |goal: String| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM goal_execution_bindings WHERE goal_id=? AND authority='native'")
                    .bind(goal).fetch_one(&pool).await.unwrap()
            }
        };
        assert_eq!(
            count(ordinary.clone()).await,
            0,
            "a source label alone grants nothing"
        );
        let repeated =
            pitch_passive_advisories(&pool, &project, std::slice::from_ref(&finding), &root).await;
        assert_eq!(repeated.skipped, 1);
        assert_eq!(
            count(ordinary).await,
            0,
            "a later import cannot backfill a historical origin"
        );
        finding.id = "fixture-other-pin".into();
        finding.location = Some("Cargo.lock".into());
        let new = pitch_passive_advisories(&pool, &project, &[finding], &root)
            .await
            .created
            .remove(0);
        assert_eq!(count(new).await, 1);
    }

    #[tokio::test]
    async fn concurrent_pitch_and_restart_recovery_keep_one_goal() {
        let pool = pool().await;
        let p = project(&pool, "Recovery", Value::Null).await;
        let f = finding("CWE-79:src/a.rs", "high", "src/a.rs");
        let left = vec![f.clone()];
        let right = vec![f.clone()];
        let (a, b) = tokio::join!(pitch(&pool, &p, &left), pitch(&pool, &p, &right));
        assert_eq!(
            a.created.len() + b.created.len(),
            1,
            "concurrent scans claim one goal"
        );
        assert_eq!(goal_count(&pool).await, 1);

        let card_id = a
            .created
            .first()
            .or_else(|| b.created.first())
            .unwrap()
            .clone();
        let short = sa::short_id(&f);
        let ledger_path = format!("$.security_autopatch.ledger.{short}");
        sqlx::query(
            "UPDATE cards SET metadata_json=json_remove(metadata_json,'$.security_fix') WHERE id=?",
        )
        .bind(&card_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE projects SET metadata_json=json_remove(metadata_json,?) WHERE id=?")
            .bind(ledger_path)
            .bind(&p.id)
            .execute(&pool)
            .await
            .unwrap();

        // Model a daemon restart after goal insertion but before the protected
        // card state and project ledger were durably written.
        let recovered = pitch(&pool, &p, std::slice::from_ref(&f)).await;
        assert!(recovered.created.is_empty());
        assert_eq!(recovered.skipped, 1);
        assert_eq!(
            goal_count(&pool).await,
            1,
            "recovery must not create a duplicate"
        );
        let card = permagent::cards::get_card(&pool, &card_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sa::state_of(&card.metadata_json).unwrap().fingerprint,
            sa::fingerprint(&f)
        );
        let restored_project = permagent::projects::get_project(&pool, &p.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sa::ledger_entry(&restored_project.metadata_json, &short)
                .unwrap()
                .goal_id
                .as_deref(),
            Some(card_id.as_str())
        );

        let other_finding = finding("CWE-80:src/b.rs", "high", "src/b.rs");
        let other_project = project(&pool, "Other recovery", Value::Null).await;
        assert!(!goal_matches_finding(&card, &p.id, &other_finding));
        assert!(!goal_matches_finding(&card, &other_project.id, &f));
    }

    #[tokio::test]
    async fn excluded_projects_and_low_severity_never_get_a_goal() {
        let pool = pool().await;
        let stale = project(&pool, "Live settings", Value::Null).await;
        permagent::projects::update_project(
            &pool,
            &stale.id,
            permagent::projects::UpdateProject {
                metadata_json: Some(json!({"security_autopatch":{"enabled":false}})),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut imported = finding("static-osv-OSV-1-live", "critical", "Cargo.lock");
        imported.source = Some("local-sarif:osv-scanner".into());
        assert!(
            pitch(&pool, &stale, &[imported]).await.created.is_empty(),
            "authorization must use current settings rather than a stale scan object"
        );
        let ex = project(
            &pool,
            "Excluded",
            json!({"security_autopatch": {"excluded": true}}),
        )
        .await;
        assert!(pitch(&pool, &ex, &[finding("CWE-1:a", "critical", "a")])
            .await
            .created
            .is_empty());
        let p = project(&pool, "Normal", Value::Null).await;
        assert!(pitch(&pool, &p, &[finding("CWE-1:a", "low", "a")])
            .await
            .created
            .is_empty());
        assert_eq!(goal_count(&pool).await, 0);
        // The threshold is configurable.
        let strict = project(
            &pool,
            "Strict",
            json!({"security_autopatch": {"min_severity": "high"}}),
        )
        .await;
        assert!(pitch(&pool, &strict, &[finding("CWE-2:b", "medium", "b")])
            .await
            .created
            .is_empty());
        assert_eq!(
            pitch(&pool, &strict, &[finding("CWE-2:b", "high", "b")])
                .await
                .created
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn a_security_goal_outranks_older_goals_in_the_ready_queue() {
        let pool = pool().await;
        let p = project(&pool, "Queue", Value::Null).await;
        let plain = permagent::goal_transition::insert_roadmap_goal(
            &pool,
            &p.id,
            permagent::goal_transition::NewRoadmapGoal {
                title: "Older plain goal".into(),
                description: None,
                acceptance_criteria: vec![],
                tags: vec![],
                depends_on: vec![],
            },
            permagent::decisions::ACTOR_SYSTEM,
        )
        .await
        .unwrap();
        let made = pitch(&pool, &p, &[finding("CWE-79:src/a.rs", "high", "src/a.rs")]).await;
        let mut ready = permagent::cards::list_cards(&pool, &p.id, Some("goal"), None)
            .await
            .unwrap();
        sa::sort_security_first(&mut ready, |c| sa::is_security_goal(&c.metadata_json));
        assert_eq!(ready[0].id, made.created[0]);
        assert_eq!(ready[1].id, plain.id);
    }

    #[tokio::test]
    async fn all_gates_passing_mints_one_tier2_ship_card_and_merges_nothing() {
        let pool = pool().await;
        let p = project(&pool, "Ship", Value::Null).await;
        let id = pitch(&pool, &p, &[finding("CWE-79:src/a.rs", "high", "src/a.rs")])
            .await
            .created
            .remove(0);
        into_review(&pool, &id, "h1", true).await;
        let stub = Stub::good();
        advance(&pool, &stub, &id).await;
        assert_eq!(ship_cards(&pool, &id).await, 1);
        let d = permagent::decisions::find_open_decision_for_goal(&pool, &id, "approve_review")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(d.tier, 2);
        assert_eq!(d.headline, "Ship security fix?");
        assert!(d
            .detail
            .contains("Security fix ready — tests pass, independent review approved. Ship?"));
        assert!(d.detail.contains("security/"));
        let card = permagent::cards::get_card(&pool, &id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            card.metadata_json["goal_state"], "review",
            "no tap, no merge: still in Review"
        );
        assert!(sa::gates_cleared_for(&card.metadata_json, Some("h1")));
        assert_eq!(stub.aliased.load(Ordering::SeqCst), 1);
        // A second pass does not mint a second card.
        advance(&pool, &stub, &id).await;
        assert_eq!(ship_cards(&pool, &id).await, 1);
    }

    #[tokio::test]
    async fn mint_ship_card_replaces_multiple_non_ship_and_spoofed_decisions() {
        let pool = pool().await;
        let p = project(&pool, "ShipReplace", Value::Null).await;
        let id = pitch(&pool, &p, &[finding("CWE-79:src/a.rs", "high", "src/a.rs")])
            .await
            .created
            .remove(0);
        into_review(&pool, &id, "h1", true).await;

        // Seed multiple stale/non-Ship open `approve_review` decisions: two
        // Tier-1 decisions and a Tier-2 Ship-headline decision with stale detail.
        for (headline, detail, action_class) in [
            ("Approve review?", "tier-1 first", None),
            ("Approve review?", "tier-1 second", None),
            (
                sa::SHIP_HEADLINE,
                "stale or spoofed ship detail",
                Some(sa::SHIP_ACTION_CLASS.to_string()),
            ),
        ] {
            permagent::decisions::create_decision(
                &pool,
                permagent::decisions::NewDecision {
                    kind: "approve_review".to_string(),
                    goal_id: Some(id.clone()),
                    project_id: Some(p.id.clone()),
                    headline: Some(headline.to_string()),
                    detail: Some(detail.to_string()),
                    payload: json!({}),
                    action_class,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        assert_eq!(ship_cards(&pool, &id).await, 3);

        let stub = Stub::good();
        advance(&pool, &stub, &id).await;
        let open = permagent::decisions::list_open_decisions_for_goal(&pool, &id, "approve_review")
            .await
            .unwrap();
        assert_eq!(
            open.len(),
            1,
            "all stale/non-Ship open decisions must be superseded"
        );
        assert_eq!(open[0].tier, 2);
        assert_eq!(open[0].headline, sa::SHIP_HEADLINE);
        assert!(
            open[0]
                .detail
                .contains("Security fix ready — tests pass, independent review approved. Ship?"),
            "detail must be the freshly generated daemon Ship detail: {}",
            open[0].detail
        );
    }

    #[tokio::test]
    async fn temporary_git_fixture_runs_real_tests_and_records_durable_ship_review() {
        use std::process::Command;
        fn git_at(dir: &Path, args: &[&str]) -> String {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }

        let repo = tempfile::tempdir().unwrap();
        git_at(repo.path(), &["init", "-b", "main"]);
        git_at(
            repo.path(),
            &["config", "user.name", "Permagent Synthetic QA"],
        );
        git_at(
            repo.path(),
            &["config", "user.email", "synthetic-qa@example.invalid"],
        );
        std::fs::create_dir_all(repo.path().join("src")).unwrap();
        std::fs::create_dir_all(repo.path().join("tests")).unwrap();
        std::fs::write(
            repo.path().join("package.json"),
            r#"{"type":"module","scripts":{"test":"node --test"}}"#,
        )
        .unwrap();
        std::fs::write(
            repo.path().join("src/total.js"),
            "export function total(xs) { return xs.length; }\n",
        )
        .unwrap();
        git_at(repo.path(), &["add", "."]);
        git_at(
            repo.path(),
            &["commit", "-m", "fixture base with incorrect total"],
        );
        let base = git_at(repo.path(), &["rev-parse", "HEAD"]);

        std::fs::write(
            repo.path().join("src/total.js"),
            "export function total(xs) { return xs.reduce((a, b) => a + b, 0); }\n",
        )
        .unwrap();
        std::fs::write(repo.path().join("tests/total.test.js"),
            "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { total } from '../src/total.js';\ntest('total adds values', () => assert.equal(total([2, 3, 4]), 9));\n").unwrap();
        git_at(repo.path(), &["add", "."]);
        git_at(
            repo.path(),
            &["commit", "-m", "fix total and add regression test"],
        );
        let head = git_at(repo.path(), &["rev-parse", "HEAD"]);

        let pool = pool().await;
        let p = permagent::projects::create_project(
            &pool,
            permagent::projects::CreateProject {
                name: "Synthetic local arithmetic maintenance".into(),
                root_path: Some(repo.path().to_string_lossy().to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        permagent::projects::update_project(
            &pool,
            &p.id,
            permagent::projects::UpdateProject {
                metadata_json: Some(json!({"test_command":"node --test"})),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let p = permagent::projects::get_project(&pool, &p.id)
            .await
            .unwrap()
            .unwrap();
        let mut qa_finding = finding("QA-MAINT-001", "medium", "src/total.js");
        qa_finding.title = "Synthetic maintenance: arithmetic total is incorrect".into();
        qa_finding.cwe = None;
        qa_finding.remediation = Some("Return the sum of values and add a regression test.".into());
        let id = pitch(&pool, &p, &[qa_finding]).await.created.remove(0);
        let mut evidence = json!({
            "worktree_path": repo.path(), "baseline_commit": base, "work_base_commit": base,
            "head_commit": head, "commits": ["fix total and add regression test"],
            "worker_summary": "What changed: correct total calculation and add its focused regression test.",
            "verdict": {"head_commit": head, "status":"pass", "independent_review": {
                "decision":"passed", "cross_family":true,
                "reviewer":{"model":"deterministic synthetic QA reviewer"},
                "reason":"The minimal arithmetic fix and regression test match the acceptance criterion."}}
        });
        let review_column: String = sqlx::query_scalar(
            "SELECT id FROM board_columns WHERE project_id=? AND state_binding='review'",
        )
        .bind(&p.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        evidence["worker_key"] = json!("synthetic-fixture-author");
        sqlx::query("UPDATE cards SET column_id=?, metadata_json=json_set(metadata_json,'$.goal_state','review','$.worker_key','synthetic-fixture-author','$.dispatch_evidence',json(?)) WHERE id=?")
            .bind(review_column).bind(evidence.to_string()).bind(&id).execute(&pool).await.unwrap();

        tick(&pool, &LiveFixtureRunner).await;
        let card = permagent::cards::get_card(&pool, &id)
            .await
            .unwrap()
            .unwrap();
        let state = sa::state_of(&card.metadata_json).unwrap();
        let gates = state.gates.as_ref().unwrap();
        assert!(
            gates.passed,
            "LiveRunner must read and pass disk tests: {gates:?}"
        );
        assert_eq!(gates.head_commit, head);
        assert!(
            gates.gates.iter().all(|g| g.status == sa::GateStatus::Pass),
            "all gates need evidence: {gates:?}"
        );
        assert!(gates.gates.iter().any(|g| g.name == "new test"
            && g.detail.contains("fails on the base, passes on the branch")));
        assert!(gates.gates.iter().any(|g| g.name == "independent review"
            && g.detail.contains("deterministic synthetic QA reviewer")));
        assert!(gates
            .gates
            .iter()
            .any(|g| g.name == "re-check" && g.status == sa::GateStatus::Pass));
        assert!(sa::gates_cleared_for(&card.metadata_json, Some(&head)));
        assert_eq!(ship_cards(&pool, &id).await, 1);
        let decision =
            permagent::decisions::find_open_decision_for_goal(&pool, &id, "approve_review")
                .await
                .unwrap()
                .unwrap();
        assert_eq!(decision.tier, 2);
        assert!(decision.detail.contains("tests pass"));
        assert!(decision.detail.contains("synthetic-fixture-author"));
        assert_eq!(
            git_at(repo.path(), &["rev-parse", &state.branch_alias]),
            head,
            "local alias points to tested head"
        );
        assert!(
            git_at(repo.path(), &["remote"]).is_empty(),
            "fixture has no remote and cannot publish"
        );
        assert!(!std::fs::read_to_string(repo.path().join("src/total.js"))
            .unwrap()
            .contains("xs.length"));
    }

    #[tokio::test]
    async fn each_failing_gate_blocks_the_card() {
        type Tweak = fn(&mut Stub);
        let cases: Vec<(&str, Tweak, bool)> = vec![
            ("tests fail", |s| s.tests_pass = false, true),
            (
                "new test passes on base",
                |s| s.fails_on_base = Some(false),
                true,
            ),
            ("no test added", |s| s.files = vec!["src/a.rs".into()], true),
            ("finding still reported", |s| s.recheck_clear = false, true),
            (
                "not surgical",
                |s| {
                    s.stats = Some(DiffStats {
                        files: 12,
                        lines: 900,
                    })
                },
                true,
            ),
            ("diff unmeasured", |s| s.stats = None, true),
            ("review rejects", |_| {}, false),
        ];
        for (name, tweak, review_ok) in cases {
            let pool = pool().await;
            let p = project(&pool, "Gate", Value::Null).await;
            let id = pitch(&pool, &p, &[finding("CWE-79:src/a.rs", "high", "src/a.rs")])
                .await
                .created
                .remove(0);
            into_review(&pool, &id, "h1", review_ok).await;
            let mut stub = Stub::good();
            tweak(&mut stub);
            advance(&pool, &stub, &id).await;
            assert_eq!(ship_cards(&pool, &id).await, 0, "{name}: no ship card");
            let card = permagent::cards::get_card(&pool, &id)
                .await
                .unwrap()
                .unwrap();
            assert!(
                !sa::gates_cleared_for(&card.metadata_json, Some("h1")),
                "{name}: landing stays closed"
            );
        }
    }

    #[tokio::test]
    async fn a_failure_retries_once_with_context_then_stops_and_tells_the_owner() {
        let pool = pool().await;
        let p = project(&pool, "Retry", Value::Null).await;
        let id = pitch(&pool, &p, &[finding("CWE-79:src/a.rs", "high", "src/a.rs")])
            .await
            .created
            .remove(0);
        into_review(&pool, &id, "h1", true).await;
        let mut stub = Stub::good();
        stub.recheck_clear = false;
        advance(&pool, &stub, &id).await;
        let card = permagent::cards::get_card(&pool, &id)
            .await
            .unwrap()
            .unwrap();
        let st = sa::state_of(&card.metadata_json).unwrap();
        assert_eq!(st.stage, sa::Stage::Retrying);
        assert!(st.retry_context.unwrap().contains("re-check"));
        assert_eq!(
            card.metadata_json["goal_state"], "ready",
            "requeued for the one retry"
        );
        // The retry fails again, on a new commit.
        into_review(&pool, &id, "h2", true).await;
        advance(&pool, &stub, &id).await;
        let card = permagent::cards::get_card(&pool, &id)
            .await
            .unwrap()
            .unwrap();
        let st = sa::state_of(&card.metadata_json).unwrap();
        assert_eq!(ship_cards(&pool, &id).await, 0);
        assert_ne!(card.metadata_json["goal_state"], "ready", "no third try");
        assert!(matches!(st.stage, sa::Stage::Failed), "{:?}", st.stage);
        let told: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_briefings WHERE kind='security_fix_stopped'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(told, 1, "the owner is told plainly, once");
        let project = permagent::projects::get_project(&pool, &p.id)
            .await
            .unwrap()
            .unwrap();
        let e = sa::ledger_entry(&project.metadata_json, &st.short_id).unwrap();
        assert_eq!(e.state, sa::LedgerState::Failed);
        // A failed pipeline is never silent on the roster.
        let rows = permagent::agent_health::load_all(&pool).await;
        assert!(rows
            .get(permagent::strix::STRIX_FEATURE_ID)
            .is_some_and(|r| r.last_attempt_at.is_some()));
    }

    #[tokio::test]
    async fn an_approval_of_a_part_of_the_fix_stops_it_without_a_retry() {
        incomplete_review_stops("passed").await;
    }

    #[tokio::test]
    async fn an_unavailable_patch_stops_without_a_retry() {
        incomplete_review_stops("unavailable").await;
    }

    async fn incomplete_review_stops(decision: &str) {
        let pool = pool().await;
        let p = project(&pool, "Part", Value::Null).await;
        let id = pitch(&pool, &p, &[finding("CWE-79:src/a.rs", "high", "src/a.rs")])
            .await
            .created
            .remove(0);
        into_review(&pool, &id, "h1", true).await;
        sqlx::query(
            "UPDATE cards SET metadata_json = json_set(metadata_json, \
             '$.dispatch_evidence.verdict.independent_review.decision', ?, \
             '$.dispatch_evidence.verdict.independent_review.source_files_not_shown', 2) \
             WHERE id = ?",
        )
        .bind(decision)
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();

        // The second pass finds the stopped stage and does nothing.
        for _ in 0..2 {
            advance(&pool, &Stub::good(), &id).await;
        }

        let card = permagent::cards::get_card(&pool, &id)
            .await
            .unwrap()
            .unwrap();
        let st = sa::state_of(&card.metadata_json).unwrap();
        assert_eq!(st.stage, sa::Stage::Failed);
        assert_eq!(st.retries, 0);
        assert_eq!(card.metadata_json["goal_state"], "review", "not requeued");
        assert_eq!(ship_cards(&pool, &id).await, 0);
        assert!(!sa::gates_cleared_for(&card.metadata_json, Some("h1")));
        assert!(st
            .stopped_reason
            .unwrap()
            .contains(if decision == "passed" {
                "2 source files did not fit into the review"
            } else {
                "2 source files"
            }));
        let told: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_briefings WHERE kind='security_fix_stopped'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(told, 1);
    }

    #[tokio::test]
    async fn a_verdict_for_another_head_is_not_used() {
        assert!(verdict_is_for_head(
            &json!({"head_commit": "h2"}),
            Some("h2")
        ));
        assert!(!verdict_is_for_head(
            &json!({"head_commit": "h1"}),
            Some("h2")
        ));
        assert!(!verdict_is_for_head(&json!({}), Some("h2")));
        let pool = pool().await;
        let p = project(&pool, "Stale", Value::Null).await;
        let id = pitch(&pool, &p, &[finding("CWE-79:src/a.rs", "high", "src/a.rs")])
            .await
            .created
            .remove(0);
        into_review(&pool, &id, "h1", true).await;
        // The evidence moves to a new head but still carries the old verdict.
        sqlx::query("UPDATE cards SET metadata_json=json_set(metadata_json,'$.dispatch_evidence.head_commit','h2') WHERE id=?")
            .bind(&id).execute(&pool).await.unwrap();
        advance(&pool, &Stub::good(), &id).await;
        assert_eq!(
            ship_cards(&pool, &id).await,
            0,
            "stale verdict mints nothing"
        );
    }

    #[tokio::test]
    async fn gates_run_with_a_scrubbed_environment() {
        let marker = "PERMAGENT_GATE_TEST_SECRET";
        let previous = std::env::var_os(marker);
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var(marker, "fixture-value");
        let result = sh(
            dir.path(),
            r#"test -n "$PATH" && test -z "${PERMAGENT_GATE_TEST_SECRET+x}" && printf scrubbed"#,
            Duration::from_secs(20),
        )
        .await;
        match previous {
            Some(value) => std::env::set_var(marker, value),
            None => std::env::remove_var(marker),
        }
        assert_eq!(result, Some((true, "scrubbed".to_string())));
    }

    /// With `core.hooksPath` in a tracked folder the project's hooks are files the
    /// worker can edit: the gates' checkout of the base runs none.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_base_checkout_runs_no_hook_of_the_project() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let marker = dir.path().join("hook-ran");
        let hook = repo.join(".githooks/post-checkout");
        std::fs::create_dir_all(repo.join(".githooks")).unwrap();
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let plain = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        plain(&["init", "-q"]);
        plain(&["config", "user.email", "t@t.t"]);
        plain(&["config", "user.name", "t"]);
        plain(&["add", "."]);
        plain(&["commit", "-q", "-m", "base"]);
        plain(&["config", "core.hooksPath", ".githooks"]);

        let base = git(&repo, &["worktree", "add", "--detach", "../base"]).await;
        assert!(base.is_some());
        assert!(!marker.exists(), "the checkout ran the project's hook");

        plain(&["worktree", "add", "--detach", "../plain"]);
        assert!(marker.exists(), "sanity: a plain checkout runs the hook");
    }

    #[test]
    fn size_explanation_needs_real_words_under_its_heading() {
        assert!(!explains_size("What changed: x"));
        assert!(!explains_size(
            "Why this is larger than the usual bound\nbecause"
        ));
        assert!(explains_size("Why this is larger than the usual bound\nThe sanitiser is shared by four templates and each needed the same escape."));
    }
}
