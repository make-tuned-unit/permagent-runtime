//! Astra review 2026-10-07: a model-free gate using the harness's real code.
//! Goose depends on this crate, so the CLI bridge is a subprocess, not a second
//! implementation of bootstrap, test selection or collection.

use anyhow::{bail, Context, Result};
use clap::Args as ClapArgs;
use permagent_eval::runner::prepare_task_workspace;
use permagent_eval::task::{load_task_set, select_tasks_in_dir, Task};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, ClapArgs)]
pub struct Args {
    #[arg(long)]
    pub tasks_dir: PathBuf,
    #[arg(long = "task")]
    pub tasks: Vec<String>,
    #[arg(long)]
    pub out: PathBuf,
    #[arg(long, default_value = "permagent")]
    pub permagent_bin: PathBuf,
}

fn bridge_command(bin: &Path, workspace: &Path, prompt: &Path, out: &Path) -> Command {
    let mut command = Command::new(bin);
    command
        .arg("env-audit")
        .arg("--workspace")
        .arg(workspace)
        .arg("--prompt-file")
        .arg(prompt)
        .arg("--out")
        .arg(out)
        .stdin(Stdio::null());
    command
}

fn failed(class: &str, reason: impl ToString) -> Value {
    json!({
        "bootstrap_ok": false,
        "interpreter_used": null,
        "interpreter_ok": false,
        "selected_tests": [],
        "collection_ok": null,
        "baseline_run_status": "unverified",
        "failure_class": class,
        "reason": reason.to_string(),
    })
}

fn gate_ok(row: &Value) -> bool {
    let measured = match row["baseline_run_status"].as_str() {
        Some("passed") => {
            row["baseline"]["passing_count"]
                .as_u64()
                .is_some_and(|n| n > 0)
                && row["baseline"]["failing_count"].as_u64() == Some(0)
        }
        // Completed seed failures are baseline facts, not bootstrap failures.
        // This does not claim their cause is a code defect rather than a service.
        Some("failed") => {
            row["baseline"]["passing_count"].as_u64().is_some()
                && row["baseline"]["failing_count"]
                    .as_u64()
                    .is_some_and(|n| n > 0)
        }
        _ => false,
    };
    row["bootstrap_ok"] == true
        && row["interpreter_ok"] == true
        && row["collection_ok"] == true
        && measured
}

fn audit_task(bin: &Path, task: &Task) -> Result<Value> {
    let scratch = task.dir.join(".permagent-env-audit");
    fs::create_dir_all(&scratch)?;
    // Separate bridge files allow concurrent invocations and never reuse an
    // old success receipt after a failed subprocess.
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    // Keep the prepared checkout for inspection and editable-install paths.
    // Never bootstrap in or mutate the materialized seed.
    let workspace = scratch.join(format!("workspace-{nonce}"));
    let seed_commit = prepare_task_workspace(task, &workspace)?;
    let workspace = fs::canonicalize(workspace)?;
    let prompt_file = scratch.join(format!("prompt-{nonce}.txt"));
    let receipt = scratch.join(format!("receipt-{nonce}.json"));
    fs::write(&prompt_file, &task.spec.prompt)?;
    let result = (|| {
        let status = bridge_command(bin, &workspace, &prompt_file, &receipt)
            .status()
            .with_context(|| format!("start {} env-audit", bin.display()))?;
        if !status.success() {
            bail!("env-audit bridge exited with {status}");
        }
        let mut row: Value = serde_json::from_slice(&fs::read(&receipt)?)?;
        if !row.is_object()
            || !row["bootstrap_ok"].is_boolean()
            || !row["interpreter_ok"].is_boolean()
            || !row["selected_tests"].is_array()
            || !row["baseline_run_status"].is_string()
        {
            bail!("env-audit bridge returned an invalid receipt");
        }
        row["workspace"] = json!(workspace);
        row["seed_workspace"] = json!(task.workspace_dir());
        row["seed_commit"] = json!(seed_commit);
        Ok(row)
    })();
    let _ = fs::remove_file(prompt_file);
    let _ = fs::remove_file(receipt);
    result
}

pub fn run(args: Args) -> Result<()> {
    let tasks_dir = fs::canonicalize(&args.tasks_dir)?;
    let tasks = select_tasks_in_dir(load_task_set(&tasks_dir)?, &args.tasks, &tasks_dir)?;
    if tasks.is_empty() {
        bail!("env-audit selected no tasks");
    }
    let mut rows = Vec::new();
    for task in tasks {
        let mut row = audit_task(&args.permagent_bin, &task)
            .unwrap_or_else(|error| failed("audit_bridge_failed", format!("{error:#}")));
        row["task_id"] = json!(task.spec.id);
        if row.get("workspace").is_none() {
            row["seed_workspace"] = json!(task.workspace_dir());
        }
        row["environment_ok"] = json!(gate_ok(&row));
        rows.push(row);
    }
    let ok = rows.iter().all(gate_ok);
    let report = json!({"schema_version": 3, "model_calls": 0, "ok": ok, "tasks": rows});
    fs::write(&args.out, serde_json::to_vec_pretty(&report)?)
        .with_context(|| format!("write {}", args.out.display()))?;
    if !ok {
        bail!("environment audit failed; see {}", args.out.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    #[test]
    fn e4_audit_cli_accepts_repeated_tasks_and_binary() {
        let cli = Cli::try_parse_from([
            "audit",
            "--tasks-dir",
            "tasks",
            "--task",
            "a",
            "--task",
            "b",
            "--out",
            "audit.json",
            "--permagent-bin",
            "/tmp/my permagent",
        ])
        .unwrap();
        assert_eq!(cli.args.tasks, ["a", "b"]);
        assert_eq!(cli.args.permagent_bin, PathBuf::from("/tmp/my permagent"));
    }

    #[test]
    fn e4_bridge_preserves_paths_without_a_shell_or_model_command() {
        let command = bridge_command(
            Path::new("/tmp/my permagent"),
            Path::new("/tmp/work space"),
            Path::new("/tmp/prompt"),
            Path::new("/tmp/result"),
        );
        let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "env-audit",
                "--workspace",
                "/tmp/work space",
                "--prompt-file",
                "/tmp/prompt",
                "--out",
                "/tmp/result"
            ]
        );
    }

    #[test]
    fn e4_gate_requires_collection_but_allows_measured_pre_fix_failures() {
        let mut row = json!({"bootstrap_ok": true, "interpreter_ok": true, "collection_ok": true,
            "baseline_run_status": "failed", "baseline": {"passing_count": 9, "failing_count": 1}});
        assert!(gate_ok(&row));
        row["collection_ok"] = Value::Null;
        assert!(!gate_ok(&row));
        row["collection_ok"] = json!(false);
        assert!(!gate_ok(&row));
        assert!(!gate_ok(&failed("audit_bridge_failed", "missing binary")));
    }
    #[test]
    fn e4_bridge_failures_are_reported_for_each_task_and_fail_the_gate() {
        let root = tempfile::tempdir().unwrap();
        for id in ["a", "b"] {
            let dir = root.path().join(id);
            fs::create_dir_all(dir.join("workspace")).unwrap();
            fs::write(
                dir.join("task.yaml"),
                format!("id: {id}\ntitle: audit fixture\ncategory: test\nprompt: fix code\ntest: ['true']\n"),
            )
            .unwrap();
        }
        let out = root.path().join("audit.json");
        let result = run(Args {
            tasks_dir: root.path().into(),
            tasks: Vec::new(),
            out: out.clone(),
            permagent_bin: root.path().join("missing-permagent"),
        });
        assert!(result.is_err());
        let report: Value = serde_json::from_slice(&fs::read(out).unwrap()).unwrap();
        assert_eq!(report["model_calls"], 0);
        assert_eq!(report["ok"], false);
        let rows = report["tasks"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|r| r["failure_class"] == "audit_bridge_failed"));
        assert!(rows
            .iter()
            .all(|r| r["baseline_run_status"] == "unverified"));
    }

    #[test]
    fn e5_gate_requires_interpreter_collection_and_a_completed_smoke() {
        let mut row = json!({"bootstrap_ok": true, "interpreter_ok": true,
            "collection_ok": true, "baseline_run_status": "passed",
            "baseline": {"passing_count": 10, "failing_count": 0}});
        assert!(gate_ok(&row));
        row["interpreter_ok"] = json!(false);
        assert!(!gate_ok(&row));
        row["interpreter_ok"] = json!(true);
        row["baseline_run_status"] = json!("unverified");
        assert!(!gate_ok(&row));
        row["baseline_run_status"] = json!("failed");
        row["baseline"]["failing_count"] = json!(1);
        assert!(gate_ok(&row));
        row["collection_ok"] = json!(false);
        assert!(!gate_ok(&row));
    }
    #[test]
    fn e6_gate_requires_counts_and_accepts_observed_seed_failures() {
        let mut row = json!({"bootstrap_ok": true, "interpreter_ok": true,
            "collection_ok": true, "baseline_run_status": "passed"});
        assert!(!gate_ok(&row));
        row["baseline"] = json!({"passing_count": 0, "failing_count": 0});
        assert!(!gate_ok(&row));
        row["baseline"]["passing_count"] = json!(10);
        assert!(gate_ok(&row));
        row["baseline_run_status"] = json!("failed");
        row["baseline"] = json!({"passing_count": 0, "failing_count": 10});
        row["failure_class"] = json!("baseline_test_failures");
        assert!(gate_ok(&row));
        row["collection_ok"] = json!(false);
        assert!(!gate_ok(&row));
    }
}
