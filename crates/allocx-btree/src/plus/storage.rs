use core::{
    mem::{MaybeUninit, needs_drop},
    ptr::drop_in_place,
};

use allocx_core::{Release, ReserveError};

use crate::plus::node::{
    BoundaryRef, Geometry, LeafPtr, NodeEdge, NodeKind, NodePtr, ReservedNode,
};

pub(crate) struct TreeStorage;

struct CloneFrame<K, V> {
    source: NodePtr<K, V>,
    target: NodeEdge<K, V>,
    next_child: usize,
    first_leaf: Option<LeafPtr<K, V>>,
}

struct CloneGuard<'a, K, V, A: Release> {
    allocator: &'a A,
    frames: [MaybeUninit<CloneFrame<K, V>>; Geometry::max_height() + 1],
    depth: usize,
    last_leaf: Option<LeafPtr<K, V>>,
}

impl<'a, K, V, A: Release> CloneGuard<'a, K, V, A> {
    fn new(allocator: &'a A) -> Self {
        Self {
            allocator,
            frames: [const { MaybeUninit::uninit() }; Geometry::max_height() + 1],
            depth: 0,
            last_leaf: None,
        }
    }

    fn push(&mut self, frame: CloneFrame<K, V>) -> Result<(), NodeEdge<K, V>> {
        let Some(slot) = self.frames.get_mut(self.depth) else {
            return Err(frame.target);
        };
        slot.write(frame);
        self.depth += 1;
        Ok(())
    }

    fn top(&self) -> Option<&CloneFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below depth was initialized by push and has not been popped.
        Some(unsafe { frame.assume_init_ref() })
    }

    fn pop(&mut self) -> Option<CloneFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        self.depth = index;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below the old depth was initialized by push.
        Some(unsafe { frame.assume_init_read() })
    }

    // The completed child has already been popped. Transfer its edge to the
    // parent only after validating the boundary and destination, or give it back.
    fn attach_child(&mut self, child: CloneFrame<K, V>) -> Result<(), NodeEdge<K, V>> {
        let Some(index) = self.depth.checked_sub(1) else {
            return Err(child.target);
        };
        let Some(first) = child.first_leaf else {
            return Err(child.target);
        };
        // SAFETY: The remaining top frame is the initialized parent.
        let parent = unsafe { self.frames[index].assume_init_mut() };
        let Some(internal) = parent.target.view().internal() else {
            return Err(child.target);
        };
        let child_index = parent.next_child;
        if child_index >= Geometry::max_internal_children() {
            return Err(child.target);
        }
        if child_index > 0 {
            // SAFETY: Every completed child contains initialized entries.
            let boundary = unsafe { BoundaryRef::from_leaf(first) };
            if !internal.write_boundary(child_index - 1, boundary) {
                return Err(child.target);
            }
        }
        internal.write_child(child_index, child.target)?;
        if child_index == 0 {
            parent.first_leaf = Some(first);
        }
        internal.set_len(child_index);
        parent.next_child += 1;
        Ok(())
    }

    fn finish(
        &mut self,
        first_leaf: LeafPtr<K, V>,
    ) -> Result<Option<NodeEdge<K, V>>, ReserveError> {
        let mut completed = self.pop().ok_or(ReserveError::CapacityOverflow)?;
        if self.depth == 0 {
            return Ok(Some(completed.target));
        }
        completed.first_leaf = Some(first_leaf);
        if let Err(edge) = self.attach_child(completed) {
            TreeStorage::drop_subtree(self.allocator, edge);
            return Err(ReserveError::CapacityOverflow);
        }
        Ok(None)
    }
}

impl<K, V, A: Release> Drop for CloneGuard<'_, K, V, A> {
    fn drop(&mut self) {
        while let Some(frame) = self.pop() {
            TreeStorage::drop_subtree(self.allocator, frame.target);
        }
    }
}

struct DropFrame<K, V> {
    node: NodeEdge<K, V>,
    next_child: usize,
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
            node,
            next_child: 0,
        });
        self.depth += 1;
        Ok(())
    }

    fn top(&self) -> Option<&DropFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below depth was initialized by push and has not been popped.
        Some(unsafe { frame.assume_init_ref() })
    }

    fn set_next_child(&mut self, cursor: usize) {
        let Some(index) = self.depth.checked_sub(1) else {
            return;
        };
        let Some(frame) = self.frames.get_mut(index) else {
            return;
        };
        // SAFETY: The top frame remains initialized while its index is below depth.
        let frame = unsafe { frame.assume_init_mut() };
        frame.next_child = cursor;
    }

    fn pop(&mut self) -> Option<DropFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        self.depth = index;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below the old depth was initialized by push.
        Some(unsafe { frame.assume_init_read() })
    }

    fn child_count(internal_len: usize) -> usize {
        if internal_len == Geometry::partial_empty_internal_len() {
            0
        } else {
            internal_len + 1
        }
    }

    fn drain(&mut self) {
        while let Some(frame) = self.top() {
            if let Some(internal) = frame.node.view().internal() {
                let child_count = Self::child_count(internal.len());
                if frame.next_child < child_count {
                    let child_index = frame.next_child;
                    self.set_next_child(child_index + 1);
                    if let Some(child) = internal.take_child(child_index)
                        && let Err(child) = self.push(child)
                    {
                        // SAFETY: A corrupt height can only leak descendants,
                        // never return a detached edge to its former parent.
                        unsafe { child.release(self.allocator) };
                    }
                    continue;
                }
            } else if let Some(leaf) = frame.node.view().leaf() {
                let key_drops = needs_drop::<K>();
                let value_drops = needs_drop::<V>();
                if key_drops || value_drops {
                    let mut index = 0;
                    while index < leaf.len() {
                        if key_drops {
                            // SAFETY: The owning leaf has initialized keys below its length, and
                            // the loop visits every logical slot once before the node is released.
                            unsafe { drop_in_place(leaf.key_pointer(index)) };
                        }
                        if value_drops {
                            // SAFETY: The owning leaf has initialized values below its length, and
                            // the loop visits every logical slot once before the node is released.
                            unsafe { drop_in_place(leaf.value_pointer(index)) };
                        }
                        index += 1;
                    }
                }
            }
            if let Some(finished) = self.pop() {
                // SAFETY: All child edges and payloads in this node were consumed before release.
                unsafe { finished.node.release(self.allocator) };
            }
        }
    }
}

impl<K, V, A: Release> Drop for TreeDropGuard<'_, K, V, A> {
    fn drop(&mut self) {
        while let Some(frame) = self.top() {
            if let Some(internal) = frame.node.view().internal() {
                let child_count = Self::child_count(internal.len());
                if frame.next_child < child_count {
                    let child_index = frame.next_child;
                    self.set_next_child(child_index + 1);
                    if let Some(child) = internal.take_child(child_index)
                        && let Err(child) = self.push(child)
                    {
                        // SAFETY: A corrupt height can only leak descendants,
                        // never return a detached edge to its former parent.
                        unsafe { child.release(self.allocator) };
                    }
                    continue;
                }
            }
            if let Some(finished) = self.pop() {
                // SAFETY: Unwind cleanup releases raw node storage without invoking another user
                // destructor; unprocessed payloads are intentionally leaked.
                unsafe { finished.node.release(self.allocator) };
            }
        }
    }
}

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
        let mut guard = CloneGuard::new(allocator);
        let root = Self::reserve_clone_node(allocator, source)?;
        if let Err(root) = guard.push(CloneFrame {
            source,
            target: root,
            next_child: 0,
            first_leaf: None,
        }) {
            // SAFETY: The root node is empty and remains uniquely owned after the depth check.
            unsafe { root.release(allocator) };
            return Err(ReserveError::CapacityOverflow);
        }

        while let Some(frame) = guard.top() {
            if let (Some(source_leaf), Some(target_leaf)) =
                (frame.source.leaf(), frame.target.view().leaf())
            {
                if source_leaf.len() > Geometry::max_leaf_entries() {
                    return Err(ReserveError::CapacityOverflow);
                }
                let mut index = 0;
                while index < source_leaf.len() {
                    // SAFETY: Source entries are initialized for every index below its length.
                    // Both clones are prepared before either target slot becomes initialized, so
                    // a value clone panic drops the temporary key instead of leaking it.
                    let (key, value) = unsafe {
                        (
                            (&*source_leaf.key_pointer(index)).clone(),
                            (&*source_leaf.value_pointer(index)).clone(),
                        )
                    };
                    // SAFETY: The target leaf is fresh and this appends to its initialized prefix.
                    unsafe { target_leaf.append_clone_entry(key, value) };
                    index += 1;
                }
                target_leaf.finish_clone();
                target_leaf.set_previous(guard.last_leaf);
                target_leaf.set_next(None);
                if let Some(previous) = guard.last_leaf {
                    previous.set_next(Some(target_leaf));
                }
                guard.last_leaf = Some(target_leaf);
                if let Some(root) = guard.finish(target_leaf)? {
                    return Ok(root);
                }
                continue;
            }

            let (Some(source_internal), Some(_)) =
                (frame.source.internal(), frame.target.view().internal())
            else {
                return Err(ReserveError::CapacityOverflow);
            };
            let source_len = source_internal.len();
            if source_len == 0 || source_len >= Geometry::max_internal_children() {
                return Err(ReserveError::CapacityOverflow);
            }
            let child_count = source_len + 1;
            if frame.next_child < child_count {
                let Some(source_child) = source_internal.child(frame.next_child) else {
                    return Err(ReserveError::CapacityOverflow);
                };
                let target_child = Self::reserve_clone_node(allocator, source_child)?;
                if let Err(target_child) = guard.push(CloneFrame {
                    source: source_child,
                    target: target_child,
                    next_child: 0,
                    first_leaf: None,
                }) {
                    // SAFETY: The unattached child reservation remains uniquely owned here.
                    unsafe { target_child.release(allocator) };
                    return Err(ReserveError::CapacityOverflow);
                }
                continue;
            }

            let first = frame.first_leaf.ok_or(ReserveError::CapacityOverflow)?;
            if let Some(root) = guard.finish(first)? {
                return Ok(root);
            }
        }
        Err(ReserveError::CapacityOverflow)
    }

    fn reserve_clone_node<K, V, A: Release>(
        allocator: &A,
        source: NodePtr<K, V>,
    ) -> Result<NodeEdge<K, V>, ReserveError> {
        let kind = if source.is_leaf() {
            NodeKind::Leaf
        } else {
            NodeKind::Internal
        };
        let reserved = ReservedNode::<K, V, A>::try_new(allocator, kind)?;
        let node = reserved.into_node();
        if let Some(internal) = node.view().internal() {
            internal.set_len(Geometry::partial_empty_internal_len());
        }
        Ok(node)
    }

    pub(crate) fn drop_subtree<K, V, A: Release>(allocator: &A, root: NodeEdge<K, V>) {
        let mut guard = TreeDropGuard::new(allocator);
        if let Err(root) = guard.push(root) {
            // SAFETY: The detached root is still uniquely owned if the derived depth bound fails.
            unsafe { root.release(allocator) };
        } else {
            guard.drain();
        }
    }
}
