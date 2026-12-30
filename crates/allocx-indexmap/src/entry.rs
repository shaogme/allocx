use core::mem::replace;

use allocx_core::Release;

use crate::store::{Entry as Record, Store};

/// A lookup with one prepared insertion on a miss. No further allocation or
/// hashing is required to consume the vacant entry.
pub enum Entry<'a, K, V, A: Release> {
    /// Retains both the stored representative and the incoming equivalent key.
    Occupied(OccupiedEntry<'a, K, V>),
    /// Owns the input key and a vacancy valid for this exclusive borrow.
    Vacant(VacantEntry<'a, K, V, A>),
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
