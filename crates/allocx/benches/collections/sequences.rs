use std::{
    collections::{LinkedList as StdLinkedList, VecDeque as StdDeque},
    hint::black_box,
    time::Instant,
    vec::Vec as StdVec,
};

use allocx::{
    core::{Release, TryClone},
    deque::{LinkedList as AllocxLinkedList, VecDeque as AllocxDeque},
    vec::Vec as AllocxVec,
};

use crate::common::{Harness, ResizeSystemAllocator, SystemAllocator};

const PAYLOAD_COUNTS: [usize; 2] = [1, 32];
const DEQUE_BOUNDARY_BATCH: usize = 256;
const DEQUE_BOUNDARY_CAPACITY: usize = 8;

pub(crate) struct Suite;

impl Suite {
    pub(crate) fn run_vec(harness: &Harness) {
        let count = harness.cache_items();
        let data: Vec<u32> = (0..count as u32).collect();
        harness.run_growth_pair(
            &format!("vec/push-growing/{count}"),
            || std_vec_push(count),
            || std_vec_push(count),
            || allocx_vec_push(count, SystemAllocator::new()),
        );
        harness.run_growth_pair(
            &format!("vec/push-growing/{count}/resize-override"),
            || std_vec_push(count),
            || std_vec_push(count),
            || allocx_vec_push(count, ResizeSystemAllocator::new()),
        );
        harness.run_pair(
            &format!("vec/reserved-push/{count}"),
            || std_vec_reserved_push(count),
            || allocx_vec_reserved_push(count),
        );
        harness.run_growth_pair(
            &format!("vec/slice-append/{count}"),
            || std_vec_append(&data),
            || std_vec_append(&data),
            || allocx_vec_append(&data, SystemAllocator::new()),
        );
        harness.run_growth_pair(
            &format!("vec/slice-append/{count}/resize-override"),
            || std_vec_append(&data),
            || std_vec_append(&data),
            || allocx_vec_append(&data, ResizeSystemAllocator::new()),
        );
        let mut previous_payload = 0;
        for requested_payload in PAYLOAD_COUNTS {
            let payload = requested_payload.min(count);
            if payload == previous_payload {
                continue;
            }
            previous_payload = payload;
            let mut previous_position = usize::MAX;
            for position in [0, count / 2, count] {
                if position == previous_position {
                    continue;
                }
                previous_position = position;
                let placement = if position == 0 {
                    "head"
                } else if position == count {
                    "tail"
                } else {
                    "middle"
                };
                harness.run_pair(
                    &format!("vec/insert-{placement}/payload-{payload}/{count}"),
                    || std_vec_insert(count, position, payload),
                    || allocx_vec_insert(count, position, payload),
                );
            }
            let middle = count.saturating_sub(payload) / 2;
            let tail = count.saturating_sub(payload);
            previous_position = usize::MAX;
            for position in [0, middle, tail] {
                if position == previous_position {
                    continue;
                }
                previous_position = position;
                let placement = if position == 0 {
                    "head"
                } else if position + payload >= count {
                    "tail"
                } else {
                    "middle"
                };
                harness.run_pair(
                    &format!("vec/remove-{placement}/payload-{payload}/{count}"),
                    || std_vec_remove(count, position, payload),
                    || allocx_vec_remove(count, position, payload),
                );
            }
        }
        harness.run_pair(
            &format!("vec/clone/{count}"),
            || std_vec_clone(&data),
            || allocx_vec_clone(&data),
        );
    }

    pub(crate) fn run_deque(harness: &Harness) {
        let count = harness.cache_items();
        for end in ["front", "back"] {
            let resize_label = if end == "front" {
                "resize-override-helper-fallback"
            } else {
                "resize-override"
            };
            harness.run_growth_pair(
                &format!("vec-deque/push-{end}/{count}"),
                || std_deque_push(count, end),
                || std_deque_push(count, end),
                || allocx_deque_push(count, end, SystemAllocator::new()),
            );
            harness.run_growth_pair(
                &format!("vec-deque/push-{end}/{count}/{resize_label}"),
                || std_deque_push(count, end),
                || std_deque_push(count, end),
                || allocx_deque_push(count, end, ResizeSystemAllocator::new()),
            );
            harness.run_pair(
                &format!("vec-deque/pop-{end}/{count}"),
                || std_deque_pop(count, end),
                || allocx_deque_pop(count, end),
            );
            harness.run_pair(
                &format!("vec-deque/reserved-push-{end}/{count}"),
                || std_deque_reserved_push(count, end),
                || allocx_deque_reserved_push(count, end),
            );
            harness.run_pair(
                &format!("vec-deque/reserved-pop-{end}/{count}"),
                || std_deque_reserved_pop(count, end),
                || allocx_deque_reserved_pop(count, end),
            );
        }
        harness.run_pair(
            &format!(
                "vec-deque/capacity-boundary/push/{DEQUE_BOUNDARY_CAPACITY}-to-{}",
                DEQUE_BOUNDARY_CAPACITY + 1
            ),
            std_deque_capacity_boundary_push,
            allocx_deque_capacity_boundary_push,
        );
        harness.run_pair(
            &format!("vec-deque/front-back-alternating/{count}"),
            || std_deque_alternate(count),
            || allocx_deque_alternate(count),
        );
        for (label, quarter) in [("quarter", 1), ("half", 2), ("three-quarter", 3)] {
            let workload = if quarter == 2 {
                "vec-deque/wrapped-ring-growth/512-pushes".to_owned()
            } else {
                format!("vec-deque/wrapped-ring-growth/head-{label}/512-pushes")
            };
            harness.run_growth_pair(
                &workload,
                || std_deque_wrapped_growth(quarter),
                || std_deque_wrapped_growth(quarter),
                || allocx_deque_wrapped_growth(SystemAllocator::new(), quarter),
            );
            let workload = if quarter == 2 {
                "vec-deque/wrapped-ring-growth/512-pushes/resize-override-helper-fallback"
                    .to_owned()
            } else {
                format!(
                    "vec-deque/wrapped-ring-growth/head-{label}/512-pushes/resize-override-helper-fallback"
                )
            };
            harness.run_growth_pair(
                &workload,
                || std_deque_wrapped_growth(quarter),
                || std_deque_wrapped_growth(quarter),
                || allocx_deque_wrapped_growth(ResizeSystemAllocator::new(), quarter),
            );
        }
    }

    pub(crate) fn run_linked_list(harness: &Harness) {
        let count = harness.cache_items();
        harness.run_pair(
            &format!("linked-list/front-back-push/{count}"),
            || std_list_push(count),
            || allocx_list_push(count),
        );
        harness.run_pair(
            &format!("linked-list/front-back-pop/{count}"),
            || std_list_pop(count),
            || allocx_list_pop(count),
        );
        harness.run_pair(
            &format!("linked-list/iterate/{count}"),
            || std_list_iterate(count),
            || allocx_list_iterate(count),
        );
        harness.run_pair(
            &format!("linked-list/clear/{count}"),
            || std_list_clear(count),
            || allocx_list_clear(count),
        );
    }
}

fn std_vec_push(count: usize) -> u128 {
    let mut values = StdVec::new();
    let start = Instant::now();
    for value in 0..count as u32 {
        values.push(value);
    }
    black_box(&values);
    start.elapsed().as_nanos()
}

fn allocx_vec_push<A: Release>(count: usize, allocator: A) -> u128 {
    let mut values = AllocxVec::new_in(allocator);
    let start = Instant::now();
    for value in 0..count as u32 {
        values.try_push(value).expect("Vec push");
    }
    black_box(&values);
    start.elapsed().as_nanos()
}

fn std_vec_reserved_push(count: usize) -> u128 {
    let mut values = StdVec::with_capacity(count);
    let start = Instant::now();
    for value in 0..count as u32 {
        values.push(value);
    }
    black_box(values.as_slice());
    start.elapsed().as_nanos()
}

fn allocx_vec_reserved_push(count: usize) -> u128 {
    let mut values =
        AllocxVec::try_with_capacity_in(count, SystemAllocator::new()).expect("Vec reserve");
    let start = Instant::now();
    for value in 0..count as u32 {
        values.try_push(value).expect("Vec reserved push");
    }
    black_box(values.as_slice());
    start.elapsed().as_nanos()
}

fn std_vec_append(data: &[u32]) -> u128 {
    let mut values = StdVec::new();
    let start = Instant::now();
    values.extend_from_slice(data);
    black_box(values.as_slice());
    start.elapsed().as_nanos()
}

fn allocx_vec_append<A: Release>(data: &[u32], allocator: A) -> u128 {
    let mut values = AllocxVec::new_in(allocator);
    let start = Instant::now();
    values
        .try_extend_from_slice(data)
        .expect("Vec slice append");
    black_box(values.as_slice());
    start.elapsed().as_nanos()
}

fn std_vec_insert(count: usize, index: usize, payload: usize) -> u128 {
    let mut values: StdVec<u32> = (0..count as u32).collect();
    values.reserve(payload);
    let start = Instant::now();
    for offset in 0..payload {
        values.insert(index + offset, u32::MAX - offset as u32);
    }
    black_box(values.as_slice());
    start.elapsed().as_nanos()
}

fn allocx_vec_insert(count: usize, index: usize, payload: usize) -> u128 {
    let mut values = AllocxVec::try_with_capacity_in(count + payload, SystemAllocator::new())
        .expect("Vec insertion reserve");
    for value in 0..count as u32 {
        values.try_push(value).expect("Vec insertion setup");
    }
    let start = Instant::now();
    for offset in 0..payload {
        values
            .try_insert(index + offset, u32::MAX - offset as u32)
            .expect("Vec insert");
    }
    black_box(values.as_slice());
    start.elapsed().as_nanos()
}

fn std_vec_remove(count: usize, index: usize, payload: usize) -> u128 {
    let mut values: StdVec<u32> = (0..count as u32).collect();
    let start = Instant::now();
    for _ in 0..payload {
        black_box(values.remove(index));
    }
    black_box(values.as_slice());
    start.elapsed().as_nanos()
}

fn allocx_vec_remove(count: usize, index: usize, payload: usize) -> u128 {
    let mut values = AllocxVec::new_in(SystemAllocator::new());
    for value in 0..count as u32 {
        values.try_push(value).expect("Vec removal setup");
    }
    let start = Instant::now();
    for _ in 0..payload {
        black_box(values.try_remove(index));
    }
    black_box(values.as_slice());
    start.elapsed().as_nanos()
}

fn std_vec_clone(data: &[u32]) -> u128 {
    let source = data.to_vec();
    let start = Instant::now();
    black_box(source.clone());
    start.elapsed().as_nanos()
}

fn allocx_vec_clone(data: &[u32]) -> u128 {
    let mut source = AllocxVec::new_in(SystemAllocator::new());
    for value in data {
        source.try_push(*value).expect("Vec clone setup");
    }
    let start = Instant::now();
    black_box(TryClone::try_clone(&source).expect("Vec clone"));
    start.elapsed().as_nanos()
}

fn std_deque_push(count: usize, end: &str) -> u128 {
    let mut deque = StdDeque::new();
    let start = Instant::now();
    for value in 0..count as u32 {
        if end == "front" {
            deque.push_front(value);
        } else {
            deque.push_back(value);
        }
    }
    black_box(&deque);
    start.elapsed().as_nanos()
}

fn allocx_deque_push<A: Release>(count: usize, end: &str, allocator: A) -> u128 {
    let mut deque = AllocxDeque::new_in(allocator);
    let start = Instant::now();
    for value in 0..count as u32 {
        if end == "front" {
            deque.try_push_front(value).expect("VecDeque push_front");
        } else {
            deque.try_push_back(value).expect("VecDeque push_back");
        }
    }
    black_box(&deque);
    start.elapsed().as_nanos()
}

fn std_deque_reserved_push(count: usize, end: &str) -> u128 {
    let mut deque = StdDeque::with_capacity(count);
    let start = Instant::now();
    for value in 0..count as u32 {
        if end == "front" {
            deque.push_front(value);
        } else {
            deque.push_back(value);
        }
    }
    black_box(&deque);
    start.elapsed().as_nanos()
}

fn allocx_deque_reserved_push(count: usize, end: &str) -> u128 {
    let mut deque =
        AllocxDeque::try_with_capacity_in(count, SystemAllocator::new()).expect("VecDeque reserve");
    let start = Instant::now();
    for value in 0..count as u32 {
        if end == "front" {
            deque
                .try_push_front(value)
                .expect("VecDeque reserved front push");
        } else {
            deque
                .try_push_back(value)
                .expect("VecDeque reserved back push");
        }
    }
    black_box(&deque);
    start.elapsed().as_nanos()
}

fn std_deque_pop(count: usize, end: &str) -> u128 {
    let mut deque: StdDeque<u32> = (0..count as u32).collect();
    let start = Instant::now();
    while !deque.is_empty() {
        black_box(if end == "front" {
            deque.pop_front()
        } else {
            deque.pop_back()
        });
    }
    start.elapsed().as_nanos()
}

fn allocx_deque_pop(count: usize, end: &str) -> u128 {
    let mut deque = AllocxDeque::new_in(SystemAllocator::new());
    for value in 0..count as u32 {
        deque.try_push_back(value).expect("VecDeque pop setup");
    }
    let start = Instant::now();
    while !deque.is_empty() {
        black_box(if end == "front" {
            deque.pop_front()
        } else {
            deque.pop_back()
        });
    }
    start.elapsed().as_nanos()
}

fn std_deque_reserved_pop(count: usize, end: &str) -> u128 {
    let mut deque = StdDeque::with_capacity(count);
    for value in 0..count as u32 {
        deque.push_back(value);
    }
    let start = Instant::now();
    while !deque.is_empty() {
        black_box(if end == "front" {
            deque.pop_front()
        } else {
            deque.pop_back()
        });
    }
    start.elapsed().as_nanos()
}

fn allocx_deque_reserved_pop(count: usize, end: &str) -> u128 {
    let mut deque =
        AllocxDeque::try_with_capacity_in(count, SystemAllocator::new()).expect("VecDeque reserve");
    for value in 0..count as u32 {
        deque
            .try_push_back(value)
            .expect("VecDeque reserved pop setup");
    }
    let start = Instant::now();
    while !deque.is_empty() {
        black_box(if end == "front" {
            deque.pop_front()
        } else {
            deque.pop_back()
        });
    }
    start.elapsed().as_nanos()
}

fn std_deque_capacity_boundary_push() -> u128 {
    let mut deques: StdVec<StdDeque<u32>> = (0..DEQUE_BOUNDARY_BATCH)
        .map(|_| {
            let mut deque = StdDeque::with_capacity(DEQUE_BOUNDARY_CAPACITY);
            for value in 0..DEQUE_BOUNDARY_CAPACITY as u32 {
                deque.push_back(value);
            }
            deque
        })
        .collect();
    let start = Instant::now();
    for (index, deque) in deques.iter_mut().enumerate() {
        deque.push_back(index as u32);
    }
    black_box(&deques);
    start.elapsed().as_nanos()
}

fn allocx_deque_capacity_boundary_push() -> u128 {
    let mut deques: StdVec<AllocxDeque<u32, SystemAllocator>> = (0..DEQUE_BOUNDARY_BATCH)
        .map(|_| {
            let mut deque =
                AllocxDeque::try_with_capacity_in(DEQUE_BOUNDARY_CAPACITY, SystemAllocator::new())
                    .expect("VecDeque boundary reserve");
            for value in 0..DEQUE_BOUNDARY_CAPACITY as u32 {
                deque.try_push_back(value).expect("VecDeque boundary setup");
            }
            deque
        })
        .collect();
    let start = Instant::now();
    for (index, deque) in deques.iter_mut().enumerate() {
        deque
            .try_push_back(index as u32)
            .expect("VecDeque boundary growth");
    }
    black_box(&deques);
    start.elapsed().as_nanos()
}

fn std_deque_alternate(count: usize) -> u128 {
    let mut deque = StdDeque::with_capacity(count.saturating_mul(2));
    let start = Instant::now();
    for value in 0..count as u32 {
        deque.push_front(value);
        deque.push_back(value);
    }
    for _ in 0..count {
        black_box(deque.pop_front());
        black_box(deque.pop_back());
    }
    start.elapsed().as_nanos()
}

fn allocx_deque_alternate(count: usize) -> u128 {
    let mut deque =
        AllocxDeque::try_with_capacity_in(count.saturating_mul(2), SystemAllocator::new())
            .expect("VecDeque alternating reserve");
    let start = Instant::now();
    for value in 0..count as u32 {
        deque
            .try_push_front(value)
            .expect("VecDeque alternating front");
        deque
            .try_push_back(value)
            .expect("VecDeque alternating back");
    }
    for _ in 0..count {
        black_box(deque.pop_front());
        black_box(deque.pop_back());
    }
    start.elapsed().as_nanos()
}

fn std_deque_wrapped_growth(quarter: usize) -> u128 {
    let mut deque = StdDeque::with_capacity(256);
    let capacity = deque.capacity();
    let offset = capacity.saturating_mul(quarter) / 4;
    for value in 0..capacity as u32 {
        deque.push_back(value);
    }
    for _ in 0..offset {
        black_box(deque.pop_front());
    }
    for value in 0..offset {
        deque.push_back(value as u32);
    }
    let start = Instant::now();
    for value in 0..capacity as u32 {
        deque.push_back(value);
    }
    black_box(&deque);
    start.elapsed().as_nanos()
}

fn allocx_deque_wrapped_growth<A: Release>(allocator: A, quarter: usize) -> u128 {
    let mut deque =
        AllocxDeque::try_with_capacity_in(256, allocator).expect("VecDeque wrapped reserve");
    let capacity = deque.capacity();
    let offset = capacity.saturating_mul(quarter) / 4;
    for value in 0..capacity as u32 {
        deque.try_push_back(value).expect("VecDeque wrapped setup");
    }
    for _ in 0..offset {
        black_box(deque.pop_front());
    }
    for value in 0..offset {
        deque
            .try_push_back(value as u32)
            .expect("VecDeque wrapped ring");
    }
    let start = Instant::now();
    for value in 0..capacity as u32 {
        deque.try_push_back(value).expect("VecDeque wrapped growth");
    }
    black_box(&deque);
    start.elapsed().as_nanos()
}

fn std_list_push(count: usize) -> u128 {
    let mut list = StdLinkedList::new();
    let start = Instant::now();
    for value in 0..count as u64 {
        if value % 2 == 0 {
            list.push_front(value);
        } else {
            list.push_back(value);
        }
    }
    black_box(list.len());
    start.elapsed().as_nanos()
}

fn allocx_list_push(count: usize) -> u128 {
    let mut list = AllocxLinkedList::new_in(SystemAllocator::new());
    let start = Instant::now();
    for value in 0..count as u64 {
        if value % 2 == 0 {
            list.try_push_front(value).expect("LinkedList push_front");
        } else {
            list.try_push_back(value).expect("LinkedList push_back");
        }
    }
    black_box(list.len());
    start.elapsed().as_nanos()
}

fn std_list_pop(count: usize) -> u128 {
    let mut list: StdLinkedList<u64> = (0..count as u64).collect();
    let start = Instant::now();
    while !list.is_empty() {
        black_box(list.pop_front());
        black_box(list.pop_back());
    }
    start.elapsed().as_nanos()
}

fn allocx_list_pop(count: usize) -> u128 {
    let mut list = AllocxLinkedList::new_in(SystemAllocator::new());
    for value in 0..count as u64 {
        list.try_push_back(value).expect("LinkedList pop setup");
    }
    let start = Instant::now();
    while !list.is_empty() {
        black_box(list.pop_front());
        black_box(list.pop_back());
    }
    start.elapsed().as_nanos()
}

fn std_list_iterate(count: usize) -> u128 {
    let list: StdLinkedList<u64> = (0..count as u64).collect();
    let start = Instant::now();
    black_box(list.iter().copied().sum::<u64>());
    start.elapsed().as_nanos()
}

fn allocx_list_iterate(count: usize) -> u128 {
    let mut list = AllocxLinkedList::new_in(SystemAllocator::new());
    for value in 0..count as u64 {
        list.try_push_back(value)
            .expect("LinkedList iteration setup");
    }
    let start = Instant::now();
    black_box(list.iter().copied().sum::<u64>());
    start.elapsed().as_nanos()
}

fn std_list_clear(count: usize) -> u128 {
    let mut list: StdLinkedList<u64> = (0..count as u64).collect();
    let start = Instant::now();
    list.clear();
    start.elapsed().as_nanos()
}

fn allocx_list_clear(count: usize) -> u128 {
    let mut list = AllocxLinkedList::new_in(SystemAllocator::new());
    for value in 0..count as u64 {
        list.try_push_back(value).expect("LinkedList clear setup");
    }
    let start = Instant::now();
    list.clear();
    start.elapsed().as_nanos()
}
