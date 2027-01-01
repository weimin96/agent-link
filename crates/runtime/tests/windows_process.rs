#![cfg(windows)]
use chrono::Utc;
use devbridge_domain::{DeviceId, RequestId, SessionId, TaskState};
use devbridge_runtime::{ExecutionConfig, ProcessRunner};
use devbridge_storage::{compute_request_digest, TargetStore};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::sync::watch;
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn shell() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let root = std::env::var_os("SystemRoot").ok_or("Windows system directory missing")?;
    let path = PathBuf::from(root).join("System32").join("cmd.exe");
    if !path.is_file() {
        return Err("Windows shell missing".into());
    }
    Ok(path)
}
async fn wait_for_file(path: &std::path::Path) -> TestResult {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}
#[tokio::test]
async fn windows_job_cancellation_stops_descendants_before_delayed_side_effect() -> TestResult {
    let dir = TempDir::new()?;
    std::fs::write(dir.path().join("parent.cmd"),"@echo off\r\nstart \"\" /b \"%SystemRoot%\\System32\\cmd.exe\" /D /C child.cmd\r\necho ready>ready.txt\r\n\"%SystemRoot%\\System32\\ping.exe\" -n 30 127.0.0.1 >nul\r\n")?;
    std::fs::write(
        dir.path().join("child.cmd"),
        "@echo off\r\n\"%SystemRoot%\\System32\\ping.exe\" -n 6 127.0.0.1 >nul\r\necho escaped>escaped.txt\r\n",
    )?;
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let digest = compute_request_digest("windows-fixture", &[]);
    let (task, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "windows-fixture",
        &digest,
        Utc::now(),
    )?;
    let accepted = store.approve_task(task.id, &digest, Utc::now())?;
    let running = store.claim_for_execution(accepted.id, accepted.revision, Utc::now())?;
    let (cancel, rx) = watch::channel(false);
    let program = shell()?.to_string_lossy().into_owned();
    let cwd = dir.path().to_path_buf();
    let run = tokio::spawn(async move {
        ProcessRunner::new(store)
            .run_task(
                running.id,
                running.revision,
                &program,
                &["/D".into(), "/C".into(), "parent.cmd".into()],
                Some(&cwd),
                &ExecutionConfig {
                    timeout: Duration::from_secs(30),
                    cancel_grace: Duration::from_secs(2),
                    max_output_bytes: 65536,
                },
                rx,
            )
            .await
    });
    wait_for_file(&dir.path().join("ready.txt")).await?;
    cancel.send(true)?;
    let done = tokio::time::timeout(Duration::from_secs(5), run).await???;
    assert_eq!(done.final_state, TaskState::Cancelled);
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(
        !dir.path().join("escaped.txt").exists(),
        "job descendant survived cancellation"
    );
    Ok(())
}
#[tokio::test]
async fn windows_job_waits_for_descendant_even_after_leader_exits() -> TestResult {
    let dir = TempDir::new()?;
    std::fs::write(
        dir.path().join("parent.cmd"),
        "@echo off\r\nstart \"\" /b \"%SystemRoot%\\System32\\cmd.exe\" /D /C child.cmd\r\nexit /b 0\r\n",
    )?;
    std::fs::write(
        dir.path().join("child.cmd"),
        "@echo off\r\n\"%SystemRoot%\\System32\\ping.exe\" -n 3 127.0.0.1 >nul\r\necho complete>complete.txt\r\n",
    )?;
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let digest = compute_request_digest("windows-fixture", &[]);
    let (task, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "windows-fixture",
        &digest,
        Utc::now(),
    )?;
    let accepted = store.approve_task(task.id, &digest, Utc::now())?;
    let running = store.claim_for_execution(accepted.id, accepted.revision, Utc::now())?;
    let (_cancel, rx) = watch::channel(false);
    let result = ProcessRunner::new(store)
        .run_task(
            running.id,
            running.revision,
            &shell()?.to_string_lossy(),
            &["/D".into(), "/C".into(), "parent.cmd".into()],
            Some(dir.path()),
            &ExecutionConfig {
                timeout: Duration::from_secs(10),
                cancel_grace: Duration::from_secs(2),
                max_output_bytes: 65536,
            },
            rx,
        )
        .await?;
    assert_eq!(result.final_state, TaskState::Succeeded);
    assert!(
        dir.path().join("complete.txt").is_file(),
        "leader exited before descendant completed"
    );
    Ok(())
}
