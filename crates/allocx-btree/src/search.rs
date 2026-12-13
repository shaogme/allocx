use core::{borrow::Borrow, cmp::Ordering, mem::MaybeUninit};

use crate::node::{MAX_HEIGHT, NodePtr};

const MAX_PATH: usize = MAX_HEIGHT;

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
    fn search_node<K, V, Q>(node: NodePtr<K, V>, query: &Q) -> NodeSearchResult
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let keys = node.keys_pointer();
        let mut low = 0;
        let mut high = node.len();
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

    pub fn find<K, V, Q>(root: Option<NodePtr<K, V>>, query: &Q) -> Option<(NodePtr<K, V>, usize)>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut node = root?;
        loop {
            match Self::search_node(node, query) {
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
        path.clear();
        let Some(mut node) = root else {
            return SearchResult::Empty;
        };
        loop {
            match Self::search_node(node, query) {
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
                    node = child;
                }
            }
        }
    }
}
