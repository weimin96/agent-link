//! Safe Windows ConPTY host. A fixed trusted bootstrap is suspended and joined
//! to a kill-on-drop Job Object before its code runs; only then can portable-pty
//! create a shell, which inherits that job. No unsafe FFI or post-spawn race
//! in AgentLink, and no arbitrary executable chosen by a remote requester.
use crate::interactive_pty::TerminalConfig;
use agentlink_domain::{DomainError, ErrorCode};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use process_wrap::std::{
    ChildWrapper, CommandWrap, CreationFlags, JobObject, JobObjectChild, KillOnDrop,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    path::{Component, Path, PathBuf, Prefix},
    process::{Command, Stdio},
    sync::{
        mpsc::{self, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
pub const HELPER_ARG: &str = "--agentlink-conpty-helper";
use crate::conpty_wire::{
    forward_commands, forward_shell_exit, invalid_io, negotiate_startup_cursor, read_frame,
    write_frame, ConptyReceive, HelperEvent, END_INPUT, ERROR, EXIT, INPUT, MAX_FRAME, OPEN,
    OUTPUT, READY, RESIZE, RESIZE_ACK, SHELL_EXIT,
};
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ENV_KEYS: &[&str] = &[
    "SystemRoot",
    // OS path discovery for native programs, including Windows OpenSSH.
    "SystemDrive",
    "ProgramData",
    "ALLUSERSPROFILE",
    "WINDIR",
    "PATH",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "LANG",
    "COMSPEC",
];
fn unavailable(message: &str) -> DomainError {
    DomainError::new(ErrorCode::CapabilityUnavailable, message)
}
fn uncertain(message: &str) -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, message)
}
fn invalid(message: &str) -> DomainError {
    DomainError::invalid_argument(message)
}
pub(crate) fn fixed_shell() -> Result<PathBuf, DomainError> {
    // Selection is target-owned, never a remote-provided program. Resolve
    // the target's own system root and verify a fixed shell exists.
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| unavailable("Windows system root unavailable"))?;
    let shell = root
        .join("System32")
        .join("cmd.exe")
        .canonicalize()
        .map_err(|_| unavailable("fixed Windows shell unavailable"))?;
    if !shell.is_file() {
        return Err(unavailable("fixed Windows shell unavailable"));
    }
    Ok(shell)
}
#[derive(Serialize, Deserialize)]
struct OpenRequest {
    config: TerminalConfig,
    cols: u16,
    rows: u16,
}
/// cmd.exe treats extended-length drive paths as UNC current directories and
/// can silently start in %WINDIR%. Convert only a canonical *local drive* path
/// to its equivalent ordinary DOS spelling and re-check its identity. Reject
/// unsupported roots rather than opening a shell in the wrong directory.
fn cmd_working_directory(canonical: &Path) -> Result<PathBuf, DomainError> {
    let mut components = canonical.components();
    let drive = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) | Prefix::Disk(drive) => drive,
            _ => {
                return Err(unavailable(
                    "Windows terminal requires a local drive directory",
                ))
            }
        },
        _ => return Err(invalid("invalid Windows terminal drive")),
    };
    if components.next() != Some(Component::RootDir) {
        return Err(invalid("invalid Windows terminal root"));
    }
    let mut ordinary = PathBuf::from(format!("{}:\\", char::from(drive)));
    for component in components {
        match component {
            Component::Normal(name) => ordinary.push(name),
            _ => return Err(invalid("invalid Windows terminal path component")),
        }
    }
    use std::os::windows::ffi::OsStrExt;
    if ordinary.as_os_str().encode_wide().count() >= 260
        || !ordinary.is_dir()
        || ordinary.canonicalize().ok().as_deref() != Some(canonical)
    {
        return Err(unavailable(
            "Windows terminal cannot start in the exact approved directory",
        ));
    }
    Ok(ordinary)
}

fn valid_config(open: &OpenRequest) -> Result<PathBuf, DomainError> {
    if open.config.program != fixed_shell()?
        || !open.config.cwd.is_absolute()
        || !open.config.cwd.is_dir()
        || open.config.cwd.canonicalize().ok().as_ref() != Some(&open.config.cwd)
        || !(1..=500).contains(&open.cols)
        || !(1..=200).contains(&open.rows)
    {
        return Err(invalid("invalid local Windows terminal configuration"));
    }
    cmd_working_directory(&open.config.cwd)
}
type Receive = ConptyReceive;
struct SharedReceive {
    state: Mutex<Receive>,
    wake: tokio::sync::watch::Sender<()>,
}
impl SharedReceive {
    fn notify(&self) {
        self.wake.send_replace(());
    }
    fn fail(&self) {
        if let Ok(mut r) = self.state.lock() {
            r.failed = true;
        }
        self.notify();
    }
}
enum CommandToHelper {
    Input(Vec<u8>),
    EndInput,
    Resize(u64, u16, u16),
}
pub(crate) struct WindowsTerminal {
    child: Option<Box<dyn ChildWrapper>>,
    cleanup_confirmed: bool,
    tx: Option<SyncSender<CommandToHelper>>,
    receive: Arc<SharedReceive>,
    exit_seen: Option<tokio::time::Instant>,
    seq: u64,
}
impl WindowsTerminal {
    pub fn spawn(
        config: &TerminalConfig,
        cols: u16,
        rows: u16,
        wake: tokio::sync::watch::Sender<()>,
    ) -> Result<Self, DomainError> {
        let open = OpenRequest {
            config: config.clone(),
            cols,
            rows,
        };
        let _ = valid_config(&open)?;
        let encoded = serde_json::to_vec(&open)
            .map_err(|_| invalid("cannot encode local terminal configuration"))?;
        if encoded.len() + 1 > MAX_FRAME {
            return Err(invalid("terminal configuration exceeds bounds"));
        }
        let exe = std::env::current_exe()
            .map_err(|_| unavailable("cannot locate trusted terminal helper"))?;
        let mut cmd = Command::new(exe);
        cmd.arg(HELPER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear();
        for name in ENV_KEYS {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        // The child cannot create a shell until it is assigned to the Job.
        let mut native_spawned = false;
        let wrapped = CommandWrap::from(cmd)
            .wrap(CreationFlags(CREATE_NO_WINDOW))
            .wrap(JobObject)
            .wrap(KillOnDrop)
            .spawn_with(|cmd| {
                let child = cmd.spawn()?;
                native_spawned = true;
                Ok(child)
            })
            .map_err(|_| {
                if native_spawned {
                    uncertain("terminal helper job setup or cleanup unconfirmed")
                } else {
                    unavailable("cannot create contained Windows terminal helper")
                }
            })?;
        // process-wrap registers wrappers in order. KillOnDrop (last) sets the
        // kernel Job's KILL_ON_JOB_CLOSE flag, but its outer std child Drop
        // additionally calls kill()+wait() without a deadline. Remove ONLY
        // that outer guard, after verifying the next layer actually owns the
        // Job. Never unwrap JobObjectChild itself (that would leak its handle).
        if !(wrapped.inner() as &dyn std::any::Any).is::<JobObjectChild>() {
            return Err(uncertain("terminal helper job ownership unconfirmed"));
        }
        let mut result = Self {
            child: Some(wrapped.into_inner()),
            cleanup_confirmed: false,
            tx: None,
            receive: Arc::new(SharedReceive {
                state: Mutex::new(Receive::default()),
                wake,
            }),
            exit_seen: None,
            seq: 0,
        };
        // All side effects after spawn have the same bounded cleanup owner,
        // including errors obtaining pipes or starting either I/O thread.
        if let Err(message) = result.start_io(encoded) {
            return Err(result.startup_failure(message));
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            let status = result
                .receive
                .state
                .lock()
                .map(|r| (r.ready, r.failed))
                .ok();
            let Some((ready, failed)) = status else {
                return Err(result.startup_failure("terminal helper state unavailable"));
            };
            if failed {
                break;
            }
            if ready {
                return Ok(result);
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(result.startup_failure("native Windows terminal readiness not confirmed"))
    }

    fn start_io(&mut self, encoded: Vec<u8>) -> Result<(), &'static str> {
        let child = self.child.as_mut().ok_or("terminal helper missing")?;
        let stdin = child.stdin().take().ok_or("helper input unavailable")?;
        let stdout = child.stdout().take().ok_or("helper output unavailable")?;
        let receive = &self.receive;
        let (tx, rx) = mpsc::sync_channel(4);
        let writer_receive = receive.clone();
        thread::Builder::new()
            .name("agentlink-conpty-input".into())
            .spawn(move || {
                let mut writer = stdin;
                if write_frame(&mut writer, OPEN, &encoded).is_err() {
                    writer_receive.fail();
                    return;
                }
                while let Ok(command) = rx.recv() {
                    let ending = matches!(&command, CommandToHelper::EndInput);
                    let result = match command {
                        CommandToHelper::Input(bytes) => write_frame(&mut writer, INPUT, &bytes),
                        CommandToHelper::EndInput => write_frame(&mut writer, END_INPUT, &[]),
                        CommandToHelper::Resize(seq, cols, rows) => {
                            let mut data = seq.to_le_bytes().to_vec();
                            data.extend(cols.to_le_bytes());
                            data.extend(rows.to_le_bytes());
                            write_frame(&mut writer, RESIZE, &data)
                        }
                    };
                    if result.is_err() {
                        if ending {
                            if let Ok(mut state) = writer_receive.state.lock() {
                                state
                                    .end_write_lost
                                    .get_or_insert_with(tokio::time::Instant::now);
                            }
                            writer_receive.notify();
                        } else {
                            writer_receive.fail();
                        }
                        break;
                    }
                }
            })
            .map_err(|_| "cannot start local terminal writer")?;
        let reader_receive = receive.clone();
        thread::Builder::new()
            .name("agentlink-conpty-output".into())
            .spawn(move || {
                let mut reader = stdout;
                loop {
                    let frame = read_frame(&mut reader);
                    let keep_going = match reader_receive.state.lock() {
                        Ok(mut state) => state.apply_helper_frame(frame),
                        Err(_) => false,
                    };
                    reader_receive.notify();
                    if !keep_going {
                        break;
                    }
                }
            })
            .map_err(|_| "cannot start local terminal reader")?;
        self.tx = Some(tx);
        Ok(())
    }

    fn startup_failure(&mut self, message: &'static str) -> DomainError {
        if self.close() {
            unavailable(message)
        } else {
            uncertain("terminal helper startup cleanup unconfirmed")
        }
    }

    pub fn send(&self, bytes: &[u8]) -> Result<bool, DomainError> {
        let sender = self
            .tx
            .as_ref()
            .ok_or_else(|| uncertain("terminal input unavailable"))?;
        match sender.try_send(CommandToHelper::Input(bytes.to_vec())) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => Ok(false),
            Err(TrySendError::Disconnected(_)) => {
                Err(uncertain("terminal input delivery unconfirmed"))
            }
        }
    }
    pub fn end_input(&self) -> Result<bool, DomainError> {
        if self
            .receive
            .state
            .lock()
            .map_err(|_| uncertain("terminal input state unavailable"))?
            .shell_exit_code
            .is_some()
        {
            return Ok(true); // independently observed shell exit: input is already closed
        }
        let sender = self
            .tx
            .as_ref()
            .ok_or_else(|| uncertain("terminal input unavailable"))?;
        match sender.try_send(CommandToHelper::EndInput) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => Ok(false), // not enqueued
            Err(TrySendError::Disconnected(_)) => Err(uncertain("terminal input-end unconfirmed")),
        }
    }
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), DomainError> {
        let seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| uncertain("terminal resize sequence exhausted"))?;
        self.seq = seq;
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| uncertain("terminal input unavailable"))?;
        match tx.try_send(CommandToHelper::Resize(seq, cols, rows)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                return Err(DomainError::new(
                    ErrorCode::RateLimited,
                    "terminal input queue full",
                ))
            }
            Err(TrySendError::Disconnected(_)) => {
                return Err(uncertain("terminal resize not confirmed"))
            }
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if let Ok(state) = self.receive.state.lock() {
                if let Some((got, ok)) = state.resize_ack {
                    if got == seq {
                        return if ok {
                            Ok(())
                        } else {
                            Err(uncertain("native resize not confirmed"))
                        };
                    }
                }
                if state.failed {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(uncertain("native resize not confirmed"))
    }
    pub fn drain(&mut self, cursor: u64) -> Result<(u64, Vec<u8>, Option<u32>), DomainError> {
        let (start, data, failed, eof, exit, shell_exit, end_lost) = {
            let state = self
                .receive
                .state
                .lock()
                .map_err(|_| uncertain("terminal output unavailable"))?;
            let start = cursor.max(state.first);
            if start > state.produced {
                return Err(uncertain("terminal output cursor invalid"));
            }
            let skip = usize::try_from(start - state.first)
                .map_err(|_| uncertain("terminal cursor invalid"))?;
            (
                start,
                state.output.iter().skip(skip).copied().collect::<Vec<_>>(),
                state.failed,
                state.eof,
                state.exit_code,
                state.shell_exit_code,
                state.end_write_lost,
            )
        };
        if failed {
            return Err(uncertain("native terminal output or input not confirmed"));
        }
        if shell_exit.is_none() && end_lost.is_some_and(|t| t.elapsed() >= Duration::from_secs(2)) {
            return Err(uncertain(
                "terminal input-end failed without a shell exit receipt",
            ));
        }
        if shell_exit.is_some() {
            self.exit_seen.get_or_insert_with(tokio::time::Instant::now);
            let done = self
                .child
                .as_mut()
                .map(|child| child.try_wait())
                .transpose()
                .map_err(|_| uncertain("terminal process state unavailable"))?
                .flatten()
                .is_some();
            if done && eof {
                let exit = exit.ok_or_else(|| uncertain("terminal shell exit receipt missing"))?;
                self.child.take();
                self.tx.take();
                return Ok((start, data, Some(exit)));
            }
            if self
                .exit_seen
                .is_some_and(|t| t.elapsed() > Duration::from_secs(2))
            {
                return Err(uncertain("terminal job or final output not confirmed"));
            }
        } else if self
            .child
            .as_mut()
            .map(|child| child.try_wait())
            .transpose()
            .map_err(|_| uncertain("terminal process state unavailable"))?
            .flatten()
            .is_some()
            && eof
        {
            return Err(uncertain("terminal helper exited without shell receipt"));
        }
        Ok((start, data, None))
    }
    pub fn next_deadline(&self) -> Option<tokio::time::Instant> {
        match self.receive.state.lock() {
            Ok(state) => state.next_deadline(self.exit_seen),
            Err(_) => None,
        }
    }
    pub fn close(&mut self) -> bool {
        self.tx.take();
        // Do not let a stalled local reader hold up termination of the Job.
        if let Ok(mut state) = self.receive.state.try_lock() {
            state.output.clear();
            state.first = state.produced;
        }
        let Some(mut child) = self.child.take() else {
            return self.cleanup_confirmed;
        };
        self.cleanup_confirmed = close_owned_job(&mut *child);
        // The inner JobObjectChild closes its owned KILL_ON_JOB_CLOSE handle
        // without calling wait(), even when confirmation is unavailable.
        self.cleanup_confirmed
    }
}
impl Drop for WindowsTerminal {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// Only this exact owned Job may be terminated. JobObjectChild::try_wait
/// requires the leader exit and zero active processes in the whole Job.
fn close_owned_job(child: &mut dyn ChildWrapper) -> bool {
    if child.try_wait().is_ok_and(|status| status.is_some()) {
        return true;
    }
    let signalled = child.start_kill().is_ok();
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return signalled,
            Ok(None) => thread::sleep(
                Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())),
            ),
            Err(_) => break,
        }
    }
    false
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;
    use std::{collections::VecDeque, os::windows::process::ExitStatusExt, process::ExitStatus};

    #[derive(Debug)]
    struct MockJob {
        observations: VecDeque<io::Result<Option<ExitStatus>>>,
        terminate_ok: bool,
        terminated: bool,
    }
    impl ChildWrapper for MockJob {
        fn inner(&self) -> &dyn ChildWrapper {
            self
        }
        fn inner_mut(&mut self) -> &mut dyn ChildWrapper {
            self
        }
        fn into_inner(self: Box<Self>) -> Box<dyn ChildWrapper> {
            self
        }
        fn start_kill(&mut self) -> io::Result<()> {
            self.terminated = true;
            if self.terminate_ok {
                Ok(())
            } else {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        }
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.observations.pop_front().unwrap_or(Ok(None))
        }
        fn wait(&mut self) -> io::Result<ExitStatus> {
            // A blocking wait is not part of the owner's cleanup contract.
            unreachable!("unbounded job wait")
        }
    }

    #[test]
    fn cleanup_requires_job_exit_confirmation() {
        let mut job = MockJob {
            observations: [Ok(None), Ok(Some(ExitStatus::from_raw(0)))].into(),
            terminate_ok: true,
            terminated: false,
        };
        assert!(close_owned_job(&mut job));
        assert!(job.terminated);
        let mut job = MockJob {
            observations: [Ok(None), Err(io::ErrorKind::Other.into())].into(),
            terminate_ok: true,
            terminated: false,
        };
        assert!(!close_owned_job(&mut job));
        assert!(job.terminated);
        let mut job = MockJob {
            observations: [Ok(Some(ExitStatus::from_raw(0)))].into(),
            terminate_ok: false,
            terminated: false,
        };
        assert!(close_owned_job(&mut job));
        assert!(!job.terminated);
    }

    #[test]
    fn running_job_past_deadline_is_not_confirmed() {
        let mut job = MockJob {
            observations: VecDeque::new(),
            terminate_ok: true,
            terminated: false,
        };
        assert!(!close_owned_job(&mut job));
        assert!(job.terminated);
    }
}

fn helper_send(out: &Arc<Mutex<io::Stdout>>, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut writer = out.lock().map_err(|_| invalid_io())?;
    write_frame(&mut *writer, kind, payload)
}
fn helper_run() -> Result<(), Box<dyn std::error::Error>> {
    let open = {
        let mut input = io::stdin().lock();
        let (kind, data) = read_frame(&mut input)?.ok_or_else(invalid_io)?;
        if kind != OPEN {
            return Err(invalid_io().into());
        }
        serde_json::from_slice::<OpenRequest>(&data)?
    };
    let cwd = valid_config(&open)?;
    let pair = native_pty_system()
        .openpty(PtySize {
            cols: open.cols,
            rows: open.rows,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|_| unavailable("native Windows ConPTY unavailable"))?;
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|_| unavailable("ConPTY output unavailable"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|_| unavailable("ConPTY input unavailable"))?;
    let out = Arc::new(Mutex::new(io::stdout()));
    let reader_out = out.clone();
    // The PTY library requests inherited cursor position; Windows may block
    // even resize/close until the local output reader replies. Start draining
    // before launching the shell, and give the command writer back only after
    // the bounded initial exchange. The gate preserves READY-before-OUTPUT.
    let (startup_tx, startup_rx) = mpsc::sync_channel(1);
    let (ready_tx, ready_rx) = mpsc::sync_channel(0);
    let output = thread::Builder::new()
        .name("conpty-read".into())
        .spawn(move || {
            let mut writer = writer;
            let prefix = match negotiate_startup_cursor(&mut reader, &mut writer) {
                Ok(prefix) => prefix,
                Err(error) => {
                    let kind = error.kind();
                    let _ = startup_tx.send(Err(error));
                    return Err(io::Error::from(kind));
                }
            };
            startup_tx.send(Ok(writer)).map_err(|_| invalid_io())?;
            ready_rx.recv().map_err(|_| invalid_io())?;
            if !prefix.is_empty() {
                helper_send(&reader_out, OUTPUT, &prefix)?;
            }
            let mut bytes = [0u8; 8192];
            loop {
                match reader.read(&mut bytes) {
                    Ok(0) => return Ok::<(), io::Error>(()),
                    Ok(n) => helper_send(&reader_out, OUTPUT, &bytes[..n])?,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
        })?;
    let mut command = CommandBuilder::new(&open.config.program);
    command.cwd(&cwd);
    command.env_clear();
    for name in ENV_KEYS {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.arg("/D");
    command.arg("/K");
    command.arg("chcp 65001>nul");
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|_| unavailable("Windows terminal shell spawn failed"))?;
    drop(pair.slave);
    let mut writer = Some(
        startup_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| unavailable("ConPTY initial cursor exchange not confirmed"))??,
    );
    helper_send(&out, READY, &[])?;
    ready_tx.send(()).map_err(|_| invalid_io())?;
    let (event_tx, event_rx) = mpsc::sync_channel(4);
    let mut killer = child.clone_killer();
    let shell_tx = event_tx.clone();
    thread::Builder::new()
        .name("conpty-shell-wait".into())
        .spawn(move || {
            forward_shell_exit(shell_tx, || child.wait().map(|status| status.exit_code()))
        })?;
    thread::Builder::new()
        .name("conpty-commands".into())
        .spawn(move || forward_commands(io::stdin().lock(), event_tx))?;
    // portable-pty's Windows .wait() blocks on the process handle; the main
    // thread blocks on this bounded channel until there is an actual event.
    // Revocation/death of our parent still kills the entire Job independently.
    let exit = loop {
        match event_rx.recv() {
            Ok(HelperEvent::ShellExit(status)) => {
                break status.map_err(|_| uncertain("Windows shell state unavailable"))?;
            }
            Ok(HelperEvent::Command(INPUT, bytes))
                if !bytes.is_empty()
                    && bytes.len() <= crate::interactive_pty::MAX_TERMINAL_INPUT =>
            {
                let w = writer.as_mut().ok_or_else(invalid_io)?;
                w.write_all(&bytes)?;
                w.flush()?;
            }
            Ok(HelperEvent::Command(END_INPUT, bytes)) if bytes.is_empty() => {
                // Closing the ConPTY input pipe is not a half-close: ConPTY
                // tears down the console with STATUS_CONTROL_C_EXIT and can
                // drop input that has not reached the console yet. The shell
                // is the fixed cmd.exe, whose interactive EOF equivalent is a
                // line ending (to flush a partial line) followed by `exit`.
                if let Some(w) = writer.as_mut() {
                    w.write_all(b"\rexit\r")?;
                    w.flush()?;
                }
            }
            Ok(HelperEvent::Command(RESIZE, bytes)) if bytes.len() == 12 => {
                let seq = &bytes[..8];
                let cols = u16::from_le_bytes(bytes[8..10].try_into()?);
                let rows = u16::from_le_bytes(bytes[10..12].try_into()?);
                let ok = (1..=500).contains(&cols)
                    && (1..=200).contains(&rows)
                    && pair
                        .master
                        .resize(PtySize {
                            cols,
                            rows,
                            pixel_width: 0,
                            pixel_height: 0,
                        })
                        .is_ok();
                let mut reply = seq.to_vec();
                reply.push(u8::from(ok));
                helper_send(&out, RESIZE_ACK, &reply)?;
            }
            Ok(HelperEvent::ParentClosed) | Err(_) => {
                let _ = killer.kill();
                return Err(invalid_io().into());
            }
            Ok(HelperEvent::Command(_, _)) => return Err(invalid_io().into()),
        }
    };
    helper_send(&out, SHELL_EXIT, &exit.to_le_bytes())?;
    // Close pseudoconsole while the output worker drains it. The parent owns
    // the Job and can terminate this helper if the platform close stalls.
    drop(writer);
    drop(pair.master);
    output
        .join()
        .map_err(|_| uncertain("ConPTY final output not confirmed"))??;
    helper_send(&out, EXIT, &exit.to_le_bytes())?;
    Ok(())
}
/// Only the trusted executable's local hidden bootstrap mode calls this.
/// Raw terminal bytes are confined to inherited stdout, not ordinary logs.
pub fn run_windows_conpty_helper() -> std::process::ExitCode {
    match helper_run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => {
            let _ = write_frame(&mut io::stdout().lock(), ERROR, &[]);
            std::process::ExitCode::FAILURE
        }
    }
}
