use core::{
    alloc::Layout,
    marker::PhantomData,
    mem::MaybeUninit,
    num::NonZeroUsize,
    ptr::{NonNull, addr_of_mut, copy, copy_nonoverlapping, replace, write},
};

use allocx_core::{AllocRequest, BlockGuard, ExactBase, Release, ReserveError};

const MIN_DEGREE: usize = 8;
const MIN_KEYS: usize = MIN_DEGREE - 1;
const MAX_KEYS: usize = 2 * MIN_DEGREE - 1;
const MAX_CHILDREN: usize = 2 * MIN_DEGREE;

const fn maximum_height() -> usize {
    let mut minimum_keys = 1_usize;
    let mut height = 0;
    loop {
        let Some(scaled_minimum_keys) = minimum_keys.checked_mul(MIN_DEGREE) else {
            return height;
        };
        let Some(next_minimum_keys) = scaled_minimum_keys.checked_add(MIN_DEGREE - 1) else {
            return height;
        };
        minimum_keys = next_minimum_keys;
        height += 1;
    }
}

const MAX_HEIGHT: usize = maximum_height();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeKind {
    Leaf,
    Internal,
}

const MAX_RESERVATIONS: usize = MAX_HEIGHT + 2;

pub(crate) struct Geometry;

impl Geometry {
    pub(crate) const fn min_keys() -> usize {
        MIN_KEYS
    }

    pub(crate) const fn max_keys() -> usize {
        MAX_KEYS
    }

    pub(crate) const fn max_children() -> usize {
        MAX_CHILDREN
    }

    pub(crate) const fn max_height() -> usize {
        MAX_HEIGHT
    }

    pub(crate) const fn max_reservations() -> usize {
        MAX_RESERVATIONS
    }
}

pub struct NodePtr<K, V> {
    tagged_pointer: NonNull<()>,
    marker: PhantomData<(K, V)>,
}

// Only edges own storage. Searches, iterators and leaf links copy NodePtr views.
pub struct NodeEdge<K, V> {
    tagged: ExactBase,
    marker: PhantomData<(K, V)>,
}

#[repr(C, align(2))]
struct NodeHeader {
    len: u8,
}

#[repr(C)]
struct Leaf<K, V> {
    header: NodeHeader,
    keys: [MaybeUninit<K>; MAX_KEYS],
    values: [MaybeUninit<V>; MAX_KEYS],
}

#[repr(C)]
struct Internal<K, V> {
    header: NodeHeader,
    keys: [MaybeUninit<K>; MAX_KEYS],
    values: [MaybeUninit<V>; MAX_KEYS],
    children: [MaybeUninit<NodeEdge<K, V>>; MAX_CHILDREN],
}

impl<K, V> Copy for NodePtr<K, V> {}

impl<K, V> Clone for NodePtr<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> NodePtr<K, V> {
    fn pointer(self) -> NonNull<()> {
        self.tagged_pointer.map_addr(|address| {
            NonZeroUsize::new(address.get() & !1).expect("node pointers are aligned to two bytes")
        })
    }

    pub fn kind(self) -> NodeKind {
        if self.tagged_pointer.as_ptr().addr() & 1 == 0 {
            NodeKind::Leaf
        } else {
            NodeKind::Internal
        }
    }

    pub fn is_leaf(self) -> bool {
        matches!(self.kind(), NodeKind::Leaf)
    }

    pub fn ptr_eq(self, other: Self) -> bool {
        self.tagged_pointer == other.tagged_pointer
    }

    pub fn len(self) -> usize {
        // SAFETY: Both repr(C) node layouts begin with an initialized header. Read only
        // this field: iterators may have handed out live mutable references to values.
        unsafe { (*self.pointer().cast::<NodeHeader>().as_ptr()).len as usize }
    }

    pub fn set_len(self, len: usize) {
        let value = len as u8;
        // SAFETY: Callers publish only values at most MAX_KEYS and hold exclusive access to node.
        unsafe {
            match self.kind() {
                NodeKind::Leaf => {
                    addr_of_mut!((*self.pointer().cast::<Leaf<K, V>>().as_ptr()).header.len)
                        .write(value)
                }
                NodeKind::Internal => addr_of_mut!(
                    (*self.pointer().cast::<Internal<K, V>>().as_ptr())
                        .header
                        .len
                )
                .write(value),
            }
        }
    }

    pub fn keys_pointer(self) -> *mut K {
        let keys = match self.kind() {
            NodeKind::Leaf => {
                // SAFETY: The pointer has the exact Leaf layout for its allocation.
                unsafe {
                    addr_of_mut!((*self.pointer().cast::<Leaf<K, V>>().as_ptr()).keys)
                        .cast::<MaybeUninit<K>>()
                }
            }
            NodeKind::Internal => {
                // SAFETY: The pointer has the exact Internal layout for its allocation.
                unsafe {
                    addr_of_mut!((*self.pointer().cast::<Internal<K, V>>().as_ptr()).keys)
                        .cast::<MaybeUninit<K>>()
                }
            }
        };
        keys.cast::<K>()
    }

    pub fn key_pointer(self, index: usize) -> *mut K {
        self.keys_pointer().wrapping_add(index)
    }

    pub fn value_pointer(self, index: usize) -> *mut V {
        let values = match self.kind() {
            NodeKind::Leaf => {
                // SAFETY: The pointer has the exact Leaf layout for its allocation.
                unsafe {
                    addr_of_mut!((*self.pointer().cast::<Leaf<K, V>>().as_ptr()).values)
                        .cast::<MaybeUninit<V>>()
                }
            }
            NodeKind::Internal => {
                // SAFETY: The pointer has the exact Internal layout for its allocation.
                unsafe {
                    addr_of_mut!((*self.pointer().cast::<Internal<K, V>>().as_ptr()).values)
                        .cast::<MaybeUninit<V>>()
                }
            }
        };
        values.cast::<V>().wrapping_add(index)
    }

    fn child_pointer(self, index: usize) -> Option<*mut MaybeUninit<NodeEdge<K, V>>> {
        if self.is_leaf() {
            return None;
        }
        // SAFETY: The pointer has the exact Internal layout for its allocation.
        let children = unsafe {
            addr_of_mut!((*self.pointer().cast::<Internal<K, V>>().as_ptr()).children)
                .cast::<MaybeUninit<NodeEdge<K, V>>>()
        };
        Some(children.wrapping_add(index))
    }

    pub fn child(self, index: usize) -> Option<Self> {
        let pointer = self.child_pointer(index)?;
        // SAFETY: The caller requests only a child in the initialized prefix [0, len].
        Some(unsafe { (*pointer).assume_init_ref().view() })
    }

    pub fn take_child(self, index: usize) -> Option<NodeEdge<K, V>> {
        let pointer = self.child_pointer(index)?;
        // SAFETY: The caller requests an initialized child and removes its owning edge once.
        Some(unsafe { replace(pointer, MaybeUninit::uninit()).assume_init() })
    }

    pub fn write_child(self, index: usize, child: NodeEdge<K, V>) -> Result<(), NodeEdge<K, V>> {
        let Some(pointer) = self.child_pointer(index) else {
            return Err(child);
        };
        // SAFETY: The caller ensures the destination slot is uninitialized or has been moved out.
        unsafe { write(pointer, MaybeUninit::new(child)) };
        Ok(())
    }

    pub fn take_key(self, index: usize) -> K {
        let pointer = self.key_pointer(index).cast::<MaybeUninit<K>>();
        // SAFETY: The caller requests an initialized key slot and transfers its ownership once.
        unsafe { replace(pointer, MaybeUninit::uninit()).assume_init() }
    }

    pub fn take_value(self, index: usize) -> V {
        let pointer = self.value_pointer(index).cast::<MaybeUninit<V>>();
        // SAFETY: The caller requests an initialized value slot and transfers its ownership once.
        unsafe { replace(pointer, MaybeUninit::uninit()).assume_init() }
    }

    pub fn write_key(self, index: usize, key: K) {
        // SAFETY: The caller ensures the destination slot is uninitialized or has been moved out.
        unsafe { write(self.key_pointer(index), key) };
    }

    pub fn write_value(self, index: usize, value: V) {
        // SAFETY: The caller ensures the destination slot is uninitialized or has been moved out.
        unsafe { write(self.value_pointer(index), value) };
    }

    pub fn copy_keys(self, source: usize, destination: usize, count: usize) {
        // SAFETY: The ranges are within fixed key arrays; overlap is permitted for slot shifts.
        unsafe {
            copy(
                self.key_pointer(source),
                self.key_pointer(destination),
                count,
            )
        };
    }

    pub fn copy_values(self, source: usize, destination: usize, count: usize) {
        // SAFETY: The ranges are within fixed value arrays; overlap is permitted for slot shifts.
        unsafe {
            copy(
                self.value_pointer(source),
                self.value_pointer(destination),
                count,
            )
        };
    }

    pub fn move_keys_from(
        self,
        source_node: Self,
        source: usize,
        destination: usize,
        count: usize,
    ) {
        // SAFETY: The source and destination ranges are initialized/uninitialized node slots with
        // matching K layouts; distinct nodes do not overlap.
        unsafe {
            copy_nonoverlapping(
                source_node.key_pointer(source),
                self.key_pointer(destination),
                count,
            )
        };
    }

    pub fn move_values_from(
        self,
        source_node: Self,
        source: usize,
        destination: usize,
        count: usize,
    ) {
        // SAFETY: The source and destination ranges are initialized/uninitialized node slots with
        // matching V layouts; distinct nodes do not overlap.
        unsafe {
            copy_nonoverlapping(
                source_node.value_pointer(source),
                self.value_pointer(destination),
                count,
            )
        };
    }

    pub fn move_children_from(
        self,
        source_node: Self,
        source: usize,
        destination: usize,
        count: usize,
    ) -> bool {
        let Some(source_pointer) = source_node.child_pointer(source) else {
            return false;
        };
        let Some(destination_pointer) = self.child_pointer(destination) else {
            return false;
        };
        // SAFETY: The source and destination ranges are initialized/uninitialized child slots in
        // distinct nodes. Ownership moves to the destination; the source is immediately
        // excluded from its prefix or overwritten before either prefix is observed.
        unsafe { copy_nonoverlapping(source_pointer, destination_pointer, count) };
        true
    }

    pub fn copy_children(self, source: usize, destination: usize, count: usize) -> bool {
        let Some(source_pointer) = self.child_pointer(source) else {
            return false;
        };
        let Some(destination_pointer) = self.child_pointer(destination) else {
            return false;
        };
        // SAFETY: This shifts a prefix suffix within one array. The vacated slot is
        // logically uninitialized, overwritten or excluded before the next access.
        unsafe { copy(source_pointer, destination_pointer, count) };
        true
    }

    pub fn key(self, index: usize) -> *const K {
        self.key_pointer(index)
    }

    pub fn value(self, index: usize) -> *const V {
        self.value_pointer(index)
    }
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
            tagged_pointer: self.tagged.pointer().cast(),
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
    }
}

pub struct ReservedNode<'a, K, V, A: Release> {
    allocator: &'a A,
    edge: Option<NodeEdge<K, V>>,
}

impl<'a, K, V, A: Release> ReservedNode<'a, K, V, A> {
    pub fn try_new(allocator: &'a A, kind: NodeKind) -> Result<Self, ReserveError> {
        match kind {
            NodeKind::Leaf => Self::allocate_leaf(allocator),
            NodeKind::Internal => Self::allocate_internal(allocator),
        }
    }

    fn allocate_leaf(allocator: &'a A) -> Result<Self, ReserveError> {
        let request = Self::request_for::<Leaf<K, V>>()?;
        let guard = BlockGuard::try_new(allocator, request)?;
        let pointer = guard.pointer();
        let typed_pointer = pointer.cast::<Leaf<K, V>>();
        // SAFETY: The allocator returned a block with Leaf's exact layout and alignment.
        unsafe { addr_of_mut!((*typed_pointer.as_ptr()).header.len).write(0) };
        Ok(Self {
            allocator,
            edge: Some(NodeEdge::from_guard(guard, NodeKind::Leaf)),
        })
    }

    fn allocate_internal(allocator: &'a A) -> Result<Self, ReserveError> {
        let request = Self::request_for::<Internal<K, V>>()?;
        let guard = BlockGuard::try_new(allocator, request)?;
        let pointer = guard.pointer();
        let typed_pointer = pointer.cast::<Internal<K, V>>();
        // SAFETY: The allocator returned a block with Internal's exact layout and alignment.
        unsafe { addr_of_mut!((*typed_pointer.as_ptr()).header.len).write(0) };
        Ok(Self {
            allocator,
            edge: Some(NodeEdge::from_guard(guard, NodeKind::Internal)),
        })
    }

    pub fn node(&self) -> NodePtr<K, V> {
        self.edge.as_ref().expect("reserved edge").view()
    }

    pub fn into_node(mut self) -> NodeEdge<K, V> {
        self.edge.take().expect("reserved edge")
    }

    pub(crate) fn bytes(kind: NodeKind) -> usize {
        match kind {
            NodeKind::Leaf => Layout::new::<Leaf<K, V>>().size(),
            NodeKind::Internal => Layout::new::<Internal<K, V>>().size(),
        }
    }

    fn request_for<T>() -> Result<AllocRequest, ReserveError> {
        let layout = Layout::new::<T>();
        AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)
    }
}

impl<K, V, A: Release> Drop for ReservedNode<'_, K, V, A> {
    fn drop(&mut self) {
        if let Some(edge) = self.edge.take() {
            // SAFETY: An armed reservation uniquely owns this exact empty node allocation.
            unsafe { edge.release(self.allocator) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Geometry, NodeEdge};

    #[test]
    fn owning_edge_stays_one_word() {
        assert_eq!(size_of::<NodeEdge<u8, u8>>(), size_of::<usize>());
        assert_eq!(size_of::<Option<NodeEdge<u8, u8>>>(), size_of::<usize>());
    }

    const MIN_DEGREE_FOR_TEST: u128 = 8;

    #[test]
    fn maximum_height_bound_covers_common_pointer_widths() {
        for pointer_bits in [16_usize, 32, 64] {
            let mut maximum_height = 0;
            let mut minimum_keys = 1_u128;
            let mut next_minimum_keys = (minimum_keys + 1) * MIN_DEGREE_FOR_TEST - 1;
            while next_minimum_keys < (1_u128 << pointer_bits) {
                maximum_height += 1;
                minimum_keys = next_minimum_keys;
                next_minimum_keys = (minimum_keys + 1) * MIN_DEGREE_FOR_TEST - 1;
            }
            let maximum_length = (1_u128 << pointer_bits) - 1;
            assert!(minimum_keys < (1_u128 << pointer_bits));
            assert!(next_minimum_keys > maximum_length);
            if pointer_bits == usize::BITS as usize {
                assert_eq!(Geometry::max_height(), maximum_height);
            }
        }
        assert_eq!(Geometry::max_reservations(), Geometry::max_height() + 2);
    }
}
