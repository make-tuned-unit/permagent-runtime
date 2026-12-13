//! Launch-time refresh of a project's STORED code map.
//!
//! When a coding-harness session starts in a repo, ask the daemon to (re)index
//! the project through its existing route, `POST /api/projects/{id}/index-code`,
//! so the copy the chat agent, the Librarian and the UI read exists and is
//! current. A never-indexed project gets its first map here — nothing else
//! creates one.
//!
//! The request is MAP-ONLY (`?scope=map`): the daemon answers once the map is
//! written and ingests the project's Markdown/text knowledge afterwards, on its
//! own. Run 2026-09-29: without it the route summarised every changed document
//! with a model before writing the map, the 180s wait ran out, and the map
//! stayed weeks old.
//!
//! WHAT THIS IS NOT: the freshness guarantee for goal workers. A worker's map
//! is built from its own worktree when the worktree is cut
//! (`permagent::agents::platform_extensions::analyze::live_map`), and must
//! never be read from this launch-time copy: it describes the main checkout,
//! misses merges that land while the harness runs, and never sees the
//! worker's edits. The session-start map build in `builder.rs` also pre-warms
//! the process-wide parse cache those worker builds reuse.
//!
//! Non-blocking: project resolution is one local DB query; the request itself
//! runs on a spawned task, bounded by [`INDEX_TIMEOUT`]. Its outcome is logged
//! (`permagent::code_map`) and, when it is already known at launch, shown as
//! one line next to the "Codebase mapped" line. The daemon being down costs
//! nothing but the stored copy: the harness maps worktrees itself.

use std::path::Path;
use std::time::Duration;

/// Longest the index request may take. A map-only index is one tree-sitter
/// pass (about a second for a hundred files, cached after that) plus one Brain
/// write, so this only bounds a wedged daemon or a very large first parse.
const INDEX_TIMEOUT: Duration = Duration::from_secs(120);

/// The launch refresh's request URL: the index route, map only.
pub(crate) fn index_url(port: u16, project_id: &str) -> String {
    format!("http://127.0.0.1:{port}/api/projects/{project_id}/index-code?scope=map")
}

/// What the launch refresh came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RefreshOutcome {
    Indexed { project: String, files: usize },
    NoProject { dir: String },
    DaemonUnreachable { reason: String },
    Failed { project: String, reason: String },
}

impl RefreshOutcome {
    /// The one line shown at launch and logged.
    pub(crate) fn line(&self) -> String {
        match self {
            Self::Indexed { project, files } => {
                format!("Stored code map refreshed: indexed {files} files for project {project}.")
            }
            Self::NoProject { dir } => format!(
                "Stored code map not refreshed: no project's root contains {dir} \
                 (add it as a project to keep a stored map)."
            ),
            Self::DaemonUnreachable { reason } => format!(
                "Stored code map not refreshed: the daemon is unreachable ({reason}). \
                 Workers still map their own worktrees."
            ),
            Self::Failed { project, reason } => {
                format!("Stored code map refresh failed for project {project}: {reason}.")
            }
        }
    }
}

/// What the index request produced, before interpretation.
#[derive(Debug)]
pub(crate) enum IndexAttempt {
    /// No daemon credential on disk (the daemon has never run here).
    NoCredential(String),
    /// The request did not complete.
    Transport {
        connect_failed: bool,
        timed_out: bool,
        message: String,
    },
    /// The daemon answered.
    Response { status: u16, body: String },
}

/// Pure: interpret an index attempt for `project` (a display label).
pub(crate) fn classify(project: &str, attempt: IndexAttempt) -> RefreshOutcome {
    let failed = |reason: String| RefreshOutcome::Failed {
        project: project.to_string(),
        reason,
    };
    match attempt {
        IndexAttempt::NoCredential(reason) => RefreshOutcome::DaemonUnreachable {
            reason: format!("no daemon credential: {reason}"),
        },
        IndexAttempt::Transport {
            connect_failed: true,
            message,
            ..
        } => RefreshOutcome::DaemonUnreachable { reason: message },
        IndexAttempt::Transport {
            timed_out: true, ..
        } => failed(format!(
            "no answer within {}s (the daemon may still be indexing)",
            INDEX_TIMEOUT.as_secs()
        )),
        IndexAttempt::Transport { message, .. } => failed(message),
        IndexAttempt::Response { status: 200, body } => {
            match serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("files").and_then(serde_json::Value::as_u64))
            {
                Some(files) => RefreshOutcome::Indexed {
                    project: project.to_string(),
                    files: files as usize,
                },
                None => failed("the daemon's answer did not say how many files it indexed".into()),
            }
        }
        IndexAttempt::Response { status, body } => {
            let detail: String = body.trim().chars().take(200).collect();
            let why = match status {
                401 | 403 => "the daemon refused this CLI's credential".to_string(),
                503 => "the daemon's Brain is not available".to_string(),
                _ if detail.is_empty() => "the daemon returned an error".to_string(),
                _ => detail,
            };
            failed(format!("{why} (HTTP {status})"))
        }
    }
}

/// POST the index request over the CLI's authenticated loopback channel (the
/// same port + credential handling as `spend_announce`). The credential is
/// sent only as a header and never logged or formatted into a message.
async fn request_index(project_id: &str) -> IndexAttempt {
    let port = crate::commands::daemon::read_daemon_port();
    let token = match crate::commands::daemon::load_daemon_token() {
        Ok(token) => token,
        Err(error) => return IndexAttempt::NoCredential(error.to_string()),
    };
    let client = match reqwest::Client::builder().timeout(INDEX_TIMEOUT).build() {
        Ok(client) => client,
        Err(error) => {
            return IndexAttempt::Transport {
                connect_failed: false,
                timed_out: false,
                message: error.to_string(),
            }
        }
    };
    match client
        .post(index_url(port, project_id))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            IndexAttempt::Response { status, body }
        }
        Err(error) => IndexAttempt::Transport {
            connect_failed: error.is_connect(),
            timed_out: error.is_timeout(),
            message: error.without_url().to_string(),
        },
    }
}

fn log_outcome(outcome: &RefreshOutcome, root: &Path) {
    match outcome {
        RefreshOutcome::Indexed { .. } => tracing::info!(
            target: "permagent::code_map",
            root = %root.display(),
            outcome = %outcome.line(),
            "launch refresh of the stored code map",
        ),
        _ => tracing::warn!(
            target: "permagent::code_map",
            root = %root.display(),
            outcome = %outcome.line(),
            "launch refresh of the stored code map",
        ),
    }
}

/// A launch refresh: finished already, or running on its own task.
pub(crate) enum LaunchRefresh {
    Done(RefreshOutcome),
    Running {
        project: String,
        handle: tokio::task::JoinHandle<RefreshOutcome>,
    },
}

impl LaunchRefresh {
    /// The launch line: the outcome if it is already known, else a line saying
    /// the refresh is running. Never waits. Dropping a running refresh leaves
    /// it running; it logs its own outcome.
    pub(crate) async fn launch_line(self) -> String {
        match self {
            Self::Done(outcome) => outcome.line(),
            Self::Running { handle, .. } if handle.is_finished() => match handle.await {
                Ok(outcome) => outcome.line(),
                Err(error) => format!("Stored code map refresh task failed: {error}."),
            },
            Self::Running { project, .. } => format!(
                "Stored code map: the daemon is re-indexing project {project} in the \
                 background (outcome in the log)."
            ),
        }
    }
}

/// Start the launch refresh for the project whose root contains `root`.
pub(crate) async fn start(
    session_manager: &permagent::session::SessionManager,
    root: &Path,
) -> LaunchRefresh {
    let project = match session_manager.pool_clone().await {
        Ok(pool) => {
            permagent::agents::platform_extensions::analyze::AnalyzeClient::project_for_working_dir(
                &pool,
                Some(root),
                None,
            )
            .await
            .ok()
        }
        Err(_) => None,
    };
    let Some(project) = project else {
        let outcome = RefreshOutcome::NoProject {
            dir: root.display().to_string(),
        };
        log_outcome(&outcome, root);
        return LaunchRefresh::Done(outcome);
    };
    let label = format!("\"{}\"", project.name);
    let root = root.to_path_buf();
    let task_label = label.clone();
    let handle = tokio::spawn(async move {
        let outcome = classify(&task_label, request_index(&project.id).await);
        log_outcome(&outcome, &root);
        outcome
    });
    LaunchRefresh::Running {
        project: label,
        handle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_successful_index_reports_its_file_count() {
        let outcome = classify(
            "\"P\"",
            IndexAttempt::Response {
                status: 200,
                body: r#"{"indexed":true,"files":42,"memoryKey":"code:p:map"}"#.to_string(),
            },
        );
        assert_eq!(
            outcome,
            RefreshOutcome::Indexed {
                project: "\"P\"".to_string(),
                files: 42
            }
        );
        assert!(outcome.line().contains("indexed 42 files"));
    }

    #[test]
    fn a_refused_connection_or_missing_credential_is_daemon_unreachable() {
        let refused = classify(
            "\"P\"",
            IndexAttempt::Transport {
                connect_failed: true,
                timed_out: false,
                message: "connection refused".to_string(),
            },
        );
        assert!(matches!(refused, RefreshOutcome::DaemonUnreachable { .. }));
        assert!(refused.line().contains("daemon is unreachable"));

        let no_token = classify("\"P\"", IndexAttempt::NoCredential("no token file".into()));
        assert!(matches!(no_token, RefreshOutcome::DaemonUnreachable { .. }));
    }

    #[test]
    fn http_errors_and_timeouts_are_failures_with_a_reason() {
        let brainless = classify(
            "\"P\"",
            IndexAttempt::Response {
                status: 503,
                body: "Brain is not available".to_string(),
            },
        );
        assert_eq!(
            brainless,
            RefreshOutcome::Failed {
                project: "\"P\"".to_string(),
                reason: "the daemon's Brain is not available (HTTP 503)".to_string(),
            }
        );
        let bad_root = classify(
            "\"P\"",
            IndexAttempt::Response {
                status: 400,
                body: "root_path is not a readable directory: /x".to_string(),
            },
        );
        assert!(bad_root
            .line()
            .contains("root_path is not a readable directory"));
        let slow = classify(
            "\"P\"",
            IndexAttempt::Transport {
                connect_failed: false,
                timed_out: true,
                message: "timed out".to_string(),
            },
        );
        assert!(matches!(slow, RefreshOutcome::Failed { .. }));
        let garbled = classify(
            "\"P\"",
            IndexAttempt::Response {
                status: 200,
                body: "not json".to_string(),
            },
        );
        assert!(matches!(garbled, RefreshOutcome::Failed { .. }));
    }

    /// Run 2026-09-29: the launch refresh must ask for the map only, so the
    /// daemon's slow knowledge ingest can never hold the map back.
    #[test]
    fn launch_refresh_requests_a_map_only_index() {
        let url = index_url(4242, "proj-1");
        assert_eq!(
            url,
            "http://127.0.0.1:4242/api/projects/proj-1/index-code?scope=map"
        );
    }

    #[test]
    fn no_project_names_the_directory() {
        let outcome = RefreshOutcome::NoProject {
            dir: "/work/repo".to_string(),
        };
        assert!(outcome.line().contains("/work/repo"));
    }
}
