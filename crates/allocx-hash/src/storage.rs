use core::{
    alloc::Layout,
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
    backend::{Backend, Cursor, Geometry, Hit, Query, Search},
    swiss::Groups,
};

#[cfg(feature = "diagnostics")]
use crate::backend::{Diagnostics, Probe};

#[cfg(feature = "tpht-chained")]
use crate::tpht::Chains;

/// Two requests in a mutable batch resolved to the same live entry.
/// Both fields are zero-based input positions, never storage indices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DuplicateHit {
    /// Position of the original request.
    pub first: usize,
    /// Earliest position repeating a hit.
    pub second: usize,
}

/// A failed explicit capacity operation. Only the table's own rebuild
/// admission exposes a precise budget axis; a refusal by the allocation
/// endpoint remains an ordinary allocation error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RebuildError {
    /// Rebuild-port refusal before asking the allocator for any new block.
    Budget(BudgetError),
    /// Layout, capacity, migration or allocator error.
    Reserve(ReserveError),
}

struct Plan {
    geometry: Geometry,
    values: usize,
    metadata: usize,
    request: AllocRequest,
}

// A scratch entry is a *destination slot*, not a vacancy token, an
// element count, or a Chained edge. Every bit pattern is usable.
enum IndexPlan {
    U16(AllocRequest),
    #[cfg(target_pointer_width = "64")]
    U32(AllocRequest),
    Word(AllocRequest),
}

// Closed to this module. Only lossless integer widening is allowed in
// the commit loop; no fallible conversion or user code can run there.
trait Slot: Copy + TryFrom<usize> {
    fn widen(self) -> usize;
}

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
    events: [allocx_core::EventCount; 3],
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

impl RebuildError {
    /// Maps to the same error as the ordinary capacity operation.
    pub const fn reserve_error(self) -> ReserveError {
        match self {
            Self::Budget(error) => ReserveError::Alloc(error.alloc_error()),
            Self::Reserve(error) => error,
        }
    }
}

impl From<ReserveError> for RebuildError {
    fn from(error: ReserveError) -> Self {
        Self::Reserve(error)
    }
}

impl Slot for u16 {
    fn widen(self) -> usize {
        usize::from(self)
    }
}

#[cfg(target_pointer_width = "64")]
impl Slot for u32 {
    fn widen(self) -> usize {
        self as usize
    }
}

impl Slot for usize {
    fn widen(self) -> usize {
        self
    }
}

impl IndexPlan {
    fn new(len: usize, slots: usize) -> Result<Option<Self>, ReserveError> {
        if len == 0 {
            return Ok(None);
        }
        let last = slots.checked_sub(1).ok_or(ReserveError::CapacityOverflow)?;
        if usize::BITS > u16::BITS && u16::try_from(last).is_ok() {
            return Ok(Some(Self::U16(Self::array::<u16>(len)?)));
        }
        #[cfg(target_pointer_width = "64")]
        if u32::try_from(last).is_ok() {
            return Ok(Some(Self::U32(Self::array::<u32>(len)?)));
        }
        Ok(Some(Self::Word(Self::array::<usize>(len)?)))
    }

    fn array<I: Slot>(len: usize) -> Result<AllocRequest, ReserveError> {
        let layout = Layout::array::<I>(len).map_err(|_| ReserveError::CapacityOverflow)?;
        AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)
    }

    fn request(&self) -> AllocRequest {
        match *self {
            Self::U16(request) | Self::Word(request) => request,
            #[cfg(target_pointer_width = "64")]
            Self::U32(request) => request,
        }
    }
}

impl Plan {
    fn new<K, V, B: Backend<K>>(n: usize) -> Result<Self, ReserveError> {
        let overflow = ReserveError::CapacityOverflow;
        let geometry = Geometry::for_capacity::<K, B>(n)?;
        let k = Layout::array::<K>(geometry.slots()).map_err(|_| overflow)?;
        let v = Layout::array::<V>(geometry.slots()).map_err(|_| overflow)?;
        let m = Layout::array::<u8>(geometry.meta_len()?).map_err(|_| overflow)?;
        let (kv, values) = k.extend(v).map_err(|_| overflow)?;
        let (all, metadata) = kv.extend(m).map_err(|_| overflow)?;
        let request = AllocRequest::try_new(all.pad_to_align()).map_err(|_| overflow)?;
        Ok(Self {
            geometry,
            values,
            metadata,
            request,
        })
    }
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
            values: unsafe { base.add(plan.values) }.cast(),
            // SAFETY: Nonempty metadata follows both possibly zero-sized arrays.
            metadata: unsafe { base.add(plan.metadata) },
            geometry: plan.geometry,
            request: Some(plan.request),
            len: 0,
            debris: 0,
            #[cfg(all(feature = "tpht-chained", feature = "diagnostics"))]
            spill_placements: 0,
        };
        let n = plan.request.layout().size() - plan.metadata;
        // SAFETY: Initialize metadata and trailing alignment padding before forming slices.
        unsafe {
            raw.metadata.as_ptr().write_bytes(0, n);
        }
        raw.reset();
        raw
    }

    fn meta_len(&self) -> usize {
        self.request.map_or(0, |r| {
            r.layout().size() - (self.metadata.addr().get() - self.keys.addr().get())
        })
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
        let occupied = Groups::occupancy(ctrl);
        #[cfg(feature = "tpht-chained")]
        let occupied = occupied.chain(Chains::occupancy(meta, g));
        occupied
            .enumerate()
            .filter_map(|(slot, live)| live.then_some(slot))
    }

    fn search(&self, hash: u64, eq: impl FnMut(usize) -> bool) -> Search {
        self.query(hash, Query::new(eq, None))
    }

    fn query(&self, hash: u64, eq: Query<'_, impl FnMut(usize) -> bool>) -> Search {
        if self.geometry.slots() == 0 {
            return Search::Vacant(0);
        }
        #[cfg(feature = "tpht-chained")]
        if self.geometry.heads() != 0 {
            return Chains::find(self.meta(), self.geometry, hash, self.debris != 0, eq);
        }
        Groups::find(&self.meta()[..self.geometry.slots()], hash, eq)
    }

    fn vacancy(&self, hash: u64) -> usize {
        match self.search(hash, |_| false) {
            Search::Vacant(token) => token,
            Search::Occupied(_) => panic!("unconditional vacancy search matched"),
        }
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
            let token = next.vacancy(hash);
            let j = next.claim(hash, token);
            record.write(I::try_from(j).map_err(|_| ReserveError::CapacityOverflow)?);
        }
        if !remaining.as_slice().is_empty() {
            return Err(ReserveError::CapacityOverflow);
        }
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
            events: [allocx_core::EventCount::ZERO; 3],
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
            events: [allocx_core::EventCount::ZERO; 3],
        })
    }

    fn allocate(n: usize, alloc: &A, budget: &P) -> Result<Raw<K, V>, ReserveError> {
        let plan = Plan::new::<K, V, B>(n)?;
        let metadata = BudgetCharge::metadata(plan.geometry.meta_len()?);
        let pending = budget
            .try_hold(metadata)
            .map_err(|e| ReserveError::Alloc(e.alloc_error()))?;
        let guard = BlockGuard::try_new(alloc, plan.request).map_err(ReserveError::Alloc)?;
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
        slots: [Option<usize>; N],
    ) -> Result<[Option<&mut V>; N], DuplicateHit> {
        for (second, &slot) in slots.iter().enumerate() {
            if let Some(i) = slot {
                self.raw.check_live(i);
                if let Some(first) = slots[..second].iter().position(|&prev| prev == slot) {
                    return Err(DuplicateHit { first, second });
                }
            }
        }

        // SAFETY: All hits are in bounds, initialized and pairwise distinct by
        // physical slot, independent of user equality or hashing. ZST slots may
        // share an aligned address but no bytes. The exclusive table borrow
        // keeps storage fixed; only these individual values are projected from
        // one base pointer, with no subsequent callback or whole-pool reborrow.
        let values = self.raw.values.as_ptr();
        Ok(slots.map(|slot| slot.map(|i| unsafe { &mut *values.add(i) })))
    }

    pub(crate) fn find(&self, hash: u64, mut eq: impl FnMut(&K) -> bool) -> Search {
        self.raw.search(hash, |slot| eq(self.raw.pair(slot).0))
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
        if plan.geometry == self.raw.geometry && self.raw.debris == 0 {
            return Ok(());
        }
        self.rebuild(plan, builder, denied)
    }

    fn automatic(&self) -> Result<Plan, ReserveError> {
        let need = self
            .len()
            .checked_add(1)
            .ok_or(ReserveError::CapacityOverflow)?;
        let slots = self.raw.geometry.slots();
        let preferred = if B::SLACK != 0 {
            self.capacity()
                .checked_add(self.capacity().div_ceil(2))
                .map(|v| v.max(need))
        } else if need <= slots / 4 * 3 {
            Some(slots / 8 * 7)
        } else {
            (slots / 8 * 7).checked_add(1)
        };
        preferred
            .and_then(|n| Plan::new::<K, V, B>(n).ok())
            .map_or_else(|| Plan::new::<K, V, B>(need), Ok)
    }

    fn fits(&self, token: usize) -> bool {
        self.len() < self.capacity() || self.raw.reuses(token)
    }

    // Fail at lookup only for impossible geometry. Allocation errors wait
    // until the caller actually supplies a value to the vacant entry.
    pub(crate) fn check_vacancy(&self, token: usize) -> Result<(), ReserveError> {
        if !self.fits(token) {
            IndexPlan::new(self.len(), self.automatic()?.geometry.slots())?;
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
        } else {
            if let Err(error) = self.automatic().and_then(|plan| {
                self.rebuild(plan, builder, |e| ReserveError::Alloc(e.alloc_error()))
            }) {
                return Err((error, pair));
            }
            self.raw.vacancy(hash)
        };
        let slot = self.raw.claim(hash, slot_token);
        // SAFETY: Vacant token was either unchanged or recomputed after
        // growth. The claim and payload writes form one non-reentrant operation.
        unsafe {
            self.raw.write(slot, pair);
        }
        Ok(slot)
    }

    pub(crate) fn append_clone(&mut self, hash: u64, pair: (K, V)) {
        assert!(self.len() < self.capacity());
        let token = self.raw.vacancy(hash);
        let slot = self.raw.claim(hash, token);
        // SAFETY: A freshly claimed slot in the pre-reserved destination.
        unsafe {
            self.raw.write(slot, pair);
        }
    }

    #[cfg(feature = "diagnostic-events")]
    fn observe_peak(counter: &mut allocx_core::EventCount, value: Option<usize>) {
        counter.value = counter.value.max(value.unwrap_or(usize::MAX));
        counter.overflow |= value.is_none();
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
        let index = IndexPlan::new(self.len(), plan.geometry.slots())?;
        let scratch = index.as_ref().map_or(0, |i| i.request().layout().size());
        // S covers the *additional* blocks while the old allocation exists,
        // even if it contains no entries. M covers control bytes and scratch.
        let transient = if self.raw.request.is_some() {
            plan.request
                .layout()
                .size()
                .checked_add(scratch)
                .ok_or(ReserveError::CapacityOverflow)?
        } else {
            0
        };
        let control = plan.geometry.meta_len()?;
        let metadata = control
            .checked_add(scratch)
            .ok_or(ReserveError::CapacityOverflow)?;
        #[cfg(feature = "diagnostic-events")]
        let old_size = self.raw.request.map(|r| r.layout().size());
        #[cfg(feature = "diagnostic-events")]
        if let Some(old) = old_size {
            Self::observe_peak(&mut self.events[0], old.checked_add(transient));
            Self::observe_peak(&mut self.events[1], Some(old));
        }
        // Arm before both block guards: unwind returns both allocations before
        // refunding S and M. After the first move there is no new admission.
        let pending = self
            .budget
            .try_hold(BudgetCharge::rebuild(transient, metadata))
            .map_err(denied)?;
        let guard = BlockGuard::try_new(&self.alloc, plan.request).map_err(ReserveError::Alloc)?;
        #[cfg(feature = "diagnostic-events")]
        if let Some(old) = old_size {
            Self::observe_peak(
                &mut self.events[1],
                old.checked_add(plan.request.layout().size()),
            );
        }
        // SAFETY: Matching plan and block. The tentative metadata is never
        // exposed as an initialized table until transfer completes.
        let mut next = unsafe { Raw::init(plan, &guard) };
        let mapping = if let Some(index) = index {
            let map =
                BlockGuard::try_new(&self.alloc, index.request()).map_err(ReserveError::Alloc)?;
            #[cfg(feature = "diagnostic-events")]
            if let Some(old) = old_size {
                Self::observe_peak(&mut self.events[1], old.checked_add(transient));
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
        self.raw.query(hash, query);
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

#[cfg(test)]
#[test]
fn scratch_uses_the_whole_unsigned_slot_domain() {
    fn width(slots: usize) -> usize {
        let plan = IndexPlan::new(1, slots)
            .expect("representable")
            .expect("one entry");
        plan.request().layout().size()
    }

    fn roundtrip<I: Slot>(slot: usize) {
        let Ok(index) = I::try_from(slot) else {
            panic!("index did not fit");
        };
        assert_eq!(index.widen(), slot);
    }

    assert!(matches!(IndexPlan::new(0, 0), Ok(None)));
    assert!(matches!(IndexPlan::new(0, usize::MAX), Ok(None)));
    assert!(matches!(
        IndexPlan::new(1, 0),
        Err(ReserveError::CapacityOverflow)
    ));
    assert!(matches!(
        IndexPlan::new(usize::MAX, usize::MAX),
        Err(ReserveError::CapacityOverflow)
    ));
    assert_eq!(width(1), 2);
    assert_eq!(width(65_535), 2);
    assert_eq!(width(65_536), 2);
    assert_eq!(width(65_537), 4);
    roundtrip::<u16>(0);
    roundtrip::<u16>(65_535);
    roundtrip::<usize>(usize::MAX - 1);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(width(4_294_967_295), 4);
        assert_eq!(width(4_294_967_296), 4);
        assert_eq!(width(4_294_967_297), 8);
        roundtrip::<u32>(0);
        roundtrip::<u32>(4_294_967_295);
    }
}

#[cfg(feature = "inspect-ext")]
impl<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> Table<K, V, A, B, P> {
    pub(crate) fn observed<const SET: bool>(
        &self,
        hash: u64,
        mut eq: impl FnMut(&K) -> bool,
        samples: &mut crate::LookupSamples<B, SET>,
    ) -> Option<(&K, &V)> {
        let mut work = crate::backend::Probe::default();
        let query = Query::new(
            |i| eq(self.raw.pair(i).0),
            samples.due().then_some(&mut work),
        );
        let pair = match self.raw.query(hash, query) {
            Search::Occupied(hit) => Some(self.raw.pair(hit.slot)),
            Search::Vacant(_) => None,
        };
        samples.finish(pair.is_some(), work, B::SLACK != 0);
        pair
    }
    pub(crate) fn inspect_table(
        &self,
        out: &mut allocx_core::InspectOutput<'_>,
        parent: Option<allocx_core::InspectNodeIndex>,
        name: &'static str,
    ) {
        use crate::diag::*;
        use allocx_core::diagnostics::{Reading::*, Reason::*, Window::Node};
        let Some(node) = out.push_node(name, None, parent, Default::default()) else {
            return;
        };
        if out.diagnostic_report().is_none() {
            return;
        }
        let g = self.raw.geometry;
        let chained = B::SLACK != 0;
        for (def, val) in [
            (&BACKEND, Exact(chained as usize)),
            (&LEN, Exact(self.len())),
            (&SLOTS, Exact(g.slots())),
            (&CAPACITY, Exact(self.capacity())),
            (
                &BACKING,
                Exact(self.raw.request.map_or(0, |r| r.layout().size())),
            ),
            (
                &DELETED,
                if chained {
                    Unavailable(NotApplicable)
                } else {
                    Exact(self.raw.debris)
                },
            ),
        ] {
            out.record(node, def, val, Node);
        }
        #[cfg(feature = "diagnostic-events")]
        let ev = self.events.map(Into::into);
        #[cfg(not(feature = "diagnostic-events"))]
        let ev = [Unavailable(Disabled); 3];
        for (def, v) in [&PLAN_PEAK, &HELD_PEAK, &COMPLETED].into_iter().zip(ev) {
            out.record(node, def, v, Node);
        }
        #[cfg(feature = "tpht-chained")]
        if chained {
            use allocx_core::diagnostics::Cost;
            out.record(node, &HEADS, Exact(g.heads()), Node);
            out.record(node, &SPILLS, Exact(self.raw.debris), Node);
            #[cfg(feature = "diagnostics")]
            let placements = match self.raw.spill_placements {
                usize::MAX => LowerBound(usize::MAX),
                v => Exact(v),
            };
            #[cfg(not(feature = "diagnostics"))]
            let placements = Unavailable(Disabled);
            out.record(node, &PLACEMENTS, placements, Node);
            let mut pair = None;
            for def in [&MARKED, &LONGEST] {
                let cost = if pair.is_some() {
                    Cost::Scan(0)
                } else {
                    g.heads()
                        .checked_add(g.slots())
                        .map_or(Cost::Unbounded, Cost::Scan)
                };
                if let Some(batch) = out.prepare(node, def, 1, cost) {
                    let (marks, longest) = *pair.get_or_insert_with(|| {
                        if g.heads() == 0 {
                            (0, 0)
                        } else {
                            Chains::lengths(self.raw.meta(), g)
                        }
                    });
                    batch.scalar(Exact(if def == &MARKED { marks } else { longest }), Node);
                }
            }
        }
    }
}
