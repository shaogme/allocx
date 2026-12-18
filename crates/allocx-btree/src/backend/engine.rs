use core::{borrow::Borrow, iter::FusedIterator, ops::RangeBounds};

use allocx_core::{Release, ReserveError};

use crate::{
    backend::{Backend, Detached, Root, Shape, State},
    entry::{EntryResult, OccupiedSlot, VacantSlot},
    iter::FilterCursor,
    map::{InsertOutcome, RangeError, TreeInsertError},
};

#[cfg(feature = "diagnostics")]
use crate::backend::TreeStructure;

pub trait Engine: Sized {
    type Edge<K, V>;
    type Iter<'a, K: 'a, V: 'a>: DoubleEndedIterator<Item = (&'a K, &'a V)>
        + ExactSizeIterator
        + FusedIterator
        + Clone;
    type IterMut<'a, K: 'a, V: 'a>: DoubleEndedIterator<Item = (&'a K, &'a mut V)>
        + ExactSizeIterator
        + FusedIterator;
    type Range<'a, K: 'a, V: 'a>: DoubleEndedIterator<Item = (&'a K, &'a V)> + FusedIterator + Clone;
    type RangeMut<'a, K: 'a, V: 'a>: DoubleEndedIterator<Item = (&'a K, &'a mut V)> + FusedIterator;
    type Occupied<'a, K: 'a, V: 'a, A: Release + 'a>: OccupiedSlot<'a, K, V>;
    type Vacant<'a, K: 'a, V: 'a, A: Release + 'a>: VacantSlot<'a, K, V>;
    type Filter<'a, K: 'a, V: 'a, A: Release + 'a>: FilterCursor<K, V>;
    type Forest<'a, K, V, A: Release + 'a>: Shape<K, V, Self::Edge<K, V>>;
    type Evacuation<'a, K, V, A: Release + 'a>: Detached<K, V>;

    fn get<'a, K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &'a State<Self::Edge<K, V>, A>,
        key: &Q,
    ) -> Option<&'a V>;

    fn get_key<'a, K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &'a State<Self::Edge<K, V>, A>,
        key: &Q,
    ) -> Option<&'a K>;

    fn get_key_value<'a, K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &'a State<Self::Edge<K, V>, A>,
        key: &Q,
    ) -> Option<(&'a K, &'a V)>;

    fn get_mut<'a, K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &'a mut State<Self::Edge<K, V>, A>,
        key: &Q,
    ) -> Option<&'a mut V>;

    fn contains<K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &State<Self::Edge<K, V>, A>,
        key: &Q,
    ) -> bool;

    fn first<K, V, A: Release>(tree: &State<Self::Edge<K, V>, A>) -> Option<(&K, &V)>;

    fn last<K, V, A: Release>(tree: &State<Self::Edge<K, V>, A>) -> Option<(&K, &V)>;

    fn pop_first<K, V, A: Release>(tree: &mut State<Self::Edge<K, V>, A>) -> Option<(K, V)>;

    fn pop_last<K, V, A: Release>(tree: &mut State<Self::Edge<K, V>, A>) -> Option<(K, V)>;

    fn iter<K, V>(root: &Root<Self::Edge<K, V>>) -> Self::Iter<'_, K, V>;

    fn iter_mut<K, V, A: Release>(tree: &mut State<Self::Edge<K, V>, A>)
    -> Self::IterMut<'_, K, V>;

    fn range<K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized, R: RangeBounds<Q>>(
        tree: &State<Self::Edge<K, V>, A>,
        bounds: R,
    ) -> Result<Self::Range<'_, K, V>, RangeError>;

    fn range_mut<K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized, R: RangeBounds<Q>>(
        tree: &mut State<Self::Edge<K, V>, A>,
        bounds: R,
    ) -> Result<Self::RangeMut<'_, K, V>, RangeError>;

    fn insert<K: Ord, V, A: Release>(
        tree: &mut State<Self::Edge<K, V>, A>,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>>;

    fn entry<K: Ord, V, A: Release>(
        tree: &mut State<Self::Edge<K, V>, A>,
        key: K,
    ) -> EntryResult<'_, K, V, A, Self>
    where
        Self: Backend;

    fn remove<K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &mut State<Self::Edge<K, V>, A>,
        key: &Q,
    ) -> Option<(K, V)>;

    fn filter<K, V, A: Release>(tree: &mut State<Self::Edge<K, V>, A>)
    -> Self::Filter<'_, K, V, A>;

    fn clear<K, V, A: Release>(tree: &mut State<Self::Edge<K, V>, A>);

    fn clone_root<K: Clone, V: Clone, A: Release, A2: Release>(
        tree: &State<Self::Edge<K, V>, A>,
        dest: &A2,
    ) -> Result<Root<Self::Edge<K, V>>, ReserveError>;

    fn reserve<K, V, A: Release>(
        allocator: &A,
        len: usize,
    ) -> Result<Self::Forest<'_, K, V, A>, ReserveError>;

    fn detach<K, V, A: Release>(
        allocator: &A,
        root: Root<Self::Edge<K, V>>,
        len: usize,
    ) -> Self::Evacuation<'_, K, V, A>;

    #[cfg(feature = "diagnostics")]
    fn structure<K, V, A: Release>(tree: &State<Self::Edge<K, V>, A>) -> TreeStructure;

    /// The consuming iterator may clear the tree when asked to skip past its end.
    const CLEAR_ON_EXHAUSTED_SKIP: bool;
}
