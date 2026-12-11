//! Lane Q4 (user run 2026-09-29, UTM task): what the terminal shows while the
//! coordinator's reply is suspended on the workers it dispatched.
//!
//! From 13:03:09 to 13:08:55 the coordinator waited on its worker — correctly,
//! at no provider cost — and the suspension yielded nothing to the terminal.
//! The pinned status row kept the last tool's name,
//! `orchestrator__goal_status (…s · turn …s · …)`, and from the first minute on
//! added "no output for Ns — Ctrl+C to interrupt". The user cancelled.
//!
//! Now, while the coordinator is suspended ([`orchestrator::coordinator_waiting_since`]),
//! the CLI reads what the host already records
//! ([`orchestrator::dispatched_worker_activity`]: the goal card, the worker's
//! messages and spend, the environment's ready marker — no provider call) at
//! most every [`WAIT_STATUS_REFRESH`], and shows it:
//! - interactive, pinned composer: one status row, redrawn in place;
//! - headless (or no composer): one line per goal state change, nothing else.

use permagent::agents::platform_extensions::orchestrator::{self, DispatchedWorkerActivity};
use permagent::goal_state::GoalState;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How often the waiting status re-reads the host's records. Each read is a
/// few SQLite queries per dispatched goal and no provider call; the session
/// loop ticks every 80 ms, and reading on every tick would put a query storm
/// on the database for a line that only changes when a worker takes a turn
/// (several seconds apart in the run above).
pub const WAIT_STATUS_REFRESH: Duration = Duration::from_secs(5);

/// Longest goal title the pinned row quotes: the row must never wrap.
const TITLE_CHARS: usize = 40;

/// What the session loop should do with the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitUpdate {
    /// Replace the pinned status row with this.
    Pinned(String),
    /// The wait ended: drop the pinned row.
    Clear,
    /// Print these lines (headless: one per goal state change).
    Lines(Vec<String>),
}

/// What [`WaitStatusReporter::on_tick`] asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickAction {
    Nothing,
    /// Read the records now; the coordinator has waited this long.
    Read {
        waited: Duration,
    },
    Clear,
}

/// Rate limit and change detection for the waiting status. Pure.
#[derive(Debug)]
pub struct WaitStatusReporter {
    pinned: bool,
    waiting: bool,
    last_read: Option<Instant>,
    /// Lines mode: the state each goal was last reported in.
    reported: BTreeMap<String, String>,
}

impl WaitStatusReporter {
    /// `pinned`: an interactive composer owns a status row to redraw.
    pub fn new(pinned: bool) -> Self {
        Self {
            pinned,
            waiting: false,
            last_read: None,
            reported: BTreeMap::new(),
        }
    }

    /// Called on every idle tick with when the current wait began (`None`:
    /// not waiting). Reads at once when a wait starts, then at most once per
    /// [`WAIT_STATUS_REFRESH`].
    pub fn on_tick(&mut self, now: Instant, waiting_since: Option<Instant>) -> TickAction {
        let Some(since) = waiting_since else {
            if std::mem::take(&mut self.waiting) {
                self.last_read = None;
                if self.pinned {
                    return TickAction::Clear;
                }
            }
            return TickAction::Nothing;
        };
        self.waiting = true;
        if self
            .last_read
            .is_some_and(|at| now.saturating_duration_since(at) < WAIT_STATUS_REFRESH)
        {
            return TickAction::Nothing;
        }
        self.last_read = Some(now);
        TickAction::Read {
            waited: now.saturating_duration_since(since),
        }
    }

    /// What to show for a read's result.
    pub fn observe(
        &mut self,
        waited: Duration,
        activity: &[DispatchedWorkerActivity],
    ) -> Option<WaitUpdate> {
        if self.pinned {
            return Some(WaitUpdate::Pinned(pinned_status(waited, activity)));
        }
        let mut lines = Vec::new();
        for goal in activity {
            let key = state_key(goal);
            if self.reported.get(&goal.card_id) != Some(&key) {
                self.reported.insert(goal.card_id.clone(), key);
                lines.push(state_change_line(goal));
            }
        }
        (!lines.is_empty()).then_some(WaitUpdate::Lines(lines))
    }
}

/// One idle tick: ask the reporter, read the records when it says so.
/// Best-effort — an unreadable database shows nothing new.
pub async fn poll(
    reporter: &mut WaitStatusReporter,
    session_manager: &permagent::session::SessionManager,
    coordinator_session_id: &str,
) -> Option<WaitUpdate> {
    let since = orchestrator::coordinator_waiting_since(coordinator_session_id);
    match reporter.on_tick(Instant::now(), since) {
        TickAction::Nothing => None,
        TickAction::Clear => Some(WaitUpdate::Clear),
        TickAction::Read { waited } => {
            let pool = session_manager.pool_clone().await.ok()?;
            let activity =
                match orchestrator::dispatched_worker_activity(&pool, coordinator_session_id).await
                {
                    Ok(activity) => activity,
                    Err(error) => {
                        tracing::debug!(%error, "waiting status: could not read the workers");
                        return None;
                    }
                };
            reporter.observe(waited, &activity)
        }
    }
}

/// `45s`, `5m12s`, `1h03m`.
pub fn format_elapsed(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// `$0.0032` / `$0.41`: sub-cent amounts keep four decimals, as the turn's own
/// cost slot does.
fn format_spend(usd: f64) -> String {
    if usd > 0.0 && usd < 0.01 {
        format!("${usd:.4}")
    } else {
        format!("${usd:.2}")
    }
}

fn clip(text: &str, chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > chars {
        let head: String = flat.chars().take(chars).collect();
        format!("{head}…")
    } else {
        flat
    }
}

fn state_words(state: GoalState) -> String {
    state.binding().replace('_', " ")
}

/// One goal's detail for the pinned row, most useful first.
fn goal_detail(goal: &DispatchedWorkerActivity) -> String {
    let name = if goal.title.trim().is_empty() {
        goal.card_id.clone()
    } else {
        format!("\u{201c}{}\u{201d}", clip(&goal.title, TITLE_CHARS))
    };
    let mut parts = vec![match goal.elapsed_secs {
        Some(secs) => format!(
            "{name} {} {}",
            state_words(goal.state),
            format_elapsed(Duration::from_secs(secs))
        ),
        None => format!("{name} {}", state_words(goal.state)),
    }];
    if goal.state == GoalState::InProgress {
        parts.push(format!("turn {}", goal.turns));
        parts.push(
            goal.last_action
                .clone()
                .unwrap_or_else(|| "starting".to_string()),
        );
        if let Some(files) = goal.files_edited {
            parts.push(format!(
                "{files} file{} edited",
                if files == 1 { "" } else { "s" }
            ));
        }
        if let Some(usd) = goal.spend_usd {
            parts.push(format_spend(usd));
        }
        if let Some(environment) = goal.environment {
            parts.push(format!("env {environment}"));
        }
    }
    parts.join(" \u{b7} ")
}

/// The pinned row: how long the coordinator has waited, then the first
/// running goal in detail, then how many more there are. Pure.
pub fn pinned_status(waited: Duration, activity: &[DispatchedWorkerActivity]) -> String {
    let running: Vec<&DispatchedWorkerActivity> = activity
        .iter()
        .filter(|goal| goal.state == GoalState::InProgress)
        .collect();
    let header = format!(
        "Waiting on {} worker{} ({}, no provider calls)",
        running.len(),
        if running.len() == 1 { "" } else { "s" },
        format_elapsed(waited)
    );
    match running.split_first() {
        Some((first, rest)) => {
            let mut line = format!("{header} \u{b7} {}", goal_detail(first));
            if !rest.is_empty() {
                line.push_str(&format!(" \u{b7} +{} more", rest.len()));
            }
            line
        }
        None => format!("{header} \u{b7} none running"),
    }
}

fn state_key(goal: &DispatchedWorkerActivity) -> String {
    format!(
        "{}|{}",
        goal.state.binding(),
        goal.environment.unwrap_or("-")
    )
}

/// A headless line for one goal's state change. Pure.
pub fn state_change_line(goal: &DispatchedWorkerActivity) -> String {
    let mut line = format!("goal {}", goal.card_id);
    if let Some(worker) = goal.worker_session_id.as_deref() {
        line.push_str(&format!(" (worker {worker})"));
    }
    line.push_str(&format!(": {}", goal.state.binding()));
    if let Some(environment) = goal.environment {
        line.push_str(&format!(" \u{b7} environment {environment}"));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::agents::platform_extensions::orchestrator::describe_worker_action;

    fn worker(action: String) -> DispatchedWorkerActivity {
        DispatchedWorkerActivity {
            card_id: "01a0ed42-ded4-7661-ac8d-17074d0e0439".to_string(),
            title: "Implement UTM instrumentation for session analytics".to_string(),
            state: GoalState::InProgress,
            worker_session_id: Some("20260929_7".to_string()),
            elapsed_secs: Some(346),
            turns: 58,
            last_action: Some(action),
            files_edited: Some(1),
            spend_usd: Some(0.1234),
            environment: Some("failed"),
        }
    }

    #[test]
    fn lane_q4_status_line_for_a_reading_worker() {
        let action = describe_worker_action(
            "read",
            Some(&serde_json::json!({"path": "src/lib/analytics.ts", "start_line": 1})),
        );
        let line = pinned_status(Duration::from_secs(300), &[worker(action)]);
        assert!(
            line.starts_with("Waiting on 1 worker (5m00s, no provider calls)"),
            "{line}"
        );
        assert!(line.contains("in progress 5m46s"), "{line}");
        assert!(line.contains("turn 58"), "{line}");
        assert!(line.contains("reading src/lib/analytics.ts"), "{line}");
        assert!(line.contains("1 file edited"), "{line}");
        assert!(line.contains("$0.12"), "{line}");
        assert!(line.contains("env failed"), "{line}");
    }

    #[test]
    fn lane_q4_status_line_for_an_editing_worker() {
        let action = describe_worker_action(
            "write",
            Some(&serde_json::json!({"path": "src/lib/utm.ts", "content": "export const X = 1;"})),
        );
        let line = pinned_status(Duration::from_secs(12), &[worker(action)]);
        assert!(line.contains("editing src/lib/utm.ts"), "{line}");
        assert!(!line.contains("export const"), "no file content: {line}");
    }

    #[test]
    fn lane_q4_status_line_for_a_worker_running_tests() {
        let action = describe_worker_action(
            "shell",
            Some(&serde_json::json!({"command": "npx vitest run src/lib/utm.test.ts"})),
        );
        let mut second = worker(describe_worker_action(
            "search",
            Some(&serde_json::json!({"pattern": "utmSource"})),
        ));
        second.card_id = "other".to_string();
        let line = pinned_status(Duration::from_secs(61), &[worker(action), second]);
        assert!(line.starts_with("Waiting on 2 workers (1m01s"), "{line}");
        assert!(
            line.contains("running tests (npx vitest run src/lib/utm.test.ts)"),
            "{line}"
        );
        assert!(line.ends_with("+1 more"), "{line}");
    }

    /// Reads at once when a wait begins, then at most every refresh; the
    /// pinned row is cleared once when the wait ends.
    #[test]
    fn lane_q4_status_reads_are_rate_limited() {
        let mut reporter = WaitStatusReporter::new(true);
        let start = Instant::now();
        assert_eq!(reporter.on_tick(start, None), TickAction::Nothing);
        assert_eq!(
            reporter.on_tick(start, Some(start)),
            TickAction::Read {
                waited: Duration::ZERO
            }
        );
        for ms in [80u64, 1_000, 4_900] {
            assert_eq!(
                reporter.on_tick(start + Duration::from_millis(ms), Some(start)),
                TickAction::Nothing,
                "{ms}ms"
            );
        }
        assert_eq!(
            reporter.on_tick(start + WAIT_STATUS_REFRESH, Some(start)),
            TickAction::Read {
                waited: WAIT_STATUS_REFRESH
            }
        );
        let end = start + Duration::from_secs(7);
        assert_eq!(reporter.on_tick(end, None), TickAction::Clear);
        assert_eq!(reporter.on_tick(end, None), TickAction::Nothing);
        // A new wait reads at once.
        assert!(matches!(
            reporter.on_tick(end, Some(end)),
            TickAction::Read { .. }
        ));
    }

    /// Headless: one line per goal state change, nothing for a worker that
    /// merely took another turn, and never a pinned row.
    #[test]
    fn lane_q4_headless_prints_only_state_changes() {
        let mut reporter = WaitStatusReporter::new(false);
        let mut goal = worker("reading a.ts".to_string());
        goal.environment = Some("installing");
        let first = reporter.observe(Duration::from_secs(1), std::slice::from_ref(&goal));
        assert_eq!(
            first,
            Some(WaitUpdate::Lines(vec![
                "goal 01a0ed42-ded4-7661-ac8d-17074d0e0439 (worker 20260929_7): in_progress \
                 \u{b7} environment installing"
                    .to_string()
            ]))
        );
        goal.turns += 3;
        goal.last_action = Some("editing a.ts".to_string());
        assert_eq!(
            reporter.observe(Duration::from_secs(6), std::slice::from_ref(&goal)),
            None
        );
        goal.environment = Some("ready");
        let Some(WaitUpdate::Lines(lines)) =
            reporter.observe(Duration::from_secs(11), std::slice::from_ref(&goal))
        else {
            panic!("an environment change is a state change");
        };
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with("environment ready"), "{}", lines[0]);
        // A wait that ends prints nothing in headless mode.
        assert_eq!(reporter.on_tick(Instant::now(), None), TickAction::Nothing);
    }
}
