use allocx_core::{Release, ReserveError};

use crate::{BPlus, backend::Backend, map::TreeInsertError};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, PanicReport, Site};

/// An entry lookup failure that retains the input key.
#[derive(Debug)]
pub struct TryEntryError<K> {
    error: ReserveError,
    key: K,
}

/// An exclusive handle to a live entry.
pub struct OccupiedEntry<'a, K: 'a, V: 'a, A: Release + 'a, B: Backend = BPlus> {
    slot: B::Occupied<'a, K, V, A>,
}

/// An input key and enough search state to insert without searching again.
pub struct VacantEntry<'a, K: 'a, V: 'a, A: Release + 'a, B: Backend = BPlus> {
    slot: B::Vacant<'a, K, V, A>,
}

/// A successful lookup. A vacant entry holds a search path, not a reservation.
pub enum Entry<'a, K: 'a, V: 'a, A: Release + 'a, B: Backend = BPlus> {
    /// The key already exists in the map.
    Occupied(OccupiedEntry<'a, K, V, A, B>),
    /// The key is absent.
    Vacant(VacantEntry<'a, K, V, A, B>),
}

pub(crate) type EntryResult<'a, K, V, A, B> = Result<Entry<'a, K, V, A, B>, TryEntryError<K>>;

pub trait OccupiedSlot<'a, K, V> {
    fn key(&self) -> &K;

    fn get(&self) -> &V;

    fn get_mut(&mut self) -> &mut V;

    fn into_mut(self) -> &'a mut V;

    fn insert(&mut self, value: V) -> V;

    fn remove_entry(self) -> (K, V);
}

pub trait VacantSlot<'a, K, V> {
    fn key(&self) -> &K;

    fn into_key(self) -> K;

    fn try_insert(self, value: V) -> Result<&'a mut V, TreeInsertError<K, V>>;
}

#[cfg(feature = "panic-api")]
impl<K> DescribePanic for TryEntryError<K> {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::reserve(self.error())
    }
}

impl<K> TryEntryError<K> {
    pub(crate) fn new(error: ReserveError, key: K) -> Self {
        Self { error, key }
    }

    /// Returns the error which prevented preparing an entry.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Recovers the key which was not used.
    pub fn into_key(self) -> K {
        self.key
    }
}

impl<'a, K, V, A: Release, B: Backend> Entry<'a, K, V, A, B> {
    #[inline]
    pub(crate) fn occupied(slot: B::Occupied<'a, K, V, A>) -> Self {
        Self::Occupied(OccupiedEntry { slot })
    }

    #[inline]
    pub(crate) fn vacant(slot: B::Vacant<'a, K, V, A>) -> Self {
        Self::Vacant(VacantEntry { slot })
    }

    /// Borrows the stored or prospective key.
    pub fn key(&self) -> &K {
        match self {
            Self::Occupied(entry) => entry.key(),
            Self::Vacant(entry) => entry.key(),
        }
    }

    /// Changes the occupied value, if any, and returns this entry.
    pub fn and_modify(mut self, function: impl FnOnce(&mut V)) -> Self {
        if let Self::Occupied(entry) = &mut self {
            function(entry.get_mut());
        }
        self
    }

    /// Returns the value, inserting `default` when vacant.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn or_insert(self, default: V) -> &'a mut V {
        self.or_insert_with_at(
            || default,
            const { Site::new("BTreeMap::Entry::or_insert") },
        )
    }

    /// Returns the value, calling `default` only when vacant.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn or_insert_with(self, default: impl FnOnce() -> V) -> &'a mut V {
        self.or_insert_with_at(
            default,
            const { Site::new("BTreeMap::Entry::or_insert_with") },
        )
    }

    /// Returns the value, inserting its default only when vacant.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with_at(
            V::default,
            const { Site::new("BTreeMap::Entry::or_default") },
        )
    }

    #[cfg(feature = "panic-api")]
    #[track_caller]
    fn or_insert_with_at(self, default: impl FnOnce() -> V, site: Site) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => PanicReport::or_raise(entry.try_insert(default()), site),
        }
    }
}

impl<'a, K, V, A: Release, B: Backend> OccupiedEntry<'a, K, V, A, B> {
    /// Returns the stored key.
    pub fn key(&self) -> &K {
        self.slot.key()
    }

    /// Returns the stored value.
    pub fn get(&self) -> &V {
        self.slot.get()
    }

    /// Exclusively borrows the stored value.
    pub fn get_mut(&mut self) -> &mut V {
        self.slot.get_mut()
    }

    /// Releases the handle but keeps the exclusive value borrow.
    pub fn into_mut(self) -> &'a mut V {
        self.slot.into_mut()
    }

    /// Replaces the value and returns the previous value.
    pub fn insert(&mut self, value: V) -> V {
        self.slot.insert(value)
    }

    /// Removes and returns the actual stored key and value.
    pub fn remove_entry(self) -> (K, V) {
        self.slot.remove_entry()
    }

    /// Removes the pair and returns its value.
    pub fn remove(self) -> V {
        let (key, value) = self.remove_entry();
        drop(key);
        value
    }
}

impl<'a, K, V, A: Release, B: Backend> VacantEntry<'a, K, V, A, B> {
    /// Borrows the prospective key.
    pub fn key(&self) -> &K {
        self.slot.key()
    }

    /// Takes back the prospective key without inserting.
    pub fn into_key(self) -> K {
        self.slot.into_key()
    }

    /// Inserts and borrows the new value, or recovers both inputs on failure.
    pub fn try_insert(self, value: V) -> Result<&'a mut V, TreeInsertError<K, V>> {
        self.slot.try_insert(value)
    }

    /// Inserts and borrows the value, panicking on reservation failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert(self, value: V) -> &'a mut V {
        PanicReport::or_raise(
            self.try_insert(value),
            const { Site::new("BTreeMap::VacantEntry::insert") },
        )
    }
}
