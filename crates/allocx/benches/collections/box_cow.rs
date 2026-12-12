use std::{
    borrow::Cow as StdCow, boxed::Box as StdBox, hint::black_box, time::Instant, vec::Vec as StdVec,
};

use allocx::{boxed::Box as AllocxBox, cow::Cow as AllocxCow, string::String as AllocxString};

use crate::common::{AllocationStats, Harness, SystemAllocator};

type AllocxStrCow<'a> = AllocxCow<'a, str, SystemAllocator>;
type AllocxSliceCow<'a> = AllocxCow<'a, [u32], SystemAllocator>;

pub(crate) struct Suite;

#[repr(align(64))]
#[derive(Debug)]
struct AlignedValue(u64);

#[derive(Debug)]
struct ZeroSizedValue;

impl Suite {
    pub(crate) fn run_box(harness: &Harness) {
        let count = harness.cache_items();
        harness.run_pair(
            &format!("box/construct-drop/u64/{count}"),
            || std_box_construct_drop(count),
            || allocx_box_construct_drop(count),
        );
        harness.run_pair(
            &format!("box/construct-drop/over-aligned/{count}"),
            || std_aligned_box_construct_drop(count),
            || allocx_aligned_box_construct_drop(count),
        );
        harness.run_pair(
            &format!("box/construct-drop/zst/{count}"),
            || std_zst_box_construct_drop(count),
            || allocx_zst_box_construct_drop(count),
        );
    }

    pub(crate) fn run_cow(harness: &Harness) {
        let count = harness.cache_items();
        let text = "allocator-aware copy-on-write";
        let values: StdVec<u32> = (0..32).collect();
        harness.run_pair(
            &format!("cow/borrowed-read/str/{count}"),
            || std_cow_str_borrowed_read(text, count),
            || allocx_cow_str_borrowed_read(text, count),
        );
        harness.run_pair(
            &format!("cow/borrowed-read/slice/{count}"),
            || std_cow_slice_borrowed_read(&values, count),
            || allocx_cow_slice_borrowed_read(&values, count),
        );
        harness.run_pair(
            &format!("cow/first-owning/str/{count}"),
            || std_cow_str_first_own(text, count),
            || allocx_cow_str_first_own(text, count),
        );
        harness.run_pair(
            &format!("cow/first-owning/slice/{count}"),
            || std_cow_slice_first_own(&values, count),
            || allocx_cow_slice_first_own(&values, count),
        );
        harness.run_pair(
            &format!("cow/owned-read-write/str/{count}"),
            std_cow_str_owned_read_write,
            allocx_cow_str_owned_read_write,
        );
        for (name, operation) in [
            (
                "profile/cow/borrowed-read/str/std",
                std_cow_str_borrowed_read as fn(&str, usize) -> u128,
            ),
            (
                "profile/cow/borrowed-read/str/allocx",
                allocx_cow_str_borrowed_read as fn(&str, usize) -> u128,
            ),
        ] {
            let (_, stats) = harness.profile(name, || operation(text, count));
            assert_no_allocations(name, stats);
        }
        for (name, operation) in [
            (
                "profile/cow/borrowed-read/slice/std",
                std_cow_slice_borrowed_read as fn(&[u32], usize) -> u128,
            ),
            (
                "profile/cow/borrowed-read/slice/allocx",
                allocx_cow_slice_borrowed_read as fn(&[u32], usize) -> u128,
            ),
        ] {
            let (_, stats) = harness.profile(name, || operation(&values, count));
            assert_no_allocations(name, stats);
        }
    }
}

fn assert_no_allocations(workload: &str, stats: AllocationStats) {
    if stats.calls() != 0 {
        panic!("{workload} unexpectedly allocated {} blocks", stats.calls());
    }
}

fn std_box_construct_drop(count: usize) -> u128 {
    let start = Instant::now();
    for value in 0..count as u64 {
        black_box(StdBox::new(value));
    }
    start.elapsed().as_nanos()
}

fn allocx_box_construct_drop(count: usize) -> u128 {
    let start = Instant::now();
    for value in 0..count as u64 {
        black_box(AllocxBox::try_new_in(value, SystemAllocator::new()).expect("Box construction"));
    }
    start.elapsed().as_nanos()
}

fn std_aligned_box_construct_drop(count: usize) -> u128 {
    let start = Instant::now();
    for value in 0..count as u64 {
        black_box(StdBox::new(AlignedValue(value)).as_ref().0);
    }
    start.elapsed().as_nanos()
}

fn allocx_aligned_box_construct_drop(count: usize) -> u128 {
    let start = Instant::now();
    for value in 0..count as u64 {
        black_box(
            AllocxBox::try_new_in(AlignedValue(value), SystemAllocator::new())
                .expect("aligned Box construction")
                .get()
                .0,
        );
    }
    start.elapsed().as_nanos()
}

fn std_zst_box_construct_drop(count: usize) -> u128 {
    let start = Instant::now();
    for _ in 0..count {
        black_box(StdBox::new(ZeroSizedValue));
    }
    start.elapsed().as_nanos()
}

fn allocx_zst_box_construct_drop(count: usize) -> u128 {
    let start = Instant::now();
    for _ in 0..count {
        black_box(
            AllocxBox::try_new_in(ZeroSizedValue, SystemAllocator::new())
                .expect("ZST Box construction"),
        );
    }
    start.elapsed().as_nanos()
}

fn std_cow_str_borrowed_read(value: &str, count: usize) -> u128 {
    let cow = StdCow::Borrowed(value);
    let start = Instant::now();
    for _ in 0..count {
        black_box(&*cow);
    }
    start.elapsed().as_nanos()
}

fn allocx_cow_str_borrowed_read(value: &str, count: usize) -> u128 {
    let allocator = SystemAllocator::new();
    let cow = AllocxStrCow::borrowed(value, &allocator);
    let start = Instant::now();
    for _ in 0..count {
        black_box(&*cow);
    }
    start.elapsed().as_nanos()
}

fn std_cow_slice_borrowed_read(values: &[u32], count: usize) -> u128 {
    let cow = StdCow::Borrowed(values);
    let start = Instant::now();
    for _ in 0..count {
        black_box(cow.as_ref());
    }
    start.elapsed().as_nanos()
}

fn allocx_cow_slice_borrowed_read(values: &[u32], count: usize) -> u128 {
    let allocator = SystemAllocator::new();
    let cow = AllocxSliceCow::borrowed(values, &allocator);
    let start = Instant::now();
    for _ in 0..count {
        black_box(cow.as_ref());
    }
    start.elapsed().as_nanos()
}

fn std_cow_str_first_own(value: &str, count: usize) -> u128 {
    let start = Instant::now();
    for _ in 0..count {
        let mut cow = StdCow::Borrowed(value);
        black_box(cow.to_mut());
    }
    start.elapsed().as_nanos()
}

fn allocx_cow_str_first_own(value: &str, count: usize) -> u128 {
    let allocator = SystemAllocator::new();
    let start = Instant::now();
    for _ in 0..count {
        let mut cow = AllocxStrCow::borrowed(value, &allocator);
        black_box(cow.try_to_mut().expect("Cow str ownership"));
    }
    start.elapsed().as_nanos()
}

fn std_cow_slice_first_own(values: &[u32], count: usize) -> u128 {
    let start = Instant::now();
    for _ in 0..count {
        let mut cow = StdCow::Borrowed(values);
        black_box(cow.to_mut());
    }
    start.elapsed().as_nanos()
}

fn allocx_cow_slice_first_own(values: &[u32], count: usize) -> u128 {
    let allocator = SystemAllocator::new();
    let start = Instant::now();
    for _ in 0..count {
        let mut cow = AllocxSliceCow::borrowed(values, &allocator);
        black_box(cow.try_to_mut().expect("Cow slice ownership"));
    }
    start.elapsed().as_nanos()
}

fn std_cow_str_owned_read_write() -> u128 {
    let mut cow: StdCow<'_, str> = StdCow::Owned(String::with_capacity(128));
    let start = Instant::now();
    for _ in 0..32 {
        cow.to_mut().push('x');
    }
    black_box(&*cow);
    start.elapsed().as_nanos()
}

fn allocx_cow_str_owned_read_write() -> u128 {
    let allocator = SystemAllocator::new();
    let owned =
        AllocxString::try_with_capacity_in(128, &allocator).expect("Cow owned string setup");
    let mut cow: AllocxStrCow<'_> = AllocxStrCow::owned(owned);
    let start = Instant::now();
    for _ in 0..32 {
        cow.try_to_mut()
            .expect("Cow owned mutation")
            .try_push('x')
            .expect("Cow owned string push");
    }
    black_box(&*cow);
    start.elapsed().as_nanos()
}
