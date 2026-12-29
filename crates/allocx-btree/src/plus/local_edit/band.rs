use allocx_core::Release;

use crate::{
    plus::{
        node::{Geometry, InternalPtr, LeafPtr, NodePtr},
        window_paths::At,
    },
    run::RunEditError,
};

use super::storage::{ChildSpan, LeafSpan, Packing, Parts, Spares};

type Parents<K, V> = (InternalPtr<K, V>, InternalPtr<K, V>);

/// A closed interval of old nodes at one depth, ordered by ownership paths.
pub(super) struct Band<K, V> {
    root: NodePtr<K, V>,
    lo: At<K, V>,
    hi: At<K, V>,
}

pub(super) struct Leaves<K, V> {
    head: [Option<LeafSpan<K, V>>; 2],
    tail: [Option<LeafSpan<K, V>>; 2],
    previous: Option<LeafPtr<K, V>>,
    next: Option<LeafPtr<K, V>>,
    pack: Packing,
}

pub(super) struct Branches<K, V> {
    head: [Option<ChildSpan<K, V>>; 2],
    tail: [Option<ChildSpan<K, V>>; 2],
    pack: Packing,
    promote: bool,
}

impl<K, V> Band<K, V> {
    pub(super) const fn new(root: NodePtr<K, V>, lo: At<K, V>, hi: At<K, V>) -> Self {
        Self { root, lo, hi }
    }

    pub(super) fn is_whole(&self) -> bool {
        self.lo.is_first() && self.hi.is_last(self.root)
    }

    pub(super) fn lift(&mut self) -> Result<(usize, usize), RunEditError> {
        let mut lo = self.lo.path();
        let mut hi = self.hi.path();
        let a = lo.pop().ok_or(RunEditError::InvalidWindow)?;
        let b = hi.pop().ok_or(RunEditError::InvalidWindow)?;
        self.lo = lo.find(self.root).ok_or(RunEditError::InvalidWindow)?;
        self.hi = hi.find(self.root).ok_or(RunEditError::InvalidWindow)?;
        Ok((a, b))
    }

    // If there are too few survivors for a non-root node, exactly one real
    // neighbor adds at least the minimum occupancy. The sibling need not
    // share a parent: extending the band also extends the path for lift().
    fn absorb_neighbor(&mut self) -> Option<(NodePtr<K, V>, bool)> {
        if let Some(left) = self.lo.neighbor(self.root, false) {
            self.lo = left;
            return Some((left.node(), false));
        }
        let right = self.hi.neighbor(self.root, true)?;
        self.hi = right;
        Some((right.node(), true))
    }

    fn parents(&self) -> Result<Parents<K, V>, RunEditError> {
        let lo = self
            .lo
            .node()
            .internal()
            .ok_or(RunEditError::InvalidWindow)?;
        let hi = self
            .hi
            .node()
            .internal()
            .ok_or(RunEditError::InvalidWindow)?;
        Ok((lo, hi))
    }
}

impl<K, V> Leaves<K, V> {
    pub(super) fn plan(
        band: &mut Band<K, V>,
        first: usize,
        end: usize,
        incoming: usize,
    ) -> Result<Self, RunEditError> {
        let left = band.lo.leaf();
        let right = band.hi.leaf();
        if first > left.len() || end > right.len() || (left.ptr_eq(right) && first > end) {
            return Err(RunEditError::InvalidWindow);
        }
        let mut head = [None, Some(LeafSpan::prefix(left, first))];
        let mut tail = [Some(LeafSpan::suffix(right, right.len() - end)), None];
        let mut total = first + incoming + right.len() - end;
        if total != 0
            && total < Geometry::min_leaf_entries()
            && let Some((outside, after)) = band.absorb_neighbor()
        {
            let leaf = outside.leaf().ok_or(RunEditError::InvalidWindow)?;
            let count = leaf.len();
            total += count;
            if after {
                tail[1] = Some(LeafSpan::prefix(leaf, count));
            } else {
                head[0] = Some(LeafSpan::prefix(leaf, count));
            }
        }
        let pack = Packing::new(
            total,
            Geometry::max_leaf_entries(),
            Geometry::min_leaf_entries(),
            band.is_whole(),
        )?;
        Ok(Self {
            head,
            tail,
            previous: band.lo.leaf().previous(),
            next: band.hi.leaf().next(),
            pack,
        })
    }

    pub(super) const fn outputs(&self) -> usize {
        self.pack.groups()
    }

    pub(super) fn fill<A: Release>(
        mut self,
        slots: &mut [Option<(K, V)>],
        nodes: &mut Spares<'_, K, V, A>,
    ) -> Parts<K, V> {
        let mut output = Parts::new();
        let mut previous = self.previous;
        let mut incoming = slots.iter_mut();
        for i in 0..self.pack.groups() {
            let edge = nodes.take();
            let leaf = edge.view().leaf().expect("planned replacement leaf");
            for _ in 0..self.pack.size(i) {
                if LeafSpan::transfer(&mut self.head, leaf) {
                    continue;
                }
                if let Some(slot) = incoming.next() {
                    let (key, value) = slot.take().expect("validated replacement slot");
                    // SAFETY: This reserved leaf is still below its planned capacity.
                    unsafe { leaf.insert_entry(leaf.len(), key, value) };
                    continue;
                }
                let transferred = LeafSpan::transfer(&mut self.tail, leaf);
                debug_assert!(transferred, "planned tail slot");
            }
            leaf.set_previous(previous);
            if let Some(last) = previous {
                last.set_next(Some(leaf));
            }
            previous = Some(leaf);
            output.push(edge);
        }
        if let Some(last) = previous {
            last.set_next(self.next);
        }
        if let Some(next) = self.next {
            next.set_previous(previous);
        }
        output
    }
}

impl<K, V> Branches<K, V> {
    pub(super) fn plan(
        band: &mut Band<K, V>,
        first: usize,
        last: usize,
        incoming: usize,
    ) -> Result<Self, RunEditError> {
        let (lo, hi) = band.parents()?;
        if first > lo.len()
            || last > hi.len()
            || (band.lo.node().ptr_eq(band.hi.node()) && first > last)
        {
            return Err(RunEditError::InvalidWindow);
        }
        let mut head = [None, Some(ChildSpan::new(lo, 0..first))];
        let mut tail = [Some(ChildSpan::new(hi, last + 1..hi.len() + 1)), None];
        let mut total = first + incoming + hi.len() - last;
        if total != 0
            && total < Geometry::min_internal_children()
            && let Some((outside, after)) = band.absorb_neighbor()
        {
            let parent = outside.internal().ok_or(RunEditError::InvalidWindow)?;
            let count = parent.len() + 1;
            total += count;
            if after {
                tail[1] = Some(ChildSpan::new(parent, 0..count));
            } else {
                head[0] = Some(ChildSpan::new(parent, 0..count));
            }
        }
        let whole = band.is_whole();
        Ok(Self {
            head,
            tail,
            pack: Packing::new(
                total,
                Geometry::max_internal_children(),
                Geometry::min_internal_children(),
                whole,
            )?,
            promote: whole && total == 1,
        })
    }

    pub(super) const fn outputs(&self) -> usize {
        self.pack.groups()
    }

    pub(super) const fn promotes(&self) -> bool {
        self.promote
    }

    pub(super) const fn reservations(&self) -> usize {
        if self.promote { 0 } else { self.outputs() }
    }

    pub(super) fn fill<A: Release>(
        self,
        parts: Parts<K, V>,
        nodes: &mut Spares<'_, K, V, A>,
    ) -> Parts<K, V> {
        let mut children = self
            .head
            .into_iter()
            .flatten()
            .flat_map(ChildSpan::take)
            .chain(parts.into_edges().into_iter().flatten())
            .chain(self.tail.into_iter().flatten().flat_map(ChildSpan::take));
        let mut out = Parts::new();
        if self.promote {
            out.push(children.next().expect("one published child"));
        } else {
            for i in 0..self.pack.groups() {
                let count = self.pack.size(i);
                let edge = nodes.take();
                Parts::write_parent(&edge, &mut children, count);
                out.push(edge);
            }
        }
        debug_assert!(children.next().is_none());
        out
    }
}
