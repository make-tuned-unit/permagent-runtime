//! git_steward sweep scenarios (compiled inside the permagentd bin crate).
//! Fixtures are temporary repos with a temporary bare `origin`; `gh` is a
//! scripted shim; nothing leaves the sandbox.

use super::sweep_once;
use crate::state::AppState;
use permagent::decisions::{self, DecisionAnswer, ACTOR_JESSE};
use permagent::projects::{self, CreateProject};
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

/// main pushed to a bare origin; each of `merged` is a branch merged into main
/// (and main pushed); each of `unmerged` has an extra commit not in main.
fn fixture_repo(work: &Path, merged: &[&str], unmerged: &[&str]) -> PathBuf {
    let origin = work.join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "--bare", "-b", "main"]);
    let repo = work.join("proj");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&repo, &["push", "-q", "-u", "origin", "main"]);
    for b in merged {
        git(&repo, &["checkout", "-q", "-b", b]);
        std::fs::write(repo.join(format!("f-{}", b.replace('/', "_").replace(['$', '(', ')', ';'], "_"))), "x").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "work"]);
        git(&repo, &["checkout", "-q", "main"]);
        git(&repo, &["merge", "-q", "--no-ff", b, "-m", "merge"]);
    }
    git(&repo, &["push", "-q", "origin", "main"]);
    for b in merged {
        git(&repo, &["push", "-q", "origin", b]);
    }
    for b in unmerged {
        git(&repo, &["checkout", "-q", "-b", b]);
        std::fs::write(repo.join(format!("u-{}", b.replace('/', "_"))), "x").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "unmerged work"]);
        git(&repo, &["checkout", "-q", "main"]);
    }
    repo
}

fn refs(repo: &Path) -> String {
    format!(
        "{}\nHEAD={}",
        git(repo, &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"]),
        git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])
    )
}

struct Fx {
    state: std::sync::Arc<AppState>,
    pool: sqlx::Pool<sqlx::Sqlite>,
}

async fn setup(sb: &Sandbox, root: &Path) -> Fx {
    permagent::config::base::forbid_real_side_effects();
    sb.script_shim("gh", "exit 1");
    let state = AppState::new(true).await.unwrap();
    let pool = state.session_manager().pool_clone().await.unwrap();
    permagent::session::spectral_schema::apply_briefings_schema(&pool).await.unwrap();
    let fx = Fx { state, pool };
    add_project(&fx, root).await;
    fx
}

/// A new project sorts first in the rotation (never scanned), so the next sweep takes it.
async fn add_project(fx: &Fx, root: &Path) {
    let pool = &fx.pool;
    projects::create_project(
        &pool,
        CreateProject {
            name: root.file_name().unwrap().to_string_lossy().to_string(),
            root_path: Some(root.to_string_lossy().to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn proposals(fx: &Fx) -> Vec<(String, String, String)> {
    sqlx::query_as::<_, (String, Option<String>, String)>(
        "SELECT json_extract(payload_json,'$.action_class'), json_extract(payload_json,'$.repo_target.branch'), headline
         FROM decisions WHERE kind='risk_gate' ORDER BY created_at, id",
    )
    .fetch_all(&fx.pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(a, b, h)| (a, b.unwrap_or_default(), h))
    .collect()
}

async fn briefing_count(fx: &Fx, kind: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM agent_briefings WHERE kind = ?")
        .bind(kind)
        .fetch_one(&fx.pool)
        .await
        .unwrap()
}

/// G1 + G2: 3 merged branches + 1 reapable worktree -> exactly 4 decisions;
/// the repo is untouched; a second sweep proposes nothing new (anti-nag).
#[test]
fn sweep_proposes_each_merged_branch_and_worktree_once_and_never_mutates_the_repo() {
    scenario!(Spec::new("git_steward", 10, 240), |sb| async move {
        let repo = fixture_repo(&sb.work_dir(), &["feat/a", "feat/b", "feat/c", "wt/done"], &[]);
        let wt = sb.work_dir().join("wt-done");
        git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap(), "wt/done"]);
        let before = refs(&repo);
        let fx = setup(&sb, &repo).await;
        sweep_once(&fx.state).await.unwrap();
        let p = proposals(&fx).await;
        eprintln!("STRESS-EVIDENCE g1 proposals={p:?}");
        assert_eq!(p.iter().filter(|x| x.0 == "repo_branch_delete").count(), 3, "{p:?}");
        assert_eq!(p.iter().filter(|x| x.0 == "repo_worktree_reap").count(), 1, "{p:?}");
        assert_eq!(refs(&repo), before, "the sweep must never mutate the repository");
        // second sweep: rotation advanced, nothing new
        sweep_once(&fx.state).await.unwrap();
        assert_eq!(proposals(&fx).await.len(), 4, "anti-nag: no new decisions on the second sweep");
    });
}

/// G3: unmerged, protected and checked-out branches are never proposed.
#[test]
fn unmerged_protected_and_checked_out_branches_are_never_proposed() {
    scenario!(Spec::new("git_steward", 10, 240), |sb| async move {
        let repo = fixture_repo(&sb.work_dir(), &["release/1.0", "feat/checked-out"], &["feat/unmerged"]);
        git(&repo, &["checkout", "-q", "feat/checked-out"]);
        let fx = setup(&sb, &repo).await;
        sweep_once(&fx.state).await.unwrap();
        let p = proposals(&fx).await;
        eprintln!("STRESS-EVIDENCE g3 proposals={p:?}");
        assert!(p.is_empty(), "nothing here is safe to propose: {p:?}");
    });
}

/// G4: approve after the branch gained a commit -> apply re-verifies and refuses.
#[test]
fn approving_after_the_branch_gained_a_commit_deletes_nothing() {
    scenario!(Spec::new("git_steward", 10, 240), |sb| async move {
        let repo = fixture_repo(&sb.work_dir(), &["feat/late"], &[]);
        let fx = setup(&sb, &repo).await;
        sweep_once(&fx.state).await.unwrap();
        let id: String = sqlx::query_scalar("SELECT id FROM decisions WHERE kind='risk_gate' LIMIT 1")
            .fetch_one(&fx.pool)
            .await
            .unwrap();
        // The world changes between proposal and approval.
        git(&repo, &["checkout", "-q", "feat/late"]);
        std::fs::write(repo.join("late.txt"), "new work").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "new work after the proposal"]);
        git(&repo, &["checkout", "-q", "main"]);
        decisions::answer_decision(
            &fx.pool,
            &id,
            &DecisionAnswer { answer: "approve".into(), ..Default::default() },
            ACTOR_JESSE,
        )
        .await
        .map_err(|e| format!("{e:?}"))
        .unwrap();
        permagent::decisions_effects::drain_effect_outbox(&fx.pool).await.unwrap();
        let heads = git(&repo, &["for-each-ref", "refs/heads/feat/late"]);
        assert!(!heads.is_empty(), "the branch with unmerged new work was deleted");
    });
}

/// G6: a project whose root is not a repo / does not exist is skipped, the
/// rotation still advances, nothing is filed, no panic.
#[test]
fn non_repo_and_missing_roots_are_skipped_and_stamped() {
    scenario!(Spec::new("git_steward", 10, 240), |sb| async move {
        let first = sb.work_dir().join("plain");
        std::fs::create_dir_all(&first).unwrap();
        let fx = setup(&sb, &first).await;
        for (i, root) in [first, sb.work_dir().join("gone")].into_iter().enumerate() {
            if i == 1 {
                std::fs::create_dir_all(&root).unwrap();
                add_project(&fx, &root).await;
                std::fs::remove_dir_all(&root).unwrap(); // the folder vanishes after the project exists
            }
            sweep_once(&fx.state).await.unwrap();
            assert!(proposals(&fx).await.is_empty());
            assert_eq!(briefing_count(&fx, "repo_health_alert").await, 0);
            let meta: String = sqlx::query_scalar(
                "SELECT metadata_json FROM projects WHERE name = ?",
            )
            .bind(root.file_name().unwrap().to_string_lossy().to_string())
            .fetch_one(&fx.pool)
            .await
            .unwrap();
            assert!(meta.contains("steward_last_scan"), "rotation did not advance: {meta}");
        }
    });
}

/// G7: `gh` unauthenticated or returning garbage -> CI is not checked, and the
/// sweep never claims a CI state: no alert about CI is filed.
#[test]
fn gh_absent_or_garbage_never_produces_a_ci_claim() {
    scenario!(Spec::new("git_steward", 10, 240), |sb| async move {
        let w0 = sb.work_dir().join("r0");
        std::fs::create_dir_all(&w0).unwrap();
        let fx = setup(&sb, &fixture_repo(&w0, &[], &[])).await;
        for (i, body) in ["exit 1", "echo 'not json at all'", "echo '[{\"conclusion\":null}]'"].iter().enumerate() {
            if i > 0 {
                let work = sb.work_dir().join(format!("r{i}"));
                std::fs::create_dir_all(&work).unwrap();
                add_project(&fx, &fixture_repo(&work, &[], &[])).await;
            }
            sb.script_shim("gh", body);
            sweep_once(&fx.state).await.unwrap();
            assert_eq!(briefing_count(&fx, "repo_health_alert").await, 0, "case {i}: CI claim from nothing");
        }
    });
}

/// G10: shell metacharacters in branch names never execute; the headline stays
/// within 80 chars; the exact branch name is carried.
#[test]
fn hostile_branch_names_are_data_not_commands() {
    scenario!(Spec::new("git_steward", 10, 240), |sb| async move {
        let names = ["feat/x;touch-pwned", "feat/$(touch-pwned)", "feat/üñí-ß-名前", "feat/very-long-name-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"];
        let repo = fixture_repo(&sb.work_dir(), &names, &[]);
        let fx = setup(&sb, &repo).await;
        sweep_once(&fx.state).await.unwrap();
        let p = proposals(&fx).await;
        assert_eq!(p.len(), names.len(), "{p:?}");
        for (_, branch, headline) in &p {
            assert!(names.contains(&branch.as_str()), "{branch}");
            assert!(headline.chars().count() <= 80, "{headline}");
        }
        assert!(!repo.join("pwned").exists() && !sb.work_dir().join("pwned").exists());
    });
}

/// G9: 40 merged branches in one repo must not become 40 approvals in one sweep.
#[test]
fn a_repo_with_many_merged_branches_is_capped_per_sweep() {
    scenario!(Spec::new("git_steward", 3, 300), |sb| async move {
        let names: Vec<String> = (0..40).map(|i| format!("feat/b{i}")).collect();
        let refs_: Vec<&str> = names.iter().map(String::as_str).collect();
        let repo = fixture_repo(&sb.work_dir(), &refs_, &[]);
        let fx = setup(&sb, &repo).await;
        sweep_once(&fx.state).await.unwrap();
        let n = proposals(&fx).await.len();
        eprintln!("STRESS-EVIDENCE g9 proposals_from_40_merged={n}");
        assert!(n <= 20, "{n} approval cards from one sweep");
    });
}

/// G5: an identical alert (dirty primary tree) is not re-filed by the next sweep.
#[test]
#[ignore = "known-broken: steward_sweep.rs:234-262 re-files an identical repo_health_alert on every sweep (CLUSTER-1 G5)"]
fn an_unchanged_dirty_tree_alert_is_not_refiled_on_the_next_sweep() {
    scenario!(Spec::new("git_steward", 5, 240), |sb| async move {
        let repo = fixture_repo(&sb.work_dir(), &[], &[]);
        std::fs::write(repo.join("README.md"), "dirty\n").unwrap();
        let fx = setup(&sb, &repo).await;
        sweep_once(&fx.state).await.unwrap();
        assert_eq!(briefing_count(&fx, "repo_health_alert").await, 1, "first sweep files the alert");
        sweep_once(&fx.state).await.unwrap();
        assert_eq!(briefing_count(&fx, "repo_health_alert").await, 1, "identical alert re-filed");
    });
}
