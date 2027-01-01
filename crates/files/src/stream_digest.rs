//! A single ordered SHA state with one optional checkpoint. The reader retains
//! ownership of the open file; bytes, not paths, cross the bounded worker queue.
use agentlink_domain::{DomainError, ErrorCode};
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Read};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc::sync_channel,
};

const SERIAL_BLOCK: usize = 64 * 1024;
const LARGE_SCAN: u64 = 1024 * 1024;
const BLOCK: usize = 256 * 1024;
static HELPERS: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_OPS: AtomicUsize = AtomicUsize::new(0);
static QUEUED_BYTES: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
struct ActiveDigestOp;
impl Drop for ActiveDigestOp {
    fn drop(&mut self) {
        ACTIVE_OPS.fetch_sub(1, Ordering::Relaxed);
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestPipelineStats {
    pub active_operations: usize,
    pub active_helpers: usize,
    pub queued_block_bytes: usize,
    pub block_bytes: usize,
}
pub fn digest_pipeline_stats() -> DigestPipelineStats {
    DigestPipelineStats {
        active_operations: ACTIVE_OPS.load(Ordering::Relaxed),
        active_helpers: HELPERS.load(Ordering::Relaxed),
        queued_block_bytes: usize::try_from(QUEUED_BYTES.load(Ordering::Relaxed).max(0))
            .unwrap_or(0),
        block_bytes: BLOCK,
    }
}
struct Slot;
impl Slot {
    fn acquire() -> Option<Self> {
        HELPERS
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < 4).then_some(n + 1)
            })
            .ok()
            .map(|_| Self)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        HELPERS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn io_error() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "failed reading file for hash")
}
fn size_error() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "file size changed during digest",
    )
}

/// Unfinalized SHA-256 state for resuming the same verified file stream.
/// This is only an in-memory accumulator, never a serialized resume authority.
#[derive(Clone, Default)]
pub struct FileDigest(Sha256);

impl FileDigest {
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
    pub fn into_hex(self) -> String {
        hex::encode(self.0.finalize())
    }
}

pub struct FileDigests {
    pub bytes: u64,
    pub full_sha256: String,
    pub prefix: FileDigest,
}

struct State {
    sha: Sha256,
    prefix: Option<Sha256>,
    checkpoint: u64,
    seen: u64,
}

impl State {
    fn update(&mut self, data: &[u8]) {
        let remaining = self.checkpoint - self.seen.min(self.checkpoint);
        if self.prefix.is_none() && remaining <= data.len() as u64 {
            let (before, after) = data.split_at(remaining as usize);
            self.sha.update(before);
            self.prefix = Some(self.sha.clone());
            self.sha.update(after);
        } else {
            self.sha.update(data);
        }
        self.seen += data.len() as u64;
    }
}

/// Return a full digest and a continuation state at exactly `prefix_at`, or
/// fail without exposing a partial success. Neither digest is a durability receipt.
pub fn read_file_digests(
    mut reader: impl Read,
    max_bytes: u64,
    prefix_at: u64,
    mut check: impl FnMut() -> Result<(), DomainError>,
) -> Result<FileDigests, DomainError> {
    let _active_op = {
        ACTIVE_OPS.fetch_add(1, Ordering::Relaxed);
        ActiveDigestOp
    };
    if prefix_at > max_bytes {
        return Err(size_error());
    }
    let mut state = State {
        sha: Sha256::new(),
        prefix: (prefix_at == 0).then(Sha256::new),
        checkpoint: prefix_at,
        seen: 0,
    };
    let mut taken = 0u64;
    let mut read = |buf: &mut [u8]| loop {
        check()?;
        let limit =
            (buf.len() as u64).min(max_bytes.saturating_sub(taken).saturating_add(1)) as usize;
        match reader.read(&mut buf[..limit]) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(io_error()),
            Ok(n) if n > limit => return Err(io_error()),
            Ok(n) => {
                taken = taken
                    .checked_add(n as u64)
                    .filter(|n| *n <= max_bytes)
                    .ok_or_else(size_error)?;
                return Ok(n);
            }
        }
    };
    let mut buf = vec![0u8; SERIAL_BLOCK];
    while state.seen < LARGE_SCAN || max_bytes <= LARGE_SCAN {
        let n = read(&mut buf)?;
        if n == 0 {
            check()?;
            return finish(state);
        }
        state.update(&buf[..n]);
    }

    // Small reads never spawn a helper. When four others are active (or the OS
    // refuses a thread), continue serially rather than allocating another queue.
    let pipelined = if let Some(_slot) = Slot::acquire() {
        std::thread::scope(|scope| -> Result<bool, DomainError> {
            let (send, receive) = sync_channel::<(Vec<u8>, usize)>(1);
            let (recycle, spare) = sync_channel(2);
            let digest = &mut state;
            let Ok(worker) = std::thread::Builder::new()
                .name("file-digest".into())
                .spawn_scoped(scope, move || {
                    while let Ok((buf, n)) = receive.recv() {
                        QUEUED_BYTES.fetch_sub(BLOCK as isize, Ordering::Relaxed);
                        digest.update(&buf[..n]);
                        if recycle.send(buf).is_err() {
                            break;
                        }
                    }
                })
            else {
                return Ok(false);
            };
            buf.resize(BLOCK, 0);
            let mut next = Some(vec![0u8; BLOCK]);
            let result = (|| loop {
                let n = read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                QUEUED_BYTES.fetch_add(BLOCK as isize, Ordering::Relaxed);
                if send.send((std::mem::take(&mut buf), n)).is_err() {
                    QUEUED_BYTES.fetch_sub(BLOCK as isize, Ordering::Relaxed);
                    return Err(io_error());
                }
                buf = match next.take() {
                    Some(buf) => buf,
                    None => spare.recv().map_err(|_| io_error())?,
                };
            })();
            drop(send);
            worker.join().map_err(|_| io_error())?;
            result.map(|()| true)
        })?
    } else {
        false
    };
    if !pipelined {
        loop {
            let n = read(&mut buf)?;
            if n == 0 {
                break;
            }
            state.update(&buf[..n]);
        }
    }
    check()?;
    finish(state)
}

fn finish(state: State) -> Result<FileDigests, DomainError> {
    Ok(FileDigests {
        bytes: state.seen,
        full_sha256: hex::encode(state.sha.finalize()),
        prefix: FileDigest(state.prefix.ok_or_else(size_error)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pipeline_counters_balance_after_serial_and_pipelined_digests() -> Result<(), DomainError> {
        let before = digest_pipeline_stats();
        assert_eq!(before.active_operations, 0);
        assert_eq!(before.active_helpers, 0);
        assert_eq!(before.queued_block_bytes, 0);
        let small = vec![3u8; 4096];
        let d1 = read_file_digests(&small[..], u64::MAX, 0, || Ok(()))?;
        assert_eq!(d1.full_sha256, hex::encode(Sha256::digest(&small)));
        let large = vec![7u8; 2 * 1024 * 1024 + 123];
        let d2 = read_file_digests(&large[..], u64::MAX, 1024, || Ok(()))?;
        assert_eq!(d2.full_sha256, hex::encode(Sha256::digest(&large)));
        let after = digest_pipeline_stats();
        assert_eq!(after.active_operations, 0);
        assert_eq!(after.active_helpers, 0);
        assert_eq!(after.queued_block_bytes, 0);
        Ok(())
    }
}
