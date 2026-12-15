//! Linux-only standalone consumer driven by bench-inspect.py. Host allocation
//! is explicit in this measurement program, not an allocx dependency.
use allocx::{
    arena::{Arena, TailReclaim},
    buddy::{Buddy, BuddyOptions, Geometry, Inline4K},
    buffer::BufferSource,
    cache::{OwnerRegistry, ThreadCacheClass, ThreadCacheStorage},
    core::{AllocError, AllocRequest, Allocate, InspectOutput, Release},
    hash::HashMap,
    slab::{Slab, SlabOptions},
    sync::{FairMutex, Mutex},
};
use std::{
    alloc::{Layout, alloc, dealloc},
    hash::{BuildHasherDefault, DefaultHasher},
    hint::black_box,
    mem::{MaybeUninit, size_of, size_of_val},
    ptr::NonNull,
    sync::{Barrier, OnceLock},
    thread,
    time::{Duration, Instant},
};
struct Host;
// SAFETY: The explicit host allocator returns a disjoint nonzero block.
unsafe impl Allocate for Host {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: AllocRequest validates the nonzero layout.
        NonNull::new(unsafe { alloc(*r.layout()) }).ok_or_else(AllocError::exhausted)
    }
}
// SAFETY: Every live block is returned to the same allocator with its exact request.
unsafe impl Release for Host {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        // SAFETY: Caller supplies the unique live allocation of this layout.
        unsafe { dealloc(p.as_ptr(), *r.layout()) }
    }
}
fn req(size: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, 8).unwrap()).unwrap()
}
fn pair(a: &impl Release) {
    let r = black_box(req(13));
    let p = black_box(a.try_allocate(r).unwrap());
    // SAFETY: Pair disjoint, immediate ownership ends here.
    unsafe { a.release(p, r) }
}
#[repr(align(4096))]
struct Page([MaybeUninit<u8>; 4096]);
fn single(ms: u64, mut f: impl FnMut()) {
    for _ in 0..128 {
        f()
    }
    let mut n = 0u64;
    let start = Instant::now();
    let elapsed = loop {
        for _ in 0..128 {
            f()
        }
        n += 128;
        let e = start.elapsed();
        if e >= Duration::from_millis(ms) {
            break e;
        }
    };
    let mut p = [0; 2048];
    for d in &mut p {
        let t = Instant::now();
        f();
        *d = t.elapsed().as_nanos()
    }
    p.sort_unstable();
    println!(
        "{} {} {} {}",
        elapsed.as_nanos() as f64 / n as f64,
        p[2027],
        n,
        elapsed.as_nanos()
    );
}
fn pin(cpu: usize) {
    unsafe extern "C" {
        fn sched_setaffinity(pid: i32, size: usize, set: *const usize) -> i32;
    }
    let mut mask = [0usize; 16];
    mask[cpu / 64] |= 1 << (cpu % 64);
    // SAFETY: Linux x86_64 cpu_set_t; zero is the calling thread.
    assert_eq!(unsafe { sched_setaffinity(0, 128, mask.as_ptr()) }, 0);
}
fn parallel(
    ms: u64,
    n: usize,
    setup: impl Fn() + Sync,
    op: impl Fn() + Sync,
    done: impl Fn() + Sync,
) {
    // Registration/retirement can report Busy. They are not part of the
    // hot path, so serialize them and wait for every registration before warmup.
    let setup_gate = std::sync::Mutex::new(());
    let gate = Barrier::new(n);
    let start = OnceLock::new();
    let (mut samples, mut ops, mut elapsed) = (Vec::new(), 0usize, Duration::ZERO);
    thread::scope(|scope| {
        let mut handles = Vec::new();
        for cpu in 0..n {
            let (gate, start, setup, op, done) = (&gate, &start, &setup, &op, &done);
            let setup_gate = &setup_gate;
            handles.push(scope.spawn(move || {
                pin(cpu);
                {
                    let _guard = setup_gate.lock().unwrap();
                    setup();
                }
                gate.wait();
                for _ in 0..64 {
                    op()
                }
                gate.wait();
                let t = start.get_or_init(Instant::now);
                let mut count = 0;
                let elapsed = loop {
                    for _ in 0..16 {
                        op()
                    }
                    count += 16;
                    let e = t.elapsed();
                    if e >= Duration::from_millis(ms) {
                        break e;
                    }
                };
                gate.wait();
                let mut sample = [0u128; 512];
                for dt in &mut sample {
                    let t = Instant::now();
                    op();
                    *dt = t.elapsed().as_nanos()
                }
                gate.wait();
                {
                    let _guard = setup_gate.lock().unwrap();
                    done();
                }
                (sample, count, elapsed)
            }));
        }
        for h in handles {
            let (sample, count, duration) = h.join().unwrap();
            samples.extend(sample);
            ops += count;
            elapsed = elapsed.max(duration)
        }
    });
    samples.sort_unstable();
    println!(
        "{} {} {} {}",
        elapsed.as_nanos() as f64 / ops as f64,
        samples[(samples.len() * 99).div_ceil(100) - 1],
        ops,
        elapsed.as_nanos()
    );
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let (case, ms, n) = (
        &*args[1],
        args[2].parse::<u64>().unwrap(),
        args[3].parse::<usize>().unwrap(),
    );
    if n == 0 {
        pin(4)
    }
    let mut data = Page([MaybeUninit::uninit(); 4096]);
    let buddy = Buddy::try_new_in(
        BufferSource::new(&mut data.0),
        Geometry::try_new(
            BuddyOptions {
                root_order: 12,
                min_order: 4,
            },
            1,
        )
        .unwrap(),
        Inline4K::new(),
    )
    .ok()
    .unwrap();
    let mut a = Page([MaybeUninit::uninit(); 4096]);
    let arena = Arena::try_new_in(BufferSource::new(&mut a.0), req(4096), TailReclaim)
        .ok()
        .unwrap();
    let slab = Slab::try_new_in(
        Host,
        SlabOptions {
            slot_size: 16,
            slot_align: 8,
            slab_size: 65536,
        },
    )
    .ok()
    .unwrap();
    type Table = HashMap<u64, u64, Host, BuildHasherDefault<DefaultHasher>>;
    macro_rules! lock {
        ($ty:ty) => {{
            let m = <$ty>::new(0usize);
            parallel(ms, n, || {}, || *m.lock() += 1, || {});
        }};
    }
    macro_rules! cache {
        ($ty:ty) => {{
            static CACHE: $ty = ThreadCacheStorage::new();
            static OWNERS: OwnerRegistry<Host, 1, 1, 16> = OwnerRegistry::new();
            let c = CACHE
                .try_init_in(
                    &Host,
                    [ThreadCacheClass::try_new(Layout::from_size_align(32, 8).unwrap()).unwrap()],
                    &OWNERS,
                    None,
                    Default::default(),
                )
                .ok()
                .unwrap();
            parallel(
                ms,
                n,
                || {
                    c.try_register_current_thread().unwrap();
                },
                || pair(c),
                || {
                    c.retire_current_thread().unwrap();
                },
            );
        }};
    }
    match case {
        "sizes" => {
            println!(
                "buddy={} arena={} slab={} hash={} cache={} lifo={} fifo={} inspect={}",
                size_of_val(&buddy),
                size_of_val(&arena),
                size_of_val(&slab),
                size_of::<Table>(),
                ThreadCacheStorage::<Host, 1, 1>::metadata_bytes::<16>(),
                size_of::<Mutex<usize>>(),
                size_of::<FairMutex<usize>>(),
                size_of::<InspectOutput<'_>>()
            );
            #[cfg(feature = "export")]
            println!(
                "metered_cache={} profiled_lifo={} profiled_fifo={} diagnostic_slot={}",
                ThreadCacheStorage::<
                    Host,
                    1,
                    1,
                    allocx::core::Unmetered,
                    allocx::cache::ClassEvents<1>,
                >::metadata_bytes::<16>(),
                size_of::<allocx::sync::ProfiledMutex<usize>>(),
                size_of::<allocx::sync::ProfiledFairMutex<usize>>(),
                size_of::<Option<allocx::core::diagnostics::Diagnostic>>()
            );
        }
        "buddy" => single(ms, || pair(&buddy)),
        "arena" => single(ms, || pair(&arena)),
        "slab" => single(ms, || pair(&slab)),
        "hash" => single(ms, || {
            let mut t = Table::with_hasher_in(Default::default(), Host);
            t.try_reserve(28).unwrap();
            for i in 0..28 {
                black_box(t.try_insert(i, i + 1).unwrap());
            }
            t.try_reserve(100).unwrap();
            black_box(t);
        }),
        "capture" => single(ms, || {
            let mut nodes = [None];
            let mut o = InspectOutput::new(&mut nodes, &mut []).unwrap();
            black_box(o.capture(black_box(&buddy)));
            black_box(o.nodes());
        }),
        "lifo" => lock!(Mutex<usize>),
        "fifo" => lock!(FairMutex<usize>),
        "cache" => cache!(ThreadCacheStorage<Host,1,1>),
        #[cfg(feature = "export")]
        "plifo" => lock!(allocx::sync::ProfiledMutex<usize>),
        #[cfg(feature = "export")]
        "pfifo" => lock!(allocx::sync::ProfiledFairMutex<usize>),
        #[cfg(feature = "export")]
        "pcache" => {
            cache!(ThreadCacheStorage<Host,1,1,allocx::core::Unmetered,allocx::cache::ClassEvents<1>>)
        }
        #[cfg(feature = "export")]
        "cheap" | "deep" | "denied" | "empty" => {
            use allocx::{buddy::diag::*, core::diagnostics::DiagnosticRequest};
            let defs = [FREE_BLOCKS, FREE_BYTES];
            let mut slots = [None; 10];
            let dst = if case == "empty" {
                &mut slots[..0]
            } else {
                &mut slots[..]
            };
            // 9 bitmap levels, each charged for every byte touched, plus one directory entry.
            let cost = (0..9)
                .map(|i| {
                    let w = 1usize << i;
                    (2 * w - 2) / 8 - (w - 1) / 8 + 1
                })
                .sum::<usize>()
                + 1;
            let request = match case {
                "deep" => DiagnosticRequest::selected(&defs).with_scan_budget(cost),
                "denied" => DiagnosticRequest::selected(&defs).with_scan_budget(cost - 1),
                _ => DiagnosticRequest::cheap(),
            };
            single(ms, || {
                let mut nodes = [None];
                dst.fill(None);
                let mut o =
                    InspectOutput::with_diagnostics(&mut nodes, &mut [], dst, request).unwrap();
                black_box(o.capture(black_box(&buddy)));
                let report = black_box(o.diagnostic_report().unwrap());
                if case == "deep" {
                    assert_eq!(report.scan_used, cost);
                    assert_eq!(report.written, 10)
                } else {
                    assert_eq!(report.scan_used, 0)
                }
                if case == "denied" {
                    assert_eq!(report.scan_denied, 2)
                }
                black_box(o.diagnostics());
            })
        }
        _ => panic!("unknown case"),
    }
}
