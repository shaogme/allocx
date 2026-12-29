use core::cmp::Ordering;

use crate::plus::{
    node::{Geometry, LeafPtr, NodePtr},
    search::{SearchFrame, SearchPath, TreeSearch},
};

/// A checked path of owning child indices. At the same depth its order
/// is the physical order of the nodes, independent of user comparison.
#[derive(Clone, Copy)]
pub(super) struct Path {
    children: [u8; Geometry::max_path()],
    len: usize,
}

pub(super) struct At<K, V> {
    path: Path,
    node: NodePtr<K, V>,
}

pub(super) struct Gap<K, V> {
    at: At<K, V>,
    offset: usize,
}

impl<K, V> Copy for At<K, V> {}

impl<K, V> Clone for At<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> Copy for Gap<K, V> {}

impl<K, V> Clone for Gap<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl Path {
    const fn new() -> Self {
        Self {
            children: [0; Geometry::max_path()],
            len: 0,
        }
    }

    fn push(&mut self, index: usize) -> Option<()> {
        *self.children.get_mut(self.len)? = u8::try_from(index).ok()?;
        self.len += 1;
        Some(())
    }

    pub(super) fn pop(&mut self) -> Option<usize> {
        self.len = self.len.checked_sub(1)?;
        Some(usize::from(self.children[self.len]))
    }

    pub(super) fn find<K, V>(self, mut root: NodePtr<K, V>) -> Option<At<K, V>> {
        for &i in &self.children[..self.len] {
            root = root.internal()?.child(usize::from(i))?;
        }
        Some(At {
            path: self,
            node: root,
        })
    }

    pub(super) fn materialize<K, V>(self, mut root: NodePtr<K, V>) -> Option<SearchPath<K, V>> {
        let mut path = SearchPath::new();
        for &i in &self.children[..self.len] {
            let parent = root.internal()?;
            let index = usize::from(i);
            if !path.push(SearchFrame::new(parent, index)) {
                return None;
            }
            root = parent.child(index)?;
        }
        Some(path)
    }

    fn compare(self, other: Self) -> Ordering {
        self.children[..self.len].cmp(&other.children[..other.len])
    }
}

impl<K, V> At<K, V> {
    pub(super) const fn path(self) -> Path {
        self.path
    }

    pub(super) const fn node(self) -> NodePtr<K, V> {
        self.node
    }

    pub(super) fn neighbor(self, root: NodePtr<K, V>, next: bool) -> Option<Self> {
        let mut ancestors = [None; Geometry::max_path()];
        let mut node = root;
        for (level, &i) in self.path.children[..self.path.len].iter().enumerate() {
            let parent = node.internal()?;
            ancestors[level] = Some(parent);
            node = parent.child(usize::from(i))?;
        }
        let mut path = self.path;
        while let Some(index) = path.pop() {
            let parent = ancestors[path.len]?;
            let sibling = if next {
                (index < parent.len()).then_some(index + 1)
            } else {
                index.checked_sub(1)
            };
            let Some(sibling) = sibling else {
                continue;
            };
            let mut node = parent.child(sibling)?;
            path.push(sibling)?;
            while path.len < self.path.len {
                let parent = node.internal()?;
                let child = if next { 0 } else { parent.len() };
                node = parent.child(child)?;
                path.push(child)?;
            }
            return Some(Self { path, node });
        }
        None
    }

    pub(super) fn is_first(self) -> bool {
        self.path.children[..self.path.len].iter().all(|&i| i == 0)
    }

    pub(super) fn is_last(self, mut root: NodePtr<K, V>) -> bool {
        for &i in &self.path.children[..self.path.len] {
            let Some(parent) = root.internal() else {
                return false;
            };
            let i = usize::from(i);
            if i != parent.len() {
                return false;
            }
            let Some(child) = parent.child(i) else {
                return false;
            };
            root = child;
        }
        true
    }

    pub(super) fn leaf(self) -> LeafPtr<K, V> {
        self.node.leaf().expect("path ends in a leaf")
    }
}

impl<K, V> Gap<K, V> {
    pub(super) const fn at(self) -> At<K, V> {
        self.at
    }

    pub(super) const fn offset(self) -> usize {
        self.offset
    }

    pub(super) fn past_entry(self) -> Self {
        debug_assert!(self.offset < self.at.leaf().len());
        Self {
            offset: self.offset + 1,
            ..self
        }
    }

    pub(super) fn seek(root: NodePtr<K, V>, key: &K, hint: Option<Self>) -> Option<Self>
    where
        K: Ord,
    {
        if let Some(hint) = hint {
            let leaf = hint.at.leaf();
            // SAFETY: The hint is reached through the current root. Its leaf is nonempty.
            let last = unsafe { &*leaf.key_pointer(leaf.len() - 1) };
            if last >= key {
                return Self::in_leaf(root, hint.at, key);
            }
        }
        let mut node = root;
        let mut path = Path::new();
        while let Some(parent) = node.internal() {
            let index = TreeSearch::route(parent, key)?;
            path.push(index)?;
            node = parent.child(index)?;
        }
        Self::in_leaf(root, At { path, node }, key)
    }

    fn in_leaf(root: NodePtr<K, V>, at: At<K, V>, key: &K) -> Option<Self>
    where
        K: Ord,
    {
        let leaf = at.leaf();
        let offset = TreeSearch::leaf_lower_bound(leaf, key);
        (offset <= leaf.len()).then(|| Self { at, offset }.normalize(root))
    }

    pub(super) fn normalize(self, root: NodePtr<K, V>) -> Self {
        if self.offset == self.at.leaf().len()
            && self.at.leaf().next().is_some()
            && let Some(at) = self.at.neighbor(root, true)
        {
            return Self { at, offset: 0 };
        }
        self
    }

    pub(super) fn previous(self, root: NodePtr<K, V>) -> Option<Self> {
        if let Some(offset) = self.offset.checked_sub(1) {
            return Some(Self {
                at: self.at,
                offset,
            });
        }
        self.at.leaf().previous()?;
        let at = self.at.neighbor(root, false)?;
        Some(Self {
            offset: at.leaf().len().checked_sub(1)?,
            at,
        })
    }

    pub(super) fn compare(self, other: Self) -> Ordering {
        if self.at.node.ptr_eq(other.at.node) {
            return self.offset.cmp(&other.offset);
        }
        self.at.path.compare(other.at.path)
    }

    /// # Safety
    /// The position was created from the tree whose exclusive borrow lasts at
    /// least 'a, no node has been edited since, and no edit runs during 'a.
    pub(super) unsafe fn pair<'a>(self) -> Option<(&'a K, &'a V)> {
        let leaf = self.at.leaf();
        if self.offset >= leaf.len() {
            return None;
        }
        // SAFETY: An initialized logical slot has a key and exactly one payload.
        Some(unsafe {
            (
                &*leaf.key_pointer(self.offset),
                &*leaf.value_pointer(self.offset),
            )
        })
    }
}
