//! Real codecs with typed, nonempty wire values and no global allocator.
use allocx::{
    bitvec::BitVecDeserializeSeed,
    boxed::BoxDeserializeSeed,
    core::Release,
    cow::{CowSliceOwnedSeed, CowStrOwnedSeed},
    graph::GraphSeed,
    indexmap::IndexSetDeserializeSeed,
    indextree::ForestSeed,
    rangemap::RangeSetDeserializeSeed,
    rc::RcValueSeed,
    slotmap::SlotMapValuesSeed,
    thinvec::ThinVecDeserializeSeed,
};
#[path = "../../../crates/allocx/tests/serde_schema/reader.rs"]
mod schema;
#[path = "serde_schema_writer.rs"]
mod writer;

use super::Builder;
use schema::Reader;
use writer::{Error as WriteError, Writer};

fn bitvec_roundtrip<A: Release>(a: &A) -> bool {
    const V1: &[u8] = &[1, 9, 0, 0, 0, 0, 0, 0, 0, 2, 129, 1];
    const V2: &[u8] = &[2, 9, 0, 0, 0, 0, 0, 0, 0, 2, 129, 1];
    [V1, V2].into_iter().all(|input| {
        Reader::decode(BitVecDeserializeSeed::bounded(a, 9), input).is_ok_and(|bits| {
            let mut output = [0; 16];
            let mut scratch = [0; 2];
            bits.len() == 9
                && bits.get(0) == Some(true)
                && bits.get(7) == Some(true)
                && bits.get(8) == Some(true)
                && Writer::encode(&bits, &mut output).is_ok_and(|bytes| bytes == V1)
                && bits
                    .wire_v2_into(&mut scratch)
                    .is_ok_and(|v2| Writer::encode(&v2, &mut output).is_ok_and(|bytes| bytes == V2))
                && matches!(
                    Writer::encode(&bits, &mut output[..1]),
                    Err(WriteError::OutputFull)
                )
        })
    })
}

fn graph_roundtrip<A: Release>(a: &A) -> bool {
    // Directed, two live nodes, 1 -> 0 followed by a self-loop at 0.
    // Each endpoint is a little-endian u64 wire ordinal, not the in-memory key.
    #[rustfmt::skip]
    const WIRE: &[u8] = &[
        1, 1, 2, 7, 11, 2,
        1, 0, 0, 0, 0, 0, 0, 0,  0, 0, 0, 0, 0, 0, 0, 0,  9,
        0, 0, 0, 0, 0, 0, 0, 0,  0, 0, 0, 0, 0, 0, 0, 0,  4,
    ];
    Reader::decode(
        GraphSeed::<u8, u8, _, _, _>::with_allocators(a, a, a).with_limits(2, 2),
        WIRE,
    )
    .is_ok_and(|graph| {
        let mut output = [0; 48];
        graph.node_count() == 2
            && graph.edge_count() == 2
            && graph.try_snapshot_in(a).is_ok_and(|prepared| {
                Writer::encode(&prepared, &mut output).is_ok_and(|bytes| bytes == WIRE)
            })
    })
}

#[inline(never)]
pub(super) fn exercise<A: Release>(a: &A) -> bool {
    Reader::decode(ThinVecDeserializeSeed::<u8, _>::new(a), &[1, 3])
        .is_ok_and(|x| x.as_slice() == [3])
        && bitvec_roundtrip(a)
        && Reader::decode(BoxDeserializeSeed::<u8, _>::new(a), &[4]).is_ok_and(|x| *x.get() == 4)
        && Reader::decode(
            IndexSetDeserializeSeed::<u8, _, _>::with_hasher_in(Builder::default(), a),
            &[2, 8, 4],
        )
        .is_ok_and(|x| x.contains(&4))
        && Reader::decode(RangeSetDeserializeSeed::<u8, _>::new(a), &[1, 5, 9])
            .is_ok_and(|x| x.contains_point(&6))
        && Reader::decode(CowStrOwnedSeed::new(a), &[1, b'x']).is_ok_and(|x| x.is_owned())
        && Reader::decode(CowSliceOwnedSeed::<u8, _>::new(a), &[1, 2]).is_ok_and(|x| x.is_owned())
        && Reader::decode(RcValueSeed::<u8, _>::new(a), &[8]).is_ok_and(|x| *x == 8)
        && Reader::decode(SlotMapValuesSeed::<u8, _>::with_key_in(a), &[1, 1, 2])
            .is_ok_and(|x| x.len() == 1)
        && Reader::decode(ForestSeed::<u8, _>::with_tag_in(a), &[1, 1, 0, 0, 0, 0, 3])
            .is_ok_and(|x| x.roots().count() == 1)
        && graph_roundtrip(a)
        && check_atomic(a)
}
#[cfg(target_has_atomic = "ptr")]
fn check_atomic<A: Release>(a: &A) -> bool {
    Reader::decode(allocx::arc::ArcValueSeed::<u8, _>::new(a), &[11]).is_ok_and(|x| *x == 11)
}
#[cfg(not(target_has_atomic = "ptr"))]
fn check_atomic<A: Release>(_: &A) -> bool {
    true
}
