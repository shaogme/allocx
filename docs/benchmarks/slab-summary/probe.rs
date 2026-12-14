// Same public-API driver for the archived baseline and this checkout.
// No implementation files are patched or included; see replay.py.
use std::{
    alloc::{Layout, alloc, dealloc},
    env,
    ffi::c_void,
    hint::black_box,
    mem::{MaybeUninit, size_of_val},
    ptr::{NonNull, null_mut},
    time::Instant,
};

use allocx_buffer::BufferSource;
use allocx_core::{AllocError, AllocRequest, Allocate, Release, Trim};
#[cfg(not(feature = "old"))]
use allocx_slab::{Allocated, Borrowed, IndexedPlan, Inline, WindowPlan, WindowSlab};
use allocx_slab::{Slab, SlabOptions};

struct Heap;
#[repr(align(65536))]
struct Page([MaybeUninit<u8>; 65536]);
#[cfg(not(feature = "old"))]
#[repr(align(64))]
struct Table([MaybeUninit<u8>; 65536]);

// SAFETY: The benchmark heap supplies disjoint stable allocations.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: Nonzero valid layout.
        NonNull::new(unsafe { alloc(*r.layout()) }).ok_or(AllocError::exhausted())
    }
}
// SAFETY: Exact heap pointer and original request.
unsafe impl Release for Heap {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        // SAFETY: The full block has no remaining users.
        unsafe { dealloc(p.as_ptr(), *r.layout()) };
    }
}

unsafe extern "C" {
    fn highwater(f: extern "C" fn(*mut c_void) -> *mut c_void, data: *mut c_void) -> usize;
}
extern "C" fn construct<F: FnOnce() -> A + Send, A>(ptr: *mut c_void) -> *mut c_void {
    // SAFETY: The caller passes one Option<F> until the join completes.
    let f = unsafe { &mut *ptr.cast::<Option<F>>() }.take().unwrap();
    drop(black_box(f()));
    null_mut()
}

#[derive(Clone, Copy)]
struct Case {
    opts: SlabOptions,
    n: usize,
    stack: bool,
    round: u32,
}

#[derive(Default)]
struct Stats {
    capacity: usize,
    directory: usize,
    state: usize,
    external: usize,
    probes: usize,
    read: usize,
    writes: usize,
}
fn sample(v: &mut [u128]) -> [u128; 3] {
    v.sort_unstable();
    [50, 95, 99].map(|p| v[(v.len() * p).div_ceil(100) - 1])
}
impl Case {
    fn row(&self, name: &str, what: &str, values: impl std::fmt::Display) {
        println!(
            "{},{},{},{},{name},{what},{values}",
            self.round, self.opts.slab_size, self.opts.slot_size, self.n
        );
    }

    #[inline(never)]
    fn measure<A: Release + Trim, F: FnOnce() -> A + Send>(
        self,
        name: &str,
        make: F,
        stats: impl Fn(&A) -> Stats,
    ) {
        if self.stack {
            let mut f = Some(make);
            // SAFETY: The C helper starts and joins one thread with the
            // captured fixture before returning. No references escape.
            let bytes = unsafe { highwater(construct::<F, A>, (&mut f as *mut Option<F>).cast()) };
            self.row(name, "stack", bytes);
            return;
        }
        let o = self.opts;
        let r = AllocRequest::try_new(Layout::from_size_align(o.slot_size, o.slot_align).unwrap())
            .unwrap();
        let t = Instant::now();
        let mut a = black_box(make());
        let bind = t.elapsed().as_nanos();
        let s = stats(&a);
        let n = s.capacity;
        self.row(
            name,
            "size",
            format_args!(
                "{n},{},{},{},{}",
                size_of_val(&a),
                s.state,
                s.directory,
                s.external
            ),
        );
        let mut live = Vec::with_capacity(n);
        let t = Instant::now();
        let first = black_box(a.try_allocate(r).unwrap());
        let cold = t.elapsed().as_nanos();
        live.push(first);
        let offset = first.addr().get() % o.slab_size;
        for i in 1..n {
            let p = a.try_allocate(r).unwrap();
            assert_eq!(p.addr().get() % o.slab_size, offset + i * o.slot_size);
            live.push(p);
        }
        for (idx, label) in [(0, "head"), (n / 2, "middle"), (n - 1, "tail")] {
            let before = stats(&a);
            // SAFETY: The sole owner is replaced before any other use.
            unsafe { a.release(live[idx], r) };
            let p = a.try_allocate(r).unwrap();
            assert_eq!(p, live[idx]);
            live[idx] = p;
            if cfg!(feature = "diagnostics") {
                let after = stats(&a);
                self.row(
                    name,
                    label,
                    format_args!(
                        "{},{},{}",
                        after.probes - before.probes,
                        after.read - before.read,
                        after.writes - before.writes
                    ),
                );
            } else {
                self.churn(name, label, &a, r, &mut live[idx]);
            }
        }
        for p in live.drain(..) {
            // SAFETY: Consume every occupied slot exactly once.
            unsafe { a.release(p, r) };
        }
        if !cfg!(feature = "diagnostics") {
            for (percent, label) in [
                (25, "prefix25"),
                (75, "prefix75"),
                (95, "prefix95"),
                (0, "empty"),
            ] {
                for _ in 0..n * percent / 100 {
                    live.push(a.try_allocate(r).unwrap());
                }
                let mut p = a.try_allocate(r).unwrap();
                self.churn(name, label, &a, r, &mut p);
                live.push(p);
                for p in live.drain(..) {
                    // SAFETY: The active prefix and most recent extra slot are all live.
                    unsafe { a.release(p, r) };
                }
            }
            for _ in 0..n {
                live.push(a.try_allocate(r).unwrap())
            }
            let mut seed = 0x51ab_5eed_u64;
            for i in 0..(n / 20).max(1) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let k = seed as usize % live.len();
                let removed = live.swap_remove(k);
                // SAFETY: The selected element is no longer in the owner list.
                unsafe { a.release(removed, r) };
                black_box(i);
            }
            let mut p = a.try_allocate(r).unwrap();
            self.churn(name, "holes95", &a, r, &mut p);
            live.push(p);
            for p in live.drain(..) {
                // SAFETY: These are exactly the remaining owners.
                unsafe { a.release(p, r) };
            }
        }
        let t = Instant::now();
        assert_eq!(a.try_trim(1).unwrap().bytes_released(), o.slab_size);
        let trim = t.elapsed().as_nanos();
        let t = Instant::now();
        let p = a.try_allocate(r).unwrap();
        let regrow = t.elapsed().as_nanos();
        // SAFETY: Single owner of the reacquired page.
        unsafe { a.release(p, r) };
        self.row(
            name,
            "cold",
            format_args!("{bind},{cold},{trim},{regrow},{offset}"),
        );
    }

    fn churn<A: Release>(
        self,
        name: &str,
        label: &str,
        a: &A,
        r: AllocRequest,
        p: &mut NonNull<u8>,
    ) {
        let old = *p;
        let pair = |p: &mut NonNull<u8>| {
            // SAFETY: The latest owner is consumed exactly once per pair.
            unsafe { a.release(black_box(*p), r) };
            *p = black_box(a.try_allocate(black_box(r)).unwrap());
        };
        for _ in 0..256 {
            pair(p)
        }
        let t = Instant::now();
        for _ in 0..4096 {
            pair(p)
        }
        let ns = t.elapsed().as_nanos() as f64 / 4096.;
        let mut releases = [0; 512];
        let mut allocs = [0; 512];
        for (f, b) in releases.iter_mut().zip(&mut allocs) {
            let t = Instant::now();
            // SAFETY: Same release/replace cycle; this is the live owner.
            unsafe { a.release(black_box(*p), r) };
            *f = t.elapsed().as_nanos();
            let t = Instant::now();
            *p = black_box(a.try_allocate(black_box(r)).unwrap());
            *b = t.elapsed().as_nanos();
        }
        assert_eq!(*p, old);
        let [a50, a95, a99] = sample(&mut allocs);
        let [f50, f95, f99] = sample(&mut releases);
        self.row(
            name,
            label,
            format_args!("{ns:.3},{a50},{a95},{a99},{f50},{f95},{f99}"),
        );
    }

    fn run<const N: usize>(self) {
        let o = self.opts;
        let mut page = Page([MaybeUninit::uninit(); 65536]);
        let start = page.0.as_ptr().addr() - (N - 1) * o.slab_size;
        macro_rules! source {
            () => {
                BufferSource::new(&mut page.0[..o.slab_size])
            };
        }
        #[cfg(feature = "old")]
        macro_rules! run {
            ($name:literal,$ty:ty,$make:expr) => {
                self.measure(
                    $name,
                    || $make.unwrap(),
                    |a| {
                        let mut s = Stats::default();
                        s.capacity = a.slot_capacity_per_page();
                        s.state = <$ty>::metadata_layout().size();
                        #[cfg(feature = "diagnostics")]
                        {
                            (s.probes, s.read) = a.work();
                        }
                        s
                    },
                )
            };
        }
        #[cfg(feature = "old")]
        {
            run!("indexed-old",Slab<Heap,N>,Slab::<_,N>::try_indexed_in(Heap,o));
            run!(
                "window-old",
                Slab<BufferSource<'_>, N>,
                Slab::<_, N>::try_in_window(source!(), start, o)
            );
        }
        #[cfg(not(feature = "old"))]
        {
            let mut b = Table([MaybeUninit::uninit(); 65536]);
            let ix = IndexedPlan::try_new(o, N)
                .unwrap()
                .directory_layout()
                .size();
            let win = WindowPlan::try_new(start, o, N)
                .unwrap()
                .directory_layout()
                .size();
            macro_rules! run {
                ($name:literal,$state:expr,$make:expr) => {
                    self.measure(
                        $name,
                        || $make.unwrap(),
                        |a| {
                            let u = a.metadata_usage();
                            let mut s = Stats::default();
                            s.capacity = u.page.slots();
                            s.directory = u.directory.size();
                            s.external = u.external_bytes;
                            s.state = $state;
                            #[cfg(feature = "diagnostics")]
                            {
                                (s.probes, s.read) = a.work();
                                s.writes = a.diagnostics().update_writes;
                            }
                            s
                        },
                    )
                };
            }
            run!(
                "indexed-inline",
                Slab::<Heap, Inline<N>>::metadata_layout().size(),
                Slab::try_indexed_in(Heap, o, Inline::<N>::new())
            );
            run!(
                "window-inline",
                WindowSlab::<BufferSource<'_>, Inline<N>>::metadata_layout().size(),
                WindowSlab::try_in_window(source!(), start, o, Inline::<N>::new())
            );
            run!(
                "indexed-borrowed",
                0,
                Slab::try_indexed_in(Heap, o, Borrowed::new(N, &mut b.0[..ix]))
            );
            run!(
                "window-borrowed",
                0,
                WindowSlab::try_in_window(source!(), start, o, Borrowed::new(N, &mut b.0[..win]))
            );
            // SAFETY: Distinct heap blocks (or stack-backed window and heap
            // metadata) with no callbacks or shared non-reentrant locks.
            run!("indexed-allocated", 0, unsafe {
                Slab::try_indexed_allocated_in(Heap, o, Allocated::new(N, Heap))
            });
            // SAFETY: Stack data and an independent heap directory.
            run!("window-allocated", 0, unsafe {
                WindowSlab::try_window_allocated_in(source!(), start, o, Allocated::new(N, Heap))
            });
        }
    }
}

fn main() {
    let arg = env::args().nth(1).unwrap();
    let stack = arg == "stack";
    let round = arg.parse().unwrap_or(0);
    let mut clock = [0; 512];
    for v in &mut clock {
        *v = black_box(Instant::now()).elapsed().as_nanos();
    }
    let [p50, p95, p99] = sample(&mut clock);
    println!("{round},0,0,0,timer,floor,{p50},{p95},{p99}");
    for (p, t) in [
        (128, 1),
        (4096, 64),
        (4096, 32),
        (4096, 16),
        (4096, 8),
        (4096, 1),
        (65536, 8),
        (65536, 1),
    ] {
        if stack && (p, t) != (4096, 1) {
            continue;
        }
        let c = Case {
            opts: SlabOptions {
                slab_size: p,
                slot_size: t,
                slot_align: t.min(16),
            },
            n: 16,
            stack,
            round,
        };
        c.run::<16>();
        if (p, t) == (4096, 1) {
            Case { n: 1, ..c }.run::<1>();
            Case { n: 256, ..c }.run::<256>();
            Case { n: 1024, ..c }.run::<1024>();
        }
    }
    if !stack && cfg!(feature = "diagnostics") {
        let o = SlabOptions {
            slab_size: 4096,
            slot_size: 1,
            slot_align: 1,
        };
        let a = Slab::try_new_in(Heap, o).unwrap();
        let r = AllocRequest::try_new(Layout::new::<u8>()).unwrap();
        let blocks = (0..3632)
            .map(|_| a.try_allocate(r).unwrap())
            .collect::<Vec<_>>();
        println!(
            "{round},4096,1,16,indexed-{},live3632,{}",
            if cfg!(feature = "old") {
                "old"
            } else {
                "inline"
            },
            a.page_count()
        );
        for p in blocks {
            // SAFETY: All held pointers are unique live allocations.
            unsafe { a.release(p, r) };
        }
    }
}
