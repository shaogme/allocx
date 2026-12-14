//! Run with `cargo run --release -p allocx-deque --example domain_transfer`.
//! The allocator trace is checked outside each timed region. Middle insertion
//! and the range transfer that restores the pair are timed as a full round trip.
use std::{alloc::Layout, hint::black_box, mem::MaybeUninit, time::Instant};

use allocx_arena::{Arena, Bump};
use allocx_buffer::BufferSource;
use allocx_core::{AllocRequest, Domain, DomainMember};
use allocx_deque::LinkedList;
use allocx_testkit::TracingAllocator;

struct Pair<A: DomainMember> {
    src: LinkedList<usize, A>,
    dst: LinkedList<usize, A>,
}

impl<A: DomainMember> Pair<A> {
    fn append_roundtrip(&mut self) {
        black_box(&mut self.dst)
            .try_append(black_box(&mut self.src))
            .expect("append");
        black_box(&mut self.src)
            .try_append(black_box(&mut self.dst))
            .expect("restore");
    }

    fn middle_roundtrip(&mut self) {
        let mid = self.dst.len() / 2;
        let end = mid + self.src.len();
        black_box(&mut self.dst)
            .try_splice(black_box(mid), black_box(&mut self.src))
            .expect("insert");
        black_box(&mut self.src)
            .try_splice_range(0, black_box(&mut self.dst), black_box(mid..end))
            .expect("restore");
    }
}

fn median(rounds: usize, mut run: impl FnMut()) -> f64 {
    for _ in 0..64 {
        run();
    }
    let mut samples = [0_u128; 11];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..rounds {
            run();
        }
        *sample = start.elapsed().as_nanos();
    }
    samples.sort_unstable();
    samples[samples.len() / 2] as f64 / rounds as f64
}

fn measure(n: usize) {
    let size = 2 * n * 4 * size_of::<usize>() + 128;
    let mut region = vec![MaybeUninit::uninit(); size];
    let request = AllocRequest::try_new(Layout::array::<u8>(size).expect("layout")).expect("size");
    let arena = Arena::try_new_in(BufferSource::new(&mut region), request, Bump)
        .unwrap_or_else(|_| panic!("arena"));
    let trace = TracingAllocator::new(&arena, 4 * n).expect("bounded trace");
    let root = Domain::new(&trace);
    let mut lists = Pair {
        src: LinkedList::new_in(root.handle()),
        dst: LinkedList::new_in(root.handle()),
    };
    for i in 0..n {
        assert!(lists.src.try_push_back(i).is_ok());
    }
    let before = trace.try_snapshot().expect("before append");
    let append = median(100_000, || lists.append_roundtrip()) / 2.0;
    assert_eq!(trace.try_snapshot().expect("after append"), before);
    for i in n..2 * n {
        assert!(lists.dst.try_push_back(i).is_ok());
    }
    let before = trace.try_snapshot().expect("before middle");
    let middle = median((1_000_000 / n).clamp(256, 50_000), || {
        lists.middle_roundtrip()
    });
    assert_eq!(trace.try_snapshot().expect("after middle"), before);
    assert!(!trace.is_overflowed());
    assert!(lists.src.iter().copied().eq(0..n));
    assert!(lists.dst.iter().copied().eq(n..2 * n));
    println!("n={n} append_ns={append:.2} middle_roundtrip_ns={middle:.2} allocator_events=0");
}

fn main() {
    for n in [1, 64, 4096] {
        measure(n);
    }
}
