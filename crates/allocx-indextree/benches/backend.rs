use allocx_bench::{Datum, HostSystem};
use allocx_indextree::{
    EditError, Event, Forest, NodeId,
    Position::{Before, LastChild, LastRoot},
};
use indextree::{Arena, NodeEdge, NodeError, NodeId as UpstreamId};

pub(super) trait Tree<const W: usize>: Sized {
    type Key: Copy + Eq;

    fn with_capacity(capacity: usize) -> Self;

    fn push(&mut self, parent: Option<Self::Key>, value: [u64; W]) -> Self::Key;

    fn get(&self, id: Self::Key) -> Option<u64>;

    fn parent(&self, id: Self::Key) -> Option<Self::Key>;

    fn move_last(&mut self, subject: Self::Key, parent: Self::Key) -> bool;

    fn move_before(&mut self, subject: Self::Key, sibling: Self::Key);

    fn roots(&self) -> Datum;

    fn preorder(&self, root: Self::Key) -> Datum;

    fn events(&self, root: Self::Key) -> Datum;

    fn children(&self, parent: Self::Key) -> Datum;

    fn promote(&mut self, id: Self::Key) -> u64;

    fn erase(&mut self, root: Self::Key);

    fn clear(&mut self);
}

pub(super) struct Direct<const W: usize>(Forest<[u64; W], HostSystem>);

pub(super) struct Reference<const W: usize>(Arena<[u64; W]>);

pub(super) struct Digest;

impl Digest {
    pub(super) const fn exit() -> u64 {
        0xed28_1982_d75c_640b
    }

    pub(super) fn add(digest: u64, value: u64) -> u64 {
        digest.rotate_left(7).wrapping_add(value)
    }

    pub(super) fn collect(values: impl Iterator<Item = u64>) -> Datum {
        values.fold(
            Datum {
                units_per_iter: 0,
                digest: 0,
            },
            |data, item| Datum {
                units_per_iter: data.units_per_iter + 1,
                digest: Self::add(data.digest, item),
            },
        )
    }
}

impl<const W: usize> Tree<W> for Direct<W> {
    type Key = NodeId;

    fn with_capacity(capacity: usize) -> Self {
        Self(Forest::try_with_capacity_in(capacity, HostSystem).expect("host memory"))
    }

    #[inline]
    fn push(&mut self, parent: Option<Self::Key>, value: [u64; W]) -> Self::Key {
        self.0
            .try_insert_at(parent.map_or(LastRoot, LastChild), value)
            .expect("prepared insertion")
    }

    #[inline]
    fn get(&self, id: Self::Key) -> Option<u64> {
        self.0.get(id).map(|value| value[0])
    }

    fn parent(&self, id: Self::Key) -> Option<Self::Key> {
        self.0.node(id).expect("live node").parent()
    }

    #[inline]
    fn move_last(&mut self, subject: Self::Key, parent: Self::Key) -> bool {
        match self.0.move_subtree(subject, LastChild(parent)) {
            Ok(()) => true,
            Err(EditError::WouldCycle) => false,
            other => panic!("unexpected move result: {other:?}"),
        }
    }

    #[inline]
    fn move_before(&mut self, subject: Self::Key, sibling: Self::Key) {
        self.0
            .move_subtree(subject, Before(sibling))
            .expect("a valid same-list move");
    }

    fn roots(&self) -> Datum {
        Digest::collect(self.0.roots().map(|id| self.get(id).expect("live root")))
    }

    fn preorder(&self, root: Self::Key) -> Datum {
        let node = self.0.node(root).expect("live root");
        Digest::collect(
            node.preorder_including_self()
                .map(|id| self.get(id).expect("live node")),
        )
    }

    fn events(&self, root: Self::Key) -> Datum {
        let node = self.0.node(root).expect("live root");
        Digest::collect(node.events().map(|event| {
            let (id, mask) = match event {
                Event::Enter(id) => (id, 0),
                Event::Exit(id) => (id, Digest::exit()),
            };
            self.get(id).expect("live node") ^ mask
        }))
    }

    fn children(&self, parent: Self::Key) -> Datum {
        let node = self.0.node(parent).expect("live parent");
        Digest::collect(node.children().map(|id| self.get(id).expect("live child")))
    }

    fn promote(&mut self, id: Self::Key) -> u64 {
        self.0.remove_promote_children(id).expect("live node")[0]
    }

    fn erase(&mut self, root: Self::Key) {
        self.0.erase_subtree(root).expect("live root");
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

impl<const W: usize> Tree<W> for Reference<W> {
    type Key = UpstreamId;

    fn with_capacity(capacity: usize) -> Self {
        Self(Arena::with_capacity(capacity))
    }

    #[inline]
    fn push(&mut self, parent: Option<Self::Key>, value: [u64; W]) -> Self::Key {
        match parent {
            Some(id) => id.append_value(value, &mut self.0),
            None => self.0.new_node(value),
        }
    }

    #[inline]
    fn get(&self, id: Self::Key) -> Option<u64> {
        self.0.get_data(id).map(|value| value[0])
    }

    fn parent(&self, id: Self::Key) -> Option<Self::Key> {
        id.parent(&self.0)
    }

    #[inline]
    fn move_last(&mut self, subject: Self::Key, parent: Self::Key) -> bool {
        match parent.checked_append(subject, &mut self.0) {
            Ok(()) => true,
            Err(NodeError::AppendAncestor) => false,
            other => panic!("unexpected move result: {other:?}"),
        }
    }

    #[inline]
    fn move_before(&mut self, subject: Self::Key, sibling: Self::Key) {
        sibling
            .checked_insert_before(subject, &mut self.0)
            .expect("a valid same-list move");
    }

    fn roots(&self) -> Datum {
        Digest::collect(self.0.roots().map(|id| self.get(id).expect("live root")))
    }

    fn preorder(&self, root: Self::Key) -> Datum {
        Digest::collect(
            root.descendants(&self.0)
                .map(|id| self.get(id).expect("live node")),
        )
    }

    fn events(&self, root: Self::Key) -> Datum {
        Digest::collect(root.traverse(&self.0).map(|event| {
            let (id, mask) = match event {
                NodeEdge::Start(id) => (id, 0),
                NodeEdge::End(id) => (id, Digest::exit()),
            };
            self.get(id).expect("live node") ^ mask
        }))
    }

    fn children(&self, parent: Self::Key) -> Datum {
        Digest::collect(
            parent
                .children(&self.0)
                .map(|id| self.get(id).expect("live child")),
        )
    }

    fn promote(&mut self, id: Self::Key) -> u64 {
        let value = self.get(id).expect("live node");
        id.checked_remove(&mut self.0).expect("live node");
        value
    }

    fn erase(&mut self, root: Self::Key) {
        root.checked_remove_subtree(&mut self.0).expect("live root");
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}
