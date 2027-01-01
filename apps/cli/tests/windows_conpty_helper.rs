#![cfg(windows)]
use devbridge_runtime::TerminalConfig;
use process_wrap::std::{ChildWrapper, CommandWrap, CreationFlags, JobObject, KillOnDrop};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn send(w: &mut impl Write, kind: u8, body: &[u8]) -> std::io::Result<()> {
    w.write_all(&((body.len() + 1) as u32).to_le_bytes())?;
    w.write_all(&[kind])?;
    w.write_all(body)?;
    w.flush()
}
fn receive(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut size = [0; 4];
    r.read_exact(&mut size)?;
    let n = u32::from_le_bytes(size) as usize;
    if n == 0 || n > 32768 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0; n];
    r.read_exact(&mut buf)?;
    Ok((buf[0], buf[1..].to_vec()))
}
fn frame_with_deadline(
    rx: &mpsc::Receiver<std::io::Result<(u8, Vec<u8>)>>,
    kind: u8,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let (actual, data) =
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        if actual == 14 {
            return Err("native helper returned error".into());
        }
        if actual == kind {
            return Ok(data);
        }
    }
}
type HelperProcess = (
    Box<dyn ChildWrapper>,
    std::process::ChildStdin,
    mpsc::Receiver<std::io::Result<(u8, Vec<u8>)>>,
);
fn helper(project: &std::path::Path) -> Result<HelperProcess, Box<dyn std::error::Error>> {
    // A cross-compiled test harness may run on a separate physical Windows host.
    // Explicitly name the already verified production CLI on that host.
    let executable = std::env::var_os("DEVBRIDGE_NATIVE_TEST_BINARY")
        .unwrap_or_else(|| std::ffi::OsString::from(env!("CARGO_BIN_EXE_agentlink")));
    let mut cmd = Command::new(executable);
    cmd.env("DEVBRIDGE_TEST_NOT_INHERITED", "synthetic")
        .arg("--devbridge-conpty-helper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = CommandWrap::from(cmd)
        .wrap(CreationFlags(0x0800_0000))
        .wrap(JobObject)
        .wrap(KillOnDrop)
        .spawn()?;
    let mut writer = child.stdin().take().ok_or("helper stdin")?;
    let mut reader = child.stdout().take().ok_or("helper stdout")?;
    let config = TerminalConfig::for_project(project)?;
    send(
        &mut writer,
        1,
        &serde_json::to_vec(&serde_json::json!({"config":config,"cols":80,"rows":24}))?,
    )?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || loop {
        let item = receive(&mut reader);
        let failed = item.is_err();
        if tx.send(item).is_err() || failed {
            break;
        }
    });
    frame_with_deadline(&rx, 10)?;
    Ok((child, writer, rx))
}
/// Confirm the approved directory *before* creating any fixture output file.
fn assert_project_cwd(
    root: &std::path::Path,
    writer: &mut impl Write,
    rx: &mpsc::Receiver<std::io::Result<(u8, Vec<u8>)>>,
) -> TestResult {
    let canonical = root.canonicalize()?;
    let path = canonical.to_string_lossy();
    let expected = path.strip_prefix(r"\\?\").unwrap_or(&path).to_lowercase();
    send(writer, 2, b"cd\r\n")?;
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let frame = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let (kind, bytes) = match frame {
            Ok(frame) => frame?,
            Err(error) => {
                let cursor_query = output.windows(4).any(|part| part == b"\x1b[6n");
                return Err(format!("ConPTY approved cwd not confirmed: {error}; cursor_query={cursor_query}; output_bytes={}", output.len()).into());
            }
        };
        if kind == 14 {
            return Err("native helper returned error".into());
        }
        if kind == 11 {
            output.extend(bytes);
            let text = String::from_utf8_lossy(&output).to_lowercase();
            if text.contains(&expected) {
                assert!(
                    !output.windows(4).any(|part| part == b"\x1b[6n"),
                    "startup cursor request leaked to controller"
                );
                return Ok(());
            }
        }
    }
}

fn wait_job(child: &mut dyn ChildWrapper) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("job did not settle".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn real_windows_conpty_startup_without_controller_cursor_reply() -> TestResult {
    let root = tempfile::tempdir()?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    assert_project_cwd(root.path(), &mut writer, &rx)?;
    // This is the same raw command path as a real approved remote terminal.
    // The test never answers an output escape sequence or invents a READY.
    send(
        &mut writer,
        2,
        b"echo DEVBRIDGE-CONPTY-PROBE-42>startup.txt\r\ntype startup.txt\r\nexit 0\r\n",
    )?;
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let frame = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let (kind, bytes) = match frame {
            Ok(frame) => frame?,
            Err(error) => {
                let cursor_query = output.windows(4).any(|part| part == b"\x1b[6n");
                return Err(format!("ConPTY startup did not complete: {error}; cursor_query={cursor_query}; output_bytes={}", output.len()).into());
            }
        };
        match kind {
            11 => output.extend(bytes),
            12 => {
                assert_eq!(bytes, 0u32.to_le_bytes());
                break;
            }
            14 => return Err("helper failed".into()),
            _ => {}
        }
    }
    assert!(String::from_utf8_lossy(&output).contains("DEVBRIDGE-CONPTY-PROBE-42"));
    assert_eq!(
        std::fs::read_to_string(root.path().join("startup.txt"))?.trim(),
        "DEVBRIDGE-CONPTY-PROBE-42"
    );
    assert!(
        !output.windows(4).any(|part| part == b"\x1b[6n"),
        "startup cursor query leaked to remote controller"
    );
    wait_job(&mut *child)?;
    Ok(())
}

#[test]
fn real_windows_conpty_exposes_only_expected_os_paths() -> TestResult {
    let root = tempfile::tempdir()?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    assert_project_cwd(root.path(), &mut writer, &rx)?;
    // No network, SSH login, secret reads or remote effects. Verify actual
    // shell inheritance and that unrelated parent variables remain excluded.
    send(&mut writer, 2, b"if not defined SystemDrive exit 21\r\nif not defined ProgramData exit 22\r\nif not defined ALLUSERSPROFILE exit 23\r\nif defined DEVBRIDGE_TEST_NOT_INHERITED exit 24\r\nexit 0\r\n")?;
    let exit = frame_with_deadline(&rx, 12)?;
    assert_eq!(exit, 0u32.to_le_bytes());
    wait_job(&mut *child)?;
    Ok(())
}
#[test]
fn real_windows_conpty_negotiated_controller_line_ending() -> TestResult {
    let root = tempfile::tempdir()?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    assert_project_cwd(root.path(), &mut writer, &rx)?;
    // Exercise the same line-ending selection advertised by Windows
    // TerminalOpened receipts; raw byte input is not transformed.
    let ending = devbridge_protocol::TerminalLineEnding::for_current_platform();
    assert_eq!(ending, devbridge_protocol::TerminalLineEnding::Cr);
    let command = format!(
        "echo DEVBRIDGE-LINE-ENTER>line-confirmed.txt{}",
        ending.as_str()
    );
    send(&mut writer, 2, command.as_bytes())?;
    let witness = root.path().join("line-confirmed.txt");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !witness.exists() {
        if Instant::now() >= deadline {
            return Err("negotiated controller Enter was not processed on Windows".into());
        }
        if let Ok(frame) = rx.recv_timeout(Duration::from_millis(100)) {
            let (kind, _) = frame?;
            if kind == 14 {
                return Err("native helper returned error".into());
            }
        }
    }
    assert_eq!(
        std::fs::read_to_string(&witness)?.trim(),
        "DEVBRIDGE-LINE-ENTER"
    );
    send(&mut writer, 2, b"exit 0\r\n")?;
    let exit = frame_with_deadline(&rx, 12)?;
    assert_eq!(exit, 0u32.to_le_bytes());
    wait_job(&mut *child)?;
    Ok(())
}

#[test]
fn real_windows_conpty_helper_utf8_resize_and_shell_exit() -> TestResult {
    let root = tempfile::tempdir()?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    assert_project_cwd(root.path(), &mut writer, &rx)?;
    let mut resize = 7u64.to_le_bytes().to_vec();
    resize.extend(105u16.to_le_bytes());
    resize.extend(35u16.to_le_bytes());
    send(&mut writer, 3, &resize)?;
    let ack = frame_with_deadline(&rx, 13)?;
    assert_eq!(ack[..8], 7u64.to_le_bytes());
    assert_eq!(ack[8], 1);
    send(
        &mut writer,
        2,
        "echo 真实终端测试\r\necho CONPTY-READY-42>verified.txt\r\ntype verified.txt\r\nexit 0\r\n"
            .as_bytes(),
    )?;
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let (kind, bytes) =
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        match kind {
            11 => output.extend(bytes),
            12 => {
                assert_eq!(bytes, 0u32.to_le_bytes());
                break;
            }
            14 => return Err("helper failed".into()),
            _ => {}
        }
    }
    let text = String::from_utf8_lossy(&output);
    assert!(text.contains("真实终端测试") && text.contains("CONPTY-READY-42"));
    wait_job(&mut *child)?;
    assert_eq!(
        std::fs::read_to_string(root.path().join("verified.txt"))?.trim(),
        "CONPTY-READY-42"
    );
    Ok(())
}
#[test]
fn real_windows_conpty_job_stops_background_descendant() -> TestResult {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("child.cmd"),"@echo off\r\n\"%SystemRoot%\\System32\\ping.exe\" -n 6 127.0.0.1 >nul\r\necho escaped>escaped.txt\r\n")?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    assert_project_cwd(root.path(), &mut writer, &rx)?;
    send(
        &mut writer,
        2,
        b"start \"\" /b cmd.exe /D /C child.cmd\r\necho CONPTY-JOB-READY\r\n",
    )?;
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let (kind, bytes) =
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        if kind == 11 {
            output.extend(bytes);
            if String::from_utf8_lossy(&output).contains("\r\nCONPTY-JOB-READY") {
                break;
            }
        }
        if kind == 14 {
            return Err("helper failed".into());
        }
    }
    child.start_kill()?;
    wait_job(&mut *child)?;
    std::thread::sleep(Duration::from_secs(6));
    assert!(
        !root.path().join("escaped.txt").exists(),
        "ConPTY background process survived"
    );
    Ok(())
}
