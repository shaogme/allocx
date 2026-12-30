#[cfg(feature = "serde")]
use crate::ForestSnapshot;

use core::{
    fmt::{self, Debug, Formatter},
    hash::{Hash, Hasher},
    iter::FusedIterator,
    mem::drop,
};

use allocx_core::{
    AllocatorAware, NewIn, Release, ReserveError, TryReserve, TryWithCapacityIn,
    typed::ReservePolicy,
};
use allocx_slotmap::{SlotKey, SlotMap};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, PanicReport, Role, Site};

/// Default tag for an application that need not distinguish types of node ID.
pub struct DefaultTag;

/// A stable, copyable identifier relative to its forest. Removal permanently
/// invalidates this key *in that instance*. Independent forests with the same
/// tag can issue equal keys; a tag neither identifies nor borrows an instance.
///
/// ```compile_fail,E0308
/// use allocx_core::Release;
/// use allocx_indextree::{Forest, NodeId};
/// enum Files {}
/// enum Widgets {}
/// fn wrong<A: Release>(tree: &Forest<u32, A, Files>, key: NodeId<Widgets>) {
///     let _ = tree.get(key);
/// }
/// ```
pub struct NodeId<Tag = DefaultTag>(SlotKey<Tag>);

impl<Tag> Copy for NodeId<Tag> {}

impl<Tag> Clone for NodeId<Tag> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Tag> PartialEq for NodeId<Tag> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<Tag> Eq for NodeId<Tag> {}

impl<Tag> Hash for NodeId<Tag> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<Tag> Debug for NodeId<Tag> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NodeId").field(&self.0).finish()
    }
}

/// A position in a forest's ordered root list or in a parent's child list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Position<I = NodeId> {
    /// Before all roots.
    FirstRoot,
    /// After all roots.
    LastRoot,
    /// Before all children of the supplied parent.
    FirstChild(I),
    /// After all children of the supplied parent.
    LastChild(I),
    /// Before the supplied sibling, which may be a root.
    Before(I),
    /// After the supplied sibling, which may be a root.
    After(I),
}

/// Which input could not be resolved in this forest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeRole {
    /// Node to move or remove.
    Subject,
    /// Parent named by the requested position.
    Parent,
    /// Sibling named by the requested position.
    Anchor,
}

/// The requested key was not live in this forest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MissingNode {
    role: NodeRole,
}

impl MissingNode {
    /// The role of the rejected argument.
    pub const fn role(self) -> NodeRole {
        self.role
    }
}

/// Why relocating an existing subtree was rejected without changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum EditError {
    /// The subject or position could not be resolved.
    Missing(MissingNode),
    /// Before or after the subject itself has no separate anchor.
    SelfAnchor,
    /// The destination parent is the subject or is below it.
    WouldCycle,
}

/// Why insertion did not commit a node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InsertErrorKind {
    /// The position did not name a live parent or sibling.
    Missing(MissingNode),
    /// The slot table could not grow under the supplied policy.
    Reserve(ReserveError),
}

/// Failed insertion with the original value, not a copy.
#[derive(Debug)]
pub struct InsertError<T> {
    kind: InsertErrorKind,
    value: T,
}

#[cfg(feature = "panic-api")]
impl<T> DescribePanic for InsertError<T> {
    fn panic_cause(&self) -> PanicCause {
        match self.kind {
            InsertErrorKind::Missing(node) => PanicCause::missing(match node.role() {
                NodeRole::Subject => Role::Subject,
                NodeRole::Parent => Role::Parent,
                NodeRole::Anchor => Role::Anchor,
            }),
            InsertErrorKind::Reserve(error) => PanicCause::reserve(error),
        }
    }
}

impl<T> InsertError<T> {
    /// The reason no node was inserted.
    pub const fn kind(&self) -> InsertErrorKind {
        self.kind
    }

    /// Recovers the original value.
    pub fn into_value(self) -> T {
        self.value
    }
}

#[derive(Clone, Copy)]
struct Ends<I> {
    first: Option<I>,
    last: Option<I>,
}

impl<I> Ends<I> {
    const EMPTY: Self = Self {
        first: None,
        last: None,
    };
}

impl<I: Copy> Ends<I> {
    const fn one(id: I) -> Self {
        Self {
            first: Some(id),
            last: Some(id),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Gap<I> {
    parent: Option<I>,
    prev: Option<I>,
    next: Option<I>,
}

impl<I: Copy + Eq> Gap<I> {
    const fn first(parent: Option<I>, ends: Ends<I>) -> Self {
        Self {
            parent,
            prev: None,
            next: ends.first,
        }
    }

    const fn last(parent: Option<I>, ends: Ends<I>) -> Self {
        Self {
            parent,
            prev: ends.last,
            next: None,
        }
    }

    fn after_unlink(mut self, id: I, old: Self) -> Self {
        if self.prev == Some(id) {
            self.prev = old.prev;
        }
        if self.next == Some(id) {
            self.next = old.next;
        }
        self
    }
}

struct Record<T, I> {
    gap: Gap<I>,
    children: Ends<I>,
    value: T,
}

/// An ordered forest with one slot table and no implicit allocator.
/// Roots have a well-defined order, including when a root is moved or removed.
/// Only the values, not node records or their links, are mutably exposed.
pub struct Forest<T, A: Release, Tag = DefaultTag> {
    slots: SlotMap<Record<T, NodeId<Tag>>, A, SlotKey<Tag>>,
    roots: Ends<NodeId<Tag>>,
}

/// Double-ended traversal over a root list or one parent's direct child list.
pub struct Siblings<'a, T, A: Release, Tag = DefaultTag> {
    forest: &'a Forest<T, A, Tag>,
    ends: Ends<NodeId<Tag>>,
}

impl<T, A: Release, Tag> Iterator for Siblings<'_, T, A, Tag> {
    type Item = NodeId<Tag>;

    fn next(&mut self) -> Option<Self::Item> {
        let first = self.ends.first?;
        if self.ends.last == Some(first) {
            self.ends = Ends::EMPTY;
        } else {
            self.ends.first = self.forest.record(first).gap.next;
        }
        Some(first)
    }
}

impl<T, A: Release, Tag> DoubleEndedIterator for Siblings<'_, T, A, Tag> {
    fn next_back(&mut self) -> Option<Self::Item> {
        let last = self.ends.last?;
        if self.ends.first == Some(last) {
            self.ends = Ends::EMPTY;
        } else {
            self.ends.last = self.forest.record(last).gap.prev;
        }
        Some(last)
    }
}

impl<T, A: Release, Tag> FusedIterator for Siblings<'_, T, A, Tag> {}

/// Visits root IDs and borrowed values together in structural order.
pub struct RootEntries<'a, T, A: Release, Tag = DefaultTag> {
    forest: &'a Forest<T, A, Tag>,
    ends: Ends<NodeId<Tag>>,
}

impl<'a, T, A: Release, Tag> Iterator for RootEntries<'a, T, A, Tag> {
    type Item = (NodeId<Tag>, &'a T);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let id = self.ends.first?;
        let node = self.forest.record(id);
        if self.ends.last == Some(id) {
            self.ends = Ends::EMPTY;
        } else {
            self.ends.first = node.gap.next;
        }
        Some((id, &node.value))
    }

    #[inline]
    fn fold<B, F: FnMut(B, Self::Item) -> B>(self, mut state: B, mut f: F) -> B {
        let (Some(mut id), Some(last)) = (self.ends.first, self.ends.last) else {
            return state;
        };
        // Real links determine the order. An address hypothesis only lets
        // the CPU begin the next load before it has resolved the link. Try
        // a second run after a gap, then revert to linked traversal. Thus
        // an arbitrary order incurs at most two unsuccessful slot probes.
        for _ in 0..2 {
            let node = self.forest.record(id);
            state = f(state, (id, &node.value));
            if id == last {
                return state;
            }
            let previous = id.0.slot_index() as i64;
            id = node.gap.next.expect("root chain reaches its remaining end");
            let mut predicted = id.0.slot_index() as i64;
            let stride = predicted - previous;
            while let Ok(index) = usize::try_from(predicted) {
                let Some((key, node)) = self.forest.slots.entry_at_slot(index) else {
                    break;
                };
                if key != id.0 {
                    break;
                }
                state = f(state, (id, &node.value));
                if id == last {
                    return state;
                }
                id = node.gap.next.expect("root chain reaches its remaining end");
                // A successful position is a u32 slot number, and a difference
                // of two u32s is in +/- u32::MAX. Their sum always fits i64.
                predicted += stride;
            }
        }
        Siblings {
            forest: self.forest,
            ends: Ends {
                first: Some(id),
                last: Some(last),
            },
        }
        .fold(state, |acc, key| {
            f(acc, (key, &self.forest.record(key).value))
        })
    }
}

impl<T, A: Release, Tag> DoubleEndedIterator for RootEntries<'_, T, A, Tag> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let id = self.ends.last?;
        let node = self.forest.record(id);
        if self.ends.first == Some(id) {
            self.ends = Ends::EMPTY;
        } else {
            self.ends.last = node.gap.prev;
        }
        Some((id, &node.value))
    }
}

impl<T, A: Release, Tag> FusedIterator for RootEntries<'_, T, A, Tag> {}

/// An inclusive parent walk.
pub struct Ancestors<'a, T, A: Release, Tag = DefaultTag> {
    forest: &'a Forest<T, A, Tag>,
    next: Option<NodeId<Tag>>,
}

impl<T, A: Release, Tag> Iterator for Ancestors<'_, T, A, Tag> {
    type Item = NodeId<Tag>;

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        self.next = self.forest.record(current).gap.parent;
        Some(current)
    }
}

impl<T, A: Release, Tag> FusedIterator for Ancestors<'_, T, A, Tag> {}

/// Inclusive depth-first preorder walk, bounded by the selected subtree.
pub struct Preorder<'a, T, A: Release, Tag = DefaultTag> {
    forest: &'a Forest<T, A, Tag>,
    root: NodeId<Tag>,
    next: Option<NodeId<Tag>>,
}

impl<T, A: Release, Tag> Iterator for Preorder<'_, T, A, Tag> {
    type Item = NodeId<Tag>;

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        let record = self.forest.record(current);
        self.next = record
            .children
            .first
            .or_else(|| self.follow(current, record.gap));
        Some(current)
    }
}

impl<T, A: Release, Tag> Preorder<'_, T, A, Tag> {
    fn follow(&self, mut node: NodeId<Tag>, mut gap: Gap<NodeId<Tag>>) -> Option<NodeId<Tag>> {
        while node != self.root {
            if let Some(next) = gap.next {
                return Some(next);
            }
            node = gap.parent.expect("non-root node has a parent");
            gap = self.forest.record(node).gap;
        }
        None
    }
}

impl<T, A: Release, Tag> FusedIterator for Preorder<'_, T, A, Tag> {}

/// An event at the start or end of a node's subtree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event<I = NodeId> {
    /// Before any children have been visited.
    Enter(I),
    /// After all children have been visited.
    Exit(I),
}

/// Inclusive depth-first walk with constant work per structural event.
pub struct Events<'a, T, A: Release, Tag = DefaultTag> {
    forest: &'a Forest<T, A, Tag>,
    root: NodeId<Tag>,
    next: Option<Event<NodeId<Tag>>>,
}

impl<T, A: Release, Tag> Iterator for Events<'_, T, A, Tag> {
    type Item = Event<NodeId<Tag>>;

    fn next(&mut self) -> Option<Self::Item> {
        let event = self.next?;
        self.next = match event {
            Event::Enter(id) => Some(
                self.forest
                    .record(id)
                    .children
                    .first
                    .map_or(Event::Exit(id), Event::Enter),
            ),
            Event::Exit(id) if id == self.root => None,
            Event::Exit(id) => {
                let gap = self.forest.record(id).gap;
                gap.next
                    .map(Event::Enter)
                    .or_else(|| gap.parent.map(Event::Exit))
            }
        };
        Some(event)
    }
}

impl<T, A: Release, Tag> FusedIterator for Events<'_, T, A, Tag> {}

/// Shared view of one validated node. It does not permit replacing its record.
pub struct NodeRef<'a, T, A: Release, Tag = DefaultTag> {
    forest: &'a Forest<T, A, Tag>,
    id: NodeId<Tag>,
    record: &'a Record<T, NodeId<Tag>>,
}

impl<'a, T, A: Release, Tag> NodeRef<'a, T, A, Tag> {
    /// The key validated when this view was made.
    pub const fn id(&self) -> NodeId<Tag> {
        self.id
    }

    /// The node's value.
    pub const fn value(&self) -> &'a T {
        &self.record.value
    }

    /// The parent, or `None` for a root.
    pub const fn parent(&self) -> Option<NodeId<Tag>> {
        self.record.gap.parent
    }

    /// The previous sibling in this node's list.
    pub const fn previous_sibling(&self) -> Option<NodeId<Tag>> {
        self.record.gap.prev
    }

    /// The next sibling in this node's list.
    pub const fn next_sibling(&self) -> Option<NodeId<Tag>> {
        self.record.gap.next
    }

    /// Children in list order. Starts with the first direct child.
    pub fn children(&self) -> Siblings<'a, T, A, Tag> {
        Siblings {
            forest: self.forest,
            ends: self.record.children,
        }
    }

    /// The node, its parent, and so on until the root (inclusive).
    pub fn ancestors_including_self(&self) -> Ancestors<'a, T, A, Tag> {
        Ancestors {
            forest: self.forest,
            next: Some(self.id),
        }
    }

    /// Depth-first preorder limited to this subtree, including this node.
    /// Uses no scratch space. An individual step can ascend several levels.
    pub fn preorder_including_self(&self) -> Preorder<'a, T, A, Tag> {
        Preorder {
            forest: self.forest,
            root: self.id,
            next: Some(self.id),
        }
    }

    /// Depth-first entry and exit events, including this node and only its subtree.
    pub fn events(&self) -> Events<'a, T, A, Tag> {
        Events {
            forest: self.forest,
            root: self.id,
            next: Some(Event::Enter(self.id)),
        }
    }
}

impl<T, A: Release> Forest<T, A> {
    /// Creates an empty, unallocated forest using the given allocator.
    pub fn new_in(allocator: A) -> Self {
        Self::with_tag_in(allocator)
    }

    /// Reserves at least `nodes` insertions. An error may consume the allocator.
    pub fn try_with_capacity_in(nodes: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_and_tag_in(nodes, allocator)
    }
}

impl<T, A: Release, Tag> Forest<T, A, Tag> {
    /// Exports `(1u8, [(depth:u32, value), ...])` in structural preorder.
    /// No old node IDs, allocator state or issued slots cross the wire.
    #[cfg(feature = "serde")]
    pub fn snapshot_v1(&self) -> ForestSnapshot<'_, T, A, Tag> {
        ForestSnapshot::new(self)
    }

    /// Creates an empty tagged forest without issuing a block.
    pub fn with_tag_in(allocator: A) -> Self {
        Self {
            slots: SlotMap::with_key_in(allocator),
            roots: Ends::EMPTY,
        }
    }

    /// Reserves at least `nodes` insertions using minimum growth and allowing
    /// authorized excess. An error may consume the allocator.
    pub fn try_with_capacity_and_tag_in(nodes: usize, allocator: A) -> Result<Self, ReserveError> {
        let mut forest = Self::with_tag_in(allocator);
        forest.try_reserve_nodes_with(nodes, ReservePolicy::known())?;
        Ok(forest)
    }

    /// The original allocation handle.
    pub const fn allocator(&self) -> &A {
        self.slots.allocator()
    }

    /// The number of live nodes, including both roots and descendants.
    pub const fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether there are no live nodes. The forest can retain its slot history.
    pub const fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Complete slots in the current grant, including initialized/retired slots.
    pub fn usable_slot_capacity(&self) -> usize {
        self.slots.usable_slot_capacity()
    }

    /// Consecutive insertions possible without renewing the block's record.
    pub fn insertion_headroom(&self) -> usize {
        self.slots.insertion_headroom()
    }

    /// Bytes in the exact request stored by the live block, or zero.
    pub const fn requested_bytes(&self) -> usize {
        self.slots.requested_bytes()
    }

    /// Accessible bytes authorized by the current live block, or zero.
    pub const fn granted_bytes(&self) -> usize {
        self.slots.granted_bytes()
    }

    /// Prepares for the next `additional` insertions, accepting authorized excess.
    pub fn try_reserve_nodes(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_nodes_with(additional, ReservePolicy::grow())
    }

    /// Reserves room for additional nodes without publishing any.
    ///
    /// # Panics
    /// Panics when the node table cannot reserve storage.
    /// For a recoverable error use [`Self::try_reserve_nodes`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn reserve_nodes(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve_nodes(additional),
            const { Site::new("Forest::reserve_nodes") },
        )
    }

    /// Prepares for the next `additional` insertions under this growth and grant
    /// policy. A returned error preserves all links, keys, values and capacity.
    pub fn try_reserve_nodes_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        self.slots.try_reserve_with(additional, policy)
    }

    /// A read-only view of a live node and its local relations.
    pub fn node(&self, id: NodeId<Tag>) -> Option<NodeRef<'_, T, A, Tag>> {
        let record = self.slots.get(id.0)?;
        Some(NodeRef {
            forest: self,
            id,
            record,
        })
    }

    /// Borrows a live value, not its structural links.
    pub fn get(&self, id: NodeId<Tag>) -> Option<&T> {
        self.slots.get(id.0).map(|record| &record.value)
    }

    /// Mutably borrows a live value without exposing or mutating its links.
    pub fn get_mut(&mut self, id: NodeId<Tag>) -> Option<&mut T> {
        self.slots.get_mut(id.0).map(|record| &mut record.value)
    }

    /// Visits roots in their structural order, without scanning vacant slots.
    pub fn roots(&self) -> Siblings<'_, T, A, Tag> {
        Siblings {
            forest: self,
            ends: self.roots,
        }
    }

    /// Visits root identifiers and values together in the same order as
    /// [Self::roots]. The shared borrow keeps both the values and links live.
    pub fn root_entries(&self) -> RootEntries<'_, T, A, Tag> {
        RootEntries {
            forest: self,
            ends: self.roots,
        }
    }

    /// Inserts a fresh leaf. A failure returns the value unchanged.
    pub fn try_insert_at(
        &mut self,
        position: Position<NodeId<Tag>>,
        value: T,
    ) -> Result<NodeId<Tag>, InsertError<T>> {
        self.try_insert_at_with_policy(position, value, ReservePolicy::grow())
    }

    /// Inserts one leaf at the requested position and returns its identity.
    ///
    /// # Panics
    /// Panics if the parent or sibling is absent, or storage cannot be reserved.
    /// For a recoverable error use [`Self::try_insert_at`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert_at_or_panic(&mut self, position: Position<NodeId<Tag>>, value: T) -> NodeId<Tag> {
        PanicReport::or_raise(
            self.try_insert_at(position, value),
            const { Site::new("Forest::insert_at_or_panic") },
        )
    }

    /// Inserts a fresh leaf with the requested allocation policy.
    /// The position is validated before consulting the allocation endpoint.
    pub fn try_insert_at_with_policy(
        &mut self,
        position: Position<NodeId<Tag>>,
        value: T,
        policy: ReservePolicy,
    ) -> Result<NodeId<Tag>, InsertError<T>> {
        let gap = match self.prepare(position) {
            Ok(gap) => gap,
            Err(error) => {
                return Err(InsertError {
                    kind: InsertErrorKind::Missing(error),
                    value,
                });
            }
        };
        let record = Record {
            gap,
            children: Ends::EMPTY,
            value,
        };
        let key = self
            .slots
            .try_insert_with_policy(record, policy)
            .map_err(|error| InsertError {
                kind: InsertErrorKind::Reserve(error.error()),
                value: error.into_value().value,
            })?;
        // No further fallible steps or callbacks after publishing this slot.
        let id = NodeId(key);
        self.replace_neighbors(gap, Ends::one(id));
        Ok(id)
    }

    /// Moves a subtree without changing node keys, enumerating descendants or
    /// allocating. On a change of parent, cycle detection may walk the target's
    /// ancestors; a same-parent reorder does constant work.
    pub fn move_subtree(
        &mut self,
        id: NodeId<Tag>,
        position: Position<NodeId<Tag>>,
    ) -> Result<(), EditError> {
        let existing = self
            .checked(id, NodeRole::Subject)
            .map_err(EditError::Missing)?;
        if matches!(position, Position::Before(key) | Position::After(key) if key == id) {
            return Err(EditError::SelfAnchor);
        }
        let old = existing.gap;
        let destination = self.prepare(position).map_err(EditError::Missing)?;
        if destination.parent == Some(id)
            || (destination.parent != old.parent
                && existing.children.first.is_some()
                && self.has_ancestor(destination.parent, id))
        {
            return Err(EditError::WouldCycle);
        }

        let destination = destination.after_unlink(id, old);
        if destination != old {
            self.replace_neighbors(old, Ends::EMPTY);
            self.record_mut(id).gap = destination;
            self.replace_neighbors(destination, Ends::one(id));
        }
        Ok(())
    }

    /// Moves this subtree after all other roots, preserving all its keys.
    pub fn make_root_last(&mut self, id: NodeId<Tag>) -> Result<(), EditError> {
        self.move_subtree(id, Position::LastRoot)
    }

    /// Removes one node and returns its value. Its directly owned child list
    /// becomes siblings in its place, in the same order, or roots if it was a root.
    /// This does linear work in the number of direct children.
    pub fn remove_promote_children(&mut self, id: NodeId<Tag>) -> Result<T, MissingNode> {
        let record = self.checked(id, NodeRole::Subject)?;
        let gap = record.gap;
        let children = record.children;
        if let (Some(first), Some(last)) = (children.first, children.last) {
            let mut cursor = first;
            loop {
                let child = self.record_mut(cursor);
                child.gap.parent = gap.parent;
                if cursor == last {
                    break;
                }
                cursor = child.gap.next.expect("child run reaches its last node");
            }
            self.record_mut(first).gap.prev = gap.prev;
            self.record_mut(last).gap.next = gap.next;
        }
        self.replace_neighbors(gap, children);
        Ok(self.take(id))
    }

    /// Removes and drops a subtree in child-before-parent order, left to right.
    /// On success, returns the number of removed nodes, including its root.
    /// If a destructor unwinds, the completed prefix is removed and the rest
    /// remains a valid forest. Walks and edits links without allocating.
    pub fn erase_subtree(&mut self, id: NodeId<Tag>) -> Result<usize, MissingNode> {
        self.checked(id, NodeRole::Subject)?;
        Ok(self.erase_live_subtree(id))
    }

    /// Erases each root in order using the same unwind contract as
    /// [Self::erase_subtree]. Keeps the slot block and all used generations.
    pub fn clear(&mut self) {
        while let Some(root) = self.roots.first {
            self.erase_live_subtree(root);
        }
    }

    #[inline]
    fn record(&self, id: NodeId<Tag>) -> &Record<T, NodeId<Tag>> {
        self.slots.get(id.0).expect("forest links name live nodes")
    }

    #[inline]
    fn record_mut(&mut self, id: NodeId<Tag>) -> &mut Record<T, NodeId<Tag>> {
        self.slots
            .get_mut(id.0)
            .expect("forest links name live nodes")
    }

    fn checked(
        &self,
        id: NodeId<Tag>,
        role: NodeRole,
    ) -> Result<&Record<T, NodeId<Tag>>, MissingNode> {
        self.slots.get(id.0).ok_or(MissingNode { role })
    }

    fn ends_mut(&mut self, parent: Option<NodeId<Tag>>) -> &mut Ends<NodeId<Tag>> {
        match parent {
            Some(parent) => &mut self.record_mut(parent).children,
            None => &mut self.roots,
        }
    }

    /// Replaces a gap or run from the outside. The enclosed nodes' own fields
    /// are prepared separately. Empty replacement joins the two old neighbors.
    #[inline]
    fn replace_neighbors(&mut self, gap: Gap<NodeId<Tag>>, replacement: Ends<NodeId<Tag>>) {
        let next = replacement.first.or(gap.next);
        let prev = replacement.last.or(gap.prev);
        match gap.prev {
            Some(before) => self.record_mut(before).gap.next = next,
            None => self.ends_mut(gap.parent).first = next,
        }
        match gap.next {
            Some(after) => self.record_mut(after).gap.prev = prev,
            None => self.ends_mut(gap.parent).last = prev,
        }
    }

    fn prepare(&self, position: Position<NodeId<Tag>>) -> Result<Gap<NodeId<Tag>>, MissingNode> {
        Ok(match position {
            Position::FirstRoot => Gap::first(None, self.roots),
            Position::LastRoot => Gap::last(None, self.roots),
            Position::FirstChild(parent) => Gap::first(
                Some(parent),
                self.checked(parent, NodeRole::Parent)?.children,
            ),
            Position::LastChild(parent) => Gap::last(
                Some(parent),
                self.checked(parent, NodeRole::Parent)?.children,
            ),
            Position::Before(anchor) => Gap {
                next: Some(anchor),
                ..self.checked(anchor, NodeRole::Anchor)?.gap
            },
            Position::After(anchor) => Gap {
                prev: Some(anchor),
                ..self.checked(anchor, NodeRole::Anchor)?.gap
            },
        })
    }

    fn has_ancestor(&self, mut cursor: Option<NodeId<Tag>>, id: NodeId<Tag>) -> bool {
        while let Some(current) = cursor {
            if current == id {
                return true;
            }
            cursor = self.record(current).gap.parent;
        }
        false
    }

    fn first_leaf(&self, mut cursor: NodeId<Tag>) -> NodeId<Tag> {
        while let Some(first) = self.record(cursor).children.first {
            cursor = first;
        }
        cursor
    }

    fn take(&mut self, id: NodeId<Tag>) -> T {
        self.slots.remove(id.0).expect("retiring a live node").value
    }

    fn erase_live_subtree(&mut self, root: NodeId<Tag>) -> usize {
        let mut cursor = self.first_leaf(root);
        let mut count = 0;
        loop {
            let gap = self.record(cursor).gap;
            self.replace_neighbors(gap, Ends::EMPTY);
            // Finish this node's topology and identity before invoking T::drop.
            drop(self.take(cursor));
            count += 1;
            if cursor == root {
                return count;
            }
            cursor = match gap.next {
                Some(sibling) => self.first_leaf(sibling),
                None => gap.parent.expect("non-root leaf has a parent"),
            };
        }
    }
}

impl<T, A: Release, Tag> AllocatorAware for Forest<T, A, Tag> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T, A: Release, Tag> NewIn for Forest<T, A, Tag> {
    fn new_in(allocator: A) -> Self {
        Self::with_tag_in(allocator)
    }
}

impl<T, A: Release, Tag> TryWithCapacityIn for Forest<T, A, Tag> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_and_tag_in(capacity, allocator)
    }
}

impl<T, A: Release, Tag> TryReserve for Forest<T, A, Tag> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_nodes(additional)
    }
}
