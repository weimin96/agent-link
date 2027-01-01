//! Cooperative controller-local file operation control. Never abort a future
//! with an outstanding protocol receipt: the worker drains the current window,
//! proves its checkpoint, and retires this operation only at a safe boundary.
use agentlink_domain::{DomainError, ErrorCode};
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering},
    Arc,
};

const PAUSE: u8 = 1;
const CANCEL: u8 = 2;
const SEALED: u8 = 3;
const FINISHED: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferStopIntent {
    Pause,
    Cancel,
}
impl TransferStopIntent {
    fn decode(state: u8) -> Option<Self> {
        match state {
            PAUSE => Some(Self::Pause),
            CANCEL => Some(Self::Cancel),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferControlReceipt {
    Requested,
    AlreadyRequested,
    TooLate,
}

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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn intent_is_single_use_cancel_can_supersede_pause_before_safe_boundary(
    ) -> Result<(), DomainError> {
        let control = TransferControl::default();
        let run = control.begin()?;
        assert!(control.begin().is_err());
        assert_eq!(control.request_pause(), TransferControlReceipt::Requested);
        assert_eq!(
            control.request_pause(),
            TransferControlReceipt::AlreadyRequested
        );
        assert_eq!(control.request_cancel(), TransferControlReceipt::Requested);
        assert_eq!(control.pending(), Some(TransferStopIntent::Cancel));
        assert_eq!(control.take_pending(), Some(TransferStopIntent::Cancel));
        assert_eq!(control.request_pause(), TransferControlReceipt::TooLate);
        drop(run);
        assert_eq!(control.request_cancel(), TransferControlReceipt::TooLate);
        Ok(())
    }
    #[test]
    fn commit_and_stop_race_has_only_one_winner() -> Result<(), DomainError> {
        for _ in 0..32 {
            let control = TransferControl::default();
            let _guard = control.begin()?;
            let competing = control.clone();
            let request = std::thread::spawn(move || competing.request_cancel());
            let stop = control.seal_before_commit();
            let receipt = request
                .join()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "test worker failed"))?;
            match (stop, receipt) {
                (Some(TransferStopIntent::Cancel), TransferControlReceipt::Requested)
                | (None, TransferControlReceipt::TooLate) => {}
                _ => {
                    return Err(DomainError::new(
                        ErrorCode::InternalError,
                        "inconsistent transfer control",
                    ))
                }
            }
        }
        Ok(())
    }
}
