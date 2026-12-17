//! Independently observe construction, without instrumenting benchmark clocks.
#![cfg(feature = "panic-api")]

use std::{
    cell::Cell,
    hash::{BuildHasherDefault, DefaultHasher, Hash, Hasher},
    ptr::NonNull,
};

use allocx_core::{AllocError, AllocRequest, Allocate, Release};
use allocx_hash::{HashMap, HashSet};
use allocx_testkit::{ModelAllocator, ModelConfig, TraceEvent, TracingAllocator};

type Build = BuildHasherDefault<DefaultHasher>;
thread_local! {
    static HASHES: Cell<usize> = const { Cell::new(0) };
    static EQUALS: Cell<usize> = const { Cell::new(0) };
}

struct Domain(TracingAllocator<ModelAllocator>);

#[derive(Debug, Eq)]
struct Key(u64);

type Map = HashMap<Key, u64, Domain, Build>;
type Set = HashSet<Key, Domain, Build>;

#[derive(Debug, Eq, PartialEq)]
struct Cost {
    allocations: Vec<usize>,
    peak: usize,
    retained: usize,
    hashes: usize,
    comparisons: usize,
}

#[derive(Clone, Copy, Debug)]
enum Path {
    Collect,
    Natural,
    Reserved,
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, h: &mut H) {
        HASHES.set(HASHES.get() + 1);
        self.0.hash(h);
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        EQUALS.set(EQUALS.get() + 1);
        self.0 == other.0
    }
}

impl Default for Domain {
    fn default() -> Self {
        let model = ModelAllocator::new(ModelConfig {
            region_bytes: if cfg!(miri) { 8192 } else { 1 << 19 },
            max_alignment: 4096,
            max_metadata_records: 12,
        })
        .expect("domain");
        Self(TracingAllocator::new(model, 64).expect("trace"))
    }
}

// SAFETY: The underlying model owns all blocks and checks each request.
unsafe impl Allocate for Domain {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.0.try_allocate(request)
    }
}

// SAFETY: Every release is forwarded to the instance that issued the block.
unsafe impl Release for Domain {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: Caller supplies this domain's live block and exact request.
        unsafe { self.0.release(ptr, request) }
    }
}

impl Drop for Domain {
    fn drop(&mut self) {
        assert_eq!(self.cost().retained, 0);
    }
}

impl Domain {
    fn cost(&self) -> Cost {
        let events = self.0.try_snapshot().expect("snapshot");
        assert!(!events.overflowed);
        let mut allocations = Vec::new();
        let mut retained = 0;
        let mut peak = 0;
        for event in events.events {
            match event {
                TraceEvent::Allocate {
                    request,
                    result: Ok(()),
                    ..
                } => {
                    let bytes = request.layout().size();
                    allocations.push(bytes);
                    retained += bytes;
                    peak = peak.max(retained);
                }
                TraceEvent::Release { request, .. } => retained -= request.layout().size(),
                _ => panic!("unexpected allocation event"),
            }
        }
        Cost {
            allocations,
            peak,
            retained,
            hashes: HASHES.get(),
            comparisons: EQUALS.get(),
        }
    }
}

fn observe(n: usize, distinct: usize, set: bool, path: Path) -> Cost {
    HASHES.set(0);
    EQUALS.set(0);
    let mut keys = (0..n).map(|i| Key((i % distinct) as u64));
    if set {
        let table: Set = match path {
            Path::Collect => keys.collect(),
            Path::Natural | Path::Reserved => {
                let mut table = Set::with_hasher_in(Build::default(), Domain::default());
                if matches!(path, Path::Reserved) {
                    table.try_reserve(n).expect("reserve");
                }
                table.try_extend(&mut keys).expect("set");
                table
            }
        };
        assert_eq!(table.len(), distinct.min(n));
        table.allocator().cost()
    } else {
        let mut pairs = keys.enumerate().map(|(i, k)| (k, i as u64));
        let table: Map = match path {
            Path::Collect => pairs.collect(),
            Path::Natural | Path::Reserved => {
                let mut table = Map::with_hasher_in(Build::default(), Domain::default());
                if matches!(path, Path::Reserved) {
                    table.try_reserve(n).expect("reserve");
                }
                table.try_extend(&mut pairs).expect("map");
                table
            }
        };
        assert_eq!(table.len(), distinct.min(n));
        let cost = table.allocator().cost();
        if n != 0 {
            assert_eq!(
                table.get(&Key(((n - 1) % distinct) as u64)),
                Some(&((n - 1) as u64))
            );
        }
        cost
    }
}

#[test]
fn construction_costs_at_growth_boundaries() {
    for n in [
        0, 1, 13, 14, 15, 27, 28, 29, 111, 112, 113, 123, 124, 223, 224, 225, 256, 3583, 3584,
        3585, 4096,
    ] {
        if cfg!(miri) && !matches!(n, 0 | 15) {
            continue;
        }
        for distinct in [n.max(1), 1, (n / 16).max(1), 15] {
            for set in [false, true] {
                let actual = observe(n, distinct, set, Path::Collect);
                let natural = observe(n, distinct, set, Path::Natural);
                let reserved = observe(n, distinct, set, Path::Reserved);
                assert_eq!(actual, natural);
                assert_eq!(reserved.hashes, n);
                assert_eq!(reserved.allocations.len(), usize::from(n != 0));
                if n == 4096 {
                    println!("set={set} distinct={distinct}: {actual:?} vs reserved {reserved:?}");
                }
            }
        }
    }
}
