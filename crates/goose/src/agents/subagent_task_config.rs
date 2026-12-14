use crate::agents::ExtensionConfig;
use crate::config::Config;
use crate::providers::base::Provider;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Default maximum number of turns for task execution.
///
/// For a dispatched goal worker (a [`TaskConfig::new`] with no explicit
/// [`TaskConfig::with_max_turns`]) this is the SOFT budget: reaching it ends
/// the run only when the worker is not making progress — see
/// [`DEFAULT_SUBAGENT_HARD_MAX_TURNS`]. `GOOSE_SUBAGENT_MAX_TURNS` overrides it
/// with the same meaning.
pub const DEFAULT_SUBAGENT_MAX_TURNS: usize = 25;

/// Default hard backstop for a dispatched goal worker's turns, overridable by
/// [`SUBAGENT_HARD_MAX_TURNS_KEY`] and never below the soft budget.
///
/// Evidence (2026-09-28): across 11 real worker attempts since 2026-09-01 the
/// first edit landed on turns 10–22, and every attempt that hit the flat
/// 25-turn cap had edits in progress (two lost them entirely). A turn at the
/// cap cost $0.006–0.014; a restart re-paid $0.13–0.17 of orientation.
/// Published harnesses bound a run by COST and keep a generous step backstop
/// (mini-SWE-agent: 250 steps / $3), and success for this model class levels
/// off around 30 steps. 60 leaves room past that knee while the per-block
/// progress check, not this number, is what stops a stuck worker; the money
/// side stays bounded by the task budget ceiling.
pub const DEFAULT_SUBAGENT_HARD_MAX_TURNS: usize = 60;

/// Config/env key for [`DEFAULT_SUBAGENT_HARD_MAX_TURNS`].
pub const SUBAGENT_HARD_MAX_TURNS_KEY: &str = "GOOSE_SUBAGENT_HARD_MAX_TURNS";

/// Config/env key for [`DEFAULT_SUBAGENT_MAX_TURNS`].
pub const SUBAGENT_MAX_TURNS_KEY: &str = "GOOSE_SUBAGENT_MAX_TURNS";

/// `(soft, hard)`: the hard backstop is clamped up to the soft budget, so a
/// misconfigured backstop can only remove the extension, never cut a worker
/// off before its soft budget.
pub fn resolve_turn_budget(soft: usize, hard: usize) -> (usize, usize) {
    (soft, hard.max(soft))
}

/// The configured `(soft, hard)` turn budget for a dispatched goal worker.
pub fn configured_turn_budget() -> (usize, usize) {
    let config = Config::global();
    resolve_turn_budget(
        config
            .get_param::<usize>(SUBAGENT_MAX_TURNS_KEY)
            .unwrap_or(DEFAULT_SUBAGENT_MAX_TURNS),
        config
            .get_param::<usize>(SUBAGENT_HARD_MAX_TURNS_KEY)
            .unwrap_or(DEFAULT_SUBAGENT_HARD_MAX_TURNS),
    )
}

/// Configuration for task execution with all necessary dependencies
#[derive(Clone)]
pub struct TaskConfig {
    pub provider: Arc<dyn Provider>,
    pub parent_session_id: String,
    pub parent_working_dir: PathBuf,
    pub extensions: Vec<ExtensionConfig>,
    pub max_turns: Option<usize>,
    /// The hard backstop the run may be extended to past `max_turns` while it
    /// is making progress. `None`: `max_turns` is itself the hard limit — the
    /// case for every caller that set one explicitly (a delegate's
    /// `max_turns`, e.g. a reviewer given 3), exactly as before.
    pub hard_max_turns: Option<usize>,
}

impl fmt::Debug for TaskConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskConfig")
            .field("provider", &"<dyn Provider>")
            .field("parent_session_id", &self.parent_session_id)
            .field("parent_working_dir", &self.parent_working_dir)
            .field("max_turns", &self.max_turns)
            .field("hard_max_turns", &self.hard_max_turns)
            .field("extensions", &self.extensions)
            .finish()
    }
}

impl TaskConfig {
    pub fn new(
        provider: Arc<dyn Provider>,
        parent_session_id: &str,
        parent_working_dir: &Path,
        extensions: Vec<ExtensionConfig>,
    ) -> Self {
        let (soft, hard) = configured_turn_budget();
        Self {
            provider,
            parent_session_id: parent_session_id.to_owned(),
            parent_working_dir: parent_working_dir.to_owned(),
            extensions,
            max_turns: Some(soft),
            hard_max_turns: Some(hard),
        }
    }

    /// An explicit turn limit is a HARD limit: the progress-gated extension
    /// is dropped, because the caller asked for exactly this many turns.
    pub fn with_max_turns(mut self, max_turns: Option<usize>) -> Self {
        if let Some(turns) = max_turns {
            self.max_turns = Some(turns);
            self.hard_max_turns = None;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[test]
    fn hard_backstop_below_soft_is_clamped_up() {
        assert_eq!(resolve_turn_budget(25, 10), (25, 25));
        assert_eq!(resolve_turn_budget(25, 60), (25, 60));
    }

    #[test]
    #[serial]
    fn turn_budget_defaults_are_25_and_60() {
        std::env::remove_var(SUBAGENT_MAX_TURNS_KEY);
        std::env::remove_var(SUBAGENT_HARD_MAX_TURNS_KEY);
        assert_eq!(configured_turn_budget(), (25, 60));
    }

    #[test]
    #[serial]
    fn subagent_max_turns_env_still_sets_the_soft_budget() {
        std::env::set_var(SUBAGENT_MAX_TURNS_KEY, "30");
        std::env::remove_var(SUBAGENT_HARD_MAX_TURNS_KEY);
        let budget = configured_turn_budget();
        std::env::remove_var(SUBAGENT_MAX_TURNS_KEY);
        assert_eq!(budget, (30, 60));
    }

    #[test]
    #[serial]
    fn hard_backstop_env_below_soft_is_clamped_up() {
        std::env::set_var(SUBAGENT_MAX_TURNS_KEY, "40");
        std::env::set_var(SUBAGENT_HARD_MAX_TURNS_KEY, "20");
        let budget = configured_turn_budget();
        std::env::remove_var(SUBAGENT_MAX_TURNS_KEY);
        std::env::remove_var(SUBAGENT_HARD_MAX_TURNS_KEY);
        assert_eq!(budget, (40, 40));
    }
}
