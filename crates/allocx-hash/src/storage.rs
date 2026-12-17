use core::{
    hash::{BuildHasher, Hash},
    marker::PhantomData,
    mem::{MaybeUninit, needs_drop, replace, take},
    ptr::NonNull,
    slice::{from_raw_parts, from_raw_parts_mut},
};

use allocx_core::{
    AllocRequest, BlockGuard, BudgetCharge, BudgetError, BudgetHold, BudgetPort, BuildInError,
    Rebuild, Release, ReserveError,
};

use crate::{
    backend::{Backend, BatchSlot, Cursor, DuplicateHit, Geometry, Hit, Query, Search},
    plan::{IndexPlan, Plan, Slot},
    swiss::Groups,
};

#[cfg(feature = "diagnostics")]
use crate::backend::Diagnostics;

#[cfg(any(feature = "inspect-ext", feature = "diagnostics"))]
use crate::backend::Probe;

#[cfg(feature = "diagnostic-events")]
use allocx_core::EventCount;

#[cfg(feature = "inspect-ext")]
use crate::LookupSamples;
#[cfg(feature = "inspect-ext")]
use allocx_core::{InspectNodeIndex, InspectOutput};

#[cfg(feature = "tpht-chained")]
use crate::tpht::Chains;

// All three pointers refer to disjoint regions of one exact allocation.
// Empty tables have no block. Only the metadata is initialized wholesale.
struct Raw<K, V> {
    keys: NonNull<K>,
    values: NonNull<V>,
    metadata: NonNull<u8>,
    geometry: Geometry,
    request: Option<AllocRequest>,
    len: usize,
    debris: usize,
    #[cfg(all(feature = "tpht-chained", feature = "diagnostics"))]
    spill_placements: usize,
}

pub(crate) struct View<'a, K, V> {
    raw: &'a Raw<K, V>,
}

pub(crate) struct ViewMut<'a, K, V> {
    raw: &'a mut Raw<K, V>,
}

struct ReleaseGuard<'a, A: Release, P: BudgetPort<Rebuild>> {
    alloc: &'a A,
    budget: &'a P,
    geometry: Geometry,
    base: NonNull<u8>,
    request: Option<AllocRequest>,
}

pub(crate) struct Table<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> {
    raw: Raw<K, V>,
    alloc: A,
    budget: P,
    backend: PhantomData<B>,
    #[cfg(feature = "diagnostic-events")]
    events: [EventCount; 3],
}

// SAFETY: Owned values, block, allocator and budget port move together.
// Neither representation has any address-dependent links or shared mutable state.
unsafe impl<
    K: Send,
    V: Send,
    A: Release + Send,
    B: Backend<K> + Send,
    P: BudgetPort<Rebuild> + Send,
> Send for Table<K, V, A, B, P>
{
}

// SAFETY: Shared operations only read metadata and project shared references;
// the allocator and port are themselves shareable.
unsafe impl<
    K: Sync,
    V: Sync,
    A: Release + Sync,
    B: Backend<K> + Sync,
    P: BudgetPort<Rebuild> + Sync,
> Sync for Table<K, V, A, B, P>
{
}

impl<A: Release, P: BudgetPort<Rebuild>> Drop for ReleaseGuard<'_, A, P> {
    fn drop(&mut self) {
        if let Some(request) = self.request.take() {
            // SAFETY: The guard holds the exact detached block. All payload access
            // ended before this point, including when an element destructor panicked.
            unsafe {
                self.alloc.release(self.base, request);
            }
            // Only published blocks reach this guard. Their geometry passed
            // Plan::new; trailing alignment is not part of the control area.
            if let Ok(bytes) = self.geometry.meta_len() {
                // SAFETY: The exact block backing this charge was just returned.
                unsafe { self.budget.release(BudgetCharge::metadata(bytes)) };
            } else {
                self.budget.corrupt();
            }
        }
    }
}

impl<K, V> Default for Raw<K, V> {
    fn default() -> Self {
        Self {
            keys: NonNull::dangling(),
            values: NonNull::dangling(),
            metadata: NonNull::dangling(),
            geometry: Geometry::default(),
            request: None,
            len: 0,
            debris: 0,
            #[cfg(all(feature = "tpht-chained", feature = "diagnostics"))]
            spill_placements: 0,
        }
    }
}

impl<K, V> Raw<K, V> {
    // SAFETY contract for the caller: plan is for these K/V and this guard,
    // which must outlive every access unless disarmed into an owning Table.
    unsafe fn init<A: Release>(plan: Plan, guard: &BlockGuard<'_, A>) -> Self {
        let base = guard.pointer();
        let mut raw = Self {
            keys: base.cast(),
            // SAFETY: The checked layout offsets locate aligned non-overlapping arrays.
            values: unsafe { base.add(plan.values()) }.cast(),
            // SAFETY: Nonempty metadata follows both possibly zero-sized arrays.
            metadata: unsafe { base.add(plan.metadata()) },
            geometry: plan.geometry(),
            request: Some(plan.request()),
            len: 0,
            debris: 0,
            #[cfg(all(feature = "tpht-chained", feature = "diagnostics"))]
            spill_placements: 0,
        };
        let n = plan.request().layout().size() - plan.metadata();
        // SAFETY: Initialize metadata and trailing alignment padding before forming slices.
        unsafe {
            raw.metadata.as_ptr().write_bytes(0, n);
        }
        raw.reset();
        raw
    }

    #[inline]
    fn meta_len(&self) -> usize {
        #[cfg(feature = "tpht-chained")]
        if self.geometry.heads() != 0 {
            return self.request.map_or(0, |r| {
                r.layout().size() - (self.metadata.addr().get() - self.keys.addr().get())
            });
        }
        // Swiss has exactly one control byte per slot. Even when the
        // request has alignment padding, that suffix is not searchable.
        self.geometry.slots()
    }

    fn meta(&self) -> &[u8] {
        // SAFETY: init writes the whole suffix. Empty tables use an aligned dangling pointer.
        unsafe { from_raw_parts(self.metadata.as_ptr(), self.meta_len()) }
    }

    fn meta_mut(&mut self) -> &mut [u8] {
        // SAFETY: Only the exclusive table owner can mutate this initialized suffix.
        unsafe { from_raw_parts_mut(self.metadata.as_ptr(), self.meta_len()) }
    }

    fn reset(&mut self) {
        self.len = 0;
        self.debris = 0;
        #[cfg(all(feature = "tpht-chained", feature = "diagnostics"))]
        {
            self.spill_placements = 0;
        }
        let g = self.geometry;
        #[cfg(feature = "tpht-chained")]
        if g.heads() != 0 {
            return Chains::reset(self.meta_mut(), g);
        }
        Groups::reset(&mut self.meta_mut()[..g.slots()]);
    }

    fn live(&self, i: usize) -> bool {
        #[cfg(feature = "tpht-chained")]
        if self.geometry.heads() != 0 {
            return Chains::live(self.meta(), self.geometry, i);
        }
        Groups::live(self.meta(), i)
    }

    // Construct both bounded walks before the first ownership transfer.
    // The commit walk uses slice iterators rather than rechecking indices.
    fn live_indices(&self) -> impl Iterator<Item = usize> + Clone + '_ {
        let g = self.geometry;
        let meta = self.meta();
        let ctrl = &meta[..g.slots()];
        #[cfg(feature = "tpht-chained")]
        let ctrl = if g.heads() == 0 { ctrl } else { &[] };
        let occupied = Groups::live_indices(ctrl);
        #[cfg(feature = "tpht-chained")]
        let occupied = occupied.chain(
            Chains::occupancy(meta, g)
                .enumerate()
                .filter_map(|(i, b)| b.then_some(i)),
        );
        occupied
    }

    #[inline]
    fn lookup(&self, hash: u64, eq: Query<'_, impl FnMut(usize) -> bool>) -> Option<Hit> {
        if self.geometry.slots() == 0 {
            return None;
        }
        #[cfg(feature = "tpht-chained")]
        if self.geometry.heads() != 0 {
            return match Chains::find(self.meta(), self.geometry, hash, self.debris != 0, eq) {
                Search::Occupied(hit) => Some(hit),
                Search::Vacant(_) => None,
            };
        }
        Groups::lookup(&self.meta()[..self.geometry.slots()], hash, eq)
    }

    #[inline]
    fn search(&self, hash: u64, eq: impl FnMut(usize) -> bool) -> Search {
        if self.geometry.slots() == 0 {
            return Search::Vacant(0);
        }
        let query = Query::new(eq, None);
        #[cfg(feature = "tpht-chained")]
        if self.geometry.heads() != 0 {
            return Chains::find(self.meta(), self.geometry, hash, self.debris != 0, query);
        }
        Groups::find(&self.meta()[..self.geometry.slots()], hash, query)
    }

    fn vacancy(&self, hash: u64) -> usize {
        #[cfg(feature = "tpht-chained")]
        if self.geometry.heads() != 0 {
            return match self.search(hash, |_| false) {
                Search::Vacant(token) => token,
                Search::Occupied(_) => panic!("unconditional vacancy search matched"),
            };
        }
        debug_assert_eq!(self.debris, 0);
        Groups::fresh_vacancy(&self.meta()[..self.geometry.slots()], hash)
    }

    fn reuses(&self, token: usize) -> bool {
        if self.geometry.slots() == 0 {
            return false;
        }
        #[cfg(feature = "tpht-chained")]
        if self.geometry.heads() != 0 {
            return false;
        }
        Groups::reuses(self.meta(), token)
    }

    // Metadata is private while planning. No callback or payload read is
    // permitted between claiming a slot and initializing its contents.
    fn claim(&mut self, hash: u64, token: usize) -> usize {
        let mut debris = self.debris;
        #[cfg(feature = "tpht-chained")]
        let g = self.geometry;
        #[cfg(feature = "tpht-chained")]
        if g.heads() != 0 {
            let slot = Chains::place(self.meta_mut(), g, hash, token, &mut debris);
            #[cfg(feature = "diagnostics")]
            if debris > self.debris {
                self.spill_placements = self.spill_placements.saturating_add(1);
            }
            self.debris = debris;
            self.len += 1;
            return slot;
        }
        Groups::place(self.meta_mut(), token, hash, &mut debris);
        self.debris = debris;
        self.len += 1;
        token
    }

    // Caller holds a fresh vacancy in this exact, unchanged table and
    // has verified capacity. No callback separates claim from publication.
    #[inline]
    unsafe fn insert_at(&mut self, hash: u64, token: usize, pair: (K, V)) -> usize {
        let slot = self.claim(hash, token);
        // SAFETY: The vacancy was claimed for this pair but not yet written.
        unsafe { self.write(slot, pair) };
        slot
    }

    fn erase(&mut self, hit: Hit) -> usize {
        let mut debris = self.debris;
        #[cfg(feature = "tpht-chained")]
        let g = self.geometry;
        #[cfg(feature = "tpht-chained")]
        if g.heads() != 0 {
            let tail = Chains::erase(self.meta_mut(), g, hit, &mut debris);
            self.debris = debris;
            self.len -= 1;
            return tail;
        }
        Groups::erase(self.meta_mut(), hit.slot, &mut debris);
        self.debris = debris;
        self.len -= 1;
        hit.slot
    }

    // Consuming iteration needs only physical occupancy, never probe links.
    fn retire(&mut self, i: usize) {
        self.len -= 1;
        #[cfg(feature = "tpht-chained")]
        let g = self.geometry;
        #[cfg(feature = "tpht-chained")]
        if g.heads() != 0 {
            return Chains::mark_dead(self.meta_mut(), g, i);
        }
        Groups::reset(&mut self.meta_mut()[i..=i]);
    }

    unsafe fn write(&self, slot: usize, pair: (K, V)) {
        // SAFETY: Caller provides a reserved, unwritten slot in both regions.
        unsafe {
            self.keys.as_ptr().add(slot).write(pair.0);
            self.values.as_ptr().add(slot).write(pair.1);
        }
    }

    unsafe fn read(&self, slot: usize) -> (K, V) {
        // SAFETY: Caller owns both initialized fields and retires them exactly once.
        unsafe {
            (
                self.keys.as_ptr().add(slot).read(),
                self.values.as_ptr().add(slot).read(),
            )
        }
    }

    fn check_live(&self, i: usize) {
        assert!(i < self.geometry.slots() && self.live(i));
    }

    fn pair(&self, i: usize) -> (&K, &V) {
        self.check_live(i);
        // SAFETY: Only published tables use pair; occupancy tracks initialization.
        unsafe { (&*self.keys.as_ptr().add(i), &*self.values.as_ptr().add(i)) }
    }

    fn pair_mut(&mut self, i: usize) -> (&K, &mut V) {
        self.check_live(i);
        // SAFETY: Published live slot, exclusive access, disjoint K and V.
        unsafe {
            (
                &*self.keys.as_ptr().add(i),
                &mut *self.values.as_ptr().add(i),
            )
        }
    }

    // Caller provides a distinct, unpublished empty table and a separate
    // scratch allocation for exactly self.len entries of I.
    unsafe fn transfer<I: Slot>(
        &self,
        next: &mut Self,
        slots: *mut I,
        builder: &impl BuildHasher,
    ) -> Result<(), ReserveError>
    where
        K: Hash,
    {
        // SAFETY: The guard owns this aligned scratch array exclusively.
        let records = unsafe { from_raw_parts_mut(slots.cast::<MaybeUninit<I>>(), self.len) };
        let mut remaining = records.iter_mut();
        let sources = self.live_indices();
        for i in sources.clone() {
            let record = remaining.next().ok_or(ReserveError::CapacityOverflow)?;
            let hash = builder.hash_one(self.pair(i).0);
            let j = if next.geometry.grouped() {
                Groups::plan_slot(next.meta_mut(), hash)
            } else {
                next.claim(hash, next.vacancy(hash))
            };
            record.write(I::try_from(j).map_err(|_| ReserveError::CapacityOverflow)?);
        }
        if !remaining.as_slice().is_empty() {
            return Err(ReserveError::CapacityOverflow);
        }
        // Swiss only stamped control bytes; no count or debris updates
        // were needed per slot. Chained already counted each placement.
        next.len = self.len;
        // The same bounded walk sees unchanged metadata. No more callbacks,
        // allocation, indexing assertions or fallible conversions after this point.
        for (i, record) in sources.zip(records) {
            // SAFETY: All records were initialized above. Each claim returned
            // a distinct in-bounds slot; widening recovers that exact slot.
            // Source occupancy will be retired wholesale, not dropped.
            unsafe { next.write(record.assume_init().widen(), self.read(i)) };
        }
        Ok(())
    }

    // Caller must hold a detached block from this exact domain, and must
    // not use the block after the guard releases it.
    unsafe fn guard<'a, A: Release, P: BudgetPort<Rebuild>>(
        &self,
        alloc: &'a A,
        budget: &'a P,
    ) -> ReleaseGuard<'a, A, P> {
        ReleaseGuard {
            alloc,
            budget,
            geometry: self.geometry,
            base: self.keys.cast(),
            request: self.request,
        }
    }
}

impl<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> Table<K, V, A, B, P> {
    pub(crate) fn empty(alloc: A, budget: P) -> Self {
        Self {
            raw: Raw::default(),
            alloc,
            budget,
            backend: PhantomData,
            #[cfg(feature = "diagnostic-events")]
            events: [EventCount::ZERO; 3],
        }
    }

    pub(crate) fn with_capacity(
        n: usize,
        alloc: A,
        budget: P,
    ) -> Result<Self, BuildInError<(A, P)>> {
        if n == 0 {
            return Ok(Self::empty(alloc, budget));
        }
        let raw = match Self::allocate(n, &alloc, &budget) {
            Ok(raw) => raw,
            Err(error) => return Err(BuildInError::new(error, (alloc, budget))),
        };
        Ok(Self {
            raw,
            alloc,
            budget,
            backend: PhantomData,
            #[cfg(feature = "diagnostic-events")]
            events: [EventCount::ZERO; 3],
        })
    }

    fn allocate(n: usize, alloc: &A, budget: &P) -> Result<Raw<K, V>, ReserveError> {
        let plan = Plan::new::<K, V, B>(n)?;
        let metadata = BudgetCharge::metadata(plan.geometry().meta_len()?);
        let pending = budget
            .try_hold(metadata)
            .map_err(|e| ReserveError::Alloc(e.alloc_error()))?;
        let guard = BlockGuard::try_new(alloc, plan.request()).map_err(ReserveError::Alloc)?;
        // SAFETY: Plan computed for K/V and handed over with its own allocation.
        let raw = unsafe { Raw::init(plan, &guard) };
        guard.into_raw_parts();
        pending.commit(metadata);
        Ok(raw)
    }

    pub(crate) fn allocator(&self) -> &A {
        &self.alloc
    }

    pub(crate) fn len(&self) -> usize {
        self.raw.len
    }

    pub(crate) fn capacity(&self) -> usize {
        self.raw.geometry.limit::<K, B>(self.raw.debris)
    }

    pub(crate) fn pair(&self, index: usize) -> (&K, &V) {
        self.raw.pair(index)
    }

    pub(crate) fn pair_mut(&mut self, index: usize) -> (&K, &mut V) {
        self.raw.pair_mut(index)
    }

    pub(crate) fn disjoint_values_mut<const N: usize>(
        &mut self,
        slots: [BatchSlot; N],
    ) -> Result<[Option<&mut V>; N], DuplicateHit> {
        BatchSlot::validate(&slots, |i| self.raw.check_live(i))?;

        // SAFETY: All hits are in bounds, initialized and pairwise distinct by
        // physical slot, independent of user equality or hashing. ZST slots may
        // share an aligned address but no bytes. The exclusive table borrow
        // keeps storage fixed; only these individual values are projected from
        // one base pointer, with no subsequent callback or whole-pool reborrow.
        let values = self.raw.values.as_ptr();
        Ok(slots.map(|slot| slot.index().map(|i| unsafe { &mut *values.add(i) })))
    }

    #[inline]
    pub(crate) fn lookup(&self, hash: u64, mut eq: impl FnMut(&K) -> bool) -> Option<Hit> {
        let matches = |slot| {
            if B::SLACK == 0 {
                // SAFETY: Groups::lookup visits exact tag matches in complete
                // groups of this published Swiss table. Each matching byte is
                // in bounds and live, independently of hash or key equality.
                // The shared table borrow prevents removal and reallocation.
                eq(unsafe { self.view().live_pair(slot) }.0)
            } else {
                eq(self.raw.pair(slot).0)
            }
        };
        self.raw.lookup(hash, Query::new(matches, None))
    }

    pub(crate) fn find(&self, hash: u64, mut eq: impl FnMut(&K) -> bool) -> Search {
        self.raw.search(hash, |slot| eq(self.raw.pair(slot).0))
    }

    // This constructor has never deleted a key. There can be duplicates,
    // but no Swiss tombstones to find or remember during the walk.
    #[inline]
    pub(crate) fn find_build(&self, hash: u64, mut eq: impl FnMut(&K) -> bool) -> Search {
        if B::SLACK != 0 || self.raw.geometry.slots() == 0 {
            return self.find(hash, eq);
        }
        debug_assert_eq!(self.raw.debris, 0);
        let query = Query::new(|slot| eq(self.raw.pair(slot).0), None);
        Groups::insertion(self.raw.meta(), hash, query, false)
    }

    // The caller holds a fresh vacancy in an insertion-only table.
    #[inline]
    pub(crate) unsafe fn insert_build(
        &mut self,
        hash: u64,
        token: usize,
        pair: (K, V),
        builder: &impl BuildHasher,
    ) -> Result<usize, (ReserveError, (K, V))>
    where
        K: Hash,
    {
        if B::SLACK != 0 || self.len() >= self.capacity() {
            // SAFETY: Forward the same vacancy without intervening edits.
            return unsafe { self.insert(hash, token, pair, builder) };
        }
        // SAFETY: The caller supplied this vacancy and capacity is sufficient.
        Ok(unsafe { self.raw.insert_at(hash, token, pair) })
    }

    pub(crate) fn cursor_hit(&self, cursor: &mut Cursor) -> Option<Hit> {
        let g = self.raw.geometry;
        #[cfg(feature = "tpht-chained")]
        if g.heads() != 0 {
            return Chains::scan(self.raw.meta(), g, cursor);
        }
        Groups::scan(&self.raw.meta()[..g.slots()], cursor)
    }

    pub(crate) fn keep(&self, cursor: &mut Cursor, hit: Hit) {
        #[cfg(feature = "tpht-chained")]
        if self.raw.geometry.heads() != 0 {
            Chains::advance(cursor, hit);
        }
        #[cfg(not(feature = "tpht-chained"))]
        let _ = (cursor, hit);
    }

    // Caller must provide a hit on this table, without intervening edits.
    pub(crate) unsafe fn remove(&mut self, hit: Hit) -> (K, V) {
        let tail = self.raw.erase(hit);
        // SAFETY: hit and the replacement tail both referred to initialized
        // slots before metadata was updated. No callback can observe the move.
        unsafe {
            let pair = self.raw.read(hit.slot);
            if tail != hit.slot {
                self.raw.write(hit.slot, self.raw.read(tail));
            }
            pair
        }
    }

    pub(crate) fn reserve<E: From<ReserveError>>(
        &mut self,
        n: usize,
        builder: &impl BuildHasher,
        denied: impl FnOnce(BudgetError) -> E,
    ) -> Result<(), E>
    where
        K: Hash,
    {
        let want = self
            .len()
            .checked_add(n)
            .ok_or(ReserveError::CapacityOverflow)?;
        if want <= self.capacity() {
            return Ok(());
        }
        let plan = Plan::new::<K, V, B>(want)?;
        self.rebuild(plan, builder, denied)
    }

    pub(crate) fn shrink<E: From<ReserveError>>(
        &mut self,
        builder: &impl BuildHasher,
        denied: impl FnOnce(BudgetError) -> E,
    ) -> Result<(), E>
    where
        K: Hash,
    {
        if self.len() == 0 {
            let old = take(&mut self.raw);
            // SAFETY: Stored allocation was detached empty from this table.
            drop(unsafe { old.guard(&self.alloc, &self.budget) });
            return Ok(());
        }
        let plan = Plan::new::<K, V, B>(self.len())?;
        if plan.geometry() == self.raw.geometry && self.raw.debris == 0 {
            return Ok(());
        }
        self.rebuild(plan, builder, denied)
    }

    fn automatic(&self) -> Result<Plan, ReserveError> {
        Plan::growth::<K, V, B>(self.raw.geometry, self.len(), self.raw.debris)
    }

    fn fits(&self, token: usize) -> bool {
        self.len() < self.capacity() || self.raw.reuses(token)
    }

    // Fail at lookup only for impossible geometry. Allocation errors wait
    // until the caller actually supplies a value to the vacant entry.
    pub(crate) fn check_vacancy(&self, token: usize) -> Result<(), ReserveError> {
        if !self.fits(token) {
            IndexPlan::new(self.len(), self.automatic()?.geometry().slots())?;
        }
        Ok(())
    }

    // Caller holds the vacant search token for this exact, unchanged table.
    pub(crate) unsafe fn insert(
        &mut self,
        hash: u64,
        token: usize,
        pair: (K, V),
        builder: &impl BuildHasher,
    ) -> Result<usize, (ReserveError, (K, V))>
    where
        K: Hash,
    {
        let slot_token = if self.fits(token) {
            token
        } else if B::SLACK == 0 && self.raw.geometry.slots() == 0 {
            // No old block, overlap or migration. The first Swiss request
            // buys one empty group, so every hash starts at slot zero.
            self.raw = match Self::allocate(1, &self.alloc, &self.budget) {
                Ok(fresh) => fresh,
                Err(error) => return Err((error, pair)),
            };
            0
        } else {
            if let Err(error) = self.automatic().and_then(|plan| {
                self.rebuild(plan, builder, |e| ReserveError::Alloc(e.alloc_error()))
            }) {
                return Err((error, pair));
            }
            self.raw.vacancy(hash)
        };
        // SAFETY: The token either fit or was recomputed after successful growth.
        Ok(unsafe { self.raw.insert_at(hash, slot_token, pair) })
    }

    #[inline]
    pub(crate) fn append_clone(&mut self, hash: u64, pair: (K, V), hint: usize) -> usize {
        assert!(self.len() < self.capacity());
        let token = match B::SLACK {
            0 => Groups::clone_vacancy(self.raw.meta(), hash, hint),
            _ => self.raw.vacancy(hash),
        };
        // SAFETY: Fresh vacancy in a pre-reserved destination. The next
        // hint may reach the end of the table and is always revalidated.
        unsafe { self.raw.insert_at(hash, token, pair) + 1 }
    }

    fn rebuild<E: From<ReserveError>>(
        &mut self,
        plan: Plan,
        builder: &impl BuildHasher,
        denied: impl FnOnce(BudgetError) -> E,
    ) -> Result<(), E>
    where
        K: Hash,
    {
        let index = IndexPlan::new(self.len(), plan.geometry().slots())?;
        let scratch = index.as_ref().map_or(0, |i| i.request().layout().size());
        // S covers the *additional* blocks while the old allocation exists,
        // even if it contains no entries. M covers control bytes and scratch.
        let transient = if self.raw.request.is_some() {
            plan.request()
                .layout()
                .size()
                .checked_add(scratch)
                .ok_or(ReserveError::CapacityOverflow)?
        } else {
            0
        };
        let control = plan.geometry().meta_len()?;
        let metadata = control
            .checked_add(scratch)
            .ok_or(ReserveError::CapacityOverflow)?;
        #[cfg(feature = "diagnostic-events")]
        let old_size = self.raw.request.map(|r| r.layout().size());
        #[cfg(feature = "diagnostic-events")]
        if let Some(old) = old_size {
            self.events[0].observe_peak(old.checked_add(transient));
            self.events[1].observe_peak(Some(old));
        }
        // Arm before both block guards: unwind returns both allocations before
        // refunding S and M. After the first move there is no new admission.
        let pending = self
            .budget
            .try_hold(BudgetCharge::rebuild(transient, metadata))
            .map_err(denied)?;
        let guard =
            BlockGuard::try_new(&self.alloc, plan.request()).map_err(ReserveError::Alloc)?;
        #[cfg(feature = "diagnostic-events")]
        if let Some(old) = old_size {
            self.events[1].observe_peak(old.checked_add(plan.request().layout().size()));
        }
        // SAFETY: Matching plan and block. The tentative metadata is never
        // exposed as an initialized table until transfer completes.
        let mut next = unsafe { Raw::init(plan, &guard) };
        let mapping = if let Some(index) = index {
            let map =
                BlockGuard::try_new(&self.alloc, index.request()).map_err(ReserveError::Alloc)?;
            #[cfg(feature = "diagnostic-events")]
            if let Some(old) = old_size {
                self.events[1].observe_peak(old.checked_add(transient));
            }
            let slots = map.pointer().as_ptr();
            // SAFETY: IndexPlan selected both the request and its element
            // type from the same destination geometry before allocation.
            // Both guards remain armed if planning fails or Hash unwinds.
            unsafe {
                match index {
                    IndexPlan::U16(_) => self.raw.transfer(&mut next, slots.cast::<u16>(), builder),
                    #[cfg(target_pointer_width = "64")]
                    IndexPlan::U32(_) => self.raw.transfer(&mut next, slots.cast::<u32>(), builder),
                    IndexPlan::Word(_) => {
                        self.raw.transfer(&mut next, slots.cast::<usize>(), builder)
                    }
                }?;
            }
            Some(map)
        } else {
            None
        };
        let old = replace(&mut self.raw, next);
        guard.into_raw_parts();
        // SAFETY: All live pairs have moved to the published replacement.
        drop(unsafe { old.guard(&self.alloc, &self.budget) });
        drop(mapping);
        pending.commit(BudgetCharge::metadata(control));
        #[cfg(feature = "diagnostic-events")]
        if old_size.is_some() {
            self.events[2].add(1);
        }
        Ok(())
    }

    pub(crate) fn clear(&mut self) {
        self.retire_all(true);
    }

    fn retire_all(&mut self, keep_block: bool) {
        let mut old = take(&mut self.raw);
        // SAFETY: old is detached and only restored after disarming the guard.
        let mut guard = unsafe { old.guard(&self.alloc, &self.budget) };
        for i in 0..old.geometry.slots() {
            if !needs_drop::<(K, V)>() || old.len == 0 {
                break;
            }
            if old.live(i) {
                old.retire(i);
                // SAFETY: Retired a live slot before calling either destructor.
                // Unwind releases the detached block and never retries this item.
                drop(unsafe { old.read(i) });
            }
        }
        if keep_block {
            old.reset();
            guard.request = None;
            self.raw = old;
        }
    }

    pub(crate) fn view(&self) -> View<'_, K, V> {
        View { raw: &self.raw }
    }

    pub(crate) fn view_mut(&mut self) -> ViewMut<'_, K, V> {
        ViewMut { raw: &mut self.raw }
    }

    // Only the consuming iterator may call this. Its remaining entries are
    // visited by physical occupancy and the table must never again be probed.
    pub(crate) unsafe fn consume(&mut self, cursor: &mut usize) -> Option<(K, V)> {
        let slot = (*cursor..self.raw.geometry.slots()).find(|&i| self.raw.live(i))?;
        *cursor = slot + 1;
        self.raw.retire(slot);
        // SAFETY: One occupied slot was retired and will not be revisited.
        Some(unsafe { self.raw.read(slot) })
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn probe(&self, hash: u64, mut eq: impl FnMut(&K) -> bool) -> Probe {
        let mut work = Probe::default();
        let query = Query::new(|i| eq(self.raw.pair(i).0), Some(&mut work));
        self.raw.lookup(hash, query);
        work
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn diagnostics(&self) -> Diagnostics {
        let g = self.raw.geometry;
        let bytes = self.raw.request.map_or(0, |r| r.layout().size());
        #[cfg(feature = "tpht-chained")]
        if g.heads() != 0 {
            let (marked_heads, longest_chain) = Chains::lengths(self.raw.meta(), g);
            return Diagnostics {
                slots: g.slots(),
                bytes,
                heads: g.heads(),
                spills: self.raw.debris,
                spill_placements: self.raw.spill_placements,
                marked_heads,
                longest_chain,
                deleted: 0,
            };
        }
        Diagnostics {
            slots: g.slots(),
            bytes,
            deleted: self.raw.debris,
            ..Diagnostics::default()
        }
    }
}

impl<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> Drop for Table<K, V, A, B, P> {
    fn drop(&mut self) {
        self.retire_all(false);
    }
}

impl<'a, K, V> View<'a, K, V> {
    pub(crate) fn swiss(&self) -> Option<&'a [u8]> {
        self.raw.geometry.grouped().then(|| self.raw.meta())
    }

    // Caller must prove slot is live in this same view.
    pub(crate) unsafe fn live_pair(&self, i: usize) -> (&'a K, &'a V) {
        let r = self.raw;
        // SAFETY: Published table and live slot, under the original shared borrow.
        unsafe { (&*r.keys.as_ptr().add(i), &*r.values.as_ptr().add(i)) }
    }

    pub(crate) fn next(&self, cursor: &mut usize) -> Option<(&'a K, &'a V)> {
        let slot = (*cursor..self.raw.geometry.slots()).find(|&i| self.raw.live(i))?;
        *cursor = slot + 1;
        Some(self.raw.pair(slot))
    }
}

impl<'a, K, V> ViewMut<'a, K, V> {
    // Caller must maintain a private, strictly increasing cursor.
    pub(crate) unsafe fn next(&mut self, cursor: &mut usize) -> Option<(&'a K, &'a mut V)> {
        let slot = (*cursor..self.raw.geometry.slots()).find(|&i| self.raw.live(i))?;
        *cursor = slot + 1;
        // SAFETY: One physical live slot at a time, no whole payload slice
        // is reborrowed. The table cannot be edited until the iterator expires.
        unsafe {
            Some((
                &*self.raw.keys.as_ptr().add(slot),
                &mut *self.raw.values.as_ptr().add(slot),
            ))
        }
    }
}

#[cfg(feature = "inspect-ext")]
impl<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> Table<K, V, A, B, P> {
    pub(crate) fn observed<const SET: bool>(
        &self,
        hash: u64,
        mut eq: impl FnMut(&K) -> bool,
        samples: &mut LookupSamples<B, SET>,
    ) -> Option<(&K, &V)> {
        let mut work = Probe::default();
        let query = Query::new(
            |i| eq(self.raw.pair(i).0),
            samples.due().then_some(&mut work),
        );
        let pair = self
            .raw
            .lookup(hash, query)
            .map(|hit| self.raw.pair(hit.slot));
        samples.finish(pair.is_some(), work, B::SLACK != 0);
        pair
    }

    pub(crate) fn inspect_table(
        &self,
        out: &mut InspectOutput<'_>,
        parent: Option<InspectNodeIndex>,
        name: &'static str,
    ) {
        use crate::metrics::{TableReport, TableUsage};

        let Some(node) = out.push_node(name, None, parent, Default::default()) else {
            return;
        };
        if out.diagnostic_report().is_none() {
            return;
        }
        let g = self.raw.geometry;
        let chained = B::SLACK != 0;
        TableReport::record(
            out,
            node,
            TableUsage {
                len: self.len(),
                capacity: self.capacity(),
                slots: g.slots(),
                backing: self.raw.request.map_or(0, |r| r.layout().size()),
                deleted: (!chained).then_some(self.raw.debris),
                #[cfg(feature = "diagnostic-events")]
                events: self.events,
            },
        );
        #[cfg(feature = "tpht-chained")]
        if chained {
            #[cfg(feature = "diagnostics")]
            let placements = Some(self.raw.spill_placements);
            #[cfg(not(feature = "diagnostics"))]
            let placements = None;
            TableReport::record_chains(
                out,
                node,
                self.raw.meta(),
                g,
                (self.raw.debris, placements),
            );
        }
    }
}
