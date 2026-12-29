#![cfg(all(feature = "string", feature = "binary-heap", feature = "deque"))]

use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx::{
    binary_heap::BinaryHeap, core::typed::ReservePolicy, deque::VecDeque, string::String,
};
use allocx_testkit::{ModelAllocator, ModelConfig};

struct PausedAfterOne {
    calls: usize,
}

impl Iterator for PausedAfterOne {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        self.calls += 1;
        match self.calls {
            1 => Some('猫'),
            2 => panic!("supplier paused"),
            3 => Some('é'),
            _ => None,
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        panic!("streaming append must not inspect a size hint");
    }
}

#[test]
fn streaming_never_prescans_or_replays_the_supplier_after_unwind() {
    let allocator = ModelAllocator::new(ModelConfig {
        region_bytes: 1024,
        max_alignment: 8,
        max_metadata_records: 8,
    })
    .expect("model");
    let p = ReservePolicy::exact();
    let mut text = String::new_in(&allocator);
    let mut input = PausedAfterOne { calls: 0 };
    assert!(catch_unwind(AssertUnwindSafe(|| text.try_extend_with(&mut input, p))).is_err());
    assert_eq!((input.calls, text.as_str()), (2, "猫"));
    text.try_extend_with(&mut input, p).expect("resume chars");
    assert_eq!((input.calls, text.as_str()), (4, "猫é"));
    let mut ring = VecDeque::new_in(&allocator);
    let mut input = PausedAfterOne { calls: 0 };
    assert!(catch_unwind(AssertUnwindSafe(|| ring.try_extend_with(&mut input, p))).is_err());
    assert_eq!(input.calls, 2);
    assert!(ring.iter().copied().eq(['猫']));
    ring.try_extend_with(&mut input, p).expect("resume ring");
    assert!(ring.iter().copied().eq(['猫', 'é']));
    let mut heap = BinaryHeap::new_in(&allocator);
    let mut input = PausedAfterOne { calls: 0 };
    assert!(catch_unwind(AssertUnwindSafe(|| heap.try_extend_with(&mut input, p))).is_err());
    assert_eq!(input.calls, 2);
    assert_eq!(heap.peek(), Some(&'猫'));
    heap.try_extend_with(&mut input, p).expect("resume heap");
    assert_eq!(heap.into_sorted_vec().as_slice(), ['é', '猫']);
}
