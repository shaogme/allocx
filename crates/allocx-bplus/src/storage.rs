use core::{
    mem::{MaybeUninit, needs_drop},
    ptr::drop_in_place,
};

use allocx_core::{Release, ReserveError};

use crate::node::{
    BoundaryRef, LeafPtr, MAX_HEIGHT, MAX_INTERNAL_CHILDREN, MAX_LEAF_ENTRIES, NodeKind, NodePtr,
    PARTIAL_EMPTY_INTERNAL_LEN, ReservedNode,
};

pub(crate) struct TreeStorage;

struct CloneFrame<K, V> {
    source: NodePtr<K, V>,
    target: NodePtr<K, V>,
    next_child: usize,
    first_leaf: Option<LeafPtr<K, V>>,
}

impl<K, V> Copy for CloneFrame<K, V> {}

impl<K, V> Clone for CloneFrame<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

struct CloneGuard<'a, K, V, A: Release> {
    allocator: &'a A,
    frames: [MaybeUninit<CloneFrame<K, V>>; MAX_HEIGHT + 1],
    depth: usize,
    last_leaf: Option<LeafPtr<K, V>>,
}

impl<'a, K, V, A: Release> CloneGuard<'a, K, V, A> {
    fn new(allocator: &'a A) -> Self {
        Self {
            allocator,
            frames: [const { MaybeUninit::uninit() }; MAX_HEIGHT + 1],
            depth: 0,
            last_leaf: None,
        }
    }

    fn push(&mut self, frame: CloneFrame<K, V>) -> bool {
        let Some(slot) = self.frames.get_mut(self.depth) else {
            return false;
        };
        slot.write(frame);
        self.depth += 1;
        true
    }

    fn top(&self) -> Option<CloneFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below depth was initialized by push and has not been popped.
        Some(unsafe { *frame.assume_init_ref() })
    }

    fn pop(&mut self) -> Option<CloneFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        self.depth = index;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below the old depth was initialized by push.
        Some(unsafe { frame.assume_init_read() })
    }

    fn attach_child(&mut self, child: CloneFrame<K, V>) -> bool {
        let Some(parent_index) = self.depth.checked_sub(2) else {
            return false;
        };
        let Some(parent_frame) = self.frames.get_mut(parent_index) else {
            return false;
        };
        // SAFETY: Every frame below depth was initialized by push and has not been popped.
        let parent = unsafe { parent_frame.assume_init_mut() };
        let Some(internal) = parent.target.internal() else {
            return false;
        };
        let child_index = parent.next_child;
        if child_index >= MAX_INTERNAL_CHILDREN || child.first_leaf.is_none() {
            return false;
        }
        if child_index == 0 {
            if !internal.write_child(0, child.target) {
                return false;
            }
            internal.set_len(0);
            parent.first_leaf = child.first_leaf;
        } else {
            let Some(first_leaf) = child.first_leaf else {
                return false;
            };
            // SAFETY: Every cloned child subtree contains initialized entries, and its first
            // cloned key remains owned by the target tree.
            let boundary = unsafe { BoundaryRef::from_leaf(first_leaf) };
            if !internal.write_boundary(child_index - 1, boundary)
                || !internal.write_child(child_index, child.target)
            {
                return false;
            }
            internal.set_len(child_index);
        }
        parent.next_child += 1;
        true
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
    node: NodePtr<K, V>,
    next_child: usize,
}

impl<K, V> Copy for DropFrame<K, V> {}

impl<K, V> Clone for DropFrame<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

struct TreeDropGuard<'a, K, V, A: Release> {
    allocator: &'a A,
    frames: [MaybeUninit<DropFrame<K, V>>; MAX_HEIGHT + 1],
    depth: usize,
}

impl<'a, K, V, A: Release> TreeDropGuard<'a, K, V, A> {
    fn new(allocator: &'a A) -> Self {
        Self {
            allocator,
            frames: [const { MaybeUninit::uninit() }; MAX_HEIGHT + 1],
            depth: 0,
        }
    }

    fn push(&mut self, node: NodePtr<K, V>) -> bool {
        let Some(slot) = self.frames.get_mut(self.depth) else {
            return false;
        };
        slot.write(DropFrame {
            node,
            next_child: 0,
        });
        self.depth += 1;
        true
    }

    fn top(&self) -> Option<DropFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below depth was initialized by push and has not been popped.
        Some(unsafe { *frame.assume_init_ref() })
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
        if internal_len == PARTIAL_EMPTY_INTERNAL_LEN {
            0
        } else {
            internal_len + 1
        }
    }

    fn drain(&mut self) {
        while let Some(frame) = self.top() {
            if let Some(internal) = frame.node.internal() {
                let child_count = Self::child_count(internal.len());
                if frame.next_child < child_count {
                    let child_index = frame.next_child;
                    self.set_next_child(child_index + 1);
                    if let Some(child) = internal.take_child(child_index) {
                        let _ = self.push(child);
                    }
                    continue;
                }
            } else if let Some(leaf) = frame.node.leaf() {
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
            if let Some(internal) = frame.node.internal() {
                let child_count = Self::child_count(internal.len());
                if frame.next_child < child_count {
                    let child_index = frame.next_child;
                    self.set_next_child(child_index + 1);
                    if let Some(child) = internal.take_child(child_index) {
                        let _ = self.push(child);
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
    pub(crate) fn release_shells<K, V, A: Release>(allocator: &A, root: NodePtr<K, V>) {
        let mut guard = TreeDropGuard::new(allocator);
        if !guard.push(root) {
            // SAFETY: Even if the derived frame bound were invalid the
            // detached root belongs to this domain; leak descendants.
            unsafe { root.release(allocator) };
        }
    }

    pub(crate) fn clone_subtree<K, V, A: Release>(
        allocator: &A,
        source: NodePtr<K, V>,
    ) -> Result<NodePtr<K, V>, ReserveError>
    where
        K: Clone,
        V: Clone,
    {
        let mut guard = CloneGuard::new(allocator);
        let root = Self::reserve_clone_node(allocator, source)?;
        if !guard.push(CloneFrame {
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
                (frame.source.leaf(), frame.target.leaf())
            {
                if source_leaf.len() > MAX_LEAF_ENTRIES {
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
                let Some(completed) = guard.top() else {
                    return Err(ReserveError::CapacityOverflow);
                };
                if guard.depth == 1 {
                    guard.pop();
                    return Ok(completed.target);
                }
                if !guard.attach_child(CloneFrame {
                    first_leaf: Some(target_leaf),
                    ..completed
                }) {
                    return Err(ReserveError::CapacityOverflow);
                }
                guard.pop();
                continue;
            }

            let (Some(source_internal), Some(_)) =
                (frame.source.internal(), frame.target.internal())
            else {
                return Err(ReserveError::CapacityOverflow);
            };
            let source_len = source_internal.len();
            if source_len == 0 || source_len >= MAX_INTERNAL_CHILDREN {
                return Err(ReserveError::CapacityOverflow);
            }
            let child_count = source_len + 1;
            if frame.next_child < child_count {
                let Some(source_child) = source_internal.child(frame.next_child) else {
                    return Err(ReserveError::CapacityOverflow);
                };
                let target_child = Self::reserve_clone_node(allocator, source_child)?;
                if !guard.push(CloneFrame {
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

            if frame.first_leaf.is_none() {
                return Err(ReserveError::CapacityOverflow);
            }
            let Some(completed) = guard.top() else {
                return Err(ReserveError::CapacityOverflow);
            };
            if guard.depth == 1 {
                guard.pop();
                return Ok(completed.target);
            }
            if !guard.attach_child(completed) {
                return Err(ReserveError::CapacityOverflow);
            }
            guard.pop();
        }
        Err(ReserveError::CapacityOverflow)
    }

    fn reserve_clone_node<K, V, A: Release>(
        allocator: &A,
        source: NodePtr<K, V>,
    ) -> Result<NodePtr<K, V>, ReserveError> {
        let kind = if source.is_leaf() {
            NodeKind::Leaf
        } else {
            NodeKind::Internal
        };
        let reserved = ReservedNode::<K, V, A>::try_new(allocator, kind)?;
        let node = reserved.into_node();
        if let Some(internal) = node.internal() {
            internal.set_len(PARTIAL_EMPTY_INTERNAL_LEN);
        }
        Ok(node)
    }

    pub(crate) fn drop_subtree<K, V, A: Release>(allocator: &A, root: NodePtr<K, V>) {
        let mut guard = TreeDropGuard::new(allocator);
        if guard.push(root) {
            guard.drain();
        } else {
            // SAFETY: The detached root is still uniquely owned if the derived depth bound fails.
            unsafe { root.release(allocator) };
        }
    }
}
