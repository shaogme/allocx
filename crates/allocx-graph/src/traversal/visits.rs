use allocx_bitvec::BitVec;
use allocx_core::{Release, ReserveError, typed::ReservePolicy};
use allocx_vec::Vec;

use crate::NodeId;

/// Sealed operations for a fully prepaid discovery set.
pub trait Access<Tag> {
    /// Forgets logical marks, retaining the ticket.
    fn clear_marks(&mut self);

    /// Ensures that storage can cover the supplied total dimensions.
    fn reserve_marks(&mut self, span: usize, live: usize) -> Result<(), ReserveError>;

    /// Starts a new round with no marks on the supplied live IDs.
    fn prepare_marks(
        &mut self,
        span: usize,
        nodes: impl ExactSizeIterator<Item = NodeId<Tag>>,
    ) -> Result<(), ReserveError>;

    /// Shrinks to the necessary logical storage only.
    fn shrink(&mut self) -> Result<(), ReserveError>;

    /// Returns the requested and authorized bytes of this single ticket.
    fn bytes(&self) -> (usize, usize);

    /// Reads one discovery mark for a validated live key.
    fn marked(&self, key: NodeId<Tag>) -> bool;

    /// Sets the mark, returning true if and only if it was not already set.
    fn mark(&mut self, key: NodeId<Tag>) -> bool;
}

/// Selects one of the library-owned visited layouts statically.
pub trait VisitSet<Tag>: Access<Tag> {}

/// O(live nodes) sorted, complete keys and their discovery marks in one explicit domain.
pub struct SparseVisits<A: Release, Tag> {
    entries: Vec<(NodeId<Tag>, bool), A>,
}

impl<A: Release, Tag> SparseVisits<A, Tag> {
    pub(super) fn new(alloc: A) -> Self {
        Self {
            entries: Vec::new_in(alloc),
        }
    }

    fn index_reserved(&mut self, nodes: impl Iterator<Item = NodeId<Tag>>) {
        for id in nodes {
            assert!(
                self.entries.try_push_reserved((id, false)).is_ok(),
                "all live keys were prepaid"
            );
        }
        self.entries
            .as_mut_slice()
            .sort_unstable_by_key(|(id, _)| id.key().slot_index());
    }

    fn position(&self, key: NodeId<Tag>) -> usize {
        let index = self
            .entries
            .binary_search_by_key(&key.key().slot_index(), |(id, _)| id.key().slot_index())
            .expect("frozen live node has a visit entry");
        assert_eq!(self.entries[index].0, key, "generation remains frozen");
        index
    }
}

impl<A: Release, Tag> VisitSet<Tag> for BitVec<A> {}

impl<A: Release, Tag> VisitSet<Tag> for SparseVisits<A, Tag> {}

impl<A: Release, Tag> Access<Tag> for BitVec<A> {
    fn clear_marks(&mut self) {
        self.clear();
    }

    fn reserve_marks(&mut self, span: usize, _: usize) -> Result<(), ReserveError> {
        self.try_reserve_bits_with(span.saturating_sub(self.len()), ReservePolicy::known())
    }

    fn prepare_marks(
        &mut self,
        span: usize,
        _: impl ExactSizeIterator<Item = NodeId<Tag>>,
    ) -> Result<(), ReserveError> {
        // Same-sized rounds keep initialized words and zero them in bulk.
        if self.len() == span {
            self.fill(false);
            return Ok(());
        }
        // Clear also drops the logical word count, so resize writes every word.
        self.clear();
        self.try_resize_bits(span, false, ReservePolicy::known())
    }

    fn shrink(&mut self) -> Result<(), ReserveError> {
        self.try_shrink_to_exact_words()
    }

    fn bytes(&self) -> (usize, usize) {
        (self.requested_bytes(), self.granted_bytes())
    }

    #[inline]
    fn marked(&self, key: NodeId<Tag>) -> bool {
        self.get(key.key().slot_index()).expect("covered live node")
    }

    #[inline]
    fn mark(&mut self, key: NodeId<Tag>) -> bool {
        !self
            .replace_bit(key.key().slot_index(), true)
            .expect("covered live node")
    }
}

impl<A: Release, Tag> Access<Tag> for SparseVisits<A, Tag> {
    fn clear_marks(&mut self) {
        self.entries.clear();
    }

    fn reserve_marks(&mut self, _: usize, live: usize) -> Result<(), ReserveError> {
        self.entries.try_reserve_with(
            live.saturating_sub(self.entries.len()),
            ReservePolicy::known(),
        )
    }

    fn prepare_marks(
        &mut self,
        _: usize,
        nodes: impl ExactSizeIterator<Item = NodeId<Tag>>,
    ) -> Result<(), ReserveError> {
        self.entries.clear();
        self.reserve_marks(0, nodes.len())?;
        self.index_reserved(nodes);
        Ok(())
    }

    fn shrink(&mut self) -> Result<(), ReserveError> {
        self.entries.try_shrink_exact()
    }

    fn bytes(&self) -> (usize, usize) {
        (self.entries.requested_bytes(), self.entries.granted_bytes())
    }

    fn marked(&self, key: NodeId<Tag>) -> bool {
        self.entries[self.position(key)].1
    }

    fn mark(&mut self, key: NodeId<Tag>) -> bool {
        let index = self.position(key);
        let old = self.entries[index].1;
        self.entries[index].1 = true;
        !old
    }
}
