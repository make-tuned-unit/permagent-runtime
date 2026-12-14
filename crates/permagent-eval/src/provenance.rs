//! Run provenance: harness binary identity and provider model/sampling signals
//! (Astra review 2026-10-07 §6 — record requested vs returned model and
//! effective sampling settings).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// SHA-256 hex digest of a file (streaming).
pub fn sha256_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = File::open(path).with_context(|| format!("reading {}", path.display()))?;
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// One provider call's sampling knobs as actually sent (from the request log).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SamplingParams {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub reasoning: Option<bool>,
    pub temperature_sent: Option<bool>,
    pub top_p_sent: Option<bool>,
}

/// Models observed in one task run's isolated store.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunModelProvenance {
    pub pipeline_mode: Option<String>,
    pub requested_models: BTreeSet<String>,
    pub returned_models: BTreeSet<String>,
    pub sampling: SamplingParams,
    pub endpoint_hosts: BTreeSet<String>,
    /// Authoritative per-request records. Keep all settings when a task uses
    /// several models; `sampling` is only the first observed request's summary.
    pub requests: Vec<Value>,
}

/// Scan `data/logs/llm_request.*.jsonl` under a kept run directory.
pub fn scan_run_logs(run_dir: &Path) -> RunModelProvenance {
    let logs = run_dir.join("data").join("logs");
    let mut out = RunModelProvenance::default();
    // Read the harness's captured mode, never the evaluator's environment.
    if let Ok(log) = std::fs::read_to_string(run_dir.join("logs/harness.log")) {
        out.pipeline_mode = log.lines().find_map(|line| {
            let mode = line.trim().strip_prefix("receipt pipeline_mode: ")?;
            matches!(mode, "single_owner" | "default").then(|| mode.to_string())
        });
    }
    if !logs.is_dir() {
        return out;
    }
    let Ok(rd) = std::fs::read_dir(&logs) else {
        return out;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("llm_request.") || !name.ends_with(".jsonl") {
            continue;
        }
        merge_log_file(&mut out, &entry.path());
    }
    out
}

fn merge_log_file(out: &mut RunModelProvenance, path: &Path) {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return,
    };
    let mut legacy_input = None;
    let mut records = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if let Some(m) = v
            .pointer("/model_config/model_name")
            .and_then(Value::as_str)
        {
            out.requested_models.insert(m.to_string());
        }
        if let Some(input) = v.get("input") {
            legacy_input = Some(input.clone());
        }
        if let Some(p) = v.get("provenance") {
            if let Some(m) = p.get("returned_model").and_then(Value::as_str) {
                out.returned_models.insert(m.to_string());
            }
            if let Some(m) = p.get("requested_model").and_then(Value::as_str) {
                out.requested_models.insert(m.to_string());
            }
            if let Some(host) = p.get("endpoint_host").and_then(Value::as_str) {
                out.endpoint_hosts.insert(host.to_string());
            }
            records.push(p.clone());
        }
        // Older logs sometimes retained the wire response; usage.model may
        // instead be a requested-model fallback, so never treat it as returned.
        if let Some(m) = v.pointer("/data/model").and_then(Value::as_str) {
            out.returned_models.insert(m.to_string());
        }
    }
    if out.requests.is_empty() {
        if let Some(p) = records.first() {
            // An explicit null/false must overwrite configured defaults.
            out.sampling = sampling_from(p);
        } else if let Some(input) = legacy_input {
            out.sampling = sampling_from(&input);
        }
    }
    out.requests.extend(records);
}

fn sampling_from(obj: &Value) -> SamplingParams {
    let field = |key: &str| {
        obj.get(key)
            .or_else(|| obj.get("options").and_then(|options| options.get(key)))
    };
    SamplingParams {
        temperature: field("temperature").and_then(json_f64),
        top_p: field("top_p").and_then(json_f64),
        temperature_sent: obj
            .get("temperature_sent")
            .and_then(Value::as_bool)
            .or_else(|| Some(field("temperature").is_some())),
        top_p_sent: obj
            .get("top_p_sent")
            .and_then(Value::as_bool)
            .or_else(|| Some(field("top_p").is_some())),
        reasoning: obj
            .get("reasoning")
            .and_then(Value::as_bool)
            .or_else(|| obj.get("enable_thinking").and_then(Value::as_bool))
            .or_else(|| obj.get("think").and_then(Value::as_bool)),
    }
}

fn json_f64(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_i64().map(|i| i as f64))
}

/// Session-level provenance object for a `run --format json` report.
pub fn session_provenance(
    permagent_bin: &str,
    bin_sha256: Option<&str>,
    tier_rows: &[(String, String, String, RunModelProvenance)],
) -> Value {
    let tiers: Vec<Value> = tier_rows
        .iter()
        .map(|(tier, provider, model, scan)| {
            json!({
                "tier": tier,
                "provider": provider,
                "requested_model": model,
                "pipeline_mode": scan.pipeline_mode,
                "requested_models_from_logs": scan.requested_models.iter().collect::<Vec<_>>(),
                "returned_models": scan.returned_models.iter().collect::<Vec<_>>(),
                "sampling": scan.sampling,
                "endpoint_hosts": scan.endpoint_hosts,
                "requests": scan.requests,
            })
        })
        .collect();
    json!({
        "permagent_bin": permagent_bin,
        "permagent_bin_sha256": bin_sha256,
        "tiers": tiers,
    })
}

/// Best-effort SHA-256 of the harness binary; `None` when the path cannot be read.
pub fn bin_sha256_best_effort(bin_path: &str) -> Option<String> {
    let path = PathBuf::from(bin_path);
    if !path.is_file() {
        return None;
    }
    sha256_file(&path).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn pipeline_mode_is_read_from_the_harness_receipt_without_model_logs() {
        for mode in ["single_owner", "default"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("logs")).unwrap();
            std::fs::write(
                dir.path().join("logs/harness.log"),
                format!("receipt pipeline_mode: {mode}\n"),
            )
            .unwrap();
            let scan = super::scan_run_logs(dir.path());
            assert_eq!(scan.pipeline_mode.as_deref(), Some(mode));
            let report = super::session_provenance(
                "harness",
                None,
                &[("tier".into(), "provider".into(), "model".into(), scan)],
            );
            assert_eq!(report["tiers"][0]["pipeline_mode"], mode);
        }
    }

    use super::*;
    use std::io::Write;

    #[test]
    fn m1_scan_log_picks_requested_returned_and_sampling() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("data/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let log = logs.join("llm_request.0.jsonl");
        let mut f = File::create(&log).unwrap();
        writeln!(
            f,
            r#"{{"model_config":{{"model_name":"deepseek-chat"}},"input":{{"temperature":0.1,"top_p":0.95}}}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"provenance":{{"requested_model":"deepseek-chat","returned_model":"deepseek-v3.2","temperature":0.1,"top_p":0.95}}}}"#
        )
        .unwrap();
        let scan = scan_run_logs(dir.path());
        assert!(scan.requested_models.contains("deepseek-chat"));
        assert!(scan.returned_models.contains("deepseek-v3.2"));
        assert_eq!(scan.sampling.temperature, Some(0.1));
        assert_eq!(scan.sampling.top_p, Some(0.95));
    }

    #[test]
    fn m2_scan_explicit_omissions_override_config_and_keep_each_request() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("data/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let omitted = json!({
            "requested_model":"alias", "returned_model":"revision-a",
            "endpoint_host":"api.example.test", "response_observed":true,
            "temperature":null, "temperature_sent":false,
            "top_p":null, "top_p_sent":false,
            "thinking":{"type":"adaptive"}, "output_effort":"high"
        });
        let explicit = json!({
            "requested_model":"alias-b", "returned_model":"revision-b",
            "endpoint_host":"localhost", "response_observed":true,
            "temperature":0.2, "temperature_sent":true,
            "top_p":0.7, "top_p_sent":true, "think":false
        });
        for (i, p) in [&omitted, &explicit].into_iter().enumerate() {
            std::fs::write(
                logs.join(format!("llm_request.{i}.jsonl")),
                format!(
                    "{}\n{}\n",
                    json!({"model_config":{"model_name":"configured", "temperature":0.9},
                    "input":{"temperature":0.9}}),
                    json!({"provenance":p})
                ),
            )
            .unwrap();
        }
        let scan = scan_run_logs(dir.path());
        assert_eq!(scan.sampling.temperature, None);
        assert_eq!(scan.sampling.temperature_sent, Some(false));
        assert_eq!(scan.sampling.top_p, None);
        assert_eq!(scan.sampling.top_p_sent, Some(false));
        assert_eq!(scan.requests, vec![omitted, explicit]);
        assert_eq!(
            scan.returned_models,
            BTreeSet::from(["revision-a".into(), "revision-b".into()])
        );
        assert_eq!(
            scan.endpoint_hosts,
            BTreeSet::from(["api.example.test".into(), "localhost".into()])
        );
        let report = session_provenance(
            "harness",
            None,
            &[("tier".into(), "provider".into(), "alias".into(), scan)],
        );
        assert_eq!(
            report["tiers"][0]["requests"][0]["thinking"]["type"],
            "adaptive"
        );
        assert_eq!(report["tiers"][0]["sampling"]["temperature_sent"], false);
    }

    #[test]
    fn m2_scan_legacy_native_body_and_absent_returned_model() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("data/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("llm_request.0.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"model_config":{"model_name":"alias", "temperature":0.9},
                "input":{"options":{"top_p":0.8},"think":false}}),
                json!({"data":{"content":[]}, "usage":{"model":"fabricated-alias"}})
            ),
        )
        .unwrap();
        let scan = scan_run_logs(dir.path());
        assert!(scan.returned_models.is_empty());
        assert!(scan.requests.is_empty());
        assert_eq!(scan.sampling.temperature, None);
        assert_eq!(scan.sampling.temperature_sent, Some(false));
        assert_eq!(scan.sampling.top_p, Some(0.8));
        assert_eq!(scan.sampling.top_p_sent, Some(true));
        assert_eq!(scan.sampling.reasoning, Some(false));
    }

    #[test]
    fn m1_sha256_file_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blob");
        std::fs::write(&path, b"permagent-eval-provenance").unwrap();
        let h1 = sha256_file(&path).unwrap();
        let h2 = sha256_file(&path).unwrap();
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);
    }
}
