#[cfg(all(
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
pub use private::Shared;

use core::{cell::UnsafeCell, fmt, marker::PhantomData, mem::size_of};

use allocx_core::{
    BudgetCharge, BudgetError, BudgetHold, BudgetKind, BudgetPort, Inspect, InspectNodeIndex,
    InspectOutput,
};

use crate::{
    ledger::{Identity, Ledger, Transition},
    metrics::{BudgetLimits, BudgetSnapshot, OwnerSnapshot},
};

/// Single-thread storage. A local book cannot be shared across threads.
pub struct Local;

/// Fixed-capacity book. The lock, when present, never spans client, OS,
/// upstream or inspection callbacks. Keep this book alive for the lifetime
/// of every covered resource, including any leaked or quarantined resource.
///
/// Use separate books for overlapping retention cuts. Endpoints on a common
/// cut must cover disjoint owners: nesting two chargers for the same resource
/// is not an automatic whole-pipeline budget. This opt-in ledger prioritizes
/// conservative hard limits and diagnostic detail over latency. The shared
/// implementation serializes updates; do not assume fairness or bounded waits.
///
/// ```compile_fail
/// use allocx_quota::Book;
/// fn can_share<T: Sync>() {}
/// can_share::<Book<1>>();
/// ```
pub struct Book<const N: usize, G = Local> {
    gate: G,
    state: UnsafeCell<Ledger<N>>,
}

mod private {
    #[cfg(all(
        feature = "shared-book",
        target_has_atomic = "ptr",
        any(
            all(
                target_os = "linux",
                any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
            ),
            all(target_os = "android", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )
    ))]
    pub use shared::Shared;

    pub trait Access {
        fn enter<R>(&self, run: impl FnOnce() -> R) -> R;
    }

    #[cfg(all(
        feature = "shared-book",
        target_has_atomic = "ptr",
        any(
            all(
                target_os = "linux",
                any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
            ),
            all(target_os = "android", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )
    ))]
    mod shared {
        use core::sync::atomic::Ordering;

        use super::Access;
        use crate::Gate;

        #[cfg(not(all(test, not(miri))))]
        use core::{hint::spin_loop, sync::atomic::AtomicUsize};

        #[cfg(all(test, not(miri)))]
        use loom::{sync::atomic::AtomicUsize, thread};

        /// Exclusive, non-fair synchronization of the book only.
        #[repr(align(128))]
        pub struct Shared {
            word: AtomicUsize,
        }

        struct Guard<'a>(&'a AtomicUsize);

        impl Gate for Shared {}

        impl Access for Shared {
            fn enter<R>(&self, run: impl FnOnce() -> R) -> R {
                #[cfg(not(all(test, not(miri))))]
                let mut pause = 1;
                while self
                    .word
                    .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_err()
                {
                    // Wait on reads instead of continuously invalidating the
                    // word being published by the owner. Only a successful CAS
                    // grants access, not an observation of zero.
                    #[cfg(not(all(test, not(miri))))]
                    while self.word.load(Ordering::Relaxed) != 0 {
                        for _ in 0..pause {
                            spin_loop();
                        }
                        pause = (pause * 2).min(64);
                    }
                    #[cfg(all(test, not(miri)))]
                    thread::yield_now();
                }
                let _guard = Guard(&self.word);
                run()
            }
        }

        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.store(0, Ordering::Release);
            }
        }

        impl Shared {
            #[cfg(not(all(test, not(miri))))]
            pub(crate) const fn new() -> Self {
                Self {
                    word: AtomicUsize::new(0),
                }
            }

            #[cfg(all(test, not(miri)))]
            pub(crate) fn new() -> Self {
                Self {
                    word: AtomicUsize::new(0),
                }
            }
        }
    }
}

/// Sealed storage modes keep arbitrary client code out of the critical section.
pub trait Gate: private::Access {}

/// A non-copyable registration. Dropping it with debt strands its slot and
/// leaves all charges in the book. Only a clean slot can be reused.
///
/// ```compile_fail
/// use allocx_core::{BudgetCharge, BudgetPort, Rebuild, Vm};
/// use allocx_quota::{Book, BudgetLimits};
/// fn needs_vm(_: impl BudgetPort<Vm>) {}
/// let book = Book::<1>::new(BudgetLimits::unlimited());
/// needs_vm(book.bind::<Rebuild>().unwrap());
/// ```
pub struct Port<'a, K: BudgetKind, const N: usize, G: Gate = Local> {
    book: &'a Book<N, G>,
    id: Identity,
    kind: PhantomData<K>,
}

/// A single in-flight vector, tied to its issuing registration.
#[must_use]
pub struct Pending<'a, const N: usize, G: Gate> {
    book: &'a Book<N, G>,
    id: Identity,
    reserved: BudgetCharge,
    started: bool,
    settled: bool,
}

impl Gate for Local {}

impl private::Access for Local {
    #[inline]
    fn enter<R>(&self, run: impl FnOnce() -> R) -> R {
        run()
    }
}

impl<const N: usize> Book<N> {
    /// Bind up to N owners. Book storage is caller-provisioned, not charged
    /// unless [`Self::try_new_accounted`] is selected.
    pub const fn new(limits: BudgetLimits) -> Self {
        Self {
            gate: Local,
            state: UnsafeCell::new(Ledger::new(limits)),
        }
    }

    /// Precharge the exact fixed book size once at bootstrap. This concerns
    /// permission to bind already supplied storage, not stack growth.
    pub fn try_new_accounted(limits: BudgetLimits) -> Result<Self, BudgetError> {
        Self::new(limits).accounted()
    }
}

impl<const N: usize, G: Gate> Book<N, G> {
    fn accounted(mut self) -> Result<Self, BudgetError> {
        self.state.get_mut().bootstrap(size_of::<Self>())?;
        Ok(self)
    }

    #[inline]
    fn access<R>(&self, run: impl FnOnce(&mut Ledger<N>) -> R) -> R {
        self.gate.enter(|| {
            // SAFETY: Only this module calls access. Each operation changes
            // plain values with no reentrant calls or escaping references.
            // A local book is !Sync; the only Sync mode locks the whole call.
            unsafe { run(&mut *self.state.get()) }
        })
    }

    /// Bind a free owner slot, advancing its generation without wraparound.
    /// R has one permanent cut per book (pages or leases).
    pub fn bind<K: BudgetKind>(&self) -> Result<Port<'_, K, N, G>, BudgetError> {
        let id = self.access(|ledger| ledger.bind(K::CUT))?;
        Ok(Port {
            book: self,
            id,
            kind: PhantomData,
        })
    }

    /// Copy a consistent state under the gate, never holding it during output.
    pub fn snapshot(&self) -> BudgetSnapshot {
        self.access(|state| state.snapshot())
    }

    /// Audit a specific registration, including any irrecoverable balance.
    pub fn owner(&self, index: usize) -> Option<OwnerSnapshot> {
        self.access(|state| state.owner(index))
    }

    /// Permanently reject new registrations and reservations. In-flight
    /// reservations still settle and confirmed releases remain permitted.
    pub fn stop_admission(&self) {
        self.access(Ledger::stop);
    }

    /// Test for no remaining debt except explicitly charged bootstrap storage.
    /// Only a stopped book can report a stable, complete drain.
    pub fn is_drained(&self) -> bool {
        let state = self.snapshot();
        state.stopped()
            && !state.corrupt()
            && state.metadata().charged == state.bootstrap_bytes()
            && [
                state.overlap(),
                state.blocks(),
                state.transient(),
                state.retained(),
                state.committed(),
                state.reservation(),
            ]
            .iter()
            .all(|row| row.charged == 0)
    }
}

impl<const N: usize, G: Gate> Inspect for Book<N, G> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.snapshot().inspect(out, parent);
    }
}

impl<K: BudgetKind, const N: usize, G: Gate> Port<'_, K, N, G> {
    /// Index for [`Book::owner`], not an allocation identity.
    pub const fn index(&self) -> usize {
        self.id.index
    }

    /// Distinguishes registrations reusing a slot.
    pub const fn generation(&self) -> usize {
        self.id.generation
    }
}

impl<K: BudgetKind, const N: usize, G: Gate> fmt::Debug for Port<'_, K, N, G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Port").field(&self.id).finish()
    }
}

impl<K: BudgetKind, const N: usize, G: Gate> Drop for Port<'_, K, N, G> {
    fn drop(&mut self) {
        self.book.access(|state| state.unbind(self.id));
    }
}

// SAFETY: The same slot, generation and cut are checked under a single
// short gate for every transfer. There are no callbacks or allocations.
unsafe impl<K: BudgetKind, const N: usize, G: Gate> BudgetPort<K> for Port<'_, K, N, G> {
    type Pending<'a>
        = Pending<'a, N, G>
    where
        Self: 'a;

    fn try_hold(&self, charge: BudgetCharge) -> Result<Self::Pending<'_>, BudgetError> {
        self.book.access(|state| state.admit(self.id, charge))?;
        Ok(Pending {
            book: self.book,
            id: self.id,
            reserved: charge,
            started: false,
            settled: false,
        })
    }

    unsafe fn release(&self, charge: BudgetCharge) {
        self.book
            .access(|state| state.transfer(self.id, Transition::Release(charge)));
    }

    unsafe fn quarantine(&self, charge: BudgetCharge) {
        self.book
            .access(|state| state.transfer(self.id, Transition::Quarantine(charge)));
    }

    unsafe fn resolve(&self, charge: BudgetCharge, retained: bool) {
        self.book
            .access(|state| state.transfer(self.id, Transition::Resolve(charge, retained)));
    }

    fn corrupt(&self) {
        self.book.access(Ledger::poison);
    }
}

impl<const N: usize, G: Gate> Pending<'_, N, G> {
    fn finish(&mut self, held: BudgetCharge, unknown: BudgetCharge) {
        self.settled = true;
        let movement = Transition::Settle {
            reserved: self.reserved,
            held,
            unknown,
        };
        self.book.access(|state| state.transfer(self.id, movement));
    }
}

impl<const N: usize, G: Gate> fmt::Debug for Pending<'_, N, G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Pending")
            .field(&self.id)
            .field(&self.reserved)
            .finish()
    }
}

// SAFETY: The reservation is unique and terminal transitions cannot fail
// for a valid split. Invalid splits isolate the reserved total instead.
unsafe impl<const N: usize, G: Gate> BudgetHold for Pending<'_, N, G> {
    fn mark_started(&mut self) {
        self.started = true;
    }

    fn settle(mut self, held: BudgetCharge, uncertain: BudgetCharge) {
        self.finish(held, uncertain);
    }
}

impl<const N: usize, G: Gate> Drop for Pending<'_, N, G> {
    fn drop(&mut self) {
        if !self.settled {
            self.finish(
                BudgetCharge::ZERO,
                if self.started {
                    self.reserved
                } else {
                    BudgetCharge::ZERO
                },
            );
        }
    }
}

#[cfg(all(
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
/// A shared ledger with the same precision as the single-thread version.
/// Not for asynchronous cancellation, interrupts or signal handlers.
pub type SharedBook<const N: usize> = Book<N, Shared>;

#[cfg(all(
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
// SAFETY: Shared::enter obtains exclusive access before any references
// are formed, publishing every mutation to the next acquirer.
unsafe impl<const N: usize> Sync for Book<N, Shared> {}

#[cfg(all(
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
impl<const N: usize> Book<N, Shared> {
    /// Construct a shared book using a fixed in-object gate.
    #[cfg(not(all(test, not(miri))))]
    pub const fn new(limits: BudgetLimits) -> Self {
        Self {
            gate: Shared::new(),
            state: UnsafeCell::new(Ledger::new(limits)),
        }
    }

    #[cfg(all(test, not(miri)))]
    pub fn new(limits: BudgetLimits) -> Self {
        Self {
            gate: Shared::new(),
            state: UnsafeCell::new(Ledger::new(limits)),
        }
    }

    /// Charge the exact shared-book size at bootstrap.
    pub fn try_new_accounted(limits: BudgetLimits) -> Result<Self, BudgetError> {
        Self::new(limits).accounted()
    }
}

#[cfg(all(
    test,
    not(miri),
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
mod models {
    use super::{BudgetCharge, BudgetHold, BudgetLimits, BudgetPort, SharedBook, Transition};
    use allocx_core::{Endpoint, Vm};
    use loom::{model::Builder, sync::Arc, thread};

    #[test]
    fn shared_admission_and_snapshot_are_whole_vectors() {
        let mut model = Builder::new();
        model.preemption_bound = Some(2);
        model.check(|| {
            let book = Arc::new(SharedBook::<2>::new(
                BudgetLimits::unlimited().with_overlap(8, 1),
            ));
            let other = book.clone();
            let first = thread::spawn(move || {
                let p = other.bind::<Endpoint>().expect("other");
                let amount = BudgetCharge::overlap(8, 1);
                if let Ok(hold) = p.try_hold(amount) {
                    thread::yield_now();
                    hold.commit(amount);
                    true
                } else {
                    false
                }
            });
            let p = book.bind::<Endpoint>().expect("main");
            let amount = BudgetCharge::overlap(8, 1);
            let observed = book.snapshot();
            assert_eq!(observed.overlap().pending, 8 * observed.blocks().pending);
            assert_eq!(observed.overlap().held, 8 * observed.blocks().held);
            let second = p.try_hold(amount).map(|hold| hold.commit(amount)).is_ok();
            assert_ne!(first.join().expect("join"), second);
            assert_eq!(book.snapshot().overlap().held, 8);
        });
    }

    #[test]
    fn migrated_request_releases_on_the_destination_only_after_handoff() {
        let mut model = Builder::new();
        model.preemption_bound = Some(2);
        model.check(|| {
            let book = Arc::new(SharedBook::<2>::new(
                BudgetLimits::unlimited().with_overlap(5, 1),
            ));
            let origin = book.bind::<Endpoint>().expect("origin");
            let peer = book.bind::<Endpoint>().expect("peer");
            let block = BudgetCharge::overlap(5, 1);
            origin.try_hold(block).expect("owner").commit(block);
            let id = origin.id;
            let receiver = book.clone();
            // Model transfer of the sole request, not a second registration.
            // The scoped-thread integration test also moves a live pointer.
            let worker = thread::spawn(move || {
                assert_eq!(receiver.snapshot().overlap().held, 5);
                thread::yield_now();
                receiver.access(|state| state.transfer(id, Transition::Release(block)));
            });
            let attempt = peer.try_hold(block);
            let observed = book.snapshot();
            assert!(observed.overlap().charged <= 5);
            assert_eq!(observed.overlap().charged, observed.blocks().charged * 5);
            if attempt.is_ok() {
                assert_eq!(observed.overlap().held, 0);
                assert_eq!(observed.overlap().pending, 5);
            }
            worker.join().expect("join");
            drop(attempt);
            book.stop_admission();
            assert!(book.is_drained());
        });
    }

    #[test]
    fn shared_unknown_pages_are_not_available_again() {
        let mut model = Builder::new();
        model.preemption_bound = Some(2);
        model.check(|| {
            let book = Arc::new(SharedBook::<2>::new(
                BudgetLimits::unlimited().with_committed(1),
            ));
            let other = book.clone();
            let page = BudgetCharge::vm(0, 1, 0);
            let port = book.bind::<Vm>().expect("owner");
            let mut hold = port.try_hold(page).expect("single page");
            hold.mark_started();
            let peer = thread::spawn(move || {
                let port = other.bind::<Vm>().expect("peer");
                assert!(port.try_hold(page).is_err());
                assert_eq!(other.snapshot().committed().charged, 1);
            });
            drop(hold);
            peer.join().expect("join");
            assert_eq!(book.snapshot().committed().uncertain, 1);
            // SAFETY: Mock owner confirms discard after both observations.
            unsafe { port.resolve(page, false) };
            assert_eq!(book.snapshot().committed().charged, 0);
        });
    }
}
