use agentlink_domain::{Capability, DeviceId};
use agentlink_protocol::{SessionDecisionBody, SessionRequestBody};
use serde_json::json;

#[test]
fn absent_directory_feature_never_means_supported() {
    let request = json!({
        "requester_device_id":DeviceId::new(),
        "requester_alias":"legacy",
        "requested_capabilities":[Capability::FileRead,Capability::FileWrite],
        "requested_ttl_seconds":60,
        "data_destination":"local"
    });
    let mut legacy: SessionRequestBody = serde_json::from_value(request).unwrap();
    assert!(!legacy.directory_transfers_v1);
    assert!(serde_json::to_value(&legacy)
        .unwrap()
        .get("directory_transfers_v1")
        .is_none());
    legacy.directory_transfers_v1 = true;
    assert_eq!(
        serde_json::to_value(&legacy).unwrap()["directory_transfers_v1"],
        true
    );
    let decision = json!({
        "decision":"approved",
        "granted_capabilities":[Capability::FileRead,Capability::FileWrite],
        "expires_at":null,
        "reason":null
    });
    let mut legacy: SessionDecisionBody = serde_json::from_value(decision).unwrap();
    assert!(!legacy.directory_transfers_v1);
    assert!(serde_json::to_value(&legacy)
        .unwrap()
        .get("directory_transfers_v1")
        .is_none());
    legacy.directory_transfers_v1 = true;
    assert_eq!(
        serde_json::to_value(&legacy).unwrap()["directory_transfers_v1"],
        true
    );
}
