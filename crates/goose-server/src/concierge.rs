//! The Concierge behavior loop (#640) — the daemon half of the inbox-triage
//! character. Identity + the pure triage core live in the `permagent` lib
//! (`permagent::concierge`), exactly like `echo.rs` ↔ this `proactive.rs`-shaped
//! loop.
//!
//! The loop always spawns and re-reads `concierge_enabled` (the Settings →
//! Features switch; legacy `PERMAGENT_CONCIERGE_ENABLED` env still overrides)
//! every tick — off means the tick does nothing at all. When on, each tick:
//!   1. reads the user's unread mail **read-only** via the bundled Gmail API
//!      (`gmail.readonly` — there is no send/draft-write path to call);
//!   2. reasons over it strictly on the **local, on-device** model tier
//!      (`permagent::concierge::REASONING_WORKLOAD` → `Workload::Interactive`,
//!      which `mesh::resolve_route` pins to a LocalOnly endpoint by construction,
//!      so mail content never leaves the machine);
//!   3. surfaces a once-a-day **triage digest** through the Notification Router
//!      (a `ProactiveNudge` event, reusing #66 verbatim) and files each proposed
//!      reply as an **editable Decision-Inbox draft card** (#760).
//!
//! It only ever reads and proposes — it can never send or mutate mail. With the
//! flag off (default), every tick is inert: the Concierge reads nothing. A flip
//! in Settings takes effect at the next tick, no daemon restart.

use chrono::{DateTime, Local, Timelike, Utc};
use permagent::concierge::{
    self, plan_triage, proposal_for, template_reply_body, InboxMessage, TriageProposal,
};
use permagent::decision_inbox::escalate::DecisionSink;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::state::AppState;
use permagent::agent_health::Outcome as HealthOutcome;

#[allow(dead_code)]
const TICK: Duration = Duration::from_secs(3 * 3600);
#[allow(dead_code)]
const STARTUP_DELAY: Duration = Duration::from_secs(240);
#[allow(dead_code)]
const MIN_GAP_HOURS: i64 = 20;
/// Max unread messages triaged per pass — a gentle, bounded read.
const MAX_TRIAGE: usize = 10;
const MAX_FILED_IDS: usize = 256;
// Four full pages cover the whole filed-ID cache plus a fresh triage batch.
const GMAIL_PAGE_SIZE: &str = "100";
const MAX_GMAIL_LIST_PAGES: usize = 4;
// The local model used to draft replies. Same family the Reader summarizes with,
// and it runs on-device (see the local-tier pin in `permagent::concierge`).

/// How a reply body is composed. The real loop drafts on the LOCAL model; tests
/// use the deterministic template so they stay offline and fast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeMode {
    /// Draft on the on-device local model, falling back to the template if it is
    /// unavailable (mirrors the Reader's Ollama-then-truncate degrade).
    #[allow(dead_code)]
    LocalModel,
    /// Deterministic template only — no model call. A test-only seam so triage
    /// wiring can be exercised offline; production always drafts on the local
    /// model (which itself degrades to the template internally).
    #[allow(dead_code)]
    Template,
}

// ── Once-a-day budget (persisted across restarts, like the Watcher) ────────────

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Budget {
    /// RFC3339 — a plain string (no chrono serde dependency).
    last_delivered: Option<String>,
    #[serde(default)]
    filed_message_ids: VecDeque<String>,
}

impl Budget {
    fn path() -> Option<PathBuf> {
        Some(permagent::config::paths::Paths::in_state_dir(
            "concierge-state.json",
        ))
    }

    #[allow(dead_code)]
    fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    fn remember_filed(&mut self, message_id: String) {
        self.filed_message_ids.push_back(message_id);
        if self.filed_message_ids.len() > MAX_FILED_IDS {
            self.filed_message_ids.pop_front();
        }
    }

    #[allow(dead_code)]
    fn save(&self) {
        if let (Some(p), Ok(s)) = (Self::path(), serde_json::to_string(self)) {
            if let Err(error) = permagent::config::secure_fs::write_private_file(&p, s.as_bytes()) {
                tracing::warn!(%error, "Could not persist Concierge triage state");
            }
        }
    }
}

/// The Concierge's id on the roster (`CONCIERGE_FEATURE_ID`).
const CONCIERGE_AGENT_ID: &str = "concierge";

/// How a triage pass over a read inbox ended. A digest is the artifact (the
/// draft cards were filed and the owner was told); an empty inbox is idle. A
/// tick that never reads the inbox (off, quiet hours, no token) records
/// nothing at all, so an enabled Concierge that was never connected reads
/// "never run" instead of looking healthy.
fn triage_outcome(counted: &Option<(String, usize)>) -> HealthOutcome {
    match counted {
        // A digest that filed no card at all (every sink write failed) is a
        // storage failure, not a delivered triage.
        Some((_, 0)) => HealthOutcome::Failed {
            class: permagent::agent_health::ErrorClass::Storage,
        },
        Some(_) => HealthOutcome::Produced {
            artifact: "triage digest",
        },
        None => HealthOutcome::CleanPass,
    }
}

/// Spawn the Concierge loop. The loop always spawns and re-reads the flag every
/// tick (the Strix shape), so flipping `concierge_enabled` in Settings →
/// Features takes effect at the next tick with no restart. Off (default) means
/// every tick is a no-op: no reads, nothing surfaces.
#[allow(dead_code)]
pub fn spawn(_state: Arc<AppState>) {
    // Safety invariant, asserted at startup: reasoning is pinned on-device.
    debug_assert!(concierge::reasoning_is_local());
    if concierge::is_enabled() {
        tracing::info!(
            target: "permagentd::concierge",
            endpoint = %concierge::reasoning_route().endpoint,
            "Concierge enabled — read-only inbox triage, draft-only, local-tier reasoning"
        );
    } else {
        tracing::info!(
            target: "permagentd::concierge",
            "Concierge is off ({}=false) — triage loop idle until enabled in Settings → Agents",
            concierge::CONCIERGE_ENABLED_KEY
        );
    }

    tokio::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        let mut budget = Budget::load();
        let mut gmail_session = GmailSession::default();
        let mut ticker = tokio::time::interval(TICK);
        loop {
            ticker.tick().await;

            // Re-read the flag every tick: off ⇒ inert.
            if !concierge::is_enabled() {
                tracing::debug!(target: "permagentd::concierge", "Concierge off — triage tick skipped");
                continue;
            }

            // Once-a-day budget.
            let now = Utc::now();
            let last = budget
                .last_delivered
                .as_deref()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok());
            if let Some(last) = last {
                if (now - last).num_hours() < MIN_GAP_HOURS {
                    continue;
                }
            }
            // Quiet hours — no triage pings 22:00–08:00 local.
            let hour = Local::now().hour();
            if !(8u32..22).contains(&hour) {
                continue;
            }

            // Reload the stored connection before reading and discard any cached
            // credential when the user disconnects or reconnects Gmail.
            let token_json = permagent::config::gmail_oauth::load_token();
            let messages = match gmail_session
                .read(token_json, MAX_TRIAGE, &budget.filed_message_ids)
                .await
            {
                Ok(None) => continue,
                Ok(Some(messages)) => messages,
                Err(error) => {
                    tracing::debug!(target: "permagentd::concierge", "inbox read skipped: {error}");
                    permagent::agent_health::record_global(
                        CONCIERGE_AGENT_ID,
                        HealthOutcome::failed_from(&error),
                    );
                    continue;
                }
            };

            let sink = permagent::decision_inbox::escalate::global_decision_sink();
            let counted = triage_once_counted(
                &messages,
                sink.as_ref(),
                ComposeMode::LocalModel,
                &mut budget,
            )
            .await;
            permagent::agent_health::record_global(CONCIERGE_AGENT_ID, triage_outcome(&counted));
            if counted.as_ref().is_some_and(|(_, filed)| *filed > 0) {
                budget.last_delivered = Some(now.to_rfc3339());
                budget.save();
            }
        }
    });
}

/// Triage a batch of already-read messages: classify, draft (local or template),
/// file each proposal as a Decision-Inbox card, and emit ONE triage digest via
/// the Notification Router. Returns the digest text when something surfaced, or
/// `None` when nothing cleared the bar (stay silent). Split from the fetch so it
/// is fully unit-testable with an in-memory sink and no network.
#[cfg(test)]
pub async fn triage_once(
    messages: &[InboxMessage],
    sink: &dyn DecisionSink,
    mode: ComposeMode,
) -> Option<String> {
    triage_once_counted(messages, sink, mode, &mut Budget::default())
        .await
        .and_then(|(digest, filed)| (filed > 0).then_some(digest))
}

/// [`triage_once`] plus how many draft cards were actually FILED. A digest
/// that names N drafts while every card write failed is not a delivered
/// triage, and the health record must be able to tell.
async fn triage_once_counted(
    messages: &[InboxMessage],
    sink: &dyn DecisionSink,
    mode: ComposeMode,
    budget: &mut Budget,
) -> Option<(String, usize)> {
    let plans = plan_triage(messages);
    let mut proposals: Vec<TriageProposal> = Vec::new();
    let mut write_failed = false;
    for plan in &plans {
        if budget.filed_message_ids.contains(&plan.message_id) {
            continue;
        }
        let body = if plan.wants_reply {
            match messages.iter().find(|m| m.id == plan.message_id) {
                Some(m) => compose_reply(m, mode).await,
                None => String::new(),
            }
        } else {
            String::new()
        };
        if let Some(p) = proposal_for(plan, body) {
            let recorded = concierge::record_proposals(sink, std::slice::from_ref(&p)).await;
            if recorded.is_empty() {
                write_failed = true;
            } else {
                budget.remember_filed(plan.message_id.clone());
                proposals.push(p);
            }
        }
    }
    if proposals.is_empty() {
        return write_failed.then(|| (String::new(), 0));
    }

    // Surface the digest through the Notification Router (#66) as a ProactiveNudge.
    let digest = concierge::digest_message(&proposals)?;
    permagent::events::emit(permagent::events::proactive_nudge(
        "inbox_triage",
        "inbox",
        &digest,
        proposals.len() as i64,
        &Utc::now().to_rfc3339(),
        // No external link: the drafts live in-app, so the notification's
        // `target` navigation is the right destination, not a URL.
        None,
        // Not about a project — inbox triage has no project grounding.
        None,
    ));
    tracing::info!(
        target: "permagentd::concierge",
        drafts = proposals.len(),
        "emitted inbox-triage digest"
    );
    Some((digest, proposals.len()))
}

/// Compose a reply body for a message. `LocalModel` drafts on the on-device model
/// and degrades to the template if it is unavailable; `Template` never calls a
/// model. Either way the mail content only ever reaches the local endpoint.
async fn compose_reply(msg: &InboxMessage, mode: ComposeMode) -> String {
    match mode {
        ComposeMode::Template => template_reply_body(msg),
        ComposeMode::LocalModel => local_draft(msg)
            .await
            .unwrap_or_else(|| template_reply_body(msg)),
    }
}

/// Draft a reply on the LOCAL model tier. Routes through the mesh pool with
/// `Workload::Interactive` (`concierge::REASONING_WORKLOAD`) — pinned on-device by
/// construction, so the email body never leaves the machine. `None` on any
/// failure (caller falls back to the template).
async fn local_draft(msg: &InboxMessage) -> Option<String> {
    let resp = permagent::mesh::pool::generate(permagent::mesh::pool::GenerateRequest {
        model: permagent::config::local_default_model(),
        prompt: concierge::build_draft_prompt(msg),
        system: Some(concierge::DRAFT_SYSTEM.to_string()),
        options: Some(serde_json::json!({ "temperature": 0.3, "num_predict": 220 })),
        keep_alive: None,
        timeout: None,
        workload: concierge::REASONING_WORKLOAD,
        // Concierge is a background agent (no live user session) — observes
        // process-wide sovereign mode.
        session_id: None,
    })
    .await
    .ok()?;
    let body = resp.text.trim().to_string();
    (!body.is_empty()).then_some(body)
}

// ── Read-only Gmail source (best-effort; the whole loop is flag-gated off) ──────

#[allow(dead_code)]
const GMAIL_API: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages";
#[allow(dead_code)]
const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const GMAIL_ACCESS_EXPIRED: &str = "Gmail returned 401 Unauthorized. Open Gmail in the Command Center browser and ask the agent to read the visible message.";

#[allow(dead_code)]
#[derive(Default)]
struct GmailSession {
    stored: Option<String>,
    reader: Option<GmailReader>,
}

impl GmailSession {
    #[allow(dead_code)]
    async fn read(
        &mut self,
        stored: Option<String>,
        max: usize,
        filed_message_ids: &VecDeque<String>,
    ) -> Result<Option<Vec<InboxMessage>>, String> {
        if stored != self.stored {
            self.reader = None;
            self.stored = stored;
        }
        let Some(stored) = self.stored.as_deref() else {
            return Ok(None);
        };
        let Some(access_token) = access_token_from_token_json(stored) else {
            return Err(GMAIL_ACCESS_EXPIRED.into());
        };
        let reader = self.reader.get_or_insert(GmailReader {
            access_token,
            reconnect: false,
            next_scan_page: None,
        });
        let client = reqwest::Client::builder()
            .user_agent("Permagent/1.0 (concierge)")
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| error.to_string())?;
        reader
            .fetch_with_refresh(
                &client,
                GMAIL_API,
                GOOGLE_TOKEN_ENDPOINT,
                stored,
                max,
                filed_message_ids,
            )
            .await
            .map(Some)
    }
}

/// Read-only Gmail calls. OAuth refresh uses the same stored grant as the Gmail
/// integration and caches its short-lived access token until reconnection.
struct GmailReader {
    access_token: String,
    reconnect: bool,
    next_scan_page: Option<String>,
}

#[derive(Debug)]
enum GmailReadError {
    Http(reqwest::StatusCode),
    Transport(reqwest::Error),
    InvalidList,
}

impl std::fmt::Display for GmailReadError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(status) => write!(out, "gmail api status {status}"),
            Self::InvalidList => write!(out, "Gmail returned an unreadable message list"),
            Self::Transport(error) => write!(
                out,
                "Gmail request failed: {}",
                if error.is_timeout() {
                    "timed out"
                } else {
                    "transport error"
                }
            ),
        }
    }
}

impl GmailReader {
    async fn fetch_with_refresh(
        &mut self,
        client: &reqwest::Client,
        api: &str,
        token_endpoint: &str,
        stored: &str,
        max: usize,
        filed_message_ids: &VecDeque<String>,
    ) -> Result<Vec<InboxMessage>, String> {
        use reqwest::StatusCode;

        if self.reconnect {
            return Err(GMAIL_ACCESS_EXPIRED.into());
        }
        match self.fetch_unread(client, api, max, filed_message_ids).await {
            Ok(messages) => return Ok(messages),
            Err(GmailReadError::Http(StatusCode::UNAUTHORIZED)) => {}
            Err(error) => return Err(error.to_string()),
        }

        let token = match refresh_access_token(client, token_endpoint, stored).await {
            Ok(token) => token,
            Err(RefreshFailure::Reconnect) => {
                self.reconnect = true;
                return Err(GMAIL_ACCESS_EXPIRED.into());
            }
            Err(RefreshFailure::Temporary(error)) => return Err(error),
        };
        self.access_token = token;

        match self.fetch_unread(client, api, max, filed_message_ids).await {
            Ok(messages) => Ok(messages),
            Err(GmailReadError::Http(StatusCode::UNAUTHORIZED)) => {
                self.reconnect = true;
                Err(GMAIL_ACCESS_EXPIRED.into())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    async fn fetch_unread(
        &mut self,
        client: &reqwest::Client,
        api: &str,
        max: usize,
        filed_message_ids: &VecDeque<String>,
    ) -> Result<Vec<InboxMessage>, GmailReadError> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut inspected = 0;
        let mut page_token = self.next_scan_page.take();
        for page_index in 0..MAX_GMAIL_LIST_PAGES {
            if inspected >= max {
                break;
            }
            let mut url = reqwest::Url::parse(api).map_err(|_| GmailReadError::InvalidList)?;
            {
                let mut query = url.query_pairs_mut();
                query
                    .append_pair("q", "is:unread")
                    .append_pair("maxResults", GMAIL_PAGE_SIZE);
                if let Some(token) = &page_token {
                    query.append_pair("pageToken", token);
                }
            }
            let body = self.get_text(client, url.as_str()).await?;
            let (ids, next_page) = parse_message_page(&body).ok_or(GmailReadError::InvalidList)?;
            for (id, thread_id) in ids {
                if filed_message_ids.contains(&id) || !seen.insert(id.clone()) {
                    continue;
                }
                inspected += 1;
                let meta_url = format!(
                    "{api}/{id}?format=metadata&metadataHeaders=From&metadataHeaders=Subject"
                );
                match self.get_text(client, &meta_url).await {
                    Ok(body) => {
                        if let Some(msg) = parse_message_metadata(&id, &thread_id, &body) {
                            out.push(msg);
                        }
                    }
                    // The message may disappear between the list and metadata GET.
                    Err(GmailReadError::Http(reqwest::StatusCode::NOT_FOUND)) => {}
                    Err(error) => return Err(error),
                }
                if inspected >= max {
                    break;
                }
            }
            if next_page.is_none() || next_page == page_token {
                break;
            }
            if page_index + 1 == MAX_GMAIL_LIST_PAGES && inspected == 0 {
                // Sparse list pages may consume the request budget without
                // finding anything new. Continue this walk on the next tick.
                self.next_scan_page = next_page;
                break;
            }
            page_token = next_page;
        }
        Ok(out)
    }

    async fn get_text(
        &self,
        client: &reqwest::Client,
        url: &str,
    ) -> Result<String, GmailReadError> {
        let resp = client
            .get(url)
            .bearer_auth(&self.access_token)
            .send()
            .await
            .map_err(GmailReadError::Transport)?;
        if !resp.status().is_success() {
            return Err(GmailReadError::Http(resp.status()));
        }
        resp.text().await.map_err(GmailReadError::Transport)
    }
}

enum RefreshFailure {
    Reconnect,
    Temporary(String),
}

async fn refresh_access_token(
    client: &reqwest::Client,
    endpoint: &str,
    stored: &str,
) -> Result<String, RefreshFailure> {
    #[derive(serde::Deserialize)]
    struct Grant {
        refresh_token: String,
        client_id: String,
        client_secret: Option<String>,
    }

    let grant: Grant = serde_json::from_str(stored).map_err(|_| RefreshFailure::Reconnect)?;
    if grant.refresh_token.is_empty() || grant.client_id.is_empty() {
        return Err(RefreshFailure::Reconnect);
    }
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", &grant.refresh_token),
        ("client_id", &grant.client_id),
    ];
    if let Some(secret) = grant
        .client_secret
        .as_deref()
        .filter(|secret| !secret.is_empty())
    {
        form.push(("client_secret", secret));
    }
    let response = client
        .post(endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|_| RefreshFailure::Temporary("Gmail token refresh request failed".into()))?;
    let status = response.status();
    let body: serde_json::Value = response.json().await.map_err(|_| {
        RefreshFailure::Temporary(format!(
            "Gmail token refresh returned an unreadable response ({status})"
        ))
    })?;
    if !status.is_success() {
        return match body["error"].as_str() {
            Some("invalid_grant" | "invalid_client" | "unauthorized_client") => {
                Err(RefreshFailure::Reconnect)
            }
            _ => Err(RefreshFailure::Temporary(format!(
                "Gmail token refresh returned {status}"
            ))),
        };
    }
    body["access_token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            RefreshFailure::Temporary("Gmail token refresh did not return an access token".into())
        })
}

/// Extract the `token` (access token) field from the stored Gmail OAuth token
/// JSON. Pure.
fn access_token_from_token_json(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    v.get("token")
        .or_else(|| v.get("access_token"))
        .and_then(|t| t.as_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// Parse a Gmail list page and its continuation token.
#[allow(clippy::type_complexity)]
fn parse_message_page(json: &str) -> Option<(Vec<(String, String)>, Option<String>)> {
    let v = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let messages = v
        .as_object()?
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let id = m.get("id")?.as_str()?.to_string();
                    let thread_id = m
                        .get("threadId")
                        .and_then(|t| t.as_str())
                        .unwrap_or(&id)
                        .to_string();
                    Some((id, thread_id))
                })
                .collect()
        })
        .unwrap_or_default();
    let next_page = v["nextPageToken"]
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    Some((messages, next_page))
}

/// Parse a Gmail `messages.get?format=metadata` response into an `InboxMessage`.
/// Pure. Reads From/Subject headers, the snippet, and the UNREAD label.
fn parse_message_metadata(id: &str, thread_id: &str, json: &str) -> Option<InboxMessage> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let snippet = v
        .get("snippet")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let unread = v
        .get("labelIds")
        .and_then(|l| l.as_array())
        .map(|arr| arr.iter().any(|x| x.as_str() == Some("UNREAD")))
        .unwrap_or(true);
    let mut from = String::new();
    let mut subject = String::new();
    if let Some(headers) = v
        .get("payload")
        .and_then(|p| p.get("headers"))
        .and_then(|h| h.as_array())
    {
        for h in headers {
            match h.get("name").and_then(|n| n.as_str()) {
                Some(n) if n.eq_ignore_ascii_case("from") => {
                    from = h
                        .get("value")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                }
                Some(n) if n.eq_ignore_ascii_case("subject") => {
                    subject = h
                        .get("value")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                }
                _ => {}
            }
        }
    }
    Some(InboxMessage {
        id: id.to_string(),
        thread_id: thread_id.to_string(),
        from,
        subject,
        snippet,
        unread,
    })
}

#[cfg(test)]
mod tests {
    use permagent::agent_health::{build_view, ErrorClass, HealthRow, HealthState, LiveFacts};

    /// The live state: enabled, never produced a card, never connected. No
    /// tick that stops before reading the inbox records anything, so the
    /// agent reads `never_run` rather than healthy.
    #[test]
    fn an_enabled_concierge_that_never_read_an_inbox_reads_never_run() {
        let live = LiveFacts {
            enabled: Some(true),
            paused: false,
        };
        let view = build_view(
            CONCIERGE_AGENT_ID,
            &HealthRow::default(),
            live,
            chrono::Utc::now(),
        );
        assert_eq!(view.state, HealthState::NeverRun);
    }

    #[test]
    fn a_digest_is_the_artifact_and_an_empty_inbox_is_idle() {
        assert_eq!(
            triage_outcome(&Some(("2 drafts".into(), 2))),
            HealthOutcome::Produced {
                artifact: "triage digest"
            }
        );
        // The digest was emitted but not one draft card was filed.
        assert_eq!(
            triage_outcome(&Some(("2 drafts".into(), 0))),
            HealthOutcome::Failed {
                class: ErrorClass::Storage
            }
        );
        assert_eq!(triage_outcome(&None), HealthOutcome::CleanPass);
        // The token-expiry shape the summary predicts (a silent 401 after ~1 h).
        assert_eq!(
            HealthOutcome::failed_from("gmail returned 401 Unauthorized"),
            HealthOutcome::Failed {
                class: ErrorClass::AuthExpired
            }
        );
    }

    #[test]
    fn budget_state_uses_isolated_data_root() {
        let root = crate::test_support::test_root();
        let _guard = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap()))]);
        let path = super::Budget::path().expect("budget path");
        assert_eq!(path, root.join("concierge-state.json"));
        assert!(!path.starts_with(dirs::home_dir().unwrap().join(".permagent")));
    }

    use super::*;
    use permagent::decision_inbox::escalate::{DecisionKind, InMemoryDecisionSink};

    fn unread(id: &str, from: &str, subject: &str, snippet: &str) -> InboxMessage {
        InboxMessage {
            id: id.to_string(),
            thread_id: format!("t-{id}"),
            from: from.to_string(),
            subject: subject.to_string(),
            snippet: snippet.to_string(),
            unread: true,
        }
    }

    /// The wiring: when enabled and given unread mail, the triage tick files an
    /// editable Decision-Inbox draft card (approve_review — never a send) and
    /// returns a digest. Offline: template composer, in-memory sink.
    #[tokio::test]
    async fn triage_once_files_draft_cards_and_returns_a_digest() {
        let sink = InMemoryDecisionSink::default();
        let messages = vec![
            unread("u", "bob@example.com", "Can you confirm?", "is 3pm ok?"),
            unread("n", "news@promo.com", "Sale", "click to unsubscribe"),
        ];
        let digest = triage_once(&messages, &sink, ComposeMode::Template)
            .await
            .expect("a digest surfaced");
        assert!(digest.contains("Decision Inbox"));

        let cards = sink.recorded();
        assert_eq!(cards.len(), 1, "one draft card for the addressable person");
        assert_eq!(cards[0].1.kind, DecisionKind::ApproveReview);
        assert!(cards[0].1.detail.contains("draft-only"));
    }

    /// Nothing worth surfacing → the tick stays silent and files nothing (the
    /// Watcher's silence property).
    #[tokio::test]
    async fn triage_once_stays_silent_when_only_noise() {
        let sink = InMemoryDecisionSink::default();
        let messages = vec![unread(
            "n",
            "no-reply@promo.com",
            "Newsletter",
            "unsubscribe here",
        )];
        assert!(triage_once(&messages, &sink, ComposeMode::Template)
            .await
            .is_none());
        assert!(sink.recorded().is_empty());
    }

    #[tokio::test]
    async fn gmail_lists_past_filed_unread_messages_before_fetching_metadata() {
        use wiremock::matchers::{method, path, query_param, query_param_is_missing};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let filed: VecDeque<_> = (0..MAX_TRIAGE).map(|i| format!("known{i}")).collect();
        let known: Vec<_> = filed
            .iter()
            .map(|id| serde_json::json!({ "id": id }))
            .collect();
        Mock::given(method("GET"))
            .and(path("/messages"))
            .and(query_param_is_missing("pageToken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "messages": known, "nextPageToken": "page+2=="
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/messages"))
            .and(query_param("pageToken", "page+2=="))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "messages": [{"id":"fresh"}, {"id":"too-many"}], "nextPageToken": "unused"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/messages/fresh"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "snippet": "Can you send the documents?", "labelIds": ["UNREAD"],
                "payload": {"headers": [{"name": "From", "value": "test@example.invalid"}]}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let mut reader = GmailReader {
            access_token: "synthetic".into(),
            reconnect: false,
            next_scan_page: None,
        };
        let messages = reader
            .fetch_unread(
                &reqwest::Client::new(),
                &format!("{}/messages", server.uri()),
                1,
                &filed,
            )
            .await
            .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].id, "fresh");
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
        server.verify().await;
    }

    #[tokio::test]
    async fn gmail_filed_backlog_continues_next_tick_without_exceeding_the_page_budget() {
        use wiremock::matchers::{method, path, query_param, query_param_is_missing};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        for index in 0..MAX_GMAIL_LIST_PAGES {
            let builder = Mock::given(method("GET")).and(path("/messages"));
            let builder = if index == 0 {
                builder.and(query_param_is_missing("pageToken"))
            } else {
                builder.and(query_param("pageToken", index.to_string()))
            };
            builder
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "messages": [{"id":"known"}], "nextPageToken": (index + 1).to_string()
                })))
                .expect(1)
                .mount(&server)
                .await;
        }
        let mut reader = GmailReader {
            access_token: "synthetic".into(),
            reconnect: false,
            next_scan_page: None,
        };
        let filed = VecDeque::from(["known".to_string()]);
        let messages = reader
            .fetch_unread(
                &reqwest::Client::new(),
                &format!("{}/messages", server.uri()),
                MAX_TRIAGE,
                &filed,
            )
            .await
            .unwrap();
        assert!(messages.is_empty());
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            MAX_GMAIL_LIST_PAGES
        );
        assert_eq!(reader.next_scan_page.as_deref(), Some("4"));
        Mock::given(method("GET"))
            .and(path("/messages"))
            .and(query_param("pageToken", MAX_GMAIL_LIST_PAGES.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let messages = reader
            .fetch_unread(
                &reqwest::Client::new(),
                &format!("{}/messages", server.uri()),
                MAX_TRIAGE,
                &filed,
            )
            .await
            .unwrap();
        assert!(messages.is_empty());
        assert!(reader.next_scan_page.is_none());
        server.verify().await;
    }

    #[tokio::test]
    async fn expired_gmail_access_token_refreshes_once_and_retries_read_only() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/messages"))
            .and(header("authorization", "Bearer expired"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "fresh"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/messages"))
            .and(header("authorization", "Bearer fresh"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(2)
            .mount(&server)
            .await;

        let uri = server.uri();
        let client = reqwest::Client::new();
        let mut reader = GmailReader {
            access_token: "expired".into(),
            reconnect: false,
            next_scan_page: None,
        };
        let stored = r#"{"token":"expired","refresh_token":"grant","client_id":"client"}"#;
        for _ in 0..2 {
            let messages = reader
                .fetch_with_refresh(
                    &client,
                    &format!("{uri}/messages"),
                    &format!("{uri}/oauth"),
                    stored,
                    10,
                    &VecDeque::new(),
                )
                .await
                .unwrap();
            assert!(messages.is_empty());
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn revoked_gmail_grant_points_to_browser_reading_without_repeat_requests() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/messages"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_grant"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let uri = server.uri();
        let client = reqwest::Client::new();
        let mut reader = GmailReader {
            access_token: "expired".into(),
            reconnect: false,
            next_scan_page: None,
        };
        let stored = r#"{"token":"expired","refresh_token":"revoked","client_id":"client"}"#;
        for _ in 0..2 {
            let error = reader
                .fetch_with_refresh(
                    &client,
                    &format!("{uri}/messages"),
                    &format!("{uri}/oauth"),
                    stored,
                    10,
                    &VecDeque::new(),
                )
                .await;
            assert!(
                matches!(error, Err(message) if message == GMAIL_ACCESS_EXPIRED && message.contains("Command Center browser"))
            );
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn concierge_does_not_file_the_same_unread_message_again() {
        let sink = InMemoryDecisionSink::default();
        let messages = [unread(
            "u",
            "bob@example.com",
            "Can you confirm?",
            "is 3pm ok?",
        )];
        let mut budget = Budget::default();
        assert!(
            triage_once_counted(&messages, &sink, ComposeMode::Template, &mut budget)
                .await
                .is_some()
        );
        let mut reloaded = serde_json::from_str(&serde_json::to_string(&budget).unwrap()).unwrap();
        assert!(
            triage_once_counted(&messages, &sink, ComposeMode::Template, &mut reloaded)
                .await
                .is_none()
        );
        assert_eq!(sink.recorded().len(), 1);
    }

    #[test]
    fn parses_access_token_from_stored_json() {
        let json = r#"{"token":"ya29.abc","refresh_token":"1//0g","client_id":"x"}"#;
        assert_eq!(
            access_token_from_token_json(json).as_deref(),
            Some("ya29.abc")
        );
        assert_eq!(
            access_token_from_token_json(r#"{"access_token":"alt"}"#).as_deref(),
            Some("alt")
        );
        assert!(access_token_from_token_json("{}").is_none());
        assert!(access_token_from_token_json("not json").is_none());
    }

    #[test]
    fn parses_message_ids_and_metadata() {
        let list = r#"{"messages":[{"id":"a","threadId":"ta"},{"id":"b"}],"resultSizeEstimate":2}"#;
        let (ids, next) = parse_message_page(list).unwrap();
        assert!(next.is_none());
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], ("a".to_string(), "ta".to_string()));
        assert_eq!(ids[1], ("b".to_string(), "b".to_string()));
        assert!(parse_message_page("{}").unwrap().0.is_empty());

        let meta = r#"{
            "snippet":"hello there",
            "labelIds":["INBOX","UNREAD"],
            "payload":{"headers":[
                {"name":"From","value":"Alice <alice@x.com>"},
                {"name":"Subject","value":"Lunch?"}
            ]}
        }"#;
        let m = parse_message_metadata("a", "ta", meta).unwrap();
        assert_eq!(m.from, "Alice <alice@x.com>");
        assert_eq!(m.subject, "Lunch?");
        assert_eq!(m.snippet, "hello there");
        assert!(m.unread);
    }

    /// A read-only reader carries no send/draft capability — the type has only a
    /// GET-based fetch. (Compile-time safety-by-construction; this pins intent.)
    #[test]
    fn reasoning_is_pinned_local_from_the_daemon_side() {
        assert!(concierge::reasoning_is_local());
    }
}
