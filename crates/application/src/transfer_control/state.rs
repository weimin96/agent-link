// Shared implementation instantiated with std atomics in production and
// Loom instrumented atomics only inside its isolated model tests.
use super::atomic::{Arc, AtomicBool, AtomicU8, Ordering};
use super::{TransferControlReceipt, TransferStopIntent, CANCEL, FINISHED, PAUSE, SEALED};
use agentlink_domain::{DomainError, ErrorCode};

/// One single-use operation, owned by the same-user local task registry. A
/// request is intent, not a remote pause/cancel receipt. Only an acknowledged
/// worker outcome may change the displayed transfer state to terminal.
#[derive(Clone, Default)]
pub struct TransferControl {
    state: Arc<AtomicU8>,
    started: Arc<AtomicBool>,
}
impl TransferControl {
    pub fn request_pause(&self) -> TransferControlReceipt {
        self.request(PAUSE)
    }
    pub fn request_cancel(&self) -> TransferControlReceipt {
        self.request(CANCEL)
    }
    fn request(&self, requested: u8) -> TransferControlReceipt {
        loop {
            let prior = self.state.load(Ordering::Acquire);
            if prior == requested || (prior == CANCEL && requested == PAUSE) {
                return TransferControlReceipt::AlreadyRequested;
            }
            if prior >= SEALED {
                return TransferControlReceipt::TooLate;
            }
            if self
                .state
                .compare_exchange(prior, requested, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return TransferControlReceipt::Requested;
            }
        }
    }
    pub fn pending(&self) -> Option<TransferStopIntent> {
        TransferStopIntent::decode(self.state.load(Ordering::Acquire))
    }
    pub(crate) fn begin(&self) -> Result<TransferRunGuard, DomainError> {
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "transfer control already used",
            ));
        }
        Ok(TransferRunGuard(self.clone()))
    }
    /// Claim a stop at a durable, no-in-flight boundary or leave the operation
    /// running. A subsequent click cannot change an already issued stop's
    /// semantics while its receipt is pending.
    pub(crate) fn take_pending(&self) -> Option<TransferStopIntent> {
        loop {
            let prior = self.state.load(Ordering::Acquire);
            let stop = TransferStopIntent::decode(prior)?;
            if self
                .state
                .compare_exchange(prior, SEALED, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(stop);
            }
        }
    }
    /// Serialize the final stop-versus-commit race. An accepted stop prevents
    /// committing the file; once commit has begun, a late request is TooLate.
    pub(crate) fn seal_before_commit(&self) -> Option<TransferStopIntent> {
        TransferStopIntent::decode(self.state.swap(SEALED, Ordering::AcqRel))
    }
}
pub(crate) struct TransferRunGuard(TransferControl);
impl Drop for TransferRunGuard {
    fn drop(&mut self) {
        self.0.state.store(FINISHED, Ordering::Release);
    }
}
