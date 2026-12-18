#![cfg(all(feature = "serde", feature = "btree", feature = "hash"))]

use core::{
    cell::Cell,
    cmp::Ordering,
    hash::{BuildHasherDefault, Hash, Hasher},
    num::NonZeroUsize,
};
use std::collections::hash_map::DefaultHasher;

use allocx::{
    btree::{BPlus, BTreeMap, BTreeMapDeserializeSeed},
    hash::{HashMap, HashMapDeserializeSeed, Swiss},
};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};
use serde::{
    Deserialize, Deserializer,
    de::{
        DeserializeSeed,
        value::{Error, MapDeserializer},
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    read: usize,
    cmp: usize,
    hash: usize,
    drops: usize,
}

thread_local! { static COUNTS: Cell<Counts> = const { Cell::new(Counts { read: 0,cmp:0,hash:0,drops:0 }) }; }

fn update(change: impl FnOnce(&mut Counts)) {
    COUNTS.with(|cell| {
        let mut state = cell.get();
        change(&mut state);
        cell.set(state);
    });
}

#[derive(Debug)]
struct Key(u32);

impl Key {
    fn read(value: u32) -> Self {
        update(|s| s.read += 1);
        Self(value)
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        u32::deserialize(d).map(Self::read)
    }
}

impl PartialEq for Key {
    fn eq(&self, rhs: &Self) -> bool {
        update(|s| s.cmp += 1);
        self.0 == rhs.0
    }
}

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}

impl Ord for Key {
    fn cmp(&self, rhs: &Self) -> Ordering {
        update(|s| s.cmp += 1);
        self.0.cmp(&rhs.0)
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, h: &mut H) {
        update(|s| s.hash += 1);
        self.0.hash(h);
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        update(|s| s.drops += 1);
    }
}

type Builder = BuildHasherDefault<DefaultHasher>;

#[derive(Debug, PartialEq, Eq)]
struct Observed {
    completed: bool,
    costs: Counts,
    peak: usize,
    live: usize,
}

fn replay<const ADAPTER: bool>(hash: bool, fail: Option<NonZeroUsize>) -> Observed {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 1 << 17,
        max_metadata_records: 64,
        max_alignment: 64,
    })
    .expect("model");
    let a = FaultInjectingAllocator::new(&model, fail);
    COUNTS.with(|s| s.set(Counts::default()));
    // Deliberate replacements. Inputs are identical, including the key at a refusal.
    let mut pairs = (0..384u32).map(|i| (i.wrapping_mul(7) % 193, i));
    let completed = if hash {
        if ADAPTER {
            HashMapDeserializeSeed::<Key, u32, _, _, Swiss>::with_hasher_in(Builder::default(), &a)
                .deserialize(MapDeserializer::<_, Error>::new(pairs))
                .is_ok()
        } else {
            let mut m = HashMap::<Key, u32, _, _, Swiss>::with_hasher_in(Builder::default(), &a);
            pairs.all(|(k, v)| m.try_insert(Key::read(k), v).is_ok())
        }
    } else if ADAPTER {
        BTreeMapDeserializeSeed::<Key, u32, _, BPlus>::new(&a)
            .deserialize(MapDeserializer::<_, Error>::new(pairs))
            .is_ok()
    } else {
        let mut m = BTreeMap::new_in(&a);
        pairs.all(|(k, v)| m.try_insert(Key::read(k), v).is_ok())
    };
    let stats = model.inspect_stats();
    Observed {
        completed,
        costs: COUNTS.with(Cell::get),
        peak: stats.peak_live_bytes().expect("exact peak"),
        live: stats.live_blocks().expect("known"),
    }
}

#[test]
fn seeded_decode_matches_the_resource_and_callback_trajectory_of_native_insert() {
    for hash in [false, true] {
        for fail in [
            None,
            NonZeroUsize::new(1),
            NonZeroUsize::new(2),
            NonZeroUsize::new(3),
        ] {
            let expected = replay::<false>(hash, fail);
            let actual = replay::<true>(hash, fail);
            assert_eq!(actual, expected);
            assert_eq!(actual.live, 0);
            assert_eq!(actual.costs.read, actual.costs.drops);
            assert_eq!(actual.completed, fail.is_none());
            eprintln!("hash={hash} fail={fail:?} {actual:?}");
        }
    }
}
