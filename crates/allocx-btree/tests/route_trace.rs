use core::{
    borrow::Borrow,
    cell::{Cell, RefCell},
    cmp::Ordering,
};

use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(miri)]
use allocx_bench::HostSystem;

use allocx_btree::BTreeMap;

#[cfg(not(miri))]
use allocx_testkit::{ModelAllocator, ModelConfig};

#[cfg(feature = "diagnostics")]
use allocx_btree::BPlusDiagnostics;

thread_local! {
    static PANIC_AT: Cell<Option<u32>> = const { Cell::new(None) };
    static TRACE: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[derive(Debug, Eq, PartialEq)]
struct Probe(u32);

impl Ord for Probe {
    fn cmp(&self, other: &Self) -> Ordering {
        TRACE.with_borrow_mut(|trace| trace.push(self.0));
        assert_ne!(
            PANIC_AT.get(),
            Some(self.0),
            "injected route comparison panic"
        );
        self.0.cmp(&other.0)
    }
}

impl PartialOrd for Probe {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Key(Probe);

impl Borrow<Probe> for Key {
    fn borrow(&self) -> &Probe {
        &self.0
    }
}

// Each split leaf has 32 even keys. In a 96- or 97-leaf tree the root's
// children have 31, 31 and (respectively) 31 or 32 separators.
fn expected_route(query: u32, last_leaf: u32) -> Vec<u32> {
    let mut route = vec![4096];
    let (base, mut high) = if query < 4096 {
        route.push(2048);
        if query < 2048 {
            route.push(64);
            if query < 64 {
                return route;
            }
            (0, 31)
        } else {
            (2048, 31)
        }
    } else {
        route.push(last_leaf);
        if query >= last_leaf {
            return route;
        }
        (4096, (last_leaf - 4096) / 64)
    };
    let mut low = 0;
    while low < high {
        let mid = (low + high) / 2;
        let separator = base + (mid + 1) * 64;
        route.push(separator);
        if separator <= query {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    route
}

// The final leaf has 33 entries. Replay its probes as well: a route prefix
// alone would not catch an extra comparison after the last separator.
fn expected_lookup(query: u32, last_leaf: u32) -> Vec<u32> {
    with_leaf(expected_route(query, last_leaf), query, last_leaf)
}

fn with_leaf(mut trace: Vec<u32>, query: u32, last_leaf: u32) -> Vec<u32> {
    let base = query.min(last_leaf) / 64 * 64;
    if base == 0 {
        trace.push(0);
        if query == 0 {
            return trace;
        }
    } else if base == last_leaf {
        trace.push(last_leaf + 64);
        if query >= last_leaf + 64 {
            return trace;
        }
    }
    let len = if base == last_leaf { 33 } else { 32 };
    let mut low = 0;
    for step in [32, 16, 8, 4, 2, 1] {
        if low + step > len {
            continue;
        }
        let value = base + 2 * (low + step - 1);
        trace.push(value);
        match value.cmp(&query) {
            Ordering::Equal => break,
            Ordering::Less => low += step,
            Ordering::Greater => {}
        }
    }
    trace
}

fn check_route(query: u32, last_leaf: u32, operation: impl FnOnce()) {
    TRACE.with_borrow_mut(Vec::clear);
    #[cfg(feature = "diagnostics")]
    BPlusDiagnostics::reset();
    operation();
    TRACE.with_borrow(|trace| {
        assert!(
            trace.starts_with(&expected_route(query, last_leaf)),
            "query={query}"
        );
        #[cfg(feature = "diagnostics")]
        assert_eq!(BPlusDiagnostics::snapshot().comparisons, trace.len());
    });
}

// Keep this test isolated: the comparison counter is process-wide.
#[test]
fn borrowed_lookups_and_removals_keep_the_upper_bound_route_after_splits() {
    // Keep the exact 32-child branch, and the deeper tree, under Miri.
    // Adjacent fanouts and every individual query remain native coverage.
    let root_counts: &[u32] = if cfg!(miri) { &[32] } else { &[31, 32, 33] };
    let leaf_counts: &[u32] = if cfg!(miri) { &[96] } else { &[96, 97] };
    for &count in root_counts {
        check_root(count);
    }
    for &leaf_count in leaf_counts {
        check_tree(leaf_count);
    }
}

fn trace_query(query: u32, max_key: u32) -> bool {
    !cfg!(miri)
        || query <= 2
        || query >= max_key - 2
        || query.abs_diff(64) <= 1
        || query.abs_diff(2048) <= 1
        || query.abs_diff(3072) <= 1
}

#[cfg(not(miri))]
type TraceDomain = ModelAllocator;
#[cfg(miri)]
type TraceDomain = HostSystem;

fn build_tree(leaf_count: u32) -> BTreeMap<Key, u32, TraceDomain> {
    let last_leaf = (leaf_count - 1) * 64;
    let max_key = last_leaf + 64;
    #[cfg(not(miri))]
    let allocator = ModelAllocator::new(ModelConfig {
        region_bytes: 256 * 1024,
        max_alignment: 64,
        max_metadata_records: 128,
    })
    .expect("test allocator");
    // Only comparison order matters here. Keep the real fanout without
    // interpreting a full reference-allocation scan at each split.
    #[cfg(miri)]
    let allocator = HostSystem;
    let mut map = BTreeMap::new_in(allocator);
    for i in 0..=max_key / 2 {
        map.try_insert(Key(Probe(2 * i)), i).expect("insert");
    }
    #[cfg(feature = "diagnostics")]
    assert_eq!(map.diagnostic_structure().leaf_count, leaf_count as usize);
    map
}

fn check_tree(leaf_count: u32) {
    let mut map = build_tree(leaf_count);
    let last_leaf = (leaf_count - 1) * 64;
    let max_key = last_leaf + 64;
    let check_get = |query| {
        let expected = (query % 2 == 0 && query <= max_key).then_some(query / 2);
        check_route(query, last_leaf, || {
            assert_eq!(map.get(&Probe(query)).copied(), expected)
        });
        TRACE.with_borrow(|trace| {
            assert_eq!(*trace, expected_lookup(query, last_leaf), "query={query}")
        });
    };
    for query in (0..=max_key + 2).filter(|&q| trace_query(q, max_key)) {
        check_get(query);
    }
    // Interleave scattered queries with both edge hotspots. Whether descent
    // is on either edge must be local to this lookup.
    let mut state = 0xc0ff_ee11_u32;
    for _ in 0..if cfg!(miri) { 8 } else { 1024 } {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        check_get(state % (max_key + 3));
        check_get(state % 128);
        check_get(max_key - state % 128);
    }

    for query in (1..max_key + 2)
        .step_by(2)
        .chain([max_key + 2])
        .filter(|&q| trace_query(q, max_key))
    {
        check_route(query, last_leaf, || {
            assert_eq!(map.remove(&Probe(query)), None)
        });
    }

    // Unwinding in each step of the specialized path must leave the tree intact.
    for separator in expected_route(3072, last_leaf).into_iter().skip(2) {
        PANIC_AT.set(Some(separator));
        let result = catch_unwind(AssertUnwindSafe(|| map.get(&Probe(3072))));
        PANIC_AT.set(None);
        assert!(result.is_err());
        assert_eq!(map.get(&Probe(3072)), Some(&1536));
    }

    // Equality with an interior separator must descend right for both operations.
    check_route(3072, last_leaf, || {
        assert_eq!(map.remove(&Probe(3072)), Some(1536))
    });
    assert_eq!(map.get(&Probe(3072)), None);
    assert_eq!(map.get(&Probe(3074)), Some(&1537));
}

// At height one the same 32-way interval can appear after peeling the
// first separator. The key equal to that separator must descend right.
fn check_root(count: u32) {
    let mut map = build_tree(count + 1);
    let last_leaf = count * 64;
    let max_key = last_leaf + 64;
    for query in (0..=max_key + 2).filter(|&q| trace_query(q, max_key)) {
        let prefix = root_trace(count, query, count == 32);
        assert!(prefix.len() <= 6);
        TRACE.with_borrow_mut(Vec::clear);
        #[cfg(feature = "diagnostics")]
        BPlusDiagnostics::reset();
        let expected = (query % 2 == 0 && query <= max_key).then_some(query / 2);
        assert_eq!(map.get(&Probe(query)).copied(), expected);
        TRACE.with_borrow(|trace| {
            assert_eq!(*trace, with_leaf(prefix, query, last_leaf), "query={query}");
            #[cfg(feature = "diagnostics")]
            assert_eq!(BPlusDiagnostics::snapshot().comparisons, trace.len());
        });
    }
    if count == 32 {
        // Keyed deletion still takes the balanced root path even on this shape.
        for query in (1..max_key + 2)
            .step_by(2)
            .filter(|&q| trace_query(q, max_key))
        {
            TRACE.with_borrow_mut(Vec::clear);
            assert_eq!(map.remove(&Probe(query)), None);
            TRACE.with_borrow(|trace| assert!(trace.starts_with(&root_trace(count, query, false))));
        }
        for separator in [64, 1088, 576, 320, 192, 128] {
            PANIC_AT.set(Some(separator));
            let result = catch_unwind(AssertUnwindSafe(|| map.get(&Probe(64))));
            PANIC_AT.set(None);
            assert!(result.is_err());
            assert_eq!(map.get(&Probe(64)), Some(&32));
        }
        // Public point APIs must agree on the key just inside the suffix.
        assert!(!map.contains_key(&Probe(63)));
        *map.get_mut(&Probe(64)).expect("first separator") += 1;
        assert_eq!(map.get_key_value(&Probe(64)), Some((&Key(Probe(64)), &33)));
    }
}

fn root_trace(count: u32, query: u32, peel_first: bool) -> Vec<u32> {
    let mut trace = Vec::new();
    let mut low = 0;
    let mut high = count;
    if peel_first {
        trace.push(64);
        if query < 64 {
            return trace;
        }
        low = 1;
    }
    while low < high {
        let mid = (low + high) / 2;
        let value = (mid + 1) * 64;
        trace.push(value);
        if value <= query {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    trace
}
