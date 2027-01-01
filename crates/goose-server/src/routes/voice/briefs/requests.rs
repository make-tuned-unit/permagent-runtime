//! Device-private activity and replay protection. A receipt is informational.
//! The executable draft (and its authority) lives only in the current daemon.
use super::*;
use sha2::{Digest, Sha256};
use sqlx::Row;

const RETENTION: i64 = 30 * 86_400;
pub(super) const MAX_GOALS: usize = 16;

fn device<'a>(state: &AppState, principal: &'a AuthPrincipal) -> Result<&'a str, StatusCode> {
    match principal {
        AuthPrincipal::Device(id) if still_paired(state, id) => Ok(id),
        _ => Err(StatusCode::FORBIDDEN),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::routes::voice) struct Submission {
    text: String,
    client_request_id: String,
}

fn submission_brief(
    headers: &axum::http::HeaderMap,
    text: &str,
    owner: &str,
) -> Result<Brief, StatusCode> {
    let origin = VoiceOrigin::resolve(Some("ios_voice"), None);
    let plan = parse(&origin, text)
        .and_then(Result::ok)
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let mut brief = mobile_brief(&origin, text, plan, Some(owner));
    brief.typed = true;
    // Display provenance only. Even a Full phone can relay a watch request
    // only through the explicit, Mac-reviewed "send to Home" route.
    let mut relays = headers.get_all("x-permagent-watch-relay").iter();
    if let Some(value) = relays.next() {
        if value != "1"
            || relays.next().is_some()
            || !headers.contains_key("x-permagent-chat-session")
            || sent_to_home(text).is_none()
            || brief.phone.is_some()
        {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        brief.source = "watch";
    }
    Ok(brief)
}

pub(in crate::routes::voice) async fn submit(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Submission>,
) -> Result<impl IntoResponse, StatusCode> {
    let owner = device(&state, &principal)?;
    let nonce = uuid::Uuid::parse_str(&body.client_request_id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?
        .to_string();
    let mut brief = submission_brief(&headers, &body.text, owner)?;
    if let Some(value) = headers.get("x-permagent-chat-session") {
        let chat = value
            .to_str()
            .ok()
            .filter(|id| !id.trim().is_empty() && id.len() <= 256)
            .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
        if crate::routes::private_media::is_private(&state, chat)
            .await
            .unwrap_or(true)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        brief.chat = Some(chat.to_owned());
    }
    // A network cancellation after committing the receipt must not strand
    // the preview between creation and publication. Retrying returns its ID.
    let (id, _) = tokio::spawn(async move { prepare(&state, brief, Some(nonce)).await })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|(status, _)| status)?;
    Ok((
        StatusCode::ACCEPTED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "id": id })),
    ))
}

// Keep neither raw speech, plan, project names, links nor note contents in
// the receipt. The visible decision is the one place to review the work.
async fn ensure(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS voice_request_receipts (
        id TEXT PRIMARY KEY, device TEXT NOT NULL, nonce TEXT, fingerprint TEXT,
        kind TEXT NOT NULL, created INTEGER NOT NULL,
        project_id TEXT, status TEXT NOT NULL DEFAULT 'pending', goal_id TEXT, outcome TEXT, preview_id TEXT,
        fix_id TEXT UNIQUE, fix_receipt TEXT,
        UNIQUE(device,nonce)
    )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS voice_request_activity
        ON voice_request_receipts(device, created DESC)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_voice_request_created
        ON voice_request_receipts(created)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

fn fingerprint(nonce: &str, text: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(nonce.as_bytes());
    digest.update(text.as_bytes());
    hex::encode(digest.finalize())
}

pub(super) async fn prior(
    pool: &SqlitePool,
    queue: &Inbox,
    device: &str,
    nonce: Option<&str>,
    text: &str,
) -> Result<Option<String>, (StatusCode, &'static str)> {
    let busy = (StatusCode::SERVICE_UNAVAILABLE, BUSY);
    ensure(pool).await.map_err(|_| busy)?;
    let Some(nonce) = nonce else {
        return Ok(None);
    };
    // prepare holds AUDIT_GATE. Nothing can publish this nonce between
    // the queue snapshot and the database read. Read in this order so a
    // concurrently dismissed Home request can't hide a completed action.
    let live = {
        let mut drafts = locked(queue);
        drafts.prune();
        drafts
            .0
            .iter()
            .filter(|b| b.typed && b.requester.as_deref() == Some(device))
            .map(|b| (b.id.clone(), b.status))
            .collect::<Vec<_>>()
    };
    let found: Option<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id,fingerprint,status,preview_id FROM voice_request_receipts WHERE device=? AND nonce=?",
    )
    .bind(device)
    .bind(nonce)
    .fetch_optional(pool)
    .await
    .map_err(|_| busy)?;
    let Some((id, hash, status, preview)) = found else {
        return Ok(None);
    };
    if hash != fingerprint(nonce, text) {
        return Err((StatusCode::CONFLICT, BUSY));
    }
    if status == "unissued" {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, NO_GATE));
    }
    let active = live.iter().find(|(key, _)| key == &id).map(|(_, s)| *s);
    if status == "completed" || matches!(active, Some(Status::Running | Status::Completed)) {
        return Ok(Some(id));
    }
    // An orphan receipt has no executable draft. Never tell the phone to
    // discard its only copy of the text. A fresh nonce is safe only when
    // no work started and no owner answer was recorded. Running is written
    // durably before typed work can begin, including Mac-only requests.
    let uncertain = (StatusCode::PRECONDITION_FAILED, BUSY);
    if !matches!(status.as_str(), "preparing" | "pending") {
        return Err(uncertain);
    }
    let review_open = if let Some(gate) = preview {
        let decision = decisions::get_decision(pool, &gate)
            .await
            .map_err(|_| busy)?
            .ok_or(uncertain)?;
        if decision.answer.is_some() || decision.status == "answered" {
            return Err(uncertain);
        }
        decision.status == "open"
    } else {
        true
    };
    match active {
        Some(Status::Pending) if status == "pending" && review_open => Ok(Some(id)),
        None => Err((StatusCode::GONE, NO_GATE)),
        _ => Err(uncertain),
    }
}

pub(super) async fn reserve(
    pool: &SqlitePool,
    b: &Brief,
    nonce: Option<&str>,
) -> Result<(), sqlx::Error> {
    let kind = match (b.plan.kind, &b.plan.project) {
        (Kind::Guard, Some(_)) => "audit",
        (Kind::Guard, None) => "guard",
        _ => "project",
    };
    let now = chrono::Utc::now().timestamp();
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM voice_request_receipts WHERE created < ?")
        .bind(now - RETENTION)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO voice_request_receipts(id,device,nonce,fingerprint,kind,created,status)
        VALUES(?,?,?,?,?,?,?)",
    )
    .bind(&b.id)
    .bind(&b.requester)
    .bind(nonce)
    .bind(nonce.map(|n| fingerprint(n, &b.transcript)))
    .bind(kind)
    .bind(now)
    .bind(if b.phone.is_some() {
        "preparing"
    } else {
        "pending"
    })
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

// Keep structured observations, not a copy of the messages displayed on the
// desktop. Neither a URL, a manifest path nor an error from a tool is a field.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct AuditReadings {
    pub(super) loaded_ms: Option<u64>,
    pub(super) phases_ms: Option<(u64, u64)>,
    pub(super) advisories: Option<(usize, usize)>,
}

#[derive(Default, Serialize, Deserialize)]
struct Outcome {
    observed_at: Option<i64>,
    created: bool,
    note_saved: bool,
    traffic: Option<Totals>,
    #[serde(default)]
    vitals: Option<super::vitals::FieldVitals>,
    audit: Option<AuditReadings>,
}

impl Outcome {
    fn observe(b: &Brief) -> Self {
        Self {
            observed_at: b.observed_at,
            created: b.plan.create && b.project_id.is_some(),
            note_saved: b.note_id.is_some(),
            traffic: traffic(b),
            vitals: b
                .analytics
                .as_ref()
                .and_then(|value| value.get("vitals"))
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
            audit: b.readings.clone(),
        }
    }

    fn steps(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.created {
            out.push("Project created.".into());
        }
        if self.note_saved {
            out.push("Project note saved.".into());
        }
        if let Some(reading) = &self.audit {
            match reading.loaded_ms {
                Some(ms) => {
                    out.push(format!(
                        "One browser load took {ms} ms including tab setup."
                    ));
                    if let Some((open, finish)) = reading.phases_ms {
                        out.push(format!(
                            "Open to page commit · {open} ms. Page commit to finish · {finish} ms."
                        ));
                    }
                }
                None => out.push(
                    "No confirmed browser load. Check the saved HTTPS site and Mac app.".into(),
                ),
            }
            if let Some((advisories, eligible)) = reading.advisories {
                out.push(format!("Local dependency report · {advisories} advisories · {eligible} eligible for a fix request"));
            } else {
                out.push("No validated local Guard report.".into());
            }
        }
        if let Some(at) = self
            .observed_at
            .and_then(|time| chrono::DateTime::from_timestamp(time, 0))
        {
            let label = if self.traffic.is_some() {
                "30-day traffic through"
            } else {
                "Recorded"
            };
            out.push(format!("{label} {}", at.format("%d %b %Y · %H:%M UTC")));
        }
        out
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Totals {
    days: u64,
    pageviews: u64,
    unique_visitors: u64,
}

fn traffic(b: &Brief) -> Option<Totals> {
    let a = b.analytics.as_ref()?;
    Some(Totals {
        days: a.get("days")?.as_u64()?,
        pageviews: a.get("pageviews")?.as_u64()?,
        unique_visitors: a.get("unique_visitors")?.as_u64()?,
    })
}

pub(super) async fn snapshot(pool: &SqlitePool, b: &Brief) -> bool {
    let Some(device) = &b.requester else {
        return true;
    };
    let status = match b.status {
        Status::Pending => "pending",
        Status::Running => "running",
        Status::Completed => "completed",
        Status::Stopped => "stopped",
        // A failed Mac-only request can already have saved work. Only
        // this distinct, pre-approval failure permits a fresh phone nonce.
        Status::Failed if b.typed && b.phone.is_some() && b.approval_id.is_none() => "unissued",
        Status::Failed => "failed",
    };
    let saved = sqlx::query(
        "UPDATE voice_request_receipts SET project_id=?, status=?, goal_id=?, outcome=?, preview_id=?
        WHERE id=? AND device=?",
    )
    .bind(&b.project_id)
    .bind(status)
    .bind(&b.goal_id)
    .bind(serde_json::to_string(&Outcome::observe(b)).ok())
    .bind(&b.approval_id)
    .bind(&b.id)
    .bind(device)
    .execute(pool)
    .await
    .is_ok_and(|done| done.rows_affected() == 1);
    if !saved {
        tracing::warn!("Could not persist phone activity. Saved project work is unchanged.");
    }
    saved
}

use super::guard_brief::FixBatch;

pub(super) fn dispatch_label(dispatched: usize, count: usize) -> String {
    if dispatched == count {
        format!("Permagent accepted {dispatched} of {count} dispatches. Check each goal for verification.")
    } else {
        format!("Permagent accepted {dispatched} of {count} dispatches. For remaining goals, ask project chat to dispatch to Permagent.")
    }
}

/// Keep the issued goal IDs even if the phone disappears or dispatch is held.
/// Only the one answer which recorded this exact list can add this count.
pub(super) async fn dispatched(
    pool: &SqlitePool,
    request: &str,
    gate: &str,
    created: &[String],
    started: usize,
) -> Result<(), String> {
    let err = "Check the project board. Guard could not update the dispatch receipt.";
    if started > created.len() || created.is_empty() {
        return Err(err.into());
    }
    let result = sqlx::query(
        "UPDATE voice_request_receipts SET fix_receipt=json_set(fix_receipt,'$.dispatched',?)
         WHERE id=? AND fix_id=? AND json_extract(fix_receipt,'$.goals')=json(?)
         AND json_type(fix_receipt,'$.dispatched') IS NULL",
    )
    .bind(i64::try_from(started).map_err(|_| err)?)
    .bind(request)
    .bind(gate)
    .bind(serde_json::to_string(created).map_err(|_| err)?)
    .execute(pool)
    .await
    .map_err(|_| err)?;
    if result.rows_affected() != 1 {
        return Err(err.into());
    }
    Ok(())
}

pub(in crate::routes::voice) async fn bind_fix(
    pool: &SqlitePool,
    request: &str,
    project: &str,
    gate: &str,
) -> Result<(), String> {
    let err = "Couldn’t link the Guard decision to this request.";
    let result = sqlx::query(
        "UPDATE voice_request_receipts SET fix_id=?
        WHERE id=? AND project_id=? AND kind='audit' AND fix_id IS NULL",
    )
    .bind(gate)
    .bind(request)
    .bind(project)
    .execute(pool)
    .await
    .map_err(|_| err)?;
    if result.rows_affected() != 1 {
        return Err(err.into());
    }
    Ok(())
}

pub(in crate::routes::voice) async fn fix_issued(
    pool: &SqlitePool,
    request: &str,
    gate: &str,
    receipt: &FixBatch,
) -> Result<(), String> {
    let err = "Check the project board. Guard could not save the phone receipt.";
    let result = sqlx::query(
        "UPDATE voice_request_receipts SET fix_receipt=?
        WHERE id=? AND fix_id=? AND fix_receipt IS NULL",
    )
    .bind(serde_json::to_string(&receipt).map_err(|_| err)?)
    .bind(request)
    .bind(gate)
    .execute(pool)
    .await
    .map_err(|_| err)?;
    if result.rows_affected() != 1 {
        return Err(err.into());
    }
    Ok(())
}

/// Goal-saved activity lines. The emitter and the phone allowlist share these
/// so they cannot drift; the legacy line stays allowed for stored rows.
pub(super) const CODE_GOAL_SAVED: &str =
    "Code goal saved under pinned native contract. Checking dispatch policy.";
pub(super) const BOARD_GOAL_SAVED: &str = "Board-only goal saved. Checking dispatch policy.";

fn steps(b: &Brief) -> Vec<String> {
    // Allow only fixed daemon labels and bounded counters from the
    // portfolio review. Arbitrary worker text and errors stay on the Mac.
    static COUNTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"\A(?:Active projects · [0-9]{1,9} configured · [0-9]{1,9} without a report source",
        r"|[0-9]{1,9} of [0-9]{1,9} sources checked · [0-9]{1,9} failed · [0-9]{1,9} new fix goals)\z"
    )).unwrap()
    });
    b.steps.iter().filter_map(|line| match line.as_str() {
        WAITING | "Owner approved. Checking the project scope."
        | "Stop requested. Finishing the current step."
        | "Owner declined. No work started."
        | "Project not found. Use its exact name."
        | "This project is paused or archived."
        | "More than one project matches. Choose a unique name."
        | "A project already matches that name. Use its existing name instead of creating it."
        | "Project changed after the preview. Please review a new draft."
        | "Set up a local advisory report in Project Guard first."
        | "Some reports or fix requests failed. Check Project Guard."
        | "Read-only Guard audit complete."
        | "No first-party traffic recorded in the last 30 days."
        | "Goal saved. Checking dispatch policy."
        | CODE_GOAL_SAVED
        | BOARD_GOAL_SAVED
        | "Worker dispatch accepted. Track verification on the goal."
        | "Goal saved. Check the board for dispatch status."
        | "Report refresh only. Each fix still needs tests and an independent recheck." => Some(line.clone()),
        _ if COUNTS.is_match(line) => Some(line.clone()),
        _ if b.status == Status::Running && line.starts_with("Opening ") && b.readings.is_none()
            => Some("Opening the saved site in the built-in browser.".into()),
        _ => None
    }).collect()
}

async fn recent(
    pool: &SqlitePool,
    owner: &str,
) -> Result<Vec<sqlx::sqlite::SqliteRow>, sqlx::Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='voice_request_receipts')"
    ).fetch_one(pool).await?;
    if !exists {
        return Ok(vec![]);
    }
    sqlx::query(
        "SELECT r.id, r.kind, r.project_id, p.name, r.status, r.goal_id, r.outcome, a.id AS active_gate,
            r.fix_id, r.fix_receipt, d.status AS fix_status, d.answer AS fix_answer
        FROM voice_request_receipts r
        LEFT JOIN projects p ON p.id=r.project_id AND p.user_id='default'
        LEFT JOIN decisions a ON a.id=r.preview_id AND a.status='open' AND a.tier=2 AND a.kind='risk_gate'
        LEFT JOIN decisions d ON d.id=r.fix_id AND d.project_id=r.project_id
        WHERE r.device=? AND r.created>=? ORDER BY r.created DESC, r.rowid DESC LIMIT ?",
    )
    .bind(owner)
    .bind(chrono::Utc::now().timestamp() - RETENTION)
    .bind(MAX_BRIEFS as i64)
    .fetch_all(pool)
    .await
}

async fn item(
    pool: &SqlitePool,
    row: sqlx::sqlite::SqliteRow,
    live: &[Brief],
) -> Result<Value, sqlx::Error> {
    let id: String = row.try_get("id")?;
    let kind: String = row.try_get("kind")?;
    let current = live.iter().find(|b| b.id == id);
    let project_id: Option<String> = row.try_get("project_id")?;
    let project: Option<String> = row.try_get("name")?;
    let status: String = row.try_get("status")?;
    let saved: Option<String> = row.try_get("outcome")?;
    let outcome = current
        .map(Outcome::observe)
        .or_else(|| saved.and_then(|s| serde_json::from_str::<Outcome>(&s).ok()))
        .unwrap_or_default();
    let open: Option<String> = row.try_get("active_gate")?;
    let goal: Option<String> = row.try_get("goal_id")?;
    let mut status = current.map_or_else(
        || match status.as_str() {
            "completed" => Status::Completed,
            "failed" | "unissued" => Status::Failed,
            // A queue lost on restart is not resumable. Never report its
            // remembered "running" state, or re-execute it from this index.
            _ => Status::Stopped,
        },
        |b| b.status,
    );
    let mut progress = current.map(steps).unwrap_or_default();
    let mut decision_id = current
        .filter(|b| b.status == Status::Pending && !b.publishing)
        .and_then(|b| b.approval_id.clone());
    if decision_id.is_some() && decision_id != open {
        status = Status::Stopped;
        decision_id = None;
    }
    progress.extend(outcome.steps());
    if progress.is_empty() || matches!(status, Status::Stopped | Status::Failed) {
        progress.push(
            match status {
                Status::Pending if decision_id.is_some() => "Review the request in Decisions.",
                Status::Pending => "Review on Home on the Mac.",
                Status::Completed => "Request handled. Follow any goals separately.",
                Status::Stopped => {
                    "Request closed or interrupted. Check saved work on the Mac before retrying."
                }
                Status::Failed => "Request incomplete. Check the project on the Mac.",
                Status::Running => "Working on this request.",
            }
            .into(),
        );
    }
    let mut goal_ids = current
        .and_then(|b| b.goal_id.clone())
        .or(goal)
        .into_iter()
        .collect::<Vec<_>>();
    let fix_receipt: Option<String> = row.try_get("fix_receipt")?;
    if let Some(receipt) = fix_receipt.and_then(|v| serde_json::from_str::<FixBatch>(&v).ok()) {
        progress.push(receipt.label());
        if let Some(count) = receipt.dispatched.filter(|c| *c <= receipt.goals.len()) {
            progress.push(dispatch_label(count, receipt.goals.len()));
        }
        goal_ids.extend(receipt.goals);
    } else if let Some(gate) = row.try_get::<Option<String>, _>("fix_id")? {
        let message = match (
            row.try_get::<Option<String>, _>("fix_status")?.as_deref(),
            row.try_get::<Option<String>, _>("fix_answer")?.as_deref(),
        ) {
            (Some("open"), _) if guard_brief::fix_pending(&gate).await => {
                decision_id = Some(gate);
                "Review the proposed fixes in Decisions."
            }
            (Some("answered"), Some("reject")) => "Fix request declined.",
            (Some("answered"), _) => "Fix approval recorded. Check the board for any goals.",
            _ => "Fix preview closed. Request a new audit to review fixes.",
        };
        progress.push(message.into());
    }
    let mut goals = Vec::new();
    if let Some(project) = current
        .and_then(|b| b.project_id.as_deref())
        .or(project_id.as_deref())
    {
        if goal_ids.len() > MAX_GOALS {
            progress.push(format!(
                "Showing the first {MAX_GOALS} goals. See the full board on the Mac."
            ));
        }
        let batch_ids: Vec<String> = goal_ids.into_iter().take(MAX_GOALS).collect();
        goals = evidence::goals(pool, project, &batch_ids, kind == "audit").await;
    }
    let traffic = outcome.traffic;
    Ok(json!({
        "id": id, "kind": kind, "status": status,
        "project": current.and_then(|b| b.plan.project.as_ref()).or(project.as_ref()),
        "steps": progress, "decision_id": decision_id, "traffic": traffic, "vitals": outcome.vitals, "goals": goals,
    }))
}

pub(in crate::routes::voice) async fn activity(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
) -> Result<impl IntoResponse, StatusCode> {
    let owner = device(&state, &principal)?;
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let rows = recent(&pool, owner)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let live = {
        let inbox = inbox(&state);
        let mut q = locked(&inbox);
        q.prune();
        q.0.iter()
            .filter(|b| b.requester.as_deref() == Some(owner))
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut items = Vec::new();
    for row in rows {
        items.push(
            item(&pool, row, &live)
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        );
    }
    device(&state, &principal)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "items": items })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_relay_stays_on_home_and_keeps_phone_receipts() {
        let request = "Henry, please send to Home, audit Cedar for security and performance.";
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-permagent-watch-relay", "1".parse().unwrap());
        assert!(submission_brief(&headers, request, "device").is_err());
        headers.insert("x-permagent-chat-session", "chat".parse().unwrap());
        let draft = submission_brief(&headers, request, "device").unwrap();
        assert_eq!(draft.source, "watch");
        assert_eq!(draft.requester.as_deref(), Some("device"));
        assert!(draft.phone.is_none());
        assert!(draft.typed);
        assert!(submission_brief(
            &headers,
            "Audit Cedar for security and performance",
            "device"
        )
        .is_err());
        assert!(submission_brief(&headers, "Send to home", "device").is_err());
        headers.append("x-permagent-watch-relay", "1".parse().unwrap());
        assert!(submission_brief(&headers, request, "device").is_err());
        headers.insert("x-permagent-watch-relay", "2".parse().unwrap());
        assert!(submission_brief(&headers, request, "device").is_err());
    }

    #[test]
    fn the_phone_projection_is_an_allowlist_not_a_desktop_log() {
        let input = "Audit Aurora for security and performance";
        let origin = VoiceOrigin::resolve(Some("ios_voice"), None);
        let plan = parse(&origin, input).unwrap().unwrap();
        let mut b = mobile_brief(&origin, input, plan, Some("phone"));
        b.status = Status::Running;
        b.progress("Opening https://private.invalid/secret".into());
        b.progress("/private/log from untrusted source".into());
        b.progress("Active projects · 3 configured · 2 without a report source".into());
        b.progress("Active projects · 3 configured · 2 without a report source\nsecret".into());
        b.readings = Some(AuditReadings {
            loaded_ms: Some(852),
            phases_ms: Some((210, 411)),
            advisories: Some((4, 3)),
        });
        b.analytics =
            Some(json!({"pageviews":37,"unique_visitors":8,"days":30,"top_paths":["/secret"]}));
        b.finish(Err("secret error".into()));
        assert_eq!(
            steps(&b),
            vec!["Active projects · 3 configured · 2 without a report source"]
        );
        let saved = serde_json::to_string(&Outcome::observe(&b)).unwrap();
        assert!(
            !saved.contains("secret") && !saved.contains("Aurora") && !saved.contains("private")
        );
        let restored: Outcome = serde_json::from_str(&saved).unwrap();
        let labels = restored.steps().join("\n");
        assert!(
            labels.contains("852 ms") && labels.contains("210 ms") && labels.contains("411 ms")
        );
        assert!(labels.contains("4 advisories") && labels.contains("3 eligible"));
        assert!(labels.contains("30-day traffic through"));
        assert_eq!(restored.traffic.unwrap().unique_visitors, 8);
    }

    #[test]
    fn the_phone_projection_keeps_every_goal_saved_line() {
        let input = "Audit Aurora for security and performance";
        let origin = VoiceOrigin::resolve(Some("ios_voice"), None);
        let plan = parse(&origin, input).unwrap().unwrap();
        let mut b = mobile_brief(&origin, input, plan, Some("phone"));
        b.status = Status::Running;
        let lines = [
            CODE_GOAL_SAVED,
            BOARD_GOAL_SAVED,
            "Goal saved. Checking dispatch policy.",
        ];
        for line in lines {
            b.progress(line.into());
        }
        assert_eq!(steps(&b), lines);
    }

    #[tokio::test]
    async fn retry_distinguishes_a_lost_reservation_from_possible_partial_work() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        ensure(&pool).await.unwrap();
        let origin = VoiceOrigin::resolve(Some("ios_voice"), None);
        let queue = Arc::new(Mutex::new(Queue::default()));
        let text = "Project Aurora, add a note Before restart";
        let mut draft = mobile_brief(
            &origin,
            text,
            parse(&origin, text).unwrap().unwrap(),
            Some("phone"),
        );
        draft.typed = true;
        let nonce = Some("lost");
        reserve(&pool, &draft, nonce).await.unwrap();
        // Simulated crash immediately after reserving the nonce. A retry
        // must keep the editable text and cannot publish the old draft.
        assert_eq!(
            prior(&pool, &queue, "phone", nonce, text)
                .await
                .unwrap_err()
                .0,
            StatusCode::GONE,
        );
        assert_eq!(
            prior(&pool, &queue, "phone", nonce, "changed")
                .await
                .unwrap_err()
                .0,
            StatusCode::CONFLICT,
        );
        assert!(prior(&pool, &queue, "other", nonce, text)
            .await
            .unwrap()
            .is_none());
        assert!(locked(&queue).0.is_empty());

        let text = "Send to Home, project Aurora, add a note After restart";
        let mut work = mobile_brief(
            &origin,
            text,
            parse(&origin, text).unwrap().unwrap(),
            Some("phone"),
        );
        work.typed = true;
        let nonce = Some("mac-only");
        assert!(work.phone.is_none() && work.approval_id.is_none());
        assert!(
            !snapshot(&pool, &work).await,
            "no reservation means no durable start"
        );
        reserve(&pool, &work, nonce).await.unwrap();
        assert_eq!(locked(&queue).propose(work.clone()), SENT);
        assert_eq!(
            prior(&pool, &queue, "phone", nonce, text).await.unwrap(),
            Some(work.id.clone()),
        );
        locked(&queue).0.clear();
        for status in [Status::Running, Status::Failed, Status::Stopped] {
            work.status = status;
            assert!(snapshot(&pool, &work).await);
            assert_eq!(
                prior(&pool, &queue, "phone", nonce, text)
                    .await
                    .unwrap_err()
                    .0,
                StatusCode::PRECONDITION_FAILED,
            );
        }
        work.status = Status::Completed;
        assert!(snapshot(&pool, &work).await);
        assert_eq!(
            prior(&pool, &queue, "phone", nonce, text).await.unwrap(),
            Some(work.id),
        );
    }

    #[tokio::test]
    async fn only_one_matching_audit_can_receive_partially_issued_ids() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        ensure(&pool).await.unwrap();
        let text = "Audit Aurora for security and performance";
        let origin = VoiceOrigin::resolve(Some("ios_voice"), None);
        let mut b = mobile_brief(
            &origin,
            text,
            parse(&origin, text).unwrap().unwrap(),
            Some("phone"),
        );
        reserve(&pool, &b, None).await.unwrap();
        b.project_id = Some("p".into());
        snapshot(&pool, &b).await;
        assert!(bind_fix(&pool, &b.id, "other", "gate").await.is_err());
        bind_fix(&pool, &b.id, "p", "gate").await.unwrap();
        assert!(bind_fix(&pool, &b.id, "p", "gate2").await.is_err());
        let issued = crate::security_autopatch::PitchSummary {
            created: vec!["first".into(), "third".into()],
            skipped: 1,
            failed: 1,
        };
        let issued = FixBatch::from_pitch(&issued, vec![]);
        assert!(fix_issued(&pool, &b.id, "wrong", &issued).await.is_err());
        fix_issued(&pool, &b.id, "gate", &issued).await.unwrap();
        assert!(fix_issued(&pool, &b.id, "gate", &issued).await.is_err());
        assert!(dispatched(&pool, &b.id, "gate", &issued.goals, 3)
            .await
            .is_err());
        assert!(dispatched(&pool, &b.id, "gate", &issued.goals[..1], 1)
            .await
            .is_err());
        assert!(dispatched(&pool, &b.id, "wrong", &issued.goals, 1)
            .await
            .is_err());
        dispatched(&pool, &b.id, "gate", &issued.goals, 1)
            .await
            .unwrap();
        assert!(dispatched(&pool, &b.id, "gate", &issued.goals, 2)
            .await
            .is_err());
        let record: String =
            sqlx::query_scalar("SELECT fix_receipt FROM voice_request_receipts WHERE id=?")
                .bind(&b.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let result: FixBatch = serde_json::from_str(&record).unwrap();
        assert_eq!(result.goals, issued.goals);
        assert_eq!(result.dispatched, Some(1));
        assert!(result.label().contains("1 skipped · 1 failed"));
    }
}
