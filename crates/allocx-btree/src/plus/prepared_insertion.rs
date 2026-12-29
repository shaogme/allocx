use core::mem::replace;

use allocx_core::{Release, ReserveError};

use crate::plus::{
    node::{BoundaryRef, Geometry, LeafPtr, NodeKind, ReservationPool},
    ops::TreeOps,
    search::SearchPath,
    tree_editor::TreeEditor,
};

pub(crate) struct OccupiedLocation<'a, K, V, A: Release> {
    editor: TreeEditor<'a, K, V, A>,
    leaf: LeafPtr<K, V>,
    index: usize,
    path: SearchPath<K, V>,
}

pub(crate) struct PreparedInsertionError<K, V> {
    pub(crate) error: ReserveError,
    pub(crate) key: K,
    pub(crate) value: V,
}

pub(crate) struct PreparedInsertionParts<'a, K, V, A: Release> {
    pub(crate) editor: TreeEditor<'a, K, V, A>,
    pub(crate) key: K,
    pub(crate) leaf: Option<LeafPtr<K, V>>,
    pub(crate) index: usize,
    pub(crate) path: SearchPath<K, V>,
    pub(crate) full_ancestors: usize,
    pub(crate) needs_new_root: bool,
    pub(crate) new_len: usize,
    pub(crate) new_height: usize,
}

pub(crate) struct PreparedInsertion<'a, K, V, A: Release> {
    editor: TreeEditor<'a, K, V, A>,
    key: K,
    leaf: Option<LeafPtr<K, V>>,
    index: usize,
    path: SearchPath<K, V>,
    full_ancestors: usize,
    needs_new_root: bool,
    new_len: usize,
    new_height: usize,
}

pub(crate) enum PreparedEntry<'a, K, V, A: Release> {
    Occupied {
        unused_key: K,
        location: OccupiedLocation<'a, K, V, A>,
    },
    Vacant(PreparedInsertion<'a, K, V, A>),
}

impl<'a, K, V, A: Release> OccupiedLocation<'a, K, V, A> {
    pub(crate) fn new(
        editor: TreeEditor<'a, K, V, A>,
        leaf: LeafPtr<K, V>,
        index: usize,
        path: SearchPath<K, V>,
    ) -> Self {
        Self {
            editor,
            leaf,
            index,
            path,
        }
    }

    pub(crate) fn key_pointer(&self) -> *const K {
        self.leaf.key_pointer(self.index)
    }

    pub(crate) fn value_pointer(&self) -> *mut V {
        self.leaf.value_pointer(self.index)
    }

    pub(crate) fn replace(&mut self, value: V) -> V {
        // SAFETY: The occupied location remains initialized and exclusively borrowed.
        unsafe { replace(&mut *self.leaf.value_pointer(self.index), value) }
    }

    pub(crate) fn remove_entry(self) -> (K, V) {
        let Self {
            mut editor,
            leaf,
            index,
            path,
        } = self;
        // SAFETY: The location was produced by a successful search and retains the exclusive map
        // borrow, so the initialized slot cannot be removed or moved before this call.
        unsafe { editor.remove_entry_at_unchecked(leaf, index, path) }
    }
}

impl<'a, K, V, A: Release> PreparedInsertion<'a, K, V, A> {
    pub(crate) fn new(parts: PreparedInsertionParts<'a, K, V, A>) -> Self {
        Self {
            editor: parts.editor,
            key: parts.key,
            leaf: parts.leaf,
            index: parts.index,
            path: parts.path,
            full_ancestors: parts.full_ancestors,
            needs_new_root: parts.needs_new_root,
            new_len: parts.new_len,
            new_height: parts.new_height,
        }
    }

    pub(crate) fn key(&self) -> &K {
        &self.key
    }

    pub(crate) fn into_key(self) -> K {
        self.key
    }

    pub(crate) fn try_insert(
        mut self,
        value: V,
    ) -> Result<&'a mut V, PreparedInsertionError<K, V>> {
        if let Some(leaf) = self.leaf
            && leaf.len() < Geometry::max_leaf_entries()
        {
            // SAFETY: The prepared search found this vacant index in a non-full leaf.
            unsafe { TreeOps::insert_leaf(leaf, self.index, self.key, value) };
            *self.editor.len_mut() = self.new_len;
            let value_pointer = leaf.value_pointer(self.index);
            // SAFETY: The inserted value is initialized and the prepared entry held the exclusive
            // borrow of the map for the returned lifetime.
            return Ok(unsafe { &mut *value_pointer });
        }

        let mut reservations = ReservationPool::<K, V, A>::new();
        match self.leaf {
            None => {
                if let Err(error) = reservations.reserve(self.editor.allocator(), NodeKind::Leaf) {
                    return Err(PreparedInsertionError {
                        error,
                        key: self.key,
                        value,
                    });
                }
            }
            Some(leaf) if leaf.len() == Geometry::max_leaf_entries() => {
                if let Err(error) = reservations.reserve(self.editor.allocator(), NodeKind::Leaf) {
                    return Err(PreparedInsertionError {
                        error,
                        key: self.key,
                        value,
                    });
                }
                let required_internal = self.full_ancestors + usize::from(self.needs_new_root);
                let mut reserved_internal = 0;
                while reserved_internal < required_internal {
                    if let Err(error) =
                        reservations.reserve(self.editor.allocator(), NodeKind::Internal)
                    {
                        return Err(PreparedInsertionError {
                            error,
                            key: self.key,
                            value,
                        });
                    }
                    reserved_internal += 1;
                }
            }
            Some(_) => {}
        }

        let splitting_leaf = self
            .leaf
            .is_some_and(|leaf| leaf.len() == Geometry::max_leaf_entries());
        let leaf_reservations = usize::from(self.leaf.is_none() || splitting_leaf);
        let internal_reservations = if splitting_leaf {
            self.full_ancestors + usize::from(self.needs_new_root)
        } else {
            0
        };
        if !reservations.matches(leaf_reservations, internal_reservations) {
            return Err(PreparedInsertionError {
                error: ReserveError::CapacityOverflow,
                key: self.key,
                value,
            });
        }

        let value_pointer = if let Some(leaf) = self.leaf {
            self.insert_with_split(leaf, value, &mut reservations)
        } else {
            // SAFETY: The reservation pool was verified to contain one leaf node.
            let node = unsafe { reservations.take_validated(0) };
            let Some(leaf) = node.view().leaf() else {
                // SAFETY: The reservation is an empty internal node with unique ownership.
                unsafe { node.release(self.editor.allocator()) };
                return Err(PreparedInsertionError {
                    error: ReserveError::CapacityOverflow,
                    key: self.key,
                    value,
                });
            };
            // SAFETY: A freshly reserved leaf has no initialized keys or payloads.
            unsafe {
                leaf.key_pointer(0).write(self.key);
                leaf.value_pointer_for_slot(0).write(value);
            }
            leaf.commit_empty_insert();
            *self.editor.root_mut() = Some(node);
            *self.editor.len_mut() = 1;
            *self.editor.height_mut() = 0;
            leaf.value_pointer(0)
        };

        // SAFETY: The committed entry is initialized and the prepared entry held the exclusive
        // borrow of the map for the returned lifetime.
        Ok(unsafe { &mut *value_pointer })
    }

    fn insert_with_split(
        mut self,
        leaf: LeafPtr<K, V>,
        value: V,
        reservations: &mut ReservationPool<'a, K, V, A>,
    ) -> *mut V {
        // SAFETY: The reservation pool was verified to contain a leaf at index zero.
        let mut right_node = unsafe { reservations.take_validated(0) };
        // SAFETY: Reservation validation guarantees this node is a leaf.
        let right_leaf = unsafe { right_node.view().leaf().unwrap_unchecked() };
        let inserted_in_left = self.index < Geometry::min_leaf_entries();
        let inserted_index = if inserted_in_left {
            self.index
        } else {
            self.index - Geometry::min_leaf_entries()
        };
        TreeOps::split_leaf_insert(leaf, right_leaf, self.index, self.key, value);
        let value_pointer = if inserted_in_left {
            leaf.value_pointer(inserted_index)
        } else {
            right_leaf.value_pointer(inserted_index)
        };
        // SAFETY: Splitting and inserting produced a live, non-empty right leaf.
        let mut right_boundary = unsafe { BoundaryRef::from_leaf(right_leaf) };
        let mut next_reservation = 1;
        loop {
            if let Some(frame) = self.path.pop() {
                let parent = frame.node();
                // SAFETY: The cached search path identifies the active child slot, and planning
                // reserves the overflow slot before this commit begins.
                unsafe {
                    TreeOps::insert_child(parent, frame.child_index(), right_node, right_boundary)
                };
                if parent.len() <= Geometry::max_internal_separators() {
                    break;
                }
                // SAFETY: Every full ancestor has an internal sibling reservation in sequence.
                let sibling_node = unsafe { reservations.take_validated(next_reservation) };
                // SAFETY: Reservation validation guarantees each later reservation is internal.
                let sibling = unsafe { sibling_node.view().internal().unwrap_unchecked() };
                // SAFETY: `parent` has just received its overflow child and `sibling` is empty.
                let promoted_boundary = unsafe { TreeOps::split_internal(parent, sibling) };
                right_node = sibling_node;
                right_boundary = promoted_boundary;
                next_reservation += 1;
            } else {
                if self.needs_new_root {
                    // SAFETY: Planning reserved an internal root after all sibling reservations.
                    let root_node = unsafe { reservations.take_validated(next_reservation) };
                    // SAFETY: Reservation validation guarantees the root node is internal.
                    let root = unsafe { root_node.view().internal().unwrap_unchecked() };
                    // The left half is still owned by the root slot. A splitting
                    // insertion necessarily started with a nonempty tree.
                    let left_node = self.editor.root_mut().take().expect("split root");
                    // SAFETY: A fresh reserved internal node has empty child and boundary slots.
                    unsafe {
                        root.write_child_unchecked(0, left_node);
                        root.write_child_unchecked(1, right_node);
                        root.write_boundary_unchecked(0, right_boundary);
                    }
                    root.set_len(1);
                    *self.editor.root_mut() = Some(root_node);
                    *self.editor.height_mut() = self.new_height;
                }
                break;
            }
        }
        *self.editor.len_mut() = self.new_len;
        value_pointer
    }
}
