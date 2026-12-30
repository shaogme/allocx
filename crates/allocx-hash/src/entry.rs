use core::{
    hash::{BuildHasher, Hash},
    mem::replace,
};

use allocx_core::{BudgetPort, Rebuild, Release, ReserveError, Unmetered};

use crate::{
    backend::{Backend, Hit, Search, Swiss},
    map::MapInsertError,
    storage::Table,
};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, PanicReport, Site};

/// A lookup whose vacant state could not be represented.
#[derive(Debug)]
pub struct TryEntryError<K> {
    error: ReserveError,
    key: K,
}

/// A stored entry held under an exclusive table borrow.
pub struct OccupiedEntry<
    'a,
    K,
    V,
    A: Release,
    S,
    B: Backend<K> = Swiss,
    P: BudgetPort<Rebuild> = Unmetered,
> {
    table: &'a mut Table<K, V, A, B, P>,
    hit: Hit,
    builder: &'a S,
}

/// A cached vacancy. Obtaining the handle does not allocate.
pub struct VacantEntry<
    'a,
    K,
    V,
    A: Release,
    S,
    B: Backend<K> = Swiss,
    P: BudgetPort<Rebuild> = Unmetered,
> {
    table: &'a mut Table<K, V, A, B, P>,
    builder: &'a S,
    key: K,
    hash: u64,
    token: usize,
}

/// Exclusive handle to a stored or prospective entry.
pub enum Entry<'a, K, V, A: Release, S, B: Backend<K> = Swiss, P: BudgetPort<Rebuild> = Unmetered> {
    /// The key was already present. Its original identity is retained.
    Occupied(OccupiedEntry<'a, K, V, A, S, B, P>),
    /// A key not yet present.
    Vacant(VacantEntry<'a, K, V, A, S, B, P>),
}

#[cfg(feature = "panic-api")]
impl<K> DescribePanic for TryEntryError<K> {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::reserve(self.error())
    }
}

impl<K> TryEntryError<K> {
    /// Returns the lookup error.
    pub fn error(&self) -> ReserveError {
        self.error
    }

    /// Recovers the unconsumed key.
    pub fn into_key(self) -> K {
        self.key
    }
}

impl<'a, K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> Entry<'a, K, V, A, S, B, P> {
    pub(crate) fn lookup(
        table: &'a mut Table<K, V, A, B, P>,
        builder: &'a S,
        key: K,
    ) -> Result<Self, TryEntryError<K>>
    where
        K: Hash + Eq,
        S: BuildHasher,
    {
        let hash = builder.hash_one(&key);
        match table.find(hash, |k| *k == key) {
            Search::Occupied(hit) => Ok(Self::Occupied(OccupiedEntry {
                table,
                hit,
                builder,
            })),
            Search::Vacant(token) => {
                if let Err(error) = table.check_vacancy(token) {
                    return Err(TryEntryError { key, error });
                }
                Ok(Self::Vacant(VacantEntry {
                    table,
                    builder,
                    key,
                    hash,
                    token,
                }))
            }
        }
    }

    /// Returns the stored or prospective key.
    pub fn key(&self) -> &K {
        match self {
            Self::Occupied(e) => e.key(),
            Self::Vacant(e) => e.key(),
        }
    }

    /// Invokes a callback only if the key already existed.
    pub fn and_modify(mut self, f: impl FnOnce(&mut V)) -> Self {
        if let Self::Occupied(ref mut e) = self {
            f(e.get_mut());
        }
        self
    }

    /// Inserts the given default if missing, panicking on resource failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn or_insert(self, value: V) -> &'a mut V
    where
        K: Hash,
        S: BuildHasher,
    {
        self.or_insert_with_at(|| value, const { Site::new("HashMap::Entry::or_insert") })
    }

    /// Computes a missing value lazily. Panics on resource failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn or_insert_with(self, f: impl FnOnce() -> V) -> &'a mut V
    where
        K: Hash,
        S: BuildHasher,
    {
        self.or_insert_with_at(f, const { Site::new("HashMap::Entry::or_insert_with") })
    }

    /// Inserts the default value on miss, panicking on resource failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn or_default(self) -> &'a mut V
    where
        K: Hash,
        S: BuildHasher,
        V: Default,
    {
        self.or_insert_with_at(
            V::default,
            const { Site::new("HashMap::Entry::or_default") },
        )
    }

    #[cfg(feature = "panic-api")]
    #[track_caller]
    fn or_insert_with_at(self, default: impl FnOnce() -> V, site: Site) -> &'a mut V
    where
        K: Hash,
        S: BuildHasher,
    {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => PanicReport::or_raise(entry.try_insert(default()), site),
        }
    }
}

impl<'a, K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>>
    OccupiedEntry<'a, K, V, A, S, B, P>
{
    /// Returns the hash builder borrowed with this handle.
    pub fn hasher(&self) -> &S {
        self.builder
    }

    /// Borrows the original key.
    pub fn key(&self) -> &K {
        self.table.pair(self.hit.slot).0
    }

    /// Borrows the value.
    pub fn get(&self) -> &V {
        self.table.pair(self.hit.slot).1
    }

    /// Mutably borrows the value.
    pub fn get_mut(&mut self) -> &mut V {
        self.table.pair_mut(self.hit.slot).1
    }

    /// Replaces and returns the old value.
    pub fn insert(&mut self, value: V) -> V {
        replace(self.get_mut(), value)
    }

    /// Borrows the value for the remainder of the original map borrow.
    pub fn into_mut(self) -> &'a mut V {
        self.table.pair_mut(self.hit.slot).1
    }

    /// Removes both stored objects.
    pub fn remove_entry(self) -> (K, V) {
        // SAFETY: The exclusive borrow has prevented structural changes since lookup.
        unsafe { self.table.remove(self.hit) }
    }

    /// Removes the entry and discards its key.
    pub fn remove(self) -> V {
        self.remove_entry().1
    }
}

impl<'a, K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>>
    VacantEntry<'a, K, V, A, S, B, P>
{
    /// Borrows the prospective key.
    pub fn key(&self) -> &K {
        &self.key
    }

    /// Cancels insertion and returns the key.
    pub fn into_key(self) -> K {
        self.key
    }

    /// Returns both inputs on failure; a successful rebuild revisits placement.
    pub fn try_insert(self, value: V) -> Result<&'a mut V, MapInsertError<K, V>>
    where
        K: Hash,
        S: BuildHasher,
    {
        // SAFETY: This handle keeps the vacant token under exclusive borrow.
        let i = unsafe {
            self.table
                .insert(self.hash, self.token, (self.key, value), self.builder)
        }
        .map_err(MapInsertError::from_pair)?;
        Ok(self.table.pair_mut(i).1)
    }

    /// Inserts at the cached vacancy and borrows the inserted value.
    ///
    /// # Panics
    /// Panics if insertion cannot reserve storage.
    /// For a recoverable error use [`Self::try_insert`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert(self, value: V) -> &'a mut V
    where
        K: Hash,
        S: BuildHasher,
    {
        PanicReport::or_raise(
            self.try_insert(value),
            const { Site::new("HashMap::VacantEntry::insert") },
        )
    }
}
