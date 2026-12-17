use core::{
    mem::size_of_val,
    num::NonZeroUsize,
    ptr::NonNull,
    sync::atomic::{AtomicPtr, Ordering},
};

use allocx_core::{AllocRequest, BudgetCharge, BudgetHold, BudgetPort, Metadata};
use allocx_sync::Mutex;

use crate::{
    ConfigError,
    windows::{RegistrationError, Routing},
};

struct Record {
    // A Send pointer carrier, not the publication mechanism. Slots are
    // always protected by the mutex. Never dereference this old alias.
    ptr: AtomicPtr<u8>,
    request: AllocRequest,
    owner: usize,
    // Matching evidence, never an independent release capability.
    granted: usize,
}

/// One fixed-capacity bucket in the experimental address directory.
///
/// Use `[const { Bucket::<8>::new() }; 32]` for 32 independent locks
/// with 8 records each. A full bucket cannot borrow another's capacity.
/// Budget using the actual size of this type, including lock and padding.
pub struct Bucket<const K: usize> {
    slots: Mutex<[Option<Record>; K]>,
}

/// Exclusive directory backing for a dynamic-address sharded allocator.
/// Addresses select a bucket; a complete record is required to release.
/// Each operation takes one lock, scans at most K records per pass and
/// releases the lock before returning to the endpoint layer. It is **not**
/// wait-free. A full bucket returns `MetadataExhausted` even when other
/// buckets have room. No overflow chain or fallback storage exists.
pub struct OwnerTable<'a, const K: usize> {
    buckets: &'a mut [Bucket<K>],
    count: NonZeroUsize,
}

/// A caller-backed directory charging its entire bucket slice, including
/// unused slots, lock bytes, and padding. The binding, not insertion or
/// removal of a record, determines the lifetime of this metadata charge.
pub struct BudgetedOwnerTable<'a, const K: usize, P: BudgetPort<Metadata>> {
    inner: OwnerTable<'a, K>,
    port: &'a P,
}

impl<const K: usize> Bucket<K> {
    /// Creates an empty bucket without allocation.
    pub const fn new() -> Self {
        Self {
            slots: Mutex::new([const { None }; K]),
        }
    }
}

impl<const K: usize> Default for Bucket<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a, const K: usize> OwnerTable<'a, K> {
    pub(crate) fn bind(buckets: &'a mut [Bucket<K>]) -> Result<Self, ConfigError> {
        let count = NonZeroUsize::new(buckets.len()).ok_or(ConfigError::InvalidTable)?;
        if K == 0 || count.get().checked_mul(K).is_none() {
            return Err(ConfigError::InvalidTable);
        }
        for (index, bucket) in buckets.iter_mut().enumerate() {
            if bucket.slots.get_mut().iter().any(Option::is_some) {
                return Err(ConfigError::OccupiedBucket(index));
            }
        }
        Ok(Self { buckets, count })
    }

    #[inline]
    fn bucket(&self, ptr: NonNull<u8>) -> &Bucket<K> {
        // Mix high aligned-address bits before reducing by the immutable
        // bucket count. This is a distribution aid, not a security hash.
        let mut hash = ptr.addr().get() as u64;
        hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        hash = (hash ^ (hash >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        &self.buckets[(hash ^ (hash >> 31)) as usize % self.count]
    }
}

impl<const K: usize> Routing for OwnerTable<'_, K> {
    fn record_span(
        &self,
        owner: usize,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
    ) -> Result<(), RegistrationError> {
        let mut slots = self.bucket(ptr).slots.lock();
        let mut vacant = None;
        for slot in slots.iter_mut() {
            match slot {
                Some(record) if record.ptr.load(Ordering::Relaxed) == ptr.as_ptr() => {
                    // A duplicate takes precedence over a full bucket. Do
                    // not mutate the old record or release the suspect block.
                    return Err(RegistrationError::Duplicate);
                }
                None if vacant.is_none() => vacant = Some(slot),
                _ => {}
            }
        }
        let slot = vacant.ok_or(RegistrationError::Full)?;
        *slot = Some(Record {
            ptr: AtomicPtr::new(ptr.as_ptr()),
            request,
            owner,
            granted,
        });
        Ok(())
    }

    fn take_span(
        &self,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
        shard_count: usize,
    ) -> Option<usize> {
        let mut slots = self.bucket(ptr).slots.lock();
        for slot in slots.iter_mut() {
            if slot.as_ref().is_some_and(|entry| {
                entry.ptr.load(Ordering::Relaxed) == ptr.as_ptr()
                    && entry.request == request
                    && entry.granted == granted
                    && entry.owner < shard_count
            }) {
                return slot.take().map(|record| record.owner);
            }
        }
        None
    }
}

impl<'a, const K: usize, P: BudgetPort<Metadata>> BudgetedOwnerTable<'a, K, P> {
    pub(crate) fn bind(buckets: &'a mut [Bucket<K>], port: &'a P) -> Result<Self, ConfigError> {
        let charge = BudgetCharge::metadata(size_of_val(buckets));
        let pending = port.try_hold(charge).map_err(ConfigError::TableBudget)?;
        let inner = OwnerTable::bind(buckets)?;
        pending.commit(charge);
        Ok(Self { inner, port })
    }
}

impl<const K: usize, P: BudgetPort<Metadata>> Routing for BudgetedOwnerTable<'_, K, P> {
    #[inline]
    fn record_span(
        &self,
        owner: usize,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
    ) -> Result<(), RegistrationError> {
        self.inner.record_span(owner, ptr, request, granted)
    }

    #[inline]
    fn take_span(
        &self,
        ptr: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
        shard_count: usize,
    ) -> Option<usize> {
        self.inner.take_span(ptr, request, granted, shard_count)
    }
}

impl<const K: usize, P: BudgetPort<Metadata>> Drop for BudgetedOwnerTable<'_, K, P> {
    fn drop(&mut self) {
        let charge = BudgetCharge::metadata(size_of_val(self.inner.buckets));
        // SAFETY: This is the final access to the exclusive binding. No
        // records are cleared and no shard storage is claimed returned.
        // A table with stale records still fails the next bind.
        unsafe { self.port.release(charge) };
    }
}

#[cfg(test)]
mod tests {
    use core::{alloc::Layout, ptr::NonNull};

    use allocx_core::{AllocRequest, Metadata};
    use allocx_quota::{Book, BudgetLimits};

    use super::{Bucket, BudgetedOwnerTable, ConfigError, OwnerTable, RegistrationError, Routing};

    #[test]
    fn address_is_unique_but_removal_requires_the_complete_span() {
        let mut byte = 0u8;
        let p = NonNull::from(&mut byte);
        let request = AllocRequest::try_new(Layout::new::<u8>()).expect("byte");
        let mut buckets = [Bucket::<1>::new()];
        let map = OwnerTable::bind(&mut buckets).expect("empty");
        assert!(map.record_span(0, p, request, 1).is_ok());
        assert!(matches!(
            map.record_span(1, p, request, 2),
            Err(RegistrationError::Duplicate)
        ));
        assert_eq!(map.take_span(p, request, 2, 2), None);
        assert_eq!(map.take_span(p, request, 1, 2), Some(0));
        assert!(map.record_span(1, p, request, 2).is_ok());
        assert_eq!(map.take_span(p, request, 1, 2), None);
        assert_eq!(map.take_span(p, request, 2, 2), Some(1));
    }

    #[test]
    fn duplicate_is_not_full_and_mismatched_request_cannot_erase_a_record() {
        let mut byte = 0_u8;
        let p = NonNull::from(&mut byte);
        let request = AllocRequest::try_new(Layout::new::<u8>()).expect("byte");
        let other = AllocRequest::try_new(Layout::new::<u16>()).expect("word");
        let mut buckets = [Bucket::<1>::new()];
        {
            let map = OwnerTable::bind(&mut buckets).expect("empty");
            assert!(map.record_span(2, p, request, 1).is_ok());
            assert!(matches!(
                map.record_span(1, p, request, 1),
                Err(RegistrationError::Duplicate)
            ));
            assert_eq!(map.take_span(p, other, 2, 3), None);
            assert_eq!(map.take_span(p, request, 1, 2), None);
        }
        assert_eq!(
            OwnerTable::bind(&mut buckets).err(),
            Some(ConfigError::OccupiedBucket(0))
        );
        let book = Book::<1>::new(BudgetLimits::unlimited());
        let port = book.bind::<Metadata>().expect("table port");
        assert_eq!(
            BudgetedOwnerTable::bind(&mut buckets, &port).err(),
            Some(ConfigError::OccupiedBucket(0))
        );
        assert_eq!(book.snapshot().metadata().charged, 0);
        assert_eq!(book.snapshot().metadata().peak_held, 0);
        // The bind checks did not erase or rewrite the previous record.
        assert_eq!(
            buckets[0].slots.get_mut()[0]
                .as_ref()
                .map(|entry| entry.owner),
            Some(2)
        );
    }

    #[test]
    fn all_short_collision_histories_match_a_single_slot_model() {
        let mut bytes = [0_u8; 2];
        let pointers = bytes.each_mut().map(NonNull::from);
        let request = AllocRequest::try_new(Layout::new::<u8>()).expect("request");
        // Under the per-bucket lock each operation has one linearization
        // point. Enumerate every order of publish/take for two addresses.
        // Native tests separately exercise overlap outside the bucket.
        let depth = if cfg!(miri) { 3 } else { 7 };
        for mut history in 0..4_usize.pow(depth) {
            let mut buckets = [Bucket::<1>::new()];
            let map = OwnerTable::bind(&mut buckets).expect("map");
            let mut oracle = None;
            for step in 0..depth {
                let op = history % 4;
                history /= 4;
                let i = op % 2;
                let p = pointers[i];
                if op < 2 {
                    let outcome = map.record_span(step as usize, p, request, 1);
                    match oracle {
                        None => {
                            assert!(outcome.is_ok());
                            oracle = Some((i, step as usize));
                        }
                        Some((owner, _)) if owner == i => {
                            assert!(matches!(outcome, Err(RegistrationError::Duplicate)));
                        }
                        Some(_) => assert!(matches!(outcome, Err(RegistrationError::Full))),
                    }
                } else {
                    let expected = if oracle.is_some_and(|(id, _)| id == i) {
                        oracle.take().map(|(_, owner)| owner)
                    } else {
                        None
                    };
                    assert_eq!(map.take_span(p, request, 1, depth as usize), expected);
                }
            }
        }
    }
}
