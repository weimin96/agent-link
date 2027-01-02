//! Bounded, same-user observations of actual transfers. Never infer a commit.
use crate::events::{ChangeKind, EventJournal};
use agentlink_application::{
    OwnerTransferControls, OwnerTransferDirection, OwnerTransferTask, TransferPhase,
    TransferProgress,
};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransferReceipt {
    pub transfer_request_id: Option<RequestId>,
    pub id: RequestId,
    pub session_id: SessionId,
    pub direction: &'static str,
    pub target_path: String,
    pub state: &'static str,
    pub transferred_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_bytes_per_second: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_path: Option<agentlink_application::TransferDataPath>,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
    pub owner_controlled: bool,
    pub can_continue: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_retry: Option<bool>,
    #[serde(skip)]
    recovered_only: bool,
}
fn prunable(state: &str) -> bool {
    matches!(state, "completed" | "failed" | "cancelled")
}
fn terminal(state: &str) -> bool {
    matches!(
        state,
        "completed" | "suspended" | "failed" | "unknown" | "paused" | "cancelled"
    )
}
#[derive(Default, Clone)]
pub(crate) struct TransferIndex(Arc<Mutex<Vec<TransferReceipt>>>, Option<EventJournal>);
impl TransferIndex {
    pub fn with_events(events: EventJournal) -> Self {
        Self(Arc::new(Mutex::new(Vec::new())), Some(events))
    }
    fn changed(&self, session: SessionId) {
        if let Some(events) = &self.1 {
            events.publish(ChangeKind::Transfers, Some(session));
        }
    }
    pub fn list(&self, session: SessionId) -> Result<Vec<TransferReceipt>, DomainError> {
        Ok(self
            .0
            .lock()
            .map_err(|_| unavailable())?
            .iter()
            .filter(|row| row.session_id == session)
            .cloned()
            .collect())
    }
    pub fn clear(&self, session: SessionId) {
        if let Ok(mut rows) = self.0.lock() {
            rows.retain(|r| r.session_id != session);
        }
    }
    pub fn start(
        &self,
        session: SessionId,
        direction: &'static str,
        path: &str,
        transfer: Option<RequestId>,
    ) -> Result<Observation, DomainError> {
        self.start_inner(session, direction, path, transfer, None)
    }
    pub fn start_owner(
        &self,
        session: SessionId,
        direction: &'static str,
        path: &str,
        id: RequestId,
        controls: &OwnerTransferControls,
        directory: bool,
    ) -> Result<Observation, DomainError> {
        self.start_inner(
            session,
            direction,
            path,
            Some(id),
            Some((controls, directory)),
        )
    }
    fn start_inner(
        &self,
        session: SessionId,
        direction: &'static str,
        path: &str,
        transfer: Option<RequestId>,
        owner: Option<(&OwnerTransferControls, bool)>,
    ) -> Result<Observation, DomainError> {
        let owner_controlled = owner.is_some();
        let controls = owner.map(|(controls, _)| controls);
        let directory = owner.is_some_and(|(_, directory)| directory);
        let mut rows = self.0.lock().map_err(|_| unavailable())?;
        let id = if owner_controlled {
            transfer.ok_or_else(unavailable)?
        } else {
            RequestId::new()
        };
        if owner_controlled {
            if let Some(pos) = rows.iter().position(|r| r.id == id) {
                let old = &rows[pos];
                if old.direction != direction
                    || old.target_path != path
                    || (old.entry_kind == Some("directory")) != directory
                    || !matches!(old.state, "paused" | "unknown" | "suspended" | "failed")
                {
                    return Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "transfer task is not resumable",
                    ));
                }
                rows.remove(pos);
            }
        }
        // A revoke may race registration, so cap the entire observer cache too.
        while rows.len() >= 6400 {
            let pos = rows.iter().position(|r| prunable(r.state)).ok_or_else(|| {
                DomainError::new(ErrorCode::RequestConflict, "too many active transfers")
            })?;
            let old = rows.remove(pos);
            if let Some(controls) = controls {
                let _ = controls.forget(old.session_id, old.id);
            }
        }
        while rows.iter().filter(|r| r.session_id == session).count() >= 100 {
            let pos = rows
                .iter()
                .position(|r| r.session_id == session && prunable(r.state))
                .ok_or_else(|| {
                    DomainError::new(ErrorCode::RequestConflict, "too many active transfers")
                })?;
            let old = rows.remove(pos);
            if let Some(controls) = controls {
                let _ = controls.forget(old.session_id, old.id);
            }
        }
        let row = TransferReceipt {
            transfer_request_id: transfer,
            id,
            session_id: session,
            direction,
            target_path: path.into(),
            state: "preparing",
            transferred_bytes: 0,
            measured_bytes_per_second: None,
            sent_bytes: None,
            data_path: None,
            total_bytes: None,
            error: None,
            owner_controlled,
            can_continue: false,
            entry_kind: directory.then_some("directory"),
            can_retry: directory.then_some(true),
            recovered_only: false,
        };
        rows.push(row.clone());
        drop(rows);
        self.changed(session);
        Ok(Observation {
            index: self.clone(),
            id,
            last: Mutex::new(row),
            meter: Mutex::new(agentlink_application::TransferRateMeter::default()),
        })
    }
    pub fn get(&self, session: SessionId, id: RequestId) -> Result<TransferReceipt, DomainError> {
        self.0
            .lock()
            .map_err(|_| unavailable())?
            .iter()
            .find(|r| r.session_id == session && r.id == id)
            .cloned()
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::RequestConflict,
                    "selected transfer no longer exists",
                )
            })
    }
    pub fn sync_owner_stops(
        &self,
        session: SessionId,
        before: Vec<TransferReceipt>,
        tasks: Vec<OwnerTransferTask>,
        controls: &OwnerTransferControls,
    ) -> Result<(), DomainError> {
        let mut rows = self.0.lock().map_err(|_| unavailable())?;
        let before: HashMap<_, _> = before.iter().map(|row| (row.id, row)).collect();
        let present: HashSet<_> = tasks.iter().map(|task| task.transfer_id).collect();
        let mut changed = false;
        // A removed journal row may have been resumed or cancelled by a
        // different owner process. Do not resurrect it, and never infer a
        // definitive remote outcome simply from its absence.
        rows.retain_mut(|row| {
            if row.session_id == session
                && !present.contains(&row.id)
                && before.get(&row.id).is_some_and(|old| **old == *row)
                && !controls.active(session, row.id)
            {
                if row.recovered_only {
                    changed = true;
                    return false;
                }
                if row.state == "paused" {
                    row.state = "unknown";
                    row.can_continue = false;
                    changed = true;
                }
            }
            true
        });
        let mut positions: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| (row.id, i))
            .collect();
        let mut session_count = rows.iter().filter(|row| row.session_id == session).count();
        for task in tasks {
            if controls.active(session, task.transfer_id) {
                continue;
            }
            let directory = task.is_directory();
            let mut row = TransferReceipt {
                transfer_request_id: Some(task.transfer_id),
                id: task.transfer_id,
                session_id: session,
                direction: match task.direction {
                    OwnerTransferDirection::Push => "push",
                    OwnerTransferDirection::Pull => "pull",
                },
                target_path: task.target_path,
                state: if task.stop.confirmed {
                    "paused"
                } else {
                    "unknown"
                },
                transferred_bytes: task.confirmed_offset,
                measured_bytes_per_second: None,
                sent_bytes: None,
                data_path: None,
                total_bytes: Some(task.size_bytes),
                error: None,
                owner_controlled: true,
                can_continue: task.stop.confirmed && !task.expired,
                entry_kind: directory.then_some("directory"),
                can_retry: directory.then_some(false),
                recovered_only: true,
            };
            if let Some(index) = positions.get(&row.id).copied() {
                let old = &mut rows[index];
                if old.session_id != session {
                    // The same ID can have been resumed in another session
                    // while this inspection was running; never steal its row.
                    continue;
                }
                if before.get(&row.id).is_some_and(|prior| **prior == *old)
                    && matches!(old.state, "paused" | "unknown" | "suspended")
                {
                    row.data_path = old.data_path;
                    row.sent_bytes = old.sent_bytes;
                    row.recovered_only = old.recovered_only;
                    if *old != row {
                        *old = row;
                        changed = true;
                    }
                }
            } else if !before.contains_key(&row.id) && session_count < 100 && rows.len() < 6400 {
                positions.insert(row.id, rows.len());
                rows.push(row);
                session_count += 1;
                changed = true;
            }
        }
        drop(rows);
        if changed {
            self.changed(session);
        }
        Ok(())
    }
    pub fn mark_paused_cancelled(
        &self,
        session: SessionId,
        id: RequestId,
    ) -> Result<(), DomainError> {
        let mut rows = self.0.lock().map_err(|_| unavailable())?;
        let row = rows
            .iter_mut()
            .find(|r| r.id == id && r.session_id == session && r.state == "paused")
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::RequestConflict,
                    "paused transfer no longer exists",
                )
            })?;
        row.state = "cancelled";
        row.recovered_only = false;
        row.can_continue = false;
        row.error = None;
        drop(rows);
        self.changed(session);
        Ok(())
    }
    pub fn delete_terminal(&self, session: SessionId, id: RequestId) -> Result<(), DomainError> {
        let mut rows = self.0.lock().map_err(|_| unavailable())?;
        let pos = rows
            .iter()
            .position(|r| r.id == id && r.session_id == session && prunable(r.state))
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::RequestConflict,
                    "selected transfer is not terminal",
                )
            })?;
        rows.remove(pos);
        drop(rows);
        self.changed(session);
        Ok(())
    }
}
fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "transfer observations unavailable")
}
pub(crate) struct Observation {
    index: TransferIndex,
    id: RequestId,
    last: Mutex<TransferReceipt>,
    meter: Mutex<agentlink_application::TransferRateMeter>,
}
impl Observation {
    pub fn receipt(&self) -> Option<TransferReceipt> {
        self.last.lock().ok().map(|r| r.clone())
    }
    fn update(&self, f: impl FnOnce(&mut TransferReceipt)) {
        if let Ok(mut last) = self.last.lock() {
            let old = last.clone();
            f(&mut last);
            if old == *last {
                return;
            }
            if let Ok(mut rows) = self.index.0.lock() {
                if let Some(row) = rows.iter_mut().find(|r| r.id == self.id) {
                    *row = last.clone();
                }
            }
            self.index.changed(last.session_id);
        }
    }
    pub fn observe(&self, p: TransferProgress) {
        self.update(|row| {
            if terminal(row.state) {
                return;
            }
            row.transferred_bytes = p.transferred_bytes;
            row.measured_bytes_per_second = self
                .meter
                .lock()
                .ok()
                .and_then(|mut meter| meter.observe(p));
            if let Some(sent) = p.sent_bytes {
                row.sent_bytes = Some(sent);
            }
            if let Some(path) = p.data_path {
                row.data_path = Some(path);
            }
            row.total_bytes = p.total_bytes;
            row.can_continue = p.phase == TransferPhase::Paused;
            row.state = match p.phase {
                TransferPhase::Preparing => "preparing",
                TransferPhase::AwaitingApproval => "awaiting_approval",
                TransferPhase::Streaming => "streaming",
                TransferPhase::Verifying => "verifying",
                TransferPhase::Verified => "completed",
                TransferPhase::Suspended => "suspended",
                TransferPhase::Paused => "paused",
                TransferPhase::Cancelled => "cancelled",
            };
        });
    }
    pub fn fail(&self, e: &DomainError) {
        self.update(|row| {
            if terminal(row.state) {
                return;
            }
            row.state = if matches!(
                e.code(),
                ErrorCode::NetworkFailure
                    | ErrorCode::Timeout
                    | ErrorCode::SessionRevoked
                    | ErrorCode::StateUnknown
                    | ErrorCode::ProtocolViolation
            ) {
                "unknown"
            } else {
                "failed"
            };
            row.error = Some(format!("{:?}", e.code()));
        });
    }
}
impl Drop for Observation {
    fn drop(&mut self) {
        self.update(|row| {
            if !terminal(row.state) {
                row.state = "unknown";
                row.error = Some("Interrupted".into());
            }
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_drops_missing_imports_but_preserves_a_newer_confirmed_receipt(
    ) -> Result<(), DomainError> {
        let index = TransferIndex::default();
        let session = SessionId::new();
        let controls = OwnerTransferControls::default();
        let imported = index.start(session, "pull", "imported", None)?;
        let paused = index.start(session, "push", "paused", None)?;
        let changed = index.start(session, "push", "changed", None)?;
        {
            let mut rows = index.0.lock().map_err(|_| unavailable())?;
            for row in rows.iter_mut() {
                row.state = "paused";
                row.can_continue = true;
                row.transferred_bytes = 64;
            }
            rows[0].recovered_only = true;
        }
        let before = index.list(session)?;
        // A genuinely newer confirmed terminal result arrived while the
        // owner was reading journals from disk.
        index.0.lock().map_err(|_| unavailable())?[2].state = "completed";
        index.sync_owner_stops(session, before, vec![], &controls)?;
        assert!(index.get(session, imported.id).is_err());
        let saved = index.get(session, paused.id)?;
        assert_eq!(saved.state, "unknown");
        assert!(!saved.can_continue);
        assert_eq!(saved.transferred_bytes, 64);
        assert_eq!(index.get(session, changed.id)?.state, "completed");
        Ok(())
    }
    #[test]
    fn retains_native_rate_for_a_single_ack_completed_before_any_reader() -> Result<(), DomainError>
    {
        let index = TransferIndex::default();
        let session = SessionId::new();
        let observation = index.start(session, "push", "small.txt", None)?;
        observation.observe(TransferProgress::new(
            TransferPhase::Streaming,
            0,
            Some(3763),
        ));
        std::thread::sleep(std::time::Duration::from_millis(2));
        observation.observe(TransferProgress::new(
            TransferPhase::Streaming,
            3763,
            Some(3763),
        ));
        let rate = observation
            .receipt()
            .and_then(|r| r.measured_bytes_per_second)
            .ok_or_else(unavailable)?;
        assert!(rate > 0);
        observation.observe(TransferProgress::new(
            TransferPhase::Verifying,
            3763,
            Some(3763),
        ));
        observation.observe(TransferProgress::new(
            TransferPhase::Verified,
            3763,
            Some(3763),
        ));
        drop(observation);
        let row = index.list(session)?.pop().ok_or_else(unavailable)?;
        assert_eq!(row.state, "completed");
        assert_eq!(row.measured_bytes_per_second, Some(rate));
        Ok(())
    }
    #[test]
    fn receipts_isolate_sessions_and_never_infer_success() -> Result<(), DomainError> {
        let index = TransferIndex::default();
        let a = SessionId::new();
        let b = SessionId::new();
        let observation = index.start(a, "push", "file", None)?;
        assert!(index.list(b)?.is_empty());
        observation.observe(TransferProgress {
            phase: TransferPhase::Streaming,
            transferred_bytes: 12,
            sent_bytes: Some(19),
            data_path: Some(agentlink_application::TransferDataPath::LanDirect),
            total_bytes: Some(20),
        });
        drop(observation);
        let row = index.list(a)?.pop().ok_or_else(unavailable)?;
        assert_eq!(row.state, "unknown");
        assert_eq!(row.transferred_bytes, 12);
        assert_eq!(
            row.data_path,
            Some(agentlink_application::TransferDataPath::LanDirect)
        );
        index.clear(a);
        assert!(index.list(a)?.is_empty());
        Ok(())
    }
}
