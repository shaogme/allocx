use core::{
    mem::{MaybeUninit, needs_drop},
    ptr::drop_in_place,
};

use allocx_core::{Release, ReserveError};

use crate::classic::node::{Geometry, NodeEdge, NodePtr, ReservedNode};

struct DropFrame<K, V> {
    node: NodeEdge<K, V>,
    key_len: usize,
    next_child: usize,
    next_key: usize,
    next_value: usize,
}

struct TreeDropGuard<'a, K, V, A: Release> {
    allocator: &'a A,
    frames: [MaybeUninit<DropFrame<K, V>>; Geometry::max_height() + 1],
    depth: usize,
}

impl<'a, K, V, A: Release> TreeDropGuard<'a, K, V, A> {
    fn new(allocator: &'a A) -> Self {
        Self {
            allocator,
            frames: [const { MaybeUninit::uninit() }; Geometry::max_height() + 1],
            depth: 0,
        }
    }

    fn push(&mut self, node: NodeEdge<K, V>) -> Result<(), NodeEdge<K, V>> {
        let Some(slot) = self.frames.get_mut(self.depth) else {
            return Err(node);
        };
        slot.write(DropFrame {
            key_len: node.view().len(),
            node,
            next_child: 0,
            next_key: 0,
            next_value: 0,
        });
        self.depth += 1;
        Ok(())
    }

    fn top(&self) -> Option<&DropFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below `depth` was initialized by `push` and has not been popped.
        Some(unsafe { frame.assume_init_ref() })
    }

    fn set_child_cursor(&mut self, next_child: usize) -> bool {
        let Some(index) = self.depth.checked_sub(1) else {
            return false;
        };
        let Some(frame) = self.frames.get_mut(index) else {
            return false;
        };
        // SAFETY: The top frame is initialized while its index is below `depth`.
        unsafe { frame.assume_init_mut().next_child = next_child };
        true
    }

    fn set_key_cursor(&mut self, next_key: usize) -> bool {
        let Some(index) = self.depth.checked_sub(1) else {
            return false;
        };
        let Some(frame) = self.frames.get_mut(index) else {
            return false;
        };
        // SAFETY: The top frame is initialized while its index is below `depth`.
        unsafe { frame.assume_init_mut().next_key = next_key };
        true
    }

    fn set_value_cursor(&mut self, next_value: usize) -> bool {
        let Some(index) = self.depth.checked_sub(1) else {
            return false;
        };
        let Some(frame) = self.frames.get_mut(index) else {
            return false;
        };
        // SAFETY: The top frame is initialized while its index is below `depth`.
        unsafe { frame.assume_init_mut().next_value = next_value };
        true
    }

    fn pop(&mut self) -> Option<DropFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        self.depth = index;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below the old `depth` was initialized by `push`.
        Some(unsafe { frame.assume_init_read() })
    }
}

impl<K, V, A: Release> Drop for TreeDropGuard<'_, K, V, A> {
    fn drop(&mut self) {
        while let Some(frame) = self.top() {
            let node = frame.node.view();
            if !node.is_leaf() && frame.next_child <= frame.key_len {
                let child_index = frame.next_child;
                let _ = self.set_child_cursor(child_index + 1);
                if let Some(child) = node.take_child(child_index)
                    && let Err(child) = self.push(child)
                {
                    // SAFETY: The edge is detached; a depth violation permits leaking descendants.
                    unsafe { child.release(self.allocator) };
                }
                continue;
            }
            let Some(frame) = self.pop() else {
                break;
            };
            // SAFETY: The guard uniquely owns every node still represented by a frame.
            unsafe { frame.node.release(self.allocator) };
        }
    }
}

struct PartialNodeGuard<'a, K, V, A: Release> {
    allocator: &'a A,
    reservation: Option<ReservedNode<'a, K, V, A>>,
    pair_len: usize,
    child_len: usize,
}

impl<'a, K, V, A: Release> PartialNodeGuard<'a, K, V, A> {
    fn new(allocator: &'a A, reservation: ReservedNode<'a, K, V, A>) -> Self {
        Self {
            allocator,
            reservation: Some(reservation),
            pair_len: 0,
            child_len: 0,
        }
    }

    fn node(&self) -> NodePtr<K, V> {
        self.reservation.as_ref().expect("partial node").node()
    }

    #[inline]
    fn clone_pair(&mut self, source: NodePtr<K, V>, index: usize)
    where
        K: Clone,
        V: Clone,
    {
        // Clone into locals in key/value order. A value panic drops the
        // local key; no user code runs between writing and counting the pair.
        // SAFETY: The caller walks the source's initialized prefix in order.
        let key = unsafe { &*source.key(index) }.clone();
        // SAFETY: The value at the same source slot is also initialized.
        let value = unsafe { &*source.value(index) }.clone();
        self.node().write_key(index, key);
        self.node().write_value(index, value);
        self.pair_len = index + 1;
    }

    fn write_child(&mut self, index: usize, child: NodeEdge<K, V>) -> Result<(), NodeEdge<K, V>> {
        self.node().write_child(index, child)?;
        self.child_len += 1;
        Ok(())
    }

    fn into_node(mut self) -> NodeEdge<K, V> {
        self.reservation.take().expect("partial node").into_node()
    }
}

impl<K, V, A: Release> Drop for PartialNodeGuard<'_, K, V, A> {
    fn drop(&mut self) {
        let Some(reservation) = self.reservation.take() else {
            return;
        };
        // The reservation keeps the shell owned even if a destructor unwinds.
        let node = reservation.node();
        while self.child_len > 0 {
            self.child_len -= 1;
            if let Some(child) = node.take_child(self.child_len) {
                TreeStorage::drop_subtree(self.allocator, child);
            }
        }
        if needs_drop::<K>() {
            for index in (0..self.pair_len).rev() {
                // SAFETY: The guard counts only fully initialized pairs.
                unsafe { drop_in_place(node.key_pointer(index)) };
            }
        }
        if needs_drop::<V>() {
            for index in (0..self.pair_len).rev() {
                // SAFETY: The same prefix contains the initialized values.
                unsafe { drop_in_place(node.value_pointer(index)) };
            }
        }
    }
}

pub(crate) struct TreeStorage;

impl TreeStorage {
    // The raw unwind path follows only owning child edges. Reserved and
    // evacuated nodes have valid headers and edges, but no live payloads.
    pub(crate) fn release_shells<K, V, A: Release>(allocator: &A, root: NodeEdge<K, V>) {
        let mut guard = TreeDropGuard::new(allocator);
        if let Err(root) = guard.push(root) {
            // SAFETY: Even if the derived frame bound were invalid the
            // detached root belongs to this domain; leak descendants.
            unsafe { root.release(allocator) };
        }
    }

    pub(crate) fn clone_subtree<K, V, A: Release>(
        allocator: &A,
        source: NodePtr<K, V>,
    ) -> Result<NodeEdge<K, V>, ReserveError>
    where
        K: Clone,
        V: Clone,
    {
        let reserved = ReservedNode::try_new(allocator, source.kind())?;
        let node = reserved.node();
        let mut guard = PartialNodeGuard::new(allocator, reserved);
        let len = source.len();
        if source.is_leaf() {
            // No recursion or per-pair header stores on the leaf path.
            for index in 0..len {
                guard.clone_pair(source, index);
            }
        } else {
            // Preserve in-order cloning: each child precedes its separator.
            for index in 0..=len {
                let Some(source_child) = source.child(index) else {
                    return Err(ReserveError::CapacityOverflow);
                };
                let child = Self::clone_subtree(allocator, source_child)?;
                if let Err(child) = guard.write_child(index, child) {
                    Self::drop_subtree(allocator, child);
                    return Err(ReserveError::CapacityOverflow);
                }
                if index < len {
                    guard.clone_pair(source, index);
                }
            }
        }
        // Until this point the guard alone tracks both initialized prefixes.
        node.set_len(len);
        Ok(guard.into_node())
    }

    pub(crate) fn drop_subtree<K, V, A: Release>(allocator: &A, node: NodeEdge<K, V>) {
        let mut guard = TreeDropGuard::new(allocator);
        if let Err(node) = guard.push(node) {
            // SAFETY: The detached root is still uniquely owned despite a corrupt depth bound.
            unsafe { node.release(allocator) };
            return;
        }
        while let Some(frame) = guard.top() {
            let node = frame.node.view();
            if !node.is_leaf() && frame.next_child <= frame.key_len {
                let child_index = frame.next_child;
                let _ = guard.set_child_cursor(child_index + 1);
                if let Some(child) = node.take_child(child_index)
                    && let Err(child) = guard.push(child)
                {
                    // SAFETY: The child edge was detached; descendants may leak only on corruption.
                    unsafe { child.release(allocator) };
                }
                continue;
            }
            // For a trivial column skip the *whole* run: the cursor update
            // loop itself would otherwise survive even without drop glue.
            if needs_drop::<K>() && frame.next_key < frame.key_len {
                let index = frame.next_key;
                let _ = guard.set_key_cursor(index + 1);
                // SAFETY: The cursor advances before calling the destructor, consuming
                // this initialized key once even if the destructor unwinds.
                unsafe { drop_in_place(node.key_pointer(index)) };
                continue;
            }
            if needs_drop::<V>() && frame.next_value < frame.key_len {
                let index = frame.next_value;
                let _ = guard.set_value_cursor(index + 1);
                // SAFETY: The cursor advances before calling the destructor, consuming
                // this initialized value once even if the destructor unwinds.
                unsafe { drop_in_place(node.value_pointer(index)) };
                continue;
            }
            let Some(finished) = guard.pop() else {
                break;
            };
            // SAFETY: All initialized payloads and child edges have been consumed from this node.
            unsafe { finished.node.release(allocator) };
        }
    }
}
