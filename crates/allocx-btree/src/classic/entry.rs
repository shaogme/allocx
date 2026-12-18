use core::mem::replace;

use allocx_core::Release;

use crate::{
    classic::{
        Classic,
        node::NodePtr,
        ops::{InsertionLocation, Location, TreeEditor},
        search::SearchPath,
    },
    entry::{Entry, EntryResult, OccupiedSlot, TryEntryError, VacantSlot},
    map::TreeInsertError,
};

pub struct Occupied<'a, K, V, A: Release> {
    editor: TreeEditor<'a, K, V, A>,
    node: NodePtr<K, V>,
    index: usize,
    path: SearchPath<K, V>,
}

/// An absent key with a cached path and split plan. No nodes have been reserved yet.
pub struct Vacant<'a, K, V, A: Release> {
    editor: TreeEditor<'a, K, V, A>,
    key: K,
    location: InsertionLocation<K, V>,
    path: SearchPath<K, V>,
}

impl<'a, K, V, A: Release> Occupied<'a, K, V, A> {
    pub(crate) fn seek(editor: TreeEditor<'a, K, V, A>, key: K) -> EntryResult<'a, K, V, A, Classic>
    where
        K: Ord,
    {
        let mut path = SearchPath::new();
        match editor.locate(&key, &mut path) {
            Ok(Location::Occupied { node, index }) => {
                drop(key);
                Ok(Entry::occupied(Self {
                    editor,
                    node,
                    index,
                    path,
                }))
            }
            Ok(Location::Vacant(location)) => Ok(Entry::vacant(Vacant {
                editor,
                key,
                location,
                path,
            })),
            Err(error) => Err(TryEntryError::new(error, key)),
        }
    }
}

impl<'a, K, V, A: Release> OccupiedSlot<'a, K, V> for Occupied<'a, K, V, A> {
    /// Returns the stored key.
    fn key(&self) -> &K {
        // SAFETY: The occupied entry retains an exclusive borrow of the live map slot.
        unsafe { &*self.node.key_pointer(self.index) }
    }

    /// Returns a shared reference to the stored value.
    fn get(&self) -> &V {
        // SAFETY: The occupied entry retains an exclusive borrow of the live map slot.
        unsafe { &*self.node.value_pointer(self.index) }
    }

    /// Returns mutable access to the stored value.
    fn get_mut(&mut self) -> &mut V {
        // SAFETY: The occupied entry uniquely borrows the map and this value slot.
        unsafe { &mut *self.node.value_pointer(self.index) }
    }

    /// Returns the stored value and releases the entry handle.
    fn into_mut(self) -> &'a mut V {
        // SAFETY: The entry owns the unique map borrow for the returned reference.
        unsafe { &mut *self.node.value_pointer(self.index) }
    }

    /// Replaces the value and returns the previous value.
    fn insert(&mut self, value: V) -> V {
        replace(self.get_mut(), value)
    }

    /// Removes and returns the stored key and value.
    fn remove_entry(mut self) -> (K, V) {
        self.editor
            .remove_at(self.node, self.index, &mut self.path, None)
            .expect("an occupied entry retains its initialized slot and a bounded predecessor path")
    }
}

impl<'a, K, V, A: Release> VacantSlot<'a, K, V> for Vacant<'a, K, V, A> {
    /// Returns the prospective key.
    fn key(&self) -> &K {
        &self.key
    }

    /// Returns the prospective key and releases the cached search path.
    fn into_key(self) -> K {
        self.key
    }

    /// Inserts the value, returning allocation failure with both inputs.
    fn try_insert(mut self, value: V) -> Result<&'a mut V, TreeInsertError<K, V>> {
        self.editor
            .insert_vacant(self.location, &mut self.path, self.key, value)
    }
}
