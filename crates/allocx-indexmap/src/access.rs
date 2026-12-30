//! Borrowed queries, positional results and exclusive views of dense entries.
use core::{borrow::Borrow, iter::FusedIterator, mem::replace, ops::Range};

use allocx_core::{Release, typed::Tail};

use crate::store::{Entry as Record, Store};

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

/// An occupied position and the equivalent key used to find it.
pub struct OccupiedEntry<'a, K, V> {
    record: &'a mut Record<K, V>,
    input: K,
    rank: usize,
}

/// A reserved tail position. Discarding it may leave reserved capacity but
/// cannot append an element or change the logical order.
pub struct VacantEntry<'a, K, V, A: Release> {
    store: &'a mut Store<K, V, A>,
    key: K,
    hash: u64,
    slot: usize,
}

/// A lookup with one prepared insertion on a miss. No further allocation or
/// hashing is required to consume the vacant entry.
pub enum Entry<'a, K, V, A: Release> {
    /// Retains both the stored representative and the incoming equivalent key.
    Occupied(OccupiedEntry<'a, K, V>),
    /// Owns the input key and a vacancy valid for this exclusive borrow.
    Vacant(VacantEntry<'a, K, V, A>),
}

impl<'a, K, V> OccupiedEntry<'a, K, V> {
    pub(crate) fn new(record: &'a mut Record<K, V>, input: K, rank: usize) -> Self {
        Self {
            record,
            input,
            rank,
        }
    }

    /// Current rank of the equivalent entry.
    pub const fn rank(&self) -> usize {
        self.rank
    }

    /// The original representative, not the unused input.
    pub const fn key(&self) -> &K {
        &self.record.key
    }

    /// Borrows the stored value.
    pub const fn get(&self) -> &V {
        &self.record.value
    }

    /// Mutably borrows only the stored value.
    pub fn get_mut(&mut self) -> &mut V {
        &mut self.record.value
    }

    /// Returns the unused input, leaving the stored key unchanged.
    pub fn into_input_key(self) -> K {
        self.input
    }

    /// Installs only the already-matched representative and returns the original.
    /// Both its cached hash and its rank remain valid.
    pub fn replace_key(self) -> K {
        replace(&mut self.record.key, self.input)
    }
}

impl<'a, K, V, A: Release> VacantEntry<'a, K, V, A> {
    pub(crate) fn new(store: &'a mut Store<K, V, A>, key: K, hash: u64, slot: usize) -> Self {
        Self {
            store,
            key,
            hash,
            slot,
        }
    }

    /// Future rank of the insertion.
    pub const fn rank(&self) -> usize {
        self.store.entries().len()
    }

    /// The input that will be installed on insertion.
    pub const fn key(&self) -> &K {
        &self.key
    }

    /// Recovers the input without inserting.
    pub fn into_key(self) -> K {
        self.key
    }

    /// Commits into the already prepared storage, returning the installed value.
    pub fn insert(self, value: V) -> &'a mut V {
        let rank = self.store.append(
            self.slot,
            Record {
                hash: self.hash,
                key: self.key,
                value,
            },
        );
        &mut self.store.records_mut()[rank].value
    }
}

/// Removed entries in their original order. The map no longer contains these
/// entries, even if this iterator is forgotten. Drop normally destroys the rest.
pub struct Drain<'a, K, V, A: Release> {
    tail: Tail<'a, Record<K, V>, A>,
}

impl<'a, K, V, A: Release> Drain<'a, K, V, A> {
    pub(crate) const fn new(tail: Tail<'a, Record<K, V>, A>) -> Self {
        Self { tail }
    }
}

impl<K, V, A: Release> Iterator for Drain<'_, K, V, A> {
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.tail.next().map(|e| (e.key, e.value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.tail.size_hint()
    }
}

impl<K, V, A: Release> DoubleEndedIterator for Drain<'_, K, V, A> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.tail.next_back().map(|e| (e.key, e.value))
    }
}

impl<K, V, A: Release> ExactSizeIterator for Drain<'_, K, V, A> {}

impl<K, V, A: Release> FusedIterator for Drain<'_, K, V, A> {}
