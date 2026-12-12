use std::{
    collections::BinaryHeap as StdHeap,
    hint::black_box,
    rc::Rc as StdRc,
    sync::{Arc as StdArc, Barrier},
    thread,
    time::Instant,
    vec::Vec,
};

use allocx::{
    arc::Arc as AllocxArc,
    binary_heap::BinaryHeap as AllocxHeap,
    core::{Release, TryClone},
    rc::Rc as AllocxRc,
};

use crate::{
    common::{Harness, ResizeSystemAllocator, SystemAllocator},
    statistics::Statistics,
};

const REFCOUNT_ITERATIONS: usize = 100_000;
const CONCURRENT_ITERATIONS: usize = 50_000;

pub(crate) struct Suite;

impl Suite {
    pub(crate) fn run_binary_heap(harness: &Harness) {
        let count = harness.cache_items();
        let ascending: Vec<u32> = (0..count as u32).collect();
        let mut reverse = ascending.clone();
        reverse.reverse();
        let random = shuffled(&ascending, harness.seed());
        for (label, values) in [
            ("ascending", &ascending),
            ("reverse", &reverse),
            ("random", &random),
        ] {
            harness.run_growth_pair(
                &format!("binary-heap/{label}/push/{count}"),
                || std_heap_push(values),
                || std_heap_push(values),
                || allocx_heap_push(values, SystemAllocator::new()),
            );
            harness.run_growth_pair(
                &format!("binary-heap/{label}/push/{count}/resize-override"),
                || std_heap_push(values),
                || std_heap_push(values),
                || allocx_heap_push(values, ResizeSystemAllocator::new()),
            );
            harness.run_pair(
                &format!("binary-heap/{label}/reserved-push/{count}"),
                || std_heap_push_reserved(values),
                || allocx_heap_push_reserved(values),
            );
            harness.run_pair(
                &format!("binary-heap/{label}/pop/{count}"),
                || std_heap_pop(values),
                || allocx_heap_pop(values),
            );
        }
    }

    pub(crate) fn run_rc(harness: &Harness) {
        let count = REFCOUNT_ITERATIONS;
        println!(
            "meta,clone_api,rc compares std::clone with allocx::try_clone; panic-api separately compares std::clone with allocx::Clone"
        );
        harness.run_pair(
            &format!("rc/construction-drop/{count}"),
            || std_rc_construct(count),
            || allocx_rc_construct(count),
        );
        harness.run_pair(
            &format!("rc/strong-clone-drop/{count}"),
            || std_rc_clone(count),
            || allocx_rc_clone(count),
        );
        #[cfg(feature = "panic-api")]
        harness.run_pair(
            &format!("rc/strong-clone-drop-std-clone-vs-allocx-clone/{count}"),
            || std_rc_clone(count),
            || allocx_rc_clone_api(count),
        );
        harness.run_pair(
            &format!("rc/weak-downgrade-drop/{count}"),
            || std_rc_downgrade(count),
            || allocx_rc_downgrade(count),
        );
        harness.run_pair(
            &format!("rc/weak-clone-drop/{count}"),
            || std_rc_weak_clone(count),
            || allocx_rc_weak_clone(count),
        );
        harness.run_pair(
            &format!("rc/weak-upgrade-drop/{count}"),
            || std_rc_upgrade(count),
            || allocx_rc_upgrade(count),
        );
    }

    pub(crate) fn run_arc(harness: &Harness) {
        let count = REFCOUNT_ITERATIONS;
        println!(
            "meta,clone_api,arc compares std::clone with allocx::try_clone; panic-api separately compares std::clone with allocx::Clone"
        );
        harness.run_pair(
            &format!("arc/construction-drop/{count}"),
            || std_arc_construct(count),
            || allocx_arc_construct(count),
        );
        harness.run_pair(
            &format!("arc/strong-clone-drop-std-clone-vs-try-clone/{count}"),
            || std_arc_clone(count),
            || allocx_arc_try_clone(count),
        );
        harness.run_pair(
            &format!("arc/weak-downgrade-drop/{count}"),
            || std_arc_downgrade(count),
            || allocx_arc_downgrade(count),
        );
        harness.run_pair(
            &format!("arc/weak-clone-drop/{count}"),
            || std_arc_weak_clone(count),
            || allocx_arc_weak_clone(count),
        );
        harness.run_pair(
            &format!("arc/weak-upgrade-drop/{count}"),
            || std_arc_upgrade(count),
            || allocx_arc_upgrade(count),
        );
        #[cfg(feature = "panic-api")]
        harness.run_pair(
            &format!("arc/strong-clone-drop-std-clone-vs-allocx-clone/{count}"),
            || std_arc_clone(count),
            || allocx_arc_clone(count),
        );
        let workers = thread::available_parallelism()
            .map(|count| count.get().clamp(2, 8))
            .unwrap_or(4);
        println!(
            "meta,arc_workers,{workers}; steady-state workers synchronize on a barrier after creation"
        );
        harness.run_pair(
            &format!(
                "arc/concurrent-steady-state/{workers}-workers/{CONCURRENT_ITERATIONS}-ops-each"
            ),
            || std_arc_concurrent(workers, CONCURRENT_ITERATIONS, false),
            || allocx_arc_concurrent(workers, CONCURRENT_ITERATIONS, false),
        );
        harness.run_pair(
            &format!(
                "arc/concurrent-end-to-end/{workers}-workers/{CONCURRENT_ITERATIONS}-ops-each"
            ),
            || std_arc_concurrent(workers, CONCURRENT_ITERATIONS, true),
            || allocx_arc_concurrent(workers, CONCURRENT_ITERATIONS, true),
        );
    }
}

fn std_heap_push(values: &[u32]) -> u128 {
    let mut heap = StdHeap::new();
    let start = Instant::now();
    for value in values {
        heap.push(*value);
    }
    black_box(&heap);
    start.elapsed().as_nanos()
}

fn allocx_heap_push<A: Release>(values: &[u32], allocator: A) -> u128 {
    let mut heap = AllocxHeap::new_in(allocator);
    let start = Instant::now();
    for value in values {
        heap.try_push(*value).expect("BinaryHeap push");
    }
    black_box(&heap);
    start.elapsed().as_nanos()
}

fn std_heap_push_reserved(values: &[u32]) -> u128 {
    let mut heap = StdHeap::with_capacity(values.len());
    let start = Instant::now();
    for value in values {
        heap.push(*value);
    }
    black_box(&heap);
    start.elapsed().as_nanos()
}

fn allocx_heap_push_reserved(values: &[u32]) -> u128 {
    let mut heap = AllocxHeap::try_with_capacity_in(values.len(), SystemAllocator::new())
        .expect("BinaryHeap reserve");
    let start = Instant::now();
    for value in values {
        heap.try_push(*value).expect("BinaryHeap reserved push");
    }
    black_box(&heap);
    start.elapsed().as_nanos()
}

fn std_heap_pop(values: &[u32]) -> u128 {
    let mut heap = StdHeap::new();
    for value in values {
        heap.push(*value);
    }
    let start = Instant::now();
    while let Some(value) = heap.pop() {
        black_box(value);
    }
    start.elapsed().as_nanos()
}

fn allocx_heap_pop(values: &[u32]) -> u128 {
    let mut heap = AllocxHeap::new_in(SystemAllocator::new());
    for value in values {
        heap.try_push(*value).expect("BinaryHeap pop setup");
    }
    let start = Instant::now();
    while let Some(value) = heap.pop() {
        black_box(value);
    }
    start.elapsed().as_nanos()
}

fn std_rc_construct(count: usize) -> u128 {
    let start = Instant::now();
    for value in 0..count {
        black_box(StdRc::new(value));
    }
    start.elapsed().as_nanos()
}

fn allocx_rc_construct(count: usize) -> u128 {
    let start = Instant::now();
    for value in 0..count {
        black_box(AllocxRc::try_new_in(value, SystemAllocator::new()).expect("Rc construction"));
    }
    start.elapsed().as_nanos()
}

fn std_rc_clone(count: usize) -> u128 {
    let owner = StdRc::new(17_u64);
    let start = Instant::now();
    for _ in 0..count {
        let clone = StdRc::clone(&owner);
        black_box(&clone);
        drop(clone);
    }
    start.elapsed().as_nanos()
}

fn allocx_rc_clone(count: usize) -> u128 {
    let owner = AllocxRc::try_new_in(17_u64, SystemAllocator::new()).expect("Rc owner");
    let start = Instant::now();
    for _ in 0..count {
        let clone = TryClone::try_clone(&owner).expect("Rc strong clone");
        black_box(&clone);
        drop(clone);
    }
    start.elapsed().as_nanos()
}

#[cfg(feature = "panic-api")]
fn allocx_rc_clone_api(count: usize) -> u128 {
    let owner = AllocxRc::try_new_in(17_u64, SystemAllocator::new()).expect("Rc owner");
    let start = Instant::now();
    for _ in 0..count {
        let clone = owner.clone();
        black_box(&clone);
        drop(clone);
    }
    start.elapsed().as_nanos()
}

fn std_rc_downgrade(count: usize) -> u128 {
    let owner = StdRc::new(17_u64);
    let start = Instant::now();
    for _ in 0..count {
        black_box(StdRc::downgrade(&owner));
    }
    start.elapsed().as_nanos()
}

fn allocx_rc_downgrade(count: usize) -> u128 {
    let owner = AllocxRc::try_new_in(17_u64, SystemAllocator::new()).expect("Rc owner");
    let start = Instant::now();
    for _ in 0..count {
        black_box(owner.try_downgrade().expect("Rc weak downgrade"));
    }
    start.elapsed().as_nanos()
}

fn std_rc_weak_clone(count: usize) -> u128 {
    let owner = StdRc::new(17_u64);
    let weak = StdRc::downgrade(&owner);
    let start = Instant::now();
    for _ in 0..count {
        black_box(weak.clone());
    }
    start.elapsed().as_nanos()
}

fn allocx_rc_weak_clone(count: usize) -> u128 {
    let owner = AllocxRc::try_new_in(17_u64, SystemAllocator::new()).expect("Rc owner");
    let weak = owner.try_downgrade().expect("Rc weak setup");
    let start = Instant::now();
    for _ in 0..count {
        black_box(TryClone::try_clone(&weak).expect("Rc weak clone"));
    }
    start.elapsed().as_nanos()
}

fn std_rc_upgrade(count: usize) -> u128 {
    let owner = StdRc::new(17_u64);
    let weak = StdRc::downgrade(&owner);
    let start = Instant::now();
    for _ in 0..count {
        black_box(weak.upgrade());
    }
    start.elapsed().as_nanos()
}

fn allocx_rc_upgrade(count: usize) -> u128 {
    let owner = AllocxRc::try_new_in(17_u64, SystemAllocator::new()).expect("Rc owner");
    let weak = owner.try_downgrade().expect("Rc weak setup");
    let start = Instant::now();
    for _ in 0..count {
        black_box(weak.try_upgrade().expect("Rc weak upgrade"));
    }
    start.elapsed().as_nanos()
}

fn std_arc_construct(count: usize) -> u128 {
    let start = Instant::now();
    for value in 0..count {
        black_box(StdArc::new(value));
    }
    start.elapsed().as_nanos()
}

fn allocx_arc_construct(count: usize) -> u128 {
    let start = Instant::now();
    for value in 0..count {
        black_box(AllocxArc::try_new_in(value, SystemAllocator::new()).expect("Arc construction"));
    }
    start.elapsed().as_nanos()
}

fn std_arc_clone(count: usize) -> u128 {
    let owner = StdArc::new(17_u64);
    let start = Instant::now();
    for _ in 0..count {
        let clone = StdArc::clone(&owner);
        black_box(&clone);
        drop(clone);
    }
    start.elapsed().as_nanos()
}

fn allocx_arc_try_clone(count: usize) -> u128 {
    let owner = AllocxArc::try_new_in(17_u64, SystemAllocator::new()).expect("Arc owner");
    let start = Instant::now();
    for _ in 0..count {
        let clone = TryClone::try_clone(&owner).expect("Arc strong clone");
        black_box(&clone);
        drop(clone);
    }
    start.elapsed().as_nanos()
}

#[cfg(feature = "panic-api")]
fn allocx_arc_clone(count: usize) -> u128 {
    let owner = AllocxArc::try_new_in(17_u64, SystemAllocator::new()).expect("Arc owner");
    let start = Instant::now();
    for _ in 0..count {
        let clone = owner.clone();
        black_box(&clone);
        drop(clone);
    }
    start.elapsed().as_nanos()
}

fn std_arc_downgrade(count: usize) -> u128 {
    let owner = StdArc::new(17_u64);
    let start = Instant::now();
    for _ in 0..count {
        black_box(StdArc::downgrade(&owner));
    }
    start.elapsed().as_nanos()
}

fn allocx_arc_downgrade(count: usize) -> u128 {
    let owner = AllocxArc::try_new_in(17_u64, SystemAllocator::new()).expect("Arc owner");
    let start = Instant::now();
    for _ in 0..count {
        black_box(owner.try_downgrade().expect("Arc weak downgrade"));
    }
    start.elapsed().as_nanos()
}

fn std_arc_weak_clone(count: usize) -> u128 {
    let owner = StdArc::new(17_u64);
    let weak = StdArc::downgrade(&owner);
    let start = Instant::now();
    for _ in 0..count {
        black_box(weak.clone());
    }
    start.elapsed().as_nanos()
}

fn allocx_arc_weak_clone(count: usize) -> u128 {
    let owner = AllocxArc::try_new_in(17_u64, SystemAllocator::new()).expect("Arc owner");
    let weak = owner.try_downgrade().expect("Arc weak setup");
    let start = Instant::now();
    for _ in 0..count {
        black_box(TryClone::try_clone(&weak).expect("Arc weak clone"));
    }
    start.elapsed().as_nanos()
}

fn std_arc_upgrade(count: usize) -> u128 {
    let owner = StdArc::new(17_u64);
    let weak = StdArc::downgrade(&owner);
    let start = Instant::now();
    for _ in 0..count {
        black_box(weak.upgrade());
    }
    start.elapsed().as_nanos()
}

fn allocx_arc_upgrade(count: usize) -> u128 {
    let owner = AllocxArc::try_new_in(17_u64, SystemAllocator::new()).expect("Arc owner");
    let weak = owner.try_downgrade().expect("Arc weak setup");
    let start = Instant::now();
    for _ in 0..count {
        black_box(weak.try_upgrade().expect("Arc weak upgrade"));
    }
    start.elapsed().as_nanos()
}

fn std_arc_concurrent(workers: usize, iterations: usize, end_to_end: bool) -> u128 {
    let owner = StdArc::new(17_u64);
    let end_to_end_start = end_to_end.then(Instant::now);
    let steady_state_ns = thread::scope(|scope| {
        let start_barrier = StdArc::new(Barrier::new(workers + 1));
        let finish_barrier = StdArc::new(Barrier::new(workers + 1));
        for _ in 0..workers {
            let worker_owner = StdArc::clone(&owner);
            let worker_start = StdArc::clone(&start_barrier);
            let worker_finish = StdArc::clone(&finish_barrier);
            scope.spawn(move || {
                worker_start.wait();
                for _ in 0..iterations {
                    let clone = StdArc::clone(&worker_owner);
                    black_box(&clone);
                    drop(clone);
                }
                worker_finish.wait();
            });
        }
        let steady_state_start = Instant::now();
        start_barrier.wait();
        finish_barrier.wait();
        steady_state_start.elapsed().as_nanos()
    });
    end_to_end_start
        .map(|start| start.elapsed().as_nanos())
        .unwrap_or(steady_state_ns)
}

fn allocx_arc_concurrent(workers: usize, iterations: usize, end_to_end: bool) -> u128 {
    let owner = AllocxArc::try_new_in(17_u64, SystemAllocator::new()).expect("Arc owner");
    let end_to_end_start = end_to_end.then(Instant::now);
    let steady_state_ns = thread::scope(|scope| {
        let start_barrier = StdArc::new(Barrier::new(workers + 1));
        let finish_barrier = StdArc::new(Barrier::new(workers + 1));
        for _ in 0..workers {
            let worker_owner = TryClone::try_clone(&owner).expect("Arc worker owner");
            let worker_start = StdArc::clone(&start_barrier);
            let worker_finish = StdArc::clone(&finish_barrier);
            scope.spawn(move || {
                worker_start.wait();
                for _ in 0..iterations {
                    let clone = TryClone::try_clone(&worker_owner).expect("Arc concurrent clone");
                    black_box(&clone);
                    drop(clone);
                }
                worker_finish.wait();
            });
        }
        let steady_state_start = Instant::now();
        start_barrier.wait();
        finish_barrier.wait();
        steady_state_start.elapsed().as_nanos()
    });
    end_to_end_start
        .map(|start| start.elapsed().as_nanos())
        .unwrap_or(steady_state_ns)
}

fn shuffled(values: &[u32], seed: u64) -> Vec<u32> {
    let mut result = values.to_vec();
    let mut state = seed;
    for index in (1..result.len()).rev() {
        let other = Statistics::next_random(&mut state) as usize % (index + 1);
        result.swap(index, other);
    }
    result
}
