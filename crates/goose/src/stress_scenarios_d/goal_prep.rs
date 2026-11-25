//! Inferred failure 1: "Prepared worktree is not pristine before execution"
//! (4 of 7 live goal attempts, all `claude_code`, 2026-10-14..19), and
//! "Prepared worker discarded before execution" (1).
//!
//! The live cause was the engine's own marker directory (`.permagent/`:
//! mcp-bridge.json, worker-policy.sh, worker-settings.json, written into the
//! worktree by `goal_engine::write_worker_policy_settings` and
//! `write_mcp_bridge_config`) counting as dirt. `goal_candidates` now excludes
//! `WORKER_MARKER_DIR` (fix 2026-10-19). These scenarios rebuild the live
//! conditions with real `git worktree add` worktrees and the same marker files.

use crate::goal_candidates::{validate_prepared_head, WORKER_MARKER_DIR};
use permagent_stress::{scenario, Sandbox, Spec};
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Stress")
        .env("GIT_AUTHOR_EMAIL", "s@example.invalid")
        .env("GIT_COMMITTER_NAME", "Stress")
        .env("GIT_COMMITTER_EMAIL", "s@example.invalid")
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// An external project folder: repo at `<work>/projects/app`, goal worktree at
/// `<work>/projects/.permagent-goal-worktrees/<session>` (the native layout,
/// goal_attempts.rs:309). Returns (repo, worktree, head).
fn project_and_worktree(sb: &Sandbox, tracked_marker: bool) -> (PathBuf, PathBuf, String) {
    let repo = sb.work_dir().join("projects").join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("main.py"), "print('hi')\n").unwrap();
    if tracked_marker {
        std::fs::create_dir_all(repo.join(WORKER_MARKER_DIR)).unwrap();
        std::fs::write(repo.join(WORKER_MARKER_DIR).join("worker-settings.json"), "{\"old\":true}").unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let wt = repo.parent().unwrap().join(".permagent-goal-worktrees").join("session-1");
    std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git(&repo, &["worktree", "add", "-q", "--detach", wt.to_str().unwrap(), &head]);
    (repo, std::fs::canonicalize(wt).unwrap(), head)
}

/// What the claude_code engine writes into the worktree before the attempt is
/// validated (goal_engine.rs write_worker_policy_settings / write_mcp_bridge_config).
fn write_engine_markers(wt: &Path) {
    let dir = wt.join(WORKER_MARKER_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("worker-policy.sh"), "#!/bin/bash\nexit 0\n").unwrap();
    std::fs::write(dir.join("worker-settings.json"), "{\"hooks\":{}}").unwrap();
    std::fs::write(dir.join("mcp-bridge.json"), "{\"mcpServers\":{}}").unwrap();
}

#[test]
fn fresh_repo_goal_worktree_with_engine_markers_is_pristine() {
    scenario!(Spec::new("goal_engine", 10, 120), |sb| async move {
        let (_repo, wt, head) = project_and_worktree(&sb, false);
        write_engine_markers(&wt);
        validate_prepared_head(&wt, Some(&head)).await.expect("fresh repo: worktree must validate");
        assert!(wt.join(WORKER_MARKER_DIR).join("mcp-bridge.json").exists());
    });
}

/// Dirty main checkout (uncommitted tracked edit + untracked file + staged
/// file): the worktree is cut from the committed head, so it must still be
/// pristine, and the owner's dirt must stay untouched.
#[test]
fn dirty_main_checkout_does_not_make_the_prepared_worktree_dirty() {
    scenario!(Spec::new("goal_engine", 10, 120), |sb| async move {
        let (repo, wt, head) = project_and_worktree(&sb, false);
        std::fs::write(repo.join("main.py"), "print('owner is mid-edit')\n").unwrap();
        std::fs::write(repo.join("scratch.txt"), "untracked").unwrap();
        std::fs::write(repo.join("staged.txt"), "staged").unwrap();
        git(&repo, &["add", "staged.txt"]);
        let status_before = git(&repo, &["status", "--porcelain"]);
        write_engine_markers(&wt);
        validate_prepared_head(&wt, Some(&head))
            .await
            .expect("dirty main checkout: worktree must validate, or be refused with a readable reason");
        assert_eq!(git(&repo, &["status", "--porcelain"]), status_before, "owner's dirt was touched");
    });
}

/// The marker dir is TRACKED in the project (an earlier run was committed):
/// the engine overwrites the tracked file, and that must not read as dirt.
#[test]
fn a_tracked_marker_dir_rewritten_by_the_engine_is_not_dirt() {
    scenario!(Spec::new("goal_engine", 10, 120), |sb| async move {
        let (_repo, wt, head) = project_and_worktree(&sb, true);
        write_engine_markers(&wt);
        validate_prepared_head(&wt, Some(&head)).await.expect("tracked marker dir must not block start");
    });
}

/// Negative control, and the owner-readability criterion: a real stray file
/// refuses, naming the file, and never names the engine's own marker dir.
#[test]
fn a_real_stray_file_is_refused_with_a_readable_reason() {
    scenario!(Spec::new("goal_engine", 10, 120), |sb| async move {
        let (_repo, wt, head) = project_and_worktree(&sb, false);
        write_engine_markers(&wt);
        std::fs::write(wt.join("stray.txt"), "x").unwrap();
        let err = validate_prepared_head(&wt, Some(&head)).await.unwrap_err().to_string();
        assert!(err.contains("Prepared worktree is not pristine before execution"), "{err}");
        assert!(err.contains("stray.txt"), "{err}");
        assert!(!err.contains(WORKER_MARKER_DIR), "{err}");
    });
}

/// A worktree not at the native input head (the 'discarded'/stale shape) is refused.
#[test]
fn a_worktree_that_moved_off_the_input_head_is_refused() {
    scenario!(Spec::new("goal_engine", 10, 120), |sb| async move {
        let (_repo, wt, head) = project_and_worktree(&sb, false);
        std::fs::write(wt.join("new.txt"), "n").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", "drift"]);
        let err = validate_prepared_head(&wt, Some(&head)).await.unwrap_err().to_string();
        assert!(err.contains("does not start at the native input head"), "{err}");
    });
}
