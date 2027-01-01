use agentlink_desktop::ipc::{DesktopAppCore, SameUserIpcGuard};
use agentlink_domain::{RequestId, SessionId};
use agentlink_identity::MemoryCredentialStore;
use chrono::{Duration, Utc};
use serde_json::json;
use uuid::Uuid;

#[test]
fn owner_desktop_state_delta_and_audit_never_return_expired_audit(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let journal = directory.path().join("audit.jsonl");
    let now = Utc::now();
    let session = SessionId::new();
    let request = RequestId::new();
    let legacy = json!({
        "event_id":Uuid::new_v4(),"actor":"synthetic","action":"age-fixture-old",
        "at":now-Duration::days(35),"decision":"approved","result":"ok"
    });
    let scoped = json!({
        "event_id":Uuid::new_v4(),"actor":"synthetic","action":"age-fixture-live",
        "at":now-Duration::days(2),"decision":"approved","result":"ok",
        "scope":{"session_id":session,"request_id":request}
    });
    std::fs::write(&journal, format!("{}\n{}\n", legacy, scoped))?;
    let core = DesktopAppCore::with_store_and_dir(
        SameUserIpcGuard::with_owner("owner"),
        directory.path().to_owned(),
        &MemoryCredentialStore::new(),
    )?;
    let state = core.get_app_state("owner")?;
    assert!(state
        .audit_events
        .iter()
        .all(|e| e.action != "age-fixture-old"));
    assert!(state
        .audit_events
        .iter()
        .any(|e| e.action == "age-fixture-live"
            && e.scope
                .as_ref()
                .is_some_and(|s| s.session_id == session && s.request_id == Some(request))));
    let first = core.get_app_state_delta("owner", None, None)?;
    assert!(first.changes["audit_events"]
        .as_array()
        .is_some_and(
            |events| events.iter().all(|e| e["action"] != "age-fixture-old")
                && events.iter().any(|e| e["action"] == "age-fixture-live")
        ));
    let unchanged = core.get_app_state_delta("owner", Some(first.epoch), Some(first.revision))?;
    assert!(!unchanged.changes.contains_key("audit_events"));
    let preview = serde_json::to_string(&core.list_audit_events("owner")?)?;
    assert!(!preview.contains("age-fixture-old"));
    assert!(preview.contains("age-fixture-live"));
    let disk = std::fs::read_to_string(journal)?;
    assert!(!disk.contains("age-fixture-old"));
    assert!(disk.contains("age-fixture-live"));
    Ok(())
}
