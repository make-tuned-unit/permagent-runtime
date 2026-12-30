#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(windows))]
use std::sync::Arc;
#[cfg(all(not(windows), not(test)))]
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use rmcp::model::{CallToolResult, Content};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
#[cfg(not(windows))]
use tokio::sync::OnceCell;
use tokio_stream::{wrappers::SplitStream, StreamExt};
use tokio_util::sync::CancellationToken;

use super::shell_call_log::{self, ShellCallRecord};
use crate::agents::platform_extensions::goal_engine::{self, worker_git_env};
use crate::agents::platform_extensions::worktree_env;
use crate::subprocess::SubprocessExt;

/// Check if the current process is running inside a Flatpak sandbox.
///
/// When inside Flatpak, shell commands must be wrapped with `flatpak-spawn --host`
/// to execute on the host system rather than inside the sandbox.
#[cfg(not(windows))]
fn is_flatpak() -> bool {
    std::path::Path::new("/.flatpak-info").exists()
}

#[cfg(not(windows))]
const FLATPAK_HOST_ARGS: [&str; 2] = ["--host", "--watch-bus"];

#[cfg(not(windows))]
fn flatpak_spawn_command() -> tokio::process::Command {
    let mut command = tokio::process::Command::new("flatpak-spawn");
    command.args(FLATPAK_HOST_ARGS);
    command
}

#[cfg(not(windows))]
fn flatpak_spawn_process() -> std::process::Command {
    let mut command = std::process::Command::new("flatpak-spawn");
    command.args(FLATPAK_HOST_ARGS);
    command
}

/// Resolve the preferred Unix shell for command execution, respecting GOOSE_SHELL.
///
/// Auto-detected shells are returned as basenames (e.g. `"bash"`) so that
/// `Command::new` resolves them on `PATH` at spawn time — this also keeps
/// Flatpak happy, where absolute paths from inside the sandbox don't match
/// the host filesystem. `GOOSE_SHELL` is passed through as-is.
///
#[cfg(windows)]
fn windows_shell() -> String {
    std::env::var("GOOSE_SHELL").unwrap_or_else(|_| "cmd".to_string())
}

/// Short, human-readable name of a shell path (the file stem), used both to
/// pick the right argument style on Windows and to tell the LLM which
/// dialect to write in the tool description.
#[cfg(windows)]
fn shell_basename(shell: &str) -> String {
    Path::new(shell)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("cmd")
        .to_lowercase()
}

#[cfg(not(windows))]
fn shell_basename(shell: &str) -> String {
    std::path::Path::new(shell)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(shell)
        .to_string()
}

/// Basename of the shell the `shell` tool will invoke, for use in the tool
/// description so the LLM knows which dialect to write.
#[cfg(windows)]
pub fn shell_display_name() -> String {
    shell_basename(&windows_shell())
}

#[cfg(not(windows))]
pub fn shell_display_name() -> String {
    shell_basename(&unix_shell())
}

/// The shell tool runs commands with `-c "..."`, and LLMs routinely emit
/// POSIX-style patterns such as heredocs (`cat <<EOF > file`), `$VAR`
/// expansion, and `2>&1` redirection. Non-POSIX shells (fish, csh, tcsh,
/// nu, ...) reject or mis-interpret these, so we don't auto-select based
/// on `$SHELL`: we check whether `bash` is on PATH and otherwise fall back
/// to `sh`. Users who really want their login shell can opt in via
/// `GOOSE_SHELL`.
#[cfg(not(windows))]
fn unix_shell() -> String {
    if let Ok(shell) = std::env::var("GOOSE_SHELL") {
        return shell;
    }
    if which::which("bash").is_ok() {
        "bash".to_string()
    } else {
        "sh".to_string()
    }
}

const OUTPUT_LIMIT_LINES: usize = 2000;
pub const OUTPUT_LIMIT_BYTES: usize = 50_000;
const OUTPUT_PREVIEW_LINES: usize = 50;

const OUTPUT_SLOTS: usize = 8;

/// Result of truncating command output.
struct TruncateResult {
    /// The (possibly truncated) text to display.
    text: String,
    /// When output was truncated, the path where the full output was saved
    /// and a human-readable reason for the truncation.
    truncation: Option<TruncationInfo>,
}

struct TruncationInfo {
    path: PathBuf,
    reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ShellParams {
    pub command: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Only for osascript/cliclick GUI scripting: the owner's own words from
    /// their chat message, verbatim, asking for it. Currently ignored: a confirmation is still requested.
    #[serde(default)]
    pub owner_instruction: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ShellOutput {
    pub stdout: String,
    pub stderr: String,
    /// Process exit code. 0 indicates success, non-zero indicates failure.
    /// Absent if the process was killed (e.g. timeout).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// True if the command was killed because it exceeded the timeout.
    #[serde(default)]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
    /// True if output collection was cut short after the shell exited.
    #[serde(default)]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub output_truncated: bool,
    /// Error reported by output collection after process exit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_collection_error: Option<String>,
}

/// Resolve the user's full PATH by running a login shell.
///
/// When goosed is launched from a desktop app (e.g. Electron), it may inherit
/// a minimal PATH like `/usr/bin:/bin`. This function spawns a login shell to
/// source the user's profile and recover the full PATH.
#[cfg(not(windows))]
fn resolve_login_shell_path() -> Option<String> {
    use process_wrap::std::{CommandWrap, ProcessSession};

    let shell = unix_shell();

    // Build the command, varying only the flatpak vs direct invocation.
    let mut cmd = if is_flatpak() {
        let mut c = flatpak_spawn_process();
        c.args([&shell, "-l", "-i", "-c", "echo $PATH"]);
        CommandWrap::from(c)
    } else {
        let mut c = std::process::Command::new(&shell);
        c.args(["-l", "-i", "-c", "echo $PATH"]);
        CommandWrap::from(c)
    };

    cmd.command_mut()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    // Spawn in a new session so that bash's interactive job-control setup
    // (TIOCSPGRP) cannot steal the terminal foreground from goose, which
    // would cause goose to receive SIGTTIN and be suspended on startup.
    cmd.wrap(ProcessSession);

    // permagent-dispatch: seam=login_shell_path_probe_v1 class=excluded reason=deterministic_local authority=typed_local_subprocess
    let mut child = cmd.spawn().ok()?;

    let mut stdout = child.stdout().take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        use std::io::Read;
        if stdout.read_to_end(&mut buf).is_ok() {
            let _ = tx.send(buf);
        }
    });

    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(buf)
            if child
                .wait()
                .is_ok_and(|s: std::process::ExitStatus| s.success()) =>
        {
            // Take the last non-empty line — interactive shells may emit
            // extra output from profile scripts before our echo.
            String::from_utf8_lossy(&buf)
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| line.trim().to_string())
                .filter(|path| !path.is_empty())
        }
        _ => {
            let _ = child.kill();
            None
        }
    }
}

/// The user's login-shell PATH, resolved at most once and then cached.
///
/// `ShellTool::new` starts resolving it in the background so the
/// ~hundreds-of-ms cost of sourcing the user's shell profile overlaps with the
/// rest of agent setup and the first LLM turn. The first `get` awaits the
/// result; later calls read the cached cell.
///
/// Lane R62b: one process-wide instance ([`shared_login_path`]) serves both
/// the `shell` tool and the `verify` tool, so a check `verify` runs resolves
/// `python3` (or `node`, `cargo`, ...) on the same PATH the worker's own shell
/// commands used.
#[cfg(not(windows))]
pub(crate) struct LoginPath {
    cell: OnceCell<Option<Arc<str>>>,
}

#[cfg(not(windows))]
impl LoginPath {
    #[cfg(not(test))]
    fn lazy() -> Self {
        Self {
            cell: OnceCell::new(),
        }
    }

    /// A trusted fixed PATH that never consults the interactive login shell.
    pub(crate) fn fixed(value: Option<String>) -> Self {
        let cell = OnceCell::new();
        let _ = cell.set(value.map(Arc::from));
        Self { cell }
    }

    /// A PATH that is already known, so no login shell is ever spawned.
    #[cfg(test)]
    pub(crate) fn resolved(value: Option<String>) -> Self {
        let cell = OnceCell::new();
        let _ = cell.set(value.map(Arc::from));
        Self { cell }
    }

    pub(crate) async fn get(&self) -> Option<Arc<str>> {
        self.cell
            .get_or_init(|| async {
                tokio::task::spawn_blocking(resolve_login_shell_path)
                    .await
                    .ok()
                    .flatten()
                    .map(Arc::from)
            })
            .await
            .clone()
    }

    /// Start resolving in the background without waiting for the result.
    fn prewarm(self: &Arc<Self>) {
        if self.cell.initialized() {
            return;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            this.get().await;
        });
    }
}

#[cfg(all(not(windows), not(test)))]
static PROCESS_LOGIN_PATH: LazyLock<Arc<LoginPath>> = LazyLock::new(|| Arc::new(LoginPath::lazy()));

/// Lane R62b: the login-shell PATH source every developer-tool child process
/// shares — [`ShellTool`] and `verify::VerifyTool` both read it, so the two
/// can never resolve a program differently. A unit test build gets a fresh,
/// already-resolved `None` instead: tests never spawn a login shell and never
/// initialize the process-wide cell.
#[cfg(all(not(windows), not(test)))]
pub(crate) fn shared_login_path() -> Arc<LoginPath> {
    Arc::clone(&PROCESS_LOGIN_PATH)
}

#[cfg(all(not(windows), test))]
pub(crate) fn shared_login_path() -> Arc<LoginPath> {
    Arc::new(LoginPath::resolved(None))
}

pub struct ShellTool {
    output_dir: tempfile::TempDir,
    call_index: AtomicUsize,
    #[cfg(not(windows))]
    login_path: Arc<LoginPath>,
}

impl ShellTool {
    pub fn new() -> std::io::Result<Self> {
        #[cfg(not(windows))]
        let login_path = shared_login_path();
        #[cfg(not(windows))]
        login_path.prewarm();
        Ok(Self {
            output_dir: tempfile::tempdir()?,
            call_index: AtomicUsize::new(0),
            #[cfg(not(windows))]
            login_path,
        })
    }

    #[cfg(test)]
    pub fn new_for_test() -> std::io::Result<Self> {
        Ok(Self {
            output_dir: tempfile::tempdir()?,
            call_index: AtomicUsize::new(0),
            #[cfg(not(windows))]
            login_path: Arc::new(LoginPath::resolved(None)),
        })
    }

    pub async fn shell(&self, params: ShellParams) -> CallToolResult {
        self.shell_with_cwd(params, None, &CancellationToken::new())
            .await
    }

    /// `stop` only keeps the command from starting. A command that runs ends
    /// when its caller drops this future.
    pub async fn shell_with_cwd(
        &self,
        params: ShellParams,
        working_dir: Option<&std::path::Path>,
        stop: &CancellationToken,
    ) -> CallToolResult {
        if params.command.trim().is_empty() {
            return Self::error_result("Command cannot be empty.", None);
        }

        #[cfg(not(windows))]
        let login_path = self.login_path.get().await;
        #[cfg(not(windows))]
        let login_path_ref = login_path.as_deref();
        #[cfg(windows)]
        let login_path_ref: Option<&str> = None;

        // A command the caller gave no timeout falls back to the operator's
        // default cap, if one is set (b31 sphinx-9320: a worker's repro looped
        // ~16 min on an unfixed re-prompt and ate the attempt).
        let caller_timeout_secs = params.timeout_secs.filter(|value| *value > 0);
        // r53 (2026-11-10): and it ends before the run's wall reserve, the
        // time kept for review and landing (verify's checks already do).
        let wall_timeout = shell_timeout_within_run_wall(
            caller_timeout_secs.or_else(default_shell_timeout_secs),
            crate::agents::platform_extensions::goal_engine::remaining_run_wall(),
            crate::agents::platform_extensions::goal_engine::run_wall_reserve(),
        );
        if wall_timeout.no_time_left() {
            return Self::error_result(SHELL_NO_WALL_TIME, None);
        }
        let effective_timeout_secs = wall_timeout.secs;
        let (timeout_source, timeout_secs) =
            shell_call_log::timeout_source(caller_timeout_secs, effective_timeout_secs);
        // No `await` from here to the start of the process.
        if stop.is_cancelled() {
            return Self::error_result("Stopped before the command ran.", None);
        }
        let call_id = shell_call_log::begin(&params.command, timeout_source, timeout_secs);
        let started = Instant::now();
        let execution = match run_command(
            &params.command,
            effective_timeout_secs,
            working_dir,
            login_path_ref,
        )
        .await
        {
            Ok(execution) => execution,
            Err(error) => {
                shell_call_log::end(
                    call_id,
                    ShellCallRecord {
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        timed_out: false,
                        timeout_source,
                        timeout_secs,
                        exit_code: None,
                        command_prefix: shell_call_log::command_prefix(&params.command),
                    },
                );
                return Self::error_result(&error, None);
            }
        };
        shell_call_log::end(
            call_id,
            ShellCallRecord {
                elapsed_ms: started.elapsed().as_millis() as u64,
                timed_out: execution.timed_out,
                timeout_source,
                timeout_secs,
                exit_code: execution.exit_code,
                command_prefix: shell_call_log::command_prefix(&params.command),
            },
        );

        // Derive stdout, stderr, and interleaved display from the single tagged-line buffer
        let (raw_stdout, raw_stderr, interleaved) = split_lines(&execution.lines);

        let output_dir = self.output_dir.path();
        let slot = self.call_index.fetch_add(1, Ordering::Relaxed) % OUTPUT_SLOTS;
        let stdout_result = if raw_stdout.is_empty() {
            TruncateResult {
                text: String::new(),
                truncation: None,
            }
        } else {
            match truncate_output(&raw_stdout, &format!("stdout-{slot}"), output_dir) {
                Ok(r) => r,
                Err(error) => return Self::error_result(&error, None),
            }
        };
        let stderr_result = if raw_stderr.is_empty() {
            TruncateResult {
                text: String::new(),
                truncation: None,
            }
        } else {
            match truncate_output(&raw_stderr, &format!("stderr-{slot}"), output_dir) {
                Ok(r) => r,
                Err(error) => return Self::error_result(&error, None),
            }
        };

        let shell_output = ShellOutput {
            stdout: stdout_result.text,
            stderr: stderr_result.text,
            exit_code: execution.exit_code,
            timed_out: execution.timed_out,
            output_truncated: execution.output_truncated,
            output_collection_error: execution.output_collection_error.clone(),
        };
        let structured_content = serde_json::to_value(&shell_output).ok();
        let render_result = match render_output(&interleaved, &format!("output-{slot}"), output_dir)
        {
            Ok(r) => r,
            Err(error) => return Self::error_result(&error, None),
        };
        let mut rendered = render_result.text;

        // Collect truncation notices from stdout, stderr, and interleaved output.
        // These are delivered as a separate Content block so the model sees them as
        // instructions rather than part of the command's data output.
        let truncation_notices: Vec<String> = [
            &stdout_result.truncation,
            &stderr_result.truncation,
            &render_result.truncation,
        ]
        .iter()
        .filter_map(|t| t.as_ref().map(truncation_notice))
        .collect();

        let is_error = if execution.timed_out {
            if wall_timeout.by_run_wall {
                rendered.push_str(&format!(
                    "\n\nCommand stopped after {} seconds: the run's remaining wall clock reached \
                     the reserve kept for review and landing. This is not a code failure. Commit \
                     what you have and finish.",
                    effective_timeout_secs.unwrap_or(0)
                ));
            } else if let Some(timeout_secs) = params.timeout_secs.filter(|value| *value > 0) {
                rendered.push_str(&format!(
                    "\n\nCommand timed out after {} seconds",
                    timeout_secs
                ));
            } else if let Some(timeout_secs) = effective_timeout_secs {
                rendered.push_str(&format!(
                    "\n\nCommand timed out after the default cap of {} seconds. If it is \
                     stuck (waiting on input, looping), fix the command; if it genuinely needs \
                     longer, narrow it or rerun with an explicit timeout_secs.",
                    timeout_secs
                ));
            } else {
                rendered.push_str("\n\nCommand timed out");
            }
            true
        } else {
            execution.exit_code.unwrap_or(1) != 0
        };

        if execution.output_truncated {
            rendered.push_str(
                "\n\nOutput may be incomplete because stream draining timed out after process exit.",
            );
        }

        // Each shell call runs in a fresh process, so a `cd` inside the command
        // is silently lost. Saying where the next call will actually start turns
        // a would-be wrong-directory failure into a recoverable one.
        if cd_would_be_lost(&params.command) {
            let next_dir = working_dir
                .map(|p| p.display().to_string())
                .or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .map(|p| p.display().to_string())
                })
                .unwrap_or_else(|| "the session working directory".to_string());
            rendered.push_str(&format!(
                "\n\n[Note: directory changes do not persist between shell calls — each command \
                 starts fresh in {next_dir}. To work in another directory, prefix the next \
                 command with `cd <dir> && ...` or use absolute paths.]"
            ));
        }
        // A read of a file stored only in iCloud fails with "Resource deadlock
        // avoided". Say what it means once, so the model does not conclude a
        // lock and start deleting things. The command's own output is untouched.
        if let Some(note) = crate::icloud::shell_note_for(&rendered) {
            rendered.push_str("\n\n");
            rendered.push_str(note);
        }
        if let Some(error) = &execution.output_collection_error {
            rendered.push_str(&format!(
                "\n\nOutput collection error occurred; output may be incomplete: {error}"
            ));
        }

        let is_error = is_error || execution.output_collection_error.is_some();

        if is_error {
            if let Some(code) = execution.exit_code.filter(|c| *c != 0) {
                rendered.push_str(&format!("\n\nCommand exited with code {code}"));
            }
            let mut error_blocks = vec![Content::text(rendered).with_priority(0.0)];
            if !truncation_notices.is_empty() {
                error_blocks.push(Content::text(truncation_notices.join("\n")).with_priority(0.0));
            }
            let mut result = CallToolResult::error(error_blocks);
            result.structured_content = structured_content;
            return result;
        }

        let mut content_blocks = vec![Content::text(rendered).with_priority(0.0)];
        if !truncation_notices.is_empty() {
            content_blocks.push(Content::text(truncation_notices.join("\n")).with_priority(0.0));
        }
        let mut result = CallToolResult::success(content_blocks);
        result.structured_content = structured_content;
        result
    }

    pub fn error_result(message: &str, exit_code: Option<i32>) -> CallToolResult {
        let shell_output = ShellOutput {
            stdout: String::new(),
            stderr: message.to_string(),
            exit_code,
            timed_out: false,
            output_truncated: false,
            output_collection_error: None,
        };
        let mut result = CallToolResult::error(vec![Content::text(message).with_priority(0.0)]);
        result.structured_content = serde_json::to_value(&shell_output).ok();
        result
    }
}

struct ExecutionOutput {
    /// Lines in arrival order, tagged by source: (is_stderr, text)
    lines: Vec<(bool, String)>,
    exit_code: Option<i32>,
    timed_out: bool,
    output_truncated: bool,
    output_collection_error: Option<String>,
}

/// Kills the process group led by the pid inside when dropped, unless disarmed
/// by setting it to `None`. See `run_command`.
struct GroupKillOnDrop(Option<u32>);

impl Drop for GroupKillOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            super::super::goal_engine::kill_process_group(pid);
        }
    }
}

/// Cap for shell commands that carry no `timeout_secs`, from
/// `PERMAGENT_SHELL_DEFAULT_TIMEOUT_SECS`. Unset (the default) means no cap.
/// What a shell call is refused with once the run is inside its wall reserve.
const SHELL_NO_WALL_TIME: &str = "NOT RUN - the run's remaining wall clock is inside the reserve \
     kept for review and landing, so no command was started. This is not a code failure. Commit \
     what you have and finish.";

/// A shell call's timeout once the run's wall reserve is accounted for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RunWallShellTimeout {
    /// The timeout to run with (`None`: none at all).
    secs: Option<u64>,
    /// The run's wall, not the caller or the default cap, set it.
    by_run_wall: bool,
}

impl RunWallShellTimeout {
    /// The run is already inside its reserve: no command may start.
    fn no_time_left(&self) -> bool {
        self.by_run_wall && self.secs == Some(0)
    }
}

/// Pure (r53, 2026-11-10): `effective` (the caller's timeout or the default
/// cap; `None`: none) bounded so the command ends before the run's wall
/// reserve, `goal_engine::check_time_box`'s rule for verify's checks. In r53
/// workers ran sympy test commands under their own 2500 s timeouts into the
/// last minutes of the run, leaving the review no time. `remaining` is the
/// run's remaining wall (`None`: unbounded, nothing changes).
fn shell_timeout_within_run_wall(
    effective: Option<u64>,
    remaining: Option<std::time::Duration>,
    reserve: std::time::Duration,
) -> RunWallShellTimeout {
    let bounded = crate::agents::platform_extensions::goal_engine::check_time_box(
        effective.map(std::time::Duration::from_secs),
        remaining,
        reserve,
    )
    .map(|bound| bound.as_secs());
    RunWallShellTimeout {
        secs: bounded,
        by_run_wall: bounded != effective,
    }
}

fn default_shell_timeout_secs() -> Option<u64> {
    std::env::var("PERMAGENT_SHELL_DEFAULT_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
}

async fn run_command(
    command_line: &str,
    timeout_secs: Option<u64>,
    working_dir: Option<&std::path::Path>,
    login_path: Option<&str>,
) -> Result<ExecutionOutput, String> {
    let mut command = build_shell_command(command_line, working_dir, login_path);

    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.stdin(Stdio::null());
    // b19 (sphinx-9320): the worker's own `bash -c "... python -m pytest"` is
    // the same shape that orphaned a 15.7 GB pytest. Lead a process group so a
    // timeout or a cancelled tool call kills the tree, not just `bash`. A
    // command that exits normally is NOT group-killed: backgrounding a server
    // is allowed (`shell_does_not_hang_on_backgrounded_process`).
    super::verify::lead_own_process_group(&mut command);
    command.kill_on_drop(true);

    let mut child = command
        // permagent-dispatch: seam=shell_tool_process_v1 class=excluded reason=local_tool_command authority=shell_timeout_supervision
        .spawn()
        .map_err(|error| format!("Failed to spawn shell command: {}", error))?;

    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture stdout".to_string())?;
    let child_stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Failed to capture stderr".to_string())?;

    // Armed until the child exits: if this future is dropped mid-wait (the tool
    // call was cancelled) the group dies with it instead of being orphaned.
    let mut group_guard = GroupKillOnDrop(child.id());

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let output_task = tokio::spawn(collect_tagged_lines(child_stdout, child_stderr, tx));
    let abort_handle = output_task.abort_handle();

    let mut timed_out = false;
    let exit_code = if let Some(timeout_secs) = timeout_secs.filter(|value| *value > 0) {
        match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await {
            Ok(wait_result) => wait_result
                .map_err(|error| format!("Failed waiting on shell command: {}", error))?
                .code(),
            Err(_) => {
                timed_out = true;
                if let Some(pid) = group_guard.0.take() {
                    super::super::goal_engine::kill_process_group(pid);
                }
                let _ = child.start_kill();
                let _ = child.wait().await;
                None
            }
        }
    } else {
        child
            .wait()
            .await
            .map_err(|error| format!("Failed waiting on shell command: {}", error))?
            .code()
    };

    // The child exited on its own: whatever it backgrounded is deliberately left.
    group_guard.0 = None;

    const OUTPUT_DRAIN_TIMEOUT_MILLIS: u64 = 500;
    let mut output_collection_error = None;
    let output_truncated = match tokio::time::timeout(
        Duration::from_millis(OUTPUT_DRAIN_TIMEOUT_MILLIS),
        output_task,
    )
    .await
    {
        Ok(Ok(Ok(()))) => false,
        Ok(Ok(Err(e))) => {
            output_collection_error = Some(format!("Failed to collect shell output: {}", e));
            false
        }
        Ok(Err(e)) => {
            output_collection_error = Some(format!("Failed to collect shell output: {}", e));
            false
        }
        Err(_) => {
            tracing::debug!(
                    "output drain timed out after {OUTPUT_DRAIN_TIMEOUT_MILLIS}ms (backgrounded process?)"
                );
            abort_handle.abort();
            true
        }
    };

    rx.close();
    let mut lines = Vec::new();
    while let Some(item) = rx.recv().await {
        lines.push(item);
    }

    Ok(ExecutionOutput {
        lines,
        exit_code,
        timed_out,
        output_truncated,
        output_collection_error,
    })
}

/// Ephemeral `GIT_CONFIG_*` pairs for a shell command whose cwd is inside a
/// goal worktree (P1-5). In-process workers inherit no per-dispatch env, so
/// what external CLI workers get at dispatch (the push block, and the hooks
/// that record the worker's commits when they are installed) is re-derived
/// from the one path goal worktrees ever live at. Empty for every other
/// directory.
fn goal_worktree_git_env(working_dir: Option<&std::path::Path>) -> Vec<(String, String)> {
    let Some(working_dir) = working_dir else {
        return Vec::new();
    };
    if !working_dir
        .components()
        .any(|component| component.as_os_str() == goal_engine::GOAL_WORKTREES_DIR)
    {
        return Vec::new();
    }

    let hooks_dir = goal_engine::goal_worktree_hooks_dir(working_dir);
    let pairs = worker_git_env(hooks_dir.as_ref());
    let mut env = Vec::with_capacity(1 + pairs.len() * 2);
    env.push(("GIT_CONFIG_COUNT".to_string(), pairs.len().to_string()));
    for (index, (key, value)) in pairs.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{index}"), key));
        env.push((format!("GIT_CONFIG_VALUE_{index}"), value));
    }
    env
}

/// Lane R62b: the environment a developer-tool child process gets on top of
/// what it inherits — the login-shell PATH when one resolved, and inside a
/// goal worktree the worker's git config ([`goal_worktree_git_env`]).
/// [`build_shell_command`] applies it to every `shell` command and `verify`
/// applies the same pairs to every check it spawns, so a check finds the same
/// `python3` the worker's shell found (A61 bug B: verify inherited the process
/// PATH and hit homebrew python 3.14 without pytest, while the shell used
/// `/usr/bin/python3` with pytest).
///
/// K2: inside a goal worktree the worktree's prepared environment is
/// activated on top ([`worktree_env::shell_activation`]): its virtualenv's
/// `bin` and `node_modules/.bin` go first on PATH, `VIRTUAL_ENV` is set, and
/// the hardening variables (`PIP_REQUIRE_VIRTUALENV`, `PIP_USER=0`,
/// `PYTHONNOUSERSITE`, an npm prefix/cache inside the harness state root)
/// keep a stray install from writing to the user's machine. Every other
/// directory gets exactly what it got before.
pub(crate) fn child_process_env(
    working_dir: Option<&std::path::Path>,
    login_path: Option<&str>,
) -> Vec<(String, String)> {
    let mut env = Vec::new();
    match working_dir.and_then(worktree_env::shell_activation) {
        Some(activation) => {
            let inherited = std::env::var("PATH").ok();
            env.extend(activation.child_env(login_path.or(inherited.as_deref())));
        }
        None => {
            if let Some(path) = login_path {
                env.push(("PATH".to_string(), path.to_string()));
            }
        }
    }
    env.extend(goal_worktree_git_env(working_dir));
    env
}

pub(crate) fn build_shell_command(
    command_line: &str,
    working_dir: Option<&std::path::Path>,
    login_path: Option<&str>,
) -> tokio::process::Command {
    #[cfg(windows)]
    let mut command = {
        let shell = windows_shell();
        let shell_stem = shell_basename(&shell);
        let mut command = tokio::process::Command::new(&shell);
        match shell_stem.as_str() {
            "pwsh" | "powershell" => {
                command.args(["-NoProfile", "-NonInteractive", "-Command", command_line]);
            }
            "cmd" => {
                command.arg("/C").raw_arg(command_line);
            }
            // POSIX-like shells (bash, zsh, etc.) on Windows (e.g. Cygwin/MSYS2)
            _ => {
                command.args(["-c", command_line]);
            }
        }
        if let Some(path) = working_dir {
            command.current_dir(path);
        }
        command.envs(child_process_env(working_dir, login_path));
        command
    };

    #[cfg(not(windows))]
    let mut command = {
        let shell = unix_shell();

        if is_flatpak() {
            let mut command = flatpak_spawn_command();
            if let Some(dir) = working_dir {
                command.arg(format!("--directory={}", dir.display()));
            }
            for (key, value) in child_process_env(working_dir, login_path) {
                command.arg(format!("--env={}={}", key, value));
            }
            command.arg(&shell).arg("-c").arg(command_line);
            command
        } else {
            let mut command = match network_fence_wrapper(working_dir) {
                Some(sandbox) => {
                    let mut command = tokio::process::Command::new(sandbox);
                    command
                        .args(["-p", NETWORK_FENCE_PROFILE])
                        .arg(&shell)
                        .arg("-c")
                        .arg(command_line);
                    command
                }
                None => {
                    let mut command = tokio::process::Command::new(shell);
                    command.arg("-c").arg(command_line);
                    command
                }
            };
            if let Some(path) = working_dir {
                command.current_dir(path);
            }
            command.envs(child_process_env(working_dir, login_path));
            command
        }
    };

    command.set_no_window();
    command
}

// ── Benchmark network fence ───────────────────────────────────────────────
//
// 2026-11-06 failure analysis: on SWE-bench tasks, goal workers with network
// access fetched the answer key — `pip download django==3.1` (the release that
// ships the fix), `sympy==1.13.3`, GitHub API searches for the issue's pull
// request — in 11 runs across three deepseek-reasoner arms, 10 of them graded
// solved. The acceptance filter's `answer_key_search` rule caught only one
// (django-14155, by then a lost candidate). The reference baseline
// (mini-swe-agent) ran with `docker --network none`, so the comparison was not
// like for like.
//
// With `PERMAGENT_WORKER_NETWORK_FENCE` on, every shell/verify child a goal
// worker runs in its worktree is started under macOS `sandbox-exec` with a
// profile that denies outbound IP traffic except to localhost (test suites
// start local servers). It is enforced by the kernel, so an interpreter
// one-liner cannot get round it the way it can a command-text check. The
// worktree environment is prepared by the host bootstrap before the worker
// starts, outside this fence. Default OFF: a product goal worker installing a
// package or reading docs online is a feature; the eval runner turns this on.
// Other platforms run unfenced for now (warned once).

/// Config key (and env var — Config reads both) for the network fence.
pub const WORKER_NETWORK_FENCE_KEY: &str = "PERMAGENT_WORKER_NETWORK_FENCE";

/// Deny all outbound IP traffic except to localhost; everything else allowed.
pub const NETWORK_FENCE_PROFILE: &str = "(version 1)(allow default)\
(deny network-outbound (remote ip))\
(allow network-outbound (remote ip \"localhost:*\"))";

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Is the fence on? Accepts a bool and the integer 1 (Config turns
/// `PERMAGENT_WORKER_NETWORK_FENCE=1` into a JSON number).
pub(crate) fn network_fence_enabled() -> bool {
    let config = crate::config::Config::global();
    if let Ok(on) = config.get_param::<bool>(WORKER_NETWORK_FENCE_KEY) {
        return on;
    }
    config
        .get_param::<i64>(WORKER_NETWORK_FENCE_KEY)
        .map(|n| n == 1)
        .unwrap_or(false)
}

/// The kernel network sandbox launcher this platform has (macOS
/// `sandbox-exec`, run with [`NETWORK_FENCE_PROFILE`]), whatever the fence
/// setting. Step 2b's review evidence checks always run under it.
pub(crate) fn network_sandbox_launcher() -> Option<&'static str> {
    (cfg!(target_os = "macos") && std::path::Path::new(SANDBOX_EXEC).exists())
        .then_some(SANDBOX_EXEC)
}

/// The sandbox launcher to wrap a child in, when the fence applies: the fence
/// is on, the child runs inside a goal worktree, and the platform has one.
fn network_fence_wrapper(working_dir: Option<&std::path::Path>) -> Option<&'static str> {
    let in_goal_worktree = working_dir
        .and_then(worktree_env::goal_worktree_run_id)
        .is_some();
    network_fence_wrapper_for(in_goal_worktree, network_fence_enabled())
}

fn network_fence_wrapper_for(in_goal_worktree: bool, enabled: bool) -> Option<&'static str> {
    if !(enabled && in_goal_worktree) {
        return None;
    }
    if let Some(sandbox) = network_sandbox_launcher() {
        return Some(sandbox);
    }
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            "{WORKER_NETWORK_FENCE_KEY} is on but this platform has no sandbox launcher; \
             goal worker commands run with network access"
        );
    });
    None
}

/// Split tagged lines into (stdout, stderr, interleaved) strings.
fn split_lines(lines: &[(bool, String)]) -> (String, String, String) {
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut interleaved = String::new();
    let mut stdout_started = false;
    let mut stderr_started = false;
    for (i, (is_stderr, text)) in lines.iter().enumerate() {
        if i > 0 {
            interleaved.push('\n');
        }
        interleaved.push_str(text);
        let (target, started) = if *is_stderr {
            (&mut stderr, &mut stderr_started)
        } else {
            (&mut stdout, &mut stdout_started)
        };
        if *started {
            target.push('\n');
        }
        *started = true;
        target.push_str(text);
    }
    (stdout, stderr, interleaved)
}

/// Collect lines from stdout and stderr and send `(is_stderr, line)` tuples to `tx`.
async fn collect_tagged_lines(
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    tx: tokio::sync::mpsc::UnboundedSender<(bool, String)>,
) -> Result<(), std::io::Error> {
    let stdout_lines = SplitStream::new(BufReader::new(stdout).split(b'\n')).map(|l| (false, l));
    let stderr_lines = SplitStream::new(BufReader::new(stderr).split(b'\n')).map(|l| (true, l));
    let mut merged = stdout_lines.merge(stderr_lines);

    while let Some((is_stderr, line)) = merged.next().await {
        let line = line?;
        let _ = tx.send((is_stderr, String::from_utf8_lossy(&line).into_owned()));
    }
    Ok(())
}

/// Heuristic: does this command line try to change the working directory?
///
/// Looks for `cd`/`pushd`/`popd` (and PowerShell's `Set-Location`/`sl`) in
/// command position — at the start of the line or right after a separator
/// (`;`, `&`, `|`, `(`, or a newline). Substrings inside words or paths
/// (e.g. `abcd`, `./cd-tool`) don't count.
fn command_changes_dir(command_line: &str) -> bool {
    const DIR_CHANGERS: [&str; 5] = ["cd", "pushd", "popd", "set-location", "sl"];
    command_line
        .split(['\n', ';', '&', '|', '('])
        .filter_map(|segment| segment.split_whitespace().next())
        .any(|word| DIR_CHANGERS.contains(&word.to_ascii_lowercase().as_str()))
}

/// Does a directory change in this command leave the caller expecting a new
/// directory that the next call will not have? A `cd` followed by more work in
/// the same command (`cd a && b`, `cd a; b`, `(cd a && b)`, `cd a\nb`) did its
/// job already, so only a `cd` in the final statement (a bare `cd dir`, or
/// `ls; cd dir`) is lost.
fn cd_would_be_lost(command_line: &str) -> bool {
    if !command_changes_dir(command_line) {
        return false;
    }
    command_line
        .split(['\n', ';', '&', '|', '('])
        .filter_map(|segment| segment.split_whitespace().next())
        .next_back()
        .is_some_and(|word| {
            ["cd", "pushd", "popd", "set-location", "sl"]
                .contains(&word.to_ascii_lowercase().as_str())
        })
}

/// Build a human-readable truncation notice with platform-appropriate commands.
fn truncation_notice(info: &TruncationInfo) -> String {
    let path = info.path.display();
    let commands = if cfg!(windows) {
        "PowerShell commands like `Get-Content -TotalCount 200`, `Select-String`, or \
         `Get-Content | Select-Object -Skip 100 -First 100`"
    } else {
        "shell commands like `head`, `tail`, or `sed -n '100,200p'`"
    };
    format!(
        "[{reason} Full output saved to {path}. \
         Read it with {commands} up to {limit} lines at a time.]",
        reason = info.reason,
        limit = OUTPUT_LIMIT_LINES,
    )
}

fn render_output(
    full_output: &str,
    label: &str,
    output_dir: &std::path::Path,
) -> Result<TruncateResult, String> {
    if full_output.is_empty() {
        return Ok(TruncateResult {
            text: "(no output)".to_string(),
            truncation: None,
        });
    }
    truncate_output(full_output, label, output_dir)
}

fn truncate_output(
    full_output: &str,
    label: &str,
    output_dir: &std::path::Path,
) -> Result<TruncateResult, String> {
    let lines: Vec<&str> = full_output.split('\n').collect();
    let total_lines = lines.len();
    let total_bytes = full_output.len();

    let exceeded_lines = total_lines > OUTPUT_LIMIT_LINES;
    let exceeded_bytes = total_bytes > OUTPUT_LIMIT_BYTES;

    if !exceeded_lines && !exceeded_bytes {
        return Ok(TruncateResult {
            text: full_output.to_string(),
            truncation: None,
        });
    }

    let output_path = save_full_output(full_output, label, output_dir)?;

    let preview_start = total_lines.saturating_sub(OUTPUT_PREVIEW_LINES);
    let preview = lines[preview_start..].join("\n");

    let reason = if exceeded_lines {
        format!("Output exceeded {OUTPUT_LIMIT_LINES} line limit ({total_lines} lines total).")
    } else {
        format!(
            "Output exceeded {} byte limit ({total_bytes} bytes total).",
            OUTPUT_LIMIT_BYTES
        )
    };

    Ok(TruncateResult {
        text: preview,
        truncation: Some(TruncationInfo {
            path: output_path,
            reason,
        }),
    })
}

fn save_full_output(
    output: &str,
    label: &str,
    output_dir: &std::path::Path,
) -> Result<PathBuf, String> {
    let path = output_dir.join(label);
    std::fs::write(&path, output).map_err(|e| format!("Failed to write output buffer: {e}"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::RawContent;

    /// r53 (2026-11-10): a shell call ends before the run's wall reserve. A
    /// worker's own 2500 s timeout is cut to the line; a shorter one stands;
    /// inside the reserve no command starts; an unbounded run is untouched.
    #[test]
    fn a_shell_call_ends_before_the_run_wall_reserve() {
        let secs = std::time::Duration::from_secs;
        let reserve = secs(180);
        let cut = shell_timeout_within_run_wall(Some(2500), Some(secs(500)), reserve);
        assert_eq!(
            cut,
            RunWallShellTimeout {
                secs: Some(320),
                by_run_wall: true,
            }
        );
        assert!(!cut.no_time_left());
        assert_eq!(
            shell_timeout_within_run_wall(Some(60), Some(secs(500)), reserve),
            RunWallShellTimeout {
                secs: Some(60),
                by_run_wall: false,
            }
        );
        // No timeout of its own: the run's wall gives it one.
        assert_eq!(
            shell_timeout_within_run_wall(None, Some(secs(500)), reserve),
            RunWallShellTimeout {
                secs: Some(320),
                by_run_wall: true,
            }
        );
        assert!(shell_timeout_within_run_wall(Some(2500), Some(secs(170)), reserve).no_time_left());
        assert!(shell_timeout_within_run_wall(None, Some(secs(180)), reserve).no_time_left());
        for effective in [None, Some(2500)] {
            assert_eq!(
                shell_timeout_within_run_wall(effective, None, reserve),
                RunWallShellTimeout {
                    secs: effective,
                    by_run_wall: false,
                }
            );
        }
    }

    #[test]
    fn network_fence_wraps_only_goal_worktree_children_when_enabled() {
        assert_eq!(network_fence_wrapper_for(false, true), None);
        assert_eq!(network_fence_wrapper_for(true, false), None);
        assert_eq!(network_fence_wrapper_for(false, false), None);
        if cfg!(target_os = "macos") && std::path::Path::new(SANDBOX_EXEC).exists() {
            assert_eq!(network_fence_wrapper_for(true, true), Some(SANDBOX_EXEC));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn network_fence_profile_still_runs_ordinary_commands() {
        if !std::path::Path::new(SANDBOX_EXEC).exists() {
            return;
        }
        let out = std::process::Command::new(SANDBOX_EXEC)
            .args([
                "-p",
                NETWORK_FENCE_PROFILE,
                "/bin/sh",
                "-c",
                "echo fenced-ok",
            ])
            .output()
            .expect("sandbox-exec runs");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "fenced-ok");
    }

    #[tokio::test]
    async fn goal_worktree_git_env_blocks_push_only_in_goal_worktrees() {
        let goal_path = std::path::Path::new("/repo-parent")
            .join(goal_engine::GOAL_WORKTREES_DIR)
            .join("run-id");
        let push_block = vec![
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            (
                "GIT_CONFIG_KEY_0".to_string(),
                "remote.origin.pushurl".to_string(),
            ),
            (
                "GIT_CONFIG_VALUE_0".to_string(),
                goal_engine::PUSH_BLOCK_SENTINEL.to_string(),
            ),
        ];
        assert_eq!(goal_worktree_git_env(Some(&goal_path)), push_block);
        assert!(goal_worktree_git_env(Some(std::path::Path::new("/ordinary/project"))).is_empty());

        // The same on disk: a goal worktree without hooks, and a project whose
        // own checkout has them.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("proj");
        let base = init_repo(&repo);
        let worktree = goal_engine::create_goal_worktree(&repo, &base, "no-hooks")
            .await
            .unwrap();
        assert_eq!(goal_worktree_git_env(Some(&worktree)), push_block);
        goal_engine::install_work_base_hooks(&repo).await.unwrap();
        assert!(goal_worktree_git_env(Some(&repo)).is_empty());
    }

    /// `git` in `dir` with `env` on top, as a command of the worker's shell runs
    /// it. The machine's own config stays out, it could name a `core.hooksPath`
    /// itself.
    fn git(dir: &std::path::Path, env: &[(String, String)], args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .envs(env.iter().cloned())
            .output()
            .expect("git must be on PATH for this test");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Commit in `dir` with `env`. Returns the new commit.
    fn commit(dir: &std::path::Path, env: &[(String, String)], message: &str) -> String {
        git(dir, env, &["commit", "-q", "--allow-empty", "-m", message]);
        git(dir, env, &["rev-parse", "HEAD"])
    }

    /// Make a repository at `dir`. Returns its first commit.
    fn init_repo(dir: &std::path::Path) -> String {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &[], &["init", "-q", "-b", "main"]);
        git(dir, &[], &["config", "user.email", "t@t.t"]);
        git(dir, &[], &["config", "user.name", "t"]);
        commit(dir, &[], &format!("start of {}", dir.display()))
    }

    /// The goal worktree of an in-process worker, made by the function that
    /// dispatch calls, for a new project at `<parent>/proj`. Returns the project's
    /// commit it starts from too.
    async fn in_process_worktree(parent: &std::path::Path) -> (String, PathBuf) {
        let repo = parent.join("proj");
        let base = init_repo(&repo);
        let (worktree, _) = goal_engine::resolve_internal_isolation(&repo, Some(&base), "run")
            .await
            .unwrap();
        (base, worktree)
    }

    /// Base and head in the files the hooks write. The goal's evidence would hide a
    /// missing head, it names the worktree's.
    fn recorded(worktree: &std::path::Path) -> (Option<String>, Option<String>) {
        let hooks_dir = goal_engine::goal_worktree_hooks_dir(worktree).unwrap();
        let read = |name: &str| {
            let text = std::fs::read_to_string(hooks_dir.join(name)).ok()?;
            Some(text.trim().to_string())
        };
        (read("work_base"), read("work_head"))
    }

    /// A worker that works in a subfolder of its worktree and commits twice.
    async fn assert_in_process_commits_are_recorded(parent: &std::path::Path) {
        let (base, worktree) = in_process_worktree(parent).await;
        let subfolder = worktree.join("src").join("deep");
        std::fs::create_dir_all(&subfolder).unwrap();
        let env = goal_worktree_git_env(Some(&subfolder));

        commit(&subfolder, &env, "first");
        let head = commit(&subfolder, &env, "second");
        assert_eq!(recorded(&worktree), (Some(base), Some(head)));

        // The shell reads the git dir from `.git`, dispatch asks git for it. Both
        // must name it alike, or one of the two engines would lose its hooks.
        let hooks_dir = goal_engine::install_work_base_hooks(&worktree)
            .await
            .unwrap();
        let (key, value) = worker_git_env(Some(&hooks_dir)).pop().unwrap();
        assert!(env.contains(&("GIT_CONFIG_KEY_1".to_string(), key)));
        assert!(env.contains(&("GIT_CONFIG_VALUE_1".to_string(), value)));
    }

    #[tokio::test]
    async fn an_in_process_workers_commits_are_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        assert_in_process_commits_are_recorded(tmp.path()).await;
    }

    /// Git reads the path twice with rules of its own: as a wildcard pattern in
    /// the include condition, and quoted in the config file.
    #[tokio::test]
    async fn an_in_process_workers_commits_are_recorded_under_an_odd_path() {
        let odd = if cfg!(windows) {
            "a [b] c"
        } else {
            r#"a [b] \c *? "d""#
        };
        let tmp = tempfile::tempdir().unwrap();
        assert_in_process_commits_are_recorded(&tmp.path().join(odd)).await;
    }

    /// Git may write a relative path into the worktree's `.git` file
    /// (`worktree.useRelativePaths`), and a main checkout has a `.git` folder.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn an_in_process_workers_commits_are_recorded_for_every_kind_of_dot_git() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, worktree) = in_process_worktree(tmp.path()).await;
        std::fs::write(
            worktree.join(".git"),
            "gitdir: ../../proj/.git/worktrees/run\n",
        )
        .unwrap();
        let head = commit(&worktree, &goal_worktree_git_env(Some(&worktree)), "work");
        assert_eq!(recorded(&worktree), (Some(base), Some(head)));

        let checkout = worktree.with_file_name("checkout");
        let base = init_repo(&checkout);
        goal_engine::install_work_base_hooks(&checkout)
            .await
            .unwrap();
        let head = commit(&checkout, &goal_worktree_git_env(Some(&checkout)), "work");
        assert_eq!(recorded(&checkout), (Some(base), Some(head)));
    }

    /// The worker can put anything in the place of `.git`, and the shell reads it
    /// before every command. It answers at once then, without the hooks.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_replaced_dot_git_costs_the_hooks_and_not_the_shell() {
        use std::os::unix::ffi::OsStrExt;

        let tmp = tempfile::tempdir().unwrap();
        let (_, worktree) = in_process_worktree(tmp.path()).await;
        let push_block = goal_worktree_git_env(Some(&worktree.with_file_name("none")));
        assert_ne!(goal_worktree_git_env(Some(&worktree)), push_block);

        // It still names the git dir. Only its length costs the hooks.
        let dot_git = worktree.join(".git");
        let mut text = std::fs::read_to_string(&dot_git).unwrap();
        text.push_str(&"\n".repeat(1024 * 1024));
        std::fs::write(&dot_git, text).unwrap();
        assert_eq!(goal_worktree_git_env(Some(&worktree)), push_block);

        std::fs::remove_file(&dot_git).unwrap();
        let fifo = std::ffi::CString::new(dot_git.as_os_str().as_bytes()).unwrap();
        // SAFETY: `fifo` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        // In a thread of its own: a read that waits for a writer never returns.
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(goal_worktree_git_env(Some(&worktree))));
        let env = receiver.recv_timeout(Duration::from_secs(10));
        assert_eq!(env, Ok(push_block));
    }

    /// The worker's commands come through the shell tool, not from the environment
    /// alone.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_commit_through_the_shell_tool_is_recorded() {
        // The child inherits this process's environment. Serialize with tests that
        // change it.
        let _env = env_lock::lock_env(std::iter::empty::<(&str, Option<&str>)>());
        let tmp = tempfile::tempdir().unwrap();
        let (base, worktree) = in_process_worktree(tmp.path()).await;
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell_with_cwd(
                ShellParams {
                    command: "GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null \
                              git commit -q --allow-empty -m work"
                        .to_string(),
                    timeout_secs: None,
                    owner_instruction: None,
                },
                Some(&worktree),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(result.is_error, Some(false), "{}", extract_text(&result));
        let head = git(&worktree, &[], &["rev-parse", "HEAD"]);
        assert_ne!(head, base);
        assert_eq!(recorded(&worktree), (Some(base), Some(head)));
    }

    /// The worker's env also reaches the repositories its test suite works in.
    /// Commits there are not the goal's work: they leave the record alone, before
    /// and after the worker's first commit, and run that repository's own hooks.
    #[tokio::test]
    async fn an_in_process_workers_record_ignores_commits_in_other_repositories() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, worktree) = in_process_worktree(tmp.path()).await;
        let env = goal_worktree_git_env(Some(&worktree));
        let other = tmp.path().join("suite");
        init_repo(&other);
        let own_hook = other.join(".git").join("hooks").join("post-commit");
        std::fs::create_dir_all(own_hook.parent().unwrap()).unwrap();
        std::fs::write(&own_hook, "#!/bin/sh\necho ran >> own-hook.log\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&own_hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        commit(&other, &env, "suite, before");
        assert_eq!(recorded(&worktree), (None, None));

        let head = commit(&worktree, &env, "the work");
        commit(&other, &env, "suite, after");
        assert_eq!(recorded(&worktree), (Some(base), Some(head)));

        let log = std::fs::read_to_string(other.join("own-hook.log")).unwrap_or_default();
        assert_eq!(log.lines().count(), 2, "the repository's own hook must run");
    }

    /// Git refuses a config key with a newline, and with it every command. A
    /// project below such a path goes without the hooks; its worker's git works.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_newline_in_the_project_path_does_not_stop_the_workers_git() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, worktree) = in_process_worktree(&tmp.path().join("a\nb")).await;
        commit(&worktree, &goal_worktree_git_env(Some(&worktree)), "work");
    }

    /// K2: a goal worktree's prepared environment comes first on PATH and the
    /// hardening variables are set; an ordinary directory is unchanged.
    #[cfg(not(windows))]
    #[test]
    fn child_process_env_activates_the_worktree_environment_only_in_goal_worktrees() {
        // Activation and the child process must resolve the same state root.
        // Serialize with tests that temporarily redirect PERMAGENT_PATH_ROOT
        // without changing it for unrelated readers.
        let _env = env_lock::lock_env(std::iter::empty::<(&str, Option<&str>)>());
        let layout = worktree_env::EnvLayout::from_state_root();
        let run_id = format!("k2-env-{}", std::process::id());
        let venv_bin = layout.venv_dir(&run_id).join("bin");
        let activation = worktree_env::Activation {
            path_prepend: vec![venv_bin.display().to_string()],
            env: vec![
                (
                    "VIRTUAL_ENV".into(),
                    layout.venv_dir(&run_id).display().to_string(),
                ),
                ("PIP_REQUIRE_VIRTUALENV".into(), "1".into()),
                ("PYTHONNOUSERSITE".into(), "1".into()),
                ("npm_config_prefix".into(), "/state/npm-prefix".into()),
            ],
        };
        std::fs::create_dir_all(layout.run_dir(&run_id)).unwrap();
        std::fs::write(
            layout.activation_path(&run_id),
            serde_json::to_string(&activation).unwrap(),
        )
        .unwrap();

        let worktree = std::path::Path::new("/repos")
            .join(goal_engine::GOAL_WORKTREES_DIR)
            .join(&run_id);
        let env = child_process_env(Some(&worktree), Some("/usr/bin:/bin"));
        let get = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(
            get("PATH"),
            Some(format!(
                "{}:{}:/usr/bin:/bin",
                venv_bin.display(),
                layout.scratch_dir(&run_id).join("tools").display()
            ))
        );
        assert_eq!(get("PIP_REQUIRE_VIRTUALENV").as_deref(), Some("1"));
        assert_eq!(get("PYTHONNOUSERSITE").as_deref(), Some("1"));
        assert_eq!(
            get("npm_config_prefix").as_deref(),
            Some("/state/npm-prefix")
        );
        assert!(get("GIT_CONFIG_COUNT").is_some(), "the push block is kept");

        // A goal worktree with no activation file still gets the hardening.
        let bare_run_id = format!("{run_id}-bare");
        let bare = std::path::Path::new("/repos")
            .join(goal_engine::GOAL_WORKTREES_DIR)
            .join(&bare_run_id);
        let env = child_process_env(Some(&bare), Some("/usr/bin"));
        assert!(env.contains(&("PIP_USER".to_string(), "0".to_string())));
        let bare_tools = layout.scratch_dir(&bare_run_id).join("tools");
        assert!(env.contains(&(
            "PATH".to_string(),
            format!("{}:/usr/bin", bare_tools.display())
        )));

        // Ordinary directories: exactly the login PATH, nothing else.
        assert_eq!(
            child_process_env(
                Some(std::path::Path::new("/ordinary/project")),
                Some("/usr/bin")
            ),
            vec![("PATH".to_string(), "/usr/bin".to_string())]
        );
        let _ = std::fs::remove_dir_all(layout.run_dir(&run_id));
        let _ = std::fs::remove_dir_all(layout.run_dir(&bare_run_id));
    }

    /// K2 end to end through the real shell tool: a command in a goal
    /// worktree sees the activated environment.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_in_a_goal_worktree_runs_with_the_activated_environment() {
        // Activation and the child process must resolve the same state root.
        // Serialize with tests that temporarily redirect PERMAGENT_PATH_ROOT
        // without changing it for unrelated readers.
        let _env = env_lock::lock_env(std::iter::empty::<(&str, Option<&str>)>());
        let parent = tempfile::tempdir().unwrap();
        let run_id = format!("k2-shell-{}", std::process::id());
        let worktree = parent
            .path()
            .join(goal_engine::GOAL_WORKTREES_DIR)
            .join(&run_id);
        std::fs::create_dir_all(&worktree).unwrap();
        let layout = worktree_env::EnvLayout::from_state_root();
        let venv = layout.venv_dir(&run_id);
        let activation = worktree_env::Activation {
            path_prepend: vec![venv.join("bin").display().to_string()],
            env: vec![
                ("VIRTUAL_ENV".into(), venv.display().to_string()),
                ("PIP_REQUIRE_VIRTUALENV".into(), "1".into()),
            ],
        };
        std::fs::create_dir_all(layout.run_dir(&run_id)).unwrap();
        std::fs::write(
            layout.activation_path(&run_id),
            serde_json::to_string(&activation).unwrap(),
        )
        .unwrap();

        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell_with_cwd(
                ShellParams {
                    command: "printenv VIRTUAL_ENV; printenv PIP_REQUIRE_VIRTUALENV".to_string(),
                    timeout_secs: None,
                    owner_instruction: None,
                },
                Some(&worktree),
                &CancellationToken::new(),
            )
            .await;
        let text = extract_text(&result);
        assert!(text.contains(&venv.display().to_string()), "{text}");
        assert!(text.lines().any(|l| l.trim() == "1"), "{text}");
        let _ = std::fs::remove_dir_all(layout.run_dir(&run_id));
    }

    fn extract_text(result: &CallToolResult) -> &str {
        match &result.content[0].raw {
            RawContent::Text(text) => &text.text,
            _ => panic!("expected text"),
        }
    }

    fn extract_shell_output(result: &CallToolResult) -> ShellOutput {
        let value = result
            .structured_content
            .clone()
            .expect("expected structured content");
        serde_json::from_value(value).expect("expected shell output structured content")
    }

    #[tokio::test]
    async fn shell_executes_command() {
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell(ShellParams {
                command: "echo hello".to_string(),
                timeout_secs: None,
                owner_instruction: None,
            })
            .await;

        assert_eq!(result.is_error, Some(false));
        assert!(extract_text(&result).contains("hello"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_returns_error_for_non_zero_exit() {
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell(ShellParams {
                command: "echo fail && exit 7".to_string(),
                timeout_secs: None,
                owner_instruction: None,
            })
            .await;

        assert_eq!(result.is_error, Some(true));
        assert!(extract_text(&result).contains("Command exited with code 7"));
    }

    /// The first command after a start waits for the login shell's PATH.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_stop_during_the_wait_for_the_path_starts_no_command() {
        let dir = tempfile::tempdir().unwrap();
        let login_path = Arc::new(LoginPath {
            cell: OnceCell::new(),
        });
        let mut tool = ShellTool::new_for_test().unwrap();
        tool.login_path = Arc::clone(&login_path);
        let (path_is_known, known) = tokio::sync::oneshot::channel::<()>();
        let mut resolving = std::pin::pin!(login_path.cell.get_or_init(|| async {
            known.await.unwrap();
            None
        }));
        assert!(futures::poll!(resolving.as_mut()).is_pending());

        let stop = CancellationToken::new();
        let params = ShellParams {
            command: "echo ran > ran.txt".to_string(),
            timeout_secs: None,
            owner_instruction: None,
        };
        let mut call = std::pin::pin!(tool.shell_with_cwd(params, Some(dir.path()), &stop));
        assert!(futures::poll!(call.as_mut()).is_pending());
        stop.cancel();
        path_is_known.send(()).unwrap();
        resolving.await;
        let result = call.await;

        assert_eq!(extract_text(&result), "Stopped before the command ran.");
        assert!(!dir.path().join("ran.txt").exists());
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_uses_working_dir_for_relative_execution() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell_with_cwd(
                ShellParams {
                    command: "pwd".to_string(),
                    timeout_secs: None,
                    owner_instruction: None,
                },
                Some(dir.path()),
                &CancellationToken::new(),
            )
            .await;

        assert_eq!(result.is_error, Some(false));
        let observed = std::fs::canonicalize(extract_text(&result)).unwrap();
        let expected = std::fs::canonicalize(dir.path()).unwrap();
        assert_eq!(observed, expected);
    }

    #[test]
    fn render_output_returns_full_output_when_under_limit() {
        let dir = tempfile::tempdir().unwrap();
        let input = (0..100)
            .map(|i| format!("line {}", i))
            .collect::<Vec<_>>()
            .join("\n");

        let result = render_output(&input, "test", dir.path()).unwrap();
        assert_eq!(result.text, input);
        assert!(result.truncation.is_none());
    }

    #[test]
    fn render_output_shows_empty_message() {
        let dir = tempfile::tempdir().unwrap();
        let result = render_output("", "test", dir.path()).unwrap();
        assert_eq!(result.text, "(no output)");
        assert!(result.truncation.is_none());
    }

    #[test]
    fn render_output_truncates_when_lines_exceeded() {
        let dir = tempfile::tempdir().unwrap();
        let input = (0..2500)
            .map(|i| format!("line {}", i))
            .collect::<Vec<_>>()
            .join("\n");

        let result = render_output(&input, "test_lines", dir.path()).unwrap();
        let preview = &result.text;

        assert_eq!(preview.lines().count(), OUTPUT_PREVIEW_LINES);
        assert!(preview.starts_with("line 2450"));
        assert!(preview.contains("line 2499"));

        let info = result
            .truncation
            .as_ref()
            .expect("expected truncation info");
        assert!(info.reason.contains("2000 line limit"));
        assert!(info.reason.contains("2500 lines total"));

        let notice = truncation_notice(info);
        assert!(notice.contains("Full output saved to"));
    }

    #[test]
    fn render_output_truncates_when_bytes_exceeded() {
        let dir = tempfile::tempdir().unwrap();
        let long_line = "x".repeat(1000);
        let input = (0..100)
            .map(|_| long_line.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(input.len() > OUTPUT_LIMIT_BYTES);
        assert!(input.lines().count() <= OUTPUT_LIMIT_LINES);

        let result = render_output(&input, "test_bytes", dir.path()).unwrap();
        let info = result
            .truncation
            .as_ref()
            .expect("expected truncation info");
        assert!(info.reason.contains("byte limit"));
        assert!(info.reason.contains("bytes total"));

        let notice = truncation_notice(info);
        assert!(notice.contains("Full output saved to"));
    }

    #[test]
    fn save_full_output_reuses_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let path1 = save_full_output("first", "test_reuse", dir.path()).unwrap();
        let path2 = save_full_output("second", "test_reuse", dir.path()).unwrap();
        assert_eq!(path1, path2);
        // Note: we intentionally don't assert file content here because
        // parallel tests (render_output_truncates_*) share the same static
        // temp file and can overwrite the content between our write and read.
    }

    #[test]
    fn save_full_output_uses_separate_files_per_label() {
        let dir = tempfile::tempdir().unwrap();
        let path_a = save_full_output("aaa", "label_a", dir.path()).unwrap();
        let path_b = save_full_output("bbb", "label_b", dir.path()).unwrap();
        assert_ne!(path_a, path_b);
        assert_eq!(std::fs::read_to_string(&path_a).unwrap(), "aaa");
        assert_eq!(std::fs::read_to_string(&path_b).unwrap(), "bbb");
    }

    #[test]
    fn call_index_cycles_through_slots() {
        let tool = ShellTool::new_for_test().unwrap();
        for _cycle in 0..3 {
            for expected in 0..OUTPUT_SLOTS {
                let slot = tool.call_index.fetch_add(1, Ordering::Relaxed) % OUTPUT_SLOTS;
                assert_eq!(slot, expected);
            }
        }
    }

    #[test]
    fn concurrent_calls_get_distinct_slots() {
        let tool = ShellTool::new_for_test().unwrap();
        let mut slots: Vec<usize> = (0..OUTPUT_SLOTS)
            .map(|_| tool.call_index.fetch_add(1, Ordering::Relaxed) % OUTPUT_SLOTS)
            .collect();
        slots.sort();
        let expected: Vec<usize> = (0..OUTPUT_SLOTS).collect();
        assert_eq!(slots, expected);
    }

    #[test]
    fn command_changes_dir_detects_cd_in_command_position() {
        assert!(command_changes_dir("cd /tmp"));
        assert!(command_changes_dir("cd /tmp && ls"));
        assert!(command_changes_dir("ls; cd src"));
        assert!(command_changes_dir("pushd /tmp"));
        assert!(command_changes_dir("(cd sub && make)"));
        assert!(command_changes_dir("echo hi | cd /tmp"));
    }

    #[test]
    fn command_changes_dir_ignores_lookalikes() {
        assert!(!command_changes_dir("echo cd"));
        assert!(!command_changes_dir("abcd /tmp"));
        assert!(!command_changes_dir("cat cd.txt"));
        assert!(!command_changes_dir("./cd-tool run"));
        assert!(!command_changes_dir("grep -r 'pushd' ."));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_appends_cwd_note_when_command_changes_dir() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell_with_cwd(
                ShellParams {
                    command: "echo moved; cd /".to_string(),
                    timeout_secs: None,
                    owner_instruction: None,
                },
                Some(dir.path()),
                &CancellationToken::new(),
            )
            .await;

        assert_eq!(result.is_error, Some(false));
        let text = extract_text(&result);
        assert!(text.contains("moved"));
        assert!(
            text.contains("directory changes do not persist"),
            "expected a cwd note, got: {text}"
        );
        assert!(
            text.contains(&dir.path().display().to_string()),
            "the note must name the directory the next call starts in"
        );
    }

    #[test]
    fn cd_would_be_lost_only_for_trailing_cd() {
        assert!(cd_would_be_lost("cd /tmp"));
        assert!(cd_would_be_lost("ls; cd src"));
        assert!(cd_would_be_lost("make && cd out"));
        assert!(!cd_would_be_lost("cd /x && git status"));
        assert!(!cd_would_be_lost("cd a; b"));
        assert!(!cd_would_be_lost("(cd a && b)"));
        assert!(!cd_would_be_lost("cd a\nb"));
        assert!(!cd_would_be_lost("echo plain"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_omits_cwd_note_for_cd_then_work() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell_with_cwd(
                ShellParams {
                    command: "cd / && echo moved".to_string(),
                    timeout_secs: None,
                    owner_instruction: None,
                },
                Some(dir.path()),
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(result.is_error, Some(false));
        assert!(!extract_text(&result).contains("directory changes do not persist"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_explains_resource_deadlock_once_and_keeps_the_exit_status() {
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell(ShellParams {
                command: "echo 'cat: x: Resource deadlock avoided' >&2; exit 1".to_string(),
                timeout_secs: None,
                owner_instruction: None,
            })
            .await;

        let text = extract_text(&result);
        assert_eq!(result.is_error, Some(true));
        assert!(text.contains("cat: x: Resource deadlock avoided"), "{text}");
        assert!(text.contains("Command exited with code 1"), "{text}");
        assert_eq!(text.matches("stored only in iCloud").count(), 1, "{text}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_adds_no_icloud_note_to_ordinary_output() {
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell(ShellParams {
                command: "echo plain".to_string(),
                timeout_secs: None,
                owner_instruction: None,
            })
            .await;
        assert!(!extract_text(&result).contains("iCloud"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_omits_cwd_note_for_plain_commands() {
        let tool = ShellTool::new_for_test().unwrap();
        let result = tool
            .shell(ShellParams {
                command: "echo plain".to_string(),
                timeout_secs: None,
                owner_instruction: None,
            })
            .await;

        assert_eq!(result.is_error, Some(false));
        assert!(!extract_text(&result).contains("directory changes do not persist"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_does_not_hang_on_backgrounded_process() {
        struct KillOnDrop(String);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = std::process::Command::new("kill")
                    .args(["-9", &self.0])
                    .status();
            }
        }

        let tool = ShellTool::new_for_test().unwrap();
        let start = std::time::Instant::now();
        let result = tool
            .shell(ShellParams {
                command: "echo before && sleep 300 & echo bgpid:$! && echo after".to_string(),
                timeout_secs: None,
                owner_instruction: None,
            })
            .await;

        assert!(
            start.elapsed().as_secs() < 10,
            "shell tool should return quickly, not wait for backgrounded sleep"
        );
        assert_eq!(result.is_error, Some(false));
        let text = extract_text(&result);
        let shell_output = extract_shell_output(&result);
        let background_pid = text
            .lines()
            .find_map(|line| line.strip_prefix("bgpid:"))
            .map(str::trim)
            .expect("expected bgpid in output");
        let _cleanup = KillOnDrop(background_pid.to_string());
        assert!(
            shell_output.output_truncated,
            "backgrounded process should set output_truncated"
        );
        assert!(
            shell_output.output_collection_error.is_none(),
            "timeout-based truncation should not set output collection error"
        );
        assert!(
            text.contains("before"),
            "should capture output before background cmd"
        );
        assert!(
            text.contains("after"),
            "should capture output after background cmd"
        );
    }
}
