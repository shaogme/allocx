//! Worktree-only consumer acceptance: seeded table semantics across rebuilds.
use core::{
    borrow::Borrow,
    hash::{BuildHasher, Hash, Hasher},
    num::NonZeroUsize,
};

use allocx_hash::{HashMap, HashSet, InsertOutcome, SetInsertOutcome};
use allocx_hasher::{FoldBuild, Sip13Build, Sip24Build};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

const LABELS: [&str; 10] = [
    "", "a", "a\0", "a\0b", "alpha", "alpha/β", "rust", "Rust", "café", "部署",
];
const CHANGED: usize = 777;
const NEW_STAMP: usize = 979;
const ADDITIONAL: usize = 120;

#[derive(Clone, Debug)]
struct Key {
    label: String,
    stamp: usize,
}

impl Key {
    fn new(label: &str, stamp: usize) -> Self {
        Self {
            label: label.to_owned(),
            stamp,
        }
    }
}

impl Borrow<str> for Key {
    fn borrow(&self) -> &str {
        &self.label
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.label.hash(state);
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.label == other.label
    }
}

impl Eq for Key {}

type Gate<'a> = FaultInjectingAllocator<&'a ModelAllocator>;
type Map<'a, S> = HashMap<Key, usize, &'a Gate<'a>, S>;
type Set<'a, S> = HashSet<Key, &'a Gate<'a>, S>;

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 1 << 16,
        max_alignment: 64,
        max_metadata_records: 12,
    })
    .expect("bounded test allocator")
}

fn check_map<S: BuildHasher>(builder: &S, map: &Map<'_, S>) {
    assert_eq!(map.len(), LABELS.len());
    assert!(map.get("alpha/β/absent").is_none());
    for (stamp, label) in LABELS.into_iter().enumerate() {
        let stored = map.get_key_value(label).expect("borrowed key");
        let value = if stamp == 0 { CHANGED } else { stamp };
        assert_eq!((stored.0.stamp, *stored.1), (stamp, value));
        assert_eq!(map.get(label), Some(&value));
        assert_eq!(map.hasher().hash_one(stored.0), builder.hash_one(label));
    }
}

fn check_set<S: BuildHasher>(builder: &S, set: &Set<'_, S>) {
    assert_eq!(set.len(), LABELS.len());
    assert!(!set.contains("alpha/β/absent"));
    for (stamp, label) in LABELS.into_iter().enumerate() {
        let key = set.get(label).expect("borrowed key");
        assert_eq!(key.stamp, stamp);
        assert!(set.contains(label));
        assert_eq!(set.hasher().hash_one(key), builder.hash_one(label));
    }
}

fn map_rolls_back<S: BuildHasher + Clone>(builder: S, reject: usize, cloned: bool) {
    let model = model();
    let gate = FaultInjectingAllocator::new(&model, NonZeroUsize::new(reject));
    let mut map: Map<'_, S> = HashMap::with_hasher_in(builder.clone(), &gate);
    map.try_reserve(LABELS.len()).expect("initial buffer");
    for (stamp, label) in LABELS.into_iter().enumerate() {
        assert!(matches!(
            map.try_insert(Key::new(label, stamp), stamp),
            Ok(InsertOutcome::Inserted)
        ));
    }
    let outcome = map
        .try_insert(Key::new(LABELS[0], NEW_STAMP), CHANGED)
        .expect("replace equal key");
    let InsertOutcome::Replaced {
        unused_key,
        old_value,
    } = outcome
    else {
        panic!("expected replacement");
    };
    assert_eq!((unused_key.stamp, old_value), (NEW_STAMP, 0));
    let mut copy = map
        .try_clone_in(&gate)
        .expect("clone before injected refusal");
    // In this Swiss fixture the originals and clone each allocate one table.
    // Reject request 3 for new backing, or 4 for staging after backing succeeds.
    assert_eq!(gate.requests_seen(), 2);
    check_map(&builder, &map);
    check_map(&builder, &copy);
    let before = model.inspect_stats();
    let target = if cloned { &mut copy } else { &mut map };
    let capacity = target.capacity();
    assert!(target.try_reserve(ADDITIONAL).is_err(), "request {reject}");
    assert_eq!(gate.requests_seen(), reject);
    assert_eq!(target.capacity(), capacity);
    let after = model.inspect_stats();
    assert_eq!(after.live_blocks(), before.live_blocks());
    assert_eq!(after.live_requested_bytes(), before.live_requested_bytes());
    check_map(&builder, &map);
    check_map(&builder, &copy);
    let target = if cloned { &mut copy } else { &mut map };
    target
        .try_reserve(ADDITIONAL)
        .expect("one-shot refusal resolved");
    assert!(target.capacity() > capacity);
    check_map(&builder, &map);
    check_map(&builder, &copy);
    drop((map, copy));
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

fn set_rolls_back<S: BuildHasher + Clone>(builder: S, reject: usize, cloned: bool) {
    let model = model();
    let gate = FaultInjectingAllocator::new(&model, NonZeroUsize::new(reject));
    let mut set: Set<'_, S> = HashSet::with_hasher_in(builder.clone(), &gate);
    set.try_reserve(LABELS.len()).expect("initial buffer");
    for (stamp, label) in LABELS.into_iter().enumerate() {
        assert!(matches!(
            set.try_insert(Key::new(label, stamp)),
            Ok(SetInsertOutcome::Inserted)
        ));
    }
    let outcome = set
        .try_insert(Key::new(LABELS[0], NEW_STAMP))
        .expect("equivalent key");
    let SetInsertOutcome::AlreadyPresent(unused_key) = outcome else {
        panic!("expected original key to remain");
    };
    assert_eq!(unused_key.stamp, NEW_STAMP);
    let mut copy = set
        .try_clone_in(&gate)
        .expect("clone before injected refusal");
    assert_eq!(gate.requests_seen(), 2);
    check_set(&builder, &set);
    check_set(&builder, &copy);
    let before = model.inspect_stats();
    let target = if cloned { &mut copy } else { &mut set };
    let capacity = target.capacity();
    assert!(target.try_reserve(ADDITIONAL).is_err(), "request {reject}");
    assert_eq!(gate.requests_seen(), reject);
    assert_eq!(target.capacity(), capacity);
    let after = model.inspect_stats();
    assert_eq!(after.live_blocks(), before.live_blocks());
    assert_eq!(after.live_requested_bytes(), before.live_requested_bytes());
    check_set(&builder, &set);
    check_set(&builder, &copy);
    let target = if cloned { &mut copy } else { &mut set };
    target
        .try_reserve(ADDITIONAL)
        .expect("one-shot refusal resolved");
    assert!(target.capacity() > capacity);
    check_set(&builder, &set);
    check_set(&builder, &copy);
    drop((set, copy));
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn map_keeps_custom_and_borrowed_keys_across_backing_or_staging_refusal() {
    for (reject, cloned) in [(3, false), (4, true)] {
        map_rolls_back(FoldBuild::with_seed(5), reject, cloned);
        map_rolls_back(Sip13Build::with_key([23; 16]), reject, cloned);
    }
}

#[test]
fn set_keeps_custom_and_borrowed_keys_across_backing_or_staging_refusal() {
    for (reject, cloned) in [(3, false), (4, true)] {
        set_rolls_back(FoldBuild::with_seed(5), reject, cloned);
        set_rolls_back(Sip24Build::with_key([42; 16]), reject, cloned);
    }
}
