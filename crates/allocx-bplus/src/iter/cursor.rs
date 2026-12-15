use core::{
    borrow::Borrow,
    cmp::Ordering,
    ops::{Bound, RangeBounds},
};

use crate::{
    map::RangeError,
    node::{LeafPtr, NodePtr},
    search::TreeSearch,
};

#[cfg(feature = "diagnostics")]
use crate::diagnostics::BPlusDiagnostics;

pub(super) struct Position<K, V> {
    leaf: LeafPtr<K, V>,
    index: usize,
}

pub(super) struct RangePositions<K, V> {
    pub(super) front: Option<Position<K, V>>,
    pub(super) back: Option<Position<K, V>>,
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

    fn leaf_for_query<K, V, Q>(mut node: NodePtr<K, V>, query: &Q) -> Option<LeafPtr<K, V>>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        loop {
            if let Some(leaf) = node.leaf() {
                return Some(leaf);
            }
            let internal = node.internal()?;
            node = internal.child(TreeSearch::route(internal, query)?)?;
        }
    }

    fn position_for_bound<K, V, Q>(
        root: NodePtr<K, V>,
        bound: Bound<&Q>,
        is_start: bool,
    ) -> Option<Position<K, V>>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let query = match bound {
            Bound::Included(query) | Bound::Excluded(query) => query,
            Bound::Unbounded => {
                let leaf = if is_start {
                    Self::first_leaf(root)?
                } else {
                    Self::last_leaf(root)?
                };
                let index = if is_start {
                    0
                } else {
                    leaf.len().checked_sub(1)?
                };
                return Some(Position { leaf, index });
            }
        };
        let leaf = Self::leaf_for_query(root, query)?;
        let index = match (bound, is_start) {
            (Bound::Included(_), true) | (Bound::Excluded(_), false) => {
                TreeSearch::leaf_lower_bound(leaf, query)
            }
            (Bound::Excluded(_), true) | (Bound::Included(_), false) => {
                TreeSearch::leaf_upper_bound(leaf, query)
            }
            (Bound::Unbounded, _) => 0,
        };
        if is_start {
            if index < leaf.len() {
                Some(Position { leaf, index })
            } else {
                leaf.next().map(|leaf| Position { leaf, index: 0 })
            }
        } else if let Some(index) = index.checked_sub(1) {
            Some(Position { leaf, index })
        } else {
            let leaf = leaf.previous()?;
            leaf.len()
                .checked_sub(1)
                .map(|index| Position { leaf, index })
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
            return Ok(RangePositions {
                front: None,
                back: None,
            });
        };
        let Some(front) = Self::position_for_bound(root, start, true) else {
            return Ok(RangePositions {
                front: None,
                back: None,
            });
        };
        // A bounded end at or before this leaf's last key cannot admit any later
        // leaf. Reuse the usual endpoint search (including the previous-leaf
        // adjustment when the interval is empty) without descending again.
        let mut back_root = root;
        if !root.is_leaf()
            && let Some(query) = end_key(end)
        {
            let leaf = front.leaf;
            // SAFETY: The resolved front is an initialized entry, so its live leaf
            // has a non-empty, sorted key prefix for the duration of the borrow.
            let last = unsafe { &*leaf.key_pointer(leaf.len() - 1) };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            if last.borrow().cmp(query) != Ordering::Less {
                back_root = NodePtr::from_leaf(leaf);
            }
        }
        let Some(back) = Self::position_for_bound(back_root, end, false) else {
            return Ok(RangePositions {
                front: None,
                back: None,
            });
        };
        // SAFETY: Both positions point to initialized entries in the borrowed tree.
        #[cfg(feature = "diagnostics")]
        BPlusDiagnostics::record_comparison();
        let ordering = unsafe {
            (&*front.leaf.key_pointer(front.index))
                .borrow()
                .cmp((&*back.leaf.key_pointer(back.index)).borrow())
        };
        if ordering == Ordering::Greater {
            return Ok(RangePositions {
                front: None,
                back: None,
            });
        }
        Ok(RangePositions {
            front: Some(front),
            back: Some(back),
        })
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
                back.index - position.index + 1
            } else {
                position.leaf.len() - position.index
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
                position.index - front.index + 1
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
                index: leaf.len() - 1,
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
