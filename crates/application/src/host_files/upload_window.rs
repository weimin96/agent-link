//! Receiver-side bounded unacknowledged prefix. No file writes until every
//! frame in the negotiated window has been received and validated.
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_protocol::{
    UploadWindowPart, MAX_DIRECT_FILE_WINDOW_PARTS, MAX_UPLOAD_WINDOW_PART_BYTES,
};

pub(super) struct PendingWindow {
    pub(super) request_id: RequestId,
    pub(super) transfer_id: RequestId,
    start_offset: u64,
    count: u8,
    next: u8,
    next_seq: u64,
    data: Vec<u8>,
    memory: tokio::sync::SemaphorePermit<'static>,
    live: crate::transfer_memory_metrics::RecvLiveGuard,
    decode_us: u64,
}
pub(super) struct CompleteWindow {
    pub offset: u64,
    pub data: Vec<u8>,
    pub memory: tokio::sync::SemaphorePermit<'static>,
    pub live: crate::transfer_memory_metrics::RecvLiveGuard,
    pub decode_us: u64,
}
fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolViolation,
        "upload window identity, count or offset mismatch",
    )
}
pub(super) struct WindowFragment {
    pub request_id: RequestId,
    pub transfer_id: RequestId,
    pub offset: u64,
    pub seq: u64,
    pub part: UploadWindowPart,
    pub raw: Vec<u8>,
    pub decode_us: u64,
}
pub(super) fn collect(
    pending: &mut Option<PendingWindow>,
    cap: u8,
    confirmed_offset: Option<u64>,
    fragment: WindowFragment,
) -> Result<Option<CompleteWindow>, DomainError> {
    let WindowFragment {
        request_id,
        transfer_id,
        offset,
        seq,
        part,
        raw,
        decode_us,
    } = fragment;
    // Take ownership first; any failure discards the entire unconfirmed group.
    let prior = pending.take();
    part.validate(raw.len())?;
    if part.count > cap || cap > MAX_DIRECT_FILE_WINDOW_PARTS {
        return Err(invalid());
    }
    let mut state = match prior {
        Some(previous) => previous,
        None => {
            if part.index != 0 || confirmed_offset != Some(offset) {
                return Err(invalid());
            }
            PendingWindow {
                request_id,
                transfer_id,
                start_offset: offset,
                count: part.count,
                next: 0,
                next_seq: seq,
                data: Vec::new(),
                memory: crate::file_window_memory::reserve_target(
                    usize::from(part.count) * MAX_UPLOAD_WINDOW_PART_BYTES,
                )?,
                live: crate::transfer_memory_metrics::RecvLiveGuard::new(0),
                decode_us: 0,
            }
        }
    };
    if state.request_id != request_id
        || state.transfer_id != transfer_id
        || state.count != part.count
        || state.next != part.index
        || state.next_seq != seq
        || state.start_offset.checked_add(state.data.len() as u64) != Some(offset)
        || state.data.len().saturating_add(raw.len())
            > usize::from(cap) * MAX_UPLOAD_WINDOW_PART_BYTES
    {
        return Err(invalid());
    }
    if state.next == 0 {
        // Reuse the decoded first fragment's allocation; obtain only the
        // remaining capacity instead of allocating and copying it outright.
        state.data = raw;
        state
            .data
            .reserve_exact(usize::from(state.count - 1) * MAX_UPLOAD_WINDOW_PART_BYTES);
    } else {
        state.data.extend_from_slice(&raw);
    }
    state.live.set(state.data.len());
    state.decode_us = state.decode_us.saturating_add(decode_us);
    state.next += 1;
    state.next_seq = seq.checked_add(1).ok_or_else(invalid)?;
    if state.next == state.count {
        Ok(Some(CompleteWindow {
            offset: state.start_offset,
            data: state.data,
            memory: state.memory,
            live: state.live,
            decode_us: state.decode_us,
        }))
    } else {
        *pending = Some(state);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wide_window_has_one_durable_receipt_and_relay_cannot_start_another(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use agentlink_files::{FileScope, TransferManager, TransferOffer};
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir()?;
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let manager = TransferManager::new(scope.clone(), 1024 * 1024);
        let (request, transfer) = (RequestId::new(), RequestId::new());
        let n = MAX_UPLOAD_WINDOW_PART_BYTES;
        let bytes = vec![7u8; 8 * n];
        let sha = hex::encode(Sha256::digest(&bytes));
        manager.offer(TransferOffer {
            transfer_id: transfer,
            relative_path: "wide.bin".into(),
            expected_size: bytes.len() as u64,
            expected_sha256: sha.clone(),
        })?;
        let fragment = |index: u8| WindowFragment {
            request_id: request,
            transfer_id: transfer,
            offset: u64::from(index) * n as u64,
            seq: u64::from(index),
            part: UploadWindowPart { index, count: 8 },
            raw: vec![7; n],
            decode_us: 0,
        };
        let mut pending = None;
        assert!(collect(&mut pending, 4, Some(0), fragment(0)).is_err());
        for part in 0..7 {
            assert!(collect(
                &mut pending,
                8,
                if part == 0 { Some(0) } else { None },
                fragment(part)
            )?
            .is_none());
            assert_eq!(manager.confirmed_offset(transfer)?, 0);
        }
        // Lane can fail after group admission; the original group cap and
        // complete bytes are retained until exact durable confirmation.
        let window = collect(&mut pending, 8, None, fragment(7))?.ok_or("missing wide window")?;
        assert_eq!(window.data.len(), 8 * n);
        assert_eq!(
            manager
                .write_chunk_checked(transfer, window.offset, &window.data, || Ok(()))?
                .0,
            8 * n as u64
        );
        assert!(collect(&mut pending, 4, Some(8 * n as u64), fragment(0)).is_err());
        assert_eq!(manager.commit(transfer)?, sha);
        Ok(())
    }
    #[test]
    fn cumulative_window_validates_identity_offsets_sequences_and_discards_invalid_partial(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (id, transfer) = (RequestId::new(), RequestId::new());
        let mut pending = None;
        let first = || WindowFragment {
            request_id: id,
            transfer_id: transfer,
            offset: 100,
            seq: 10,
            part: UploadWindowPart { index: 0, count: 2 },
            raw: vec![1, 2],
            decode_us: 3,
        };
        let second = |offset, seq| WindowFragment {
            request_id: id,
            transfer_id: transfer,
            offset,
            seq,
            part: UploadWindowPart { index: 1, count: 2 },
            raw: vec![3, 4],
            decode_us: 4,
        };
        for invalid in [second(103, 11), second(102, 12)] {
            assert!(collect(&mut pending, 4, Some(100), first())?.is_none());
            assert!(collect(&mut pending, 4, None, invalid).is_err());
            assert!(pending.is_none());
        }
        assert!(collect(&mut pending, 4, Some(100), first())?.is_none());
        let complete =
            collect(&mut pending, 4, None, second(102, 11))?.ok_or("missing complete window")?;
        assert_eq!(complete.offset, 100);
        assert_eq!(complete.data, vec![1, 2, 3, 4]);
        assert_eq!(complete.decode_us, 7);
        assert!(pending.is_none());
        let mut oversized = first();
        oversized.part.count = 4;
        assert!(collect(&mut pending, 2, Some(100), oversized).is_err());
        Ok(())
    }
}
