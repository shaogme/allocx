//! Plan a contiguous physical edit before detaching either payload or nodes.
use core::{
    mem::{ManuallyDrop, replace},
    ops::Range,
};

use allocx_core::{
    Release, ReserveError,
    typed::{GrantPolicy, Prefix},
};

use crate::backend::{Backend, Detached, Root, Shape, TreeState};

/// A run replacement was rejected before modifying the tree or input slots.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RunEditError {
    /// Reversed or out-of-bounds physical ranks.
    InvalidRanks,
    /// Reversed bounds or incompatible physical routes for a key window.
    InvalidWindow,
    /// A local window replacement accepts no more than three incoming pairs.
    TooManySlots,
    /// A replacement slot was empty.
    MissingSlot,
    /// The keys were not strictly ordered, including at the two seams.
    KeyOrder,
    /// Could not reserve all output nodes and retired-value storage.
    Reserve(ReserveError),
}

impl RunEditError {
    pub(crate) const fn capacity_overflow() -> Self {
        Self::Reserve(ReserveError::CapacityOverflow)
    }
}

pub(crate) struct Run;

impl Run {
    pub(crate) fn replace<K: Ord, V, A: Release, B: Backend>(
        state: &mut TreeState<K, V, A, B>,
        old: Range<usize>,
        slots: &mut [Option<(K, V)>],
    ) -> Result<(), RunEditError> {
        let n = state.len();
        if old.end > n || old.start > old.end {
            return Err(RunEditError::InvalidRanks);
        }
        let m = old.len();
        if m == 0 && slots.is_empty() {
            return Ok(());
        }
        let count = (n - m)
            .checked_add(slots.len())
            .ok_or(RunEditError::Reserve(ReserveError::CapacityOverflow))?;
        let mut iter = B::iter(state.root());
        let mut previous = old
            .start
            .checked_sub(1)
            .and_then(|i| iter.nth(i))
            .map(|(k, _)| k);
        for slot in slots.iter() {
            let (key, _) = slot.as_ref().ok_or(RunEditError::MissingSlot)?;
            if previous.is_some_and(|last| last >= key) {
                return Err(RunEditError::KeyOrder);
            }
            previous = Some(key);
        }
        if old.end < n
            && let Some((next, _)) = iter.nth(m)
            && previous.is_some_and(|last| last >= next)
        {
            return Err(RunEditError::KeyOrder);
        }
        drop(iter);
        let (allocator, root) = state.rebuild();
        let mut retired = Prefix::try_with_grant(m, allocator, GrantPolicy::Exact)
            .map_err(RunEditError::Reserve)?;
        let shape = B::reserve(allocator, count).map_err(RunEditError::Reserve)?;

        // A sealed engine supplies these exact counts. No callback sees a detached map.
        let mut prev = B::detach(allocator, replace(root, Root::empty()), n);
        let mut prefix = old.start;
        let mut incoming = slots.iter_mut();
        *root = shape
            .fill(count, || {
                if prefix > 0 {
                    prefix -= 1;
                    return prev.take();
                }
                if let Some(slot) = incoming.next() {
                    return slot.take();
                }
                Self::retire(&mut prev, &mut retired, m);
                prev.take()
            })
            .expect("reserved shape and validated edit counts agree");
        // fill never calls next after the output is full, also for a zero-sized output.
        Self::retire(&mut prev, &mut retired, m);
        drop(prev);
        // ManuallyDrop ensures that a panic in a key does not call the paired destructor
        // while unwinding. The prefix owns the scratch allocation independently.
        while let Some((k, v)) = retired.pop() {
            drop(ManuallyDrop::into_inner(k));
            drop(ManuallyDrop::into_inner(v));
        }
        Ok(())
    }

    fn retire<K, V, A: Release>(
        prev: &mut impl Detached<K, V>,
        retired: &mut Prefix<(ManuallyDrop<K>, ManuallyDrop<V>), A>,
        m: usize,
    ) {
        while retired.len() < m {
            let (k, v) = prev.take().expect("validated physical extent");
            retired
                .try_push_reserved((ManuallyDrop::new(k), ManuallyDrop::new(v)))
                .ok()
                .expect("reserved all retired slots");
        }
    }
}
