//! Generation of lifecycle operations against the real grant registry/lease.
use super::*;
use agentlink_identity::{DeviceIdentity, FakeClock, InMemoryAuditSink, LocalSessionAuthority};
use proptest::{prelude::*, test_runner::RngSeed};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
enum Action {
    Deny,
    CancelCreation,
    Install,
    Close,
    Confirm,
    Unknown,
    Retry,
}

fn actions() -> impl Strategy<Value = Vec<(usize, usize, Action)>> {
    prop::collection::vec(
        (
            0usize..2,
            0usize..8,
            prop_oneof![
                1 => Just(Action::Deny),
                1 => Just(Action::CancelCreation),
                3 => Just(Action::Install),
                2 => Just(Action::Close),
                1 => Just(Action::Confirm),
                1 => Just(Action::Unknown),
                1 => Just(Action::Retry),
            ],
        ),
        1..80,
    )
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        rng_seed: RngSeed::Fixed(0xF17E_2027),
        ..ProptestConfig::default()
    })]

    #[test]
    fn ownership_is_exact_and_burned_ids_do_not_resurrect(steps in actions()) {
        let scope = |s,p| ResourceScope { session:s, peer:p, kind:Capability::FullTerminal };
        let mut registry = [
            ResourceRegistry::<usize, usize>::new(scope(SessionId::new(),DeviceId::new()),2,6),
            ResourceRegistry::new(scope(SessionId::new(),DeviceId::new()),2,6),
        ];
        let ids = std::array::from_fn::<_,8,_>(|_|RequestId::new());
        let mut burned = [BTreeSet::new(), BTreeSet::new()];
        let mut closed = [BTreeSet::new(), BTreeSet::new()];
        let mut known_receipts = [BTreeMap::new(), BTreeMap::new()];
        for (step, (index, id, action)) in steps.into_iter().enumerate() {
            let other = 1-index;
            let fingerprint = |r: &ResourceRegistry<usize,usize>| {
                ids.iter().map(|id| (r.active(*id).copied(), r.receipt(*id).copied(), r.unconfirmed(*id))).collect::<Vec<_>>()
            };
            let other_before = fingerprint(&registry[other]);
            let id = ids[id];
            let r = &mut registry[index];
            match action {
                Action::Deny | Action::CancelCreation | Action::Install => {
                    let mut creation_cancelled = false;
                    if let Some(mut reservation) = r.reserve(id) {
                        // No sequence of retries or out-of-order completions may
                        // make an already spent ID a new allocation.
                        prop_assert!(burned[index].insert(id));
                        match action {
                            Action::Deny => drop(reservation),
                            Action::CancelCreation => {
                                reservation.starting();
                                drop(reservation);
                                creation_cancelled = true;
                            }
                            Action::Install => reservation.install(step),
                            _ => return Err(TestCaseError::fail("not a reservation action")),
                        }
                    }
                    if creation_cancelled {
                        prop_assert!(r.unconfirmed(id));
                        prop_assert!(r.receipt(id).is_none());
                    }
                }
                Action::Close => {
                    if r.begin_close(id).is_some() {
                        prop_assert!(r.active(id).is_none());
                        // While the receipt is missing, a handle still occupies ownership.
                        prop_assert!(r.handles().any(|(k,_)| k==id));
                    }
                }
                Action::Confirm | Action::Unknown => {
                    let handle_owned = r.handles().any(|(k,_)|k==id);
                    let confirmed = matches!(action,Action::Confirm);
                    let applied = r.finish_close(id,step,confirmed);
                    prop_assert_eq!(applied,handle_owned);
                    if applied {
                        prop_assert!(closed[index].insert(id));
                        prop_assert!(known_receipts[index].insert(id,step).is_none());
                        prop_assert_eq!(r.unconfirmed(id),!confirmed);
                    }
                }
                Action::Retry => {
                    if burned[index].contains(&id) {
                        prop_assert!(r.reserve(id).is_none());
                    }
                }
            }
            // Observe only the public registry contract, independent from its
            // slot variants and internal allocator/capacity implementation.
            prop_assert!(r.handles().count() <=2);
            prop_assert!(burned[index].len()<=6);
            for id in &closed[index] {
                prop_assert!(r.active(*id).is_none());
                prop_assert!(!r.handles().any(|(k,_)|k==*id));
                prop_assert_eq!(r.receipt(*id),known_receipts[index].get(id));
            }
            prop_assert_eq!(fingerprint(&registry[other]),other_before,"one scope changed another");
        }
    }

    #[test]
    fn idle_expiration_or_clock_regression_is_never_renewable(
        timeout_ms in 1u64..10000,
        samples in prop::collection::vec(0u64..100000,1..100)
    ) {
        let t = Instant::now();
        let Some(mut lease) = IdleLease::new(t,Duration::from_millis(timeout_ms)) else {
            return Err(TestCaseError::fail("small valid lease"));
        };
        for ms in samples {
            let now=t+Duration::from_millis(ms);
            let prior_deadline=lease.deadline();
            let live=lease.is_live(now);
            let renewed=lease.renew(now);
            prop_assert_eq!(renewed, live);
            if !renewed {
                prop_assert_eq!(lease.deadline(),prior_deadline);
                prop_assert!(!lease.renew(t));
                prop_assert!(!lease.renew(prior_deadline-Duration::from_nanos(1)));
                prop_assert!(!lease.is_live(prior_deadline));
                break;
            }
            prop_assert!(lease.deadline()>=prior_deadline);
            prop_assert_eq!(lease.deadline().duration_since(now), Duration::from_millis(timeout_ms));
        }
    }

    #[test]
    fn local_lease_and_network_probe_cannot_renew_absolute_target_authority(
        absolute in 31i64..120,
        probes in prop::collection::vec(0i64..30,1..16),
    ) {
        let clock = Arc::new(FakeClock::new(chrono::Utc::now()));
        let authority = LocalSessionAuthority::new(clock.clone(), Arc::new(InMemoryAuditSink::new()));
        let owner = DeviceIdentity::generate()?;
        let attacker = DeviceIdentity::generate()?;
        let session=SessionId::new();
        let grant=authority.approve_session(session,owner.device_id,owner.public_key,[Capability::Diagnostics].into(),Some(absolute))?;
        let now=Instant::now();
        let Some(mut lease)=IdleLease::new(now,Duration::from_secs(60)) else {
            return Err(TestCaseError::fail("valid idle lease"));
        };
        let mut time=0i64;
        for advance in probes {
            time+=advance;
            if time>=absolute { break; }
            clock.advance(chrono::Duration::seconds(advance));
            prop_assert!(lease.renew(now+Duration::from_secs(time as u64)));
            prop_assert!(authority.verify_live_peer_for_network_review(session,owner.device_id,owner.public_key).is_ok());
            prop_assert!(authority.verify_live_peer_for_network_review(session,attacker.device_id,owner.public_key).is_err());
            prop_assert!(authority.verify_live_peer_for_network_review(session,owner.device_id,attacker.public_key).is_err());
            prop_assert_eq!(authority.session_deadline(session)?,grant.expires_at);
        }
        clock.advance(chrono::Duration::seconds(absolute+1));
        prop_assert!(authority.verify_live_peer_for_network_review(session,owner.device_id,owner.public_key).is_err());
        prop_assert!(lease.is_live(lease.deadline()-Duration::from_nanos(1)), "narrow idle lease may still be live; grant may not");
        authority.revoke_session(session,"fixture")?;
        prop_assert!(authority.authorize(session,owner.device_id,Capability::Diagnostics).is_err());
    }
}
