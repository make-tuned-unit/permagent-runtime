//! Action affordance endpoints for automation findings.
//!
//! Findings are cleanup/optimization items produced by recipes like Storage
//! Insights. Users act on them via Trash/Keep buttons in the Automate tab.
//!
//! Files go to native macOS Trash via the `trash` crate — NOT shell rm or
//! filesystem mv to ~/.Trash. The ledger retains the original path; native
//! Trash receives a verified staging path, so Finder restoration uses staging.
//!
//! A list is changed only through `OpenList`, which holds the lock of that list
//! from reading to saving. All of it is blocking work and runs in `blocking`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use permagent::storage_health::classify;
use permagent::storage_health::inuse::action::{
    self, ActionProbe, ActivityProbe, CargoLocks, CleanupLock, LockProvider, NOTHING_TO_CLEAN,
};
use permagent::storage_health::inuse::staging::{self, Stranded, Waiting};
use permagent::storage_health::kept::{self, Kept, KeptItem};
use permagent::storage_health::ledger::{self, Identity};
use serde::{Deserialize, Serialize};

use crate::state::AppState;

// ── iCloud eviction check (NSURL API) ─────────────────────────────

/// Check if a file is an iCloud-evicted stub using the authoritative
/// NSURLUbiquitousItemDownloadingStatusKey API.
///
/// Returns true when the file is ubiquitous AND its downloading status
/// is NotDownloaded — meaning content lives only in iCloud with zero
/// local disk allocation. This is consistent with the blocks()-based
/// `is_icloud_evicted` in safety.rs but uses the OS-level API as the
/// authoritative source for the delete guard.
#[cfg(target_os = "macos")]
fn is_icloud_evicted_nsurl(path: &Path) -> bool {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSString, NSURL};

    let path_str = match path.to_str() {
        Some(s) => s,
        None => return false,
    };

    let ns_path = NSString::from_str(path_str);
    let url = NSURL::fileURLWithPath(&ns_path);

    // NSURLIsUbiquitousItemKey — is this file managed by iCloud?
    let is_ubiquitous_key = NSString::from_str("NSURLIsUbiquitousItemKey");
    let mut ubiq_val: Option<Retained<AnyObject>> = None;
    let got_ubiq = unsafe { url.getResourceValue_forKey_error(&mut ubiq_val, &is_ubiquitous_key) };

    match (got_ubiq.is_ok(), &ubiq_val) {
        (true, Some(val)) => {
            let is_ubiq: bool = unsafe { objc2::msg_send![val, boolValue] };
            if !is_ubiq {
                return false; // Not an iCloud-managed file — allow trash
            }
        }
        // A nil value is what NSURL returns for every ordinary local file
        // (verified on a real ~/Downloads file, 2026-09-22): it means "not an
        // iCloud item", not "status unavailable". Treating nil as evicted
        // refused every cleanup on the machine. Only a REAL read error below
        // fails closed.
        (true, None) => return false,
        (false, _) => return true,
    }

    // NSURLUbiquitousItemDownloadingStatusKey
    let status_key = NSString::from_str("NSURLUbiquitousItemDownloadingStatusKey");
    let mut status_val: Option<Retained<AnyObject>> = None;
    let got_status = unsafe { url.getResourceValue_forKey_error(&mut status_val, &status_key) };

    match (got_status.is_ok(), status_val) {
        (true, Some(val)) => {
            // The value is an NSString; cast and compare
            // SAFETY: the NSURL API returns an NSString for this key
            let status_str: Retained<NSString> = unsafe { Retained::cast_unchecked(val) };
            let not_downloaded =
                NSString::from_str("NSURLUbiquitousItemDownloadingStatusNotDownloaded");
            status_str.isEqualToString(&not_downloaded)
        }
        _ => true, // Unknown downloading status is not deletion authority
    }
}

// ── Sensitive path validation ──────────────────────────────────────

fn is_sensitive_path(path: &Path) -> bool {
    let path_str = path.to_string_lossy();
    let lower = path_str.to_lowercase();

    // Blocked directory prefixes
    let blocked_dirs = [
        "/.ssh/",
        "/.aws/",
        "/.gcp/",
        "/.gnupg/",
        "/library/keychains/",
    ];
    for dir in &blocked_dirs {
        if lower.contains(dir) {
            return true;
        }
    }

    // Blocked filename patterns
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let name_lower = name.to_lowercase();
        if name_lower.contains(".env")
            || name_lower.contains("credentials")
            || name_lower.contains("id_rsa")
            || name_lower.contains("id_ed25519")
            || name_lower.ends_with(".key")
            || name_lower.ends_with(".pem")
        {
            return true;
        }
    }

    false
}

// ── Findings storage ───────────────────────────────────────────────

/// The folders one request works with, read from the environment once.
struct Place {
    findings: PathBuf,
    home: PathBuf,
    data: PathBuf,
}

impl Place {
    fn current() -> Self {
        Self {
            findings: ledger::findings_dir(),
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default(),
            data: permagent::config::paths::Paths::state_dir(),
        }
    }
}

type Refusal = (StatusCode, Json<ErrorBody>);

fn refuse(code: StatusCode, error: impl Into<String>) -> Refusal {
    let error = error.into();
    (code, Json(ErrorBody { error }))
}

/// Runs work that reads files, starts `lsof` or waits for the lock of a list
/// away from the threads that serve requests. It ends even if the caller has
/// gone, so a started clean-up is always written down.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Refusal> {
    tokio::task::spawn_blocking(work).await.map_err(|error| {
        tracing::error!("Clean-up request ended early: {error}");
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The clean-up ended early. Open this list again to see what was moved.",
        )
    })
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Finding {
    pub id: String,
    #[serde(default)]
    pub observed_at: Option<String>,
    #[serde(rename = "type")]
    pub finding_type: String,
    pub path: String,
    pub size_bytes: u64,
    pub age_days: Option<u64>,
    pub recommendation: String,
    /// Stable removal category — `classify::CAT_*`. This is what the action
    /// path enforces on, NOT the finding type: on 2026-08-24 every one of 33
    /// findings was type `dev_cache`/`app_cache`/`build_artifact` and every one
    /// of them therefore said "Safe to remove", including a target dir with
    /// five live rustc processes in it.
    #[serde(default = "default_category")]
    pub category: String,
    /// One line naming what removing this costs.
    #[serde(default)]
    pub consequence: Option<String>,
    pub action_taken: Option<String>,
    pub actioned_at: Option<String>,
    pub size_recovered_bytes: Option<u64>,
    /// Which route took the action: a UI click, a UI bulk sweep, an agent
    /// tool, or a raw API call. Recorded so the ledger can answer "who
    /// deleted 133 GB and how" without guessing.
    #[serde(default)]
    pub action_source: Option<String>,
    /// Another saved finding already covers this path. Listed, not deleted on
    /// its own, so the same bytes are not trashed twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contained_in: Option<String>,
    /// Present when deleting this row would also delete an in-use or protected
    /// path. The category is unchanged; the action path refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    /// What the scan saw at the path. The action compares it, so a new file
    /// under an old name is never moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
}

/// Ledgers written before categories existed carry no `category`. Nothing
/// about them was ever verified, so they read as "review", not as "safe".
fn default_category() -> String {
    classify::CAT_REVIEW.to_string()
}

/// Current observation returned for every named pending finding.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Eligibility {
    pub finding_id: String,
    pub category: String,
    pub eligible: bool,
    pub reason: String,
    pub protection: String,
    pub observed_at: String,
    pub profiles: Vec<ProfileResult>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ProfileResult {
    pub path: String,
    pub status: String,
    pub reason: String,
    pub bytes: u64,
    pub moved_bytes: u64,
    pub moved: usize,
    pub skipped: usize,
    pub failed: usize,
}

fn profile_availability(
    target: &Path,
    probe: &dyn ActivityProbe,
    locks: &dyn LockProvider,
    release_verified: bool,
) -> Result<Vec<ProfileResult>, String> {
    action::cargo_profiles(target)?.into_iter().map(|profile| {
        let mut result = ProfileResult { path: profile.path.to_string_lossy().into_owned(),
            status: "eligible".into(), reason: "Available build outputs".into(),
            bytes: profile.size_bytes, moved_bytes: 0, moved: 0, skipped: 0, failed: 0 };
        let outcome = (|| {
            if let Some(reason) = profile.reason { return Err(reason); }
            if !probe.check(&profile.path)?.is_empty() { return Err("Profile in use: active process".into()); }
            let _guard = locks.acquire(&profile.path)?;
            if !release_verified { return Err("Unsupported layout: real Cargo coordination acceptance is not yet verified".into()); }
            Ok(())
        })();
        if let Err(reason) = outcome {
            result.status = if reason.starts_with("Profile in use:") { "busy" } else { "unsupported" }.into();
            result.reason = reason;
        }
        Ok(result)
    }).collect()
}

/// Why a path stays because of what the owner decided about another row or, in
/// `kept`, in any list: the same path, a folder around it, or something in it.
/// If nobody can say what was kept, everything stays.
fn kept_reason(
    findings: &[Finding],
    index: usize,
    kept: Result<&[KeptItem], &String>,
) -> Option<String> {
    let kept = match kept {
        Ok(kept) => kept,
        Err(error) => return Some(format!("Nothing was moved, because {error}")),
    };
    let path = Path::new(&findings[index].path);
    let in_this_list = findings.iter().enumerate().find_map(|(i, other)| {
        let decided = other.action_taken.as_deref()?;
        if i == index || decided == "trashed" {
            return None;
        }
        kept::relation(path, Path::new(&other.path))
    });
    in_this_list
        .or_else(|| kept::reason(kept, path))
        .map(str::to_owned)
}

fn not_eligible(f: &Finding, reason: &str) -> Eligibility {
    Eligibility {
        finding_id: f.id.clone(),
        category: f.category.clone(),
        eligible: false,
        reason: reason.into(),
        protection: if classify::is_rust_target(Path::new(&f.path)) {
            "cargo-lock-required".into()
        } else {
            "probe-only".into()
        },
        observed_at: Utc::now().to_rfc3339(),
        profiles: Vec::new(),
    }
}

fn eligibility(
    f: &mut Finding,
    include_regenerable: bool,
    include_review: bool,
    home: &Path,
    probe: &dyn ActivityProbe,
) -> Eligibility {
    let found = std::fs::symlink_metadata(&f.path);
    eligibility_of(f, &found, include_regenerable, include_review, home, probe)
}

/// `found` is what lies at the path now. An action passes the reading it then
/// moves by: checking the row against another one would leave a gap in between.
fn eligibility_of(
    f: &mut Finding,
    found: &std::io::Result<std::fs::Metadata>,
    include_regenerable: bool,
    include_review: bool,
    home: &Path,
    probe: &dyn ActivityProbe,
) -> Eligibility {
    let mut result = not_eligible(f, "");
    if let Some(reason) = f.blocked_reason.clone() {
        result.reason = reason;
        return result;
    }
    if f.contained_in.is_some()
        && f.category != classify::CAT_IN_USE
        && f.category != classify::CAT_MACOS
    {
        result.reason = "Included in another finding; it is removed only with that item".into();
        return result;
    }
    let check = || -> Result<classify::Classification, String> {
        if !classify::ALL_CATEGORIES.contains(&f.category.as_str()) {
            return Err("Unknown category".into());
        }
        if f.action_taken.is_some() {
            return Err("Already actioned".into());
        }
        let path = Path::new(&f.path);
        action::validate_path(&f.finding_type, path, home)?;
        if is_sensitive_path(path) {
            return Err("Sensitive path is excluded".into());
        }
        let found = found.as_ref().map_err(|e| e.to_string())?;
        if let Some(reason) = ledger::changed_since_scan(f.identity.as_ref(), found) {
            return Err(reason.into());
        }
        #[cfg(target_os = "macos")]
        if is_icloud_evicted_nsurl(path) {
            return Err("iCloud content is not downloaded or its status is unavailable".into());
        }
        if classify::is_rust_target(path) {
            return Ok(classify::Classification {
                category: classify::CAT_REGENERABLE,
                recommendation: classify::category_label(classify::CAT_REGENERABLE).into(),
                consequence: Some("Cleaned outputs will need rebuilding.".into()),
            });
        }
        action::current_classification(&f.finding_type, path, f.size_bytes, probe)
    };
    match check() {
        Err(reason) => {
            result.reason = reason;
            return result;
        }
        Ok(c) => {
            f.category = c.category.into();
            f.recommendation = c.recommendation;
            f.consequence = c.consequence;
            f.observed_at = Some(result.observed_at.clone());
            result.category = f.category.clone();
            result.eligible = match c.category {
                classify::CAT_SAFE => true,
                classify::CAT_REGENERABLE => include_regenerable,
                classify::CAT_REVIEW => include_review,
                _ => false,
            };
            result.reason = match c.category {
                classify::CAT_REGENERABLE if !include_regenerable => {
                    "Rebuildable items require acknowledgment".into()
                }
                classify::CAT_REVIEW if !include_review => {
                    "Reviewed files require acknowledgment".into()
                }
                classify::CAT_MACOS => {
                    "Managed by macOS; use System Settings > General > Storage".into()
                }
                _ => f
                    .consequence
                    .clone()
                    .unwrap_or_else(|| classify::category_label(c.category).into()),
            };
        }
    }
    if result.category == classify::CAT_REGENERABLE
        && classify::is_rust_target(Path::new(&f.path))
        && action::validate_path(&f.finding_type, Path::new(&f.path), home).is_ok()
    {
        result.protection = "cargo-profile-locks".into();
        match profile_availability(
            Path::new(&f.path),
            probe,
            &CargoLocks,
            action::CARGO_PROFILE_RELEASE_VERIFIED,
        ) {
            Ok(profiles) => {
                result.eligible =
                    include_regenerable && profiles.iter().any(|p| p.status == "eligible");
                if profiles.iter().any(|p| p.status == "busy")
                    && !profiles.iter().any(|p| p.status == "eligible")
                {
                    result.reason =
                        "Profiles in use are skipped; other unsupported profiles remain excluded"
                            .into();
                } else if !profiles.iter().any(|p| p.status == "eligible") {
                    let nothing = |p: &ProfileResult| p.reason.starts_with(NOTHING_TO_CLEAN);
                    result.reason = if !profiles.is_empty() && profiles.iter().all(nothing) {
                        NOTHING_TO_CLEAN
                    } else {
                        "Unsupported layout: no verified eligible Cargo profiles"
                    }
                    .into();
                }
                result.profiles = profiles;
            }
            Err(reason) => {
                result.eligible = false;
                result.reason = format!("Unsupported layout: {reason}");
            }
        }
    }
    result
}

/// One action boundary shared by the HTTP routes and hermetic race tests.
struct ActionChecks<'a> {
    run_id: &'a str,
    source: &'a str,
    selected_profiles: &'a [String],
    home: &'a Path,
    data: &'a Path,
    /// The folder of the lists, and of what the owner kept.
    lists: &'a Path,
    probe: &'a dyn ActivityProbe,
    locks: &'a dyn LockProvider,
    include_regenerable: bool,
    include_review: bool,
}

impl ActionChecks<'_> {
    /// Asks once more, right before something leaves its place, and nobody can
    /// add a "Keep" while the answer is open. Close it before the Trash is
    /// called: that can wait for the owner, and nobody else shall wait with it.
    fn open_unless_kept(&self, paths: &[&Path]) -> Result<Kept, String> {
        let kept =
            kept::open(self.lists).map_err(|e| format!("The clean-up stopped, because {e}"))?;
        let reason = paths
            .iter()
            .find_map(|path| kept::reason(&kept.items, path));
        match reason {
            Some(reason) => Err(reason.into()),
            None => Ok(kept),
        }
    }

    fn waiting<'a>(&'a self, id: &'a str) -> Waiting<'a> {
        Waiting {
            home: self.home,
            data: self.data,
            run: self.run_id,
            id,
        }
    }
}

/// Moves what lies at the path of the row to the Trash and returns its size.
/// The path is the waiting place, not the one in the list.
type Trash<'a> = dyn FnMut(&Finding) -> Result<u64, String> + 'a;

/// Writes the row into the list on disk.
type Record<'a> = dyn FnMut(&Finding) -> Result<(), String> + 'a;

#[derive(Debug, Default, PartialEq)]
struct Moved {
    bytes: u64,
    /// Something is in the Trash and the list on disk does not say so. Nothing
    /// more may be moved for this request.
    unrecorded: Option<String>,
    /// Why the rest of a build output stays: the owner decided to keep it while
    /// the first part moved, or nobody can say any more.
    kept: Option<String>,
}

/// Stamps what moved, and writes it down before anything else can happen.
fn record_move(
    f: &mut Finding,
    checks: &ActionChecks<'_>,
    moved: &mut Moved,
    path: &Path,
    record: &mut Record<'_>,
) {
    f.actioned_at = Some(Utc::now().to_rfc3339());
    f.action_source = Some(checks.source.to_string());
    if let Err(error) = record(f) {
        tracing::error!(
            "Moved '{}' to the Trash but the action ledger write failed: {error}",
            path.display()
        );
        moved.unrecorded = Some(format!(
            "\"{}\" was moved to the Trash, but this could not be written down ({error}). \
             The clean-up stopped there.",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
}

fn checked_trash(
    f: &mut Finding,
    checks: &ActionChecks<'_>,
    trash: &mut Trash<'_>,
    record: &mut Record<'_>,
) -> (Eligibility, Result<Moved, String>) {
    let found = std::fs::symlink_metadata(&f.path);
    let mut current = eligibility_of(
        f,
        &found,
        checks.include_regenerable,
        checks.include_review,
        checks.home,
        checks.probe,
    );
    let result = (|| {
        if !current.eligible {
            for profile in &mut current.profiles {
                if checks.selected_profiles.contains(&profile.path) {
                    profile.skipped += 1;
                }
            }
            return Err(current.reason.clone());
        }
        if classify::is_rust_target(Path::new(&f.path)) {
            return clean_profiles(f, checks, &mut current.profiles, trash, record);
        }
        let _guard = lock_finding(f, checks.locks)?;
        let original = PathBuf::from(&f.path);
        action::validate_path(&f.finding_type, &original, checks.home)?;
        // The reading the row was checked against, never a newer one.
        let before = found.map_err(|e| e.to_string())?;
        let after = std::fs::symlink_metadata(&original).map_err(|e| e.to_string())?;
        if !Identity::of(&before).is_some_and(|before| before.matches(&after)) {
            return Err("Path changed during availability check".into());
        }
        let kept = checks.open_unless_kept(&[&original])?;
        let bytes = staging::with_staged(
            &checks.waiting(&f.id),
            &original,
            &before,
            || {},
            |staged| {
                drop(kept);
                let mut item = f.clone();
                item.path = staged.to_string_lossy().into_owned();
                trash(&item)
            },
        )?;
        f.action_taken = Some("trashed".into());
        f.size_recovered_bytes = Some(bytes);
        let mut moved = Moved {
            bytes,
            ..Moved::default()
        };
        record_move(f, checks, &mut moved, &original, record);
        Ok(moved)
    })();
    if let Err(reason) = &result {
        current.eligible = false;
        current.reason = reason.clone();
    }
    (current, result)
}

/// The one way from a row of an open list to the Trash.
fn move_row(
    list: &mut OpenList<'_>,
    index: usize,
    f: &mut Finding,
    checks: &ActionChecks<'_>,
    trash: &mut Trash<'_>,
) -> (Eligibility, Result<Moved, String>) {
    // Nobody else can decide in this list now. What is kept in other lists can
    // still change, so `open_unless_kept` asks again before anything moves.
    let kept = kept::read(list.dir);
    if let Some(reason) = kept_reason(&list.data.findings, index, kept.as_deref()) {
        return (not_eligible(f, &reason), Err(reason));
    }
    checked_trash(f, checks, trash, &mut |f| list.record(index, f))
}

/// Selection is the exact profile snapshot confirmed by the user. Newly
/// created custom profiles never join it, and the root itself is never moved.
fn clean_profiles(
    f: &mut Finding,
    checks: &ActionChecks<'_>,
    profiles: &mut Vec<ProfileResult>,
    trash: &mut Trash<'_>,
    record: &mut Record<'_>,
) -> Result<Moved, String> {
    if checks.selected_profiles.is_empty() {
        return Err("Exact profile_paths are required for Cargo cleanup".into());
    }
    for path in checks.selected_profiles {
        if !profiles.iter().any(|p| &p.path == path) {
            profiles.push(ProfileResult {
                path: path.clone(),
                status: "unsupported".into(),
                reason: "Selected profile is absent from the current supported layout".into(),
                bytes: 0,
                moved_bytes: 0,
                moved: 0,
                skipped: 0,
                failed: 0,
            });
        }
    }
    let mut moved = Moved::default();
    let mut moved_items = 0;
    for profile in profiles {
        if moved.unrecorded.is_some() {
            break;
        }
        if !checks.selected_profiles.contains(&profile.path) {
            continue;
        }
        if profile.status != "eligible" {
            profile.skipped += 1;
            continue;
        }
        if let Some(reason) = &moved.kept {
            profile.skipped += 1;
            profile.status = "skipped".into();
            profile.reason = reason.clone();
            continue;
        }
        let outcome = (|| {
            action::validate_path(&f.finding_type, Path::new(&f.path), checks.home)?;
            if !checks.probe.check(Path::new(&profile.path))?.is_empty() {
                return Err("Profile in use: active process".into());
            }
            let _guard = checks.locks.acquire(Path::new(&profile.path))?;
            let contents = action::profile_contents(Path::new(&profile.path))?;
            for output in contents.outputs {
                // What could not be moved needs its proof at the next clean-up.
                if output.is_proof && profile.failed > 0 {
                    break;
                }
                let bytes = action::measured_bytes(&output.path)?;
                let mut item = f.clone();
                item.size_bytes = bytes;
                let kept = checks
                    .open_unless_kept(&[Path::new(&f.path), &output.path])
                    .inspect_err(|reason| moved.kept = Some(reason.clone()))?;
                let result = staging::with_staged(
                    &checks.waiting(&f.id),
                    &output.path,
                    &output.meta,
                    || {},
                    |staged| {
                        drop(kept);
                        item.path = staged.to_string_lossy().into_owned();
                        trash(&item)
                    },
                );
                match result {
                    Ok(actual) => {
                        profile.moved += 1;
                        moved_items += 1;
                        profile.moved_bytes += actual;
                        moved.bytes += actual;
                        // The root stays open for later scans; the list counts
                        // only the bytes that really moved.
                        f.size_recovered_bytes = Some(f.size_recovered_bytes.unwrap_or(0) + actual);
                        record_move(f, checks, &mut moved, &output.path, record);
                        if let Some(reason) = &moved.unrecorded {
                            return Err(reason.clone());
                        }
                    }
                    Err(reason) => {
                        profile.failed += 1;
                        profile.reason = reason;
                    }
                }
            }
            Ok(contents.left)
        })();
        match outcome {
            Ok(left) => {
                profile.status = if profile.failed == 0 {
                    "moved"
                } else {
                    "failed"
                }
                .into();
                if profile.failed == 0 {
                    profile.reason =
                        "Selected profile outputs moved; profile and coordination files remain"
                            .into();
                }
                profile.reason.push_str(&action::left_in_place(&left));
            }
            Err(reason) => {
                if moved.unrecorded.is_some() {
                    profile.status = "failed".into();
                } else {
                    profile.skipped += 1;
                    profile.status = "skipped".into();
                }
                profile.reason = reason;
            }
        }
    }
    if moved_items == 0 {
        let nothing = || "No selected profile outputs were moved".into();
        return Err(moved.kept.unwrap_or_else(nothing));
    }
    Ok(moved)
}

fn lock_finding(f: &Finding, locks: &dyn LockProvider) -> Result<Box<dyn CleanupLock>, String> {
    if classify::is_rust_target(Path::new(&f.path)) {
        // Never delegate a target root to a per-profile LockProvider.
        let _ = locks;
        Err("Unsupported layout: whole Cargo target removal is excluded".into())
    } else {
        Ok(Box::new(Vec::<std::fs::File>::new()))
    }
}

// ── Action sources ─────────────────────────────────────────────────

/// A Trash/Keep button in the Automate tab.
pub const SOURCE_UI_CLICK: &str = "ui_click";
/// The Automate tab's bulk "Clean Up All" flow.
pub const SOURCE_UI_BULK: &str = "ui_bulk";
/// An agent tool. Refused here — see `refuse_agent_source`.
pub const SOURCE_AGENT_TOOL: &str = "agent_tool";
/// Anything else reaching the endpoint directly.
pub const SOURCE_API: &str = "api";

/// Normalize a caller-supplied source into something safe to store: one of the
/// known values, or `api` for an unrecognized one. Never trust an arbitrary
/// string into the ledger.
fn normalize_source(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(SOURCE_UI_CLICK) => SOURCE_UI_CLICK,
        Some(SOURCE_UI_BULK) => SOURCE_UI_BULK,
        Some(SOURCE_AGENT_TOOL) => SOURCE_AGENT_TOOL,
        _ => SOURCE_API,
    }
    .to_string()
}

/// Agent-initiated destruction does not happen here.
///
/// No agent tool can currently reach this endpoint — `scan_storage_health` is
/// read-only and is the only storage tool that exists. This is the fail-closed
/// guard for the day one is added: an agent-sourced trash must be raised as a
/// Tier-2 decision through the approval ladder (#1095) and taken by the user,
/// not executed on the agent's say-so.
fn refuse_agent_source(source: &str) -> Option<(StatusCode, Json<ErrorBody>)> {
    if source != SOURCE_AGENT_TOOL {
        return None;
    }
    Some((
        StatusCode::FORBIDDEN,
        Json(ErrorBody {
            error: "Agent-initiated trash is not permitted on this endpoint. File it as a \
                    Tier 2 decision (user_data_deletion) through the approval ladder and let \
                    the user take the action."
                .to_string(),
        }),
    ))
}

// ── Category guards ────────────────────────────────────────────────

/// Refuse a bulk trash of a category that must never be swept up.
///
/// "In use" and "Managed by macOS" are not merely deselected by default — a
/// bulk action cannot take them at all, so no sequence of clicks reaches them.
fn bulk_refusal(f: &Finding) -> Option<BlockedItem> {
    if !classify::bulk_trashable(&f.category) {
        return Some(BlockedItem {
            finding_id: f.id.clone(),
            path: f.path.clone(),
            category: f.category.clone(),
            consequence: f.consequence.clone(),
        });
    }
    if f.blocked_reason.is_some() || f.contained_in.is_some() {
        return Some(BlockedItem {
            finding_id: f.id.clone(),
            path: f.path.clone(),
            category: f.category.clone(),
            consequence: f.blocked_reason.clone().or_else(|| {
                f.contained_in
                    .as_ref()
                    .map(|id| format!("Included in finding {id}"))
            }),
        });
    }
    None
}

/// Legacy callers receive a recheck hint for a saved busy category. Even a
/// confirmed request must pass the fresh checked_trash boundary below.
fn confirmation_refusal(f: &Finding, confirmed: bool) -> Option<(StatusCode, Json<ErrorBody>)> {
    if confirmed || !classify::needs_second_confirmation(&f.category) {
        return None;
    }
    let consequence = f
        .consequence
        .clone()
        .unwrap_or_else(|| classify::category_label(&f.category).to_string());
    Some((
        StatusCode::CONFLICT,
        Json(ErrorBody {
            error: format!(
                "{} is {} — {}. Recheck availability before trying again.",
                f.path,
                classify::category_label(&f.category),
                consequence
            ),
        }),
    ))
}

#[derive(Serialize, Deserialize)]
struct FindingsFile {
    run_id: String,
    findings: Vec<Finding>,
}

/// Older lists call the owner's own files "Safe to remove", which would select
/// them without a question.
fn correct_older_rows(findings: &mut [Finding]) {
    for f in findings {
        if classify::is_owner_file(&f.finding_type) && classify::bulk_trashable(&f.category) {
            f.category = classify::CAT_REVIEW.into();
            f.recommendation = classify::category_label(classify::CAT_REVIEW).into();
        }
    }
}

fn load_findings(dir: &Path, run_id: &str) -> Option<FindingsFile> {
    if !valid_automation_run_id(run_id) {
        return None;
    }
    let content = std::fs::read_to_string(dir.join(format!("{run_id}.json"))).ok()?;
    let mut data: FindingsFile = serde_json::from_str(&content).ok()?;
    correct_older_rows(&mut data.findings);
    (data.run_id == run_id).then_some(data)
}

/// A list open for a change. The lock is held as long as this lives, so nobody
/// else's decision is written over by an older copy.
struct OpenList<'a> {
    dir: &'a Path,
    data: FindingsFile,
    _lock: ledger::ListLock,
}

impl<'a> OpenList<'a> {
    fn open(dir: &'a Path, run_id: &str, action: &str) -> Result<Self, Refusal> {
        let missing = || refuse(StatusCode::NOT_FOUND, format!("Run {run_id} not found"));
        // Read once without the lock: a request for an unknown list must not
        // leave a lock file behind.
        load_findings(dir, run_id).ok_or_else(missing)?;
        let lock = ledger::lock_list(dir, run_id).map_err(|e| not_recorded(action, &e))?;
        let data = load_findings(dir, run_id).ok_or_else(missing)?;
        Ok(Self {
            dir,
            data,
            _lock: lock,
        })
    }

    fn save(&self) -> Result<(), String> {
        save_findings_to(self.dir, &self.data)
    }

    fn record(&mut self, index: usize, f: &Finding) -> Result<(), String> {
        self.data.findings[index] = f.clone();
        self.save()
    }
}

/// A new scan has replaced the rows since the page read them.
const ROW_GONE: &str =
    "This row is no longer in the list. Nothing was changed. Open the list again.";

/// Said only while nothing has moved.
fn not_recorded(action: &str, error: &dyn std::fmt::Display) -> Refusal {
    tracing::error!("Action '{action}' could not be written down: {error}");
    refuse(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("The '{action}' action could not be written down ({error}). Nothing was changed."),
    )
}

/// Call it with the lock of the list held.
fn save_findings_to(dir: &Path, data: &FindingsFile) -> Result<(), String> {
    let path = dir.join(format!("{}.json", data.run_id));
    let mut ledger = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    ledger["run_id"] = serde_json::json!(data.run_id);
    ledger["findings"] = serde_json::to_value(&data.findings).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&ledger).map_err(|e| e.to_string())?;
    ledger::write_json(dir, &format!("{}.json", data.run_id), &json)
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

// ── POST /automation/finding/:finding_id/action ────────────────────

#[derive(Deserialize)]
pub struct ActionRequest {
    /// "trash" | "keep" | "skip" | "reopen". The last one takes back a keep.
    action: String,
    run_id: String,
    /// Which route is taking this action — see the `SOURCE_*` constants.
    /// Absent means a raw API call.
    #[serde(default)]
    action_source: Option<String>,
    /// Set by the caller only AFTER the user has been shown the item's
    /// consequence and asked a second time. Required for an in-use or
    /// macOS-managed item.
    #[serde(default)]
    confirmed: bool,
}

/// One finding a bulk action refused to touch, and why.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct BlockedItem {
    pub finding_id: String,
    pub path: String,
    pub category: String,
    pub consequence: Option<String>,
}

#[derive(Serialize)]
pub struct ActionResponse {
    finding_id: String,
    /// What the row says now. Nothing after a "reopen".
    action_taken: Option<String>,
    size_recovered_bytes: Option<u64>,
    timestamp: String,
    /// The item is in the Trash but the list on disk does not say so.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// An action that had to stop answers as a failure, with all it did in the body.
fn answer<T: Serialize>(stopped: bool, done: T) -> Response {
    let status = if stopped {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::OK
    };
    (status, Json(done)).into_response()
}

impl IntoResponse for ActionResponse {
    fn into_response(self) -> Response {
        answer(self.error.is_some(), self)
    }
}

impl IntoResponse for BulkActionResponse {
    fn into_response(self) -> Response {
        answer(self.error.is_some(), self)
    }
}

/// Move what lies at the path to the native macOS Trash. Does NOT touch the
/// list: `checked_trash` stamps and records every move.
///
/// Every guard that used to live inline in `perform_action` lives here, so the
/// bulk path cannot accidentally skip one.
fn trash_one(f: &Finding, source: &str) -> Result<u64, (StatusCode, Json<ErrorBody>)> {
    let finding_path = f.path.clone();
    let file_path = Path::new(&finding_path);

    // Sensitive path validation
    if is_sensitive_path(file_path) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorBody {
                error: format!("Refusing to trash sensitive path: {}", finding_path),
            }),
        ));
    }

    if !file_path.exists() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(ErrorBody {
                error: format!("File not found: {}", finding_path),
            }),
        ));
    }

    // Block iCloud-evicted files whose content is not locally present.
    // Uses the authoritative NSURL downloadingStatus API rather than
    // raw st_flags, consistent with safety::is_icloud_evicted in the
    // scanner.
    #[cfg(target_os = "macos")]
    {
        if is_icloud_evicted_nsurl(file_path) {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(ErrorBody {
                    error: format!(
                        "File content is in iCloud only (not downloaded locally). \
                         No local disk space to recover: {}",
                        finding_path
                    ),
                }),
            ));
        }
    }

    let size = action::measured_bytes(file_path)
        .map_err(|error| (StatusCode::CONFLICT, Json(ErrorBody { error })))?;

    // Native macOS Trash via the `trash` crate.
    // The original path remains in our ledger; Finder sees the staging path.
    // Staging is required to close the source-path substitution race.
    trash::delete(file_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorBody {
                error: format!("Failed to move to Trash: {}", e),
            }),
        )
    })?;

    // The run ledger of a destructive flow. Log WHAT went and by WHICH route:
    // after 2026-08-24 nobody could tell from the logs whether 133 GB left by
    // a UI click or an agent call.
    tracing::info!(
        target: "storage_cleanup",
        finding_id = %f.id,
        path = %finding_path,
        category = %f.category,
        size_bytes = size,
        action_source = %source,
        "trashed a storage finding"
    );
    Ok(size)
}

/// Everything an action reaches beyond its list. Tests bring their own: none
/// may touch the real Trash or the real home.
struct Outside<'a> {
    place: &'a Place,
    probe: &'a dyn ActivityProbe,
    locks: &'a dyn LockProvider,
    trash: &'a mut Trash<'a>,
}

async fn perform_action(
    State(_state): State<Arc<AppState>>,
    AxumPath(finding_id): AxumPath<String>,
    Json(req): Json<ActionRequest>,
) -> Result<ActionResponse, Refusal> {
    let source = normalize_source(req.action_source.as_deref());
    if let Some(refusal) = refuse_agent_source(&source) {
        return Err(refusal);
    }
    let place = Place::current();
    blocking(move || {
        let mut outside = Outside {
            place: &place,
            probe: &ActionProbe,
            locks: &CargoLocks,
            trash: &mut |f| trash_one(f, &source).map_err(|(_, body)| body.0.error),
        };
        act_on_one(&mut outside, &finding_id, &req, &source)
    })
    .await?
}

fn act_on_one(
    outside: &mut Outside<'_>,
    finding_id: &str,
    req: &ActionRequest,
    source: &str,
) -> Result<ActionResponse, Refusal> {
    let reopen = req.action == "reopen";
    if reopen && source != SOURCE_UI_CLICK {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "Only the owner can take back a decision, in the Permagent app.",
        ));
    }
    let mut list = OpenList::open(&outside.place.findings, &req.run_id, &req.action)?;
    let rows = &list.data.findings;
    let idx = rows
        .iter()
        .position(|f| f.id == finding_id)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, ROW_GONE))?;
    let mut f = rows[idx].clone();
    let taken = f.action_taken.as_deref();
    if let Some(taken) = taken.filter(|taken| !reopen || *taken == "trashed") {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("Finding {finding_id} already actioned as {taken}"),
        ));
    }

    let mut done = ActionResponse {
        finding_id: finding_id.into(),
        action_taken: Some(req.action.clone()),
        size_recovered_bytes: None,
        timestamp: Utc::now().to_rfc3339(),
        error: None,
    };
    match req.action.as_str() {
        "trash" => {
            // An in-use or macOS-managed item takes a second, informed yes.
            if let Some(refusal) = confirmation_refusal(&f, req.confirmed) {
                return Err(refusal);
            }
            let checks = ActionChecks {
                home: &outside.place.home,
                data: &outside.place.data,
                lists: &outside.place.findings,
                run_id: &req.run_id,
                source,
                selected_profiles: &[],
                probe: outside.probe,
                locks: outside.locks,
                include_regenerable: true,
                include_review: true,
            };
            let (_, result) = move_row(&mut list, idx, &mut f, &checks, &mut *outside.trash);
            let moved = result.map_err(|error| refuse(StatusCode::CONFLICT, error))?;
            done.action_taken = Some("trashed".into());
            done.size_recovered_bytes = Some(moved.bytes);
            done.error = moved.unrecorded;
        }
        "keep" | "skip" => {
            decide(&mut list.data.findings[idx], &req.action, source);
            // Persist BEFORE responding — a 200 must mean the action stuck.
            save_decisions(&list, &req.action, &[idx])?;
        }
        "reopen" => {
            let f = &mut list.data.findings[idx];
            (f.action_taken, f.actioned_at, f.action_source) = (None, None, None);
            let path = f.path.clone();
            kept::change(list.dir, |kept| kept::forget(kept, &path), || list.save())
                .map_err(|e| not_recorded(&req.action, &e))?;
            done.action_taken = None;
        }
        other => {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                format!("Invalid action: {other}. Must be trash, keep, skip, or reopen."),
            ))
        }
    }
    Ok(done)
}

/// Keep or skip: a decision that moves nothing.
fn decide(f: &mut Finding, action: &str, source: &str) {
    f.action_taken = Some(action.into());
    f.actioned_at = Some(Utc::now().to_rfc3339());
    f.action_source = Some(source.into());
}

/// Saves a list with new decisions. A "Keep" also holds for other lists and for
/// later scans; a "skip" is about this list only.
fn save_decisions(list: &OpenList<'_>, action: &str, rows: &[usize]) -> Result<(), Refusal> {
    let remember = |kept: &mut Vec<KeptItem>| {
        for f in rows.iter().map(|&row| &list.data.findings[row]) {
            let since = f.actioned_at.as_deref().unwrap_or_default();
            if let Some(item) = KeptItem::new(&f.path, &f.finding_type, f.identity.as_ref(), since)
            {
                kept.retain(|other| other.path != item.path);
                kept.push(item);
            }
        }
    };
    let saved = if action == "keep" {
        kept::change(list.dir, remember, || list.save())
    } else {
        list.save()
    };
    saved.map_err(|e| not_recorded(action, &e))
}

// ── POST /automation/run/:run_id/bulk-action ───────────────────────
//
// The whole reason this endpoint exists. Before it, "Clean Up All" was a
// client-side `for` loop over the single-action endpoint, so the server saw 33
// independent, individually-legitimate requests and had no idea a sweep was
// happening. On 2026-08-24 that loop emptied the machine in five seconds.
//
// A sweep is now one request the server can reason about:
//   * it must carry an explicit `confirmed` — the UI sets it only after
//     showing the total size and the per-category counts;
//   * it rechecks exact identities and reports skipped items with reasons;
//     no newly eligible finding silently joins a confirmed selection;
//   * it writes the ledger after every moved item, stamped with
//     `action_source`, and stops when that fails.

#[derive(Deserialize)]
pub struct BulkActionRequest {
    #[serde(default)]
    include_regenerable: bool,
    #[serde(default)]
    include_review: bool,
    /// "trash" | "keep" | "skip".
    action: String,
    /// Exact identities for trash. Empty is permitted only for keep/skip.
    #[serde(default)]
    finding_ids: Vec<String>,
    #[serde(default)]
    profile_paths: HashMap<String, Vec<String>>,
    /// Must be true for a bulk trash. The UI sets it from the confirmation
    /// dialog, never by default.
    #[serde(default)]
    confirmed: bool,
    #[serde(default)]
    action_source: Option<String>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct BulkItemResult {
    pub finding_id: String,
    pub action_taken: Option<String>,
    pub size_recovered_bytes: Option<u64>,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct BulkActionResponse {
    pub availability: Vec<Eligibility>,
    pub run_id: String,
    pub action_source: String,
    pub total_recovered_bytes: u64,
    pub results: Vec<BulkItemResult>,
    /// Skipped items, each with the current reason; other selections proceed.
    pub blocked: Vec<BlockedItem>,
    /// Why the clean-up stopped before its end. `results` holds what was done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Resolve the request's target set: the named findings, or every un-actioned
/// one. Unknown ids are an error, not a silent skip.
fn resolve_bulk_targets(
    data: &FindingsFile,
    ids: &[String],
) -> Result<Vec<usize>, (StatusCode, Json<ErrorBody>)> {
    if ids.is_empty() {
        return Ok(data
            .findings
            .iter()
            .enumerate()
            .filter(|(_, f)| f.action_taken.is_none())
            .map(|(i, _)| i)
            .collect());
    }
    // Backwards, so that the first of two rows with one id wins, as it does for
    // a single action.
    let rows: HashMap<&str, usize> = data
        .findings
        .iter()
        .enumerate()
        .rev()
        .map(|(i, f)| (f.id.as_str(), i))
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let &i = rows
            .get(id.as_str())
            .ok_or_else(|| refuse(StatusCode::NOT_FOUND, ROW_GONE))?;
        if seen.insert(i) {
            out.push(i);
        }
    }
    Ok(out)
}

async fn perform_bulk_action(
    State(_state): State<Arc<AppState>>,
    AxumPath(run_id): AxumPath<String>,
    Json(req): Json<BulkActionRequest>,
) -> Result<BulkActionResponse, Refusal> {
    let source = normalize_source(req.action_source.as_deref());
    if let Some(refusal) = refuse_agent_source(&source) {
        return Err(refusal);
    }
    let place = Place::current();
    blocking(move || {
        let mut outside = Outside {
            place: &place,
            probe: &ActionProbe,
            locks: &CargoLocks,
            trash: &mut |f| trash_one(f, &source).map_err(|(_, body)| body.0.error),
        };
        act_on_many(&mut outside, &run_id, &req, &source)
    })
    .await?
}

fn act_on_many(
    outside: &mut Outside<'_>,
    run_id: &str,
    req: &BulkActionRequest,
    source: &str,
) -> Result<BulkActionResponse, Refusal> {
    let dir = &outside.place.findings;
    let data = load_findings(dir, run_id)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, format!("Run {run_id} not found")))?;
    let targets = resolve_bulk_targets(&data, &req.finding_ids)?;
    let mut done = BulkActionResponse {
        run_id: run_id.into(),
        action_source: source.into(),
        total_recovered_bytes: 0,
        results: Vec::with_capacity(targets.len()),
        blocked: Vec::new(),
        availability: Vec::new(),
        error: None,
    };
    match req.action.as_str() {
        "trash" => {}
        "keep" | "skip" => {
            decide_many(dir, req, source, &mut done)?;
            return Ok(done);
        }
        other => {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                format!("Invalid action: {other}. Must be trash, keep, or skip."),
            ))
        }
    }
    if !req.confirmed {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "A bulk trash requires confirmed=true — the caller must show the \
             total size and the count per category first.",
        ));
    }
    if req.finding_ids.is_empty() {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "Bulk trash requires exact finding_ids",
        ));
    }

    let ids: Vec<String> = targets
        .iter()
        .map(|&i| data.findings[i].id.clone())
        .collect();
    for (n, id) in ids.iter().enumerate() {
        // The lock is taken for each item and the list read again, so a "Keep"
        // pressed while this runs still counts. The pause lets it in.
        if n > 0 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let mut list = match OpenList::open(dir, run_id, &req.action) {
            Ok(list) => list,
            Err(refusal) if n == 0 => return Err(refusal),
            Err(_) => {
                done.error =
                    Some("The clean-up stopped because its list could not be opened again.".into());
                break;
            }
        };
        let rows = &list.data.findings;
        let Some(i) = rows.iter().position(|f| &f.id == id) else {
            done.results.push(BulkItemResult {
                finding_id: id.clone(),
                action_taken: None,
                size_recovered_bytes: None,
                error: Some(ROW_GONE.into()),
            });
            continue;
        };
        let mut f = rows[i].clone();
        if f.action_taken.is_some() {
            done.already_actioned(&f);
            continue;
        }
        let checks = ActionChecks {
            home: &outside.place.home,
            data: &outside.place.data,
            lists: dir,
            run_id,
            source,
            selected_profiles: req.profile_paths.get(id).map(Vec::as_slice).unwrap_or(&[]),
            probe: outside.probe,
            locks: outside.locks,
            include_regenerable: req.include_regenerable,
            include_review: req.include_review,
        };
        let (current, result) = move_row(&mut list, i, &mut f, &checks, &mut *outside.trash);
        if !current.eligible {
            done.blocked.push(BlockedItem {
                finding_id: id.clone(),
                path: f.path.clone(),
                category: current.category.clone(),
                consequence: Some(current.reason.clone()),
            });
        }
        done.availability.push(current);
        match result {
            Ok(moved) => {
                done.total_recovered_bytes += moved.bytes;
                done.results.push(BulkItemResult {
                    finding_id: id.clone(),
                    action_taken: f.action_taken.clone(),
                    size_recovered_bytes: Some(moved.bytes),
                    error: moved.unrecorded.clone().or(moved.kept),
                });
                if moved.unrecorded.is_some() {
                    done.error = moved.unrecorded;
                    break;
                }
            }
            // One failure does not abort the rest — but it IS reported.
            Err(error) => done.results.push(BulkItemResult {
                finding_id: id.clone(),
                action_taken: None,
                size_recovered_bytes: None,
                error: Some(error),
            }),
        }
    }
    Ok(done)
}

/// Nothing moves here, so the whole selection is one change and one write.
fn decide_many(
    dir: &Path,
    req: &BulkActionRequest,
    source: &str,
    done: &mut BulkActionResponse,
) -> Result<(), Refusal> {
    let mut list = OpenList::open(dir, &done.run_id, &req.action)?;
    let mut decided = Vec::new();
    for i in resolve_bulk_targets(&list.data, &req.finding_ids)? {
        let f = &mut list.data.findings[i];
        if f.action_taken.is_some() {
            done.already_actioned(f);
            continue;
        }
        decide(f, &req.action, source);
        decided.push(i);
        done.results.push(BulkItemResult {
            finding_id: f.id.clone(),
            action_taken: f.action_taken.clone(),
            size_recovered_bytes: None,
            error: None,
        });
    }
    save_decisions(&list, &req.action, &decided)
}

impl BulkActionResponse {
    fn already_actioned(&mut self, f: &Finding) {
        self.availability.push(not_eligible(f, "Already actioned"));
        self.results.push(BulkItemResult {
            finding_id: f.id.clone(),
            action_taken: f.action_taken.clone(),
            size_recovered_bytes: f.size_recovered_bytes,
            error: Some("already actioned".to_string()),
        });
    }
}

// ── GET /automation/run/:run_id/bulk-preview ───────────────────────
//
// What the confirmation dialog is built from: the total, the count and bytes
// per category, and the items a bulk action will refuse. Derived server-side
// so the number the user confirms and the number the server enforces come from
// the same place.

#[derive(Serialize, Debug, PartialEq)]
pub struct CategorySummary {
    pub category: String,
    pub label: String,
    pub count: usize,
    pub bytes: u64,
    pub bulk_trashable: bool,
    pub default_selected: bool,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct BulkPreviewResponse {
    pub availability: Vec<Eligibility>,
    pub findings: Vec<Finding>,
    pub run_id: String,
    pub pending_count: usize,
    pub pending_bytes: u64,
    /// What a bulk trash would take with nothing opted in — safe only.
    pub default_selected_count: usize,
    pub default_selected_bytes: u64,
    /// Currently eligible under this request's acknowledgments.
    pub eligible_count: usize,
    pub eligible_bytes: u64,
    pub by_category: Vec<CategorySummary>,
    pub blocked: Vec<BlockedItem>,
}

/// Pure summary over a ledger — no I/O, so it is directly testable.
fn bulk_preview(data: &FindingsFile) -> BulkPreviewResponse {
    use std::collections::BTreeMap;
    let pending: Vec<&Finding> = data
        .findings
        .iter()
        .filter(|f| f.action_taken.is_none())
        .collect();

    let mut by: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for f in &pending {
        let e = by.entry(f.category.as_str()).or_insert((0, 0));
        e.0 += 1;
        e.1 += f.size_bytes;
    }

    let mut by_category: Vec<CategorySummary> = by
        .into_iter()
        .map(|(cat, (count, bytes))| CategorySummary {
            category: cat.to_string(),
            label: classify::category_label(cat).to_string(),
            count,
            bytes,
            bulk_trashable: classify::bulk_trashable(cat),
            default_selected: classify::default_selected(cat),
        })
        .collect();
    by_category.sort_by_key(|c| std::cmp::Reverse(c.bytes));

    let sum = |pred: fn(&str) -> bool| -> (usize, u64) {
        pending
            .iter()
            .filter(|f| pred(&f.category))
            .fold((0, 0), |(c, b), f| (c + 1, b + f.size_bytes))
    };
    let (default_selected_count, default_selected_bytes) = sum(classify::default_selected);
    let (eligible_count, eligible_bytes) = sum(classify::bulk_trashable);

    BulkPreviewResponse {
        availability: Vec::new(),
        findings: data.findings.clone(),
        run_id: data.run_id.clone(),
        pending_count: pending.len(),
        pending_bytes: pending.iter().map(|f| f.size_bytes).sum(),
        default_selected_count,
        default_selected_bytes,
        eligible_count,
        eligible_bytes,
        by_category,
        blocked: pending.iter().filter_map(|f| bulk_refusal(f)).collect(),
    }
}

#[derive(Default, Deserialize)]
struct PreviewOptions {
    #[serde(default)]
    include_regenerable: bool,
    #[serde(default)]
    include_review: bool,
    /// Comma-separated exact identities; absent means all pending for display.
    finding_ids: Option<String>,
}

async fn get_bulk_preview(
    State(_state): State<Arc<AppState>>,
    AxumPath(run_id): AxumPath<String>,
    axum::extract::Query(options): axum::extract::Query<PreviewOptions>,
) -> Result<Json<BulkPreviewResponse>, Refusal> {
    let place = Place::current();
    blocking(move || preview(&place, &run_id, &options, &ActionProbe))
        .await?
        .map(Json)
}

fn preview(
    place: &Place,
    run_id: &str,
    options: &PreviewOptions,
    probe: &dyn ActivityProbe,
) -> Result<BulkPreviewResponse, Refusal> {
    let mut data = load_findings(&place.findings, run_id)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, format!("Run {run_id} not found")))?;
    let ids: Vec<String> = options
        .finding_ids
        .as_deref()
        .map(|s| s.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    let mut targets = resolve_bulk_targets(&data, &ids)?;
    targets.retain(|&i| data.findings[i].action_taken.is_none());
    let kept = kept::read(&place.findings);
    let mut rows: Vec<RowCheck> = targets
        .iter()
        .map(|&i| {
            let f = data.findings[i].clone();
            let kept = kept_reason(&data.findings, i, kept.as_deref());
            let result = kept.map(|reason| not_eligible(&f, &reason));
            (f, result)
        })
        .collect();
    check_rows(&mut rows, |f| {
        eligibility(
            f,
            options.include_regenerable,
            options.include_review,
            &place.home,
            probe,
        )
    });
    let mut checked = Vec::with_capacity(rows.len());
    for (&i, (f, result)) in targets.iter().zip(rows) {
        data.findings[i] = f;
        checked.extend(result.map(|result| (i, result)));
    }

    let mut response = bulk_preview(&data);
    (
        response.default_selected_count,
        response.default_selected_bytes,
    ) = (0, 0);
    (response.eligible_count, response.eligible_bytes) = (0, 0);
    response.blocked.clear();
    for (i, e) in &checked {
        let f = &data.findings[*i];
        if !e.eligible {
            response.blocked.push(BlockedItem {
                finding_id: f.id.clone(),
                path: f.path.clone(),
                category: e.category.clone(),
                consequence: Some(e.reason.clone()),
            });
            continue;
        }
        if e.category == classify::CAT_SAFE {
            response.default_selected_count += 1;
            response.default_selected_bytes += f.size_bytes;
        }
        response.eligible_count += 1;
        response.eligible_bytes += if e.protection == "cargo-profile-locks" {
            let profiles = e.profiles.iter().filter(|p| p.status == "eligible");
            profiles.map(|p| p.bytes).sum()
        } else {
            f.size_bytes
        };
    }
    response.availability = checked.into_iter().map(|(_, e)| e).collect();
    Ok(response)
}

/// Each check starts an `lsof` that reads a whole folder. More of them at once
/// would only wait for the disk.
const CHECKS_AT_ONCE: usize = 4;

/// A row and what is known about it. `None` until it is checked.
type RowCheck = (Finding, Option<Eligibility>);

/// Checks the rows nothing is known about yet, on threads of its own.
fn check_rows(rows: &mut [RowCheck], check: impl Fn(&mut Finding) -> Eligibility + Sync) {
    let threads = CHECKS_AT_ONCE.min(rows.len());
    let open = Mutex::new(rows.iter_mut().filter(|row| row.1.is_none()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                // The queue is free again before the check starts.
                let next = open.lock().unwrap().next();
                let Some((f, result)) = next else { break };
                *result = Some(check(f));
            });
        }
    });
}

// ── GET /automation/recovery/total ──────────────────────────────────
//
// Cumulative recovery accounting (issue #242). The per-run findings files ARE
// the persisted ledger of every trash action ever taken, so the all-time total
// is derived by summing them — no separate counter that could drift from the
// source of truth. Survives app restarts for free because the ledgers do.

#[derive(Serialize, Debug, PartialEq)]
pub struct RecoveryTotalResponse {
    /// Sum of size_recovered_bytes across ALL runs' trashed findings.
    pub total_recovered_bytes: u64,
    /// Number of runs that recovered at least one byte.
    pub runs_with_recovery: usize,
    /// Total findings trashed across all runs.
    pub items_trashed: usize,
}

/// Sum recovery across every findings ledger in `dir`. Missing dir = zeros
/// (no cleanup has ever run). Unreadable/foreign files are skipped, not fatal:
/// one corrupt ledger must not blank the lifetime stat.
fn sum_recovery(dir: &Path) -> RecoveryTotalResponse {
    let mut total = RecoveryTotalResponse {
        total_recovered_bytes: 0,
        runs_with_recovery: 0,
        items_trashed: 0,
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return total,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Only real ledgers: lock files and temporary files start with a dot.
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<FindingsFile>(&content) else {
            continue;
        };
        let mut run_bytes = 0u64;
        for f in &data.findings {
            if f.action_taken.as_deref() == Some("trashed")
                || (classify::is_rust_target(Path::new(&f.path))
                    && f.size_recovered_bytes.unwrap_or(0) > 0)
            {
                run_bytes += f.size_recovered_bytes.unwrap_or(0);
                total.items_trashed += 1;
            }
        }
        if run_bytes > 0 {
            total.runs_with_recovery += 1;
        }
        total.total_recovered_bytes += run_bytes;
    }
    total
}

async fn recovery_total(State(_state): State<Arc<AppState>>) -> Json<RecoveryTotalResponse> {
    Json(sum_recovery(&ledger::findings_dir()))
}

// ── GET /automation/run/:run_id/findings ────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RejectedFinding {
    pub id: String,
    #[serde(default)]
    pub path: Option<String>,
    pub reason: String,
}

#[derive(Serialize)]
pub struct FindingsResponse {
    run_id: String,
    findings: Vec<Finding>,
    /// Scanner rows that were kept out of the selectable list. They are not
    /// paths the UI may delete.
    #[serde(default)]
    rejected: Vec<RejectedFinding>,
    /// Missing/corrupt files are never an explicitly empty successful scan.
    ledger_state: &'static str,
    created_at: Option<String>,
    /// Set only when this ledger was rebuilt from a saved scan-tool response.
    /// Distinct from `created_at`, which stays the original scan time.
    #[serde(skip_serializing_if = "Option::is_none")]
    recovered_at: Option<String>,
    /// What the scan could not find out, as a sentence for the owner.
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<String>,
    /// What an interrupted clean-up took from its place and could not return.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    waiting: Vec<Stranded>,
}

/// Opens a list for reading. An item that an interrupted clean-up left in the
/// waiting folder goes back first, unless a clean-up of this list runs now.
fn read_list(place: &Place, run_id: &str) -> FindingsResponse {
    let mut waiting = Vec::new();
    if valid_automation_run_id(run_id) && staging::may_be_waiting(&place.data, run_id) {
        if let Some(_lock) = ledger::try_lock_list(&place.findings, run_id) {
            waiting = staging::put_back(&place.data, run_id);
        }
    }
    FindingsResponse {
        waiting,
        ..findings_response(&place.findings, run_id)
    }
}

/// Called once when the daemon starts. It has a thread of its own: it may wait
/// for the lock of a list, and neither the start nor the end of the daemon may
/// wait for it.
pub fn put_back_at_start() {
    let place = Place::current();
    std::thread::spawn(move || staging::put_back_all(&place.data, &place.findings));
}

fn findings_response(dir: &Path, run_id: &str) -> FindingsResponse {
    let missing = || FindingsResponse {
        run_id: run_id.into(),
        findings: Vec::new(),
        rejected: Vec::new(),
        ledger_state: "missing",
        created_at: None,
        recovered_at: None,
        notice: None,
        waiting: Vec::new(),
    };
    if !valid_automation_run_id(run_id) {
        return missing();
    }
    let Some(value) = std::fs::read(dir.join(format!("{run_id}.json")))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    else {
        return missing();
    };
    let Ok(mut data) = serde_json::from_value::<FindingsFile>(value.clone()) else {
        return missing();
    };
    if data.run_id != run_id {
        return missing();
    }
    correct_older_rows(&mut data.findings);
    let text = |field: &str| value[field].as_str().map(str::to_owned);
    FindingsResponse {
        run_id: data.run_id,
        findings: data.findings,
        rejected: value
            .get("rejected")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        ledger_state: if value.get("validated").and_then(|v| v.as_bool()) == Some(true) {
            "valid"
        } else {
            "unverified"
        },
        created_at: text("created_at"),
        recovered_at: text("recovered_at"),
        notice: text("notice"),
        waiting: Vec::new(),
    }
}

async fn get_findings(
    State(_state): State<Arc<AppState>>,
    AxumPath(run_id): AxumPath<String>,
) -> Result<Json<FindingsResponse>, Refusal> {
    let place = Place::current();
    blocking(move || read_list(&place, &run_id)).await.map(Json)
}

fn valid_automation_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// POST /automation/run/:run_id/recover-findings
///
/// Loads the saved session on the server and rebuilds the ledger from an
/// authentic scan-tool response. The request body is ignored. This does not
/// start a scan and does not delete files.
async fn recover_findings(
    State(state): State<Arc<AppState>>,
    AxumPath(run_id): AxumPath<String>,
) -> Result<Json<FindingsResponse>, (StatusCode, Json<ErrorBody>)> {
    if !valid_automation_run_id(&run_id) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorBody {
                error: "Invalid run id".into(),
            }),
        ));
    }
    let session = state
        .session_manager()
        .get_session(&run_id, true)
        .await
        .map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                Json(ErrorBody {
                    error: "This run has no saved conversation.".into(),
                }),
            )
        })?;
    let Some(conversation) = session.conversation else {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorBody {
                error: "This run has no saved conversation to recover from.".into(),
            }),
        ));
    };
    let home = std::env::var("HOME").map(PathBuf::from).map_err(|_| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorBody {
                error: "Cleanup home is unavailable.".into(),
            }),
        )
    })?;
    let (recovered, response) = blocking(move || {
        let dir = ledger::findings_dir();
        let recovered = permagent::storage_health::scanner::recover_saved_scan(
            &conversation,
            &run_id,
            &dir,
            &home,
            &ActionProbe,
        );
        (recovered, findings_response(&dir, &run_id))
    })
    .await?;
    if let Err(error) = recovered {
        let message = error.to_string();
        let status = if message.contains("not a validated scan") {
            StatusCode::CONFLICT
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        return Err((
            status,
            Json(ErrorBody {
                error: format!("Saved scan results could not be recovered. {message}"),
            }),
        ));
    }
    Ok(Json(response))
}

// ── POST /automation/run/:run_id/findings (create/update findings) ──

async fn save_findings_endpoint(
    State(_state): State<Arc<AppState>>,
    AxumPath(run_id): AxumPath<String>,
    Json(findings): Json<Vec<Finding>>,
) -> Result<Json<FindingsResponse>, (StatusCode, Json<ErrorBody>)> {
    if !valid_automation_run_id(&run_id) {
        return Err(refuse(StatusCode::BAD_REQUEST, "Invalid run id"));
    }
    // No auth for localhost daemon
    blocking(move || -> Result<_, Refusal> {
        let dir = ledger::findings_dir();
        let list = serde_json::to_value(FindingsFile {
            run_id: run_id.clone(),
            findings,
        })
        .map_err(|e| e.to_string());
        // A list of the scanner stays, so the answer is what is stored now and
        // not what was sent.
        let saved = list.and_then(|list| ledger::save_unverified(&dir, &run_id, &list));
        saved.map_err(|e| {
            tracing::error!("Failed to persist findings for run {run_id}: {e}");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to persist findings for run {run_id}: {e}"),
            )
        })?;
        Ok(Json(findings_response(&dir, &run_id)))
    })
    .await?
}

// ── Routes ─────────────────────────────────────────────────────────

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/automation/finding/{finding_id}/action",
            post(perform_action),
        )
        .route(
            "/automation/run/{run_id}/findings",
            get(get_findings).post(save_findings_endpoint),
        )
        .route(
            "/automation/run/{run_id}/recover-findings",
            post(recover_findings),
        )
        .route(
            "/automation/run/{run_id}/bulk-action",
            post(perform_bulk_action),
        )
        .route(
            "/automation/run/{run_id}/bulk-preview",
            get(get_bulk_preview),
        )
        .route("/automation/recovery/total", get(recovery_total))
        .with_state(state)
}

// ── Tests ──────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_paths_rejected() {
        assert!(is_sensitive_path(Path::new("/Users/jesse/.ssh/id_rsa")));
        assert!(is_sensitive_path(Path::new(
            "/Users/jesse/.aws/credentials"
        )));
        assert!(is_sensitive_path(Path::new("/Users/jesse/project/.env")));
        assert!(is_sensitive_path(Path::new("/Users/jesse/.env.local")));
        assert!(is_sensitive_path(Path::new(
            "/Users/jesse/Library/Keychains/login.keychain"
        )));
        assert!(is_sensitive_path(Path::new(
            "/Users/jesse/.gnupg/private-keys-v1.d/key"
        )));
        assert!(is_sensitive_path(Path::new("/Users/jesse/server.key")));
        assert!(is_sensitive_path(Path::new("/Users/jesse/cert.pem")));
    }

    #[test]
    fn safe_paths_accepted() {
        assert!(!is_sensitive_path(Path::new(
            "/Users/jesse/Downloads/installer.dmg"
        )));
        assert!(!is_sensitive_path(Path::new(
            "/Users/jesse/Desktop/photo.jpg"
        )));
        assert!(!is_sensitive_path(Path::new(
            "/Users/jesse/Documents/report.pdf"
        )));
        assert!(!is_sensitive_path(Path::new(
            "/Users/jesse/Downloads/node-v18.pkg"
        )));
    }

    // ── Ledger persistence (bug-sweep wave 1) ──────────────────────────────
    //
    // The findings file is the action ledger of a DESTRUCTIVE flow: the trash
    // handler moves a real file to the Trash and then records it. Writes were
    // `let _ =` best-effort; now they are atomic and failures surface as 500.

    fn sample_findings(run_id: &str) -> FindingsFile {
        FindingsFile {
            run_id: run_id.to_string(),
            findings: vec![Finding {
                observed_at: None,
                id: "f-1".to_string(),
                finding_type: "old_download".to_string(),
                path: "/tmp/does-not-matter.dmg".to_string(),
                size_bytes: 123,
                age_days: Some(400),
                recommendation: "trash".to_string(),
                category: classify::CAT_SAFE.to_string(),
                consequence: None,
                action_taken: None,
                actioned_at: None,
                size_recovered_bytes: None,
                action_source: None,
                contained_in: None,
                blocked_reason: None,
                identity: None,
            }],
        }
    }

    #[test]
    fn save_findings_round_trips_and_is_atomic() {
        let tmp = tempfile::tempdir().unwrap();
        let data = sample_findings("run-roundtrip");
        save_findings_to(tmp.path(), &data).expect("write must succeed");

        // No temp artifact left behind.
        let entries: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["run-roundtrip.json".to_string()]);

        let raw = std::fs::read_to_string(tmp.path().join("run-roundtrip.json")).unwrap();
        let loaded: FindingsFile = serde_json::from_str(&raw).unwrap();
        assert_eq!(loaded.run_id, "run-roundtrip");
        assert_eq!(loaded.findings.len(), 1);
        assert_eq!(loaded.findings[0].id, "f-1");
    }

    #[test]
    #[cfg(unix)]
    fn save_findings_to_read_only_dir_errors() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let ro = tmp.path().join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();

        let err = save_findings_to(&ro, &sample_findings("run-ro"))
            .expect_err("read-only dir must fail the write");
        assert!(err.contains("run-ro") || err.contains("ro"), "{}", err);

        // Restore so TempDir can clean up.
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn a_list_write_that_fails_leaves_no_temporary_file() {
        let tmp = tempfile::tempdir().unwrap();
        // A folder in the place of the list makes the final rename fail.
        std::fs::create_dir(tmp.path().join("a.json")).unwrap();
        assert!(ledger::write_json(tmp.path(), "a.json", "{}").is_err());
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    // ── Cumulative recovery total (issue #242) ─────────────────────────────
    //
    // The lifetime total is derived from ALL persisted run ledgers, not just
    // the current run — that is the whole bug being pinned here.

    fn write_run_with_recovery(dir: &Path, run_id: &str, recovered: &[u64], pending: usize) {
        let mut findings: Vec<Finding> = recovered
            .iter()
            .enumerate()
            .map(|(i, bytes)| Finding {
                observed_at: None,
                id: format!("{}-t{}", run_id, i),
                finding_type: "old_download".to_string(),
                path: format!("/tmp/{}-{}.dmg", run_id, i),
                size_bytes: *bytes,
                age_days: Some(100),
                recommendation: "trash".to_string(),
                category: classify::CAT_SAFE.to_string(),
                consequence: None,
                action_taken: Some("trashed".to_string()),
                actioned_at: Some("2026-07-20T00:00:00Z".to_string()),
                size_recovered_bytes: Some(*bytes),
                action_source: Some(SOURCE_UI_CLICK.to_string()),
                contained_in: None,
                blocked_reason: None,
                identity: None,
            })
            .collect();
        for i in 0..pending {
            findings.push(Finding {
                observed_at: None,
                id: format!("{}-p{}", run_id, i),
                finding_type: "old_download".to_string(),
                path: format!("/tmp/{}-pending-{}.dmg", run_id, i),
                size_bytes: 999,
                age_days: None,
                recommendation: "trash".to_string(),
                category: classify::CAT_SAFE.to_string(),
                consequence: None,
                action_taken: None,
                actioned_at: None,
                size_recovered_bytes: None,
                action_source: None,
                contained_in: None,
                blocked_reason: None,
                identity: None,
            });
        }
        save_findings_to(
            dir,
            &FindingsFile {
                run_id: run_id.to_string(),
                findings,
            },
        )
        .unwrap();
    }

    #[test]
    fn recovery_total_sums_across_runs_not_just_the_latest() {
        let tmp = tempfile::tempdir().unwrap();
        // Three separate cleanup runs over time, plus un-actioned leftovers
        // that must NOT count.
        write_run_with_recovery(tmp.path(), "run-a", &[100, 50], 1);
        write_run_with_recovery(tmp.path(), "run-b", &[1000], 0);
        write_run_with_recovery(tmp.path(), "run-c", &[], 3); // scan only, nothing trashed

        let total = sum_recovery(tmp.path());
        assert_eq!(
            total.total_recovered_bytes, 1150,
            "must be cumulative, not last-run"
        );
        assert_eq!(total.runs_with_recovery, 2);
        assert_eq!(total.items_trashed, 3);
    }

    #[test]
    fn recovery_total_missing_dir_is_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let total = sum_recovery(&tmp.path().join("never-created"));
        assert_eq!(total.total_recovered_bytes, 0);
        assert_eq!(total.runs_with_recovery, 0);
        assert_eq!(total.items_trashed, 0);
    }

    #[test]
    fn recovery_total_skips_corrupt_and_temp_files() {
        let tmp = tempfile::tempdir().unwrap();
        write_run_with_recovery(tmp.path(), "run-good", &[42], 0);
        std::fs::write(tmp.path().join("run-corrupt.json"), "{not json").unwrap();
        std::fs::write(tmp.path().join(".run-x.json.tmp"), "{}").unwrap();
        std::fs::write(tmp.path().join("notes.txt"), "ignore me").unwrap();

        let total = sum_recovery(tmp.path());
        assert_eq!(total.total_recovered_bytes, 42);
        assert_eq!(total.runs_with_recovery, 1);
        assert_eq!(total.items_trashed, 1);
    }

    #[test]
    fn recovery_total_counts_keep_and_skip_as_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let mut data = sample_findings("run-kept");
        data.findings[0].action_taken = Some("keep".to_string());
        save_findings_to(tmp.path(), &data).unwrap();

        let total = sum_recovery(tmp.path());
        assert_eq!(total.total_recovered_bytes, 0);
        assert_eq!(total.items_trashed, 0);
    }

    // ── Categories, bulk refusal, and the action ledger ────────────────────
    //
    // The 2026-08-24 incident in one line: 33 findings, every one of them
    // "Safe to remove", one bulk click, five dead builds and a re-download bill.
    // These pin the rules that make that impossible.

    fn categorized(id: &str, path: &str, category: &str, size: u64) -> Finding {
        Finding {
            observed_at: None,
            id: id.to_string(),
            finding_type: "dev_cache".to_string(),
            path: path.to_string(),
            size_bytes: size,
            age_days: Some(0),
            recommendation: classify::category_label(category).to_string(),
            category: category.to_string(),
            consequence: if category == classify::CAT_IN_USE {
                Some("5 rustc processes are compiling here".to_string())
            } else {
                None
            },
            action_taken: None,
            actioned_at: None,
            size_recovered_bytes: None,
            action_source: None,
            contained_in: None,
            blocked_reason: None,
            identity: None,
        }
    }

    /// The 13:39 ledger, in miniature: the live target dir, a costly cache, an
    /// Apple cache, and one genuinely safe item.
    fn incident_shaped_run(run_id: &str) -> FindingsFile {
        FindingsFile {
            run_id: run_id.to_string(),
            findings: vec![
                categorized(
                    "finding-008",
                    "/Users/j/Documents/dev/permagent-runtime/target",
                    classify::CAT_IN_USE,
                    133_079_642_112,
                ),
                categorized(
                    "finding-028",
                    "/Users/j/.cargo/registry",
                    classify::CAT_REGENERABLE,
                    1_341_743_104,
                ),
                categorized(
                    "finding-015",
                    "/Users/j/Library/Caches/com.apple.callintelligenced",
                    classify::CAT_MACOS,
                    315_318_272,
                ),
                categorized(
                    "finding-005",
                    "/Users/j/Documents/dev/spectral/target",
                    classify::CAT_SAFE,
                    1_839_452_160,
                ),
            ],
        }
    }

    #[test]
    fn a_legacy_ledger_without_categories_reads_as_review_never_as_safe() {
        // Every ledger written before this change — including the 84 previous
        // storage-insights runs — has no `category` field.
        let raw = r#"{"run_id":"old","findings":[{"id":"f-1","type":"dev_cache",
            "path":"/tmp/target","size_bytes":10,"age_days":0,
            "recommendation":"Safe to remove","action_taken":null,
            "actioned_at":null,"size_recovered_bytes":null}]}"#;
        let loaded: FindingsFile = serde_json::from_str(raw).unwrap();
        assert_eq!(loaded.findings[0].category, classify::CAT_REVIEW);
        assert_eq!(loaded.findings[0].action_source, None);
    }

    #[test]
    fn bulk_refusal_blocks_in_use_and_macos_but_not_regenerable_or_safe() {
        let run = incident_shaped_run("r");
        let blocked: Vec<&str> = run
            .findings
            .iter()
            .filter_map(|f| bulk_refusal(f).map(|_| f.id.as_str()))
            .collect();
        assert_eq!(blocked, vec!["finding-008", "finding-015"]);
    }

    #[test]
    fn contained_and_blocked_findings_are_not_removable() {
        struct IdleProbe;
        impl ActivityProbe for IdleProbe {
            fn check(
                &self,
                _: &Path,
            ) -> Result<Vec<permagent::storage_health::inuse::ProcessRef>, String> {
                Ok(Vec::new())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let mut contained = categorized("child", "/tmp/child", classify::CAT_SAFE, 10);
        contained.contained_in = Some("parent".into());
        let result = eligibility(&mut contained, true, true, &home, &IdleProbe);
        assert!(!result.eligible);
        assert_eq!(
            result.reason,
            "Included in another finding; it is removed only with that item"
        );
        assert!(bulk_refusal(&contained).is_some());

        let mut blocked = categorized("parent", "/tmp/parent", classify::CAT_SAFE, 20);
        blocked.blocked_reason = Some("Contains an in-use or protected item".into());
        let refused = bulk_refusal(&blocked).expect("a protected ancestor must be blocked");
        assert_eq!(
            refused.consequence.as_deref(),
            Some("Contains an in-use or protected item")
        );
        let observed = eligibility(&mut blocked, true, true, &home, &IdleProbe);
        assert!(!observed.eligible);
        assert_eq!(observed.reason, "Contains an in-use or protected item");
        assert_eq!(blocked.category, classify::CAT_SAFE);
    }

    #[test]
    fn bulk_refusal_carries_the_live_process_consequence() {
        let f = categorized("x", "/tmp/target", classify::CAT_IN_USE, 1);
        let blocked = bulk_refusal(&f).expect("an in-use item must be blocked");
        assert_eq!(
            blocked.consequence.as_deref(),
            Some("5 rustc processes are compiling here")
        );
    }

    #[test]
    fn an_unconfirmed_in_use_trash_is_refused_with_its_consequence() {
        let f = categorized("x", "/tmp/target", classify::CAT_IN_USE, 1);
        let (status, body) =
            confirmation_refusal(&f, false).expect("must refuse without confirmation");
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body.0
                .error
                .contains("5 rustc processes are compiling here"),
            "{}",
            body.0.error
        );
    }

    #[test]
    fn a_confirmed_request_still_requires_action_time_checks() {
        let f = categorized("x", "/tmp/target", classify::CAT_IN_USE, 1);
        assert!(confirmation_refusal(&f, true).is_none());
    }

    #[test]
    fn a_safe_item_never_needs_a_second_confirmation() {
        let f = categorized("x", "/tmp/target", classify::CAT_SAFE, 1);
        assert!(confirmation_refusal(&f, false).is_none());
    }

    #[test]
    fn bulk_preview_reports_totals_per_category_and_what_it_will_refuse() {
        let run = incident_shaped_run("r");
        let p = bulk_preview(&run);

        assert_eq!(p.pending_count, 4);
        assert_eq!(p.pending_bytes, 136_576_155_648);
        // With nothing opted in, only the genuinely safe item is selected.
        assert_eq!(p.default_selected_count, 1);
        assert_eq!(p.default_selected_bytes, 1_839_452_160);
        // With the costly cache opted in, that is the ceiling — the in-use and
        // Apple items are never eligible at any opt-in level.
        assert_eq!(p.eligible_count, 2);
        assert_eq!(p.eligible_bytes, 1_839_452_160 + 1_341_743_104);

        assert_eq!(p.blocked.len(), 2);
        let categories: Vec<&str> = p.by_category.iter().map(|c| c.category.as_str()).collect();
        assert_eq!(
            categories,
            vec![
                classify::CAT_IN_USE,
                classify::CAT_SAFE,
                classify::CAT_REGENERABLE,
                classify::CAT_MACOS,
            ],
            "largest category first"
        );
        let in_use = &p.by_category[0];
        assert!(!in_use.bulk_trashable);
        assert!(!in_use.default_selected);
        assert_eq!(in_use.label, "In use — do not remove");
    }

    #[test]
    fn bulk_preview_ignores_already_actioned_findings() {
        let mut run = incident_shaped_run("r");
        run.findings[3].action_taken = Some("trashed".into());
        let p = bulk_preview(&run);
        assert_eq!(p.pending_count, 3);
        assert_eq!(p.default_selected_count, 0);
    }

    #[test]
    fn an_unknown_action_source_is_recorded_as_api_not_verbatim() {
        assert_eq!(normalize_source(Some("ui_click")), SOURCE_UI_CLICK);
        assert_eq!(normalize_source(Some("ui_bulk")), SOURCE_UI_BULK);
        assert_eq!(normalize_source(Some("agent_tool")), SOURCE_AGENT_TOOL);
        assert_eq!(normalize_source(None), SOURCE_API);
        assert_eq!(normalize_source(Some("<script>")), SOURCE_API);
    }

    #[test]
    fn an_agent_sourced_action_is_refused_and_pointed_at_the_ladder() {
        let (status, body) =
            refuse_agent_source(SOURCE_AGENT_TOOL).expect("agent source must be refused");
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.0.error.contains("Tier 2"), "{}", body.0.error);
        assert!(refuse_agent_source(SOURCE_UI_CLICK).is_none());
        assert!(refuse_agent_source(SOURCE_UI_BULK).is_none());
    }

    mod route_tests {
        use super::*;
        use crate::state::AppState;
        use axum::body::Body;
        use axum::http::Request;
        use permagent::storage_health::ledger::findings_dir;
        use serial_test::serial;
        use tower::ServiceExt;

        fn load_findings(run_id: &str) -> Option<FindingsFile> {
            super::load_findings(&findings_dir(), run_id)
        }

        async fn action_request(
            app: &axum::Router,
            finding_id: &str,
            body: &str,
        ) -> (StatusCode, String) {
            let request = Request::builder()
                .uri(format!("/automation/finding/{}/action", finding_id))
                .method("POST")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).to_string())
        }

        /// keep action success round-trips through the ledger on disk.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn keep_action_persists_and_round_trips() {
            // HOME stays a throwaway. The lists lie under PERMAGENT_PATH_ROOT,
            // which is also the root of the global session-pool DB and
            // therefore shared by the whole test process (#858): every test
            // uses a run id of its own.
            let root = crate::test_support::test_root();
            let home = tempfile::tempdir().unwrap();
            let _guard = env_lock::lock_env([
                ("HOME", Some(home.path().to_str().unwrap())),
                ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
            ]);
            let dir = findings_dir();
            save_findings_to(&dir, &sample_findings("run-keep")).unwrap();

            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let (status, body) =
                action_request(&app, "f-1", r#"{"action":"keep","run_id":"run-keep"}"#).await;
            assert_eq!(status, StatusCode::OK, "{}", body);

            let persisted = load_findings("run-keep").expect("ledger readable");
            assert_eq!(persisted.findings[0].action_taken.as_deref(), Some("keep"));
            assert!(persisted.findings[0].actioned_at.is_some());
        }

        /// Rows sent from outside never replace what a scan found and the owner
        /// decided; the answer shows the list that is stored.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn sent_rows_do_not_replace_a_list_of_the_scanner() {
            let root = crate::test_support::test_root();
            let home = tempfile::tempdir().unwrap();
            let _guard = env_lock::lock_env([
                ("HOME", Some(home.path().to_str().unwrap())),
                ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
            ]);
            let mut scanned = sample_findings("run-sent");
            scanned.findings[0].action_taken = Some("keep".into());
            let mut list = serde_json::to_value(&scanned).unwrap();
            list["validated"] = serde_json::json!(true);
            ledger::write_json(&findings_dir(), "run-sent.json", &list.to_string()).unwrap();

            let state = AppState::new(true).await.unwrap();
            let app = routes(state);
            let mut sent = sample_findings("run-sent").findings;
            sent[0].id = "sent".into();
            for (run, stored) in [("run-sent", "f-1"), ("run-sent-new", "sent")] {
                let request = Request::builder()
                    .uri(format!("/automation/run/{run}/findings"))
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&sent).unwrap()))
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["findings"][0]["id"], stored);
            }
            let kept = load_findings("run-sent").unwrap().findings;
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].id, "f-1");
            assert_eq!(kept[0].action_taken.as_deref(), Some("keep"));
        }

        /// The mounted /automation/recovery/total endpoint reads the real
        /// findings dir and reports the cross-run cumulative total (#242).
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn recovery_total_route_reports_cumulative() {
            // HOME stays a throwaway. The lists lie under PERMAGENT_PATH_ROOT,
            // which is also the root of the global session-pool DB and
            // therefore shared by the whole test process (#858): every test
            // uses a run id of its own.
            let root = crate::test_support::test_root();
            let home = tempfile::tempdir().unwrap();
            let _guard = env_lock::lock_env([
                ("HOME", Some(home.path().to_str().unwrap())),
                ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
            ]);
            let dir = findings_dir();
            // This total counts every list there is; start without the lists of
            // other tests, and only ever inside the root of the tests.
            assert!(dir.starts_with(&root));
            let _ = std::fs::remove_dir_all(&dir);
            write_run_with_recovery(&dir, "run-1", &[10], 0);
            write_run_with_recovery(&dir, "run-2", &[20, 30], 0);

            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let request = Request::builder()
                .uri("/automation/recovery/total")
                .method("GET")
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["total_recovered_bytes"], 60);
            assert_eq!(body["runs_with_recovery"], 2);
            assert_eq!(body["items_trashed"], 3);
        }

        async fn bulk_request(
            app: &axum::Router,
            run_id: &str,
            body: &str,
        ) -> (StatusCode, String) {
            let request = Request::builder()
                .uri(format!("/automation/run/{}/bulk-action", run_id))
                .method("POST")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).to_string())
        }

        /// A throwaway HOME with the incident-shaped ledger already seeded.
        macro_rules! seeded_run {
            ($home:ident, $guard:ident, $run:expr) => {
                let root = crate::test_support::test_root();
                let $home = tempfile::tempdir().unwrap();
                let $guard = env_lock::lock_env([
                    ("HOME", Some($home.path().to_str().unwrap())),
                    ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
                ]);
                save_findings_to(&findings_dir(), &incident_shaped_run($run)).unwrap();
            };
        }

        /// ST1 requires exact identities; an empty selection can no longer
        /// silently expand to all pending findings.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn acceptance_6_bulk_trash_requires_exact_identities() {
            seeded_run!(_home, _guard, "run-bulk-blocked");
            let state = AppState::new(true).await.unwrap();
            let app = routes(state);
            let (status, body) = bulk_request(
                &app,
                "run-bulk-blocked",
                r#"{"action":"trash","confirmed":true,"action_source":"ui_bulk"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{}", body);
            assert!(body.contains("Bulk trash requires exact finding_ids"));
            assert!(load_findings("run-bulk-blocked")
                .unwrap()
                .findings
                .iter()
                .all(|f| f.action_taken.is_none()));
        }

        /// A bulk trash without an explicit confirmation is refused before it
        /// touches anything.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn bulk_trash_without_confirmation_is_refused() {
            seeded_run!(_home, _guard, "run-bulk-unconfirmed");
            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let (status, body) = bulk_request(
                &app,
                "run-bulk-unconfirmed",
                r#"{"action":"trash","finding_ids":["finding-005"],"action_source":"ui_bulk"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{}", body);
            assert!(body.contains("confirmed=true"), "{}", body);

            let persisted = load_findings("run-bulk-unconfirmed").unwrap();
            assert!(persisted.findings.iter().all(|f| f.action_taken.is_none()));
        }

        /// An agent tool cannot trash, in bulk or otherwise — it is pointed at
        /// the Tier 2 approval ladder instead.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn an_agent_sourced_trash_is_refused_by_both_endpoints() {
            seeded_run!(_home, _guard, "run-agent");
            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let (status, body) = bulk_request(
                &app,
                "run-agent",
                r#"{"action":"trash","confirmed":true,"action_source":"agent_tool"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{}", body);
            assert!(body.contains("Tier 2"), "{}", body);

            let (status, body) = action_request(
                &app,
                "finding-005",
                r#"{"action":"trash","run_id":"run-agent","action_source":"agent_tool"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{}", body);

            let persisted = load_findings("run-agent").unwrap();
            assert!(persisted.findings.iter().all(|f| f.action_taken.is_none()));
        }

        /// Trashing an in-use item individually is refused until the caller
        /// confirms having seen the live-process consequence.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn single_trash_of_an_in_use_item_asks_again_before_acting() {
            seeded_run!(_home, _guard, "run-single-inuse");
            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let (status, body) = action_request(
                &app,
                "finding-008",
                r#"{"action":"trash","run_id":"run-single-inuse","action_source":"ui_click"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{}", body);
            assert!(
                body.contains("5 rustc processes are compiling here"),
                "the refusal must state the consequence: {}",
                body
            );
            assert!(body.contains("Recheck availability"), "{}", body);

            let persisted = load_findings("run-single-inuse").unwrap();
            assert_eq!(persisted.findings[0].action_taken, None);
        }

        /// Every action records which route took it. Uses `keep`, so the test
        /// never moves a real file to the Trash.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn the_ledger_records_the_action_source_for_a_ui_click() {
            seeded_run!(_home, _guard, "run-source-click");
            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let (status, body) = action_request(
                &app,
                "finding-005",
                r#"{"action":"keep","run_id":"run-source-click","action_source":"ui_click"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{}", body);

            let persisted = load_findings("run-source-click").unwrap();
            let f = persisted
                .findings
                .iter()
                .find(|f| f.id == "finding-005")
                .unwrap();
            assert_eq!(f.action_source.as_deref(), Some("ui_click"));
        }

        /// The same, by the bulk route — and the bulk route stamps `ui_bulk`,
        /// so the ledger can tell a sweep from 33 individual clicks.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn the_ledger_records_the_action_source_for_a_bulk_sweep() {
            seeded_run!(_home, _guard, "run-source-bulk");
            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let (status, body) = bulk_request(
                &app,
                "run-source-bulk",
                r#"{"action":"keep","action_source":"ui_bulk"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{}", body);

            let persisted = load_findings("run-source-bulk").unwrap();
            assert!(
                persisted
                    .findings
                    .iter()
                    .all(|f| f.action_source.as_deref() == Some("ui_bulk")),
                "every swept item carries the bulk route"
            );
        }

        /// The confirmation dialog's numbers come from the server.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn bulk_preview_route_reports_the_per_category_breakdown() {
            seeded_run!(_home, _guard, "run-preview");
            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let request = Request::builder()
                .uri("/automation/run/run-preview/bulk-preview")
                .method("GET")
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["pending_count"], 4);
            // Fixture paths do not exist: a fresh check must exclude all four.
            assert_eq!(body["default_selected_count"], 0);
            assert_eq!(body["eligible_count"], 0);
            assert_eq!(body["blocked"].as_array().unwrap().len(), 4);
            assert_eq!(body["availability"].as_array().unwrap().len(), 4);
            assert_eq!(body["by_category"].as_array().unwrap().len(), 4);
        }

        /// Ledger persistence failure surfaces as 500 — never a fake 200.
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        #[cfg(unix)]
        async fn keep_action_ledger_write_failure_is_500() {
            use std::os::unix::fs::PermissionsExt;
            // HOME stays a throwaway. The lists lie under PERMAGENT_PATH_ROOT,
            // which is also the root of the global session-pool DB and
            // therefore shared by the whole test process (#858): every test
            // uses a run id of its own.
            let root = crate::test_support::test_root();
            let home = tempfile::tempdir().unwrap();
            let _guard = env_lock::lock_env([
                ("HOME", Some(home.path().to_str().unwrap())),
                ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
            ]);
            let dir = findings_dir();
            save_findings_to(&dir, &sample_findings("run-fail")).unwrap();
            // Make the ledger dir unwritable AFTER seeding so the load works
            // but the persist of the action cannot.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();

            let state = AppState::new(true).await.unwrap();
            let app = routes(state);

            let (status, body) =
                action_request(&app, "f-1", r#"{"action":"keep","run_id":"run-fail"}"#).await;

            // Restore before asserting so TempDir cleanup always works.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{}", body);
            assert!(body.contains("keep"), "{}", body);

            // And the ledger was NOT silently mutated on disk.
            let persisted = load_findings("run-fail").expect("ledger readable");
            assert_eq!(persisted.findings[0].action_taken, None);
        }
    }
}

#[cfg(test)]
mod st1_acceptance {
    use super::*;
    use permagent::storage_health::inuse::ProcessRef;

    /// The id of a row for Cargo's build output.
    const BUILD: &str = "repo/target";

    struct Probe(Result<Vec<ProcessRef>, String>);
    impl ActivityProbe for Probe {
        fn check(&self, _: &Path) -> Result<Vec<ProcessRef>, String> {
            self.0.clone()
        }
    }
    struct IdleLock;
    impl LockProvider for IdleLock {
        fn acquire(&self, _: &Path) -> Result<Box<dyn CleanupLock>, String> {
            Ok(Box::new(Vec::<std::fs::File>::new()))
        }
    }
    /// What a scan would have stored for this path now.
    fn seen(path: impl AsRef<Path>) -> Option<Identity> {
        Identity::of(&std::fs::symlink_metadata(path).unwrap())
    }
    fn add_profile(profile: &Path) {
        std::fs::create_dir_all(profile.join("deps")).unwrap();
        for lock in action::CARGO_COORDINATION_FILES {
            std::fs::write(profile.join(lock), "").unwrap();
        }
        std::fs::write(profile.join("deps/artifact"), "output").unwrap();
    }
    fn fixture(home: &Path, relative: &str, kind: &str, category: &str) -> Finding {
        let path = home.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if kind == "stale_file" || kind == "large_file" {
            std::fs::write(&path, "fixture").unwrap();
        } else {
            std::fs::create_dir_all(&path).unwrap();
        }
        if path.file_name().is_some_and(|n| n == "target") {
            std::fs::write(path.parent().unwrap().join("Cargo.toml"), "[package]").unwrap();
            add_profile(&path.join("debug"));
        }
        Finding {
            observed_at: None,
            id: relative.into(),
            path: path.to_str().unwrap().into(),
            finding_type: kind.into(),
            size_bytes: 100,
            age_days: None,
            recommendation: "Safe to remove".into(),
            category: category.into(),
            consequence: None,
            action_taken: None,
            actioned_at: None,
            size_recovered_bytes: None,
            action_source: None,
            contained_in: None,
            blocked_reason: None,
            identity: seen(&path),
        }
    }
    fn idle() -> Probe {
        Probe(Ok(Vec::new()))
    }
    fn busy() -> Probe {
        Probe(Ok(vec![ProcessRef {
            pid: 7,
            command: "rustc".into(),
        }]))
    }

    #[test]
    fn acceptance_2_profile_execution_counts_contents_and_preserves_roots() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let mut f = fixture(&home, "repo/target", "dev_cache", classify::CAT_REGENERABLE);
        let target = PathBuf::from(&f.path);
        for name in ["release", "custom", "aarch64-apple-darwin/custom"] {
            add_profile(&target.join(name));
        }
        std::fs::write(target.join(".rustc_info.json"), "root metadata").unwrap();
        let notes = target.join("release/notes.txt");
        std::fs::write(&notes, "the owner's").unwrap();
        // Bypass only the release gate in this hermetic unit of execution.
        // This is not evidence that the production Cargo release gate can open.
        let mut profiles = profile_availability(&target, &idle(), &IdleLock, true).unwrap();
        let selected: Vec<_> = profiles.iter().map(|p| p.path.clone()).collect();
        let expected: u64 = profiles.iter().map(|p| p.bytes).sum();
        let checks = ActionChecks {
            home: &home,
            data: &home.join(".permagent"),
            lists: &home.join("lists"),
            source: SOURCE_UI_CLICK,
            run_id: "profiles",
            selected_profiles: &selected,
            probe: &idle(),
            locks: &IdleLock,
            include_regenerable: true,
            include_review: false,
        };
        let mut written = Vec::new();
        let moved = clean_profiles(
            &mut f,
            &checks,
            &mut profiles,
            &mut |item| {
                let size = permagent::storage_health::size::dir_size(Path::new(&item.path));
                std::fs::remove_dir_all(&item.path).map_err(|e| e.to_string())?;
                Ok(size)
            },
            &mut |f| {
                written.push(f.size_recovered_bytes);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(moved.bytes, expected);
        assert_eq!(moved.unrecorded, None);
        assert_eq!(f.size_recovered_bytes, Some(expected));
        assert_eq!(written.len(), 4, "every moved output is written down");
        assert_eq!(written.last(), Some(&Some(expected)));
        assert!(f.action_taken.is_none());
        assert_eq!(profiles.len(), 4);
        assert!(notes.is_file());
        let named = |p: &&ProfileResult| p.reason.ends_with(" remain. Left in place: notes.txt");
        let named: Vec<_> = profiles.iter().filter(named).map(|p| &p.path).collect();
        assert_eq!(named, [target.join("release").to_str().unwrap()]);
        for p in profiles {
            assert_eq!((p.moved, p.skipped, p.failed), (1, 0, 0));
            assert_eq!(p.status, "moved");
            assert!(Path::new(&p.path).is_dir());
            for lock in action::CARGO_COORDINATION_FILES {
                assert!(Path::new(&p.path).join(lock).is_file());
            }
        }
        assert!(target.join("aarch64-apple-darwin").is_dir());
        assert_eq!(
            std::fs::read_to_string(target.join(".rustc_info.json")).unwrap(),
            "root metadata"
        );
    }

    #[test]
    fn acceptance_3_profile_becomes_busy_after_preview_without_source_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let mut f = fixture(&home, "repo/target", "dev_cache", classify::CAT_REGENERABLE);
        let mut profiles =
            profile_availability(Path::new(&f.path), &idle(), &IdleLock, true).unwrap();
        let selected = vec![profiles[0].path.clone()];
        let checks = ActionChecks {
            home: &home,
            data: &home.join(".permagent"),
            lists: &home.join("lists"),
            source: SOURCE_UI_CLICK,
            run_id: "busy",
            selected_profiles: &selected,
            probe: &busy(),
            locks: &IdleLock,
            include_regenerable: true,
            include_review: false,
        };
        assert!(clean_profiles(
            &mut f,
            &checks,
            &mut profiles,
            &mut |_| panic!("busy outputs must survive"),
            &mut |_| panic!("nothing moved"),
        )
        .is_err());
        assert_eq!(profiles[0].skipped, 1);
        assert_eq!(profiles[0].reason, "Profile in use: active process");
        assert!(Path::new(&selected[0]).join("deps/artifact").is_file());
    }

    #[test]
    fn acceptance_7_profile_trash_failure_restores_contents_and_reports_failure() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let mut f = fixture(&home, "repo/target", "dev_cache", classify::CAT_REGENERABLE);
        let mut profiles =
            profile_availability(Path::new(&f.path), &idle(), &IdleLock, true).unwrap();
        let selected = vec![profiles[0].path.clone()];
        let checks = ActionChecks {
            home: &home,
            data: &home.join(".permagent"),
            lists: &home.join("lists"),
            source: SOURCE_UI_CLICK,
            run_id: "failed",
            selected_profiles: &selected,
            probe: &idle(),
            locks: &IdleLock,
            include_regenerable: true,
            include_review: false,
        };
        assert!(clean_profiles(
            &mut f,
            &checks,
            &mut profiles,
            &mut |_| Err("Native Trash failed".into()),
            &mut |_| panic!("nothing moved"),
        )
        .is_err());
        assert_eq!(
            (profiles[0].moved, profiles[0].skipped, profiles[0].failed),
            (0, 0, 1)
        );
        assert_eq!(profiles[0].moved_bytes, 0);
        assert_eq!(profiles[0].reason, "Native Trash failed");
        assert!(Path::new(&selected[0]).join("deps/artifact").is_file());
    }

    #[test]
    fn acceptance_6_already_actioned_target_cannot_regain_eligibility() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let mut f = fixture(&home, "repo/target", "dev_cache", classify::CAT_REGENERABLE);
        f.action_taken = Some("kept".into());
        let result = eligibility(&mut f, true, true, &home, &idle());
        assert!(!result.eligible);
        assert_eq!(result.reason, "Already actioned");
        assert!(result.profiles.is_empty());
    }

    #[test]
    fn acceptance_8_missing_ledger_is_not_a_valid_empty_report() {
        let dir = tempfile::tempdir().unwrap();
        let missing = findings_response(dir.path(), "09-22");
        assert_eq!(missing.ledger_state, "missing");
        assert!(missing.findings.is_empty());
        std::fs::write(dir.path().join("09-22.json"), "broken").unwrap();
        assert_eq!(
            findings_response(dir.path(), "09-22").ledger_state,
            "missing"
        );
        std::fs::write(
            dir.path().join("09-22.json"),
            r#"{"run_id":"09-22","findings":[]}"#,
        )
        .unwrap();
        assert_eq!(
            findings_response(dir.path(), "09-22").ledger_state,
            "unverified"
        );
        let home = dir.path().canonicalize().unwrap();
        permagent::storage_health::scanner::persist_report(
            "<findings>[]</findings>",
            "09-15",
            dir.path(),
            &home,
            &idle(),
        )
        .unwrap();
        let previous = std::fs::read(dir.path().join("09-15.json")).unwrap();
        let valid = findings_response(dir.path(), "09-15");
        assert_eq!(valid.ledger_state, "valid");
        assert!(valid.findings.is_empty());
        assert!(valid.created_at.is_some());
        assert_eq!(
            std::fs::read(dir.path().join("09-15.json")).unwrap(),
            previous
        );
        assert_eq!(
            findings_response(dir.path(), "../09-15").ledger_state,
            "missing"
        );
    }

    #[test]
    fn acceptance_1_live_build_and_forged_safe_metadata_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let target = home.join("repo/target");
        std::fs::create_dir_all(target.join("debug/deps")).unwrap();
        std::fs::write(target.parent().unwrap().join("Cargo.toml"), "[package]").unwrap();
        for name in action::CARGO_COORDINATION_FILES {
            std::fs::write(target.join("debug").join(name), "").unwrap();
        }
        std::fs::write(target.join("debug/deps/artifact"), "fixture-bytes").unwrap();
        let mut f = Finding {
            observed_at: None,
            id: "repo/target".into(),
            path: target
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            finding_type: "dev_cache".into(),
            size_bytes: 100,
            age_days: None,
            recommendation: "Safe to remove".into(),
            category: classify::CAT_SAFE.into(),
            consequence: None,
            action_taken: None,
            actioned_at: None,
            size_recovered_bytes: None,
            action_source: None,
            contained_in: None,
            blocked_reason: None,
            identity: None,
        };
        let checks = ActionChecks {
            home: &home,
            data: &home.join(".permagent"),
            lists: &home.join("lists"),
            source: SOURCE_UI_CLICK,
            run_id: "action",
            selected_profiles: &[],
            probe: &busy(),
            locks: &IdleLock,
            include_regenerable: true,
            include_review: true,
        };
        let (current, result) = checked_trash(
            &mut f,
            &checks,
            &mut |_| panic!("live build must survive"),
            &mut |_| panic!("nothing moved"),
        );
        assert!(result.is_err());
        assert_eq!(
            current.reason,
            "Profiles in use are skipped; other unsupported profiles remain excluded"
        );
        assert_eq!(current.profiles.len(), 1);
        assert_eq!(current.profiles[0].status, "busy");
        assert_eq!(current.profiles[0].reason, "Profile in use: active process");
        assert!(Path::new(&f.path).exists());
    }

    #[test]
    fn acceptance_2_and_4_shipping_gate_never_moves_a_whole_target() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let target = home.join("repo/target");
        std::fs::create_dir_all(target.join("debug/deps")).unwrap();
        std::fs::write(target.parent().unwrap().join("Cargo.toml"), "[package]").unwrap();
        for name in action::CARGO_COORDINATION_FILES {
            std::fs::write(target.join("debug").join(name), "").unwrap();
        }
        std::fs::write(target.join("debug/deps/artifact"), "fixture-bytes").unwrap();
        let mut f = Finding {
            observed_at: None,
            id: "repo/target".into(),
            path: target
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            finding_type: "dev_cache".into(),
            size_bytes: 100,
            age_days: None,
            recommendation: "Safe to remove".into(),
            category: classify::CAT_IN_USE.into(),
            consequence: None,
            action_taken: None,
            actioned_at: None,
            size_recovered_bytes: None,
            action_source: None,
            contained_in: None,
            blocked_reason: None,
            identity: None,
        };
        let checks = ActionChecks {
            run_id: "fixture",
            home: &home,
            data: &home.join(".permagent"),
            lists: &home.join("lists"),
            source: SOURCE_UI_CLICK,
            selected_profiles: &[],
            probe: &idle(),
            locks: &IdleLock,
            include_regenerable: true,
            include_review: true,
        };
        let (current, result) = checked_trash(
            &mut f,
            &checks,
            &mut |_| panic!("whole target must survive"),
            &mut |_| panic!("nothing moved"),
        );
        assert!(result.is_err());
        assert_eq!(current.category, classify::CAT_REGENERABLE);
        if action::CARGO_PROFILE_RELEASE_VERIFIED {
            // Gate on (real-cargo acceptance demonstrated 2026-09-22): the whole
            // tree is still never trashed; cleanup is offered per profile.
            assert!(current.profiles.iter().any(|p| p.status == "eligible"));
        } else {
            assert!(current.reason.contains("Unsupported layout"));
        }
        assert!(Path::new(&f.path).exists());
    }

    #[test]
    fn acceptance_5_probe_failures_never_mean_idle() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        for reason in [
            "Activity check timed out",
            "Activity information is incomplete or permission was denied",
            "Activity information is incomplete",
        ] {
            let path = home.join("Downloads/old.zip");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "fixture-bytes").unwrap();
            let mut f = Finding {
                observed_at: None,
                id: "Downloads/old.zip".into(),
                path: path.canonicalize().unwrap().to_string_lossy().into_owned(),
                finding_type: "stale_file".into(),
                size_bytes: 100,
                age_days: None,
                recommendation: "Safe to remove".into(),
                category: classify::CAT_SAFE.into(),
                consequence: None,
                action_taken: None,
                actioned_at: None,
                size_recovered_bytes: None,
                action_source: None,
                contained_in: None,
                blocked_reason: None,
                identity: seen(&path),
            };
            let checks = ActionChecks {
                home: &home,
                data: &home.join(".permagent"),
                lists: &home.join("lists"),
                source: SOURCE_UI_CLICK,
                run_id: "action",
                selected_profiles: &[],
                probe: &Probe(Err(reason.into())),
                locks: &IdleLock,
                include_regenerable: true,
                include_review: true,
            };
            let (_, result) = checked_trash(
                &mut f,
                &checks,
                &mut |_| panic!("failed probe must exclude"),
                &mut |_| panic!("nothing moved"),
            );
            assert_eq!(result.unwrap_err(), reason);
            assert!(Path::new(&f.path).exists());
        }
    }

    #[test]
    fn acceptance_6_category_acknowledgment_and_containment_matrix() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        for (relative, kind, saved, regen, review, eligible) in [
            (
                "Downloads/old.zip",
                "stale_file",
                classify::CAT_SAFE,
                true,
                false,
                false,
            ),
            (
                "Downloads/old.zip",
                "stale_file",
                classify::CAT_SAFE,
                false,
                true,
                true,
            ),
            (".npm", "app_cache", classify::CAT_SAFE, false, false, false),
            (".npm", "app_cache", classify::CAT_SAFE, true, false, true),
            (
                "Documents/photo.raw",
                "large_file",
                classify::CAT_REVIEW,
                true,
                false,
                false,
            ),
            (
                "Documents/photo.raw",
                "large_file",
                classify::CAT_REVIEW,
                false,
                true,
                true,
            ),
            (
                "Library/Caches/com.apple.cache",
                "app_cache",
                classify::CAT_SAFE,
                true,
                true,
                false,
            ),
            (
                "Downloads/.env",
                "stale_file",
                classify::CAT_SAFE,
                true,
                true,
                false,
            ),
            (
                "Library/Mobile Documents/photo",
                "large_file",
                classify::CAT_SAFE,
                true,
                true,
                false,
            ),
            (
                "Downloads/unknown",
                "stale_file",
                "invented",
                true,
                true,
                false,
            ),
            (
                "source.rs",
                "large_file",
                classify::CAT_SAFE,
                true,
                true,
                false,
            ),
        ] {
            let path = home.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if kind == "stale_file" || kind == "large_file" {
                std::fs::write(&path, "fixture-bytes").unwrap();
            } else {
                std::fs::create_dir_all(&path).unwrap();
            }
            let mut f = Finding {
                observed_at: None,
                id: relative.into(),
                path: path.canonicalize().unwrap().to_string_lossy().into_owned(),
                finding_type: kind.into(),
                size_bytes: 100,
                age_days: None,
                recommendation: "Safe to remove".into(),
                category: saved.into(),
                consequence: None,
                action_taken: None,
                actioned_at: None,
                size_recovered_bytes: None,
                action_source: None,
                contained_in: None,
                blocked_reason: None,
                identity: seen(&path),
            };
            let current = eligibility(&mut f, regen, review, &home, &idle());
            assert_eq!(current.eligible, eligible, "{relative}: {}", current.reason);
        }
        #[cfg(unix)]
        {
            let real = home.join("Downloads/real");
            std::fs::write(&real, "data").unwrap();
            let alias = home.join("Downloads/alias");
            std::os::unix::fs::symlink(&real, &alias).unwrap();
            assert!(action::validate_path("stale_file", &alias, &home).is_err());
        }
    }

    #[test]
    fn acceptance_6_path_substitution_during_probe_is_excluded() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let path = home.join("Downloads/old.zip");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "fixture-bytes").unwrap();
        let mut f = Finding {
            observed_at: None,
            id: "Downloads/old.zip".into(),
            path: path.canonicalize().unwrap().to_string_lossy().into_owned(),
            finding_type: "stale_file".into(),
            size_bytes: 100,
            age_days: None,
            recommendation: "Safe to remove".into(),
            category: classify::CAT_SAFE.into(),
            consequence: None,
            action_taken: None,
            actioned_at: None,
            size_recovered_bytes: None,
            action_source: None,
            contained_in: None,
            blocked_reason: None,
            identity: seen(&path),
        };
        struct Replace;
        impl ActivityProbe for Replace {
            fn check(&self, path: &Path) -> Result<Vec<ProcessRef>, String> {
                std::fs::rename(path, path.with_extension("saved")).unwrap();
                std::fs::write(path, "replacement").unwrap();
                Ok(Vec::new())
            }
        }
        let checks = ActionChecks {
            home: &home,
            data: &home.join(".permagent"),
            lists: &home.join("lists"),
            source: SOURCE_UI_CLICK,
            run_id: "action",
            selected_profiles: &[],
            probe: &Replace,
            locks: &IdleLock,
            include_regenerable: true,
            include_review: true,
        };
        let (_, result) = checked_trash(
            &mut f,
            &checks,
            &mut |_| panic!("substituted path must survive"),
            &mut |_| panic!("nothing moved"),
        );
        assert_eq!(
            result.unwrap_err(),
            "Path changed during availability check"
        );
        assert!(Path::new(&f.path).exists());
    }

    /// A home and a data folder that end with the test.
    fn desk() -> (tempfile::TempDir, Place) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let place = Place {
            findings: home.join("lists"),
            data: home.join(".permagent"),
            home,
        };
        (dir, place)
    }
    fn write_list(place: &Place, findings: Vec<Finding>) {
        write_run(place, "run", findings);
    }
    fn write_run(place: &Place, run: &str, findings: Vec<Finding>) {
        let data = FindingsFile {
            run_id: run.into(),
            findings,
        };
        save_findings_to(&place.findings, &data).unwrap();
    }
    fn saved_actions(place: &Place) -> Vec<Option<String>> {
        let data = load_findings(&place.findings, "run").unwrap();
        data.findings.into_iter().map(|f| f.action_taken).collect()
    }
    fn act(
        place: &Place,
        trash: &mut Trash<'_>,
        id: &str,
        action: &str,
    ) -> Result<ActionResponse, Refusal> {
        act_as(place, trash, "run", id, action, SOURCE_UI_CLICK)
    }
    fn act_as(
        place: &Place,
        trash: &mut Trash<'_>,
        run: &str,
        id: &str,
        action: &str,
        source: &str,
    ) -> Result<ActionResponse, Refusal> {
        let probe = idle();
        let mut outside = Outside {
            place,
            probe: &probe,
            locks: &IdleLock,
            trash,
        };
        let req = ActionRequest {
            action: action.into(),
            run_id: run.into(),
            action_source: None,
            confirmed: true,
        };
        act_on_one(&mut outside, id, &req, source)
    }
    fn sweep(
        place: &Place,
        trash: &mut Trash<'_>,
        ids: &[&str],
    ) -> Result<BulkActionResponse, Refusal> {
        sweep_with(place, trash, ids, HashMap::new())
    }
    /// Cleans these profiles of `BUILD`.
    fn clean(place: &Place, trash: &mut Trash<'_>, profiles: &[&Path]) -> BulkActionResponse {
        let paths = profiles.iter().map(|p| p.to_str().unwrap().to_string());
        let profile_paths = HashMap::from([(BUILD.to_string(), paths.collect())]);
        sweep_with(place, trash, &[BUILD], profile_paths).unwrap()
    }
    fn sweep_with(
        place: &Place,
        trash: &mut Trash<'_>,
        ids: &[&str],
        profile_paths: HashMap<String, Vec<String>>,
    ) -> Result<BulkActionResponse, Refusal> {
        let probe = idle();
        let mut outside = Outside {
            place,
            probe: &probe,
            locks: &IdleLock,
            trash,
        };
        let req = BulkActionRequest {
            include_regenerable: true,
            include_review: true,
            action: "trash".into(),
            finding_ids: ids.iter().map(|id| id.to_string()).collect(),
            profile_paths,
            confirmed: true,
            action_source: None,
        };
        act_on_many(&mut outside, "run", &req, SOURCE_UI_BULK)
    }
    fn refused<T>(result: Result<T, Refusal>) -> (StatusCode, String) {
        match result {
            Ok(_) => panic!("must be refused"),
            Err((code, body)) => (code, body.0.error),
        }
    }
    fn untouched(_: &Finding) -> Result<u64, String> {
        panic!("nothing may reach the Trash")
    }

    #[test]
    fn a_kept_path_protects_itself_what_is_in_it_and_what_is_around_it() {
        let (folder, inside) = ("Library/Caches/App", "Library/Caches/App/inside");
        for (kept, wanted, reason) in [
            (folder, folder, "You decided to keep this."),
            (folder, inside, "This lies in a folder you decided to keep."),
            (
                inside,
                folder,
                "This folder contains something you decided to keep.",
            ),
        ] {
            let (_dir, place) = desk();
            let mut rows = Vec::new();
            for (id, relative) in [("kept", kept), ("wanted", wanted)] {
                let mut f = fixture(&place.home, relative, "app_cache", classify::CAT_SAFE);
                f.id = id.into();
                rows.push(f);
            }
            write_list(&place, rows);
            act(&place, &mut untouched, "kept", "keep").unwrap();

            assert_eq!(
                refused(act(&place, &mut untouched, "wanted", "trash")),
                (StatusCode::CONFLICT, reason.to_string())
            );
            let swept = sweep(&place, &mut untouched, &["wanted"]).unwrap();
            assert_eq!(swept.results[0].error.as_deref(), Some(reason));
            assert_eq!(swept.blocked[0].consequence.as_deref(), Some(reason));
            let shown = preview(&place, "run", &PreviewOptions::default(), &idle()).unwrap();
            assert_eq!(shown.availability[0].reason, reason);
            assert_eq!(shown.eligible_count, 0);
            assert_eq!(saved_actions(&place), [Some("keep".to_string()), None]);
        }
    }

    fn remove(f: &Finding) -> Result<u64, String> {
        std::fs::remove_file(&f.path).map_err(|e| e.to_string())?;
        Ok(7)
    }

    #[test]
    fn what_was_kept_in_one_list_stays_in_every_list() {
        let film = "Downloads/film.mov";
        let (folder, inside) = ("Library/Caches/App", "Library/Caches/App/inside");
        for (kept, wanted, kind, reason) in [
            (film, film, "stale_file", "You decided to keep this."),
            (
                folder,
                inside,
                "app_cache",
                "This lies in a folder you decided to keep.",
            ),
            (
                inside,
                folder,
                "app_cache",
                "This folder contains something you decided to keep.",
            ),
        ] {
            let (_dir, place) = desk();
            let row = |path| fixture(&place.home, path, kind, classify::CAT_REVIEW);
            write_list(&place, vec![row(wanted)]);
            write_run(&place, "other", vec![row(kept)]);
            let source = SOURCE_UI_CLICK;
            act_as(&place, &mut untouched, "other", kept, "keep", source).unwrap();

            assert_eq!(
                refused(act(&place, &mut untouched, wanted, "trash")),
                (StatusCode::CONFLICT, reason.to_string())
            );
            let swept = sweep(&place, &mut untouched, &[wanted]).unwrap();
            assert_eq!(swept.results[0].error.as_deref(), Some(reason));
            let shown = preview(&place, "run", &PreviewOptions::default(), &idle()).unwrap();
            assert_eq!(shown.availability[0].reason, reason);
        }

        // Another content is another file, once a new scan has seen it.
        let (_dir, place) = desk();
        let mut row = fixture(&place.home, film, "stale_file", classify::CAT_REVIEW);
        write_list(&place, vec![row.clone()]);
        act(&place, &mut untouched, film, "keep").unwrap();
        std::fs::write(place.home.join(film), "another film").unwrap();
        row.identity = seen(place.home.join(film));
        write_list(&place, vec![row]);
        act(&place, &mut remove, film, "trash").unwrap();
        assert!(!place.home.join(film).exists());
    }

    /// The check of a row can take seconds, and another window can decide then.
    #[test]
    fn a_keep_while_the_row_is_being_checked_counts() {
        const FILM: &str = "Downloads/film.mov";
        struct KeepsMeanwhile<'a>(&'a Place);
        impl ActivityProbe for KeepsMeanwhile<'_> {
            fn check(&self, _: &Path) -> Result<Vec<ProcessRef>, String> {
                let (place, source) = (self.0, SOURCE_UI_CLICK);
                // A second check finds the row already kept.
                let _ = act_as(place, &mut untouched, "other", FILM, "keep", source);
                Ok(Vec::new())
            }
        }
        let (_dir, place) = desk();
        let row = fixture(&place.home, FILM, "stale_file", classify::CAT_REVIEW);
        write_list(&place, vec![row.clone()]);
        write_run(&place, "other", vec![row]);
        let mut outside = Outside {
            place: &place,
            probe: &KeepsMeanwhile(&place),
            locks: &IdleLock,
            trash: &mut untouched,
        };
        let req = ActionRequest {
            action: "trash".into(),
            run_id: "run".into(),
            action_source: None,
            confirmed: true,
        };
        assert_eq!(
            refused(act_on_one(&mut outside, FILM, &req, SOURCE_UI_CLICK)),
            (
                StatusCode::CONFLICT,
                "You decided to keep this.".to_string()
            )
        );
        let other = load_findings(&place.findings, "other").unwrap().findings;
        assert_eq!(other[0].action_taken.as_deref(), Some("keep"));
        assert_eq!(saved_actions(&place), [None]);
        assert!(place.home.join(FILM).is_file());
    }

    /// Build output in the list `run`. Returns its row and its `debug` folder.
    fn build_output(place: &Place) -> (Finding, PathBuf) {
        let row = fixture(&place.home, BUILD, "dev_cache", classify::CAT_REGENERABLE);
        write_list(place, vec![row.clone()]);
        let debug = Path::new(&row.path).join("debug");
        std::fs::create_dir(debug.join("build")).unwrap();
        (row, debug)
    }
    fn remove_all(f: &Finding) -> Result<u64, String> {
        if Path::new(&f.path).is_file() {
            return remove(f);
        }
        std::fs::remove_dir_all(&f.path).map_err(|e| e.to_string())?;
        Ok(7)
    }

    #[test]
    fn a_keep_in_another_list_stops_the_rest_of_a_build_output() {
        let (_dir, place) = desk();
        let (row, debug) = build_output(&place);
        let release = debug.with_file_name("release");
        add_profile(&release);
        write_run(&place, "other", vec![row]);
        let mut calls = 0;
        // Another window, while the Trash works. This would wait for ever if
        // the clean-up still held the lock of the kept items.
        let mut trash = |f: &Finding| {
            calls += 1;
            let source = SOURCE_UI_CLICK;
            act_as(&place, &mut untouched, "other", BUILD, "keep", source).unwrap();
            remove_all(f)
        };
        let done = clean(&place, &mut trash, &[&debug, &release]);
        assert_eq!(calls, 1);
        assert!(!debug.join("build").exists());
        assert!(debug.join("deps/artifact").is_file());
        assert!(release.join("deps/artifact").is_file());

        let reason = "You decided to keep this.";
        assert_eq!(done.results[0].error.as_deref(), Some(reason));
        assert_eq!(done.results[0].size_recovered_bytes, Some(7));
        assert_eq!((done.total_recovered_bytes, done.error), (7, None));
        let rows = load_findings(&place.findings, "run").unwrap().findings;
        assert_eq!(rows[0].size_recovered_bytes, Some(7), "written down");
        let profiles = &done.availability[0].profiles;
        let moved: Vec<_> = profiles.iter().map(|p| p.moved).collect();
        assert_eq!(moved, [1, 0]);
        for profile in profiles {
            assert_eq!(profile.status, "skipped");
            assert_eq!(profile.reason, reason);
        }
    }

    #[test]
    fn a_program_that_could_not_be_moved_keeps_its_proof_for_the_next_clean_up() {
        let (_dir, place) = desk();
        let (_, debug) = build_output(&place);
        for name in ["libapp.a", "libapp.d"] {
            std::fs::write(debug.join(name), name).unwrap();
        }
        let mut trash = |f: &Finding| {
            if f.path.ends_with("libapp.a") {
                return Err("Native Trash failed".into());
            }
            remove_all(f)
        };
        let done = clean(&place, &mut trash, &[&debug]);
        let profile = &done.availability[0].profiles[0];
        assert_eq!((profile.moved, profile.failed), (1, 1));
        assert_eq!(profile.reason, "Native Trash failed");
        for name in ["libapp.a", "libapp.d", "deps/artifact"] {
            assert!(debug.join(name).is_file(), "{name}");
        }

        std::fs::write(debug.join("libcopied.dylib"), "from a build script").unwrap();
        clean(&place, &mut remove_all, &[&debug]);
        for name in ["libapp.a", "libapp.d", "deps"] {
            assert!(!debug.join(name).exists(), "{name}");
        }

        // Only the owner can say whose the library is, so nothing is offered.
        let options = PreviewOptions {
            include_regenerable: true,
            ..Default::default()
        };
        let shown = preview(&place, "run", &options, &idle()).unwrap();
        let row = &shown.availability[0];
        assert_eq!(
            (row.eligible, row.reason.as_str()),
            (false, "Nothing to clean")
        );
        assert_eq!(
            row.profiles[0].reason,
            "Nothing to clean. Left in place: libcopied.dylib"
        );
        assert_eq!(row.profiles[0].status, "unsupported");
    }

    #[test]
    fn a_program_exchanged_while_the_clean_up_runs_stays() {
        let (_dir, place) = desk();
        let (_, debug) = build_output(&place);
        let library = debug.join("libapp.a");
        std::fs::write(&library, "library").unwrap();
        std::fs::write(debug.join("libapp.d"), "").unwrap();
        let mut trash = |f: &Finding| {
            std::fs::write(&library, "the owner's own text").unwrap();
            remove_all(f)
        };
        let done = clean(&place, &mut trash, &[&debug]);
        let profile = &done.availability[0].profiles[0];
        assert_eq!((profile.moved, profile.failed), (1, 1));
        assert_eq!(
            std::fs::read_to_string(&library).unwrap(),
            "the owner's own text"
        );
    }

    #[test]
    fn two_items_kept_at_the_same_time_are_both_remembered() {
        let (_dir, place) = desk();
        let runs = ["a", "b", "c", "d"];
        for run in runs {
            let id = format!("Downloads/{run}.mov");
            let row = fixture(&place.home, &id, "stale_file", classify::CAT_REVIEW);
            write_run(&place, run, vec![row]);
        }
        std::thread::scope(|scope| {
            for run in runs {
                let place = &place;
                scope.spawn(move || {
                    let id = format!("Downloads/{run}.mov");
                    act_as(place, &mut untouched, run, &id, "keep", SOURCE_UI_CLICK).unwrap();
                });
            }
        });
        let mut kept: Vec<_> = kept::read(&place.findings)
            .unwrap()
            .into_iter()
            .map(|item| item.path)
            .collect();
        kept.sort();
        let paths = runs.map(|run| place.home.join(format!("Downloads/{run}.mov")));
        assert_eq!(kept, paths.map(|path| path.to_str().unwrap().to_string()));
    }

    #[test]
    fn nothing_moves_while_nobody_can_say_what_was_kept() {
        let (_dir, place) = desk();
        let id = "Downloads/film.mov";
        let f = fixture(&place.home, id, "stale_file", classify::CAT_REVIEW);
        write_list(&place, vec![f]);
        let file = place.findings.join(".kept.json");
        std::fs::write(&file, "{").unwrap();
        let reason = format!(
            "Nothing was moved, because the file with what you decided to keep cannot be read: {}",
            file.display()
        );
        assert_eq!(
            refused(act(&place, &mut untouched, id, "trash")),
            (StatusCode::CONFLICT, reason.clone())
        );
        let swept = sweep(&place, &mut untouched, &[id]).unwrap();
        assert_eq!(swept.results[0].error.as_ref(), Some(&reason));
        let shown = preview(&place, "run", &PreviewOptions::default(), &idle()).unwrap();
        assert_eq!(shown.availability[0].reason, reason);

        // A decision that could not be remembered was not made.
        let (code, error) = refused(act(&place, &mut untouched, id, "keep"));
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(error.ends_with("Nothing was changed."), "{error}");
        assert_eq!(saved_actions(&place), [None]);
        assert_eq!(std::fs::read(&file).unwrap(), b"{", "left as it is");
    }

    #[test]
    fn the_owner_can_take_back_a_keep_and_nobody_else_can() {
        let (_dir, place) = desk();
        let id = "Downloads/film.mov";
        let f = fixture(&place.home, id, "stale_file", classify::CAT_REVIEW);
        write_list(&place, vec![f]);
        act(&place, &mut untouched, id, "keep").unwrap();
        for source in [SOURCE_API, SOURCE_UI_BULK] {
            let result = act_as(&place, &mut untouched, "run", id, "reopen", source);
            assert_eq!(refused(result).0, StatusCode::FORBIDDEN);
        }
        let (code, _) = refuse_agent_source(SOURCE_AGENT_TOOL).unwrap();
        assert_eq!(code, StatusCode::FORBIDDEN);
        assert_eq!(saved_actions(&place), [Some("keep".to_string())]);

        let answer = act(&place, &mut untouched, id, "reopen").unwrap();
        assert_eq!(answer.action_taken, None);
        let row = load_findings(&place.findings, "run").unwrap().findings;
        assert_eq!((&row[0].action_taken, &row[0].actioned_at), (&None, &None));
        assert_eq!(kept::read(&place.findings), Ok(Vec::new()));

        act(&place, &mut remove, id, "trash").unwrap();
        let (code, _) = refused(act(&place, &mut untouched, id, "reopen"));
        assert_eq!(code, StatusCode::CONFLICT, "the Trash is not a decision");
        assert_eq!(saved_actions(&place), [Some("trashed".to_string())]);
    }

    /// A scan of files in Downloads, saved the way the scan tool saves it.
    fn scan(place: &Place, names: &[&str]) {
        use permagent::storage_health::scanner::{persist_structured_findings, ScanFinding};
        let mut rows = Vec::new();
        for (n, name) in names.iter().enumerate() {
            let path = place.home.join("Downloads").join(name);
            rows.push(ScanFinding {
                id: format!("finding-{:03}", n + 1),
                finding_type: "stale_file".into(),
                path: path.to_str().unwrap().into(),
                size_bytes: 7,
                age_days: None,
                recommendation: "Review before removing".into(),
                category: classify::CAT_REVIEW.into(),
                consequence: None,
                identity: seen(&path),
            });
        }
        persist_structured_findings(&rows, "run", &place.findings, &place.home, &idle()).unwrap();
    }

    #[test]
    fn a_late_click_after_a_new_scan_never_hits_another_file() {
        let (_dir, place) = desk();
        let downloads = place.home.join("Downloads");
        std::fs::create_dir(&downloads).unwrap();
        for name in ["old.mov", "moved.mov", "new.mov"] {
            std::fs::write(downloads.join(name), name).unwrap();
        }
        scan(&place, &["old.mov", "moved.mov"]);
        act(&place, &mut remove, "finding-002", "trash").unwrap();
        scan(&place, &["new.mov", "old.mov"]);

        let gone = (StatusCode::NOT_FOUND, ROW_GONE.to_string());
        for action in ["trash", "keep"] {
            let click = act(&place, &mut untouched, "finding-001", action);
            assert_eq!(refused(click), gone);
        }
        let ids = ["finding-001", "scan2-finding-001"];
        assert_eq!(refused(sweep(&place, &mut untouched, &ids)), gone);
        let (code, _) = refused(act(&place, &mut untouched, "finding-002", "trash"));
        assert_eq!(code, StatusCode::CONFLICT, "still the row that was moved");
        let expected = [None, None, Some("trashed".to_string())];
        assert_eq!(saved_actions(&place), expected);

        act(&place, &mut remove, "scan2-finding-001", "trash").unwrap();
        assert!(!downloads.join("new.mov").exists());
        assert!(downloads.join("old.mov").is_file());
    }

    #[test]
    fn a_preview_checks_the_rows_it_was_asked_for_and_four_at_a_time() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        #[derive(Default)]
        struct Counting {
            wait_for: usize,
            now: AtomicUsize,
            most: AtomicUsize,
            all: AtomicUsize,
        }
        impl ActivityProbe for Counting {
            fn check(&self, _: &Path) -> Result<Vec<ProcessRef>, String> {
                let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
                self.most.fetch_max(now, Ordering::SeqCst);
                self.all.fetch_add(1, Ordering::SeqCst);
                // On a busy Mac the others can take a while to come.
                let limit = Instant::now() + Duration::from_secs(10);
                while self.all.load(Ordering::SeqCst) < self.wait_for && Instant::now() < limit {
                    std::thread::sleep(Duration::from_millis(1));
                }
                // Time for one too many to show itself.
                std::thread::sleep(Duration::from_millis(20));
                self.now.fetch_sub(1, Ordering::SeqCst);
                Ok(Vec::new())
            }
        }
        let (_dir, place) = desk();
        let ids: Vec<_> = (0..12).map(|n| format!("Downloads/{n}.mov")).collect();
        let row = |id: &String| fixture(&place.home, id, "stale_file", classify::CAT_REVIEW);
        write_list(&place, ids.iter().map(row).collect());

        let probe = Counting {
            wait_for: CHECKS_AT_ONCE,
            ..Default::default()
        };
        let options = PreviewOptions {
            finding_ids: Some(ids[..9].join(",")),
            include_review: true,
            ..Default::default()
        };
        let shown = preview(&place, "run", &options, &probe).unwrap();
        let checked: Vec<_> = shown.availability.iter().map(|e| &e.finding_id).collect();
        assert_eq!(checked, ids[..9].iter().collect::<Vec<_>>());
        assert_eq!((shown.eligible_count, shown.eligible_bytes), (9, 900));
        assert_eq!(probe.most.into_inner(), CHECKS_AT_ONCE);
        let all = probe.all.into_inner();
        let one = Counting::default();
        let options = PreviewOptions {
            finding_ids: Some(ids[0].clone()),
            ..Default::default()
        };
        preview(&place, "run", &options, &one).unwrap();
        assert_eq!(all, 9 * one.all.into_inner(), "no other row was checked");
    }

    #[test]
    fn a_file_that_is_not_the_one_of_the_scan_never_moves() {
        let id = "Downloads/film.mov";
        let changes: [fn(&Path); 2] = [
            |path| {
                std::fs::rename(path, path.with_extension("old")).unwrap();
                std::fs::write(path, "fixture").unwrap();
            },
            |path| std::fs::write(path, "rewritten in place").unwrap(),
        ];
        let expected = (StatusCode::CONFLICT, ledger::FILE_CHANGED.to_string());
        for change in changes {
            let (_dir, place) = desk();
            let f = fixture(&place.home, id, "stale_file", classify::CAT_REVIEW);
            let path = PathBuf::from(&f.path);
            write_list(&place, vec![f]);
            change(&path);
            assert_eq!(refused(act(&place, &mut untouched, id, "trash")), expected);
            let swept = sweep(&place, &mut untouched, &[id]).unwrap();
            assert_eq!(swept.results[0].error.as_ref(), Some(&expected.1));
            assert!(path.is_file());
            assert_eq!(saved_actions(&place), [None], "no decision was made");
        }

        // A list from before identities were stored.
        let (_dir, place) = desk();
        let mut f = fixture(&place.home, id, "stale_file", classify::CAT_SAFE);
        f.identity = None;
        write_list(&place, vec![f]);
        assert_eq!(
            refused(act(&place, &mut untouched, id, "trash")),
            (StatusCode::CONFLICT, ledger::OLD_LIST.to_string())
        );
    }

    #[tokio::test]
    async fn a_stopped_clean_up_answers_with_an_error_and_what_it_did() {
        let id = "Downloads/film.mov";
        for bulk in [false, true] {
            let (_dir, place) = desk();
            let f = fixture(&place.home, id, "stale_file", classify::CAT_REVIEW);
            write_list(&place, vec![f]);
            let list = place.findings.join("run.json");
            let mut trash = |f: &Finding| -> Result<u64, String> {
                // A folder in the place of the list: it cannot be replaced.
                std::fs::remove_file(&list).unwrap();
                std::fs::create_dir(&list).unwrap();
                std::fs::remove_file(&f.path).map_err(|e| e.to_string())?;
                Ok(7)
            };
            let response = if bulk {
                sweep(&place, &mut trash, &[id]).into_response()
            } else {
                act(&place, &mut trash, id, "trash").into_response()
            };
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let error = body["error"].as_str().unwrap();
            assert!(error.contains("could not be written down"), "{error}");
            let row = if bulk { &body["results"][0] } else { &body };
            assert_eq!(row["finding_id"], id);
            assert_eq!(row["action_taken"], "trashed");
            assert_eq!(row["size_recovered_bytes"], 7);
        }
        let (_dir, place) = desk();
        let f = fixture(&place.home, id, "stale_file", classify::CAT_REVIEW);
        write_list(&place, vec![f]);
        let response = act(&place, &mut untouched, id, "keep").into_response();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn older_lists_show_the_owners_own_files_for_review() {
        let (_dir, place) = desk();
        let kinds = [("Downloads/film.mov", "stale_file"), (".npm", "app_cache")];
        let rows = kinds.map(|(id, kind)| fixture(&place.home, id, kind, classify::CAT_SAFE));
        write_list(&place, rows.into());
        let read = read_list(&place, "run").findings;
        assert_eq!(read[0].category, classify::CAT_REVIEW);
        assert_eq!(read[0].recommendation, "Review before removing");
        assert_eq!(read[1].category, classify::CAT_SAFE);
    }

    #[test]
    fn a_decision_made_while_another_item_moves_is_not_lost() {
        let (_dir, place) = desk();
        let ids = ["Downloads/film.mov", "Downloads/letter.zip"];
        let rows = ids.map(|id| fixture(&place.home, id, "stale_file", classify::CAT_REVIEW));
        write_list(&place, rows.into());
        let place = &place;
        std::thread::scope(|scope| {
            let mut keep = None;
            let mut trash = |f: &Finding| -> Result<u64, String> {
                // This request has read the list and not written it yet.
                keep = Some(scope.spawn(move || act(place, &mut untouched, ids[1], "keep")));
                std::thread::sleep(std::time::Duration::from_millis(200));
                std::fs::remove_file(&f.path).map_err(|e| e.to_string())?;
                Ok(7)
            };
            act(place, &mut trash, ids[0], "trash").unwrap();
            keep.unwrap().join().unwrap().unwrap();
        });
        assert_eq!(
            saved_actions(place),
            [Some("trashed".to_string()), Some("keep".to_string())]
        );
    }

    #[test]
    fn a_clean_up_stops_at_the_first_move_it_cannot_write_down() {
        let (_dir, place) = desk();
        let ids = ["Downloads/a.mov", "Downloads/b.mov", "Downloads/c.mov"];
        let rows = ids.map(|id| fixture(&place.home, id, "stale_file", classify::CAT_REVIEW));
        write_list(&place, rows.into());
        let list = place.findings.join("run.json");
        let saved = place.findings.join("saved");
        let mut names = Vec::new();
        let mut trash = |f: &Finding| -> Result<u64, String> {
            let path = Path::new(&f.path);
            names.push(path.file_name().unwrap().to_string_lossy().into_owned());
            if names.len() == 2 {
                // A folder in the place of the list: it cannot be replaced.
                std::fs::rename(&list, &saved).unwrap();
                std::fs::create_dir(&list).unwrap();
            }
            std::fs::remove_file(path).map_err(|e| e.to_string())?;
            Ok(7)
        };
        let done = sweep(&place, &mut trash, &ids).unwrap();
        assert_eq!(names, ["a.mov", "b.mov"], "real names, and no third move");
        assert!(place.home.join(ids[2]).is_file());
        let error = done.error.unwrap();
        assert!(error.starts_with("\"b.mov\" was moved to the Trash, but"));
        assert_eq!(done.total_recovered_bytes, 14);
        assert_eq!(done.results.len(), 2);
        assert_eq!(done.results[0].error, None);
        assert_eq!(done.results[1].action_taken.as_deref(), Some("trashed"));
        assert_eq!(done.results[1].error, Some(error));
        let on_disk = std::fs::read_to_string(&saved).unwrap();
        let on_disk: FindingsFile = serde_json::from_str(&on_disk).unwrap();
        let first = &on_disk.findings[0];
        assert_eq!(first.action_taken.as_deref(), Some("trashed"));
        assert_eq!(first.action_source.as_deref(), Some(SOURCE_UI_BULK));
    }

    #[test]
    fn a_profile_clean_up_stops_at_the_first_move_it_cannot_write_down() {
        let (_dir, place) = desk();
        let home = &place.home;
        let mut f = fixture(home, "repo/target", "dev_cache", classify::CAT_REGENERABLE);
        std::fs::create_dir_all(Path::new(&f.path).join("debug/build/one")).unwrap();
        let mut profiles =
            profile_availability(Path::new(&f.path), &idle(), &IdleLock, true).unwrap();
        let selected = vec![profiles[0].path.clone()];
        let checks = ActionChecks {
            home,
            data: &place.data,
            lists: &place.findings,
            source: SOURCE_UI_BULK,
            run_id: "run",
            selected_profiles: &selected,
            probe: &idle(),
            locks: &IdleLock,
            include_regenerable: true,
            include_review: false,
        };
        let mut calls = 0;
        let moved = clean_profiles(
            &mut f,
            &checks,
            &mut profiles,
            &mut |item| {
                calls += 1;
                std::fs::remove_dir_all(&item.path).map_err(|e| e.to_string())?;
                Ok(7)
            },
            &mut |_| Err("disk full".into()),
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(moved.bytes, 7);
        assert!(moved.unrecorded.unwrap().contains("disk full"));
        assert_eq!((profiles[0].moved, profiles[0].skipped), (1, 0));
        assert_eq!(profiles[0].status, "failed");
    }

    #[test]
    fn opening_a_list_returns_what_an_interrupted_clean_up_left() {
        let id = "Downloads/film.mov";
        for taken in [false, true] {
            let (_dir, place) = desk();
            let f = fixture(&place.home, id, "stale_file", classify::CAT_REVIEW);
            let path = PathBuf::from(&f.path);
            write_list(&place, vec![f]);
            // The process ends after the file has left its place.
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                act(&place, &mut untouched, id, "trash").is_ok()
            }));
            assert!(ended.is_err());
            assert!(!path.exists());

            let running = ledger::lock_list(&place.findings, "run").unwrap();
            assert!(read_list(&place, "run").waiting.is_empty());
            assert!(!path.exists(), "a running clean-up is left alone");
            drop(running);

            if taken {
                std::fs::write(&path, "a new file").unwrap();
            }
            let opened = read_list(&place, "run");
            assert_eq!(opened.findings[0].action_taken, None);
            let text = std::fs::read_to_string(&path).unwrap();
            if taken {
                assert_eq!(text, "a new file");
                assert_eq!(opened.waiting.len(), 1);
                assert_eq!(opened.waiting[0].original_path.as_deref(), path.to_str());
                let waiting = std::fs::read_to_string(&opened.waiting[0].waiting_path);
                assert_eq!(waiting.unwrap(), "fixture");
            } else {
                assert_eq!(text, "fixture");
                assert!(opened.waiting.is_empty());
            }
        }
    }

    #[test]
    fn acceptance_6_exact_selection_deduplicates_and_never_adds_newly_eligible() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let first = fixture(&home, "Downloads/first", "stale_file", classify::CAT_SAFE);
        let second = fixture(&home, "Downloads/second", "stale_file", classify::CAT_SAFE);
        let id = first.id.clone();
        let data = FindingsFile {
            run_id: "fixture".into(),
            findings: vec![first, second],
        };
        let ledger_dir = home.join("ledger");
        save_findings_to(&ledger_dir, &data).unwrap();
        assert_eq!(
            resolve_bulk_targets(&data, &[id.clone(), id]).unwrap(),
            vec![0]
        );
        assert!(resolve_bulk_targets(&data, &["unknown".into()]).is_err());
        let saved: FindingsFile =
            serde_json::from_slice(&std::fs::read(ledger_dir.join("fixture.json")).unwrap())
                .unwrap();
        assert_eq!(saved.findings.len(), 2);
    }
}

#[cfg(test)]
mod saved_scan_recovery_http_tests {
    use crate as permagent_daemon;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use permagent::conversation::message::{Message, MessageContent};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    async fn request(app: &axum::Router, method: &str, uri: &str) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial]
    async fn saved_scan_recovery_restores_authentic_rows_and_preserves_the_ledger() {
        let home = tempfile::tempdir().unwrap();
        let canonical_home = home.path().canonicalize().unwrap();
        let root = crate::test_support::test_root();
        let _environment = env_lock::lock_env([
            ("HOME", Some(canonical_home.to_str().unwrap())),
            ("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap())),
            ("PERMAGENT_DISABLE_KEYRING", Some("true")),
        ]);
        let cache = canonical_home.join("Library/Caches/Fixture");
        std::fs::create_dir_all(&cache).unwrap();
        let state = permagent_daemon::state::AppState::new(true).await.unwrap();
        let manager = state.session_manager();
        let session = manager
            .create_session(
                canonical_home.clone(),
                "Saved scan fixture".into(),
                permagent::session::SessionType::Scheduled,
                permagent::config::GooseMode::Auto,
            )
            .await
            .unwrap();
        let request_content: MessageContent = serde_json::from_value(json!({
            "type":"toolRequest","id":"scan-1","toolCall":{"status":"success",
            "value":{"name":"scan_storage_health","arguments":{}}}}))
        .unwrap();
        let rows = json!([{"id":"cache-1","type":"app_cache","path":cache,
            "size_bytes":100,"age_days":null,"recommendation":"Safe to remove",
            "category":"safe_to_remove","consequence":"Rebuilt on next use"}]);
        let text = format!("Findings JSON (emit this in <findings>...</findings> tags):\n{rows}");
        let response_content: MessageContent = serde_json::from_value(json!({
            "type":"toolResponse","id":"scan-1","toolResult":{"status":"success",
            "value":{"content":[{"type":"text","text":text}],"isError":false}}}))
        .unwrap();
        let mut source_request = Message::assistant().with_content(request_content);
        source_request.created = 1_725_999_995;
        let mut source_response = Message::user().with_content(response_content);
        source_response.created = 1_726_000_000;
        manager
            .add_message(&session.id, &source_request)
            .await
            .unwrap();
        manager
            .add_message(&session.id, &source_response)
            .await
            .unwrap();
        manager
            .add_message(
                &session.id,
                &Message::assistant().with_text("6.9 GB across 13 items."),
            )
            .await
            .unwrap();
        let original = manager
            .get_session(&session.id, true)
            .await
            .unwrap()
            .conversation
            .unwrap();
        let app = permagent_daemon::routes::findings::routes(state.clone());
        let base = format!("/automation/run/{}", session.id);
        assert_eq!(
            request(&app, "GET", &format!("{base}/findings")).await.1["ledger_state"],
            "missing"
        );
        assert_eq!(
            request(
                &app,
                "POST",
                "/automation/run/missing-session/recover-findings"
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "POST", "/automation/run/bad!id/recover-findings")
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let (status, recovered) = request(&app, "POST", &format!("{base}/recover-findings")).await;
        assert_eq!(status, StatusCode::OK, "{recovered}");
        assert_eq!(recovered["ledger_state"], "valid");
        assert_eq!(
            recovered["findings"].as_array().unwrap().len(),
            1,
            "{recovered}"
        );
        assert_eq!(recovered["findings"][0]["id"], "cache-1");
        assert_eq!(recovered["created_at"], "2024-09-10T20:26:40+00:00");
        assert_ne!(recovered["created_at"], recovered["recovered_at"]);
        let ledger = root
            .join("automation/findings")
            .join(format!("{}.json", session.id));
        assert!(
            !canonical_home
                .join(".permagent/automation/findings")
                .exists(),
            "every part of the app uses the configured data folder"
        );
        let bytes = std::fs::read(&ledger).unwrap();
        let (status, repeated) = request(&app, "POST", &format!("{base}/recover-findings")).await;
        assert_eq!(status, StatusCode::OK, "{repeated}");
        assert_eq!(std::fs::read(&ledger).unwrap(), bytes);
        let after = manager
            .get_session(&session.id, true)
            .await
            .unwrap()
            .conversation
            .unwrap();
        assert_eq!(
            serde_json::to_value(after).unwrap(),
            serde_json::to_value(original).unwrap()
        );
        assert!(cache.is_dir(), "recovery must not remove the scanned cache");
    }
}
