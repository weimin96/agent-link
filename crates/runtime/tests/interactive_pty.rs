#![cfg(unix)]
use agentlink_domain::TerminalState;
use agentlink_runtime::{InteractivePty, TerminalConfig, MAX_TERMINAL_READ};
use std::{
    process::Command,
    time::{Duration, Instant},
};
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn read_until(
    session: &mut InteractivePty,
    cursor: &mut u64,
    marker: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut data = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let result = session.read(*cursor, MAX_TERMINAL_READ)?;
        *cursor = result.next_offset;
        data.extend(result.data);
        let text = String::from_utf8_lossy(&data);
        if text
            .lines()
            .any(|line| line.trim_end_matches('\r') == marker)
        {
            return Ok(text.into_owned());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Err(format!(
        "terminal did not produce marker {marker}; {:?}",
        String::from_utf8_lossy(&data)
    )
    .into())
}
#[test]
fn real_nonblocking_terminal_utf8_resize_bounded_ring_and_close() -> TestResult {
    let dir = tempfile::tempdir()?;
    // Generate the exact bytes here, not through platform-specific head/tr options.
    // The fixed shell still sends the fixture through the real PTY.
    const FLOOD: usize = 400_000;
    std::fs::write(dir.path().join("flood"), vec![b'X'; FLOOD])?;
    let config = TerminalConfig::for_project(dir.path())?;
    let mut terminal = InteractivePty::spawn(&config, 80, 24)?;
    let mut cursor = 0;
    terminal.resize(109, 37)?;
    let input = "printf '\\n中文-终端\\n'; stty size; printf '\\nREADY\\n'\n";
    assert_eq!(terminal.enqueue(input.as_bytes())?, input.len());
    let text = read_until(&mut terminal, &mut cursor, "READY")?;
    assert!(text.contains("中文-终端") && text.contains("37 109"));
    // The ring is bounded even if the real shell produces more than 256 KiB.
    let baseline = terminal.read(cursor, 1)?.produced_offset;
    terminal.enqueue(b"cat ./flood\n")?;
    let mut previous = baseline;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let read = terminal.read(0, MAX_TERMINAL_READ)?;
        // Count the fixture, not shell echo or a marker printed on generator failure.
        if read.produced_offset >= baseline + FLOOD as u64 && read.data.iter().all(|b| *b == b'X') {
            assert!(read.gap && read.start_offset > 0);
            assert!(!read.data.is_empty() && read.data.len() <= MAX_TERMINAL_READ);
            assert!(terminal.read(u64::MAX, 1).is_err());
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "PTY flood incomplete: got {} of {FLOOD} bytes (state {:?}); first available bytes: {:?}",
                read.produced_offset.saturating_sub(baseline),
                read.state,
                String::from_utf8_lossy(&read.data[..read.data.len().min(160)]),
            ).into());
        }
        // Nonblocking reads may return in short slices. Don't add a fixed
        // scheduling delay to every successful read on slower hosted runners.
        if read.produced_offset == previous {
            std::thread::sleep(Duration::from_millis(1));
        }
        previous = read.produced_offset;
    }
    assert_eq!(terminal.close(), TerminalState::Closed);
    assert!(terminal.enqueue(b"echo forbidden\n").is_err());
    assert_eq!(terminal.close(), TerminalState::Closed);
    Ok(())
}
#[test]
fn real_foreground_process_is_signalled_on_close() -> TestResult {
    let dir = tempfile::tempdir()?;
    let config = TerminalConfig::for_project(dir.path())?;
    let mut terminal = InteractivePty::spawn(&config, 80, 24)?;
    terminal.enqueue(b"sh -c 'printf \"\\nFOREGROUND:%s\\n\" \"$$\"; exec sleep 30'\n")?;
    let mut cursor = 0;
    let mut data = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    let pid = loop {
        let read = terminal.read(cursor, MAX_TERMINAL_READ)?;
        cursor = read.next_offset;
        data.extend(read.data);
        if let Some(pid) = String::from_utf8_lossy(&data).lines().find_map(|line| {
            line.trim_end_matches('\r')
                .strip_prefix("FOREGROUND:")?
                .parse::<u32>()
                .ok()
        }) {
            break pid;
        }
        if Instant::now() >= deadline {
            return Err("foreground process PID not observed".into());
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    assert_eq!(terminal.close(), TerminalState::Closed);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let output = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()?;
        let state = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !output.status.success() || state.is_empty() || state.starts_with('Z') {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("foreground fixture remains running: {state}").into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

#[test]
fn natural_shell_exit_reports_real_status_and_final_output() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut terminal = InteractivePty::spawn(&TerminalConfig::for_project(dir.path())?, 80, 24)?;
    terminal.enqueue(b"printf '\\nEXIT_MARKER\\n'; exit 7\n")?;
    let mut cursor = 0;
    let mut data = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let chunk = terminal.read(cursor, MAX_TERMINAL_READ)?;
        cursor = chunk.next_offset;
        data.extend(chunk.data);
        if chunk.state != TerminalState::Running {
            assert_eq!(chunk.state, TerminalState::Exited);
            assert_eq!(chunk.exit_code, Some(7));
            assert!(String::from_utf8_lossy(&data).contains("EXIT_MARKER"));
            break;
        }
        if Instant::now() >= deadline {
            return Err("shell did not exit".into());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(terminal.close(), TerminalState::Closed);
    Ok(())
}

#[tokio::test]
async fn pty_activity_watch_delivers_output_and_exit_without_sleep_polling() -> TestResult {
    let dir = tempfile::tempdir()?;
    let config = TerminalConfig::for_project(dir.path())?;
    let mut terminal =
        tokio::task::spawn_blocking(move || InteractivePty::spawn(&config, 80, 24)).await??;
    let mut activity = terminal.activity();
    assert!(
        terminal.next_deadline().is_none(),
        "idle input must not poll"
    );
    terminal.enqueue(b"printf '\\nEVT_%s\\n' OK\n")?;
    let mut cursor = 0u64;
    let mut output = Vec::new();
    // Zero sleeps: every iteration either has data in the ring already or awaits
    // the watch version. Bytes arriving between read() and changed() bump the
    // version so changed() completes immediately without losing wakeups.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let chunk = terminal.read(cursor, MAX_TERMINAL_READ)?;
            cursor = chunk.next_offset;
            output.extend(&chunk.data);
            if String::from_utf8_lossy(&output).contains("EVT_OK") {
                break;
            }
            activity
                .changed()
                .await
                .map_err(|_| "pty activity channel closed")?;
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await??;
    assert!(String::from_utf8_lossy(&output).contains("EVT_OK"));
    assert!(
        terminal.next_deadline().is_none(),
        "drained input must not poll"
    );

    terminal.enqueue(b"exit 23\n")?;
    let status = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let chunk = terminal.read(cursor, MAX_TERMINAL_READ)?;
            cursor = chunk.next_offset;
            if chunk.state != TerminalState::Running {
                break Ok::<_, Box<dyn std::error::Error>>(chunk);
            }
            activity
                .changed()
                .await
                .map_err(|_| "pty activity channel closed")?;
        }
    })
    .await??;
    assert_eq!(status.state, TerminalState::Exited);
    assert_eq!(status.exit_code, Some(23));
    assert_eq!(cursor, status.produced_offset);
    assert_eq!(terminal.close(), TerminalState::Closed);
    Ok(())
}

/// No timing heuristic: observe named process/stream boundaries, then exercise
/// both legal orderings. A final receipt cannot disappear between pages.
#[test]
fn input_half_close_is_idempotent_on_both_sides_of_process_exit() -> TestResult {
    for eof_before_exit in [false, true] {
        let dir = tempfile::tempdir()?;
        let mut pty = InteractivePty::spawn(&TerminalConfig::for_project(dir.path())?, 80, 24)?;
        pty.enqueue(b"printf '\\n%s%s\\n' R43_ TAIL; exit 19\n")?;
        if eof_before_exit {
            pty.end_input()?;
            pty.end_input()?;
            assert!(pty.enqueue(b"forbidden").is_err());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let last = loop {
            let r = pty.read(0, 1)?;
            if r.state == TerminalState::Exited {
                break r;
            }
            if Instant::now() >= deadline {
                return Err("missing final terminal receipt".into());
            }
            std::thread::yield_now();
        };
        assert_eq!(last.exit_code, Some(19));
        pty.end_input()?;
        pty.end_input()?;
        assert!(pty.enqueue(b"forbidden").is_err());
        let mut cursor = 0;
        let mut output = Vec::new();
        while cursor < last.produced_offset {
            let r = pty.read(cursor, 3)?;
            assert!(!r.gap && r.state == TerminalState::Exited && r.exit_code == Some(19));
            assert_eq!(r.produced_offset, last.produced_offset);
            assert!(r.next_offset > cursor);
            cursor = r.next_offset;
            output.extend(r.data);
        }
        assert!(output
            .split(|b| *b == b'\n')
            .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == b"R43_TAIL"));
        assert_eq!(pty.read(cursor, 3)?, pty.read(cursor, 3)?);
        assert_eq!(pty.close(), TerminalState::Closed);
        assert_eq!(pty.close(), TerminalState::Closed);
        assert_eq!(pty.exit_code(), Some(19));
    }
    Ok(())
}

#[test]
fn configured_account_shell_is_authoritative_and_unsafe_executable_is_rejected() -> TestResult {
    use nix::unistd::{geteuid, User};
    use std::os::unix::fs::PermissionsExt;
    let owner = User::from_uid(geteuid())?.ok_or("local account missing")?;
    let dir = tempfile::tempdir()?;
    let cfg = TerminalConfig::for_project(dir.path())?;
    let expected = if owner.shell.as_os_str().is_empty() {
        std::path::PathBuf::from("/bin/sh")
    } else {
        owner.shell
    };
    assert_eq!(cfg.program, expected);
    assert_eq!(cfg.cwd, dir.path().canonicalize()?);
    let invalid = dir.path().join("non-trusted-shell");
    // Deliberately only a non-executable synthetic fixture; never invoke it.
    std::fs::write(&invalid, b"not an executable")?;
    std::fs::set_permissions(&invalid, std::fs::Permissions::from_mode(0o666))?;
    assert!(InteractivePty::spawn(
        &TerminalConfig {
            program: invalid,
            cwd: cfg.cwd
        },
        80,
        24
    )
    .is_err());
    Ok(())
}

/// The acceptance runner gives this test process a synthetic HOME and rc with
/// an ll alias. The test is deliberately opt-in so normal unit runs do not
/// assume the user's real profile defines this command.
#[test]
fn configured_shell_uses_isolated_existing_alias_when_fixture_home_is_set() -> TestResult {
    if std::env::var_os("AGENTLINK_TEST_ISOLATED_SHELL_ALIAS").is_none() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let cfg = TerminalConfig::for_project(dir.path())?;
    let mut terminal = InteractivePty::spawn(&cfg, 80, 24)?;
    terminal.enqueue(b"ll\n")?;
    let mut cursor = 0;
    read_until(&mut terminal, &mut cursor, "AGENTLINK_ALIAS_OK")?;
    terminal.enqueue(b"printf '\\n%s%s\\n' REAL_ SHELL_OK\n")?;
    read_until(&mut terminal, &mut cursor, "REAL_SHELL_OK")?;
    assert_eq!(terminal.close(), TerminalState::Closed);
    Ok(())
}
