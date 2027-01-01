//! 交互式 PTY 终端封装（B04）：
//! - 仅在支持实时推送的 WSS 传输且显式授予 `Capability::FullTerminal` 时允许启动
//! - HTTPS 轮询模式下返回 `CapabilityUnavailable`（退出码 10）
//! - 支持 UTF-8 中文输入输出、窗口尺寸调整（resize）及撤销/断开时的进程清理

use agentlink_domain::{Capability, DomainError, ErrorCode};
use agentlink_transport::TransportCapabilities;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::collections::BTreeSet;
use std::io::{Read, Write};

/// 强制校验传输通道与会话能力是否允许打开交互终端。
pub fn ensure_pty_allowed(
    transport_caps: TransportCapabilities,
    granted_capabilities: &BTreeSet<Capability>,
) -> Result<(), DomainError> {
    if !transport_caps.supports_pty
        || !transport_caps.supports_realtime_push
        || transport_caps.mode != agentlink_transport::TransportMode::Wss
    {
        return Err(DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "interactive PTY is unavailable over HTTPS polling; use approved non-interactive actions instead",
        ));
    }
    if !granted_capabilities.contains(&Capability::FullTerminal) {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "FullTerminal capability was not granted for this session",
        ));
    }
    Ok(())
}

pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    reader: Box<dyn Read + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}

impl PtySession {
    /// 启动交互式 PTY 子进程。
    pub fn spawn(
        program: &str,
        args: &[String],
        cols: u16,
        rows: u16,
    ) -> Result<Self, DomainError> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed to open native PTY"))?;

        let mut cmd = CommandBuilder::new(program);
        for arg in args {
            cmd.arg(arg);
        }
        cmd.env("LANG", "en_US.UTF-8");
        cmd.env("LC_ALL", "en_US.UTF-8");

        let child = pair.slave.spawn_command(cmd).map_err(|_| {
            DomainError::new(
                ErrorCode::RemoteExecutionFailed,
                "failed to spawn command in PTY",
            )
        })?;
        drop(pair.slave);

        let reader = pair.master.try_clone_reader().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "failed to clone PTY reader")
        })?;
        let writer = pair.master.take_writer().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "failed to acquire PTY writer")
        })?;

        Ok(Self {
            master: pair.master,
            writer,
            reader,
            child,
        })
    }

    pub fn write_input(&mut self, data: &[u8]) -> Result<(), DomainError> {
        self.writer
            .write_all(data)
            .and_then(|()| self.writer.flush())
            .map_err(|_| DomainError::new(ErrorCode::NetworkFailure, "failed writing to PTY"))
    }

    pub fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, DomainError> {
        self.reader
            .read(buf)
            .map_err(|_| DomainError::new(ErrorCode::NetworkFailure, "failed reading from PTY"))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), DomainError> {
        self.master
            .resize(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed resizing PTY"))
    }

    /// 撤销/断开时立即终止 PTY 子进程并回收。
    pub fn terminate(&mut self) -> Result<(), DomainError> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(())
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
