//! Fallible, allocator-aware storage with table-relative generational keys.
//!
//! Keys survive relocation, not removal. They are not pointers or identities
//! shared across tables. No global allocator is selected by this crate.
//!
//! With the optional `serde` feature, `values_snapshot_v1()` exports only live
//! values; `SlotMapValuesSeed::with_key_in(a)` issues fresh keys in the destination.
//! Identical numeric keys in two tables do not establish identity. Include an
//! application-level ID explicitly when cross-document references are needed.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

mod iter;
#[cfg(feature = "serde")]
mod snapshot;

#[cfg(feature = "serde")]
pub use snapshot::{SlotMapValuesSeed, SlotMapValuesSnapshot};

pub use allocx_core::{
    ExactOnly, PushError, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
pub use iter::{Iter, IterMut};

use core::{
    fmt::{self, Debug, Formatter},
    hash::{Hash, Hasher},
    iter::FusedIterator,
    marker::PhantomData,
    mem::{replace, size_of},
    num::NonZeroU32,
};

use allocx_core::{
    AllocError, AllocatorAware, CollectError, NewIn, Release, TryFromIterIn, TryReserve,
    TryWithCapacityIn,
};
use allocx_vec::Vec;

#[cfg(test)]
use allocx_testkit::{ModelAllocator, ModelConfig};
#[cfg(test)]
use std::{vec, vec::Vec as StdVec};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{PanicReport, Site};

const NO_SLOT: u32 = u32::MAX;
const FIRST: NonZeroU32 = NonZeroU32::MIN;

/// The tag for maps that do not distinguish separate key types.
pub struct DefaultTag;

/// A copyable, table-relative handle; it neither borrows a value nor owns a block.
///
/// Equality and hashing use only the slot and its generation. A key from another
/// table with the same tag can match a live entry there. Use different tags to
/// prevent mixing keys for different purposes; tags don't identify instances.
///
/// ```compile_fail,E0308
/// use allocx_core::Release;
/// use allocx_slotmap::{SlotKey, SlotMap};
///
/// enum Vertex {}
/// enum Edge {}
///
/// fn wrong<A: Release>(vertices: &SlotMap<u32, A, SlotKey<Vertex>>, edge: SlotKey<Edge>) {
///     let _ = vertices.get(edge);
/// }
/// ```
pub struct SlotKey<Tag = DefaultTag> {
    index: u32,
    generation: NonZeroU32,
    tag: PhantomData<fn(Tag) -> Tag>,
}

/// A role-specific wrapper for an opaque, complete slot key.
///
/// Conversions should be side-effect free and inverse. The table validates
/// the actual returned slot and generation, not this trait's semantics.
/// A `SlotKey<Role>` is the identity implementation. To give APIs their own
/// nominal key type without exposing an integer constructor:
///
/// ```
/// use allocx_bench::HostSystem;
/// use allocx_slotmap::{MapKey, SlotKey, SlotMap};
///
/// struct PlayerRole;
/// #[derive(Copy, Clone)]
/// #[repr(transparent)]
/// struct PlayerId(SlotKey<PlayerRole>);
/// impl MapKey for PlayerId {
///     type Tag = PlayerRole;
///     fn from_slot(k: SlotKey<PlayerRole>) -> Self { Self(k) }
///     fn into_slot(self) -> SlotKey<PlayerRole> { self.0 }
/// }
/// let mut players = SlotMap::<_, _, PlayerId>::with_key_in(HostSystem);
/// let id: PlayerId = players.try_insert(23u32).expect("room");
/// assert_eq!(players.remove(id), Some(23));
/// ```
pub trait MapKey: Copy {
    /// Static identity namespace of the opaque key.
    type Tag;

    /// Encodes a key issued by a map.
    fn from_slot(raw: SlotKey<Self::Tag>) -> Self;

    /// Returns the complete identity; a slot index alone is insufficient.
    fn into_slot(self) -> SlotKey<Self::Tag>;
}

/// Mutable values for two validated keys. Identical keys yield only one reference.
pub enum SlotPairMut<'a, T> {
    /// Both keys designate one live entry.
    One(&'a mut T),
    /// Two different live entries, in the order of the arguments.
    Two(&'a mut T, &'a mut T),
}

/// Which input failed its liveness check, testing the first key first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MissingKey {
    /// The first key is not live.
    First,
    /// Only the second key is not live.
    Second,
}

pub(crate) enum Slot<T> {
    Occupied { generation: NonZeroU32, value: T },
    Vacant { generation: NonZeroU32, next: u32 },
    Retired,
}

struct FreeList {
    head: u32,
    len: u32,
}

/// Direct-indexed storage that assigns a stable key to each insertion.
///
/// No raw key issued by this table is issued a second time. Removing a value
/// invalidates its key; a slot is permanently retired instead of wrapping
/// its generation. The table retains its slot history even when empty.
/// Storage can move on growth. Iteration order is not part of the contract.
pub struct SlotMap<T, A: Release, K: MapKey = SlotKey> {
    slots: Vec<Slot<T>, A>,
    free: FreeList,
    len: u32,
    tag: PhantomData<fn(K) -> K>,
}

impl<Tag> SlotKey<Tag> {
    /// Position within the issuing table's slot span, suitable for temporary side data.
    ///
    /// This does not test liveness. A different generation can use the same
    /// position; use the full key and the table to check identity.
    #[inline]
    pub const fn slot_index(self) -> usize {
        self.index as usize
    }

    const fn new(index: u32, generation: NonZeroU32) -> Self {
        Self {
            index,
            generation,
            tag: PhantomData,
        }
    }
}

impl<Tag> MapKey for SlotKey<Tag> {
    type Tag = Tag;

    #[inline]
    fn from_slot(raw: Self) -> Self {
        raw
    }

    #[inline]
    fn into_slot(self) -> Self {
        self
    }
}

impl<Tag> Copy for SlotKey<Tag> {}

impl<Tag> Clone for SlotKey<Tag> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Tag> PartialEq for SlotKey<Tag> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && self.generation == other.generation
    }
}

impl<Tag> Eq for SlotKey<Tag> {}

impl<Tag> Hash for SlotKey<Tag> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.index.hash(state);
        self.generation.hash(state);
    }
}

impl<Tag> Debug for SlotKey<Tag> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotKey")
            .field("slot", &self.index)
            .field("generation", &self.generation)
            .finish()
    }
}

impl<T> Slot<T> {
    #[inline]
    fn value_mut(&mut self, requested: NonZeroU32) -> Option<&mut T> {
        match self {
            Self::Occupied { generation, value } if *generation == requested => Some(value),
            _ => None,
        }
    }

    fn take(&mut self, index: u32, expected: Option<NonZeroU32>, free: &mut FreeList) -> Option<T> {
        let Self::Occupied { generation, .. } = self else {
            return None;
        };
        if expected.is_some_and(|needed| needed != *generation) {
            return None;
        }
        let Some(generation) = generation.checked_add(1) else {
            return self.retire_last_generation();
        };
        let after = Self::Vacant {
            generation,
            next: free.head,
        };
        let Self::Occupied { value, .. } = replace(self, after) else {
            return None;
        };
        free.head = index;
        free.len += 1;
        Some(value)
    }

    #[cold]
    fn retire_last_generation(&mut self) -> Option<T> {
        match replace(self, Self::Retired) {
            Self::Occupied { value, .. } => Some(value),
            _ => None,
        }
    }
}

impl<T, A: Release> SlotMap<T, A> {
    /// Creates an empty table without issuing a block.
    pub fn new_in(allocator: A) -> Self {
        Self::with_key_in(allocator)
    }

    /// Prepares at least `count` insertions with minimum growth, allowing excess.
    /// The allocator is consumed even if this initial reservation fails.
    pub fn try_with_capacity_in(count: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_and_key_in(count, allocator)
    }

    /// Constructs an empty table reserving space for at least this many values.
    ///
    /// # Panics
    /// Panics if the requested slots cannot be reserved.
    /// For a recoverable error use [`Self::try_with_capacity_in`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn with_capacity_in(count: usize, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_with_capacity_in(count, allocator),
            const { Site::new("SlotMap::with_capacity_in") },
        )
    }
}

impl<T, A: Release, K: MapKey> SlotMap<T, A, K> {
    /// Encodes `(1u8, [live values])`. Slots, generations, holes and tags are not serialized.
    /// Payload references to old keys are not remapped. Requires no scratch allocation.
    #[cfg(feature = "serde")]
    pub fn values_snapshot_v1(&self) -> SlotMapValuesSnapshot<'_, T, A, K> {
        SlotMapValuesSnapshot::new(self)
    }

    /// Creates an empty table with the selected key type, without issuing a block.
    pub fn with_key_in(allocator: A) -> Self {
        Self {
            slots: Vec::new_in(allocator),
            free: FreeList {
                head: NO_SLOT,
                len: 0,
            },
            len: 0,
            tag: PhantomData,
        }
    }

    /// Reserves for a table with the selected key type.
    /// Uses minimum growth and allows excess; failure consumes the allocator.
    pub fn try_with_capacity_and_key_in(count: usize, allocator: A) -> Result<Self, ReserveError> {
        let mut map = Self::with_key_in(allocator);
        map.try_reserve_with(count, ReservePolicy::known())?;
        Ok(map)
    }

    /// Constructs an empty table reserving space for at least this many values.
    ///
    /// # Panics
    /// Panics if the requested slots cannot be reserved.
    /// For a recoverable error use [`Self::try_with_capacity_and_key_in`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn with_capacity_and_key_in(count: usize, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_with_capacity_and_key_in(count, allocator),
            const { Site::new("SlotMap::with_capacity_and_key_in") },
        )
    }

    /// Returns the number of live values, not the number of slots ever assigned.
    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Tests whether the table owns any values.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Length of the initialized slot history, including empty and retired slots.
    ///
    /// All live keys have a smaller slot index. Reserved but never issued
    /// tail slots are excluded. The span does not shrink on removal or clear.
    #[inline]
    pub const fn issued_slot_span(&self) -> usize {
        self.slots.len()
    }

    /// Borrows the allocator retained by the table.
    pub const fn allocator(&self) -> &A {
        self.slots.allocator()
    }

    /// Counts bytes in the exact request for the current block, or zero.
    pub const fn requested_bytes(&self) -> usize {
        self.slots.requested_bytes()
    }

    /// Counts accessible bytes authorized for the current block, or zero.
    pub const fn granted_bytes(&self) -> usize {
        self.slots.granted_bytes()
    }

    /// Counts complete, addressable slots that fit in the current grant.
    ///
    /// Includes positions already initialized, including permanently retired
    /// slots. Use [Self::insertion_headroom] for new insertions.
    #[inline]
    pub fn usable_slot_capacity(&self) -> usize {
        self.slots.usable_capacity().min(Self::slot_limit())
    }

    /// Counts consecutive insertions possible without requesting a new block,
    /// assuming no other change to the table in between.
    #[inline]
    pub fn insertion_headroom(&self) -> usize {
        self.free.len as usize + (self.usable_slot_capacity() - self.slots.len())
    }

    #[inline]
    fn slot_limit() -> usize {
        // Slot<T> always contains metadata, even when T occupies no bytes.
        (isize::MAX as usize / size_of::<Slot<T>>()).min(NO_SLOT as usize)
    }

    /// Reserves at least `additional` insertions without changing existing keys.
    /// Uses geometric growth and accepts authorized excess.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_with(additional, ReservePolicy::grow())
    }

    /// Reserves room for additional insertions without publishing a key.
    ///
    /// # Panics
    /// Panics if the requested slots cannot be reserved.
    /// For a recoverable error use [`Self::try_reserve`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve(additional),
            const { Site::new("SlotMap::reserve") },
        )
    }

    /// Reserves for this call, independently choosing request growth and grant.
    ///
    /// If existing capacity suffices, does not issue, resize, or reduce the
    /// current grant. On error, values, keys, free slots and capacity remain.
    pub fn try_reserve_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        let history = self.slots.len();
        let fresh = additional.saturating_sub(self.free.len as usize);
        let required = history
            .checked_add(fresh)
            .ok_or(ReserveError::CapacityOverflow)?;
        if required <= self.usable_slot_capacity() {
            return Ok(());
        }
        self.grow_to(required, policy)
    }

    #[cold]
    fn grow_to(&mut self, required: usize, policy: ReservePolicy) -> Result<(), ReserveError> {
        let limit = Self::slot_limit();
        if required > limit {
            return Err(ReserveError::CapacityOverflow);
        }
        let target = policy
            .target::<Slot<T>>(required, self.slots.requested_capacity())?
            .min(limit);
        let ceiling = limit * size_of::<Slot<T>>();
        let grant = match policy.grant() {
            GrantPolicy::Exact => GrantPolicy::Exact,
            GrantPolicy::AllowExcess => GrantPolicy::Bounded { max_bytes: ceiling },
            GrantPolicy::Bounded { max_bytes } => GrantPolicy::Bounded {
                max_bytes: max_bytes.min(ceiling),
            },
        };
        // This layer already chose the requested count and applied its index limit.
        // Do not let the Vec apply its geometric growth policy a second time.
        self.slots.try_reserve_with(
            target - self.slots.len(),
            ReservePolicy::new(Growth::Minimum, grant),
        )
    }

    /// Inserts a value or returns it with the exact reservation error.
    #[inline]
    pub fn try_insert(&mut self, value: T) -> Result<K, PushError<T>> {
        self.try_insert_with_policy(value, ReservePolicy::grow())
    }

    /// Publishes one value and returns its new generational key.
    ///
    /// # Panics
    /// Panics if the value cannot be inserted.
    /// For a recoverable error use [`Self::try_insert`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert(&mut self, value: T) -> K {
        PanicReport::or_raise(
            self.try_insert(value),
            const { Site::new("SlotMap::insert") },
        )
    }

    /// Inserts a value using the selected policy if new storage is needed.
    ///
    /// Reservation failure publishes no key and preserves the old table and grant.
    /// If user key encoding panics, the new value has already been inserted.
    #[inline]
    pub fn try_insert_with_policy(
        &mut self,
        value: T,
        policy: ReservePolicy,
    ) -> Result<K, PushError<T>> {
        self.try_insert_using(value, |table, required| table.grow_to(required, policy))
    }

    /// Inserts without allocating, returning the unchanged value when there is
    /// neither a reusable slot nor a complete authorized slot in the unused tail.
    pub fn try_insert_reserved(&mut self, value: T) -> Result<K, T> {
        self.try_insert_using(value, |_, _| Err(AllocError::exhausted().into()))
            .map_err(PushError::into_value)
    }

    #[inline]
    fn try_insert_using<F>(&mut self, value: T, on_full: F) -> Result<K, PushError<T>>
    where
        F: FnOnce(&mut Self, usize) -> Result<(), ReserveError>,
    {
        let index = self.free.head;
        if index != NO_SLOT {
            let Some(slot) = self.slots.get_mut(index as usize) else {
                return Err(PushError::new(AllocError::corrupt_state().into(), value));
            };
            let Slot::Vacant { generation, next } = *slot else {
                return Err(PushError::new(AllocError::corrupt_state().into(), value));
            };
            *slot = Slot::Occupied { generation, value };
            self.free.head = next;
            self.free.len -= 1;
            self.len += 1;
            return Ok(K::from_slot(SlotKey::new(index, generation)));
        }

        let index = self.slots.len();
        if index == self.usable_slot_capacity()
            && let Err(error) = on_full(self, index + 1)
        {
            return Err(PushError::new(error, value));
        }
        let slot = Slot::Occupied {
            generation: FIRST,
            value,
        };
        self.append_reserved_slot(slot);
        self.len += 1;
        Ok(K::from_slot(SlotKey::new(index as u32, FIRST)))
    }

    fn append_reserved_slot(&mut self, slot: Slot<T>) {
        assert!(
            self.slots.try_push_reserved(slot).is_ok(),
            "invalid reserved slot"
        );
    }

    /// Borrows a matching value. A stale or out-of-range key returns `None`.
    #[inline]
    pub fn get(&self, key: K) -> Option<&T> {
        let key = key.into_slot();
        match self.slots.get(key.index as usize)? {
            Slot::Occupied { generation, value } if *generation == key.generation => Some(value),
            _ => None,
        }
    }

    /// Mutably borrows a matching value without changing its key.
    #[inline]
    pub fn get_mut(&mut self, key: K) -> Option<&mut T> {
        let key = key.into_slot();
        self.slots
            .get_mut(key.slot_index())?
            .value_mut(key.generation)
    }

    /// Borrows two live keys at once without allocating. The first invalid
    /// input is reported; the slot position alone never establishes liveness.
    #[inline]
    pub fn get_pair_mut(&mut self, first: K, second: K) -> Result<SlotPairMut<'_, T>, MissingKey> {
        let (first, second) = (first.into_slot(), second.into_slot());
        let (a, b) = (first.slot_index(), second.slot_index());
        if a == b {
            let value = self
                .slots
                .get_mut(a)
                .and_then(|slot| slot.value_mut(first.generation))
                .ok_or(MissingKey::First)?;
            return if first == second {
                Ok(SlotPairMut::One(value))
            } else {
                Err(MissingKey::Second)
            };
        }
        if a >= self.slots.len() {
            return Err(MissingKey::First);
        }
        if b >= self.slots.len() {
            return Err(if self.slots[a].value_mut(first.generation).is_some() {
                MissingKey::Second
            } else {
                MissingKey::First
            });
        }
        let slots = self.slots.as_mut_slice();
        let (left, right) = if a < b {
            let (lo, hi) = slots.split_at_mut(b);
            (&mut lo[a], &mut hi[0])
        } else {
            let (lo, hi) = slots.split_at_mut(a);
            (&mut hi[0], &mut lo[b])
        };
        Ok(SlotPairMut::Two(
            left.value_mut(first.generation).ok_or(MissingKey::First)?,
            right
                .value_mut(second.generation)
                .ok_or(MissingKey::Second)?,
        ))
    }

    /// Tests whether a key currently matches a live slot.
    #[inline]
    pub fn contains_key(&self, key: K) -> bool {
        self.get(key).is_some()
    }

    /// Removes a matching entry, invalidating its key before giving back the value.
    pub fn remove(&mut self, key: K) -> Option<T> {
        let key = key.into_slot();
        let slot = self.slots.get_mut(key.index as usize)?;
        let value = slot.take(key.index, Some(key.generation), &mut self.free)?;
        self.len -= 1;
        Some(value)
    }

    /// Looks at one physical historical slot without accepting a handle as
    /// proof of identity. Returns its *current* key and value, or `None` for
    /// a vacant, retired or out-of-range slot. A caller following a structural
    /// link must still compare the returned key (including its generation).
    #[inline]
    pub fn entry_at_slot(&self, index: usize) -> Option<(K, &T)> {
        match self.slots.get(index)? {
            Slot::Occupied { generation, value } => {
                Some((K::from_slot(SlotKey::new(index as u32, *generation)), value))
            }
            _ => None,
        }
    }

    /// Iterates over live entries in unspecified order. The remaining length is exact;
    /// finding an entry can still scan holes between live slots.
    pub fn iter(&self) -> Iter<'_, T, K> {
        Iter::new(self.slots.as_slice(), self.len())
    }

    /// Mutably iterates over disjoint live entries, stopping after the last live value.
    pub fn iter_mut(&mut self) -> IterMut<'_, T, K> {
        let live = self.len();
        IterMut::new(self.slots.as_mut_slice(), live)
    }

    /// Iterates over the complete keys of live values.
    pub fn keys(
        &self,
    ) -> impl DoubleEndedIterator<Item = K> + ExactSizeIterator + FusedIterator + '_ {
        self.iter().map(|(key, _)| key)
    }

    /// Iterates without calling the external key conversion.
    pub fn values(
        &self,
    ) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator + FusedIterator + '_ {
        Iter::<T, SlotKey>::new(self.slots.as_slice(), self.len()).map(|(_, value)| value)
    }

    /// Iterates over disjoint live values without encoding keys.
    pub fn values_mut(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = &mut T> + ExactSizeIterator + FusedIterator + '_ {
        let live = self.len();
        IterMut::<T, SlotKey>::new(self.slots.as_mut_slice(), live).map(|(_, value)| value)
    }

    /// Removes values rejected by the predicate. A predicate that unwinds
    /// leaves the current value live; earlier removals are already committed.
    pub fn retain<F: FnMut(K, &mut T) -> bool>(&mut self, mut keep: F) {
        let mut unseen = self.len;
        if unseen == 0 {
            return;
        }
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if let Slot::Occupied { generation, value } = slot {
                unseen -= 1;
                if !keep(K::from_slot(SlotKey::new(index as u32, *generation)), value) {
                    let removed = slot.take(index as u32, None, &mut self.free);
                    self.len -= 1;
                    drop(removed);
                }
                if unseen == 0 {
                    break;
                }
            }
        }
    }

    /// Removes all values without reallocating or discarding key history.
    ///
    /// Each removal is committed before running its destructor. If a
    /// destructor unwinds, unvisited entries are still valid.
    pub fn clear(&mut self) {
        if self.len == 0 {
            return;
        }
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if let Some(value) = slot.take(index as u32, None, &mut self.free) {
                self.len -= 1;
                drop(value);
                if self.len == 0 {
                    break;
                }
            }
        }
    }
}

impl<T, A: Release, K: MapKey> AllocatorAware for SlotMap<T, A, K> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T, A: Release, K: MapKey> NewIn for SlotMap<T, A, K> {
    fn new_in(allocator: A) -> Self {
        Self::with_key_in(allocator)
    }
}

/// Collects values, issuing fresh table-relative keys. To observe each key as
/// it is issued, call [`SlotMap::try_insert`] instead. Failure preserves the
/// committed table, the actual rejected value and the iterator after it.
impl<T, A: Release, K: MapKey> TryFromIterIn for SlotMap<T, A, K> {
    type Item = T;
    type Error<I: Iterator<Item = T>> = CollectError<Self, T, I>;

    fn try_from_iter_in<I: IntoIterator<Item = T>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut table = Self::with_key_in(allocator);
        let mut tail = input.into_iter();
        for value in tail.by_ref() {
            if let Err(error) = table.try_insert(value) {
                return Err(CollectError::new(
                    error.error(),
                    table,
                    error.into_value(),
                    tail,
                ));
            }
        }
        Ok(table)
    }
}

impl<T, A: Release, K: MapKey> TryWithCapacityIn for SlotMap<T, A, K> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_and_key_in(capacity, allocator)
    }
}

impl<T, A: Release, K: MapKey> TryReserve for SlotMap<T, A, K> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<'a, T, A: Release, K: MapKey> IntoIterator for &'a SlotMap<T, A, K> {
    type Item = (K, &'a T);
    type IntoIter = Iter<'a, T, K>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T, A: Release, K: MapKey> IntoIterator for &'a mut SlotMap<T, A, K> {
    type Item = (K, &'a mut T);
    type IntoIter = IterMut<'a, T, K>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

#[cfg(test)]
fn fake_endpoint() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 4096,
        max_alignment: 32,
        max_metadata_records: 4,
    })
    .expect("valid fixture operation")
}

#[cfg(test)]
fn check_partition(map: &SlotMap<u64, &ModelAllocator>) {
    let mut registered = vec![false; map.slots.len()];
    let mut head = map.free.head;
    while head != NO_SLOT {
        let index = head as usize;
        assert!(!registered[index], "cycle or duplicate on the free list");
        registered[index] = true;
        let Slot::Vacant { next, .. } = map.slots[index] else {
            panic!("free chain contains a non-vacant entry");
        };
        head = next;
    }
    let mut live = 0;
    let mut reusable = 0;
    let mut retired = 0;
    for (&on_chain, slot) in registered.iter().zip(map.slots.iter()) {
        match slot {
            Slot::Occupied { .. } => {
                assert!(!on_chain);
                live += 1;
            }
            Slot::Vacant { .. } => {
                assert!(on_chain);
                reusable += 1;
            }
            Slot::Retired => {
                assert!(!on_chain);
                retired += 1;
            }
        }
    }
    assert_eq!(map.len(), live);
    assert_eq!(map.free.len as usize, reusable);
    assert_eq!(map.slots.len(), live + reusable + retired);
    assert_eq!(
        map.insertion_headroom(),
        map.usable_slot_capacity() - live - retired
    );
}

#[test]
fn last_generation_remains_usable_once_then_retires_forever() {
    let alloc = fake_endpoint();
    let mut map = SlotMap::try_with_capacity_in(2, &alloc).expect("valid fixture operation");
    assert!(map.entry_at_slot(0).is_none()); // authorized, not yet initialized
    assert!(map.entry_at_slot(usize::MAX).is_none());
    let initial = map.try_insert(1).expect("valid fixture operation");
    let other = map.try_insert(2).expect("valid fixture operation");
    let penultimate = NonZeroU32::new(u32::MAX - 1).expect("valid fixture operation");
    map.slots[initial.index as usize] = Slot::Occupied {
        generation: penultimate,
        value: 1,
    };
    let previous = SlotKey::new(initial.index, penultimate);
    assert_eq!(
        map.entry_at_slot(initial.slot_index()),
        Some((previous, &1))
    );
    assert_eq!(map.remove(previous), Some(1));
    assert!(map.entry_at_slot(initial.slot_index()).is_none());
    check_partition(&map);

    let last = map.try_insert(11).expect("valid fixture operation");
    assert_eq!(last.index, initial.index);
    assert_eq!(last.generation, NonZeroU32::MAX);
    assert_eq!(map.get(initial), None);
    assert_eq!(map.get(previous), None);
    assert_eq!(map.entry_at_slot(initial.slot_index()), Some((last, &11)));
    assert_eq!(map.remove(last), Some(11));
    assert_eq!(map.get_pair_mut(last, other).err(), Some(MissingKey::First));
    assert_eq!(
        map.get_pair_mut(other, last).err(),
        Some(MissingKey::Second)
    );
    assert_eq!(map.remove(last), None);
    assert_eq!(map.insertion_headroom(), 0);
    assert_eq!(map.try_insert_reserved(99), Err(99));
    assert!(matches!(map.slots[initial.index as usize], Slot::Retired));
    assert!(map.entry_at_slot(initial.slot_index()).is_none());
    check_partition(&map);

    map.clear();
    check_partition(&map);
    let reused = map.try_insert(12).expect("valid fixture operation");
    let fresh = map.try_insert(13).expect("valid fixture operation");
    assert_eq!(reused.index, other.index);
    assert_ne!(fresh.index, initial.index);
    for stale in [initial, previous, last, other] {
        assert_eq!(map.get(stale), None);
    }
    check_partition(&map);
}

#[test]
fn every_vacancy_appears_once_after_growth_and_clear() {
    let alloc = fake_endpoint();
    let mut map = SlotMap::new_in(&alloc);
    let keys: StdVec<_> = (0..32)
        .map(|n| map.try_insert(n).expect("valid fixture operation"))
        .collect();
    for key in keys.iter().skip(2).step_by(3) {
        assert!(map.remove(*key).is_some());
        check_partition(&map);
    }
    map.try_reserve(64).expect("valid fixture operation");
    check_partition(&map);
    map.clear();
    check_partition(&map);
    for n in 0..64 {
        let key = map.try_insert(n).expect("valid fixture operation");
        assert!(!keys.contains(&key));
        check_partition(&map);
    }
}
