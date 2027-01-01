//! 任务进程执行器（B03）：
//! - Unix 独立进程组 + SIGTERM/SIGKILL；Windows 暂停创建后加入 Job Object，取消/Drop 清理进程树
//! - 独立排空 stdout/stderr 管道 + 有界输出上限（默认 8 MiB），超限显式记录截断范围
//! - 目标端输出脱敏（隐藏常见密钥/令牌模式）
//! - 与 TargetStore 状态机和取消信号联动

use agentlink_domain::{DomainError, ErrorCode, TaskId, TaskState};
use agentlink_storage::{TargetStore, TaskRecord};
use chrono::Utc;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

#[cfg(unix)]
mod unix_group;

#[cfg(windows)]
type RuntimeChild = Box<dyn process_wrap::tokio::ChildWrapper>;
#[cfg(not(windows))]
type RuntimeChild = tokio::process::Child;

#[cfg(windows)]
fn spawn_runtime_child(cmd: Command) -> std::io::Result<RuntimeChild> {
    use process_wrap::tokio::{CommandWrap, JobObject, KillOnDrop};
    // JobObject creates the process suspended, assigns it before any user
    // code can create descendants, then resumes it. Missing job ownership
    // fails the spawn; never fall back to an uncontained child.
    CommandWrap::from(cmd)
        .wrap(JobObject)
        .wrap(KillOnDrop)
        .spawn()
}
#[cfg(not(windows))]
fn spawn_runtime_child(mut cmd: Command) -> std::io::Result<RuntimeChild> {
    cmd.spawn()
}

#[cfg(windows)]
fn take_stdout(child: &mut RuntimeChild) -> Option<tokio::process::ChildStdout> {
    child.stdout().take()
}
#[cfg(not(windows))]
fn take_stdout(child: &mut RuntimeChild) -> Option<tokio::process::ChildStdout> {
    child.stdout.take()
}
#[cfg(windows)]
fn take_stderr(child: &mut RuntimeChild) -> Option<tokio::process::ChildStderr> {
    child.stderr().take()
}
#[cfg(not(windows))]
fn take_stderr(child: &mut RuntimeChild) -> Option<tokio::process::ChildStderr> {
    child.stderr.take()
}

/// 默认每任务输出缓存上限：8 MiB（产品计划第 5.3 节）。
pub const DEFAULT_OUTPUT_CAP_BYTES: usize = 8 * 1024 * 1024;
const PIPE_CHANNEL_CAPACITY: usize = 64;

#[derive(Debug, Clone)]
pub struct ExecutionConfig {
    pub timeout: Duration,
    pub cancel_grace: Duration,
    pub max_output_bytes: usize,
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(300),
            cancel_grace: Duration::from_secs(2),
            max_output_bytes: DEFAULT_OUTPUT_CAP_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionResult {
    pub task_id: TaskId,
    pub final_state: TaskState,
    pub exit_code: Option<i32>,
    pub output_bytes: usize,
    pub truncated: bool,
    pub dropped_bytes: usize,
    pub storage_error: Option<String>,
}

pub use crate::log_safety::redact_sensitive_output;
use crate::log_safety::{SanitizedBatch, StreamLogRedactor};

#[derive(Clone, Copy)]
enum PipeKind {
    Stdout,
    Stderr,
}
impl PipeKind {
    fn name(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
    fn index(self) -> usize {
        match self {
            Self::Stdout => 0,
            Self::Stderr => 1,
        }
    }
}
enum PipeEvent {
    Chunk(PipeKind, Vec<u8>),
    End(PipeKind, bool),
}

struct OutputCollector {
    store: Arc<TargetStore>,
    task_id: TaskId,
    cap: usize,
    stored: usize,
    dropped: usize,
    truncated: bool,
    storage_error: Option<String>,
}
impl OutputCollector {
    async fn append(&mut self, kind: PipeKind, batch: SanitizedBatch) {
        self.dropped = self.dropped.saturating_add(batch.omitted_bytes);
        self.truncated |= batch.omitted_bytes > 0;
        let keep = truncate_utf8(&batch.text, self.cap.saturating_sub(self.stored));
        let dropped = batch.text.len().saturating_sub(keep.len());
        self.dropped = self.dropped.saturating_add(dropped);
        self.truncated |= dropped > 0;
        if self.storage_error.is_some() {
            return;
        }
        let mut rest = keep;
        while !rest.is_empty() {
            // Limit individual durable event size. Splits occur after sanitization
            // and at complete UTF-8 boundaries, never on raw credentials.
            let chunk = truncate_utf8(rest, 2048);
            let store = self.store.clone();
            let task_id = self.task_id;
            let payload = chunk.to_owned();
            let offset = u64::try_from(self.stored).unwrap_or(0);
            let result = tokio::task::spawn_blocking(move || {
                store.append_event(task_id, kind.name(), offset, &payload, Utc::now())
            })
            .await;
            if !matches!(result, Ok(Ok(_))) {
                self.storage_error = Some("output persistence failed".to_owned());
                return;
            }
            self.stored = self.stored.saturating_add(chunk.len());
            rest = &rest[chunk.len()..];
        }
    }
    async fn finish(mut self) -> (usize, bool, usize, Option<String>) {
        if self.truncated && self.storage_error.is_none() {
            let marker = format!("truncated: kept={} dropped={}", self.stored, self.dropped);
            let store = self.store.clone();
            let offset = u64::try_from(self.stored).unwrap_or(0);
            let task_id = self.task_id;
            if !matches!(
                tokio::task::spawn_blocking(move || store.append_event(
                    task_id,
                    "output_truncated",
                    offset,
                    &marker,
                    Utc::now()
                ))
                .await,
                Ok(Ok(_))
            ) {
                self.storage_error = Some("output truncation receipt failed".to_owned());
            }
        }
        (
            self.stored,
            self.truncated,
            self.dropped,
            self.storage_error,
        )
    }
}

pub struct ProcessRunner {
    store: Arc<TargetStore>,
}

impl ProcessRunner {
    #[must_use]
    pub fn new(store: Arc<TargetStore>) -> Self {
        Self { store }
    }

    /// 执行已领取 `Running` 状态的任务，处理超时、取消、进程组回收与输出限额。
    #[allow(clippy::too_many_arguments)]
    pub async fn run_task(
        &self,
        task_id: TaskId,
        running_revision: i64,
        program: &str,
        args: &[String],
        working_dir: Option<&Path>,
        config: &ExecutionConfig,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<ExecutionResult, DomainError> {
        // Cancellation that predates launch must not create any child.
        if *cancel_rx.borrow() || cancel_rx.has_changed().is_err() {
            return finish_unstarted(self.store.clone(), task_id, running_revision).await;
        }
        // Bind the durable sanitization policy before launch; older raw logs
        // without this receipt are not eligible for remote disclosure.
        let receipt_store = self.store.clone();
        if !matches!(
            tokio::task::spawn_blocking(
                move || receipt_store.mark_remote_output_policy(task_id, Utc::now())
            )
            .await,
            Ok(Ok(_))
        ) {
            persist_transition(
                self.store.clone(),
                task_id,
                running_revision,
                TaskState::Failed,
                None,
            )
            .await?;
            return Err(DomainError::new(
                ErrorCode::RemoteExecutionFailed,
                "failed to establish output sanitization receipt",
            ));
        }
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = working_dir {
            cmd.current_dir(dir);
        }

        #[cfg(unix)]
        {
            // 将子进程放入独立进程组（safe API），确保取消/超时时清理整棵子进程树
            cmd.process_group(0);
        }

        // Persistence and command construction may have taken time; a revoke
        // during that interval must also be observed before local spawn.
        if *cancel_rx.borrow() || cancel_rx.has_changed().is_err() {
            return finish_unstarted(self.store.clone(), task_id, running_revision).await;
        }
        let mut child = match spawn_runtime_child(cmd) {
            Ok(child) => child,
            Err(_) => {
                // Do not report a known failure if even its terminal receipt is not durable.
                persist_transition(
                    self.store.clone(),
                    task_id,
                    running_revision,
                    TaskState::Failed,
                    None,
                )
                .await?;
                return Err(DomainError::new(
                    ErrorCode::RemoteExecutionFailed,
                    "failed to spawn approved program",
                ));
            }
        };

        let (chunk_tx, mut chunk_rx) = mpsc::channel::<PipeEvent>(PIPE_CHANNEL_CAPACITY);
        let stdout_task = take_stdout(&mut child)
            .map(|out| tokio::spawn(drain_pipe(PipeKind::Stdout, out, chunk_tx.clone())));
        let stderr_task = take_stderr(&mut child)
            .map(|err| tokio::spawn(drain_pipe(PipeKind::Stderr, err, chunk_tx.clone())));
        drop(chunk_tx);

        // 后台聚合输出（独立排空管道，避免慢消费或存储错误阻塞子进程）
        let store_for_out = Arc::clone(&self.store);
        let cap = config.max_output_bytes;
        let output_task = tokio::spawn(async move {
            let mut streams = [StreamLogRedactor::default(), StreamLogRedactor::default()];
            // The child has actually spawned, not merely been claimed.
            // No PID, command line, or content is recorded. Pipe readers run
            // independently while the receipt is persisted.
            let event_store = store_for_out.clone();
            let started_error = if matches!(
                tokio::task::spawn_blocking(move || event_store.append_event(
                    task_id,
                    "process_started",
                    0,
                    "spawn_confirmed",
                    Utc::now()
                ))
                .await,
                Ok(Ok(_))
            ) {
                None
            } else {
                Some("process start receipt unavailable".to_owned())
            };
            let mut collector = OutputCollector {
                store: store_for_out,
                task_id,
                cap,
                stored: 0,
                dropped: 0,
                truncated: false,
                storage_error: started_error,
            };
            while let Some(event) = chunk_rx.recv().await {
                let (kind, batch) = match event {
                    PipeEvent::Chunk(kind, bytes) => (kind, streams[kind.index()].feed(&bytes)),
                    PipeEvent::End(kind, true) => (kind, streams[kind.index()].finish()),
                    PipeEvent::End(kind, false) => (kind, streams[kind.index()].discard()),
                };
                collector.append(kind, batch).await;
            }
            // Aborted pipe tasks do not send a confirmed EOF. Never flush
            // fragments from an unconfirmed reader.
            for kind in [PipeKind::Stdout, PipeKind::Stderr] {
                collector
                    .append(kind, streams[kind.index()].discard())
                    .await;
            }
            collector.finish().await
        });

        let (exit_status, ending) = settle_execution(&mut child, &mut cancel_rx, config).await;
        // A child/descendant can leave a pipe open, and read/persist can fail.
        // These are incomplete receipts, not evidence of successful completion.
        let (stdout_ok, stderr_ok) =
            tokio::join!(finish_pipe(stdout_task), finish_pipe(stderr_task));
        let mut output_task = output_task;
        let (output_bytes, truncated, dropped_bytes, mut storage_error) =
            match tokio::time::timeout(Duration::from_secs(6), &mut output_task).await {
                Ok(Ok(result)) => result,
                _ => {
                    output_task.abort();
                    (
                        0,
                        false,
                        0,
                        Some("output collector did not settle".to_owned()),
                    )
                }
            };
        if (!stdout_ok || !stderr_ok) && storage_error.is_none() {
            storage_error = Some("output pipe receipt incomplete".to_owned());
        }

        let exit_code = exit_status.and_then(|s| s.code());
        let final_state = if exit_status.is_none() || storage_error.is_some() {
            TaskState::Unknown
        } else if matches!(ending, Ending::Cancelled) {
            TaskState::Cancelled
        } else if matches!(ending, Ending::Timeout) {
            TaskState::Failed
        } else if exit_code == Some(0) {
            TaskState::Succeeded
        } else {
            TaskState::Failed
        };
        if final_state == TaskState::Cancelled {
            let cancelling = persist_transition(
                self.store.clone(),
                task_id,
                running_revision,
                TaskState::Cancelling,
                None,
            )
            .await?;
            persist_transition(
                self.store.clone(),
                task_id,
                cancelling.revision,
                TaskState::Cancelled,
                exit_code,
            )
            .await?;
        } else {
            persist_transition(
                self.store.clone(),
                task_id,
                running_revision,
                final_state,
                exit_code,
            )
            .await?;
        }

        Ok(ExecutionResult {
            task_id,
            final_state,
            exit_code,
            output_bytes,
            truncated,
            dropped_bytes,
            storage_error,
        })
    }
}

async fn wait_for_cancel(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

async fn finish_unstarted(
    store: Arc<TargetStore>,
    task_id: TaskId,
    running_revision: i64,
) -> Result<ExecutionResult, DomainError> {
    let cancelling = persist_transition(
        store.clone(),
        task_id,
        running_revision,
        TaskState::Cancelling,
        None,
    )
    .await?;
    persist_transition(
        store,
        task_id,
        cancelling.revision,
        TaskState::Cancelled,
        None,
    )
    .await?;
    Ok(ExecutionResult {
        task_id,
        final_state: TaskState::Cancelled,
        exit_code: None,
        output_bytes: 0,
        truncated: false,
        dropped_bytes: 0,
        storage_error: None,
    })
}
async fn persist_transition(
    store: Arc<TargetStore>,
    task_id: TaskId,
    revision: i64,
    state: TaskState,
    code: Option<i32>,
) -> Result<TaskRecord, DomainError> {
    tokio::task::spawn_blocking(move || {
        store.transition_state(task_id, revision, state, code, Utc::now())
    })
    .await
    .map_err(|_| {
        DomainError::new(
            ErrorCode::StateUnknown,
            "terminal persistence worker failed",
        )
    })?
    .map_err(|_| {
        DomainError::new(
            ErrorCode::StateUnknown,
            "task state was not durably confirmed",
        )
    })
}

async fn finish_pipe(handle: Option<tokio::task::JoinHandle<bool>>) -> bool {
    let Some(mut handle) = handle else {
        return false;
    };
    match tokio::time::timeout(Duration::from_secs(5), &mut handle).await {
        Ok(Ok(receipt)) => receipt,
        _ => {
            handle.abort();
            false
        }
    }
}
async fn drain_pipe<R: AsyncRead + Unpin>(
    kind: PipeKind,
    mut reader: R,
    tx: mpsc::Sender<PipeEvent>,
) -> bool {
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => return tx.send(PipeEvent::End(kind, true)).await.is_ok(),
            Err(_) => {
                let _ = tx.send(PipeEvent::End(kind, false)).await;
                return false;
            }
            Ok(n) => {
                if tx
                    .send(PipeEvent::Chunk(kind, buf[..n].to_vec()))
                    .await
                    .is_err()
                {
                    return false;
                }
            }
        }
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[derive(Clone, Copy)]
enum Ending {
    Natural,
    Cancelled,
    Timeout,
}

#[cfg(unix)]
use unix_group::settle_execution;

#[cfg(windows)]
async fn settle_execution(
    child: &mut RuntimeChild,
    cancel: &mut watch::Receiver<bool>,
    config: &ExecutionConfig,
) -> (Option<std::process::ExitStatus>, Ending) {
    // The wrapped wait/try_wait only succeeds when the exact Job Object is empty.
    let ending = tokio::select! {
        biased;
        _ = wait_for_cancel(cancel) => Ending::Cancelled,
        () = tokio::time::sleep(config.timeout) => Ending::Timeout,
        status = child.wait() => return (status.ok(), Ending::Natural),
    };
    if let Ok(Some(status)) = child.try_wait() {
        return (Some(status), Ending::Natural);
    }
    (
        terminate_process_group(child, config.cancel_grace).await,
        ending,
    )
}

#[cfg(windows)]
async fn terminate_process_group(
    child: &mut RuntimeChild,
    grace: Duration,
) -> Option<std::process::ExitStatus> {
    // Windows has no equivalent safe group-wide SIGTERM for arbitrary GUI
    // and console descendants. Terminate the exact Job Object immediately.
    // Its wait confirms the leader AND all remaining job processes exited.
    if child.start_kill().is_err() {
        // Even if a process subsequently exits, its requested tree stop
        // was not confirmed; retain Unknown instead of fabricating cancellation.
        let _ = tokio::time::timeout(grace.max(Duration::from_secs(1)), child.wait()).await;
        return None;
    }
    tokio::time::timeout(grace.max(Duration::from_secs(1)), child.wait())
        .await
        .ok()
        .and_then(Result::ok)
}
