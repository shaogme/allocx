use core::{iter::FusedIterator, mem::replace};

use allocx_core::Release;

use crate::{
    node::{MAX_HEIGHT, NodePtr},
    ops::TreeEditor,
    search::{SearchFrame, SearchPath},
};

/// A gap in sorted order, encoded from the leaf up. Indices remain meaningful across
/// node moves; no pointer into an old path survives a structural edit.
pub(crate) struct Resume {
    positions: [usize; MAX_HEIGHT + 1],
}

impl Resume {
    pub(crate) fn record<K, V>(&mut self, path: &SearchPath<K, V>, index: usize) {
        self.positions[0] = index;
        for (offset, slot) in self.positions[1..].iter_mut().enumerate() {
            let Some(frame) = path.frame_from_end(offset) else {
                break;
            };
            *slot = frame.child_index();
        }
    }

    // Only a left sibling contributes slots before the gap. A merge additionally
    // moves the destination to the preceding child edge in its parent.
    pub(crate) fn prepend(&mut self, level: usize, count: usize, merged: bool) {
        self.positions[level] += count;
        if merged {
            self.positions[level + 1] -= 1;
        }
    }
}

pub(crate) struct Filter<'a, K, V, A: Release> {
    editor: TreeEditor<'a, K, V, A>,
    node: Option<NodePtr<K, V>>,
    index: usize,
    path: SearchPath<K, V>,
    remaining: usize,
}

impl<'a, K, V, A: Release> Filter<'a, K, V, A> {
    pub(crate) fn new(editor: TreeEditor<'a, K, V, A>) -> Self {
        let mut filter = Self {
            node: editor.root(),
            remaining: editor.len(),
            editor,
            index: 0,
            path: SearchPath::new(),
        };
        filter.descend(&Resume {
            positions: [0; MAX_HEIGHT + 1],
        });
        filter
    }

    // After deletion, use the new height: a collapsed root dropped the highest edge.
    fn descend(&mut self, gap: &Resume) {
        self.node = self.editor.root();
        for level in (1..=self.editor.height()).rev() {
            let Some(node) = self.node else { return };
            let index = gap.positions[level];
            if index > node.len() || !self.path.push(SearchFrame::new(node, index)) {
                self.node = None;
                return;
            }
            self.node = node.child(index);
        }
        self.index = gap.positions[0];
    }

    fn candidate(&mut self) -> Option<NodePtr<K, V>> {
        let mut node = self.node?;
        while self.index >= node.len() {
            let frame = self.path.pop()?;
            node = frame.node();
            self.node = Some(node);
            self.index = frame.child_index();
        }
        Some(node)
    }

    fn advance(&mut self, mut node: NodePtr<K, V>) {
        self.index += 1;
        while !node.is_leaf() {
            if !self.path.push(SearchFrame::new(node, self.index)) {
                self.node = None;
                return;
            }
            self.node = node.child(self.index);
            let Some(child) = self.node else { return };
            node = child;
            self.index = 0;
        }
    }

    pub(crate) fn next_match(
        &mut self,
        mut predicate: impl FnMut(&K, &mut V) -> bool,
    ) -> Option<(K, V)> {
        while self.remaining > 0 {
            // Fuse on unwind: never retry a callback or read a path interrupted by an edit.
            let remaining = replace(&mut self.remaining, 0) - 1;
            let node = self.candidate()?;
            // SAFETY: candidate selects one initialized slot under the editor's exclusive
            // map borrow. The key and value occupy disjoint fields and neither borrow
            // survives the callback; no structural edit can run during the callback.
            let remove =
                unsafe { predicate(&*node.key(self.index), &mut *node.value_pointer(self.index)) };
            if !remove {
                self.advance(node);
                self.remaining = remaining;
                continue;
            }
            let internal = !node.is_leaf();
            let path = replace(&mut self.path, SearchPath::new());
            let mut gap = Resume {
                positions: [0; MAX_HEIGHT + 1],
            };
            self.node = None;
            let pair = self
                .editor
                .remove_at(node, self.index, path, Some(&mut gap))?;
            if remaining > 0 {
                self.descend(&gap);
                if internal {
                    // The predecessor moved from this gap into the removed slot. It was
                    // already visited, even if rebalancing moved it again.
                    let predecessor = self.candidate()?;
                    self.advance(predecessor);
                }
            }
            self.remaining = remaining;
            return Some(pair);
        }
        None
    }

    pub(crate) fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.remaining))
    }
}

/// Removes matching entries lazily in ascending order. Dropping the iterator leaves
/// unvisited entries in place; a panic in the predicate does not remove the current pair.
pub struct ExtractIf<'a, K, V, A: Release, F> {
    filter: Filter<'a, K, V, A>,
    predicate: F,
}

impl<'a, K, V, A: Release, F> ExtractIf<'a, K, V, A, F> {
    pub(crate) fn new(filter: Filter<'a, K, V, A>, predicate: F) -> Self {
        Self { filter, predicate }
    }
}

impl<K: Ord, V, A: Release, F: FnMut(&K, &mut V) -> bool> Iterator for ExtractIf<'_, K, V, A, F> {
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.filter.next_match(&mut self.predicate)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.filter.size_hint()
    }
}

impl<K: Ord, V, A: Release, F: FnMut(&K, &mut V) -> bool> FusedIterator
    for ExtractIf<'_, K, V, A, F>
{
}
