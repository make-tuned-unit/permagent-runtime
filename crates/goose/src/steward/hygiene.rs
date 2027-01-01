//! Steward repo-hygiene lane — the ONLY place approved git cleanup executes.
//!
//! Invariant: the Steward detects and proposes; a mutation happens solely in
//! [`apply_repo_hygiene`], which is reachable only from the Decision-Inbox
//! effect arm behind a [`crate::decisions::DecisionProof`] (Tier 2, user-only
//! via the `repo_worktree_reap` / `repo_branch_delete` risk_policy rows).
//!
//! Second-look contract: every safety predicate is RE-VERIFIED at effect time.
//! An approval authorises the *intent*, never the snapshot it was filed from.
//! "The world changed" (target gone, dirty now, unpushed now, unmerged now)
//! resolves `Ok` with a refusal message — the outbox stops retrying because
//! retrying cannot make it safe. "Cannot determine" resolves `Err` — a
//! transient read failure is worth a retry.
//!
//! The goal reaper (`agents::platform_extensions::goal_engine`, #504) shares
//! [`ReapOutcome`] and [`remove_worktree_dir`] with this lane, but not the
//! question that guards a removal. This lane also looks at the user's own
//! worktrees and asks [`has_unpushed_work`]; a goal's work stays local by
//! default, so its reaper asks [`has_commits_on_no_ref`].

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

use crate::agents::platform_extensions::goal_engine::{git_dir_named_in, NO_PROJECT_HOOKS};
use crate::decisions::{self, NewDecision, RepoTarget};
use crate::decisions_effects::EffectResult;
use crate::goal_transition::GuardError;
use crate::subprocess::configure_subprocess;
use sqlx::{Pool, Sqlite};

/// risk_policy action class: remove a merged, clean, fully-pushed worktree.
pub const ACTION_REPO_WORKTREE_REAP: &str = "repo_worktree_reap";
/// risk_policy action class: delete a local branch merged into the trunk.
pub const ACTION_REPO_BRANCH_DELETE: &str = "repo_branch_delete";

// ── Worktree primitives (#504) ──────────────────────────────────────────────

/// Outcome of a worktree reap attempt (#504). Returned for logging/observability
/// and asserted in tests; never an error — reaping is best-effort by contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReapOutcome {
    /// `git worktree remove` succeeded (git-tracked worktree).
    RemovedTracked,
    /// `git worktree remove` failed; the dir was deleted via `rm -rf` +
    /// `git worktree prune` (an orphaned dir git had lost the ref to).
    RemovedOrphaned,
    /// Nothing on disk to remove.
    Absent,
    /// Kept on purpose: removal would, or might, destroy work. For a goal
    /// worktree that is a commit no ref holds or an uncommitted change, for the
    /// Steward a commit on no remote (#504), and for everyone a folder that is
    /// a repository of its own or has one inside with commits on no remote.
    SkippedUnpushed,
    /// Removal was attempted but the dir still exists afterwards.
    Failed,
}

/// Run `git <args>` in `dir`; `Some(trimmed stdout)` on a clean exit (possibly
/// empty), `None` if git failed to launch or exited non-zero. This
/// distinguishes "succeeded with empty output" from "failed", which the
/// push-safety guard depends on.
pub(crate) async fn git_checked(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_subprocess(&mut cmd);
    match cmd.output().await {
        Ok(o) if o.status.success() => Some(String::from_utf8_lossy(&o.stdout).trim().to_string()),
        _ => None,
    }
}

/// Like [`git_checked`], but on failure returns git's own stderr instead of
/// discarding it (`git_checked` nulls stderr — fine for a yes/no probe, wrong
/// for the one command whose FAILURE is what a refusal message needs to
/// explain). `Ok(trimmed stdout)` on a clean exit, `Err(trimmed stderr, or a
/// launch-failure message)` otherwise.
pub(crate) async fn git_checked_verbose(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_subprocess(&mut cmd);
    match cmd.output().await {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).trim().to_string()),
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            Err(if stderr.is_empty() {
                format!("git exited {} with no stderr", o.status)
            } else {
                stderr
            })
        }
        Err(e) => Err(format!("could not launch git: {e}")),
    }
}

/// `git status --porcelain` of a worktree, without running the hooks its own
/// files may bring along ([`NO_PROJECT_HOOKS`]).
pub(crate) async fn worktree_status(worktree: &Path) -> Option<String> {
    let [flag, no_hooks] = NO_PROJECT_HOOKS;
    git_checked(worktree, &[flag, no_hooks, "status", "--porcelain"]).await
}

/// Does this worktree hold commits not present on any remote (unpushed work)?
///
/// - `Some(true)`  — HEAD has commits reachable from no remote-tracking ref.
/// - `Some(false)` — HEAD is fully contained on a remote (or has no commits
///   beyond what remotes already have).
/// - `None`        — git state is unreadable (e.g. an orphaned dir whose
///   worktree admin ref is gone).
pub(crate) async fn has_unpushed_work(worktree: &Path) -> Option<bool> {
    // Readability probe: if HEAD won't resolve, the worktree's admin ref is gone.
    git_checked(worktree, &["rev-parse", "--verify", "HEAD"]).await?;
    // Commits reachable from HEAD but from no remote-tracking ref.
    let unpushed = git_checked(worktree, &["rev-list", "HEAD", "--not", "--remotes"]).await?;
    Some(!unpushed.is_empty())
}

/// Does `commit` (such as the worktree's `HEAD`) hold commits that no branch, tag
/// or remote ref of the repository holds? Removing the directory would lose
/// those: `git worktree remove` keeps the branch that was checked out in it.
///
/// `None` when git cannot read the directory. That includes one without a
/// `.git` of its own, where git would answer for a repository above it. `None`
/// proves nothing, so no caller may remove the directory for it alone.
pub(crate) async fn has_commits_on_no_ref(worktree: &Path, commit: &str) -> Option<bool> {
    if !worktree.join(".git").exists() {
        return None;
    }
    let loose = git_checked(
        worktree,
        &[
            "rev-list",
            "--max-count=1",
            commit,
            "--not",
            "--branches",
            "--tags",
            "--remotes",
        ],
    )
    .await?;
    Some(!loose.is_empty())
}

/// Is `dir` a repository of its own, such as a clone somebody put beside the
/// worktrees? All its commits are inside it. A worktree has a `.git` FILE that
/// names its repository; a bare clone has no `.git` at all.
fn is_own_repository(dir: &Path) -> bool {
    match std::fs::symlink_metadata(dir.join(".git")) {
        Ok(dot_git) => !dot_git.is_file(),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            dir.join("HEAD").exists() && dir.join("objects").exists()
        }
        // Cannot tell, so nothing here may be deleted.
        Err(_) => true,
    }
}

/// Is every commit that `HEAD` and the local branches of the repository at `dir`
/// hold on one of its remotes? `false` when git cannot tell.
///
/// `git_dir` is its git dir, as seen from `dir`. It is named, and a work tree with
/// it, because git would otherwise answer for a repository above a damaged one, and
/// not at all for a submodule whose checkout is gone.
async fn is_all_on_remotes(dir: &Path, git_dir: &str) -> bool {
    let args = [
        "--git-dir",
        git_dir,
        "--work-tree",
        ".",
        "rev-list",
        "--max-count=1",
        "HEAD",
        "--branches",
        "--not",
        "--remotes",
        "--",
    ];
    git_checked(dir, &args)
        .await
        .is_some_and(|commits| commits.is_empty())
}

/// A repository inside the worktree `dest` whose commits are, or may be, on none
/// of its remotes. Of a submodule or an embedded repository the project commits
/// only a gitlink, the id of a commit. So the worktree is clean and its branch
/// holds everything, but the commits go with the directory, or with the
/// submodules' repositories in the worktree's git dir.
///
/// An embedded repository that the index does not name is an untracked file to
/// git, which the callers ask about.
async fn nested_repository_to_keep(dest: &Path) -> Option<PathBuf> {
    if !dest.join(".git").exists() {
        return None;
    }
    let Some(git_dir) = git_dir_named_in(dest) else {
        return Some(dest.to_path_buf());
    };
    if matches!(git_dir.try_exists(), Ok(false)) {
        return None; // the index went with it, and the submodules' repositories
    }

    // The submodules' repositories, each in a folder of its name. One whose
    // checkout is gone is only here.
    let mut folders = vec![git_dir.join("modules")];
    while let Some(folder) = folders.pop() {
        if folder.join("HEAD").exists() || folder.join("objects").exists() {
            if !is_all_on_remotes(&folder, ".").await {
                return Some(folder);
            }
            folders.push(folder.join("modules"));
            continue;
        }
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Some(folder),
        };
        for entry in entries {
            match entry.and_then(|entry| Ok((entry.path(), entry.file_type()?))) {
                Ok((path, kind)) if kind.is_dir() => folders.push(path),
                Ok(_) => {}
                Err(_) => return Some(folder),
            }
        }
    }

    // The checkouts that an index names, theirs included. `seen`, because a
    // symlink can make one of them contain itself.
    let mut seen = HashSet::new();
    let mut checkouts = vec![dest.to_path_buf()];
    while let Some(checkout) = checkouts.pop() {
        let list = ["-c", "core.fsmonitor=false", "ls-files", "--stage", "-z"];
        let Some(index) = git_checked(&checkout, &list).await else {
            return Some(checkout);
        };
        let gitlinks: Vec<&str> = index
            .split('\0')
            .filter_map(|entry| {
                let (mode_and_id, path) = entry.split_once('\t')?;
                mode_and_id.starts_with("160000 ").then_some(path)
            })
            .collect();
        for path in gitlinks {
            let nested = checkout.join(path);
            if path.contains(char::REPLACEMENT_CHARACTER) {
                return Some(nested); // not UTF-8, so this is not its name
            }
            match std::fs::symlink_metadata(nested.join(".git")) {
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => continue, // not checked out
                Err(_) => return Some(nested),
            }
            if !is_all_on_remotes(&nested, ".git").await {
                return Some(nested);
            }
            let Ok(real) = std::fs::canonicalize(&nested) else {
                return Some(nested);
            };
            if seen.insert(real) {
                checkouts.push(nested);
            }
        }
    }
    None
}

/// Two-phase removal handling both #504 leak forms. Phase 1 lets git deregister
/// and delete a tracked worktree (`--force` so a dirty working tree of build
/// artifacts doesn't block it). On any failure, phase 2 deletes the dir directly
/// and prunes the stale admin entry — the orphaned-dir case git no longer tracks.
/// A phase-1 failure leaves the dir behind only when it [`is_own_repository`]:
/// git refuses that one for good reason.
///
/// `--force` also silences git's refusal to remove a worktree with submodules, so
/// [`nested_repository_to_keep`] is asked before anything goes.
pub(crate) async fn remove_worktree_dir(repo: &Path, dest: &Path) -> ReapOutcome {
    if let Some(nested) = nested_repository_to_keep(dest).await {
        tracing::warn!(
            target: "permagentd::brain",
            "reaper: kept {} — the repository {} may have commits that are on no remote",
            dest.display(),
            nested.display()
        );
        return ReapOutcome::SkippedUnpushed;
    }

    let dest_str = dest.to_string_lossy().to_string();
    if git_checked(repo, &["worktree", "remove", "--force", &dest_str])
        .await
        .is_some()
        && !dest.exists()
    {
        tracing::info!(
            target: "permagentd::brain",
            "reaper: removed tracked worktree {}",
            dest.display()
        );
        return ReapOutcome::RemovedTracked;
    }

    if is_own_repository(dest) {
        tracing::warn!(
            target: "permagentd::brain",
            "reaper: kept {} — it is a repository of its own, not a worktree",
            dest.display()
        );
        return ReapOutcome::SkippedUnpushed;
    }

    // Orphaned dir (git remove failed / dir survived): rm -rf, then prune the
    // stale `.git/worktrees/<name>` admin entry git may still list.
    let _ = tokio::fs::remove_dir_all(dest).await;
    if dest.exists() {
        tracing::warn!(
            target: "permagentd::brain",
            "reaper: failed to remove worktree dir {}",
            dest.display()
        );
        return ReapOutcome::Failed;
    }
    let _ = git_checked(repo, &["worktree", "prune"]).await;
    tracing::info!(
        target: "permagentd::brain",
        "reaper: removed orphaned worktree dir {} (git ref lost) + pruned",
        dest.display()
    );
    ReapOutcome::RemovedOrphaned
}

// ── Merged-state verdict (honesty precedent: scripts/reap-worktrees.sh) ─────

/// Combine the gh evidence and the ancestry evidence into a merged verdict,
/// RECORDING which path decided (the honesty precedent from
/// `scripts/reap-worktrees.sh`: a squash merge reads UNMERGED to ancestry, so
/// the verdict must say what it actually rests on). `None` = cannot determine.
pub(crate) fn merged_verdict(gh: Option<bool>, ancestor: Option<bool>) -> Option<(bool, String)> {
    match (gh, ancestor) {
        // gh knows about squash merges — a merged PR for this head decides.
        (Some(true), _) => Some((true, "a merged PR for this head (gh, squash-aware)".into())),
        // No merged PR is NOT proof of unmerged (direct pushes exist) — ancestry
        // can still prove merged.
        (_, Some(true)) => Some((true, "merge-base ancestry against the trunk".into())),
        (Some(false), Some(false)) => Some((
            false,
            "no merged PR and not an ancestor of the trunk".into(),
        )),
        (None, Some(false)) => Some((
            false,
            "not an ancestor of the trunk (gh unavailable — a squash merge would read unmerged)"
                .into(),
        )),
        // Ancestry unreadable: gh alone saying "no merged PR" cannot decide.
        (_, None) => None,
    }
}

/// The remote trunk ref to test ancestry against (`origin/<default>`), falling
/// back to `origin/main` when `origin/HEAD` is unset locally.
async fn trunk_ref(repo: &Path) -> String {
    match git_checked(
        repo,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .await
    {
        Some(head) if !head.is_empty() => head,
        _ => "origin/main".to_string(),
    }
}

/// Exit-code-aware ancestry check: `Some(true)`/`Some(false)` are git's answer,
/// `None` means the question itself failed (unknown ref, broken repo).
async fn merge_base_is_ancestor(repo: &Path, commit: &str, of: &str) -> Option<bool> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", commit, of])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_subprocess(&mut cmd);
    match cmd.output().await {
        Ok(o) if o.status.success() => Some(true),
        Ok(o) if o.status.code() == Some(1) => Some(false),
        _ => None,
    }
}

/// The commit `branch` points at now.
async fn branch_tip(repo: &Path, branch: &str) -> Option<String> {
    let tip = format!("refs/heads/{branch}^{{commit}}");
    git_checked(repo, &["rev-parse", "--verify", "--quiet", &tip]).await
}

/// Ask gh for the PRs of this head branch that were merged into the trunk: the
/// last commit of each, as it was merged. One merged into another branch proves
/// nothing, since that branch may never land. `None` when gh is unavailable,
/// unauthenticated, or the remote isn't GitHub — never guessed.
async fn gh_merged_pr_heads(repo: &Path, branch: &str) -> Option<Vec<String>> {
    let origin = git_checked(repo, &["remote", "get-url", "origin"])
        .await
        .unwrap_or_default();
    if !origin.contains("github.com") {
        return None;
    }
    let trunk = trunk_ref(repo).await;
    let base = trunk.strip_prefix("origin/").unwrap_or(&trunk);
    let mut cmd = Command::new("gh");
    cmd.current_dir(repo)
        .args([
            "pr",
            "list",
            "--head",
            branch,
            "--base",
            base,
            "--state",
            "merged",
            "--json",
            "number,headRefOid",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_subprocess(&mut cmd);
    match cmd.output().await {
        Ok(o) if o.status.success() => {
            let v: serde_json::Value = serde_json::from_slice(&o.stdout).ok()?;
            let heads = v.as_array()?.iter().filter_map(|pr| {
                let oid = pr.get("headRefOid")?.as_str()?;
                (oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then(|| oid.to_string())
            });
            Some(heads.collect())
        }
        _ => None,
    }
}

/// Did one of these merged PRs take the commit `tip`? A PR says so only for its
/// own head and what is below it: a commit made on the branch after the merge
/// is in no trunk. Neither is a tip whose PR head this repository does not have.
async fn merged_pr_took(repo: &Path, tip: &str, pr_heads: &[String]) -> bool {
    for head in pr_heads {
        if head == tip || merge_base_is_ancestor(repo, tip, head).await == Some(true) {
            return true;
        }
    }
    false
}

/// Is the commit `tip` merged into the trunk? The merged PRs (`pr_heads`, from
/// [`gh_merged_pr_heads`]) decide first, because they know squash merges, then
/// `merge-base --is-ancestor`. Records which path decided. `None` = cannot
/// determine right now.
async fn tip_is_merged(
    repo: &Path,
    tip: &str,
    pr_heads: Option<&[String]>,
) -> Option<(bool, String)> {
    let gh = match pr_heads {
        Some(heads) => Some(merged_pr_took(repo, tip, heads).await),
        None => None,
    };
    // Short-circuit: a merged PR decides without touching ancestry.
    if gh == Some(true) {
        return merged_verdict(gh, None);
    }
    let trunk = trunk_ref(repo).await;
    let ancestor = merge_base_is_ancestor(repo, tip, &trunk).await;
    merged_verdict(gh, ancestor)
}

/// Is `branch`, as it stands now, merged into the trunk? See [`tip_is_merged`].
pub async fn branch_is_merged(repo: &Path, branch: &str) -> Option<(bool, String)> {
    let tip = branch_tip(repo, branch).await?;
    let pr_heads = gh_merged_pr_heads(repo, branch).await;
    tip_is_merged(repo, &tip, pr_heads.as_deref()).await
}

// ── The effect (second look) ────────────────────────────────────────────────

/// Delete `branch` if it still points at `tip`, the commit the caller judged;
/// `Err` is git's own message. Git compares and deletes in one step, so a
/// commit made since the judgement keeps the branch.
///
/// Neither form of `git branch` does that. `-D` deletes whatever is there now.
/// `-d` checks against the branch's OWN upstream (`branch.<name>.merge`), not
/// against the trunk, so it refuses a merged branch whose tip diverged from a
/// stale upstream ref (e.g. amended or rebased after the last push).
///
/// Of what `git branch` does besides, the config section is removed here, and
/// the caller must have checked that no worktree has the branch checked out.
/// Not covered: git also refuses a branch that a worktree is rebasing or
/// bisecting. `--no-deref`, or a branch that is an alias of another would take
/// that one along.
pub(crate) async fn delete_branch_at(repo: &Path, branch: &str, tip: &str) -> Result<(), String> {
    let head_ref = format!("refs/heads/{branch}");
    git_checked_verbose(repo, &["update-ref", "--no-deref", "-d", &head_ref, tip]).await?;
    // Fails when the branch has no section, which is fine.
    let section = format!("branch.{branch}");
    let _ = git_checked(repo, &["config", "--local", "--remove-section", &section]).await;
    Ok(())
}

fn refused(message: impl Into<String>) -> Result<EffectResult, GuardError> {
    // World-changed refusals are Ok: the outbox must stop, not retry —
    // retrying cannot make an unsafe removal safe.
    Ok((Some(message.into()), None))
}

/// Apply an approved repo-hygiene action. Re-verifies EVERY predicate at
/// effect time; see the module docs for the second-look contract.
pub async fn apply_repo_hygiene(
    action_class: &str,
    target: &RepoTarget,
) -> Result<EffectResult, GuardError> {
    match action_class {
        ACTION_REPO_WORKTREE_REAP => apply_worktree_reap(target).await,
        ACTION_REPO_BRANCH_DELETE => apply_branch_delete(target).await,
        other => Err(GuardError::Invalid(format!(
            "unknown repo-hygiene action class '{other}'"
        ))),
    }
}

async fn assert_repo_readable(repo: &Path) -> Result<(), GuardError> {
    if git_checked(repo, &["rev-parse", "--git-dir"])
        .await
        .is_none()
    {
        return Err(GuardError::Invalid(format!(
            "cannot read {} as a git repository right now — nothing removed, will retry",
            repo.display()
        )));
    }
    Ok(())
}

/// Best-effort `git fetch --prune origin` so the merged/pushed checks see fresh
/// refs. Failure is logged and tolerated (the reap-worktrees.sh precedent):
/// stale refs err toward "not merged"/"unpushed", i.e. toward refusing.
async fn fetch_prune(repo: &Path) {
    if git_checked(repo, &["fetch", "--prune", "origin"])
        .await
        .is_none()
    {
        tracing::warn!(
            target: "steward",
            repo = %repo.display(),
            "fetch --prune failed — proceeding on possibly-stale refs (stale errs toward refusal)"
        );
    }
}

async fn apply_worktree_reap(target: &RepoTarget) -> Result<EffectResult, GuardError> {
    // 1. Protected-branch re-assert — independent of any approval surface.
    if let Some(branch) = target.branch.as_deref() {
        if super::is_protected_branch(branch) {
            return Err(GuardError::Invalid(format!(
                "REFUSED: '{branch}' is a protected branch — the Steward never removes its \
                 worktree, an approval notwithstanding"
            )));
        }
    }
    let Some(wt) = target.worktree_path.as_deref() else {
        return Err(GuardError::Invalid(
            "repo_worktree_reap target has no worktree_path — nothing safe to apply".to_string(),
        ));
    };
    let repo = Path::new(&target.repo_path);
    let wt_path = Path::new(wt);

    // 2. The repo must still be a repo.
    assert_repo_readable(repo).await?;
    // 3. Fresh refs for the pushed/merged checks (best-effort).
    fetch_prune(repo).await;
    // 4. Already gone → the world already looks like the approved outcome.
    if !wt_path.exists() {
        return refused(format!("worktree {wt} is already gone — nothing to remove"));
    }
    // 5. Must still be a REGISTERED worktree of this repo — an unregistered
    //    directory at that path could be anything; not touched.
    let listing = git_checked(repo, &["worktree", "list", "--porcelain"])
        .await
        .ok_or_else(|| {
            GuardError::Invalid(
                "cannot read `git worktree list` right now — nothing removed, will retry"
                    .to_string(),
            )
        })?;
    let entries = super::git_health::parse_worktree_list_porcelain(&listing);
    // Compare canonicalized paths: `git worktree list` prints fully-resolved
    // paths (/private/var/… on macOS) while the approval may carry the symlink
    // form (/var/…) — a literal compare would mis-read a registered worktree
    // as unregistered and refuse a legitimate reap.
    let wt_canon = std::fs::canonicalize(wt_path).unwrap_or_else(|_| wt_path.to_path_buf());
    let Some(entry) = entries.iter().find(|e| {
        let p = Path::new(&e.path);
        p == wt_path
            || std::fs::canonicalize(p)
                .map(|c| c == wt_canon)
                .unwrap_or(false)
    }) else {
        return refused(format!(
            "{wt} is no longer a registered worktree of this repo — refusing to touch the \
             directory"
        ));
    };
    // Branch drift: approved-for one branch, now on another = world changed.
    if let (Some(approved), Some(now)) = (target.branch.as_deref(), entry.branch.as_deref()) {
        if approved != now {
            return refused(format!(
                "worktree {wt} switched from '{approved}' to '{now}' since approval — refused, \
                 nothing removed"
            ));
        }
    }
    // 6. Clean NOW.
    let status = worktree_status(wt_path).await.ok_or_else(|| {
        GuardError::Invalid(format!(
            "cannot read the working-tree status of {wt} — nothing removed, will retry"
        ))
    })?;
    if !status.is_empty() {
        return refused(format!(
            "worktree {wt} has uncommitted changes now — refused, nothing removed"
        ));
    }
    // 7. Fully pushed NOW. Some(true)=refuse, None=Err (cannot prove safety).
    match has_unpushed_work(wt_path).await {
        Some(true) => {
            return refused(format!(
                "worktree {wt} has unpushed commits now — refused, nothing removed"
            ))
        }
        None => {
            return Err(GuardError::Invalid(format!(
                "cannot determine the push state of {wt} — nothing removed, will retry"
            )))
        }
        Some(false) => {}
    }
    // 8. Still merged NOW (when a branch was named; detached goal worktrees
    //    carry none and are guarded by the pushed check above).
    let mut merged_note = String::new();
    if let Some(branch) = target.branch.as_deref() {
        match branch_is_merged(repo, branch).await {
            Some((true, via)) => merged_note = format!("; merged per {via}"),
            Some((false, via)) => {
                return refused(format!(
                    "'{branch}' no longer reads as merged ({via}) — refused, nothing removed"
                ))
            }
            None => {
                return Err(GuardError::Invalid(format!(
                    "cannot determine the merge state of '{branch}' — nothing removed, will retry"
                )))
            }
        }
    }
    // 9. Two-phase removal.
    match remove_worktree_dir(repo, wt_path).await {
        ReapOutcome::RemovedTracked => Ok((
            Some(format!("worktree {wt} removed (git-tracked{merged_note})")),
            None,
        )),
        ReapOutcome::RemovedOrphaned => Ok((
            Some(format!(
                "worktree {wt} removed (orphaned dir, admin entry pruned{merged_note})"
            )),
            None,
        )),
        ReapOutcome::Absent => refused(format!("worktree {wt} was already gone")),
        ReapOutcome::SkippedUnpushed => refused(format!(
            "worktree {wt} kept — it is a repository of its own, or one inside it may have \
             commits that are on no remote"
        )),
        ReapOutcome::Failed => Err(GuardError::Invalid(format!(
            "removal attempted but {wt} still exists — will retry"
        ))),
    }
}

async fn apply_branch_delete(target: &RepoTarget) -> Result<EffectResult, GuardError> {
    let Some(branch) = target.branch.as_deref() else {
        return Err(GuardError::Invalid(
            "repo_branch_delete target has no branch — nothing safe to apply".to_string(),
        ));
    };
    // 1. Protected-branch re-assert — independent of any approval surface.
    if super::is_protected_branch(branch) {
        return Err(GuardError::Invalid(format!(
            "REFUSED: '{branch}' is a protected branch — the Steward never deletes it, an \
             approval notwithstanding"
        )));
    }
    let repo = Path::new(&target.repo_path);
    assert_repo_readable(repo).await?;
    fetch_prune(repo).await;

    // 2. Ref still exists → absent means the approved outcome already holds.
    //    Everything below is about this one commit.
    let Some(tip) = branch_tip(repo, branch).await else {
        return refused(format!(
            "branch '{branch}' is already gone — nothing to delete"
        ));
    };
    // 3. Still merged NOW.
    let pr_heads = gh_merged_pr_heads(repo, branch).await;
    let via = match tip_is_merged(repo, &tip, pr_heads.as_deref()).await {
        Some((true, via)) => via,
        Some((false, via)) => {
            return refused(format!(
                "'{branch}' no longer reads as merged ({via}) — refused, nothing deleted"
            ))
        }
        None => {
            return Err(GuardError::Invalid(format!(
                "cannot determine the merge state of '{branch}' — nothing deleted, will retry"
            )))
        }
    };
    // 4. Not checked out in any worktree NOW. Last, because step 5 does not
    //    refuse such a branch by itself and asking gh takes time.
    let listing = git_checked(repo, &["worktree", "list", "--porcelain"])
        .await
        .ok_or_else(|| {
            GuardError::Invalid(
                "cannot read `git worktree list` right now — nothing deleted, will retry"
                    .to_string(),
            )
        })?;
    if super::git_health::parse_worktree_list_porcelain(&listing)
        .iter()
        .any(|e| e.branch.as_deref() == Some(branch))
    {
        return refused(format!(
            "branch '{branch}' is checked out in a worktree now — refused, nothing deleted"
        ));
    }
    // 5. Delete exactly the commit step 3 judged. A failure here is not "try
    //    again later": the branch moved since, or something unexpected is
    //    wrong with the ref. Retrying cannot fix that, so it resolves `Ok` with
    //    a refusal like every other world-changed case, in git's own words.
    if let Err(stderr) = delete_branch_at(repo, branch, &tip).await {
        return refused(format!(
            "git did not delete '{branch}' at the merged commit {tip} ({stderr}) — nothing \
             deleted, not retried"
        ));
    }
    Ok((
        Some(format!(
            "branch '{branch}' deleted at {tip} (merged per {via})"
        )),
        None,
    ))
}

// ── The proposer (detect → Decision Inbox, never acts) ──────────────────────

/// A repo-hygiene cleanup the sweep wants to pitch as a Tier-2 decision.
#[derive(Debug, Clone)]
pub struct RepoHygieneProposal {
    /// [`ACTION_REPO_WORKTREE_REAP`] or [`ACTION_REPO_BRANCH_DELETE`].
    pub action_class: String,
    pub repo_path: String,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    /// Evidence lines shown to the approver (branch, sha, merged-via, age).
    pub evidence: Vec<String>,
    /// Plain-language headline, ≤80 chars (truncated if longer).
    pub headline: String,
    pub project_id: Option<String>,
}

/// File a `risk_gate` decision for a repo-hygiene cleanup. Returns the decision
/// id, or `None` when the anti-nag guard skipped it: the same target already
/// has an OPEN decision, or was previously REJECTED (a "no" is remembered —
/// never re-pitched).
pub async fn propose_repo_hygiene(
    pool: &Pool<Sqlite>,
    proposal: RepoHygieneProposal,
) -> Result<Option<String>, String> {
    let dup: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM decisions
         WHERE kind = 'risk_gate'
           AND json_extract(payload_json, '$.action_class') = ?
           AND (status = 'open' OR answer = 'reject')
           AND COALESCE(json_extract(payload_json, '$.repo_target.worktree_path'), '') = ?
           AND COALESCE(json_extract(payload_json, '$.repo_target.branch'), '') = ?",
    )
    .bind(&proposal.action_class)
    .bind(proposal.worktree_path.as_deref().unwrap_or(""))
    .bind(proposal.branch.as_deref().unwrap_or(""))
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    if dup > 0 {
        tracing::debug!(
            target: "steward",
            action = %proposal.action_class,
            worktree = %proposal.worktree_path.as_deref().unwrap_or("-"),
            branch = %proposal.branch.as_deref().unwrap_or("-"),
            "anti-nag: open or previously-rejected decision for this target — not re-pitched"
        );
        return Ok(None);
    }

    let headline: String = if proposal.headline.chars().count() > decisions::MAX_HEADLINE_CHARS {
        let mut h: String = proposal
            .headline
            .chars()
            .take(decisions::MAX_HEADLINE_CHARS - 1)
            .collect();
        h.push('…');
        h
    } else {
        proposal.headline.clone()
    };
    let detail = if proposal.evidence.is_empty() {
        format!("Repo: {}", proposal.repo_path)
    } else {
        proposal.evidence.join("\n")
    };
    let description = match proposal.action_class.as_str() {
        ACTION_REPO_WORKTREE_REAP => "Remove a merged, clean, fully-pushed worktree directory",
        ACTION_REPO_BRANCH_DELETE => "Delete a local branch merged into the trunk",
        other => other,
    };
    let payload = serde_json::json!({
        "action_class": proposal.action_class,
        "description": description,
        "requested_by": "steward",
        "repo_target": {
            "repo_path": proposal.repo_path,
            "worktree_path": proposal.worktree_path,
            "branch": proposal.branch,
            "evidence": proposal.evidence,
        },
    });
    let d = decisions::create_decision(
        pool,
        NewDecision {
            kind: "risk_gate".to_string(),
            project_id: proposal.project_id,
            headline: Some(headline),
            detail: Some(detail),
            payload,
            ..Default::default()
        },
    )
    .await?;
    if d.kind == "malformed" {
        tracing::warn!(
            target: "steward",
            decision = %d.id,
            "repo-hygiene proposal was stored as malformed — check the payload shape"
        );
    }
    Ok(Some(d.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
    }

    /// Repo at `<tmp>/proj` with a file:// `origin` and one baseline commit
    /// pushed to `origin/main` (same fixture shape as goal_engine's #504 tests).
    fn init_repo_with_remote(tmp: &Path) -> (PathBuf, String) {
        let origin = tmp.join("origin.git");
        std::process::Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&origin)
            .output()
            .unwrap();
        let repo = tmp.join("proj");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        // Whatever the machine's config says about signing, ignored files and
        // hooks, this repository says it for itself.
        let own_hooks = repo.join(".git").join("hooks");
        git(&repo, &["config", "commit.gpgsign", "false"]);
        git(&repo, &["config", "core.excludesFile", "/dev/null"]);
        git(
            &repo,
            &["config", "core.hooksPath", own_hooks.to_str().unwrap()],
        );
        std::fs::write(repo.join("README.md"), "hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(&repo, &["branch", "-M", "main"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        (repo, head)
    }

    fn add_worktree(repo: &Path, tmp: &Path, name: &str, branch: Option<&str>) -> PathBuf {
        let wt = tmp.join(name);
        match branch {
            Some(b) => git(
                repo,
                &["worktree", "add", "-q", "-b", b, wt.to_str().unwrap()],
            ),
            None => git(
                repo,
                &["worktree", "add", "-q", "--detach", wt.to_str().unwrap()],
            ),
        };
        assert!(wt.is_dir(), "worktree fixture must exist");
        wt
    }

    fn target(repo: &Path, wt: Option<&Path>, branch: Option<&str>) -> RepoTarget {
        RepoTarget {
            repo_path: repo.to_string_lossy().to_string(),
            worktree_path: wt.map(|p| p.to_string_lossy().to_string()),
            branch: branch.map(str::to_string),
            evidence: vec![],
        }
    }

    // ── Refusal table ──

    #[tokio::test]
    async fn protected_branch_approved_anyway_is_err_refused() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        for class in [ACTION_REPO_BRANCH_DELETE, ACTION_REPO_WORKTREE_REAP] {
            let t = target(&repo, Some(&repo.join("x")), Some("main"));
            let err = apply_repo_hygiene(class, &t).await.unwrap_err();
            assert!(
                format!("{err:?}").contains("REFUSED"),
                "{class}: protected branch must be a hard Err refusal, got {err:?}"
            );
        }
        // And main survives.
        assert!(git(&repo, &["rev-parse", "--verify", "refs/heads/main"])
            .status
            .success());
    }

    #[tokio::test]
    async fn vanished_worktree_reads_already_applied() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let t = target(&repo, Some(&tmp.path().join("never-existed")), None);
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_WORKTREE_REAP, &t)
            .await
            .unwrap();
        assert!(msg.unwrap().contains("already gone"));
    }

    #[tokio::test]
    async fn dirty_now_refuses_ok_and_keeps_the_worktree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let wt = add_worktree(&repo, tmp.path(), "wt-dirty", None);
        std::fs::write(wt.join("scratch.txt"), "uncommitted").unwrap();
        let t = target(&repo, Some(&wt), None);
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_WORKTREE_REAP, &t)
            .await
            .unwrap();
        assert!(msg.unwrap().contains("uncommitted changes now"));
        assert!(wt.exists(), "a dirty worktree must never be removed");
    }

    #[tokio::test]
    async fn unpushed_now_refuses_ok_and_keeps_the_worktree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let wt = add_worktree(&repo, tmp.path(), "wt-unpushed", None);
        std::fs::write(wt.join("work.txt"), "work").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-q", "-m", "unpushed work"]);
        let t = target(&repo, Some(&wt), None);
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_WORKTREE_REAP, &t)
            .await
            .unwrap();
        assert!(msg.unwrap().contains("unpushed commits now"));
        assert!(wt.exists(), "unpushed work must never be destroyed");
    }

    /// The goal reaper's question is not the Steward's: a commit on a local
    /// branch is unpushed, but removing the worktree does not lose it.
    #[tokio::test]
    async fn a_commit_on_a_local_branch_is_unpushed_but_held() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let wt = add_worktree(&repo, tmp.path(), "wt-held", Some("goal/held"));
        git(&wt, &["commit", "-q", "--allow-empty", "-m", "on a branch"]);
        assert_eq!(has_unpushed_work(&wt).await, Some(true));
        assert_eq!(has_commits_on_no_ref(&wt, "HEAD").await, Some(false));

        git(&wt, &["checkout", "-q", "--detach"]);
        git(
            &wt,
            &["commit", "-q", "--allow-empty", "-m", "on no branch"],
        );
        assert_eq!(has_commits_on_no_ref(&wt, "HEAD").await, Some(true));
        git(&wt, &["update-ref", "refs/tags/keep", "HEAD"]);
        assert_eq!(has_commits_on_no_ref(&wt, "HEAD").await, Some(false));

        // Without a `.git` of its own, git would answer for the repository
        // above the directory.
        let plain = repo.join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert_eq!(has_commits_on_no_ref(&plain, "HEAD").await, None);
    }

    #[tokio::test]
    async fn unreadable_repo_is_err_for_retry() {
        let tmp = tempfile::TempDir::new().unwrap();
        let not_a_repo = tmp.path().join("plain-dir");
        std::fs::create_dir(&not_a_repo).unwrap();
        let t = target(&not_a_repo, Some(&not_a_repo.join("wt")), None);
        assert!(apply_repo_hygiene(ACTION_REPO_WORKTREE_REAP, &t)
            .await
            .is_err());
        let t2 = target(&not_a_repo, None, Some("feature/x"));
        assert!(apply_repo_hygiene(ACTION_REPO_BRANCH_DELETE, &t2)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn unregistered_directory_is_not_touched() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let dir = tmp.path().join("random-dir");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("data.txt"), "not a worktree").unwrap();
        let t = target(&repo, Some(&dir), None);
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_WORKTREE_REAP, &t)
            .await
            .unwrap();
        assert!(msg.unwrap().contains("no longer a registered worktree"));
        assert!(
            dir.exists(),
            "an unregistered directory must never be touched"
        );
    }

    // ── Happy paths ──

    #[tokio::test]
    async fn clean_pushed_worktree_is_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let wt = add_worktree(&repo, tmp.path(), "wt-clean", None);
        let t = target(&repo, Some(&wt), None);
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_WORKTREE_REAP, &t)
            .await
            .unwrap();
        assert!(msg.unwrap().contains("removed"));
        assert!(!wt.exists());
    }

    #[tokio::test]
    async fn merged_branch_is_deleted_with_honesty_string() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        // A branch at the baseline commit is trivially an ancestor of
        // origin/main — merged by ancestry (file:// origin, so gh never runs).
        git(&repo, &["branch", "feature/done"]);
        let t = target(&repo, None, Some("feature/done"));
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_BRANCH_DELETE, &t)
            .await
            .unwrap();
        let msg = msg.unwrap();
        assert!(msg.contains("deleted"));
        assert!(
            msg.contains("merge-base ancestry"),
            "must record WHICH path decided merged-ness: {msg}"
        );
        assert!(
            !git(&repo, &["rev-parse", "--verify", "refs/heads/feature/done"])
                .status
                .success()
        );
    }

    #[tokio::test]
    async fn unmerged_branch_refuses_ok_and_survives() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        git(&repo, &["checkout", "-q", "-b", "feature/wip"]);
        std::fs::write(repo.join("wip.txt"), "wip").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "unmerged work"]);
        git(&repo, &["checkout", "-q", "main"]);
        let t = target(&repo, None, Some("feature/wip"));
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_BRANCH_DELETE, &t)
            .await
            .unwrap();
        assert!(msg.unwrap().contains("no longer reads as merged"));
        assert!(
            git(&repo, &["rev-parse", "--verify", "refs/heads/feature/wip"])
                .status
                .success()
        );
    }

    #[tokio::test]
    async fn checked_out_branch_refuses_ok() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let _wt = add_worktree(&repo, tmp.path(), "wt-co", Some("feature/live"));
        let t = target(&repo, None, Some("feature/live"));
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_BRANCH_DELETE, &t)
            .await
            .unwrap();
        assert!(msg.unwrap().contains("checked out in a worktree"));
        assert!(
            git(&repo, &["rev-parse", "--verify", "refs/heads/feature/live"])
                .status
                .success()
        );
    }

    #[tokio::test]
    async fn already_deleted_branch_reads_already_applied() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let t = target(&repo, None, Some("feature/gone"));
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_BRANCH_DELETE, &t)
            .await
            .unwrap();
        assert!(msg.unwrap().contains("already gone"));
    }

    // ── The judged commit is the one that goes ──

    fn commit(dir: &Path, message: &str) -> String {
        git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
        let head = git(dir, &["rev-parse", "HEAD"]).stdout;
        String::from_utf8(head).unwrap().trim().to_string()
    }

    /// A squash merge leaves the branch out of the trunk's history, so only the
    /// PR can say that its commits were taken, and only for its own head.
    #[tokio::test]
    async fn a_merged_pr_speaks_only_for_the_commits_it_took() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        git(&repo, &["checkout", "-q", "-b", "feature/squashed"]);
        let below = commit(&repo, "in the PR");
        let head = commit(&repo, "the PR's last commit");
        let pr_heads = [head.clone()];
        for taken in [&below, &head] {
            let (merged, via) = tip_is_merged(&repo, taken, Some(&pr_heads)).await.unwrap();
            assert!(merged && via.contains("gh"), "{via}");
        }

        let later = commit(&repo, "after the merge");
        let unknown = ["f".repeat(40)];
        for (tip, heads) in [(&later, &pr_heads), (&head, &unknown)] {
            let (merged, via) = tip_is_merged(&repo, tip, Some(heads)).await.unwrap();
            assert!(!merged, "{via}");
        }
    }

    #[tokio::test]
    async fn a_branch_that_moved_since_it_was_judged_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, judged) = init_repo_with_remote(tmp.path());
        git(&repo, &["checkout", "-q", "-b", "feature/moving"]);
        git(&repo, &["config", "branch.feature/moving.remote", "origin"]);
        let later = commit(&repo, "since then");
        git(&repo, &["checkout", "-q", "main"]);
        let held = |name: &str| {
            git(&repo, &["rev-parse", "--verify", name])
                .status
                .success()
        };
        let section = || {
            git(&repo, &["config", "--get-regexp", "^branch.feature/moving"])
                .status
                .success()
        };

        assert!(delete_branch_at(&repo, "feature/moving", &judged)
            .await
            .is_err());
        assert!(held("refs/heads/feature/moving") && section());

        // An alias goes by itself, and the branch it names stays.
        git(
            &repo,
            &[
                "symbolic-ref",
                "refs/heads/alias",
                "refs/heads/feature/moving",
            ],
        );
        delete_branch_at(&repo, "alias", &later).await.unwrap();
        assert!(!held("refs/heads/alias") && held("refs/heads/feature/moving"));

        delete_branch_at(&repo, "feature/moving", &later)
            .await
            .unwrap();
        assert!(!held("refs/heads/feature/moving") && !section());
    }

    /// `git worktree remove` refuses a clone; the removal by hand must too.
    #[tokio::test]
    async fn a_folder_that_is_its_own_repository_is_never_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        for (name, kind) in [("clone", "--no-hardlinks"), ("bare", "--bare")] {
            let clone = tmp.path().join(name);
            let (from, to) = (repo.to_str().unwrap(), clone.to_str().unwrap());
            git(&repo, &["clone", "-q", kind, from, to]);
            assert!(clone.is_dir(), "fixture must exist");
            assert_eq!(
                remove_worktree_dir(&repo, &clone).await,
                ReapOutcome::SkippedUnpushed
            );
            assert!(clone.is_dir(), "{name} was removed");
        }

        let orphan = tmp.path().join("orphan");
        std::fs::create_dir(&orphan).unwrap();
        assert_eq!(
            remove_worktree_dir(&repo, &orphan).await,
            ReapOutcome::RemovedOrphaned
        );
    }

    /// Let [`commit`] work in the repository at `dir`, whatever the machine's config
    /// says about signing and hooks.
    fn config_for_commits(dir: &Path) {
        for (key, value) in [
            ("user.email", "t@t.t"),
            ("user.name", "t"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            git(dir, &["config", key, value]);
        }
    }

    /// The project commits only the id of a submodule's commit. The commit itself
    /// goes with the worktree, also when the submodule is not checked out any more.
    #[tokio::test]
    async fn a_worktree_stays_for_the_commits_of_a_submodule() {
        for (name, committed, checked_out) in [
            ("untouched", false, true),
            ("untouched-and-gone", false, false),
            ("committed", true, true),
            ("committed-and-gone", true, false),
        ] {
            let tmp = tempfile::TempDir::new().unwrap();
            let (repo, _) = init_repo_with_remote(tmp.path());
            let elsewhere = tmp.path().join("elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            init_repo_with_remote(&elsewhere);
            let library = elsewhere.join("origin.git");
            let wt = add_worktree(&repo, tmp.path(), name, Some("goal/x"));
            let sub = wt.join("sub");
            git(
                &wt,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "-q",
                    "-b",
                    "main",
                    library.to_str().unwrap(),
                    "sub",
                ],
            );
            assert!(sub.join("README.md").exists(), "fixture must exist");
            if committed {
                config_for_commits(&sub);
                let before = git(&sub, &["rev-parse", "HEAD"]).stdout;
                let after = commit(&sub, "work in the submodule");
                assert_ne!(String::from_utf8_lossy(&before).trim(), after);
            }
            if !checked_out {
                git(&wt, &["rm", "-q", "-f", "--cached", "sub"]);
                std::fs::remove_dir_all(&sub).unwrap();
            }
            git(&wt, &["add", "-A"]);
            commit(&wt, "all of it");
            assert_eq!(worktree_status(&wt).await.as_deref(), Some(""), "{name}");

            let outcome = remove_worktree_dir(&repo, &wt).await;

            assert_eq!(outcome == ReapOutcome::SkippedUnpushed, committed, "{name}");
            assert_eq!(wt.exists(), committed, "{name}");
        }
    }

    /// `git add` takes a repository somebody made inside the worktree as a gitlink
    /// too, and no remote has any of its commits. Before that it is an untracked
    /// folder, which is a change like any other.
    #[tokio::test]
    async fn a_worktree_stays_for_the_commits_of_a_repository_made_inside_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let wt = add_worktree(&repo, tmp.path(), "wt", Some("goal/x"));
        let tool = wt.join("tool");
        std::fs::create_dir(&tool).unwrap();
        git(&tool, &["init", "-q"]);
        config_for_commits(&tool);
        commit(&tool, "a tool");
        assert_eq!(worktree_status(&wt).await.as_deref(), Some("?? tool/"));

        git(&wt, &["add", "-A"]);
        commit(&wt, "all of it");
        assert_eq!(worktree_status(&wt).await.as_deref(), Some(""));
        assert_eq!(
            remove_worktree_dir(&repo, &wt).await,
            ReapOutcome::SkippedUnpushed
        );
        assert!(tool.join(".git").exists());
    }

    /// `git status` and `git stash create` may write the index, and git then runs
    /// the project's `post-index-change`. In a tracked hooks folder that is a file
    /// a worker can edit, so what the harness asks in a goal's folder skips it.
    #[cfg(unix)]
    #[tokio::test]
    async fn asking_for_the_state_of_a_goal_folder_runs_no_project_hook() {
        use crate::agents::platform_extensions::baseline_tests::tree_hash;
        use crate::check_cache::content_fingerprint;
        use crate::goal_candidates::{candidate_dirty_paths, dirty_paths};
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());
        let log = tmp.path().join("hook.log");
        let hook = repo.join("hooks").join("post-index-change");
        std::fs::create_dir(repo.join("hooks")).unwrap();
        std::fs::write(
            &hook,
            format!("#!/bin/sh\necho ran >> '{}'\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&repo, &["add", "."]);
        commit(&repo, "hooks");
        git(&repo, &["config", "core.hooksPath", "hooks"]);
        // The same text with a new time: the next status writes the index.
        let touch = || std::fs::write(repo.join("README.md"), "hi").unwrap();

        touch();
        git(&repo, &["status", "--porcelain"]);
        assert!(log.exists(), "without the option git must run the hook");
        std::fs::remove_file(&log).unwrap();

        touch();
        assert!(worktree_status(&repo).await.is_some());
        assert!(!log.exists(), "worktree_status");
        touch();
        assert!(dirty_paths(&repo).await.unwrap().is_empty());
        assert!(!log.exists(), "dirty_paths");
        touch();
        assert!(candidate_dirty_paths(&repo).await.unwrap().is_empty());
        assert!(!log.exists(), "candidate_dirty_paths");
        touch();
        assert!(!tree_hash(&repo).is_empty());
        assert!(!log.exists(), "tree_hash");
        touch();
        assert!(content_fingerprint(&repo).await.is_some());
        assert!(!log.exists(), "content_fingerprint");
    }

    /// CASE A repro: a branch whose local tip diverged from its own stale
    /// upstream (amended/rebased after the last push) but IS merged to trunk
    /// via the rewritten commit. Git's own `-d` refuses this with "not yet
    /// merged to refs/remotes/origin/b, even though it is merged to HEAD" —
    /// reproduced below as a sanity check on the fixture — and retrying cannot
    /// un-stale a diverged upstream. The fresh trunk-ancestry re-check (not the
    /// branch's own upstream) is the guard.
    #[tokio::test]
    async fn merged_to_trunk_but_diverged_from_stale_upstream_is_deleted() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());

        git(&repo, &["checkout", "-q", "-b", "b"]);
        std::fs::write(repo.join("work.txt"), "v1").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "work"]);
        git(&repo, &["push", "-q", "-u", "origin", "b"]);
        // Rewrite the tip locally — origin/b still points at the pre-rewrite
        // commit, so local b and origin/b have now diverged (b is no longer
        // an ancestor of its own upstream).
        git(&repo, &["commit", "-q", "--amend", "-m", "work (amended)"]);
        git(&repo, &["checkout", "-q", "main"]);
        git(&repo, &["merge", "-q", "--no-ff", "b", "-m", "merge b"]);
        // Push the merge so `origin/main` (the trunk-ancestry check's target)
        // actually contains the rewritten commit.
        git(&repo, &["push", "-q", "origin", "main"]);

        // Sanity: this fixture really does reproduce git's own `-d` refusal.
        let d = git(&repo, &["branch", "-d", "b"]);
        assert!(
            !d.status.success(),
            "fixture must reproduce git's own -d refusal on a diverged upstream"
        );
        let stderr = String::from_utf8_lossy(&d.stderr);
        assert!(
            stderr.contains("not yet merged"),
            "unexpected git -d stderr: {stderr}"
        );
        assert!(
            git(&repo, &["rev-parse", "--verify", "refs/heads/b"])
                .status
                .success(),
            "the failed -d must not have removed the branch"
        );

        let t = target(&repo, None, Some("b"));
        let (msg, _) = apply_repo_hygiene(ACTION_REPO_BRANCH_DELETE, &t)
            .await
            .unwrap();
        let msg = msg.unwrap();
        assert!(msg.contains("deleted"), "{msg}");
        assert!(
            !git(&repo, &["rev-parse", "--verify", "refs/heads/b"])
                .status
                .success(),
            "branch must actually be gone"
        );
    }

    // ── Merged-verdict honesty ──

    #[test]
    fn merged_verdict_records_which_path_decided() {
        // gh decides (squash-aware) even when ancestry disagrees.
        let (m, via) = merged_verdict(Some(true), Some(false)).unwrap();
        assert!(m);
        assert!(via.contains("gh"), "gh path must be named: {via}");
        // Ancestry fallback names itself.
        let (m, via) = merged_verdict(None, Some(true)).unwrap();
        assert!(m);
        assert!(via.contains("merge-base ancestry"), "{via}");
        // Unmerged with gh silent states the squash-merge caveat honestly.
        let (m, via) = merged_verdict(None, Some(false)).unwrap();
        assert!(!m);
        assert!(via.contains("gh unavailable"), "{via}");
        // Both readable and both no → definite unmerged.
        let (m, via) = merged_verdict(Some(false), Some(false)).unwrap();
        assert!(!m);
        assert!(via.contains("no merged PR"), "{via}");
        // Nothing readable → cannot determine.
        assert!(merged_verdict(None, None).is_none());
        assert!(merged_verdict(Some(false), None).is_none());
    }

    // ── Anti-nag proposer ──

    async fn test_pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        pool
    }

    fn proposal(branch: &str) -> RepoHygieneProposal {
        RepoHygieneProposal {
            action_class: ACTION_REPO_BRANCH_DELETE.to_string(),
            repo_path: "/tmp/proj".to_string(),
            worktree_path: None,
            branch: Some(branch.to_string()),
            evidence: vec![
                format!("branch: {branch}"),
                "sha: abc1234".to_string(),
                "merged via: merge-base ancestry".to_string(),
                "age: 41 days".to_string(),
            ],
            headline: format!("Tidy up: delete the merged branch {branch}?"),
            project_id: None,
        }
    }

    #[tokio::test]
    async fn proposer_files_a_tier2_risk_gate_with_repo_target() {
        let pool = test_pool().await;
        let id = propose_repo_hygiene(&pool, proposal("feature/old"))
            .await
            .unwrap()
            .expect("first pitch files");
        let d = decisions::get_decision(&pool, &id).await.unwrap().unwrap();
        assert_eq!(d.kind, "risk_gate");
        assert_eq!(d.tier, 2, "repo hygiene must be user-only");
        let payload: decisions::RiskGatePayload =
            serde_json::from_value(d.payload.clone()).unwrap();
        assert_eq!(payload.action_class, ACTION_REPO_BRANCH_DELETE);
        assert_eq!(payload.requested_by, "steward");
        let t = payload.repo_target.expect("repo_target present");
        assert_eq!(t.branch.as_deref(), Some("feature/old"));
        assert_eq!(t.evidence.len(), 4);
        assert!(d.detail.contains("merged via"));
    }

    #[tokio::test]
    async fn open_decision_for_same_target_is_not_repitched() {
        let pool = test_pool().await;
        assert!(propose_repo_hygiene(&pool, proposal("feature/dup"))
            .await
            .unwrap()
            .is_some());
        assert!(
            propose_repo_hygiene(&pool, proposal("feature/dup"))
                .await
                .unwrap()
                .is_none(),
            "anti-nag: an open decision for the target blocks a re-pitch"
        );
        // A different target still files.
        assert!(propose_repo_hygiene(&pool, proposal("feature/other"))
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn rejected_target_is_never_repitched() {
        let pool = test_pool().await;
        let id = propose_repo_hygiene(&pool, proposal("feature/no"))
            .await
            .unwrap()
            .unwrap();
        decisions::answer_decision(
            &pool,
            &id,
            &decisions::DecisionAnswer {
                answer: "reject".to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        assert!(
            propose_repo_hygiene(&pool, proposal("feature/no"))
                .await
                .unwrap()
                .is_none(),
            "anti-nag: a rejected target is remembered, never re-pitched"
        );
    }
}
