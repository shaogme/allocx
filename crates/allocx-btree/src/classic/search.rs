use core::{borrow::Borrow, cmp::Ordering, mem::MaybeUninit};

use crate::classic::node::{Geometry, NodePtr};

#[cfg(feature = "diagnostics")]
use crate::classic::diagnostics::BTreeSearchStep;

const MAX_PATH: usize = Geometry::max_height();

pub struct SearchFrame<K, V> {
    node: NodePtr<K, V>,
    child_index: usize,
}

impl<K, V> Copy for SearchFrame<K, V> {}

impl<K, V> Clone for SearchFrame<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> SearchFrame<K, V> {
    pub const fn new(node: NodePtr<K, V>, child_index: usize) -> Self {
        Self { node, child_index }
    }

    pub const fn node(&self) -> NodePtr<K, V> {
        self.node
    }

    pub const fn child_index(&self) -> usize {
        self.child_index
    }
}

pub struct SearchPath<K, V> {
    frames: [MaybeUninit<SearchFrame<K, V>>; MAX_PATH],
    len: usize,
}

impl<K, V> SearchPath<K, V> {
    pub fn new() -> Self {
        Self {
            frames: [MaybeUninit::uninit(); MAX_PATH],
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        // Frames are non-owning; ignore stale edges after a structural edit.
        self.len = 0;
    }

    pub fn push(&mut self, frame: SearchFrame<K, V>) -> bool {
        let Some(slot) = self.frames.get_mut(self.len) else {
            return false;
        };
        slot.write(frame);
        self.len += 1;
        true
    }

    pub fn pop(&mut self) -> Option<SearchFrame<K, V>> {
        let index = self.len.checked_sub(1)?;
        self.len = index;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below `len` was initialized by `push` and has not been popped.
        Some(unsafe { frame.assume_init_read() })
    }

    pub fn frame_from_end(&self, offset: usize) -> Option<SearchFrame<K, V>> {
        let reverse_index = offset.checked_add(1)?;
        let index = self.len.checked_sub(reverse_index)?;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below `len` remains initialized until popped.
        Some(unsafe { *frame.assume_init_ref() })
    }
}

pub enum SearchResult<K, V> {
    Empty,
    Found { node: NodePtr<K, V>, index: usize },
    Vacant { node: NodePtr<K, V>, index: usize },
    Corrupt,
}

enum NodeSearchResult {
    Found(usize),
    Vacant(usize),
}

pub struct TreeSearch;

impl TreeSearch {
    #[inline]
    fn search_node<K, V, Q>(node: NodePtr<K, V>, query: &Q, first: bool) -> NodeSearchResult
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let keys = node.keys_pointer();
        let mut low = 0;
        let mut high = node.len();
        if first && high != 0 {
            // SAFETY: the initialized key prefix is nonempty.
            let key = unsafe { &*keys };
            match key.borrow().cmp(query) {
                Ordering::Greater => return NodeSearchResult::Vacant(0),
                Ordering::Equal => return NodeSearchResult::Found(0),
                // Only the departure node can pay an extra comparison.
                // Exclude this key from its remaining midpoint search.
                Ordering::Less => low = 1,
            }
        }
        while low < high {
            let middle = low + (high - low) / 2;
            // SAFETY: `middle` is below the initialized key prefix returned by `node.len()`.
            let key = unsafe { &*keys.wrapping_add(middle) };
            match key.borrow().cmp(query) {
                Ordering::Less => low = middle + 1,
                Ordering::Equal => return NodeSearchResult::Found(middle),
                Ordering::Greater => high = middle,
            }
        }
        NodeSearchResult::Vacant(low)
    }

    // A node has at most 15 entries. Three midpoint decisions leave
    // at most one key. Keep the editor's search loop independent: its
    // caller also records the descent and plans structural changes.
    fn read_node<K, V, Q>(node: NodePtr<K, V>, query: &Q) -> NodeSearchResult
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let keys = node.keys_pointer();
        let mut low = 0;
        let mut len = node.len();
        // A monotone build leaves many siblings at the minimum occupancy.
        // For a perfect interval the halves are equal, so every step is
        // known without a query-dependent length, regardless of key size.
        // Preserve the general midpoint search at all other occupancies.
        if (Geometry::min_keys() + 1).is_power_of_two() && len == Geometry::min_keys() {
            // SAFETY: the initialized key prefix has exactly MIN_KEYS elements.
            let prefix = unsafe { &*keys.cast::<[K; Geometry::min_keys()]>() };
            let mut step = Geometry::min_keys().div_ceil(2);
            while step != 0 {
                // The current interval contains 2 * step - 1 keys.
                let middle = low + step - 1;
                let order = prefix[middle].borrow().cmp(query);
                if order == Ordering::Equal {
                    return NodeSearchResult::Found(middle);
                }
                // Only a hit needs an early exit. The direction bit adds
                // one whole half-stride without a data-dependent jump.
                low += usize::from(order == Ordering::Less) * step;
                step /= 2;
            }
            return NodeSearchResult::Vacant(low);
        }
        for _ in 0..Geometry::max_keys().ilog2() {
            if len <= 1 {
                break;
            }
            let half = len / 2;
            let middle = low + half;
            // SAFETY: [low, low + len) is within the initialized key prefix.
            let key = unsafe { &*keys.wrapping_add(middle) };
            let order = key.borrow().cmp(query);
            if order == Ordering::Equal {
                return NodeSearchResult::Found(middle);
            }
            // Left has floor(len / 2) entries, right floor((len - 1) / 2).
            // Preserve both the comparison sequence and immediate hits.
            let right = order == Ordering::Less;
            low = if right { middle + 1 } else { low };
            len = (len - usize::from(right)) / 2;
        }
        debug_assert!(len <= 1);
        if len == 0 {
            return NodeSearchResult::Vacant(low);
        }
        // SAFETY: exactly one initialized key remains in [low, low + len).
        let key = unsafe { &*keys.wrapping_add(low) };
        match key.borrow().cmp(query) {
            Ordering::Equal => NodeSearchResult::Found(low),
            order => NodeSearchResult::Vacant(low + usize::from(order == Ordering::Less)),
        }
    }

    #[cfg(feature = "diagnostics")]
    pub fn inspect<K, V, Q>(
        root: Option<NodePtr<K, V>>,
        query: &Q,
        mut visit: impl FnMut(BTreeSearchStep),
    ) where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut next = root;
        let mut depth = 0;
        while let Some(node) = next {
            let (slot, found) = match Self::read_node(node, query) {
                NodeSearchResult::Found(index) => (index, true),
                NodeSearchResult::Vacant(index) => (index, false),
            };
            let leaf = node.is_leaf();
            visit(BTreeSearchStep {
                depth,
                entries: node.len(),
                slot,
                leaf,
                found,
            });
            if found || leaf {
                break;
            }
            next = node.child(slot);
            depth += 1;
        }
    }

    pub fn find<K, V, Q>(root: Option<NodePtr<K, V>>, query: &Q) -> Option<(NodePtr<K, V>, usize)>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut node = root?;
        loop {
            match Self::read_node(node, query) {
                NodeSearchResult::Found(index) => {
                    return Some((node, index));
                }
                NodeSearchResult::Vacant(index) => {
                    if node.is_leaf() {
                        return None;
                    }
                    node = node.child(index)?;
                }
            }
        }
    }

    // The editor owns one bounded path. Return only the terminal location
    // instead of moving the full ancestor array on each successful lookup.
    pub fn search<K, V, Q>(
        root: Option<NodePtr<K, V>>,
        query: &Q,
        path: &mut SearchPath<K, V>,
    ) -> SearchResult<K, V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        Self::search_inner::<false, _, _, _>(root, query, path)
    }

    pub fn search_for_insert<K: Ord, V>(
        root: Option<NodePtr<K, V>>,
        key: &K,
        path: &mut SearchPath<K, V>,
    ) -> SearchResult<K, V> {
        Self::search_inner::<true, _, _, _>(root, key, path)
    }

    fn search_inner<const INSERT: bool, K, V, Q>(
        root: Option<NodePtr<K, V>>,
        query: &Q,
        path: &mut SearchPath<K, V>,
    ) -> SearchResult<K, V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        path.clear();
        let Some(mut node) = root else {
            return SearchResult::Empty;
        };
        // Keep the root unbiased. Only ordinary insertion probes the
        // first key below it, and only while every edge so far was zero.
        let mut left_spine = INSERT;
        loop {
            match Self::search_node(node, query, left_spine && path.len != 0) {
                NodeSearchResult::Found(index) => {
                    return SearchResult::Found { node, index };
                }
                NodeSearchResult::Vacant(index) => {
                    if node.is_leaf() {
                        return SearchResult::Vacant { node, index };
                    }
                    if !path.push(SearchFrame {
                        node,
                        child_index: index,
                    }) {
                        return SearchResult::Corrupt;
                    }
                    let Some(child) = node.child(index) else {
                        return SearchResult::Corrupt;
                    };
                    left_spine &= index == 0;
                    node = child;
                }
            }
        }
    }
}
