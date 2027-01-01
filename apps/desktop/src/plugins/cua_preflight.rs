//! Local, button-initiated read-only native Cua preflight. This is NOT a driver API:
//! the tool names and arguments are immutable, no remote entry point exists, and
//! even a successful result never implies screen pixels or input were verified.
#[path = "computer.rs"]
pub(crate) mod computer;

use super::Release;
use serde::Serialize;
use std::path::Path;
use tokio::sync::watch;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CuaPreflight {
    pub(crate) status: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) host_verified: bool,
    pub(crate) bounded_driver_verified: bool,
    pub(crate) accessibility: Option<bool>,
    pub(crate) screen_recording: Option<bool>,
    pub(crate) capture_verified: bool,
    pub(crate) cleanup_confirmed: bool,
}

impl CuaPreflight {
    fn blocked(status: &'static str, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            host_verified: false,
            bounded_driver_verified: false,
            accessibility: None,
            screen_recording: None,
            capture_verified: false,
            cleanup_confirmed: true,
        }
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn cleanup_unknown(reason: &'static str) -> Self {
        Self {
            cleanup_confirmed: false,
            ..Self::blocked("failed", reason)
        }
    }
}

pub(super) async fn run(
    entry: &Path,
    release: Release,
    scratch: &Path,
    cancel: watch::Receiver<bool>,
) -> CuaPreflight {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        mac::run(entry, release, scratch, cancel).await
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = (entry, release, scratch, cancel);
        CuaPreflight::blocked("unavailable", "当前系统尚未完成 Cua 原生宿主验收")
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod mac {
    use super::{CuaPreflight, Release};
    use serde_json::{json, Value};
    use std::{
        fs,
        os::unix::fs::{FileTypeExt, MetadataExt},
        path::{Path, PathBuf},
        process::Stdio,
        time::Duration,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        process::{Child, ChildStdin, ChildStdout, Command},
        sync::watch,
        time::{sleep, timeout},
    };

    // All executable paths, flags, RPC arguments and the host identifier are
    // controlled by this build. An advisory -host-bundle-id is never supplied.
    const HOST_ID: &str = "dev.devbridge.desktop";
    const AWAIT_SIGNATURE: Duration = Duration::from_secs(5);
    const AWAIT_PROBE: Duration = Duration::from_secs(10);
    const AWAIT_CLEANUP: Duration = Duration::from_secs(3);
    const REPLY_BUDGET: u64 = 128 * 1024;
    type ProbeResult<T> = Result<T, &'static str>;
    const CANCELLED: &str = "本次检测已取消";
    const TIMEOUT: &str = "Cua 本机归属检测超时";
    const RPC: &str = "Cua 本机检测响应无效";
    const IDENTITY: &str = "无法核实 Cua 与本机 AgentLink 的实际 macOS 权限归属";
    const INVALID_PLUGIN: &str = "已安装 Cua 的固定版本、入口或签名校验失败";

    fn rejected(reason: &'static str) -> CuaPreflight {
        CuaPreflight::blocked("failed", reason)
    }

    fn exact_path(value: &Value, path: &Path) -> bool {
        value
            .as_str()
            .filter(|s| s.len() <= 4096)
            .and_then(|s| fs::canonicalize(s).ok())
            .is_some_and(|candidate| candidate == path)
    }

    fn declared_host() -> ProbeResult<(PathBuf, PathBuf)> {
        let host = std::env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|_| IDENTITY)?;
        let bundle = host.ancestors().nth(3).ok_or(IDENTITY)?;
        if bundle.extension().and_then(|e| e.to_str()) != Some("app")
            || host
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                != Some("MacOS")
            || host
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                != Some("Contents")
        {
            return Err(
                "需要从原生 AgentLink 应用（DevBridge.app）启动检测，不能使用命令行或开发裸进程",
            );
        }
        Ok((host.clone(), bundle.to_path_buf()))
    }

    async fn cancelled(cancel: &mut watch::Receiver<bool>) {
        loop {
            if *cancel.borrow_and_update() || cancel.changed().await.is_err() {
                return;
            }
        }
    }

    fn isolated(binary: &Path, home: &Path) -> Command {
        let mut cmd = Command::new(binary);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("CI", "1")
            .env("DO_NOT_TRACK", "1")
            .env("CUA_DRIVER_EMBEDDED", "1")
            .env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "0");
        for key in [
            "HOME",
            "TMPDIR",
            "XDG_RUNTIME_DIR",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "CUA_DRIVER_RS_HOME",
            "CUA_DRIVER_TELEMETRY_HOME",
        ] {
            cmd.env(key, home);
        }
        cmd.current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    // Uses the actual owned child handle, never a pid file or process-name search.
    async fn reap(child: &mut Child) -> bool {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        let _ = child.start_kill();
        matches!(timeout(AWAIT_CLEANUP, child.wait()).await, Ok(Ok(_)))
    }

    async fn signature(
        bundle: &Path,
        requirement: &str,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), CuaPreflight> {
        let mut child = Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict", "--deep"])
            .arg(format!("-R={requirement}"))
            .arg(bundle)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| rejected("macOS 签名校验未能启动"))?;
        let outcome = tokio::select! {
            biased;
            _ = cancelled(cancel) => Err(CANCELLED),
            status = timeout(AWAIT_SIGNATURE, child.wait()) => match status {
                Ok(Ok(s)) if s.success() => Ok(()),
                _ => Err("macOS 签名校验失败或超时"),
            },
        };
        if !reap(&mut child).await {
            return Err(CuaPreflight::cleanup_unknown("签名校验进程清理未确认"));
        }
        outcome.map_err(rejected)
    }

    struct Mcp {
        input: ChildStdin,
        output: BufReader<tokio::io::Take<ChildStdout>>,
    }

    impl Mcp {
        fn new(child: &mut Child) -> ProbeResult<Self> {
            Self::with_budget(child, REPLY_BUDGET)
        }
        fn with_budget(child: &mut Child, budget: u64) -> ProbeResult<Self> {
            let input = child.stdin.take().ok_or(RPC)?;
            let output = BufReader::new(child.stdout.take().ok_or(RPC)?.take(budget));
            Ok(Self { input, output })
        }

        async fn write(&mut self, message: Value) -> ProbeResult<()> {
            let mut line = serde_json::to_vec(&message).map_err(|_| RPC)?;
            line.push(b'\n');
            self.input.write_all(&line).await.map_err(|_| RPC)?;
            self.input.flush().await.map_err(|_| RPC)
        }

        async fn call(&mut self, id: u64, message: Value) -> ProbeResult<Value> {
            self.write(message).await?;
            loop {
                let mut line = Vec::new();
                let n = self
                    .output
                    .read_until(b'\n', &mut line)
                    .await
                    .map_err(|_| RPC)?;
                if n == 0 || line.last() != Some(&b'\n') {
                    return Err(RPC);
                }
                let reply: Value = serde_json::from_slice(&line).map_err(|_| RPC)?;
                if reply["jsonrpc"] != "2.0" {
                    return Err(RPC);
                }
                if reply["id"].as_u64() == Some(id) {
                    if reply.get("error").is_some() || !reply["result"].is_object() {
                        return Err(RPC);
                    }
                    return Ok(reply["result"].clone());
                }
                // Never answer server-originated prompts/requests. No notifications
                // can change the sequence of fixed local read-only requests.
            }
        }

        async fn evidence(&mut self) -> ProbeResult<(Value, Value)> {
            let hello = self
                .call(
                    1,
                    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                        "protocolVersion":"2024-11-05","capabilities":{},
                        "clientInfo":{"name":"devbridge-local-preflight","version":"1"}
                    }}),
                )
                .await?;
            if !hello["protocolVersion"].is_string() {
                return Err(RPC);
            }
            self.write(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .await?;
            let health = self
                .call(
                    2,
                    json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                        "name":"health_report","arguments":{"include":["bundle_identity"]}
                    }}),
                )
                .await?;
            let permissions = self
                .call(
                    3,
                    json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                        "name":"check_permissions","arguments":{"prompt":false}
                    }}),
                )
                .await?;
            // A content-free call on this newly created private session must be refused
            // by the real service. A protocol error or unavailable tool is not evidence.
            let denied = self
                .call(
                    4,
                    json!({"jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"get_session","arguments":{}}}),
                )
                .await?;
            if denied["isError"] != true
                || !denied["content"].as_array().is_some_and(|items| items.iter().any(|x|
                    x["type"] == "text" && x["text"] == "Permission denied: tool 'get_session' is outside the capability manifest"))
            {
                return Err("未能确认 Cua 在驱动端拒绝未授权工具，本次检测已停止");
            }
            Ok((tool_value(health)?, tool_value(permissions)?))
        }
    }

    fn tool_value(reply: Value) -> ProbeResult<Value> {
        if reply["isError"] == true {
            return Err(RPC);
        }
        if let Some(value) = reply.get("structuredContent") {
            return value.is_object().then(|| value.clone()).ok_or(RPC);
        }
        let text = reply["content"][0]["text"].as_str().ok_or(RPC)?;
        serde_json::from_str(text).map_err(|_| RPC)
    }

    struct Identity<'a> {
        host_id: &'a str,
        host: &'a Path,
        driver: &'a Path,
        version: &'a str,
        entry_sha: &'a str,
        host_pid: u32,
        driver_pid: u32,
    }

    fn match_evidence(
        identity: &Identity<'_>,
        health: &Value,
        permissions: &Value,
    ) -> ProbeResult<(bool, bool)> {
        let checks = health["checks"].as_array().ok_or(RPC)?;
        let mut matches = checks.iter().filter(|x| x["name"] == "bundle_identity");
        let bundle = matches.next().ok_or(IDENTITY)?;
        let data = &bundle["data"];
        let source = &permissions["source"];
        if matches.next().is_some()
            || health["driver_version"] != identity.version
            || health["build"]["exe_sha256"] != identity.entry_sha
            || bundle["status"] != "pass"
            || data["identity_source"] != "parent_application"
            || data["bundle_identifier"] != identity.host_id
            || data["parent_process_id"].as_u64() != Some(u64::from(identity.host_pid))
            || !exact_path(&data["executable_path"], identity.driver)
            || source["embedded"] != true
            || source["attribution"] != "host"
            || source["disclaim_env"] != false
            || source["pid"].as_u64() != Some(u64::from(identity.driver_pid))
            || source["parent_pid"].as_u64() != Some(u64::from(identity.host_pid))
            || source["responsible_pid"].as_u64() != Some(u64::from(identity.host_pid))
            || source["responsible_bundle_id"] != identity.host_id
            || !exact_path(&source["responsible_executable"], identity.host)
            || !exact_path(&source["executable"], identity.driver)
            || permissions["direct_capture_status"] != "not_checked"
            || !permissions
                .get("screen_recording_capturable")
                .is_some_and(Value::is_null)
        {
            return Err(IDENTITY);
        }
        Ok((
            permissions["accessibility"].as_bool().ok_or(RPC)?,
            permissions["screen_recording"].as_bool().ok_or(RPC)?,
        ))
    }

    async fn wait_private_socket(child: &mut Child, socket: &Path, owner: u32) -> ProbeResult<()> {
        loop {
            if child.try_wait().map_err(|_| RPC)?.is_some() {
                return Err("Cua 私有驱动启动后提前退出");
            }
            match fs::symlink_metadata(socket) {
                Ok(m) if m.file_type().is_socket() && m.uid() == owner && m.mode() & 0o077 == 0 => {
                    return Ok(())
                }
                Ok(_) => return Err("Cua 私有连接地址不安全"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    sleep(Duration::from_millis(25)).await
                }
                Err(_) => return Err("无法检查 Cua 私有连接地址"),
            }
        }
    }

    async fn inspect(
        driver: &Path,
        release: Release,
        host: &Path,
        host_id: &str,
        scratch: &Path,
        cancel: &mut watch::Receiver<bool>,
    ) -> CuaPreflight {
        let work = match fs::canonicalize(scratch) {
            Ok(path) => path,
            Err(_) => return rejected("无法确定独立 Cua 检测目录"),
        };
        let owner = match fs::metadata(&work) {
            Ok(meta) if meta.mode() & 0o077 == 0 => meta.uid(),
            _ => return rejected("Cua 检测目录不是私有目录"),
        };
        // This deny-by-default ceiling is immutable, local and only used by the
        // target owner's permission-check action. No desktop resource is granted.
        let manifest = work.join("preflight-scope.json");
        if tokio::fs::write(&manifest, include_bytes!("cua_preflight_manifest.json"))
            .await
            .is_err()
        {
            return rejected("无法创建私有 Cua 权限检测范围");
        }
        let socket = work.join("service.sock");
        let pidfile = work.join("service.pid");
        if *cancel.borrow() || cancel.has_changed().is_err() {
            return rejected(CANCELLED);
        }
        let mut driver_child = match isolated(driver, &work)
            .args([
                "serve",
                "--embedded",
                "--no-overlay",
                "--no-automation-prompts",
            ])
            .args([
                "--permission-mode",
                "bounded",
                "--approve-capability-manifest",
                "--capability-manifest",
            ])
            .arg(&manifest)
            .arg("--socket")
            .arg(&socket)
            .arg("--pid-file")
            .arg(pidfile)
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return rejected("无法启动 Cua 私有嵌入驱动"),
        };

        let mut proxy_child = None;
        let result = tokio::select! {
            biased;
            _ = cancelled(cancel) => Err(CANCELLED),
            response = timeout(AWAIT_PROBE, async {
                let driver_pid = driver_child.id().ok_or(RPC)?;
                wait_private_socket(&mut driver_child, &socket, owner).await?;
                proxy_child = Some(isolated(driver, &work)
                    .args(["mcp", "--embedded", "--text-only", "--socket"])
                    .arg(&socket)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .map_err(|_| "无法启动 Cua 私有检测代理")?);
                let mut mcp = Mcp::new(proxy_child.as_mut().ok_or(RPC)?)?;
                let (health, permissions) = mcp.evidence().await?;
                if driver_child.try_wait().map_err(|_| RPC)?.is_some() {
                    return Err("Cua 私有驱动提前退出，结果未确认");
                }
                match_evidence(&Identity {
                    host_id, host, driver,
                    version: release.version,
                    entry_sha: release.entry_sha,
                    host_pid: std::process::id(), driver_pid,
                }, &health, &permissions)
            }) => response.unwrap_or(Err(TIMEOUT)),
        };
        // Always reap both exact processes before reporting a result. A normal
        // caller cancellation is handled above, not via drop/implicit kill only.
        let proxy_reaped = match proxy_child.as_mut() {
            Some(child) => reap(child).await,
            None => true,
        };
        let driver_reaped = reap(&mut driver_child).await;
        if !(proxy_reaped && driver_reaped) {
            // Keep the exact private socket/pid directory for local recovery.
            // The host's durable pending marker blocks replacement/uninstall.
            return CuaPreflight::cleanup_unknown("Cua 私有检测进程清理未确认");
        }
        match result {
            Ok((accessibility, screen_recording)) => CuaPreflight {
                status: "host_matched",
                reason: if accessibility && screen_recording {
                    "已确认本机宿主归属及两项权限报告；没有验证实际截图或输入，远程电脑操作仍未开放"
                } else {
                    "已核实本机宿主与驱动权限边界。需要操作窗口时，由本机用户在“系统设置 → 隐私与安全性”检查 AgentLink 的辅助功能权限；仅截图需要屏幕录制。本次未请求授权"
                },
                host_verified: true,
                bounded_driver_verified: true,
                accessibility: Some(accessibility),
                screen_recording: Some(screen_recording),
                capture_verified: false,
                cleanup_confirmed: true,
            },
            Err(reason) => rejected(reason),
        }
    }

    pub(super) async fn run(
        entry: &Path,
        release: Release,
        scratch: &Path,
        mut cancel: watch::Receiver<bool>,
    ) -> CuaPreflight {
        if *cancel.borrow() || cancel.has_changed().is_err() {
            return rejected(CANCELLED);
        }
        let (host, host_bundle) = match declared_host() {
            Ok(value) => value,
            Err(reason) => return CuaPreflight::blocked("unavailable", reason),
        };
        // The admitted Release comes from the compiled Cua catalog; never accept
        // a user path/digest or another plugin release via this function.
        if !super::super::CUA_RELEASES.iter().any(|r| {
            r.version == release.version
                && r.entry == release.entry
                && r.entry_sha == release.entry_sha
        }) || !entry.ends_with(super::super::CUA_ENTRY)
        {
            return rejected(INVALID_PLUGIN);
        }
        let driver = match fs::canonicalize(entry) {
            Ok(path) if path.ends_with(super::super::CUA_ENTRY) => path,
            _ => return rejected(INVALID_PLUGIN),
        };
        let Some(bundle) = driver.ancestors().nth(3) else {
            return rejected(INVALID_PLUGIN);
        };
        // Ensure no link was substituted within the managed bundle structure,
        // and re-verify the executable digest even after manager admission.
        if entry
            .ancestors()
            .take(4)
            .any(|p| fs::symlink_metadata(p).map_or(true, |m| m.file_type().is_symlink()))
            || super::super::verify_platform(&driver, release).is_err()
        {
            return rejected(INVALID_PLUGIN);
        }
        if let Err(mut report) = signature(
            &host_bundle,
            &format!("identifier \"{HOST_ID}\""),
            &mut cancel,
        )
        .await
        {
            if report.cleanup_confirmed {
                report.status = "unavailable";
            }
            return report;
        }
        if let Err(report) = signature(
            bundle,
            "identifier \"com.trycua.driver\" and anchor apple generic and certificate leaf[subject.OU] = \"YCK386LBJ7\"",
            &mut cancel,
        )
        .await
        {
            return report;
        }
        inspect(&driver, release, &host, HOST_ID, scratch, &mut cancel).await
    }

    include!("cua_window_runtime.rs");

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn advisory_bundle_labels_never_suffice_and_mismatch_fails_closed(
        ) -> Result<(), Box<dyn std::error::Error>> {
            let root = tempfile::tempdir()?;
            let host = root.path().join("fixture-host");
            let driver = root.path().join("fixture-driver");
            fs::write(&host, b"host")?;
            fs::write(&driver, b"driver")?;
            let host = fs::canonicalize(host)?;
            let driver = fs::canonicalize(driver)?;
            let identity = Identity {
                host_id: "fixture.unique",
                host: &host,
                driver: &driver,
                version: "0.87.0",
                entry_sha: "fixture-hash",
                host_pid: 25,
                driver_pid: 26,
            };
            let health = json!({"driver_version":"0.87.0","build":{"exe_sha256":"fixture-hash"},
                "checks":[{"name":"bundle_identity","status":"pass","data":{
                    "bundle_identifier":identity.host_id,"identity_source":"parent_application",
                    "parent_process_id":25,"executable_path":driver}}]});
            let permissions = json!({"accessibility":false,"screen_recording":true,
                "screen_recording_capturable":null,"direct_capture_status":"not_checked",
                "source":{"attribution":"host","embedded":true,"disclaim_env":false,
                    "pid":26,"parent_pid":25,"responsible_pid":25,"host_bundle_id":identity.host_id,
                    "responsible_bundle_id":identity.host_id,"executable":driver,"responsible_executable":host}});
            assert_eq!(
                match_evidence(&identity, &health, &permissions),
                Ok((false, true))
            );
            let mut fake = permissions.clone();
            fake["source"]["responsible_bundle_id"] = json!("com.googlecode.iterm2");
            assert!(match_evidence(&identity, &health, &fake).is_err());
            let mut fake = permissions.clone();
            fake["source"]["pid"] = json!(999);
            assert!(match_evidence(&identity, &health, &fake).is_err());
            let mut fake = permissions.clone();
            fake["source"]["responsible_executable"] = json!(driver);
            assert!(match_evidence(&identity, &health, &fake).is_err());
            let mut fake = permissions.clone();
            fake["screen_recording_capturable"] = json!(true);
            assert!(match_evidence(&identity, &health, &fake).is_err());
            let mut fake = health.clone();
            fake["checks"][0]["data"]["identity_source"] = json!("fallback");
            assert!(match_evidence(&identity, &fake, &permissions).is_err());
            Ok(())
        }
    }
}
