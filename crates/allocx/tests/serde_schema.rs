#![cfg(all(
    feature = "serde",
    feature = "box",
    feature = "thinvec",
    feature = "bitvec",
    feature = "indexmap",
    feature = "rangemap",
    feature = "cow",
    feature = "rc",
    feature = "indextree",
    feature = "slotmap",
    feature = "graph"
))]
#[path = "serde_schema/reader.rs"]
mod wire;

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
use allocx::arc::ArcValueSeed;

use allocx::{
    bitvec::BitVecDeserializeSeed,
    boxed::BoxDeserializeSeed,
    cow::{CowSliceOwnedSeed, CowStrOwnedSeed},
    graph::GraphSeed,
    indexmap::{IndexMapDeserializeSeed, IndexSetDeserializeSeed},
    indextree::ForestSeed,
    rangemap::{RangeMapDeserializeSeed, RangeSetDeserializeSeed},
    rc::RcValueSeed,
    slotmap::SlotMapValuesSeed,
    thinvec::ThinVecDeserializeSeed,
};
use allocx_testkit::{GrantRecorder, ModelAllocator, ModelConfig};
use std::hash::{BuildHasherDefault, DefaultHasher};
use wire::Reader;
type Builder = BuildHasherDefault<DefaultHasher>;

fn model() -> GrantRecorder<ModelAllocator, 64> {
    GrantRecorder::new(
        ModelAllocator::new(ModelConfig {
            region_bytes: 1 << 16,
            max_alignment: 64,
            max_metadata_records: 64,
        })
        .expect("valid test fixture"),
    )
}

#[test]
fn tagless_value_shapes_decode_in_the_selected_domain() {
    let a = model();
    {
        let x = Reader::decode(ThinVecDeserializeSeed::<u8, _>::new(&a), &[2, 3, 4])
            .expect("valid test fixture");
        assert_eq!(x.as_slice(), [3, 4]);
        let x = Reader::decode(BoxDeserializeSeed::<u8, _>::new(&a), &[17])
            .expect("valid test fixture");
        assert_eq!(*x.get(), 17);
        let x = Reader::decode(
            BitVecDeserializeSeed::bounded(&a, 3),
            &[1, 3, 0, 0, 0, 0, 0, 0, 0, 1, 5],
        )
        .expect("valid test fixture");
        assert!(x.iter().eq([true, false, true]));
        let x = Reader::decode(
            IndexMapDeserializeSeed::<u8, u8, _, _>::with_hasher_in(Builder::default(), &a),
            &[3, 9, 1, 2, 6, 9, 8],
        )
        .expect("valid test fixture");
        assert_eq!(x.get_at(0), Some((&9, &8)));
        let x = Reader::decode(
            IndexSetDeserializeSeed::<u8, _, _>::with_hasher_in(Builder::default(), &a),
            &[3, 7, 3, 7],
        )
        .expect("valid test fixture");
        assert!(x.iter().copied().eq([7, 3]));
        let x = Reader::decode(
            RangeMapDeserializeSeed::<u8, u8, _>::new(&a),
            &[2, 1, 4, 7, 5, 8, 6],
        )
        .expect("valid test fixture");
        assert_eq!(x.value_at(&2), Some(&7));
        assert_eq!(x.value_at(&4), None);
        let x = Reader::decode(RangeSetDeserializeSeed::<u8, _>::new(&a), &[2, 1, 3, 5, 7])
            .expect("valid test fixture");
        assert!(x.contains_point(&6));
        let s =
            Reader::decode(CowStrOwnedSeed::new(&a), &[2, b'o', b'k']).expect("valid test fixture");
        assert!(s.is_owned());
        assert_eq!(&*s, "ok");
        let s = Reader::decode(CowSliceOwnedSeed::<u8, _>::new(&a), &[2, 4, 8])
            .expect("valid test fixture");
        assert_eq!(&*s, [4, 8]);
        let r = Reader::decode(RcValueSeed::<u8, _>::new(&a), &[19]).expect("valid test fixture");
        assert_eq!(*r, 19);
        #[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
        assert_eq!(
            *Reader::decode(ArcValueSeed::<u8, _>::new(&a), &[21]).expect("valid test fixture"),
            21
        );
    }
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}

#[test]
fn schema_snapshot_uses_local_ordinals_and_drops_partial_truncated_graphs() {
    let a = model();
    let e = model();
    let scratch = model();
    let values = Reader::decode(SlotMapValuesSeed::<u8, _>::with_key_in(&a), &[1, 2, 4, 5])
        .expect("valid test fixture");
    assert_eq!(values.len(), 2);
    drop(values);
    let forest = Reader::decode(
        ForestSeed::<u8, _>::with_tag_in(&a),
        &[1, 2, 0, 0, 0, 0, 7, 1, 0, 0, 0, 8],
    )
    .expect("valid test fixture");
    assert_eq!(forest.roots().count(), 1);
    drop(forest);
    let doc = &[
        1, 1, 2, 8, 9, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 77,
    ];
    let seed = || GraphSeed::<u8, u8, _, _, _>::with_allocators(&a, &e, &scratch);
    let g = Reader::decode(seed(), doc).expect("valid test fixture");
    let edge = g.edges().next().expect("valid test fixture");
    let [u, v] = edge.endpoints();
    assert_eq!((g.node(u), g.node(v)), (Some(&8), Some(&9)));
    assert_eq!(edge.weight(), &77);
    drop(g);
    for end in 0..doc.len() {
        assert!(Reader::decode(seed(), &doc[..end]).is_err());
    }
    for recorder in [&a, &e, &scratch] {
        assert_eq!((recorder.live(), recorder.mismatches()), (0, 0));
    }
}
