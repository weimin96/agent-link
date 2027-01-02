//! Windows local-only named pipes with a mutually authenticated, encrypted
//! Noise channel bound to a fresh encrypted SQLite vault secret. The owner-private
//! vault ACL scopes access: default pipe ACLs alone are not treated as identity.
//! The pipe rejects network clients and Tokio opens with identification-only
//! QoS (the server cannot impersonate the client). No plaintext fallback.
use crate::ipc::{authenticated_connection, IpcReader, IpcWriter, REQUEST_TIMEOUT};
use agentlink_domain::{DomainError, ErrorCode};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use zeroize::Zeroizing;

// Stable authenticated IPC credential namespace and SID-derived pipe layout.
const SERVICE: &str = "agentlink-local-ipc-v1";
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

fn err(code: ErrorCode, message: &str) -> DomainError {
    DomainError::new(code, message)
}
fn denied(message: &str) -> DomainError {
    err(ErrorCode::PermissionDenied, message)
}
fn auth() -> DomainError {
    err(
        ErrorCode::Unauthenticated,
        "Windows local encrypted IPC credential unavailable; no IPC fallback",
    )
}

pub fn default_socket_path() -> PathBuf {
    agentlink_identity::local_paths::discover()
        .map(|p| p.socket_path)
        .unwrap_or_default()
}

fn checked_dir(path: &Path, create: bool) -> Result<PathBuf, DomainError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && create => match fs::create_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(denied("cannot create Windows user IPC directory")),
        },
        Ok(_) => {}
        Err(_) => return Err(denied("Windows user IPC directory unavailable")),
    }
    let metadata =
        fs::symlink_metadata(path).map_err(|_| denied("cannot inspect Windows IPC directory"))?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied("Windows IPC directory must not be a reparse point"));
    }
    path.canonicalize()
        .map_err(|_| denied("cannot resolve Windows IPC directory"))
}

struct Endpoint {
    profile: String,
    pipe: String,
}
fn endpoint(path: &Path, create: bool) -> Result<Endpoint, DomainError> {
    // Avoid leaking controller-pull metadata outside the OS user profile.
    let paths = agentlink_identity::local_paths::discover()?;
    let paths = if create { paths.prepare()? } else { paths };
    let ipc_dir = paths
        .socket_path
        .parent()
        .ok_or_else(|| denied("Windows IPC directory unavailable"))?;
    let app_dir = ipc_dir
        .parent()
        .ok_or_else(|| denied("Windows application directory unavailable"))?;
    let app = checked_dir(app_dir, create)?;
    let ipc = checked_dir(&app.join("ipc"), create)?;
    let supplied = path
        .parent()
        .ok_or_else(|| denied("Windows IPC endpoint needs an explicit parent directory"))?;
    let parent = checked_dir(supplied, false)?;
    if parent != ipc {
        return Err(denied(
            "Windows IPC endpoint must use the verified owner application IPC directory",
        ));
    }
    let file = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
        })
        .ok_or_else(|| denied("invalid Windows IPC endpoint name"))?;
    // There is never an endpoint file on Windows: refuse shadow entries.
    match fs::symlink_metadata(parent.join(file)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(denied("Windows IPC endpoint marker must not exist")),
    }
    let mut hash = Sha256::new();
    hash.update(b"agentlink-windows-pipe-v1");
    for unit in ipc.as_os_str().encode_wide() {
        hash.update(unit.to_le_bytes());
    }
    hash.update([0, 0]);
    hash.update(file.to_ascii_lowercase().as_bytes());
    let profile = hex::encode(hash.finalize());
    let pipe = format!(r"\\.\pipe\agentlink-{}", profile);
    Ok(Endpoint { profile, pipe })
}
/// Prepare the same scoped endpoint directory without opening a pipe/vault.
pub fn prepare_metadata_parent(path: &Path) -> Result<PathBuf, DomainError> {
    endpoint(path, true)?;
    path.parent()
        .ok_or_else(|| denied("IPC metadata directory unavailable"))?
        .canonicalize()
        .map_err(|_| denied("cannot resolve IPC metadata directory"))
}

fn credential_store() -> agentlink_identity::SqliteCredentialStore {
    agentlink_identity::SqliteCredentialStore::new(SERVICE)
}
fn read_key(profile: &str) -> Result<Zeroizing<[u8; 32]>, DomainError> {
    let secret = credential_store().load_secret(profile)?.ok_or_else(auth)?;
    let mut key = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(secret.expose(), &mut *key).map_err(|_| auth())?;
    Ok(key)
}
fn instance(pipe: &str, first: bool) -> Result<NamedPipeServer, DomainError> {
    ServerOptions::new()
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .max_instances(34)
        .create(pipe)
        .map_err(|_| {
            err(
                if first {
                    ErrorCode::RequestConflict
                } else {
                    ErrorCode::NetworkFailure
                },
                "cannot bind Windows local pipe",
            )
        })
}
pub struct PipeOwner {
    endpoint: Endpoint,
    listener: NamedPipeServer,
    key: Arc<Zeroizing<[u8; 32]>>,
}
impl PipeOwner {
    pub fn bind(path: &Path) -> Result<Self, DomainError> {
        let endpoint = endpoint(path, true)?;
        // Claim the kernel name before rotating the user's credential.
        let listener = instance(&endpoint.pipe, true)?;
        let mut key = Zeroizing::new([0u8; 32]);
        OsRng.try_fill_bytes(&mut *key).map_err(|_| auth())?;
        let encoded = Zeroizing::new(hex::encode(&*key));
        credential_store().save_secret(&endpoint.profile, &encoded)?;
        Ok(Self {
            endpoint,
            listener,
            key: Arc::new(key),
        })
    }
    pub async fn accept(&mut self) -> Result<PendingPipe, DomainError> {
        loop {
            match self.listener.connect().await {
                Ok(()) => break,
                Err(error)
                    if error.raw_os_error().is_some_and(|code| {
                        code == windows_sys::Win32::Foundation::ERROR_NO_DATA as i32
                            || code
                                == windows_sys::Win32::Foundation::ERROR_PIPE_NOT_CONNECTED as i32
                    }) =>
                {
                    // Client may close before ConnectNamedPipe observes it.
                    // Replace our own listener, not the daemon or its key.
                    self.listener = instance(&self.endpoint.pipe, false)?;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(_) => {
                    return Err(err(
                        ErrorCode::NetworkFailure,
                        "Windows local pipe accept failed",
                    ))
                }
            }
        }
        // Keep an owned listener alive before handing off the connected instance.
        let next = instance(&self.endpoint.pipe, false)?;
        let stream = std::mem::replace(&mut self.listener, next);
        Ok(PendingPipe {
            stream,
            profile: self.endpoint.profile.clone(),
            key: self.key.clone(),
        })
    }
}
impl Drop for PipeOwner {
    fn drop(&mut self) {
        // Retain the kernel listener until the owner-scoped matching credential
        // is removed. A crash may leave a stale credential; startup rotates it.
        if read_key(&self.endpoint.profile).is_ok_and(|current| *current == **self.key) {
            let _ = credential_store().forget_secret(&self.endpoint.profile);
        }
    }
}
pub struct PendingPipe {
    stream: NamedPipeServer,
    profile: String,
    key: Arc<Zeroizing<[u8; 32]>>,
}
impl PendingPipe {
    pub async fn authenticate(self) -> Result<(IpcReader, IpcWriter), DomainError> {
        authenticated_connection(self.stream, &self.key, self.profile.as_bytes(), false).await
    }
}
/// Local kernel-name presence only. This does not authenticate or read any
/// data; the actual connect path must still verify the credential and Noise.
pub fn listener_present(path: &Path) -> Result<bool, DomainError> {
    let parent = path
        .parent()
        .ok_or_else(|| denied("invalid Windows IPC path"))?;
    if let Err(error) = fs::symlink_metadata(parent) {
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(false);
        }
        return Err(denied("cannot inspect Windows IPC parent"));
    }
    let endpoint = endpoint(path, false)?;
    match ClientOptions::new().open(&endpoint.pipe) {
        Ok(stream) => {
            drop(stream);
            Ok(true)
        }
        Err(error)
            if error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND as i32) =>
        {
            Ok(false)
        }
        Err(error)
            if error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32) =>
        {
            Ok(true)
        }
        Err(_) => Err(denied("cannot verify local pipe presence")),
    }
}

pub async fn connect(path: &Path) -> Result<(IpcReader, IpcWriter), DomainError> {
    let endpoint = endpoint(path, false)?;
    let key = read_key(&endpoint.profile)?;
    let stream = tokio::time::timeout(REQUEST_TIMEOUT, async {
        loop {
            // Tokio's default SECURITY_IDENTIFICATION QoS prevents impersonation.
            match ClientOptions::new().open(&endpoint.pipe) {
                Ok(stream) => break Ok(stream),
                Err(e)
                    if e.raw_os_error()
                        == Some(windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32) =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await
                }
                Err(_) => {
                    break Err(err(
                        ErrorCode::NetworkFailure,
                        "local session daemon unavailable; check agentlink daemon --background",
                    ))
                }
            }
        }
    })
    .await
    .map_err(|_| err(ErrorCode::Timeout, "Windows local IPC connection timed out"))??;
    authenticated_connection(stream, &key, endpoint.profile.as_bytes(), true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{read_frame, write_frame};
    use serde_json::json;

    // Unique credential and pipe, never the user's actual default endpoint.
    #[tokio::test]
    async fn native_pipe_credential_rotation_and_bidirectional_frames() -> Result<(), DomainError> {
        let mut id = [0u8; 16];
        OsRng.try_fill_bytes(&mut id).map_err(|_| auth())?;
        let path = default_socket_path().with_file_name(format!("test-{}.sock", hex::encode(id)));
        let mut owner = PipeOwner::bind(&path)?;
        let profile = owner.endpoint.profile.clone();
        let previous = read_key(&profile)?;
        assert!(PipeOwner::bind(&path).is_err_and(|e| e.code() == ErrorCode::RequestConflict));
        let (client, server) = tokio::join!(connect(&path), async {
            owner.accept().await?.authenticate().await
        });
        let (mut cr, mut cw) = client?;
        let (mut sr, mut sw) = server?;
        let request = json!({"data":"中文".repeat(20_000)});
        let (sent, received) = tokio::join!(
            write_frame(&mut cw, &request),
            read_frame(&mut sr, REQUEST_TIMEOUT)
        );
        sent?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&received?).ok(),
            Some(request)
        );
        let response = json!({"ok":true});
        let (sent, received) = tokio::join!(
            write_frame(&mut sw, &response),
            read_frame(&mut cr, REQUEST_TIMEOUT)
        );
        sent?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&received?).ok(),
            Some(response)
        );
        drop((cr, cw, sr, sw));
        drop(owner);
        assert!(read_key(&profile).is_err());
        // After used named-pipe instances are dropped, Tokio's IOCP
        // registration releases the kernel pipe name on the next reactor
        // turn. A same-process restart must let that turn run instead of
        // treating the transient name as another live owner.
        let mut restarted = None;
        for _ in 0..32 {
            match PipeOwner::bind(&path) {
                Ok(owner) => {
                    restarted = Some(owner);
                    break;
                }
                Err(error) if error.code() == ErrorCode::RequestConflict => {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(error),
            }
        }
        let mut restarted = restarted
            .ok_or_else(|| err(ErrorCode::RequestConflict, "cannot bind Windows local pipe"))?;
        assert!(*read_key(&profile)? != *previous);
        let stale = ClientOptions::new()
            .open(&restarted.endpoint.pipe)
            .map_err(|_| auth())?;
        let (client, server) = tokio::join!(
            authenticated_connection(stale, &previous, profile.as_bytes(), true),
            async { restarted.accept().await?.authenticate().await }
        );
        assert!(client.is_err() && server.is_err());
        drop(restarted);
        assert!(read_key(&profile).is_err());
        Ok(())
    }
}
