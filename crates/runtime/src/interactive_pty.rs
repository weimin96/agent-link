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
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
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

#[cfg(unix)]
const PTY_DATA_TOKEN: mio::Token = mio::Token(0);
#[cfg(unix)]
const PTY_WAKE_TOKEN: mio::Token = mio::Token(1);

/// Coalescing PTY activity signal. Payload lives in the bounded terminal ring,
/// so notifications carry no bytes and `changed()` is the only wait primitive.
pub struct TerminalExitWatch {
    #[cfg(unix)]
    inner: tokio::signal::unix::Signal,
}
impl TerminalExitWatch {
    pub fn new() -> Result<Self, DomainError> {
        #[cfg(unix)]
        {
            tokio::runtime::Handle::try_current()
                .map_err(|_| uncertain("terminal exit watch requires runtime"))?;
            let inner = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child())
                .map_err(|_| unavailable("terminal exit signal unavailable"))?;
            Ok(Self { inner })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {})
        }
    }
    pub async fn recv(&mut self) {
        #[cfg(unix)]
        {
            // Tokio's Signal::recv is cancel-safe and never returns None.
            let _ = self.inner.recv().await;
        }
        #[cfg(not(unix))]
        std::future::pending::<()>().await;
    }
}

#[cfg(unix)]
struct UnixOutputRing {
    output: VecDeque<u8>,
    first_offset: u64,
    produced_offset: u64,
    eof: bool,
    io_error: bool,
}
#[cfg(unix)]
impl UnixOutputRing {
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
}

/// Single blocking event-poll reader per Unix PTY. Master fd stays O_NONBLOCK
/// so nonblocking writes/resize/pump semantics stay unchanged. Drains until
/// WouldBlock each readiness edge into the bounded 256 KiB ring (no unbounded
/// channel queue and no busy loop when the producer floods).
#[cfg(unix)]
fn run_unix_pty_reader(
    mut poll: mio::Poll,
    mut reader: Box<dyn Read + Send>,
    ring: Arc<Mutex<UnixOutputRing>>,
    stop: Arc<AtomicBool>,
    wake: tokio::sync::watch::Sender<()>,
) {
    let mut events = mio::Events::with_capacity(16);
    let mut buf = [0u8; 8192];
    'outer: loop {
        match poll.poll(&mut events, None) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                if !stop.load(Ordering::Acquire) {
                    if let Ok(mut state) = ring.lock() {
                        state.io_error = true;
                    }
                    wake.send_replace(());
                }
                break;
            }
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        for event in events.iter() {
            if event.token() != PTY_DATA_TOKEN {
                continue;
            }
            let mut changed = false;
            let mut terminate = false;
            let mut drained = false;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        if let Ok(mut state) = ring.lock() {
                            state.eof = true;
                        }
                        changed = true;
                        terminate = true;
                        break;
                    }
                    Ok(n) => match ring.lock() {
                        Ok(mut state) => {
                            if state.append(&buf[..n]).is_err() {
                                state.io_error = true;
                                terminate = true;
                            }
                            changed = true;
                            if terminate {
                                break;
                            }
                        }
                        Err(_) => {
                            changed = true;
                            terminate = true;
                            break;
                        }
                    },
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        drained = true;
                        break;
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) if error.raw_os_error() == Some(nix::libc::EIO) => {
                        if let Ok(mut state) = ring.lock() {
                            state.eof = true;
                        }
                        changed = true;
                        terminate = true;
                        break;
                    }
                    Err(_) => {
                        if let Ok(mut state) = ring.lock() {
                            state.io_error = true;
                        }
                        changed = true;
                        terminate = true;
                        break;
                    }
                }
            }
            // All buffered bytes were already drained when read returned
            // WouldBlock, so a read-closed readiness can be completed now.
            if drained && !terminate && event.is_read_closed() {
                if let Ok(mut state) = ring.lock() {
                    state.eof = true;
                }
                changed = true;
                terminate = true;
            }
            if changed {
                wake.send_replace(());
            }
            if terminate || stop.load(Ordering::Acquire) {
                break 'outer;
            }
        }
    }
}

/// The existing owning-child fallback may itself reap an exited process.
/// Confirm only a real wait receipt; a successful signal alone is not proof.
#[cfg(unix)]
fn reap_closed_child(child: &mut dyn portable_pty::Child, grace: Duration) -> Option<u32> {
    let deadline = Instant::now().checked_add(grace)?;
    loop {
        // Always poll once at the deadline, even if scheduling overran the
        // final sleep. Never extend the original reap grace or authorization.
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.exit_code()),
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10).min(remaining));
            }
            // In particular, a lost child identity (ECHILD) does not authorize
            // another PID-based signal. The caller retains uncertain cleanup.
            Err(_) => return None,
        }
    }
    // portable-pty's existing Unix kill() fallback may wait/reap while sending
    // SIGHUP and escalating. Preserve its actual receipt if available.
    let _ = child.kill();
    child
        .try_wait()
        .ok()
        .flatten()
        .map(|status| status.exit_code())
}

pub struct InteractivePty {
    input_phase: InputPhase,
    #[cfg(windows)]
    windows: crate::windows_terminal::WindowsTerminal,
    activity_tx: tokio::sync::watch::Sender<()>,
    #[cfg(unix)]
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    #[cfg(unix)]
    reader_ring: Arc<Mutex<UnixOutputRing>>,
    #[cfg(unix)]
    reader_stop: Arc<AtomicBool>,
    #[cfg(unix)]
    reader_waker: Arc<mio::Waker>,
    #[cfg(unix)]
    child: Option<Box<dyn portable_pty::Child + Send + Sync>>,
    #[cfg(unix)]
    writer: Option<Box<dyn Write + Send>>,
    #[cfg(unix)]
    session_pid: nix::unistd::Pid,
    #[cfg(unix)]
    reaped_at: Option<tokio::time::Instant>,
    input: VecDeque<u8>,
    #[cfg(not(unix))]
    output: VecDeque<u8>,
    #[cfg(not(unix))]
    first_offset: u64,
    #[cfg(not(unix))]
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
        let poll =
            mio::Poll::new().map_err(|_| unavailable("native PTY event poll unavailable"))?;
        let reader_waker = Arc::new(
            mio::Waker::new(poll.registry(), PTY_WAKE_TOKEN)
                .map_err(|_| unavailable("native PTY wakeup unavailable"))?,
        );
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
            return Err(uncertain(
                "terminal child isolation and process group cleanup unconfirmed",
            ));
        };
        if poll
            .registry()
            .register(
                &mut mio::unix::SourceFd(&fd),
                PTY_DATA_TOKEN,
                mio::Interest::READABLE,
            )
            .is_err()
        {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err(uncertain(
                "PTY event registration failed; process group cleanup unconfirmed",
            ));
        }
        let reader_ring = Arc::new(Mutex::new(UnixOutputRing {
            output: VecDeque::new(),
            first_offset: 0,
            produced_offset: 0,
            eof: false,
            io_error: false,
        }));
        let (activity_tx, _) = tokio::sync::watch::channel(());
        let reader_stop = Arc::new(AtomicBool::new(false));
        if std::thread::Builder::new()
            .name("agentlink-pty-read".into())
            .spawn({
                let ring = reader_ring.clone();
                let stop = reader_stop.clone();
                let wake = activity_tx.clone();
                move || run_unix_pty_reader(poll, reader, ring, stop, wake)
            })
            .is_err()
        {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err(uncertain(
                "PTY reader unavailable; process group cleanup unconfirmed",
            ));
        }
        Ok(Self {
            master: Some(pair.master),
            reader_ring,
            reader_stop,
            reader_waker,
            child: Some(child),
            writer: Some(writer),
            session_pid: pid,
            reaped_at: None,
            activity_tx,
            input_phase: InputPhase::Open,
            input: VecDeque::new(),
            state: TerminalState::Running,
            exit_code: None,
        })
    }
    #[cfg(windows)]
    pub fn spawn(config: &TerminalConfig, cols: u16, rows: u16) -> Result<Self, DomainError> {
        dimensions(cols, rows)?;
        let (activity_tx, _) = tokio::sync::watch::channel(());
        Ok(Self {
            windows: crate::windows_terminal::WindowsTerminal::spawn(
                config,
                cols,
                rows,
                activity_tx.clone(),
            )?,
            activity_tx,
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
    pub fn activity(&self) -> tokio::sync::watch::Receiver<()> {
        self.activity_tx.subscribe()
    }
    pub fn next_deadline(&self) -> Option<tokio::time::Instant> {
        if self.state != TerminalState::Running {
            return None;
        }
        // READABLE activity is not a guarantee of input progress. A silent
        // child (or a full Windows helper pipe) may consume data without
        // emitting output. Retry only while accepted bytes or EOF are pending;
        // a quiescent terminal has no input timer. Keep platform cleanup
        // deadlines and the workspace owner/revocation select arms intact.
        let input_retry = (!self.input.is_empty() || self.input_phase == InputPhase::Finishing)
            .then(|| tokio::time::Instant::now() + std::time::Duration::from_millis(20));
        #[cfg(unix)]
        let platform = self
            .reaped_at
            .map(|at| at + Duration::from_secs(1) + Duration::from_millis(5));
        #[cfg(windows)]
        let platform = self.windows.next_deadline();
        #[cfg(not(any(unix, windows)))]
        let platform = None;
        [platform, input_retry].into_iter().flatten().min()
    }
    #[cfg(unix)]
    fn stop_reader(&self) {
        self.reader_stop.store(true, Ordering::Release);
        let _ = self.reader_waker.wake();
    }
    #[cfg(windows)]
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
        // The reader thread already drained bytes into the bounded ring and
        // notified activity. Pump only synchronizes process/input/reap state.
        let (eof, io_error) = {
            let ring = self
                .reader_ring
                .lock()
                .map_err(|_| uncertain("terminal output state unavailable"))?;
            (ring.eof, ring.io_error)
        };
        if io_error {
            self.close();
            return Err(uncertain("native terminal read failed"));
        }
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.exit_code = Some(status.exit_code());
                    // The leader is reaped; retain final bytes until the PTY
                    // reaches EOF. Never signal a reused PID.
                    self.child.take();
                    self.reaped_at = Some(tokio::time::Instant::now());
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
            self.stop_reader();
            self.master.take();
            self.state = TerminalState::CleanupUnknown;
        }
        if eof && self.child.is_none() {
            self.stop_reader();
            self.master.take();
            self.state = TerminalState::Exited;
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
        // Flush accepted input and EOF/EOT immediately without waiting for a tick.
        self.pump()?;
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
        // Deliver queued bytes now; remaining WouldBlock bytes flush on the next
        // activity/read pump or the pending-input deadline. `StateUnknown`
        // on enqueue is already never replayed.
        self.pump()?;
        Ok(bytes.len())
    }
    pub fn read(&mut self, cursor: u64, limit: usize) -> Result<TerminalRead, DomainError> {
        if limit == 0 || limit > MAX_TERMINAL_READ {
            return Err(invalid("terminal read limit exceeds bounds"));
        }
        self.pump()?;
        #[cfg(unix)]
        let (start_offset, data, produced_offset, gap) = {
            let ring = self
                .reader_ring
                .lock()
                .map_err(|_| uncertain("terminal output state unavailable"))?;
            if cursor > ring.produced_offset {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "terminal cursor exceeds produced bytes",
                ));
            }
            let start_offset = cursor.max(ring.first_offset);
            let start = usize::try_from(start_offset - ring.first_offset)
                .map_err(|_| uncertain("terminal cursor unavailable"))?;
            let data: Vec<u8> = ring
                .output
                .iter()
                .skip(start)
                .take(limit)
                .copied()
                .collect();
            (
                start_offset,
                data,
                ring.produced_offset,
                cursor < ring.first_offset,
            )
        };
        #[cfg(not(unix))]
        let (start_offset, data, produced_offset, gap) = {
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
            (
                start_offset,
                data,
                self.produced_offset,
                cursor < self.first_offset,
            )
        };
        Ok(TerminalRead {
            start_offset,
            next_offset: start_offset + data.len() as u64,
            produced_offset,
            gap,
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
        self.stop_reader();
        self.writer.take();
        self.master.take();
        self.input.clear();
        if let Ok(mut ring) = self.reader_ring.lock() {
            ring.output.clear();
            ring.first_offset = ring.produced_offset;
        }
        if let Some(mut child) = self.child.take() {
            if let Some(exit_code) = reap_closed_child(&mut *child, Duration::from_millis(500)) {
                self.exit_code = Some(exit_code);
            } else {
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

#[cfg(all(test, unix))]
mod reap_tests {
    use super::*;
    use portable_pty::{Child, ChildKiller, ExitStatus};
    use std::io;

    #[derive(Debug, Clone)]
    struct FixtureChild {
        observed_exit: bool,
        observation_error: bool,
        exit_on_fallback: bool,
        fallback_called: bool,
    }

    impl ChildKiller for FixtureChild {
        fn kill(&mut self) -> io::Result<()> {
            self.fallback_called = true;
            self.observed_exit |= self.exit_on_fallback;
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(self.clone())
        }
    }
    impl Child for FixtureChild {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            if self.observation_error {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(self.observed_exit.then(|| ExitStatus::with_exit_code(1)))
        }
        fn wait(&mut self) -> io::Result<ExitStatus> {
            unreachable!("bounded close must not wait indefinitely")
        }
        fn process_id(&self) -> Option<u32> {
            None
        }
    }
    fn fixture() -> FixtureChild {
        FixtureChild {
            observed_exit: false,
            observation_error: false,
            exit_on_fallback: false,
            fallback_called: false,
        }
    }

    #[test]
    fn reap_requires_actual_exit_receipt_and_preserves_fallback_proof() {
        let mut child = fixture();
        assert_eq!(reap_closed_child(&mut child, Duration::ZERO), None);
        assert!(child.fallback_called); // successful kill alone is not proof
        let mut child = FixtureChild {
            exit_on_fallback: true,
            ..fixture()
        };
        assert_eq!(reap_closed_child(&mut child, Duration::ZERO), Some(1));
        assert!(child.fallback_called);
    }

    #[test]
    fn reap_observes_exit_at_deadline_and_does_not_signal_after_identity_error() {
        let mut child = FixtureChild {
            observed_exit: true,
            ..fixture()
        };
        assert_eq!(reap_closed_child(&mut child, Duration::ZERO), Some(1));
        assert!(!child.fallback_called);
        let mut child = FixtureChild {
            observation_error: true,
            ..fixture()
        };
        assert_eq!(reap_closed_child(&mut child, Duration::ZERO), None);
        assert!(!child.fallback_called);
    }
}
