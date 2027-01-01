//! MCP-specific read-only projection over the existing target-approved
//! BrowserOperate::Inspect IPC path. No new wire message or grant.
use super::{encode, object, tool, typed, uuid};
use devbridge_application::browser::observation_plan::{ObservationPlan, MAX_ELAPSED};
use devbridge_domain::{DomainError, ErrorCode, RequestId, SessionId};
use devbridge_protocol::{BrowserOperation, BrowserOperationReceipt};
use devbridge_session_core::shared_daemon::{SharedDaemonClient, SharedWorkspaceOperation};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    session_id: SessionId,
    request_id: RequestId,
    plan: ObservationPlan,
}

pub(super) async fn run(core: &SharedDaemonClient, args: Value) -> Result<Value, DomainError> {
    let Input {
        session_id,
        request_id,
        plan,
    } = typed(args)?;
    plan.validate()?;
    if request_id.as_uuid().is_nil() || session_id.as_uuid().is_nil() {
        return Err(DomainError::invalid_argument(
            "nonempty browser request/session identity required",
        ));
    }
    // The daemon/target retain their normal bounded access and disclosure
    // approvals. A caller deadline is not proof of remote cancellation. No
    // alternate tool path or replay if the approved observation is unknown.
    tokio::time::timeout(MAX_ELAPSED, async {
        let receipt = core
            .workspace(
                session_id,
                SharedWorkspaceOperation::BrowserOperate {
                    request_id,
                    operation: BrowserOperation::Inspect {},
                },
            )
            .await?;
        let observation: BrowserOperationReceipt =
            serde_json::from_value(receipt).map_err(|_| {
                DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "invalid approved browser observation",
                )
            })?;
        encode(plan.evaluate(request_id, observation)?)
    })
    .await
    .map_err(|_| {
        DomainError::new(
            ErrorCode::StateUnknown,
            "page observation budget elapsed; no result confirmed, do not replay the old request",
        )
    })?
}
pub(super) fn descriptor() -> Value {
    let control = object(
        json!({"role":{"enum":["button","link","textbox"]},"label":{"type":"string","minLength":1,"maxLength":128}}),
        &["role", "label"],
    );
    let checks = json!({"type":"array","minItems":1,"maxItems":8,"items":{"oneOf":[
        object(json!({"kind":{"const":"text_observed"},"literal":{"type":"string","minLength":1,"maxLength":256}}),&["kind","literal"]),
        object(json!({"kind":{"const":"control_observed"},"control":control}),&["kind","control"])
    ]}});
    let plan = object(
        json!({"expected_url":{"type":"string","maxLength":2048},"anchor":control,"expected_observation_sha256":{"type":["string","null"],"pattern":"^[0-9a-f]{64}$"},"checks":checks}),
        &["expected_url", "anchor", "checks"],
    );
    tool("browser.check_page","Reduce repeated inspection calls with up to eight positive predicates against one target-approved managed-browser excerpt. Exact page URL and uniquely observed anchor required; optional prior digest precondition. Stops at first unmatched check; no dispatch, control handles, scripts, or navigation selection. Missing from the excerpt is inconclusive. Existing access and data-disclosure approvals remain mandatory; 120 second report budget.", object(json!({"session_id":uuid(),"request_id":uuid(),"plan":plan}),&["session_id","request_id","plan"]),false)
}
