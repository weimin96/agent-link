//! Bounded native Unix PTY / contained Windows ConPTY bridge. Raw terminal data is ephemeral and
//! may contain credentials; it is never written to the task log or audit.
use agentlink_domain::{DomainError, ErrorCode, TerminalState};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};
#[cfg(unix)]
use std::{
    io::{ErrorKind, Read, Write},
    time::{Duration, Instant},
};
pub const MAX_TERMINAL_INPUT: usize = 8 * 1024;
pub const MAX_TERMINAL_READ: usize = 24 * 1024;
const INPUT_CAPACITY: usize = 32 * 1024;
#[cfg(any(unix, windows))]
const OUTPUT_CAPACITY: usize = 256 * 1024;
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalConfig {
    pub program: PathBuf,
    pub cwd: PathBuf,
}
impl TerminalConfig {
    /// Selected by the target owner only. The remote request contains no
    /// program, arguments, environment or directory.
    pub fn for_project(root: &Path) -> Result<Self, DomainError> {
        if !cfg!(any(unix, windows)) {
            return Err(unavailable("remote PTY platform cleanup is not verified"));
        }
        let cwd = root
            .canonicalize()
            .map_err(|_| invalid("terminal project directory unavailable"))?;
        if !cwd.is_dir() {
            return Err(invalid("terminal project directory invalid"));
        }
        #[cfg(unix)]
        let program = owner_login_shell()?;
        #[cfg(windows)]
        let program = crate::windows_terminal::fixed_shell()?;
        #[cfg(not(any(unix, windows)))]
        let program = PathBuf::new();
        if !program.is_file() {
            return Err(unavailable("target local shell unavailable"));
        }
        Ok(Self { program, cwd })
    }
}
/// Use the OS account database, not process-environment SHELL (which can be
/// stale or injected by a launch environment). An empty shell uses the POSIX
/// default; an explicitly unusable/disabled shell is not bypassed.
#[cfg(unix)]
fn owner_login_shell() -> Result<PathBuf, DomainError> {
    use nix::unistd::{geteuid, User};
    let owner = User::from_uid(geteuid())
        .map_err(|_| unavailable("cannot resolve target account shell"))?
        .ok_or_else(|| unavailable("target account is unavailable"))?;
    let program = if owner.shell.as_os_str().is_empty() {
        PathBuf::from("/bin/sh")
    } else {
        owner.shell
    };
    validate_local_shell(&program)?;
    Ok(program)
}

#[cfg(unix)]
fn validate_local_shell(program: &Path) -> Result<(), DomainError> {
    use std::os::unix::fs::MetadataExt;
    if !program.is_absolute()
        || program
            .file_name()
            .is_some_and(|name| name == "nologin" || name == "false")
    {
        return Err(unavailable("target account shell unavailable"));
    }
    let owner = nix::unistd::geteuid().as_raw();
    let meta =
        std::fs::metadata(program).map_err(|_| unavailable("target account shell unavailable"))?;
    if !meta.is_file()
        || meta.mode() & 0o111 == 0
        || meta.mode() & 0o022 != 0
        || (meta.uid() != owner && meta.uid() != 0)
    {
        return Err(unavailable(
            "target shell must be a trusted local executable",
        ));
    }
    Ok(())
}

fn invalid(message: &str) -> DomainError {
    DomainError::invalid_argument(message)
}
fn unavailable(message: &str) -> DomainError {
    DomainError::new(ErrorCode::CapabilityUnavailable, message)
}
fn uncertain(message: &str) -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, message)
}
#[cfg(any(unix, windows))]
fn dimensions(cols: u16, rows: u16) -> Result<(), DomainError> {
    if !(1..=500).contains(&cols) || !(1..=200).contains(&rows) {
        return Err(invalid("terminal dimensions exceed bounds"));
    }
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRead {
    pub start_offset: u64,
    pub next_offset: u64,
    pub produced_offset: u64,
    pub gap: bool,
    pub data: Vec<u8>,
    pub state: TerminalState,
    pub exit_code: Option<u32>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputPhase {
    Open,
    Finishing,
    Closed,
}
pub struct InteractivePty {
    input_phase: InputPhase,
    #[cfg(windows)]
    windows: crate::windows_terminal::WindowsTerminal,
    #[cfg(unix)]
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    #[cfg(unix)]
    reader: Option<Box<dyn Read + Send>>,
    #[cfg(unix)]
    writer: Option<Box<dyn Write + Send>>,
    #[cfg(unix)]
    child: Option<Box<dyn portable_pty::Child + Send + Sync>>,
    #[cfg(unix)]
    session_pid: nix::unistd::Pid,
    #[cfg(unix)]
    reaped_at: Option<Instant>,
    input: VecDeque<u8>,
    output: VecDeque<u8>,
    first_offset: u64,
    produced_offset: u64,
    state: TerminalState,
    exit_code: Option<u32>,
}
impl InteractivePty {
    #[cfg(unix)]
    pub fn spawn(config: &TerminalConfig, cols: u16, rows: u16) -> Result<Self, DomainError> {
        use nix::fcntl::{fcntl, FcntlArg, OFlag};
        use nix::unistd::{getpgid, getpgrp, getsid, Pid};
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        dimensions(cols, rows)?;
        if !config.program.is_absolute()
            || !config.cwd.is_absolute()
            || !config.cwd.is_dir()
            || config.cwd.canonicalize().ok().as_ref() != Some(&config.cwd)
        {
            return Err(invalid("target local terminal config invalid"));
        }
        // Revalidate the exact target-local executable before invoking it. The
        // requesting peer cannot choose a shell program, arguments or profile.
        validate_local_shell(&config.program)?;
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|_| unavailable("native PTY unavailable"))?;
        let fd = pair
            .master
            .as_raw_fd()
            .ok_or_else(|| unavailable("nonblocking native PTY unavailable"))?;
        let flags = fcntl(fd, FcntlArg::F_GETFL)
            .map_err(|_| unavailable("cannot inspect native PTY flags"))?;
        fcntl(
            fd,
            FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
        )
        .map_err(|_| unavailable("cannot make native PTY nonblocking"))?;
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|_| unavailable("PTY reader unavailable"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|_| unavailable("PTY writer unavailable"))?;
        let mut command = CommandBuilder::new(&config.program);
        command.cwd(&config.cwd);
        // Avoid inheriting process credentials or arbitrary injected startup
        // variables. A full user shell is nevertheless not a sandbox.
        command.env_clear();
        for key in ["HOME", "USER", "LOGNAME", "PATH", "TMPDIR", "LANG"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        // A real interactive TTY gives the owner's selected shell its normal
        // interactive startup semantics and existing aliases. Inherit only
        // the local launch HOME (independent profiles/test HOME remain isolated),
        // replace stale SHELL with the verified selected executable, and do not
        // add arbitrary startup scripts or credentials.
        command.env("SHELL", &config.program);
        command.env("TERM", "xterm-256color");
        let mut child = pair.slave.spawn_command(command).map_err(|_| {
            DomainError::new(
                ErrorCode::RemoteExecutionFailed,
                "cannot spawn target terminal",
            )
        })?;
        drop(pair.slave);
        let pid = child
            .process_id()
            .and_then(|p| i32::try_from(p).ok())
            .filter(|p| *p > 1)
            .map(Pid::from_raw);
        let Some(pid) = pid.filter(|pid| {
            *pid != getpgrp()
                && getpgid(Some(*pid)).ok() == Some(*pid)
                && getsid(Some(*pid)).ok() == Some(*pid)
        }) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(unavailable(
                "terminal child is not an isolated process group/session",
            ));
        };
        Ok(Self {
            master: Some(pair.master),
            reader: Some(reader),
            writer: Some(writer),
            child: Some(child),
            session_pid: pid,
            reaped_at: None,
            input_phase: InputPhase::Open,
            input: VecDeque::new(),
            output: VecDeque::new(),
            first_offset: 0,
            produced_offset: 0,
            state: TerminalState::Running,
            exit_code: None,
        })
    }
    #[cfg(windows)]
    pub fn spawn(config: &TerminalConfig, cols: u16, rows: u16) -> Result<Self, DomainError> {
        dimensions(cols, rows)?;
        Ok(Self {
            windows: crate::windows_terminal::WindowsTerminal::spawn(config, cols, rows)?,
            input_phase: InputPhase::Open,
            input: VecDeque::new(),
            output: VecDeque::new(),
            first_offset: 0,
            produced_offset: 0,
            state: TerminalState::Running,
            exit_code: None,
        })
    }
    #[cfg(not(any(unix, windows)))]
    pub fn spawn(_config: &TerminalConfig, _cols: u16, _rows: u16) -> Result<Self, DomainError> {
        Err(unavailable("remote PTY platform cleanup is not verified"))
    }
    pub fn state(&self) -> TerminalState {
        self.state
    }
    pub fn exit_code(&self) -> Option<u32> {
        self.exit_code
    }
    #[cfg(any(unix, windows))]
    fn append(&mut self, bytes: &[u8]) -> Result<(), DomainError> {
        self.produced_offset = self
            .produced_offset
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| uncertain("terminal output cursor exhausted"))?;
        self.output.extend(bytes);
        while self.output.len() > OUTPUT_CAPACITY {
            let _ = self.output.pop_front();
            self.first_offset += 1;
        }
        Ok(())
    }
    /// Runs a strictly bounded number of nonblocking I/O operations.
    #[cfg(unix)]
    pub fn pump(&mut self) -> Result<(), DomainError> {
        if self.state != TerminalState::Running {
            return Ok(());
        }
        let mut buf = [0u8; 8192];
        let mut eof = false;
        for _ in 0..8 {
            let Some(reader) = self.reader.as_mut() else {
                eof = true;
                break;
            };
            match reader.read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => self.append(&buf[..n])?,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.raw_os_error() == Some(nix::libc::EIO) => {
                    eof = true;
                    break;
                }
                Err(_) => {
                    self.close();
                    return Err(uncertain("native terminal read failed"));
                }
            }
        }
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.exit_code = Some(status.exit_code());
                    // The leader is reaped; retain final bytes until the PTY
                    // reaches EOF. Never signal a reused PID.
                    self.child.take();
                    self.reaped_at = Some(Instant::now());
                    self.input.clear();
                    self.input_phase = InputPhase::Closed;
                    self.writer.take();
                }
                Ok(None) => {}
                Err(_) => {
                    self.close();
                    return Err(uncertain("native terminal process state unavailable"));
                }
            }
        }
        // PTY EOF and the child exit receipt can arrive in either order.
        // Once EOF is known, never issue another write to the dead slave.
        if eof {
            self.input_phase = InputPhase::Closed;
            self.writer.take();
            self.input.clear();
        }
        for _ in 0..4 {
            if self.input.is_empty() {
                break;
            }
            let data = self.input.make_contiguous();
            let Some(writer) = self.writer.as_mut() else {
                break;
            };
            match writer.write(&data[..data.len().min(MAX_TERMINAL_INPUT)]) {
                Ok(n) if n > 0 => {
                    self.input.drain(..n);
                }
                Ok(_) => break,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.close();
                    return Err(uncertain("native terminal input delivery unconfirmed"));
                }
            }
        }
        // portable-pty's writer owns the platform EOF mechanism. Closing
        // it only after the accepted queue drains never replays a user byte.
        // Keep the master and output reader alive until EOF *and* exit.
        if self.input_phase == InputPhase::Finishing && self.input.is_empty() {
            self.writer.take();
            self.input_phase = InputPhase::Closed;
        }
        if !eof
            && self
                .reaped_at
                .is_some_and(|t| t.elapsed() > Duration::from_secs(1))
        {
            self.reader.take();
            self.master.take();
            self.state = TerminalState::CleanupUnknown;
        }
        if eof {
            self.reader.take();
            if self.child.is_none() {
                self.master.take();
                self.state = TerminalState::Exited;
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    pub fn pump(&mut self) -> Result<(), DomainError> {
        if self.state != TerminalState::Running {
            return Ok(());
        }
        let result = self.windows.drain(self.produced_offset);
        let (start, data, exit) = match result {
            Ok(v) => v,
            Err(error) => {
                self.close();
                return Err(error);
            }
        };
        if start > self.produced_offset {
            self.output.clear();
            self.first_offset = start;
            self.produced_offset = start;
        }
        self.append(&data)?;
        if let Some(exit_code) = exit {
            self.exit_code = Some(exit_code);
            self.input_phase = InputPhase::Closed;
            self.input.clear();
            self.state = TerminalState::Exited;
            return Ok(());
        }
        for _ in 0..4 {
            if self.input.is_empty() {
                break;
            }
            let bytes = self.input.make_contiguous();
            let size = bytes.len().min(MAX_TERMINAL_INPUT);
            match self.windows.send(&bytes[..size]) {
                Ok(true) => {
                    self.input.drain(..size);
                }
                Ok(false) => break,
                Err(error) => {
                    self.close();
                    return Err(error);
                }
            }
        }
        if self.input_phase == InputPhase::Finishing
            && self.input.is_empty()
            && self.windows.end_input()?
        {
            self.input_phase = InputPhase::Closed;
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    pub fn pump(&mut self) -> Result<(), DomainError> {
        Err(unavailable("remote PTY unavailable"))
    }
    /// An idempotent input half-close, not a terminal close. If the shell
    /// already exited, the caller still owns its bounded final-output cursor.
    pub fn end_input(&mut self) -> Result<(), DomainError> {
        self.pump()?;
        if matches!(
            self.state,
            TerminalState::CleanupUnknown | TerminalState::Closed
        ) {
            return Err(uncertain("terminal input-end receipt unavailable"));
        }
        if self.input_phase == InputPhase::Open {
            self.input_phase = InputPhase::Finishing;
        }
        Ok(())
    }
    /// All or none for local queue acceptance; this is not a command-success
    /// acknowledgement, and the process can exit before it consumes the queue.
    pub fn enqueue(&mut self, bytes: &[u8]) -> Result<usize, DomainError> {
        if bytes.is_empty() || bytes.len() > MAX_TERMINAL_INPUT {
            return Err(invalid("terminal input chunk exceeds bounds"));
        }
        self.pump()?;
        if self.state != TerminalState::Running || self.input_phase != InputPhase::Open {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "terminal is not running",
            ));
        }
        #[cfg(unix)]
        if self.child.is_none() {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "terminal process exited",
            ));
        }
        if self.input.len().saturating_add(bytes.len()) > INPUT_CAPACITY {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "terminal input queue is full; retry only unaccepted bytes",
            ));
        }
        self.input.extend(bytes);
        Ok(bytes.len())
    }
    pub fn read(&mut self, cursor: u64, limit: usize) -> Result<TerminalRead, DomainError> {
        if limit == 0 || limit > MAX_TERMINAL_READ {
            return Err(invalid("terminal read limit exceeds bounds"));
        }
        self.pump()?;
        if cursor > self.produced_offset {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "terminal cursor exceeds produced bytes",
            ));
        }
        let start_offset = cursor.max(self.first_offset);
        let start = usize::try_from(start_offset - self.first_offset)
            .map_err(|_| uncertain("terminal cursor unavailable"))?;
        let data: Vec<u8> = self
            .output
            .iter()
            .skip(start)
            .take(limit)
            .copied()
            .collect();
        Ok(TerminalRead {
            start_offset,
            next_offset: start_offset + data.len() as u64,
            produced_offset: self.produced_offset,
            gap: cursor < self.first_offset,
            data,
            state: self.state,
            exit_code: self.exit_code,
        })
    }
    #[cfg(unix)]
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), DomainError> {
        dimensions(cols, rows)?;
        self.pump()?;
        if self.state != TerminalState::Running || self.child.is_none() {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "terminal is not running",
            ));
        }
        self.master
            .as_ref()
            .ok_or_else(|| uncertain("terminal master unavailable"))?
            .resize(portable_pty::PtySize {
                cols,
                rows,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|_| uncertain("terminal resize unconfirmed"))
    }
    #[cfg(windows)]
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), DomainError> {
        dimensions(cols, rows)?;
        self.pump()?;
        if self.state != TerminalState::Running {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "terminal is not running",
            ));
        }
        self.windows.resize(cols, rows)
    }
    #[cfg(not(any(unix, windows)))]
    pub fn resize(&mut self, _cols: u16, _rows: u16) -> Result<(), DomainError> {
        Err(unavailable("remote PTY unavailable"))
    }
    /// Immediate local stop: signal only the verified isolated shell group and
    /// its currently foreground group belonging to the same session, close
    /// every master handle, and bound reaping. Arbitrary detached descendants
    /// cannot be promised a sandbox boundary.
    #[cfg(unix)]
    pub fn close(&mut self) -> TerminalState {
        use nix::sys::signal::{killpg, Signal};
        use nix::unistd::{getpgid, getpgrp, getsid, Pid};
        if matches!(
            self.state,
            TerminalState::Closed | TerminalState::CleanupUnknown
        ) {
            return self.state;
        }
        let mut signals_ok = self.child.is_some() || self.state == TerminalState::Exited;
        if let Some(child) = self.child.as_mut() {
            // Keep the unreaped leader handle alive while confirming group identity.
            let pid = self.session_pid;
            let verified = pid != getpgrp()
                && getpgid(Some(pid)).ok() == Some(pid)
                && getsid(Some(pid)).ok() == Some(pid);
            if verified {
                let foreground = self
                    .master
                    .as_ref()
                    .and_then(|m| m.process_group_leader())
                    .filter(|p| *p > 1)
                    .map(Pid::from_raw);
                if let Some(fg) = foreground.filter(|fg| {
                    *fg != pid && *fg != getpgrp() && getsid(Some(*fg)).ok() == Some(pid)
                }) {
                    if let Err(err) = killpg(fg, Signal::SIGKILL) {
                        if err != nix::errno::Errno::ESRCH {
                            signals_ok = false;
                        }
                    }
                }
                if let Err(err) = killpg(pid, Signal::SIGKILL) {
                    if err != nix::errno::Errno::ESRCH {
                        signals_ok = false;
                    }
                }
            } else {
                // Direct child handle cannot signal an unrelated process group.
                signals_ok = false;
                let _ = child.kill();
            }
        }
        self.reader.take();
        self.writer.take();
        self.master.take();
        self.input.clear();
        self.output.clear();
        self.first_offset = self.produced_offset;
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut reaped = false;
            while Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        self.exit_code = Some(status.exit_code());
                        reaped = true;
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                    Err(_) => break,
                }
            }
            if !reaped {
                let _ = child.kill();
                // Reap asynchronously so the host RPC never waits indefinitely.
                let _ = std::thread::Builder::new()
                    .name("agentlink-pty-reaper".into())
                    .spawn(move || {
                        let _ = child.wait();
                    });
                signals_ok = false;
            }
        }
        self.state = if signals_ok {
            TerminalState::Closed
        } else {
            TerminalState::CleanupUnknown
        };
        self.state
    }
    #[cfg(windows)]
    pub fn close(&mut self) -> TerminalState {
        if matches!(
            self.state,
            TerminalState::Closed | TerminalState::CleanupUnknown
        ) {
            return self.state;
        }
        let confirmed = self.windows.close();
        self.input.clear();
        self.output.clear();
        self.first_offset = self.produced_offset;
        self.state = if confirmed {
            TerminalState::Closed
        } else {
            TerminalState::CleanupUnknown
        };
        self.state
    }
    #[cfg(not(any(unix, windows)))]
    pub fn close(&mut self) -> TerminalState {
        self.state = TerminalState::CleanupUnknown;
        self.state
    }
}
impl Drop for InteractivePty {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
