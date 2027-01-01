//! Same-user daemon task receipts shared by all local clients. These are the
//! last observed target receipts, not a new authority or remote enumeration.
use agentlink_domain::{RequestId, SessionId, TaskId, TaskState};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_SESSION_TASKS: usize = 256;
fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DaemonTaskReceipt {
    pub session_id: SessionId,
    pub task_id: TaskId,
    pub request_id: Option<RequestId>,
    #[serde(default)]
    pub original_session_id: Option<SessionId>,
    pub action_name: String,
    pub history_read_only: bool,
    pub state: TaskState,
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<agentlink_protocol::TaskExecutionEvidence>,
    pub last_observed_ms: u64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DaemonTaskList {
    pub tasks: Vec<DaemonTaskReceipt>,
    pub omitted: usize,
}

#[derive(Default)]
pub(crate) struct TaskIndex {
    sessions: HashMap<SessionId, DaemonTaskList>,
}
impl TaskIndex {
    pub(crate) fn list(&self, session: SessionId) -> DaemonTaskList {
        self.sessions.get(&session).cloned().unwrap_or_default()
    }
    pub(crate) fn receipt(&self, session: SessionId, task: TaskId) -> Option<DaemonTaskReceipt> {
        self.sessions
            .get(&session)?
            .tasks
            .iter()
            .find(|r| r.task_id == task)
            .cloned()
    }
    pub(crate) fn clear(&mut self, session: SessionId) {
        self.sessions.remove(&session);
    }
    pub(crate) fn record(&mut self, mut receipt: DaemonTaskReceipt) {
        let list = self.sessions.entry(receipt.session_id).or_default();
        receipt.last_observed_ms = now_ms();
        if let Some(old) = list
            .tasks
            .iter_mut()
            .find(|task| task.task_id == receipt.task_id)
        {
            // A recovered historical receipt cannot overwrite the original
            // current-session execution relationship or known request ID.
            receipt.history_read_only &= old.history_read_only;
            if old.request_id.is_some() {
                receipt.request_id = old.request_id;
            }
            receipt.original_session_id = old.original_session_id.or(receipt.original_session_id);
            // A replayed dispatch receipt has no execution evidence. It
            // must not erase an already observed terminal receipt or proof.
            if (old.state.is_terminal() || old.state == TaskState::Unknown)
                && receipt.evidence.is_none()
                && !receipt.state.is_terminal()
            {
                receipt.state = old.state;
                receipt.exit_code = old.exit_code;
            }
            if receipt.state == old.state && receipt.evidence.is_none() {
                receipt.evidence = old.evidence.clone();
                receipt.exit_code = receipt.exit_code.or(old.exit_code);
            }
            *old = receipt;
        } else {
            if list.tasks.len() >= MAX_SESSION_TASKS {
                list.tasks.remove(0);
                list.omitted = list.omitted.saturating_add(1);
            }
            list.tasks.push(receipt);
        }
    }
    pub(crate) fn observe(
        &mut self,
        session: SessionId,
        status: &agentlink_protocol::TaskStatusBody,
    ) {
        if let Some(row) = self.sessions.get_mut(&session).and_then(|list| {
            list.tasks
                .iter_mut()
                .find(|row| row.task_id == status.task_id)
        }) {
            row.state = status.state;
            row.exit_code = status.exit_code;
            row.evidence = status
                .evidence
                .clone()
                .filter(|e| row.request_id.is_none_or(|id| id == e.request_id));
            row.last_observed_ms = now_ms();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(session_id: SessionId) -> DaemonTaskReceipt {
        DaemonTaskReceipt {
            session_id,
            task_id: TaskId::new(),
            request_id: Some(RequestId::new()),
            original_session_id: None,
            action_name: "check".into(),
            history_read_only: false,
            state: TaskState::Accepted,
            exit_code: None,
            evidence: None,
            last_observed_ms: 0,
        }
    }
    #[test]
    fn shared_index_is_session_scoped_bounded_and_idempotent() {
        let session = SessionId::new();
        let mut index = TaskIndex::default();
        let first = row(session);
        index.record(first.clone());
        index.record(first.clone());
        assert_eq!(index.list(session).tasks.len(), 1);
        assert_eq!(index.list(SessionId::new()).tasks.len(), 0);
        for _ in 0..MAX_SESSION_TASKS {
            index.record(row(session));
        }
        let list = index.list(session);
        assert_eq!(list.tasks.len(), MAX_SESSION_TASKS);
        assert_eq!(list.omitted, 1);
        assert!(!list
            .tasks
            .iter()
            .any(|receipt| receipt.task_id == first.task_id));
        index.clear(session);
        assert!(index.list(session).tasks.is_empty());
    }
}
