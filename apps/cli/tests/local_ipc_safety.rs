#![cfg(unix)]

use devbridge_cli::daemon::{run_daemon, send_daemon_request, DaemonMessage, DaemonRequest};
use devbridge_domain::ErrorCode;
use devbridge_local_ipc::ipc::MAX_IPC_FRAME_BYTES;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn assert_start_rejected(path: &Path) -> TestResult {
    let result = tokio::time::timeout(Duration::from_secs(1), run_daemon(path)).await;
    assert!(
        matches!(result, Ok(Err(_))),
        "unsafe socket start was not rejected"
    );
    Ok(())
}

async fn ready(path: &Path) -> TestResult {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if send_daemon_request(path, &DaemonRequest::Ping)
                .await
                .is_ok()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn daemon_never_unlinks_files_symlinks_or_changes_existing_permissions() -> TestResult {
    let root = tempfile::tempdir()?;
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))?;
    let victim = root.path().join("core.sock");
    std::fs::write(&victim, "sentinel")?;
    assert_start_rejected(&victim).await?;
    assert_eq!(std::fs::read_to_string(&victim)?, "sentinel");
    let link = root.path().join("link.sock");
    symlink(&victim, &link)?;
    assert_start_rejected(&link).await?;
    assert!(std::fs::symlink_metadata(&link)?.file_type().is_symlink());
    let public = root.path().join("public");
    std::fs::create_dir(&public)?;
    std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o755))?;
    let old_mode = std::fs::metadata(&public)?.mode();
    assert_start_rejected(&public.join("core.sock")).await?;
    assert_eq!(std::fs::metadata(&public)?.mode(), old_mode);
    Ok(())
}

#[tokio::test]
async fn active_socket_cannot_be_replaced_stale_owned_socket_is_recovered() -> TestResult {
    let root = tempfile::tempdir()?;
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))?;
    let socket = root.path().join("core.sock");
    // A dropped listener leaves a real stale filesystem socket.
    drop(std::os::unix::net::UnixListener::bind(&socket)?);
    let path = socket.clone();
    let server = tokio::spawn(async move { run_daemon(&path).await });
    ready(&socket).await?;
    let inode = std::fs::symlink_metadata(&socket)?.ino();
    assert_start_rejected(&socket).await?;
    assert_eq!(std::fs::symlink_metadata(&socket)?.ino(), inode);
    assert!(send_daemon_request(&socket, &DaemonRequest::Ping)
        .await
        .is_ok());
    let reply = send_daemon_request(&socket, &DaemonRequest::Shutdown).await?;
    assert_eq!(reply["shutting_down"], true);
    tokio::time::timeout(Duration::from_secs(3), server).await???;
    assert!(!socket.exists());
    Ok(())
}

// The daemon sends one newline-terminated message, not an EOF-delimited body.
async fn assert_error_reply(stream: UnixStream, expected: ErrorCode) -> TestResult {
    let mut reader = BufReader::new(stream);
    let mut frame = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), reader.read_until(b'\n', &mut frame)).await??;
    assert_eq!(frame.last(), Some(&b'\n'));
    let response: DaemonMessage = serde_json::from_slice(&frame)?;
    assert!(matches!(response, DaemonMessage::Err { code, .. } if code == expected));
    Ok(())
}

#[tokio::test]
async fn oversized_or_truncated_client_frames_are_rejected_without_stopping_daemon() -> TestResult {
    let root = tempfile::tempdir()?;
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))?;
    let socket = root.path().join("core.sock");
    let path = socket.clone();
    let server = tokio::spawn(async move { run_daemon(&path).await });
    ready(&socket).await?;
    let mut stream = UnixStream::connect(&socket).await?;
    // No newline or EOF: send exactly one byte above the limit. This proves
    // the bounded reader rejects immediately and does not leave extra unread
    // bytes in the kernel (Linux can reset the stream when those are dropped).
    let oversized = vec![b'x'; MAX_IPC_FRAME_BYTES + 1];
    stream.write_all(&oversized).await?;
    assert_error_reply(stream, ErrorCode::MessageTooLarge).await?;
    assert!(send_daemon_request(&socket, &DaemonRequest::Ping)
        .await
        .is_ok());
    let mut stream = UnixStream::connect(&socket).await?;
    stream.write_all(br#"{"op":"ping"}"#).await?;
    stream.shutdown().await?;
    assert_error_reply(stream, ErrorCode::ProtocolViolation).await?;
    assert!(send_daemon_request(&socket, &DaemonRequest::Ping)
        .await
        .is_ok());
    send_daemon_request(&socket, &DaemonRequest::Shutdown).await?;
    tokio::time::timeout(Duration::from_secs(3), server).await???;
    Ok(())
}

#[tokio::test]
async fn lock_and_cleanup_never_follow_replaced_or_linked_entries() -> TestResult {
    let root = tempfile::tempdir()?;
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))?;
    let sentinel = root.path().join("sentinel");
    std::fs::write(&sentinel, "must remain intact")?;
    let link_socket = root.path().join("link.sock");
    symlink(&sentinel, root.path().join("link.sock.lock"))?;
    assert_start_rejected(&link_socket).await?;
    let hard_socket = root.path().join("hard.sock");
    std::fs::hard_link(&sentinel, root.path().join("hard.sock.lock"))?;
    assert_start_rejected(&hard_socket).await?;
    assert_eq!(std::fs::read_to_string(&sentinel)?, "must remain intact");

    let bad_ancestor = root.path().join("writable_ancestor");
    std::fs::create_dir(&bad_ancestor)?;
    std::fs::set_permissions(&bad_ancestor, std::fs::Permissions::from_mode(0o777))?;
    let private = bad_ancestor.join("private");
    std::fs::create_dir(&private)?;
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700))?;
    assert_start_rejected(&private.join("core.sock")).await?;

    // Even if the owner changes the path while the listener is live, shutdown
    // must not remove the replacement. Use an established authenticated stream.
    let socket = root.path().join("replaced.sock");
    let path = socket.clone();
    let server = tokio::spawn(async move { run_daemon(&path).await });
    ready(&socket).await?;
    assert_eq!(std::fs::symlink_metadata(&socket)?.mode() & 0o777, 0o600);
    let mut stream = UnixStream::connect(&socket).await?;
    std::fs::remove_file(&socket)?;
    std::fs::write(&socket, "replacement")?;
    stream.write_all(b"{\"op\":\"shutdown\"}\n").await?;
    let mut reply = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut reply)).await??;
    assert!(String::from_utf8_lossy(&reply).contains("shutting_down"));
    tokio::time::timeout(Duration::from_secs(3), server).await???;
    assert_eq!(std::fs::read_to_string(&socket)?, "replacement");
    Ok(())
}

#[tokio::test]
async fn new_default_path_does_not_change_or_replace_legacy_app_directory() -> TestResult {
    let home = tempfile::tempdir()?;
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700))?;
    let old = home.path().join(".devbridge");
    std::fs::create_dir(&old)?;
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755))?;
    let old_socket = old.join("core.sock");
    let listener = std::os::unix::net::UnixListener::bind(&old_socket)?;
    let inode = std::fs::symlink_metadata(&old_socket)?.ino();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_agentlink"))
            .args(["daemon"])
            .env("HOME", home.path())
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("legacy default daemon"));
    assert_eq!(std::fs::symlink_metadata(&old_socket)?.ino(), inode);
    drop(listener);
    // An unverified legacy profile is not silently replaced by a fresh
    // AgentLink daemon even after its listener exits.
    let retry = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_agentlink"))
            .args(["daemon"])
            .env("HOME", home.path())
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert!(!retry.status.success());
    assert!(String::from_utf8_lossy(&retry.stderr).contains("legacy default daemon"));
    assert_eq!(std::fs::metadata(&old)?.mode() & 0o777, 0o755);
    assert_eq!(std::fs::symlink_metadata(&old_socket)?.ino(), inode);
    assert!(!home.path().join(".agentlink-ipc").exists());
    Ok(())
}
