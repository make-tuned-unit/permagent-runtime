//! SWE-bench-Live as a task source (node X9a of
//! `recovery/harness-fix-2026-09-28/X9_SWE_BENCH_LIVE_PLAN.md`, sections 1-2).
//!
//! The Live dataset rows (`SWE-bench-Live/SWE-bench-Live`) differ from the
//! SWE-bench Verified rows [`crate::swebench`] consumes in four ways: no
//! `eval_script`, bare parser names (`pytest`), `difficulty` as a
//! `{files, hunks, lines}` struct, and per-instance images in the
//! `starryzhang` Docker Hub namespace (x86_64 only). This module adapts them
//! instead of forking the judge:
//!
//! 1. [`LiveSliceFile`] is the Live slice YAML (instance ids, dataset pin,
//!    optional image digests); [`load_live_rows`] reads the dataset export
//!    (`.jsonl` or a `.json` array; parquet is not read here).
//! 2. [`derive_slice`] turns the rows into a normal Verified-shaped slice
//!    (a [`SliceManifest`] plus its instances JSONL) with a synthesized
//!    `eval_script` ([`synthesize_eval_script`]) and a canonical parser name.
//!    Because the output is the shape `swe-judge`, `swe-rejudge`,
//!    `swe-replay` and `run` already load, none of them change.
//! 3. [`annotate_task_yaml`] appends the protocol facts the submission export
//!    needs (benchmark, subset, original instance id, created_at, image and
//!    digest) to each materialized `task.yaml`; `TaskSpec` ignores them.
//!
//! Task ids must be lowercase (`task::is_safe_id`), but Live ids can carry an
//! uppercase repo name (`Textualize__rich-1`), so the derived slice and the
//! task directory use the lowercased id and the original is kept in the
//! `instance_id:` fact (the export's `preds.json` key).

use crate::swebench::{LoadedSlice, SweInstance};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// `source:` value of a Live slice and of the derived [`SliceManifest`].
pub const LIVE_SOURCE: &str = "swe-bench-live";

/// Docker Hub namespace of the per-instance images.
pub const LIVE_IMAGE_PREFIX: &str = "starryzhang/sweb.eval.x86_64.";

/// Directory (under the tasks dir; dot-dirs are not tasks) holding the
/// derived slice YAML and instances JSONL the tasks' oracle argv points at.
pub const LIVE_SLICE_DIR: &str = ".swe-live";

/// Marker opening the facts block appended to a `task.yaml`.
const FACTS_MARKER: &str = "# --- swe-bench-live protocol facts";

/// A dataset list column: a real list, or (some exports) a JSON-encoded string.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StrList(pub Vec<String>);

impl<'de> Deserialize<'de> for StrList {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            List(Vec<String>),
            Text(String),
            Null(()),
        }
        Ok(StrList(match Raw::deserialize(d)? {
            Raw::List(v) => v,
            Raw::Null(()) => Vec::new(),
            Raw::Text(t) if t.trim().is_empty() => Vec::new(),
            Raw::Text(t) => serde_json::from_str::<Vec<String>>(&t).unwrap_or_else(|_| vec![t]),
        }))
    }
}

/// The `difficulty` struct of a Live row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct LiveDifficulty {
    #[serde(default)]
    pub files: u64,
    #[serde(default)]
    pub hunks: u64,
    #[serde(default)]
    pub lines: u64,
}

/// One row of `SWE-bench-Live/SWE-bench-Live`. Columns we never use (hints,
/// commit urls, issue numbers) are ignored, so they cannot reach a task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct LiveRow {
    pub instance_id: String,
    pub repo: String,
    pub base_commit: String,
    pub problem_statement: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub test_cmds: StrList,
    #[serde(default)]
    pub log_parser: String,
    #[serde(default)]
    pub test_patch: String,
    /// The gold patch. Read only so a loader can reject a row without one;
    /// it is never written to the derived slice.
    #[serde(default)]
    pub patch: String,
    #[serde(default, rename = "FAIL_TO_PASS")]
    pub fail_to_pass: StrList,
    #[serde(default, rename = "PASS_TO_PASS")]
    pub pass_to_pass: StrList,
    #[serde(default)]
    pub difficulty: Option<LiveDifficulty>,
    #[serde(default)]
    pub environment_setup_commit: Option<String>,
}

/// Read dataset rows from a `.jsonl` file or a `.json` array export.
pub fn parse_live_rows(text: &str, path_hint: &str) -> Result<Vec<LiveRow>> {
    let is_array = path_hint.ends_with(".json") || text.trim_start().starts_with('[');
    if is_array {
        return serde_json::from_str(text).context("parsing SWE-bench-Live JSON array");
    }
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            serde_json::from_str::<LiveRow>(l)
                .with_context(|| format!("SWE-bench-Live JSONL line {}", i + 1))
        })
        .collect()
}

/// [`parse_live_rows`] on a file; parquet is refused with the export recipe.
pub fn load_live_rows(path: &Path) -> Result<Vec<LiveRow>> {
    let name = path.to_string_lossy().into_owned();
    if name.ends_with(".parquet") {
        bail!(
            "{name}: parquet is not read here; export it first, e.g. \
             python -c \"import pandas as pd; pd.read_parquet('{name}').to_json('live.jsonl', \
             orient='records', lines=True)\""
        );
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse_live_rows(&text, &name)
}

/// The per-instance image repository: `__` becomes `_1776_`, lowercased.
pub fn live_image_name(instance_id: &str) -> String {
    format!(
        "{LIVE_IMAGE_PREFIX}{}",
        instance_id.replace("__", "_1776_").to_lowercase()
    )
}

/// Canonical upstream parser name (what `LogParser::from_name` accepts) for
/// a Live `log_parser` value. Live uses bare names, Verified `parse_log_*`.
pub fn live_parser_name(raw: &str) -> Result<String> {
    let bare = raw.trim().strip_prefix("parse_log_").unwrap_or(raw.trim());
    match bare {
        "pytest" | "pytest_options" | "pytest_v2" => Ok(format!("parse_log_{bare}")),
        other => bail!("unsupported SWE-bench-Live log_parser {other:?} (only pytest variants)"),
    }
}

/// A coarse bucket for the summary's by-difficulty table (the Verified
/// column is a time label; Live's struct is not bucketable raw).
pub fn difficulty_label(d: Option<&LiveDifficulty>) -> String {
    match d {
        None => String::new(),
        Some(d) if d.lines <= 10 => "small (<=10 lines)".to_string(),
        Some(d) if d.lines <= 50 => "medium (<=50 lines)".to_string(),
        Some(_) => "large (>50 lines)".to_string(),
    }
}

/// Paths a unified diff touches (`diff --git a/<p> b/<p>`, the b side).
fn patch_paths(patch: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in patch.lines() {
        if let Some((_, b)) = line
            .strip_prefix("diff --git a/")
            .and_then(|r| r.split_once(" b/"))
        {
            if !out.iter().any(|p| p == b) {
                out.push(b.to_string());
            }
        }
    }
    out
}

/// The eval script the judge runs after applying the candidate patch, in the
/// Verified shape: reset the test files, apply `test_patch`, run the commands
/// between the output markers, reset again. The per-file `git checkout` lines
/// are what `hidden_test_paths` reads, so a test file the agent also created
/// is stripped from the judged patch. Live's official script runs the same
/// commands bare in the image, so no environment is activated here (the
/// RepoLaunch images' interpreter is on PATH; confirm on the x86 host).
pub fn synthesize_eval_script(base_commit: &str, test_patch: &str, test_cmds: &[String]) -> String {
    use crate::swebench::{END_TEST_OUTPUT, START_TEST_OUTPUT};
    let paths = patch_paths(test_patch);
    let mut delim = "EOF_PERMAGENT_TEST_PATCH".to_string();
    while test_patch.contains(&delim) {
        delim.push('_');
    }
    let mut s = String::from("#!/bin/bash\nset -uxo pipefail\ncd /testbed\n");
    s.push_str("git config --global --add safe.directory /testbed\n");
    for p in &paths {
        s.push_str(&format!("git checkout {base_commit} -- {p}\n"));
    }
    s.push_str(&format!("git apply -v - <<'{delim}'\n{test_patch}"));
    if !test_patch.ends_with('\n') {
        s.push('\n');
    }
    s.push_str(&format!("{delim}\n: '{START_TEST_OUTPUT}'\n"));
    for c in test_cmds {
        s.push_str(c);
        s.push('\n');
    }
    s.push_str(&format!(": '{END_TEST_OUTPUT}'\n"));
    for p in &paths {
        s.push_str(&format!("git checkout {base_commit} -- {p}\n"));
    }
    s
}

/// One instance of a Live slice YAML.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LiveEntry {
    pub instance_id: String,
    /// `sha256:<64 hex>` from the Docker Hub tags API; optional (X9 plan
    /// section 2), but a submitted run must have it.
    #[serde(default)]
    pub image_digest: String,
    #[serde(default)]
    pub image_compressed_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LiveDatasetPin {
    pub repo: String,
    /// 40-hex dataset commit (a moving branch is not a pin).
    pub revision: String,
    #[serde(default)]
    pub file: Option<String>,
}

/// The Live slice YAML: `id`, `source: swe-bench-live`, `subset`, `dataset`
/// pin, optional `dataset_file`, and `instances` (id + optional digest).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LiveSliceFile {
    pub id: String,
    /// Must be `swe-bench-live`.
    pub source: String,
    /// Leaderboard subset the run is for (`lite`, `verified`, `full`, ...).
    pub subset: String,
    pub dataset: LiveDatasetPin,
    /// Local JSONL/JSON export of the dataset, relative to the YAML; the
    /// `--dataset` flag overrides it.
    #[serde(default)]
    pub dataset_file: Option<String>,
    pub instances: Vec<LiveEntry>,
}

impl LiveSliceFile {
    pub fn from_yaml(text: &str) -> Result<Self> {
        let s: LiveSliceFile =
            serde_yaml::from_str(text).context("parsing SWE-bench-Live slice YAML")?;
        if s.source != LIVE_SOURCE {
            bail!("slice {:?}: source must be {LIVE_SOURCE:?}", s.id);
        }
        if s.instances.is_empty() {
            bail!("slice {:?} lists no instances", s.id);
        }
        Ok(s)
    }
}

/// What the export (X9c) reads back from a materialized task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveFacts {
    pub benchmark: String,
    pub subset: String,
    /// The dataset's own id (the `preds.json` key); the task id is its lowercase.
    pub instance_id: String,
    pub created_at: String,
    pub image: String,
    pub image_digest: Option<String>,
    pub dataset_repo: String,
    pub dataset_revision: String,
    pub difficulty: Option<LiveDifficulty>,
}

/// A Live slice resolved against its dataset rows.
#[derive(Debug, Clone)]
pub struct DerivedSlice {
    pub manifest_yaml: String,
    pub instances_jsonl: String,
    /// Keyed by the (lowercase) task id.
    pub facts: BTreeMap<String, LiveFacts>,
}

/// Name of the derived instances JSONL next to the derived slice YAML.
fn derived_jsonl_name(slice_id: &str) -> String {
    format!("{slice_id}.instances.jsonl")
}

/// Resolve `slice` against `rows` into the Verified-shaped slice + JSONL.
/// Pure: `only` (original or lowercase ids; empty = all) narrows the output.
pub fn derive_slice(
    slice: &LiveSliceFile,
    rows: &[LiveRow],
    only: &[String],
) -> Result<DerivedSlice> {
    let by_id: BTreeMap<&str, &LiveRow> =
        rows.iter().map(|r| (r.instance_id.as_str(), r)).collect();
    let wanted: HashSet<String> = only.iter().map(|s| s.to_lowercase()).collect();
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    let mut jsonl = String::new();
    let mut facts = BTreeMap::new();
    for e in &slice.instances {
        let task_id = e.instance_id.to_lowercase();
        if !seen.insert(task_id.clone()) {
            bail!(
                "instance {:?} is listed twice (ids are compared lowercase)",
                e.instance_id
            );
        }
        if !wanted.is_empty() && !wanted.contains(&task_id) {
            continue;
        }
        let row = by_id.get(e.instance_id.as_str()).with_context(|| {
            format!(
                "instance {:?} has no row in the dataset file",
                e.instance_id
            )
        })?;
        let parser = live_parser_name(&row.log_parser)
            .with_context(|| format!("instance {:?}", e.instance_id))?;
        if row.test_cmds.0.is_empty() {
            bail!("instance {:?}: test_cmds is empty", e.instance_id);
        }
        if row.test_patch.trim().is_empty() {
            bail!("instance {:?}: test_patch is empty", e.instance_id);
        }
        let image = live_image_name(&e.instance_id);
        let label = difficulty_label(row.difficulty.as_ref());
        let inst = SweInstance {
            instance_id: task_id.clone(),
            repo: row.repo.clone(),
            base_commit: row.base_commit.clone(),
            problem_statement: row.problem_statement.clone(),
            difficulty: label.clone(),
            version: String::new(),
            test_patch: row.test_patch.clone(),
            eval_script: synthesize_eval_script(
                &row.base_commit,
                &row.test_patch,
                &row.test_cmds.0,
            ),
            log_parser: parser,
            fail_to_pass: row.fail_to_pass.0.clone(),
            pass_to_pass: row.pass_to_pass.0.clone(),
        };
        jsonl.push_str(&serde_json::to_string(&inst)?);
        jsonl.push('\n');
        let mut entry = serde_json::json!({
            "instance_id": task_id,
            "role": "core",
            "repo": row.repo,
            "difficulty": label,
            "base_commit": row.base_commit,
            "image": image,
            "image_digest": e.image_digest,
        });
        if let Some(b) = e.image_compressed_bytes {
            entry["image_compressed_bytes"] = b.into();
        }
        entries.push(entry);
        facts.insert(
            task_id,
            LiveFacts {
                benchmark: LIVE_SOURCE.to_string(),
                subset: slice.subset.clone(),
                instance_id: e.instance_id.clone(),
                created_at: row.created_at.clone(),
                image,
                image_digest: (!e.image_digest.is_empty()).then(|| e.image_digest.clone()),
                dataset_repo: slice.dataset.repo.clone(),
                dataset_revision: slice.dataset.revision.clone(),
                difficulty: row.difficulty.clone(),
            },
        );
    }
    if entries.is_empty() {
        bail!("slice {:?}: no instance selected", slice.id);
    }
    let manifest = serde_json::json!({
        "id": slice.id,
        "source": LIVE_SOURCE,
        "subset": slice.subset,
        "instances_file": derived_jsonl_name(&slice.id),
        "dataset": {
            "repo": slice.dataset.repo,
            "revision": slice.dataset.revision,
            "file": slice.dataset.file,
        },
        "instances": entries,
    });
    Ok(DerivedSlice {
        manifest_yaml: format!(
            "# Derived by `permagent-eval swe-live-materialize` from {}; do not edit.\n{}",
            slice.id,
            serde_yaml::to_string(&manifest).context("serializing derived slice")?
        ),
        instances_jsonl: jsonl,
        facts,
    })
}

/// The result of [`prepare`]: the loaded derived slice and its facts.
pub struct PreparedLive {
    pub slice: LoadedSlice,
    pub facts: BTreeMap<String, LiveFacts>,
}

/// Read the Live slice YAML and dataset file, write the derived slice under
/// `<out>/.swe-live/`, and load it back through [`LoadedSlice::load`] (the
/// same cross-checks `swe-judge` will apply later).
pub fn prepare(
    slice_path: &Path,
    dataset: Option<&Path>,
    out_dir: &Path,
    only: &[String],
) -> Result<PreparedLive> {
    let text = std::fs::read_to_string(slice_path)
        .with_context(|| format!("reading {}", slice_path.display()))?;
    let slice =
        LiveSliceFile::from_yaml(&text).with_context(|| format!("in {}", slice_path.display()))?;
    let dataset_path: PathBuf = match (dataset, &slice.dataset_file) {
        (Some(p), _) => p.to_path_buf(),
        (None, Some(f)) => slice_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(f),
        (None, None) => bail!("no dataset file: pass --dataset or set dataset_file in the slice"),
    };
    let rows = load_live_rows(&dataset_path)?;
    let derived = derive_slice(&slice, &rows, only)?;
    let dir = out_dir.join(LIVE_SLICE_DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::write(
        dir.join(derived_jsonl_name(&slice.id)),
        &derived.instances_jsonl,
    )?;
    let yaml_path = dir.join(format!("{}.yaml", slice.id));
    std::fs::write(&yaml_path, &derived.manifest_yaml)?;
    let loaded = LoadedSlice::load(&yaml_path)?;
    Ok(PreparedLive {
        slice: loaded,
        facts: derived.facts,
    })
}

/// Append the protocol facts to a materialized `task.yaml` (idempotent: a
/// previous block is replaced; `materialize` rewrites the file on refresh).
pub fn annotate_task_yaml(task_yaml: &Path, facts: &LiveFacts) -> Result<()> {
    let text = std::fs::read_to_string(task_yaml)
        .with_context(|| format!("reading {}", task_yaml.display()))?;
    let base = text.split(FACTS_MARKER).next().unwrap_or("").trim_end();
    let block = serde_yaml::to_string(facts).context("serializing live facts")?;
    let out = format!("{base}\n{FACTS_MARKER} (X9a; read by the submission export) ---\n{block}");
    let tmp = task_yaml.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, out).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, task_yaml).with_context(|| format!("renaming {}", task_yaml.display()))
}

/// Annotate every written task under `out_dir` from `facts`.
pub fn annotate_tasks(
    out_dir: &Path,
    written: &[String],
    facts: &BTreeMap<String, LiveFacts>,
) -> Result<()> {
    for id in written {
        let f = facts
            .get(id)
            .with_context(|| format!("no live facts for task {id:?}"))?;
        annotate_task_yaml(&out_dir.join(id).join("task.yaml"), f)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swebench::{
        evaluate_log, grade, LogParser, SliceManifest, END_TEST_OUTPUT, START_TEST_OUTPUT,
    };

    const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
    const TEST_PATCH: &str = "diff --git a/tests/test_x.py b/tests/test_x.py\n--- a/tests/test_x.py\n+++ b/tests/test_x.py\n@@ -1 +1,2 @@\n a\n+def test_new(): pass\n";

    fn row_json(id: &str) -> String {
        serde_json::json!({
            "instance_id": id, "repo": "Org/Repo", "base_commit": BASE,
            "problem_statement": "Fix the thing.", "created_at": "2025-03-01T00:00:00Z",
            "test_cmds": ["pytest -rA tests/test_x.py"], "log_parser": "pytest",
            "test_patch": TEST_PATCH, "patch": "gold",
            "FAIL_TO_PASS": ["tests/test_x.py::test_new"],
            "PASS_TO_PASS": ["tests/test_x.py::test_old"],
            "difficulty": {"files": 1, "hunks": 1, "lines": 4},
            "hints_text": "SECRET HINT",
        })
        .to_string()
    }

    fn slice_yaml(ids: &[&str]) -> String {
        let mut s = format!(
            "id: swe-live-test\nsource: swe-bench-live\nsubset: lite\ndataset:\n  repo: SWE-bench-Live/SWE-bench-Live\n  revision: {BASE}\ninstances:\n"
        );
        for id in ids {
            s.push_str(&format!("- instance_id: {id}\n"));
        }
        s
    }

    #[test]
    fn x9a_minimal_row_parses_with_defaults_and_both_file_shapes() {
        let minimal =
            r#"{"instance_id":"a__b-1","repo":"a/b","base_commit":"x","problem_statement":"p"}"#;
        let rows = parse_live_rows(minimal, "m.jsonl").unwrap();
        assert!(rows[0].test_cmds.0.is_empty() && rows[0].difficulty.is_none());
        assert!(rows[0].fail_to_pass.0.is_empty() && rows[0].log_parser.is_empty());
        let full = parse_live_rows(&row_json("a__b-1"), "f.jsonl").unwrap();
        assert_eq!(
            full[0].difficulty,
            Some(LiveDifficulty {
                files: 1,
                hunks: 1,
                lines: 4
            })
        );
        assert_eq!(full[0].fail_to_pass.0, vec!["tests/test_x.py::test_new"]);
        let array = format!("[{}]", row_json("a__b-1"));
        assert_eq!(parse_live_rows(&array, "f.json").unwrap().len(), 1);
        // A JSON-encoded list column (some parquet exports) is decoded.
        let enc = r#"{"instance_id":"i","repo":"r","base_commit":"b","problem_statement":"p","FAIL_TO_PASS":"[\"t1\",\"t2\"]"}"#;
        assert_eq!(
            parse_live_rows(enc, "e.jsonl").unwrap()[0].fail_to_pass.0,
            vec!["t1", "t2"]
        );
        assert!(load_live_rows(Path::new("x.parquet"))
            .unwrap_err()
            .to_string()
            .contains("export"));
    }

    #[test]
    fn x9a_image_name_maps_double_underscore_and_lowercases() {
        assert_eq!(
            live_image_name("amoffat__sh-744"),
            "starryzhang/sweb.eval.x86_64.amoffat_1776_sh-744"
        );
        assert_eq!(
            live_image_name("Textualize__Rich-1234"),
            "starryzhang/sweb.eval.x86_64.textualize_1776_rich-1234"
        );
    }

    #[test]
    fn x9a_parser_names_map_to_the_registry() {
        for raw in ["pytest", "parse_log_pytest"] {
            let n = live_parser_name(raw).unwrap();
            assert_eq!(LogParser::from_name(&n), Some(LogParser::Pytest));
        }
        assert!(live_parser_name("jest").is_err());
    }

    #[test]
    fn x9a_eval_script_has_patch_commands_and_judge_markers() {
        let cmds = vec![
            "pip install -e .".to_string(),
            "pytest -rA tests/test_x.py".to_string(),
        ];
        let s = synthesize_eval_script(BASE, TEST_PATCH, &cmds);
        assert!(s.contains("git apply -v - <<'EOF_PERMAGENT_TEST_PATCH'"));
        assert!(s.contains("+def test_new(): pass"));
        assert!(s.contains("pip install -e .\npytest -rA tests/test_x.py\n"));
        assert!(s.find(START_TEST_OUTPUT).unwrap() < s.find("pytest -rA").unwrap());
        assert!(s.find("pytest -rA").unwrap() < s.find(END_TEST_OUTPUT).unwrap());
        // The judge's stripper reads these checkout lines and the diff header.
        let hidden = crate::swebench::hidden_test_paths(&s);
        assert!(hidden.contains("tests/test_x.py"));
        // A pytest -rA log between the markers grades through the shared path.
        let log = format!(
            "{START_TEST_OUTPUT}\nPASSED tests/test_x.py::test_new\nPASSED tests/test_x.py::test_old\n{END_TEST_OUTPUT}\n"
        );
        let map = evaluate_log(&log, LogParser::Pytest).unwrap();
        let g = grade(
            &map,
            &["tests/test_x.py::test_new".into()],
            &["tests/test_x.py::test_old".into()],
        );
        assert!(g.resolved);
    }

    #[test]
    fn x9a_derive_slice_loads_as_a_verified_shaped_slice_without_hidden_data_leaks() {
        let slice = LiveSliceFile::from_yaml(&slice_yaml(&["Org__Repo-1"])).unwrap();
        let rows = parse_live_rows(&row_json("Org__Repo-1"), "r.jsonl").unwrap();
        let d = derive_slice(&slice, &rows, &[]).unwrap();
        let manifest = SliceManifest::from_yaml(&d.manifest_yaml).unwrap();
        // Lowercase task id; empty digest allowed only for source swe-bench-live.
        assert_eq!(manifest.instances[0].instance_id, "org__repo-1");
        assert_eq!(
            manifest.instances[0].image_ref(),
            "starryzhang/sweb.eval.x86_64.org_1776_repo-1"
        );
        let rows = crate::swebench::parse_instances_jsonl(&d.instances_jsonl).unwrap();
        let loaded = LoadedSlice::from_parts(manifest, PathBuf::from("/s.yaml"), rows).unwrap();
        let inst = loaded.instance("org__repo-1").unwrap();
        assert_eq!(inst.log_parser, "parse_log_pytest");
        assert_eq!(inst.difficulty, "small (<=10 lines)");
        assert!(!d.instances_jsonl.contains("SECRET HINT") && !d.instances_jsonl.contains("gold"));
        let f = &d.facts["org__repo-1"];
        assert_eq!(
            (f.instance_id.as_str(), f.subset.as_str()),
            ("Org__Repo-1", "lite")
        );
        assert_eq!(f.created_at, "2025-03-01T00:00:00Z");
        // A digest pin flows to the image ref; a bad one is rejected by the shared validator.
        let pinned = format!(
            "{}  image_digest: sha256:{}\n",
            slice_yaml(&["a__b-1"]),
            "a".repeat(64)
        );
        let slice = LiveSliceFile::from_yaml(&pinned).unwrap();
        let rows = parse_live_rows(&row_json("a__b-1"), "r.jsonl").unwrap();
        let d = derive_slice(&slice, &rows, &[]).unwrap();
        assert!(SliceManifest::from_yaml(&d.manifest_yaml)
            .unwrap()
            .instances[0]
            .image_ref()
            .ends_with(&format!("@sha256:{}", "a".repeat(64))));
        let stray = SliceManifest::from_yaml(&d.manifest_yaml.replace("sha256:", "bogus:"));
        assert!(stray.is_err());
    }

    #[test]
    fn x9a_derive_rejects_missing_rows_duplicates_and_unsupported_parsers() {
        let slice = LiveSliceFile::from_yaml(&slice_yaml(&["a__b-1"])).unwrap();
        assert!(derive_slice(&slice, &[], &[])
            .unwrap_err()
            .to_string()
            .contains("no row"));
        let dup = LiveSliceFile::from_yaml(&slice_yaml(&["A__b-1", "a__b-1"])).unwrap();
        let rows = parse_live_rows(&row_json("A__b-1"), "r.jsonl").unwrap();
        assert!(derive_slice(&dup, &rows, &[])
            .unwrap_err()
            .to_string()
            .contains("twice"));
        let mut r = parse_live_rows(&row_json("a__b-1"), "r.jsonl").unwrap();
        r[0].log_parser = "jest".into();
        assert!(derive_slice(&slice, &r, &[]).is_err());
        assert!(LiveSliceFile::from_yaml(
            &slice_yaml(&["a__b-1"]).replace("swe-bench-live", "other")
        )
        .is_err());
    }

    #[test]
    fn x9a_task_yaml_facts_are_appended_idempotently_and_task_spec_still_parses() {
        let slice = LiveSliceFile::from_yaml(&slice_yaml(&["Org__Repo-1"])).unwrap();
        let rows = parse_live_rows(&row_json("Org__Repo-1"), "r.jsonl").unwrap();
        let d = derive_slice(&slice, &rows, &[]).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("org__repo-1");
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = dir.join("task.yaml");
        std::fs::write(
            &yaml,
            "id: org__repo-1\ntitle: t\ncategory: swe-bench\nprompt: p\ntest: [/bin/true]\n",
        )
        .unwrap();
        let facts = &d.facts["org__repo-1"];
        annotate_task_yaml(&yaml, facts).unwrap();
        annotate_task_yaml(&yaml, facts).unwrap();
        let text = std::fs::read_to_string(&yaml).unwrap();
        assert_eq!(text.matches(FACTS_MARKER).count(), 1);
        assert!(text.contains("benchmark: swe-bench-live") && text.contains("subset: lite"));
        assert!(
            text.contains("created_at: '2025-03-01T00:00:00Z'")
                || text.contains("created_at: 2025-03-01T00:00:00Z")
        );
        assert!(text.contains("image: starryzhang/sweb.eval.x86_64.org_1776_repo-1"));
        let spec = crate::task::TaskSpec::from_yaml(&text).unwrap();
        assert_eq!(spec.id, "org__repo-1");
        let back: LiveFacts = serde_yaml::from_str(
            text.split(FACTS_MARKER)
                .nth(1)
                .unwrap()
                .split_once('\n')
                .unwrap()
                .1,
        )
        .unwrap();
        assert_eq!(&back, facts);
    }
}
