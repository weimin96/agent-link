//! Owner-local state journal. One epoch per desktop core; section revisions
//! permit missed polls, independent clients, and resync after core restart.
use agentlink_domain::{DomainError, ErrorCode};
use serde::Serialize;
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Section {
    Connection,
    Settings,
    Tasks,
    Transfers,
    Audit,
    ControllerMetrics,
}
const SECTION_COUNT: usize = 6;
pub(crate) const RECOVERY_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const PUBLISH_WINDOW: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct StateVersions([u64; SECTION_COUNT]);
impl StateVersions {
    pub(crate) fn differs(self, previous: Self, section: Section) -> bool {
        self.0[section as usize] != previous.0[section as usize]
    }
    pub(crate) fn urgent_since(self, previous: Self) -> bool {
        self.differs(previous, Section::Connection) || self.differs(previous, Section::Settings)
    }
}

/// Invalidation hints, not authority. Section versions are reusable by every
/// cursor, so a burst or a lost notification cannot consume another reader's change.
#[derive(Clone, Default)]
pub(crate) struct StateChanges(watch::Sender<StateVersions>);
impl StateChanges {
    pub(crate) fn subscribe(&self) -> watch::Receiver<StateVersions> {
        self.0.subscribe()
    }
    pub(crate) fn current(&self) -> StateVersions {
        *self.0.borrow()
    }
    pub(crate) fn mark(&self, section: Section) {
        self.0.send_modify(|versions| {
            let version = &mut versions.0[section as usize];
            *version = version.wrapping_add(1);
        });
    }
}

/// All owner-local mutation paths share these cells, including background
/// workers. Reading never marks a section; a mutable guard marks once on drop
/// just before releasing the value lock. The watch contains only version
/// numbers; readers never hold its lock across value access.
pub(crate) struct StateCell<T> {
    value: Mutex<T>,
    changes: StateChanges,
    section: Section,
}
impl<T> StateCell<T> {
    pub(crate) fn new(value: T, changes: StateChanges, section: Section) -> Self {
        Self {
            value: Mutex::new(value),
            changes,
            section,
        }
    }
    pub(crate) fn lock(&self) -> Result<StateGuard<'_, T>, PoisonError<StateGuard<'_, T>>> {
        let wrap = |guard| StateGuard {
            guard,
            cell: self,
            dirty: false,
        };
        self.value
            .lock()
            .map(wrap)
            .map_err(|e| PoisonError::new(wrap(e.into_inner())))
    }
    pub(crate) fn changes(&self) -> StateChanges {
        self.changes.clone()
    }
}
pub(crate) struct StateGuard<'a, T> {
    guard: MutexGuard<'a, T>,
    cell: &'a StateCell<T>,
    dirty: bool,
}
impl<T> Deref for StateGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}
impl<T> DerefMut for StateGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.dirty = true;
        &mut self.guard
    }
}
impl<T> Drop for StateGuard<'_, T> {
    fn drop(&mut self) {
        if self.dirty || std::thread::panicking() {
            self.cell.changes.mark(self.cell.section);
        }
    }
}

/// Cancellation/timeout of a prompt makes Sender::is_closed observable even
/// when no code explicitly clears the slot. Drop the receiver before publishing.
pub(crate) struct PromptWait<T> {
    receiver: oneshot::Receiver<T>,
    changes: StateChanges,
}
impl<T> PromptWait<T> {
    pub(crate) fn new(receiver: oneshot::Receiver<T>, changes: StateChanges) -> Self {
        Self { receiver, changes }
    }
    pub(crate) async fn wait(mut self) -> Result<T, oneshot::error::RecvError> {
        (&mut self.receiver).await
    }
}
impl<T> Drop for PromptWait<T> {
    fn drop(&mut self) {
        self.receiver.close();
        self.changes.mark(Section::Connection);
    }
}

use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
pub struct AppStateDelta {
    pub epoch: Uuid,
    pub revision: u64,
    pub changes: Map<String, Value>,
}

pub(crate) struct StateJournal {
    epoch: Uuid,
    revision: u64,
    sections: BTreeMap<String, (u64, Value)>,
    pub(crate) audit_cursor: Option<Uuid>,
    pub(crate) observed: Option<StateVersions>,
    pub(crate) next_recovery: Instant,
    pub(crate) connection_deadline: Option<chrono::DateTime<chrono::Utc>>,
    #[cfg(test)]
    pub(crate) materializations: [u64; SECTION_COUNT],
}
impl Default for StateJournal {
    fn default() -> Self {
        Self {
            epoch: Uuid::new_v4(),
            revision: 0,
            sections: BTreeMap::new(),
            audit_cursor: None,
            observed: None,
            next_recovery: Instant::now(),
            connection_deadline: None,
            #[cfg(test)]
            materializations: [0; SECTION_COUNT],
        }
    }
}
impl StateJournal {
    pub(crate) fn commit(&mut self, values: Map<String, Value>) -> Result<(), DomainError> {
        let changed: Vec<_> = values
            .into_iter()
            .filter(|(key, value)| {
                self.sections
                    .get(key)
                    .is_none_or(|(_, previous)| previous != value)
            })
            .collect();
        if !changed.is_empty() {
            self.revision = self.revision.checked_add(1).ok_or_else(|| {
                DomainError::new(ErrorCode::StateUnknown, "desktop state revision exhausted")
            })?;
            for (key, value) in changed {
                self.sections.insert(key, (self.revision, value));
            }
        }
        Ok(())
    }
    pub(crate) fn cursor(&self) -> (Uuid, u64) {
        (self.epoch, self.revision)
    }
    pub(crate) fn read(&self, client_epoch: Option<Uuid>, since: Option<u64>) -> AppStateDelta {
        let since = if client_epoch == Some(self.epoch) {
            since.filter(|value| *value <= self.revision).unwrap_or(0)
        } else {
            0
        };
        AppStateDelta {
            epoch: self.epoch,
            revision: self.revision,
            changes: self
                .sections
                .iter()
                .filter(|(_, (modified, _))| *modified > since)
                .map(|(key, (_, value))| (key.clone(), value.clone()))
                .collect(),
        }
    }

    #[cfg(test)]
    fn update(
        &mut self,
        values: Map<String, Value>,
        epoch: Option<Uuid>,
        since: Option<u64>,
    ) -> Result<AppStateDelta, DomainError> {
        self.commit(values)?;
        Ok(self.read(epoch, since))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delta_recovery_and_no_change() -> Result<(), Box<dyn std::error::Error>> {
        let mut journal = StateJournal::default();
        let first = journal.update(
            Map::from_iter([
                ("session".into(), Value::Null),
                ("tasks".into(), serde_json::json!([1])),
            ]),
            None,
            None,
        )?;
        assert_eq!(first.changes.len(), 2);
        let same = journal.update(
            Map::from_iter([("session".into(), Value::Null)]),
            Some(first.epoch),
            Some(first.revision),
        )?;
        assert!(same.changes.is_empty());
        assert_eq!(same.revision, first.revision);
        let second = journal.update(
            Map::from_iter([("tasks".into(), serde_json::json!([2]))]),
            Some(first.epoch),
            Some(first.revision),
        )?;
        assert_eq!(second.changes.len(), 1);
        let third = journal.update(
            Map::from_iter([("session".into(), serde_json::json!("active"))]),
            Some(first.epoch),
            Some(first.revision),
        )?;
        assert_eq!(third.changes.len(), 2);
        let restarted = journal.update(Map::new(), Some(Uuid::new_v4()), Some(third.revision))?;
        assert_eq!(restarted.changes.len(), 2);
        Ok(())
    }
}
