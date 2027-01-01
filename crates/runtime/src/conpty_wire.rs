//! Bounded private helper protocol, also exercised on Unix.
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    sync::mpsc::SyncSender,
    time::Duration,
};
pub(crate) const MAX_FRAME: usize = 32 * 1024;
pub(crate) const OPEN: u8 = 1;
pub(crate) const INPUT: u8 = 2;
pub(crate) const RESIZE: u8 = 3;
pub(crate) const END_INPUT: u8 = 4;
pub(crate) const READY: u8 = 10;
pub(crate) const OUTPUT: u8 = 11;
pub(crate) const EXIT: u8 = 12;
pub(crate) const RESIZE_ACK: u8 = 13;
pub(crate) const ERROR: u8 = 14;
pub(crate) const SHELL_EXIT: u8 = 15;
const RING_CAP: usize = 256 * 1024;

/// Parent-side ConPTY receive state and pure frame transition. Kept in this
/// cross-compiled module so frame/deadline rules are unit-tested on Unix too.
#[derive(Default)]
pub(crate) struct ConptyReceive {
    pub(crate) ready: bool,
    pub(crate) failed: bool,
    /// A late input-end frame can lose its helper pipe to normal exit;
    /// await the independent final output/exit receipt, never retry input.
    pub(crate) end_write_lost: Option<tokio::time::Instant>,
    pub(crate) eof: bool,
    pub(crate) exit_code: Option<u32>,
    pub(crate) shell_exit_code: Option<u32>,
    pub(crate) shell_exit_at: Option<tokio::time::Instant>,
    pub(crate) resize_ack: Option<(u64, bool)>,
    pub(crate) output: VecDeque<u8>,
    pub(crate) first: u64,
    pub(crate) produced: u64,
}
impl ConptyReceive {
    pub(crate) fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.produced = self
            .produced
            .checked_add(bytes.len() as u64)
            .ok_or_else(invalid_io)?;
        self.output.extend(bytes);
        while self.output.len() > RING_CAP {
            self.output.pop_front();
            self.first += 1;
        }
        Ok(())
    }

    /// Applies one decoded helper frame; returns whether the reader thread
    /// should keep reading. Caller notifies watchers after every frame and on
    /// exit so no branch (including early breaks) can drop a wake-up.
    pub(crate) fn apply_helper_frame(&mut self, frame: io::Result<Option<(u8, Vec<u8>)>>) -> bool {
        match frame {
            Ok(Some((READY, data))) if data.is_empty() && !self.ready => {
                self.ready = true;
                true
            }
            Ok(Some((OUTPUT, data))) if self.ready && self.exit_code.is_none() => {
                if self.append(&data).is_err() {
                    self.failed = true;
                    false
                } else {
                    true
                }
            }
            Ok(Some((SHELL_EXIT, data)))
                if data.len() == 4 && self.ready && self.shell_exit_code.is_none() =>
            {
                if let Ok(bytes) = data.as_slice().try_into() {
                    self.shell_exit_code = Some(u32::from_le_bytes(bytes));
                    if self.shell_exit_at.is_none() {
                        self.shell_exit_at = Some(tokio::time::Instant::now());
                    }
                    true
                } else {
                    self.failed = true;
                    false
                }
            }
            Ok(Some((EXIT, data))) if data.len() == 4 && self.ready && self.exit_code.is_none() => {
                if let Ok(bytes) = data.as_slice().try_into() {
                    let code = u32::from_le_bytes(bytes);
                    if self.shell_exit_code != Some(code) {
                        self.failed = true;
                        false
                    } else {
                        self.exit_code = Some(code);
                        true
                    }
                } else {
                    self.failed = true;
                    false
                }
            }
            Ok(Some((RESIZE_ACK, data))) if data.len() == 9 && self.ready => {
                if let Ok(seq) = data[..8].try_into() {
                    self.resize_ack = Some((u64::from_le_bytes(seq), data[8] == 1));
                    true
                } else {
                    self.failed = true;
                    false
                }
            }
            Ok(Some((ERROR, _))) => {
                self.failed = true;
                false
            }
            Ok(None) => {
                self.eof = true;
                if self.exit_code.is_none() {
                    self.failed = true;
                }
                false
            }
            _ => {
                self.failed = true;
                false
            }
        }
    }

    /// Earliest 2-second failure deadlines after input-end loss or shell exit.
    /// Caller only queries while terminal state is still Running.
    pub(crate) fn next_deadline(
        &self,
        exit_seen: Option<tokio::time::Instant>,
    ) -> Option<tokio::time::Instant> {
        let margin = Duration::from_secs(2) + Duration::from_millis(5);
        let end_lost = self
            .end_write_lost
            .filter(|_| self.shell_exit_code.is_none())
            .map(|at| at + margin);
        let exit_base = match (self.shell_exit_at, exit_seen) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, b) => b,
        };
        let exit = exit_base.map(|at| at + margin);
        [end_lost, exit].into_iter().flatten().min()
    }
}
pub(crate) fn invalid_io() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid local terminal frame")
}

pub(crate) fn write_frame(w: &mut impl Write, kind: u8, data: &[u8]) -> io::Result<()> {
    let size = data.len().checked_add(1).ok_or_else(invalid_io)?;
    if size > MAX_FRAME {
        return Err(invalid_io());
    }
    w.write_all(&(size as u32).to_le_bytes())?;
    w.write_all(&[kind])?;
    w.write_all(data)?;
    w.flush()
}
/// portable-pty enables PSEUDOCONSOLE_INHERIT_CURSOR. A newly created
/// AgentLink text terminal starts at the origin, with no inherited UI cursor.
/// Respond to the *initial* DSR only, on the local pipe, before accepting any
/// user input. Do not interpret application-generated control sequences later.
/// Reading one byte at a time handles split sequences without consuming
/// bytes from subsequent output.
pub(crate) fn negotiate_startup_cursor(
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> io::Result<Vec<u8>> {
    const QUERY: &[u8] = b"\x1b[6n";
    const RESPONSE: &[u8] = b"\x1b[1;1R";
    let mut prefix = Vec::with_capacity(QUERY.len());
    for expected in QUERY {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        prefix.push(byte[0]);
        if byte[0] != *expected {
            // On hosts that don't request cursor inheritance, preserve all output.
            return Ok(prefix);
        }
    }
    writer.write_all(RESPONSE)?;
    writer.flush()?;
    Ok(Vec::new())
}

pub(crate) fn read_frame(r: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 4];
    loop {
        match r.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    r.read_exact(&mut header[1..])?;
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(invalid_io());
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(Some((body[0], body[1..].to_vec())))
}

/// Bounded multiplexed events from the parent pipe and the blocking shell
/// waiter. Neither source needs to poll while the helper is idle.
pub(crate) enum HelperEvent {
    Command(u8, Vec<u8>),
    ParentClosed,
    ShellExit(io::Result<u32>),
}

/// The EOF/error event is explicit: dropping this sender does not disconnect
/// the event channel while the independently waiting child still holds one.
pub(crate) fn forward_commands(mut reader: impl Read, events: SyncSender<HelperEvent>) {
    while let Ok(Some((kind, data))) = read_frame(&mut reader) {
        if events.send(HelperEvent::Command(kind, data)).is_err() {
            return;
        }
    }
    let _ = events.send(HelperEvent::ParentClosed);
}

pub(crate) fn forward_shell_exit(
    events: SyncSender<HelperEvent>,
    wait: impl FnOnce() -> io::Result<u32>,
) {
    // A platform/library panic must not silently orphan the waiting helper.
    // On panic=abort the process itself exits, and the owner still holds its Job.
    let exit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(wait))
        .unwrap_or_else(|_| Err(invalid_io()));
    let _ = events.send(HelperEvent::ShellExit(exit));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_kinds_unique_and_receive_machine_preserves_exit_and_deadlines() {
        let kinds = [
            OPEN, INPUT, RESIZE, END_INPUT, READY, OUTPUT, EXIT, RESIZE_ACK, ERROR, SHELL_EXIT,
        ];
        for (i, a) in kinds.iter().enumerate() {
            assert!(kinds[i + 1..].iter().all(|b| a != b));
        }

        let mut early = ConptyReceive::default();
        assert!(!early.apply_helper_frame(Ok(Some((OUTPUT, b"x".to_vec())))));
        assert!(early.failed);

        let mut state = ConptyReceive::default();
        assert!(state.apply_helper_frame(Ok(Some((READY, Vec::new())))));
        assert!(state.apply_helper_frame(Ok(Some((OUTPUT, b"abc".to_vec())))));
        assert_eq!(state.produced, 3);
        assert!(state.next_deadline(None).is_none());

        state.end_write_lost = Some(tokio::time::Instant::now());
        let lost_deadline = state.next_deadline(None);
        assert!(lost_deadline.is_some());
        assert!(state.apply_helper_frame(Ok(Some((SHELL_EXIT, 7u32.to_le_bytes().to_vec(),)))));
        assert!(state.next_deadline(None).is_some());
        let expected_exit = state
            .shell_exit_at
            .map(|at| at + Duration::from_secs(2) + Duration::from_millis(5));
        assert_eq!(state.next_deadline(None), expected_exit);
        assert!(state.next_deadline(None) >= lost_deadline);
        assert!(!state.apply_helper_frame(Ok(Some((EXIT, 9u32.to_le_bytes().to_vec(),)))));
        assert!(state.failed);

        let mut clean = ConptyReceive::default();
        assert!(clean.apply_helper_frame(Ok(Some((READY, Vec::new())))));
        assert!(clean.apply_helper_frame(Ok(Some((SHELL_EXIT, 7u32.to_le_bytes().to_vec(),)))));
        assert!(clean.apply_helper_frame(Ok(Some((EXIT, 7u32.to_le_bytes().to_vec(),)))));
        assert!(!clean.apply_helper_frame(Ok(None)));
        assert!(clean.eof && !clean.failed);
    }
    #[test]
    fn command_and_shell_events_are_independent_and_parent_eof_is_explicit() -> io::Result<()> {
        use std::{sync::mpsc, thread, time::Duration};
        let (tx, rx) = mpsc::sync_channel(4);
        let (exit_tx, exit_rx) = mpsc::channel();
        let shell_tx = tx.clone();
        let waiter = thread::spawn(move || {
            forward_shell_exit(shell_tx, || exit_rx.recv().map_err(|_| invalid_io()))
        });
        // Shell remains running. The command pipe forwards frames and EOF
        // without depending on a process-state poll or waiting for .wait().
        let mut bytes = Vec::new();
        write_frame(&mut bytes, 2, b"input")?;
        write_frame(&mut bytes, 3, b"resize")?;
        forward_commands(&bytes[..], tx);
        assert!(matches!(rx.recv(), Ok(HelperEvent::Command(2, data)) if data == b"input"));
        assert!(matches!(rx.recv(), Ok(HelperEvent::Command(3, data)) if data == b"resize"));
        assert!(matches!(rx.recv(), Ok(HelperEvent::ParentClosed)));
        assert!(rx.try_recv().is_err());
        exit_tx.send(7).map_err(|_| invalid_io())?;
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(HelperEvent::ShellExit(Ok(7)))
        ));
        waiter.join().map_err(|_| invalid_io())?;
        Ok(())
    }

    #[test]
    fn shell_exit_wakes_helper_even_while_the_parent_pipe_is_blocked() -> io::Result<()> {
        use std::{sync::mpsc, thread, time::Duration};
        struct WaitingPipe(mpsc::Receiver<()>);
        impl Read for WaitingPipe {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                self.0.recv().map_err(|_| invalid_io())?;
                Ok(0)
            }
        }
        let (tx, rx) = mpsc::sync_channel(4);
        let (close_tx, close_rx) = mpsc::channel();
        let pipe_tx = tx.clone();
        let reader = thread::spawn(move || forward_commands(WaitingPipe(close_rx), pipe_tx));
        forward_shell_exit(tx, || Ok(0));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(HelperEvent::ShellExit(Ok(0)))
        ));
        close_tx.send(()).map_err(|_| invalid_io())?;
        assert!(matches!(rx.recv(), Ok(HelperEvent::ParentClosed)));
        reader.join().map_err(|_| invalid_io())?;
        Ok(())
    }

    #[test]
    fn parent_frame_error_and_shell_wait_error_are_terminal_events() -> io::Result<()> {
        use std::sync::mpsc;
        let (tx, rx) = mpsc::sync_channel(4);
        forward_commands(&b"\x00\x00"[..], tx.clone());
        assert!(matches!(rx.recv(), Ok(HelperEvent::ParentClosed)));
        forward_shell_exit(tx, || Err(invalid_io()));
        assert!(matches!(rx.recv(), Ok(HelperEvent::ShellExit(Err(_)))));
        Ok(())
    }

    #[test]
    fn cursor_startup_consumes_only_exact_first_query_and_preserves_other_bytes() -> io::Result<()>
    {
        let mut input = &b"\x1b[6nhello\x1b[6n"[..];
        let mut response = Vec::new();
        assert!(negotiate_startup_cursor(&mut input, &mut response)?.is_empty());
        assert_eq!(response, b"\x1b[1;1R");
        assert_eq!(input, b"hello\x1b[6n");

        for original in [
            &b"Mprompt"[..],
            &b"\x1b[?25hprompt"[..],
            &b"\x1b[5nstatus"[..],
        ] {
            let mut input = original;
            let mut response = Vec::new();
            let mut prefix = negotiate_startup_cursor(&mut input, &mut response)?;
            prefix.extend_from_slice(input);
            assert_eq!(prefix, original);
            assert!(response.is_empty());
        }
        let mut partial = &b"\x1b[6"[..];
        let mut response = Vec::new();
        assert!(negotiate_startup_cursor(&mut partial, &mut response).is_err());
        assert!(response.is_empty());
        Ok(())
    }
    #[test]
    fn frame_preserves_binary_unicode_and_rejects_partial_or_oversized() -> io::Result<()> {
        let mut wire = Vec::new();
        let mut bytes = "中文😀
"
        .as_bytes()
        .to_vec();
        bytes.extend([0, 255, 1]);
        write_frame(&mut wire, 11, &bytes)?;
        write_frame(&mut wire, 12, &0u32.to_le_bytes())?;
        let mut input = wire.as_slice();
        assert_eq!(read_frame(&mut input)?, Some((11, bytes)));
        assert_eq!(
            read_frame(&mut input)?,
            Some((12, 0u32.to_le_bytes().to_vec()))
        );
        assert_eq!(read_frame(&mut input)?, None);
        assert!(write_frame(&mut Vec::new(), 1, &vec![0; MAX_FRAME]).is_err());
        let mut oversize = ((MAX_FRAME + 1) as u32).to_le_bytes().to_vec();
        oversize.push(1);
        assert!(read_frame(&mut oversize.as_slice()).is_err());
        assert!(read_frame(&mut &[3, 0, 0, 0, 1][..]).is_err());
        Ok(())
    }
}
