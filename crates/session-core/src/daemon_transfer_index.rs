//! Bounded, same-user observations of actual transfers. Never infer a commit.
use crate::events::{ChangeKind, EventJournal};
use agentlink_application::{TransferPhase, TransferProgress};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use serde::Serialize;
use std::sync::{Arc, Mutex};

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
    pub sent_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_path: Option<agentlink_application::TransferDataPath>,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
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
        let mut rows = self.0.lock().map_err(|_| unavailable())?;
        // A revoke may race registration, so cap the entire observer cache too.
        while rows.len() >= 6400 {
            let pos = rows.iter().position(|r| prunable(r.state)).ok_or_else(|| {
                DomainError::new(ErrorCode::RequestConflict, "too many active transfers")
            })?;
            rows.remove(pos);
        }
        while rows.iter().filter(|r| r.session_id == session).count() >= 100 {
            let pos = rows
                .iter()
                .position(|r| r.session_id == session && prunable(r.state))
                .ok_or_else(|| {
                    DomainError::new(ErrorCode::RequestConflict, "too many active transfers")
                })?;
            rows.remove(pos);
        }
        let id = RequestId::new();
        let row = TransferReceipt {
            transfer_request_id: transfer,
            id,
            session_id: session,
            direction,
            target_path: path.into(),
            state: "preparing",
            transferred_bytes: 0,
            sent_bytes: None,
            data_path: None,
            total_bytes: None,
            error: None,
        };
        rows.push(row.clone());
        drop(rows);
        self.changed(session);
        Ok(Observation {
            index: self.clone(),
            id,
            last: Mutex::new(row),
        })
    }
}
fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "transfer observations unavailable")
}
pub(crate) struct Observation {
    index: TransferIndex,
    id: RequestId,
    last: Mutex<TransferReceipt>,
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
            if let Some(sent) = p.sent_bytes {
                row.sent_bytes = Some(sent);
            }
            if let Some(path) = p.data_path {
                row.data_path = Some(path);
            }
            row.total_bytes = p.total_bytes;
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
