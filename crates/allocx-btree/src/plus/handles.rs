use allocx_core::Release;

use crate::{
    backend::{Engine, State},
    entry::{Entry, EntryResult, OccupiedSlot, TryEntryError, VacantSlot},
    iter::FilterCursor,
    map::TreeInsertError,
    plus::{
        BPlus,
        node::NodeEdge,
        prepared_insertion::{OccupiedLocation, PreparedEntry, PreparedInsertion},
        search::{SearchResult, TreeSearch},
    },
};

pub struct Occupied<'a, K, V, A: Release> {
    location: OccupiedLocation<'a, K, V, A>,
}

pub struct Vacant<'a, K, V, A: Release> {
    insertion: PreparedInsertion<'a, K, V, A>,
}

pub struct Filter<'a, K, V, A: Release> {
    tree: &'a mut State<NodeEdge<K, V>, A>,
    index: usize,
    finished: bool,
}

impl<'a, K, V, A: Release> Occupied<'a, K, V, A> {
    pub(crate) fn seek(
        tree: &'a mut State<NodeEdge<K, V>, A>,
        key: K,
    ) -> EntryResult<'a, K, V, A, BPlus>
    where
        K: Ord,
    {
        // A cached Entry needs the field borrows, but the public call should
        // only pass a tree pointer. Prepare its editor at the search boundary.
        match BPlus::editor(tree)
            .try_prepare_entry(key)
            .map_err(|(error, key)| TryEntryError::new(error, key))?
        {
            PreparedEntry::Occupied {
                unused_key,
                location,
            } => {
                drop(unused_key);
                Ok(Entry::occupied(Self { location }))
            }
            PreparedEntry::Vacant(insertion) => Ok(Entry::vacant(Vacant { insertion })),
        }
    }
}

impl<'a, K, V, A: Release> OccupiedSlot<'a, K, V> for Occupied<'a, K, V, A> {
    fn key(&self) -> &K {
        // SAFETY: The occupied location retains the unique borrow of its initialized slot.
        unsafe { &*self.location.key_pointer() }
    }

    fn get(&self) -> &V {
        // SAFETY: The occupied location retains the unique borrow of its initialized slot.
        unsafe { &*self.location.value_pointer() }
    }

    fn get_mut(&mut self) -> &mut V {
        // SAFETY: The handle excludes another borrow of the value.
        unsafe { &mut *self.location.value_pointer() }
    }

    fn into_mut(self) -> &'a mut V {
        // SAFETY: Consuming the handle transfers the map borrow to the value.
        unsafe { &mut *self.location.value_pointer() }
    }

    fn insert(&mut self, value: V) -> V {
        self.location.replace(value)
    }

    fn remove_entry(self) -> (K, V) {
        self.location.remove_entry()
    }
}

impl<'a, K, V, A: Release> VacantSlot<'a, K, V> for Vacant<'a, K, V, A> {
    fn key(&self) -> &K {
        self.insertion.key()
    }

    fn into_key(self) -> K {
        self.insertion.into_key()
    }

    fn try_insert(self, value: V) -> Result<&'a mut V, TreeInsertError<K, V>> {
        self.insertion
            .try_insert(value)
            .map_err(|error| TreeInsertError::new(error.error, error.key, error.value))
    }
}

impl<'a, K, V, A: Release> Filter<'a, K, V, A> {
    pub(crate) fn new(tree: &'a mut State<NodeEdge<K, V>, A>) -> Self {
        Self {
            tree,
            index: 0,
            finished: false,
        }
    }
}

impl<K, V, A: Release> FilterCursor<K, V> for Filter<'_, K, V, A> {
    fn next_match(&mut self, mut predicate: impl FnMut(&K, &mut V) -> bool) -> Option<(K, V)>
    where
        K: Ord,
    {
        if self.finished {
            return None;
        }
        while self.index < self.tree.len() {
            let key = {
                let mut iter = BPlus::iter_mut(self.tree);
                let Some((key, value)) = iter.nth(self.index) else {
                    break;
                };
                predicate(key, value).then_some(key as *const K)
            };
            if let Some(key) = key {
                // SAFETY: The just-ended iterator borrow selected this live key.
                // No structural edit has occurred, and the read ends before removal.
                let result = unsafe { TreeSearch::search(BPlus::view(self.tree), &*key) };
                if let SearchResult::Found { leaf, index, path } = result
                    && let Some(pair) = BPlus::editor(self.tree).remove_entry_at(leaf, index, path)
                {
                    return Some(pair);
                }
                break;
            }
            self.index += 1;
        }
        self.finished = true;
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = if self.finished {
            0
        } else {
            self.tree.len().saturating_sub(self.index)
        };
        (0, Some(remaining))
    }
}
