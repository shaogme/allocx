// Single-machine paired experiment; not a production dependency; see ../buddy-metadata.md.
use allocx_buddy as a3;
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, AllocRequest, Allocate, Release, Trim};
use allocx_source::{Extent, ExtentSource, SourceError};
use allocx_vm::{PageState, VmSource};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    env::args,
    ffi::c_void,
    hint::black_box as bb,
    mem::{MaybeUninit, size_of_val},
    process::abort,
    ptr::{NonNull, null_mut},
    slice::from_raw_parts_mut,
    time::Instant,
};

const SAMPLES: usize = 3328;
const PAIRS: usize = 16384;

fn req(n: usize, a: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(n, a).expect("benchmark precondition"))
        .expect("benchmark precondition")
}

fn rand(x: &mut u64) -> usize {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x as usize
}

fn scramble<T>(xs: &mut [T], seed: &mut u64) {
    for i in (1..xs.len()).rev() {
        xs.swap(i, rand(seed) % (i + 1));
    }
}

// Same pre-touched data addresses and lease order across all variants.
struct Region(NonNull<u8>, Layout);
impl Region {
    fn new(n: usize, a: usize) -> Self {
        let l = Layout::from_size_align(n, a).expect("benchmark precondition");
        let p = NonNull::new(unsafe { System.alloc(l) }).expect("benchmark precondition");
        unsafe { p.write_bytes(0xa5, n) };
        Self(p, l)
    }

    fn bytes(&mut self, n: usize) -> &mut [MaybeUninit<u8>] {
        assert!(n <= self.1.size());
        unsafe { from_raw_parts_mut(self.0.cast().as_ptr(), n) }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        unsafe { System.dealloc(self.0.as_ptr(), self.1) }
    }
}

struct Data {
    base: NonNull<u8>,
    available: u64,
    root: usize,
}
// SAFETY: The single running job borrows the owning fixture and creates
// exactly one Data over its aligned region. Each set bit authorizes one
// disjoint root, and all engines are dropped before fixture reuse.
unsafe impl ExtentSource for Data {
    fn try_acquire(&mut self, r: AllocRequest) -> Result<Extent, SourceError> {
        if r.layout().size() != self.root || r.layout().align() != self.root {
            return Err(SourceError::Unsupported);
        }
        if self.available == 0 {
            return Err(SourceError::Exhausted);
        }
        let i = self.available.trailing_zeros() as usize;
        self.available &= self.available - 1;
        Ok(
            unsafe { Extent::from_raw_parts(self.base.add(i * self.root), self.root, self.root) }
                .expect("benchmark precondition"),
        )
    }

    unsafe fn release_extent(&mut self, e: Extent) {
        let i = (e.base().addr().get() - self.base.addr().get()) / self.root;
        self.available |= 1 << i;
    }
}

struct Meta {
    slot: Region,
    system: bool,
    calls: Cell<usize>,
    live: Cell<Option<(NonNull<u8>, AllocRequest)>>,
}
// SAFETY: One outstanding table, with checked layout and no alias to the
// preallocated data region. Both sources stay live until the job returns.
unsafe impl Allocate for Meta {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if self.live.get().is_some() {
            return Err(AllocError::exhausted());
        }
        if r.layout().size() > self.slot.1.size() || r.layout().align() > self.slot.1.align() {
            return Err(AllocError::unsupported_layout());
        }
        self.calls.set(self.calls.get() + 1);
        let p = if self.system {
            NonNull::new(unsafe { System.alloc(*r.layout()) }).expect("benchmark precondition")
        } else {
            self.slot.0
        };
        self.live.set(Some((p, r)));
        Ok(p)
    }
}
// SAFETY: Check the exact original request and pointer before returning it.
unsafe impl Release for Meta {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        if self.live.take() != Some((p, r)) {
            abort();
        }
        if self.system {
            unsafe { System.dealloc(p.as_ptr(), *r.layout()) }
        }
    }
}

#[derive(Clone, Copy)]
struct Run {
    n: usize,
    h: u32,
    m: u32,
    name: &'static str,
    round: i32,
    mode: &'static str,
}

impl Run {
    fn root(self) -> usize {
        1 << self.h
    }

    fn row(self, what: &str, n: usize, ns: f64, extras: [usize; 3]) {
        if self.round >= 0 {
            println!(
                "{},{},{},{},{},{},{},{:.5},{},{},{}",
                self.n,
                self.h,
                self.m,
                self.name,
                self.round,
                what,
                n,
                ns,
                extras[0],
                extras[1],
                extras[2]
            );
        }
    }

    fn elapsed(self, name: &str, n: usize, t: Instant) {
        self.row(name, n, t.elapsed().as_nanos() as f64 / n as f64, [0; 3]);
    }

    fn samples(self, name: &str, mut t: Vec<usize>) {
        t.sort_unstable();
        let n = t.len();
        let q = |pct: usize| t[(n * pct).div_ceil(100) - 1];
        self.row(
            name,
            n,
            t.iter().sum::<usize>() as f64 / n as f64,
            [q(50), q(95), q(99)],
        );
    }
}

struct Fixture {
    data: Region,
    meta: Meta,
    indices: Vec<usize>,
    perm: Vec<usize>,
}

impl Fixture {
    fn new(n: usize, h: u32) -> Self {
        let mut seed = 0x7cf80b4a6c01;
        let mut perm: Vec<usize> = (0..(n << h) / 32).collect();
        scramble(&mut perm, &mut seed);
        Self {
            data: Region::new(n << h, 1 << h),
            meta: Meta {
                slot: Region::new((n << h) / 8 + 8192, 64),
                system: false,
                calls: Cell::new(0),
                live: Cell::new(None),
            },
            indices: (0..PAIRS).map(|_| rand(&mut seed)).collect(),
            perm,
        }
    }
}
// Safety across the traces: each slot owns one live block. A transfer to
// release removes that owner; it is never read again before replacement.
// Sampling and bulk loops submit exactly the same original request.
#[inline(never)]
fn hot<A: Release>(b: &A, run: Run) {
    let r = req(24, 16);
    let start = Instant::now();
    for _ in 0..PAIRS {
        let ptr = bb(b.try_allocate(bb(r)).expect("benchmark precondition"));
        unsafe { b.release(ptr, bb(r)) }
    }
    run.elapsed("hot", PAIRS, start);
    let mut alloc = Vec::with_capacity(SAMPLES);
    let mut free = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let t = Instant::now();
        let p = bb(b.try_allocate(bb(r)).expect("benchmark precondition"));
        alloc.push(t.elapsed().as_nanos() as usize);
        let t = Instant::now();
        unsafe { b.release(p, bb(r)) };
        free.push(t.elapsed().as_nanos() as usize)
    }
    run.samples("hot-alloc", alloc);
    run.samples("hot-free", free);
}

#[inline(never)]
fn random<A: Release>(b: &A, run: Run, indices: &[usize], slots: &mut [NonNull<u8>], load: usize) {
    let r = req(24, 16);
    let label = format!("rand{load}");
    let start = Instant::now();
    for &x in indices {
        let slot = &mut slots[x % slots.len()];
        unsafe { b.release(bb(*slot), bb(r)) };
        *slot = bb(b.try_allocate(bb(r)).expect("benchmark precondition"));
    }
    run.elapsed(&label, indices.len(), start);
    let mut alloc = Vec::with_capacity(SAMPLES);
    let mut free = Vec::with_capacity(SAMPLES);
    for &x in &indices[..SAMPLES] {
        let slot = &mut slots[x % slots.len()];
        let t = Instant::now();
        unsafe { b.release(bb(*slot), bb(r)) };
        free.push(t.elapsed().as_nanos() as usize);
        let t = Instant::now();
        *slot = bb(b.try_allocate(bb(r)).expect("benchmark precondition"));
        alloc.push(t.elapsed().as_nanos() as usize);
    }
    run.samples(&format!("{label}-alloc"), alloc);
    run.samples(&format!("{label}-free"), free);
}

fn tiny(b: &mut dyn Trim, run: Run, handle: usize, external: usize) {
    for size in [4, 8, 16, 24, 64] {
        for align in [4, 16] {
            let r = req(size, align);
            let n = 512;
            let mut slots = Vec::with_capacity(n);
            b.try_trim(usize::MAX).expect("benchmark precondition");
            let t = Instant::now();
            for _ in 0..n {
                slots.push(bb(b.try_allocate(bb(r)).expect("benchmark precondition")));
            }
            for &p in slots.iter().rev() {
                unsafe { b.release(bb(p), bb(r)) }
            }
            let ns = t.elapsed().as_nanos() as f64 / n as f64;
            let retained = b
                .try_trim(usize::MAX)
                .expect("benchmark precondition")
                .bytes_released();
            let waste = (size.next_power_of_two().max(align).max(1 << run.m) - size) * n;
            run.row(
                &format!("tiny-{size}-{align}"),
                n,
                ns,
                [retained + handle + external, retained, waste],
            );
        }
    }
}

#[inline(never)]
fn misc(b: &mut dyn Trim, run: Run) {
    // The occupancy series left every root on the empty list. Detach them
    // before measuring genuine first growth rather than a free root pop.
    assert_eq!(
        b.try_trim(usize::MAX)
            .expect("empty after churn")
            .blocks_released(),
        run.n
    );
    let r = req(run.root(), run.root());
    let mut full = vec![b.try_allocate(r).expect("benchmark precondition")];
    if run.n > 1 {
        let t = Instant::now();
        let p = b.try_allocate(r).expect("benchmark precondition");
        run.elapsed("first-grow", 1, t);
        full.push(p);
    }
    while full.len() < run.n {
        full.push(b.try_allocate(r).expect("benchmark precondition"));
    }
    let t = Instant::now();
    for _ in 0..SAMPLES {
        assert_eq!(bb(b.try_allocate(bb(r))), Err(AllocError::exhausted()));
    }
    run.elapsed("full-fail", SAMPLES, t);
    for &p in &full {
        unsafe { b.release(p, r) }
    }
    let t = Instant::now();
    assert_eq!(
        b.try_trim(usize::MAX)
            .expect("benchmark precondition")
            .blocks_released(),
        run.n
    );
    let p = b.try_allocate(r).expect("benchmark precondition");
    run.elapsed("trim-regrow", 1, t);
    unsafe { b.release(p, r) };
    let r = req(32, 16);
    let n = run.n * run.root() / 32;
    let mut slots = Vec::with_capacity(n);
    for _ in 0..n {
        slots.push(b.try_allocate(r).expect("benchmark precondition"));
    }
    for &p in slots.iter().step_by(2) {
        unsafe { b.release(p, r) }
    }
    // Remove known right halves from the head, middle, and tail. Continue
    // with a root-interleaved merge and account for every live block.
    for (i, label) in [(n - 1, "head"), (n / 2 + 1, "middle"), (1, "tail")] {
        let t = Instant::now();
        unsafe { b.release(slots[i], r) };
        run.elapsed(label, 1, t);
    }
    let step = n / run.n;
    let t = Instant::now();
    for offset in (1..step).step_by(2) {
        for root in 0..run.n {
            let i = root * step + offset;
            if i != 1 && i != n / 2 + 1 && i != n - 1 {
                unsafe { b.release(slots[i], r) }
            }
        }
    }
    run.elapsed("interleave", n / 2 - 3, t);
    let t = Instant::now();
    for _ in 0..SAMPLES {
        let p = bb(b.try_allocate(bb(r)).expect("benchmark precondition"));
        unsafe { b.release(p, bb(r)) }
    }
    run.elapsed("low", SAMPLES, t);
    b.try_trim(usize::MAX).expect("benchmark precondition");
}

#[inline(never)]
fn exercise<A: Trim>(b: &mut A, run: Run, indices: &[usize], perm: &[usize], external: usize) {
    let handle = size_of_val(b);
    run.row("layout", 1, 0., [handle, external, run.root() * run.n]);
    if run.mode == "stack" {
        bb(&*b);
        return;
    }
    if run.mode == "tiny" {
        tiny(b, run, handle, external);
        return;
    }
    hot(b, run);
    if run.mode == "probe" {
        return;
    }
    let r = req(24, 16);
    let n = perm.len();
    let mut slots = Vec::with_capacity(n);
    for _ in 0..n {
        slots.push(b.try_allocate(r).expect("benchmark precondition"));
    }
    let mut live: Vec<_> = perm.iter().map(|&i| slots[i]).collect();
    for load in [95, 75, 25] {
        for p in live.drain(n * load / 100..) {
            unsafe { b.release(p, r) }
        }
        random(b, run, indices, &mut live, load);
    }
    for p in live {
        unsafe { b.release(p, r) }
    }
    if run.mode == "all" {
        misc(b, run);
    }
}

type Job = fn(&mut Fixture, Run);
#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    m: u32,
    job: Job,
}

impl Case {
    fn new(name: &'static str, m: u32, job: Job) -> Self {
        Self { name, m, job }
    }
}

macro_rules! bench {
    ($f:ident,$run:ident,$m:ident,$code:ident,$policy:expr,$ext:expr,$src:expr) => {{
        let g = $m::Geometry::try_new(
            $m::BuddyOptions {
                root_order: $run.h,
                min_order: $run.m,
            },
            $run.n,
        )
        .expect("benchmark precondition");
        let start = Instant::now();
        for _ in 0..256 {
            bb(bb(g)
                .metadata_plan::<$m::$code>()
                .expect("benchmark precondition"));
        }
        $run.elapsed("plan", 256, start);
        let plan = g
            .metadata_plan::<$m::$code>()
            .expect("benchmark precondition");
        let ext = if $ext { plan.layout.size() } else { 0 };
        let input = $policy;
        let src = $src;
        let start = Instant::now();
        let mut b = $m::Buddy::try_new_in(src, bb(g), input).expect("benchmark precondition");
        bb(&b);
        $run.elapsed("construct", 1, start);
        let u = b.metadata_usage();
        assert_eq!(u.reserved_bytes, plan.layout.size());
        assert_eq!(u.external_bytes, ext);
        assert_eq!(u.active_roots, 1);
        $run.row(
            "account",
            1,
            0.,
            [u.control_bytes, u.reserved_bytes, u.handle_bytes],
        );
        exercise(&mut b, $run, &$f.indices, &$f.perm, ext);
        #[cfg(feature = "diagnostics")]
        $run.row(
            "steps",
            1,
            0.,
            [b.lookup_branches(), b.membership_checks(), b.live_blocks()],
        );
        assert_eq!(b.live_blocks(), 0);
        let start = Instant::now();
        drop(b);
        $run.elapsed("drop", 1, start);
    }};
}

macro_rules! data {
    ($f:ident,$r:ident) => {
        Data {
            base: $f.data.0,
            available: (1 << $r.n) - 1,
            root: $r.root(),
        }
    };
}

macro_rules! native {
    ($v:ident,$m:ident,$n:expr,$b:expr,$k:expr) => {{
        $v.push(Case::new(concat!(stringify!($m), "-in"), 4, |f, r| {
            bench!(
                f,
                r,
                $m,
                Native,
                $m::Inline::<$n, $b, $k>::new(),
                false,
                data!(f, r)
            );
        }));
        $v.push(Case::new(concat!(stringify!($m), "-borrow"), 4, |f, r| {
            let g = $m::Geometry::try_new(
                $m::BuddyOptions {
                    root_order: r.h,
                    min_order: r.m,
                },
                r.n,
            )
            .expect("benchmark precondition");
            let n = g
                .metadata_plan::<$m::Native>()
                .expect("benchmark precondition")
                .layout
                .size();
            bench!(
                f,
                r,
                $m,
                Native,
                $m::Borrowed::<$m::Native>::new(f.meta.slot.bytes(n)),
                true,
                data!(f, r)
            );
        }));
        $v.push(Case::new(concat!(stringify!($m), "-pool"), 4, |f, r| {
            f.meta.system = false;
            bench!(
                f,
                r,
                $m,
                Native,
                $m::Allocated::<_>::new(&f.meta),
                true,
                data!(f, r)
            );
        }));
        $v.push(Case::new(concat!(stringify!($m), "-sys"), 4, |f, r| {
            f.meta.system = true;
            bench!(
                f,
                r,
                $m,
                Native,
                $m::Allocated::<_>::new(&f.meta),
                true,
                data!(f, r)
            );
        }));
    }};
}

macro_rules! old {
    ($v:ident,$name:literal,$n:expr,$b:expr) => {{
        $v.push(Case::new($name, 4, |f, r| {
            let opts = a0::BuddyOptions {
                root_order: r.h,
                min_order: 4,
            };
            let t = Instant::now();
            let mut b = a0::Buddy::<_, $n, $b>::try_growing_in(data!(f, r), bb(opts))
                .expect("benchmark precondition");
            bb(&b);
            r.elapsed("construct", 1, t);
            exercise(&mut b, r, &f.indices, &f.perm, 0);
            assert_eq!(b.live_blocks(), 0);
            let t = Instant::now();
            drop(b);
            r.elapsed("drop", 1, t);
        }));
    }};
}

macro_rules! matrix {
    ($n:expr,$h:expr,$b:expr,$k:expr) => {{
        let mut v = Vec::new();
        old!(v, "a0-tuned", $n, $b);
        if $n == 1 && $h <= 16 {
            old!(v, "a0-default", 1, 1024);
        }
        native!(v, a1, $n, $b, 64);
        native!(v, a2, $n, $b, $k);
        native!(v, a3, $n, $b, $k);
        v.push(Case::new("a4-32", 4, |f, r| {
            bench!(
                f,
                r,
                a3,
                Index32,
                a3::Inline::<$n, $b, $k, a3::Index32>::new(),
                false,
                data!(f, r)
            );
        }));
        if (($n as usize) << ($h - 4)) <= 65535 {
            v.push(Case::new("a4-16", 4, |f, r| {
                bench!(
                    f,
                    r,
                    a3,
                    Index16,
                    a3::Inline::<$n, $b, $k, a3::Index16>::new(),
                    false,
                    data!(f, r)
                );
            }));
        }
        v
    }};
}

unsafe extern "C" {
    fn highwater(f: extern "C" fn(*mut c_void) -> *mut c_void, p: *mut c_void) -> usize;
}

struct Stack<'a> {
    fixture: &'a mut Fixture,
    run: Run,
    job: Job,
}

extern "C" fn callback(p: *mut c_void) -> *mut c_void {
    // SAFETY: highwater runs exactly one callback and joins it before
    // returning. The creator does not access this fixture until after join.
    let s = unsafe { &mut *p.cast::<Stack>() };
    (s.job)(s.fixture, s.run);
    null_mut()
}

fn series((n, h): (usize, u32), mut v: Vec<Case>, mode: &'static str, rounds: i32, selected: &str) {
    v.retain(|j| selected.is_empty() || selected.split(',').any(|name| name == j.name));
    if v.is_empty() {
        return;
    }
    let mut f = Fixture::new(n, h);
    let mut seed = 0xe5605423c783707f ^ n as u64 ^ h as u64;
    let mut order = v.clone();
    if mode == "stack" {
        for &Case { name, m, job } in &v {
            let r = Run {
                n,
                h,
                m,
                name,
                round: -1,
                mode,
            };
            let mut s = Stack {
                fixture: &mut f,
                run: r,
                job,
            };
            let high = unsafe { highwater(callback, (&mut s as *mut Stack).cast()) };
            Run { round: 0, ..r }.row("stack", 1, 0., [high, 0, 0]);
        }
        return;
    }
    for round in -3..rounds {
        if round < 0 || round as usize % v.len() == 0 {
            scramble(&mut order, &mut seed);
        }
        order.rotate_left(1);
        for &Case { name, m, job } in &order {
            f.meta.calls.set(0);
            let r = Run {
                n,
                h,
                m,
                name,
                round,
                mode,
            };
            job(&mut f, r);
            assert!(f.meta.live.get().is_none());
            let calls = f.meta.calls.get();
            assert_eq!(
                calls,
                usize::from(name.ends_with("-pool") || name.ends_with("-sys"))
            );
            r.row("metadata-calls", 1, 0., [calls, 0, 0]);
        }
    }
}

fn main() {
    let args: Vec<_> = args().collect();
    let mode = match args[1].as_str() {
        "stack" => "stack",
        "probe" => "probe",
        "gates" => "gates",
        "tiny" => "tiny",
        "extra" => "extra",
        _ => "all",
    };
    let rounds: i32 = args[2].parse().expect("benchmark precondition");
    let selected = args.get(3).map(String::as_str).unwrap_or("");
    println!("roots,H,m,stage,round,metric,count,ns,a,b,c");
    if mode == "tiny" {
        let mut v = Vec::new();
        native!(v, a3, 8, 64, 9);
        v.push(Case::new("a4-small32", 3, |f, r| {
            bench!(
                f,
                r,
                a3,
                Index32,
                a3::Inline::<8, 128, 10, a3::Index32>::new(),
                false,
                data!(f, r)
            );
        }));
        v.push(Case::new("a4-small16", 2, |f, r| {
            bench!(
                f,
                r,
                a3,
                Index16,
                a3::Inline::<8, 256, 11, a3::Index16>::new(),
                false,
                data!(f, r)
            );
        }));
        series((8, 12), v, mode, rounds, selected);
        return;
    }
    if mode == "extra" {
        let mut v = Vec::new();
        v.push(Case::new("vm-a0-tuned", 4, |f, r| {
            let mut rec = [PageState::ReservedFree; 256];
            let src = VmSource::try_new(256 * 4096, &mut rec).expect("benchmark precondition");
            let start = Instant::now();
            let mut b = a0::Buddy::<_, 4, 1024>::try_growing_in(
                src,
                a0::BuddyOptions {
                    root_order: r.h,
                    min_order: 4,
                },
            )
            .expect("benchmark precondition");
            bb(&b);
            r.elapsed("construct", 1, start);
            exercise(&mut b, r, &f.indices, &f.perm, 0);
            let start = Instant::now();
            drop(b);
            r.elapsed("drop", 1, start);
        }));
        v.push(Case::new("vm-a3-in", 4, |f, r| {
            let mut rec = [PageState::ReservedFree; 256];
            let src = VmSource::try_new(256 * 4096, &mut rec).expect("benchmark precondition");
            bench!(
                f,
                r,
                a3,
                Native,
                a3::Inline::<4, 1024, 13>::new(),
                false,
                src
            );
        }));
        series((4, 16), v, "all", rounds, selected);
        let mut v = Vec::new();
        v.push(Case::new("buf-a0-tuned", 4, |f, r| {
            let src = BufferSource::new(f.data.bytes(r.root()));
            let start = Instant::now();
            let mut b = a0::Buddy::<_, 1, 64>::try_growing_in(
                src,
                a0::BuddyOptions {
                    root_order: r.h,
                    min_order: 4,
                },
            )
            .expect("benchmark precondition");
            bb(&b);
            r.elapsed("construct", 1, start);
            exercise(&mut b, r, &f.indices, &f.perm, 0);
            let start = Instant::now();
            drop(b);
            r.elapsed("drop", 1, start);
        }));
        v.push(Case::new("buf-a3-in", 4, |f, r| {
            let src = BufferSource::new(f.data.bytes(r.root()));
            bench!(f, r, a3, Native, a3::Inline::<1, 64, 9>::new(), false, src);
        }));
        series((1, 12), v, "all", rounds, selected);

        return;
    }
    if mode == "stack" || mode == "all" {
        let mut v = Vec::new();
        v.push(Case::new("large-borrow", 4, |f, r| {
            let g = a3::Geometry::try_new(
                a3::BuddyOptions {
                    root_order: r.h,
                    min_order: 4,
                },
                r.n,
            )
            .expect("benchmark precondition");
            let n = g
                .metadata_plan::<a3::Native>()
                .expect("benchmark precondition")
                .layout
                .size();
            bench!(
                f,
                r,
                a3,
                Native,
                a3::Borrowed::<a3::Native>::new(f.meta.slot.bytes(n)),
                true,
                data!(f, r)
            );
        }));
        v.push(Case::new("large-pool", 4, |f, r| {
            f.meta.system = false;
            bench!(
                f,
                r,
                a3,
                Native,
                a3::Allocated::<_>::new(&f.meta),
                true,
                data!(f, r)
            );
        }));
        series(
            (2, 24),
            v,
            if mode == "stack" { "stack" } else { "probe" },
            rounds,
            selected,
        );
    }
    for round in 0..rounds {
        let r = Run {
            n: 0,
            h: 0,
            m: 0,
            name: "overhead",
            round,
            mode,
        };
        let mut x = Vec::with_capacity(SAMPLES);
        for _ in 0..SAMPLES {
            let t = Instant::now();
            bb(());
            x.push(t.elapsed().as_nanos() as usize)
        }
        r.samples("clock", x);
    }
    series((1, 12), matrix!(1, 12, 64, 9), mode, rounds, selected);
    series((1, 16), matrix!(1, 16, 1024, 13), mode, rounds, selected);
    series((4, 16), matrix!(4, 16, 1024, 13), mode, rounds, selected);
    series((8, 16), matrix!(8, 16, 1024, 13), mode, rounds, selected);
    series((8, 20), matrix!(8, 20, 16384, 17), mode, rounds, selected);
}
