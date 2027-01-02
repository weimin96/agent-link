//! Shared, bounded local IPC framing. Unix relies on kernel peer credentials;
//! Windows uses an owner-private encrypted SQLite credential and Noise authentication/encryption.
use agentlink_domain::{DomainError, ErrorCode};
use serde::Serialize;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf,
    WriteHalf,
};

pub const MAX_IPC_FRAME_BYTES: usize = 256 * 1024;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(130);
pub const RESPONSE_TIMEOUT: Duration = Duration::from_secs(35 * 60);
const CHUNK_BYTES: usize = 60 * 1024;
const TAG_BYTES: usize = 16;
#[cfg(any(windows, test))]
const HANDSHAKE_MAX: usize = 128;
#[cfg(any(windows, test))]
const HANDSHAKE_SUITE: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
#[cfg(any(windows, test))]
// Stable local IPC v1 Noise binding for already installed aliases and daemons.
const HANDSHAKE_PROLOGUE: &[u8] = b"agentlink/local-ipc/v1/";

pub(crate) trait IpcIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IpcIo for T {}
type Stream = Box<dyn IpcIo>;
type Cipher = Arc<Mutex<Option<snow::TransportState>>>;

pub struct IpcReader {
    inner: BufReader<ReadHalf<Stream>>,
    cipher: Option<Cipher>,
}
pub struct IpcWriter {
    inner: WriteHalf<Stream>,
    cipher: Option<Cipher>,
}

fn err(code: ErrorCode, message: &str) -> DomainError {
    DomainError::new(code, message)
}
fn auth_error() -> DomainError {
    err(
        ErrorCode::Unauthenticated,
        "local IPC authentication failed",
    )
}
fn io_error() -> DomainError {
    err(ErrorCode::NetworkFailure, "local IPC transport failure")
}
fn deadline() -> DomainError {
    err(ErrorCode::Timeout, "local IPC deadline exceeded")
}
fn invalid_frame() -> DomainError {
    err(ErrorCode::ProtocolViolation, "invalid local IPC frame")
}
fn too_large() -> DomainError {
    err(ErrorCode::MessageTooLarge, "IPC frame exceeds 256 KiB")
}

fn split(stream: impl IpcIo + 'static, cipher: Option<Cipher>) -> (IpcReader, IpcWriter) {
    let (reader, writer) = tokio::io::split(Box::new(stream) as Stream);
    (
        IpcReader {
            inner: BufReader::new(reader),
            cipher: cipher.clone(),
        },
        IpcWriter {
            inner: writer,
            cipher,
        },
    )
}

#[cfg(unix)]
pub fn unix_connection(stream: tokio::net::UnixStream) -> (IpcReader, IpcWriter) {
    split(stream, None)
}

async fn read_packet(
    stream: &mut (impl AsyncRead + Unpin),
    min: usize,
    max: usize,
) -> Result<Vec<u8>, DomainError> {
    let len = usize::from(stream.read_u16().await.map_err(|_| io_error())?);
    if !(min..=max).contains(&len) {
        return Err(invalid_frame());
    }
    let mut bytes = vec![0; len];
    stream
        .read_exact(&mut bytes)
        .await
        .map_err(|_| io_error())?;
    Ok(bytes)
}

async fn write_packet(
    stream: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
) -> Result<(), DomainError> {
    let len = u16::try_from(bytes.len()).map_err(|_| too_large())?;
    stream.write_u16(len).await.map_err(|_| io_error())?;
    stream.write_all(bytes).await.map_err(|_| io_error())?;
    stream.flush().await.map_err(|_| io_error())
}

/// Handshake is deliberately symmetric in possession of an OS-user secret.
/// No request or fingerprint is sent until the remote endpoint proves it.
/// Endpoint-specific prologue prevents credentials being used in another protocol.
#[cfg(any(windows, test))]
pub(crate) async fn authenticated_connection(
    mut stream: impl IpcIo + 'static,
    key: &[u8; 32],
    endpoint: &[u8],
    initiator: bool,
) -> Result<(IpcReader, IpcWriter), DomainError> {
    let mut prologue = HANDSHAKE_PROLOGUE.to_vec();
    prologue.extend_from_slice(endpoint);
    let params = HANDSHAKE_SUITE.parse().map_err(|_| auth_error())?;
    let builder = snow::Builder::new(params).psk(0, key).prologue(&prologue);
    let mut hs = if initiator {
        builder.build_initiator()
    } else {
        builder.build_responder()
    }
    .map_err(|_| auth_error())?;
    let mut buffer = [0u8; HANDSHAKE_MAX];
    tokio::time::timeout(REQUEST_TIMEOUT, async {
        if initiator {
            let n = hs
                .write_message(&[], &mut buffer)
                .map_err(|_| auth_error())?;
            write_packet(&mut stream, &buffer[..n]).await?;
            let msg = read_packet(&mut stream, 1, HANDSHAKE_MAX).await?;
            if hs
                .read_message(&msg, &mut buffer)
                .map_err(|_| auth_error())?
                != 0
            {
                return Err(auth_error());
            }
        } else {
            let msg = read_packet(&mut stream, 1, HANDSHAKE_MAX).await?;
            if hs
                .read_message(&msg, &mut buffer)
                .map_err(|_| auth_error())?
                != 0
            {
                return Err(auth_error());
            }
            let n = hs
                .write_message(&[], &mut buffer)
                .map_err(|_| auth_error())?;
            write_packet(&mut stream, &buffer[..n]).await?;
        }
        Ok::<_, DomainError>(())
    })
    .await
    .map_err(|_| deadline())??;
    let state = hs.into_transport_mode().map_err(|_| auth_error())?;
    Ok(split(stream, Some(Arc::new(Mutex::new(Some(state))))))
}

pub async fn read_frame(reader: &mut IpcReader, timeout: Duration) -> Result<Vec<u8>, DomainError> {
    let result = tokio::time::timeout(timeout, async {
        let mut buf = Vec::new();
        if let Some(cipher) = &reader.cipher {
            loop {
                let packet = read_packet(
                    &mut reader.inner,
                    TAG_BYTES + 2,
                    CHUNK_BYTES + 1 + TAG_BYTES,
                )
                .await?;
                let mut plain = vec![0; packet.len()];
                let n = cipher
                    .lock()
                    .map_err(|_| auth_error())?
                    .as_mut()
                    .ok_or_else(auth_error)?
                    .read_message(&packet, &mut plain)
                    .map_err(|_| auth_error())?;
                if n < 2 {
                    return Err(invalid_frame());
                }
                let chunk = &plain[1..n];
                if buf.len().saturating_add(chunk.len()) > MAX_IPC_FRAME_BYTES {
                    return Err(too_large());
                }
                buf.extend_from_slice(chunk);
                match plain[0] {
                    1 if !chunk.is_empty() => break,
                    0 if chunk.len() == CHUNK_BYTES => {}
                    _ => return Err(invalid_frame()),
                }
            }
        } else {
            let mut bounded = (&mut reader.inner).take((MAX_IPC_FRAME_BYTES + 1) as u64);
            bounded
                .read_until(b'\n', &mut buf)
                .await
                .map_err(|_| io_error())?;
            if buf.len() > MAX_IPC_FRAME_BYTES {
                return Err(too_large());
            }
        }
        if buf.is_empty() {
            return Err(io_error());
        }
        if buf.last() != Some(&b'\n') {
            return Err(invalid_frame());
        }
        Ok(buf)
    })
    .await
    .map_err(|_| deadline())
    .and_then(|value| value);
    if result.is_err() {
        poison(reader.cipher.as_ref());
    }
    result
}

fn poison(cipher: Option<&Cipher>) {
    if let Some(cipher) = cipher {
        if let Ok(mut state) = cipher.lock() {
            *state = None;
        }
    }
}

pub async fn write_frame(
    writer: &mut IpcWriter,
    value: &impl Serialize,
) -> Result<(), DomainError> {
    let mut buf = serde_json::to_vec(value)
        .map_err(|_| err(ErrorCode::InternalError, "failed encoding IPC frame"))?;
    buf.push(b'\n');
    if buf.len() > MAX_IPC_FRAME_BYTES {
        return Err(too_large());
    }
    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        if let Some(cipher) = &writer.cipher {
            let count = buf.len().div_ceil(CHUNK_BYTES);
            for (i, chunk) in buf.chunks(CHUNK_BYTES).enumerate() {
                let mut plain = Vec::with_capacity(chunk.len() + 1);
                plain.push(u8::from(i + 1 == count));
                plain.extend_from_slice(chunk);
                let mut packet = vec![0; plain.len() + TAG_BYTES];
                let n = cipher
                    .lock()
                    .map_err(|_| auth_error())?
                    .as_mut()
                    .ok_or_else(auth_error)?
                    .write_message(&plain, &mut packet)
                    .map_err(|_| auth_error())?;
                write_packet(&mut writer.inner, &packet[..n]).await?;
            }
        } else {
            writer.inner.write_all(&buf).await.map_err(|_| io_error())?;
            writer.inner.flush().await.map_err(|_| io_error())?;
        }
        Ok(())
    })
    .await
    .map_err(|_| deadline())
    .and_then(|value| value);
    if result.is_err() {
        poison(writer.cipher.as_ref());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn authenticated_ipc_large_frames_and_typed_reply() -> Result<(), DomainError> {
        let (a, b) = tokio::io::duplex(4096);
        let key = [42; 32];
        let (client, server) = tokio::join!(
            authenticated_connection(a, &key, b"test", true),
            authenticated_connection(b, &key, b"test", false)
        );
        let (mut cr, mut cw) = client?;
        let (mut sr, mut sw) = server?;
        let value = json!({"multibyte":"中文".repeat(40_000)});
        let (sent, got) = tokio::join!(
            write_frame(&mut cw, &value),
            read_frame(&mut sr, REQUEST_TIMEOUT)
        );
        sent?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&got?).ok(),
            Some(value)
        );
        let reply = json!({"ok":true});
        let (sent, got) = tokio::join!(
            write_frame(&mut sw, &reply),
            read_frame(&mut cr, REQUEST_TIMEOUT)
        );
        sent?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&got?).ok(),
            Some(json!({"ok":true}))
        );
        Ok(())
    }
    #[tokio::test]
    async fn wrong_secret_or_endpoint_cannot_authenticate() {
        for (key, endpoint) in [
            ([43; 32], b"same".as_slice()),
            ([42; 32], b"other".as_slice()),
        ] {
            let (a, b) = tokio::io::duplex(4096);
            let (client, server) = tokio::join!(
                authenticated_connection(a, &[42; 32], b"same", true),
                authenticated_connection(b, &key, endpoint, false)
            );
            assert!(client.is_err());
            assert!(server.is_err());
        }
    }
    #[tokio::test]
    async fn oversized_local_frame_rejected_without_sending() -> Result<(), DomainError> {
        let (a, b) = tokio::io::duplex(4096);
        let key = [42; 32];
        let (client, server) = tokio::join!(
            authenticated_connection(a, &key, b"test", true),
            authenticated_connection(b, &key, b"test", false)
        );
        let (_, mut cw) = client?;
        let (mut sr, _) = server?;
        let result = write_frame(&mut cw, &"x".repeat(MAX_IPC_FRAME_BYTES)).await;
        assert!(result.is_err_and(|e| e.code() == ErrorCode::MessageTooLarge));
        write_frame(&mut cw, &json!({"ok":true})).await?;
        let value = read_frame(&mut sr, REQUEST_TIMEOUT).await?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&value).ok(),
            Some(json!({"ok":true}))
        );
        Ok(())
    }
    async fn pair() -> Result<((IpcReader, IpcWriter), (IpcReader, IpcWriter)), DomainError> {
        let (a, b) = tokio::io::duplex(4096);
        let (a, b) = tokio::join!(
            authenticated_connection(a, &[42; 32], b"fixture", true),
            authenticated_connection(b, &[42; 32], b"fixture", false)
        );
        Ok((a?, b?))
    }
    fn encrypted_packet(writer: &IpcWriter, plain: &[u8]) -> Result<Vec<u8>, DomainError> {
        let mut packet = vec![0; plain.len() + TAG_BYTES];
        let cipher = writer.cipher.as_ref().ok_or_else(auth_error)?;
        let n = cipher
            .lock()
            .map_err(|_| auth_error())?
            .as_mut()
            .ok_or_else(auth_error)?
            .write_message(plain, &mut packet)
            .map_err(|_| auth_error())?;
        packet.truncate(n);
        Ok(packet)
    }
    #[tokio::test]
    async fn tampered_ciphertext_poison_both_directions() -> Result<(), DomainError> {
        let ((_, mut client), (mut server, mut response)) = pair().await?;
        let mut packet = encrypted_packet(&client, b"\x01{\"sentinel\":\"raw-private-value\"}\n")?;
        assert!(!packet
            .windows(b"raw-private-value".len())
            .any(|w| w == b"raw-private-value"));
        let last = packet.last_mut().ok_or_else(invalid_frame)?;
        *last ^= 0x80;
        write_packet(&mut client.inner, &packet).await?;
        assert!(read_frame(&mut server, REQUEST_TIMEOUT)
            .await
            .is_err_and(|e| e.code() == ErrorCode::Unauthenticated));
        assert!(write_frame(&mut response, &json!({"ok":true}))
            .await
            .is_err_and(|e| e.code() == ErrorCode::Unauthenticated));
        Ok(())
    }
    #[tokio::test]
    async fn replayed_record_rejected_after_valid_frame() -> Result<(), DomainError> {
        let ((_, mut client), (mut server, _)) = pair().await?;
        let packet = encrypted_packet(&client, b"\x01{\"ok\":true}\n")?;
        write_packet(&mut client.inner, &packet).await?;
        assert_eq!(
            read_frame(&mut server, REQUEST_TIMEOUT).await?,
            b"{\"ok\":true}\n"
        );
        write_packet(&mut client.inner, &packet).await?;
        assert!(read_frame(&mut server, REQUEST_TIMEOUT)
            .await
            .is_err_and(|e| e.code() == ErrorCode::Unauthenticated));
        Ok(())
    }
    #[tokio::test]
    async fn truncation_does_not_release_partial_frame() -> Result<(), DomainError> {
        let ((reader, mut client), (mut server, _)) = pair().await?;
        let packet = encrypted_packet(&client, b"\x01{\"ok\":true}\n")?;
        let len = u16::try_from(packet.len()).map_err(|_| too_large())?;
        client.inner.write_u16(len).await.map_err(|_| io_error())?;
        client
            .inner
            .write_all(&packet[..packet.len() / 2])
            .await
            .map_err(|_| io_error())?;
        drop(client);
        drop(reader);
        assert!(read_frame(&mut server, REQUEST_TIMEOUT)
            .await
            .is_err_and(|e| e.code() == ErrorCode::NetworkFailure));
        Ok(())
    }
    #[tokio::test]
    async fn previous_session_record_not_valid_on_fresh_handshake() -> Result<(), DomainError> {
        let ((_, client), (_, _)) = pair().await?;
        let packet = encrypted_packet(&client, b"\x01{\"ok\":true}\n")?;
        let ((_, mut attacker), (mut server, _)) = pair().await?;
        write_packet(&mut attacker.inner, &packet).await?;
        assert!(read_frame(&mut server, REQUEST_TIMEOUT)
            .await
            .is_err_and(|e| e.code() == ErrorCode::Unauthenticated));
        Ok(())
    }
}
