use core::{borrow::Borrow, ops::Range};

/// A borrowed lookup may compare to a stored key without constructing a K.
/// Equivalent values must feed the same hash input to the table's builder.
/// Violations can produce wrong lookup results, never an invalid memory access.
pub trait Equivalent<K: ?Sized> {
    /// Whether this query denotes the given stored key.
    fn equivalent(&self, key: &K) -> bool;
}

impl<Q: Eq + ?Sized, K: Borrow<Q> + ?Sized> Equivalent<K> for Q {
    #[inline]
    fn equivalent(&self, key: &K) -> bool {
        self == key.borrow()
    }
}

/// A projected item and its rank at the time of the operation.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Ranked<T> {
    /// Current position (or the previous position of a removed item).
    pub rank: usize,
    /// Borrowed projection or removed value.
    pub item: T,
}

/// An invalid half-open rank range; the collection was not changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RangeError {
    /// Input range, without normalization.
    pub range: Range<usize>,
    /// Live count at validation.
    pub len: usize,
}
