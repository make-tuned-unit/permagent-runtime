//! Owner-approved review of project advisory reports and one measured browser load.
//! No source creation, shell commands, scanner launches or automatic landing.
use crate::guard_passive_source::{self as sources, SourceRun};
use permagent::projects;
use sqlx::SqlitePool;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct Results {
    checked: usize,
    failed: usize,
    queued: usize,
}

impl Results {
    fn record(&mut self, outcome: Result<SourceRun, String>) {
        match outcome {
            Ok(run) => {
                self.queued += run.goals_created;
                if run.error.is_some() || run.failed != 0 {
                    self.failed += 1;
                } else {
                    self.checked += 1;
                }
            }
            Err(_) => self.failed += 1,
        }
    }
}

pub(super) async fn run(
    pool: &SqlitePool,
    stopped: &AtomicBool,
    progress: impl Fn(String) + Send + Sync,
) -> Result<(), String> {
    sources::ensure_schema(pool)
        .await
        .map_err(|_| "Couldn’t read project advisory sources.".to_string())?;
    let ids = sqlx::query_as::<_, (String, bool)>(
        "SELECT p.id, s.project_id IS NOT NULL FROM projects p
         LEFT JOIN guard_passive_sources s ON p.id=s.project_id
         WHERE p.status='active' AND p.user_id='default' ORDER BY p.id",
    )
    .fetch_all(pool)
    .await
    .map_err(|_| "Couldn’t list active projects.".to_string())?;
    let total = ids.iter().filter(|(_, enabled)| *enabled).count();
    progress(format!(
        "Active projects · {total} configured · {} without a report source",
        ids.len() - total
    ));
    if total == 0 {
        return Err("Set up a local advisory report in Project Guard first.".into());
    }
    let mut results = Results::default();
    for (index, (id, _)) in ids.into_iter().filter(|(_, enabled)| *enabled).enumerate() {
        if stopped.load(Ordering::Acquire) {
            return Err("Stopped before the next project.".into());
        }
        // Always re-read project status and the owner's source at point of use.
        let outcome = match projects::get_project_by_id_or_slug(pool, &id).await {
            Ok(Some(project)) if project.id == id && project.status == "active" => {
                if stopped.load(Ordering::Acquire) {
                    return Err("Stopped before the next report.".into());
                }
                sources::import_configured_source_now(pool, &project).await
            }
            _ => Err("Project unavailable.".into()),
        };
        results.record(outcome);
        if index + 1 == total || (index + 1).is_multiple_of(total.div_ceil(4)) {
            progress(format!(
                "{} of {total} sources checked · {} failed · {} new fix goals",
                results.checked, results.failed, results.queued
            ));
        }
        tokio::task::yield_now().await;
    }
    progress("Report refresh only. Each fix still needs tests and an independent recheck.".into());
    if results.failed > 0 {
        return Err("Some reports or fix requests failed. Check Project Guard.".into());
    }
    Ok(())
}

use super::{briefs, maintenance};
use crate::{middleware::auth::AuthPrincipal, security_autopatch, state::AppState, strix};
use axum::http::StatusCode;
use permagent::{decisions, projects::Project, security_autopatch as policy};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// Only the origin of the saved project site is proposed. Never carry paths,
/// fragments, credentials, ports, IP literals or search parameters into a load.
fn https_origin(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    let host = url.domain()?.trim_end_matches('.');
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !host.contains('.')
        || [
            "localhost",
            "local",
            "internal",
            "home",
            "lan",
            "arpa",
            "onion",
        ]
        .contains(&host.rsplit('.').next()?)
        || permagent::agents::platform_extensions::browser::reject_control_plane(url.as_str())
            .is_err()
    {
        return None;
    }
    Some(format!("{}/", url.origin().ascii_serialization()))
}

pub(super) fn site_url(project: &Project) -> Option<String> {
    https_origin(project.site_url.as_deref()?)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct FixBatch {
    #[serde(alias = "created")]
    pub(super) goals: Vec<String>,
    #[serde(default)]
    queued: usize,
    skipped: usize,
    failed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) dispatched: Option<usize>,
}

impl FixBatch {
    pub(super) fn from_pitch(
        summary: &security_autopatch::PitchSummary,
        mut queued: Vec<String>,
    ) -> Self {
        let reused = queued.len();
        queued.extend(summary.created.iter().cloned());
        Self {
            goals: queued,
            queued: reused,
            skipped: summary.skipped,
            failed: summary.failed,
            dispatched: None,
        }
    }

    pub(super) fn label(&self) -> String {
        let issued = self.goals.len().saturating_sub(self.queued);
        let prior = if self.queued > 0 {
            format!(" · {} already queued", self.queued)
        } else {
            String::new()
        };
        format!(
            "Guard · {issued} new fix goals{prior} · {} skipped · {} failed.",
            self.skipped, self.failed
        )
    }
}

struct FixProposal {
    issued: decisions::Decision,
    request: Option<super::briefs::FixTracker>,
    project_id: String,
    binding: String,
    ids: Vec<(String, Option<String>)>,
    deadline: Instant,
    worker: Option<maintenance::Plan>,
}

impl FixProposal {
    fn device(&self) -> Option<&str> {
        self.request.as_ref()?.device.as_deref()
    }

    fn still_authorized(&self, state: Option<&AppState>) -> bool {
        self.deadline > Instant::now()
            && self
                .device()
                .is_none_or(|id| state.is_some_and(|s| briefs::still_paired(s, id)))
    }
}

// A decision alone is not authority to select a report. Bind an exact, expiring
// proposal in the daemon and consume it once, before any effect is attempted.
static FIXES: LazyLock<Mutex<HashMap<String, FixProposal>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) async fn reviewable(
    state: &AppState,
    principal: &AuthPrincipal,
    d: &decisions::Decision,
) -> Result<bool, StatusCode> {
    let pending = FIXES.lock().await;
    let p = pending.get(&d.id).ok_or(StatusCode::CONFLICT)?;
    briefs::admit_origin(principal, p.device(), |id| briefs::still_paired(state, id))?;
    (p.deadline > Instant::now()
        && d.tier == 2
        && d.status == "open"
        && d.kind == "risk_gate"
        && d.project_id.as_ref() == Some(&p.project_id)
        && d.headline == p.issued.headline
        && d.detail == p.issued.detail
        && d.payload == p.issued.payload)
        .then_some(true)
        .ok_or(StatusCode::CONFLICT)
}

pub(super) async fn fix_pending(gate: &str) -> bool {
    FIXES
        .lock()
        .await
        .get(gate)
        .is_some_and(|p| p.deadline > Instant::now())
}

struct Candidate {
    finding: strix::Finding,
    queued: Option<String>,
}

impl Candidate {
    fn binding(&self) -> (String, Option<String>) {
        (self.finding.id.clone(), self.queued.clone())
    }
}

/// The configured importer may have already queued some advisories. Only a
/// matching, untouched native Ready goal can be offered to the existing chat.
/// Never turn a prior rejection, failed attempt or shipped goal into new work.
async fn eligible(
    pool: &SqlitePool,
    project: &Project,
    findings: Vec<strix::Finding>,
    allow_dispatch: bool,
) -> Vec<Candidate> {
    let settings = policy::Settings::from_project_meta(&project.metadata_json);
    let stored = strix::stored_findings(&project.metadata_json);
    let mut seen = std::collections::HashSet::new();
    let mut candidates = Vec::new();
    for finding in findings {
        let input = security_autopatch::finding_input(&finding);
        let record = stored.iter().find(|f| f.id == finding.id);
        if !seen.insert(finding.id.clone())
            || record.is_some_and(|f| !f.status.is_active())
            || policy::decide_trigger(&settings, &input, None).is_err()
        {
            continue;
        }
        let ledger = policy::ledger_entry(&project.metadata_json, &policy::short_id(&input));
        let queued = if let Some(row) = ledger {
            if !allow_dispatch
                || record.is_none()
                || row.state != policy::LedgerState::Pitched
                || row.finding_id != finding.id
            {
                continue;
            }
            let Some(id) = row.goal_id else { continue };
            if !maintenance::unstarted(pool, project, &id, &input, &settings).await {
                continue;
            }
            Some(id)
        } else {
            None
        };
        candidates.push(Candidate { finding, queued });
    }
    candidates
}

// A fresh item may be collected by the regular importer during the review
// window. Its task and manifest must still be identical. A goal named in
// the preview must never be silently swapped for a replacement.
fn same_work(issued: &[(String, Option<String>)], current: &[Candidate]) -> bool {
    issued.len() == current.len()
        && issued.iter().zip(current).all(|((id, goal), candidate)| {
            candidate.finding.id == *id && (goal.is_none() || *goal == candidate.queued)
        })
}

pub(super) async fn audit(
    state: &Arc<AppState>,
    pool: &SqlitePool,
    project: &Project,
    request: Option<super::briefs::FixTracker>,
    stopped: &AtomicBool,
    progress: impl Fn(String) + Send + Sync,
) -> Result<(), String> {
    let check_stop = || {
        if stopped.load(Ordering::Acquire) {
            Err("Audit stopped.")
        } else {
            Ok(())
        }
    };
    check_stop()?;
    let counts = strix::counts(&strix::stored_findings(&project.metadata_json));
    progress(format!(
        "Guard history · {} active · {} awaiting confirmation",
        counts.active, counts.awaiting_rescan
    ));
    let report = sources::review_report(pool, project).await;
    check_stop()?;
    let navigation = if let Some(url) = site_url(project) {
        progress(format!("Opening {url} in the built-in browser"));
        let remote = request.as_ref().is_some_and(|r| r.approved_on_phone);
        crate::routes::browser_content::observe_project_load(state, &url, remote).await
    } else {
        None
    };
    check_stop()?;
    if let Some(tracker) = &request {
        tracker.record_load(navigation);
    }
    let timing = match navigation {
        Some(reading) => {
            let mut message = format!(
                "One browser load took {} ms including tab setup.",
                reading.elapsed_ms
            );
            if let Some(phases) = reading.phases {
                message.push_str(&format!(
                    " Open to page commit · {} ms. Page commit to finish · {} ms.",
                    phases.open_to_commit_ms, phases.commit_to_finish_ms
                ));
            }
            message
        }
        None => "No confirmed browser load. Check the saved HTTPS site and Mac app.".to_string(),
    };
    progress(timing.clone());
    let Some((_, binding, findings)) =
        report.map_err(|_| "Couldn’t validate the configured Guard report.")?
    else {
        return Err("No local advisory source configured. Guard history alone cannot confirm the current state.".into());
    };
    let total = findings.len();
    let worker = maintenance::plan(state, project, request.as_ref()).await;
    let candidates = eligible(pool, project, findings, worker.is_some()).await;
    if let Some(tracker) = &request {
        tracker.record_report(total, candidates.len());
    }
    progress(format!(
        "Local dependency report · {total} advisories · {} eligible for a fix request",
        candidates.len()
    ));
    if !candidates.is_empty() {
        check_stop()?;
        propose_fixes(
            pool,
            project,
            &timing,
            binding,
            &candidates,
            request,
            worker,
        )
        .await?;
        progress(
            "Requested a decision on dependency fixes. Review it on your phone or Mac.".into(),
        );
    }
    if navigation.is_none() {
        return Err("Performance check incomplete. No browser timing was verified.".into());
    }
    Ok(())
}

// The decision-created event can reach an owner before create_decision
// rereads the row. The resolver waits for FIXES and checks the exact answer,
// actor, scope and report again before issuing any work.
fn valid_published_gate(decision: &decisions::Decision) -> bool {
    decision.kind == "risk_gate"
        && decision.tier == 2
        && (decision.status == "open"
            || (decision.status == "answered"
                && decision.acted_by.as_deref() == Some(decisions::ACTOR_JESSE)))
}

async fn propose_fixes(
    pool: &SqlitePool,
    project: &Project,
    timing: &str,
    binding: String,
    candidates: &[Candidate],
    request: Option<super::briefs::FixTracker>,
    worker: Option<maintenance::Plan>,
) -> Result<String, String> {
    let list = candidates
        .iter()
        .map(|item| {
            let f = &item.finding;
            let target = item
                .queued
                .as_deref()
                .map_or_else(|| "New".into(), |id| format!("Queued goal {id}"));
            format!(
                "{target} · {} · {} · {}",
                f.severity,
                f.title,
                f.location.as_deref().unwrap_or("manifest")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let action = worker.as_ref().map_or_else(
        || {
            "Queue the listed dependency fixes? Start them separately from the project board."
                .to_string()
        },
        maintenance::Plan::preview,
    );
    let detail = format!("{timing}\n\n{action} Project limits, tests and review still apply. No release is authorized. Expires in 15 minutes.\n\n{list}");
    let headline = decisions::truncate_for_headline(&format!(
        "Request {} Guard fixes · {}",
        candidates.len(),
        project.name
    ));
    // A tap can arrive as soon as the row becomes visible. Serialize publication
    // with one-shot consumption. Never hold this lock while running a worker.
    let mut pending = FIXES.lock().await;
    pending.retain(|_, p| p.deadline > Instant::now());
    if pending.len() >= 32 || decisions::tier_for_action_class(pool, "voice_guard_fixes").await != 2
    {
        return Err("Guard needs an available owner approval gate.".into());
    }
    let decision = decisions::create_decision(
        pool,
        decisions::NewDecision {
            kind: "risk_gate".into(),
            project_id: Some(project.id.clone()),
            headline: Some(headline),
            detail: Some(detail.clone()),
            payload: serde_json::json!({
                "action_class": "voice_guard_fixes", "description": detail, "requested_by": "Guard"
            }),
            ..Default::default()
        },
    )
    .await
    .map_err(|_| "Couldn’t file the Guard decision.")?;
    if !valid_published_gate(&decision) {
        let _ = decisions::supersede_decision(pool, &decision.id, "Invalid Guard gate.").await;
        return Err("Guard couldn’t confirm the approval request.".into());
    }
    let id = decision.id.clone();
    if let Some(request) = &request {
        if let Err(err) = request.bind(pool, &project.id, &id).await {
            let _ = decisions::supersede_decision(pool, &id, "Could not link phone receipt.").await;
            return Err(err);
        }
    }
    pending.insert(
        id.clone(),
        FixProposal {
            issued: decision,
            request,
            worker,
            project_id: project.id.clone(),
            binding,
            ids: candidates.iter().map(Candidate::binding).collect(),
            deadline: Instant::now() + Duration::from_secs(900),
        },
    );
    drop(pending);
    let expiring = id.clone();
    let pool = pool.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(900)).await;
        FIXES.lock().await.remove(&expiring);
        let _ = decisions::supersede_decision(&pool, &expiring, "Guard fix preview expired.").await;
    });
    Ok(id)
}

pub(crate) async fn resolve_fixes(
    state: &Arc<AppState>,
    decision: &decisions::Decision,
) -> Result<String, String> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| "Project storage is unavailable.")?;
    // A phone losing its network connection must not cut a batch short
    // after the hub committed the owner’s decision.
    let decision = decision.clone();
    let state = Arc::clone(state);
    tokio::spawn(async move { apply_fixes(Some(&state), &pool, &decision).await })
        .await
        .map_err(|_| "Guard work interrupted. Check the project board.")?
}

async fn apply_fixes(
    state: Option<&AppState>,
    pool: &SqlitePool,
    decision: &decisions::Decision,
) -> Result<String, String> {
    let proposal = FIXES.lock().await.remove(&decision.id);
    if decision.answer.as_deref() != Some("approve") {
        return Ok("No fixes requested.".into());
    }
    let stale = "This audit expired or changed. Run a new audit before requesting fixes.";
    let proposal = proposal.ok_or(stale)?;
    if decision.acted_by.as_deref() != Some(decisions::ACTOR_JESSE)
        || decision.status != "answered"
        || decision.kind != "risk_gate"
        || decision.tier != 2
        || decision.headline != proposal.issued.headline
        || decision.detail != proposal.issued.detail
        || decision.payload != proposal.issued.payload
        || decision.project_id.as_deref() != Some(proposal.project_id.as_str())
        || !proposal.still_authorized(state)
    {
        return Err(stale.into());
    }
    let project = projects::get_project(pool, &proposal.project_id)
        .await
        .map_err(|_| stale)?
        .filter(|p| p.status == "active")
        .ok_or(stale)?;
    let (root, binding, findings) = sources::review_report(pool, &project)
        .await
        .map_err(|_| stale)?
        .ok_or(stale)?;
    let candidates = eligible(pool, &project, findings, proposal.worker.is_some()).await;
    if !proposal.still_authorized(state)
        || binding != proposal.binding
        || !same_work(&proposal.ids, &candidates)
    {
        return Err(stale.into());
    }
    let existing = candidates
        .iter()
        .filter_map(|c| c.queued.clone())
        .collect::<Vec<_>>();
    let previous = candidates
        .iter()
        .filter(|c| c.queued.is_some())
        .map(|c| c.finding.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let merged = strix::merge_passive_findings(
        pool,
        &project,
        candidates.iter().map(|c| c.finding.clone()).collect(),
    )
    .await
    .map_err(|_| stale)?;
    if !merged
        .eligible
        .iter()
        .map(|f| &f.id)
        .eq(candidates.iter().map(|c| &c.finding.id))
    {
        return Err(stale.into());
    }
    let inputs = merged
        .eligible
        .iter()
        .map(security_autopatch::finding_input)
        .collect::<Vec<_>>();
    if !proposal.still_authorized(state) {
        return Err(stale.into());
    }
    let fresh = inputs
        .iter()
        .filter(|input| !previous.contains(input.id.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let result = security_autopatch::pitch_passive_advisories(pool, &project, &fresh, &root).await;
    let batch = FixBatch::from_pitch(&result, existing);
    if let Some(request) = &proposal.request {
        request.issued(pool, &decision.id, &batch).await?;
    }
    let mut receipt = format!("{} Verification and landing are separate.", batch.label());
    if !batch.goals.is_empty() {
        if let (Some(hub), Some(request), Some(worker)) =
            (state, &proposal.request, &proposal.worker)
        {
            let started = worker
                .start(
                    hub,
                    pool,
                    maintenance::Batch {
                        project: &project.id,
                        binding: &proposal.binding,
                        inputs: &inputs,
                        created: &batch.goals,
                        deadline: proposal.deadline,
                    },
                )
                .await;
            receipt.push(' ');
            receipt.push_str(
                &request
                    .dispatched(pool, &decision.id, &batch.goals, started)
                    .await?,
            );
        }
    }
    if result.failed > 0 {
        Err(receipt)
    } else {
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_proposes_only_the_saved_https_origin() {
        assert_eq!(
            https_origin("https://example.org/account?private=1#details").as_deref(),
            Some("https://example.org/")
        );
        for raw in [
            "http://example.org",
            "https://a:b@example.org",
            "file:///etc",
            "https://127.0.0.1",
            "https://[::1]",
            "https://device.local",
            "https://app.localhost.",
            "https://example.org:8443",
        ] {
            assert!(https_origin(raw).is_none(), "{raw}");
        }
    }

    async fn local_fixture() -> (
        tempfile::TempDir,
        SqlitePool,
        Project,
        std::path::PathBuf,
        String,
    ) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        permagent::agent_health::apply_schema(&pool).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let project = projects::create_project(
            &pool,
            projects::CreateProject {
                name: "Synthetic review".into(),
                root_path: Some(root.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let path = root.join("dependencies.sarif");
        std::fs::write(root.join("Cargo.lock"), "").unwrap();
        let raw = serde_json::json!({"version":"2.1.0","runs":[{
            "tool":{"driver":{"name":"OSV-Scanner"}},
            "results":[{"ruleId":"GHSA-abcd-efgh-ijkl","level":"error",
                "message":{"text":"Untrusted message"},
                "locations":[{"physicalLocation":{"artifactLocation":{"uri":"Cargo.lock"}}}]
            }]
        }]})
        .to_string();
        sources::configure_source(
            &pool,
            &project.id,
            root.to_str(),
            Some("dependencies.sarif"),
        )
        .await
        .unwrap();
        (dir, pool, project, path, raw)
    }

    #[tokio::test]
    async fn a_review_cannot_read_a_redirected_or_oversize_manifest() {
        let (_dir, pool, project, path, raw) = local_fixture().await;
        std::fs::write(&path, raw).unwrap();
        let manifest = path.with_file_name("Cargo.lock");
        std::fs::File::create(&manifest)
            .unwrap()
            .set_len(32 * 1024 * 1024 + 1)
            .unwrap();
        assert!(sources::review_report(&pool, &project).await.is_err());
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            std::fs::remove_file(&manifest).unwrap();
            std::os::unix::fs::symlink(&path, &manifest).unwrap();
            assert!(sources::review_report(&pool, &project).await.is_err());
        }
    }

    #[tokio::test]
    async fn a_configured_import_during_owner_review_links_only_unchanged_new_work() {
        let (_dir, pool, project, path, raw) = local_fixture().await;
        std::fs::write(&path, &raw).unwrap();
        let (_, original, findings) = sources::review_report(&pool, &project)
            .await
            .unwrap()
            .unwrap();
        let pending = eligible(&pool, &project, findings.clone(), true).await;
        assert_eq!(pending.len(), 1);
        assert!(pending[0].queued.is_none());
        let issued: Vec<_> = pending.iter().map(Candidate::binding).collect();
        let receipt = sources::import_configured_source_now(&pool, &project)
            .await
            .unwrap();
        assert_eq!(receipt.goals_created, 1);
        let fresh = projects::get_project(&pool, &project.id)
            .await
            .unwrap()
            .unwrap();
        let (_, digest, _) = sources::review_report(&pool, &fresh)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(original, digest);
        assert!(eligible(&pool, &fresh, findings.clone(), false)
            .await
            .is_empty());
        let current = eligible(&pool, &fresh, findings.clone(), true).await;
        assert!(same_work(&issued, &current));
        let goal = current[0].queued.as_ref().unwrap();
        let bound = [current[0].binding()];
        assert!(!same_work(&bound, &pending));
        assert!(!same_work(
            &[(bound[0].0.clone(), Some("different".into()))],
            &current
        ));
        let batch = FixBatch::from_pitch(
            &security_autopatch::PitchSummary::default(),
            vec![goal.clone()],
        );
        assert!(batch.label().contains("1 already queued"));
        assert!(batch.label().contains("0 new"));
        let again = sources::import_configured_source_now(&pool, &fresh)
            .await
            .unwrap();
        assert_eq!(again.goals_created, 0);
        sqlx::query(
            "UPDATE cards SET metadata_json=json_set(metadata_json,'$.attempt_count',1) WHERE id=?",
        )
        .bind(goal)
        .execute(&pool)
        .await
        .unwrap();
        assert!(eligible(&pool, &fresh, findings.clone(), true)
            .await
            .is_empty());
        sqlx::query("UPDATE cards SET metadata_json=json_set(metadata_json,'$.attempt_count',0), description='different' WHERE id=?")
            .bind(goal).execute(&pool).await.unwrap();
        assert!(eligible(&pool, &fresh, findings, true).await.is_empty());
    }

    #[tokio::test]
    async fn local_report_needs_a_fresh_human_answer_and_cannot_be_replayed() {
        let (_dir, pool, project, path, raw) = local_fixture().await;
        for variant in ["report", "manifest", "original"] {
            let changed = variant != "original";
            let manifest = path.with_file_name("Cargo.lock");
            std::fs::write(&manifest, "before").unwrap();
            std::fs::write(&path, &raw).unwrap();
            let (_, binding, findings) = sources::review_report(&pool, &project)
                .await
                .unwrap()
                .unwrap();
            let candidates = eligible(&pool, &project, findings, false).await;
            assert_eq!(candidates.len(), 1);
            let id = propose_fixes(
                &pool,
                &project,
                "Synthetic reading",
                binding,
                &candidates,
                None,
                None,
            )
            .await
            .unwrap();
            let pending = decisions::get_decision(&pool, &id).await.unwrap().unwrap();
            assert_eq!(pending.tier, 2);
            assert!(!pending.detail.contains("Untrusted message"));
            assert!(pending.detail.contains("Start them separately"));
            assert!(pending.detail.contains("No release is authorized"));
            assert!(
                permagent::cards::list_cards(&pool, &project.id, Some("goal"), None)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let (answered, _proof) = decisions::answer_decision(
                &pool,
                &id,
                &decisions::DecisionAnswer {
                    answer: "approve".into(),
                    ..Default::default()
                },
                decisions::ACTOR_JESSE,
            )
            .await
            .unwrap();
            // Simulate either snapshot returned by the final publication read.
            assert!(valid_published_gate(&pending));
            assert!(valid_published_gate(&answered));
            let mut invalid = answered.clone();
            invalid.acted_by = None;
            assert!(!valid_published_gate(&invalid));
            match variant {
                "report" => std::fs::write(&path, format!("{raw} ")).unwrap(),
                "manifest" => std::fs::write(&manifest, "edited").unwrap(),
                _ => {}
            }
            let outcome = apply_fixes(None, &pool, &answered).await;
            assert_eq!(outcome.is_err(), changed, "{outcome:?}");
            assert!(apply_fixes(None, &pool, &answered).await.is_err());
            let cards = permagent::cards::list_cards(&pool, &project.id, Some("goal"), None)
                .await
                .unwrap();
            assert_eq!(cards.len(), usize::from(!changed));
            if let Some(card) = cards.first() {
                let settings = policy::Settings::from_project_meta(&project.metadata_json);
                let inputs = [security_autopatch::finding_input(&candidates[0].finding)];
                let issued = [card.id.clone()];
                let valid =
                    |candidate| maintenance::approved_card(candidate, &issued, &inputs, &settings);
                assert!(valid(card));
                assert!(!maintenance::approved_card(card, &[], &inputs, &settings));
                assert!(!maintenance::approved_card(card, &issued, &[], &settings));
                let mut edited = card.clone();
                edited.description.push_str("extra work");
                assert!(!valid(&edited));
                let mut edited = card.clone();
                edited.metadata_json["dispatch_extension_scope"] = serde_json::json!(["developer"]);
                assert!(!valid(&edited));
                let mut edited = card.clone();
                edited.metadata_json["goal_state"] = serde_json::json!("in_progress");
                assert!(!valid(&edited));
            }
        }
    }

    #[test]
    fn partial_delivery_counts_issued_goals_without_claiming_success() {
        let mut results = Results::default();
        results.record(Ok(SourceRun {
            goals_created: 2,
            failed: 1,
            ..Default::default()
        }));
        results.record(Ok(SourceRun {
            error: Some("unreadable".into()),
            ..Default::default()
        }));
        results.record(Err("root missing".into()));
        results.record(Ok(SourceRun::default()));
        assert_eq!((results.checked, results.failed, results.queued), (1, 3, 2));
    }

    #[tokio::test]
    async fn only_active_configured_sources_are_in_scope_and_stop_precedes_import() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE projects(id TEXT, user_id TEXT, status TEXT);
            INSERT INTO projects VALUES ('a','default','active'),('b','default','archived'),
            ('c','default','active'),('d','another','active')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let stop = AtomicBool::new(false);
        let nothing = run(&pool, &stop, |_| {}).await.unwrap_err();
        assert!(nothing.contains("Set up"));
        sqlx::query("INSERT INTO guard_passive_sources(project_id,canonical_root,relative_path,configured_at)
            SELECT id, '/unused', 'fixture.sarif','2026-12-19' FROM projects WHERE id!='c'")
            .execute(&pool).await.unwrap();
        let result = run(&pool, &stop, |message| {
            assert_eq!(
                message,
                "Active projects · 1 configured · 1 without a report source"
            );
            stop.store(true, Ordering::Release);
        })
        .await;
        assert!(result.unwrap_err().contains("Stopped"));
    }
}
