#[cfg(test)]
use core::cell::Cell;

#[cfg(test)]
use std::thread_local;

use core::{
    alloc::Layout,
    mem::{ManuallyDrop, size_of, swap},
    ops::Range,
    ptr::read,
};

use allocx_core::{
    AllocRequest, Release, ReserveError,
    typed::{GrantPolicy, Prefix, ReservePolicy, Tail},
};

use crate::directory::{Directory, DirectoryPlan, Search};

pub(crate) struct Entry<K, V> {
    pub(crate) hash: u64,
    pub(crate) key: K,
    pub(crate) value: V,
}

pub(crate) struct Store<K, V, A: Release> {
    entries: Prefix<Entry<K, V>, A>,
    directory: Directory,
}

enum DirectoryAction {
    Keep,
    RebuildHere,
    Replace(DirectoryPlan),
}

struct Plan {
    directory: DirectoryAction,
    entries: Option<(usize, GrantPolicy)>,
}

struct Retain<'a, K, V, A: Release> {
    owner: &'a mut Store<K, V, A>,
    kept: usize,
    read: usize,
}

// This guard borrows the whole owner, not only its allocator. Borrows of
// the actual issuing handle end before trying to resize the prefix.
struct Pending<'a, K, V, A: Release> {
    owner: &'a mut Store<K, V, A>,
    directory: Directory,
}

impl<K, V, A: Release> Store<K, V, A> {
    pub(crate) fn new(allocator: A) -> Self {
        Self {
            entries: Prefix::new(allocator),
            directory: Directory::new(),
        }
    }

    pub(crate) const fn entries(&self) -> &Prefix<Entry<K, V>, A> {
        &self.entries
    }

    #[inline]
    pub(crate) fn records_mut(&mut self) -> &mut [Entry<K, V>] {
        self.entries.as_mut_slice()
    }

    pub(crate) const fn directory(&self) -> &Directory {
        &self.directory
    }

    pub(crate) fn swap_valid_ranks(&mut self, a: usize, b: usize, sa: usize, sb: usize) {
        self.records_mut().swap(a, b);
        self.directory.rewrite_rank(sa, b);
        self.directory.rewrite_rank(sb, a);
    }

    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        self.directory.limit().min(self.entries.usable_capacity())
    }

    fn plan(&self, required: usize, policy: ReservePolicy) -> Result<Plan, ReserveError> {
        let (directory, available) = if required > self.directory.clean_limit() {
            let next = DirectoryPlan::new(required)?;
            (DirectoryAction::Replace(next), next.limit())
        } else {
            let action = if required > self.directory.limit() {
                DirectoryAction::RebuildHere
            } else {
                DirectoryAction::Keep
            };
            (action, self.directory.clean_limit())
        };
        let entries = if required > self.entries.usable_capacity() {
            let width = size_of::<Entry<K, V>>();
            let target = policy
                .target::<Entry<K, V>>(required, self.entries.requested_capacity())?
                .min(available);
            let maximum = ((isize::MAX as usize) / width).min(available) * width;
            let grant = match policy.grant() {
                GrantPolicy::Exact => GrantPolicy::Exact,
                GrantPolicy::AllowExcess => GrantPolicy::Bounded { max_bytes: maximum },
                GrantPolicy::Bounded { max_bytes } => GrantPolicy::Bounded {
                    max_bytes: max_bytes.min(maximum),
                },
            };
            // Check even the caller-provided ceiling before allocating the first side.
            let overflow = ReserveError::CapacityOverflow;
            let layout = Layout::array::<Entry<K, V>>(target).map_err(|_| overflow)?;
            let request = AllocRequest::try_new(layout).map_err(|_| overflow)?;
            grant.goal(request)?;
            Some((target, grant))
        } else {
            None
        };
        Ok(Plan { directory, entries })
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn try_grow(
        &mut self,
        required: usize,
        policy: ReservePolicy,
        append: Option<(u64, Option<usize>)>,
    ) -> Result<Option<usize>, ReserveError> {
        let plan = self.plan(required, policy)?;
        self.commit(plan, append)
    }

    pub(crate) fn try_shrink_to(&mut self, floor: usize) -> Result<(), ReserveError> {
        let goal = floor.max(self.entries.len());
        if goal == 0 {
            self.entries.try_set_capacity(0)?;
            self.retire_directory();
            return Ok(());
        }
        let current = self.directory.clean_limit();
        let mut directory = DirectoryAction::Keep;
        if goal <= current {
            let next = DirectoryPlan::new(goal)?;
            if next.limit() < current {
                directory = DirectoryAction::Replace(next);
            } else if self.directory.deleted() != 0 {
                directory = DirectoryAction::RebuildHere;
            }
        }
        // A partial last slot is not capacity, but exact shrink may relinquish it.
        let entries = if goal < self.entries.usable_capacity()
            || (goal == self.entries.usable_capacity()
                && self.entries.granted_bytes() != goal * size_of::<Entry<K, V>>())
        {
            Some((goal, GrantPolicy::Exact))
        } else {
            None
        };
        self.commit(Plan { directory, entries }, None)?;
        Ok(())
    }

    fn commit(
        &mut self,
        plan: Plan,
        append: Option<(u64, Option<usize>)>,
    ) -> Result<Option<usize>, ReserveError> {
        if let DirectoryAction::Replace(next) = plan.directory {
            let mut pending = Pending {
                owner: self,
                directory: Directory::new(),
            };
            pending
                .directory
                .allocate(pending.owner.entries.allocator(), next)?;
            pending.owner.renew(plan.entries)?;
            // No borrowed entry slices survive renewal, even if the address was unchanged.
            // All following placements use cached integers, cannot call user code, and
            // fit because the clean geometry was checked against the entire live prefix.
            refill(&mut pending.directory, pending.owner.entries.as_slice());
            let slot = append.map(|(hash, _)| pending.directory.fresh_vacancy(hash));
            pending.publish();
            return Ok(slot);
        }
        self.renew(plan.entries)?;
        if let DirectoryAction::RebuildHere = plan.directory {
            self.compact_tombstones();
            return Ok(append.map(|(hash, _)| self.directory.fresh_vacancy(hash)));
        }
        Ok(append.and_then(|(_, hint)| hint))
    }

    fn renew(&mut self, entries: Option<(usize, GrantPolicy)>) -> Result<(), ReserveError> {
        if let Some((capacity, grant)) = entries {
            self.entries.try_set_capacity_with(capacity, grant)?;
        }
        Ok(())
    }

    pub(crate) fn compact_tombstones(&mut self) -> usize {
        let deleted = self.directory.deleted();
        if deleted != 0 {
            self.directory.reset();
            refill(&mut self.directory, self.entries.as_slice());
        }
        deleted
    }

    #[inline]
    pub(crate) fn append(&mut self, slot: usize, entry: Entry<K, V>) -> usize {
        let rank = self.entries.len();
        let hash = entry.hash;
        // The slow path prepared both stores and the fast path checked the
        // combined capacity. No user's Hash, Eq, Drop or allocator runs here.
        if self.entries.try_push_reserved(entry).is_err() {
            unreachable_capacity();
        }
        self.directory.place(slot, rank, hash);
        rank
    }

    pub(crate) fn slot_at(&self, rank: usize) -> Option<usize> {
        let entry = self.entries.as_slice().get(rank)?;
        if let Search::Hit { slot, .. } = self.directory.search::<false>(entry.hash, |i| i == rank)
        {
            return Some(slot);
        }
        // Stored hash/rank remain stable even if the user's key changes
        // through interior mutability. No user equality is queried here.
        debug_assert!(false, "live prefix must have a directory rank");
        None
    }

    pub(crate) fn remove<const SHIFT: bool>(&mut self, slot: usize, rank: usize) -> (K, V) {
        let last = self.entries.len() - 1;
        let mut last_slot = None;
        if !SHIFT && rank != last {
            last_slot = self.slot_at(last);
            assert!(last_slot.is_some(), "last live rank");
        }
        self.directory.erase(slot);
        let entry = if SHIFT && rank == last {
            // The last position already has its final rank. Do not issue an
            // overlapping copy of an empty suffix in the dense entry prefix.
            self.entries.pop()
        } else if SHIFT {
            if last - rank > 10
                || self.directory.slots() < 128
                || !self.directory.patch_suffix(
                    rank + 1,
                    self.entries.as_slice()[rank + 1..].iter().map(|e| e.hash),
                )
            {
                self.directory.decrement_after(rank);
            }
            self.entries.remove(rank)
        } else {
            if let Some(moved) = last_slot {
                self.directory.rewrite_rank(moved, rank);
            }
            self.entries.swap_remove(rank)
        }
        .expect("located live rank");
        if last == 0 {
            self.directory.reset();
        }
        (entry.key, entry.value)
    }

    pub(crate) fn clear(&mut self) {
        if self.entries.is_empty() && self.directory.deleted() == 0 {
            return;
        }
        self.directory.reset();
        // Detach every initialized entry before any user Drop. On unwind
        // the visible owner is already empty; no rank refers to the tail.
        drop(self.entries.take_tail(0));
    }

    pub(crate) fn drain_range(&mut self, range: Range<usize>) -> Tail<'_, Entry<K, V>, A> {
        let len = self.entries.len();
        assert!(
            range.start <= range.end && range.end <= len,
            "range outside IndexMap"
        );
        let removed = range.end - range.start;
        if removed != 0 {
            self.records_mut()[range.start..].rotate_left(removed);
            self.directory.reset();
            refill(
                &mut self.directory,
                &self.entries.as_slice()[..len - removed],
            );
        }
        self.entries
            .take_tail(len - removed)
            .expect("checked suffix")
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        let mut guard = Retain {
            owner: self,
            kept: 0,
            read: 0,
        };
        let len = guard.owner.entries.len();
        while guard.read < len {
            let entries = guard.owner.records_mut();
            let current = &mut entries[guard.read];
            if keep(&current.key, &mut current.value) {
                if guard.read != guard.kept {
                    entries.swap(guard.read, guard.kept);
                }
                guard.kept += 1;
            }
            guard.read += 1;
        }
    }

    pub(crate) fn into_entries(mut self) -> Prefix<Entry<K, V>, A> {
        self.retire_directory();
        let owner = ManuallyDrop::new(self);
        // Exhaustive destructuring forces any new field to define its ownership
        // transfer. Even the retired directory runs its own field destructors.
        let Self { entries, directory } = &*owner;
        // SAFETY: Store's destructor is disabled and the two disjoint fields are
        // each moved exactly once. The directory has already returned its ticket.
        let (prefix, _retired) = unsafe { (read(entries), read(directory)) };
        prefix
    }

    fn retire_directory(&mut self) {
        // SAFETY: This owner's stable endpoint issued the sole current
        // record. No views or competing accesses survive this borrow.
        unsafe { self.directory.retire(self.entries.allocator()) };
    }
}

impl<K, V, A: Release> Drop for Store<K, V, A> {
    fn drop(&mut self) {
        self.retire_directory();
    }
}

impl<K, V, A: Release> Pending<'_, K, V, A> {
    fn publish(mut self) {
        swap(&mut self.owner.directory, &mut self.directory);
        // The old directory now belongs solely to this guard.
    }
}

impl<K, V, A: Release> Drop for Pending<'_, K, V, A> {
    fn drop(&mut self) {
        // SAFETY: Pending's ticket (if present) was either prepared under
        // this same issuer or swapped from its published owner's directory.
        unsafe { self.directory.retire(self.owner.entries.allocator()) };
    }
}

impl<K, V, A: Release> Drop for Retain<'_, K, V, A> {
    fn drop(&mut self) {
        if self.read != self.kept {
            // [kept | rejected | not visited]. The current callback's element
            // is still unvisited on unwind. Restore order and the directory
            // before running any destructor in the detached tail.
            drop(self.owner.drain_range(self.kept..self.read));
        }
    }
}

#[cfg(test)]
thread_local! {
    static REFILLED: Cell<usize> = const { Cell::new(0) };
}

fn refill<K, V>(directory: &mut Directory, entries: &[Entry<K, V>]) {
    #[cfg(test)]
    REFILLED.update(|total| total + entries.len());
    for (rank, entry) in entries.iter().enumerate() {
        let slot = directory.fresh_vacancy(entry.hash);
        directory.place_fresh(slot, rank, entry.hash);
    }
}

#[cold]
fn unreachable_capacity() -> ! {
    panic!("IndexMap reserved capacity invariant")
}

#[cfg(test)]
mod tests {
    use allocx_bench::HostSystem;
    use allocx_testkit::FaultInjectingAllocator;
    use core::{hash::BuildHasherDefault, num::NonZeroUsize};
    use std::hash::DefaultHasher;

    use crate::{IndexMap, store::REFILLED};

    #[test]
    fn candidate_directory_is_not_refilled_until_entry_renewal_succeeds() {
        let injector = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(4));
        let mut map = IndexMap::try_with_capacity_and_hasher_in(
            14,
            BuildHasherDefault::<DefaultHasher>::default(),
            &injector,
        )
        .expect("fixture capacity");
        for key in 0_u32..14 {
            map.try_insert(key, key + 1).expect("fixture capacity");
        }
        REFILLED.set(0);
        let stats = map.storage_stats();
        assert!(map.try_reserve(1).is_err());
        assert_eq!(REFILLED.get(), 0);
        assert_eq!(map.storage_stats(), stats);
        assert_eq!(injector.requests_seen(), 4);
        map.try_reserve(1).expect("fixture capacity");
        assert_eq!(REFILLED.get(), 14);
    }
}
