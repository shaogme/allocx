//! These run the actual owner operations with Loom's atomics and leak tracking.
use core::ptr::NonNull;

use allocx_core::{AllocError, AllocRequest, Allocate, Release, TryClone};
use loom::{
    alloc::{alloc, dealloc},
    sync::mpsc,
};

use super::{
    Arc, AtomicUsize, LoomArc, Ordering, RefCountError, Weak, increment_for_downgrade, loom_model,
    loom_thread,
};

#[derive(Clone, Copy, Debug)]
struct Heap;

// SAFETY: Valid nonempty requests use Loom's tracked global allocation domain.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: AllocRequest guarantees a nonzero layout.
        NonNull::new(unsafe { alloc(*request.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: The same global domain releases the exact original allocation.
unsafe impl Release for Heap {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: Our caller owns this live pointer with the original layout.
        unsafe { dealloc(ptr.as_ptr(), *request.layout()) };
    }
}

#[derive(Debug)]
struct Value(usize);

impl TryClone for Value {
    type Error = ();

    fn try_clone(&self) -> Result<Self, Self::Error> {
        Ok(Self(self.0))
    }
}

#[test]
fn publication_synchronizes_with_an_escaped_weak_upgrade() {
    loom_model(|| {
        // The marker exists before the worker starts but its value is initialized
        // afterwards. Only successful publication/upgrade can synchronize that write.
        let marker = LoomArc::new(AtomicUsize::new(0));
        let mut worker = None;
        let owner = Arc::try_new_cyclic_in(
            |ticket: &Weak<LoomArc<AtomicUsize>, Heap>| {
                assert!(matches!(ticket.try_upgrade(), Ok(None)));
                let weak = ticket.try_clone()?;
                worker = Some(loom_thread::spawn(move || {
                    if let Some(live) = weak.try_upgrade().expect("valid count") {
                        assert_eq!(live.load(Ordering::Relaxed), 37);
                    }
                }));
                marker.store(37, Ordering::Relaxed);
                Ok::<_, RefCountError>(marker)
            },
            Heap,
        )
        .expect("construct");
        assert!(worker.expect("started").join().is_ok());
        assert_eq!(owner.load(Ordering::Relaxed), 37);
    });
}

#[test]
fn downgrade_racing_with_uniqueness_cannot_observe_the_mutation() {
    loom_model(|| {
        let mut a = Arc::try_new_in(Value(11), Heap).expect("construct");
        let b = a.try_clone().expect("second writer");
        let worker = loom_thread::spawn(move || {
            assert_eq!(Arc::weak_count(&b), 0);
            let weak = b.try_downgrade().expect("downgrade");
            drop(b);
            weak.try_upgrade().expect("upgrade")
        });
        Arc::try_make_mut(&mut a).expect("write").0 = 22;
        if let Some(old) = worker.join().expect("worker") {
            assert_eq!(old.0, 11);
        }
        assert_eq!(a.0, 22);
    });
}

#[test]
fn a_weak_upgrade_and_a_move_cannot_both_claim_the_payload() {
    loom_model(|| {
        let mut a = Arc::try_new_in(Value(11), Heap).expect("construct");
        let weak = a.try_downgrade().expect("downgrade");
        let observer = weak.try_clone().expect("hold old block");
        let worker = loom_thread::spawn(move || weak.try_upgrade().expect("upgrade"));
        Arc::try_make_mut(&mut a).expect("write").0 = 22;
        if let Some(old) = worker.join().expect("worker") {
            assert_eq!(old.0, 11);
            assert_eq!(observer.strong_count(), 1);
        }
        assert!(matches!(observer.try_upgrade(), Ok(None)));
        assert_eq!(a.0, 22);
    });
}

#[test]
fn simultaneous_writers_leave_distinct_payloads() {
    loom_model(|| {
        let mut a = Arc::try_new_in(Value(11), Heap).expect("construct");
        let mut b = a.try_clone().expect("second writer");
        let worker = loom_thread::spawn(move || {
            let value = Arc::try_make_mut(&mut b).expect("second write");
            assert_eq!(value.0, 11);
            value.0 = 33;
            b
        });
        let value = Arc::try_make_mut(&mut a).expect("first write");
        assert_eq!(value.0, 11);
        value.0 = 22;
        let b = worker.join().expect("worker");
        assert_eq!((a.0, b.0), (22, 33));
        assert_eq!((Arc::strong_count(&a), Arc::strong_count(&b)), (1, 1));
    });
}

#[test]
fn another_owner_drops_while_copying() {
    struct Signal {
        copying: mpsc::Sender<()>,
        drops: LoomArc<AtomicUsize>,
    }
    impl Signal {
        fn check_alive(&self) {
            assert_eq!(self.drops.load(Ordering::Relaxed), 0);
        }
    }
    impl TryClone for Signal {
        type Error = ();

        fn try_clone(&self) -> Result<Self, Self::Error> {
            self.copying.send(()).expect("notify dropper");
            loom_thread::yield_now();
            self.check_alive();
            Ok(Self {
                copying: self.copying.clone(),
                drops: self.drops.clone(),
            })
        }
    }
    impl Drop for Signal {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }
    loom_model(|| {
        let (copying, rx) = mpsc::channel();
        let drops = LoomArc::new(AtomicUsize::new(0));
        let mut a = Arc::try_new_in(
            Signal {
                copying,
                drops: drops.clone(),
            },
            Heap,
        )
        .unwrap_or_else(|_| panic!("construct"));
        let b = a.try_clone().expect("second owner");
        let worker = loom_thread::spawn(move || {
            rx.recv().expect("copy active");
            drop(b);
        });
        let _ = Arc::try_make_mut(&mut a).expect("write");
        assert!(worker.join().is_ok());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        drop(a);
        assert_eq!(drops.load(Ordering::Relaxed), 2);
    });
}

#[test]
fn downgrade_can_reach_but_not_exceed_the_full_counter() {
    loom_model(|| {
        for limit in [2, usize::MAX] {
            let weak = AtomicUsize::new(limit - 1);
            assert_eq!(increment_for_downgrade(&weak, limit), Ok(()));
            assert_eq!(
                increment_for_downgrade(&weak, limit),
                Err(RefCountError::WeakCountOverflow)
            );
            assert_eq!(weak.load(Ordering::Relaxed), limit);
        }
    });
}

#[test]
fn uniqueness_observes_an_upgrade_before_the_last_explicit_weak_drop() {
    loom_model(|| {
        let mut a = Arc::try_new_in(Value(11), Heap).expect("construct");
        let weak = a.try_downgrade().expect("downgrade");
        let worker = loom_thread::spawn(move || {
            let old = weak.try_upgrade().expect("upgrade");
            // A successful weak lock must see this upgrade even when the
            // explicit weak ticket itself is already gone.
            drop(weak);
            old
        });
        Arc::try_make_mut(&mut a).expect("write").0 = 22;
        if let Some(old) = worker.join().expect("worker") {
            assert_eq!(old.0, 11);
        }
        assert_eq!(a.0, 22);
    });
}
