//! Lane X5 (b10/b11: Django ships a `package.json` for its JS tooling, so any
//! "first manifest wins" choice picked Node in a Python repo): the pure,
//! ecosystem-aware picks shared by criterion grounding (`orchestrator.rs`),
//! the baseline-tests runner (`baseline_tests.rs`) and the generated
//! reproducer's language (`reproduce_step.rs`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::worktree_env::{self, Ecosystem};

/// How many files [`primary_ecosystem_in_dir`] looks at before it stops.
const WALK_FILE_CAP: usize = 2000;
/// Directories never walked: VCS data, dependencies, build output, virtualenvs.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
];

/// The ecosystem a detected check command belongs to, by its leading program.
/// `None` for `make` and anything unrecognised.
pub(crate) fn check_command_ecosystem(command: &str) -> Option<Ecosystem> {
    let first = command.split_whitespace().next()?;
    match first {
        "pytest" | "python" | "python3" | "tox" => Some(Ecosystem::Python),
        "cargo" => Some(Ecosystem::Rust),
        "npm" | "pnpm" | "yarn" | "node" | "npx" | "corepack" | "bun" => Some(Ecosystem::Node),
        "go" => Some(Ecosystem::Go),
        _ => None,
    }
}

/// X5a (b10): the first detected check command whose own ecosystem is one of
/// `ecosystems`. Pure; `None` when none matches.
pub(crate) fn check_command_for_ecosystems<'a>(
    check_commands: &'a [String],
    ecosystems: &BTreeSet<Ecosystem>,
) -> Option<&'a str> {
    check_commands
        .iter()
        .find(|command| {
            check_command_ecosystem(command).is_some_and(|eco| ecosystems.contains(&eco))
        })
        .map(String::as_str)
}

/// X5a: the ecosystem with the most source files in `files` (ties break to the
/// ecosystem table's order). `None` when no file is a source file. Manifests
/// are deliberately not counted: a stray `package.json` would outrank Python.
pub(crate) fn primary_ecosystem(files: &[String]) -> Option<Ecosystem> {
    let mut counts: BTreeMap<Ecosystem, usize> = BTreeMap::new();
    for file in files {
        if let Some(eco) = worktree_env::source_ecosystem_for_path(file) {
            *counts.entry(eco).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
        .map(|(eco, _)| eco)
}

/// X5b: [`primary_ecosystem`] over the source files under `dir`, walking at
/// most [`WALK_FILE_CAP`] files and skipping [`SKIP_DIRS`].
pub(crate) fn primary_ecosystem_in_dir(dir: &Path) -> Option<Ecosystem> {
    let mut files: Vec<String> = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    'walk: while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(entry.path());
                }
            } else if kind.is_file() {
                seen += 1;
                files.push(name);
                if seen >= WALK_FILE_CAP {
                    break 'walk;
                }
            }
        }
    }
    primary_ecosystem(&files)
}

/// X5b: true when `dir` carries a Python project marker (the same set the
/// reproducer step's language detection reads).
pub(crate) fn has_python_project_marker(dir: &Path) -> bool {
    [
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "pytest.ini",
        "tox.ini",
        "requirements.txt",
    ]
    .iter()
    .any(|marker| dir.join(marker).exists())
}

/// X5b: the ecosystem to use for `dir` when a choice among several detected
/// toolchains is needed: the hint paths' ecosystems first (the map/scout file
/// list), else the repo's primary ecosystem by source-file count. Empty when
/// neither can say.
pub(crate) fn preferred_ecosystems(dir: &Path, hint: &[String]) -> BTreeSet<Ecosystem> {
    let from_hint = super::developer::verify::changed_ecosystems(hint);
    if !from_hint.is_empty() {
        return from_hint;
    }
    primary_ecosystem_in_dir(dir).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x5b_primary_ecosystem_in_dir_counts_sources_and_skips_vendored_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("pkg")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/dep")).unwrap();
        std::fs::write(root.join("package.json"), "{}").unwrap();
        std::fs::write(root.join("pkg/a.py"), "").unwrap();
        std::fs::write(root.join("pkg/b.py"), "").unwrap();
        std::fs::write(root.join("x.js"), "").unwrap();
        // Vendored JS must not tip the count.
        for i in 0..5 {
            std::fs::write(root.join(format!("node_modules/dep/{i}.js")), "").unwrap();
        }
        assert_eq!(primary_ecosystem_in_dir(root), Some(Ecosystem::Python));
    }
}
