//! One-shot, killable Code Mode execution. The worker owns the V8 isolate;
//! callbacks stay in the agent process and cross this bounded JSON-lines RPC.

use std::{
    collections::{HashMap, HashSet},
    io::Write,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use pctx_code_mode::{
    config::ToolDisclosure,
    model::CallbackConfig,
    registry::{CallbackFn, PctxRegistry},
    CodeMode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{mpsc, oneshot, Mutex},
    task::JoinSet,
    time::{timeout, Instant},
};
use tokio_util::sync::CancellationToken;

const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const MAX_CODE_BYTES: usize = 256 * 1024;
const MAX_CALLBACKS: usize = 16;
const EXECUTION_TIMEOUT: Duration = Duration::from_secs(30);
const REAP_TIMEOUT: Duration = Duration::from_secs(2);
const CALLBACK_CLEANUP_TIMEOUT: Duration = Duration::from_millis(100);
// This is an observed per-process physical-footprint stop threshold on macOS,
// not a kernel-enforced memory ceiling. The worker can exceed it between
// samples. Other platforms keep the existing timeout/cancellation controls.
const WORKER_FOOTPRINT_LIMIT_BYTES: u64 = 512 * 1024 * 1024;
const FOOTPRINT_SAMPLE_INTERVAL: Duration = Duration::from_millis(10);
#[cfg(target_os = "macos")]
const FOOTPRINT_STARTUP_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(all(test, target_os = "macos"))]
const TEST_WORKER_FOOTPRINT_LIMIT_BYTES: u64 = 128 * 1024 * 1024;
#[cfg(not(test))]
const WORKER_ARG: &str = "--permagent-code-mode-worker";

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> AbortOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }

    async fn abort_and_join(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

#[derive(Debug)]
enum WorkerFootprintStop {
    #[allow(dead_code)]
    ThresholdExceeded { observed_bytes: u64 },
    MonitorFailed {
        message: String,
        observed_bytes: u64,
    },
}

impl WorkerFootprintStop {
    fn describe(&self, baseline_bytes: Option<u64>, limit_bytes: u64) -> String {
        let baseline = baseline_bytes
            .map(|bytes| bytes.to_string())
            .unwrap_or_else(|| "unknown".into());
        match self {
            Self::ThresholdExceeded { observed_bytes } => format!(
                "observed physical-footprint threshold reached (not a hard ceiling): baseline={baseline} bytes, observed={observed_bytes} bytes, limit={limit_bytes} bytes, sample_interval_ms={}; footprint may overshoot between samples",
                FOOTPRINT_SAMPLE_INTERVAL.as_millis()
            ),
            Self::MonitorFailed {
                message,
                observed_bytes,
            } => format!(
                "physical-footprint monitor failed closed: {message}; baseline={baseline} bytes, last_observed={observed_bytes} bytes, limit={limit_bytes} bytes, sample_interval_ms={}; effects of dispatched nested callbacks remain governed by their receipts",
                FOOTPRINT_SAMPLE_INTERVAL.as_millis()
            ),
        }
    }
}

struct WorkerFootprintMonitor {
    stop_rx: oneshot::Receiver<WorkerFootprintStop>,
    stop_tx: Option<oneshot::Sender<()>>,
    // Kept only on unsupported platforms so `stop_rx` stays pending, allowing
    // the existing timeout and cancellation branches to remain authoritative.
    unavailable_event_tx: Option<oneshot::Sender<WorkerFootprintStop>>,
    task: Option<tokio::task::JoinHandle<()>>,
    baseline_bytes: Option<u64>,
    peak_bytes: Arc<std::sync::atomic::AtomicU64>,
    limit_bytes: u64,
    capability: &'static str,
    monitor_note: Option<String>,
}

struct WorkerFootprintReceipt {
    capability: &'static str,
    baseline_bytes: Option<u64>,
    peak_bytes: Option<u64>,
    limit_bytes: Option<u64>,
    sample_interval_ms: u64,
    monitor_note: Option<String>,
}

impl WorkerFootprintReceipt {
    fn emit(&self) {
        tracing::info!(
            target: "permagent::code_mode::resource",
            capability = self.capability,
            baseline_bytes = ?self.baseline_bytes,
            peak_observed_bytes = ?self.peak_bytes,
            observed_threshold_bytes = ?self.limit_bytes,
            sample_interval_ms = self.sample_interval_ms,
            monitor_note = ?self.monitor_note,
            "Code Mode worker resource capability receipt; any observed threshold may overshoot and is not a hard memory ceiling"
        );
    }
}

impl WorkerFootprintMonitor {
    async fn start(
        pid: u32,
        limit_bytes: u64,
        cancellation: &CancellationToken,
        deadline: Instant,
    ) -> Result<Self, String> {
        let (event_tx, stop_rx) = oneshot::channel();
        let peak_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));

        #[cfg(target_os = "macos")]
        {
            let startup_deadline = Instant::now() + FOOTPRINT_STARTUP_PROBE_TIMEOUT;
            let baseline_bytes = loop {
                if cancellation.is_cancelled() {
                    return Err(
                        "resource probe cancelled before Run; no nested callback was dispatched"
                            .into(),
                    );
                }
                if Instant::now() >= deadline {
                    return Err("execution timed out during resource probe before Run; no nested callback was dispatched".into());
                }
                let last_error = match macos_physical_footprint(pid) {
                    Ok(bytes) if bytes > 0 => break bytes,
                    Ok(_) => "macOS returned a zero physical-footprint sample".to_string(),
                    Err(error) => error,
                };
                if Instant::now() >= startup_deadline {
                    return Err(format!(
                        "physical-footprint capability unavailable before Run after bounded startup probe: {last_error}; no nested callback was dispatched"
                    ));
                }
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return Err("resource probe cancelled before Run; no nested callback was dispatched".into()),
                    _ = tokio::time::sleep_until(deadline) => return Err("execution timed out during resource probe before Run; no nested callback was dispatched".into()),
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
            };
            if baseline_bytes >= limit_bytes {
                return Err(format!(
                    "worker startup physical footprint already meets the observed threshold before Run: baseline={baseline_bytes} bytes, limit={limit_bytes} bytes; no nested callback was dispatched"
                ));
            }
            peak_bytes.store(baseline_bytes, Ordering::Release);
            let (stop_tx, mut stop_rx_task) = oneshot::channel();
            let monitor_peak = peak_bytes.clone();
            let task = tokio::spawn(async move {
                let mut interval = tokio::time::interval_at(
                    Instant::now() + FOOTPRINT_SAMPLE_INTERVAL,
                    FOOTPRINT_SAMPLE_INTERVAL,
                );
                loop {
                    tokio::select! {
                        biased;
                        _ = &mut stop_rx_task => break,
                        _ = interval.tick() => match macos_physical_footprint(pid) {
                            Ok(observed_bytes) if observed_bytes > 0 => {
                                monitor_peak.fetch_max(observed_bytes, Ordering::AcqRel);
                                if observed_bytes >= limit_bytes {
                                    let _ = event_tx.send(WorkerFootprintStop::ThresholdExceeded { observed_bytes });
                                    break;
                                }
                            }
                            Ok(_) => {
                                let _ = event_tx.send(WorkerFootprintStop::MonitorFailed {
                                    message: "macOS returned a zero physical-footprint sample".into(),
                                    observed_bytes: monitor_peak.load(Ordering::Acquire),
                                });
                                break;
                            }
                            Err(message) => {
                                let _ = event_tx.send(WorkerFootprintStop::MonitorFailed {
                                    message,
                                    observed_bytes: monitor_peak.load(Ordering::Acquire),
                                });
                                break;
                            }
                        }
                    }
                }
            });
            return Ok(Self {
                stop_rx,
                stop_tx: Some(stop_tx),
                unavailable_event_tx: None,
                task: Some(task),
                baseline_bytes: Some(baseline_bytes),
                peak_bytes,
                limit_bytes,
                capability: "macos_phys_footprint_observed_kill_only",
                monitor_note: None,
            });
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = (pid, cancellation, deadline);
            Ok(Self {
                stop_rx,
                stop_tx: None,
                unavailable_event_tx: Some(event_tx),
                task: None,
                baseline_bytes: None,
                peak_bytes,
                limit_bytes,
                capability: "unavailable_on_this_platform",
                monitor_note: None,
            })
        }
    }

    async fn finish(mut self) -> WorkerFootprintReceipt {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        if let Some(task) = self.task.as_mut() {
            match timeout(Duration::from_millis(200), &mut *task).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::debug!("Code Mode resource monitor task ended: {error}"),
                Err(_) => {
                    task.abort();
                    let _ = task.await;
                    tracing::warn!(
                        "Code Mode resource monitor task did not stop within 200ms; aborted"
                    );
                }
            }
        }
        self.task.take();
        self.unavailable_event_tx.take();
        let peak = self
            .baseline_bytes
            .map(|_| self.peak_bytes.load(Ordering::Acquire));
        WorkerFootprintReceipt {
            capability: self.capability,
            baseline_bytes: self.baseline_bytes,
            peak_bytes: peak,
            limit_bytes: self.baseline_bytes.map(|_| self.limit_bytes),
            sample_interval_ms: FOOTPRINT_SAMPLE_INTERVAL.as_millis() as u64,
            monitor_note: self.monitor_note.take(),
        }
    }

    fn note_successful_child_exit_before_sample(&mut self, message: String) {
        self.monitor_note = Some(format!(
            "worker exited successfully before the next footprint sample; final-sample status unknown: {message}"
        ));
    }
}

impl Drop for WorkerFootprintMonitor {
    fn drop(&mut self) {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_physical_footprint(pid: u32) -> Result<u64, String> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(format!("invalid child PID for resource sampling: {pid}"));
    }
    // Matches Apple's public `rusage_info_v4` layout and libproc sample usage.
    // The syscall writes the V4 payload into the supplied buffer.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let status = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V4,
            (&mut info as *mut libc::rusage_info_v4).cast(),
        )
    };
    if status != 0 {
        return Err(format!(
            "proc_pid_rusage(RUSAGE_INFO_V4) failed for worker pid {pid}: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(info.ri_phys_footprint)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WorkerProgram {
    Typescript,
    Bash,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WorkerFrame {
    Run {
        program: WorkerProgram,
        code: String,
        callbacks: Vec<CallbackConfig>,
        disclosure: ToolDisclosure,
    },
    Invoke {
        id: u64,
        callback_id: String,
        args: Option<Value>,
    },
    CallbackResult {
        id: u64,
        result: Option<Value>,
        error: Option<String>,
    },
    Complete {
        markdown: String,
    },
    Failed {
        error: String,
    },
}

type PendingCallbacks = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// Execute one script in a fresh child process. `callbacks` are the same
/// guarded callback closures used by in-process Code Mode; only the V8 work is
/// moved to the child.
pub async fn execute(
    code: String,
    callback_configs: Vec<CallbackConfig>,
    disclosure: ToolDisclosure,
    callbacks: HashMap<String, CallbackFn>,
    nested_dispatches: Arc<AtomicUsize>,
    cancellation: CancellationToken,
    callback_cancellation: CancellationToken,
) -> Result<String, String> {
    execute_program(
        WorkerProgram::Typescript,
        code,
        callback_configs,
        disclosure,
        callbacks,
        nested_dispatches,
        cancellation,
        Some(callback_cancellation),
    )
    .await
}

/// Execute virtual Bash in the same killable child used for TypeScript. The
/// callback catalog initializes the SDK filesystem; Bash itself has no RPC
/// callbacks, so the callback map and dispatch count are empty.
pub async fn execute_bash(
    command: String,
    callback_configs: Vec<CallbackConfig>,
    disclosure: ToolDisclosure,
    cancellation: CancellationToken,
) -> Result<String, String> {
    execute_program(
        WorkerProgram::Bash,
        command,
        callback_configs,
        disclosure,
        HashMap::new(),
        Arc::new(AtomicUsize::new(0)),
        cancellation,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_program(
    program: WorkerProgram,
    code: String,
    callback_configs: Vec<CallbackConfig>,
    disclosure: ToolDisclosure,
    callbacks: HashMap<String, CallbackFn>,
    nested_dispatches: Arc<AtomicUsize>,
    cancellation: CancellationToken,
    callback_cancellation: Option<CancellationToken>,
) -> Result<String, String> {
    #[cfg(test)]
    let (command, _pid_marker, _ready_marker, protocol_on_stderr) = {
        let (command, pid_marker, ready_marker) = tests::test_child_command();
        (command, pid_marker, ready_marker, true)
    };
    #[cfg(not(test))]
    let executable = std::env::current_exe()
        .map_err(|e| format!("Could not locate a worker-capable Permagent executable: {e}"))?;
    #[cfg(not(test))]
    let mut command = Command::new(executable);
    #[cfg(not(test))]
    command.arg(WORKER_ARG);
    #[cfg(not(test))]
    let protocol_on_stderr = false;
    execute_with_command(
        program,
        code,
        callback_configs,
        disclosure,
        callbacks,
        nested_dispatches,
        cancellation,
        callback_cancellation,
        command,
        protocol_on_stderr,
        EXECUTION_TIMEOUT,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_with_command(
    program: WorkerProgram,
    code: String,
    callback_configs: Vec<CallbackConfig>,
    disclosure: ToolDisclosure,
    callbacks: HashMap<String, CallbackFn>,
    nested_dispatches: Arc<AtomicUsize>,
    cancellation: CancellationToken,
    callback_cancellation: Option<CancellationToken>,
    command: Command,
    protocol_on_stderr: bool,
    execution_timeout: Duration,
) -> Result<String, String> {
    execute_with_command_and_footprint_limit(
        program,
        code,
        callback_configs,
        disclosure,
        callbacks,
        nested_dispatches,
        cancellation,
        callback_cancellation,
        command,
        protocol_on_stderr,
        execution_timeout,
        WORKER_FOOTPRINT_LIMIT_BYTES,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_with_command_and_footprint_limit(
    program: WorkerProgram,
    code: String,
    callback_configs: Vec<CallbackConfig>,
    disclosure: ToolDisclosure,
    callbacks: HashMap<String, CallbackFn>,
    nested_dispatches: Arc<AtomicUsize>,
    cancellation: CancellationToken,
    callback_cancellation: Option<CancellationToken>,
    mut command: Command,
    protocol_on_stderr: bool,
    execution_timeout: Duration,
    footprint_limit_bytes: u64,
) -> Result<String, String> {
    if code.len() > MAX_CODE_BYTES {
        return Err(format!("Code Mode script exceeds {MAX_CODE_BYTES} bytes"));
    }
    if callback_configs.len() > 512 {
        return Err("Code Mode callback catalog exceeds 512 entries".into());
    }
    let deadline = Instant::now() + execution_timeout;
    command
        .kill_on_drop(true)
        .stdin(std::process::Stdio::piped())
        .stdout(if protocol_on_stderr {
            std::process::Stdio::null()
        } else {
            std::process::Stdio::piped()
        })
        .stderr(if protocol_on_stderr {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        });
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not start killable Code Mode worker: {e}"))?;
    // Install cancellation guards immediately after spawn so startup sampling
    // cancellation/drop cannot leave an unowned worker behind.
    let execution_token = cancellation.child_token();
    let _cancel_on_drop = CancelOnDrop(execution_token.clone());
    let _cancel_callback_scope_on_drop = callback_cancellation.clone().map(CancelOnDrop);
    let worker_pid = child
        .id()
        .ok_or_else(|| "Code Mode worker PID unavailable".to_string())?;
    let mut footprint_monitor = match WorkerFootprintMonitor::start(
        worker_pid,
        footprint_limit_bytes,
        &execution_token,
        deadline,
    )
    .await
    {
        Ok(monitor) => monitor,
        Err(error) => {
            let cleanup = terminate_and_reap(&mut child).await;
            return Err(format!("{error}; {cleanup}"));
        }
    };
    let mut stdin = child.stdin.take().ok_or("worker stdin unavailable")?;
    let protocol_pipe: Box<dyn AsyncRead + Unpin + Send> = if protocol_on_stderr {
        Box::new(child.stderr.take().ok_or("worker stderr unavailable")?)
    } else {
        Box::new(child.stdout.take().ok_or("worker stdout unavailable")?)
    };

    let run_frame = WorkerFrame::Run {
        program,
        code,
        callbacks: callback_configs,
        disclosure,
    };
    if let Err(error) = bounded_write(&mut stdin, &run_frame, &execution_token, deadline).await {
        execution_token.cancel();
        let cleanup = terminate_and_reap(&mut child).await;
        footprint_monitor.finish().await.emit();
        return Err(format!(
            "Code Mode {error}; {cleanup} (no nested callback was dispatched)"
        ));
    }

    // A dedicated reader owns the BufReader across awaits. Cancelling the parent
    // loop therefore cannot discard a partially read frame.
    let (frame_tx, mut frame_rx) =
        mpsc::channel::<Result<Option<Vec<u8>>, String>>(MAX_CALLBACKS + 2);
    let mut protocol = BufReader::new(protocol_pipe);
    let reader_task = tokio::spawn(async move {
        loop {
            let frame = read_frame(&mut protocol).await;
            let done = matches!(frame, Ok(None) | Err(_));
            if frame_tx.send(frame).await.is_err() || done {
                break;
            }
        }
    });
    let mut reader_task = AbortOnDrop::new(reader_task);
    let mut callback_tasks = JoinSet::new();
    let mut seen_callback_ids = HashSet::new();
    let mut known_callback_outcomes = 0usize;
    let mut resource_monitor_active = true;

    let result = loop {
        tokio::select! {
            biased;
            _ = execution_token.cancelled() => break Err("cancelled".to_string()),
            _ = tokio::time::sleep_until(deadline) => break Err("timed out".to_string()),
            resource_stop = &mut footprint_monitor.stop_rx, if resource_monitor_active => {
                let stop = resource_stop.unwrap_or_else(|_| WorkerFootprintStop::MonitorFailed {
                    message: "resource monitor stopped unexpectedly".into(),
                    observed_bytes: footprint_monitor.peak_bytes.load(Ordering::Acquire),
                });
                match &stop {
                    WorkerFootprintStop::ThresholdExceeded { .. } => {
                        break Err(stop.describe(footprint_monitor.baseline_bytes, footprint_limit_bytes));
                    }
                    WorkerFootprintStop::MonitorFailed { message, .. } => {
                        // proc_pid_rusage supports live processes and zombies,
                        // but the process may already have exited between its
                        // final protocol write and this sample. Treat only a
                        // confirmed successful exit as a benign sampling race;
                        // a live/failed child still fails closed.
                        match child.try_wait() {
                            Ok(Some(status)) if status.success() => {
                                resource_monitor_active = false;
                                footprint_monitor.note_successful_child_exit_before_sample(message.clone());
                                continue;
                            }
                            _ => break Err(stop.describe(footprint_monitor.baseline_bytes, footprint_limit_bytes)),
                        }
                    }
                }
            }
            joined = callback_tasks.join_next(), if !callback_tasks.is_empty() => {
                let (id, frame) = match joined {
                    Some(Ok(v)) => v,
                    Some(Err(e)) => break Err(format!("callback task failed: {e}")),
                    None => continue,
                };
                let _ = id;
                if callback_effect_known(&frame) { known_callback_outcomes += 1; }
                if let Err(error) = bounded_write(&mut stdin, &frame, &execution_token, deadline).await {
                    break Err(error);
                }
            }
            incoming = frame_rx.recv() => {
                let Some(incoming) = incoming else { break Err("worker protocol reader stopped".into()); };
                let line = match incoming {
                    Ok(Some(line)) => line,
                    Ok(None) => break Err("Code Mode worker closed its protocol without a result".into()),
                    Err(error) => break Err(error),
                };
                let frame: WorkerFrame = match serde_json::from_slice(&line) {
                    Ok(frame) => frame,
                    Err(error) => break Err(format!("Invalid Code Mode worker frame: {error}")),
                };
                match frame {
                    WorkerFrame::Invoke { id, callback_id, args } => {
                        if seen_callback_ids.contains(&id) {
                            break Err("Worker reused a callback request id".into());
                        }
                        if seen_callback_ids.len() >= MAX_CALLBACKS {
                            break Err("Code Mode callback limit exceeded".into());
                        }
                        seen_callback_ids.insert(id);
                        let Some(callback) = callbacks.get(&callback_id).cloned() else {
                            break Err(format!("Worker requested an unregistered callback: {callback_id}"));
                        };
                        let token = execution_token.clone();
                        callback_tasks.spawn(async move {
                            let frame = tokio::select! {
                                biased;
                                _ = token.cancelled() => WorkerFrame::CallbackResult { id, result: None, error: Some("parent execution cancelled".into()) },
                                value = callback(args) => match value {
                                    Ok(result) => WorkerFrame::CallbackResult { id, result: Some(result), error: None },
                                    Err(error) => WorkerFrame::CallbackResult { id, result: None, error: Some(error) },
                                }
                            };
                            (id, frame)
                        });
                    }
                    WorkerFrame::Complete { markdown } if callback_tasks.is_empty() => break Ok(markdown),
                    WorkerFrame::Complete { .. } => break Err("worker completed while nested callbacks were still pending".into()),
                    WorkerFrame::Failed { error } => break Err(format!("worker failed: {error}")),
                    WorkerFrame::Run { .. } | WorkerFrame::CallbackResult { .. } => break Err("unexpected worker protocol frame".into()),
                }
            }
        }
    };

    // The child uses a Tokio stdin reader backed by a blocking thread. EOF
    // releases that thread after it has sent its terminal frame.
    drop(stdin);
    reader_task.abort_and_join().await;
    let child_cleanup = if result.is_err() {
        execution_token.cancel();
        if let Some(callback_cancellation) = &callback_cancellation {
            // This is the per-execution token shared with guarded nested calls,
            // not the caller's session token. Signal it before child/callback
            // cleanup so nested work observes timeout/cancellation immediately.
            callback_cancellation.cancel();
        }
        callback_tasks.abort_all();
        // Stop the V8 isolate before waiting for callback futures. A callback
        // may be in synchronous work that Tokio cannot preempt.
        Some(terminate_and_reap(&mut child).await)
    } else {
        None
    };
    let footprint_receipt = footprint_monitor.finish().await;
    footprint_receipt.emit();
    let (drained_callback_outcomes, callback_cleanup_timed_out) =
        drain_callback_tasks(&mut callback_tasks, CALLBACK_CLEANUP_TIMEOUT).await;
    known_callback_outcomes += drained_callback_outcomes;
    let markdown = match result {
        Ok(markdown) => markdown,
        Err(error) => {
            execution_token.cancel();
            let cleanup = child_cleanup.expect("failed execution reaps the worker first");
            let unknown_dispatches = nested_dispatches
                .load(Ordering::Acquire)
                .saturating_sub(known_callback_outcomes);
            let side_effects = if unknown_dispatches > 0 {
                format!(
                    "{unknown_dispatches} dispatched callback(s) may have incomplete/unknown effects"
                )
            } else if known_callback_outcomes > 0 {
                format!(
                    "{known_callback_outcomes} callback(s) returned known outcomes; inspect their receipts for completed effects"
                )
            } else {
                "no nested callback was dispatched".into()
            };
            let callback_cleanup = if callback_cleanup_timed_out {
                "; callback cleanup exceeded its bound; remaining callback work and effects are unknown (synchronous callback work cannot be forcibly stopped)"
            } else {
                ""
            };
            return Err(format!(
                "Code Mode {error}; {cleanup} ({side_effects}){callback_cleanup}"
            ));
        }
    };

    let status = match timeout(REAP_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            let cleanup = terminate_and_reap(&mut child).await;
            return Err(format!(
                "Failed waiting for Code Mode worker: {error}; {cleanup}"
            ));
        }
        Err(_) => {
            let cleanup = terminate_and_reap(&mut child).await;
            return Err(format!(
                "Code Mode worker did not exit after completion; {cleanup}"
            ));
        }
    };
    if !status.success() {
        return Err(format!("Code Mode worker exited with {status}"));
    }
    Ok(markdown)
}

async fn drain_callback_tasks(
    callback_tasks: &mut JoinSet<(u64, WorkerFrame)>,
    cleanup_timeout: Duration,
) -> (usize, bool) {
    let mut known_outcomes = 0;
    let drain = async {
        while let Some(joined) = callback_tasks.join_next().await {
            if let Ok((_, frame)) = joined {
                if callback_effect_known(&frame) {
                    known_outcomes += 1;
                }
            }
        }
    };
    match timeout(cleanup_timeout, drain).await {
        Ok(()) => (known_outcomes, false),
        Err(_) => (known_outcomes, true),
    }
}

async fn bounded_write<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &WorkerFrame,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<(), String> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err("cancelled while writing worker protocol".into()),
        _ = tokio::time::sleep_until(deadline) => Err("timed out while writing worker protocol".into()),
        result = write_frame(writer, frame) => result,
    }
}

fn callback_effect_known(frame: &WorkerFrame) -> bool {
    match frame {
        WorkerFrame::CallbackResult {
            result: Some(value),
            error: None,
            ..
        } => matches!(
            value.get("status").and_then(Value::as_str),
            Some("completed" | "blocked")
        ),
        _ => false,
    }
}

/// Hidden CLI/server entrypoint. The worker protocol uses stdin/stdout only;
/// logs are disabled by the caller so stdout remains a framed channel.
pub async fn run_worker_stdio() -> Result<(), String> {
    run_worker(
        tokio::io::BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

async fn run_worker<R, W>(mut reader: R, writer: W) -> Result<(), String>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let first = read_frame(&mut reader)
        .await?
        .ok_or("missing Code Mode worker request")?;
    let request: WorkerFrame =
        serde_json::from_slice(&first).map_err(|e| format!("invalid worker request: {e}"))?;
    let WorkerFrame::Run {
        program,
        code,
        callbacks,
        disclosure,
    } = request
    else {
        return Err("first worker frame must be Run".into());
    };
    if code.len() > MAX_CODE_BYTES || callbacks.len() > 512 {
        return Err("worker request exceeds input bounds".into());
    }

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<WorkerFrame>(MAX_CALLBACKS + 2);
    let writer_task = tokio::spawn(async move {
        let mut writer = writer;
        while let Some(frame) = outbound_rx.recv().await {
            write_frame(&mut writer, &frame).await?;
        }
        Ok::<(), String>(())
    });
    let pending: PendingCallbacks = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));
    let registry = PctxRegistry::default();
    let code_mode = CodeMode::default()
        .with_callbacks(&callbacks)
        .map_err(|e| format!("invalid Code Mode callback catalog: {e}"))?;
    for cfg in code_mode.callbacks() {
        let pending = pending.clone();
        let outbound = outbound_tx.clone();
        let next_id = next_id.clone();
        let callback_id = cfg.id();
        let proxy: CallbackFn = Arc::new(move |args| {
            let pending = pending.clone();
            let outbound = outbound.clone();
            let callback_id = callback_id.clone();
            let id = next_id.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                let (tx, rx) = oneshot::channel();
                pending.lock().await.insert(id, tx);
                outbound
                    .send(WorkerFrame::Invoke {
                        id,
                        callback_id,
                        args,
                    })
                    .await
                    .map_err(|_| "parent callback channel closed".to_string())?;
                rx.await
                    .map_err(|_| "parent callback response lost".to_string())?
            })
        });
        registry
            .add_callback(&cfg.id(), proxy)
            .map_err(|e| format!("failed registering worker callback: {e}"))?;
    }

    let execution_result = {
        let execute = async {
            #[cfg(test)]
            if let Some(path) = std::env::var_os("PERMAGENT_CODE_MODE_WORKER_READY_FILE") {
                std::fs::write(path, "ready").map_err(|e| e.to_string())?;
            }
            match program {
                WorkerProgram::Typescript => {
                    code_mode
                        .execute_typescript(&code, disclosure, Some(registry))
                        .await
                }
                WorkerProgram::Bash => code_mode.execute_bash(&code).await,
            }
            .map_err(|e| e.to_string())
            .and_then(|output| {
                let markdown = output.markdown();
                if output.success {
                    Ok(markdown)
                } else {
                    Err(markdown)
                }
            })
        };
        tokio::pin!(execute);
        loop {
            tokio::select! {
                result = &mut execute => break result,
                line = read_frame(&mut reader) => {
                    let Some(line) = line? else { break Err("parent disconnected".to_string()); };
                    let frame: WorkerFrame = serde_json::from_slice(&line)
                        .map_err(|e| format!("invalid callback response: {e}"))?;
                    match frame {
                        WorkerFrame::CallbackResult { id, result, error } => {
                            if let Some(tx) = pending.lock().await.remove(&id) {
                                let response = match (result, error) {
                                    (Some(value), None) => Ok(value),
                                    (_, Some(error)) => Err(error),
                                    _ => Err("malformed callback result".into()),
                                };
                                let _ = tx.send(response);
                            }
                        }
                        _ => return Err("unexpected parent protocol frame".into()),
                    }
                }
            }
        }
    };
    let frame = match execution_result {
        Ok(markdown) => WorkerFrame::Complete { markdown },
        Err(error) => WorkerFrame::Failed {
            error: error.to_string(),
        },
    };
    outbound_tx
        .send(frame)
        .await
        .map_err(|_| "worker output channel closed")?;
    drop(outbound_tx);
    writer_task
        .await
        .map_err(|e| format!("worker output task failed: {e}"))??;
    Ok(())
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &WorkerFrame,
) -> Result<(), String> {
    let mut encoded = BoundedFrameBuffer::default();
    if let Err(error) = serde_json::to_writer(&mut encoded, frame) {
        if error.io_error_kind() == Some(std::io::ErrorKind::WriteZero) {
            return Err("Code Mode protocol frame exceeds size limit".into());
        }
        return Err(error.to_string());
    }
    writer
        .write_all(&encoded.bytes)
        .await
        .map_err(|e| e.to_string())?;
    writer.write_all(b"\n").await.map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())
}

#[derive(Default)]
struct BoundedFrameBuffer {
    bytes: Vec<u8>,
}

impl Write for BoundedFrameBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > MAX_FRAME_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "protocol frame exceeds size limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn read_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(|e| e.to_string())?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Ok(Some(line))
            };
        }
        let take = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |i| i + 1);
        if line.len().saturating_add(take) > MAX_FRAME_BYTES + 1 {
            return Err("Code Mode protocol frame exceeds size limit".into());
        }
        let done = available.get(take - 1) == Some(&b'\n');
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if done {
            break;
        }
    }
    if line.len() > MAX_FRAME_BYTES + 1 {
        return Err("Code Mode protocol frame exceeds size limit".into());
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.len() > MAX_FRAME_BYTES {
        return Err("Code Mode protocol frame exceeds size limit".into());
    }
    Ok(Some(line))
}

async fn terminate_and_reap(child: &mut Child) -> String {
    let kill = child.start_kill();
    match timeout(REAP_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => format!("worker reaped after termination (status {status})"),
        Ok(Err(error)) => format!(
            "worker reaping failed: {error}; kill request: {}",
            result_label(kill)
        ),
        Err(_) => format!(
            "worker reaping timed out; kill request: {}",
            result_label(kill)
        ),
    }
}

fn result_label(result: std::io::Result<()>) -> String {
    match result {
        Ok(()) => "sent".into(),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => "already exited".into(),
        Err(error) => format!("failed ({error})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn callback_config() -> CallbackConfig {
        CallbackConfig {
            name: "echo".into(),
            namespace: Some("test".into()),
            description: Some("Return the provided value".into()),
            input_schema: Some(json!({
                "type": "object",
                "properties": { "value": { "type": "string" } },
                "required": ["value"]
            })),
            output_schema: Some(json!({ "type": "string" })),
        }
    }

    pub(super) fn test_child_command() -> (Command, tempfile::NamedTempFile, tempfile::NamedTempFile)
    {
        let executable = std::env::current_exe().expect("test executable");
        let pid_marker = tempfile::NamedTempFile::new().expect("worker PID marker");
        let ready_marker = tempfile::NamedTempFile::new().expect("worker ready marker");
        let mut command = Command::new(executable);
        command
            .args([
                "--ignored",
                "--exact",
                "agents::platform_extensions::code_mode_worker::tests::worker_process_entry",
                "--nocapture",
            ])
            .env("PERMAGENT_CODE_MODE_WORKER_TEST", "1")
            .env("PERMAGENT_CODE_MODE_WORKER_PID_FILE", pid_marker.path())
            .env("PERMAGENT_CODE_MODE_WORKER_READY_FILE", ready_marker.path());
        (command, pid_marker, ready_marker)
    }

    async fn wait_for_worker_pid(path: &std::path::Path) -> u32 {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Ok(contents) = std::fs::read_to_string(path) {
                    if let Ok(pid) = contents.trim().parse::<u32>() {
                        return pid;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker test process did not publish its PID")
    }

    async fn assert_worker_process_exited(pid: u32) {
        #[cfg(unix)]
        tokio::time::timeout(Duration::from_secs(3), async move {
            loop {
                // `kill(pid, 0)` reports ESRCH only after the process has been
                // reaped, which keeps timeout tests from passing on mere abort.
                let status = unsafe { libc::kill(pid as libc::pid_t, 0) };
                if status != 0 {
                    let error = std::io::Error::last_os_error();
                    assert_eq!(
                        error.raw_os_error(),
                        Some(libc::ESRCH),
                        "process lookup failed for a reason other than process exit: {error}"
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker child is still alive or unreaped");

        #[cfg(not(unix))]
        let _ = pid;
    }

    async fn run_test_worker(
        code: &str,
        callbacks: HashMap<String, CallbackFn>,
        nested_dispatches: Arc<AtomicUsize>,
        cancel: CancellationToken,
        limit: Duration,
    ) -> Result<String, String> {
        run_test_worker_with_footprint_limit(
            code,
            callbacks,
            nested_dispatches,
            cancel,
            limit,
            WORKER_FOOTPRINT_LIMIT_BYTES,
        )
        .await
    }

    async fn run_test_worker_with_footprint_limit(
        code: &str,
        callbacks: HashMap<String, CallbackFn>,
        nested_dispatches: Arc<AtomicUsize>,
        cancel: CancellationToken,
        limit: Duration,
        footprint_limit_bytes: u64,
    ) -> Result<String, String> {
        let (command, pid_marker, ready_marker) = test_child_command();
        let result = execute_with_command_and_footprint_limit(
            WorkerProgram::Typescript,
            code.to_string(),
            vec![callback_config()],
            ToolDisclosure::Catalog,
            callbacks,
            nested_dispatches,
            cancel,
            None,
            command,
            true,
            limit,
            footprint_limit_bytes,
        )
        .await;
        let pid = wait_for_worker_pid(pid_marker.path()).await;
        assert!(
            std::fs::read_to_string(ready_marker.path()).is_ok(),
            "worker never reached CodeMode execution"
        );
        assert_worker_process_exited(pid).await;
        result
    }

    async fn run_test_bash(command: &str, limit: Duration) -> Result<String, String> {
        let (worker_command, pid_marker, ready_marker) = test_child_command();
        let result = execute_with_command(
            WorkerProgram::Bash,
            command.to_string(),
            vec![callback_config()],
            ToolDisclosure::Catalog,
            HashMap::new(),
            Arc::new(AtomicUsize::new(0)),
            CancellationToken::new(),
            None,
            worker_command,
            true,
            limit,
        )
        .await;
        let pid = wait_for_worker_pid(pid_marker.path()).await;
        assert!(
            std::fs::read_to_string(ready_marker.path()).is_ok(),
            "worker never reached CodeMode execution"
        );
        assert_worker_process_exited(pid).await;
        result
    }

    #[tokio::test]
    async fn worker_executes_virtual_bash_in_killable_process() {
        let output = run_test_bash("echo worker-bash-ok", Duration::from_secs(10))
            .await
            .expect("virtual Bash should finish");
        assert!(output.contains("worker-bash-ok"));
    }

    #[tokio::test]
    async fn worker_completion_and_failure_do_not_cancel_callers_token() {
        let caller_token = CancellationToken::new();
        let output = run_test_worker(
            "async function run() { return 'ok'; }",
            HashMap::new(),
            Arc::new(AtomicUsize::new(0)),
            caller_token.clone(),
            Duration::from_secs(10),
        )
        .await
        .expect("script should finish");
        assert!(output.contains("ok"));
        assert!(!caller_token.is_cancelled());

        let error = run_test_worker(
            "async function run() { const = ; }",
            HashMap::new(),
            Arc::new(AtomicUsize::new(0)),
            caller_token.clone(),
            Duration::from_secs(10),
        )
        .await
        .expect_err("invalid script should fail");
        assert!(error.contains("worker failed"));
        assert!(!caller_token.is_cancelled());
    }

    #[tokio::test]
    async fn worker_reports_typescript_execution_failure_as_error() {
        let error = run_test_worker(
            "async function run() { const = ; }",
            HashMap::new(),
            Arc::new(AtomicUsize::new(0)),
            CancellationToken::new(),
            Duration::from_secs(10),
        )
        .await
        .unwrap_err();
        assert!(error.contains("worker failed"));
        assert!(error.contains("no nested callback was dispatched"));
    }

    #[tokio::test]
    async fn worker_reports_virtual_bash_nonzero_exit_as_error() {
        let error = run_test_bash("exit 7", Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(error.contains("worker failed"));
        assert!(error.contains("Code Executed Successfully: false"));
        assert!(error.contains("no nested callback was dispatched"));
    }

    #[tokio::test]
    async fn oversized_protocol_frame_is_rejected_before_pipe_write() {
        let frame = WorkerFrame::Complete {
            markdown: "x".repeat(MAX_FRAME_BYTES),
        };
        let mut pipe = Vec::new();
        let error = write_frame(&mut pipe, &frame).await.unwrap_err();
        assert!(error.contains("size limit"));
        assert!(pipe.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn callback_cleanup_has_a_bound_for_blocking_callback_work() {
        let mut tasks = JoinSet::new();
        let callback_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let callback_started_in_task = callback_started.clone();
        tasks.spawn(async move {
            callback_started_in_task.store(true, Ordering::Release);
            // Simulate a callback that has entered non-yielding synchronous
            // work. Aborting the Tokio task cannot stop this poll in progress.
            std::thread::sleep(Duration::from_millis(300));
            (
                1,
                WorkerFrame::CallbackResult {
                    id: 1,
                    result: Some(json!({"status":"completed"})),
                    error: None,
                },
            )
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while !callback_started.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("blocking callback did not start");
        let started = Instant::now();
        tasks.abort_all();
        let (known_outcomes, timed_out) =
            drain_callback_tasks(&mut tasks, Duration::from_millis(20)).await;
        assert!(timed_out, "cleanup should stop waiting at its bound");
        assert_eq!(known_outcomes, 0);
        assert!(started.elapsed() < Duration::from_millis(200));
        drop(tasks); // Remaining callback work is aborted when the set is dropped.
    }

    #[tokio::test]
    async fn virtual_bash_loop_is_stopped_by_interpreter_command_limit() {
        let error = run_test_bash("while true; do :; done", Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(error.contains("too many commands executed"));
        assert!(error.contains("worker reaped"));
        assert!(error.contains("no nested callback was dispatched"));
    }

    #[tokio::test]
    async fn worker_executes_code_and_guarded_callback_over_ipc() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let observed_dispatches = dispatches.clone();
        let callback: CallbackFn = Arc::new(move |args| {
            let observed = observed.clone();
            let observed_dispatches = observed_dispatches.clone();
            Box::pin(async move {
                observed_dispatches.fetch_add(1, Ordering::SeqCst);
                observed.fetch_add(1, Ordering::SeqCst);
                let value = args
                    .and_then(|v| v.get("value").cloned())
                    .unwrap_or(Value::Null);
                Ok(value)
            })
        });
        let callbacks = HashMap::from([("test__echo".into(), callback)]);
        let output = run_test_worker(
            "async function run() { return await Test.echo({ value: 'ok' }); }",
            callbacks,
            dispatches,
            CancellationToken::new(),
            Duration::from_secs(10),
        )
        .await
        .expect("worker should finish");
        assert!(output.contains("ok"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn worker_timeout_kills_cpu_loop_after_callback_and_reports_reaped_child() {
        let ready = Arc::new(AtomicUsize::new(0));
        let observed_ready = ready.clone();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let observed_dispatches = dispatches.clone();
        let callback: CallbackFn = Arc::new(move |_| {
            let observed_ready = observed_ready.clone();
            let observed_dispatches = observed_dispatches.clone();
            Box::pin(async move {
                observed_dispatches.fetch_add(1, Ordering::SeqCst);
                observed_ready.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({"status":"completed"}))
            })
        });
        let output = run_test_worker(
            "async function run() { await Test.echo({ value: 'ready' }); while (true) {} }",
            HashMap::from([("test__echo".into(), callback)]),
            dispatches,
            CancellationToken::new(),
            Duration::from_secs(10),
        )
        .await
        .unwrap_err();
        assert!(output.contains("timed out"));
        assert!(output.contains("worker reaped"));
        assert_eq!(ready.load(Ordering::SeqCst), 1);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::serial(code_mode_resource)]
    async fn observed_footprint_threshold_kills_and_reaps_worker_without_killing_parent() {
        let callback_calls = Arc::new(AtomicUsize::new(0));
        let entered_marker = Arc::new(AtomicUsize::new(0));
        let observed_calls = callback_calls.clone();
        let observed_entered = entered_marker.clone();
        let callback: CallbackFn = Arc::new(move |args| {
            let observed_calls = observed_calls.clone();
            let observed_entered = observed_entered.clone();
            Box::pin(async move {
                observed_calls.fetch_add(1, Ordering::SeqCst);
                if args
                    .as_ref()
                    .and_then(|value| value.get("value"))
                    .and_then(Value::as_str)
                    == Some("entered")
                {
                    observed_entered.store(1, Ordering::SeqCst);
                }
                Ok(serde_json::json!({"status":"entered allocation fixture"}))
            })
        });
        let parent_pid = std::process::id();
        // The script touches and retains at most 240 MiB in 16 MiB batches.
        // One initial callback marks entry and each of 15 batches yields through
        // the supported host callback path (16 callbacks total). This bounds
        // allocation growth between monitor opportunities without depending
        // on ambient JS timers.
        let code = r#"
            async function run() {
              await Test.echo({ value: "entered" });
              const retained = [];
              for (let i = 0; i < 15; i++) {
                const chunk = new Uint8Array(16 * 1024 * 1024);
                for (let offset = 0; offset < chunk.length; offset += 4096) chunk[offset] = 1;
                retained.push(chunk);
                await Test.echo({ value: "allocation batch " + i });
              }
              return "script reached bounded allocation stop instead of memory monitor";
            }
        "#;
        let error = run_test_worker_with_footprint_limit(
            code,
            HashMap::from([("test__echo".into(), callback)]),
            Arc::new(AtomicUsize::new(0)),
            CancellationToken::new(),
            Duration::from_secs(15),
            TEST_WORKER_FOOTPRINT_LIMIT_BYTES,
        )
        .await
        .expect_err("bounded retained allocation should cross the observed footprint threshold");

        assert!(
            error.contains("observed physical-footprint threshold reached"),
            "{error}"
        );
        assert!(error.contains("not a hard ceiling"), "{error}");
        assert!(error.contains("worker reaped"), "{error}");
        assert!(
            !error.contains("before Run"),
            "startup capability failure is not a passing memory test: {error}"
        );
        assert_eq!(
            entered_marker.load(Ordering::SeqCst),
            1,
            "the first callback must prove entry before allocation"
        );
        assert!(
            callback_calls.load(Ordering::SeqCst) <= MAX_CALLBACKS,
            "fixture must respect the callback cap"
        );
        assert_eq!(
            unsafe { libc::kill(parent_pid as libc::pid_t, 0) },
            0,
            "worker cleanup must leave the parent process alive"
        );
    }

    #[tokio::test]
    async fn delayed_two_callback_script_completes_without_cancellation() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let callback: CallbackFn = Arc::new(move |_| {
            let observed = observed.clone();
            Box::pin(async move {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({"status":"completed"}))
            })
        });
        let caller_token = CancellationToken::new();
        let output = run_test_worker(
            "async function run() { await Test.echo({ value: 'first' }); await new Promise((r) => setTimeout(r, 100)); return await Test.echo({ value: 'second' }); }",
            HashMap::from([("test__echo".into(), callback)]),
            Arc::new(AtomicUsize::new(0)),
            caller_token.clone(),
            Duration::from_secs(10),
        )
        .await
        .expect("both callback calls should complete");
        assert!(output.contains("completed"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(!caller_token.is_cancelled());
    }

    #[tokio::test]
    async fn cancellation_kills_worker_before_delayed_callback_dispatch() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let observed_dispatches = dispatches.clone();
        let callback: CallbackFn = Arc::new(move |_| {
            let observed = observed.clone();
            let observed_dispatches = observed_dispatches.clone();
            Box::pin(async move {
                observed_dispatches.fetch_add(1, Ordering::SeqCst);
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({"status":"completed"}))
            })
        });
        let callbacks = HashMap::from([("test__echo".into(), callback)]);
        let cancel = CancellationToken::new();
        let child_cancel = cancel.clone();
        let running = tokio::spawn(async move {
            run_test_worker(
                "async function run() { await Test.echo({ value: 'ready' }); await new Promise((r) => setTimeout(r, 1000)); return await Test.echo({ value: 'late' }); }",
                callbacks,
                dispatches,
                child_cancel,
                Duration::from_secs(10),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(15), async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("ready callback was not dispatched");
        cancel.cancel();
        let error = running.await.unwrap().unwrap_err();
        assert!(error.contains("cancelled"));
        assert!(error.contains("worker reaped"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dropping_execution_future_cancels_callbacks_and_kills_worker() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let observed_dispatches = dispatches.clone();
        let callback: CallbackFn = Arc::new(move |_| {
            let observed = observed.clone();
            let observed_dispatches = observed_dispatches.clone();
            Box::pin(async move {
                observed_dispatches.fetch_add(1, Ordering::SeqCst);
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({"status":"completed"}))
            })
        });
        let callbacks = HashMap::from([("test__echo".into(), callback)]);
        let (command, pid_marker, _ready_marker) = test_child_command();
        let running = tokio::spawn(execute_with_command(
            WorkerProgram::Typescript,
            "async function run() { await Test.echo({ value: 'ready' }); await new Promise((r) => setTimeout(r, 1000)); return await Test.echo({ value: 'late' }); }".to_string(),
            vec![callback_config()],
            ToolDisclosure::Catalog,
            callbacks,
            dispatches,
            CancellationToken::new(),
            None,
            command,
            true,
            Duration::from_secs(10),
        ));
        let pid = wait_for_worker_pid(pid_marker.path()).await;
        tokio::time::timeout(Duration::from_secs(15), async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("ready callback was not dispatched");
        running.abort();
        let _ = running.await;
        assert_worker_process_exited(pid).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn timeout_with_dispatched_callback_reports_effects_unknown() {
        let dispatches = Arc::new(AtomicUsize::new(0));
        let observed_dispatches = dispatches.clone();
        let callback: CallbackFn = Arc::new(move |_| {
            let observed_dispatches = observed_dispatches.clone();
            Box::pin(async move {
                observed_dispatches.fetch_add(1, Ordering::SeqCst);
                std::future::pending::<Result<Value, String>>().await
            })
        });
        let callbacks = HashMap::from([("test__echo".into(), callback)]);
        let error = run_test_worker(
            "async function run() { return await Test.echo({ value: 'effect' }); }",
            callbacks,
            dispatches.clone(),
            CancellationToken::new(),
            Duration::from_secs(10),
        )
        .await
        .unwrap_err();
        assert!(error.contains("timed out"));
        assert!(error.contains("worker reaped"));
        assert!(error.contains("unknown effects"));
        assert_eq!(dispatches.load(Ordering::SeqCst), 1);
    }

    #[test]
    #[ignore = "spawned by worker subprocess tests"]
    fn worker_process_entry() {
        if std::env::var_os("PERMAGENT_CODE_MODE_WORKER_TEST").is_none() {
            return;
        }
        if let Some(path) = std::env::var_os("PERMAGENT_CODE_MODE_WORKER_PID_FILE") {
            std::fs::write(path, std::process::id().to_string())
                .expect("write worker process marker");
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("worker test runtime");
        let result = runtime.block_on(run_worker(
            BufReader::new(tokio::io::stdin()),
            tokio::io::stderr(),
        ));
        if result.is_err() {
            std::process::exit(70);
        }
    }
}
