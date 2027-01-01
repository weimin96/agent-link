//! Owner-local state journal. One epoch per desktop core; section revisions
//! permit missed polls, independent clients, and resync after core restart.
use devbridge_domain::{DomainError, ErrorCode};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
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
}
impl Default for StateJournal {
    fn default() -> Self {
        Self {
            epoch: Uuid::new_v4(),
            revision: 0,
            sections: BTreeMap::new(),
            audit_cursor: None,
        }
    }
}
impl StateJournal {
    pub(crate) fn update(
        &mut self,
        values: Map<String, Value>,
        client_epoch: Option<Uuid>,
        since: Option<u64>,
    ) -> Result<AppStateDelta, DomainError> {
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
        let since = if client_epoch == Some(self.epoch) {
            since.filter(|value| *value <= self.revision).unwrap_or(0)
        } else {
            0
        };
        Ok(AppStateDelta {
            epoch: self.epoch,
            revision: self.revision,
            changes: self
                .sections
                .iter()
                .filter(|(_, (modified, _))| *modified > since)
                .map(|(key, (_, value))| (key.clone(), value.clone()))
                .collect(),
        })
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
