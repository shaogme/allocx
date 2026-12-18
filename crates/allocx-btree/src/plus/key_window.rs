use core::mem::replace;

use allocx_core::Release;

use crate::{
    backend::{Root, State},
    map::InsertOutcome,
    plus::{
        BPlus,
        local_edit::LocalEdit,
        node::{MAX_LEAF_ENTRIES, MIN_LEAF_ENTRIES, NodeEdge, NodeKind, NodePtr, ReservedNode},
        same_leaf::SameLeaf,
        storage::TreeStorage,
        tree_editor::TreeEditor,
        window_paths::Gap,
    },
    run::RunEditError,
};

/// Which immediate neighbors to include in a key-window replacement.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WindowEdges {
    /// Only keys in the window itself.
    #[default]
    Neither,
    /// Also include the immediate predecessor, if present.
    Before,
    /// Also include the immediate successor, if present.
    After,
    /// Include both neighbors, if present.
    Both,
}

/// A half-open physical window in a B+ tree held by an exclusive borrow.
///
/// The bounds are searched once. Inspections borrow from this handle and the
/// edit consumes it; positions cannot survive a structural change. No rank
/// or pointer is supplied by the caller.
pub struct KeyWindow<'a, K, V, A: Release> {
    state: &'a mut State<NodeEdge<K, V>, A>,
    gaps: Option<(Gap<K, V>, Gap<K, V>)>,
}

struct Span<K, V> {
    lo: Gap<K, V>,
    tail: Gap<K, V>,
    removed: usize,
    new_len: usize,
}

impl<'a, K: Ord, V, A: Release> KeyWindow<'a, K, V, A> {
    pub(crate) fn new(
        state: &'a mut State<NodeEdge<K, V>, A>,
        lo: &K,
        hi: &K,
    ) -> Result<Self, RunEditError> {
        if lo >= hi {
            return Err(RunEditError::InvalidWindow);
        }
        let gaps = if let Some(root) = BPlus::view(state) {
            let start = Gap::seek(root, lo, None).ok_or(RunEditError::InvalidWindow)?;
            let end = Gap::seek(root, hi, Some(start)).ok_or(RunEditError::InvalidWindow)?;
            if start.compare(end).is_gt() {
                return Err(RunEditError::InvalidWindow);
            }
            Some((start, end))
        } else {
            None
        };
        Ok(Self { state, gaps })
    }

    /// The pair immediately preceding the window, if present.
    pub fn before(&self) -> Option<(&K, &V)> {
        let (start, _) = self.gaps?;
        let previous = start.previous(BPlus::view(self.state)?)?;
        // SAFETY: The position and returned borrow belong to this same tree.
        unsafe { previous.pair() }
    }

    /// The first pair within the window's physical extent.
    pub fn first(&self) -> Option<(&K, &V)> {
        let (start, end) = self.gaps?;
        if !start.compare(end).is_lt() {
            return None;
        }
        // SAFETY: The position and returned borrow belong to this same tree.
        unsafe { start.pair() }
    }

    /// The last pair inside the window, if nonempty.
    pub fn last(&self) -> Option<(&K, &V)> {
        let (start, end) = self.gaps?;
        if !start.compare(end).is_lt() {
            return None;
        }
        let last = end.previous(BPlus::view(self.state)?)?;
        // SAFETY: The position and returned borrow belong to this same tree.
        unsafe { last.pair() }
    }

    /// The first pair after the window (including a key equal to its upper bound).
    pub fn after(&self) -> Option<(&K, &V)> {
        let (_, end) = self.gaps?;
        // SAFETY: The position and returned borrow belong to this same tree.
        unsafe { end.pair() }
    }

    /// Replaces the window plus the requested neighbors with at most three pairs.
    ///
    /// All input slots must be occupied. Their keys and the two untouched seams
    /// must be strictly ordered. On ordinary failure no slot is consumed and
    /// the original tree is intact. Retired pairs are dropped after the new
    /// tree is published, so a panicking destructor does not roll the edit back.
    #[inline]
    pub fn try_replace(
        self,
        edges: WindowEdges,
        slots: &mut [Option<(K, V)>],
    ) -> Result<(), RunEditError> {
        if slots.len() > 3 {
            return Err(RunEditError::TooManySlots);
        }
        let Some((mut lo, mut hi)) = self.gaps else {
            Self::check_slots(None, None, slots)?;
            return self.fill_empty(slots);
        };
        let root = BPlus::view(self.state).ok_or(RunEditError::InvalidWindow)?;
        if matches!(edges, WindowEdges::Before | WindowEdges::Both)
            && let Some(previous) = lo.previous(root)
        {
            lo = previous;
        }
        if matches!(edges, WindowEdges::After | WindowEdges::Both)
            && hi.offset() < hi.at().leaf().len()
        {
            hi = hi.past_entry().normalize(root);
        }

        // SAFETY: Both seam positions belong to the exclusive tree. Neither
        // reference escapes validation or reaches the write step.
        let before = lo.previous(root).and_then(|p| unsafe { p.pair() });
        // SAFETY: hi is a gap in the same tree, and pair checks its live prefix.
        let after = unsafe { hi.pair() };
        Self::check_slots(before, after, slots)?;

        if lo.compare(hi).is_eq() {
            return self.insert_gap(root, lo, slots);
        }
        let tail = hi
            .previous(root)
            .ok_or(RunEditError::InvalidWindow)?
            .past_entry();
        if tail.compare(lo).is_lt() {
            return Err(RunEditError::InvalidWindow);
        }
        if slots.is_empty()
            && lo.offset() == 0
            && lo.at().leaf().previous().is_none()
            && hi.at().leaf().next().is_none()
            && hi.offset() == hi.at().leaf().len()
        {
            let (allocator, root) = self.state.rebuild();
            if let Some(old) = replace(root, Root::empty()).into_node() {
                TreeStorage::drop_subtree(allocator, old);
            }
            return Ok(());
        }
        let removed = Self::removed(lo, tail, self.state.len())?;
        let new_len = self
            .state
            .len()
            .checked_sub(removed)
            .and_then(|remaining| remaining.checked_add(slots.len()))
            .ok_or(RunEditError::capacity_overflow())?;
        if removed == 1 && slots.is_empty() {
            return self.remove_one(root, lo);
        }
        self.replace_at(
            root,
            Span {
                lo,
                tail,
                removed,
                new_len,
            },
            slots,
        )
    }

    fn check_slots(
        before: Option<(&K, &V)>,
        after: Option<(&K, &V)>,
        slots: &[Option<(K, V)>],
    ) -> Result<(), RunEditError> {
        let mut previous = before.map(|(key, _)| key);
        for slot in slots {
            let (key, _) = slot.as_ref().ok_or(RunEditError::MissingSlot)?;
            if previous.is_some_and(|last| last >= key) {
                return Err(RunEditError::KeyOrder);
            }
            previous = Some(key);
        }
        if let Some((key, _)) = after
            && previous.is_some_and(|last| last >= key)
        {
            return Err(RunEditError::KeyOrder);
        }
        Ok(())
    }

    fn fill_empty(self, slots: &mut [Option<(K, V)>]) -> Result<(), RunEditError> {
        if slots.is_empty() {
            return Ok(());
        }
        let (allocator, root) = self.state.rebuild();
        let reservation =
            ReservedNode::try_new(allocator, NodeKind::Leaf).map_err(RunEditError::Reserve)?;
        let leaf = reservation.node().leaf().expect("reserved root leaf");
        for (i, slot) in slots.iter_mut().enumerate() {
            let (key, value) = slot.take().expect("validated replacement slot");
            // SAFETY: At most three entries are inserted into the fresh leaf.
            unsafe { leaf.insert_entry(i, key, value) };
        }
        *root = Root::new(Some(reservation.into_node()), slots.len(), 0);
        Ok(())
    }

    fn insert_gap(
        self,
        root: NodePtr<K, V>,
        lo: Gap<K, V>,
        slots: &mut [Option<(K, V)>],
    ) -> Result<(), RunEditError> {
        match slots {
            [] => Ok(()),
            [slot] => {
                // Reuse ordinary insertion for the original sparse fast lane.
                // Its search and split reservations occur before any mutation.
                let (key, value) = slot.take().expect("validated replacement slot");
                match BPlus::editor(self.state).try_insert(key, value) {
                    Ok(InsertOutcome::Inserted) => Ok(()),
                    Ok(InsertOutcome::Replaced {
                        unused_key,
                        old_value,
                    }) => {
                        // A comparison with changing answers can turn a vacant
                        // gap into an occupied insertion search. Its result is
                        // still initialized exactly once and retired after publish.
                        SameLeaf::dispose(SameLeaf::retire((unused_key, old_value)));
                        Ok(())
                    }
                    Err(error) => {
                        let reason = error.error();
                        *slot = Some(error.into_inputs());
                        Err(RunEditError::Reserve(reason))
                    }
                }
            }
            _ => {
                let new_len = self
                    .state
                    .len()
                    .checked_add(slots.len())
                    .ok_or(RunEditError::capacity_overflow())?;
                self.replace_at(
                    root,
                    Span {
                        lo,
                        tail: lo,
                        removed: 0,
                        new_len,
                    },
                    slots,
                )
            }
        }
    }

    fn removed(lo: Gap<K, V>, last: Gap<K, V>, limit: usize) -> Result<usize, RunEditError> {
        let mut leaf = lo.at().leaf();
        let end = last.at().leaf();
        if leaf.ptr_eq(end) {
            return last
                .offset()
                .checked_sub(lo.offset())
                .ok_or(RunEditError::InvalidWindow);
        }
        let mut removed = leaf.len() - lo.offset();
        loop {
            leaf = leaf.next().ok_or(RunEditError::InvalidWindow)?;
            let final_leaf = leaf.ptr_eq(end);
            let took = if final_leaf {
                last.offset()
            } else {
                leaf.len()
            };
            removed = removed
                .checked_add(took)
                .filter(|n| *n <= limit)
                .ok_or(RunEditError::InvalidWindow)?;
            if final_leaf {
                return Ok(removed);
            }
        }
    }

    fn remove_one(self, root: NodePtr<K, V>, at: Gap<K, V>) -> Result<(), RunEditError> {
        let path = at
            .at()
            .path()
            .materialize(root)
            .ok_or(RunEditError::InvalidWindow)?;
        let edit = self.state.edit();
        let mut editor = TreeEditor::new(edit.allocator, edit.node, edit.len, edit.height);
        // SAFETY: The physical gap is now the unique initialized removed
        // pair, and the materialized path is from the same exclusive root.
        let pair = unsafe { editor.remove_entry_at_unchecked(at.at().leaf(), at.offset(), path) };
        SameLeaf::dispose(SameLeaf::retire(pair));
        Ok(())
    }

    fn replace_at(
        self,
        root: NodePtr<K, V>,
        span: Span<K, V>,
        slots: &mut [Option<(K, V)>],
    ) -> Result<(), RunEditError> {
        let Span {
            lo,
            tail,
            removed,
            new_len,
        } = span;
        let leaf = lo.at().leaf();
        if lo.at().node().ptr_eq(tail.at().node()) {
            let new_leaf_len = leaf.len() - removed + slots.len();
            let min = if self.state.root().height() == 0 {
                1
            } else {
                MIN_LEAF_ENTRIES
            };
            if (min..=MAX_LEAF_ENTRIES).contains(&new_leaf_len) {
                let edit = self.state.edit();
                return SameLeaf::new(leaf, lo.offset(), removed).commit(
                    edit.allocator,
                    edit.len,
                    new_len,
                    slots,
                );
            }
        }
        let plan = LocalEdit::between(root, lo, tail, slots.len())?;
        let (allocator, root) = self.state.rebuild();
        plan.commit(allocator, root, new_len, slots)
    }
}
