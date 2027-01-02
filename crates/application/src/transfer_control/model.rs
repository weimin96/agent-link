//! Bounded exhaustive thread scheduling and weak-memory checks with Loom.
//! Both this test and production compile the same state.rs implementation.
use super::{TransferControlReceipt, TransferStopIntent, CANCEL, FINISHED, PAUSE, SEALED};

mod atomic {
    pub(super) use loom::sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc,
    };
}
#[path = "state.rs"]
mod state;
use loom::thread;
use state::TransferControl;

fn exercise(f: impl Fn() + Send + Sync + 'static) {
    let mut model = loom::model::Builder::new();
    model.max_threads = 3;
    // Keep each small model exhaustive within two preemptions; deeper
    // multi-protocol/socket interleavings are not the scope of this test.
    model.preemption_bound = Some(2);
    model.check(f);
}

#[test]
fn cancel_and_publish_have_one_winner() {
    exercise(|| {
        let control = TransferControl::default();
        let run = control.begin();
        assert!(run.is_ok());
        let concurrent = control.clone();
        let cancellation = thread::spawn(move || concurrent.request_cancel());
        let winner = control.seal_before_commit();
        let receipt = cancellation.join().ok();
        assert!(matches!(
            (winner, receipt),
            (
                Some(TransferStopIntent::Cancel),
                Some(TransferControlReceipt::Requested)
            ) | (None, Some(TransferControlReceipt::TooLate))
        ));
        assert!(control.pending().is_none());
        drop(run);
        assert_eq!(control.request_cancel(), TransferControlReceipt::TooLate);
    });
}

#[test]
fn concurrent_stop_claim_and_cancel_cannot_change_the_decided_receipt() {
    exercise(|| {
        let control = TransferControl::default();
        let run = control.begin();
        assert!(run.is_ok());
        assert_eq!(control.request_pause(), TransferControlReceipt::Requested);
        let concurrent = control.clone();
        let cancellation = thread::spawn(move || concurrent.request_cancel());
        let winner = control.take_pending();
        let receipt = cancellation.join().ok();
        assert!(matches!(
            (winner, receipt),
            (
                Some(TransferStopIntent::Cancel),
                Some(TransferControlReceipt::Requested)
            ) | (
                Some(TransferStopIntent::Pause),
                Some(TransferControlReceipt::TooLate)
            )
        ));
        assert!(control.take_pending().is_none());
        assert_eq!(control.request_pause(), TransferControlReceipt::TooLate);
        drop(run);
        assert_eq!(control.request_cancel(), TransferControlReceipt::TooLate);
    });
}

#[test]
fn only_one_worker_can_ever_own_a_run_and_late_requests_do_not_revive_it() {
    exercise(|| {
        let control = TransferControl::default();
        let concurrent = control.clone();
        let worker = thread::spawn(move || concurrent.begin().is_ok());
        let won = control.begin().is_ok();
        assert_eq!(worker.join().ok(), Some(!won));
        assert!(control.begin().is_err());
        assert_eq!(control.request_pause(), TransferControlReceipt::TooLate);
        assert_eq!(control.request_cancel(), TransferControlReceipt::TooLate);
        assert!(control.pending().is_none());
    });
}

#[test]
fn competing_pause_cancel_and_publish_preserve_the_last_admitted_intent() {
    exercise(|| {
        let control = TransferControl::default();
        let run = control.begin();
        assert!(run.is_ok());
        let pauser = control.clone();
        let canceller = control.clone();
        let pause = thread::spawn(move || pauser.request_pause());
        let cancel = thread::spawn(move || canceller.request_cancel());
        let winner = control.seal_before_commit();
        let pause = pause.join().ok();
        let cancel = cancel.join().ok();
        assert!(pause.is_some() && cancel.is_some());
        match winner {
            Some(TransferStopIntent::Cancel) => {
                assert_eq!(cancel, Some(TransferControlReceipt::Requested))
            }
            Some(TransferStopIntent::Pause) => {
                assert_eq!(pause, Some(TransferControlReceipt::Requested));
                assert_eq!(cancel, Some(TransferControlReceipt::TooLate));
            }
            None => {
                assert_eq!(pause, Some(TransferControlReceipt::TooLate));
                assert_eq!(cancel, Some(TransferControlReceipt::TooLate));
            }
        }
        assert_eq!(control.request_cancel(), TransferControlReceipt::TooLate);
    });
}
