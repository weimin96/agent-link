//! Single owner-approved browser observation, bounded local predicates only.
//! No caller script, navigation, selector, control handle, input or retries.
use devbridge_domain::{DomainError, ErrorCode, RequestId};
use devbridge_protocol::{BrowserControlRole, BrowserNavigationRequest, BrowserOperationReceipt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub const MAX_ELAPSED: Duration = Duration::from_secs(120);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlExpectation {
    pub role: BrowserControlRole,
    pub label: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObservationCheck {
    TextObserved { literal: String },
    ControlObserved { control: ControlExpectation },
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationPlan {
    pub expected_url: String,
    pub anchor: ControlExpectation,
    /// Optional hash of a prior approved excerpt and control labels. Not an
    /// authentication token or proof of the live page after observation.
    pub expected_observation_sha256: Option<String>,
    pub checks: Vec<ObservationCheck>,
}
fn invalid() -> DomainError {
    DomainError::invalid_argument("invalid bounded page observation plan")
}
impl ObservationPlan {
    pub fn validate(&self) -> Result<(), DomainError> {
        BrowserNavigationRequest {
            url: self.expected_url.clone(),
        }
        .validate()?;
        fn text(s: &str, max: usize) -> bool {
            !s.trim().is_empty()
                && s.len() <= max
                && !s.chars().any(|c| {
                    c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                })
        }
        let valid_control = |c: &ControlExpectation| text(&c.label, 128);
        if !valid_control(&self.anchor)
            || !(1..=8).contains(&self.checks.len())
            || self.expected_observation_sha256.as_ref().is_some_and(|d| {
                d.len() != 64
                    || !d
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            || self.checks.iter().any(|c| match c {
                ObservationCheck::TextObserved { literal } => !text(literal, 256),
                ObservationCheck::ControlObserved { control } => !valid_control(control),
            })
        {
            return Err(invalid());
        }
        Ok(())
    }
    /// Result applies only to this bounded excerpt, not an assertion about
    /// unavailable text, hidden controls, the entire DOM, or a later view.
    pub fn evaluate(
        &self,
        request: RequestId,
        r: BrowserOperationReceipt,
    ) -> Result<ObservationReport, DomainError> {
        self.validate()?;
        r.validate()?;
        let mismatch = || {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "not the original approved browser inspection receipt",
            )
        };
        if r.request_id != request || r.performed || r.resources_closed {
            return Err(mismatch());
        }
        let url = r.source_url.as_deref().ok_or_else(mismatch)?;
        let text = r.untrusted_document_text.as_deref().ok_or_else(mismatch)?;
        let plan_sha256 = sha256(self)?;
        let mut report = ObservationReport {
            request_id: request,
            plan_sha256,
            completed: false,
            stop_reason: None,
            observation_sha256: None,
            checks: vec![CheckState::NotRun; self.checks.len()],
            remote_observations: 1,
            max_elapsed_seconds: MAX_ELAPSED.as_secs(),
            explicit_input_dispatched: false,
        };
        let found = |c: &ControlExpectation| {
            r.controls
                .iter()
                .filter(|x| x.role == c.role && x.label == c.label)
                .count()
                == 1
        };
        if url != self.expected_url {
            report.stop_reason = Some(StopReason::PageChanged);
            return Ok(report);
        }
        if !found(&self.anchor) {
            report.stop_reason = Some(StopReason::AnchorNotUniquelyObserved);
            return Ok(report);
        }
        // Excludes one-use opaque handles and ordering. Bind reviewed text,
        // exact canonical URL and role/label multiset of the disclosed controls.
        let mut controls: Vec<_> = r
            .controls
            .iter()
            .map(|c| {
                (
                    match c.role {
                        BrowserControlRole::Button => "button",
                        BrowserControlRole::Link => "link",
                        BrowserControlRole::Textbox => "textbox",
                    },
                    c.label.as_str(),
                )
            })
            .collect();
        controls.sort_unstable();
        let fingerprint = sha256(&(url, text, controls))?;
        if self
            .expected_observation_sha256
            .as_ref()
            .is_some_and(|expected| expected != &fingerprint)
        {
            report.stop_reason = Some(StopReason::ObservationChanged);
            return Ok(report);
        }
        report.observation_sha256 = Some(fingerprint);
        for (i, c) in self.checks.iter().enumerate() {
            let matched = match c {
                ObservationCheck::TextObserved { literal } => text.contains(literal),
                ObservationCheck::ControlObserved { control } => found(control),
            };
            report.checks[i] = if matched {
                CheckState::Observed
            } else {
                CheckState::NotUniquelyObserved
            };
            if !matched {
                report.stop_reason = Some(StopReason::CheckNotObserved);
                return Ok(report);
            }
        }
        report.completed = true;
        Ok(report)
    }
}
fn sha256(value: &impl Serialize) -> Result<String, DomainError> {
    serde_json::to_vec(value)
        .map(|v| hex::encode(Sha256::digest(v)))
        .map_err(|_| invalid())
}
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Observed,
    NotUniquelyObserved,
    NotRun,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    PageChanged,
    AnchorNotUniquelyObserved,
    ObservationChanged,
    CheckNotObserved,
}
#[derive(Debug, Serialize)]
pub struct ObservationReport {
    pub request_id: RequestId,
    pub plan_sha256: String,
    pub completed: bool,
    pub stop_reason: Option<StopReason>,
    pub observation_sha256: Option<String>,
    pub checks: Vec<CheckState>,
    pub remote_observations: u8,
    pub max_elapsed_seconds: u64,
    /// This tool performs no explicit input/click/navigation. The ordinary
    /// managed inspection can open the previously selected page.
    pub explicit_input_dispatched: bool,
}
#[cfg(test)]
mod tests {
    use super::*;
    use devbridge_protocol::BrowserControl;
    fn fixture() -> (ObservationPlan, BrowserOperationReceipt) {
        let url = "https://example.com/demo";
        let ctrl = || ControlExpectation {
            role: BrowserControlRole::Button,
            label: "Refresh status".into(),
        };
        (
            ObservationPlan {
                expected_url: url.into(),
                anchor: ctrl(),
                expected_observation_sha256: None,
                checks: vec![
                    ObservationCheck::TextObserved {
                        literal: "Ready".into(),
                    },
                    ObservationCheck::ControlObserved { control: ctrl() },
                    ObservationCheck::TextObserved {
                        literal: "Run complete".into(),
                    },
                ],
            },
            BrowserOperationReceipt {
                request_id: RequestId::new(),
                source_url: Some(url.into()),
                untrusted_document_text: Some("Ready; Run complete".into()),
                controls: vec![BrowserControl {
                    control_id: RequestId::new(),
                    role: BrowserControlRole::Button,
                    label: "Refresh status".into(),
                }],
                performed: false,
                resources_closed: false,
            },
        )
    }
    #[test]
    fn evaluates_only_original_bounded_inspection() -> Result<(), DomainError> {
        let (mut plan, mut r) = fixture();
        let result = plan.evaluate(r.request_id, r.clone())?;
        assert!(
            result.completed
                && result.checks == vec![CheckState::Observed; 3]
                && !result.explicit_input_dispatched
        );
        plan.expected_observation_sha256 = result.observation_sha256.clone();
        r.controls[0].control_id = RequestId::new();
        assert!(plan.evaluate(r.request_id, r.clone())?.completed);
        r.untrusted_document_text = Some("Ready; Processing".into());
        let changed = plan.evaluate(r.request_id, r.clone())?;
        assert_eq!(changed.stop_reason, Some(StopReason::ObservationChanged));
        assert_eq!(changed.checks, vec![CheckState::NotRun; 3]);
        plan.expected_observation_sha256 = None;
        r.untrusted_document_text = Some("Processing".into());
        let stopped = plan.evaluate(r.request_id, r.clone())?;
        assert_eq!(
            stopped.checks,
            vec![
                CheckState::NotUniquelyObserved,
                CheckState::NotRun,
                CheckState::NotRun
            ]
        );
        r.source_url = Some("https://example.com/other".into());
        assert_eq!(
            plan.evaluate(r.request_id, r.clone())?.stop_reason,
            Some(StopReason::PageChanged)
        );
        assert!(plan.evaluate(RequestId::new(), r.clone()).is_err());
        r.source_url = Some(plan.expected_url.clone());
        r.controls.push(BrowserControl {
            control_id: RequestId::new(),
            role: BrowserControlRole::Button,
            label: "Refresh status".into(),
        });
        assert_eq!(
            plan.evaluate(r.request_id, r)?.stop_reason,
            Some(StopReason::AnchorNotUniquelyObserved)
        );
        Ok(())
    }
    #[test]
    fn budget_and_shape_checked_before_remote_dispatch() {
        let (mut p, _) = fixture();
        p.checks = vec![
            ObservationCheck::TextObserved {
                literal: "x".into()
            };
            9
        ];
        assert!(p.validate().is_err());
        p.checks.truncate(1);
        p.expected_url = "https://example.com/private?key=demo".into();
        assert!(p.validate().is_err());
        assert!(serde_json::from_value::<ObservationCheck>(
            serde_json::json!({"kind":"click","control_id":RequestId::new()})
        )
        .is_err());
    }
}
