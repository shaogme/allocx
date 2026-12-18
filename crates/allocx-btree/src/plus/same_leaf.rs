use core::mem::{ManuallyDrop, align_of, needs_drop, size_of};

use allocx_core::{
    Release,
    typed::{GrantPolicy, Prefix},
};

use crate::{plus::node::LeafPtr, run::RunEditError};

type Retired<K, V> = (ManuallyDrop<K>, ManuallyDrop<V>);

const INLINE_ITEMS: usize = 3;
const INLINE_BYTES: usize = 1024;
const INLINE_ALIGNMENT: usize = 64;

pub(super) struct SameLeaf<K, V> {
    leaf: LeafPtr<K, V>,
    first: usize,
    removed: usize,
}

impl<K, V> SameLeaf<K, V> {
    pub(super) const fn new(leaf: LeafPtr<K, V>, first: usize, removed: usize) -> Self {
        Self {
            leaf,
            first,
            removed,
        }
    }

    pub(super) fn commit<A: Release>(
        self,
        allocator: &A,
        len: &mut usize,
        new_len: usize,
        slots: &mut [Option<(K, V)>],
    ) -> Result<(), RunEditError> {
        if !needs_drop::<K>() && !needs_drop::<V>() {
            self.write(slots, |_| {});
            *len = new_len;
        } else if Self::inline_fits() && self.removed <= INLINE_ITEMS {
            self.commit_inline(len, new_len, slots);
        } else {
            let mut retired = Prefix::try_with_grant(self.removed, allocator, GrantPolicy::Exact)
                .map_err(RunEditError::Reserve)?;
            self.write(slots, |pair| {
                let result = retired.try_push_reserved(pair);
                debug_assert!(result.is_ok(), "reserved all retired pairs");
            });
            *len = new_len;
            while let Some(pair) = retired.pop() {
                Self::dispose(pair);
            }
        }
        Ok(())
    }

    const fn inline_fits() -> bool {
        size_of::<Option<Retired<K, V>>>() <= INLINE_BYTES / INLINE_ITEMS
            && align_of::<Option<Retired<K, V>>>() <= INLINE_ALIGNMENT
    }

    // Keep generic large values out of this helper's fixed-count stack array.
    #[inline(never)]
    fn commit_inline(self, len: &mut usize, new_len: usize, slots: &mut [Option<(K, V)>]) {
        let mut retired = [const { None }; INLINE_ITEMS];
        let mut n = 0;
        self.write(slots, |pair| {
            retired[n] = Some(pair);
            n += 1;
        });
        *len = new_len;
        for pair in retired.into_iter().flatten() {
            Self::dispose(pair);
        }
    }

    pub(super) fn dispose(pair: Retired<K, V>) {
        // Never start the other user destructor while unwinding. The tuple
        // and any remaining retired slots have no automatic user destructors.
        drop(ManuallyDrop::into_inner(pair.0));
        drop(ManuallyDrop::into_inner(pair.1));
    }

    pub(super) fn retire((key, value): (K, V)) -> Retired<K, V> {
        (ManuallyDrop::new(key), ManuallyDrop::new(value))
    }

    fn write(self, slots: &mut [Option<(K, V)>], mut retire: impl FnMut(Retired<K, V>)) {
        if self.removed == 1 && slots.len() == 1 {
            let (key, value) = slots[0].take().expect("validated replacement");
            // SAFETY: first is a live logical slot under exclusive access.
            // The directory/bitmap stay in place for a one-to-one replacement.
            let old = unsafe {
                (
                    self.leaf.key_pointer(self.first).replace(key),
                    self.leaf.value_pointer(self.first).replace(value),
                )
            };
            retire(Self::retire(old));
            return;
        }
        for _ in 0..self.removed {
            // SAFETY: Closing the gap leaves the next retired entry at first.
            let pair = unsafe { self.leaf.remove_entry(self.first) };
            retire(Self::retire(pair));
        }
        for (i, slot) in slots.iter_mut().enumerate() {
            let (key, value) = slot.take().expect("validated replacement");
            // SAFETY: After removing the old window this insertion fits the
            // prevalidated final count. The first key address never changes.
            unsafe { self.leaf.insert_entry(self.first + i, key, value) };
        }
    }
}
