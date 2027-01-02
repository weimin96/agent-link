#![cfg(windows)]
// End-to-end Windows ConPTY tests with a synthetic raw-console child. These
// exercise only temporary project directories, loopback-less local pipes, and
// exact process cleanup owned by the test Job Object.
use agentlink_runtime::TerminalConfig;
use process_wrap::std::{ChildWrapper, CommandWrap, CreationFlags, JobObject, KillOnDrop};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
type TestResult = Result<(), Box<dyn std::error::Error>>;
type Frame = std::io::Result<(u8, Vec<u8>)>;
type Helper = (
    Box<dyn ChildWrapper>,
    std::process::ChildStdin,
    mpsc::Receiver<Frame>,
);

fn send(w: &mut impl Write, kind: u8, body: &[u8]) -> std::io::Result<()> {
    w.write_all(&((body.len() + 1) as u32).to_le_bytes())?;
    w.write_all(&[kind])?;
    w.write_all(body)?;
    w.flush()
}
fn receive(r: &mut impl Read) -> Frame {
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
fn helper(project: &Path) -> Result<Helper, Box<dyn std::error::Error>> {
    let executable = std::env::var_os("AGENTLINK_NATIVE_TEST_BINARY")
        .unwrap_or_else(|| std::ffi::OsString::from(env!("CARGO_BIN_EXE_agentlink")));
    let mut cmd = Command::new(executable);
    cmd.arg("--agentlink-conpty-helper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = CommandWrap::from(cmd)
        .wrap(CreationFlags(0x0800_0000))
        .wrap(JobObject)
        .wrap(KillOnDrop)
        .spawn()?;
    let mut writer = child.stdin().take().ok_or("helper stdin")?;
    let reader = child.stdout().take().ok_or("helper stdout")?;
    let config = TerminalConfig::for_project(project)?;
    send(
        &mut writer,
        1,
        &serde_json::to_vec(&serde_json::json!({"config":config,"cols":80,"rows":24}))?,
    )?;
    // Bounded channel: when the test stops consuming, the reader thread
    // blocks and the helper's stdout pipe really fills (real backpressure).
    let (tx, rx) = mpsc::sync_channel(1);
    let mut reader = reader;
    std::thread::spawn(move || loop {
        let item = receive(&mut reader);
        let failed = item.is_err();
        if tx.send(item).is_err() || failed {
            break;
        }
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let (kind, _) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        if kind == 14 {
            return Err("helper failed during startup".into());
        }
        if kind == 10 {
            break;
        }
    }
    Ok((child, writer, rx))
}

fn fixture_exe(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let source = root.join("conpty_raw_child.cs");
    let exe = root.join("conpty_raw_child.exe");
    std::fs::write(&source, include_str!("fixtures/conpty_raw_child.cs"))?;
    let system_root = std::env::var_os("SystemRoot").ok_or("Windows system root missing")?;
    let compiler = PathBuf::from(system_root)
        .join("Microsoft.NET")
        .join("Framework64")
        .join("v4.0.30319")
        .join("csc.exe");
    if !compiler.is_file() {
        return Err(format!("C# compiler missing: {}", compiler.display()).into());
    }
    let output = Command::new(&compiler)
        .current_dir(root)
        .args(["/nologo", "/target:exe", "/optimize+"])
        .args([
            "/out:conpty_raw_child.exe",
            "/r:System.dll",
            "conpty_raw_child.cs",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "fixture compile failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(exe)
}

fn wait_marker(
    rx: &mpsc::Receiver<Frame>,
    output: &mut Vec<u8>,
    marker: &[u8],
    timeout: Duration,
) -> TestResult {
    let deadline = Instant::now() + timeout;
    loop {
        if output.windows(marker.len()).any(|part| part == marker) {
            return Ok(());
        }
        let (kind, bytes) =
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(frame) => frame?,
                Err(error) => {
                    let tail_start = output.len().saturating_sub(400);
                    return Err(format!(
                    "timed out waiting for marker {:?}: {error}; output_len={} output_tail={:?}",
                    String::from_utf8_lossy(marker),
                    output.len(),
                    String::from_utf8_lossy(&output[tail_start..])
                )
                    .into());
                }
            };
        match kind {
            11 => output.extend(bytes),
            12 => {
                return Err(format!(
                    "shell exited before marker {}; output_len={} output_tail={:?}",
                    String::from_utf8_lossy(marker),
                    output.len(),
                    String::from_utf8_lossy(&output[output.len().saturating_sub(400)..])
                )
                .into())
            }
            14 => return Err("helper failed while waiting for marker".into()),
            _ => {}
        }
    }
}
fn collect_to_exit(
    rx: &mpsc::Receiver<Frame>,
    output: &mut Vec<u8>,
    timeout: Duration,
) -> Result<u32, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + timeout;
    loop {
        let (kind, bytes) =
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        match kind {
            11 => output.extend(bytes),
            12 => {
                let bytes: [u8; 4] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "invalid exit frame length")?;
                return Ok(u32::from_le_bytes(bytes));
            }
            14 => return Err("helper failed before shell exit".into()),
            _ => {}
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

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    let bit_len = (message.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for block in message.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (index, chunk) in block.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes(chunk.try_into().unwrap_or([0; 4]));
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for index in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let temp1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let temp2 = s0.wrapping_add(maj);
            v[7] = v[6];
            v[6] = v[5];
            v[5] = v[4];
            v[4] = v[3].wrapping_add(temp1);
            v[3] = v[2];
            v[2] = v[1];
            v[1] = v[0];
            v[0] = temp1.wrapping_add(temp2);
        }
        for (slot, value) in h.iter_mut().zip(v) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(out, "{word:08x}");
    }
    out
}

#[test]
fn paused_stdin_receives_two_max_chunks_exact_sha256_without_echo() -> TestResult {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let root = tempfile::tempdir()?;
    let exe = fixture_exe(root.path())?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    let received = root.path().join("received-16k.bin");
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let input: Vec<u8> = (0..16 * 1024)
        .map(|i| alphabet[i % alphabet.len()])
        .collect();
    let command = format!(
        "\"{}\" raw 900 {} \"{}\"\r",
        exe.display(),
        input.len(),
        received.display()
    );
    send(&mut writer, 2, command.as_bytes())?;
    let mut output = Vec::new();
    wait_marker(&rx, &mut output, b"RAW_READY", Duration::from_secs(8))?;
    let after_ready = output.len();
    send(&mut writer, 2, &input[..8192])?;
    std::thread::sleep(Duration::from_millis(250));
    send(&mut writer, 2, &input[8192..])?;
    wait_marker(&rx, &mut output, b"RAW_DONE 16384", Duration::from_secs(25))?;
    let bytes = std::fs::read(&received)?;
    assert_eq!(bytes.len(), input.len(), "received length differs");
    assert!(
        bytes == input,
        "16 KiB input order/content changed: received_sha256={} expected_sha256={}",
        sha256_hex(&bytes),
        sha256_hex(&input)
    );
    assert_eq!(sha256_hex(&bytes), sha256_hex(&input));
    assert!(
        !output[after_ready..]
            .windows(64)
            .any(|window| window == &input[..64]),
        "raw input was echoed into terminal output"
    );
    send(&mut writer, 2, b"exit 0\r")?;
    let code = collect_to_exit(&rx, &mut output, Duration::from_secs(8))?;
    assert_eq!(code, 0);
    wait_job(&mut *child)?;
    Ok(())
}

#[test]
fn utf8_paste_long_line_resize_and_console_size() -> TestResult {
    let root = tempfile::tempdir()?;
    let exe = fixture_exe(root.path())?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    let mut resize = 9u64.to_le_bytes().to_vec();
    resize.extend(120u16.to_le_bytes());
    resize.extend(32u16.to_le_bytes());
    send(&mut writer, 3, &resize)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let (kind, ack) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        if kind == 14 {
            return Err("helper failed during resize".into());
        }
        if kind == 13 {
            assert_eq!(ack[..8], 9u64.to_le_bytes());
            assert_eq!(ack[8], 1);
            break;
        }
    }
    let phrase = "中文终端输入校验";
    let mut first = Vec::new();
    for _ in 0..300 {
        first.extend_from_slice(phrase.as_bytes());
    }
    let mut second = Vec::new();
    for _ in 0..100 {
        second.extend_from_slice(phrase.as_bytes());
    }
    second.extend(std::iter::repeat_n(b'L', 3000));
    assert!(first.len() <= 8192 && second.len() <= 8192);
    let total = first.len() + second.len();
    let received = root.path().join("received-utf8.bin");
    send(
        &mut writer,
        2,
        format!(
            "\"{}\" raw 0 {} \"{}\"\r",
            exe.display(),
            total,
            received.display()
        )
        .as_bytes(),
    )?;
    let mut output = Vec::new();
    wait_marker(&rx, &mut output, b"RAW_READY", Duration::from_secs(8))?;
    let after_ready = output.len();
    send(&mut writer, 2, &first)?;
    std::thread::sleep(Duration::from_millis(100));
    send(&mut writer, 2, &second)?;
    if let Err(error) = wait_marker(
        &rx,
        &mut output,
        format!("RAW_DONE {total}").as_bytes(),
        Duration::from_secs(25),
    ) {
        let captured = std::fs::read(&received).unwrap_or_default();
        let hex = captured
            .iter()
            .take(48)
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(format!(
            "{error}; captured_len={} captured_head={:?} captured_hex={hex}",
            captured.len(),
            String::from_utf8_lossy(&captured[..captured.len().min(120)])
        )
        .into());
    }
    let mut expected = first;
    expected.extend_from_slice(&second);
    let bytes = std::fs::read(&received)?;
    assert!(
        bytes == expected,
        "UTF-8 paste / long line was altered: received_len={} expected_len={} received_sha256={} expected_sha256={}",
        bytes.len(),
        expected.len(),
        sha256_hex(&bytes),
        sha256_hex(&expected)
    );
    assert_eq!(sha256_hex(&bytes), sha256_hex(&expected));
    assert!(
        !output[after_ready..]
            .windows(phrase.len())
            .any(|window| window == phrase.as_bytes()),
        "raw UTF-8 input was echoed"
    );
    send(
        &mut writer,
        2,
        format!("\"{}\" size\r", exe.display()).as_bytes(),
    )?;
    wait_marker(&rx, &mut output, b"SIZE 120 32", Duration::from_secs(8))?;
    send(&mut writer, 2, b"exit 0\r")?;
    let code = collect_to_exit(&rx, &mut output, Duration::from_secs(8))?;
    assert_eq!(code, 0);
    wait_job(&mut *child)?;
    Ok(())
}

#[test]
fn input_end_after_flood_command_preserves_output_tail_and_exit_receipt() -> TestResult {
    let root = tempfile::tempdir()?;
    let exe = fixture_exe(root.path())?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    let lines = 4000usize;
    let tail = "TAIL_MARKER_ALP_7d91";
    // The marker is assembled from two arguments inside the child so the
    // echoed command line cannot satisfy the wait early.
    send(
        &mut writer,
        2,
        format!(
            "\"{}\" flood {lines} \"TAIL_MARKER_ALP_\" \"7d91\"\r",
            exe.display()
        )
        .as_bytes(),
    )?;
    // Half-close the input side right after the queued command, then delay
    // reading so output backpressure is real while the shell reaches EOF.
    send(&mut writer, 4, b"")?;
    std::thread::sleep(Duration::from_millis(300));
    let mut output = Vec::new();
    let mut shell_exit = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    let exit_code = loop {
        let (kind, bytes) =
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        match kind {
            11 => output.extend(bytes),
            15 => {
                let value: [u8; 4] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "invalid shell exit frame")?;
                shell_exit = Some(u32::from_le_bytes(value));
            }
            12 => {
                let value: [u8; 4] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "invalid exit frame")?;
                break u32::from_le_bytes(value);
            }
            14 => return Err("helper failed while draining final output".into()),
            _ => {}
        }
    };
    let text = String::from_utf8_lossy(&output);
    assert!(
        text.contains(tail),
        "final output tail lost after input half-close; output_len={} tail={:?}",
        output.len(),
        &text[text.len().saturating_sub(400)..]
    );
    assert_eq!(
        text.matches("FLOOD-LINE-").count(),
        lines,
        "output lost or duplicated lines while EOF raced with backpressure"
    );
    assert_eq!(exit_code, shell_exit.unwrap_or(exit_code));
    eprintln!("conpty input-end shell exit code: {exit_code} (0x{exit_code:08x})");
    wait_job(&mut *child)?;
    Ok(())
}

#[test]
fn abnormal_exit_and_natural_exit_receipts_and_job_cleanup() -> TestResult {
    let root = tempfile::tempdir()?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    send(&mut writer, 2, b"exit 37\r")?;
    // Keep the helper's command pipe open until the shell receipt arrives:
    // stdin EOF is parent revocation, not an ordinary way to end a shell.
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut shell_exit = None;
    let mut exit_code = None;
    while exit_code.is_none() {
        let (kind, bytes) =
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        match kind {
            11 => output.extend(bytes),
            15 => {
                let value: [u8; 4] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "invalid shell exit frame")?;
                shell_exit = Some(u32::from_le_bytes(value));
            }
            12 => {
                let value: [u8; 4] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "invalid exit frame")?;
                exit_code = Some(u32::from_le_bytes(value));
            }
            14 => return Err("helper failed on abnormal shell exit".into()),
            _ => {}
        }
    }
    assert_eq!(shell_exit, Some(37));
    assert_eq!(exit_code, Some(37));
    wait_job(&mut *child)?;

    std::fs::write(
        root.path().join("child.cmd"),
        "@echo off\r\n\"%SystemRoot%\\System32\\ping.exe\" -n 5 127.0.0.1 >nul\r\necho escaped>escaped.txt\r\n",
    )?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    send(&mut writer, 2, b"start \"\" /b cmd.exe /D /C child.cmd\r")?;
    send(&mut writer, 2, b"echo ready>ready.txt\r")?;
    let ready = root.path().join("ready.txt");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !ready.is_file() {
        if Instant::now() >= deadline {
            return Err("background descendant did not start".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    send(&mut writer, 2, b"exit 0\r")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut output = Vec::new();
    let mut shell_exit = None;
    let mut exit_code = None;
    while exit_code.is_none() {
        let (kind, bytes) =
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        match kind {
            11 => output.extend(bytes),
            15 => {
                let value: [u8; 4] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "invalid shell exit frame")?;
                shell_exit = Some(u32::from_le_bytes(value));
            }
            12 => {
                let value: [u8; 4] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "invalid exit frame")?;
                exit_code = Some(u32::from_le_bytes(value));
            }
            14 => return Err("helper failed on natural shell exit".into()),
            _ => {}
        }
    }
    assert_eq!(shell_exit, Some(0));
    assert_eq!(exit_code, Some(0));
    wait_job(&mut *child)?;
    std::thread::sleep(Duration::from_secs(6));
    assert!(
        !root.path().join("escaped.txt").exists(),
        "background descendant survived natural shell exit"
    );
    Ok(())
}

#[test]
fn helper_close_under_full_input_pipe_is_prompt() -> TestResult {
    let root = tempfile::tempdir()?;
    let exe = fixture_exe(root.path())?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    send(
        &mut writer,
        2,
        format!(
            "\"{}\" raw 5000 65536 \"{}\"\r",
            exe.display(),
            root.path().join("sink.bin").display()
        )
        .as_bytes(),
    )?;
    let mut output = Vec::new();
    wait_marker(&rx, &mut output, b"RAW_READY", Duration::from_secs(8))?;
    let (done_tx, done_rx) = mpsc::channel();
    let producer = std::thread::spawn(move || {
        let chunk = vec![b'x'; 8192];
        let mut sent = 0usize;
        for _ in 0..128 {
            if send(&mut writer, 2, &chunk).is_err() {
                break;
            }
            sent += chunk.len();
        }
        let _ = done_tx.send(sent);
    });
    std::thread::sleep(Duration::from_millis(400));
    let started = Instant::now();
    child.start_kill()?;
    wait_job(&mut *child)?;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "helper close waited for the full input pipe: {:?}",
        started.elapsed()
    );
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "input producer stayed blocked after helper kill")?;
    producer.join().map_err(|_| "input producer panicked")?;
    Ok(())
}

#[test]
fn continuous_output_tail_and_line_count_survive_backpressure_delay() -> TestResult {
    let root = tempfile::tempdir()?;
    let exe = fixture_exe(root.path())?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    let tail = "TAIL_MARKER_ALP_7d91";
    let lines = 8000usize;
    send(
        &mut writer,
        2,
        format!(
            "\"{}\" flood {lines} \"TAIL_MARKER_ALP_\" \"7d91\"\r",
            exe.display()
        )
        .as_bytes(),
    )?;
    std::thread::sleep(Duration::from_millis(300));
    let mut output = Vec::new();
    wait_marker(&rx, &mut output, tail.as_bytes(), Duration::from_secs(30))?;
    let text = String::from_utf8_lossy(&output);
    assert_eq!(
        text.matches("FLOOD-LINE-").count(),
        lines,
        "continuous output lost or duplicated lines"
    );
    assert!(text.contains(tail));
    send(&mut writer, 2, b"exit 0\r")?;
    let code = collect_to_exit(&rx, &mut output, Duration::from_secs(10))?;
    assert_eq!(code, 0);
    wait_job(&mut *child)?;
    Ok(())
}

fn helper_tree_cpu(root: &Path, pid: u32) -> Result<(f64, f64), Box<dyn std::error::Error>> {
    let system_root = std::env::var_os("SystemRoot").ok_or("Windows system root missing")?;
    let powershell = PathBuf::from(system_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let script = root.join("helper-tree-cpu.ps1");
    std::fs::write(
        &script,
        r#"param([int]$Root)
$ErrorActionPreference = 'Stop'
$all = Get-CimInstance Win32_Process
$children = @{}
foreach ($p in $all) {
  $pp = [int]$p.ParentProcessId
  if (-not $children.ContainsKey($pp)) { $children[$pp] = New-Object System.Collections.ArrayList }
  [void]$children[$pp].Add([int]$p.ProcessId)
}
$ids = @($Root)
for ($i = 0; $i -lt $ids.Count; $i++) {
  $cur = $ids[$i]
  if ($children.ContainsKey($cur)) {
    foreach ($c in $children[$cur]) {
      if ($c -ne $Root -and $ids -notcontains $c) { $ids += $c }
    }
  }
}
$tree = 0.0
$self = 0.0
foreach ($procId in $ids) {
  try {
    $x = Get-Process -Id $procId -ErrorAction Stop
    $t = $x.TotalProcessorTime.TotalSeconds
    $tree += $t
    if ($procId -eq $Root) { $self = $t }
  } catch { }
}
[Console]::WriteLine([string]::Format([Globalization.CultureInfo]::InvariantCulture, '{0:F6} {1:F6}', $tree, $self))
"#,
    )?;
    let output = Command::new(&powershell)
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "CPU probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace();
    let tree: f64 = parts
        .next()
        .ok_or("missing tree cpu")?
        .parse()
        .map_err(|_| format!("invalid tree cpu probe output: {text}"))?;
    let own: f64 = parts
        .next()
        .ok_or("missing helper cpu")?
        .parse()
        .map_err(|_| format!("invalid helper cpu probe output: {text}"))?;
    Ok((tree, own))
}

#[test]
fn helper_idle_vs_active_cpu_time_has_no_fixed_wake_loop() -> TestResult {
    let root = tempfile::tempdir()?;
    let exe = fixture_exe(root.path())?;
    let (mut child, mut writer, rx) = helper(root.path())?;
    let helper_pid = child.id();
    let (idle_tree_a, idle_self_a) = helper_tree_cpu(root.path(), helper_pid)?;
    std::thread::sleep(Duration::from_millis(2200));
    let (idle_tree_b, idle_self_b) = helper_tree_cpu(root.path(), helper_pid)?;
    let idle_tree = (idle_tree_b - idle_tree_a).max(0.0);
    let idle_self = (idle_self_b - idle_self_a).max(0.0);
    let tail = "CPU_ACTIVE_TAIL";
    let lines = 12000usize;
    send(
        &mut writer,
        2,
        format!(
            "\"{}\" flood {lines} \"CPU_ACTIVE_\" \"TAIL\"\r",
            exe.display()
        )
        .as_bytes(),
    )?;
    let mut output = Vec::new();
    wait_marker(&rx, &mut output, tail.as_bytes(), Duration::from_secs(30))?;
    let (active_tree_b, active_self_b) = helper_tree_cpu(root.path(), helper_pid)?;
    let active_tree = (active_tree_b - idle_tree_b).max(0.0);
    let active_self = (active_self_b - idle_self_b).max(0.0);
    eprintln!(
        "conpty helper cpu delta seconds: idle_tree={idle_tree:.6} idle_self={idle_self:.6} active_tree={active_tree:.6} active_self={active_self:.6}"
    );
    assert!(
        idle_tree <= 0.15,
        "idle helper tree consumed too much CPU: {idle_tree}"
    );
    assert!(
        active_tree > idle_tree + 0.05,
        "active helper tree CPU did not exceed idle: idle={idle_tree} active={active_tree}"
    );
    assert!(
        active_self > idle_self,
        "active helper process CPU did not exceed idle: idle={idle_self} active={active_self}"
    );
    send(&mut writer, 2, b"exit 0\r")?;
    let code = collect_to_exit(&rx, &mut output, Duration::from_secs(10))?;
    assert_eq!(code, 0);
    wait_job(&mut *child)?;
    Ok(())
}
