//! Authoritative per-task run manifest (Astra review 2026-10-07 lever 1):
//! one explicit status row per expected task, merged rejudges, and cost totals.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::oracle::OracleOutcome;
use crate::oracle::OracleOutcome as Outcome;
use crate::task::load_task_set;

/// Explicit manifest status for one expected task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestStatus {
    LandedResolved,
    LandedUnresolved,
    CandidateOnlyResolved,
    NotResolved,
    InfraError(String),
    NotRun,
    Unjudged,
}

impl ManifestStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::LandedResolved => "landed_resolved",
            Self::LandedUnresolved => "landed_unresolved",
            Self::CandidateOnlyResolved => "candidate_only_resolved",
            Self::NotResolved => "not_resolved",
            Self::InfraError(_) => "infra_error",
            Self::NotRun => "not_run",
            Self::Unjudged => "unjudged",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManifestRow {
    pub task_id: String,
    pub status: ManifestStatus,
    pub cost_usd: Option<f64>,
    pub oracle: String,
    pub seed_commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunManifest {
    pub rows: Vec<ManifestRow>,
    pub provenance: Value,
    pub total_cost_usd: Option<f64>,
    pub task_order_seed: Option<u64>,
    /// G3b: the model-inventory and price snapshot ids the run was dispatched
    /// under, and the expanded candidate per role. `Null` when the run carried
    /// none (an older report). The ids come from the harness side; this crate
    /// does not depend on it, so they arrive as flags or in the report.
    pub inventory: Value,
}

/// Load expected task ids from a newline-separated file or every id in a tasks dir.
pub fn load_expected_task_ids(expect: &Path) -> Result<Vec<String>> {
    if expect.is_dir() {
        let set = load_task_set(expect)?;
        let mut ids = set.iter().map(|t| t.spec.id.clone()).collect::<Vec<_>>();
        ids.sort();
        return Ok(ids);
    }
    let text = fs::read_to_string(expect)
        .with_context(|| format!("reading expected task list {}", expect.display()))?;
    let mut ids: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Parse oracle from a report row, keeping old `not_run` + `infra_reason` readable.
pub fn oracle_from_report_row(row: &Value) -> OracleOutcome {
    let oracle = row.get("oracle").and_then(|x| x.as_str()).unwrap_or("");
    let infra = row
        .get("infra_reason")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty());
    if oracle == "infra_error" {
        return OracleOutcome::InfraError;
    }
    if oracle == "not_run" && infra.is_some() {
        return OracleOutcome::InfraError;
    }
    match oracle {
        "pass" => OracleOutcome::Pass,
        "fail" => OracleOutcome::Fail,
        "errored" => OracleOutcome::Errored,
        "not_run" => OracleOutcome::NotRun,
        "provider_refused" => OracleOutcome::ProviderRefused,
        _ => OracleOutcome::Errored,
    }
}

/// Classify one merged report row into a manifest status.
pub fn status_from_row(row: &Value) -> ManifestStatus {
    let oracle = oracle_from_report_row(row);
    let solved = row.get("solved").and_then(|x| x.as_bool()).unwrap_or(false);
    let candidate = row.get("candidate_resolved");
    let candidate_true = candidate.and_then(|x| x.as_bool()) == Some(true);
    let infra_reason = row
        .get("infra_reason")
        .and_then(|x| x.as_str())
        .or_else(|| row.get("note").and_then(|x| x.as_str()))
        .unwrap_or("infrastructure failure");

    match oracle {
        Outcome::InfraError => ManifestStatus::InfraError(infra_reason.to_string()),
        Outcome::NotRun | Outcome::ProviderRefused => ManifestStatus::NotRun,
        Outcome::Pass if solved => ManifestStatus::LandedResolved,
        Outcome::Fail if solved => ManifestStatus::LandedResolved,
        Outcome::Fail if candidate_true => ManifestStatus::CandidateOnlyResolved,
        Outcome::Fail => {
            if row.get("landed_resolved").and_then(|x| x.as_bool()) == Some(false)
                && row
                    .get("candidate_source")
                    .and_then(|x| x.as_str())
                    .is_some()
            {
                ManifestStatus::LandedUnresolved
            } else {
                ManifestStatus::NotResolved
            }
        }
        Outcome::Errored => ManifestStatus::Unjudged,
        Outcome::Pass => ManifestStatus::LandedResolved,
    }
}

fn task_rows_from_report(report: &Value) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    let tiers = report.get("tiers").and_then(|t| t.as_array());
    for tier in tiers.into_iter().flatten() {
        let tasks = tier.get("tasks").and_then(|t| t.as_array());
        for row in tasks.into_iter().flatten() {
            let id = row
                .get("task_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if id.is_empty() {
                continue;
            }
            map.insert(id, row.clone());
        }
    }
    map
}

/// Merge base report task rows with later rejudge reports (later wins per task).
pub fn merge_report_rows(base: &Value, rejudged: &[PathBuf]) -> Result<BTreeMap<String, Value>> {
    let mut map = task_rows_from_report(base);
    for path in rejudged {
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading rejudge report {}", path.display()))?;
        let report: Value = serde_json::from_str(&text)
            .with_context(|| format!("{} is not JSON", path.display()))?;
        for (id, row) in task_rows_from_report(&report) {
            map.insert(id, row);
        }
    }
    Ok(map)
}

/// Build the authoritative manifest; errors when any expected id lacks a row.
pub fn build_manifest(
    report: &Value,
    rejudged: &[PathBuf],
    expected_ids: &[String],
) -> Result<RunManifest> {
    let merged = merge_report_rows(report, rejudged)?;
    let mut rows = Vec::new();
    let mut cost_sum = 0.0f64;
    let mut any_cost = false;
    for id in expected_ids {
        let Some(row) = merged.get(id) else {
            bail!("manifest: expected task {id} has no row in the report (after rejudges)");
        };
        let status = status_from_row(row);
        let cost = row.get("cost_usd").and_then(|x| x.as_f64());
        if let Some(c) = cost {
            cost_sum += c;
            any_cost = true;
        }
        rows.push(ManifestRow {
            task_id: id.clone(),
            status,
            cost_usd: cost,
            oracle: row
                .get("oracle")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            seed_commit: row
                .get("seed_commit")
                .and_then(|x| x.as_str())
                .map(str::to_string),
        });
    }
    let provenance = report.get("provenance").cloned().unwrap_or(Value::Null);
    let task_order_seed = report.get("task_order_seed").and_then(|x| x.as_u64());
    Ok(RunManifest {
        rows,
        provenance,
        total_cost_usd: any_cost.then_some(cost_sum),
        task_order_seed,
        inventory: report.get("inventory").cloned().unwrap_or(Value::Null),
    })
}

/// Record the inventory snapshot id, price snapshot id and per-role expanded
/// candidates on a manifest. A supplied value overrides what the report carried;
/// an omitted one leaves it. With nothing supplied and nothing carried the
/// `inventory` section stays `Null`.
pub fn apply_inventory(
    m: &mut RunManifest,
    inventory_snapshot_id: Option<&str>,
    price_snapshot_id: Option<&str>,
    role_candidates: Option<Value>,
) {
    if inventory_snapshot_id.is_none() && price_snapshot_id.is_none() && role_candidates.is_none() {
        return;
    }
    let mut obj = match std::mem::take(&mut m.inventory) {
        Value::Object(o) => o,
        _ => serde_json::Map::new(),
    };
    if let Some(id) = inventory_snapshot_id {
        obj.insert("inventory_snapshot_id".to_string(), json!(id));
    }
    if let Some(id) = price_snapshot_id {
        obj.insert("price_snapshot_id".to_string(), json!(id));
    }
    if let Some(rc) = role_candidates {
        obj.insert("role_candidates".to_string(), rc);
    }
    m.inventory = Value::Object(obj);
}

pub fn manifest_to_json(m: &RunManifest) -> Value {
    let rows: Vec<Value> = m
        .rows
        .iter()
        .map(|r| {
            let (status, reason) = match &r.status {
                ManifestStatus::InfraError(reason) => ("infra_error", Some(reason.clone())),
                other => (other.label(), None),
            };
            json!({
                "task_id": r.task_id,
                "status": status,
                "infra_reason": reason,
                "oracle": r.oracle,
                "cost_usd": r.cost_usd,
                "seed_commit": r.seed_commit,
            })
        })
        .collect();
    json!({
        "tasks": rows,
        "provenance": m.provenance,
        "total_cost_usd": m.total_cost_usd,
        "task_order_seed": m.task_order_seed,
        "inventory": m.inventory,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g3b_manifest_records_inventory_and_price_snapshot_ids() {
        let report = json!({"tiers": [{
            "tasks": [{"task_id": "t1", "oracle": "pass", "solved": true}],
        }]});
        let mut m = build_manifest(&report, &[], &["t1".to_string()]).unwrap();
        assert_eq!(m.inventory, Value::Null, "an older report carries none");
        apply_inventory(&mut m, None, None, None);
        assert_eq!(
            m.inventory,
            Value::Null,
            "nothing supplied, nothing invented"
        );

        apply_inventory(
            &mut m,
            Some("inv-abc"),
            Some("price-def"),
            Some(json!({"edit": {"provider_id": "p", "requested_model": "m"}})),
        );
        let out = manifest_to_json(&m);
        assert_eq!(out["inventory"]["inventory_snapshot_id"], "inv-abc");
        assert_eq!(out["inventory"]["price_snapshot_id"], "price-def");
        assert_eq!(
            out["inventory"]["role_candidates"]["edit"]["provider_id"],
            "p"
        );

        // A later partial update keeps what was already recorded.
        apply_inventory(&mut m, Some("inv-new"), None, None);
        assert_eq!(m.inventory["inventory_snapshot_id"], "inv-new");
        assert_eq!(m.inventory["price_snapshot_id"], "price-def");
    }

    #[test]
    fn m1_legacy_not_run_plus_infra_reason_is_infra_error() {
        let row = json!({
            "oracle": "not_run",
            "infra_reason": "disk floor",
            "solved": false,
        });
        assert_eq!(oracle_from_report_row(&row), OracleOutcome::InfraError);
        assert!(matches!(
            status_from_row(&row),
            ManifestStatus::InfraError(r) if r.contains("disk")
        ));
    }

    #[test]
    fn m1_later_rejudge_overrides_per_task() {
        let base = json!({"tiers": [{"tasks": [
            {"task_id": "a", "oracle": "fail", "solved": false, "candidate_resolved": false},
            {"task_id": "b", "oracle": "fail", "solved": false},
        ]}]});
        let rej = json!({"tiers": [{"tasks": [
            {"task_id": "a", "oracle": "pass", "solved": true},
        ]}]});
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rej.json");
        fs::write(&path, rej.to_string()).unwrap();
        let merged = merge_report_rows(&base, std::slice::from_ref(&path)).unwrap();
        assert_eq!(merged["a"]["solved"], true);
        assert_eq!(merged["b"]["oracle"], "fail");
    }

    #[test]
    fn m1_build_manifest_fails_when_a_row_is_missing() {
        let report = json!({"tiers": [{"tasks": [
            {"task_id": "a", "oracle": "pass", "solved": true},
        ]}]});
        let err = build_manifest(&report, &[], &["a".into(), "b".into()]).unwrap_err();
        assert!(err.to_string().contains("b"));
    }

    #[test]
    fn m1_candidate_only_resolved_status() {
        let row = json!({
            "oracle": "fail",
            "solved": false,
            "candidate_resolved": true,
        });
        assert_eq!(status_from_row(&row), ManifestStatus::CandidateOnlyResolved);
    }
}
