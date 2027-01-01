//! ContextBuilder — maintains live activity state and produces per-turn digests.
//!
//! Subscribes to the activity event bus alongside the [`ActivityIngester`].
//! As events flow in, updates a live state snapshot. When `current_digest_blocking()`
//! is called, assembles a [`Digest`] containing recent events, live state,
//! probed memories from Brain recognition, and optionally recalled memories.

use crate::brain_handle::SafeBrain;
use crate::events::activity::{ActivityEvent, ActivityEventType};
use spectral::{ProbeOpts, ProbeWindow, RecognizedMemory};
use std::collections::VecDeque;
use std::sync::{Mutex, RwLock};
use std::time::Duration;

const MAX_RING_BUFFER_SIZE: usize = 1000;

pub struct ContextBuilder {
    brain: SafeBrain,
    recent_events: Mutex<VecDeque<ActivityEvent>>,
    live_state: RwLock<LiveState>,
}

impl ContextBuilder {
    pub fn new(brain: SafeBrain) -> Self {
        Self {
            brain,
            recent_events: Mutex::new(VecDeque::with_capacity(MAX_RING_BUFFER_SIZE)),
            live_state: RwLock::new(LiveState::default()),
        }
    }

    /// Process an incoming activity event: update live state and add to ring buffer.
    pub fn handle_event(&self, event: &ActivityEvent) {
        // Update live state based on event type
        if let Ok(mut state) = self.live_state.write() {
            match event.event_type {
                ActivityEventType::BrowserNavigated => {
                    state.last_browser_url = event
                        .payload
                        .get("url")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                }
                // A short command is reported only when it ends.
                ActivityEventType::TerminalCommandStarted
                | ActivityEventType::TerminalCommandCompleted => {
                    state.last_terminal_command = event
                        .payload
                        .get("command")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    state.last_terminal_cwd = event
                        .payload
                        .get("working_directory")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                }
                ActivityEventType::ProjectSelected => {
                    state.active_project_id = event.project_id.clone().or_else(|| {
                        event
                            .payload
                            .get("project_id")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                    });
                }
                ActivityEventType::ChatTurnStarted => {
                    state.active_session_id = event.session_id.clone();
                }
                _ => {}
            }
        }

        // Add to ring buffer
        if let Ok(mut buf) = self.recent_events.lock() {
            buf.push_back(event.clone());
            while buf.len() > MAX_RING_BUFFER_SIZE {
                buf.pop_front();
            }
        }
    }

    /// Produce a digest of current activity context.
    pub fn current_digest_blocking(&self, opts: DigestOpts) -> anyhow::Result<Digest> {
        let cutoff = chrono::Utc::now() - chrono::Duration::from_std(opts.event_window)?;

        let recent_events: Vec<ActivityEvent> = self
            .recent_events
            .lock()
            .map(|buf| {
                buf.iter()
                    .filter(|e| e.timestamp >= cutoff)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        // Cap at max_recent_events, keeping most recent
        let recent_events = if recent_events.len() > opts.max_recent_events {
            recent_events[recent_events.len() - opts.max_recent_events..].to_vec()
        } else {
            recent_events
        };

        let live_state = self
            .live_state
            .read()
            .map(|s| {
                let five_min_ago = chrono::Utc::now()
                    - chrono::Duration::from_std(Duration::from_secs(300)).unwrap();
                let events_in_last_5 = self
                    .recent_events
                    .lock()
                    .map(|buf| buf.iter().filter(|e| e.timestamp >= five_min_ago).count())
                    .unwrap_or(0);
                LiveState {
                    events_in_last_5_minutes: events_in_last_5,
                    ..s.clone()
                }
            })
            .unwrap_or_default();

        let probed_memories = if opts.include_probe {
            let window = ProbeWindow::Duration(chrono::Duration::from_std(opts.event_window)?);
            let probe_opts = ProbeOpts {
                max_results: opts.max_probe_results.unwrap_or(10),
                min_relevance: opts.min_probe_relevance.unwrap_or(0.3),
                wing_filter: opts.focus_wing.clone(),
            };

            // Called from spawn_blocking context — use raw handle.
            match self
                .brain
                .raw_blocking_handle()
                .probe_recent(window, probe_opts)
            {
                Ok(mut memories) => {
                    // Sort by relevance descending — highest scores first
                    memories.sort_by(|a, b| {
                        b.relevance
                            .partial_cmp(&a.relevance)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    memories
                }
                Err(e) => {
                    tracing::warn!(
                        target: "permagent::activity::context_builder",
                        "probe_recent failed: {}",
                        e
                    );
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        // Recall if query provided
        let recalled_memories = if let Some(ref query) = opts.include_recall_query {
            let brain = self.brain.raw_blocking_handle();
            let q = query.clone();
            let recognition_ctx = spectral::graph::RecognitionContext::empty()
                .with_persona(crate::config::agent_identity::DEFAULT_PERSONA_KEY);
            // Called from spawn_blocking context — use raw handle.
            // Cascade config defaults to a no-op except `spread`, resolved from
            // the PERMAGENT_ACR_MODE toggle (OFF by default). Same resolver as
            // the SafeBrain::recall_cascade wrapper, so every path agrees.
            let cascade_config = spectral::graph::cascade_layers::CascadePipelineConfig {
                spread: crate::brain_handle::acr_spread_config(),
                ..Default::default()
            };
            match brain.recall_cascade(&q, &recognition_ctx, &cascade_config) {
                Ok(result) => {
                    let sources: Vec<crate::context_layers::AssembleSource<'_>> = result
                        .merged_hits
                        .iter()
                        .map(|hit| crate::context_layers::AssembleSource {
                            key: hit.key.as_str(),
                            abstract_text: hit.description.as_deref(),
                            content: hit.content.as_str(),
                            score: hit.signal_score,
                        })
                        .collect();
                    let layered = crate::context_layers::assemble(
                        &sources,
                        crate::context_layers::AssembleBudget::AMBIENT,
                    );
                    layered
                        .into_iter()
                        .map(|hit| RecalledMemory {
                            content: hit.text,
                            signal_score: hit.score,
                            source: Some(hit.layer.as_str().to_string()),
                            layer: hit.layer,
                        })
                        .collect()
                }
                Err(e) => {
                    tracing::warn!(
                        target: "permagent::activity::context_builder",
                        "Recall failed for query '{}': {}",
                        query,
                        e
                    );
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        Ok(Digest {
            live_state,
            recent_events,
            probed_memories,
            recalled_memories,
        })
    }

    /// Number of events currently in the ring buffer.
    pub fn buffered_count(&self) -> usize {
        self.recent_events.lock().map(|buf| buf.len()).unwrap_or(0)
    }

    /// Snapshot of current live state.
    pub fn live_state_snapshot(&self) -> LiveState {
        self.live_state
            .read()
            .map(|s| s.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LiveState {
    pub active_project_id: Option<String>,
    pub active_session_id: Option<String>,
    pub last_browser_url: Option<String>,
    pub last_terminal_command: Option<String>,
    pub last_terminal_cwd: Option<String>,
    pub events_in_last_5_minutes: usize,
}

pub struct DigestOpts {
    pub event_window: Duration,
    pub max_recent_events: usize,
    pub include_probe: bool,
    pub max_probe_results: Option<usize>,
    pub min_probe_relevance: Option<f64>,
    pub focus_wing: Option<String>,
    pub include_recall_query: Option<String>,
}

impl Default for DigestOpts {
    fn default() -> Self {
        Self {
            event_window: Duration::from_secs(600), // 10 minutes
            max_recent_events: 50,
            include_probe: false,
            max_probe_results: None,
            min_probe_relevance: None,
            focus_wing: None,
            include_recall_query: None,
        }
    }
}

#[derive(Debug, serde::Serialize)]
pub struct Digest {
    pub live_state: LiveState,
    pub recent_events: Vec<ActivityEvent>,
    pub probed_memories: Vec<RecognizedMemory>,
    pub recalled_memories: Vec<RecalledMemory>,
}

#[derive(Debug, serde::Serialize)]
pub struct RecalledMemory {
    pub content: String,
    pub signal_score: f64,
    pub source: Option<String>,
    #[serde(default)]
    pub layer: crate::context_layers::ContextLayer,
}

/// The standing instruction for the `<ambient_context>` block. It is
/// byte-identical every turn, so it rides in the cached prefix (rendered by the
/// self-knowledge brief) instead of being re-sent with the block.
pub const AMBIENT_CONTEXT_GUIDE: &str = "When an <ambient_context> block follows, you HAVE \
real-time access to the user's terminal, browser, and project activity. Its ACTIVITY line says \
whether the activity is current and whether a terminal and a browser are visible, and its \
live_state updates every time they run a command or navigate a page. Always use it. Never say \
\"I can't see your terminal\" or suggest sharing screenshots. When asked what they're working on, \
answer directly: state the project directory and recent commands. Keep it short.";

/// `text` with every run of whitespace, newlines included, as one space.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The most `<recent_activity>` lines a turn carries.
const MAX_RECENT_ACTIVITY_LINES: usize = 6;

/// The longest `<recent_activity>` line, in characters.
const MAX_RECENT_ACTIVITY_LINE_CHARS: usize = 80;

/// Newest-first activity lines for the model. The agent's own chat-turn
/// started/completed events are left out (they are its own turns and say
/// nothing it cannot see). Consecutive events of the same TYPE collapse into one
/// line showing the newest (`(xN)` when more than one), at most
/// [`MAX_RECENT_ACTIVITY_LINES`] lines, each flattened to one line of at most
/// [`MAX_RECENT_ACTIVITY_LINE_CHARS`] characters, the `(xN)` marker included.
fn recent_activity_lines(events: &[ActivityEvent]) -> Vec<String> {
    // (time of the newest event in the run, summary, event type, run length)
    let mut runs: Vec<(
        String,
        String,
        std::mem::Discriminant<ActivityEventType>,
        usize,
    )> = Vec::new();
    for event in events.iter().rev() {
        if matches!(
            event.event_type,
            ActivityEventType::ChatTurnStarted | ActivityEventType::ChatTurnCompleted
        ) {
            continue;
        }
        let kind = std::mem::discriminant(&event.event_type);
        if let Some((_, _, last, count)) = runs.last_mut() {
            if *last == kind {
                *count += 1;
                continue;
            }
        }
        runs.push((
            event.timestamp.format("%H:%M").to_string(),
            render_event_summary(event),
            kind,
            1,
        ));
    }
    runs.into_iter()
        .take(MAX_RECENT_ACTIVITY_LINES)
        .map(|(time, summary, _, count)| {
            let suffix = if count > 1 {
                format!(" (x{count})")
            } else {
                String::new()
            };
            let flat = summary.split_whitespace().collect::<Vec<_>>().join(" ");
            let line = format!("- {time} {flat}");
            let room = MAX_RECENT_ACTIVITY_LINE_CHARS - suffix.chars().count();
            let line = if line.chars().count() <= room {
                line
            } else {
                let cut: String = line.chars().take(room - 1).collect();
                format!("{cut}…")
            };
            format!("{line}{suffix}")
        })
        .collect()
}

/// Render a Digest into the `<ambient_context>` system prompt block.
/// Sections with no content are omitted.
pub fn render_ambient_context(digest: &Digest) -> String {
    let mut parts = Vec::new();

    // Build live_state first so we can compute freshness
    let ls = &digest.live_state;
    let is_fresh = ls.events_in_last_5_minutes > 0;
    let has_terminal = ls.last_terminal_cwd.is_some() || ls.last_terminal_command.is_some();
    let has_browser = ls.last_browser_url.is_some();

    // One flag line. The standing instruction that used to follow it (about
    // 330 bytes, byte-identical every turn) is `AMBIENT_CONTEXT_GUIDE`, in the
    // cached prefix.
    parts.push(format!(
        "ACTIVITY: current={is_fresh} terminal={has_terminal} browser={has_browser}"
    ));

    // <live_state>
    let mut live_lines = Vec::new();
    if let Some(ref pid) = ls.active_project_id {
        live_lines.push(format!(
            "PROJECT: {}",
            pid.strip_prefix("project:").unwrap_or(pid)
        ));
    }
    if let Some(ref cwd) = ls.last_terminal_cwd {
        live_lines.push(format!("TERMINAL_CWD: {}", cwd));
    }
    if let Some(ref cmd) = ls.last_terminal_command {
        live_lines.push(format!("TERMINAL_LAST_COMMAND: {}", cmd));
    }
    if let Some(ref url) = ls.last_browser_url {
        live_lines.push(format!("BROWSER_URL: {}", url));
    }
    if ls.events_in_last_5_minutes > 0 {
        live_lines.push(format!("EVENTS_LAST_5MIN: {}", ls.events_in_last_5_minutes));
    }
    if !live_lines.is_empty() {
        parts.push(format!(
            "<live_state>\n{}\n</live_state>",
            live_lines.join("\n")
        ));
    }

    // <recent_activity>
    let activity = recent_activity_lines(&digest.recent_events);
    if !activity.is_empty() {
        parts.push(format!(
            "<recent_activity>\n{}\n</recent_activity>",
            activity.join("\n")
        ));
    }

    // <recognized_memories>
    if !digest.probed_memories.is_empty() {
        let mut lines =
            vec!["The following memories from your past activity may be relevant:".to_string()];
        for mem in &digest.probed_memories {
            let wing_str = mem.wing.as_deref().unwrap_or("general");
            lines.push(format!(
                "- \"{}\" (relevance: {:.2}, wing: {})",
                one_line(&mem.content).chars().take(160).collect::<String>(),
                mem.relevance,
                wing_str
            ));
        }
        parts.push(format!(
            "<recognized_memories>\n{}\n</recognized_memories>",
            lines.join("\n")
        ));
    }

    // <relevant_memories>
    if !digest.recalled_memories.is_empty() {
        let mut lines = vec!["Recalled memories relevant to this query:".to_string()];
        for mem in &digest.recalled_memories {
            lines.push(format!(
                "- [{}] \"{}\" (score: {:.2})",
                mem.layer.as_str(),
                one_line(&mem.content).chars().take(160).collect::<String>(),
                mem.signal_score
            ));
        }
        parts.push(format!(
            "<relevant_memories>\n{}\n</relevant_memories>",
            lines.join("\n")
        ));
    }

    // The first element is always the preamble — only emit if there's
    // at least one data section beyond it.
    if parts.len() <= 1 {
        return String::new();
    }

    format!(
        "<ambient_context>\n{}\n</ambient_context>",
        parts.join("\n\n")
    )
}

/// One human-readable line per event for the `<recent_activity>` digest the
/// agent sees every turn. Every variant MUST render a real sentence — the
/// match is deliberately exhaustive (no `_` arm), so adding an event type
/// without deciding its summary is a compile error, and the
/// `every_event_type_renders_a_human_summary` test rejects Debug-formatted
/// arm bodies. Style: short, no trailing period (matches the digest lines).
fn render_event_summary(event: &ActivityEvent) -> String {
    match event.event_type {
        ActivityEventType::FileEdited => {
            let path = event
                .payload
                .get("file_path")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let lines = event
                .payload
                .get("lines_changed")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            format!("Edited file {} ({} lines)", path, lines)
        }
        ActivityEventType::TerminalCommandStarted => {
            let cmd = event
                .payload
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Ran '{}'", cmd)
        }
        ActivityEventType::TerminalCommandCompleted => {
            let cmd = event
                .payload
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let exit = event
                .payload
                .get("exit_code")
                .and_then(|v| v.as_i64())
                .unwrap_or(-1);
            let dur = event
                .payload
                .get("duration_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            format!("Ran '{}' — exit {}, took {}ms", cmd, exit, dur)
        }
        ActivityEventType::BrowserNavigated => {
            let url = event
                .payload
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Navigated to {}", url)
        }
        ActivityEventType::ProjectSelected => {
            let name = event
                .payload
                .get("project_name")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Started working in project {}", name)
        }
        ActivityEventType::ChatTurnStarted => "Chat turn started".to_string(),
        ActivityEventType::ChatTurnCompleted => {
            let dur = event
                .payload
                .get("duration_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            format!("Chat turn completed ({}ms)", dur)
        }
        ActivityEventType::AutomationJobStarted => {
            let name = event
                .payload
                .get("job_name")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Automation '{}' started", name)
        }
        ActivityEventType::AutomationJobCompleted => {
            let name = event
                .payload
                .get("job_name")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Automation '{}' completed", name)
        }
        ActivityEventType::AutomationJobFailed => {
            let name = event
                .payload
                .get("job_name")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Automation '{}' failed", name)
        }
        ActivityEventType::TerminalProcessExited => {
            match event.payload.get("exit_code").and_then(|v| v.as_i64()) {
                Some(code) => format!("A terminal process exited (code {})", code),
                None => "A terminal process exited".to_string(),
            }
        }
        ActivityEventType::BrowserFormSubmitted => {
            let url = event
                .payload
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Submitted a form on {}", url)
        }
        ActivityEventType::BrowserSessionStarted => "Opened a browser session".to_string(),
        ActivityEventType::BrowserSessionEnded => "Closed a browser session".to_string(),
        ActivityEventType::TerminalSessionStarted => "Opened a terminal session".to_string(),
        ActivityEventType::TerminalSessionEnded => "Closed a terminal session".to_string(),
        ActivityEventType::ProjectOpened => {
            let name = event
                .payload
                .get("project_name")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Opened project {}", name)
        }
        ActivityEventType::FileOpened => {
            let path = event
                .payload
                .get("path")
                .and_then(|v| v.as_str())
                .or_else(|| event.payload.get("file_path").and_then(|v| v.as_str()))
                .unwrap_or("?");
            format!("Opened file {}", path)
        }
        ActivityEventType::SkillExecuted => {
            let name = event
                .payload
                .get("skill_name")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            match event.payload.get("status").and_then(|v| v.as_str()) {
                Some(status) => format!("Ran skill '{}' ({})", name, status),
                None => format!("Ran skill '{}'", name),
            }
        }
        ActivityEventType::IntegrationTokenRefreshed => {
            let provider = event
                .payload
                .get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Refreshed the {} integration token", provider)
        }
        ActivityEventType::AgentContextProbed => "Agent probed ambient context".to_string(),
        ActivityEventType::StarterRecipeUpgraded => {
            let starter = event
                .payload
                .get("starter_id")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Upgraded starter automation '{}'", starter)
        }
        ActivityEventType::GoalEscalated => {
            let title = event
                .payload
                .get("goal_title")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let model = event
                .payload
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("a stronger model");
            format!("Goal '{}' escalated to {}", title, model)
        }
        ActivityEventType::PersonaConfigured => {
            match event.payload.get("persona_name").and_then(|v| v.as_str()) {
                Some(name) => format!("Configured agent identity (persona '{}')", name),
                None => "Configured agent identity in Settings".to_string(),
            }
        }
        ActivityEventType::DecisionResolved => {
            let resolution = event
                .payload
                .get("resolution")
                .and_then(|v| v.as_str())
                .unwrap_or("resolved");
            match event.payload.get("headline").and_then(|v| v.as_str()) {
                Some(headline) => format!("Resolved decision '{}' ({})", headline, resolution),
                None => format!("Resolved a Decision Inbox item ({})", resolution),
            }
        }
        ActivityEventType::DevicesPaired => {
            match event.payload.get("device_name").and_then(|v| v.as_str()) {
                Some(name) => format!("Paired device '{}' to this hub", name),
                None => "Paired a device to this hub".to_string(),
            }
        }
        ActivityEventType::PairingLinkCopied => "Copied a device-pairing link".to_string(),
        ActivityEventType::WebSearchPerformed => {
            let query = event
                .payload
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            format!("Searched the web for '{}'", query)
        }
        ActivityEventType::DictationCompleted => "Dictated a message by voice".to_string(),
        ActivityEventType::WorldViewOpened => "Opened the World view".to_string(),
        ActivityEventType::InboxOpened => "Opened the Inbox".to_string(),
        ActivityEventType::GrowOpened => "Opened the Grow tab".to_string(),
        ActivityEventType::FinanceOpened => "Opened the Finance tab".to_string(),
        ActivityEventType::BrainOpened => "Opened the Brain view".to_string(),
    }
}

// Brain-dependent tests have been moved to crates/permagent-brain-tests/
// to avoid V8 libc++abi symbol collision on Linux. See issue #190.
// `render_event_summary` is pure (no Brain), so its guard lives here.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::activity::SourceSurface;

    /// Every variant the activity bus can carry. The exhaustive match in
    /// `render_event_summary` makes forgetting an arm a compile error; keep
    /// this list in step when that match forces you to add one, so the
    /// no-Debug guard below covers the new variant too.
    fn all_event_types() -> Vec<ActivityEventType> {
        use ActivityEventType::*;
        vec![
            ChatTurnStarted,
            ChatTurnCompleted,
            BrowserNavigated,
            BrowserFormSubmitted,
            BrowserSessionStarted,
            BrowserSessionEnded,
            TerminalCommandStarted,
            TerminalCommandCompleted,
            TerminalSessionStarted,
            TerminalSessionEnded,
            TerminalProcessExited,
            ProjectSelected,
            ProjectOpened,
            FileOpened,
            FileEdited,
            SkillExecuted,
            IntegrationTokenRefreshed,
            AgentContextProbed,
            AutomationJobStarted,
            AutomationJobCompleted,
            AutomationJobFailed,
            StarterRecipeUpgraded,
            GoalEscalated,
            PersonaConfigured,
            DecisionResolved,
            DevicesPaired,
            PairingLinkCopied,
            WebSearchPerformed,
            DictationCompleted,
            WorldViewOpened,
            InboxOpened,
            GrowOpened,
            FinanceOpened,
            BrainOpened,
        ]
    }

    /// The 4th-consumer honesty guard (#763 follow-up): the agent's ambient
    /// `<recent_activity>` digest must never show a raw Debug enum name like
    /// `PersonaConfigured` — every event renders as a human sentence, even
    /// with an empty payload (the fallback branches).
    #[test]
    fn every_event_type_renders_a_human_summary() {
        for event_type in all_event_types() {
            let debug_name = format!("{:?}", event_type);
            let event = ActivityEvent::new(event_type, SourceSurface::Agent, serde_json::json!({}));
            let summary = render_event_summary(&event);
            assert!(
                !summary.is_empty(),
                "{debug_name} must render a non-empty summary"
            );
            assert!(
                !summary.contains(&debug_name),
                "{debug_name} leaked its Debug enum name into the agent digest: {summary:?}"
            );
        }
    }

    /// Spot-check that the new arms actually use their payload fields (not just
    /// static strings), mirroring the ingestion render text.
    #[test]
    fn new_event_summaries_use_payload_fields() {
        let search = ActivityEvent::new(
            ActivityEventType::WebSearchPerformed,
            SourceSurface::Agent,
            serde_json::json!({ "query": "rust async traits", "backend": "venice" }),
        );
        assert_eq!(
            render_event_summary(&search),
            "Searched the web for 'rust async traits'"
        );

        let persona = ActivityEvent::new(
            ActivityEventType::PersonaConfigured,
            SourceSurface::Settings,
            serde_json::json!({ "persona_name": "Henry" }),
        );
        assert_eq!(
            render_event_summary(&persona),
            "Configured agent identity (persona 'Henry')"
        );

        let decision = ActivityEvent::new(
            ActivityEventType::DecisionResolved,
            SourceSurface::Dashboard,
            serde_json::json!({ "resolution": "approved", "headline": "Rotate API keys" }),
        );
        assert_eq!(
            render_event_summary(&decision),
            "Resolved decision 'Rotate API keys' (approved)"
        );

        // The pairing pair: completion is a real claim, the link copy is not.
        let paired = ActivityEvent::new(
            ActivityEventType::DevicesPaired,
            SourceSurface::Settings,
            serde_json::json!({}),
        );
        assert_eq!(render_event_summary(&paired), "Paired a device to this hub");
        let copied = ActivityEvent::new(
            ActivityEventType::PairingLinkCopied,
            SourceSurface::Settings,
            serde_json::json!({}),
        );
        assert_eq!(
            render_event_summary(&copied),
            "Copied a device-pairing link"
        );
    }

    fn digest_with(events: Vec<ActivityEvent>) -> Digest {
        Digest {
            live_state: LiveState {
                active_project_id: None,
                active_session_id: None,
                last_browser_url: None,
                last_terminal_command: Some("cargo test".to_string()),
                last_terminal_cwd: Some("/tmp/x".to_string()),
                events_in_last_5_minutes: events.len(),
            },
            recent_events: events,
            probed_memories: Vec::new(),
            recalled_memories: Vec::new(),
        }
    }

    fn chat_turn(kind: ActivityEventType) -> ActivityEvent {
        ActivityEvent::new(kind, SourceSurface::Agent, serde_json::json!({}))
    }

    /// The standing instruction is byte-identical every turn, so it must not
    /// ride in the per-turn block (CHATFIX T5).
    #[test]
    fn fixed_prose_never_rides_in_the_ambient_block_20261020() {
        let block = render_ambient_context(&digest_with(vec![chat_turn(
            ActivityEventType::ChatTurnStarted,
        )]));
        assert!(!block.contains("You HAVE real-time access"));
        assert!(!block.contains("I can't see your terminal"));
        assert!(!block.contains("LIVE_ACTIVITY_AVAILABLE"));
        // The facts are still there, on one flag line.
        assert!(block.contains("ACTIVITY: current=true terminal=true browser=false"));
        assert!(block.contains("TERMINAL_LAST_COMMAND: cargo test"));
        // The instruction lives in a constant the prefix renders.
        assert!(AMBIENT_CONTEXT_GUIDE.contains("you HAVE real-time access"));
        assert!(AMBIENT_CONTEXT_GUIDE.contains("I can't see your terminal"));
    }

    #[test]
    fn recent_activity_drops_chat_turns_dedupes_by_type_and_caps_lines_20261020() {
        let completed = |ms: u64| {
            ActivityEvent::new(
                ActivityEventType::ChatTurnCompleted,
                SourceSurface::Chat,
                serde_json::json!({ "duration_ms": ms }),
            )
        };
        let mut events = Vec::new();
        // Oldest first. Real traffic alternates started / completed(Nms)
        // around the work, and every completion has a different duration.
        for i in 0..4 {
            events.push(chat_turn(ActivityEventType::ChatTurnStarted));
            events.push(completed(900 + i));
        }
        for i in 0..7 {
            events.push(ActivityEvent::new(
                ActivityEventType::TerminalCommandStarted,
                SourceSurface::Terminal,
                serde_json::json!({ "command": format!("cmd{i}") }),
            ));
            events.push(chat_turn(ActivityEventType::ChatTurnStarted));
            events.push(completed(1000 + i));
        }
        events.push(ActivityEvent::new(
            ActivityEventType::FileOpened,
            SourceSurface::FileViewer,
            serde_json::json!({ "path": "a.rs" }),
        ));
        let lines = recent_activity_lines(&events);
        assert!(!lines.iter().any(|l| l.contains("Chat turn")), "{lines:?}");
        // Newest first; the commands separated by chat turns are one run.
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].ends_with("Opened file a.rs"), "{lines:?}");
        assert!(lines[1].ends_with("Ran 'cmd6' (x7)"), "{lines:?}");

        // Alternating event types are not collapsed, and the cap holds.
        let mut mixed = Vec::new();
        for i in 0..5 {
            mixed.push(ActivityEvent::new(
                ActivityEventType::TerminalCommandStarted,
                SourceSurface::Terminal,
                serde_json::json!({ "command": format!("c{i}") }),
            ));
            mixed.push(ActivityEvent::new(
                ActivityEventType::FileOpened,
                SourceSurface::FileViewer,
                serde_json::json!({ "path": format!("f{i}") }),
            ));
        }
        assert_eq!(
            recent_activity_lines(&mixed).len(),
            MAX_RECENT_ACTIVITY_LINES
        );
    }

    #[test]
    fn recent_activity_lines_are_one_line_at_most_eighty_chars_and_keep_the_run_count_20261020() {
        let long = "p".repeat(300);
        let cmd = |c: &str| {
            ActivityEvent::new(
                ActivityEventType::TerminalCommandStarted,
                SourceSurface::Terminal,
                serde_json::json!({ "command": c }),
            )
        };
        let lines = recent_activity_lines(&[cmd(&long), cmd(&format!("{long}\nsecond line"))]);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].chars().count(), MAX_RECENT_ACTIVITY_LINE_CHARS);
        assert!(lines[0].ends_with("… (x2)"), "{lines:?}");
        assert!(!lines[0].contains('\n'));
    }
}
