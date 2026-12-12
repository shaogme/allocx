use core::cmp::Ordering;
use std::{
    collections::{BinaryHeap as StdHeap, LinkedList as StdList, VecDeque as StdDeque},
    hint::black_box,
    mem::size_of,
    string::String as StdString,
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
};

use allocx::{
    binary_heap::BinaryHeap as AllocxHeap,
    core::Release,
    deque::{LinkedList as AllocxList, VecDeque as AllocxDeque},
    string::String as AllocxString,
    vec::Vec as AllocxVec,
};

use crate::{
    allocator_profile::AllocatorProfile,
    common::{Harness, ReallocMode, ResizeSystemAllocator, SystemAllocator},
    statistics::Statistics,
    tree_profile::Suite as TreeProfileSuite,
};

static COMPARISONS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug)]
struct ProfileKey(u32);

struct GrowthTrace {
    capacities: [usize; 64],
    capacity_count: usize,
    range_count_estimate: usize,
    moved_bytes_estimate: usize,
}

struct HeapMetrics {
    push_comparisons: usize,
    pop_comparisons: usize,
}

pub(crate) struct Suite;

impl Suite {
    pub(crate) fn run(harness: &Harness) {
        Self::run_growth(harness);
        Self::run_heap(harness);
        Self::run_linked_list(harness);
        TreeProfileSuite::run(harness);
        AllocatorProfile::run(harness);
    }

    fn run_growth(harness: &Harness) {
        let count = harness.cache_items();
        let ascending: Vec<u32> = (0..count as u32).collect();
        let mut reverse = ascending.clone();
        reverse.reverse();
        let random = shuffled(&ascending, harness.seed());
        for (name, mode) in [
            ("native-realloc", ReallocMode::Native),
            (
                "allocate-move-release-shim",
                ReallocMode::AllocateMoveRelease,
            ),
        ] {
            let workload = format!("profile/vec/{name}");
            Self::print_growth(harness, &workload, || trace_std_vec(count, mode));
            let workload = format!("profile/string/{name}");
            Self::print_growth(harness, &workload, || trace_std_string(count, mode));
            let workload = format!("profile/vec-deque/{name}");
            Self::print_growth(harness, &workload, || trace_std_deque(count, mode));
            for (order, values) in [
                ("ascending", &ascending),
                ("reverse", &reverse),
                ("random", &random),
            ] {
                let workload = format!("profile/binary-heap/{order}/{name}");
                Self::print_growth(harness, &workload, || trace_std_heap_push(values, mode));
            }
        }
        Self::print_growth(harness, "profile/vec/allocx-release-default-helper", || {
            trace_allocx_vec(count, SystemAllocator::new())
        });
        Self::print_growth(
            harness,
            "profile/string/allocx-release-default-helper",
            || trace_allocx_string(count, SystemAllocator::new()),
        );
        Self::print_growth(
            harness,
            "profile/vec-deque/allocx-release-default-helper",
            || trace_allocx_deque(count, SystemAllocator::new()),
        );
        for (order, values) in [
            ("ascending", &ascending),
            ("reverse", &reverse),
            ("random", &random),
        ] {
            let workload = format!("profile/binary-heap/{order}/allocx-release-default-helper");
            Self::print_growth(harness, &workload, || {
                trace_allocx_heap_push(values, SystemAllocator::new())
            });
        }
        Self::print_growth(harness, "profile/vec/allocx-resize-override", || {
            trace_allocx_vec(count, ResizeSystemAllocator::new())
        });
        Self::print_growth(harness, "profile/string/allocx-resize-override", || {
            trace_allocx_string(count, ResizeSystemAllocator::new())
        });
        Self::print_growth(harness, "profile/vec-deque/allocx-resize-override", || {
            trace_allocx_deque(count, ResizeSystemAllocator::new())
        });
        for (order, values) in [
            ("ascending", &ascending),
            ("reverse", &reverse),
            ("random", &random),
        ] {
            let workload = format!("profile/binary-heap/{order}/allocx-resize-override");
            Self::print_growth(harness, &workload, || {
                trace_allocx_heap_push(values, ResizeSystemAllocator::new())
            });
        }
        for (name, mode) in [
            ("native-realloc", ReallocMode::Native),
            (
                "allocate-move-release-shim",
                ReallocMode::AllocateMoveRelease,
            ),
        ] {
            let workload = format!("profile/vec-deque-wrapped-growth/{name}");
            Self::print_growth(harness, &workload, || trace_wrapped_std_deque(mode));
        }
        Self::print_growth(
            harness,
            "profile/vec-deque-wrapped-growth/allocx-release-default-helper",
            || trace_wrapped_allocx_deque(SystemAllocator::new()),
        );
        Self::print_growth(
            harness,
            "profile/vec-deque-wrapped-growth/allocx-override-helper-fallback",
            || trace_wrapped_allocx_deque(ResizeSystemAllocator::new()),
        );
    }

    fn print_growth<F>(harness: &Harness, name: &str, operation: F)
    where
        F: FnMut() -> GrowthTrace,
    {
        let (trace, stats) = harness.profile(name, operation);
        println!(
            "profile-growth,{name},capacities={:?},range_count_estimate={},moved_bytes_estimate={},{}",
            trace.capacities(),
            trace.range_count_estimate,
            trace.moved_bytes_estimate,
            stats.describe()
        );
    }

    fn run_heap(harness: &Harness) {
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
            Self::profile_std_heap(harness, label, values);
            Self::profile_allocx_heap(harness, label, values);
        }
    }

    fn profile_std_heap(harness: &Harness, label: &str, values: &[u32]) {
        let name = format!("profile/binary-heap/{label}/std");
        let (metrics, _) = harness.profile(&name, || {
            let mut heap = StdHeap::new();
            reset_comparisons();
            for value in values {
                heap.push(ProfileKey(*value));
            }
            let push_comparisons = comparison_count();
            reset_comparisons();
            while let Some(value) = heap.pop() {
                black_box(value);
            }
            HeapMetrics {
                push_comparisons,
                pop_comparisons: comparison_count(),
            }
        });
        print_heap_metrics(&name, &metrics);
    }

    fn profile_allocx_heap(harness: &Harness, label: &str, values: &[u32]) {
        let name = format!("profile/binary-heap/{label}/allocx");
        let (metrics, _) = harness.profile(&name, || {
            let mut heap = AllocxHeap::new_in(SystemAllocator::new());
            reset_comparisons();
            for value in values {
                heap.try_push(ProfileKey(*value))
                    .expect("profile heap push");
            }
            let push_comparisons = comparison_count();
            reset_comparisons();
            while let Some(value) = heap.pop() {
                black_box(value);
            }
            HeapMetrics {
                push_comparisons,
                pop_comparisons: comparison_count(),
            }
        });
        print_heap_metrics(&name, &metrics);
    }

    fn run_linked_list(harness: &Harness) {
        let count = harness.cache_items();
        let (_, std_stats) = harness.profile("profile/linked-list/std", || {
            let mut list = StdList::new();
            for value in 0..count as u64 {
                list.push_back(value);
            }
            black_box(list.len());
        });
        let std_calls = std_stats.calls();
        let std_bytes = std_stats.requested_bytes();
        println!(
            "profile-node-occupancy,linked-list,std,nodes={std_calls},requested_bytes={std_bytes},bytes_per_node={}",
            std_bytes / count.max(1)
        );
        let (_, allocx_stats) = harness.profile("profile/linked-list/allocx", || {
            let mut list = AllocxList::new_in(SystemAllocator::new());
            for value in 0..count as u64 {
                list.try_push_back(value).expect("profile list push");
            }
            black_box(list.len());
        });
        let allocx_calls = allocx_stats.calls();
        let allocx_bytes = allocx_stats.requested_bytes();
        let container_bytes = size_of::<AllocxList<u64, SystemAllocator>>();
        println!(
            "profile-node-occupancy,linked-list,allocx,nodes={allocx_calls},requested_bytes={allocx_bytes},bytes_per_node={},container_bytes={container_bytes}",
            allocx_bytes / count.max(1),
        );
    }
}

impl PartialEq for ProfileKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for ProfileKey {}

impl PartialOrd for ProfileKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ProfileKey {
    fn cmp(&self, other: &Self) -> Ordering {
        COMPARISONS.fetch_add(1, AtomicOrdering::Relaxed);
        self.0.cmp(&other.0)
    }
}

fn trace_std_vec(count: usize, mode: ReallocMode) -> GrowthTrace {
    Harness::set_mode(mode);
    let mut values = Vec::new();
    let mut trace = GrowthTrace::new();
    for value in 0..count as u32 {
        let old_capacity = values.capacity();
        let old_len = values.len();
        let old_pointer = values.as_ptr();
        values.push(value);
        if values.capacity() != old_capacity {
            trace.push_capacity(values.capacity(), usize::from(old_capacity > 0));
            if values.as_ptr() != old_pointer {
                trace.moved_bytes_estimate += old_len * size_of::<u32>();
            }
        }
    }
    black_box(values.len());
    trace
}

fn trace_allocx_vec<A: Release>(count: usize, allocator: A) -> GrowthTrace {
    let mut values = AllocxVec::new_in(allocator);
    let mut trace = GrowthTrace::new();
    for value in 0..count as u32 {
        let old_capacity = values.capacity();
        let old_len = values.len();
        let old_pointer = values.as_slice().as_ptr();
        values.try_push(value).expect("profile Vec growth");
        if values.capacity() != old_capacity {
            trace.push_capacity(values.capacity(), usize::from(old_capacity > 0));
            if values.as_slice().as_ptr() != old_pointer {
                trace.moved_bytes_estimate += old_len * size_of::<u32>();
            }
        }
    }
    black_box(values.len());
    trace
}

fn trace_std_string(count: usize, mode: ReallocMode) -> GrowthTrace {
    Harness::set_mode(mode);
    let mut value = StdString::new();
    let mut trace = GrowthTrace::new();
    while value.len() < count {
        let old_capacity = value.capacity();
        let old_len = value.len();
        let old_pointer = value.as_ptr();
        value.push_str("abcdefghijklmnop");
        if value.capacity() != old_capacity {
            trace.push_capacity(value.capacity(), usize::from(old_capacity > 0));
            if value.as_ptr() != old_pointer {
                trace.moved_bytes_estimate += old_len;
            }
        }
    }
    black_box(value.len());
    trace
}

fn trace_allocx_string<A: Release>(count: usize, allocator: A) -> GrowthTrace {
    let mut value = AllocxString::new_in(allocator);
    let mut trace = GrowthTrace::new();
    while value.len() < count {
        let old_capacity = value.capacity();
        let old_len = value.len();
        let old_pointer = value.as_str().as_ptr();
        value
            .try_push_str("abcdefghijklmnop")
            .expect("profile String growth");
        if value.capacity() != old_capacity {
            trace.push_capacity(value.capacity(), usize::from(old_capacity > 0));
            if value.as_str().as_ptr() != old_pointer {
                trace.moved_bytes_estimate += old_len;
            }
        }
    }
    black_box(value.len());
    trace
}

fn trace_std_deque(count: usize, mode: ReallocMode) -> GrowthTrace {
    Harness::set_mode(mode);
    let mut deque = StdDeque::new();
    let mut trace = GrowthTrace::new();
    for value in 0..count as u32 {
        let old_capacity = deque.capacity();
        let old_len = deque.len();
        let old_pointer = deque.as_slices().0.as_ptr();
        let range_count = if old_capacity == 0 {
            0
        } else if deque.as_slices().1.is_empty() {
            1
        } else {
            2
        };
        deque.push_back(value);
        if deque.capacity() != old_capacity {
            trace.push_capacity(deque.capacity(), range_count);
            if deque.len() > 1 && deque.as_slices().0.as_ptr() != old_pointer {
                trace.moved_bytes_estimate += old_len * size_of::<u32>();
            }
        }
    }
    black_box(deque.len());
    trace
}

fn trace_allocx_deque<A: Release>(count: usize, allocator: A) -> GrowthTrace {
    let mut deque = AllocxDeque::new_in(allocator);
    let mut trace = GrowthTrace::new();
    for value in 0..count as u32 {
        let old_capacity = deque.capacity();
        let old_len = deque.len();
        let old_pointer = deque.get(0).map(|item| item as *const u32);
        deque.try_push_back(value).expect("profile VecDeque growth");
        if deque.capacity() != old_capacity {
            trace.push_capacity(deque.capacity(), usize::from(old_len > 0));
            let new_pointer = deque.get(0).map(|item| item as *const u32);
            if old_len > 0 && new_pointer != old_pointer {
                trace.moved_bytes_estimate += old_len * size_of::<u32>();
            }
        }
    }
    black_box(deque.len());
    trace
}

fn trace_std_heap_push(values: &[u32], mode: ReallocMode) -> GrowthTrace {
    Harness::set_mode(mode);
    let mut heap = StdHeap::new();
    let mut trace = GrowthTrace::new();
    for value in values {
        let old_capacity = heap.capacity();
        let old_len = heap.len();
        let old_pointer = heap.as_slice().as_ptr();
        heap.push(*value);
        if heap.capacity() != old_capacity {
            trace.push_capacity(heap.capacity(), usize::from(old_capacity > 0));
            if heap.as_slice().as_ptr() != old_pointer {
                trace.moved_bytes_estimate += old_len * size_of::<u32>();
            }
        }
    }
    black_box(heap.len());
    trace
}

fn trace_allocx_heap_push<A: Release>(values: &[u32], allocator: A) -> GrowthTrace {
    let mut heap = AllocxHeap::new_in(allocator);
    let mut trace = GrowthTrace::new();
    for value in values {
        let old_capacity = heap.capacity();
        let old_len = heap.len();
        let old_pointer = heap.iter().as_slice().as_ptr();
        heap.try_push(*value).expect("profile BinaryHeap growth");
        if heap.capacity() != old_capacity {
            trace.push_capacity(heap.capacity(), usize::from(old_capacity > 0));
            if heap.iter().as_slice().as_ptr() != old_pointer {
                trace.moved_bytes_estimate += old_len * size_of::<u32>();
            }
        }
    }
    black_box(heap.len());
    trace
}

fn trace_wrapped_std_deque(mode: ReallocMode) -> GrowthTrace {
    Harness::set_mode(mode);
    let mut deque = StdDeque::with_capacity(256);
    let capacity = deque.capacity();
    let mut trace = GrowthTrace::new();
    trace.push_capacity(capacity, 0);
    for value in 0..capacity as u32 {
        deque.push_back(value);
    }
    for _ in 0..capacity / 2 {
        black_box(deque.pop_front());
    }
    for value in 0..capacity / 2 {
        deque.push_back(value as u32);
    }
    let old_pointer = deque.as_slices().0.as_ptr();
    let old_len = deque.len();
    let range_count = if deque.as_slices().1.is_empty() { 1 } else { 2 };
    for value in 0..capacity as u32 {
        deque.push_back(value);
    }
    if deque.capacity() > capacity {
        trace.push_capacity(deque.capacity(), range_count);
        if deque.as_slices().0.as_ptr() != old_pointer {
            trace.moved_bytes_estimate += old_len * size_of::<u32>();
        }
    }
    black_box(deque.len());
    trace
}

fn trace_wrapped_allocx_deque<A: Release>(allocator: A) -> GrowthTrace {
    let mut deque = AllocxDeque::try_with_capacity_in(256, allocator)
        .expect("profile VecDeque wrapped reserve");
    let capacity = deque.capacity();
    let mut trace = GrowthTrace::new();
    trace.push_capacity(capacity, 0);
    for value in 0..capacity as u32 {
        deque
            .try_push_back(value)
            .expect("profile VecDeque wrapped setup");
    }
    for _ in 0..capacity / 2 {
        black_box(deque.pop_front());
    }
    for value in 0..capacity / 2 {
        deque
            .try_push_back(value as u32)
            .expect("profile VecDeque wrapped ring");
    }
    let old_pointer = deque.get(0).map(|item| item as *const u32);
    let old_len = deque.len();
    for value in 0..capacity as u32 {
        deque
            .try_push_back(value)
            .expect("profile VecDeque wrapped growth");
    }
    if deque.capacity() > capacity {
        trace.push_capacity(deque.capacity(), 2);
        let new_pointer = deque.get(0).map(|item| item as *const u32);
        if new_pointer != old_pointer {
            trace.moved_bytes_estimate += old_len * size_of::<u32>();
        }
    }
    black_box(deque.len());
    trace
}

fn print_heap_metrics(name: &str, metrics: &HeapMetrics) {
    println!(
        "profile-heap,{name},push_comparisons={},pop_comparisons={}",
        metrics.push_comparisons, metrics.pop_comparisons
    );
}

fn reset_comparisons() {
    COMPARISONS.store(0, AtomicOrdering::Relaxed);
}

fn comparison_count() -> usize {
    COMPARISONS.load(AtomicOrdering::Relaxed)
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

impl GrowthTrace {
    fn new() -> Self {
        Self {
            capacities: [0; 64],
            capacity_count: 0,
            range_count_estimate: 0,
            moved_bytes_estimate: 0,
        }
    }

    fn push_capacity(&mut self, capacity: usize, range_count: usize) {
        if let Some(slot) = self.capacities.get_mut(self.capacity_count) {
            *slot = capacity;
            self.capacity_count += 1;
            self.range_count_estimate = self.range_count_estimate.saturating_add(range_count);
        }
    }

    fn capacities(&self) -> &[usize] {
        &self.capacities[..self.capacity_count]
    }
}
