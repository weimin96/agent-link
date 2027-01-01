//! Public, redacted request-admission projection. This is not a grant or a
//! permission to execute: every effect still passes the live target checks.
use crate::{Capability, SessionState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Active,
    Pending,
    Revoked,
    Expired,
    #[serde(other)]
    Unavailable,
}
impl From<SessionState> for Availability {
    fn from(state: SessionState) -> Self {
        match state {
            SessionState::Active | SessionState::Paused => Self::Active,
            SessionState::Pending => Self::Pending,
            SessionState::Revoked => Self::Revoked,
            SessionState::Expired => Self::Expired,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Admission {
    Open,
    Paused,
    #[serde(other)]
    Unknown,
}
impl From<bool> for Admission {
    fn from(paused: bool) -> Self {
        if paused {
            Self::Paused
        } else {
            Self::Open
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Can send a request, not proof of success or an authorization receipt.
    Requestable,
    /// May submit for live target checks; e.g. unknown pause, selected window,
    /// selected action, bound task receipt, running plugin or file-write policy.
    TargetCheck,
    ApprovalRequired,
    Paused,
    NotGranted,
    #[serde(other)]
    Unavailable,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionReadiness {
    pub state: Availability,
    pub target_admission: Admission,
    // Strings intentionally permit older readers to ignore newly exposed operations.
    pub operations: BTreeMap<String, Decision>,
}

struct Operation {
    name: &'static str,
    grants: Grants,
    new: bool,
    dispatch: Decision,
}
enum Grants {
    AnyOf(&'static [Capability]),
    ForRegisteredAction,
    LocalReceipt,
}
impl Grants {
    fn matches(&self, actual: &BTreeSet<Capability>) -> bool {
        match self {
            Self::AnyOf(required) => required.iter().any(|c| actual.contains(c)),
            Self::ForRegisteredAction => !actual.is_empty(),
            Self::LocalReceipt => true,
        }
    }
}
use Capability::*;
use Decision::{ApprovalRequired, Requestable, TargetCheck};
const fn op(
    name: &'static str,
    any: &'static [Capability],
    new: bool,
    dispatch: Decision,
) -> Operation {
    Operation {
        name,
        grants: Grants::AnyOf(any),
        new,
        dispatch,
    }
}
const OPERATIONS: &[Operation] = &[
    op("session.info", &[Diagnostics], true, Requestable),
    op("task.actions", &[Diagnostics], true, Requestable),
    // An action's required capability is resolved from its target registration,
    // not hardcoded as predefined_action. No capability means no possible action.
    Operation {
        name: "task.submit",
        grants: Grants::ForRegisteredAction,
        new: true,
        dispatch: TargetCheck,
    },
    Operation {
        name: "task.list",
        grants: Grants::LocalReceipt,
        new: false,
        dispatch: Requestable,
    },
    op("task.history", &[Diagnostics], true, TargetCheck),
    op(
        "task.observe",
        &[PredefinedAction, Diagnostics],
        false,
        TargetCheck,
    ),
    op("task.cancel", &[PredefinedAction], false, TargetCheck),
    op("file.list", &[FileRead], true, Requestable),
    op("file.pull", &[FileRead], true, TargetCheck),
    op("file.push", &[FileWrite], true, TargetCheck),
    op("network.list", &[NetworkForward], false, Requestable),
    op("network.open", &[NetworkForward], true, ApprovalRequired),
    op("network.stop", &[NetworkForward], false, Requestable),
    op("browser.read", &[Browser], true, TargetCheck),
    op("browser.operate", &[Browser], true, TargetCheck),
    op("browser.close", &[Browser], false, TargetCheck),
    op("computer.operate", &[Computer], true, TargetCheck),
    op("terminal.open", &[FullTerminal], true, TargetCheck),
    op("terminal.input", &[FullTerminal], true, TargetCheck),
    op("terminal.read", &[FullTerminal], false, TargetCheck),
    op("terminal.close", &[FullTerminal], false, TargetCheck),
];

impl SessionReadiness {
    /// Network requests can have a separately negotiated exact-scope
    /// approval path. This projection never changes the initial grant.
    #[must_use]
    pub fn project_controller(
        state: Availability,
        target_admission: Admission,
        grants: &BTreeSet<Capability>,
        network_requests_available: bool,
    ) -> Self {
        let mut projected = Self::project(state, target_admission, grants);
        if state == Availability::Active {
            let available = if network_requests_available {
                Requestable
            } else {
                Decision::Unavailable
            };
            projected
                .operations
                .insert("network.list".into(), available);
            projected
                .operations
                .insert("network.stop".into(), available);
            let open = if !network_requests_available {
                Decision::Unavailable
            } else if target_admission == Admission::Paused {
                Decision::Paused
            } else {
                ApprovalRequired
            };
            projected.operations.insert("network.open".into(), open);
        }
        projected
    }

    #[must_use]
    pub fn project(
        state: Availability,
        target_admission: Admission,
        grants: &BTreeSet<Capability>,
    ) -> Self {
        let operations = OPERATIONS
            .iter()
            .map(|op| {
                let decision = if state != Availability::Active {
                    Decision::Unavailable
                } else if !op.grants.matches(grants) {
                    Decision::NotGranted
                } else if op.new && target_admission == Admission::Paused {
                    Decision::Paused
                } else if op.new
                    && target_admission == Admission::Unknown
                    && op.dispatch == Requestable
                {
                    TargetCheck
                } else {
                    op.dispatch
                };
                (op.name.to_owned(), decision)
            })
            .collect();
        Self {
            state,
            target_admission,
            operations,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separately_negotiated_network_review_projects_only_request_admission() {
        let grants = BTreeSet::from([Diagnostics]);
        let open = SessionReadiness::project_controller(
            Availability::Active,
            Admission::Open,
            &grants,
            true,
        );
        assert_eq!(open.operations["network.open"], ApprovalRequired);
        assert_eq!(open.operations["network.list"], Requestable);
        assert!(!grants.contains(&NetworkForward));
        let paused = SessionReadiness::project_controller(
            Availability::Active,
            Admission::Paused,
            &grants,
            true,
        );
        assert_eq!(paused.operations["network.open"], Decision::Paused);
        assert_eq!(paused.operations["network.stop"], Requestable);
        let unsupported = SessionReadiness::project_controller(
            Availability::Active,
            Admission::Open,
            &grants,
            false,
        );
        assert_eq!(
            unsupported.operations["network.open"],
            Decision::Unavailable
        );
        let closed = SessionReadiness::project_controller(
            Availability::Revoked,
            Admission::Open,
            &grants,
            true,
        );
        assert_eq!(closed.operations["network.open"], Decision::Unavailable);
    }
    #[test]
    fn unavailable_never_inherits_authority_from_old_capabilities() {
        for state in [
            Availability::Pending,
            Availability::Expired,
            Availability::Revoked,
            Availability::Unavailable,
        ] {
            let r = SessionReadiness::project(
                state,
                Admission::Open,
                &BTreeSet::from([NetworkForward]),
            );
            assert!(r.operations.values().all(|d| *d == Decision::Unavailable));
        }
    }

    #[test]
    fn pause_stops_new_work_but_not_observation_or_stop() {
        let r = SessionReadiness::project(
            Availability::Active,
            Admission::Paused,
            &BTreeSet::from([NetworkForward, PredefinedAction, FullTerminal]),
        );
        for name in ["network.open", "task.submit", "terminal.input"] {
            assert_eq!(r.operations[name], Decision::Paused);
        }
        for name in ["network.list", "network.stop", "task.list"] {
            assert_eq!(r.operations[name], Requestable);
        }
        for name in ["task.observe", "task.cancel", "terminal.close"] {
            assert_eq!(r.operations[name], TargetCheck);
        }
        assert_eq!(r.operations["file.push"], Decision::NotGranted);
        assert_eq!(r.operations.len(), OPERATIONS.len());
    }

    #[test]
    fn no_fake_observations_or_approvals_for_legacy_peers() {
        let r = SessionReadiness::project(
            Availability::Active,
            Admission::Unknown,
            &BTreeSet::from([Diagnostics, NetworkForward, FileWrite]),
        );
        assert_eq!(r.operations["session.info"], TargetCheck);
        assert_eq!(r.operations["network.open"], ApprovalRequired);
        assert_eq!(r.operations["file.push"], TargetCheck);
        assert_eq!(r.operations["file.pull"], Decision::NotGranted);
        assert_eq!(r.operations["task.observe"], TargetCheck);
        assert_eq!(r.operations["task.cancel"], Decision::NotGranted);
        assert_eq!(r.operations["task.submit"], TargetCheck);
        let r = SessionReadiness::project(Availability::Active, Admission::Open, &BTreeSet::new());
        assert_eq!(r.operations["task.submit"], Decision::NotGranted);
        assert_eq!(r.operations["task.list"], Requestable);
    }
}
