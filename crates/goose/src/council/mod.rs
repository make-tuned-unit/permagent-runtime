//! The Council — a weekly multi-provider debate about the state of the work.
//!
//! Identity and the debate loop live here. The Sunday sweep lives in the
//! daemon (`council_sweep`). Henry live-queries with `council_status` /
//! `council_report` and convenes on demand via the `deliberate` platform
//! extension. Default OFF: convene spends every connected chat provider.

use std::sync::OnceLock;

use sqlx::{Pool, Sqlite};

use crate::agents::self_knowledge::{
    FeatureCategory, FeatureDescriptor, StateSource, SurfaceRef, TeachingStep,
};
use crate::config::Config;

pub mod admission;
pub mod brief;
pub mod convene_plan;
pub mod debate;
pub mod deliver;
pub mod due;
/// Grow's consultation: a debate over one review's candidate actions.
pub mod grow;
pub mod membership;
pub mod plan;
pub mod preparation;
pub mod store;
pub mod verdict;

pub const ENABLED_KEY: &str = "council_enabled";
pub const AGENT_ID: &str = "council";
pub const AGENT_NAME: &str = "The Council";

pub fn is_enabled() -> bool {
    Config::global()
        .get_param::<bool>(ENABLED_KEY)
        .unwrap_or(false)
}

pub const SELF_KNOWLEDGE_FEATURE: FeatureDescriptor = FeatureDescriptor {
    id: AGENT_ID,
    display_name: "The Council",
    category: FeatureCategory::Worker,
    what_it_does:
        "Briefs every connected chat-completion provider on the current state of the work — \
         projects, boards, due cards, activity, analytics, Watcher insights, Forecaster \
         direction, open decisions — then runs a two-round debate and chairs a weekly report. \
         Live-query with council_status (on or off, seated models, last headline, open inbox \
         actions) and council_report (the full digest including per-model dissent). You \
         convene it with council_convene; a Sunday-night sweep runs the same session when \
         council_enabled is on. Actions land as Decision Inbox proposals (council_action): \
         approve files a board card, reject dismisses. It only ever proposes",
    why_it_matters:
        "One model is a take. Several models, looking at the same brief and then at each other, \
         surface the project that needs attention, the pattern you are missing, and the \
         analytics that actually moved — as a digest you can act on, not a second inbox",
    state_source: StateSource::Queryable,
    teaching: &[
        TeachingStep {
            title: "The user flips the switch",
            body: "The Council is off until the user turns on council_enabled under \
                   Settings → Agents. A scanner of every connected chat model is \
                   switched on by them, never by you. Coding CLIs are not seats; \
                   membership checkboxes on that same Agents row exclude a provider. \
                   Tell them plainly that each session spends API credits on every \
                   seated model.",
            open_surface: Some(SurfaceRef {
                tab: "Settings",
                section: Some("features"),
            }),
            confirm: None,
        },
        TeachingStep {
            title: "Live-query; do not convene to peek",
            body: "Ask how it is doing with council_status — that is the cheap live \
                   query (on or off, who sits, last headline, open Decision Inbox \
                   actions). Read the last digest with council_report (omit the \
                   session id for latest, or pass one). Never council_convene just \
                   to check status: that spends every seated provider.",
            open_surface: None,
            confirm: None,
        },
        TeachingStep {
            title: "Convene or wait for Sunday night",
            body: "Once council_enabled is on, council_convene runs a session now \
                   (optional question is added to the portfolio brief). A Sunday \
                   22:00 local sweep runs the same session; Monday still catches a \
                   missed Sunday. You chair the synthesis; you do not impersonate \
                   the other models.",
            open_surface: None,
            confirm: None,
        },
        TeachingStep {
            title: "Actions land in the Inbox; the report lands on Dashboard",
            body: "Up to five recommendations file as Decision Inbox council_action \
                   cards — approve files a board card on the named project, reject \
                   dismisses. The weekly report is the Council card on Dashboard. \
                   You do not act on the report yourself.",
            open_surface: Some(SurfaceRef {
                tab: "Dashboard",
                section: None,
            }),
            confirm: None,
        },
    ],
};

#[cfg(test)]
fn test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Process-wide lock so Henry and the Sunday sweep cannot overlap.
fn session_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// A process-wide permit shared by scheduled, tool-driven, and HTTP Council
/// entry points. Reserving before an HTTP 202 makes acceptance truthful: no
/// weekly sweep can win the lock between the route check and its spawned task.
#[must_use = "dropping the reservation releases the Council slot"]
pub struct ConveneReservation {
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

pub fn try_reserve() -> Result<ConveneReservation, String> {
    session_lock()
        .try_lock()
        .map(|guard| ConveneReservation { _guard: guard })
        .map_err(|_| "a council session is already running".to_string())
}

#[derive(Debug, Clone)]
pub struct Convened {
    pub session_id: String,
    pub status: store::SessionStatus,
    pub headline: String,
    pub markdown: String,
    pub n_members: usize,
    pub n_ok: usize,
    pub n_actions: usize,
    pub error: Option<String>,
}

pub async fn convene(
    pool: &Pool<Sqlite>,
    trigger: store::Trigger,
    extra_question: Option<&str>,
    caller: &dyn debate::MemberCaller,
) -> Result<Convened, String> {
    if !is_enabled() {
        return Err("council_enabled is off — turn it on under Settings → Agents".to_string());
    }
    let reservation = try_reserve()?;
    convene_reserved(pool, trigger, extra_question, None, caller, reservation).await
}

/// Convene one on-demand session after an explicit per-run approval.
///
/// The global feature flag controls automatic weekly runs and unprompted tool
/// calls. A click on Build's "Convene Council" button is a narrower authority:
/// it requests this one convene without silently enabling the weekly schedule.
/// Budget admission is still required before dispatch.
pub async fn convene_approved(
    pool: &Pool<Sqlite>,
    extra_question: Option<&str>,
    project_hint: Option<&str>,
    caller: &dyn debate::MemberCaller,
) -> Result<Convened, String> {
    let reservation = try_reserve()?;
    convene_approved_reserved(pool, extra_question, project_hint, caller, reservation).await
}

/// Run an explicitly approved pass using a slot already reserved by the HTTP
/// acceptor. Callers must obtain the permit with [`try_reserve`] before they
/// tell a user the work was accepted.
pub async fn convene_approved_reserved(
    pool: &Pool<Sqlite>,
    extra_question: Option<&str>,
    project_hint: Option<&str>,
    caller: &dyn debate::MemberCaller,
    reservation: ConveneReservation,
) -> Result<Convened, String> {
    convene_reserved(
        pool,
        store::Trigger::OnDemand,
        extra_question,
        project_hint,
        caller,
        reservation,
    )
    .await
}

async fn convene_reserved(
    pool: &Pool<Sqlite>,
    trigger: store::Trigger,
    extra_question: Option<&str>,
    project_hint: Option<&str>,
    caller: &dyn debate::MemberCaller,
    _reservation: ConveneReservation,
) -> Result<Convened, String> {
    let prepared = preparation::prepare(
        pool,
        trigger,
        extra_question,
        project_hint,
        caller,
        _reservation,
    )
    .await
    .map_err(|e| e.to_string())?;
    execute_prepared(pool, caller, prepared).await
}

/// Executes exactly the plan admitted before HTTP acceptance. No roster,
/// chair, or limit resolution belongs on this side of the boundary.
pub async fn execute_prepared(
    pool: &Pool<Sqlite>,
    caller: &dyn debate::MemberCaller,
    prepared: preparation::PreparedConvene,
) -> Result<Convened, String> {
    let _reservation = &prepared.reservation;
    let planned_caller = preparation::PlannedCaller {
        caller,
        prepared: &prepared,
    };
    // Past the refusals: from here a session really is running, and it runs for
    // minutes — two rounds across every connected provider, then a chair. The
    // World had no way to know that (no council event constructor existed at
    // all, agent-QA D-N5-1), so the seat sat at its cadence pill through the
    // whole thing. Announcing HERE and not at the top is the point: a convene
    // that was refused for being off, locked, or unseated did no work, and
    // `Err` before this line must stay silent.
    announce("working");
    let convened = run_session(pool, &prepared, &planned_caller).await;
    if let Err(error) = prepared.permit.close().await {
        tracing::error!(request_id = %prepared.plan.request_id(), %error, "Council batch close failed; claimed holds stay funded");
    }
    // Any transition off `working` is also the Council HUD's cue to re-read
    // `/api/council/latest` — the report, if there is one, is written by now.
    announce(end_state(&convened));
    convened
}

/// The Council's agent id. Kept next to the emitter that uses it because the
/// World keys its seat off this exact string.
fn announce(state_label: &str) {
    crate::events::emit(crate::events::agent_state_changed(
        AGENT_ID,
        SELF_KNOWLEDGE_FEATURE.display_name,
        state_label,
    ));
}

/// What a finished session leaves the seat showing.
///
/// A session whose members all failed returns `Ok` — the row is written, the
/// run is over — but there is no report at the end of it, and calling that
/// `available` would draw a healthy Council over a debate nobody attended.
/// Only a session that produced a report is available.
fn end_state(convened: &Result<Convened, String>) -> &'static str {
    match convened {
        Ok(c) if c.error.is_none() => "available",
        _ => "error",
    }
}

async fn run_session(
    pool: &Pool<Sqlite>,
    prepared: &preparation::PreparedConvene,
    caller: &dyn debate::MemberCaller,
) -> Result<Convened, String> {
    let trigger = prepared.trigger;
    let extra_question = prepared.question.as_deref();
    let project_hint = prepared.project.as_deref();
    let members = &prepared.plan.members;
    let snapshot = brief::assemble_for_project(pool, extra_question, project_hint).await?;
    let brief_value = serde_json::to_value(&snapshot).unwrap_or(serde_json::json!({}));
    let session_id = store::insert_session(pool, trigger, extra_question, &brief_value).await?;

    let round1 = debate::run_round1_parallel(caller, members, &snapshot.markdown).await;
    for r in &round1 {
        let _ = store::insert_position(
            pool,
            store::NewPosition {
                session_id: &session_id,
                round: 1,
                provider: &r.member.provider,
                model: &r.member.model,
                status: &r.status,
                raw_text: r.raw.as_deref(),
                parsed: r.parsed.as_ref(),
                error: r.error.as_deref(),
            },
        )
        .await;
    }

    if !debate::any_ok(&round1) {
        let err = "every council member failed or timed out";
        let _ = store::finish_session(
            pool,
            &session_id,
            store::SessionStatus::Failed,
            None,
            None,
            Some(err),
        )
        .await;
        return Ok(Convened {
            session_id,
            status: store::SessionStatus::Failed,
            headline: String::new(),
            markdown: String::new(),
            n_members: members.len(),
            n_ok: 0,
            n_actions: 0,
            error: Some(err.to_string()),
        });
    }

    let round2 = debate::run_round2_parallel(caller, &round1).await;
    for r in &round2 {
        let _ = store::insert_position(
            pool,
            store::NewPosition {
                session_id: &session_id,
                round: 2,
                provider: &r.member.provider,
                model: &r.member.model,
                status: &r.status,
                raw_text: r.raw.as_deref(),
                parsed: r.parsed.as_ref(),
                error: r.error.as_deref(),
            },
        )
        .await;
    }

    let chair = &prepared.plan.chair;
    let chair_provider = chair.provider.clone();
    let chair_model = chair.model.clone();
    let report = match debate::run_chair_for_project(
        caller,
        chair,
        &snapshot.markdown,
        &round1,
        &round2,
        project_hint,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            let _ = store::finish_session(
                pool,
                &session_id,
                store::SessionStatus::Failed,
                Some(&chair_provider),
                Some(&chair_model),
                Some(&e),
            )
            .await;
            return Ok(Convened {
                session_id,
                status: store::SessionStatus::Failed,
                headline: String::new(),
                markdown: String::new(),
                n_members: members.len(),
                n_ok: round1.iter().filter(|r| r.status == "ok").count(),
                n_actions: 0,
                error: Some(e),
            });
        }
    };

    let plan = validated_build_plan(
        pool,
        &session_id,
        &snapshot,
        project_hint,
        report.dag.as_ref(),
    )
    .await;
    let mut actions: Vec<serde_json::Value> = report
        .actions
        .iter()
        .map(|a| serde_json::to_value(a).unwrap_or(serde_json::Value::Null))
        .collect();
    if let Some(proposal) = &plan {
        actions.insert(
            0,
            serde_json::json!({"kind": "council_dag", "proposal": proposal}),
        );
    }
    let _ = store::insert_report(
        pool,
        store::NewReport {
            session_id: &session_id,
            headline: &report.headline,
            markdown: &report.markdown,
            consensus: &report.consensus,
            dissent: &report.dissent,
            actions: &actions,
            chair_provider: Some(&chair_provider),
            chair_model: Some(&chair_model),
        },
    )
    .await;

    let n_ok = round1.iter().filter(|r| r.status == "ok").count();
    let status = if n_ok == members.len() {
        store::SessionStatus::Complete
    } else {
        store::SessionStatus::Partial
    };
    let _ = store::finish_session(
        pool,
        &session_id,
        status,
        Some(&chair_provider),
        Some(&chair_model),
        None,
    )
    .await;

    let action_ids = if let Some(proposal) = plan {
        deliver::file_plan(pool, &session_id, &report.headline, proposal)
            .await
            .map(|id| vec![id])
            .unwrap_or_default()
    } else {
        deliver::file_actions(pool, &session_id, &report)
            .await
            .unwrap_or_default()
    };
    deliver::file_briefing(
        pool,
        &session_id,
        &report.headline,
        action_ids.len(),
        report.verdict_missing,
    )
    .await;
    deliver::emit_nudge(&report.headline, action_ids.len());

    Ok(Convened {
        session_id,
        status,
        headline: report.headline,
        markdown: report.markdown,
        n_members: members.len(),
        n_ok,
        n_actions: action_ids.len(),
        error: None,
    })
}

async fn validated_build_plan(
    pool: &Pool<Sqlite>,
    session_id: &str,
    snapshot: &brief::PortfolioBrief,
    project_hint: Option<&str>,
    draft: Option<&plan::CouncilDagDraft>,
) -> Option<plan::CouncilProposal> {
    let hint = project_hint?.trim();
    let draft = draft?.clone();
    let project = brief::resolve_project(pool, hint).await.ok().flatten()?;
    let program_manifest = draft.program_manifest.clone();
    let program_manifest_sha256 = if let Some(manifest) = program_manifest.as_deref() {
        let program = permagent_eval::ProgramDag::from_yaml(manifest).ok()?;
        program.validate().ok()?;
        let council_ids = draft
            .nodes
            .iter()
            .map(|node| node.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let program_ids = program
            .nodes
            .iter()
            .map(|node| node.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        if council_ids != program_ids {
            tracing::warn!(
                target: "permagent::council",
                "optional ProgramDag contract node ids do not match the Council DAG"
            );
            return None;
        }
        for council_node in &draft.nodes {
            let program_node = program
                .nodes
                .iter()
                .find(|node| node.id == council_node.id)?;
            if program_node.depends_on != council_node.dependencies {
                tracing::warn!(
                    target: "permagent::council",
                    node_id = %council_node.id,
                    "optional ProgramDag contract dependencies do not match the Council DAG"
                );
                return None;
            }
            if program_node.exit_gate.iter().any(|gate| {
                !council_node
                    .acceptance_criteria
                    .iter()
                    .any(|criterion| criterion == gate)
            }) {
                tracing::warn!(
                    target: "permagent::council",
                    node_id = %council_node.id,
                    "optional ProgramDag exit gates must have exact Council acceptance-criterion parity"
                );
                return None;
            }
        }
        crate::agents::platform_extensions::program_bridge::manifest_identity_hash(&program).ok()
    } else {
        None
    };
    let memory_ids =
        crate::project_association::list_project_memory_associations(pool, &project.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .take(12)
            .map(|association| association.memory_id)
            .collect();
    let proposal = plan::CouncilProposal {
        proposal_id: format!("council-{session_id}"),
        project: plan::ProjectContext {
            project_id: project.id,
            project_name: project.name,
            summary: snapshot.markdown.clone(),
            memory_ids,
            playbook_briefing: if crate::playbook::is_enabled() {
                Some("Project playbook hints are embedded in the frozen summary.".to_string())
            } else {
                None
            },
        },
        nodes: draft.nodes,
        budget_limit: draft.budget_limit,
        program_manifest_sha256,
        program_manifest,
    };
    let report = plan::validate(&proposal, &plan::configured_worker_capabilities());
    if report.is_valid() {
        Some(proposal)
    } else {
        tracing::warn!(
            target: "permagent::council",
            proposal_id = %proposal.proposal_id,
            errors = ?report.errors,
            "Council DAG rejected before it reached the approval inbox"
        );
        None
    }
}

pub async fn format_report(
    pool: &Pool<Sqlite>,
    session_id: Option<&str>,
) -> Result<String, String> {
    let (session, report) = match session_id {
        Some(id) => {
            let session = store::get_session(pool, id)
                .await?
                .ok_or_else(|| format!("no council session {id}"))?;
            let report = store::get_report_for_session(pool, id).await?;
            (session, report)
        }
        None => store::latest_finished(pool)
            .await?
            .ok_or_else(|| "no council report yet".to_string())?,
    };
    let positions = store::list_positions(pool, &session.id)
        .await
        .unwrap_or_default();
    let mut out = format!(
        "# Council session {}\nStatus: {:?}\nTrigger: {}\nChair: {} / {}\n\n",
        session.id,
        session.status,
        session.trigger,
        session.chair_provider.as_deref().unwrap_or("—"),
        session.chair_model.as_deref().unwrap_or("—"),
    );
    if let Some(r) = report {
        // The ruling is re-read from the stored markdown, so an old report
        // written before the marker convention reads back honestly as
        // "NOT STATED" rather than as an implied approval.
        out.push_str(&format!("{}\n", verdict::render_line(&r.markdown)));
        out.push_str(&format!("## {}\n\n{}\n\n", r.headline, r.markdown));
        if !r.consensus.is_empty() {
            out.push_str("### Consensus\n");
            for c in &r.consensus {
                out.push_str(&format!("- {c}\n"));
            }
            out.push('\n');
        }
        if !r.dissent.is_empty() {
            out.push_str("### Dissent\n");
            for d in &r.dissent {
                out.push_str(&format!("- {d}\n"));
            }
            out.push('\n');
        }
    }
    let round2 = positions.iter().any(|p| p.round == 2);
    out.push_str("## Per-model takes\n");
    for p in positions {
        if p.round == 1 || round2 {
            out.push_str(&format!(
                "\n### {} / {} (round {}, {})\n{}\n",
                p.provider,
                p.model,
                p.round,
                p.status,
                p.raw_text
                    .as_deref()
                    .unwrap_or(p.error.as_deref().unwrap_or(""))
            ));
        }
    }
    Ok(out)
}

/// Cheap live query: on/off, who sits, last headline, open inbox actions.
/// Works while the flag is off — convene is the call that spends.
pub async fn format_status(pool: Option<&Pool<Sqlite>>) -> String {
    let seats = membership::resolve_seats().await;
    let seated: Vec<String> = seats
        .iter()
        .filter(|s| s.eligible())
        .map(|s| format!("{} / {} ({})", s.display_name, s.model, s.provider))
        .collect();
    let mut last_session = None;
    let mut last_headline = None;
    let mut last_status = None;
    let mut last_started = None;
    let mut running = false;
    let mut open_actions = 0i64;
    let db_reachable = pool.is_some();
    if let Some(pool) = pool {
        running = store::has_running(pool).await.unwrap_or(false);
        open_actions = store::open_council_action_count(pool).await.unwrap_or(0);
        if let Ok(Some((session, report))) = store::latest_finished(pool).await {
            last_session = Some(session.id);
            last_status = Some(session.status.as_str().to_string());
            last_started = Some(session.started_at);
            last_headline = report.map(|r| r.headline);
        }
    }
    render_status(&StatusView {
        enabled: is_enabled(),
        seated,
        running,
        last_session,
        last_headline,
        last_status,
        last_started,
        open_actions,
        db_reachable,
    })
}

#[derive(Debug)]
struct StatusView {
    enabled: bool,
    seated: Vec<String>,
    running: bool,
    last_session: Option<String>,
    last_headline: Option<String>,
    last_status: Option<String>,
    last_started: Option<String>,
    open_actions: i64,
    db_reachable: bool,
}

fn render_status(view: &StatusView) -> String {
    let mut out = String::new();
    if view.enabled {
        out.push_str("The Council is ON (council_enabled).\n");
    } else {
        out.push_str(
            "The Council is OFF (council_enabled=false). Flip Settings → Agents to turn it on. \
             council_status and council_report still work; council_convene refuses until the flag is on.\n",
        );
    }
    if view.seated.is_empty() {
        out.push_str(
            "Seated: none — connect a chat-completion provider key, or un-exclude a seat \
             under Settings → Agents. Coding CLIs are not seats.\n",
        );
    } else {
        out.push_str(&format!(
            "Seated: {} chat-completion provider(s)\n",
            view.seated.len()
        ));
        for s in &view.seated {
            out.push_str(&format!("- {s}\n"));
        }
    }
    if !view.db_reachable {
        out.push_str("Session store: unreachable — last report and open actions are unknown.\n");
    } else if view.running {
        out.push_str("Session: a debate is running now.\n");
    } else {
        out.push_str("Session: idle.\n");
    }
    match (
        &view.last_session,
        &view.last_headline,
        &view.last_status,
        &view.last_started,
    ) {
        (Some(id), headline, status, started) => {
            let h = headline.as_deref().unwrap_or("(no headline)");
            out.push_str(&format!(
                "Last report: \"{h}\" ({}, session {id}, started {})\n",
                status.as_deref().unwrap_or("unknown"),
                started.as_deref().unwrap_or("unknown")
            ));
        }
        _ if view.db_reachable => out.push_str("Last report: none yet.\n"),
        _ => {}
    }
    if view.db_reachable {
        out.push_str(&format!(
            "Open Decision Inbox actions: {}\n",
            view.open_actions
        ));
    }
    out.push_str(
        "\nLive query: this is council_status. Call council_report (no args) for the full digest \
         including per-model dissent; pass a session id to read an older one. Call council_convene \
         to run a new debate (spends every seated provider; optional question is added to the \
         brief). Do not convene just to check status. Do not impersonate the other models. Do not \
         act on the report — actions are Decision Inbox proposals the user approves or rejects.\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn report_pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        crate::session::spectral_schema::apply_council_schema(&pool)
            .await
            .unwrap();
        pool
    }

    async fn stored_report(pool: &Pool<Sqlite>, markdown: &str) {
        let id = store::insert_session(pool, store::Trigger::Weekly, None, &serde_json::json!({}))
            .await
            .unwrap();
        store::insert_report(
            pool,
            store::NewReport {
                session_id: &id,
                headline: "Focus on Permagent",
                markdown,
                consensus: &[],
                dissent: &[],
                actions: &[],
                chair_provider: Some("anthropic"),
                chair_model: Some("m"),
            },
        )
        .await
        .unwrap();
        store::finish_session(
            pool,
            &id,
            store::SessionStatus::Complete,
            Some("anthropic"),
            Some("m"),
            None,
        )
        .await
        .unwrap();
    }

    /// The rendered report states the ruling, and states its absence just as
    /// plainly — a report written before the marker convention must never read
    /// back as an implied approval.
    #[tokio::test]
    async fn the_rendered_report_states_the_verdict_or_its_absence() {
        let pool = report_pool().await;
        stored_report(
            &pool,
            "# Report\n\nBody.\n\nVERDICT: ACT — file the homepage cards",
        )
        .await;
        let out = format_report(&pool, None).await.unwrap();
        assert!(
            out.contains("Verdict: ACT — file the homepage cards"),
            "{out}"
        );

        let pool = report_pool().await;
        stored_report(&pool, "# Report\n\nBody with no ruling.").await;
        let out = format_report(&pool, None).await.unwrap();
        assert!(out.contains("Verdict: NOT STATED"), "{out}");
    }

    #[test]
    fn disabled_by_default() {
        assert!(!is_enabled());
    }

    #[test]
    fn status_render_names_the_live_query_and_does_not_spend() {
        let off = render_status(&StatusView {
            enabled: false,
            seated: vec!["Anthropic / haiku (anthropic)".into()],
            running: false,
            last_session: None,
            last_headline: None,
            last_status: None,
            last_started: None,
            open_actions: 0,
            db_reachable: true,
        });
        assert!(off.contains("OFF"));
        assert!(off.contains("council_status"));
        assert!(off.contains("council_report"));
        assert!(off.contains("council_convene refuses"));
        assert!(off.contains("Do not convene just to check status"));
        assert!(off.contains("Anthropic / haiku"));

        let on = render_status(&StatusView {
            enabled: true,
            seated: vec!["OpenAI / gpt-4.1 (openai)".into()],
            running: false,
            last_session: Some("sess-1".into()),
            last_headline: Some("Ship the card".into()),
            last_status: Some("complete".into()),
            last_started: Some("2026-08-23".into()),
            open_actions: 2,
            db_reachable: true,
        });
        assert!(on.contains("The Council is ON"));
        assert!(on.contains("Ship the card"));
        assert!(on.contains("sess-1"));
        assert!(on.contains("Open Decision Inbox actions: 2"));
        assert!(!on.contains("convene refuses"));
    }

    #[test]
    fn teaching_walks_enable_live_query_and_dashboard_not_home() {
        let steps = SELF_KNOWLEDGE_FEATURE.teaching;
        assert!(steps.len() >= 4);
        let tabs: Vec<&str> = steps
            .iter()
            .filter_map(|s| s.open_surface.map(|t| t.tab))
            .collect();
        assert!(tabs.contains(&"Settings"));
        assert!(tabs.contains(&"Dashboard"));
        assert!(
            !tabs.contains(&"Home"),
            "Home is not a catalog tab — Dashboard is"
        );
        let lesson = steps
            .iter()
            .map(|s| format!("{} {}", s.title, s.body))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(lesson.contains("council_status"));
        assert!(lesson.contains("council_report"));
        assert!(lesson.contains("council_convene"));
        assert!(lesson.contains("council_enabled"));
        assert!(lesson.contains("Settings → Agents"));
    }

    /// D-N5-1: the Council had no event of any kind, so the World seat could
    /// only ever state its cadence. It announces on `council` — the id the
    /// seat is keyed to — and only around a session that is really running.
    #[tokio::test]
    async fn convening_announces_on_the_council_id() {
        let _serial = test_lock().lock().await;
        let mut bus = crate::events::subscribe();
        announce("working");
        let evt = bus.try_recv().expect("convening must reach the bus");
        assert_eq!(evt.payload["agent_id"], AGENT_ID);
        assert_eq!(evt.payload["name"], "The Council");
        assert_eq!(evt.payload["state"], "working");
    }

    /// A session where every member failed still returns `Ok` — the row is
    /// written and the run is over — and drawing that as a healthy Council
    /// would be a report the user could not find.
    #[test]
    fn only_a_session_that_produced_a_report_is_available() {
        let good = Convened {
            session_id: "s1".into(),
            status: store::SessionStatus::Complete,
            headline: "h".into(),
            markdown: "m".into(),
            n_members: 3,
            n_ok: 3,
            n_actions: 1,
            error: None,
        };
        assert_eq!(end_state(&Ok(good.clone())), "available");
        assert_eq!(
            end_state(&Ok(Convened {
                status: store::SessionStatus::Failed,
                error: Some("every council member failed or timed out".into()),
                ..good
            })),
            "error"
        );
        assert_eq!(
            end_state(&Err("the brief could not be built".into())),
            "error"
        );
    }
}
