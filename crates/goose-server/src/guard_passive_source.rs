//! Owner-configured, bounded local SARIF polling. Configuration lives in its
//! own table so paired clients' general project metadata updates cannot enable,
//! redirect, or clear this privileged source. It never launches a scanner,
//! fetches report references, or runs commands from report contents.

use crate::{security_autopatch, state::AppState, strix};
use permagent::projects::{self, Project};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Row, Sqlite};
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
const MAX_REPORT_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ConfiguredSource {
    pub project_id: String,
    pub canonical_root: String,
    pub relative_path: String,
    pub last_digest: Option<String>,
    pub last_policy_hash: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SourceRun {
    pub imported: usize,
    pub eligible: usize,
    pub goals_created: usize,
    pub skipped: usize,
    pub failed: usize,
    pub error: Option<String>,
}

pub async fn ensure_schema(pool: &Pool<Sqlite>) -> Result<(), String> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS guard_passive_sources (\
          project_id TEXT PRIMARY KEY, canonical_root TEXT NOT NULL, relative_path TEXT NOT NULL,\
          last_digest TEXT, last_policy_hash TEXT, last_error TEXT, configured_at TEXT NOT NULL)",
    )
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    let columns = sqlx::query("PRAGMA table_info(guard_passive_sources)")
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    if !columns
        .iter()
        .any(|row| row.try_get::<String, _>("name").ok().as_deref() == Some("last_error"))
    {
        sqlx::query("ALTER TABLE guard_passive_sources ADD COLUMN last_error TEXT")
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub async fn configure_source(
    pool: &Pool<Sqlite>,
    project_id: &str,
    canonical_root: Option<&str>,
    relative_path: Option<&str>,
) -> Result<(), String> {
    ensure_schema(pool).await?;
    match (canonical_root, relative_path) {
        (Some(root), Some(path)) => {
            sqlx::query(
                "INSERT INTO guard_passive_sources (project_id, canonical_root, relative_path, last_digest, last_policy_hash, last_error, configured_at) \
                 VALUES (?, ?, ?, NULL, NULL, NULL, ?) ON CONFLICT(project_id) DO UPDATE SET \
                 canonical_root=excluded.canonical_root, relative_path=excluded.relative_path, \
                 last_digest=NULL, last_policy_hash=NULL, last_error=NULL, configured_at=excluded.configured_at",
            )
            .bind(project_id)
            .bind(root)
            .bind(path)
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        }
        (None, None) => {
            sqlx::query("DELETE FROM guard_passive_sources WHERE project_id = ?")
                .bind(project_id)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
        }
        _ => return Err("source root and path must be configured together".into()),
    }
    Ok(())
}

pub async fn get_source(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> Result<Option<ConfiguredSource>, String> {
    ensure_schema(pool).await?;
    sqlx::query_as::<_, ConfiguredSource>(
        "SELECT project_id, canonical_root, relative_path, last_digest, last_policy_hash, last_error \
         FROM guard_passive_sources WHERE project_id = ?",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())
}

async fn list_sources(pool: &Pool<Sqlite>) -> Result<Vec<ConfiguredSource>, String> {
    ensure_schema(pool).await?;
    sqlx::query_as::<_, ConfiguredSource>(
        "SELECT project_id, canonical_root, relative_path, last_digest, last_policy_hash, last_error \
         FROM guard_passive_sources ORDER BY project_id",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

async fn mark_processed(
    pool: &Pool<Sqlite>,
    source: &ConfiguredSource,
    digest: &str,
    policy_hash: &str,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE guard_passive_sources SET last_digest=?, last_policy_hash=?, last_error=NULL \
         WHERE project_id=? AND canonical_root=? AND relative_path=?",
    )
    .bind(digest)
    .bind(policy_hash)
    .bind(&source.project_id)
    .bind(&source.canonical_root)
    .bind(&source.relative_path)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

async fn record_error(
    pool: &Pool<Sqlite>,
    source: &ConfiguredSource,
    code: &str,
) -> Result<bool, String> {
    let result = sqlx::query(
        "UPDATE guard_passive_sources SET last_error=? WHERE project_id=? AND canonical_root=? AND relative_path=? \
         AND (last_error IS NULL OR last_error <> ?)",
    )
    .bind(code)
    .bind(&source.project_id)
    .bind(&source.canonical_root)
    .bind(&source.relative_path)
    .bind(code)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() > 0)
}

pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(error) = import_configured_sources(&state).await {
                tracing::warn!(target: "permagentd::guard_passive_source", "passive source poll skipped: {error}");
            }
        }
    });
}

async fn import_configured_sources(state: &Arc<AppState>) -> Result<(), String> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| e.to_string())?;
    import_configured_sources_with_pool(&pool).await
}

async fn import_configured_sources_with_pool(pool: &Pool<Sqlite>) -> Result<(), String> {
    let sources = list_sources(pool).await?;
    for source in sources {
        let project = match projects::get_project_by_id_or_slug(pool, &source.project_id).await {
            Ok(Some(project)) if project.status == "active" => project,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(target: "permagentd::guard_passive_source", "could not read configured project: {error}");
                continue;
            }
        };
        match import_project_source(pool, &project, &source).await {
            Ok(Some(result)) => tracing::info!(
                target: "permagentd::guard_passive_source",
                project = %project.slug,
                findings = result.imported,
                goals = result.goals_created,
                "configured local SARIF source checked"
            ),
            Ok(None) => {}
            Err(error) => {
                let code = error_code(&error);
                match record_error(pool, &source, code).await {
                    Ok(true) => tracing::warn!(
                        target: "permagentd::guard_passive_source",
                        project = %project.slug,
                        error_code = code,
                        "configured local SARIF source needs attention"
                    ),
                    Ok(false) => {}
                    Err(store_error) => tracing::warn!(
                        target: "permagentd::guard_passive_source",
                        "could not persist passive source status: {store_error}"
                    ),
                }
            }
        }
        tokio::task::yield_now().await;
    }
    Ok(())
}

pub async fn import_configured_source_now(
    pool: &Pool<Sqlite>,
    project: &Project,
) -> Result<SourceRun, String> {
    let Some(source) = get_source(pool, &project.id).await? else {
        return Ok(SourceRun::default());
    };
    match import_project_source(pool, project, &source).await {
        Ok(Some(result)) => Ok(result),
        Ok(None) => Ok(SourceRun::default()),
        Err(error) => {
            let code = error_code(&error);
            record_error(pool, &source, code).await?;
            Ok(SourceRun {
                error: Some(code.to_string()),
                ..Default::default()
            })
        }
    }
}

async fn import_project_source(
    pool: &Pool<Sqlite>,
    project: &Project,
    source: &ConfiguredSource,
) -> Result<Option<SourceRun>, String> {
    let root_text = project
        .root_path
        .as_deref()
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "project has no root".to_string())?;
    let root = Path::new(root_text)
        .canonicalize()
        .map_err(|_| "project root unavailable")?;
    if root.to_string_lossy().as_ref() != source.canonical_root.as_str() {
        return Err("project root changed; reconfigure source from the owner app".into());
    }
    let path = report_path(&root, &source.relative_path)?;
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|_| "report unavailable")?;
    if !metadata.is_file() || metadata.len() > MAX_REPORT_BYTES {
        return Err("report must be a regular file of at most 512 KB".into());
    }
    let bytes = read_bounded_report(&path).await?;
    let digest = sha256(&bytes);
    let policy_hash = policy_hash(&project.metadata_json);
    if !should_process(source, &digest, &policy_hash) {
        return Ok(None);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "report must be UTF-8 SARIF")?;
    let findings = strix::parse_passive_sarif(text)?;
    validate_manifests(&root, &findings)?;

    let merged = strix::merge_passive_findings(pool, project, findings)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let inputs = merged
        .eligible
        .iter()
        .map(security_autopatch::finding_input)
        .collect::<Vec<_>>();
    let pitched = security_autopatch::pitch_passive_advisories(pool, project, &inputs, &root).await;
    // Only checkpoint a complete delivery. If the daemon stops after the
    // finding write or goal pitch, the next poll/restart safely retries it.
    if pitched.failed == 0 {
        mark_processed(pool, source, &digest, &policy_hash).await?;
    }
    Ok(Some(SourceRun {
        imported: merged.imported,
        eligible: merged.eligible.len(),
        goals_created: pitched.created.len(),
        skipped: pitched.skipped,
        failed: pitched.failed,
        error: None,
    }))
}

/// Review a configured report without importing it, altering delivery checkpoints,
/// or issuing work. Bind approval to the report, manifests, source, root and project policy.
pub(crate) async fn review_report(
    pool: &Pool<Sqlite>,
    project: &Project,
) -> Result<Option<(PathBuf, String, Vec<strix::Finding>)>, String> {
    let Some(source) = get_source(pool, &project.id).await? else {
        return Ok(None);
    };
    let root = Path::new(
        project
            .root_path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .ok_or("no local project root")?,
    )
    .canonicalize()
    .map_err(|_| "root unavailable")?;
    if root != Path::new(&source.canonical_root) {
        return Err("project root changed".into());
    }
    let path = report_path(&root, &source.relative_path)?;
    let meta = tokio::fs::metadata(&path)
        .await
        .map_err(|_| "report unavailable")?;
    if !meta.is_file() || meta.len() > MAX_REPORT_BYTES {
        return Err("invalid report".into());
    }
    let bytes = read_bounded_report(&path).await?;
    let findings =
        strix::parse_passive_sarif(std::str::from_utf8(&bytes).map_err(|_| "invalid report")?)?;
    let manifest_hashes = reviewed_manifests(&root, &findings).await?;
    let binding = serde_json::json!([
        manifest_hashes,
        project.id,
        project.name,
        source.canonical_root,
        source.relative_path,
        policy_hash(&project.metadata_json),
        sha256(&bytes)
    ]);
    Ok(Some((
        root,
        sha256(binding.to_string().as_bytes()),
        findings,
    )))
}

pub async fn read_bounded_report(path: &Path) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| "report unreadable")?;
    let mut reader = file.take(MAX_REPORT_BYTES + 1);
    let mut bytes = Vec::with_capacity(4096);
    reader
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "report unreadable")?;
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return Err("report exceeds 512 KB".into());
    }
    Ok(bytes)
}

fn report_path(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = Path::new(relative);
    if relative.is_empty()
        || relative.len() > 240
        || relative.contains('\\')
        || path.is_absolute()
        || !matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("sarif" | "json")
        )
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("source must be a relative .sarif or .json file under the project root".into());
    }
    let canonical = root
        .join(path)
        .canonicalize()
        .map_err(|_| "report is not present locally")?;
    if !canonical.starts_with(root) || !canonical.is_file() {
        return Err("report resolves outside the project root".into());
    }
    Ok(canonical)
}

/// A dependency can change without its saved report being regenerated. Bind
/// the owner's preview to every distinct referenced file. Never log or store
/// file contents, and never let a duplicate finding multiply disk reads.
async fn reviewed_manifests(
    root: &Path,
    findings: &[strix::Finding],
) -> Result<Vec<(String, String)>, String> {
    let paths = findings
        .iter()
        .map(|f| f.location.clone().ok_or("finding has no manifest path"))
        .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut remaining = 32 * 1024 * 1024_u64;
        let mut hashes = Vec::with_capacity(paths.len());
        let mut buf = [0; 16 * 1024];
        for relative in paths {
            let path = Path::new(&relative);
            let invalid = "could not read a local dependency manifest";
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let mut file =
                crate::routes::growth_source::open_file_beneath(&root, path).ok_or(invalid)?;
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            let mut file = {
                let joined = root.join(path);
                let canonical = joined.canonicalize().map_err(|_| invalid)?;
                if !canonical.starts_with(&root) || canonical != joined {
                    return Err(invalid.to_owned());
                }
                std::fs::File::open(canonical).map_err(|_| invalid)?
            };
            let meta = file.metadata().map_err(|_| invalid)?;
            if !meta.is_file() || meta.len() > remaining {
                return Err(invalid.to_owned());
            }
            let mut hash = Sha256::new();
            let mut read = 0_u64;
            loop {
                let n = file.read(&mut buf).map_err(|_| invalid)?;
                if n == 0 {
                    break;
                }
                read += n as u64;
                if read > meta.len() {
                    return Err(invalid.to_owned());
                }
                hash.update(&buf[..n]);
            }
            let after = file.metadata().map_err(|_| invalid)?;
            if read != meta.len()
                || read != after.len()
                || meta.modified().ok() != after.modified().ok()
            {
                return Err("manifest changed during review".to_owned());
            }
            remaining -= read;
            hashes.push((relative, hex::encode(hash.finalize())));
        }
        Ok(hashes)
    })
    .await
    .map_err(|_| "manifest review interrupted")?
}

fn validate_manifests(root: &Path, findings: &[strix::Finding]) -> Result<(), String> {
    for finding in findings {
        let relative = finding
            .location
            .as_deref()
            .ok_or("finding has no manifest path")?;
        let path = root
            .join(relative)
            .canonicalize()
            .map_err(|_| "referenced manifest is not present locally")?;
        if !path.starts_with(root) || !path.is_file() {
            return Err("referenced manifest resolves outside the project root".into());
        }
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn policy_hash(metadata: &serde_json::Value) -> String {
    let settings = permagent::security_autopatch::Settings::from_project_meta(metadata);
    let material = format!(
        "{}|{}|{}|{}|{}|{}",
        settings.enabled,
        settings.excluded,
        settings.min_severity,
        settings.max_files,
        settings.max_lines,
        settings.max_in_flight,
    );
    sha256(material.as_bytes())
}

fn should_process(source: &ConfiguredSource, digest: &str, policy_hash: &str) -> bool {
    source.last_error.is_some()
        || source.last_digest.as_deref() != Some(digest)
        || source.last_policy_hash.as_deref() != Some(policy_hash)
}

fn error_code(error: &str) -> &'static str {
    if error.contains("root changed")
        || error.contains("no root")
        || error.contains("root unavailable")
    {
        "project-root-changed"
    } else if error.contains("512 KB") {
        "report-too-large"
    } else if error.contains("report")
        && (error.contains("unavailable")
            || error.contains("present")
            || error.contains("unreadable"))
    {
        "report-unavailable"
    } else if error.contains("manifest") {
        "manifest-unavailable"
    } else if error.contains("SARIF") || error.contains("sarif") {
        "invalid-sarif"
    } else {
        "processing-failed"
    }
}

pub async fn source_state(
    pool: &Pool<Sqlite>,
    project: &Project,
) -> Result<(bool, bool, Option<String>), String> {
    let Some(source) = get_source(pool, &project.id).await? else {
        return Ok((false, false, None));
    };
    let root_matches = project
        .root_path
        .as_deref()
        .and_then(|path| Path::new(path).canonicalize().ok())
        .is_some_and(|root| root.to_string_lossy().as_ref() == source.canonical_root.as_str());
    Ok((true, root_matches, source.last_error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_source_is_confined_to_a_relative_sarif_file() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        std::fs::write(root.join("guard.sarif"), "{}").unwrap();
        assert!(report_path(&root, "guard.sarif").is_ok());
        assert!(report_path(&root, "../guard.sarif").is_err());
        assert!(report_path(&root, "/tmp/guard.sarif").is_err());
        assert!(report_path(&root, "guard.txt").is_err());
    }

    #[test]
    fn unchanged_report_and_policy_are_quiet_but_either_change_retries() {
        let source = ConfiguredSource {
            project_id: "p".into(),
            canonical_root: "/tmp/project".into(),
            relative_path: "guard.sarif".into(),
            last_digest: Some("sha-report".into()),
            last_policy_hash: Some("sha-policy".into()),
            last_error: None,
        };
        assert!(!should_process(&source, "sha-report", "sha-policy"));
        assert!(should_process(&source, "changed-report", "sha-policy"));
        assert!(should_process(&source, "sha-report", "changed-policy"));
    }
}
