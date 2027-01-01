//! A comparison of explicitly selected, independently retained device observations.
//! Do not relax the stronger same-project identity/chronology checks on before/after.
use super::{
    engineering::authorized,
    mismatch,
    verification::{hypotheses, Hypothesis},
    BaselineRecord, BaselineStore,
};
use crate::{
    diagnostics::{
        compare_diagnostics, DiagnosticDifference, PortReachability, ProjectFact, ToolProbe,
    },
    ControllerSession,
};
use chrono::{DateTime, Utc};
use devbridge_domain::{Capability, DeviceId, DomainError, RequestId, SessionId};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::Arc};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceObservation {
    pub session_id: SessionId,
    pub baseline_id: RequestId,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceSelections {
    pub reference: DeviceObservation,
    pub candidates: Vec<DeviceObservation>,
}
impl DeviceSelections {
    pub fn checked(&self) -> Result<Vec<DeviceObservation>, DomainError> {
        if !(1..=3).contains(&self.candidates.len()) {
            return Err(DomainError::invalid_argument(
                "select one reference and one to three different candidate devices",
            ));
        }
        let all: Vec<_> = std::iter::once(self.reference)
            .chain(self.candidates.iter().copied())
            .collect();
        let (mut sessions, mut records) = (BTreeSet::new(), BTreeSet::new());
        for o in &all {
            if !sessions.insert(o.session_id) || !records.insert(o.baseline_id) {
                return Err(DomainError::invalid_argument(
                    "select distinct sessions and baselines",
                ));
            }
        }
        Ok(all)
    }
}
#[derive(Debug, Serialize)]
pub struct ObservationScope {
    pub session_id: SessionId,
    pub device_id: DeviceId,
    pub baseline_id: RequestId,
    pub observed_at: DateTime<Utc>,
}
impl From<&BaselineRecord> for ObservationScope {
    fn from(r: &BaselineRecord) -> Self {
        Self {
            session_id: r.summary.session_id,
            device_id: r.summary.target_device_id,
            baseline_id: r.summary.id,
            observed_at: r.summary.collected_at,
        }
    }
}
#[derive(Debug, Serialize)]
pub struct CandidateDifferences {
    pub candidate: ObservationScope,
    pub differences: Vec<DiagnosticDifference>,
    pub inconclusive_facts: Vec<String>,
    pub hypotheses: Vec<Hypothesis>,
}
#[derive(Debug, Serialize)]
pub struct DeviceComparison {
    pub reference: ObservationScope,
    pub candidates: Vec<CandidateDifferences>,
    pub cause_established: bool,
}

/// A timeout is not a negative result, and two unavailable probes do not establish equivalence.
pub(super) fn unknowns(r: &BaselineRecord) -> BTreeSet<String> {
    let d = &r.target.content;
    let mut unknown = BTreeSet::new();
    for (name, p) in &d.tool_versions {
        if !matches!(p, ToolProbe::Version { .. } | ToolProbe::NotRequested) {
            unknown.insert(format!("tool.{name}"));
        }
    }
    for (name, p) in d.project_facts.iter().flatten() {
        if matches!(p, ProjectFact::Unavailable | ProjectFact::TooLarge) {
            unknown.insert(format!("project.{name}"));
        }
    }
    for (port, p) in d.loopback_ports.iter().flatten() {
        for (family, state) in [("ipv4", &p.ipv4), ("ipv6", &p.ipv6)] {
            if matches!(
                state,
                PortReachability::Timeout | PortReachability::Unavailable
            ) {
                unknown.insert(format!("loopback.{port}.{family}"));
            }
        }
    }
    unknown
}
/// Keep an observed IPv4 difference even if IPv6 was unavailable (and vice versa).
pub(super) fn comparable(
    diffs: Vec<DiagnosticDifference>,
    unknown: &BTreeSet<String>,
) -> Vec<DiagnosticDifference> {
    let mut out = Vec::new();
    for d in diffs {
        if d.item.starts_with("loopback.") {
            for family in ["ipv4", "ipv6"] {
                let item = format!("{}.{family}", d.item);
                if let (Some(left), Some(right)) = (d.left.get(family), d.right.get(family)) {
                    if left != right && !unknown.contains(&item) {
                        out.push(DiagnosticDifference {
                            item,
                            left: left.clone(),
                            right: right.clone(),
                        })
                    }
                }
            }
        } else if !unknown.contains(&d.item) {
            out.push(d)
        }
    }
    out
}
impl BaselineStore {
    pub async fn compare_devices(
        &self,
        selected: &DeviceSelections,
        sessions: &[Arc<ControllerSession>],
    ) -> Result<DeviceComparison, DomainError> {
        let all = selected.checked()?;
        if sessions.len() != all.len() {
            return Err(mismatch());
        }
        let (mut devices, mut keys, mut records) = (BTreeSet::new(), BTreeSet::new(), Vec::new());
        for (o, session) in all.iter().zip(sessions) {
            if session.session_id != o.session_id
                || !session
                    .granted_capabilities
                    .contains(&Capability::Diagnostics)
            {
                return Err(mismatch());
            }
            let r = self.read(o.baseline_id).await?;
            authorized(&r, session)?;
            if !devices.insert(r.summary.target_device_id)
                || !keys.insert(r.target_key_sha256.clone())
            {
                return Err(mismatch());
            }
            records.push(r);
        }
        let reference = &records[0];
        let mut candidates = Vec::new();
        for candidate in &records[1..] {
            if reference.summary.request != candidate.summary.request {
                return Err(DomainError::new(
                    devbridge_domain::ErrorCode::PermissionDenied,
                    "device comparison requires equivalent approved collection scopes",
                ));
            }
            let mut gaps = unknowns(reference);
            gaps.extend(unknowns(candidate));
            let differences = comparable(
                compare_diagnostics(&reference.target, &candidate.target)?,
                &gaps,
            );
            candidates.push(CandidateDifferences {
                candidate: candidate.into(),
                hypotheses: hypotheses(&differences),
                differences,
                inconclusive_facts: gaps.into_iter().collect(),
            })
        }
        if sessions.iter().any(|s| s.is_closed()) {
            return Err(mismatch());
        }
        Ok(DeviceComparison {
            reference: reference.into(),
            candidates,
            cause_established: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn independently_observed_port_family_survives_unknown_other_family() {
        let gaps = BTreeSet::from(["loopback.8000.ipv6".into()]);
        let both = DiagnosticDifference {
            item: "loopback.8000".into(),
            left: json!({"ipv4":"reachable","ipv6":"timeout"}),
            right: json!({"ipv4":"refused","ipv6":"reachable"}),
        };
        let rows = comparable(vec![both], &gaps);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item, "loopback.8000.ipv4");
        assert_eq!(rows[0].right, "refused");
    }
}
