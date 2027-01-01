//! Session-local, monotonic ticket; no credential or permission is carried by its value.
use crate::NetworkOpenBody;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum NetworkReviewAction {
    Submit { request: NetworkOpenBody },
    Status,
    Withdraw,
    Activate,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkReviewRequest {
    pub ticket: u64,
    pub operation: NetworkReviewAction,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkReviewState {
    Pending,
    Approved,
    Denied,
    Withdrawn,
    Expired,
    Consumed,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkReviewReceipt {
    pub ticket: u64,
    pub state: NetworkReviewState,
}

#[cfg(test)]
mod tests {
    use crate::{SessionDecisionBody, SessionRequestBody};
    #[test]
    fn old_request_and_decision_leave_async_review_off_in_both_directions(
    ) -> Result<(), serde_json::Error> {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../fixtures/v1/examples/valid_session_request.json"
        ))?;
        let request: SessionRequestBody = serde_json::from_value(fixture["body"].clone())?;
        assert!(!request.async_network_review);
        assert_eq!(serde_json::to_value(&request)?, fixture["body"]);
        let body = serde_json::json!({"decision":"approved","granted_capabilities":["network_forward"],"expires_at":"2099-01-01T00:00:00Z","reason":null});
        let decision: SessionDecisionBody = serde_json::from_value(body.clone())?;
        assert!(!decision.async_network_review);
        assert_eq!(serde_json::to_value(&decision)?, body);
        Ok(())
    }
}
