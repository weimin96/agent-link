//! Synthetic metadata, private temporary files; not a claim of physical cross-device validation.
use super::*;
use agentlink_identity::public_key_fingerprint;
use std::error::Error;
type T = Result<(), Box<dyn Error>>;

fn private_root() -> Result<crate::test_support::PrivateTempDir, Box<dyn Error>> {
    crate::test_support::PrivateTempDir::new()
}
async fn sample(project: Option<&Path>) -> Result<BaselineRecord, DomainError> {
    let key = [0x23u8; 32];
    let target = super::super::collect_live_snapshot(project, false, &[]).await?;
    Ok(BaselineRecord {
        version: 1,
        summary: BaselineSummary {
            id: RequestId::new(),
            session_id: SessionId::new(),
            target_device_id: DeviceId::new(),
            target_fingerprint: public_key_fingerprint(&key),
            request: EnvironmentRequest {
                probe_tools: false,
                include_project: project.is_some(),
                loopback_ports: vec![],
            },
            collected_at: target.content.collected_at,
            saved_at: Utc::now(),
            project_session_only: false,
            project_scope_id: project.map(|_| RequestId::new()),
        },
        target_key_sha256: hex::encode(Sha256::digest(key)),
        target,
    })
}
#[tokio::test]
async fn target_key_and_acquisition_scope_are_not_inferred_from_content() -> T {
    let p = private_root()?;
    let a = sample(Some(p.path())).await?;
    let mut b = a.clone();
    b.summary.id = RequestId::new();
    b.summary.session_id = SessionId::new();
    assert!(compare(a.clone(), b.clone())?
        .observed_differences
        .is_empty()); // same project, new session
    let mut ea = a.clone();
    let mut eb = b.clone();
    ea.summary.project_session_only = true;
    eb.summary.project_session_only = true;
    assert!(compare(ea.clone(), eb.clone()).is_err());
    eb.summary.session_id = ea.summary.session_id;
    assert!(compare(ea, eb).is_ok());
    let mut wrong = b.clone();
    wrong.summary.project_scope_id = Some(RequestId::new());
    assert!(compare(a.clone(), wrong).is_err());
    let mut missing = b.clone();
    missing.summary.project_scope_id = None;
    assert!(compare(a.clone(), missing).is_err());
    let mut other = b.clone();
    other.summary.target_device_id = DeviceId::new();
    assert!(compare(a.clone(), other).is_err());
    // Even equal display fingerprints aren't the full key.
    let mut rotated = b.clone();
    rotated.target_key_sha256.replace_range(62..64, "99");
    assert!(compare(a.clone(), rotated).is_err());
    b.summary.request.probe_tools = true;
    assert!(encode(&b).is_err());
    let bytes = encode(&a)?;
    assert!(decode(RequestId::new(), &bytes).is_err());
    let mut tampered = a.clone();
    tampered.target.content.platform = "changed".into();
    assert!(encode(&tampered).is_err());
    Ok(())
}
#[tokio::test]
async fn versions_limits_retention_and_reopen() -> T {
    let root = private_root()?;
    let mut r = sample(None).await?;
    let original = r.summary.id;
    baselines::append(root.path(), original, &encode(&r)?)?;
    assert!(baselines::append(root.path(), original, &encode(&r)?).is_err());
    assert!(baselines::append(
        root.path(),
        RequestId::new(),
        &vec![0; baselines::MAX_BYTES + 1]
    )
    .is_err());
    for _ in 0..baselines::MAX_RECORDS {
        r.summary.id = RequestId::new();
        baselines::append(root.path(), r.summary.id, &encode(&r)?)?;
    }
    let store = BaselineStore::new(root.path().to_owned());
    assert!(store.read(original).await.is_err());
    let entries = store.list().await?;
    assert_eq!(entries.len(), 64);
    assert_eq!(entries[0].id, r.summary.id);
    let mut unknown = r;
    unknown.version = 99;
    assert!(encode(&unknown).is_err());
    Ok(())
}
#[test]
fn opaque_project_alias_binds_peer_directory_and_permission_scope() -> T {
    let private = private_root()?;
    let project = private_root()?;
    let sibling = private_root()?;
    let make = |root: &Path| agentlink_files::FileScope::new("PROJECT", root, None);
    let k = make(project.path())?.local_baseline_scope_key()?;
    let sibling_k = make(sibling.path())?.local_baseline_scope_key()?;
    let restricted = agentlink_files::FileScope::new(
        "PROJECT",
        project.path(),
        Some(["txt".to_owned()].into()),
    )?
    .local_baseline_scope_key()?;
    let db = private.path().join("target.sqlite");
    let peer = "12".repeat(32);
    let alias = {
        let s = agentlink_storage::TargetStore::open_for_execution(&db)?;
        s.baseline_project_alias(&peer, &k)?
    };
    let s = agentlink_storage::TargetStore::open_for_execution(&db)?;
    assert_eq!(alias, s.baseline_project_alias(&peer, &k)?);
    assert_ne!(alias, s.baseline_project_alias(&"34".repeat(32), &k)?);
    assert_ne!(alias, s.baseline_project_alias(&peer, &sibling_k)?);
    assert_ne!(alias, s.baseline_project_alias(&peer, &restricted)?);
    Ok(())
}
#[cfg(unix)]
#[test]
fn insecure_directory_and_linked_store_rejected() -> T {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = private_root()?;
    let other = private_root()?;
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755))?;
    assert!(baselines::list(root.path()).is_err());
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))?;
    let dest = other.path().join("must-not-change");
    std::fs::write(&dest, b"unchanged")?;
    symlink(&dest, root.path().join("environment-baselines-v1.sqlite"))?;
    assert!(baselines::list(root.path()).is_err());
    assert_eq!(std::fs::read(dest)?, b"unchanged");
    Ok(())
}
