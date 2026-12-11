//! Per-turn and total cost lines for a headless `permagent run`.
//!
//! 2026-11-06 (docs/qa/flow-tests-2026-11-06/area-3-build-harness.md, B6): a
//! headless run printed no cost at all. The `Cost: … this turn · … session`
//! line lives only in the interactive loop (`display_context_usage`), so the
//! recipe's promised "per-turn cost reporting in the terminal" never
//! appeared, and a run that dispatched workers gave no figure for them. This
//! reporter reads the same `cost_ledger` the interactive line's rollups are
//! written from (one row per provider call, coordinator plus every
//! descendant session: workers, reviewers, retries) and prints:
//!
//! - one compact line per ledger row as it lands, and
//! - one total line after the goal drain, right before the receipts.
//!
//! Both go to stderr and use a `cost ` prefix no `permagent-eval` log parser
//! matches; the `receipt …` lines on stdout are untouched.

use permagent::session::{RunCostRow, SessionManager};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Running sums over every row printed so far.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct CostTotals {
    pub calls: u64,
    pub coordinator_calls: u64,
    pub coordinator_usd: f64,
    pub delegated_calls: u64,
    pub delegated_usd: f64,
    pub retries: u64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub output_tokens: i64,
    pub any_estimated: bool,
}

impl CostTotals {
    fn total_usd(&self) -> f64 {
        self.coordinator_usd + self.delegated_usd
    }

    fn add(&mut self, row: &RunCostRow, is_coordinator: bool) {
        self.calls += 1;
        if is_coordinator {
            self.coordinator_calls += 1;
            self.coordinator_usd += row.cost_usd;
        } else {
            self.delegated_calls += 1;
            self.delegated_usd += row.cost_usd;
        }
        if row.is_retry {
            self.retries += 1;
        }
        self.input_tokens += row.input_tokens;
        self.cached_tokens += row.cache_read_tokens;
        self.output_tokens += row.output_tokens;
        self.any_estimated |= row.is_estimated;
    }
}

#[derive(Debug, Default)]
struct State {
    last_seq: i64,
    totals: CostTotals,
}

/// Money the way the interactive cost line shows it: a zero-cost call that
/// used tokens is a local/free model, not a metered call that was free; an
/// estimated figure is marked as one (a worst-case rate, not a fact).
fn money(usd: f64, tokens: i64, estimated: bool) -> String {
    if usd == 0.0 && tokens > 0 {
        "$0.00 (local)".to_string()
    } else if estimated {
        format!("~${usd:.4} (est)")
    } else {
        format!("${usd:.4}")
    }
}

/// `cost turn 3 coordinator deepseek/deepseek-chat in=14385 cached=12000 out=48 $0.0012`
pub(crate) fn format_turn_line(turn: u64, row: &RunCostRow, is_coordinator: bool) -> String {
    let model = match (row.provider.as_deref(), row.model.as_deref()) {
        (Some(p), Some(m)) => format!("{p}/{m}"),
        (None, Some(m)) => m.to_string(),
        (Some(p), None) => format!("{p}/unknown"),
        (None, None) => "unknown".to_string(),
    };
    let role = if is_coordinator {
        "coordinator"
    } else {
        "delegated"
    };
    let retry = if row.is_retry { " retry" } else { "" };
    let tokens = row.input_tokens + row.cache_read_tokens + row.output_tokens;
    format!(
        "cost turn {turn} {role}{retry} {model} in={} cached={} out={} {}",
        row.input_tokens,
        row.cache_read_tokens,
        row.output_tokens,
        money(row.cost_usd, tokens, row.is_estimated)
    )
}

/// `cost total $0.0456 · 12 calls (coordinator 5 $0.0100, delegated 7 $0.0356) · retries 1 · in=… cached=… out=…`
pub(crate) fn format_total_line(t: &CostTotals) -> String {
    let tokens = t.input_tokens + t.cached_tokens + t.output_tokens;
    let est = t.any_estimated;
    format!(
        "cost total {} · {} calls (coordinator {} {}, delegated {} {}) · retries {} · in={} cached={} out={}",
        money(t.total_usd(), tokens, est),
        t.calls,
        t.coordinator_calls,
        money(t.coordinator_usd, tokens, est),
        t.delegated_calls,
        money(t.delegated_usd, tokens, est),
        t.retries,
        t.input_tokens,
        t.cached_tokens,
        t.output_tokens,
    )
}

/// Streams this run's ledger rows to stderr while the run is live. Dropping
/// it stops the poller; [`Self::finish`] also prints the rows still unseen
/// and the total line.
pub(crate) struct HeadlessCostReporter {
    manager: Arc<SessionManager>,
    root_session_id: String,
    state: Arc<Mutex<State>>,
    poller: Option<tokio::task::JoinHandle<()>>,
}

/// The state a reporter starts from: past the newest ledger row already
/// written, so only this run's calls are printed and totalled.
///
/// 2026-11-06 (B2 repair, flow-tests area 3 B6): starting at seq 0 made a
/// resumed run (`permagent run --resume <id>`, or any headless run on an
/// existing session id) print every row that session tree had ever written as
/// `cost turn N` lines and add earlier runs' spend into this run's total.
async fn baseline_state(manager: &SessionManager) -> anyhow::Result<State> {
    Ok(State {
        last_seq: manager.cost_ledger_max_seq().await?,
        totals: CostTotals::default(),
    })
}

impl HeadlessCostReporter {
    /// `None` when the ledger baseline cannot be read: no cost lines beats a
    /// total that may include earlier runs' spend, and cost display must never
    /// fail a run.
    pub(crate) async fn start(
        manager: Arc<SessionManager>,
        root_session_id: String,
    ) -> Option<Self> {
        let state = match baseline_state(&manager).await {
            Ok(state) => Arc::new(Mutex::new(state)),
            Err(error) => {
                tracing::debug!(%error, "headless cost reporter: ledger baseline read failed");
                return None;
            }
        };
        let poller = {
            let manager = manager.clone();
            let root = root_session_id.clone();
            let state = state.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(POLL_INTERVAL).await;
                    for line in flush(&manager, &root, &state).await {
                        eprintln!("{line}");
                    }
                }
            })
        };
        Some(Self {
            manager,
            root_session_id,
            state,
            poller: Some(poller),
        })
    }

    /// Stop polling, print any rows not yet shown, then the total line.
    pub(crate) async fn finish(mut self) {
        if let Some(poller) = self.poller.take() {
            poller.abort();
        }
        for line in flush(&self.manager, &self.root_session_id, &self.state).await {
            eprintln!("{line}");
        }
        let totals = self.state.lock().await.totals.clone();
        eprintln!("{}", format_total_line(&totals));
    }
}

impl Drop for HeadlessCostReporter {
    fn drop(&mut self) {
        if let Some(poller) = self.poller.take() {
            poller.abort();
        }
    }
}

/// Read rows appended since the last flush, fold them into the totals, and
/// return their lines. Best-effort: a ledger read error prints nothing this
/// round (cost display must never fail a run) and is retried next round.
async fn flush(manager: &SessionManager, root: &str, state: &Mutex<State>) -> Vec<String> {
    // Held across the read so the poller and `finish` never print a row twice.
    let mut state = state.lock().await;
    let rows = match manager.run_cost_rows_after(root, state.last_seq).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::debug!(%error, "headless cost reporter: ledger read failed");
            return Vec::new();
        }
    };
    let mut lines = Vec::with_capacity(rows.len());
    for row in rows {
        let is_coordinator = row.session_id == root;
        state.last_seq = row.seq;
        state.totals.add(&row, is_coordinator);
        lines.push(format_turn_line(state.totals.calls, &row, is_coordinator));
    }
    lines
}

/// Headless cost lines show unless `GOOSE_CLI_SHOW_COST=false`, and only in
/// text output: `json`/`stream-json` consumers get their own structured
/// output and must not see extra lines.
pub(crate) fn headless_cost_enabled(explicit_override: Option<bool>, output_format: &str) -> bool {
    output_format == "text" && explicit_override.unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cost: f64, retry: bool, estimated: bool) -> RunCostRow {
        RunCostRow {
            seq: 1,
            session_id: "s".into(),
            provider: Some("deepseek".into()),
            model: Some("deepseek-chat".into()),
            input_tokens: 2000,
            cache_read_tokens: 12000,
            output_tokens: 48,
            cost_usd: cost,
            is_estimated: estimated,
            is_retry: retry,
        }
    }

    #[test]
    fn turn_line_names_model_tokens_and_money() {
        assert_eq!(
            format_turn_line(3, &row(0.0012, false, false), true),
            "cost turn 3 coordinator deepseek/deepseek-chat in=2000 cached=12000 out=48 $0.0012"
        );
        assert_eq!(
            format_turn_line(4, &row(0.5, true, true), false),
            "cost turn 4 delegated retry deepseek/deepseek-chat in=2000 cached=12000 out=48 ~$0.5000 (est)"
        );
        assert!(format_turn_line(1, &row(0.0, false, false), true).ends_with("$0.00 (local)"));
    }

    #[test]
    fn totals_split_coordinator_delegated_and_count_retries() {
        let mut t = CostTotals::default();
        t.add(&row(0.01, false, false), true);
        t.add(&row(0.02, false, false), false);
        t.add(&row(0.03, true, false), false);
        assert_eq!(t.calls, 3);
        assert_eq!(
            (t.coordinator_calls, t.delegated_calls, t.retries),
            (1, 2, 1)
        );
        assert!((t.total_usd() - 0.06).abs() < 1e-12);
        assert_eq!(
            format_total_line(&t),
            "cost total $0.0600 · 3 calls (coordinator 1 $0.0100, delegated 2 $0.0500) · retries 1 · in=6000 cached=36000 out=144"
        );
    }

    #[test]
    fn empty_run_prints_an_honest_zero_total() {
        assert_eq!(
            format_total_line(&CostTotals::default()),
            "cost total $0.0000 · 0 calls (coordinator 0 $0.0000, delegated 0 $0.0000) · retries 0 · in=0 cached=0 out=0"
        );
    }

    #[test]
    fn enabled_by_default_in_text_only() {
        assert!(headless_cost_enabled(None, "text"));
        assert!(!headless_cost_enabled(Some(false), "text"));
        assert!(!headless_cost_enabled(None, "json"));
        assert!(!headless_cost_enabled(Some(true), "stream-json"));
    }

    #[tokio::test]
    async fn flush_prints_each_ledger_row_once_with_running_turn_numbers() {
        use permagent::config::GooseMode;
        use permagent::session::{CostLedgerRow, CostTier, SessionType};
        let dir = tempfile::TempDir::new().unwrap();
        let manager = Arc::new(SessionManager::new(dir.path().to_path_buf()));
        let root = manager
            .create_session(
                dir.path().to_path_buf(),
                "root".into(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let worker = manager
            .create_session_with_parent(
                Some(&root.id),
                dir.path().to_path_buf(),
                "worker".into(),
                SessionType::SubAgent,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let append = |call_id: &'static str, session_id: String, cost: f64| {
            let manager = manager.clone();
            async move {
                manager
                    .append_cost_ledger(&CostLedgerRow {
                        call_id: call_id.into(),
                        ts: chrono::Utc::now().to_rfc3339(),
                        session_id,
                        parent_session_id: None,
                        task_id: None,
                        goal_id: None,
                        goal_attempt_id: None,
                        subagent_id: None,
                        provider: Some("deepseek".into()),
                        model: Some("deepseek-chat".into()),
                        cost_tier: CostTier::PaidApi,
                        is_headless: true,
                        input_tokens: 100,
                        output_tokens: 10,
                        cache_read_tokens: 50,
                        cache_write_tokens: 0,
                        input_cost: cost,
                        output_cost: 0.0,
                        cache_read_cost: 0.0,
                        cache_write_cost: 0.0,
                        cost_usd: cost,
                        cache_savings_usd: 0.0,
                        is_estimated: false,
                        provenance: Default::default(),
                        outcome: Default::default(),
                    })
                    .await
                    .unwrap()
            }
        };
        // 2026-11-06 (B2 repair): a row an earlier run wrote on this tree
        // (resume) is before the baseline: neither printed nor counted.
        append("c0", root.id.clone(), 5.0).await;
        let state = Mutex::new(baseline_state(&manager).await.unwrap());
        assert!(flush(&manager, &root.id, &state).await.is_empty());
        append("c1", root.id.clone(), 0.01).await;
        let first = flush(&manager, &root.id, &state).await;
        assert_eq!(first.len(), 1);
        assert!(first[0].starts_with("cost turn 1 coordinator "));
        append("w1", worker.id.clone(), 0.02).await;
        let second = flush(&manager, &root.id, &state).await;
        assert_eq!(second.len(), 1);
        assert!(second[0].starts_with("cost turn 2 delegated "));
        assert!(flush(&manager, &root.id, &state).await.is_empty());
        let totals = state.lock().await.totals.clone();
        assert!((totals.total_usd() - 0.03).abs() < 1e-12);
        assert_eq!((totals.coordinator_calls, totals.delegated_calls), (1, 1));
    }
}
