use core::{
    borrow::Borrow,
    cmp::Ordering,
    mem::{MaybeUninit, size_of},
};

use crate::node::{BoundaryRef, InternalPtr, LeafPtr, MAX_INTERNAL_SEPARATORS, MAX_PATH, NodePtr};

#[cfg(feature = "diagnostics")]
use crate::diagnostics::BPlusDiagnostics;

pub(crate) struct SearchFrame<K, V> {
    node: InternalPtr<K, V>,
    child_index: usize,
}

impl<K, V> Copy for SearchFrame<K, V> {}

impl<K, V> Clone for SearchFrame<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> SearchFrame<K, V> {
    pub(crate) const fn new(node: InternalPtr<K, V>, child_index: usize) -> Self {
        Self { node, child_index }
    }

    pub(crate) const fn node(self) -> InternalPtr<K, V> {
        self.node
    }

    pub(crate) const fn child_index(self) -> usize {
        self.child_index
    }
}

pub(crate) struct SearchPath<K, V> {
    nodes: [MaybeUninit<InternalPtr<K, V>>; MAX_PATH],
    child_indices: [MaybeUninit<u8>; MAX_PATH],
    len: usize,
}

pub(crate) struct RemovalPath {
    child_indices: [MaybeUninit<u8>; MAX_PATH],
    len: usize,
    leftmost: bool,
}

impl RemovalPath {
    pub(crate) fn new() -> Self {
        Self {
            child_indices: [const { MaybeUninit::uninit() }; MAX_PATH],
            len: 0,
            leftmost: true,
        }
    }

    /// Records a routed child after the tree and fanout bounds have been established.
    ///
    /// # Safety
    /// The path must have room for another frame, and `child_index` must be at most 63.
    unsafe fn push_unchecked(&mut self, child_index: usize) {
        let index = self.len;
        // SAFETY: The caller guarantees index is below MAX_PATH and child_index is at most 63.
        unsafe {
            self.child_indices
                .get_unchecked_mut(index)
                .write(child_index as u8);
        }
        self.leftmost &= child_index == 0;
        self.len = index + 1;
    }

    pub(crate) const fn is_leftmost(&self) -> bool {
        self.leftmost
    }

    pub(crate) fn materialize<K, V>(&self, mut node: NodePtr<K, V>) -> Option<SearchPath<K, V>> {
        let mut path = SearchPath::new();
        let mut offset = 0;
        while offset < self.len {
            let internal = node.internal()?;
            let child_index = self.child_indices.get(offset)?;
            // SAFETY: Every child index below len was initialized by push_unchecked.
            let child_index = usize::from(unsafe { *child_index.assume_init_ref() });
            if !path.push(SearchFrame::new(internal, child_index)) {
                return None;
            }
            node = internal.child(child_index)?;
            offset += 1;
        }
        Some(path)
    }
}

impl<K, V> SearchPath<K, V> {
    pub(crate) fn new() -> Self {
        Self {
            nodes: [const { MaybeUninit::uninit() }; MAX_PATH],
            child_indices: [const { MaybeUninit::uninit() }; MAX_PATH],
            len: 0,
        }
    }

    pub(crate) fn push(&mut self, frame: SearchFrame<K, V>) -> bool {
        let Some(node_slot) = self.nodes.get_mut(self.len) else {
            return false;
        };
        let Some(child_index_slot) = self.child_indices.get_mut(self.len) else {
            return false;
        };
        let Ok(child_index) = u8::try_from(frame.child_index()) else {
            return false;
        };
        node_slot.write(frame.node());
        child_index_slot.write(child_index);
        self.len += 1;
        true
    }

    pub(crate) fn pop(&mut self) -> Option<SearchFrame<K, V>> {
        let index = self.len.checked_sub(1)?;
        self.len = index;
        let node = self.nodes.get(index)?;
        let child_index = self.child_indices.get(index)?;
        // SAFETY: Every node below len was initialized by push and has not been popped.
        let node = unsafe { node.assume_init_read() };
        // SAFETY: Every child index below len was initialized by push and has not been popped.
        let child_index = unsafe { child_index.assume_init_read() };
        Some(SearchFrame::new(node, usize::from(child_index)))
    }

    pub(crate) fn frame_from_end(&self, offset: usize) -> Option<SearchFrame<K, V>> {
        let index = self.len.checked_sub(offset.checked_add(1)?)?;
        let node = self.nodes.get(index)?;
        let child_index = self.child_indices.get(index)?;
        // SAFETY: Every node below len remains initialized until it is popped.
        let node = unsafe { *node.assume_init_ref() };
        // SAFETY: Every child index below len remains initialized until it is popped.
        let child_index = unsafe { *child_index.assume_init_ref() };
        Some(SearchFrame::new(node, usize::from(child_index)))
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

pub(crate) enum SearchResult<K, V> {
    Empty,
    Found {
        leaf: LeafPtr<K, V>,
        index: usize,
        path: SearchPath<K, V>,
    },
    Vacant {
        leaf: LeafPtr<K, V>,
        index: usize,
        path: SearchPath<K, V>,
    },
    Corrupt,
}

pub(crate) enum InsertSearchResult<K, V> {
    Empty,
    Found { leaf: LeafPtr<K, V>, index: usize },
    Vacant { leaf: LeafPtr<K, V>, index: usize },
    Corrupt,
}

pub(crate) struct TreeSearch;

impl TreeSearch {
    pub(crate) fn find<K, V, Q>(
        root: Option<NodePtr<K, V>>,
        query: &Q,
    ) -> Option<(LeafPtr<K, V>, usize)>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut node = root?;
        if let Some(leaf) = node.leaf() {
            let (index, ordering) = Self::leaf_search_for_lookup(leaf, query);
            return (ordering == Some(Ordering::Equal)).then_some((leaf, index));
        }
        let root_internal = node.internal()?;
        let root_child = if size_of::<K>() <= size_of::<usize>() {
            Self::route_narrow_lookup_root(root_internal, query)?
        } else {
            Self::route_for_find(root_internal, query)?
        };
        let mut leftmost_path = true;
        let mut rightmost_path = true;
        leftmost_path &= root_child == 0;
        rightmost_path &= root_child == root_internal.len();
        node = root_internal.child(root_child)?;
        loop {
            if let Some(leaf) = node.leaf() {
                if let Some((index, ordering)) =
                    Self::edge_search(leaf, query, leftmost_path, rightmost_path)
                {
                    return (ordering == Some(Ordering::Equal)).then_some((leaf, index));
                }
                let (index, ordering) = Self::leaf_search_for_lookup(leaf, query);
                return (ordering == Some(Ordering::Equal)).then_some((leaf, index));
            }
            let internal = node.internal()?;
            let separator_count = internal.len();
            if separator_count > MAX_INTERNAL_SEPARATORS {
                return None;
            }
            let boundaries = internal.boundary_base_pointer();
            let route = || Self::route_validated_for_find(query, separator_count, boundaries);
            let child_index = if rightmost_path && separator_count != 0 {
                // SAFETY: The active separator prefix is non-empty and its final slot is initialized.
                let boundary = unsafe { (*boundaries.add(separator_count - 1)).assume_init_ref() };
                // SAFETY: Every active boundary points to its live child subtree's first key.
                let key = unsafe { &*boundary.key_pointer() };
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_comparison();
                match key.borrow().cmp(query) {
                    Ordering::Less | Ordering::Equal => separator_count,
                    Ordering::Greater => route(),
                }
            } else if leftmost_path && separator_count != 0 {
                // SAFETY: A non-empty separator prefix has an initialized first slot.
                let boundary = unsafe { (*boundaries).assume_init_ref() };
                // SAFETY: Every active boundary points to its live child subtree's first key.
                let key = unsafe { &*boundary.key_pointer() };
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_comparison();
                match key.borrow().cmp(query) {
                    Ordering::Greater => 0,
                    Ordering::Less | Ordering::Equal => route(),
                }
            } else if size_of::<K>() <= size_of::<usize>() && separator_count == 31 {
                // Only interior point lookups use the fixed steps. Keep this out of
                // the edge loops, including when an edge probe misses.
                // SAFETY: The validated internal node has exactly 31 live separators.
                unsafe { Self::route_31_for_lookup(query, boundaries) }
            } else {
                route()
            };
            leftmost_path &= child_index == 0;
            rightmost_path &= child_index == internal.len();
            node = internal.child(child_index)?;
        }
    }

    pub(crate) fn find_for_remove<K, V, Q>(
        root: Option<NodePtr<K, V>>,
        query: &Q,
        path: &mut RemovalPath,
    ) -> Option<(LeafPtr<K, V>, usize)>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let root = root?;
        let mut node = root;
        if let Some(leaf) = node.leaf() {
            let (index, ordering) = Self::leaf_search(leaf, query);
            return (ordering == Some(Ordering::Equal)).then_some((leaf, index));
        }
        let root_internal = node.internal()?;
        let root_child = if size_of::<K>() <= size_of::<usize>() {
            Self::route(root_internal, query)?
        } else {
            Self::route_for_find(root_internal, query)?
        };
        // SAFETY: The root adds the first frame to an empty path, and the validated fanout caps
        // every child index below 64.
        unsafe { path.push_unchecked(root_child) };
        let mut leftmost_path = root_child == 0;
        let mut rightmost_path = root_child == root_internal.len();
        node = root_internal.child(root_child)?;
        loop {
            if let Some(leaf) = node.leaf() {
                if let Some((index, ordering)) =
                    Self::edge_search(leaf, query, leftmost_path, rightmost_path)
                {
                    return (ordering == Some(Ordering::Equal)).then_some((leaf, index));
                }
                let (index, ordering) = Self::leaf_search(leaf, query);
                return (ordering == Some(Ordering::Equal)).then_some((leaf, index));
            }
            let internal = node.internal()?;
            let separator_count = internal.len();
            if separator_count > MAX_INTERNAL_SEPARATORS {
                return None;
            }
            let boundaries = internal.boundary_base_pointer();
            let route = || Self::route_validated_for_find(query, separator_count, boundaries);
            let child_index = if rightmost_path && separator_count != 0 {
                // SAFETY: The active separator prefix is non-empty and its final slot is initialized.
                let boundary = unsafe { (*boundaries.add(separator_count - 1)).assume_init_ref() };
                // SAFETY: Every active boundary points to its live child subtree's first key.
                let key = unsafe { &*boundary.key_pointer() };
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_comparison();
                match key.borrow().cmp(query) {
                    Ordering::Less | Ordering::Equal => separator_count,
                    Ordering::Greater => route(),
                }
            } else if leftmost_path && separator_count != 0 {
                // SAFETY: A non-empty separator prefix has an initialized first slot.
                let boundary = unsafe { (*boundaries).assume_init_ref() };
                // SAFETY: Every active boundary points to its live child subtree's first key.
                let key = unsafe { &*boundary.key_pointer() };
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_comparison();
                match key.borrow().cmp(query) {
                    Ordering::Greater => 0,
                    Ordering::Less | Ordering::Equal => route(),
                }
            } else {
                route()
            };
            // SAFETY: Every descended internal node adds at most one frame; the tree height bound
            // keeps the path below MAX_PATH and validated separators cap child_index below 64.
            unsafe { path.push_unchecked(child_index) };
            leftmost_path &= child_index == 0;
            rightmost_path &= child_index == internal.len();
            node = internal.child(child_index)?;
        }
    }

    pub(crate) fn search<K, V, Q>(root: Option<NodePtr<K, V>>, query: &Q) -> SearchResult<K, V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let Some(mut node) = root else {
            return SearchResult::Empty;
        };
        let mut path = SearchPath::new();
        let mut leftmost_path = true;
        let mut rightmost_path = true;
        loop {
            if let Some(leaf) = node.leaf() {
                if path.len() != 0
                    && let Some((index, ordering)) =
                        Self::edge_search(leaf, query, leftmost_path, rightmost_path)
                {
                    if ordering == Some(Ordering::Equal) {
                        return SearchResult::Found { leaf, index, path };
                    }
                    return SearchResult::Vacant { leaf, index, path };
                }
                let (index, ordering) = Self::leaf_search(leaf, query);
                if ordering == Some(Ordering::Equal) {
                    return SearchResult::Found { leaf, index, path };
                }
                return SearchResult::Vacant { leaf, index, path };
            }
            let Some(internal) = node.internal() else {
                return SearchResult::Corrupt;
            };
            let child_index = if path.len() == 0 {
                Self::route(internal, query)
            } else {
                Self::route_on_edge(internal, query, leftmost_path, rightmost_path)
            };
            let Some(child_index) = child_index else {
                return SearchResult::Corrupt;
            };
            if !path.push(SearchFrame::new(internal, child_index)) {
                return SearchResult::Corrupt;
            }
            leftmost_path &= child_index == 0;
            rightmost_path &= child_index == internal.len();
            let Some(child) = internal.child(child_index) else {
                return SearchResult::Corrupt;
            };
            node = child;
        }
    }

    // Non-splitting insertions need only a leaf location, so avoid constructing ancestor frames.
    pub(crate) fn search_for_insert_without_path<K, V, Q>(
        root: Option<NodePtr<K, V>>,
        query: &Q,
    ) -> InsertSearchResult<K, V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let Some(mut node) = root else {
            return InsertSearchResult::Empty;
        };
        loop {
            if let Some(leaf) = node.leaf() {
                let (index, found) = Self::leaf_search_for_insert(leaf, query);
                if found {
                    return InsertSearchResult::Found { leaf, index };
                }
                return InsertSearchResult::Vacant { leaf, index };
            }
            let Some(internal) = node.internal() else {
                return InsertSearchResult::Corrupt;
            };
            let Some(child_index) = Self::route_for_insert(internal, query) else {
                return InsertSearchResult::Corrupt;
            };
            let Some(child) = internal.child(child_index) else {
                return InsertSearchResult::Corrupt;
            };
            node = child;
        }
    }

    // Insertions usually target in-range keys, so skip tracking the left and right edges.
    pub(crate) fn search_for_insert<K, V, Q>(
        root: Option<NodePtr<K, V>>,
        query: &Q,
    ) -> SearchResult<K, V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let Some(mut node) = root else {
            return SearchResult::Empty;
        };
        let mut path = SearchPath::new();
        loop {
            if let Some(leaf) = node.leaf() {
                let (index, found) = Self::leaf_search_for_insert(leaf, query);
                if found {
                    return SearchResult::Found { leaf, index, path };
                }
                return SearchResult::Vacant { leaf, index, path };
            }
            let Some(internal) = node.internal() else {
                return SearchResult::Corrupt;
            };
            let Some(child_index) = Self::route_for_insert(internal, query) else {
                return SearchResult::Corrupt;
            };
            if !path.push(SearchFrame::new(internal, child_index)) {
                return SearchResult::Corrupt;
            }
            let Some(child) = internal.child(child_index) else {
                return SearchResult::Corrupt;
            };
            node = child;
        }
    }

    pub(crate) fn route<K, V, Q>(internal: InternalPtr<K, V>, query: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let separator_count = internal.len();
        if separator_count > MAX_INTERNAL_SEPARATORS {
            return None;
        }
        let boundaries = internal.boundary_base_pointer();
        Some(Self::route_validated(query, separator_count, boundaries))
    }

    fn route_for_find<K, V, Q>(internal: InternalPtr<K, V>, query: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let separator_count = internal.len();
        if separator_count > MAX_INTERNAL_SEPARATORS {
            return None;
        }
        let boundaries = internal.boundary_base_pointer();
        Some(Self::route_validated_for_find(
            query,
            separator_count,
            boundaries,
        ))
    }

    fn route_for_insert<K, V, Q>(internal: InternalPtr<K, V>, query: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let separator_count = internal.len();
        if separator_count > MAX_INTERNAL_SEPARATORS {
            return None;
        }
        let boundaries = internal.boundary_base_pointer();
        Some(Self::route_validated_for_insert(
            query,
            separator_count,
            boundaries,
        ))
    }

    fn route_on_edge<K, V, Q>(
        internal: InternalPtr<K, V>,
        query: &Q,
        leftmost_path: bool,
        rightmost_path: bool,
    ) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let separator_count = internal.len();
        if separator_count > MAX_INTERNAL_SEPARATORS {
            return None;
        }
        let boundaries = internal.boundary_base_pointer();
        if rightmost_path && separator_count != 0 {
            // SAFETY: The active separator prefix is non-empty and the final slot is initialized.
            let boundary = unsafe { (*boundaries.add(separator_count - 1)).assume_init_ref() };
            // SAFETY: Every active boundary points to its live child subtree's first key.
            let key = unsafe { &*boundary.key_pointer() };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            if key.borrow().cmp(query) != Ordering::Greater {
                return Some(separator_count);
            }
        }
        if leftmost_path && separator_count != 0 {
            // SAFETY: A non-empty separator prefix has an initialized first slot.
            let boundary = unsafe { (*boundaries).assume_init_ref() };
            // SAFETY: Every active boundary points to its live child subtree's first key.
            let key = unsafe { &*boundary.key_pointer() };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            if key.borrow().cmp(query) == Ordering::Greater {
                return Some(0);
            }
        }
        Some(Self::route_validated(query, separator_count, boundaries))
    }

    fn route_validated<K, V, Q>(
        query: &Q,
        separator_count: usize,
        boundaries: *mut MaybeUninit<BoundaryRef<K, V>>,
    ) -> usize
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut low = 0;
        let mut high = separator_count;
        while low < high {
            let middle = low + (high - low) / 2;
            // SAFETY: The active separator range was validated above, and `middle < high` keeps
            // this read within the initialized boundary prefix.
            let boundary = unsafe { (*boundaries.add(middle)).assume_init_ref() };
            // SAFETY: Every active boundary points to its live child subtree's first key.
            let key = unsafe { &*boundary.key_pointer() };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            // Random keys make each route hard to predict, so select both bounds by mask.
            let go_right = usize::from(key.borrow().cmp(query) != Ordering::Greater);
            let right_mask = 0usize.wrapping_sub(go_right);
            low = (low & !right_mask) | ((middle + 1) & right_mask);
            high = (high & right_mask) | (middle & !right_mask);
        }
        low
    }

    fn route_narrow_lookup_root<K, V, Q>(internal: InternalPtr<K, V>, query: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let count = internal.len();
        if count > MAX_INTERNAL_SEPARATORS {
            return None;
        }
        let boundaries = internal.boundary_base_pointer();
        if count != 32 {
            return Some(Self::route_validated(query, count, boundaries));
        }
        // With 33 children, isolating the first leaves a perfect 32-child
        // suffix. A left-edge hit takes one comparison instead of six; other
        // routes can cost one extra but still need at most six comparisons.
        // SAFETY: The checked prefix has 32 live separators.
        let first = unsafe { (*boundaries).assume_init_ref() };
        // SAFETY: Each active boundary points to its live child subtree's first key.
        let key = unsafe { &*first.key_pointer() };
        #[cfg(feature = "diagnostics")]
        BPlusDiagnostics::record_comparison();
        if key.borrow().cmp(query) == Ordering::Greater {
            return Some(0);
        }
        // SAFETY: Skipping the checked first separator leaves exactly 31 live ones.
        Some(1 + unsafe { Self::route_31_for_lookup(query, boundaries.add(1)) })
    }

    /// Upper bound over a perfect 31-separator search interval.
    ///
    /// # Safety
    /// The first 31 boundaries must be initialized and reference live subtree minima.
    #[inline(never)]
    unsafe fn route_31_for_lookup<K, V, Q>(
        query: &Q,
        boundaries: *mut MaybeUninit<BoundaryRef<K, V>>,
    ) -> usize
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut low = 0;
        // Both halves of 2*step - 1 separators have step - 1 entries. This
        // preserves the general route's comparison order without tracking its width.
        for step in [16, 8, 4, 2, 1] {
            let middle = low + step - 1;
            // SAFETY: Earlier steps sum to 32 - 2*step, so middle is at most
            // 31 - step even if the comparisons are inconsistent.
            let boundary = unsafe { (*boundaries.add(middle)).assume_init_ref() };
            // SAFETY: The caller guarantees every selected boundary has a live key.
            let key = unsafe { &*boundary.key_pointer() };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            low += step * usize::from(key.borrow().cmp(query) != Ordering::Greater);
        }
        low
    }

    fn route_validated_for_find<K, V, Q>(
        query: &Q,
        separator_count: usize,
        boundaries: *mut MaybeUninit<BoundaryRef<K, V>>,
    ) -> usize
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut low = 0;
        let mut remaining = separator_count;
        while remaining != 0 {
            let half = remaining / 2;
            let middle = low + half;
            // SAFETY: The active separator range was validated above, and middle is below its
            // length while remaining is non-zero.
            let boundary = unsafe { (*boundaries.add(middle)).assume_init_ref() };
            // SAFETY: Every active boundary points to its live child subtree's first key.
            let key = unsafe { &*boundary.key_pointer() };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            let go_right = usize::from(key.borrow().cmp(query) != Ordering::Greater);
            let right_mask = 0usize.wrapping_sub(go_right);
            let left_mask = !right_mask;
            low += (half + 1) & right_mask;
            remaining = ((remaining - half - 1) & right_mask) | (half & left_mask);
        }
        low
    }

    fn route_validated_for_insert<K, V, Q>(
        query: &Q,
        separator_count: usize,
        boundaries: *mut MaybeUninit<BoundaryRef<K, V>>,
    ) -> usize
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        // Keeping the current interval width avoids updating two dependent search bounds.
        let mut low = 0;
        let mut remaining = separator_count;
        while remaining != 0 {
            let half = remaining / 2;
            let middle = low + half;
            // SAFETY: The active separator range was validated above, and middle is below its
            // length while remaining is non-zero.
            let boundary = unsafe { (*boundaries.add(middle)).assume_init_ref() };
            // SAFETY: Every active boundary points to its live child subtree's first key.
            let key = unsafe { &*boundary.key_pointer() };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            let go_right = usize::from(key.borrow().cmp(query) != Ordering::Greater);
            low += go_right * (half + 1);
            remaining = go_right * (remaining - half - 1) + (1 - go_right) * half;
        }
        low
    }

    pub(crate) fn leaf_lower_bound<K, V, Q>(leaf: LeafPtr<K, V>, query: &Q) -> usize
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        Self::leaf_search(leaf, query).0
    }

    fn edge_search<K, V, Q>(
        leaf: LeafPtr<K, V>,
        query: &Q,
        leftmost_path: bool,
        rightmost_path: bool,
    ) -> Option<(usize, Option<Ordering>)>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let len = leaf.len();
        if len == 0 {
            return None;
        }
        if leftmost_path {
            // SAFETY: A routed edge leaf is non-empty, so slot zero is initialized.
            let first = unsafe { &*leaf.key_pointer(0) };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            match first.borrow().cmp(query) {
                Ordering::Equal => return Some((0, Some(Ordering::Equal))),
                Ordering::Greater => return Some((0, Some(Ordering::Greater))),
                Ordering::Less => {}
            }
        }
        if rightmost_path {
            let index = len - 1;
            // SAFETY: The final logical slot in a non-empty edge leaf is initialized.
            let last = unsafe { &*leaf.key_pointer(index) };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            match last.borrow().cmp(query) {
                Ordering::Less => return Some((len, None)),
                Ordering::Equal => return Some((index, Some(Ordering::Equal))),
                Ordering::Greater => {}
            }
        }
        None
    }

    fn leaf_search<K, V, Q>(leaf: LeafPtr<K, V>, query: &Q) -> (usize, Option<Ordering>)
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        if size_of::<K>() > size_of::<usize>() {
            let (index, found) = Self::leaf_search_for_insert(leaf, query);
            let ordering = if found {
                Some(Ordering::Equal)
            } else if index == leaf.len() {
                None
            } else {
                Some(Ordering::Greater)
            };
            return (index, ordering);
        }
        let mut low = 0;
        let mut high = leaf.len();
        while low < high {
            let middle = low + (high - low) / 2;
            // SAFETY: middle is below the initialized key prefix.
            let key = unsafe { &*leaf.key_pointer(middle) };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            let ordering = key.borrow().cmp(query);
            match ordering {
                Ordering::Equal => return (middle, Some(Ordering::Equal)),
                Ordering::Less | Ordering::Greater => {
                    let go_right = usize::from(ordering == Ordering::Less);
                    let right_mask = 0usize.wrapping_sub(go_right);
                    low = (low & !right_mask) | ((middle + 1) & right_mask);
                    high = (high & right_mask) | (middle & !right_mask);
                }
            }
        }
        if low == leaf.len() {
            (low, None)
        } else {
            (low, Some(Ordering::Greater))
        }
    }

    fn leaf_search_for_lookup<K, V, Q>(leaf: LeafPtr<K, V>, query: &Q) -> (usize, Option<Ordering>)
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let len = leaf.len();
        let mut lower_bound = 0;
        let mut step = 64;
        while step != 0 {
            let candidate = lower_bound + step;
            if candidate <= len {
                // SAFETY: candidate is a non-zero upper-bound index within the initialized key
                // prefix.
                let key = unsafe { &*leaf.key_pointer(candidate - 1) };
                #[cfg(feature = "diagnostics")]
                BPlusDiagnostics::record_comparison();
                let ordering = key.borrow().cmp(query);
                if ordering == Ordering::Equal {
                    return (candidate - 1, Some(Ordering::Equal));
                }
                let go_right = usize::from(ordering == Ordering::Less);
                let right_mask = 0usize.wrapping_sub(go_right);
                lower_bound = (lower_bound & !right_mask) | (candidate & right_mask);
            }
            step >>= 1;
        }
        if lower_bound == len {
            (lower_bound, None)
        } else {
            (lower_bound, Some(Ordering::Greater))
        }
    }

    fn leaf_search_for_insert<K, V, Q>(leaf: LeafPtr<K, V>, query: &Q) -> (usize, bool)
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        // Keep the span length directly so each comparison updates one base and one width.
        let mut low = 0;
        let mut remaining = leaf.len();
        while remaining != 0 {
            let half = remaining / 2;
            let middle = low + half;
            // SAFETY: middle is below the initialized key prefix.
            let key = unsafe { &*leaf.key_pointer(middle) };
            #[cfg(feature = "diagnostics")]
            BPlusDiagnostics::record_comparison();
            let ordering = key.borrow().cmp(query);
            match ordering {
                Ordering::Equal => return (middle, true),
                Ordering::Less | Ordering::Greater => {
                    let go_right = usize::from(ordering == Ordering::Less);
                    low += go_right * (half + 1);
                    remaining = go_right * (remaining - half - 1) + (1 - go_right) * half;
                }
            }
        }
        (low, false)
    }

    pub(crate) fn leaf_upper_bound<K, V, Q>(leaf: LeafPtr<K, V>, query: &Q) -> usize
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let (index, ordering) = Self::leaf_search(leaf, query);
        if ordering == Some(Ordering::Equal) {
            index.saturating_add(1)
        } else {
            index
        }
    }
}
