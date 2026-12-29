use core::{
    borrow::Borrow,
    cmp::Ordering,
    ops::{Bound, RangeBounds},
};

use crate::{
    map::RangeError,
    plus::{
        node::{Geometry, LeafPtr, NodePtr},
        search::TreeSearch,
    },
};

#[cfg(feature = "diagnostics")]
use crate::plus::diagnostics::BPlusDiagnostics;

pub(super) struct Position<K, V> {
    leaf: LeafPtr<K, V>,
    index: usize,
}

pub(super) struct RangePositions<K, V> {
    front: Option<Position<K, V>>,
    back: Option<Position<K, V>>,
}

const EDGE_BITS: u32 = 6;

// Every child index fits a digit; a valid root-to-leaf path cannot overflow.
const _: () = assert!(Geometry::max_internal_children() <= 1 << EDGE_BITS);
const _: () = assert!(Geometry::max_path() <= (u128::BITS / EDGE_BITS) as usize);

struct Route<K, V> {
    leaf: LeafPtr<K, V>,
    order: u128,
}

type Endpoints<K, V> = (Option<Position<K, V>>, Option<Position<K, V>>);

impl<K, V> RangePositions<K, V> {
    pub(super) fn split(self) -> Endpoints<K, V> {
        (self.front, self.back)
    }

    fn empty() -> Self {
        Self {
            front: None,
            back: None,
        }
    }

    fn ordered(front: Position<K, V>, back: Position<K, V>, distinct_in_order: bool) -> Self {
        let ordered = if front.leaf.ptr_eq(back.leaf) {
            front.index <= back.index
        } else {
            distinct_in_order
        };
        if !ordered {
            return Self::empty();
        }
        Self {
            front: Some(front),
            back: Some(back),
        }
    }
}

impl<K, V> Route<K, V> {
    fn precedes(&self, other: &Self) -> bool {
        // All leaves of one tree are at the same depth; their owning edges
        // are in exactly the order of the doubly linked leaf chain.
        self.order < other.order
    }
}

impl<K, V> Copy for Position<K, V> {}

impl<K, V> Clone for Position<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

pub(super) struct TreeCursor;

fn start_key<Q: ?Sized>(bound: Bound<&Q>) -> Option<&Q> {
    match bound {
        Bound::Included(key) | Bound::Excluded(key) => Some(key),
        Bound::Unbounded => None,
    }
}

fn end_key<Q: ?Sized>(bound: Bound<&Q>) -> Option<&Q> {
    match bound {
        Bound::Included(key) | Bound::Excluded(key) => Some(key),
        Bound::Unbounded => None,
    }
}

impl TreeCursor {
    pub(super) fn first_leaf<K, V>(mut node: NodePtr<K, V>) -> Option<LeafPtr<K, V>> {
        loop {
            if let Some(leaf) = node.leaf() {
                return Some(leaf);
            }
            node = node.internal()?.child(0)?;
        }
    }

    pub(super) fn last_leaf<K, V>(mut node: NodePtr<K, V>) -> Option<LeafPtr<K, V>> {
        loop {
            if let Some(leaf) = node.leaf() {
                return Some(leaf);
            }
            let internal = node.internal()?;
            node = internal.child(internal.len())?;
        }
    }

    fn route<K: Borrow<Q>, V, Q: Ord + ?Sized>(
        mut node: NodePtr<K, V>,
        bound: Bound<&Q>,
        front: bool,
    ) -> Option<Route<K, V>> {
        let query = start_key(bound);
        let mut order = 0;
        loop {
            if let Some(leaf) = node.leaf() {
                return Some(Route { leaf, order });
            }
            let internal = node.internal()?;
            let edge = match query {
                Some(query) => TreeSearch::route(internal, query)?,
                None if front => 0,
                None => internal.len(),
            };
            node = internal.child(edge)?;
            order = (order << EDGE_BITS) | edge as u128;
        }
    }

    fn position_in_leaf<K: Borrow<Q>, V, Q: Ord + ?Sized>(
        leaf: LeafPtr<K, V>,
        bound: Bound<&Q>,
        front: bool,
    ) -> Option<Position<K, V>> {
        let len = leaf.len();
        let index = match (bound, front) {
            (Bound::Included(query), true) | (Bound::Excluded(query), false) => {
                TreeSearch::leaf_lower_bound(leaf, query)
            }
            (Bound::Excluded(query), true) | (Bound::Included(query), false) => {
                TreeSearch::leaf_upper_bound(leaf, query)
            }
            (Bound::Unbounded, true) => 0,
            (Bound::Unbounded, false) => len,
        };
        if index > len {
            return None;
        }
        if front {
            if index < len {
                Some(Position { leaf, index })
            } else {
                let leaf = leaf.next()?;
                (leaf.len() != 0).then_some(Position { leaf, index: 0 })
            }
        } else if let Some(index) = index.checked_sub(1) {
            Some(Position { leaf, index })
        } else {
            let leaf = leaf.previous()?;
            let index = leaf.len().checked_sub(1)?;
            Some(Position { leaf, index })
        }
    }

    pub(super) fn range_positions<K, V, Q, R>(
        root: Option<NodePtr<K, V>>,
        bounds: R,
    ) -> Result<RangePositions<K, V>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        let start = bounds.start_bound();
        let end = bounds.end_bound();
        if let (Some(start_key), Some(end_key)) = (start_key(start), end_key(end)) {
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            let ordering = start_key.cmp(end_key);
            if ordering == Ordering::Greater
                || (ordering == Ordering::Equal
                    && matches!(start, Bound::Excluded(_))
                    && matches!(end, Bound::Excluded(_)))
            {
                return Err(RangeError::InvalidBounds);
            }
        }
        let Some(root) = root else {
            return Ok(RangePositions::empty());
        };
        if let Some(leaf) = root.leaf() {
            return Ok(Self::single_leaf(leaf, start, end));
        }
        let Some(origin) = Self::route(root, start, true) else {
            return Ok(RangePositions::empty());
        };
        let Some(front) = Self::position_in_leaf(origin.leaf, start, true) else {
            return Ok(RangePositions::empty());
        };
        Ok(Self::range_end(root, origin, front, end))
    }

    fn single_leaf<K: Borrow<Q>, V, Q: Ord + ?Sized>(
        leaf: LeafPtr<K, V>,
        start: Bound<&Q>,
        end: Bound<&Q>,
    ) -> RangePositions<K, V> {
        match (
            Self::position_in_leaf(leaf, start, true),
            Self::position_in_leaf(leaf, end, false),
        ) {
            (Some(front), Some(back)) => RangePositions::ordered(front, back, false),
            _ => RangePositions::empty(),
        }
    }

    fn range_end<K: Borrow<Q>, V, Q: Ord + ?Sized>(
        root: NodePtr<K, V>,
        origin: Route<K, V>,
        front: Position<K, V>,
        end: Bound<&Q>,
    ) -> RangePositions<K, V> {
        if let Some(query) = end_key(end) {
            // SAFETY: The resolved front is a live slot of a nonempty leaf.
            let last = unsafe { &*front.leaf.key_pointer(front.leaf.len() - 1) };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            if last.borrow().cmp(query) != Ordering::Less {
                // A preceding leaf would put the endpoints in reverse order.
                // Even an inconsistent comparator cannot let that leaf through.
                return Self::position_in_leaf(front.leaf, end, false)
                    .map_or_else(RangePositions::empty, |back| {
                        RangePositions::ordered(front, back, false)
                    });
            }
        }
        let Some(terminal) = Self::route(root, end, false) else {
            return RangePositions::empty();
        };
        let Some(back) = Self::position_in_leaf(terminal.leaf, end, false) else {
            return RangePositions::empty();
        };

        // Routed endpoint adjustments move at most one leaf inward. For distinct
        // leaves, forward order can be lost only if the routes were already out of
        // order, or both moved across the very same link in opposite directions.
        let crossed = !origin.leaf.ptr_eq(front.leaf)
            && !terminal.leaf.ptr_eq(back.leaf)
            && front.leaf.ptr_eq(terminal.leaf);
        RangePositions::ordered(front, back, origin.precedes(&terminal) && !crossed)
    }

    pub(super) fn same_position<K, V>(left: Position<K, V>, right: Position<K, V>) -> bool {
        left.leaf.ptr_eq(right.leaf) && left.index == right.index
    }

    pub(super) fn advance<K, V>(position: Position<K, V>) -> Option<Position<K, V>> {
        let next_index = position.index + 1;
        if next_index < position.leaf.len() {
            return Some(Position {
                leaf: position.leaf,
                index: next_index,
            });
        }
        position.leaf.next().map(|leaf| Position { leaf, index: 0 })
    }

    pub(super) fn retreat<K, V>(position: Position<K, V>) -> Option<Position<K, V>> {
        if position.index > 0 {
            return Some(Position {
                leaf: position.leaf,
                index: position.index - 1,
            });
        }
        let leaf = position.leaf.previous()?;
        leaf.len()
            .checked_sub(1)
            .map(|index| Position { leaf, index })
    }

    pub(super) fn skip_forward<K, V>(
        mut position: Position<K, V>,
        back: Position<K, V>,
        mut count: usize,
    ) -> Option<Position<K, V>> {
        while count > 0 {
            let at_back_leaf = position.leaf.ptr_eq(back.leaf);
            let available = if at_back_leaf {
                back.index.checked_sub(position.index)? + 1
            } else {
                position.leaf.len().checked_sub(position.index)?
            };
            if count < available {
                position.index += count;
                return Some(position);
            }
            if at_back_leaf {
                return None;
            }
            count -= available;
            position = Position {
                leaf: position.leaf.next()?,
                index: 0,
            };
        }
        Some(position)
    }

    pub(super) fn skip_backward<K, V>(
        mut position: Position<K, V>,
        front: Position<K, V>,
        mut count: usize,
    ) -> Option<Position<K, V>> {
        while count > 0 {
            let at_front_leaf = position.leaf.ptr_eq(front.leaf);
            let available = if at_front_leaf {
                position.index.checked_sub(front.index)? + 1
            } else {
                position.index + 1
            };
            if count < available {
                position.index -= count;
                return Some(position);
            }
            if at_front_leaf {
                return None;
            }
            count -= available;
            let leaf = position.leaf.previous()?;
            position = Position {
                leaf,
                index: leaf.len().checked_sub(1)?,
            };
        }
        Some(position)
    }

    pub(super) fn range_size_hint<K, V>(
        front: Option<Position<K, V>>,
        back: Option<Position<K, V>>,
        finished: bool,
    ) -> (usize, Option<usize>) {
        if finished {
            return (0, Some(0));
        }
        let (Some(front), Some(back)) = (front, back) else {
            return (0, Some(0));
        };
        if front.leaf.ptr_eq(back.leaf) {
            let Some(remaining) = back
                .index
                .checked_sub(front.index)
                .and_then(|distance| distance.checked_add(1))
            else {
                return (0, None);
            };
            return (remaining, Some(remaining));
        }
        let remaining = (front.leaf.len() - front.index).saturating_add(back.index + 1);
        if front.leaf.next().is_some_and(|next| next.ptr_eq(back.leaf)) {
            (remaining, Some(remaining))
        } else {
            (remaining, None)
        }
    }
}

impl<K, V> Position<K, V> {
    pub(super) const fn new(leaf: LeafPtr<K, V>, index: usize) -> Self {
        Self { leaf, index }
    }

    pub(super) const fn leaf(self) -> LeafPtr<K, V> {
        self.leaf
    }

    pub(super) const fn index(self) -> usize {
        self.index
    }
}
