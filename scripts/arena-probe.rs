//! Standalone paired probe; built against each checkout by bench-arena.py.
use std::{
    alloc::Layout,
    array::from_fn,
    cell::Cell,
    env,
    hint::black_box,
    mem::{MaybeUninit, size_of},
    ptr::NonNull,
    time::Instant,
};

use allocx::{
    arena::{Arena, ScopeOutcome},
    buffer::BufferSource,
    core::{AllocError, AllocRequest, Allocate, Release, ResizeRange, Trim},
    source::{Extent, ExtentSource, SourceError},
    vec::Vec as Sequence,
};

#[cfg(feature = "bump")]
use allocx::arena::Bump as Policy;

#[cfg(feature = "resize")]
use allocx::arena::TailResize as Policy;

#[cfg(feature = "reclaim")]
use allocx::arena::TailReclaim as Policy;

#[cfg(not(feature = "legacy"))]
use allocx::scratch::{ScratchVec, try_with_vec};

#[cfg(feature = "legacy")]
type Domain<'a> = Arena<BufferSource<'a>>;

#[cfg(not(feature = "legacy"))]
type Domain<'a> = Arena<BufferSource<'a>, Policy>;

const SAMPLES: usize = 151;
const BYTES: usize = 1_200_000;

#[repr(align(64))]
struct Memory([MaybeUninit<u8>; BYTES]);

#[repr(align(1024))]
struct Chunks([[MaybeUninit<u8>; 1024]; 16]);

struct Pool<'a> {
    parts: [BufferSource<'a>; 16],
    base: usize,
}

// SAFETY: The caller owns the backing array throughout. Its elements
// are disjoint, each with its own exclusive BufferSource lease.
unsafe impl ExtentSource for Pool<'_> {
    fn try_acquire(&mut self, r: AllocRequest) -> Result<Extent, SourceError> {
        self.parts
            .iter_mut()
            .find(|p| !p.is_leased())
            .ok_or(SourceError::Exhausted)?
            .try_acquire(r)
    }

    unsafe fn release_extent(&mut self, e: Extent) {
        let i = (e.base().addr().get() - self.base) / 1024;
        // SAFETY: Physical offset selects the exact issuing subsource.
        unsafe { self.parts[i].release_extent(e) };
    }
}

fn req(size: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, 4).expect("layout")).expect("nonzero")
}

fn single(bytes: &mut [MaybeUninit<u8>]) -> Domain<'_> {
    let request = req(bytes.len());
    let source = BufferSource::new(bytes);
    #[cfg(feature = "legacy")]
    let arena = Arena::try_new_in(source, request);
    #[cfg(not(feature = "legacy"))]
    let arena = Arena::try_new_in(source, request, Policy);
    arena.ok().expect("arena")
}

fn report(label: &str, mut sample: [u64; SAMPLES], count: usize) {
    sample.sort_unstable();
    let value = |index| sample[index] as f64 / count as f64;
    println!(
        "{label},{:.4},{:.4}",
        value(SAMPLES / 2),
        value(SAMPLES * 99 / 100)
    );
}

#[inline(never)]
fn batch(label: &str, count: usize, mut work: impl FnMut()) {
    for _ in 0..count * 4 {
        work();
    }
    let samples = from_fn(|_| {
        let start = Instant::now();
        for _ in 0..count {
            work();
        }
        start.elapsed().as_nanos() as u64
    });
    report(label, samples, count);
}

#[inline(never)]
fn raw(arena: &mut Domain<'_>) {
    let r = black_box(req(16));
    let mut allocations = [0; SAMPLES];
    let mut frees = [0; SAMPLES];
    let mut pointers = [NonNull::dangling(); 129];
    for i in 0..=SAMPLES {
        let start = Instant::now();
        for p in &mut pointers {
            *p = black_box(arena.try_allocate(r).expect("bounded"));
        }
        let allocated = start.elapsed().as_nanos() as u64;
        let start = Instant::now();
        for &p in &pointers[..128] {
            // SAFETY: Each point is a distinct live block except the
            // excluded tail, which is returned after the timed interval.
            unsafe { arena.release(black_box(p), r) };
        }
        let released = start.elapsed().as_nanos() as u64;
        // SAFETY: Only the tail still belongs to the probe.
        unsafe { arena.release(pointers[128], r) };
        arena.try_reset().expect("empty");
        if i > 0 {
            allocations[i - 1] = allocated;
            frees[i - 1] = released;
        }
    }
    report("alloc", allocations, 129);
    report("non-tail-release", frees, 128);
}

#[inline(never)]
fn fill<A: Release>(a: A, n: usize) {
    let mut v = Sequence::new_in(a);
    for i in 0..n as u32 {
        v.try_push(i).expect("push");
    }
    black_box(v.as_slice());
}

#[inline(never)]
fn exact(arena: &impl Release, n: usize, obstacle: usize) {
    let mut v = Sequence::try_with_capacity_in(n - 16, arena).expect("prefix");
    for i in 0..(n - 16) as u32 {
        v.try_push(i).expect("prefix");
    }
    for i in 1_usize..=16 {
        let guard = i
            .is_multiple_of(obstacle)
            .then(|| Sequence::<u64, _>::try_with_capacity_in(1, arena).expect("obstacle"));
        v.try_reserve_exact(1).expect("grow");
        v.try_push(i as u32).expect("one");
        black_box(&guard);
    }
    black_box(v.as_slice());
}

#[inline(never)]
fn interleave<const N: usize>(arena: &impl Release) {
    let mut values: [_; N] = from_fn(|_| Sequence::new_in(arena));
    for i in 0..256_u32 {
        for v in &mut values {
            v.try_push(i).expect("push");
        }
    }
    black_box(&values);
}

#[inline(never)]
fn chunks<const N: usize>() {
    let mut bytes = Chunks([[MaybeUninit::new(0); 1024]; 16]);
    let base = bytes.0.as_ptr().addr();
    let pool = Pool {
        parts: bytes.0.each_mut().map(|x| BufferSource::new(x)),
        base,
    };
    #[cfg(feature = "legacy")]
    let mut arena = Arena::<_, N>::try_chunked_in(pool, 10).ok().expect("pool");
    #[cfg(not(feature = "legacy"))]
    let mut arena = Arena::<_, _, N>::try_chunked_in(pool, 10, Policy)
        .ok()
        .expect("pool");
    let r = black_box(req(1024));
    batch(&format!("scope-{N}-chunks"), 32, || {
        let result = arena.try_scope(|s| {
            let blocks: [_; N] = from_fn(|_| black_box(s.try_allocate(r).expect("one chunk")));
            for p in blocks {
                // SAFETY: Each fully occupied chunk is owned by this frame.
                unsafe { s.release(p, r) };
            }
        });
        assert_eq!(result, Ok(ScopeOutcome::Rewound(())));
    });
    assert_eq!(arena.chunk_count(), N);
    assert_eq!(
        arena.try_trim(usize::MAX).expect("trim").bytes_released(),
        1024 * N
    );
}

#[inline(never)]
fn budget(memory: &mut Memory) {
    for n in [1024, 2048] {
        let mut arena = single(&mut memory.0[..n]);
        let mut v = Sequence::<u32, _>::new_in(&arena);
        let mut moves = 0;
        let mut copied = 0;
        for i in 0..256 {
            let address = v.as_ptr().addr();
            if v.try_push(i).is_err() {
                break;
            }
            if i > 0 && v.as_ptr().addr() != address {
                moves += 1;
                copied += i * 4;
            }
        }
        let len = v.len();
        assert!(v.iter().copied().eq(0..len as u32));
        let peak = arena.used();
        drop(v);
        let after = arena.used();
        let bytes = arena.try_trim(1).expect("empty").bytes_released();
        println!(
            "{n},{len},{moves},{copied},{peak},{after},{bytes},{},{}",
            size_of::<Domain<'_>>(),
            Domain::metadata_layout().size()
        );
    }
}

#[cfg(not(feature = "legacy"))]
#[inline(never)]
fn typed_fill<S: ExtentSource, const N: usize>(
    v: &mut ScratchVec<'_, '_, u32, S, Policy, N>,
    n: usize,
) {
    for i in 0..n as u32 {
        v.try_push(i).expect("push");
    }
    black_box(v.as_slice());
}

// Used only outside the timer; never substitute a different allocation
// endpoint or count the two halves of a moving resize separately.
struct Traffic<'a, 'b> {
    arena: &'a Domain<'b>,
    resizes: Cell<usize>,
    moves: Cell<usize>,
    bytes: Cell<usize>,
    peak: Cell<usize>,
}

// SAFETY: Every call borrows the same complete arena and returns its pointer.
unsafe impl Allocate for Traffic<'_, '_> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let p = self.arena.try_allocate(request)?;
        self.peak.set(self.peak.get().max(self.arena.used()));
        Ok(p)
    }
}

// SAFETY: Exact owners and full mappings are passed through unchanged.
unsafe impl Release for Traffic<'_, '_> {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        // SAFETY: The caller returns the unique owner with its current request.
        unsafe { self.arena.release(p, r) };
    }

    unsafe fn try_resize(
        &self,
        p: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: The same owner, requests and complete mappings are forwarded.
        let q = unsafe { self.arena.try_resize(p, old, new, ranges) }?;
        self.resizes.set(self.resizes.get() + 1);
        if q.addr() != p.addr() {
            self.moves.set(self.moves.get() + 1);
            self.bytes
                .set(self.bytes.get() + ranges.iter().map(|r| r.len).sum::<usize>());
        }
        self.peak.set(self.peak.get().max(self.arena.used()));
        Ok(q)
    }
}

fn traffic(memory: &mut Memory) {
    for case in [
        "push-1K",
        "obstacle-1",
        "obstacle-4",
        "obstacle-16",
        "interleave-2",
        "interleave-8",
    ] {
        let arena = single(&mut memory.0);
        let watch = Traffic {
            arena: &arena,
            resizes: Cell::new(0),
            moves: Cell::new(0),
            bytes: Cell::new(0),
            peak: Cell::new(0),
        };
        match case {
            "push-1K" => fill(&watch, 256),
            "interleave-2" => interleave::<2>(&watch),
            "interleave-8" => interleave::<8>(&watch),
            _ => exact(&watch, 1024, case[9..].parse().expect("stride")),
        }
        assert_eq!(arena.live_blocks(), 0);
        println!(
            "{case},{},{},{},{},{}",
            watch.resizes.get(),
            watch.moves.get(),
            watch.bytes.get(),
            watch.peak.get(),
            arena.used()
        );
    }
}

fn main() {
    let mut memory = Memory([MaybeUninit::new(0); BYTES]);
    black_box(&mut memory);
    if env::args().any(|arg| arg == "--traffic") {
        traffic(&mut memory);
        return;
    }
    if env::args().any(|arg| arg == "--budget") {
        budget(&mut memory);
        return;
    }
    let mut arena = single(&mut memory.0);
    raw(&mut arena);
    for kib in [1, 4, 64] {
        let n = kib * 256;
        let repeats = if kib == 64 { 1 } else { 8 };
        batch(&format!("push-{kib}K"), repeats, || {
            fill(&arena, n);
            arena.try_reset().expect("empty");
        });
        batch(&format!("exact-{kib}K"), repeats, || {
            exact(&arena, n, 17);
            arena.try_reset().expect("empty");
        });
        batch(&format!("shrink-{kib}K"), repeats, || {
            let mut v = Sequence::try_with_capacity_in(n, &arena).expect("initial");
            for i in 0..n as u32 - 1 {
                v.try_push(i).expect("prefix");
            }
            for _ in 0..8 {
                v.try_shrink_to_fit().expect("shrink");
                v.try_reserve_exact(1).expect("grow");
            }
            black_box(v.as_slice());
            drop(v);
            arena.try_reset().expect("empty");
        });
        batch(&format!("repeat-{kib}K"), 32, || {
            for _ in 0..8 {
                black_box(Sequence::<u32, _>::try_with_capacity_in(n, &arena).expect("reserved"));
            }
            arena.try_reset().expect("empty");
        });
    }
    for stride in [1, 4, 16] {
        batch(&format!("obstacle-{stride}"), 8, || {
            exact(&arena, 1024, stride);
            arena.try_reset().expect("empty");
        });
    }
    batch("interleave-2", 8, || {
        interleave::<2>(&arena);
        arena.try_reset().expect("empty");
    });
    batch("interleave-8", 8, || {
        interleave::<8>(&arena);
        arena.try_reset().expect("empty");
    });
    batch("scope", 16, || {
        assert_eq!(
            arena.try_scope(|s| fill(s, 256)),
            Ok(ScopeOutcome::Rewound(()))
        );
    });
    batch("nested", 16, || {
        let outcome = arena.try_scope(|s| s.try_scope(|t| fill(t, 256)));
        assert_eq!(
            outcome,
            Ok(ScopeOutcome::Rewound(Ok(ScopeOutcome::Rewound(()))))
        );
    });
    #[cfg(not(feature = "legacy"))]
    batch("typed", 16, || {
        let result = try_with_vec(&mut arena, |v| typed_fill(v, 256));
        assert_eq!(result, Ok(ScopeOutcome::Rewound(())));
    });
    chunks::<4>();
    chunks::<16>();
}
