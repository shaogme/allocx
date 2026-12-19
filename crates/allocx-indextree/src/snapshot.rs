//! Ordered forest wire v1. Only preorder depth and value survive transport.
use core::{
    fmt::{self, Formatter},
    marker::PhantomData,
};

use allocx_core::Release;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, Error as DeError, SeqAccess, Visitor},
    ser::{Error as SerError, SerializeSeq, SerializeTuple},
};

use crate::{DefaultTag, Event, Forest, InsertErrorKind, NodeId, Position};

/// A borrow of an ordered forest, with no additional allocation or recursion.
pub struct ForestSnapshot<'a, T, A: Release, Tag = DefaultTag> {
    forest: &'a Forest<T, A, Tag>,
}

struct Records<'a, T, A: Release, Tag>(&'a Forest<T, A, Tag>);

/// Reconstructs ordered roots and child lists in the caller's domain.
/// Retaining an ID from the original forest confers no identity on the result.
pub struct ForestSeed<T, A, Tag = DefaultTag> {
    allocator: A,
    max_nodes: usize,
    max_depth: u32,
    marker: PhantomData<fn() -> (T, Tag)>,
}

struct Build<T, A, Tag>(ForestSeed<T, A, Tag>);

struct Record<'a, T, A: Release, Tag> {
    forest: &'a mut Forest<T, A, Tag>,
    previous: Option<(u32, NodeId<Tag>)>,
    max_depth: u32,
}

struct Excess;

fn position_for_depth<T, A: Release, Tag>(
    forest: &Forest<T, A, Tag>,
    previous: Option<(u32, NodeId<Tag>)>,
    depth: u32,
) -> Option<Position<NodeId<Tag>>> {
    if depth == 0 {
        return Some(Position::LastRoot);
    }
    let (mut d, mut node) = previous?;
    // Climb only as far as needed. Total parent hops are bounded by prior insertions.
    while d >= depth {
        node = forest.node(node)?.parent()?;
        d -= 1;
    }
    (d == depth - 1).then_some(Position::LastChild(node))
}

impl<'a, T, A: Release, Tag> ForestSnapshot<'a, T, A, Tag> {
    pub(super) const fn new(forest: &'a Forest<T, A, Tag>) -> Self {
        Self { forest }
    }
}

impl<T: Serialize, A: Release, Tag> Serialize for ForestSnapshot<'_, T, A, Tag> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut tuple = s.serialize_tuple(2)?;
        tuple.serialize_element(&1u8)?;
        tuple.serialize_element(&Records(self.forest))?;
        tuple.end()
    }
}

impl<T: Serialize, A: Release, Tag> Serialize for Records<'_, T, A, Tag> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.0.len()))?;
        for root in self.0.roots() {
            let root = self
                .0
                .node(root)
                .ok_or_else(|| S::Error::custom("missing forest root"))?;
            let mut depth = 0u64;
            for event in root.events() {
                match event {
                    Event::Enter(id) => {
                        let d = u32::try_from(depth)
                            .map_err(|_| S::Error::custom("forest depth exceeds u32"))?;
                        let value = self
                            .0
                            .get(id)
                            .ok_or_else(|| S::Error::custom("missing forest node"))?;
                        seq.serialize_element(&(d, value))?;
                        depth += 1;
                    }
                    Event::Exit(_) => depth -= 1,
                }
            }
        }
        seq.end()
    }
}

impl<T, A, Tag> ForestSeed<T, A, Tag> {
    /// Chooses the destination domain without reserving any nodes.
    pub const fn with_tag_in(allocator: A) -> Self {
        Self {
            allocator,
            max_nodes: usize::MAX,
            max_depth: u32::MAX,
            marker: PhantomData,
        }
    }

    /// Bounds actual node count and zero-based nesting depth. Payloads have their own budgets.
    pub const fn with_limits(mut self, nodes: usize, depth: u32) -> Self {
        self.max_nodes = nodes;
        self.max_depth = depth;
        self
    }
}

impl<'de, T: Deserialize<'de>, A: Release, Tag> DeserializeSeed<'de> for ForestSeed<T, A, Tag> {
    type Value = Forest<T, A, Tag>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_tuple(2, self)
    }
}

impl<'de, T: Deserialize<'de>, A: Release, Tag> Visitor<'de> for ForestSeed<T, A, Tag> {
    type Value = Forest<T, A, Tag>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a v1 ordered forest snapshot")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<Self::Value, I::Error> {
        match s.next_element::<u8>()? {
            Some(1) => {}
            _ => return Err(I::Error::custom("expected forest snapshot version 1")),
        }
        s.next_element_seed(Build(self))?
            .ok_or_else(|| I::Error::custom("missing forest nodes"))
    }
}

impl<'de, T: Deserialize<'de>, A: Release, Tag> DeserializeSeed<'de> for Build<T, A, Tag> {
    type Value = Forest<T, A, Tag>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, T: Deserialize<'de>, A: Release, Tag> Visitor<'de> for Build<T, A, Tag> {
    type Value = Forest<T, A, Tag>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("preorder depth and value pairs")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<Self::Value, I::Error> {
        let mut forest = Forest::with_tag_in(self.0.allocator);
        let mut previous = None;
        while forest.len() < self.0.max_nodes {
            let Some(record) = s.next_element_seed(Record {
                forest: &mut forest,
                previous,
                max_depth: self.0.max_depth,
            })?
            else {
                return Ok(forest);
            };
            previous = Some(record);
        }
        s.next_element_seed(Excess)?;
        Ok(forest)
    }
}

impl<'de, T: Deserialize<'de>, A: Release, Tag> DeserializeSeed<'de> for Record<'_, T, A, Tag> {
    type Value = (u32, NodeId<Tag>);

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_tuple(2, self)
    }
}

impl<'de, T: Deserialize<'de>, A: Release, Tag> Visitor<'de> for Record<'_, T, A, Tag> {
    type Value = (u32, NodeId<Tag>);

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a depth and forest node payload")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<Self::Value, I::Error> {
        let depth = s
            .next_element::<u32>()?
            .ok_or_else(|| I::Error::custom("missing forest node depth"))?;
        if depth > self.max_depth {
            return Err(I::Error::custom("forest depth limit exceeded"));
        }
        let position = position_for_depth(self.forest, self.previous, depth)
            .ok_or_else(|| I::Error::custom("forest preorder skips a parent"))?;
        let value = s
            .next_element::<T>()?
            .ok_or_else(|| I::Error::custom("missing forest node payload"))?;
        let id = self
            .forest
            .try_insert_at(position, value)
            .map_err(|e| match e.kind() {
                InsertErrorKind::Reserve(err) => I::Error::custom(err),
                _ => I::Error::custom("forest parent unavailable"),
            })?;
        Ok((depth, id))
    }
}

impl<'de> DeserializeSeed<'de> for Excess {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<Self::Value, D::Error> {
        Err(D::Error::custom("forest node limit exceeded"))
    }
}
