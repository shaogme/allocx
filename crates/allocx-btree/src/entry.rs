use core::mem::replace;

use allocx_core::{Release, ReserveError};

use crate::{
    map::TreeInsertError,
    node::NodePtr,
    ops::{InsertionLocation, TreeEditor},
    search::{SearchPath, SearchResult, TreeSearch},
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

/// A mutable handle to an existing entry at any level of the tree.
///
/// A value borrow from the handle cannot outlive the map:
///
/// ```compile_fail,E0515
/// use allocx_btree::{BTreeMap, Entry};
/// use allocx_core::Release;
/// fn escape<A: Release>(mut map: BTreeMap<i32, i32, A>) -> &'static mut i32 {
///     match map.try_entry(0).expect("lookup") {
///         Entry::Occupied(entry) => entry.into_mut(),
///         Entry::Vacant(entry) => entry.try_insert(0).expect("insert"),
///     }
/// }
/// ```
pub struct OccupiedEntry<'a, K, V, A: Release> {
    editor: TreeEditor<'a, K, V, A>,
    node: NodePtr<K, V>,
    index: usize,
    path: SearchPath<K, V>,
}

/// An absent key with a cached path and split plan. No nodes have been reserved yet.
pub struct VacantEntry<'a, K, V, A: Release> {
    editor: TreeEditor<'a, K, V, A>,
    key: K,
    location: InsertionLocation<K, V>,
}

/// A fallible entry lookup with a cached vacant search path.
pub enum Entry<'a, K, V, A: Release> {
    /// The key already exists in the map.
    Occupied(OccupiedEntry<'a, K, V, A>),
    /// The key is absent and its search path is cached.
    Vacant(VacantEntry<'a, K, V, A>),
}

pub(crate) enum PreparedEntry<'a, K, V, A: Release> {
    Occupied {
        unused_key: K,
        location: OccupiedEntry<'a, K, V, A>,
    },
    Vacant(VacantEntry<'a, K, V, A>),
}

impl<'a, K, V, A: Release> PreparedEntry<'a, K, V, A> {
    pub(crate) fn new(editor: TreeEditor<'a, K, V, A>, key: K) -> Result<Self, (ReserveError, K)>
    where
        K: Ord,
    {
        let vacant = match TreeSearch::search(editor.root(), &key) {
            SearchResult::Found { node, index, path } => {
                return Ok(Self::Occupied {
                    unused_key: key,
                    location: OccupiedEntry {
                        editor,
                        node,
                        index,
                        path,
                    },
                });
            }
            SearchResult::Empty => editor.prepare_vacant(None, 0, SearchPath::new()),
            SearchResult::Vacant { node, index, path } => {
                editor.prepare_vacant(Some(node), index, path)
            }
            SearchResult::Corrupt => Err(ReserveError::CapacityOverflow),
        };
        match vacant {
            Ok(location) => Ok(Self::Vacant(VacantEntry {
                editor,
                key,
                location,
            })),
            Err(error) => Err((error, key)),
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
        unsafe { &*self.node.key_pointer(self.index) }
    }

    /// Returns a shared reference to the stored value.
    pub fn get(&self) -> &V {
        // SAFETY: The occupied entry retains an exclusive borrow of the live map slot.
        unsafe { &*self.node.value_pointer(self.index) }
    }

    /// Returns mutable access to the stored value.
    pub fn get_mut(&mut self) -> &mut V {
        // SAFETY: The occupied entry uniquely borrows the map and this value slot.
        unsafe { &mut *self.node.value_pointer(self.index) }
    }

    /// Returns the stored value and releases the entry handle.
    pub fn into_mut(self) -> &'a mut V {
        // SAFETY: The entry owns the unique map borrow for the returned reference.
        unsafe { &mut *self.node.value_pointer(self.index) }
    }

    /// Replaces the value and returns the previous value.
    pub fn insert(&mut self, value: V) -> V {
        replace(self.get_mut(), value)
    }

    /// Removes and returns the stored key and value.
    pub fn remove_entry(mut self) -> (K, V) {
        self.editor
            .remove_at(self.node, self.index, self.path, None)
            .expect("an occupied entry retains its initialized slot and a bounded predecessor path")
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
        &self.key
    }

    /// Returns the prospective key and releases the cached search path.
    pub fn into_key(self) -> K {
        self.key
    }

    /// Inserts the value, returning allocation failure with both inputs.
    pub fn try_insert(self, value: V) -> Result<&'a mut V, TreeInsertError<K, V>> {
        self.editor.insert_vacant(self.location, self.key, value)
    }

    /// Inserts the value, panicking if the allocator cannot provide required nodes.
    #[cfg(feature = "panic-api")]
    pub fn insert(self, value: V) -> &'a mut V {
        match self.try_insert(value) {
            Ok(value) => value,
            Err(error) => {
                drop(error);
                panic!("B-tree vacant entry insertion failed to allocate a node");
            }
        }
    }
}
