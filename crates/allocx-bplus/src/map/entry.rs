use core::iter::FusedIterator;

use allocx_core::{Release, ReserveError};

use crate::{
    map::{BPlusTreeMap, TreeInsertError},
    prepared_insertion::{OccupiedLocation, PreparedInsertion},
};

/// An entry lookup failure that returns the key and capacity error.
#[derive(Debug)]
pub struct TryEntryError<K> {
    error: ReserveError,
    key: K,
}

impl<K> TryEntryError<K> {
    pub(super) fn new(error: ReserveError, key: K) -> Self {
        Self { error, key }
    }

    /// Returns the capacity error that prevented entry creation.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Recovers the key that could not be represented by a vacant entry.
    pub fn into_key(self) -> K {
        self.key
    }
}

/// A mutable handle to an existing map entry.
pub struct OccupiedEntry<'a, K, V, A: Release> {
    inner: OccupiedLocation<'a, K, V, A>,
}

impl<'a, K, V, A: Release> OccupiedEntry<'a, K, V, A> {
    pub(super) fn new(inner: OccupiedLocation<'a, K, V, A>) -> Self {
        Self { inner }
    }
}

/// A handle to an absent map entry with its search path cached.
pub struct VacantEntry<'a, K, V, A: Release> {
    inner: PreparedInsertion<'a, K, V, A>,
}

impl<'a, K, V, A: Release> VacantEntry<'a, K, V, A> {
    pub(super) fn new(inner: PreparedInsertion<'a, K, V, A>) -> Self {
        Self { inner }
    }
}

/// A fallible entry lookup with a cached vacant search path.
pub enum Entry<'a, K, V, A: Release> {
    /// The key already exists in the map.
    Occupied(OccupiedEntry<'a, K, V, A>),
    /// The key is absent and its search path is cached.
    Vacant(VacantEntry<'a, K, V, A>),
}

/// A mutable iterator that removes matching entries from its borrowed map.
pub struct ExtractIf<'a, K, V, A: Release, F> {
    map: &'a mut BPlusTreeMap<K, V, A>,
    predicate: F,
    index: usize,
    finished: bool,
}

impl<'a, K, V, A: Release, F> ExtractIf<'a, K, V, A, F> {
    pub(super) fn new(map: &'a mut BPlusTreeMap<K, V, A>, predicate: F) -> Self {
        Self {
            map,
            predicate,
            index: 0,
            finished: false,
        }
    }
}

impl<'a, K, V, A: Release> Entry<'a, K, V, A> {
    /// Returns the stored or prospective key associated with this entry.
    pub fn key(&self) -> &K {
        match self {
            Self::Occupied(entry) => entry.key(),
            Self::Vacant(entry) => entry.key(),
        }
    }

    /// Applies `function` to an occupied value and returns the entry handle.
    pub fn and_modify<F>(mut self, function: F) -> Self
    where
        F: FnOnce(&mut V),
    {
        if let Self::Occupied(entry) = &mut self {
            function(entry.get_mut());
        }
        self
    }

    /// Returns the value, inserting `default` when the entry is vacant.
    #[cfg(feature = "panic-api")]
    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(default),
        }
    }

    /// Returns the value, lazily creating it when the entry is vacant.
    #[cfg(feature = "panic-api")]
    pub fn or_insert_with<F>(self, default: F) -> &'a mut V
    where
        F: FnOnce() -> V,
    {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(default()),
        }
    }

    /// Returns the value, inserting `V::default()` when the entry is vacant.
    #[cfg(feature = "panic-api")]
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }
}

impl<'a, K, V, A: Release> OccupiedEntry<'a, K, V, A> {
    /// Returns the stored key.
    pub fn key(&self) -> &K {
        // SAFETY: The occupied entry retains an exclusive borrow of the live map slot.
        unsafe { &*self.inner.key_pointer() }
    }

    /// Returns a shared reference to the stored value.
    pub fn get(&self) -> &V {
        // SAFETY: The occupied entry retains an exclusive borrow of the live map slot.
        unsafe { &*self.inner.value_pointer() }
    }

    /// Returns mutable access to the stored value.
    pub fn get_mut(&mut self) -> &mut V {
        // SAFETY: The occupied entry uniquely borrows the map and this value slot.
        unsafe { &mut *self.inner.value_pointer() }
    }

    /// Returns the stored value and releases the entry handle.
    pub fn into_mut(self) -> &'a mut V {
        // SAFETY: The entry owns the unique map borrow for the returned reference.
        unsafe { &mut *self.inner.value_pointer() }
    }

    /// Replaces the value and returns the previous value.
    pub fn insert(&mut self, value: V) -> V {
        self.inner.replace(value)
    }

    /// Removes and returns the stored key and value.
    pub fn remove_entry(self) -> (K, V) {
        self.inner.remove_entry()
    }

    /// Removes the entry and returns its value.
    pub fn remove(self) -> V {
        let (key, value) = self.remove_entry();
        drop(key);
        value
    }
}

impl<'a, K, V, A: Release> VacantEntry<'a, K, V, A> {
    /// Returns the prospective key.
    pub fn key(&self) -> &K {
        self.inner.key()
    }

    /// Returns the prospective key and releases the cached search path.
    pub fn into_key(self) -> K {
        self.inner.into_key()
    }

    /// Inserts the value, returning allocation failure with both inputs.
    pub fn try_insert(self, value: V) -> Result<&'a mut V, TreeInsertError<K, V>> {
        self.inner
            .try_insert(value)
            .map_err(|error| TreeInsertError::new(error.error, error.key, error.value))
    }

    /// Inserts the value, panicking if the allocator cannot provide required nodes.
    #[cfg(feature = "panic-api")]
    pub fn insert(self, value: V) -> &'a mut V {
        match self.try_insert(value) {
            Ok(value) => value,
            Err(error) => {
                drop(error);
                panic!("B+ tree vacant entry insertion failed to allocate a node");
            }
        }
    }
}

impl<'a, K, V, A: Release, F> Iterator for ExtractIf<'a, K, V, A, F>
where
    K: Ord,
    F: FnMut(&K, &mut V) -> bool,
{
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        loop {
            if self.index >= self.map.len() {
                self.finished = true;
                return None;
            }
            let index = self.index;
            let remove_key = {
                let mut iter = self.map.iter_mut();
                let Some((key, value)) = iter.nth(index) else {
                    self.finished = true;
                    return None;
                };
                (self.predicate)(key, value).then_some(key as *const K)
            };
            if let Some(key) = remove_key {
                // SAFETY: The iterator borrow ended, the pointer still addresses the selected key,
                // and no structural mutation occurred between selection and this removal.
                if let Some(entry) = unsafe { self.map.remove_entry_by_pointer(key) } {
                    return Some(entry);
                }
                self.finished = true;
                return None;
            }
            self.index += 1;
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.map.len().saturating_sub(self.index)))
    }
}

impl<K, V, A: Release, F> FusedIterator for ExtractIf<'_, K, V, A, F>
where
    K: Ord,
    F: FnMut(&K, &mut V) -> bool,
{
}
