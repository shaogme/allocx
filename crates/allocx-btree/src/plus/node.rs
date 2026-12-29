use core::{
    alloc::Layout,
    array,
    marker::PhantomData,
    mem::{MaybeUninit, size_of},
    num::NonZeroUsize,
    ptr::{NonNull, addr_of, addr_of_mut, copy, copy_nonoverlapping},
};

use allocx_core::{AllocRequest, BlockGuard, ExactBase, Release, ReserveError};

#[cfg(feature = "diagnostics")]
use crate::plus::diagnostics::BPlusDiagnostics;

#[cfg(test)]
use core::cell::Cell;

#[cfg(test)]
use std::thread_local;

#[cfg(test)]
thread_local! {
    static PAYLOAD_SLOT_READS: Cell<usize> = const { Cell::new(0) };
}

const LEAF_STORAGE: usize = 64;

const MAX_INTERNAL_CHILDREN: usize = 63;

const MAX_LEAF_ENTRIES: usize = LEAF_STORAGE;
const MIN_LEAF_ENTRIES: usize = MAX_LEAF_ENTRIES.div_ceil(2);
const MIN_INTERNAL_CHILDREN: usize = MAX_INTERNAL_CHILDREN.div_ceil(2);
const MAX_INTERNAL_SEPARATORS: usize = MAX_INTERNAL_CHILDREN - 1;
const PARTIAL_EMPTY_INTERNAL_LEN: usize = u8::MAX as usize;
const INTERNAL_BOUNDARY_STORAGE: usize = MAX_INTERNAL_CHILDREN;
const INTERNAL_CHILD_STORAGE: usize = MAX_INTERNAL_CHILDREN + 1;
const LEAF_SLOT_MASK: u64 = if LEAF_STORAGE == u64::BITS as usize {
    u64::MAX
} else {
    (1_u64 << LEAF_STORAGE) - 1
};

const fn maximum_height() -> usize {
    let mut minimum_entries = MIN_LEAF_ENTRIES;
    let mut height = 0;
    loop {
        let multiplier = if height == 0 {
            2
        } else {
            MIN_INTERNAL_CHILDREN
        };
        let Some(next) = minimum_entries.checked_mul(multiplier) else {
            return height;
        };
        minimum_entries = next;
        height += 1;
    }
}

const MAX_HEIGHT: usize = maximum_height();
const MAX_PATH: usize = MAX_HEIGHT + 1;
const MAX_RESERVATIONS: usize = MAX_HEIGHT + 2;

pub(crate) struct Geometry;

impl Geometry {
    pub(crate) const fn max_internal_children() -> usize {
        MAX_INTERNAL_CHILDREN
    }

    pub(crate) const fn max_leaf_entries() -> usize {
        MAX_LEAF_ENTRIES
    }

    pub(crate) const fn min_leaf_entries() -> usize {
        MIN_LEAF_ENTRIES
    }

    pub(crate) const fn min_internal_children() -> usize {
        MIN_INTERNAL_CHILDREN
    }

    pub(crate) const fn max_internal_separators() -> usize {
        MAX_INTERNAL_SEPARATORS
    }

    pub(crate) const fn partial_empty_internal_len() -> usize {
        PARTIAL_EMPTY_INTERNAL_LEN
    }

    pub(crate) const fn max_height() -> usize {
        MAX_HEIGHT
    }

    pub(crate) const fn max_path() -> usize {
        MAX_PATH
    }
}

pub(crate) struct LeafPtr<K, V> {
    pointer: NonNull<()>,
    marker: PhantomData<(K, V)>,
}

pub(crate) struct InternalPtr<K, V> {
    pointer: NonNull<()>,
    marker: PhantomData<(K, V)>,
}

/// Non-owning pointer to the first key of an internal node's right child subtree.
pub(crate) struct BoundaryRef<K, V> {
    key: *const K,
    marker: PhantomData<V>,
}

pub(crate) struct NodePtr<K, V> {
    pointer: NonNull<()>,
    marker: PhantomData<(K, V)>,
}

// Only edges own storage. Searches, iterators and leaf links copy NodePtr views.
pub struct NodeEdge<K, V> {
    tagged: ExactBase,
    marker: PhantomData<(K, V)>,
}

#[repr(C, align(2))]
struct LeafHeader {
    len: u8,
}

#[repr(C, align(2))]
struct InternalHeader {
    len: u8,
}

#[repr(C)]
struct Leaf<K, V> {
    header: LeafHeader,
    free_payloads: u64,
    keys: [MaybeUninit<K>; LEAF_STORAGE],
    payloads: [MaybeUninit<V>; LEAF_STORAGE],
    payload_slots: [MaybeUninit<u8>; LEAF_STORAGE],
    previous: Option<LeafPtr<K, V>>,
    next: Option<LeafPtr<K, V>>,
}

#[repr(C)]
struct Internal<K, V> {
    header: InternalHeader,
    boundaries: [MaybeUninit<BoundaryRef<K, V>>; INTERNAL_BOUNDARY_STORAGE],
    children: [Option<NodeEdge<K, V>>; INTERNAL_CHILD_STORAGE],
}

impl<K, V> Copy for LeafPtr<K, V> {}

impl<K, V> Clone for LeafPtr<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> Copy for BoundaryRef<K, V> {}

impl<K, V> Clone for BoundaryRef<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> Copy for InternalPtr<K, V> {}

impl<K, V> Clone for InternalPtr<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> Copy for NodePtr<K, V> {}

impl<K, V> Clone for NodePtr<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> BoundaryRef<K, V> {
    /// Creates a non-owning reference to a leaf's first key.
    ///
    /// # Safety
    /// `leaf` must be live and non-empty, and its first key must remain initialized and at the
    /// same address for as long as this boundary is active. During an exclusive edit that
    /// moves out the first key, the boundary must not be read until the slot is refilled;
    /// otherwise the boundary must be retired before the tree is exposed again.
    pub(crate) unsafe fn from_leaf(leaf: LeafPtr<K, V>) -> Self {
        Self {
            key: leaf.key_pointer(0),
            marker: PhantomData,
        }
    }

    pub(crate) const fn key_pointer(self) -> *const K {
        self.key
    }
}

impl<K, V> LeafPtr<K, V> {
    const fn as_ptr(self) -> *mut Leaf<K, V> {
        self.pointer.cast::<Leaf<K, V>>().as_ptr()
    }

    pub(crate) const fn len(self) -> usize {
        // SAFETY: LeafPtr addresses a live leaf and the initialized header field is disjoint from
        // payload slots that callers may hold mutably.
        unsafe { addr_of!((*self.as_ptr()).header.len).read() as usize }
    }

    fn set_len(self, len: usize) {
        // SAFETY: The owning map has exclusive structural access and len fits the leaf storage.
        unsafe { addr_of_mut!((*self.as_ptr()).header.len).write(len as u8) };
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) const fn capacity(self) -> usize {
        LEAF_STORAGE
    }

    fn key_base_pointer(self) -> *mut K {
        // SAFETY: The pointer addresses the leaf's contiguous key array.
        unsafe {
            addr_of_mut!((*self.as_ptr()).keys)
                .cast::<MaybeUninit<K>>()
                .cast::<K>()
        }
    }

    fn payload_slot_base_pointer(self) -> *mut u8 {
        // SAFETY: The pointer addresses the leaf's byte-sized payload-slot directory.
        unsafe {
            addr_of_mut!((*self.as_ptr()).payload_slots)
                .cast::<MaybeUninit<u8>>()
                .cast::<u8>()
        }
    }

    fn payload_base_pointer(self) -> *mut V {
        // SAFETY: The pointer addresses the leaf's independently stored payload array.
        unsafe {
            addr_of_mut!((*self.as_ptr()).payloads)
                .cast::<MaybeUninit<V>>()
                .cast::<V>()
        }
    }

    fn payload_slot(self, index: usize) -> usize {
        if size_of::<V>() == 0 {
            // A zero-sized payload has no per-slot address, so any occupied slot can represent it.
            let occupied = !self.free_payloads() & LEAF_SLOT_MASK;
            return occupied.trailing_zeros() as usize;
        }
        #[cfg(test)]
        PAYLOAD_SLOT_READS.with(|reads| reads.set(reads.get() + 1));
        // SAFETY: Callers constrain index to an initialized directory entry below len.
        unsafe { self.payload_slot_base_pointer().add(index).read() as usize }
    }

    #[cfg(test)]
    pub(crate) fn reset_payload_slot_reads() {
        PAYLOAD_SLOT_READS.with(|reads| reads.set(0));
    }

    #[cfg(test)]
    pub(crate) fn payload_slot_reads() -> usize {
        PAYLOAD_SLOT_READS.with(Cell::get)
    }

    fn free_payloads(self) -> u64 {
        // SAFETY: Every allocated leaf initializes its free-slot bitmap before publication.
        unsafe { addr_of!((*self.as_ptr()).free_payloads).read() }
    }

    fn set_free_payloads(self, free_payloads: u64) {
        // SAFETY: The owning map has exclusive structural access to the leaf.
        unsafe { addr_of_mut!((*self.as_ptr()).free_payloads).write(free_payloads) };
    }

    fn reset_after_move(self) {
        self.set_free_payloads(LEAF_SLOT_MASK);
        self.set_len(0);
    }

    fn free_payload_slot(self) -> Option<usize> {
        let free = self.free_payloads();
        (free != 0).then(|| free.trailing_zeros() as usize)
    }

    pub(crate) fn key_pointer(self, index: usize) -> *mut K {
        // SAFETY: Callers constrain index to the initialized sorted key prefix.
        unsafe { self.key_base_pointer().add(index) }
    }

    pub(crate) unsafe fn value_pointer_for_slot(self, slot: usize) -> *mut V {
        // SAFETY: The caller ensures slot is an initialized or reserved payload slot.
        unsafe { self.payload_base_pointer().add(slot) }
    }

    pub(crate) fn value_pointer(self, index: usize) -> *mut V {
        let slot = self.payload_slot(index);
        // SAFETY: The active directory maps this logical key index to an initialized payload.
        unsafe { self.value_pointer_for_slot(slot) }
    }

    pub(crate) fn commit_empty_insert(self) {
        if size_of::<V>() != 0 {
            // SAFETY: The caller has initialized key and payload slot zero in this fresh leaf.
            unsafe { self.payload_slot_base_pointer().write(0) };
        }
        self.set_free_payloads(LEAF_SLOT_MASK & !1);
        self.set_len(1);
    }

    #[cfg(test)]
    pub(crate) fn payload_slots_are_valid(self) -> bool {
        let len = self.len();
        if len > LEAF_STORAGE {
            return false;
        }
        if size_of::<V>() == 0 {
            return self.free_payloads().count_ones() as usize == LEAF_STORAGE - len;
        }
        let mut occupied = 0_u64;
        let mut index = 0;
        while index < len {
            let slot = self.payload_slot(index);
            if slot >= LEAF_STORAGE {
                return false;
            }
            let bit = 1_u64 << slot;
            if occupied & bit != 0 {
                return false;
            }
            occupied |= bit;
            index += 1;
        }
        let free = self.free_payloads();
        occupied & free == 0 && occupied | free == LEAF_SLOT_MASK
    }

    unsafe fn shift_keys_for_insert(self, index: usize, len: usize) {
        // SAFETY: The caller ensures index <= len < LEAF_STORAGE, so the overlapping move fits.
        unsafe {
            copy(
                self.key_base_pointer().add(index),
                self.key_base_pointer().add(index + 1),
                len - index,
            )
        };
    }

    unsafe fn commit_insert_mapping(self, index: usize, slot: usize, len: usize) {
        let free = self.free_payloads();
        if size_of::<V>() != 0 {
            // SAFETY: The caller ensures index <= len < LEAF_STORAGE and slot is a free bit.
            unsafe {
                copy(
                    self.payload_slot_base_pointer().add(index),
                    self.payload_slot_base_pointer().add(index + 1),
                    len - index,
                );
                self.payload_slot_base_pointer()
                    .add(index)
                    .write(slot as u8);
            }
        }
        self.set_free_payloads(free & !(1_u64 << slot));
        self.set_len(len + 1);
    }

    pub(crate) unsafe fn insert_entry(self, index: usize, key: K, value: V) {
        let len = self.len();
        // SAFETY: The caller guarantees this leaf has at least one free payload slot.
        let slot = unsafe { self.free_payload_slot().unwrap_unchecked() };
        // SAFETY: The caller ensures index <= len < LEAF_STORAGE and this bitmap has a free bit.
        unsafe {
            self.shift_keys_for_insert(index, len);
            self.key_pointer(index).write(key);
            self.value_pointer_for_slot(slot).write(value);
            self.commit_insert_mapping(index, slot, len);
        }
    }

    /// Appends a cloned pair to the dense prefix while leaving the free-slot bitmap untouched.
    ///
    /// # Safety
    /// The caller must own a freshly reserved leaf exclusively and append each initialized pair
    /// at the next index. `finish_clone` publishes the completed payload-slot bitmap.
    pub(crate) unsafe fn append_clone_entry(self, key: K, value: V) {
        let index = self.len();
        // SAFETY: The caller guarantees the dense key and payload slots are uninitialized.
        unsafe {
            self.key_pointer(index).write(key);
            self.value_pointer_for_slot(index).write(value);
            if size_of::<V>() != 0 {
                self.payload_slot_base_pointer()
                    .add(index)
                    .write(index as u8);
            }
        }
        self.set_len(index + 1);
    }

    pub(crate) fn finish_clone(self) {
        let len = self.len();
        let occupied = if len == u64::BITS as usize {
            u64::MAX
        } else {
            (1_u64 << len) - 1
        };
        self.set_free_payloads(LEAF_SLOT_MASK ^ occupied);
    }

    pub(crate) unsafe fn remove_entry(self, index: usize) -> (K, V) {
        let slot = self.payload_slot(index);
        // SAFETY: The caller ensures index < len and owns the leaf's structure exclusively.
        let (key, value) = unsafe {
            (
                self.key_pointer(index).read(),
                self.value_pointer_for_slot(slot).read(),
            )
        };
        // SAFETY: This method's caller provides an initialized logical index and exclusive access.
        unsafe { self.remove_directory_entry(index, slot) };
        (key, value)
    }

    /// Moves an entry between distinct leaves without materializing its payload on the stack.
    ///
    /// # Safety
    /// `index` must identify an initialized source entry, `destination_index` must identify a
    /// vacant logical slot in a distinct non-full leaf, and both leaves must be exclusively owned.
    pub(crate) unsafe fn move_entry_to(
        self,
        index: usize,
        destination: Self,
        destination_index: usize,
    ) {
        let source_slot = self.payload_slot(index);
        // SAFETY: The caller guarantees that the destination leaf is non-full.
        let destination_slot = unsafe { destination.free_payload_slot().unwrap_unchecked() };
        let destination_len = destination.len();
        // SAFETY: Both leaves are exclusive; the destination has room, the key suffix shift
        // overlaps by design, and the source and destination payload blocks are disjoint.
        unsafe {
            destination.shift_keys_for_insert(destination_index, destination_len);
            copy_nonoverlapping(
                self.key_pointer(index),
                destination.key_pointer(destination_index),
                1,
            );
            copy_nonoverlapping(
                self.value_pointer_for_slot(source_slot),
                destination.value_pointer_for_slot(destination_slot),
                1,
            );
            self.remove_directory_entry(index, source_slot);
            destination.commit_insert_mapping(destination_index, destination_slot, destination_len);
        }
    }

    /// # Safety
    /// `index` must be an initialized logical entry, and this leaf must be exclusively accessible.
    unsafe fn remove_directory_entry(self, index: usize, slot: usize) {
        let len = self.len();
        // SAFETY: index < len, so both initialized suffixes fit and ptr::copy handles overlap.
        unsafe {
            copy(
                self.key_base_pointer().add(index + 1),
                self.key_base_pointer().add(index),
                len - index - 1,
            );
            if size_of::<V>() != 0 {
                copy(
                    self.payload_slot_base_pointer().add(index + 1),
                    self.payload_slot_base_pointer().add(index),
                    len - index - 1,
                );
            }
        }
        self.set_free_payloads(self.free_payloads() | (1_u64 << slot));
        self.set_len(len - 1);
    }

    /// Moves every active entry from `source` to the end of this leaf.
    ///
    /// # Safety
    /// The leaves must be distinct, exclusively accessible, and the combined entries must fit
    /// in this leaf. Both slot directories and free-slot bitmaps must match their live entries.
    pub(crate) unsafe fn append_entries_from(self, source: Self) {
        let destination_len = self.len();
        let source_len = source.len();
        let mut destination_free = self.free_payloads();
        // SAFETY: The combined key ranges fit, and the leaves are distinct allocations.
        unsafe {
            copy_nonoverlapping(
                source.key_base_pointer(),
                self.key_base_pointer().add(destination_len),
                source_len,
            );
        }
        let mut index = 0;
        while index < source_len {
            let source_slot = source.payload_slot(index);
            let destination_slot = destination_free.trailing_zeros() as usize;
            // SAFETY: The source payload is initialized and the selected destination slot is free.
            unsafe {
                copy_nonoverlapping(
                    source.value_pointer_for_slot(source_slot),
                    self.value_pointer_for_slot(destination_slot),
                    1,
                );
                if size_of::<V>() != 0 {
                    self.payload_slot_base_pointer()
                        .add(destination_len + index)
                        .write(destination_slot as u8);
                }
            }
            destination_free &= !(1_u64 << destination_slot);
            index += 1;
        }
        self.set_free_payloads(destination_free);
        self.set_len(destination_len + source_len);
        source.reset_after_move();
    }

    /// Moves the initialized suffix beginning at `first_index` into an empty leaf.
    ///
    /// # Safety
    /// The destination must be a fresh empty leaf and both leaves must be exclusively accessible.
    pub(crate) unsafe fn move_suffix_to(self, destination: Self, first_index: usize) {
        let source_len = self.len();
        let moved_len = source_len - first_index;
        let mut moved_slots = 0_u64;
        // SAFETY: The source suffix is initialized, the destination is empty, and its key prefix
        // has enough capacity for the entire suffix.
        unsafe {
            copy_nonoverlapping(
                self.key_pointer(first_index),
                destination.key_pointer(0),
                moved_len,
            );
        }
        let mut index = 0;
        while index < moved_len {
            let source_slot = if size_of::<V>() == 0 {
                (!self.free_payloads() & LEAF_SLOT_MASK & !moved_slots).trailing_zeros() as usize
            } else {
                self.payload_slot(first_index + index)
            };
            moved_slots |= 1_u64 << source_slot;
            // SAFETY: Each source payload is initialized and the destination uses a fresh dense
            // physical slot; the source leaf is shortened only after all moves are complete.
            unsafe {
                copy_nonoverlapping(
                    self.value_pointer_for_slot(source_slot),
                    destination.value_pointer_for_slot(index),
                    1,
                );
                if size_of::<V>() != 0 {
                    destination
                        .payload_slot_base_pointer()
                        .add(index)
                        .write(index as u8);
                }
            }
            index += 1;
        }
        let destination_occupied = if moved_len == u64::BITS as usize {
            u64::MAX
        } else {
            (1_u64 << moved_len) - 1
        };
        self.set_free_payloads(self.free_payloads() | moved_slots);
        self.set_len(first_index);
        destination.set_free_payloads(LEAF_SLOT_MASK ^ destination_occupied);
        destination.set_len(moved_len);
    }

    pub(crate) fn previous(self) -> Option<Self> {
        // SAFETY: The link field is initialized in every allocated leaf and is disjoint from
        // payload slots that callers may hold mutably.
        unsafe { addr_of!((*self.as_ptr()).previous).read() }
    }

    pub(crate) fn next(self) -> Option<Self> {
        // SAFETY: The link field is initialized in every allocated leaf and is disjoint from
        // payload slots that callers may hold mutably.
        unsafe { addr_of!((*self.as_ptr()).next).read() }
    }

    pub(crate) fn set_previous(self, previous: Option<Self>) {
        // SAFETY: The owning map has exclusive structural access to the leaf chain.
        unsafe { addr_of_mut!((*self.as_ptr()).previous).write(previous) };
    }

    pub(crate) fn set_next(self, next: Option<Self>) {
        // SAFETY: The owning map has exclusive structural access to the leaf chain.
        unsafe { addr_of_mut!((*self.as_ptr()).next).write(next) };
    }

    pub(crate) fn ptr_eq(self, other: Self) -> bool {
        self.pointer == other.pointer
    }
}

impl<K, V> InternalPtr<K, V> {
    const fn as_ptr(self) -> *mut Internal<K, V> {
        self.pointer.cast::<Internal<K, V>>().as_ptr()
    }

    pub(crate) const fn len(self) -> usize {
        // SAFETY: InternalPtr addresses a live internal node with an initialized header.
        unsafe { addr_of!((*self.as_ptr()).header.len).read() as usize }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) const fn child_capacity(self) -> usize {
        MAX_INTERNAL_CHILDREN
    }

    pub(crate) fn set_len(self, len: usize) {
        // SAFETY: The owning map has exclusive structural access and len fits in the header.
        unsafe { addr_of_mut!((*self.as_ptr()).header.len).write(len as u8) };
    }

    pub(crate) fn child(self, index: usize) -> Option<NodePtr<K, V>> {
        let len = self.len();
        if index > len || index >= INTERNAL_CHILD_STORAGE {
            return None;
        }
        // SAFETY: The constructor initializes every child slot as None and live children are Some.
        unsafe {
            (*self.child_base_pointer().add(index))
                .as_ref()
                .map(NodeEdge::view)
        }
    }

    pub(crate) fn child_base_pointer(self) -> *mut Option<NodeEdge<K, V>> {
        // SAFETY: The pointer addresses the initialized child-slot array in this live node.
        unsafe { addr_of_mut!((*self.as_ptr()).children).cast::<Option<NodeEdge<K, V>>>() }
    }

    pub(crate) fn write_child(
        self,
        index: usize,
        child: NodeEdge<K, V>,
    ) -> Result<(), NodeEdge<K, V>> {
        if index >= INTERNAL_CHILD_STORAGE {
            return Err(child);
        }
        // SAFETY: The constructor initializes every child slot and the pointer addresses this node.
        unsafe {
            let slot = addr_of_mut!((*self.as_ptr()).children)
                .cast::<Option<NodeEdge<K, V>>>()
                .add(index);
            if (*slot).is_some() {
                return Err(child);
            }
            slot.write(Some(child));
        }
        Ok(())
    }

    pub(crate) unsafe fn write_child_unchecked(self, index: usize, child: NodeEdge<K, V>) {
        // SAFETY: The caller ensures the index is in range and the destination slot is empty.
        unsafe { self.child_base_pointer().add(index).write(Some(child)) };
    }

    pub(crate) fn take_child(self, index: usize) -> Option<NodeEdge<K, V>> {
        if index > self.len() || index >= INTERNAL_CHILD_STORAGE {
            return None;
        }
        // SAFETY: The constructor initializes every child slot and live children are Some.
        unsafe {
            let slot = addr_of_mut!((*self.as_ptr()).children)
                .cast::<Option<NodeEdge<K, V>>>()
                .add(index);
            (*slot).take()
        }
    }

    pub(crate) fn remove_child(self, child_index: usize) -> Option<NodeEdge<K, V>> {
        let old_len = self.len();
        let child_count = old_len + 1;
        if child_count <= 1 || child_index >= child_count {
            return None;
        }
        let removed = self.take_child(child_index)?;
        let pointer = self.as_ptr();
        let separator_index = child_index.saturating_sub(1);
        // SAFETY: The active child and boundary ranges are initialized, and both destination
        // ranges remain within their fixed arrays. The detached slot receives the shifted
        // suffix; the vacated last slot is cleared. `copy` supports their overlapping suffixes.
        unsafe {
            let children = addr_of_mut!((*pointer).children);
            let child_suffix = child_count - child_index - 1;
            copy(
                children
                    .cast::<Option<NodeEdge<K, V>>>()
                    .add(child_index + 1),
                children.cast::<Option<NodeEdge<K, V>>>().add(child_index),
                child_suffix,
            );
            children
                .cast::<Option<NodeEdge<K, V>>>()
                .add(child_count - 1)
                .write(None);
            let boundaries = addr_of_mut!((*pointer).boundaries);
            let boundary_suffix = old_len - separator_index - 1;
            copy(
                boundaries
                    .cast::<MaybeUninit<BoundaryRef<K, V>>>()
                    .add(separator_index + 1),
                boundaries
                    .cast::<MaybeUninit<BoundaryRef<K, V>>>()
                    .add(separator_index),
                boundary_suffix,
            );
        }
        self.set_len(old_len - 1);
        Some(removed)
    }

    pub(crate) fn boundary(self, index: usize) -> Option<BoundaryRef<K, V>> {
        if index >= self.len() || index >= INTERNAL_BOUNDARY_STORAGE {
            return None;
        }
        // SAFETY: Every active separator slot is initialized by recompute_boundaries.
        Some(unsafe {
            addr_of!((*self.as_ptr()).boundaries)
                .cast::<MaybeUninit<BoundaryRef<K, V>>>()
                .add(index)
                .read()
                .assume_init()
        })
    }

    pub(crate) fn boundary_base_pointer(self) -> *mut MaybeUninit<BoundaryRef<K, V>> {
        // SAFETY: The pointer addresses the boundary-slot array in this live node.
        unsafe {
            addr_of_mut!((*self.as_ptr()).boundaries).cast::<MaybeUninit<BoundaryRef<K, V>>>()
        }
    }

    pub(crate) fn write_boundary(self, index: usize, boundary: BoundaryRef<K, V>) -> bool {
        if index >= INTERNAL_BOUNDARY_STORAGE {
            return false;
        }
        // SAFETY: BoundaryRef is non-owning and the owning map has exclusive structural access.
        unsafe {
            addr_of_mut!((*self.as_ptr()).boundaries)
                .cast::<MaybeUninit<BoundaryRef<K, V>>>()
                .add(index)
                .write(MaybeUninit::new(boundary))
        };
        true
    }

    pub(crate) unsafe fn write_boundary_unchecked(self, index: usize, boundary: BoundaryRef<K, V>) {
        // SAFETY: The caller ensures the index is in range and the node exclusively owns it.
        unsafe {
            self.boundary_base_pointer()
                .add(index)
                .write(MaybeUninit::new(boundary))
        };
    }
}

impl<K, V> NodePtr<K, V> {
    pub(crate) fn from_leaf(leaf: LeafPtr<K, V>) -> Self {
        Self {
            pointer: leaf.pointer,
            marker: PhantomData,
        }
    }

    pub(crate) fn from_internal(internal: InternalPtr<K, V>) -> Self {
        let pointer = internal.pointer.map_addr(|address| {
            // SAFETY: `address` is non-zero and setting its low bit preserves that property.
            unsafe { NonZeroUsize::new_unchecked(address.get() | 1) }
        });
        Self {
            pointer,
            marker: PhantomData,
        }
    }

    fn untagged_pointer(self) -> NonNull<()> {
        self.pointer.map_addr(|address| {
            // SAFETY: Node allocations are at least two-byte aligned, so clearing the tag bit
            // restores their original non-zero address.
            unsafe { NonZeroUsize::new_unchecked(address.get() & !1) }
        })
    }

    pub(crate) fn leaf(self) -> Option<LeafPtr<K, V>> {
        self.is_leaf().then(|| LeafPtr {
            pointer: self.untagged_pointer(),
            marker: PhantomData,
        })
    }

    pub(crate) fn internal(self) -> Option<InternalPtr<K, V>> {
        (!self.is_leaf()).then(|| InternalPtr {
            pointer: self.untagged_pointer(),
            marker: PhantomData,
        })
    }

    pub(crate) fn is_leaf(self) -> bool {
        self.pointer.addr().get() & 1 == 0
    }

    pub(crate) fn ptr_eq(self, other: Self) -> bool {
        self.pointer == other.pointer
    }
}

#[derive(Clone, Copy)]
pub(crate) enum NodeKind {
    Leaf,
    Internal,
}

impl<K, V> NodeEdge<K, V> {
    fn from_guard<A: Release>(guard: BlockGuard<'_, A>, kind: NodeKind) -> Self {
        let (_, block) = guard.into_raw_parts();
        let (base, witness) = block
            .try_into_exact()
            .expect("exact node allocation")
            .into_parts();
        let tagged = match kind {
            NodeKind::Leaf => {
                debug_assert_eq!(*witness.layout(), Layout::new::<Leaf<K, V>>());
                base
            }
            NodeKind::Internal => {
                debug_assert_eq!(*witness.layout(), Layout::new::<Internal<K, V>>());
                // SAFETY: Both headers are at least two-byte aligned. Only NodeEdge
                // holds a tagged token; views untag before access and release undoes it.
                unsafe { base.map_addr(|a| NonZeroUsize::new_unchecked(a.get() | 1)) }
            }
        };
        Self {
            tagged,
            marker: PhantomData,
        }
    }

    pub(crate) fn view(&self) -> NodePtr<K, V> {
        NodePtr {
            pointer: self.tagged.pointer().cast(),
            marker: PhantomData,
        }
    }

    /// # Safety
    /// The sole owning edge has been detached from this allocator's tree.
    /// No payload, child edge or pointer view may be used through this node again.
    pub(crate) unsafe fn release<A: Release>(self, allocator: &A) {
        let layout = if self.view().is_leaf() {
            Layout::new::<Leaf<K, V>>()
        } else {
            Layout::new::<Internal<K, V>>()
        };
        let request = AllocRequest::try_new(layout).expect("node header is nonempty");
        // SAFETY: The low bit distinguishes the two exact fixed layouts. Clearing
        // it restores the original nonzero address while retaining provenance.
        let base = unsafe {
            self.tagged
                .map_addr(|a| NonZeroUsize::new_unchecked(a.get() & !1))
        };
        // SAFETY: The witness is fixed by kind and type, and the edge moves once.
        unsafe { allocator.release(base.into_live(request)) };
        #[cfg(feature = "diagnostics")]
        BPlusDiagnostics::record_node_release();
    }
}

pub(crate) struct ReservedNode<'a, K, V, A: Release> {
    allocator: &'a A,
    edge: Option<NodeEdge<K, V>>,
}

impl<'a, K, V, A: Release> ReservedNode<'a, K, V, A> {
    pub(crate) fn try_new(allocator: &'a A, kind: NodeKind) -> Result<Self, ReserveError> {
        match kind {
            NodeKind::Leaf => Self::allocate_leaf(allocator),
            NodeKind::Internal => Self::allocate_internal(allocator),
        }
    }

    fn allocate_leaf(allocator: &'a A) -> Result<Self, ReserveError> {
        let request = Self::request_for::<Leaf<K, V>>()?;
        let guard = BlockGuard::try_new(allocator, request)?;
        let pointer = guard.pointer().cast::<Leaf<K, V>>();
        // SAFETY: The guard provides Leaf's exact layout. The payload arrays contain only
        // MaybeUninit elements, while every field that must be initialized is written in place.
        unsafe {
            let raw = pointer.as_ptr();
            addr_of_mut!((*raw).header.len).write(0);
            addr_of_mut!((*raw).free_payloads).write(LEAF_SLOT_MASK);
            addr_of_mut!((*raw).previous).write(None);
            addr_of_mut!((*raw).next).write(None);
        }
        #[cfg(feature = "diagnostics")]
        BPlusDiagnostics::record_node_allocation();
        Ok(Self {
            allocator,
            edge: Some(NodeEdge::from_guard(guard, NodeKind::Leaf)),
        })
    }

    fn allocate_internal(allocator: &'a A) -> Result<Self, ReserveError> {
        let request = Self::request_for::<Internal<K, V>>()?;
        let guard = BlockGuard::try_new(allocator, request)?;
        let pointer = guard.pointer().cast::<Internal<K, V>>();
        // SAFETY: The guard provides Internal's exact layout. Boundary slots are MaybeUninit, and
        // every child option and header field is initialized in place before the node is exposed.
        unsafe {
            let raw = pointer.as_ptr();
            addr_of_mut!((*raw).header.len).write(0);
            let children = addr_of_mut!((*raw).children).cast::<Option<NodeEdge<K, V>>>();
            for index in 0..INTERNAL_CHILD_STORAGE {
                children.add(index).write(None);
            }
        }
        #[cfg(feature = "diagnostics")]
        BPlusDiagnostics::record_node_allocation();
        Ok(Self {
            allocator,
            edge: Some(NodeEdge::from_guard(guard, NodeKind::Internal)),
        })
    }

    pub(crate) fn bytes(kind: NodeKind) -> usize {
        match kind {
            NodeKind::Leaf => Layout::new::<Leaf<K, V>>().size(),
            NodeKind::Internal => Layout::new::<Internal<K, V>>().size(),
        }
    }

    fn request_for<T>() -> Result<AllocRequest, ReserveError> {
        AllocRequest::try_new(Layout::new::<T>()).map_err(|_| ReserveError::CapacityOverflow)
    }

    pub(crate) fn node(&self) -> NodePtr<K, V> {
        self.edge.as_ref().expect("reserved edge").view()
    }

    pub(crate) fn into_node(mut self) -> NodeEdge<K, V> {
        self.edge.take().expect("reserved edge")
    }
}

impl<K, V, A: Release> Drop for ReservedNode<'_, K, V, A> {
    fn drop(&mut self) {
        if let Some(edge) = self.edge.take() {
            // SAFETY: An armed reservation uniquely owns this empty allocation.
            unsafe { edge.release(self.allocator) };
        }
    }
}

pub(crate) struct ReservationPool<'a, K, V, A: Release> {
    nodes: [Option<ReservedNode<'a, K, V, A>>; MAX_RESERVATIONS],
    len: usize,
}

impl<'a, K, V, A: Release> ReservationPool<'a, K, V, A> {
    pub(crate) fn new() -> Self {
        Self {
            nodes: array::from_fn(|_| None),
            len: 0,
        }
    }

    pub(crate) fn reserve(&mut self, allocator: &'a A, kind: NodeKind) -> Result<(), ReserveError> {
        let Some(slot) = self.nodes.get_mut(self.len) else {
            return Err(ReserveError::CapacityOverflow);
        };
        let reserved = ReservedNode::try_new(allocator, kind)?;
        *slot = Some(reserved);
        self.len += 1;
        Ok(())
    }

    pub(crate) fn matches(&self, leaf_count: usize, internal_count: usize) -> bool {
        let Some(expected_len) = leaf_count.checked_add(internal_count) else {
            return false;
        };
        if self.len != expected_len {
            return false;
        }
        let mut index = 0;
        while index < expected_len {
            let expected_leaf = index < leaf_count;
            let Some(reserved) = self.nodes.get(index).and_then(Option::as_ref) else {
                return false;
            };
            if reserved.node().is_leaf() != expected_leaf {
                return false;
            }
            index += 1;
        }
        true
    }

    /// Removes a reservation that has already been checked with `matches`.
    ///
    /// # Safety
    /// `index` must refer to an existing reservation that has not already been taken.
    pub(crate) unsafe fn take_validated(&mut self, index: usize) -> NodeEdge<K, V> {
        // SAFETY: The caller upholds the reservation index and initialization requirements.
        unsafe {
            self.nodes
                .get_unchecked_mut(index)
                .take()
                .unwrap_unchecked()
                .into_node()
        }
    }
}

#[test]
fn leaf_directory_capacity_matches_the_payload_bitmap() {
    assert_eq!(LEAF_STORAGE, MAX_LEAF_ENTRIES);
    assert!(LEAF_STORAGE.is_power_of_two());
}

#[cfg(test)]
mod tests {
    use core::mem::size_of;

    use allocx_testkit::{ModelAllocator, ModelConfig};

    use super::{NodeEdge, NodeKind, NodePtr, ReservedNode};

    fn allocator() -> ModelAllocator {
        match ModelAllocator::new(ModelConfig {
            region_bytes: 16_384,
            max_alignment: 64,
            max_metadata_records: 8,
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model allocator setup failed: {error}"),
        }
    }

    #[test]
    fn node_pointer_uses_one_machine_word() {
        assert_eq!(size_of::<NodeEdge<u64, u64>>(), size_of::<usize>());
        assert_eq!(size_of::<Option<NodeEdge<u64, u64>>>(), size_of::<usize>());
        assert_eq!(size_of::<NodePtr<u64, u64>>(), size_of::<usize>());
        assert_eq!(size_of::<Option<NodePtr<u64, u64>>>(), size_of::<usize>());
    }

    #[test]
    fn leaf_slot_directory_covers_each_payload_slot() {
        let allocator = allocator();
        let node = match ReservedNode::<u8, u8, _>::try_new(&allocator, NodeKind::Leaf) {
            Ok(node) => node.into_node(),
            Err(error) => panic!("leaf node allocation failed: {error}"),
        };
        let leaf = node.view().leaf().expect("reserved node is a leaf");
        assert!(leaf.payload_slots_are_valid());
        // SAFETY: The empty leaf has no initialized payload slots and is uniquely owned.
        unsafe { node.release(&allocator) };
    }

    #[test]
    fn child_slots_reject_inactive_reads_and_own_only_one_edge() {
        let allocator = allocator();
        let internal_node = match ReservedNode::<u8, u8, _>::try_new(&allocator, NodeKind::Internal)
        {
            Ok(node) => node.into_node(),
            Err(error) => panic!("internal node allocation failed: {error}"),
        };
        let leaf_node = match ReservedNode::<u8, u8, _>::try_new(&allocator, NodeKind::Leaf) {
            Ok(node) => node.into_node(),
            Err(error) => panic!("leaf node allocation failed: {error}"),
        };
        let internal = internal_node
            .view()
            .internal()
            .expect("reserved node is internal");

        assert!(internal.child(0).is_none());
        assert!(internal.take_child(0).is_none());
        assert!(internal.take_child(1).is_none());
        let original = leaf_node.view();
        assert!(internal.write_child(0, leaf_node).is_ok());
        let duplicate = ReservedNode::<u8, u8, _>::try_new(&allocator, NodeKind::Leaf)
            .expect("another leaf")
            .into_node();
        let refused = internal.write_child(0, duplicate).expect_err("occupied");
        assert!(
            internal
                .child(0)
                .is_some_and(|child| child.ptr_eq(original))
        );
        let child = internal
            .take_child(0)
            .expect("the initialized child can be transferred once");
        assert!(internal.take_child(0).is_none());

        // SAFETY: The child edge was transferred out, and each empty allocation is unique.
        unsafe {
            refused.release(&allocator);
            child.release(&allocator);
            internal_node.release(&allocator);
        }
    }
}

#[cfg(test)]
#[test]
fn internal_node_layout_tracks_fanout() {
    let size = size_of::<Internal<u64, u64>>();
    assert!(size >= size_of::<usize>() * (MAX_INTERNAL_CHILDREN * 2 + 1));
    assert_eq!(size % size_of::<usize>(), 0);
    if size_of::<usize>() == 8 && MAX_INTERNAL_CHILDREN == 63 {
        assert_eq!(size, 1_024);
    }
}
