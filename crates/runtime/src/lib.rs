//! AgentLink 目标端任务与终端运行时：
//! - 预定义动作注册表与参数白名单（B02）
//! - 进程组隔离、超时、取消、目标端脱敏与 8 MiB 输出上限（B03）
//! - 受能力与传输门控的 PTY 终端（B04）

pub mod actions;
pub mod interactive_pty;
pub mod local_terminal_probe;
mod log_safety;
pub mod pty;
pub use interactive_pty::{
    InteractivePty, TerminalConfig, TerminalExitWatch, TerminalRead, MAX_TERMINAL_INPUT,
    MAX_TERMINAL_READ,
};
pub mod runner;

pub use actions::{ActionDefinition, ActionRegistry};
pub use pty::{ensure_pty_allowed, PtySession};
pub use runner::{ExecutionConfig, ExecutionResult, ProcessRunner, DEFAULT_OUTPUT_CAP_BYTES};

pub use log_safety::redact_sensitive_output;

#[cfg(any(windows, test))]
mod conpty_wire;
#[cfg(windows)]
mod windows_terminal;
#[cfg(windows)]
pub use windows_terminal::run_windows_conpty_helper;
