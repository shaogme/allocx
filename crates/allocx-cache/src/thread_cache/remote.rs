use core::{
    alloc::Layout,
    array,
    cell::UnsafeCell,
    hint::spin_loop,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_core::{AllocRequest, Release};

#[cfg(test)]
use std::{sync::mpsc, thread};

#[cfg(test)]
use loom::{
    model::Builder as LoomBuilder,
    sync::{
        Arc as LoomArc,
        atomic::{AtomicUsize as LoomAtomicUsize, Ordering as LoomOrdering},
    },
    thread as loom_thread,
};

const OWNER_CLOSED: usize = 1usize << (usize::BITS - 1);
const OWNER_PRODUCER_MASK: usize = OWNER_CLOSED - 1;
const REMOTE_EMPTY: usize = 0;
const REMOTE_WRITING: usize = 1;
const REMOTE_READY: usize = 2;
const REMOTE_READING: usize = 3;

#[derive(Clone, Copy)]
pub(super) struct RemoteRecord {
    base: NonNull<u8>,
    class_index: usize,
}

struct RemoteSlot {
    state: AtomicUsize,
    record: UnsafeCell<MaybeUninit<RemoteRecord>>,
}

pub(super) struct OwnerDescriptor<const R: usize> {
    gate: AtomicUsize,
    references: AtomicUsize,
    slots: [RemoteSlot; R],
}

pub(super) struct RemoteRead<'a> {
    slot: &'a RemoteSlot,
    record: RemoteRecord,
}

pub(super) struct ProducerPermit<const R: usize> {
    owner: NonNull<OwnerDescriptor<R>>,
}

impl RemoteRecord {
    pub(super) fn new(base: NonNull<u8>, class_index: usize) -> Self {
        Self { base, class_index }
    }

    pub(super) const fn base(self) -> NonNull<u8> {
        self.base
    }

    pub(super) const fn class_index(self) -> usize {
        self.class_index
    }
}

impl RemoteSlot {
    fn new() -> Self {
        Self {
            state: AtomicUsize::new(REMOTE_EMPTY),
            record: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }
}

impl<const R: usize> OwnerDescriptor<R> {
    pub(super) fn try_allocate<A: Release>(upstream: &A) -> Option<NonNull<Self>> {
        let request = Self::request()?;
        let pointer = upstream.try_allocate(request).ok()?.cast::<Self>();
        // SAFETY: The upstream block has the exact descriptor layout and is not yet published.
        unsafe { pointer.as_ptr().write(Self::new()) };
        Some(pointer)
    }

    pub(super) fn request() -> Option<AllocRequest> {
        AllocRequest::try_new(Layout::new::<Self>()).ok()
    }

    fn new() -> Self {
        Self {
            gate: AtomicUsize::new(0),
            references: AtomicUsize::new(1),
            slots: array::from_fn(|_| RemoteSlot::new()),
        }
    }

    pub(super) fn try_acquire_reference(&self) -> bool {
        let mut references = self.references.load(Ordering::Relaxed);
        loop {
            if references == 0 || references == usize::MAX {
                return false;
            }
            match self.references.compare_exchange_weak(
                references,
                references + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => references = actual,
            }
        }
    }

    fn try_enter_producer(&self) -> bool {
        let mut gate = self.gate.load(Ordering::Acquire);
        loop {
            if gate & OWNER_CLOSED != 0 || gate & OWNER_PRODUCER_MASK == OWNER_PRODUCER_MASK {
                return false;
            }
            match self.gate.compare_exchange_weak(
                gate,
                gate + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => gate = actual,
            }
        }
    }

    fn leave_producer(&self) {
        self.gate.fetch_sub(1, Ordering::Release);
    }

    pub(super) fn enqueue(
        &self,
        record: RemoteRecord,
        queued: impl FnOnce(),
    ) -> Option<ProducerPermit<R>> {
        if !self.try_enter_producer() {
            return None;
        }
        for slot in &self.slots {
            if slot
                .state
                .compare_exchange(
                    REMOTE_EMPTY,
                    REMOTE_WRITING,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                // SAFETY: The successful Empty -> Writing transition grants exclusive slot access.
                unsafe { (*slot.record.get()).write(record) };
                queued();
                slot.state.store(REMOTE_READY, Ordering::Release);
                return Some(ProducerPermit {
                    owner: NonNull::from(self),
                });
            }
        }
        self.leave_producer();
        None
    }

    pub(super) fn take_ready(&self, index: usize) -> Option<RemoteRead<'_>> {
        let slot = self.slots.get(index)?;
        slot.state
            .compare_exchange(
                REMOTE_READY,
                REMOTE_READING,
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .ok()?;
        // SAFETY: Acquire of Ready observes the producer's initialized record; only the owner
        // consumer can claim Ready -> Reading.
        let record = unsafe { (*slot.record.get()).assume_init_read() };
        Some(RemoteRead { slot, record })
    }

    pub(super) fn close(&self) -> bool {
        let previous = self.gate.fetch_or(OWNER_CLOSED, Ordering::AcqRel);
        let had_producers = previous & OWNER_PRODUCER_MASK != 0;
        while self.gate.load(Ordering::Acquire) & OWNER_PRODUCER_MASK != 0 {
            spin_loop();
        }
        had_producers
    }

    pub(super) fn release_reference<A: Release>(upstream: &A, owner: NonNull<Self>) {
        // SAFETY: The caller owns one counted reference, so the descriptor remains live here.
        if unsafe { owner.as_ref() }
            .references
            .fetch_sub(1, Ordering::AcqRel)
            == 1
        {
            // SAFETY: The last reference exclusively owns the descriptor allocation and its request.
            unsafe { ptr::drop_in_place(owner.as_ptr()) };
            if let Some(request) = Self::request() {
                // SAFETY: This descriptor was allocated through this upstream with its fixed layout.
                unsafe { upstream.release(owner.cast(), request) };
            }
        }
    }
}

impl RemoteRead<'_> {
    pub(super) const fn record(&self) -> RemoteRecord {
        self.record
    }
}

impl Drop for RemoteRead<'_> {
    fn drop(&mut self) {
        self.slot.state.store(REMOTE_EMPTY, Ordering::Release);
    }
}

impl<const R: usize> Drop for ProducerPermit<R> {
    fn drop(&mut self) {
        // SAFETY: Owner close waits for this admitted producer to leave before draining and
        // releasing its TLS reference; this permit is the final producer access to the descriptor.
        unsafe { self.owner.as_ref() }.leave_producer();
    }
}

// SAFETY: Atomic slot states grant one writer or reader access to `record`; release/acquire
// transitions publish initialized data and prevent reuse until the reader finishes.
unsafe impl Sync for RemoteSlot {}

// SAFETY: The descriptor's gate and reference count are atomic, and each slot protects its
// UnsafeCell through its state protocol. The descriptor is never moved after publication.
unsafe impl<const R: usize> Sync for OwnerDescriptor<R> {}

#[cfg(test)]
struct ModelSlot {
    state: LoomAtomicUsize,
    record: LoomAtomicUsize,
}

#[cfg(test)]
struct ModelOwner {
    gate: LoomAtomicUsize,
    references: LoomAtomicUsize,
    slots: [ModelSlot; 2],
    queued: LoomAtomicUsize,
    drained: LoomAtomicUsize,
    fallback: LoomAtomicUsize,
}

#[cfg(test)]
impl ModelOwner {
    fn new() -> Self {
        Self {
            gate: LoomAtomicUsize::new(0),
            references: LoomAtomicUsize::new(3),
            slots: [
                ModelSlot {
                    state: LoomAtomicUsize::new(REMOTE_EMPTY),
                    record: LoomAtomicUsize::new(usize::MAX),
                },
                ModelSlot {
                    state: LoomAtomicUsize::new(REMOTE_EMPTY),
                    record: LoomAtomicUsize::new(usize::MAX),
                },
            ],
            queued: LoomAtomicUsize::new(0),
            drained: LoomAtomicUsize::new(0),
            fallback: LoomAtomicUsize::new(0),
        }
    }

    fn enter(&self) -> bool {
        let mut gate = self.gate.load(LoomOrdering::Acquire);
        loop {
            if gate & OWNER_CLOSED != 0 || gate & OWNER_PRODUCER_MASK == OWNER_PRODUCER_MASK {
                return false;
            }
            match self.gate.compare_exchange_weak(
                gate,
                gate + 1,
                LoomOrdering::AcqRel,
                LoomOrdering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => gate = actual,
            }
        }
    }

    fn leave(&self) {
        self.gate.fetch_sub(1, LoomOrdering::Release);
    }

    fn fallback_block(&self, id: usize) {
        self.fallback.fetch_or(1 << id, LoomOrdering::Relaxed);
        self.references.fetch_sub(1, LoomOrdering::AcqRel);
    }

    fn enqueue(&self, id: usize) {
        if !self.enter() {
            self.fallback_block(id);
            return;
        }
        for slot in &self.slots {
            if slot
                .state
                .compare_exchange(
                    REMOTE_EMPTY,
                    REMOTE_WRITING,
                    LoomOrdering::AcqRel,
                    LoomOrdering::Acquire,
                )
                .is_ok()
            {
                slot.record.store(id, LoomOrdering::Relaxed);
                self.queued.fetch_or(1 << id, LoomOrdering::Relaxed);
                slot.state.store(REMOTE_READY, LoomOrdering::Release);
                self.leave();
                return;
            }
        }
        self.leave();
        self.fallback_block(id);
    }

    fn drain(&self) {
        for slot in &self.slots {
            if slot
                .state
                .compare_exchange(
                    REMOTE_READY,
                    REMOTE_READING,
                    LoomOrdering::Acquire,
                    LoomOrdering::Relaxed,
                )
                .is_ok()
            {
                let id = slot.record.load(LoomOrdering::Relaxed);
                self.drained.fetch_or(1 << id, LoomOrdering::Relaxed);
                self.references.fetch_sub(1, LoomOrdering::AcqRel);
                slot.state.store(REMOTE_EMPTY, LoomOrdering::Release);
            }
        }
    }

    fn close_and_drain(&self) {
        self.gate.fetch_or(OWNER_CLOSED, LoomOrdering::AcqRel);
        while self.gate.load(LoomOrdering::Acquire) & OWNER_PRODUCER_MASK != 0 {
            loom_thread::yield_now();
        }
        self.drain();
        self.references.fetch_sub(1, LoomOrdering::AcqRel);
    }
}

#[cfg(test)]
fn check_remote_model(run: impl Fn() + Sync + Send + 'static) {
    let mut builder = LoomBuilder::new();
    builder.preemption_bound = Some(3);
    builder.check(run);
}

#[cfg(test)]
#[test]
fn fixed_slots_publish_consume_and_reuse_records() {
    let owner = OwnerDescriptor::<1>::new();
    let first = RemoteRecord::new(NonNull::dangling(), 3);
    let permit = owner
        .enqueue(first, || {})
        .unwrap_or_else(|| panic!("slot is available"));
    drop(permit);

    let read = owner
        .take_ready(0)
        .unwrap_or_else(|| panic!("published record is ready"));
    assert_eq!(read.record().class_index(), 3);
    drop(read);

    let second = RemoteRecord::new(NonNull::dangling(), 5);
    let permit = owner
        .enqueue(second, || {})
        .unwrap_or_else(|| panic!("consumed slot is reusable"));
    drop(permit);
    let read = owner
        .take_ready(0)
        .unwrap_or_else(|| panic!("reused record is ready"));
    assert_eq!(read.record().class_index(), 5);
}

#[cfg(test)]
#[test]
fn loom_models_producer_admission_publication_close_and_reference_drain() {
    check_remote_model(|| {
        let owner = LoomArc::new(ModelOwner::new());
        let first = LoomArc::clone(&owner);
        let second = LoomArc::clone(&owner);
        let closer = LoomArc::clone(&owner);
        let first_producer = loom_thread::spawn(move || first.enqueue(0));
        let second_producer = loom_thread::spawn(move || second.enqueue(1));
        let owner_thread = loom_thread::spawn(move || closer.close_and_drain());

        if first_producer.join().is_err() || second_producer.join().is_err() {
            panic!("model producers must finish");
        }
        if owner_thread.join().is_err() {
            panic!("model owner must finish close and drain");
        }

        let drained = owner.drained.load(LoomOrdering::Relaxed);
        let fallback = owner.fallback.load(LoomOrdering::Relaxed);
        assert_eq!(drained & fallback, 0);
        assert_eq!(drained | fallback, 0b11);
        assert_eq!(owner.queued.load(LoomOrdering::Relaxed), drained);
        assert_eq!(owner.references.load(LoomOrdering::Relaxed), 0);
        assert_eq!(owner.gate.load(LoomOrdering::Relaxed), OWNER_CLOSED);
        assert!(
            owner
                .slots
                .iter()
                .all(|slot| slot.state.load(LoomOrdering::Relaxed) == REMOTE_EMPTY)
        );
    });
}

#[cfg(test)]
#[test]
fn close_waits_for_admitted_producer_and_rejects_late_producer() {
    let owner = OwnerDescriptor::<1>::new();
    let (admitted_tx, admitted_rx) = mpsc::channel();
    let producer_owner = &owner;

    thread::scope(|scope| {
        scope.spawn(move || {
            let record = RemoteRecord::new(NonNull::dangling(), 0);
            let permit = producer_owner
                .enqueue(record, || {})
                .unwrap_or_else(|| panic!("first producer is admitted"));
            assert!(admitted_tx.send(()).is_ok());
            while producer_owner.gate.load(Ordering::Acquire) & OWNER_CLOSED == 0 {
                spin_loop();
            }
            assert!(producer_owner.enqueue(record, || {}).is_none());
            drop(permit);
        });

        assert!(admitted_rx.recv().is_ok());
        let closer = scope.spawn(|| owner.close());
        assert!(
            closer
                .join()
                .unwrap_or_else(|_| panic!("close thread must finish"))
        );
    });

    let read = owner
        .take_ready(0)
        .unwrap_or_else(|| panic!("admitted record is drained"));
    assert_eq!(read.record().class_index(), 0);
}
