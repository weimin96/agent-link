use chrono::{Duration, Utc};
use devbridge_domain::{Capability, ErrorCode, SessionId};
use devbridge_identity::{
    CredentialStore, DeviceIdentity, FakeClock, InMemoryAuditSink, InviteManager,
    LocalSessionAuthority, MemoryCredentialStore, NoiseInitiator, NoiseResponder, PeerRegistry,
};
use std::collections::BTreeSet;
use std::sync::{Arc, Barrier};
use std::thread;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn credential_store_persists_and_refuses_unavailable_fallback() -> TestResult {
    let store = MemoryCredentialStore::new();
    let created = store.load_or_create("dev-profile-a")?;
    let reloaded = store.load_or_create("dev-profile-a")?;
    assert_eq!(created.device_id, reloaded.device_id);
    assert_eq!(created.public_key, reloaded.public_key);

    let unavailable = MemoryCredentialStore::unavailable();
    let err = unavailable.load_or_create("prod").err();
    assert_eq!(err.map(|e| e.code()), Some(ErrorCode::Unauthenticated));
    Ok(())
}

#[test]
fn noise_xx_handshake_mutual_fingerprint_and_tamper_rejection() -> TestResult {
    let controller_id = DeviceIdentity::generate()?;
    let target_id = DeviceIdentity::generate()?;

    let mut initiator = NoiseInitiator::new(&controller_id)?;
    let mut responder = NoiseResponder::new(&target_id)?;

    let m1 = initiator.write_msg1(b"hello-target")?;
    let p1 = responder.read_msg1(&m1)?;
    assert_eq!(p1, b"hello-target");

    let m2 = responder.write_msg2(b"hello-controller")?;
    let p2 = initiator.read_msg2(&m2)?;
    assert_eq!(p2, b"hello-controller");

    let (m3, c_chan) = initiator.write_msg3_and_finish(b"auth-complete")?;
    let (p3, t_chan) = responder.read_msg3_and_finish(&m3)?;
    assert_eq!(p3, b"auth-complete");

    // 双方核对对方指纹一致
    assert_eq!(c_chan.remote_fingerprint(), target_id.fingerprint());
    assert_eq!(t_chan.remote_fingerprint(), controller_id.fingerprint());

    // 双向加密解密往返
    let secret_payload = b"SENSITIVE_DIAGNOSTIC_PAYLOAD_42";
    let ct = c_chan.encrypt(secret_payload)?;
    assert_ne!(ct, secret_payload);
    let pt = t_chan.decrypt(&ct)?;
    assert_eq!(pt, secret_payload);

    // 篡改密文必须被 AEAD 拒绝
    let mut tampered = t_chan.encrypt(b"response-ok")?;
    if let Some(last) = tampered.last_mut() {
        *last ^= 0xFF;
    }
    let err = c_chan.decrypt(&tampered).err();
    assert_eq!(err.map(|e| e.code()), Some(ErrorCode::Unauthenticated));
    Ok(())
}

#[test]
fn verification_code_binds_each_fresh_completed_noise_transcript() -> TestResult {
    let controller = DeviceIdentity::generate()?;
    let target = DeviceIdentity::generate()?;
    let handshake = || -> Result<(String, String), Box<dyn std::error::Error>> {
        let mut c = NoiseInitiator::new(&controller)?;
        let mut t = NoiseResponder::new(&target)?;
        t.read_msg1(&c.write_msg1(controller.device_id.to_string().as_bytes())?)?;
        c.read_msg2(&t.write_msg2(target.device_id.to_string().as_bytes())?)?;
        let (third, left) = c.write_msg3_and_finish(b"devbridge-v1-init")?;
        let (_, right) = t.read_msg3_and_finish(&third)?;
        Ok((left.verification_code(), right.verification_code()))
    };
    let (first, peer) = handshake()?;
    assert_eq!(first, peer);
    let compact = first.replace('-', "");
    assert_eq!(compact.len(), 13);
    assert!(compact
        .chars()
        .all(|c| "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c)));
    let (second, peer) = handshake()?;
    assert_eq!(second, peer);
    assert_ne!(
        first, second,
        "same static identities must not reuse an independent handshake code"
    );
    Ok(())
}

#[test]
fn peer_registry_detects_identity_change() -> TestResult {
    let registry = PeerRegistry::new();
    let original = DeviceIdentity::generate()?;
    let impostor = DeviceIdentity::generate()?;

    assert!(!registry.verify_peer_key(original.device_id, &original.public_key)?);
    registry.pin_verified_peer(original.device_id, original.public_key)?;
    assert!(registry.verify_peer_key(original.device_id, &original.public_key)?);

    // 同一 DeviceId 出现不同静态公钥，必须触发 IdentityChanged
    let err = registry
        .verify_peer_key(original.device_id, &impostor.public_key)
        .err();
    assert_eq!(err.map(|e| e.code()), Some(ErrorCode::IdentityChanged));
    assert_eq!(
        registry
            .pin_verified_peer(original.device_id, impostor.public_key)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::IdentityChanged)
    );
    assert!(registry.verify_peer_key(original.device_id, &original.public_key)?);
    registry.forget_verified_peer(original.device_id)?;
    assert!(!registry.verify_peer_key(original.device_id, &impostor.public_key)?);
    Ok(())
}

#[test]
fn invite_concurrent_consumption_allows_at_most_one_winner() -> TestResult {
    let clock = Arc::new(FakeClock::new(Utc::now()));
    let manager = Arc::new(InviteManager::new(clock.clone()));
    let (_id, code, _exp) = manager.create_invite(Some(600))?;
    let raw_code = code.expose().clone();

    let threads = 16;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for _ in 0..threads {
        let mgr = Arc::clone(&manager);
        let b = Arc::clone(&barrier);
        let c = raw_code.clone();
        handles.push(thread::spawn(move || {
            b.wait();
            mgr.consume_invite(&c)
        }));
    }

    let mut successes = 0usize;
    let mut invalid_failures = 0usize;
    for h in handles {
        match h.join() {
            Ok(Ok(_)) => successes += 1,
            Ok(Err(e)) if e.code() == ErrorCode::InviteInvalid => invalid_failures += 1,
            other => return Err(format!("unexpected thread result: {other:?}").into()),
        }
    }

    assert_eq!(successes, 1, "at most one concurrent consumer may succeed");
    assert_eq!(invalid_failures, threads - 1);

    // 验证过期邀请与错误短码
    let (_id2, code2, _exp2) = manager.create_invite(Some(10))?;
    clock.advance(Duration::seconds(11));
    assert_eq!(
        manager
            .consume_invite(code2.expose())
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::InviteInvalid)
    );
    assert_eq!(
        manager
            .consume_invite("0000-0000-0000")
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::InviteInvalid)
    );
    Ok(())
}

#[test]
fn session_authority_enforces_capabilities_expiry_and_local_revocation() -> TestResult {
    let clock = Arc::new(FakeClock::new(Utc::now()));
    let audit = Arc::new(InMemoryAuditSink::new());
    let authority = LocalSessionAuthority::new(clock.clone(), audit.clone());

    let peer = DeviceIdentity::generate()?;
    let session_id = SessionId::new();
    authority.approve_session(
        session_id,
        peer.device_id,
        peer.public_key,
        BTreeSet::from([Capability::Diagnostics]),
        Some(1800),
    )?;

    // 允许已批准的 Diagnostics，拒绝未批准的 FullTerminal
    authority.authorize(session_id, peer.device_id, Capability::Diagnostics)?;
    assert_eq!(
        authority
            .authorize(session_id, peer.device_id, Capability::FullTerminal)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::PermissionDenied)
    );

    // 本地撤销立即生效（即使未联网）
    authority.revoke_session(session_id, "owner_clicked_stop")?;
    assert_eq!(
        authority
            .authorize(session_id, peer.device_id, Capability::Diagnostics)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::SessionRevoked)
    );

    // 另一会话在空闲 10 分钟后自动过期（使用假时钟，无 sleep）
    let session_2 = SessionId::new();
    authority.approve_session(
        session_2,
        peer.device_id,
        peer.public_key,
        BTreeSet::from([Capability::Diagnostics]),
        Some(1800),
    )?;
    clock.advance(Duration::seconds(601));
    assert_eq!(
        authority
            .authorize(session_2, peer.device_id, Capability::Diagnostics)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::SessionExpired)
    );

    assert!(audit.snapshot().len() >= 3);
    Ok(())
}

#[test]
fn live_lease_does_not_reopen_a_terminated_or_finite_grant() -> TestResult {
    use devbridge_domain::DeviceId;
    let clock = Arc::new(FakeClock::new(Utc::now()));
    let authority = LocalSessionAuthority::new(clock.clone(), Arc::new(InMemoryAuditSink::new()));
    let peer = DeviceId::new();
    let key = [17; 32];
    let id = SessionId::new();
    let finite = SessionId::new();
    let caps = BTreeSet::from([Capability::Diagnostics]);
    authority.approve_session(finite, peer, key, caps.clone(), Some(1800))?;
    authority.approve_connected_session(id, peer, key, caps)?;
    assert!(authority.confirm_connected_peer(finite, peer, key).is_err());
    assert!(authority
        .confirm_connected_peer(id, DeviceId::new(), key)
        .is_err());
    assert!(authority
        .confirm_connected_peer(id, peer, [16; 32])
        .is_err());
    for _ in 0..40 {
        clock.advance(Duration::seconds(60));
        authority.confirm_connected_peer(id, peer, key)?;
    }
    authority.authorize(id, peer, Capability::Diagnostics)?;
    assert!(authority
        .authorize(finite, peer, Capability::Diagnostics)
        .is_err());
    authority.revoke_session(id, "owner stopped")?;
    assert!(authority.confirm_connected_peer(id, peer, key).is_err());
    let offline = SessionId::new();
    authority.approve_connected_session(
        offline,
        peer,
        key,
        BTreeSet::from([Capability::Diagnostics]),
    )?;
    clock.advance(Duration::seconds(151));
    assert!(authority
        .confirm_connected_peer(offline, peer, key)
        .is_err());
    assert!(authority
        .authorize(offline, peer, Capability::Diagnostics)
        .is_err());
    Ok(())
}

#[test]
fn credential_debug_never_formats_identity_records() -> TestResult {
    let store = MemoryCredentialStore::new();
    let _ = store.load_or_create("synthetic-profile-not-for-output")?;
    let empty = MemoryCredentialStore::new();
    // Never put potentially secret output in a failed assertion.
    assert!(format!("{store:?}") == format!("{empty:?}"));
    assert!(format!("{store:#?}") == format!("{empty:#?}"));
    Ok(())
}

#[test]
fn live_peer_network_review_is_not_a_capability_or_a_lease_renewal() -> TestResult {
    let clock = Arc::new(FakeClock::new(Utc::now()));
    let authority = LocalSessionAuthority::new(clock.clone(), Arc::new(InMemoryAuditSink::new()));
    let peer = DeviceIdentity::generate()?;
    let other = DeviceIdentity::generate()?;
    let id = SessionId::new();
    let grant = authority.approve_session(
        id,
        peer.device_id,
        peer.public_key,
        BTreeSet::from([Capability::Diagnostics]),
        Some(60),
    )?;
    authority.verify_live_peer_for_network_review(id, peer.device_id, peer.public_key)?;
    assert_eq!(
        authority
            .authorize(id, peer.device_id, Capability::NetworkForward)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::PermissionDenied)
    );
    assert_eq!(
        authority
            .verify_live_peer_for_network_review(id, other.device_id, peer.public_key)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::Unauthenticated)
    );
    assert_eq!(
        authority
            .verify_live_peer_for_network_review(id, peer.device_id, other.public_key)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::Unauthenticated)
    );
    clock.advance(Duration::seconds(30));
    authority.verify_live_peer_for_network_review(id, peer.device_id, peer.public_key)?;
    assert_eq!(authority.session_deadline(id)?, grant.expires_at);
    clock.advance(Duration::seconds(31));
    assert_eq!(
        authority
            .verify_live_peer_for_network_review(id, peer.device_id, peer.public_key)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::SessionExpired)
    );
    authority.revoke_session(id, "test")?;
    assert_eq!(
        authority
            .verify_live_peer_for_network_review(id, peer.device_id, peer.public_key)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::SessionRevoked)
    );
    Ok(())
}
