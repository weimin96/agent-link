//! Owner-local invalidations, not an authority or remote event stream.
//! No sensitive content is carried. A bounded journal and daemon epoch
//! tell clients when a fresh authoritative snapshot is required.
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

const CAPACITY: usize = 256;
const MAX_WAIT_MS: u64 = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Sessions,
    Devices,
    Tasks,
    Transfers,
    History,
    LocalPulls,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChangeScope {
    pub kind: ChangeKind,
    pub session_id: Option<SessionId>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventCursor {
    pub epoch: RequestId,
    pub revision: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeBatch {
    pub cursor: EventCursor,
    pub reset: bool,
    pub scopes: Vec<ChangeScope>,
}
#[derive(Default)]
struct Journal {
    revision: u64,
    events: VecDeque<(u64, ChangeScope)>,
}
#[derive(Clone)]
pub(crate) struct EventJournal {
    epoch: RequestId,
    inner: Arc<Mutex<Journal>>,
    wake: watch::Sender<u64>,
}
fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "local change journal unavailable")
}
impl Default for EventJournal {
    fn default() -> Self {
        let (wake, _) = watch::channel(0);
        Self {
            epoch: RequestId::new(),
            inner: Arc::new(Mutex::new(Journal::default())),
            wake,
        }
    }
}
impl EventJournal {
    pub fn publish(&self, kind: ChangeKind, session_id: Option<SessionId>) {
        if let Ok(mut journal) = self.inner.lock() {
            journal.revision = journal.revision.saturating_add(1);
            let revision = journal.revision;
            journal
                .events
                .push_back((revision, ChangeScope { kind, session_id }));
            while journal.events.len() > CAPACITY {
                journal.events.pop_front();
            }
            self.wake.send_replace(revision);
        }
    }
    fn snapshot(&self, after: Option<EventCursor>) -> Result<ChangeBatch, DomainError> {
        let journal = self.inner.lock().map_err(|_| unavailable())?;
        let cursor = EventCursor {
            epoch: self.epoch,
            revision: journal.revision,
        };
        let reset = after.is_none_or(|a| {
            a.epoch != self.epoch
                || a.revision > journal.revision
                || journal
                    .events
                    .front()
                    .is_some_and(|(first, _)| a.revision.saturating_add(1) < *first)
        });
        let scopes = if reset {
            Vec::new()
        } else {
            let start = after.map_or(0, |a| a.revision);
            journal
                .events
                .iter()
                .filter(|(rev, _)| *rev > start)
                .map(|(_, scope)| *scope)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        Ok(ChangeBatch {
            cursor,
            reset,
            scopes,
        })
    }
    pub async fn changes(
        &self,
        after: Option<EventCursor>,
        wait_ms: u64,
    ) -> Result<ChangeBatch, DomainError> {
        // Register before reading the snapshot so a concurrent write cannot
        // be lost between the empty snapshot and wait.
        let mut wake = self.wake.subscribe();
        let initial = self.snapshot(after)?;
        if initial.reset || !initial.scopes.is_empty() || wait_ms == 0 {
            return Ok(initial);
        }
        let _ = tokio::time::timeout(
            Duration::from_millis(wait_ms.min(MAX_WAIT_MS)),
            wake.changed(),
        )
        .await;
        self.snapshot(after)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn coalesces_scopes_waits_and_resets_on_overflow_or_restart() -> Result<(), DomainError> {
        let journal = EventJournal::default();
        let before = journal.changes(None, 0).await?;
        assert!(before.reset);
        let sid = SessionId::new();
        journal.publish(ChangeKind::Transfers, Some(sid));
        journal.publish(ChangeKind::Transfers, Some(sid));
        let batch = journal.changes(Some(before.cursor), 0).await?;
        assert!(!batch.reset);
        assert_eq!(
            batch.scopes,
            vec![ChangeScope {
                kind: ChangeKind::Transfers,
                session_id: Some(sid)
            }]
        );
        let copy = journal.clone();
        let cursor = batch.cursor;
        let wait = tokio::spawn(async move { copy.changes(Some(cursor), 5000).await });
        journal.publish(ChangeKind::Tasks, Some(sid));
        let got = wait.await.map_err(|_| unavailable())??;
        assert_eq!(got.scopes.len(), 1);
        for _ in 0..=CAPACITY {
            journal.publish(ChangeKind::Sessions, None);
        }
        assert!(journal.changes(Some(before.cursor), 0).await?.reset);
        assert!(
            EventJournal::default()
                .changes(Some(got.cursor), 0)
                .await?
                .reset
        );
        Ok(())
    }
}
