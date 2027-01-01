#![cfg(unix)]
use nix::{
    sys::signal::{killpg, Signal},
    unistd::Pid,
};
use serde_json::Value;
use std::{os::unix::process::CommandExt, process::Command};

#[test]
fn explicit_background_core_survives_launcher_group_and_stops_only_when_idle(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::Builder::new()
        .prefix("db-lifetime-")
        .tempdir_in("/tmp")?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let socket = dir.path().join("local.sock");
    let cli = env!("CARGO_BIN_EXE_agentlink");
    let call = |args: &[&str]| -> Result<Value, Box<dyn std::error::Error>> {
        let out = Command::new(cli)
            .args(args)
            .arg("--socket")
            .arg(&socket)
            .arg("--json")
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "{} {}",
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout)
            )
            .into());
        }
        Ok(serde_json::from_slice(&out.stdout)?)
    };
    // Keep the owning group leader alive until readiness has been acknowledged.
    // The synthetic launcher never sends a signal to a PID after reaping it.
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
    };
    let mut shell = Command::new("/bin/sh")
        .process_group(0)
        .args([
            "-c",
            r#""$1" daemon --background --socket "$2" --json && printf 'READY\n' && read waiting"#,
            "launcher",
            cli,
        ])
        .arg(&socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = BufReader::new(shell.stdout.take().ok_or("launcher output missing")?);
    let mut line = String::new();
    assert!(out.read_line(&mut line)? > 0);
    assert_eq!(
        serde_json::from_str::<Value>(&line)?["data"]["state"],
        "ready"
    );
    line.clear();
    out.read_line(&mut line)?;
    assert_eq!(line.trim(), "READY");
    assert!(shell.try_wait()?.is_none());
    // Signal exactly the separate launcher process group. The shell builtin
    // kill does not consistently accept the "-- -PGID" syntax on Unix.
    let pgid = i32::try_from(shell.id())?;
    assert!(pgid > 0);
    killpg(Pid::from_raw(pgid), Signal::SIGHUP)?;
    assert!(!shell.wait()?.success());
    // Probe before using --background again: a fresh core must not mask a crash.
    assert_eq!(call(&["session", "list"])?["ok"], true);
    let again = call(&["daemon", "--background"])?;
    let list = call(&["session", "list"])?;
    assert_eq!(again["ok"], true);
    assert_eq!(list["ok"], true);
    assert_eq!(call(&["daemon", "--stop-idle"])?["ok"], true);
    Ok(())
}
