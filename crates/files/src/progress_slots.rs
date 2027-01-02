//! Fixed two-slot durable transfer receipts. Immutable transfer metadata is
//! committed separately once; each confirmed chunk overwrites only the other
//! slot after syncing data. A torn or partial slot falls back to the previous
//! checksum-valid receipt, never to unacknowledged bytes. The digest is an
//! accidental-corruption check bound to metadata, not authentication.
use agentlink_domain::{DomainError, ErrorCode};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

const SLOT_BYTES: usize = 80;
const HEADER_BYTES: usize = 48;
const FILE_BYTES: u64 = (2 * SLOT_BYTES) as u64;
// Stable persisted checkpoint hash domain; do not invalidate resumable transfers.
const DOMAIN: &[u8] = b"agentlink-transfer-progress-v3\0";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Receipt {
    pub generation: u64,
    pub offset: u64,
    pub prefix_sha256: [u8; 32],
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "durable transfer progress receipt unavailable",
    )
}
fn checksum(binding: &[u8; 32], header: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN);
    hasher.update(binding);
    hasher.update(header);
    hasher.finalize().into()
}
fn encode(binding: &[u8; 32], r: &Receipt) -> [u8; SLOT_BYTES] {
    let mut slot = [0; SLOT_BYTES];
    slot[..8].copy_from_slice(&r.generation.to_be_bytes());
    slot[8..16].copy_from_slice(&r.offset.to_be_bytes());
    slot[16..48].copy_from_slice(&r.prefix_sha256);
    let digest = checksum(binding, &slot[..HEADER_BYTES]);
    slot[HEADER_BYTES..].copy_from_slice(&digest);
    slot
}
fn decode(binding: &[u8; 32], slot: &[u8; SLOT_BYTES], index: usize) -> Option<Receipt> {
    if checksum(binding, &slot[..HEADER_BYTES]).as_slice() != &slot[HEADER_BYTES..] {
        return None;
    }
    let generation = u64::from_be_bytes(slot[..8].try_into().ok()?);
    if generation % 2 != index as u64 {
        return None;
    }
    Some(Receipt {
        generation,
        offset: u64::from_be_bytes(slot[8..16].try_into().ok()?),
        prefix_sha256: slot[16..48].try_into().ok()?,
    })
}
pub(crate) struct ProgressSlots {
    file: File,
    binding: [u8; 32],
    latest: Receipt,
}
impl ProgressSlots {
    pub(crate) fn initialize(mut file: File, binding: [u8; 32]) -> Result<Self, DomainError> {
        file.set_len(FILE_BYTES).map_err(|_| unavailable())?;
        let latest = Receipt {
            generation: 0,
            offset: 0,
            prefix_sha256: Sha256::digest([]).into(),
        };
        file.seek(SeekFrom::Start(0))
            .and_then(|_| file.write_all(&encode(&binding, &latest)))
            .and_then(|()| file.sync_all())
            .map_err(|_| unavailable())?;
        Ok(Self {
            file,
            binding,
            latest,
        })
    }
    pub(crate) fn open(mut file: File, binding: [u8; 32]) -> Result<Self, DomainError> {
        if file.metadata().map_err(|_| unavailable())?.len() != FILE_BYTES {
            return Err(unavailable());
        }
        let mut a = [0u8; SLOT_BYTES];
        let mut b = [0u8; SLOT_BYTES];
        file.seek(SeekFrom::Start(0))
            .and_then(|_| file.read_exact(&mut a))
            .and_then(|()| file.read_exact(&mut b))
            .map_err(|_| unavailable())?;
        let latest = match (decode(&binding, &a, 0), decode(&binding, &b, 1)) {
            (Some(a), Some(b)) => {
                let (older, newer) = if a.generation > b.generation {
                    (b, a)
                } else {
                    (a, b)
                };
                if older.generation.checked_add(1) != Some(newer.generation)
                    || older.offset >= newer.offset
                {
                    return Err(unavailable());
                }
                newer
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return Err(unavailable()),
        };
        Ok(Self {
            file,
            binding,
            latest,
        })
    }
    pub(crate) fn advance(
        &mut self,
        offset: u64,
        prefix_sha256: [u8; 32],
    ) -> Result<(), DomainError> {
        if offset <= self.latest.offset {
            return Err(unavailable());
        }
        let generation = self
            .latest
            .generation
            .checked_add(1)
            .ok_or_else(unavailable)?;
        let next = Receipt {
            generation,
            offset,
            prefix_sha256,
        };
        let index = (generation % 2) * SLOT_BYTES as u64;
        self.file
            .seek(SeekFrom::Start(index))
            .and_then(|_| self.file.write_all(&encode(&self.binding, &next)))
            .and_then(|()| self.file.sync_data())
            .map_err(|_| unavailable())?;
        self.latest = next;
        Ok(())
    }
    pub(crate) fn latest(&self) -> &Receipt {
        &self.latest
    }
    pub(crate) fn file(&self) -> &File {
        &self.file
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    #[test]
    fn torn_newest_slot_recovers_previous_durable_receipt() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("receipt");
        let binding = Sha256::digest(b"immutable metadata").into();
        {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?;
            let mut progress = ProgressSlots::initialize(f, binding)?;
            progress.advance(3, Sha256::digest(b"abc").into())?;
            progress.advance(6, Sha256::digest(b"abcdef").into())?;
            assert_eq!(progress.latest().offset, 6);
        }
        let mut damaged = OpenOptions::new().read(true).write(true).open(&path)?;
        damaged.seek(SeekFrom::Start(20))?;
        damaged.write_all(&[0x42; 6])?;
        damaged.sync_all()?;
        drop(damaged);
        let recovered = ProgressSlots::open(
            OpenOptions::new().read(true).write(true).open(&path)?,
            binding,
        )?;
        assert_eq!(recovered.latest().offset, 3);
        assert_eq!(
            recovered.latest().prefix_sha256,
            <[u8; 32]>::from(Sha256::digest(b"abc"))
        );
        assert!(
            ProgressSlots::open(File::open(&path)?, Sha256::digest(b"other metadata").into())
                .is_err()
        );
        Ok(())
    }
    #[test]
    fn actual_read_only_write_failure_keeps_old_receipt() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("receipt");
        let binding = Sha256::digest(b"binding").into();
        {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?;
            let mut progress = ProgressSlots::initialize(f, binding)?;
            progress.advance(2, Sha256::digest(b"ab").into())?;
        }
        let mut readonly = ProgressSlots::open(File::open(&path)?, binding)?;
        assert!(readonly.advance(4, Sha256::digest(b"abcd").into()).is_err());
        assert_eq!(readonly.latest().offset, 2);
        assert_eq!(
            ProgressSlots::open(File::open(&path)?, binding)?
                .latest()
                .offset,
            2
        );
        Ok(())
    }
}
