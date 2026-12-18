use core::{
    alloc::Layout,
    mem::{ManuallyDrop, size_of, swap},
    ptr::read,
};

use allocx_core::{
    AllocRequest, Release, ReserveError,
    typed::{GrantPolicy, Prefix, ReservePolicy},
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

struct Plan {
    directory: Option<DirectoryPlan>,
    entries: Option<(usize, GrantPolicy)>,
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
        let directory = if required > self.directory.limit() {
            Some(DirectoryPlan::new(required, self.directory.slots())?)
        } else {
            None
        };
        let available = directory
            .as_ref()
            .map_or_else(|| self.directory.limit(), DirectoryPlan::limit);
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
        append: Option<u64>,
    ) -> Result<Option<usize>, ReserveError> {
        let plan = self.plan(required, policy)?;
        let mut pending = Pending {
            owner: self,
            directory: Directory::new(),
        };
        let target = if let Some(directory) = plan.directory {
            pending.prepare(directory)?;
            append.map(|hash| pending.directory.fresh_vacancy(hash))
        } else {
            append.map(
                |hash| match pending.owner.directory.search::<true>(hash, |_| false) {
                    Search::Miss(Some(slot)) => slot,
                    _ => unreachable_capacity(),
                },
            )
        };
        // This is the last fallible action. On failure or a pre-commit
        // unwind, Pending returns only the candidate directory.
        if let Some((capacity, grant)) = plan.entries {
            pending
                .owner
                .entries
                .try_set_capacity_with(capacity, grant)?;
        }
        if plan.directory.is_some() {
            pending.publish();
        }
        Ok(target)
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
        let entry = if SHIFT {
            if rank != last {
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
        self.directory.reset();
        // Detach every initialized entry before any user Drop. On unwind
        // the visible owner is already empty; no rank refers to the tail.
        drop(self.entries.take_tail(0));
    }

    pub(crate) fn into_entries(mut self) -> Prefix<Entry<K, V>, A> {
        self.retire_directory();
        let owner = ManuallyDrop::new(self);
        // SAFETY: The only other field has no outstanding storage. Transfer
        // the entire typed owner and its endpoint once, without calling Drop.
        unsafe { read(&owner.entries) }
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
    fn prepare(&mut self, plan: DirectoryPlan) -> Result<(), ReserveError> {
        self.directory
            .allocate(self.owner.entries.allocator(), plan)?;
        for (rank, entry) in self.owner.entries.as_slice().iter().enumerate() {
            let slot = self.directory.fresh_vacancy(entry.hash);
            self.directory.place(slot, rank, entry.hash);
        }
        Ok(())
    }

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

#[cold]
fn unreachable_capacity() -> ! {
    panic!("IndexMap reserved capacity invariant")
}
