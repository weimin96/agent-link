//! Explicit local start only. Never connects to a peer, restores a grant, or
//! retries a remote action. Both entry points launch their own trusted binary.
use crate::shared_daemon::SharedDaemonClient;
use agentlink_domain::{DomainError, ErrorCode};
use std::{
    ffi::OsString,
    process::{Command, Stdio},
    time::Duration,
};

pub async fn ensure_local_daemon(
    client: &SharedDaemonClient,
    allow_start: bool,
    args: impl IntoIterator<Item = OsString>,
) -> Result<(), DomainError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let probe = || async {
        tokio::time::timeout_at(deadline, client.require_connect_support())
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::Timeout, "local daemon readiness not confirmed")
            })?
    };
    let may_start = |error: &DomainError| -> Result<bool, DomainError> {
        Ok(match error.code() {
            ErrorCode::NetworkFailure => true,
            ErrorCode::Unauthenticated | ErrorCode::PermissionDenied => {
                !client.endpoint_present()?
            }
            _ => false,
        })
    };
    match probe().await {
        Ok(()) => return Ok(()),
        Err(e) if !allow_start || !may_start(&e)? => return Err(e),
        Err(_) => {}
    }
    let exe = std::env::current_exe().map_err(|_| {
        DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "cannot locate local daemon executable",
        )
    })?;
    let mut command = Command::new(exe);
    command
        .args(args)
        .env_remove("AGENTLINK_PERF_METRICS_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        // Do not deliver the launching shell's foreground group signals to
        // the local owner. This is not a service or a launch-on-login hook.
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|_| {
        DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "cannot start local shared daemon",
        )
    })?;
    let (ended, mut end) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let status = child.wait();
        let _ = ended.send(status);
    });
    loop {
        let failure = match probe().await {
            Ok(()) => return Ok(()),
            Err(e) if may_start(&e)? => e,
            Err(e) => return Err(e),
        };
        if end.try_recv().is_ok() {
            // A second launcher may have obtained the owner lock first.
            return match probe().await {
                Ok(()) => Ok(()),
                Err(e) if may_start(&e)? => Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    format!("shared daemon startup failed: {}", failure.message()),
                )),
                Err(e) => Err(e),
            };
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(DomainError::new(
                ErrorCode::Timeout,
                "shared daemon startup not confirmed",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
