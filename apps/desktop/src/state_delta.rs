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

impl Section {
    pub(crate) const fn bit(self) -> u32 {
        1u32 << (self as usize)
    }

    pub(crate) fn for_field(key: &str) -> Option<Self> {
        match key {
            "relay_status"
            | "host_short_available"
            | "host_long_available"
            | "host_invite_expires_at"
            | "host_invite_editable"
            | "active_session"
            | "controller_end"
            | "preferred_shared_session"
            | "shared_connect_pending"
            | "pending_approval"
            | "pending_fingerprint"
            | "pending_pairing"
            | "pending_operation"
            | "busy"
            | "connection_error" => Some(Self::Connection),
            "device_id" | "local_device_name" | "local_fingerprint" | "network_policy"
            | "relay_url" | "stun_endpoint" | "turn_endpoint" | "resources" => Some(Self::Settings),
            "tasks" => Some(Self::Tasks),
            "transfers" => Some(Self::Transfers),
            "audit_events" => Some(Self::Audit),
            _ => None,
        }
    }
}

/// Queue gauges inform the visible UI, not permission or session validity.
/// Compare the full session projection except the explicitly enumerated
/// observation-only queue fields. Unknown/new fields and queue presence
/// transitions remain conservatively classified as Connection.
fn queue_observation_only(previous: &Value, current: &Value) -> bool {
    let (Some(old), Some(new)) = (previous.as_object(), current.as_object()) else {
        return false;
    };
    if old.len() != new.len()
        || !old
            .iter()
            .all(|(key, value)| key == "rpc_queue" || new.get(key) == Some(value))
    {
        return false;
    }
    let (Some(old_queue), Some(new_queue)) = (
        old.get("rpc_queue").and_then(Value::as_object),
        new.get("rpc_queue").and_then(Value::as_object),
    ) else {
        return false;
    };
    old_queue.len() == new_queue.len()
        && old_queue.iter().all(|(key, value)| {
            new_queue.contains_key(key)
                && (matches!(
                    key.as_str(),
                    "waiting"
                        | "active"
                        | "acquired"
                        | "cancelled_waiters"
                        | "max_waiting"
                        | "last_wait_us"
                        | "max_wait_us"
                        | "control_waiting"
                        | "bulk_active"
                ) || new_queue.get(key) == Some(value))
        })
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct StateVersions([u64; SECTION_COUNT]);
impl StateVersions {
    pub(crate) const ALL_MASK: u32 = (1u32 << SECTION_COUNT) - 1;
    pub(crate) const URGENT_MASK: u32 = Section::Connection.bit() | Section::Settings.bit();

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

/// Cursor notification hint. `changed_sections` only describes fields changed
/// since the previous committed notification; readers must still read deltas
/// from their own last consumed revision so skipped display updates survive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StateChanged {
    pub epoch: Uuid,
    pub revision: u64,
    pub changed_sections: u32,
    pub urgent: bool,
}

pub(crate) struct StateJournal {
    epoch: Uuid,
    revision: u64,
    sections: BTreeMap<String, (u64, Value)>,
    section_revisions: [u64; SECTION_COUNT],
    pub(crate) audit_cursor: Option<Uuid>,
    pub(crate) observed: Option<StateVersions>,
    pub(crate) next_recovery: Instant,
    pub(crate) materialization_passes: u64,
    pub(crate) materialized_sections: u64,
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
            section_revisions: [0; SECTION_COUNT],
            audit_cursor: None,
            observed: None,
            next_recovery: Instant::now(),
            materialization_passes: 0,
            materialized_sections: 0,
            connection_deadline: None,
            #[cfg(test)]
            materializations: [0; SECTION_COUNT],
        }
    }
}
impl StateJournal {
    /// Commits changed values and returns the bitmask of sections whose
    /// encoded projection actually changed.
    pub(crate) fn commit(&mut self, values: Map<String, Value>) -> Result<u32, DomainError> {
        let changed: Vec<_> = values
            .into_iter()
            .filter(|(key, value)| {
                self.sections
                    .get(key)
                    .is_none_or(|(_, previous)| previous != value)
            })
            .collect();
        let mut mask = 0u32;
        if !changed.is_empty() {
            self.revision = self.revision.checked_add(1).ok_or_else(|| {
                DomainError::new(ErrorCode::StateUnknown, "desktop state revision exhausted")
            })?;
            for (key, value) in changed {
                let section = if key == "active_session"
                    && self
                        .sections
                        .get(&key)
                        .is_some_and(|(_, previous)| queue_observation_only(previous, &value))
                {
                    Some(Section::ControllerMetrics)
                } else {
                    Section::for_field(&key)
                };
                if let Some(section) = section {
                    mask |= section.bit();
                    self.section_revisions[section as usize] = self.revision;
                }
                self.sections.insert(key, (self.revision, value));
            }
        }
        Ok(mask)
    }
    /// Cumulative notification mask, not merely the last materialization.
    /// An explicit delta read may have committed newer data before the
    /// publisher runs; retain all section revisions until the next cursor.
    pub(crate) fn changed_sections_since(&self, cursor: Option<(Uuid, u64)>) -> u32 {
        let Some((_, revision)) =
            cursor.filter(|(epoch, revision)| *epoch == self.epoch && *revision <= self.revision)
        else {
            return StateVersions::ALL_MASK;
        };
        self.section_revisions
            .iter()
            .enumerate()
            .fold(0, |mask, (section, changed_at)| {
                if *changed_at > revision {
                    mask | (1u32 << section)
                } else {
                    mask
                }
            })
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

    #[test]
    fn commit_reports_only_sections_whose_projection_changed(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut journal = StateJournal::default();
        assert_eq!(
            journal.commit(Map::from_iter([
                ("tasks".into(), serde_json::json!([1])),
                ("transfers".into(), serde_json::json!([1])),
            ]))?,
            Section::Tasks.bit() | Section::Transfers.bit(),
        );
        assert_eq!(
            journal.commit(Map::from_iter([(
                "transfers".into(),
                serde_json::json!([2])
            )]))?,
            Section::Transfers.bit(),
        );
        assert_eq!(
            journal.commit(Map::from_iter([(
                "pending_approval".into(),
                serde_json::json!({"id": 1})
            )]))?,
            Section::Connection.bit(),
        );
        assert_ne!(
            StateVersions::URGENT_MASK & Section::Transfers.bit(),
            Section::Transfers.bit()
        );
        assert_eq!(
            StateVersions::URGENT_MASK & Section::Connection.bit(),
            Section::Connection.bit()
        );
        Ok(())
    }

    #[test]
    fn metrics_only_and_cumulative_cursor_never_mask_authority_changes(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut journal = StateJournal::default();
        let session = |state: &str, waiting: u64, time: u64, future: bool| {
            serde_json::json!({
                "session_id": "s", "readiness": {"state": state}, "expires_at": "fixture",
                "rpc_queue": {"waiting": waiting, "last_wait_us": time, "future": future}
            })
        };
        let active = |v| Map::from_iter([("active_session".into(), v)]);
        assert_eq!(
            journal.commit(active(session("active", 0, 0, false)))?,
            Section::Connection.bit()
        );
        let start = journal.cursor();
        assert_eq!(
            journal.commit(active(session("active", 0, 5, false)))?,
            Section::ControllerMetrics.bit()
        );
        assert_eq!(
            journal.commit(active(session("active", 3, 7, false)))?,
            Section::ControllerMetrics.bit()
        );
        assert_eq!(
            journal.changed_sections_since(Some(start)),
            Section::ControllerMetrics.bit()
        );
        assert_eq!(
            journal.changed_sections_since(Some(start)) & StateVersions::URGENT_MASK,
            0
        );
        let before_revoke = journal.cursor();
        // A different IPC reader may materialize approval/revocation before
        // the publisher's next pass. A later metrics update must not erase it.
        assert_eq!(
            journal.commit(active(session("revoked", 3, 7, false)))?,
            Section::Connection.bit()
        );
        assert_eq!(
            journal.commit(active(session("revoked", 0, 8, false)))?,
            Section::ControllerMetrics.bit()
        );
        assert_eq!(
            journal.changed_sections_since(Some(before_revoke)),
            Section::Connection.bit() | Section::ControllerMetrics.bit()
        );
        let before_unknown = journal.cursor();
        assert_eq!(
            journal.commit(active(session("revoked", 0, 8, true)))?,
            Section::Connection.bit()
        );
        assert_eq!(
            journal.changed_sections_since(Some(before_unknown)),
            Section::Connection.bit()
        );
        assert_eq!(
            journal.changed_sections_since(Some((Uuid::new_v4(), 0))),
            StateVersions::ALL_MASK
        );
        assert_eq!(journal.changed_sections_since(Some(journal.cursor())), 0);
        Ok(())
    }
}
