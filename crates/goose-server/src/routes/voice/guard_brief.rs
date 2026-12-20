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

use crate::{security_autopatch, state::AppState, strix};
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

struct FixProposal {
    issued: decisions::Decision,
    project_id: String,
    binding: String,
    ids: Vec<String>,
    deadline: Instant,
}

// A decision alone is not authority to select a report. Bind an exact, expiring
// proposal in the daemon and consume it once, before any effect is attempted.
static FIXES: LazyLock<Mutex<HashMap<String, FixProposal>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn eligible(project: &Project, findings: Vec<strix::Finding>) -> Vec<strix::Finding> {
    let settings = policy::Settings::from_project_meta(&project.metadata_json);
    let stored = strix::stored_findings(&project.metadata_json);
    let mut seen = std::collections::HashSet::new();
    findings
        .into_iter()
        .filter(|finding| {
            let input = security_autopatch::finding_input(finding);
            let ledger = policy::ledger_entry(&project.metadata_json, &policy::short_id(&input));
            seen.insert(finding.id.clone())
                && !stored
                    .iter()
                    .any(|f| f.id == finding.id && !f.status.is_active())
                && policy::decide_trigger(&settings, &input, ledger.as_ref()).is_ok()
        })
        .collect()
}

pub(super) async fn audit(
    state: &Arc<AppState>,
    pool: &SqlitePool,
    project: &Project,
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
        crate::routes::browser_content::observe_project_load(state, &url).await
    } else {
        None
    };
    check_stop()?;
    let timing = match navigation {
        Some(ms) => format!(
            "One browser load took {ms} ms including tab setup. This is a single observation."
        ),
        None => "No confirmed browser load. Check the saved HTTPS site and Mac app.".to_string(),
    };
    progress(timing.clone());
    let Some((_, binding, findings)) =
        report.map_err(|_| "Couldn’t validate the configured Guard report.")?
    else {
        return Err("No local advisory source configured. Guard history alone cannot confirm the current state.".into());
    };
    let total = findings.len();
    let candidates = eligible(project, findings);
    progress(format!(
        "Local dependency report · {total} advisories · {} eligible for a fix request",
        candidates.len()
    ));
    if !candidates.is_empty() {
        check_stop()?;
        propose_fixes(pool, project, &timing, binding, &candidates).await?;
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
    candidates: &[strix::Finding],
) -> Result<String, String> {
    let list = candidates
        .iter()
        .map(|f| {
            format!(
                "{} · {} · {}",
                f.severity,
                f.title,
                f.location.as_deref().unwrap_or("manifest")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let detail = format!("{timing}\n\nQueue eligible dependency fixes for these local advisories? Project limits, tests and review still apply. No release is authorized. Expires in 15 minutes.\n\n{list}");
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
    pending.insert(
        id.clone(),
        FixProposal {
            issued: decision,
            project_id: project.id.clone(),
            binding,
            ids: candidates.iter().map(|f| f.id.clone()).collect(),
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
    apply_fixes(&pool, decision).await
}

async fn apply_fixes(pool: &SqlitePool, decision: &decisions::Decision) -> Result<String, String> {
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
        || proposal.deadline <= Instant::now()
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
    let candidates = eligible(&project, findings);
    if binding != proposal.binding || !candidates.iter().map(|f| &f.id).eq(proposal.ids.iter()) {
        return Err(stale.into());
    }
    let merged = strix::merge_passive_findings(pool, &project, candidates)
        .await
        .map_err(|_| stale)?;
    let inputs = merged
        .eligible
        .iter()
        .map(security_autopatch::finding_input)
        .collect::<Vec<_>>();
    let result = security_autopatch::pitch_passive_advisories(pool, &project, &inputs, &root).await;
    let receipt = format!(
        "Guard · {} new fix goals · {} skipped · {} failed. Verification and landing are separate.",
        result.created.len(),
        result.skipped,
        result.failed
    );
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

    #[tokio::test]
    async fn local_report_needs_a_fresh_human_answer_and_cannot_be_replayed() {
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
        for changed in [true, false] {
            std::fs::write(&path, &raw).unwrap();
            let (_, binding, findings) = sources::review_report(&pool, &project)
                .await
                .unwrap()
                .unwrap();
            let candidates = eligible(&project, findings);
            assert_eq!(candidates.len(), 1);
            let id = propose_fixes(&pool, &project, "Synthetic reading", binding, &candidates)
                .await
                .unwrap();
            let pending = decisions::get_decision(&pool, &id).await.unwrap().unwrap();
            assert_eq!(pending.tier, 2);
            assert!(!pending.detail.contains("Untrusted message"));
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
            if changed {
                std::fs::write(&path, format!("{raw} ")).unwrap();
            }
            let outcome = apply_fixes(&pool, &answered).await;
            assert_eq!(outcome.is_err(), changed, "{outcome:?}");
            assert!(apply_fixes(&pool, &answered).await.is_err());
            let cards = permagent::cards::list_cards(&pool, &project.id, Some("goal"), None)
                .await
                .unwrap();
            assert_eq!(cards.len(), usize::from(!changed));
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
