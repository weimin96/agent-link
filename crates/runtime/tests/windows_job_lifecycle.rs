#![cfg(windows)]
use chrono::Utc;
use devbridge_domain::{DeviceId, RequestId, SessionId, TaskState};
use devbridge_runtime::{ExecutionConfig, ProcessRunner};
use devbridge_storage::{compute_request_digest, TargetStore};
use std::{
    fs,
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;
type R = Result<(), Box<dyn std::error::Error>>;
const PREFIX: &str = "devbridge-native-job-fixture-";
const MARKER: &str = ".devbridge-qa-controlled-root";
fn inside_fixture() -> bool {
    let Ok(cwd) = std::env::current_dir().and_then(|p| p.canonicalize()) else {
        return false;
    };
    let Ok(base) = std::env::temp_dir().canonicalize() else {
        return false;
    };
    cwd.parent() == Some(base.as_path())
        && cwd
            .file_name()
            .and_then(|p| p.to_str())
            .is_some_and(|v| v.starts_with(PREFIX))
        && fs::read_to_string(cwd.join(MARKER))
            .is_ok_and(|s| s == "synthetic-windows-job-fixture-v1")
}
#[test]
#[ignore]
fn fixture_child() {
    if !inside_fixture() {
        return;
    }
    fs::write("child.tmp", std::process::id().to_string()).unwrap();
    fs::rename("child.tmp", "child.pid").unwrap();
    std::thread::sleep(Duration::from_secs(
        if fs::read_to_string("mode").unwrap() == "normal" {
            1
        } else {
            8
        },
    ));
    fs::write("completed", "child finished").unwrap();
}
#[test]
#[ignore]
// The normal fixture leader must exit without waiting for its descendant.
#[allow(clippy::zombie_processes)]
fn fixture_parent() {
    if !inside_fixture() {
        return;
    }
    let mut c = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "fixture_child", "--nocapture"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let t = std::time::Instant::now();
    while !std::path::Path::new("child.pid").exists() {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    if fs::read_to_string("mode").unwrap() != "normal" {
        let _ = c.wait();
    }
}
#[tokio::test]
async fn real_windows_job_all_endings() -> R {
    let powershell = std::path::Path::new(&std::env::var("SystemRoot")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut unrelated = tokio::process::Command::new(&powershell)
        .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 35"])
        .kill_on_drop(true)
        .spawn()?;
    for (ending, expected) in [
        ("normal", TaskState::Succeeded),
        ("cancel", TaskState::Cancelled),
        ("timeout", TaskState::Failed),
        ("disconnect", TaskState::Cancelled),
    ] {
        let tmp = tempfile::Builder::new().prefix(PREFIX).tempdir()?;
        let cwd = tmp.path().to_path_buf();
        fs::write(cwd.join(MARKER), "synthetic-windows-job-fixture-v1")?;
        fs::write(cwd.join("mode"), ending)?;
        let st = Arc::new(TargetStore::open(&cwd.join("target.sqlite"))?);
        let digest = compute_request_digest("job-qa", &[]);
        let (task, _) = st.register_task(
            DeviceId::new(),
            SessionId::new(),
            RequestId::new(),
            "job-qa",
            &digest,
            Utc::now(),
        )?;
        let ok = st.approve_task(task.id, &digest, Utc::now())?;
        let running = st.claim_for_execution(ok.id, ok.revision, Utc::now())?;
        let (tx, rx) = watch::channel(false);
        let s = st.clone();
        let dir = cwd.clone();
        let exe = std::env::current_exe()?.to_string_lossy().into_owned();
        let run = tokio::spawn(async move {
            ProcessRunner::new(s)
                .run_task(
                    running.id,
                    running.revision,
                    &exe,
                    &[
                        "--ignored".into(),
                        "--exact".into(),
                        "fixture_parent".into(),
                        "--nocapture".into(),
                    ],
                    Some(&dir),
                    &ExecutionConfig {
                        timeout: Duration::from_secs(if ending == "timeout" { 3 } else { 12 }),
                        cancel_grace: Duration::from_secs(3),
                        max_output_bytes: 8192,
                    },
                    rx,
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !cwd.join("child.pid").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        let pid = fs::read_to_string(cwd.join("child.pid"))?.parse::<u32>()?;
        match ending {
            "cancel" => tx.send(true)?,
            "disconnect" => drop(tx),
            _ => {}
        };
        let done = tokio::time::timeout(Duration::from_secs(15), run).await???;
        let persisted = st.get_task(task.id)?.ok_or("no receipt")?.state;
        let pid_query = format!(
            "if(Get-Process -Id {pid} -ErrorAction SilentlyContinue){{exit 20}} else {{exit 21}}"
        );
        let observed = Command::new(&powershell)
            .args(["-NoProfile", "-Command", &pid_query])
            .status()?
            .code();
        let still_running = match observed {
            Some(20) => true,
            Some(21) => false,
            other => {
                return Err(format!("PID probe did not report an observation: {other:?}").into())
            }
        };
        eprintln!("ending={ending} result={:?} persisted={persisted:?} child_alive={still_running} independent_alive={}",done.final_state,unrelated.try_wait()?.is_none());
        assert_eq!(done.final_state, expected);
        assert_eq!(persisted, expected);
        assert!(!still_running);
        assert!(unrelated.try_wait()?.is_none());
        assert_eq!(cwd.join("completed").exists(), ending == "normal");
    }
    unrelated.kill().await?;
    Ok(())
}
