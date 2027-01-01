use agentlink_domain::{Capability, DeviceId, ErrorCode, RequestId, SessionId, TaskState};
use agentlink_runtime::{
    ensure_pty_allowed, redact_sensitive_output, ExecutionConfig, ProcessRunner,
};
#[cfg(unix)]
use agentlink_runtime::{ActionDefinition, ActionRegistry, PtySession};
use agentlink_storage::{compute_request_digest, TargetStore};
use agentlink_transport::{TransportCapabilities, TransportMode};
use chrono::Utc;
use std::collections::BTreeSet;
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::watch;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[cfg(unix)]
#[tokio::test]
async fn b02_predefined_build_action_produces_artifact_and_deny_has_zero_side_effects() -> TestResult
{
    let dir = TempDir::new()?;
    let artifact = dir.path().join("build-artifact.txt");
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let runner = ProcessRunner::new(Arc::clone(&store));

    let mut registry = ActionRegistry::new();
    registry.register(ActionDefinition {
        name: "build-fixture".to_owned(),
        description: "Generate verifiable build artifact".to_owned(),
        program: "/bin/sh".to_owned(),
        fixed_args: vec![
            "-c".to_owned(),
            format!(
                "echo 'TOKEN=secret_xyz_999'; echo 'artifact-ok' > '{}'",
                artifact.display()
            ),
        ],
        allow_extra_args: false,
        required_capability: Capability::PredefinedAction,
        is_high_privilege: true,
        timeout_seconds: 15,
        working_dir: Some(dir.path().to_path_buf()),
    });

    // 1. 未知动作拒绝
    assert_eq!(
        registry.resolve("rm-rf", &[]).err().map(|e| e.code()),
        Some(ErrorCode::PermissionDenied)
    );

    // 2. 拒绝审批 -> 零副作用（产物文件不得存在）
    let peer = DeviceId::new();
    let session = SessionId::new();
    let digest = compute_request_digest("build-fixture", &[]);
    let (denied_task, _) = store.register_task(
        peer,
        session,
        RequestId::new(),
        "build-fixture",
        &digest,
        Utc::now(),
    )?;
    store.transition_state(
        denied_task.id,
        denied_task.revision,
        TaskState::Denied,
        None,
        Utc::now(),
    )?;
    assert!(
        !artifact.exists(),
        "denied action must produce zero side effects"
    );

    // 3. 获批执行 -> 生成可验证产物，且敏感输出在目标端已脱敏
    let (task, _) = store.register_task(
        peer,
        session,
        RequestId::new(),
        "build-fixture",
        &digest,
        Utc::now(),
    )?;
    let accepted = store.approve_task(task.id, &digest, Utc::now())?;
    let running = store.claim_for_execution(accepted.id, accepted.revision, Utc::now())?;
    let (def, argv) = registry.resolve("build-fixture", &[])?;
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let res = runner
        .run_task(
            running.id,
            running.revision,
            &def.program,
            &argv,
            def.working_dir.as_deref(),
            &ExecutionConfig::default(),
            cancel_rx,
        )
        .await?;

    assert_eq!(res.final_state, TaskState::Succeeded);
    assert_eq!(res.exit_code, Some(0));
    assert_eq!(std::fs::read_to_string(&artifact)?.trim(), "artifact-ok");

    let page = store.read_output_page(running.id, 0, 4096)?;
    assert!(page.data.contains("TOKEN=[REDACTED]"));
    assert!(!page.data.contains("secret_xyz_999"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn b03_output_cap_truncation_and_process_group_cancellation() -> TestResult {
    let dir = TempDir::new()?;
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let runner = ProcessRunner::new(Arc::clone(&store));
    let peer = DeviceId::new();
    let session = SessionId::new();

    // 1. 输出限额截断验证（设置 256 字节上限，生成 > 2000 字节输出）
    let digest1 = compute_request_digest("noisy", &[]);
    let (t1, _) = store.register_task(
        peer,
        session,
        RequestId::new(),
        "noisy",
        &digest1,
        Utc::now(),
    )?;
    let a1 = store.approve_task(t1.id, &digest1, Utc::now())?;
    let r1 = store.claim_for_execution(a1.id, a1.revision, Utc::now())?;
    let (_tx1, rx1) = watch::channel(false);
    let cap_cfg = ExecutionConfig {
        max_output_bytes: 256,
        ..ExecutionConfig::default()
    };
    let res1 = runner
        .run_task(
            r1.id,
            r1.revision,
            "/bin/sh",
            &[
                "-c".to_owned(),
                "i=0; while [ $i -lt 100 ]; do echo '012345678901234567890123456789'; i=$((i+1)); done".to_owned(),
            ],
            None,
            &cap_cfg,
            rx1,
        )
        .await?;
    assert_eq!(res1.final_state, TaskState::Succeeded);
    assert!(res1.truncated);
    assert!(res1.output_bytes <= 256);
    assert!(res1.dropped_bytes > 1000);

    let page = store.read_output_page(r1.id, 0, 4096)?;
    assert!(page.truncated);

    // 2. 进程组取消验证（派生后台子进程 sleep 30，取消后迅速返回 Cancelled）
    let digest2 = compute_request_digest("long-run", &[]);
    let (t2, _) = store.register_task(
        peer,
        session,
        RequestId::new(),
        "long-run",
        &digest2,
        Utc::now(),
    )?;
    let a2 = store.approve_task(t2.id, &digest2, Utc::now())?;
    let r2 = store.claim_for_execution(a2.id, a2.revision, Utc::now())?;
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let cancel_cfg = ExecutionConfig {
        timeout: Duration::from_secs(30),
        cancel_grace: Duration::from_millis(200),
        max_output_bytes: 4096,
    };

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        let _ = cancel_tx.send(true);
    });

    let res2 = runner
        .run_task(
            r2.id,
            r2.revision,
            "/bin/sh",
            &["-c".to_owned(), "sleep 30 & wait".to_owned()],
            None,
            &cancel_cfg,
            cancel_rx,
        )
        .await?;
    assert_eq!(res2.final_state, TaskState::Cancelled);

    // 3. 脱敏函数直接测试
    let redacted = redact_sensitive_output("Authorization: Bearer topsecret123\nok line\n");
    assert!(redacted.contains("Bearer [REDACTED]"));
    assert!(!redacted.contains("topsecret123"));
    assert!(redacted.contains("ok line"));
    Ok(())
}

#[test]
fn b04_pty_capability_gate_utf8_chinese_resize_and_cleanup() -> TestResult {
    let https_caps = TransportCapabilities {
        supports_pty: false,
        supports_realtime_push: false,
        mode: TransportMode::HttpsPolling,
    };
    let wss_caps = TransportCapabilities {
        supports_pty: true,
        supports_realtime_push: true,
        mode: TransportMode::Wss,
    };
    let diag_only = BTreeSet::from([Capability::Diagnostics]);
    let full_term = BTreeSet::from([Capability::FullTerminal]);

    // HTTPS 下必须拒绝 PTY 并返回 CapabilityUnavailable (exit 10)
    let https_err = ensure_pty_allowed(https_caps, &full_term).err();
    assert_eq!(
        https_err.as_ref().map(|e| e.code()),
        Some(ErrorCode::CapabilityUnavailable)
    );
    assert_eq!(https_err.as_ref().map(|e| e.exit_code()), Some(10));

    // WSS 但未授权 FullTerminal -> PermissionDenied (exit 4)
    let perm_err = ensure_pty_allowed(wss_caps, &diag_only).err();
    assert_eq!(
        perm_err.map(|e| e.code()),
        Some(ErrorCode::PermissionDenied)
    );

    // WSS + FullTerminal -> 允许
    ensure_pty_allowed(wss_caps, &full_term)?;

    // Unix native PTY fixture. Windows has its own real runtime fixtures.
    #[cfg(unix)]
    {
        let mut pty = PtySession::spawn("/bin/sh", &[], 80, 24)?;
        pty.resize(100, 30)?;
        pty.write_input("echo '你好AgentLink终端'\nexit 0\n".as_bytes())?;

        let mut collected = String::new();
        let mut buf = [0u8; 1024];
        for _ in 0..30 {
            match pty.read_chunk(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    collected.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if collected.contains("你好AgentLink终端") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        pty.terminate()?;
        assert!(
            collected.contains("你好AgentLink终端"),
            "expected UTF-8 Chinese echo from PTY, got: {collected:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn p0_08_spawn_failure_marks_task_failed_not_stuck_running() -> TestResult {
    let dir = TempDir::new()?;
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let runner = ProcessRunner::new(Arc::clone(&store));
    let peer = DeviceId::new();
    let session = SessionId::new();
    let digest = compute_request_digest("missing-bin", &[]);
    let now = Utc::now();

    let (task, _) =
        store.register_task(peer, session, RequestId::new(), "missing-bin", &digest, now)?;
    let accepted = store.approve_task(task.id, &digest, now)?;
    let running = store.claim_for_execution(accepted.id, accepted.revision, now)?;
    let (_tx, rx) = watch::channel(false);

    let err = runner
        .run_task(
            running.id,
            running.revision,
            "/nonexistent/agentlink-does-not-exist",
            &[],
            None,
            &ExecutionConfig::default(),
            rx,
        )
        .await
        .err();
    assert_eq!(
        err.map(|e| e.code()),
        Some(ErrorCode::RemoteExecutionFailed)
    );

    let reloaded = store
        .get_task(running.id)?
        .ok_or("task missing after spawn failure")?;
    assert_eq!(reloaded.state, TaskState::Failed);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn output_storage_failure_never_persists_false_success() -> TestResult {
    let dir = TempDir::new()?;
    let db = dir.path().join("target.sqlite");
    let store = Arc::new(TargetStore::open(&db)?);
    let digest = compute_request_digest("fixture", &[]);
    let (record, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        &digest,
        Utc::now(),
    )?;
    let approved = store.approve_task(record.id, &digest, Utc::now())?;
    let running = store.claim_for_execution(approved.id, approved.revision, Utc::now())?;
    let fault = rusqlite::Connection::open(&db)?;
    fault.execute_batch("CREATE TRIGGER synthetic_output_failure BEFORE INSERT ON task_events WHEN NEW.kind = 'stdout' BEGIN SELECT RAISE(ABORT,'synthetic log persistence failure'); END;")?;
    let (_tx, rx) = watch::channel(false);
    let result = ProcessRunner::new(store.clone())
        .run_task(
            running.id,
            running.revision,
            "/usr/bin/printf",
            &["fixture-output".to_owned()],
            Some(dir.path()),
            &ExecutionConfig::default(),
            rx,
        )
        .await?;
    assert_eq!(result.final_state, TaskState::Unknown);
    assert!(result.storage_error.is_some());
    assert_eq!(
        store.get_task(running.id)?.ok_or("missing task")?.state,
        TaskState::Unknown
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn pre_cancelled_task_creates_no_process_side_effect() -> TestResult {
    let dir = TempDir::new()?;
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let digest = compute_request_digest("fixture", &[]);
    let (record, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        &digest,
        Utc::now(),
    )?;
    let approved = store.approve_task(record.id, &digest, Utc::now())?;
    let running = store.claim_for_execution(approved.id, approved.revision, Utc::now())?;
    let marker = dir.path().join("must-not-exist");
    let (_tx, rx) = watch::channel(true);
    let result = ProcessRunner::new(store.clone())
        .run_task(
            running.id,
            running.revision,
            "/usr/bin/touch",
            &[marker.to_string_lossy().to_string()],
            Some(dir.path()),
            &ExecutionConfig::default(),
            rx,
        )
        .await?;
    assert_eq!(result.final_state, TaskState::Cancelled);
    assert!(!marker.exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn false_watch_update_does_not_cancel_live_task() -> TestResult {
    let dir = TempDir::new()?;
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let digest = compute_request_digest("fixture", &[]);
    let (record, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        &digest,
        Utc::now(),
    )?;
    let approved = store.approve_task(record.id, &digest, Utc::now())?;
    let running = store.claim_for_execution(approved.id, approved.revision, Utc::now())?;
    let (tx, rx) = watch::channel(false);
    tx.send(false)?;
    let result = ProcessRunner::new(store.clone())
        .run_task(
            running.id,
            running.revision,
            "/usr/bin/printf",
            &["fixture".to_owned()],
            Some(dir.path()),
            &ExecutionConfig::default(),
            rx,
        )
        .await?;
    assert_eq!(result.final_state, TaskState::Succeeded);
    Ok(())
}

#[test]
fn earliest_credential_marker_cannot_leak_earlier_value() {
    let redacted = redact_sensitive_output(
        "PASSWORD=FIXTURE_FIRST_SENTINEL TOKEN=FIXTURE_SECOND_SENTINEL\n正常日志\n",
    );
    assert!(!redacted.contains("FIXTURE_FIRST_SENTINEL"));
    assert!(!redacted.contains("FIXTURE_SECOND_SENTINEL"));
    assert!(redacted.contains("正常日志"));
}

#[cfg(unix)]
#[tokio::test]
async fn actual_process_streams_preserve_utf8_and_never_persist_fixture_secrets() -> TestResult {
    let dir = TempDir::new()?;
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let digest = compute_request_digest("synthetic-stream", &[]);
    let (record, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "synthetic-stream",
        &digest,
        Utc::now(),
    )?;
    let approved = store.approve_task(record.id, &digest, Utc::now())?;
    let running = store.claim_for_execution(approved.id, approved.revision, Utc::now())?;
    // The OS reads at most 4096 bytes each time; these logical lines necessarily
    // cross raw reads, but the test does not depend on a particular read schedule.
    let stdout=format!("{}中文🙂\n{}PASSWORD=FIXTURE_STDOUT TOKEN=FIXTURE_LATER\n{}SECRET=FIXTURE_OVERSIZE\nstdout 正常尾部\n",
        "a".repeat(4095),"b".repeat(4094),"c".repeat(9000));
    let stderr="Authorization: Bearer FIXTURE_STDERR\n-----BEGIN PRIVATE KEY-----\nFIXTURE_PEM_BLOCK\n-----END PRIVATE KEY-----\n标准错误🙂\n未换行尾部".to_owned();
    let args = vec![
        "-c".to_owned(),
        "printf '%s' \"$1\"; printf '%s' \"$2\" >&2".to_owned(),
        "synthetic-fixture".to_owned(),
        stdout,
        stderr,
    ];
    let (_tx, rx) = watch::channel(false);
    let result = ProcessRunner::new(store.clone())
        .run_task(
            running.id,
            running.revision,
            "/bin/sh",
            &args,
            Some(dir.path()),
            &ExecutionConfig::default(),
            rx,
        )
        .await?;
    assert_eq!(result.final_state, TaskState::Succeeded);
    assert!(result.truncated);
    let page = store.read_output_page(running.id, 0, 32768)?;
    assert!(!page.data.contains("FIXTURE_"));
    assert!(!page.data.contains('\u{fffd}'));
    for expected in [
        "中文🙂",
        "stdout 正常尾部",
        "标准错误🙂",
        "未换行尾部",
        "[REDACTED",
    ] {
        assert!(
            page.data.contains(expected),
            "sanitized output missing expected safe text"
        );
    }
    let events = store.read_events_after(running.id, 0, 200)?;
    assert!(events.iter().all(|e| !e.payload.contains("FIXTURE_")));
    assert!(events.iter().any(|e| e.kind == "output_truncated"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn ordinary_task_reclaims_its_group_on_all_endings() -> TestResult {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
    // Independently owned process, not a task descendant.
    let mut unrelated = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()?;
    for (ending, expected) in [
        ("normal", TaskState::Succeeded),
        ("cancel", TaskState::Cancelled),
        ("timeout", TaskState::Failed),
        ("disconnect", TaskState::Cancelled),
    ] {
        let dir = TempDir::new()?;
        let store = Arc::new(TargetStore::open(&dir.path().join("state.sqlite"))?);
        let digest = compute_request_digest("group-fixture", &[]);
        let (task, _) = store.register_task(
            DeviceId::new(),
            SessionId::new(),
            RequestId::new(),
            "group-fixture",
            &digest,
            Utc::now(),
        )?;
        let accepted = store.approve_task(task.id, &digest, Utc::now())?;
        let running = store.claim_for_execution(accepted.id, accepted.revision, Utc::now())?;
        let (tx, rx) = watch::channel(false);
        let cwd = dir.path().to_owned();
        let runner = ProcessRunner::new(store.clone());
        // The bounded fixture ignores TERM, closes inherited output, and records its
        // own PID before the shell can exit. A real remaining process is the oracle.
        let run = tokio::spawn(async move {
            runner.run_task(running.id, running.revision, "/bin/sh", &["-c".into(), format!(
                "/bin/sh -c 'trap \"\" TERM; echo $$ > child.tmp; mv child.tmp child.pid; exec /bin/sleep 8' </dev/null >/dev/null 2>&1 & while [ ! -s child.pid ]; do sleep .01; done; {}",
                if ending == "normal" { "exit 0" } else { "wait" })], Some(&cwd),
                &ExecutionConfig { timeout: if ending == "timeout" { Duration::from_secs(1) } else { Duration::from_secs(12) },
                    cancel_grace:Duration::from_millis(80), ..Default::default() }, rx).await
        });
        let pid_file = dir.path().join("child.pid");
        tokio::time::timeout(Duration::from_secs(3), async {
            while !pid_file.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        let pid = Pid::from_raw(std::fs::read_to_string(pid_file)?.trim().parse()?);
        match ending {
            "cancel" => tx.send(true)?,
            "disconnect" => drop(tx),
            _ => {}
        }
        let result = tokio::time::timeout(Duration::from_secs(5), run).await???;
        assert_eq!(result.final_state, expected, "{ending}");
        assert_eq!(
            store.get_task(task.id)?.ok_or("missing task")?.state,
            expected
        );
        assert_eq!(
            kill(pid, None),
            Err(Errno::ESRCH),
            "{ending}: descendant still active after terminal receipt"
        );
        assert!(unrelated.try_wait()?.is_none());
    }
    unrelated.kill().await?;
    Ok(())
}
