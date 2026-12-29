use core::{
    borrow::Borrow,
    mem::{replace, size_of},
};

use allocx_core::{Release, ReserveError};

use crate::{
    map::{InsertOutcome, TreeInsertError},
    plus::{
        node::{
            BoundaryRef, Geometry, InternalPtr, LeafPtr, NodeEdge, NodeKind, NodePtr, ReservedNode,
        },
        ops::TreeOps,
        prepared_insertion::{
            OccupiedLocation, PreparedEntry, PreparedInsertion, PreparedInsertionParts,
        },
        search::{
            InsertSearchResult, RemovalPath, SearchFrame, SearchPath, SearchResult, TreeSearch,
        },
        storage::TreeStorage,
    },
};

#[cfg(feature = "diagnostics")]
use crate::plus::diagnostics::BPlusDiagnostics;

const SMALL_INSERT_PAYLOAD_LIMIT: usize = 512;

enum UnderflowRepair {
    Stop,
    Propagate,
}

pub(crate) struct TreeEditor<'a, K, V, A: Release> {
    allocator: &'a A,
    root: &'a mut Option<NodeEdge<K, V>>,
    len: &'a mut usize,
    height: &'a mut usize,
}

impl<'a, K, V, A: Release> TreeEditor<'a, K, V, A> {
    pub(crate) fn new(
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

    pub(crate) fn allocator(&self) -> &'a A {
        self.allocator
    }

    fn root_view(&self) -> Option<NodePtr<K, V>> {
        self.root.as_ref().map(NodeEdge::view)
    }

    pub(crate) fn root_mut(&mut self) -> &mut Option<NodeEdge<K, V>> {
        self.root
    }

    pub(crate) fn len_mut(&mut self) -> &mut usize {
        self.len
    }

    pub(crate) fn height_mut(&mut self) -> &mut usize {
        self.height
    }

    pub(crate) fn try_insert(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>>
    where
        K: Ord,
    {
        if size_of::<K>().saturating_add(size_of::<V>()) <= SMALL_INSERT_PAYLOAD_LIMIT {
            return self.try_insert_without_path(key, value);
        }
        if self.root.is_none() {
            return self.insert_first_large(key, value);
        }
        let editor = TreeEditor::new(
            self.allocator,
            &mut *self.root,
            &mut *self.len,
            &mut *self.height,
        );
        let search = TreeSearch::search_for_insert(editor.root_view(), &key);
        let prepared = editor.prepare_entry_from_search(key, search);
        match prepared {
            Ok(PreparedEntry::Occupied {
                unused_key,
                mut location,
            }) => Ok(InsertOutcome::Replaced {
                unused_key,
                old_value: location.replace(value),
            }),
            Ok(PreparedEntry::Vacant(insertion)) => match insertion.try_insert(value) {
                Ok(_) => Ok(InsertOutcome::Inserted),
                Err(error) => Err(TreeInsertError::new(error.error, error.key, error.value)),
            },
            Err((error, key)) => Err(TreeInsertError::new(error, key, value)),
        }
    }

    // An empty tree cannot split. Do not put a wide input through the prepared
    // path and several by-value error buffers just to create its first leaf.
    #[cold]
    fn insert_first_large(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>> {
        let reserved = match ReservedNode::try_new(self.allocator, NodeKind::Leaf) {
            Ok(node) => node,
            Err(error) => return Err(TreeInsertError::new(error, key, value)),
        };
        let leaf = reserved.node().leaf().expect("leaf reservation");
        // SAFETY: The reserved leaf has one owner and no initialized entries.
        unsafe { leaf.insert_entry(0, key, value) };
        *self.root = Some(reserved.into_node());
        *self.len = 1;
        *self.height = 0;
        Ok(InsertOutcome::Inserted)
    }

    fn try_insert_without_path(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>>
    where
        K: Ord,
    {
        let editor = TreeEditor::new(
            self.allocator,
            &mut *self.root,
            &mut *self.len,
            &mut *self.height,
        );
        let search = match TreeSearch::search_for_insert_without_path(editor.root_view(), &key) {
            InsertSearchResult::Found { leaf, index } => {
                // SAFETY: The successful search identifies an initialized slot under the
                // exclusive map borrow.
                let old_value = unsafe { replace(&mut *leaf.value_pointer(index), value) };
                return Ok(InsertOutcome::Replaced {
                    unused_key: key,
                    old_value,
                });
            }
            InsertSearchResult::Vacant { leaf, index }
                if leaf.len() < Geometry::max_leaf_entries() =>
            {
                let Some(new_len) = (*editor.len).checked_add(1) else {
                    return Err(TreeInsertError::new(
                        ReserveError::CapacityOverflow,
                        key,
                        value,
                    ));
                };
                // Boundary refs target the leaf and observe its new first key without path edits.
                // SAFETY: The search result identifies a vacant index in this non-full leaf.
                unsafe { TreeOps::insert_leaf(leaf, index, key, value) };
                *editor.len = new_len;
                return Ok(InsertOutcome::Inserted);
            }
            InsertSearchResult::Vacant { .. } => {
                TreeSearch::search_for_insert(editor.root_view(), &key)
            }
            InsertSearchResult::Empty => SearchResult::Empty,
            InsertSearchResult::Corrupt => {
                return Err(TreeInsertError::new(
                    ReserveError::CapacityOverflow,
                    key,
                    value,
                ));
            }
        };
        let prepared = editor.prepare_entry_from_search(key, search);
        match prepared {
            Ok(PreparedEntry::Occupied {
                unused_key,
                mut location,
            }) => Ok(InsertOutcome::Replaced {
                unused_key,
                old_value: location.replace(value),
            }),
            Ok(PreparedEntry::Vacant(insertion)) => match insertion.try_insert(value) {
                Ok(_) => Ok(InsertOutcome::Inserted),
                Err(error) => Err(TreeInsertError::new(error.error, error.key, error.value)),
            },
            Err((error, key)) => Err(TreeInsertError::new(error, key, value)),
        }
    }

    pub(crate) fn try_prepare_entry(
        self,
        key: K,
    ) -> Result<PreparedEntry<'a, K, V, A>, (ReserveError, K)>
    where
        K: Ord,
    {
        let search = TreeSearch::search(self.root_view(), &key);
        self.prepare_entry_from_search(key, search)
    }

    fn prepare_entry_from_search(
        self,
        key: K,
        search: SearchResult<K, V>,
    ) -> Result<PreparedEntry<'a, K, V, A>, (ReserveError, K)>
    where
        K: Ord,
    {
        match search {
            SearchResult::Found {
                leaf, index, path, ..
            } => Ok(PreparedEntry::Occupied {
                unused_key: key,
                location: OccupiedLocation::new(self, leaf, index, path),
            }),
            SearchResult::Empty => {
                let editor = Self {
                    allocator: self.allocator,
                    root: self.root,
                    len: self.len,
                    height: self.height,
                };
                Ok(PreparedEntry::Vacant(PreparedInsertion::new(
                    PreparedInsertionParts {
                        editor,
                        key,
                        leaf: None,
                        index: 0,
                        path: SearchPath::new(),
                        full_ancestors: 0,
                        needs_new_root: false,
                        new_len: 1,
                        new_height: 0,
                    },
                )))
            }
            SearchResult::Vacant { leaf, index, path } => {
                self.prepare_vacant(key, leaf, index, path)
            }
            SearchResult::Corrupt => Err((ReserveError::CapacityOverflow, key)),
        }
    }

    fn prepare_vacant(
        self,
        key: K,
        leaf: LeafPtr<K, V>,
        index: usize,
        path: SearchPath<K, V>,
    ) -> Result<PreparedEntry<'a, K, V, A>, (ReserveError, K)> {
        let Some(new_len) = self.len.checked_add(1) else {
            return Err((ReserveError::CapacityOverflow, key));
        };
        let mut full_ancestors = 0;
        if leaf.len() == Geometry::max_leaf_entries() {
            while let Some(frame) = path.frame_from_end(full_ancestors) {
                if frame.node().len() < Geometry::max_internal_separators() {
                    break;
                }
                full_ancestors += 1;
            }
        }
        let needs_new_root =
            leaf.len() == Geometry::max_leaf_entries() && full_ancestors == path.len();
        let new_height = if needs_new_root {
            let Some(height) = self.height.checked_add(1) else {
                return Err((ReserveError::CapacityOverflow, key));
            };
            if height > Geometry::max_height() {
                return Err((ReserveError::CapacityOverflow, key));
            }
            height
        } else {
            *self.height
        };
        let editor = Self {
            allocator: self.allocator,
            root: self.root,
            len: self.len,
            height: self.height,
        };
        Ok(PreparedEntry::Vacant(PreparedInsertion::new(
            PreparedInsertionParts {
                editor,
                key,
                leaf: Some(leaf),
                index,
                path,
                full_ancestors,
                needs_new_root,
                new_len,
                new_height,
            },
        )))
    }

    pub(crate) fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        if *self.height == 0 {
            // A leaf root has no ancestor path and is exempt from non-root occupancy.
            let (leaf, index) = TreeSearch::find(self.root_view(), key)?;
            let removed = TreeOps::remove_leaf(leaf, index);
            *self.len -= 1;
            if leaf.len() == 0 {
                self.repair_underflow(NodePtr::from_leaf(leaf), SearchPath::new());
            }
            return Some(removed);
        }
        let root = self.root_view()?;
        let mut path = RemovalPath::new();
        let (leaf, index) = TreeSearch::find_for_remove(Some(root), key, &mut path)?;
        if leaf.len() <= Geometry::min_leaf_entries() {
            let path = path.materialize(root)?;
            return self.remove_entry_at(leaf, index, path);
        }
        // No rebalance: the leaf stays in place and nonempty. Even at index zero, any
        // ancestor BoundaryRef points to keys[0], not the old key's value. remove_leaf
        // shifts the next key into that same slot before any comparison or drop can run.
        let removed = TreeOps::remove_leaf(leaf, index);
        *self.len -= 1;
        Some(removed)
    }

    pub(crate) fn remove_entry_at(
        &mut self,
        leaf: LeafPtr<K, V>,
        index: usize,
        path: SearchPath<K, V>,
    ) -> Option<(K, V)> {
        if index >= leaf.len() {
            return None;
        }
        let removed = TreeOps::remove_leaf(leaf, index);
        *self.len -= 1;
        if index == 0 && leaf.len() != 0 {
            let refresh_boundary = leaf.len() >= Geometry::min_leaf_entries()
                || path
                    .frame_from_end(0)
                    .is_none_or(|frame| frame.child_index() == 0);
            // Sibling repair replaces or removes this boundary for non-leftmost underflows.
            if refresh_boundary {
                Self::refresh_minimum_boundary(&path, leaf);
            }
        }
        if leaf.len() < Geometry::min_leaf_entries() {
            self.repair_underflow(NodePtr::from_leaf(leaf), path);
        }
        Some(removed)
    }

    /// Removes a slot located by an exclusive search while retaining the search path.
    ///
    /// # Safety
    /// `index` must refer to an initialized key/value slot in `leaf`, and `path` must lead from
    /// the current root to that leaf.
    pub(crate) unsafe fn remove_entry_at_unchecked(
        &mut self,
        leaf: LeafPtr<K, V>,
        index: usize,
        path: SearchPath<K, V>,
    ) -> (K, V) {
        let removed = TreeOps::remove_leaf(leaf, index);
        *self.len -= 1;
        if index == 0 && leaf.len() != 0 {
            let refresh_boundary = leaf.len() >= Geometry::min_leaf_entries()
                || path
                    .frame_from_end(0)
                    .is_none_or(|frame| frame.child_index() == 0);
            if refresh_boundary {
                Self::refresh_minimum_boundary(&path, leaf);
            }
        }
        if leaf.len() < Geometry::min_leaf_entries() {
            self.repair_underflow(NodePtr::from_leaf(leaf), path);
        }
        removed
    }

    pub(crate) fn pop_first(&mut self) -> Option<(K, V)> {
        let mut node = self.root_view()?;
        let mut path = SearchPath::new();
        while let Some(internal) = node.internal() {
            if !path.push(SearchFrame::new(internal, 0)) {
                return None;
            }
            node = internal.child(0)?;
        }
        let leaf = node.leaf()?;
        if leaf.len() == 0 {
            return None;
        }
        let removed = TreeOps::remove_leaf(leaf, 0);
        *self.len -= 1;
        if leaf.len() < Geometry::min_leaf_entries() {
            self.repair_underflow(NodePtr::from_leaf(leaf), path);
        }
        Some(removed)
    }

    pub(crate) fn pop_last(&mut self) -> Option<(K, V)> {
        let mut node = self.root_view()?;
        let mut path = SearchPath::new();
        while let Some(internal) = node.internal() {
            let child_index = internal.len();
            if !path.push(SearchFrame::new(internal, child_index)) {
                return None;
            }
            node = internal.child(child_index)?;
        }
        let leaf = node.leaf()?;
        let index = leaf.len().checked_sub(1)?;
        let removed = TreeOps::remove_leaf(leaf, index);
        *self.len -= 1;
        if leaf.len() < Geometry::min_leaf_entries() {
            self.repair_underflow(NodePtr::from_leaf(leaf), path);
        }
        Some(removed)
    }

    pub(crate) fn clear(&mut self) {
        let root = self.root.take();
        *self.len = 0;
        *self.height = 0;
        if let Some(root) = root {
            TreeStorage::drop_subtree(self.allocator, root);
        }
    }

    fn refresh_minimum_boundary(path: &SearchPath<K, V>, leaf: LeafPtr<K, V>) {
        let mut offset = 0;
        while let Some(frame) = path.frame_from_end(offset) {
            let child_index = frame.child_index();
            if child_index != 0 {
                // SAFETY: The leaf remains live and non-empty, and the boundary identifies its
                // first key after the removal.
                let boundary = unsafe { BoundaryRef::from_leaf(leaf) };
                if !frame.node().write_boundary(child_index - 1, boundary) {
                    return;
                }
                return;
            }
            offset += 1;
        }
    }

    fn repair_underflow(&mut self, mut node: NodePtr<K, V>, mut path: SearchPath<K, V>) {
        loop {
            if let Some(leaf) = node.leaf() {
                if leaf.len() >= Geometry::min_leaf_entries() {
                    return;
                }
            } else if let Some(internal) = node.internal() {
                if internal.len() + 1 >= Geometry::min_internal_children() {
                    return;
                }
            } else {
                return;
            }
            if self.repair_root(node) {
                return;
            }
            let Some(frame) = path.pop() else {
                return;
            };
            let parent = frame.node();
            let child_index = frame.child_index();
            let Some(parent_child) = parent.child(child_index) else {
                return;
            };
            if !parent_child.ptr_eq(node) {
                return;
            }

            let result = if let Some(leaf) = node.leaf() {
                self.repair_leaf_underflow(parent, leaf, child_index)
            } else if let Some(internal) = node.internal() {
                self.repair_internal_underflow(parent, internal, child_index)
            } else {
                UnderflowRepair::Stop
            };
            match result {
                UnderflowRepair::Stop => return,
                UnderflowRepair::Propagate => node = NodePtr::from_internal(parent),
            }
        }
    }

    fn repair_root(&mut self, node: NodePtr<K, V>) -> bool {
        let Some(root) = self.root_view() else {
            return true;
        };
        if !root.ptr_eq(node) {
            return false;
        }
        if let Some(leaf) = node.leaf() {
            if leaf.len() == 0 {
                let removed = self.root.take().expect("root checked above");
                *self.height = 0;
                // SAFETY: The root leaf is detached and contains no initialized entries.
                unsafe { removed.release(self.allocator) };
            }
            return true;
        }
        let Some(internal) = node.internal() else {
            return true;
        };
        if internal.len() == 0 {
            let Some(height) = self.height.checked_sub(1) else {
                return true;
            };
            let Some(child) = internal.take_child(0) else {
                return true;
            };
            let removed = self.root.replace(child).expect("root checked above");
            *self.height = height;
            // SAFETY: The only child edge was transferred to root before releasing node.
            unsafe { removed.release(self.allocator) };
        }
        true
    }

    fn repair_leaf_underflow(
        &mut self,
        parent: InternalPtr<K, V>,
        leaf: LeafPtr<K, V>,
        child_index: usize,
    ) -> UnderflowRepair {
        let left = if child_index > 0 {
            let Some(left_node) = parent.child(child_index - 1) else {
                return UnderflowRepair::Stop;
            };
            let Some(left) = left_node.leaf() else {
                return UnderflowRepair::Stop;
            };
            Some(left)
        } else {
            None
        };
        let right = if child_index < parent.len() {
            let Some(right_node) = parent.child(child_index + 1) else {
                return UnderflowRepair::Stop;
            };
            let Some(right) = right_node.leaf() else {
                return UnderflowRepair::Stop;
            };
            Some(right)
        } else {
            None
        };
        if let Some(left) = left {
            if left.len() + leaf.len() <= Geometry::max_leaf_entries() {
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_merge();
                TreeOps::merge_leaves(left, leaf);
                let Some(removed) = TreeOps::remove_internal_child(parent, child_index) else {
                    return UnderflowRepair::Stop;
                };
                // SAFETY: The merged leaf is detached from the parent and contains no payload.
                unsafe { removed.release(self.allocator) };
                UnderflowRepair::Propagate
            } else {
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_borrow();
                TreeOps::redistribute_leaves(left, leaf);
                // SAFETY: Redistribution leaves both siblings non-empty and the right leaf's
                // first key now defines this separator.
                let boundary = unsafe { BoundaryRef::from_leaf(leaf) };
                if !parent.write_boundary(child_index - 1, boundary) {
                    return UnderflowRepair::Stop;
                }
                UnderflowRepair::Stop
            }
        } else if let Some(right) = right {
            if leaf.len() + right.len() <= Geometry::max_leaf_entries() {
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_merge();
                TreeOps::merge_leaves(leaf, right);
                let Some(removed) = TreeOps::remove_internal_child(parent, child_index + 1) else {
                    return UnderflowRepair::Stop;
                };
                // SAFETY: The merged sibling is detached and its payload moved to `leaf`.
                unsafe { removed.release(self.allocator) };
                UnderflowRepair::Propagate
            } else {
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_borrow();
                TreeOps::redistribute_leaves(leaf, right);
                // SAFETY: Redistribution leaves the right sibling non-empty and its first key
                // defines the separator after entries move left.
                let boundary = unsafe { BoundaryRef::from_leaf(right) };
                if !parent.write_boundary(child_index, boundary) {
                    return UnderflowRepair::Stop;
                }
                UnderflowRepair::Stop
            }
        } else {
            UnderflowRepair::Stop
        }
    }

    fn repair_internal_underflow(
        &mut self,
        parent: InternalPtr<K, V>,
        internal: InternalPtr<K, V>,
        child_index: usize,
    ) -> UnderflowRepair {
        let left = if child_index > 0 {
            let Some(left_node) = parent.child(child_index - 1) else {
                return UnderflowRepair::Stop;
            };
            let Some(left) = left_node.internal() else {
                return UnderflowRepair::Stop;
            };
            Some(left)
        } else {
            None
        };
        let right = if child_index < parent.len() {
            let Some(right_node) = parent.child(child_index + 1) else {
                return UnderflowRepair::Stop;
            };
            let Some(right) = right_node.internal() else {
                return UnderflowRepair::Stop;
            };
            Some(right)
        } else {
            None
        };
        if let Some(left) = left.filter(|left| left.len() + 1 > Geometry::min_internal_children()) {
            let Some(current_minimum) = parent.boundary(child_index - 1) else {
                return UnderflowRepair::Stop;
            };
            let Some(moved_minimum) = left
                .len()
                .checked_sub(1)
                .and_then(|index| left.boundary(index))
            else {
                return UnderflowRepair::Stop;
            };
            if !TreeOps::borrow_internal_left(left, internal, current_minimum) {
                return UnderflowRepair::Stop;
            }
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_borrow();
            if !parent.write_boundary(child_index - 1, moved_minimum) {
                return UnderflowRepair::Stop;
            }
            return UnderflowRepair::Stop;
        }
        if let Some(right) =
            right.filter(|right| right.len() + 1 > Geometry::min_internal_children())
        {
            let Some(moved_minimum) = parent.boundary(child_index) else {
                return UnderflowRepair::Stop;
            };
            let Some(new_right_minimum) = right.boundary(0) else {
                return UnderflowRepair::Stop;
            };
            if !TreeOps::borrow_internal_right(internal, right, moved_minimum) {
                return UnderflowRepair::Stop;
            }
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_borrow();
            if !parent.write_boundary(child_index, new_right_minimum) {
                return UnderflowRepair::Stop;
            }
            return UnderflowRepair::Stop;
        }
        if let Some(left) = left {
            let Some(bridge) = parent.boundary(child_index - 1) else {
                return UnderflowRepair::Stop;
            };
            TreeOps::merge_internal(left, internal, bridge);
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_merge();
            let Some(removed) = TreeOps::remove_internal_child(parent, child_index) else {
                return UnderflowRepair::Stop;
            };
            // SAFETY: Child edges moved to `left` before the redundant block is freed.
            unsafe { removed.release(self.allocator) };
            UnderflowRepair::Propagate
        } else if let Some(right) = right {
            let Some(bridge) = parent.boundary(child_index) else {
                return UnderflowRepair::Stop;
            };
            TreeOps::merge_internal(internal, right, bridge);
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_merge();
            let Some(removed) = TreeOps::remove_internal_child(parent, child_index + 1) else {
                return UnderflowRepair::Stop;
            };
            // SAFETY: Child edges moved to `internal` before the redundant block is freed.
            unsafe { removed.release(self.allocator) };
            UnderflowRepair::Propagate
        } else {
            UnderflowRepair::Stop
        }
    }
}
