//! Aggregation: pass-rate, $/solved, and median $/task, with the awkward edge
//! cases (0 solved, all solved, unknown / estimated costs) handled explicitly.
//!
//! All functions here are pure over [`TaskResult`] slices — no I/O — and are the
//! most heavily tested part of the harness, since these numbers are the whole
//! point of the eval.

use crate::cost::CostReading;
use crate::harness_log::LogSignals;
use crate::oracle::OracleOutcome;
use std::collections::BTreeMap;

/// The outcome of running one task under one tier.
#[derive(Debug, Clone)]
pub struct TaskResult {
    pub task_id: String,
    pub category: String,
    /// Whether the oracle passed.
    pub solved: bool,
    /// Cost as read from the run's ledger.
    pub cost: CostReading,
    /// Wall-clock seconds the harness run took.
    pub duration_secs: f64,
    /// Native CLI-main-entry-to-post-drain timing, separate from external
    /// spawn-to-exit `duration_secs` (which includes OS startup and cleanup).
    /// First-tool is absent when no approved
    /// tool ran; all fields are absent without a valid structured sidecar.
    pub first_tool_ms: Option<u64>,
    pub native_wall_ms: Option<u64>,
    pub native_timing_phase: Option<String>,
    pub native_timing_root_session_id: Option<String>,
    pub native_other_session_first_tool_ms: BTreeMap<String, u64>,
    /// The harness process exit code (`None` = killed / timed out / spawn error).
    pub harness_exit: Option<i32>,
    /// Whether the harness run hit its wall-clock ceiling.
    pub harness_timed_out: bool,
    /// The oracle verdict.
    pub oracle: OracleOutcome,
    /// The oracle process exit code (`None` = killed / timed out / spawn
    /// error). Mirrors [`Self::harness_exit`].
    pub oracle_exit: Option<i32>,
    /// Whether the oracle run hit its wall-clock ceiling
    /// (`task.oracle_timeout_secs()`). Lane K7: when true, [`Self::oracle`]
    /// is always [`OracleOutcome::Errored`] regardless of
    /// [`Self::oracle_exit`] — a killed/SIGTERM'd oracle process did not
    /// produce a trustworthy verdict, even if it happened to exit with a
    /// pass- or fail-looking code during its grace window. See
    /// [`crate::oracle::outcome_from_run`].
    pub oracle_timed_out: bool,
    /// Wall-clock seconds the oracle process ran, regardless of outcome —
    /// distinguishes a slow-but-real grade from an instant spawn failure,
    /// and (paired with `oracle_timed_out`) shows how close a passing run
    /// came to its ceiling.
    pub oracle_secs: f64,
    /// Optional human note (e.g. an error explanation, or why a task was
    /// skipped for [`OracleOutcome::NotRun`]).
    pub note: Option<String>,
    /// Best-effort signals mined from the harness's captured log (tool calls,
    /// rate-limit events, turn-limit hit). Zeroed for a task that was never
    /// run.
    pub signals: LogSignals,
    /// G3: whether a `category: "selection"` fixture's declared
    /// `selection_check` was satisfied by this run's tool-call sequence.
    /// `None` for every non-selection fixture, AND for a selection fixture
    /// that never actually ran (e.g. a hard runner error before `signals`
    /// could be read) — never fabricated as `Some(false)` for a run this
    /// harness never observed. See [`crate::selection`] and
    /// [`dag_selection_pct`].
    pub selection_correct: Option<bool>,
    /// Lane R18c (A17 Q6): the specific [`crate::selection::SelectionCheck`]
    /// rule(s) this run violated, human-readable
    /// (`SelectionCheck::evaluate_detailed`'s failure list). Empty when
    /// `selection_correct` is `Some(true)` or `None`.
    pub selection_check_failures: Vec<String>,
    /// The SHA of the git commit the runner seeded the workspace with before
    /// invoking the harness (see [`crate::runner::seed_git_repo`]) — the
    /// baseline a dispatched worker's landing should fast-forward onto.
    /// `None` for a task that was never launched, or whose seeding failed
    /// before a commit could be made (reported as [`OracleOutcome::Errored`]
    /// instead).
    pub seed_commit: Option<String>,
    /// Lane K8: whether this task shipped a `seed/harness_state.json`
    /// (`crate::task::Task::seed_state_path`) that was applied to the run's
    /// isolated store before the harness started — see [`crate::seed_state`].
    /// `false` for the overwhelming majority of fixtures, which ship none.
    pub seeded_state: bool,
    /// The effective `PERMAGENT_HEADLESS_AUTOLAND` value the child actually
    /// received (Lane K3: the eval turns headless auto-land on explicitly,
    /// default off everywhere else — see `HARNESS_LOOP_LOG.md` "JESSE RULING").
    /// Read back from the assembled [`crate::invocation::Invocation`] AFTER an
    /// A/B arm's own override, so this reflects what was actually sent, not
    /// just the runner's default. `None` only if a task never reached the
    /// point where the runner sets it (i.e. it was never launched).
    pub headless_autoland: Option<String>,
    /// The effective `PERMAGENT_HEADLESS_DRAIN_SECS` value the child actually
    /// received, likewise read back post-arm-override. See
    /// [`Self::headless_autoland`].
    pub headless_drain_secs: Option<String>,
    /// Lane R17a (M17 readiness audit §6.1, gaps 1 & 4): which source
    /// supplied this task's RECEIPT CONTRACT v1 evidence in
    /// [`Self::signals`] — `"stdout"` when the captured log's own clean-exit
    /// print already had it, `"sidecar"` when at least one field had to be
    /// filled in from `PERMAGENT_RECEIPTS_SIDECAR` after a timeout/SIGKILL
    /// (see [`crate::harness_log::fill_receipts_from_sidecar`]), or `None`
    /// when neither source had any receipt evidence. Purely informational —
    /// deliberately NOT read by [`crate::qualification`]'s gate, which must
    /// keep treating the merged [`Self::signals`] as the one source of
    /// truth regardless of where each field came from.
    pub receipt_source: Option<String>,
    /// Lane K6 / K6-b: the resolved harness wall-clock ceiling THIS run
    /// actually used, seconds — a `--harness-timeout-secs` CLI override if
    /// given, else `max(the task's own `harness_timeout_secs:` in
    /// `task.yaml` (or [`crate::task::DEFAULT_HARNESS_TIMEOUT_SECS`]), the
    /// tier's own floor)` (see
    /// [`crate::task::TaskSpec::resolved_harness_timeout_secs`]). `None`
    /// only if the task never reached the point where the runner resolves
    /// it (i.e. it was never launched). Retained so latency evidence
    /// (`duration_secs`, `harness_timed_out`) can be read against the
    /// ceiling that actually produced it, rather than assumed from the
    /// task's static default.
    pub harness_timeout_secs: Option<u64>,
    /// Lane K10 (2026-09-14 M22 zai w1 defect): the matched
    /// [`crate::provider_unavailable`] marker when this task's oracle
    /// outcome was forced to [`OracleOutcome::Errored`] because the
    /// provider itself was billing/auth/quota unavailable — the harness
    /// never got a real chance to attempt the task. `None` for every
    /// ordinary run, including an unrelated hard error or a genuine
    /// oracle failure.
    pub provider_error: Option<String>,
    /// L2: the distinct `provider/model`s this run's cost ledger recorded;
    /// `None` when unknown. Cross-checked against
    /// `signals.role_models` ([`crate::harness_log::unattributed_models`]).
    pub ledger_models: Option<Vec<String>>,
    /// Provider wire provenance, captured before the scratch directory is removed.
    pub provenance: Option<crate::provenance::RunModelProvenance>,
    /// L1 (SWE-bench): whether the harness's best UNLANDED goal-branch
    /// candidate resolved the task when the landed diff did not. `None` when
    /// no candidate existed, was judged, or could be graded. `solved` keeps
    /// meaning "landed and resolved".
    pub candidate_resolved: Option<bool>,
    /// L1: which candidate was judged, `<branch>@<short sha>` (for a goal
    /// retried several times, the attempt's own `goal/<session>` branch).
    pub candidate_source: Option<String>,
    /// L1: the candidate's diff against the seed commit, in bytes.
    pub candidate_patch_bytes: Option<usize>,
    /// L1: why no candidate was judged, or why its judge gave no grade.
    pub candidate_note: Option<String>,
    /// b19 (sphinx-9320): how many stray processes the runner's post-task sweep
    /// killed — anything still running with this task's run directory in its
    /// command line or cwd after the harness and oracle had finished (a
    /// check's `pytest` outliving its `bash`, a daemon outliving `permagent
    /// run`). Nonzero means a process escaped the group kill and would have run
    /// on, unattended, against the disk.
    pub orphans_killed: u32,
    /// Lane N: worker attempts the run dispatched (every spawn, a best-of
    /// partner included), from the `acceptance` receipt's `attempts=` field.
    /// `None` for a build that does not print it; never fabricated as 1.
    pub attempts_dispatched: Option<u32>,
    /// Lane N: the selector rule(s) that broke a tie between candidates
    /// (`+`-joined), or `none`; `None` for a build that does not print it.
    pub selector: Option<String>,
    /// Lane N: the `PERMAGENT_BEST_OF` the run was given, from the receipt.
    /// `swe-summary` labels a run with `best_of >= 2` as pass@N.
    pub best_of: Option<u32>,
    /// Lane D (benchmark runs b28 2026-10-04 and b33 2026-10-06): why this
    /// task was recorded as an infrastructure error rather than graded — the
    /// local disk floor was not met within the wait budget, the disk filled
    /// under the run, or the harness child died within seconds with no model
    /// call (a `Failed to persist provider config` start-up failure). Such a
    /// task is recorded [`OracleOutcome::NotRun`], so it stays out of the
    /// pass-rate denominator and does not count against the model. `None`
    /// for every task the harness really attempted.
    pub infra_reason: Option<String>,
}

impl TaskResult {
    /// Convenience constructor used by the runner and tests.
    pub fn new(
        task_id: impl Into<String>,
        category: impl Into<String>,
        oracle: OracleOutcome,
        cost: CostReading,
    ) -> Self {
        Self {
            task_id: task_id.into(),
            category: category.into(),
            solved: oracle.solved(),
            cost,
            duration_secs: 0.0,
            first_tool_ms: None,
            native_wall_ms: None,
            native_timing_phase: None,
            native_timing_root_session_id: None,
            native_other_session_first_tool_ms: BTreeMap::new(),
            harness_exit: None,
            harness_timed_out: false,
            oracle,
            oracle_exit: None,
            oracle_timed_out: false,
            oracle_secs: 0.0,
            note: None,
            signals: LogSignals::default(),
            selection_correct: None,
            selection_check_failures: Vec::new(),
            seed_commit: None,
            seeded_state: false,
            headless_autoland: None,
            headless_drain_secs: None,
            receipt_source: None,
            harness_timeout_secs: None,
            provider_error: None,
            ledger_models: None,
            provenance: None,
            candidate_resolved: None,
            candidate_source: None,
            candidate_patch_bytes: None,
            candidate_note: None,
            orphans_killed: 0,
            attempts_dispatched: None,
            selector: None,
            best_of: None,
            infra_reason: None,
        }
    }

    /// Lane N: take the best-of fields from the `acceptance` receipt's suffix
    /// (`best_of=<N> attempts=<K> selector=<rule|none>`); all three stay `None`
    /// for a build that does not print it.
    pub fn record_best_of(&mut self, signals: &LogSignals) {
        self.attempts_dispatched = signals.best_of.as_ref().map(|b| b.attempts);
        self.selector = signals.best_of.as_ref().map(|b| b.selector.clone());
        self.best_of = signals.best_of.as_ref().map(|b| b.best_of);
    }

    /// L1: solved when landed, or else when an unlanded candidate resolved.
    pub fn resolved_including_candidate(&self) -> bool {
        self.solved || self.candidate_resolved == Some(true)
    }

    /// AR4: whether a goal's final attempt was dispatched to the escalation
    /// worker: the `role_models` receipt names one, or the end-of-run summary
    /// names an escalated attempt.
    pub fn worker_escalated(&self) -> bool {
        !self.signals.escalated_attempts.is_empty()
            || self
                .signals
                .role_models
                .as_ref()
                .is_some_and(|rm| !rm.worker_escalation.is_empty())
    }

    /// AR4: `None` when no attempt was escalated; else whether an escalated
    /// attempt produced the change the run reports: the summary says its tip
    /// is the goal's reported change, or the judged candidate's branch
    /// (`goal/<session>@<sha>`) is an escalated attempt's own.
    pub fn escalated_attempt_produced_change(&self) -> Option<bool> {
        if !self.worker_escalated() {
            return None;
        }
        let candidate = self.candidate_source.as_deref().unwrap_or("");
        Some(self.signals.escalated_attempts.iter().any(|a| {
            a.produced_reported_change
                || (!a.session_id.is_empty()
                    && candidate.starts_with(&format!("goal/{}@", a.session_id)))
        }))
    }

    /// L2: ledger models the `role_models` receipt does not attribute.
    pub fn unattributed_models(&self) -> Vec<String> {
        crate::harness_log::unattributed_models(
            self.signals.role_models.as_ref(),
            self.ledger_models.as_deref(),
        )
    }
}

/// Aggregated metrics for one tier's run over the task set.
#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    /// Every task in the set, including any [`OracleOutcome::NotRun`] ones.
    pub total: usize,
    /// Tasks the harness really attempted: `total - not_run -
    /// provider_refused`.
    pub attempted: usize,
    /// Tasks whose provider refused every call for billing or authentication
    /// ([`OracleOutcome::ProviderRefused`]); excluded from the pass-rate
    /// denominator and reported in their own column.
    pub provider_refused: usize,
    /// Tasks skipped because a `--budget-usd` cap was exceeded before they
    /// could launch (see [`OracleOutcome::NotRun`]).
    pub not_run: usize,
    pub solved: usize,
    /// Fraction solved in `[0, 1]`, over ATTEMPTED tasks only (0.0 when none
    /// were attempted). A not-run task is excluded from both halves of the
    /// ratio, so a budget stop never drags pass-rate down.
    pub pass_rate: f64,
    /// Sum of known per-task costs, or `None` if no task had a known cost.
    pub total_cost_usd: Option<f64>,
    /// True if at least one task's cost was unknown (so totals are a lower bound).
    pub any_cost_unknown: bool,
    /// True if any task's cost was flagged estimated (a further under-count).
    pub any_estimated: bool,
    /// Total known cost divided by number solved — the headline "$/solved".
    /// `None` when nothing was solved, or when no cost is known.
    pub dollars_per_solved: Option<f64>,
    /// Median of the known per-task costs. `None` when no cost is known.
    pub median_cost_per_task: Option<f64>,
    /// Median wall-clock seconds across attempted tasks. `None` when none
    /// were attempted.
    pub median_duration_secs: Option<f64>,
    /// Sum of `signals.tool_calls` across every result.
    pub total_tool_calls: usize,
    /// Sum of `signals.rate_limit_events` across every result.
    pub total_rate_limit_events: usize,
    /// Aggregate cache-hit rate: total cache-read tokens over total input
    /// tokens, summed across every task with known token figures. `None`
    /// when no task has known token data. See
    /// [`CostReading::cache_hit_rate`](crate::cost::CostReading::cache_hit_rate)
    /// for the single-task version and its "inclusive input" caveat.
    pub cache_hit_rate: Option<f64>,
    /// G3: correct tool/DAG selections over attempted `category: "selection"`
    /// fixtures, `[0,1]`. `None` when this task set attempted zero selection
    /// fixtures — never fabricated as `0.0` (which would read as "every
    /// selection failed") or `1.0` (which would read as "graduated") for a
    /// role/tier that was never measured. See [`dag_selection_pct`].
    pub dag_selection_pct: Option<f64>,
    /// K18 (`## A45 design` Q3): sum of [`CostReading::coordinator_usd`]
    /// across every task with a known reading — the coordinator's own
    /// spend. `None` when no task carries role/provider ledger data (e.g.
    /// a pre-K18 ledger schema), never conflated with `Some(0.0)`.
    pub coordinator_usd: Option<f64>,
    /// K18: sum of [`CostReading::worker_usd`] across every task with a
    /// known reading — dispatched-worker spend. `None` under the same
    /// condition as [`Self::coordinator_usd`].
    pub worker_usd: Option<f64>,
    /// K18: sum of [`CostReading::worker_offset_usd`] across every task —
    /// the total USD a local worker tier is measured to have "offset" by
    /// running on `$0` Ollama instead of the MECHANICAL pack's cloud rung.
    /// `None` when no task had any local-worker tokens to offset.
    pub worker_offset_usd: Option<f64>,
}

/// Tasks the harness really attempted — everything except
/// [`OracleOutcome::NotRun`] and [`OracleOutcome::ProviderRefused`]. The
/// denominator for [`pass_rate`].
pub fn attempted_count(results: &[TaskResult]) -> usize {
    results.iter().filter(|r| r.oracle.attempted()).count()
}

/// Fraction of ATTEMPTED tasks solved, in `[0, 1]` (0.0 if none were
/// attempted). [`OracleOutcome::NotRun`] tasks are excluded from both the
/// numerator and the denominator — a budget stop must never look like a run
/// of failures.
pub fn pass_rate(results: &[TaskResult]) -> f64 {
    let attempted = attempted_count(results);
    if attempted == 0 {
        return 0.0;
    }
    let solved = results.iter().filter(|r| r.solved).count();
    solved as f64 / attempted as f64
}

/// Median wall-clock seconds across attempted tasks (excludes
/// [`OracleOutcome::NotRun`], which never ran). `None` when none were
/// attempted.
pub fn median_duration_secs(results: &[TaskResult]) -> Option<f64> {
    let mut ds: Vec<f64> = results
        .iter()
        .filter(|r| r.oracle.attempted())
        .map(|r| r.duration_secs)
        .collect();
    if ds.is_empty() {
        return None;
    }
    ds.sort_by(f64::total_cmp);
    let n = ds.len();
    let mid = n / 2;
    if n % 2 == 1 {
        Some(ds[mid])
    } else {
        Some((ds[mid - 1] + ds[mid]) / 2.0)
    }
}

/// Sum of `signals.tool_calls` across every result (not-run tasks contribute 0).
pub fn total_tool_calls(results: &[TaskResult]) -> usize {
    results.iter().map(|r| r.signals.tool_calls).sum()
}

/// Sum of `signals.rate_limit_events` across every result.
pub fn total_rate_limit_events(results: &[TaskResult]) -> usize {
    results.iter().map(|r| r.signals.rate_limit_events).sum()
}

/// G3: correct tool/DAG selections over attempted selection fixtures,
/// `[0,1]`. Only results carrying `selection_correct = Some(_)` count toward
/// either half of the ratio — a task with no `selection_check` (ordinary
/// code-correctness fixtures) contributes to neither, so mixing selection
/// and non-selection fixtures in one run never dilutes this metric. `None`
/// when the denominator is zero (this run attempted no selection fixtures at
/// all) — the same "never fabricate from absence" discipline `pass_rate`
/// already follows for [`crate::oracle::OracleOutcome::NotRun`].
pub fn dag_selection_pct(results: &[TaskResult]) -> Option<f64> {
    let attempted = results
        .iter()
        .filter(|r| r.selection_correct.is_some())
        .count();
    if attempted == 0 {
        return None;
    }
    let correct = results
        .iter()
        .filter(|r| r.selection_correct == Some(true))
        .count();
    Some(correct as f64 / attempted as f64)
}

/// Aggregate cache-hit rate across every task with known token figures: total
/// cache-read tokens over total input tokens. `None` when no task carries
/// known token data.
pub fn cache_hit_rate(results: &[TaskResult]) -> Option<f64> {
    let mut total_input: i64 = 0;
    let mut total_cache_read: i64 = 0;
    let mut any_known = false;
    for r in results {
        if let Some(input) = r.cost.input_tokens {
            total_input += input;
            total_cache_read += r.cost.cache_read_tokens.unwrap_or(0);
            any_known = true;
        }
    }
    if !any_known || total_input <= 0 {
        return None;
    }
    Some(total_cache_read as f64 / total_input as f64)
}

/// K18 (`## A45 design` Q3): sum a per-task `Option<f64>` cost field
/// (`coordinator_usd`, `worker_usd`, or `worker_offset_usd`) across every
/// result, the same "`None` only when *no* task had a known value" rule
/// [`total_cost`] uses — mirrored here as a small generic helper so the
/// three role/offset totals don't hand-roll the accumulator three times.
fn sum_known_role_cost(
    results: &[TaskResult],
    field: impl Fn(&CostReading) -> Option<f64>,
) -> Option<f64> {
    let mut sum = 0.0;
    let mut any_known = false;
    for r in results {
        if let Some(v) = field(&r.cost) {
            sum += v;
            any_known = true;
        }
    }
    any_known.then_some(sum)
}

/// K18: total coordinator spend across every task. See
/// [`Aggregate::coordinator_usd`].
pub fn coordinator_usd(results: &[TaskResult]) -> Option<f64> {
    sum_known_role_cost(results, |c| c.coordinator_usd)
}

/// K18: total dispatched-worker spend across every task. See
/// [`Aggregate::worker_usd`].
pub fn worker_usd(results: &[TaskResult]) -> Option<f64> {
    sum_known_role_cost(results, |c| c.worker_usd)
}

/// K18: total local-worker "offset" across every task. See
/// [`Aggregate::worker_offset_usd`].
pub fn worker_offset_usd(results: &[TaskResult]) -> Option<f64> {
    sum_known_role_cost(results, |c| c.worker_offset_usd)
}

/// Sum of the known per-task costs. Returns `(total, any_unknown, any_estimated)`
/// where `total` is `None` only when *no* task had a known cost.
pub fn total_cost(results: &[TaskResult]) -> (Option<f64>, bool, bool) {
    let mut sum = 0.0;
    let mut any_known = false;
    let mut any_unknown = false;
    let mut any_estimated = false;
    for r in results {
        match r.cost.usd {
            Some(u) => {
                sum += u;
                any_known = true;
            }
            None => any_unknown = true,
        }
        if r.cost.estimated {
            any_estimated = true;
        }
    }
    (any_known.then_some(sum), any_unknown, any_estimated)
}

/// The headline cost-efficiency metric: total known spend per solved task. `None`
/// when nothing was solved or no cost is known. Note the numerator is spend over
/// *all* tasks, so failed attempts are amortised into the price of a solve.
pub fn dollars_per_solved(results: &[TaskResult]) -> Option<f64> {
    let solved = results.iter().filter(|r| r.solved).count();
    if solved == 0 {
        return None;
    }
    let (total, _, _) = total_cost(results);
    total.map(|t| t / solved as f64)
}

/// Median of the known per-task costs (`None` when none are known). For an even
/// count it is the mean of the two middle values.
pub fn median_cost_per_task(results: &[TaskResult]) -> Option<f64> {
    let mut costs: Vec<f64> = results.iter().filter_map(|r| r.cost.usd).collect();
    if costs.is_empty() {
        return None;
    }
    costs.sort_by(f64::total_cmp);
    let n = costs.len();
    let mid = n / 2;
    if n % 2 == 1 {
        Some(costs[mid])
    } else {
        Some((costs[mid - 1] + costs[mid]) / 2.0)
    }
}

/// Compute the full [`Aggregate`] for a tier's results.
pub fn aggregate(results: &[TaskResult]) -> Aggregate {
    let (total_cost_usd, any_cost_unknown, any_estimated) = total_cost(results);
    let not_run = results
        .iter()
        .filter(|r| r.oracle == OracleOutcome::NotRun)
        .count();
    let provider_refused = results
        .iter()
        .filter(|r| r.oracle == OracleOutcome::ProviderRefused)
        .count();
    Aggregate {
        total: results.len(),
        attempted: results.len() - not_run - provider_refused,
        provider_refused,
        not_run,
        solved: results.iter().filter(|r| r.solved).count(),
        pass_rate: pass_rate(results),
        total_cost_usd,
        any_cost_unknown,
        any_estimated,
        dollars_per_solved: dollars_per_solved(results),
        median_cost_per_task: median_cost_per_task(results),
        median_duration_secs: median_duration_secs(results),
        total_tool_calls: total_tool_calls(results),
        total_rate_limit_events: total_rate_limit_events(results),
        cache_hit_rate: cache_hit_rate(results),
        dag_selection_pct: dag_selection_pct(results),
        coordinator_usd: coordinator_usd(results),
        worker_usd: worker_usd(results),
        worker_offset_usd: worker_offset_usd(results),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lane N: a result carries the best-of fields the `acceptance` receipt's
    /// suffix printed, and stays unlabelled (all `None`) for a build that does
    /// not print it.
    #[test]
    fn n3_a_result_carries_attempts_dispatched_and_the_selector() {
        let mut result = TaskResult::new(
            "t",
            "swe-bench",
            OracleOutcome::Pass,
            CostReading::known(0.1, false, 1),
        );
        result.record_best_of(&crate::harness_log::scan(
            "receipt acceptance mode=filters pass=0 unverified=2 fail=0 best_of=2 attempts=2 \
             selector=agreement",
        ));
        assert_eq!(result.attempts_dispatched, Some(2));
        assert_eq!(result.selector.as_deref(), Some("agreement"));
        assert_eq!(result.best_of, Some(2));
        result.record_best_of(&crate::harness_log::scan(
            "receipt acceptance mode=filters pass=0 unverified=2 fail=0",
        ));
        assert_eq!(result.attempts_dispatched, None);
        assert_eq!(result.selector, None);
        assert_eq!(result.best_of, None);
    }

    fn res(id: &str, solved: bool, cost: Option<f64>) -> TaskResult {
        let oracle = if solved {
            OracleOutcome::Pass
        } else {
            OracleOutcome::Fail
        };
        let cost = match cost {
            Some(u) => CostReading::known(u, false, 1),
            None => CostReading::unknown(),
        };
        TaskResult::new(id, "classic", oracle, cost)
    }

    #[test]
    fn pass_rate_basics() {
        assert_eq!(pass_rate(&[]), 0.0);
        let all = vec![res("a", true, Some(1.0)), res("b", true, Some(1.0))];
        assert_eq!(pass_rate(&all), 1.0);
        let none = vec![res("a", false, Some(1.0)), res("b", false, Some(1.0))];
        assert_eq!(pass_rate(&none), 0.0);
        let mixed = vec![
            res("a", true, Some(1.0)),
            res("b", false, Some(1.0)),
            res("c", true, Some(1.0)),
            res("d", false, Some(1.0)),
        ];
        assert_eq!(pass_rate(&mixed), 0.5);
    }

    #[test]
    fn dollars_per_solved_zero_solved_is_none() {
        let r = vec![res("a", false, Some(1.0)), res("b", false, Some(2.0))];
        assert_eq!(dollars_per_solved(&r), None);
    }

    #[test]
    fn dollars_per_solved_amortises_failures() {
        // total spend 3.0 across 2 solves => 1.5 per solve, even though one task failed.
        let r = vec![
            res("a", true, Some(1.0)),
            res("b", true, Some(1.0)),
            res("c", false, Some(1.0)),
        ];
        assert_eq!(dollars_per_solved(&r), Some(1.5));
    }

    #[test]
    fn dollars_per_solved_all_solved() {
        let r = vec![res("a", true, Some(2.0)), res("b", true, Some(4.0))];
        assert_eq!(dollars_per_solved(&r), Some(3.0));
    }

    #[test]
    fn median_odd_even_and_single() {
        assert_eq!(
            median_cost_per_task(&[res("a", true, Some(5.0))]),
            Some(5.0)
        );
        let odd = vec![
            res("a", true, Some(3.0)),
            res("b", true, Some(1.0)),
            res("c", true, Some(2.0)),
        ];
        assert_eq!(median_cost_per_task(&odd), Some(2.0));
        let even = vec![
            res("a", true, Some(1.0)),
            res("b", true, Some(2.0)),
            res("c", true, Some(3.0)),
            res("d", true, Some(4.0)),
        ];
        assert_eq!(median_cost_per_task(&even), Some(2.5));
    }

    #[test]
    fn median_and_total_none_when_all_costs_unknown() {
        let r = vec![res("a", true, None), res("b", false, None)];
        assert_eq!(median_cost_per_task(&r), None);
        let (total, any_unknown, _) = total_cost(&r);
        assert_eq!(total, None);
        assert!(any_unknown);
    }

    #[test]
    fn total_cost_sums_known_and_flags_unknown() {
        let r = vec![
            res("a", true, Some(1.0)),
            res("b", true, None),
            res("c", true, Some(0.5)),
        ];
        let (total, any_unknown, _) = total_cost(&r);
        assert_eq!(total, Some(1.5));
        assert!(any_unknown);
    }

    #[test]
    fn total_cost_all_free_is_some_zero() {
        let r = vec![res("a", true, Some(0.0)), res("b", true, Some(0.0))];
        let (total, any_unknown, _) = total_cost(&r);
        assert_eq!(total, Some(0.0));
        assert!(!any_unknown);
    }

    #[test]
    fn aggregate_end_to_end_mixed() {
        let r = vec![
            res("a", true, Some(0.10)),
            res("b", false, Some(0.20)),
            res("c", true, Some(0.30)),
        ];
        let agg = aggregate(&r);
        assert_eq!(agg.total, 3);
        assert_eq!(agg.solved, 2);
        assert!((agg.pass_rate - 2.0 / 3.0).abs() < 1e-12);
        assert!((agg.total_cost_usd.unwrap() - 0.60).abs() < 1e-12);
        assert!((agg.dollars_per_solved.unwrap() - 0.30).abs() < 1e-12);
        assert_eq!(agg.median_cost_per_task, Some(0.20));
        assert!(!agg.any_cost_unknown);
    }

    #[test]
    fn aggregate_zero_solved_leaves_dollars_per_solved_none() {
        let r = vec![res("a", false, Some(0.10)), res("b", false, Some(0.20))];
        let agg = aggregate(&r);
        assert_eq!(agg.solved, 0);
        assert_eq!(agg.pass_rate, 0.0);
        assert_eq!(agg.dollars_per_solved, None);
        assert!((agg.total_cost_usd.unwrap() - 0.30).abs() < 1e-12);
    }

    #[test]
    fn aggregate_estimated_flag_propagates() {
        let mut t = res("a", true, Some(0.0));
        t.cost = CostReading::known(0.0, true, 2);
        let agg = aggregate(&[t]);
        assert!(agg.any_estimated);
    }

    fn not_run(id: &str) -> TaskResult {
        TaskResult::new(id, "classic", OracleOutcome::NotRun, CostReading::unknown())
    }

    /// W4: a provider-refused task is outside the pass-rate denominator and is
    /// counted in its own field; it is not a fail and not a not-run.
    #[test]
    fn w4_provider_refused_is_excluded_from_the_denominator_and_counted_apart() {
        let refused = TaskResult::new(
            "r",
            "classic",
            OracleOutcome::ProviderRefused,
            CostReading::unknown(),
        );
        let r = vec![
            res("a", true, Some(1.0)),
            res("b", false, Some(1.0)),
            refused.clone(),
            refused,
            not_run("n"),
        ];
        let agg = aggregate(&r);
        assert_eq!(agg.total, 5);
        assert_eq!(agg.attempted, 2);
        assert_eq!(agg.provider_refused, 2);
        assert_eq!(agg.not_run, 1);
        assert!((agg.pass_rate - 0.5).abs() < 1e-12);
        assert!(!OracleOutcome::ProviderRefused.solved());
        assert_eq!(OracleOutcome::ProviderRefused.label(), "provider_refused");
    }

    #[test]
    fn pass_rate_excludes_not_run_tasks_from_both_halves_of_the_ratio() {
        // 1 solved, 1 failed, 2 not-run => pass-rate is 1/2 (attempted only),
        // NOT 1/4 (which would let a budget stop look like a run of failures).
        let r = vec![
            res("a", true, Some(1.0)),
            res("b", false, Some(1.0)),
            not_run("c"),
            not_run("d"),
        ];
        assert_eq!(pass_rate(&r), 0.5);
        assert_eq!(attempted_count(&r), 2);
    }

    #[test]
    fn pass_rate_is_zero_when_every_task_is_not_run() {
        let r = vec![not_run("a"), not_run("b")];
        assert_eq!(pass_rate(&r), 0.0);
        assert_eq!(attempted_count(&r), 0);
    }

    #[test]
    fn aggregate_reports_attempted_and_not_run_counts() {
        let r = vec![res("a", true, Some(1.0)), not_run("b"), not_run("c")];
        let agg = aggregate(&r);
        assert_eq!(agg.total, 3);
        assert_eq!(agg.not_run, 2);
        assert_eq!(agg.attempted, 1);
        assert_eq!(agg.solved, 1);
        assert_eq!(agg.pass_rate, 1.0);
    }

    #[test]
    fn median_duration_excludes_not_run_and_handles_odd_even() {
        let mut a = res("a", true, Some(1.0));
        a.duration_secs = 10.0;
        let mut b = res("b", true, Some(1.0));
        b.duration_secs = 20.0;
        let mut c = res("c", true, Some(1.0));
        c.duration_secs = 30.0;
        let skipped = not_run("d"); // duration_secs defaults to 0.0, must be excluded

        assert_eq!(
            median_duration_secs(&[a.clone(), b.clone(), c.clone(), skipped]),
            Some(20.0)
        );
        assert_eq!(median_duration_secs(&[a, b]), Some(15.0));
        assert_eq!(median_duration_secs(&[]), None);
        assert_eq!(median_duration_secs(&[not_run("only")]), None);
    }

    #[test]
    fn total_tool_calls_and_rate_limit_events_sum_across_results() {
        let mut a = res("a", true, Some(1.0));
        a.signals.tool_calls = 3;
        a.signals.rate_limit_events = 1;
        let mut b = res("b", true, Some(1.0));
        b.signals.tool_calls = 5;
        b.signals.rate_limit_events = 0;
        let r = vec![a, b, not_run("c")];
        assert_eq!(total_tool_calls(&r), 8);
        assert_eq!(total_rate_limit_events(&r), 1);
    }

    #[test]
    fn cache_hit_rate_aggregates_across_tasks_with_known_tokens() {
        let mut a = res("a", true, Some(1.0));
        a.cost =
            CostReading::known_with_tokens(1.0, false, 1, Some(1000), Some(100), Some(400), None);
        let mut b = res("b", true, Some(1.0));
        b.cost =
            CostReading::known_with_tokens(1.0, false, 1, Some(500), Some(50), Some(100), None);
        let r = vec![a, b];
        // (400 + 100) / (1000 + 500) = 500/1500
        assert!((cache_hit_rate(&r).unwrap() - 500.0 / 1500.0).abs() < 1e-12);
    }

    #[test]
    fn cache_hit_rate_is_none_when_no_task_has_known_tokens() {
        let r = vec![res("a", true, Some(1.0)), res("b", false, None)];
        assert_eq!(cache_hit_rate(&r), None);
    }

    // ── G3: dag_selection_pct ────────────────────────────────────────────

    #[test]
    fn dag_selection_pct_is_none_when_no_task_carries_a_selection_verdict() {
        let r = vec![res("a", true, Some(1.0)), res("b", false, Some(1.0))];
        assert_eq!(dag_selection_pct(&r), None);
        assert_eq!(aggregate(&r).dag_selection_pct, None);
    }

    #[test]
    fn dag_selection_pct_counts_only_evaluated_selection_fixtures() {
        let mut a = res("a", true, Some(1.0));
        a.selection_correct = Some(true);
        let mut b = res("b", true, Some(1.0));
        b.selection_correct = Some(false);
        let mut c = res("c", true, Some(1.0));
        c.selection_correct = Some(true);
        // Ordinary (non-selection) fixture: must not dilute the ratio.
        let d = res("d", true, Some(1.0));
        let r = vec![a, b, c, d];
        // 2 correct of 3 EVALUATED (d is excluded, not a zero).
        assert!((dag_selection_pct(&r).unwrap() - 2.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn dag_selection_pct_excludes_not_run_tasks() {
        let mut a = res("a", true, Some(1.0));
        a.selection_correct = Some(true);
        let r = vec![a, not_run("b")];
        assert_eq!(dag_selection_pct(&r), Some(1.0));
    }

    #[test]
    fn dag_selection_pct_all_wrong_is_zero_not_none() {
        let mut a = res("a", false, Some(1.0));
        a.selection_correct = Some(false);
        assert_eq!(dag_selection_pct(&[a]), Some(0.0));
    }

    // ── K18: per-role, per-provider cost accounting ─────────────────────────

    #[test]
    fn role_cost_totals_are_none_when_no_task_carries_role_data() {
        let r = vec![res("a", true, Some(1.0)), res("b", false, Some(2.0))];
        assert_eq!(coordinator_usd(&r), None);
        assert_eq!(worker_usd(&r), None);
        assert_eq!(worker_offset_usd(&r), None);
        let agg = aggregate(&r);
        assert_eq!(agg.coordinator_usd, None);
        assert_eq!(agg.worker_usd, None);
        assert_eq!(agg.worker_offset_usd, None);
    }

    #[test]
    fn role_cost_totals_sum_known_values_across_tasks() {
        let mut a = res("a", true, Some(1.0));
        a.cost.coordinator_usd = Some(0.05);
        a.cost.worker_usd = Some(0.01);
        a.cost.worker_offset_usd = Some(0.002);

        let mut b = res("b", true, Some(0.5));
        b.cost.coordinator_usd = Some(0.03);
        b.cost.worker_usd = Some(0.02);
        b.cost.worker_offset_usd = Some(0.004);

        // A third task with no role data at all must not turn the totals
        // into `None` — only ALL-unknown does that.
        let c = res("c", false, Some(0.1));

        let r = vec![a, b, c];
        assert!((coordinator_usd(&r).unwrap() - 0.08).abs() < 1e-12);
        assert!((worker_usd(&r).unwrap() - 0.03).abs() < 1e-12);
        assert!((worker_offset_usd(&r).unwrap() - 0.006).abs() < 1e-12);

        let agg = aggregate(&r);
        assert!((agg.coordinator_usd.unwrap() - 0.08).abs() < 1e-12);
        assert!((agg.worker_usd.unwrap() - 0.03).abs() < 1e-12);
        assert!((agg.worker_offset_usd.unwrap() - 0.006).abs() < 1e-12);
    }

    #[test]
    fn role_cost_totals_over_empty_results_are_none() {
        assert_eq!(coordinator_usd(&[]), None);
        assert_eq!(worker_usd(&[]), None);
        assert_eq!(worker_offset_usd(&[]), None);
    }
}
