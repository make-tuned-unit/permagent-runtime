//! Offline selector gate over saved candidate pools (Astra review 2026-10-07,
//! MEASUREMENT_PROTOCOL zero-cost gate). No model calls.

use crate::selector::{
    diff_changed_lines, diff_signature, majority_vote_index, random_expected_correct,
    smallest_diff_index, touches_issue_files,
};
use crate::task::load_task_set;
use anyhow::{bail, Context, Result};
use clap::Args as ClapArgs;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// Directory of `<task>-<stamp>-<pid>.json` verdicts with sibling `.patch`
    /// files (repeatable; pools are merged per task id).
    #[arg(long = "verdicts-dir", value_name = "DIR")]
    pub verdicts_dirs: Vec<PathBuf>,

    /// Materialized tasks directory (issue text for the `touches_issue_files`
    /// selector). When omitted that selector is skipped.
    #[arg(long, value_name = "DIR")]
    pub tasks_dir: Option<PathBuf>,

    /// JSON report (human summary goes to stderr).
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
}

#[derive(Debug, Clone)]
struct PoolMember {
    /// Run dir + exact diff: the same attempt re-judged into several verdict dirs is one attempt.
    attempt_key: String,
    diff: String,
    resolved: bool,
    #[allow(dead_code)]
    source_dir: PathBuf,
    /// How many judged pool entries shared this normalised patch.
    weight: u32,
}

#[derive(Debug, Clone)]
struct TaskPool {
    task_id: String,
    members: Vec<PoolMember>,
    sources: BTreeMap<String, u32>,
}

#[allow(dead_code)]
fn verdict_resolved(value: &Value) -> Option<bool> {
    if let Some(resolved) = value
        .get("candidate")
        .and_then(|c| c.get("resolved"))
        .and_then(Value::as_bool)
    {
        return Some(resolved);
    }
    match value.get("outcome").and_then(Value::as_str) {
        Some("resolved") => Some(true),
        Some("unresolved") => Some(false),
        _ => None,
    }
}

fn load_pool_from_dir(dir: &Path) -> Result<BTreeMap<String, Vec<PoolMember>>> {
    let mut by_task: BTreeMap<String, Vec<PoolMember>> = BTreeMap::new();
    let rd =
        std::fs::read_dir(dir).with_context(|| format!("read verdicts dir {}", dir.display()))?;
    let mut json_paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    json_paths.sort();
    for path in json_paths {
        let value: Value = serde_json::from_slice(
            &std::fs::read(&path).with_context(|| format!("read {}", path.display()))?,
        )?;
        let task_id = value
            .get("instance_id")
            .and_then(Value::as_str)
            .context("verdict missing instance_id")?
            .to_string();
        let run_dir = value
            .get("run_dir")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        // One verdict file can judge two patches: `<stem>.patch` is the final/landed diff judged
        // by the top-level `outcome`; `<stem>.candidate.patch` is the harness's candidate judged by
        // `candidate.resolved`. Each patch is paired with ITS OWN judgement. A verdict with no
        // judgement (judge error, image pull refused) says nothing about the patch and is skipped:
        // counting it as incorrect would bias every selector the same wrong way.
        let top = match value.get("outcome").and_then(Value::as_str) {
            Some("resolved") => Some(true),
            Some("unresolved") => Some(false),
            _ => None,
        };
        let cand = value
            .get("candidate")
            .and_then(|c| c.get("resolved"))
            .and_then(Value::as_bool);
        let pairs = [
            (path.with_extension("patch"), top),
            (path.with_extension("candidate.patch"), cand),
        ];
        let mut any = false;
        for (patch_path, judged) in pairs {
            let Some(resolved) = judged else { continue };
            let Ok(diff) = std::fs::read_to_string(&patch_path) else {
                continue;
            };
            if diff.trim().is_empty() {
                continue;
            }
            any = true;
            by_task
                .entry(task_id.clone())
                .or_default()
                .push(PoolMember {
                    attempt_key: format!("{run_dir}\u{1f}{diff}"),
                    diff,
                    resolved,
                    source_dir: dir.to_path_buf(),
                    weight: 1,
                });
        }
        if !any {
            eprintln!("selector-bench: no judged patch in {}", path.display());
        }
    }
    Ok(by_task)
}

fn merge_pools(dirs: &[PathBuf]) -> Result<Vec<TaskPool>> {
    let mut merged: BTreeMap<String, TaskPool> = BTreeMap::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for dir in dirs {
        let canonical = fs_canonical(dir)?;
        for (task_id, members) in load_pool_from_dir(&canonical)? {
            let entry = merged.entry(task_id.clone()).or_insert_with(|| TaskPool {
                task_id,
                members: Vec::new(),
                sources: BTreeMap::new(),
            });
            let key = canonical.display().to_string();
            for m in members {
                if !seen.insert(m.attempt_key.clone()) {
                    continue;
                }
                entry.sources.entry(key.clone()).or_insert(0);
                *entry.sources.get_mut(&key).expect("just inserted") += 1;
                entry.members.push(m);
            }
        }
    }
    for pool in merged.values_mut() {
        dedupe_pool(pool);
    }
    Ok(merged.into_values().collect())
}

fn fs_canonical(dir: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(dir).with_context(|| format!("verdicts-dir {}", dir.display()))
}

/// Dedupe by fixed normaliser; identical patches merge vote weight and keep
/// one representative diff.
fn dedupe_pool(pool: &mut TaskPool) {
    let mut groups: BTreeMap<String, PoolMember> = BTreeMap::new();
    for member in pool.members.drain(..) {
        let key = diff_signature(&member.diff).unwrap_or_else(|| member.diff.clone());
        match groups.get_mut(&key) {
            Some(rep) => {
                rep.weight += member.weight;
                if member.resolved {
                    rep.resolved = true;
                }
            }
            None => {
                groups.insert(key, member);
            }
        }
    }
    pool.members = groups.into_values().collect();
}

#[derive(Debug, Clone, Copy, Default)]
struct SelectorScore {
    chosen_correct: u32,
    tasks: u32,
}

impl SelectorScore {
    fn add(&mut self, correct: bool) {
        self.tasks += 1;
        if correct {
            self.chosen_correct += 1;
        }
    }
}

#[derive(Debug)]
struct BenchRow {
    task_id: String,
    pool_size: usize,
    correct: usize,
    disagreement: bool,
    sources: BTreeMap<String, u32>,
}

fn pick_majority(pool: &TaskPool) -> usize {
    let weights: Vec<(usize, u32)> = pool
        .members
        .iter()
        .enumerate()
        .map(|(i, m)| (i, m.weight))
        .collect();
    majority_vote_index(&weights).unwrap_or(0)
}

fn pick_smallest(pool: &TaskPool) -> usize {
    let diffs: Vec<&str> = pool.members.iter().map(|m| m.diff.as_str()).collect();
    smallest_diff_index(&diffs).unwrap_or(0)
}

fn pick_touches_issue(pool: &TaskPool, issue: &str) -> usize {
    let mut best: Option<(usize, u32)> = None;
    for (i, member) in pool.members.iter().enumerate() {
        if !touches_issue_files(&member.diff, issue) {
            continue;
        }
        let lines = diff_changed_lines(&member.diff).unwrap_or(u32::MAX);
        match best {
            None => best = Some((i, lines)),
            Some((bi, bl)) if lines < bl || (lines == bl && i < bi) => best = Some((i, lines)),
            _ => {}
        }
    }
    best.map(|(i, _)| i).unwrap_or(0)
}

fn pick_oracle(pool: &TaskPool) -> Option<usize> {
    pool.members.iter().position(|m| m.resolved)
}

fn pool_correct_weight(pool: &TaskPool) -> usize {
    pool.members
        .iter()
        .filter(|m| m.resolved)
        .map(|m| m.weight as usize)
        .sum()
}

fn pool_total_weight(pool: &TaskPool) -> usize {
    pool.members.iter().map(|m| m.weight as usize).sum()
}

fn pool_has_disagreement(pool: &TaskPool) -> bool {
    let correct = pool_correct_weight(pool);
    let total = pool_total_weight(pool);
    correct > 0 && correct < total
}

fn score_pool(pool: &TaskPool, issue: Option<&str>) -> (bool, bool, bool, bool, Option<bool>) {
    let disagreement = pool_has_disagreement(pool);
    let majority = pool.members[pick_majority(pool)].resolved;
    let smallest = pool.members[pick_smallest(pool)].resolved;
    let touches = issue.map(|issue| pool.members[pick_touches_issue(pool, issue)].resolved);
    let oracle = pick_oracle(pool)
        .map(|i| pool.members[i].resolved)
        .unwrap_or(false);
    (majority, smallest, disagreement, oracle, touches)
}

fn score_json(s: SelectorScore) -> Value {
    json!({
        "chosen_correct": s.chosen_correct,
        "tasks": s.tasks,
    })
}

pub fn run(args: Args) -> Result<()> {
    if args.verdicts_dirs.is_empty() {
        bail!("pass at least one --verdicts-dir");
    }
    let pools = merge_pools(&args.verdicts_dirs)?;
    if pools.is_empty() {
        bail!("no candidate pools loaded");
    }

    let issue_for: BTreeMap<String, String> = if let Some(tasks_dir) = &args.tasks_dir {
        load_task_set(tasks_dir)?
            .into_iter()
            .map(|t| (t.spec.id.clone(), t.spec.prompt.clone()))
            .collect()
    } else {
        BTreeMap::new()
    };

    let mut disagreement_tasks: Vec<Value> = Vec::new();
    let mut rows: Vec<BenchRow> = Vec::new();

    let mut majority_all = SelectorScore::default();
    let mut majority_dis = SelectorScore::default();
    let mut smallest_all = SelectorScore::default();
    let mut smallest_dis = SelectorScore::default();
    let mut touches_all = SelectorScore::default();
    let mut touches_dis = SelectorScore::default();
    let mut oracle_all = SelectorScore::default();
    let mut oracle_dis = SelectorScore::default();

    for pool in &pools {
        let correct_count = pool_correct_weight(pool);
        let row = BenchRow {
            task_id: pool.task_id.clone(),
            pool_size: pool.members.len(),
            correct: correct_count,
            disagreement: pool_has_disagreement(pool),
            sources: pool.sources.clone(),
        };
        rows.push(row);

        let issue = issue_for.get(&pool.task_id).map(String::as_str);
        let (majority, smallest, is_disagreement, oracle, touches) = score_pool(pool, issue);

        majority_all.add(majority);
        smallest_all.add(smallest);
        oracle_all.add(oracle);

        if let Some(touches_ok) = touches {
            touches_all.add(touches_ok);
        }

        if is_disagreement {
            majority_dis.add(majority);
            smallest_dis.add(smallest);
            oracle_dis.add(oracle);
            if let Some(touches_ok) = touches {
                touches_dis.add(touches_ok);
            }
            disagreement_tasks.push(json!({
                "task_id": pool.task_id,
                "pool_size": pool.members.len(),
                "correct_candidates": correct_count,
                "sources": pool.sources,
            }));
        }
    }

    let random_expected = pools
        .iter()
        .map(|p| random_expected_correct(pool_correct_weight(p), pool_total_weight(p)))
        .sum::<f64>();

    let random_disagreement_expected = pools
        .iter()
        .filter(|p| {
            let c = pool_correct_weight(p);
            let t = pool_total_weight(p);
            c > 0 && c < t
        })
        .map(|p| random_expected_correct(pool_correct_weight(p), pool_total_weight(p)))
        .sum::<f64>();

    let source_totals: BTreeMap<String, u32> = pools.iter().fold(BTreeMap::new(), |mut acc, p| {
        for (k, v) in &p.sources {
            *acc.entry(k.clone()).or_insert(0) += v;
        }
        acc
    });

    eprintln!(
        "swe-selector-bench: {} task pools from {} verdict dir(s)",
        pools.len(),
        args.verdicts_dirs.len()
    );
    for (dir, count) in &source_totals {
        eprintln!("  {dir}: {count} candidates");
    }
    eprintln!(
        "all pools: majority {}/{} smallest {}/{} random E[correct] {:.2} oracle {}/{}",
        majority_all.chosen_correct,
        majority_all.tasks,
        smallest_all.chosen_correct,
        smallest_all.tasks,
        random_expected,
        oracle_all.chosen_correct,
        oracle_all.tasks,
    );
    if !issue_for.is_empty() {
        eprintln!(
            "  touches_issue_files {}/{}",
            touches_all.chosen_correct, touches_all.tasks
        );
    }
    eprintln!(
        "disagreement pools only ({} tasks): majority {}/{} smallest {}/{} random E {:.2} oracle {}/{}",
        majority_dis.tasks,
        majority_dis.chosen_correct,
        majority_dis.tasks,
        smallest_dis.chosen_correct,
        smallest_dis.tasks,
        random_disagreement_expected,
        oracle_dis.chosen_correct,
        oracle_dis.tasks,
    );

    let report = json!({
        "protocol": "MEASUREMENT_PROTOCOL_2026-10-07 zero-cost selector gate",
        "verdicts_dirs": args.verdicts_dirs,
        "candidates_by_source_dir": source_totals,
        "task_pools": pools.len(),
        "selectors": {
            "random": {
                "all_pools": { "expected_correct": random_expected, "tasks": majority_all.tasks },
                "disagreement_pools": {
                    "expected_correct": random_disagreement_expected,
                    "tasks": majority_dis.tasks,
                },
            },
            "majority_vote": {
                "all_pools": score_json(majority_all),
                "disagreement_pools": score_json(majority_dis),
            },
            "smallest_patch": {
                "all_pools": score_json(smallest_all),
                "disagreement_pools": score_json(smallest_dis),
            },
            "touches_issue_files": if issue_for.is_empty() {
                Value::Null
            } else {
                json!({
                    "all_pools": score_json(touches_all),
                    "disagreement_pools": score_json(touches_dis),
                })
            },
            "oracle": {
                "all_pools": score_json(oracle_all),
                "disagreement_pools": score_json(oracle_dis),
            },
        },
        "disagreement_pools": disagreement_tasks,
        "tasks": rows.iter().map(|r| json!({
            "task_id": r.task_id,
            "pool_size": r.pool_size,
            "correct_candidates": r.correct,
            "disagreement": r.disagreement,
            "sources": r.sources,
        })).collect::<Vec<_>>(),
    });

    if let Some(parent) = args.out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(&args.out, serde_json::to_string_pretty(&report)?)?;
    eprintln!("wrote {}", args.out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn write_verdict(dir: &Path, stem: &str, task: &str, resolved: bool, patch: &str) {
        let json = json!({
            "instance_id": task,
            "run_dir": stem,
            "outcome": if resolved { "resolved" } else { "unresolved" },
            "candidate": { "resolved": resolved },
        });
        std::fs::write(dir.join(format!("{stem}.json")), json.to_string()).unwrap();
        std::fs::write(dir.join(format!("{stem}.patch")), patch).unwrap();
    }

    #[test]
    fn s4_merge_dedupes_identical_patches_and_scores_majority() {
        let dir = tempfile::tempdir().unwrap();
        let patch =
            "diff --git a/foo.py b/foo.py\n--- a/foo.py\n+++ b/foo.py\n@@ -1 +1 @@\n-x\n+y\n";
        write_verdict(dir.path(), "t-1-1", "org__task-1", true, patch);
        write_verdict(dir.path(), "t-1-2", "org__task-1", false, patch);
        let bad = "diff --git a/foo.py b/foo.py\n--- a/foo.py\n+++ b/foo.py\n@@ -1 +1 @@\n-x\n+z\n";
        write_verdict(dir.path(), "t-2-1", "org__task-1", false, bad);
        let pools = merge_pools(&[dir.path().to_path_buf()]).unwrap();
        assert_eq!(pools.len(), 1);
        assert_eq!(pools[0].members.len(), 2);
        let (majority, _, dis, _, _) = score_pool(&pools[0], None);
        assert!(dis);
        assert!(majority);
        let ev =
            random_expected_correct(pool_correct_weight(&pools[0]), pool_total_weight(&pools[0]));
        assert!((ev - 2.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn s4_one_attempt_rejudged_into_two_dirs_is_one_vote() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let good =
            "diff --git a/foo.py b/foo.py\n--- a/foo.py\n+++ b/foo.py\n@@ -1 +1 @@\n-x\n+y\n";
        let bad = "diff --git a/foo.py b/foo.py\n--- a/foo.py\n+++ b/foo.py\n@@ -1 +1 @@\n-x\n+z\n";
        // The same run's wrong patch re-judged into two verdict dirs must not outvote the good one.
        write_verdict(a.path(), "run-bad", "org__task-1", false, bad);
        write_verdict(b.path(), "run-bad", "org__task-1", false, bad);
        write_verdict(a.path(), "run-good", "org__task-1", true, good);
        let pools = merge_pools(&[a.path().to_path_buf(), b.path().to_path_buf()]).unwrap();
        assert_eq!(pool_total_weight(&pools[0]), 2);
    }

    #[test]
    fn s4_each_patch_is_paired_with_its_own_judgement() {
        let dir = tempfile::tempdir().unwrap();
        let landed =
            "diff --git a/foo.py b/foo.py\n--- a/foo.py\n+++ b/foo.py\n@@ -1 +1 @@\n-x\n+z\n";
        let cand =
            "diff --git a/foo.py b/foo.py\n--- a/foo.py\n+++ b/foo.py\n@@ -1 +1 @@\n-x\n+y\n";
        let json = json!({"instance_id": "org__task-1", "run_dir": "r1", "outcome": "unresolved",
            "candidate": {"resolved": true}});
        std::fs::write(dir.path().join("v.json"), json.to_string()).unwrap();
        std::fs::write(dir.path().join("v.patch"), landed).unwrap();
        std::fs::write(dir.path().join("v.candidate.patch"), cand).unwrap();
        let pools = merge_pools(&[dir.path().to_path_buf()]).unwrap();
        let m = &pools[0].members;
        assert_eq!(m.len(), 2);
        assert!(m.iter().any(|x| x.diff == cand && x.resolved));
        assert!(m.iter().any(|x| x.diff == landed && !x.resolved));
    }

    #[test]
    fn s4_python_indentation_stays_distinct_in_pools() {
        // Both change the value: whitespace-only patches independently
        // corroborate nothing, while substantive signatures stay strict.
        let a = "diff --git a/x.py b/x.py\n--- a/x.py\n+++ b/x.py\n@@ -1,2 +1,2 @@\n-if x:\n-    y=1\n+if x:\n+    y=2\n";
        let b = "diff --git a/x.py b/x.py\n--- a/x.py\n+++ b/x.py\n@@ -1,2 +1,2 @@\n-if x:\n-    y=1\n+if x:\n+        y=2\n";
        assert_ne!(diff_signature(a), diff_signature(b));
    }

    #[test]
    fn s4_verdict_resolved_reads_candidate_field() {
        let v = json!({"outcome":"unresolved","candidate":{"resolved":true}});
        assert_eq!(verdict_resolved(&v), Some(true));
    }
}
