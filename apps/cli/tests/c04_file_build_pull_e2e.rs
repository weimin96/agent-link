use devbridge_application::TaskOrchestrator;
use devbridge_domain::{Capability, RequestId, SessionId, TaskState};
use devbridge_files::scope::sha256_hex;
use devbridge_files::{FileScope, TransferManager, TransferOffer};
use devbridge_identity::{DeviceIdentity, InMemoryAuditSink, LocalSessionAuthority, SystemClock};
use devbridge_runtime::{ActionDefinition, ActionRegistry, ExecutionConfig};
use devbridge_storage::TargetStore;
use std::collections::BTreeSet;
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::watch;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 对应 C04：交付样例项目文件 -> 执行已批准构建动作 -> 拉取构建产物 -> 验证原件可恢复。
#[tokio::test]
async fn c04_deliver_project_file_run_approved_build_and_pull_result() -> TestResult {
    let workspace = TempDir::new()?;
    let target_root = workspace.path().join("target_project");
    let local_out = workspace.path().join("pulled_result.txt");
    fs::create_dir(&target_root)?;

    // 1. 交付样例输入文件（含覆盖预览 + 原子提交）
    let scope = FileScope::new("PROJECT", &target_root, None)?;
    let mgr = TransferManager::new(scope.clone(), 4 * 1024 * 1024);
    let input_bytes = b"version=0.3\nstatus=ready\n";
    let tx_id = RequestId::new();
    let preview = mgr.offer(TransferOffer {
        transfer_id: tx_id,
        relative_path: "input.cfg".to_owned(),
        expected_size: u64::try_from(input_bytes.len())?,
        expected_sha256: sha256_hex(input_bytes),
    })?;
    assert!(!preview.target_exists);
    mgr.write_chunk(tx_id, 0, input_bytes)?;
    mgr.commit(tx_id)?;

    // 2. 批准并执行构建动作：读取 input.cfg 生成 build-report.txt
    let store = Arc::new(TargetStore::open(&workspace.path().join("target.sqlite"))?);
    let mut registry = ActionRegistry::new();
    registry.register(ActionDefinition {
        name: "build-report".to_owned(),
        description: "Build report from input.cfg".to_owned(),
        #[cfg(windows)]
        program: std::env::current_exe()?.to_string_lossy().into_owned(),
        #[cfg(windows)]
        fixed_args: vec![
            "--exact".into(),
            "windows_build_report_fixture".into(),
            "--ignored".into(),
            "--nocapture".into(),
        ],
        #[cfg(unix)]
        program: "/bin/sh".to_owned(),
        #[cfg(unix)]
        fixed_args: vec![
            "-c".to_owned(),
            "cat input.cfg > build-report.txt && echo 'built=ok' >> build-report.txt".to_owned(),
        ],
        allow_extra_args: false,
        required_capability: Capability::PredefinedAction,
        is_high_privilege: true,
        timeout_seconds: 15,
        working_dir: Some(target_root.clone()),
    });
    let orchestrator = TaskOrchestrator::new(store, Arc::new(registry));
    let authority =
        LocalSessionAuthority::new(Arc::new(SystemClock), Arc::new(InMemoryAuditSink::new()));
    let peer = DeviceIdentity::generate()?;
    let session_id = SessionId::new();
    authority.approve_session(
        session_id,
        peer.device_id,
        peer.public_key,
        BTreeSet::from([
            Capability::FileRead,
            Capability::FileWrite,
            Capability::PredefinedAction,
        ]),
        Some(1800),
    )?;

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let (record, _) = orchestrator
        .submit_and_execute(
            &authority,
            peer.device_id,
            session_id,
            RequestId::new(),
            "build-report",
            &[],
            true,
            &ExecutionConfig::default(),
            cancel_rx,
        )
        .await?;
    assert_eq!(record.state, TaskState::Succeeded);
    assert_eq!(record.exit_code, Some(0));

    // 3. 拉取构建产物并校验完整性
    let (pulled_bytes, pulled_sha) = scope.read_file("build-report.txt")?;
    fs::write(&local_out, &pulled_bytes)?;
    let pulled_str = fs::read_to_string(&local_out)?;
    assert!(pulled_str.contains("version=0.3"));
    assert!(pulled_str.contains("built=ok"));
    assert_eq!(sha256_hex(&pulled_bytes), pulled_sha);
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "child fixture invoked by real task"]
fn windows_build_report_fixture() -> Result<(), Box<dyn std::error::Error>> {
    let mut data = std::fs::read("input.cfg")?;
    data.extend_from_slice(b"built=ok\n");
    std::fs::write("build-report.txt", data)?;
    Ok(())
}
