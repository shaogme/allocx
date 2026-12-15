//! Bounded schedules over the same atomic primitives, paired reservation code and
//! tagged transitions as the production implementation. This does not model native TLS.
#[cfg(feature = "managed-retire")]
use core::sync::atomic::Ordering;
use loom::{
    model::Builder,
    sync::{Arc, atomic::AtomicUsize},
    thread,
};

#[cfg(feature = "managed-retire")]
use super::control::{CLAIMED, READY};
use super::{
    budget::{CacheBudget, Ledger},
    control::{ACTIVE, BUSY, CLOSING, Control, DRAINING, State},
};

fn schedules(run: impl Fn() + Send + Sync + 'static) {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(2);
    builder.check(run);
}

#[test]
fn reservations_linearize_together_or_roll_back_including_pressure() {
    for peer_index in 0..=1 {
        schedules(move || {
            let budget = CacheBudget {
                block_bytes: 7,
                class_bytes: [6, 6],
                low_bytes: 1,
                high_bytes: 5,
            };
            let ledger = Arc::new(Ledger::new(Some(budget), || AtomicUsize::new(0)));
            let peer = Arc::clone(&ledger);
            let other = thread::spawn(move || {
                if let Some(ticket) = peer.reserve(peer_index, 5) {
                    assert_eq!(peer.charged(), Some(5));
                    assert!(peer.pressure());
                    // Release credential by RAII (a failed fill).
                    drop(ticket);
                }
            });
            if let Some(ticket) = ledger.reserve(0, 4) {
                ticket.commit();
                // Reservation is still unpaid until the backing release completes.
                assert_eq!(ledger.charged(), Some(4));
                assert!(!ledger.pressure());
                ledger.refund(0, 4);
            }
            other.join().expect("worker");
            assert_eq!(ledger.charged(), Some(0));
            assert_eq!(ledger.charges_by_class(), [0, 0]);
            assert!(!ledger.pressure());
            assert!(!ledger.faulted());
        });
    }
}

#[test]
fn a_busy_owner_cannot_be_claimed_by_an_exit_path() {
    schedules(|| {
        let cell = Arc::new(Control::new(AtomicUsize::new(0)));
        let active = State::free(1).at(ACTIVE);
        cell.publish(active);
        let observer = Arc::clone(&cell);
        let other = thread::spawn(move || {
            if observer.claim(active, CLOSING) {
                observer.publish(active.at(DRAINING));
                observer.publish(active.next(1));
            }
        });
        if cell.claim(active, BUSY) {
            thread::yield_now();
            assert_eq!(cell.load().phase(), BUSY);
            // Simulated loss of a notification: never forcibly reset Busy.
        }
        other.join().expect("observer");
        assert!(matches!(cell.load(),s if s == active.at(BUSY) || s==active.next(1)));
    });
}

#[cfg(feature = "managed-retire")]
#[test]
fn simultaneous_exit_and_handoff_choose_only_one_retirement() {
    schedules(|| {
        let cell = Arc::new(Control::new(AtomicUsize::new(0)));
        let active = State::free(1).at(ACTIVE);
        cell.publish(active);
        let callback = Arc::clone(&cell);
        let other = thread::spawn(move || {
            if !callback.claim(active, CLOSING) {
                return false;
            }
            callback.publish(active.at(DRAINING));
            callback.publish(active.next(1));
            true
        });
        let handoff = cell.claim(active, CLOSING);
        if handoff {
            cell.publish(active.at(READY));
        }
        assert_ne!(handoff, other.join().expect("callback"));
        assert_eq!(
            cell.load(),
            if handoff {
                active.at(READY)
            } else {
                active.next(1)
            }
        );
        assert!(!cell.claim(active, CLOSING));
    });
}

#[cfg(feature = "managed-retire")]
#[test]
fn competing_reapers_race_a_dropped_claim_and_stale_generation() {
    schedules(|| {
        let cell = Arc::new(Control::new(AtomicUsize::new(0)));
        let releases = Arc::new(AtomicUsize::new(0));
        let ready = State::free(3).at(READY);
        cell.publish(ready);
        let peer = Arc::clone(&cell);
        let returned = Arc::clone(&releases);
        let other = thread::spawn(move || {
            if peer.claim(ready, CLAIMED) {
                assert_eq!(returned.fetch_add(1, Ordering::Relaxed), 0);
                peer.publish(ready.next(2));
            }
        });
        if cell.claim(ready, CLAIMED) {
            // Drop, not finish: no upstream call and no tag change.
            cell.publish(ready);
        }
        if cell.claim(ready, CLAIMED) {
            assert_eq!(releases.fetch_add(1, Ordering::Relaxed), 0);
            cell.publish(ready.next(2));
        }
        other.join().expect("second scanner");
        assert_eq!(cell.load(), ready.next(2));
        assert_eq!(releases.load(Ordering::Relaxed), 1);
        assert!(!cell.claim(ready, CLAIMED));
    });
}
