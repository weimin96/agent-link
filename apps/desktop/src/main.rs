#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use agentlink_desktop::{
    ipc::{DesktopAppCore, SameUserIpcGuard},
    ui::run_desktop,
};
use agentlink_domain::DomainError;
use std::{process::ExitCode, sync::Arc};

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn show_startup_error(message: &str) {
    use rfd::{MessageDialog, MessageLevel};
    let _ = MessageDialog::new()
        .set_title("AgentLink 无法启动")
        .set_level(MessageLevel::Error)
        .set_description(message)
        .show();
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn show_startup_error(_message: &str) {}

fn startup_core() -> Result<Option<DesktopAppCore>, DomainError> {
    let first = DesktopAppCore::new(SameUserIpcGuard::for_current_user());
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if first
        .as_ref()
        .is_err_and(agentlink_identity::local_paths::needs_independent_profile_confirmation)
    {
        use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
        let response = MessageDialog::new()
            .set_title("启用 AgentLink 新身份")
            .set_level(MessageLevel::Warning)
            .set_description("检测到原 DevBridge 记录，无法确认其凭据格式。可保留全部旧数据，创建独立的 AgentLink 身份。需要重新配对和设置协助码。")
            .set_buttons(MessageButtons::OkCancelCustom("启用新身份".into(), "取消".into()))
            .show();
        if response == MessageDialogResult::Custom("启用新身份".into()) {
            agentlink_identity::local_paths::prepare_independent_profile_after_confirmation()?;
            return DesktopAppCore::new(SameUserIpcGuard::for_current_user()).map(Some);
        }
        return Ok(None);
    }
    first.map(Some)
}

fn main() -> ExitCode {
    if std::env::args_os().len() == 2
        && std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--remove-agentlink-skill-link")
    {
        return if agentlink_desktop::skill_link::uninstall_managed_skill() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    #[cfg(windows)]
    if std::env::args_os().len() == 2
        && std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--agentlink-conpty-helper")
    {
        return agentlink_session_core::run_windows_conpty_helper();
    }
    // Launched only by an explicit owner GUI shared-connect action. The same
    // executable acts as the authenticated local daemon, with no GUI or shell.
    if std::env::args_os().len() == 2
        && std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--shared-core-daemon")
    {
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => return ExitCode::FAILURE,
        };
        if let Some(path) = std::env::var_os("AGENTLINK_PERF_METRICS_FILE") {
            runtime.spawn(
                agentlink_application::transfer_memory_metrics::perf_metrics_file_future(
                    std::path::PathBuf::from(path),
                    || serde_json::json!({}),
                ),
            );
        }
        return match runtime.block_on(agentlink_session_core::daemon::run_daemon(
            &agentlink_session_core::daemon::default_socket_path(),
        )) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::from(error.exit_code())
            }
        };
    }

    let core = match startup_core() {
        Ok(Some(c)) => Arc::new(c),
        Ok(None) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error [{:?}]: {}", err.code(), err.message());
            // Keep diagnostic details in the local stderr only; the visible
            // dialog contains no paths, credentials or caller-provided strings.
            show_startup_error(
                if err.code() == agentlink_domain::ErrorCode::Unauthenticated {
                    "本机加密凭据库无法访问。请检查凭据目录权限、密钥和数据库完整性。不会自动重建设备身份，也没有降级为明文存储。"
                } else if let Some(hint) =
                    agentlink_identity::local_paths::startup_profile_hint(&err)
                {
                    hint
                } else if err.code() == agentlink_domain::ErrorCode::PermissionDenied {
                    "无法安全确认现有本机配置。请保留原 DevBridge / AgentLink 数据及凭据，核实是否缺失数据库或存在两套配置后再试；不会自动覆盖或重建设备身份。"
                } else {
                    "本地服务初始化失败。请重新打开 AgentLink；仍有问题时检查本机诊断。"
                },
            );
            return ExitCode::from(err.exit_code());
        }
    };
    if let Err(err) = run_desktop(core) {
        eprintln!("AgentLink desktop runtime error: {err}");
        show_startup_error("桌面窗口启动失败。请重新打开 AgentLink 并查看本机诊断。");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
