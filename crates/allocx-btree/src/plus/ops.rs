use core::{mem::MaybeUninit, ptr};

use crate::plus::node::{BoundaryRef, Geometry, InternalPtr, LeafPtr, NodeEdge};

#[cfg(feature = "diagnostics")]
use crate::plus::diagnostics::BPlusDiagnostics;

pub(crate) struct TreeOps;

impl TreeOps {
    /// Inserts a payload into a leaf that has a free slot.
    ///
    /// # Safety
    /// `index` must be a vacant logical index, the leaf must be non-full, and the caller must
    /// have exclusive structural access to the leaf.
    pub(crate) unsafe fn insert_leaf<K, V>(leaf: LeafPtr<K, V>, index: usize, key: K, value: V) {
        // SAFETY: The caller ensures this leaf is non-full and index is a vacant logical slot.
        unsafe { leaf.insert_entry(index, key, value) };
    }

    pub(crate) fn split_leaf_insert<K, V>(
        left: LeafPtr<K, V>,
        right: LeafPtr<K, V>,
        index: usize,
        key: K,
        value: V,
    ) {
        #[cfg(feature = "diagnostics")]
        BPlusDiagnostics::record_leaf_split();
        let left_len = if index < Geometry::min_leaf_entries() {
            Geometry::min_leaf_entries() - 1
        } else {
            Geometry::min_leaf_entries()
        };
        // SAFETY: The full left leaf owns its initialized suffix and the reserved right leaf is
        // empty; moving the suffix preserves the ownership of every key and payload.
        unsafe { left.move_suffix_to(right, left_len) };
        if index < Geometry::min_leaf_entries() {
            // SAFETY: The new left prefix has one free payload slot and the original gap is valid.
            unsafe { left.insert_entry(index, key, value) };
        } else {
            // SAFETY: The right suffix has one free slot at the translated insertion position.
            unsafe { right.insert_entry(index - Geometry::min_leaf_entries(), key, value) };
        }

        let old_next = left.next();
        right.set_previous(Some(left));
        right.set_next(old_next);
        left.set_next(Some(right));
        if let Some(old_next) = old_next {
            old_next.set_previous(Some(right));
        }
    }

    /// Inserts a child into a parent whose path and capacity were checked during planning.
    ///
    /// # Safety
    /// `child_index` must identify an active child slot, `parent.len()` must not exceed
    /// `MAX_INTERNAL_SEPARATORS`, and the destination ranges must be uninitialized overflow slots.
    pub(crate) unsafe fn insert_child<K, V>(
        parent: InternalPtr<K, V>,
        child_index: usize,
        child: NodeEdge<K, V>,
        boundary: BoundaryRef<K, V>,
    ) {
        let old_len = parent.len();
        let old_child_count = old_len + 1;
        let insertion_index = child_index + 1;
        // SAFETY: The active child and boundary suffixes are initialized, their destinations fit
        // the one-slot overflow capacity. The right shift moves all owning edges; the
        // insertion immediately overwrites the vacated, logically uninitialized slot.
        unsafe {
            ptr::copy(
                parent.child_base_pointer().add(insertion_index),
                parent.child_base_pointer().add(insertion_index + 1),
                old_child_count - insertion_index,
            );
            ptr::copy(
                parent.boundary_base_pointer().add(child_index),
                parent.boundary_base_pointer().add(child_index + 1),
                old_len - child_index,
            );
            parent
                .child_base_pointer()
                .add(insertion_index)
                .write(Some(child));
            parent
                .boundary_base_pointer()
                .add(child_index)
                .write(MaybeUninit::new(boundary));
        }
        parent.set_len(old_len + 1);
    }

    /// Splits an overflowing internal node into two nodes.
    ///
    /// # Safety
    /// `left` must have `MAX_INTERNAL_CHILDREN` children and an initialized promoted boundary;
    /// `right` must be a distinct empty internal node.
    pub(crate) unsafe fn split_internal<K, V>(
        left: InternalPtr<K, V>,
        right: InternalPtr<K, V>,
    ) -> BoundaryRef<K, V> {
        #[cfg(feature = "diagnostics")]
        BPlusDiagnostics::record_internal_split();
        // SAFETY: The caller guarantees the overflowing node has this active boundary.
        let promoted_boundary = unsafe {
            left.boundary(Geometry::min_internal_children() - 1)
                .unwrap_unchecked()
        };
        let old_len = left.len();
        let moved_child_count =
            Geometry::max_internal_children() + 1 - Geometry::min_internal_children();
        let moved_boundary_count = old_len - Geometry::min_internal_children();
        // SAFETY: The right node is empty, the moved suffixes are initialized, and the source and
        // destination nodes are distinct allocations. Child source slots are cleared after move.
        unsafe {
            ptr::copy_nonoverlapping(
                left.child_base_pointer()
                    .add(Geometry::min_internal_children()),
                right.child_base_pointer(),
                moved_child_count,
            );
            ptr::copy_nonoverlapping(
                left.boundary_base_pointer()
                    .add(Geometry::min_internal_children()),
                right.boundary_base_pointer(),
                moved_boundary_count,
            );
            let mut child_index = Geometry::min_internal_children();
            while child_index < Geometry::max_internal_children() + 1 {
                left.child_base_pointer().add(child_index).write(None);
                child_index += 1;
            }
        }
        left.set_len(Geometry::min_internal_children() - 1);
        right
            .set_len(Geometry::max_internal_children() + 1 - Geometry::min_internal_children() - 1);
        promoted_boundary
    }

    pub(crate) fn remove_leaf<K, V>(leaf: LeafPtr<K, V>, index: usize) -> (K, V) {
        // SAFETY: Removal callers pass an initialized logical index while holding exclusive tree
        // access; removing a directory entry returns its payload slot to the leaf bitmap.
        unsafe { leaf.remove_entry(index) }
    }

    pub(crate) fn remove_internal_child<K, V>(
        parent: InternalPtr<K, V>,
        child_index: usize,
    ) -> Option<NodeEdge<K, V>> {
        parent.remove_child(child_index)
    }

    pub(crate) fn redistribute_leaves<K, V>(left: LeafPtr<K, V>, right: LeafPtr<K, V>) {
        let left_len = left.len();
        let right_len = right.len();
        if left_len < Geometry::min_leaf_entries() {
            let moved = Geometry::min_leaf_entries() - left_len;
            for _ in 0..moved {
                // SAFETY: The right entry is initialized and the left leaf has a free slot.
                unsafe { right.move_entry_to(0, left, left.len()) };
            }
        } else if right_len < Geometry::min_leaf_entries() {
            let moved = Geometry::min_leaf_entries() - right_len;
            for index in (left_len - moved..left_len).rev() {
                // SAFETY: The descending range visits the original left suffix exactly once, and
                // the right sibling has room for each entry before its old entries.
                unsafe { left.move_entry_to(index, right, 0) };
            }
        }
    }

    pub(crate) fn merge_leaves<K, V>(left: LeafPtr<K, V>, right: LeafPtr<K, V>) {
        // SAFETY: The caller selects a merge only when both distinct leaves' entries fit in left.
        unsafe { left.append_entries_from(right) };
        let next = right.next();
        left.set_next(next);
        if let Some(next) = next {
            next.set_previous(Some(left));
        }
        right.set_previous(None);
        right.set_next(None);
    }

    pub(crate) fn merge_internal<K, V>(
        left: InternalPtr<K, V>,
        right: InternalPtr<K, V>,
        bridge: BoundaryRef<K, V>,
    ) {
        let left_len = left.len();
        let left_count = left_len + 1;
        let right_len = right.len();
        let right_count = right_len + 1;
        // SAFETY: The destination ranges follow the active left prefixes, the source ranges are
        // initialized, and the nodes are distinct. Right child slots are cleared after the move.
        unsafe {
            left.boundary_base_pointer()
                .add(left_len)
                .write(MaybeUninit::new(bridge));
            ptr::copy_nonoverlapping(
                right.boundary_base_pointer(),
                left.boundary_base_pointer().add(left_count),
                right_len,
            );
            ptr::copy_nonoverlapping(
                right.child_base_pointer(),
                left.child_base_pointer().add(left_count),
                right_count,
            );
            let mut child_index = 0;
            while child_index < right_count {
                right.child_base_pointer().add(child_index).write(None);
                child_index += 1;
            }
        }
        left.set_len(left_count + right_count - 1);
        right.set_len(0);
    }

    pub(crate) fn borrow_internal_left<K, V>(
        left: InternalPtr<K, V>,
        current: InternalPtr<K, V>,
        current_minimum: BoundaryRef<K, V>,
    ) -> bool {
        let left_count = left.len() + 1;
        let current_count = current.len() + 1;
        let current_len = current.len();
        // SAFETY: Current's active prefixes shift right by one within overflow capacity. The
        // transferred left child is moved into the vacated first slot and cleared at its source.
        let Some(moved_child) = left.take_child(left_count - 1) else {
            return false;
        };
        unsafe {
            ptr::copy(
                current.child_base_pointer(),
                current.child_base_pointer().add(1),
                current_count,
            );
            current.child_base_pointer().write(Some(moved_child));
            ptr::copy(
                current.boundary_base_pointer(),
                current.boundary_base_pointer().add(1),
                current_len,
            );
            current
                .boundary_base_pointer()
                .write(MaybeUninit::new(current_minimum));
        }
        left.set_len(left.len() - 1);
        current.set_len(current_len + 1);
        true
    }

    pub(crate) fn borrow_internal_right<K, V>(
        current: InternalPtr<K, V>,
        right: InternalPtr<K, V>,
        moved_minimum: BoundaryRef<K, V>,
    ) -> bool {
        let current_count = current.len() + 1;
        let right_count = right.len() + 1;
        let right_len = right.len();
        let current_len = current.len();
        // SAFETY: The right sibling has a non-empty initialized child prefix; its child and
        // boundary suffixes shift left by one, while current receives the removed first child.
        let Some(moved_child) = right.take_child(0) else {
            return false;
        };
        unsafe {
            ptr::copy(
                right.child_base_pointer().add(1),
                right.child_base_pointer(),
                right_count - 1,
            );
            right.child_base_pointer().add(right_count - 1).write(None);
            current
                .child_base_pointer()
                .add(current_count)
                .write(Some(moved_child));
            ptr::copy(
                right.boundary_base_pointer().add(1),
                right.boundary_base_pointer(),
                right_len - 1,
            );
            current
                .boundary_base_pointer()
                .add(current_len)
                .write(MaybeUninit::new(moved_minimum));
        }
        current.set_len(current_len + 1);
        right.set_len(right_len - 1);
        true
    }
}
