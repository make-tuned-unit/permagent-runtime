//! `swe-rejudge` (L5): re-score kept SWE-bench run directories offline.
//!
//! A run kept with `run --keep` leaves `<runs>/<tier>-<task>-<nanos>-<n>/`
//! with the finished `workspace/` (and its goal branches), `logs/harness.log`,
//! the receipts sidecar `harness-receipts.txt`, and `data/` (the run's
//! isolated cost ledger). After a harness or judge fix, this re-runs the
//! judge — the landed diff plus the unlanded candidate
//! ([`crate::swebench::judge_workspace`]) — on each of them and rebuilds the
//! report rows from those files. It never invokes the harness or any model:
//! nothing here takes a [`crate::runner::HarnessRunner`], and the only remote
//! work is the judge's own container run, injected as `judge`.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cost::{CostReader, CostReading};
use crate::harness_log;
use crate::metrics::TaskResult;
use crate::oracle::OracleOutcome;
use crate::report::TierReport;
use crate::swebench::{JudgeOutcome, JudgeVerdict, SWE_CATEGORY};
use crate::task::Task;
use crate::tier::Tier;

/// One kept run directory, attributed to its tier and task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDirRef {
    pub tier: String,
    pub task_id: String,
    pub dir: PathBuf,
    /// The runner's stamp (`<nanos>` of `<tier>-<task>-<nanos>-<n>`).
    pub nanos: u128,
}

impl RunDirRef {
    pub fn workspace(&self) -> PathBuf {
        self.dir.join("workspace")
    }
}

/// Every kept run directory under `runs_dir` for one of `task_ids`, newest
/// per (tier, task), sorted by tier then task. The runner names them
/// `<tier>-<task>-<nanos>-<n>`; the task is the longest known id the name's
/// prefix ends with (so `x-roadmap` never claims a `y-skips-roadmap` run).
/// `tiers` filters when non-empty. Directories without a `workspace/.git`
/// are skipped (nothing to judge).
pub fn discover_run_dirs(
    runs_dir: &Path,
    task_ids: &[String],
    tiers: &[String],
) -> Result<Vec<RunDirRef>> {
    static RUN_DIR_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^(.+)-(\d+)-(\d+)$").expect("valid regex"));
    let mut best: BTreeMap<(String, String), RunDirRef> = BTreeMap::new();
    let entries =
        fs::read_dir(runs_dir).with_context(|| format!("reading {}", runs_dir.display()))?;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(caps) = RUN_DIR_RE.captures(name) else {
            continue;
        };
        let prefix = &caps[1];
        let Some(task_id) = task_ids
            .iter()
            .filter(|t| prefix.len() > t.len() + 1 && prefix.ends_with(&format!("-{t}")))
            .max_by_key(|t| t.len())
        else {
            continue;
        };
        let Some(tier) = prefix.strip_suffix(&format!("-{task_id}")) else {
            continue;
        };
        if !tiers.is_empty() && !tiers.iter().any(|t| t == tier) {
            continue;
        }
        if !entry.path().join("workspace").join(".git").exists() {
            continue;
        }
        let nanos: u128 = caps[2].parse().unwrap_or(0);
        let key = (tier.to_string(), task_id.clone());
        if best.get(&key).is_none_or(|b| nanos > b.nanos) {
            best.insert(
                key,
                RunDirRef {
                    tier: tier.to_string(),
                    task_id: task_id.clone(),
                    dir: entry.path(),
                    nanos,
                },
            );
        }
    }
    Ok(best.into_values().collect())
}

/// The prior report's tier entry named `tier`, if any.
fn prior_tier<'a>(
    prior: Option<&'a serde_json::Value>,
    tier: &str,
) -> Option<&'a serde_json::Value> {
    prior?
        .get("tiers")?
        .as_array()?
        .iter()
        .find(|t| t.get("tier").and_then(|x| x.as_str()) == Some(tier))
}

/// The prior report row of this run: same task and seed commit.
fn prior_row<'a>(
    tier: Option<&'a serde_json::Value>,
    task_id: &str,
    seed_commit: Option<&str>,
) -> Option<&'a serde_json::Value> {
    let seed_commit = seed_commit?;
    tier?.get("tasks")?.as_array()?.iter().find(|r| {
        r.get("task_id").and_then(|x| x.as_str()) == Some(task_id)
            && r.get("seed_commit").and_then(|x| x.as_str()) == Some(seed_commit)
    })
}

/// Rebuild one report row from a kept run directory and its new verdict:
/// the verdict decides the outcome (and the candidate fields); receipts,
/// role models and cost come from the run's own files; wall-clock fields the
/// files do not hold come from the prior report's row for the same run, when
/// given. `tier_provider` enables the runner's provider-unavailable rule.
pub fn rebuild_result(
    task: &Task,
    run: &RunDirRef,
    verdict: &JudgeVerdict,
    cost: &dyn CostReader,
    tier_provider: Option<&str>,
    prior: Option<&serde_json::Value>,
) -> TaskResult {
    let mut outcome = match verdict.outcome {
        JudgeOutcome::Resolved => OracleOutcome::Pass,
        JudgeOutcome::Unresolved => OracleOutcome::Fail,
        JudgeOutcome::InfraError => OracleOutcome::Errored,
    };
    let log_text = fs::read_to_string(run.dir.join("logs").join("harness.log")).unwrap_or_default();
    let mut signals = harness_log::scan(&log_text);
    let receipt_source = fs::read_to_string(run.dir.join("harness-receipts.txt"))
        .ok()
        .and_then(|text| harness_log::fill_receipts_from_sidecar(&mut signals, &text));
    let data_root = run.dir.join("data");
    let mut provider_error = None;
    if let Some(provider) = tier_provider.filter(|p| !p.is_empty()) {
        let c = crate::provider_unavailable::classify_in_run(provider, &log_text, &data_root);
        signals.provider_unavailable_ignored = c.ignored_count;
        if c.unavailable {
            outcome = OracleOutcome::Errored;
            provider_error = c.marker;
        }
    }
    let reading = cost
        .read_total(&data_root)
        .unwrap_or_else(|_| CostReading::unknown());
    let mut r = TaskResult::new(
        task.spec.id.as_str(),
        task.spec.category.as_str(),
        outcome,
        reading,
    );
    r.ledger_models = cost.read_models(&data_root).ok().flatten();
    r.signals = signals;
    r.receipt_source = receipt_source;
    r.seed_commit = verdict.seed_commit.clone();
    r.oracle_exit = Some(verdict.outcome.exit_code());
    r.oracle_secs = verdict.pull_secs.unwrap_or(0.0) + verdict.test_secs.unwrap_or(0.0);
    r.candidate_resolved = verdict.candidate_resolved();
    r.candidate_source = verdict.candidate_source();
    r.candidate_patch_bytes = verdict.candidate_patch_bytes();
    r.candidate_note = match &verdict.candidate {
        Some(c) if c.resolved.is_none() => c.reason.clone(),
        Some(_) => None,
        None => verdict.candidate_note.clone(),
    };
    if let Some(row) = prior_row(prior, &task.spec.id, verdict.seed_commit.as_deref()) {
        r.duration_secs = row
            .get("duration_secs")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        r.harness_exit = row
            .get("harness_exit")
            .and_then(|x| x.as_i64())
            .and_then(|x| i32::try_from(x).ok());
        r.harness_timed_out = row
            .get("harness_timed_out")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        r.harness_timeout_secs = row.get("harness_timeout_secs").and_then(|x| x.as_u64());
    }
    r.note = Some(match (&provider_error, verdict.outcome) {
        (Some(marker), _) => format!("provider unavailable: {marker}"),
        (None, JudgeOutcome::InfraError) => format!(
            "re-judged offline from {}; the SWE-bench judge could not grade: {}",
            run.dir.display(),
            verdict.reason.as_deref().unwrap_or("")
        ),
        (None, _) => format!("re-judged offline from {}", run.dir.display()),
    });
    r.provider_error = provider_error;
    r
}

/// Re-judge every `runs` entry whose task is a SWE-bench task in `tasks`,
/// and rebuild its tier's report. `judge` runs the judge on one run (the
/// only remote work); `prior` is an earlier `run --format json` report of
/// the same runs, for each tier's provider/model and the rows' wall-clock
/// fields. Tiers come out in `runs` order.
pub fn rejudge_runs(
    tasks: &[Task],
    runs: &[RunDirRef],
    prior: Option<&serde_json::Value>,
    cost: &dyn CostReader,
    judge: &mut dyn FnMut(&Task, &RunDirRef) -> JudgeVerdict,
) -> Vec<TierReport> {
    let mut reports: Vec<TierReport> = Vec::new();
    for run in runs {
        let Some(task) = tasks
            .iter()
            .find(|t| t.spec.id == run.task_id && t.spec.category == SWE_CATEGORY)
        else {
            continue;
        };
        let prior_t = prior_tier(prior, &run.tier);
        let builtin = Tier::builtin(&run.tier);
        let provider = prior_t
            .and_then(|t| t.get("provider"))
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .or_else(|| builtin.as_ref().map(|t| t.provider.clone()))
            .unwrap_or_default();
        let model = prior_t
            .and_then(|t| t.get("model"))
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .or_else(|| builtin.as_ref().map(|t| t.model.clone()))
            .unwrap_or_default();
        let pinned_packs = prior_t
            .and_then(|t| t.get("pinned_packs"))
            .and_then(|x| x.as_bool())
            .or_else(|| builtin.as_ref().map(|t| t.pin_packs))
            .unwrap_or(false);
        eprintln!(
            "swe-rejudge: {} {} ({})",
            run.tier,
            run.task_id,
            run.dir.display()
        );
        let verdict = judge(task, run);
        let result = rebuild_result(task, run, &verdict, cost, Some(&provider), prior_t);
        eprintln!(
            "swe-rejudge: {} {} landed {:?}, candidate {}",
            run.tier,
            run.task_id,
            verdict.outcome,
            match (verdict.candidate_source(), verdict.candidate_resolved()) {
                (Some(src), Some(ok)) => format!("{src} resolved={ok}"),
                (Some(src), None) => format!("{src} not graded"),
                (None, _) => "none".to_string(),
            }
        );
        match reports.iter_mut().find(|r| r.tier == run.tier) {
            Some(r) => r.results.push(result),
            None => reports.push(TierReport {
                tier: run.tier.clone(),
                provider,
                model,
                pinned_packs,
                results: vec![result],
            }),
        }
    }
    reports
}

/// X7b: the hidden-test label for a run's goals: `Some(true)` when the landed
/// tip or the unlanded candidate resolved, `Some(false)` when the judge graded
/// and neither did, `None` when it could not grade (infra error).
pub fn shadow_label(verdict: &JudgeVerdict) -> Option<bool> {
    match verdict.outcome {
        JudgeOutcome::Resolved => Some(true),
        JudgeOutcome::Unresolved => Some(verdict.candidate_resolved() == Some(true)),
        JudgeOutcome::InfraError => None,
    }
}

/// X7b, pure: the lines of one run's `routing-shadow.jsonl` joined with its
/// label, one `{...record, tier, task_id, label_resolved}` row per readable
/// line. Unparseable lines are skipped.
pub fn join_shadow(
    jsonl: &str,
    tier: &str,
    task_id: &str,
    label: Option<bool>,
) -> Vec<serde_json::Value> {
    jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|mut v| {
            let obj = v.as_object_mut()?;
            obj.insert("tier".into(), serde_json::json!(tier));
            obj.insert("task_id".into(), serde_json::json!(task_id));
            obj.insert("label_resolved".into(), serde_json::json!(label));
            Some(v)
        })
        .collect()
}

/// X7b: join every judged run's `<run>/data/routing-shadow.jsonl` with its
/// label and write `out` (one JSON row per goal). Returns (goals, labelled).
/// Writes nothing when no run has a log.
pub fn write_shadow_report(
    judged: &[(RunDirRef, Option<bool>)],
    out: &Path,
) -> Result<(usize, usize)> {
    write_joined_report(judged, out, &["data", "routing-shadow.jsonl"])
}

/// G1b: what joining one or more runs' step journals found. Every count is
/// reported, never silently dropped: a malformed line, a step that began and
/// never ended, and a ledger call no step owns are all visible before a
/// dataset is frozen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepJoinReport {
    /// Rows written (one per readable journal line).
    pub steps: usize,
    /// Rows whose `labels.label_resolved` is known.
    pub labelled: usize,
    /// Non-blank lines that were not a JSON object.
    pub parse_errors: usize,
    /// `start` lines with no `end` plus `end` lines with no `start`.
    pub unjoined_steps: usize,
    /// The `start` lines with no `end`: steps that never completed.
    pub never_completed_steps: usize,
    /// Ledger rows with no `step_id`: physical calls no step owns.
    pub calls_without_step: usize,
}

/// G1b, pure: one run's `step_journal.jsonl` joined with its label.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StepJoin {
    pub rows: Vec<serde_json::Value>,
    pub parse_errors: usize,
    pub unjoined_steps: usize,
    pub never_completed_steps: usize,
}

/// G1b, pure: the lines of one run's `step_journal.jsonl` joined with the
/// run's label, one `{...step, tier, task_id, labels}` row per readable line.
///
/// The label goes ONLY under `labels.*` (`label_resolved`,
/// `candidate_judged_correct`, `step_contract_result`): the journal's
/// `features` and `action` are never touched, so a label cannot leak into an
/// input feature. `label_resolved` is the run's FINAL landed-resolved result,
/// a delayed trajectory target, not evidence a given step helped; the other
/// two are `null` here (no per-candidate verdict is passed in). The journal's
/// own `task_id` (set from the ledger when the step knew it) is replaced by
/// the run directory's, which is the benchmark instance id.
///
/// Malformed lines are counted in `parse_errors`, not skipped silently. A
/// `start` with no `end` of the same `step_id` gets
/// `inferred_status: "never_completed"` and is counted; an `end` with no
/// `start` is counted as unjoined.
pub fn join_steps(jsonl: &str, tier: &str, task_id: &str, label: Option<bool>) -> StepJoin {
    use std::collections::HashSet;
    let mut join = StepJoin::default();
    let mut started: HashSet<String> = HashSet::new();
    let mut ended: HashSet<String> = HashSet::new();
    for line in jsonl.lines().filter(|l| !l.trim().is_empty()) {
        let Some(mut v) = serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .filter(serde_json::Value::is_object)
        else {
            join.parse_errors += 1;
            continue;
        };
        let step_id = v["step_id"].as_str().map(str::to_string);
        match (v["event"].as_str(), step_id) {
            (Some("start"), Some(id)) => {
                started.insert(id);
            }
            (Some("end"), Some(id)) => {
                ended.insert(id);
            }
            _ => {}
        }
        if let Some(obj) = v.as_object_mut() {
            obj.insert("tier".into(), serde_json::json!(tier));
            obj.insert("task_id".into(), serde_json::json!(task_id));
            obj.insert(
                "labels".into(),
                serde_json::json!({
                    "label_resolved": label,
                    "candidate_judged_correct": null,
                    "step_contract_result": null,
                }),
            );
        }
        join.rows.push(v);
    }
    for row in join.rows.iter_mut() {
        if row["event"] == "start" {
            if let Some(id) = row["step_id"].as_str() {
                if !ended.contains(id) {
                    join.never_completed_steps += 1;
                    row["inferred_status"] = serde_json::json!("never_completed");
                }
            }
        }
    }
    join.unjoined_steps = join.never_completed_steps + ended.difference(&started).count();
    join
}

/// Ledger rows of `<data_dir>/spectral/permagent.db` with no `step_id`: calls
/// no journaled step owns. A ledger without the column (an older run) has no
/// attribution at all, so every row counts. A missing or unreadable ledger is
/// zero (nothing to reconcile).
fn calls_without_step(data_dir: &Path) -> usize {
    let db = crate::cost::LedgerCostReader::db_path(data_dir);
    if !db.exists() {
        return 0;
    }
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return 0;
    };
    let count = |sql: &str| {
        conn.query_row(sql, [], |row| row.get::<_, i64>(0))
            .ok()
            .map(|n| n.max(0) as usize)
    };
    count("SELECT COUNT(*) FROM cost_ledger WHERE step_id IS NULL")
        .or_else(|| count("SELECT COUNT(*) FROM cost_ledger"))
        .unwrap_or(0)
}

/// G1b: join every judged run's `<run>/data/logs/step_journal.jsonl` with its
/// label and write `out` (one JSON row per step), returning every count in a
/// [`StepJoinReport`] (the caller prints it). Writes nothing when no run has a
/// journal.
pub fn write_step_report(
    judged: &[(RunDirRef, Option<bool>)],
    out: &Path,
) -> Result<StepJoinReport> {
    let mut report = StepJoinReport::default();
    let mut rows = Vec::new();
    for (run, label) in judged {
        report.calls_without_step += calls_without_step(&run.dir.join("data"));
        let path = ["data", "logs", "step_journal.jsonl"]
            .iter()
            .fold(run.dir.clone(), |dir, part| dir.join(part));
        if let Ok(text) = fs::read_to_string(&path) {
            let join = join_steps(&text, &run.tier, &run.task_id, *label);
            report.parse_errors += join.parse_errors;
            report.unjoined_steps += join.unjoined_steps;
            report.never_completed_steps += join.never_completed_steps;
            rows.extend(join.rows);
        }
    }
    report.steps = rows.len();
    report.labelled = rows
        .iter()
        .filter(|r| !r["labels"]["label_resolved"].is_null())
        .count();
    if !rows.is_empty() {
        let mut text = String::new();
        for r in &rows {
            text.push_str(&serde_json::to_string(r)?);
            text.push('\n');
        }
        fs::write(out, text).with_context(|| format!("writing {}", out.display()))?;
    }
    Ok(report)
}

/// Shared by [`write_shadow_report`] and [`write_step_report`]: read
/// `<run>/<rel...>` of each judged run, join it with the run's label
/// ([`join_shadow`]) and write the rows to `out`.
fn write_joined_report(
    judged: &[(RunDirRef, Option<bool>)],
    out: &Path,
    rel: &[&str],
) -> Result<(usize, usize)> {
    let mut rows = Vec::new();
    for (run, label) in judged {
        let path = rel.iter().fold(run.dir.clone(), |dir, part| dir.join(part));
        if let Ok(text) = fs::read_to_string(&path) {
            rows.extend(join_shadow(&text, &run.tier, &run.task_id, *label));
        }
    }
    let labelled = rows
        .iter()
        .filter(|r| !r["label_resolved"].is_null())
        .count();
    if !rows.is_empty() {
        let mut text = String::new();
        for r in &rows {
            text.push_str(&serde_json::to_string(r)?);
            text.push('\n');
        }
        fs::write(out, text).with_context(|| format!("writing {}", out.display()))?;
    }
    Ok((rows.len(), labelled))
}

#[cfg(test)]
mod tests {
    #[test]
    fn x7b_shadow_rows_are_joined_with_the_hidden_test_label() {
        let line = r#"{"goal_id":"g1","recorded_at":"t","features":{},"outcome":{"landed":true}}"#;
        let text = format!("{line}\nnot json\n{line}\n");
        let rows = join_shadow(&text, "cheap", "a__b-1", Some(true));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["goal_id"], "g1");
        assert_eq!(rows[0]["label_resolved"], true);
        assert_eq!(rows[0]["task_id"], "a__b-1");
        let unlabelled = join_shadow(line, "cheap", "a__b-1", None);
        assert!(unlabelled[0]["label_resolved"].is_null());

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cheap-a__b-1-1-0");
        fs::create_dir_all(dir.join("data")).unwrap();
        fs::write(dir.join("data").join("routing-shadow.jsonl"), line).unwrap();
        let run = RunDirRef {
            tier: "cheap".into(),
            task_id: "a__b-1".into(),
            dir,
            nanos: 1,
        };
        let out = tmp.path().join("r.json.shadow.jsonl");
        let counts = write_shadow_report(&[(run, Some(false))], &out).unwrap();
        assert_eq!(counts, (1, 1));
        assert!(fs::read_to_string(&out)
            .unwrap()
            .contains("\"label_resolved\":false"));
    }

    #[test]
    fn g1_step_rows_carry_labels_only_under_labels_and_never_in_features() {
        let line = r#"{"schema_version":2,"event":"end_only","step_id":"s1","step":"edit","goal_id":"g1","task_id":"ledger-task","features":{"ecosystem":"python"},"action":{"role":"edit"},"outcome":{"behavior":"turn_cap","correctness":null}}"#;
        let join = join_steps(line, "cheap", "a__b-1", Some(false));
        assert_eq!(join.rows.len(), 1);
        let row = &join.rows[0];
        assert_eq!(row["step"], "edit");
        assert_eq!(row["task_id"], "a__b-1");
        assert_eq!(row["tier"], "cheap");
        assert_eq!(row["labels"]["label_resolved"], false);
        assert!(row["labels"]["candidate_judged_correct"].is_null());
        assert!(row["labels"]["step_contract_result"].is_null());
        // No label at the top level, and the decision-time namespaces are
        // exactly what the journal wrote.
        assert!(row.get("label_resolved").is_none());
        assert_eq!(row["features"], serde_json::json!({"ecosystem": "python"}));
        assert_eq!(row["action"], serde_json::json!({"role": "edit"}));
        assert!(row["outcome"]["correctness"].is_null());
        assert_eq!(join.parse_errors, 0);
        assert_eq!(join.unjoined_steps, 0);

        let unlabelled = join_steps(line, "cheap", "a__b-1", None);
        assert!(unlabelled.rows[0]["labels"]["label_resolved"].is_null());

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cheap-a__b-1-1-0");
        fs::create_dir_all(dir.join("data").join("logs")).unwrap();
        fs::write(
            dir.join("data").join("logs").join("step_journal.jsonl"),
            line,
        )
        .unwrap();
        let run = RunDirRef {
            tier: "cheap".into(),
            task_id: "a__b-1".into(),
            dir,
            nanos: 1,
        };
        let out = tmp.path().join("r.json.steps.jsonl");
        let report = write_step_report(&[(run.clone(), Some(true))], &out).unwrap();
        assert_eq!(
            report,
            StepJoinReport {
                steps: 1,
                labelled: 1,
                ..Default::default()
            }
        );
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains("\"label_resolved\":true"));
        // A run with no journal writes nothing.
        let none = tmp.path().join("none.steps.jsonl");
        let empty_run = RunDirRef {
            dir: tmp.path().join("missing"),
            ..run
        };
        assert_eq!(
            write_step_report(&[(empty_run, None)], &none).unwrap(),
            StepJoinReport::default()
        );
        assert!(!none.exists());
    }

    #[test]
    fn g1_step_join_counts_malformed_lines_and_unjoined_steps() {
        let start = |id: &str| {
            format!(r#"{{"event":"start","step_id":"{id}","step":"edit","features":{{}}}}"#)
        };
        let end = |id: &str| format!(r#"{{"event":"end","step_id":"{id}","step":"edit"}}"#);
        let text = [
            start("done"),
            end("done"),
            start("crashed"),
            end("orphan-end"),
            "not json".to_string(),
            "[1,2]".to_string(),
            String::new(),
            r#"{"event":"end_only","step_id":"solo","step":"escalate"}"#.to_string(),
        ]
        .join("\n");
        let join = join_steps(&text, "t", "task", None);
        // Two lines are not a JSON object; the blank line is not counted.
        assert_eq!(join.parse_errors, 2);
        assert_eq!(join.rows.len(), 5);
        assert_eq!(join.never_completed_steps, 1);
        // The crashed start, and the end whose start is missing.
        assert_eq!(join.unjoined_steps, 2);
        let crashed = join
            .rows
            .iter()
            .find(|r| r["step_id"] == "crashed")
            .unwrap();
        assert_eq!(crashed["inferred_status"], "never_completed");
        let done = join.rows.iter().find(|r| r["step_id"] == "done").unwrap();
        assert!(done.get("inferred_status").is_none());
    }

    #[test]
    fn g1_step_report_counts_ledger_calls_no_step_owns() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cheap-a__b-1-1-0");
        let data = dir.join("data");
        fs::create_dir_all(data.join("logs")).unwrap();
        fs::create_dir_all(data.join("spectral")).unwrap();
        fs::write(
            data.join("logs").join("step_journal.jsonl"),
            "{\"event\":\"end_only\",\"step_id\":\"s\",\"step\":\"edit\"}\nbroken\n",
        )
        .unwrap();
        let conn = rusqlite::Connection::open(data.join("spectral").join("permagent.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE cost_ledger (call_id TEXT PRIMARY KEY, step_id TEXT);
             INSERT INTO cost_ledger VALUES ('a', 'step-1'), ('b', NULL), ('c', NULL);",
        )
        .unwrap();
        drop(conn);
        let run = RunDirRef {
            tier: "cheap".into(),
            task_id: "a__b-1".into(),
            dir,
            nanos: 1,
        };
        let out = tmp.path().join("out.steps.jsonl");
        let report = write_step_report(&[(run, None)], &out).unwrap();
        assert_eq!(report.steps, 1);
        assert_eq!(report.parse_errors, 1);
        assert_eq!(report.calls_without_step, 2);
        assert_eq!(report.labelled, 0);
    }

    use super::*;
    use crate::swebench::CandidateVerdict;

    fn swe_task(root: &Path, id: &str) -> Task {
        let dir = root.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("task.yaml"),
            format!(
                "id: {id}\ntitle: T\ncategory: swe-bench\nprompt: p\n\
                 test: [/bin/permagent-eval, swe-judge, --instance, {id}]\n"
            ),
        )
        .unwrap();
        crate::task::load_task(&dir).unwrap()
    }

    fn kept_run(runs: &Path, name: &str, log: &str) -> String {
        let dir = runs.join(name);
        let ws = dir.join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("a.py"), "x = 1\n").unwrap();
        let seed = crate::runner::seed_git_repo(&ws, "t").unwrap();
        fs::create_dir_all(dir.join("logs")).unwrap();
        fs::write(dir.join("logs").join("harness.log"), log).unwrap();
        seed
    }

    struct LedgerStub;
    impl CostReader for LedgerStub {
        fn read_total(&self, _d: &Path) -> Result<CostReading> {
            Ok(CostReading::known(0.3, false, 7))
        }
        fn read_models(&self, _d: &Path) -> Result<Option<Vec<String>>> {
            Ok(Some(vec![
                "anthropic/claude-fable-5".to_string(),
                "openai/gpt-5.4-mini".to_string(),
            ]))
        }
    }

    #[test]
    fn run_dirs_are_attributed_to_the_longest_task_id_and_the_newest_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let runs = tmp.path();
        kept_run(runs, "cheap-a__b-1-100-0", "");
        kept_run(runs, "cheap-a__b-1-200-0", "");
        kept_run(runs, "cheap-x-a__b-1-300-0", "");
        fs::create_dir_all(runs.join("cheap-a__b-1-400-0")).unwrap(); // no workspace
        let ids = vec!["a__b-1".to_string(), "x-a__b-1".to_string()];
        let found = discover_run_dirs(runs, &ids, &[]).unwrap();
        let got: Vec<(String, String, u128)> = found
            .iter()
            .map(|r| (r.tier.clone(), r.task_id.clone(), r.nanos))
            .collect();
        assert_eq!(
            got,
            vec![
                ("cheap".to_string(), "a__b-1".to_string(), 200),
                ("cheap".to_string(), "x-a__b-1".to_string(), 300),
            ]
        );
        assert!(discover_run_dirs(runs, &ids, &["other".to_string()])
            .unwrap()
            .is_empty());
    }

    /// The rows are rebuilt from the kept files and the new verdict; the
    /// only thing called per run is the injected judge (there is no harness
    /// in this path at all).
    #[test]
    fn rejudge_rewrites_rows_from_the_kept_run_without_the_harness() {
        let tmp = tempfile::tempdir().unwrap();
        let tasks_root = tmp.path().join("tasks");
        let runs = tmp.path().join("runs");
        let task = swe_task(&tasks_root, "django__django-11880");
        let log = "receipt role_models coordinator=openai/gpt-5.4-mini \
                   planner=minimax/MiniMax-M2.5 worker=openai/gpt-5.4-mini \
                   reviewer=minimax/MiniMax-M2.5 planner_fallbacks=2\n";
        let seed = kept_run(&runs, "gpt54mini-django__django-11880-5-0", log);
        let found = discover_run_dirs(&runs, std::slice::from_ref(&task.spec.id), &[]).unwrap();
        assert_eq!(found.len(), 1);
        let prior = serde_json::json!({"tiers": [{"tier": "gpt54mini", "provider": "openai",
            "model": "gpt-5.4-mini", "pinned_packs": false, "tasks": [
            {"task_id": "django__django-11880", "seed_commit": seed, "duration_secs": 812.5,
             "harness_exit": 0, "harness_timed_out": false, "harness_timeout_secs": 1800,
             "solved": false, "oracle": "fail"}]}]});
        let mut calls = 0;
        let mut judge = |t: &Task, r: &RunDirRef| {
            calls += 1;
            assert_eq!(r.workspace(), r.dir.join("workspace"));
            let mut v = JudgeVerdict::infra_error(&t.spec.id, "unused");
            v.outcome = JudgeOutcome::Unresolved;
            v.reason = Some("the agent produced no change".to_string());
            v.seed_commit = Some(seed.clone());
            v.candidate = Some(CandidateVerdict {
                branch: "goal/20260929_4".to_string(),
                sha: "a".repeat(40),
                source: "goal/20260929_4@aaaaaaaaaaaa".to_string(),
                committer_time: 1,
                considered: 3,
                patch_bytes: 900,
                outcome: Some(JudgeOutcome::Resolved),
                resolved: Some(true),
                reason: None,
                f2p_passed: 1,
                p2p_passed: 2,
                test_secs: Some(40.0),
                stripped_test_files: Vec::new(),
                tips_judged: Vec::new(),
                selection: None,
            });
            v
        };
        let reports = rejudge_runs(
            std::slice::from_ref(&task),
            &found,
            Some(&prior),
            &LedgerStub,
            &mut judge,
        );
        assert_eq!(calls, 1);
        assert_eq!(reports.len(), 1);
        let tr = &reports[0];
        assert_eq!(
            (tr.provider.as_str(), tr.model.as_str()),
            ("openai", "gpt-5.4-mini")
        );
        let r = &tr.results[0];
        assert!(!r.solved);
        assert_eq!(r.oracle, OracleOutcome::Fail);
        assert_eq!(r.oracle_exit, Some(1));
        assert_eq!(r.candidate_resolved, Some(true));
        assert_eq!(
            r.candidate_source.as_deref(),
            Some("goal/20260929_4@aaaaaaaaaaaa")
        );
        assert_eq!(r.candidate_patch_bytes, Some(900));
        assert_eq!(r.seed_commit.as_deref(), Some(seed.as_str()));
        assert_eq!(
            r.duration_secs, 812.5,
            "wall clock carried from the prior row"
        );
        assert_eq!(r.harness_timeout_secs, Some(1800));
        assert_eq!(r.cost.usd, Some(0.3));
        let rm = r.signals.role_models.as_ref().unwrap();
        assert_eq!(rm.planner_fallbacks, 2);
        assert_eq!(r.unattributed_models(), vec!["anthropic/claude-fable-5"]);
        let json = crate::report::render_json(&reports);
        assert_eq!(json["tiers"][0]["summary"]["resolved_landed"], 0);
        assert_eq!(
            json["tiers"][0]["summary"]["resolved_including_candidates"],
            1
        );
        assert_eq!(
            json["tiers"][0]["summary"]["lost_candidates"][0],
            "django__django-11880"
        );
        // And swe-summary reads the rewritten report as it reads a live one.
        let s = crate::swebench::summarize_report(&json, None, &[]);
        assert_eq!(s[0].lost_candidates, vec!["django__django-11880"]);
    }
}
