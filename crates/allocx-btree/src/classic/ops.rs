use core::{borrow::Borrow, mem::MaybeUninit};

use allocx_core::{Release, ReserveError};

use crate::{
    classic::{
        filter::Resume,
        node::{Geometry, NodeEdge, NodeKind, NodePtr, ReservedNode},
        search::{SearchFrame, SearchPath, SearchResult, TreeSearch},
        storage::TreeStorage,
    },
    map::{InsertOutcome, TreeInsertError},
};

#[cfg(feature = "diagnostics")]
use crate::classic::diagnostics::BTreeDiagnostics;

struct PendingEntry<K, V> {
    key: K,
    value: V,
    right: Option<NodeEdge<K, V>>,
}

pub(crate) struct InsertionLocation<K, V> {
    node: Option<NodePtr<K, V>>,
    index: usize,
    new_len: usize,
    // A split cascade always needs one leaf followed only by internal
    // nodes (including a possible new root). No per-level array is needed.
    reservations: usize,
}

pub(crate) enum Location<K, V> {
    Occupied { node: NodePtr<K, V>, index: usize },
    Vacant(InsertionLocation<K, V>),
}

// Split preflight creates guards in exactly their consumption order: leaf,
// then internal siblings, then a possible root. Only [next, end) is live.
// A shallow split must not initialize or visit MAX_RESERVATIONS empty slots.
struct ReservationPool<'a, K, V, A: Release> {
    nodes: [MaybeUninit<ReservedNode<'a, K, V, A>>; Geometry::max_reservations()],
    next: usize,
    end: usize,
}

impl<'a, K, V, A: Release> ReservationPool<'a, K, V, A> {
    fn new() -> Self {
        Self {
            nodes: [const { MaybeUninit::uninit() }; Geometry::max_reservations()],
            next: 0,
            end: 0,
        }
    }

    fn reserve(&mut self, allocator: &'a A, kind: NodeKind) -> Result<(), ReserveError> {
        let slot = self
            .nodes
            .get_mut(self.end)
            .ok_or(ReserveError::CapacityOverflow)?;
        slot.write(ReservedNode::try_new(allocator, kind)?);
        self.end += 1;
        Ok(())
    }

    fn take(&mut self) -> Option<ReservedNode<'a, K, V, A>> {
        if self.next == self.end {
            return None;
        }
        let slot = &self.nodes[self.next];
        self.next += 1;
        // SAFETY: reserve initialized this slot before advancing end. It is
        // now outside the live interval, so no second read or drop is possible.
        Some(unsafe { slot.assume_init_read() })
    }
}

impl<K, V, A: Release> Drop for ReservationPool<'_, K, V, A> {
    fn drop(&mut self) {
        // SAFETY: only successfully reserved, unconsumed guards remain here.
        // Release cannot unwind; MaybeUninit itself does not drop its payload.
        for slot in &mut self.nodes[self.next..self.end] {
            unsafe { slot.assume_init_drop() };
        }
    }
}

pub struct TreeEditor<'a, K, V, A: Release> {
    allocator: &'a A,
    root: &'a mut Option<NodeEdge<K, V>>,
    len: &'a mut usize,
    height: &'a mut usize,
}

impl<'a, K, V, A: Release> TreeEditor<'a, K, V, A> {
    pub fn new(
        allocator: &'a A,
        root: &'a mut Option<NodeEdge<K, V>>,
        len: &'a mut usize,
        height: &'a mut usize,
    ) -> Self {
        Self {
            allocator,
            root,
            len,
            height,
        }
    }

    pub(crate) fn root(&self) -> Option<NodePtr<K, V>> {
        self.root.as_ref().map(NodeEdge::view)
    }

    pub(crate) fn len(&self) -> usize {
        *self.len
    }

    pub(crate) fn height(&self) -> usize {
        *self.height
    }

    // Entry keeps midpoint search, including on the left spine.
    pub(crate) fn locate(
        &self,
        key: &K,
        path: &mut SearchPath<K, V>,
    ) -> Result<Location<K, V>, ReserveError>
    where
        K: Ord,
    {
        self.preflight(TreeSearch::search(self.root(), key, path), path)
    }

    // Both searches record every edge before reserving split storage.
    fn preflight(
        &self,
        result: SearchResult<K, V>,
        path: &SearchPath<K, V>,
    ) -> Result<Location<K, V>, ReserveError> {
        let (node, index) = match result {
            SearchResult::Found { node, index } => return Ok(Location::Occupied { node, index }),
            SearchResult::Empty => (None, 0),
            SearchResult::Vacant { node, index } => (Some(node), index),
            SearchResult::Corrupt => return Err(ReserveError::CapacityOverflow),
        };
        let new_len = self
            .len
            .checked_add(1)
            .ok_or(ReserveError::CapacityOverflow)?;
        let mut reservations = 0;
        if let Some(mut cursor) = node {
            while cursor.len() == Geometry::max_keys() {
                let parent = path.frame_from_end(reservations);
                reservations += 1;
                let Some(frame) = parent else {
                    if *self.height >= Geometry::max_height() {
                        return Err(ReserveError::CapacityOverflow);
                    }
                    reservations += 1;
                    break;
                };
                cursor = frame.node();
            }
        } else {
            reservations = 1;
        }
        Ok(Location::Vacant(InsertionLocation {
            node,
            index,
            new_len,
            reservations,
        }))
    }

    pub(crate) fn try_insert(
        self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>>
    where
        K: Ord,
    {
        let mut path = SearchPath::new();
        let result = TreeSearch::search_for_insert(self.root(), &key, &mut path);
        match self.preflight(result, &path) {
            Ok(Location::Occupied { node, index }) => {
                // No comparisons, allocation or user code between taking
                // the initialized value and restoring the very same slot.
                let old_value = node.take_value(index);
                node.write_value(index, value);
                Ok(InsertOutcome::Replaced {
                    unused_key: key,
                    old_value,
                })
            }
            Ok(Location::Vacant(location)) => self
                .insert_vacant(location, &mut path, key, value)
                .map(|_| InsertOutcome::Inserted),
            Err(error) => Err(TreeInsertError::new(error, key, value)),
        }
    }

    // The cached location belongs to this editor. No mutation may
    // intervene between the lookup and consuming the editor here.
    #[inline]
    pub(crate) fn insert_vacant(
        self,
        location: InsertionLocation<K, V>,
        path: &mut SearchPath<K, V>,
        key: K,
        value: V,
    ) -> Result<&'a mut V, TreeInsertError<K, V>> {
        if let Some(leaf) = location.node
            && location.reservations == 0
        {
            Self::insert_at(
                leaf,
                location.index,
                PendingEntry {
                    key,
                    value,
                    right: None,
                },
            );
            *self.len = location.new_len;
            // SAFETY: This is the new initialized slot under the consumed exclusive editor.
            return Ok(unsafe { &mut *leaf.value_pointer(location.index) });
        }
        self.insert_with_reservations(location, path, key, value)
    }

    // Keep the reservation pool off the non-splitting path. Every
    // allocation, including a new root, precedes the first live write.
    #[inline(never)]
    fn insert_with_reservations(
        self,
        location: InsertionLocation<K, V>,
        path: &mut SearchPath<K, V>,
        key: K,
        value: V,
    ) -> Result<&'a mut V, TreeInsertError<K, V>> {
        let InsertionLocation {
            node,
            mut index,
            new_len,
            reservations: count,
        } = location;
        let mut reservations = ReservationPool::new();
        for level in 0..count {
            let kind = if level == 0 {
                NodeKind::Leaf
            } else {
                NodeKind::Internal
            };
            if let Err(error) = reservations.reserve(self.allocator, kind) {
                return Err(TreeInsertError::new(error, key, value));
            }
        }
        if node.is_none() {
            let Some(reserved) = reservations.take() else {
                return Err(TreeInsertError::new(
                    ReserveError::CapacityOverflow,
                    key,
                    value,
                ));
            };
            let root = reserved.node();
            root.write_key(0, key);
            root.write_value(0, value);
            root.set_len(1);
            *self.root = Some(reserved.into_node());
            *self.len = 1;
            *self.height = 0;
            // SAFETY: The published leaf is now owned by the exclusively borrowed map.
            return Ok(unsafe { &mut *root.value_pointer(0) });
        }

        let mut pending = PendingEntry {
            key,
            value,
            right: None,
        };
        // The incoming pair can itself be promoted, even through several ancestors.
        // Once it lands below the promoted median, later splits only move child edges.
        let mut destination = None;
        let Some(mut node) = node else {
            return Err(TreeInsertError::new(
                ReserveError::CapacityOverflow,
                pending.key,
                pending.value,
            ));
        };
        let slot = loop {
            if node.len() < Geometry::max_keys() {
                Self::insert_at(node, index, pending);
                break destination.unwrap_or_else(|| node.value_pointer(index));
            }
            let Some(reserved) = reservations.take() else {
                return Err(TreeInsertError::new(
                    ReserveError::CapacityOverflow,
                    pending.key,
                    pending.value,
                ));
            };
            let sibling = reserved.node();
            if destination.is_none() {
                if index < Geometry::min_keys() {
                    destination = Some(node.value_pointer(index));
                } else if index > Geometry::min_keys() {
                    destination = Some(sibling.value_pointer(index - Geometry::min_keys() - 1));
                }
            }
            let promoted = Self::split_insert(node, index, pending, reserved.into_node());
            match path.pop() {
                Some(frame) => {
                    node = frame.node();
                    index = frame.child_index();
                    pending = promoted;
                }
                None => {
                    let Some(root_guard) = reservations.take() else {
                        return Err(TreeInsertError::new(
                            ReserveError::CapacityOverflow,
                            promoted.key,
                            promoted.value,
                        ));
                    };
                    let root = root_guard.node();
                    root.write_key(0, promoted.key);
                    root.write_value(0, promoted.value);
                    if let Some(old_root) = self.root.take() {
                        let _ = root.write_child(0, old_root);
                        if let Some(right) = promoted.right {
                            let _ = root.write_child(1, right);
                        }
                    }
                    root.set_len(1);
                    *self.root = Some(root_guard.into_node());
                    *self.height += 1;
                    break destination.unwrap_or_else(|| root.value_pointer(0));
                }
            }
        };
        *self.len = new_len;
        // SAFETY: The input reached exactly one initialized slot, tracked through all
        // promotions. The editor owns the sole map borrow for the returned lifetime.
        Ok(unsafe { &mut *slot })
    }

    pub fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        let mut path = SearchPath::new();
        let SearchResult::Found {
            node: found_node,
            index,
        } = TreeSearch::search(self.root(), key, &mut path)
        else {
            return None;
        };
        self.remove_at(found_node, index, &mut path, None)
    }

    pub(crate) fn remove_at(
        &mut self,
        found_node: NodePtr<K, V>,
        index: usize,
        path: &mut SearchPath<K, V>,
        mut resume: Option<&mut Resume>,
    ) -> Option<(K, V)> {
        if found_node.is_leaf() {
            return Some(self.remove_leaf(found_node, index, path, resume));
        }

        // Validate the entire predecessor path before taking either pair.
        if !path.push(SearchFrame::new(found_node, index)) {
            return None;
        }
        let mut predecessor = found_node.child(index)?;
        while !predecessor.is_leaf() {
            let child_index = predecessor.len();
            if !path.push(SearchFrame::new(predecessor, child_index)) {
                return None;
            }
            predecessor = predecessor.child(child_index)?;
        }
        let last = predecessor.len().checked_sub(1)?;
        if let Some(gap) = resume.as_deref_mut() {
            gap.record(path, last);
        }
        let removed = (found_node.take_key(index), found_node.take_value(index));
        found_node.write_key(index, predecessor.take_key(last));
        found_node.write_value(index, predecessor.take_value(last));
        predecessor.set_len(last);
        self.finish_removal(predecessor, path, resume);
        Some(removed)
    }

    pub fn pop_first(&mut self) -> Option<(K, V)> {
        let mut node = self.root()?;
        let mut path = SearchPath::new();
        while !node.is_leaf() {
            if !path.push(SearchFrame::new(node, 0)) {
                return None;
            }
            node = node.child(0)?;
        }
        Some(self.remove_leaf(node, 0, &mut path, None))
    }

    pub fn pop_last(&mut self) -> Option<(K, V)> {
        let mut node = self.root()?;
        let mut path = SearchPath::new();
        while !node.is_leaf() {
            let child_index = node.len();
            if !path.push(SearchFrame::new(node, child_index)) {
                return None;
            }
            node = node.child(child_index)?;
        }
        let index = node.len().checked_sub(1)?;
        Some(self.remove_leaf(node, index, &mut path, None))
    }

    pub fn clear(&mut self) {
        let root = self.root.take();
        *self.len = 0;
        *self.height = 0;
        if let Some(root) = root {
            TreeStorage::drop_subtree(self.allocator, root);
        }
    }

    fn insert_at(node: NodePtr<K, V>, index: usize, pending: PendingEntry<K, V>) {
        let len = node.len();
        node.copy_keys(index, index + 1, len - index);
        node.copy_values(index, index + 1, len - index);
        if !node.is_leaf() {
            let _ = node.copy_children(index + 1, index + 2, len - index);
            if let Some(right) = pending.right {
                let _ = node.write_child(index + 1, right);
            }
        }
        node.write_key(index, pending.key);
        node.write_value(index, pending.value);
        node.set_len(len + 1);
    }

    fn split_insert(
        node: NodePtr<K, V>,
        index: usize,
        pending: PendingEntry<K, V>,
        sibling: NodeEdge<K, V>,
    ) -> PendingEntry<K, V> {
        #[cfg(feature = "diagnostics")]
        BTreeDiagnostics::record_split();
        if node.is_leaf() {
            Self::split_leaf(node, index, pending, sibling)
        } else {
            Self::split_internal(node, index, pending, sibling)
        }
    }

    fn split_leaf(
        node: NodePtr<K, V>,
        index: usize,
        pending: PendingEntry<K, V>,
        sibling: NodeEdge<K, V>,
    ) -> PendingEntry<K, V> {
        let edge = sibling;
        let sibling = edge.view();
        let promoted = if index < Geometry::min_keys() {
            sibling.move_keys_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            sibling.move_values_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            let key = node.take_key(Geometry::min_keys() - 1);
            let value = node.take_value(Geometry::min_keys() - 1);
            node.copy_keys(index, index + 1, Geometry::min_keys() - 1 - index);
            node.copy_values(index, index + 1, Geometry::min_keys() - 1 - index);
            node.write_key(index, pending.key);
            node.write_value(index, pending.value);
            (key, value)
        } else if index == Geometry::min_keys() {
            sibling.move_keys_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            sibling.move_values_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            (pending.key, pending.value)
        } else {
            sibling.move_keys_from(
                node,
                Geometry::min_keys() + 1,
                0,
                Geometry::max_keys() - Geometry::min_keys() - 1,
            );
            sibling.move_values_from(
                node,
                Geometry::min_keys() + 1,
                0,
                Geometry::max_keys() - Geometry::min_keys() - 1,
            );
            let key = node.take_key(Geometry::min_keys());
            let value = node.take_value(Geometry::min_keys());
            let sibling_index = index - Geometry::min_keys() - 1;
            sibling.copy_keys(
                sibling_index,
                sibling_index + 1,
                Geometry::min_keys() - sibling_index,
            );
            sibling.copy_values(
                sibling_index,
                sibling_index + 1,
                Geometry::min_keys() - sibling_index,
            );
            sibling.write_key(sibling_index, pending.key);
            sibling.write_value(sibling_index, pending.value);
            (key, value)
        };
        node.set_len(Geometry::min_keys());
        sibling.set_len(Geometry::max_keys() - Geometry::min_keys());
        PendingEntry {
            key: promoted.0,
            value: promoted.1,
            right: Some(edge),
        }
    }

    fn split_internal(
        node: NodePtr<K, V>,
        index: usize,
        pending: PendingEntry<K, V>,
        sibling: NodeEdge<K, V>,
    ) -> PendingEntry<K, V> {
        let edge = sibling;
        let sibling = edge.view();
        let promoted = if index < Geometry::min_keys() {
            sibling.move_keys_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            sibling.move_values_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            let key = node.take_key(Geometry::min_keys() - 1);
            let value = node.take_value(Geometry::min_keys() - 1);
            node.copy_keys(index, index + 1, Geometry::min_keys() - 1 - index);
            node.copy_values(index, index + 1, Geometry::min_keys() - 1 - index);
            node.write_key(index, pending.key);
            node.write_value(index, pending.value);
            let _ = sibling.move_children_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() + 1 - Geometry::min_keys(),
            );
            let _ = node.copy_children(index + 1, index + 2, Geometry::min_keys() - 1 - index);
            if let Some(right) = pending.right {
                let _ = node.write_child(index + 1, right);
            }
            (key, value)
        } else if index == Geometry::min_keys() {
            sibling.move_keys_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            sibling.move_values_from(
                node,
                Geometry::min_keys(),
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            let _ = sibling.move_children_from(
                node,
                Geometry::min_keys() + 1,
                1,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            if let Some(right) = pending.right {
                let _ = sibling.write_child(0, right);
            }
            (pending.key, pending.value)
        } else {
            sibling.move_keys_from(
                node,
                Geometry::min_keys() + 1,
                0,
                Geometry::max_keys() - Geometry::min_keys() - 1,
            );
            sibling.move_values_from(
                node,
                Geometry::min_keys() + 1,
                0,
                Geometry::max_keys() - Geometry::min_keys() - 1,
            );
            let key = node.take_key(Geometry::min_keys());
            let value = node.take_value(Geometry::min_keys());
            let sibling_index = index - Geometry::min_keys() - 1;
            sibling.copy_keys(
                sibling_index,
                sibling_index + 1,
                Geometry::min_keys() - sibling_index,
            );
            sibling.copy_values(
                sibling_index,
                sibling_index + 1,
                Geometry::min_keys() - sibling_index,
            );
            sibling.write_key(sibling_index, pending.key);
            sibling.write_value(sibling_index, pending.value);
            let _ = sibling.move_children_from(
                node,
                Geometry::min_keys() + 1,
                0,
                Geometry::max_keys() - Geometry::min_keys(),
            );
            let right_index = index - Geometry::min_keys();
            let _ = sibling.copy_children(
                right_index,
                right_index + 1,
                Geometry::max_keys() - Geometry::min_keys() - right_index,
            );
            if let Some(right) = pending.right {
                let _ = sibling.write_child(right_index, right);
            }
            (key, value)
        };
        node.set_len(Geometry::min_keys());
        sibling.set_len(Geometry::max_keys() - Geometry::min_keys());
        PendingEntry {
            key: promoted.0,
            value: promoted.1,
            right: Some(edge),
        }
    }

    fn remove_leaf(
        &mut self,
        leaf: NodePtr<K, V>,
        index: usize,
        path: &mut SearchPath<K, V>,
        mut resume: Option<&mut Resume>,
    ) -> (K, V) {
        if let Some(gap) = resume.as_deref_mut() {
            gap.record(path, index);
        }
        let last = leaf.len() - 1;
        let removed = (leaf.take_key(index), leaf.take_value(index));
        if index != last {
            leaf.copy_keys(index + 1, index, last - index);
            leaf.copy_values(index + 1, index, last - index);
        }
        leaf.set_len(last);
        self.finish_removal(leaf, path, resume);
        removed
    }

    #[inline]
    fn finish_removal(
        &mut self,
        leaf: NodePtr<K, V>,
        path: &mut SearchPath<K, V>,
        resume: Option<&mut Resume>,
    ) {
        *self.len -= 1;
        // Most removals don't underflow. Only enter the ancestor loop
        // when an edge might change (including an empty root leaf).
        if leaf.len() < Geometry::min_keys() {
            self.repair_underflow(leaf, path, resume);
        }
    }

    fn repair_underflow(
        &mut self,
        mut node: NodePtr<K, V>,
        path: &mut SearchPath<K, V>,
        mut resume: Option<&mut Resume>,
    ) {
        let mut level = 0;
        loop {
            let Some(root) = self.root() else {
                return;
            };
            if node.ptr_eq(root) {
                if node.len() == 0 {
                    self.collapse_root();
                }
                return;
            }
            if node.len() >= Geometry::min_keys() {
                return;
            }
            let Some(frame) = path.pop() else {
                return;
            };
            let parent = frame.node();
            let index = frame.child_index();
            if index > 0
                && let Some(left) = parent.child(index - 1)
                && left.len() > Geometry::min_keys()
            {
                #[cfg(feature = "diagnostics")]
                BTreeDiagnostics::record_borrow();
                if let Some(gap) = resume.as_deref_mut() {
                    gap.prepend(level, 1, false);
                }
                Self::rotate_from_left(parent, index, left, node);
                return;
            }
            if index < parent.len()
                && let Some(right) = parent.child(index + 1)
                && right.len() > Geometry::min_keys()
            {
                #[cfg(feature = "diagnostics")]
                BTreeDiagnostics::record_borrow();
                Self::rotate_from_right(parent, index, node, right);
                return;
            }
            if index > 0 {
                if let Some(left) = parent.child(index - 1) {
                    if let Some(gap) = resume.as_deref_mut() {
                        gap.prepend(level, left.len() + 1, true);
                    }
                    Self::merge_at(parent, index - 1, left, node, self.allocator);
                }
            } else if let Some(right) = parent.child(index + 1) {
                Self::merge_at(parent, index, node, right, self.allocator);
            }
            node = parent;
            level += 1;
        }
    }

    fn rotate_from_left(
        parent: NodePtr<K, V>,
        index: usize,
        left: NodePtr<K, V>,
        current: NodePtr<K, V>,
    ) {
        let left_len = left.len();
        let current_len = current.len();
        current.copy_keys(0, 1, current_len);
        current.copy_values(0, 1, current_len);
        current.write_key(0, parent.take_key(index - 1));
        current.write_value(0, parent.take_value(index - 1));
        parent.write_key(index - 1, left.take_key(left_len - 1));
        parent.write_value(index - 1, left.take_value(left_len - 1));
        if !current.is_leaf() {
            let _ = current.copy_children(0, 1, current_len + 1);
            if let Some(child) = left.take_child(left_len) {
                let _ = current.write_child(0, child);
            }
        }
        left.set_len(left_len - 1);
        current.set_len(current_len + 1);
    }

    fn rotate_from_right(
        parent: NodePtr<K, V>,
        index: usize,
        current: NodePtr<K, V>,
        right: NodePtr<K, V>,
    ) {
        let right_len = right.len();
        let current_len = current.len();
        current.write_key(current_len, parent.take_key(index));
        current.write_value(current_len, parent.take_value(index));
        parent.write_key(index, right.take_key(0));
        parent.write_value(index, right.take_value(0));
        right.copy_keys(1, 0, right_len - 1);
        right.copy_values(1, 0, right_len - 1);
        if !current.is_leaf() {
            if let Some(child) = right.take_child(0) {
                let _ = current.write_child(current_len + 1, child);
            }
            let _ = right.copy_children(1, 0, right_len);
        }
        current.set_len(current_len + 1);
        right.set_len(right_len - 1);
    }

    fn merge_at(
        parent: NodePtr<K, V>,
        index: usize,
        left: NodePtr<K, V>,
        right: NodePtr<K, V>,
        allocator: &A,
    ) {
        #[cfg(feature = "diagnostics")]
        BTreeDiagnostics::record_merge();
        let parent_len = parent.len();
        let left_len = left.len();
        let right_len = right.len();
        left.write_key(left_len, parent.take_key(index));
        left.write_value(left_len, parent.take_value(index));
        left.move_keys_from(right, 0, left_len + 1, right_len);
        left.move_values_from(right, 0, left_len + 1, right_len);
        if !left.is_leaf() {
            let _ = left.move_children_from(right, 0, left_len + 1, right_len + 1);
        }
        left.set_len(left_len + right_len + 1);
        parent.copy_keys(index + 1, index, parent_len - index - 1);
        parent.copy_values(index + 1, index, parent_len - index - 1);
        let removed = parent.take_child(index + 1).expect("internal parent");
        let _ = parent.copy_children(index + 2, index + 1, parent_len - index - 1);
        parent.set_len(parent_len - 1);
        // SAFETY: The right node's initialized entries and children were moved into left and its
        // owning edge was removed from parent before this exact block is released.
        unsafe { removed.release(allocator) };
    }

    fn collapse_root(&mut self) {
        let Some(root) = self.root() else {
            *self.len = 0;
            *self.height = 0;
            return;
        };
        if root.len() != 0 {
            return;
        }
        let removed = self.root.take().expect("root checked above");
        if root.is_leaf() {
            *self.len = 0;
            *self.height = 0;
        } else {
            *self.root = root.take_child(0);
            *self.height = self.height.saturating_sub(1);
        }
        // SAFETY: An empty leaf or zero-key internal root has been detached and its only child,
        // when present, has been transferred to the map root.
        unsafe { removed.release(self.allocator) };
    }
}
