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

use super::OwnerTransferDirection;
use agentlink_domain::{RequestId, SessionId};
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerTransferDescriptor {
    pub session_id: SessionId,
    pub transfer_id: RequestId,
    pub direction: OwnerTransferDirection,
    pub remote_root: String,
    pub local_path: PathBuf,
    pub target_path: String,
}
struct ControlledTask {
    descriptor: OwnerTransferDescriptor,
    control: Option<TransferControl>,
    retired: bool,
}
/// Common same-user task registry for direct desktop and shared daemon. The
/// caller scopes each operation to its selected authenticated session. No
/// renderer-provided replacement paths are used for a later retry.
#[derive(Clone, Default)]
pub struct OwnerTransferControls(Arc<Mutex<BTreeMap<RequestId, ControlledTask>>>);
fn registry_error() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "selected transfer control unavailable",
    )
}
impl OwnerTransferControls {
    pub fn begin(
        &self,
        descriptor: OwnerTransferDescriptor,
    ) -> Result<OwnerTransferLease, DomainError> {
        let id = descriptor.transfer_id;
        let mut entries = self.0.lock().map_err(|_| registry_error())?;
        if let Some(existing) = entries.get(&id) {
            if existing.control.is_some()
                || existing.descriptor.direction != descriptor.direction
                || existing.descriptor.local_path != descriptor.local_path
                || existing.descriptor.target_path != descriptor.target_path
            {
                return Err(registry_error());
            }
        } else if entries.len() >= 512 {
            return Err(registry_error());
        }
        let control = TransferControl::default();
        entries.insert(
            id,
            ControlledTask {
                descriptor,
                control: Some(control.clone()),
                retired: false,
            },
        );
        Ok(OwnerTransferLease {
            owner: self.clone(),
            id,
            control,
        })
    }
    pub fn request(
        &self,
        session: SessionId,
        id: RequestId,
        intent: TransferStopIntent,
    ) -> Result<TransferControlReceipt, DomainError> {
        let entries = self.0.lock().map_err(|_| registry_error())?;
        let control = entries
            .get(&id)
            .filter(|entry| entry.descriptor.session_id == session && !entry.retired)
            .and_then(|entry| entry.control.as_ref())
            .ok_or_else(registry_error)?;
        Ok(match intent {
            TransferStopIntent::Pause => control.request_pause(),
            TransferStopIntent::Cancel => control.request_cancel(),
        })
    }
    pub fn descriptor(&self, session: SessionId, id: RequestId) -> Option<OwnerTransferDescriptor> {
        self.0
            .lock()
            .ok()?
            .get(&id)
            .filter(|e| e.descriptor.session_id == session && !e.retired)
            .map(|e| e.descriptor.clone())
    }
    pub fn active(&self, session: SessionId, id: RequestId) -> bool {
        self.0.lock().is_ok_and(|entries| {
            entries.get(&id).is_some_and(|e| {
                e.descriptor.session_id == session && !e.retired && e.control.is_some()
            })
        })
    }
    pub fn forget(&self, session: SessionId, id: RequestId) -> Result<(), DomainError> {
        let mut entries = self.0.lock().map_err(|_| registry_error())?;
        if let Some(entry) = entries.get(&id) {
            if entry.descriptor.session_id != session || entry.control.is_some() {
                return Err(registry_error());
            }
            entries.remove(&id);
        }
        Ok(())
    }
    pub fn retire_other_sessions(&self, session: SessionId) {
        if let Ok(mut entries) = self.0.lock() {
            entries.retain(|_, entry| {
                if entry.descriptor.session_id != session {
                    entry.retired = true;
                    entry.control.is_some()
                } else {
                    true
                }
            });
        }
    }
    pub fn retire_session(&self, session: SessionId) {
        if let Ok(mut entries) = self.0.lock() {
            entries.retain(|_, entry| {
                if entry.descriptor.session_id == session {
                    entry.retired = true;
                    entry.control.is_some()
                } else {
                    true
                }
            });
        }
    }
}
pub struct OwnerTransferLease {
    owner: OwnerTransferControls,
    id: RequestId,
    control: TransferControl,
}
impl OwnerTransferLease {
    pub fn control(&self) -> &TransferControl {
        &self.control
    }
}
impl Drop for OwnerTransferLease {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.owner.0.lock() {
            // A new attempt cannot start while this lease owns the entry.
            if let Some(entry) = entries.get_mut(&self.id) {
                if entry.retired {
                    entries.remove(&self.id);
                } else {
                    entry.control = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    #[test]
    fn active_owner_is_exact_session_and_original_paths_cannot_be_replaced(
    ) -> Result<(), DomainError> {
        let controls = OwnerTransferControls::default();
        let current = SessionId::new();
        let other = SessionId::new();
        let id = RequestId::new();
        let first = OwnerTransferDescriptor {
            session_id: current,
            transfer_id: id,
            direction: OwnerTransferDirection::Push,
            remote_root: "PROJECT".into(),
            local_path: PathBuf::from("fixture"),
            target_path: "target".into(),
        };
        let lease = controls.begin(first.clone())?;
        assert!(controls.active(current, id));
        assert!(controls
            .request(other, id, TransferStopIntent::Cancel)
            .is_err());
        assert!(controls.begin(first.clone()).is_err());
        assert!(controls.forget(current, id).is_err());
        drop(lease);
        assert!(!controls.active(current, id));
        assert_eq!(controls.descriptor(current, id), Some(first.clone()));
        let mut changed = first.clone();
        changed.target_path = "different".into();
        assert!(controls.begin(changed).is_err());
        let lease = controls.begin(first)?;
        controls.retire_session(current);
        assert!(controls.descriptor(current, id).is_none());
        assert!(controls
            .request(current, id, TransferStopIntent::Pause)
            .is_err());
        drop(lease);
        assert!(controls.descriptor(current, id).is_none());
        controls.forget(current, id)?;
        Ok(())
    }
}
