//! LiveSlot consumer paths, separate from slab_ops geometry and diagnostics.

#[path = "slab/pool.rs"]
mod pool;

use std::{
    env,
    hint::black_box,
    io::{Error, Result},
    mem::MaybeUninit,
    num::NonZeroUsize,
    process::ExitCode,
    result::Result as CoreResult,
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload, pin_current_worker,
};
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, LiveSlot, Release, ResizeRange, Trim,
};
use allocx_slab::{Allocated, Borrowed, Inline, Slab, WindowSlab};
use pool::Pool;

const LIMIT: usize = Pool::limit();
const PAGE: usize = Pool::page_size();

const RAW: u8 = 0;
const CHECKED: u8 = 1;
const VALUE: u8 = 2;
const ITEMS: usize = 128;

struct ValueOnly<'a, A>(&'a A);

// SAFETY: The wrapper preserves its endpoint, allocation contracts and domain.
unsafe impl<A: Release> Allocate for ValueOnly<'_, A> {
    fn try_allocate(&self, goal: AllocGoal) -> CoreResult<LiveBlock, AllocError> {
        self.0.try_allocate(goal)
    }
}

// SAFETY: The original live record is forwarded unchanged to the same domain.
unsafe impl<A: Release> Release for ValueOnly<'_, A> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The caller supplies the unique current record for this domain.
        unsafe { self.0.release(current) };
    }
}

struct Trace {
    goals: [AllocGoal; 4],
    bytes: [usize; 4],
    seed: u64,
    ceiling: Option<NonZeroUsize>,
}

impl Trace {
    fn new(seed: u64, sizes: [usize; 4], ceiling: Option<NonZeroUsize>) -> Self {
        Self {
            goals: sizes.map(|size| {
                let req = Pool::request(size, 8);
                ceiling.map_or(req.exact(), |end| {
                    req.with_ceiling(end.get())
                        .expect("valid benchmark trajectory")
                })
            }),
            bytes: sizes.map(|size| if ceiling.is_some() { 25 } else { size }),
            seed,
            ceiling,
        }
    }

    fn marker(&self, i: usize) -> u8 {
        self.seed.wrapping_add(i as u64) as u8
    }

    fn digest(&self) -> u64 {
        (0..ITEMS).fold(0, |digest, i| Pool::mix(digest, self.marker(i).into()))
    }
}

fn issue<const ROUTE: u8, A: Release + ?Sized>(
    endpoint: &A,
    goal: AllocGoal,
    trace: &Trace,
    slot: &mut LiveSlot,
) {
    match ROUTE {
        VALUE => {
            *slot = LiveSlot::from_record(
                endpoint
                    .try_allocate(goal)
                    .expect("valid benchmark trajectory"),
            )
        }
        CHECKED => slot
            .try_allocate_with(endpoint, goal)
            .expect("valid benchmark trajectory"),
        _ => {
            // SAFETY: The previous iteration retired the slot. The ceiling is
            // the same validated argument used to construct this trace's goal.
            unsafe { endpoint.try_allocate_into(goal.request(), trace.ceiling, slot) }
                .expect("valid benchmark trajectory");
        }
    }
}

fn retire<const ROUTE: u8, A: Release + ?Sized>(endpoint: &A, slot: &mut LiveSlot) {
    // SAFETY: Each iteration retires its sole record, from this same endpoint.
    unsafe {
        if ROUTE == VALUE {
            endpoint.release(slot.take().expect("valid benchmark trajectory"));
        } else {
            endpoint.release_from(slot);
        }
    }
}

fn inspect(ref_record: &LiveBlock, request: AllocRequest, bytes: usize) {
    assert_eq!(ref_record.request(), request);
    assert_eq!(ref_record.granted_len(), bytes);
    assert!(ref_record.pointer().addr().get().is_multiple_of(8));
}

#[inline(never)]
fn batch<const ROUTE: u8, const VERIFY: bool, A: Release + ?Sized>(
    endpoint: &A,
    trace: &Trace,
    iterations: usize,
) -> Datum {
    let mut slot = LiveSlot::new();
    let goals = black_box(trace.goals);
    let bytes = black_box(trace.bytes);
    let mut digest = 0;
    for _ in 0..iterations {
        digest = 0;
        for i in 0..ITEMS {
            let j = i & 3;
            issue::<ROUTE, A>(endpoint, goals[j], trace, &mut slot);
            if VERIFY {
                inspect(
                    slot.as_record().expect("valid benchmark trajectory"),
                    goals[j].request(),
                    bytes[j],
                );
            }
            let ptr = slot.pointer().expect("valid benchmark trajectory");
            // SAFETY: This is the unique issued slot and bytes[j] is within
            // its authorization; the class/padding case is checked separately.
            let value = unsafe {
                let last = ptr.add(bytes[j] - 1);
                last.write(black_box(trace.marker(i)));
                black_box(last).read()
            };
            retire::<ROUTE, A>(endpoint, &mut slot);
            if VERIFY {
                assert!(slot.is_empty());
            }
            digest = Pool::mix(digest, value.into());
        }
    }
    Datum {
        units_per_iter: ITEMS as u64,
        digest,
    }
}

fn require(condition: bool, message: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::other(message))
    }
}

fn route<const ROUTE: u8, const DYNAMIC: bool, A: Release>(
    config: &BenchConfig,
    out: &mut Output,
    spec: &Workload<'_>,
    endpoint: &A,
    trace: &Trace,
) -> Result<()> {
    let opaque = black_box(endpoint as &dyn Release);
    let checked = if DYNAMIC {
        batch::<ROUTE, true, _>(opaque, trace, 1)
    } else {
        batch::<ROUTE, true, _>(endpoint, trace, 1)
    };
    require(checked.digest == spec.expected.digest, "live-slot digest")?;
    if config.inputs().stage == Stage::Verify {
        return out.check(spec, checked);
    }
    out.execute(
        config,
        spec,
        |_| Err(Error::other("absolute track has no paired reference")),
        |n| {
            Ok(if DYNAMIC {
                batch::<ROUTE, false, _>(opaque, trace, n)
            } else {
                batch::<ROUTE, false, _>(endpoint, trace, n)
            })
        },
    )
}

fn workload(id: &'static str, allocator: &'static str, trace: &Trace) -> Workload<'static> {
    Workload {
        id,
        lane: Stage::Timing,
        seed: trace.seed,
        items: ITEMS as u64,
        unit: "pair",
        setup: "one slot, 128 allocate/touch-last/retire pairs; validation and cleanup outside timing",
        allocator,
        trace_digest: trace.bytes.into_iter().fold(trace.seed, Pool::mix),
        expected: Datum {
            units_per_iter: ITEMS as u64,
            digest: trace.digest(),
        },
        comparison: Comparison::Absolute,
    }
}

fn routes(config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
    let fixed = Trace::new(seed, [24; 4], None);
    let mixed = Trace::new(seed, [8, 17, 24, 32], None);
    let granted = Trace::new(seed, [17; 4], NonZeroUsize::new(31));
    for (id, (allocator, trace)) in [
        ("slab.dyn-raw.v1", ("indexed.dyn-raw", &fixed)),
        ("slab.static-raw.v1", ("indexed.static-raw", &fixed)),
        ("slab.dyn-checked.v1", ("indexed.dyn-checked", &fixed)),
        ("slab.dyn-value.v1", ("indexed.dyn-value", &fixed)),
        ("slab.dyn-default.v1", ("indexed.dyn-default", &fixed)),
        ("slab.dyn-mixed.v1", ("indexed.dyn-raw", &mixed)),
        ("slab.dyn-ceiling.v1", ("indexed.dyn-raw", &granted)),
        ("slab.window-dyn.v1", ("window.dyn-raw", &fixed)),
    ] {
        let spec = workload(id, allocator, trace);
        if config.inputs().stage == Stage::Plan {
            out.plan(config, &spec)?;
            continue;
        }
        let pool = Pool::new(16384, 1);
        let options = Pool::options(if trace.ceiling.is_some() { 25 } else { 32 }, 8, 16384);
        if allocator == "window.dyn-raw" {
            let start = pool.start();
            let mut slab = WindowSlab::try_in_window(pool, start, options, Inline::<1>::new())
                .expect("valid benchmark trajectory");
            route::<RAW, true, _>(config, out, &spec, &slab, trace)?;
            require(Pool::live(&slab, 16384) == 0, "no users remain")?;
            require(
                slab.try_trim(usize::MAX)
                    .expect("trim idle page")
                    .blocks_released()
                    == 1,
                "retained page was returned",
            )?;
            Pool::close(slab.try_into_parts());
        } else {
            let mut slab = Slab::try_indexed_in(pool, options, Inline::<1>::new())
                .expect("valid benchmark trajectory");
            match allocator {
                "indexed.static-raw" => route::<RAW, false, _>(config, out, &spec, &slab, trace)?,
                "indexed.dyn-checked" => {
                    route::<CHECKED, true, _>(config, out, &spec, &slab, trace)?
                }
                "indexed.dyn-value" => route::<VALUE, true, _>(config, out, &spec, &slab, trace)?,
                "indexed.dyn-default" => {
                    let wrapper = ValueOnly(&slab);
                    route::<RAW, true, _>(config, out, &spec, &wrapper, trace)?;
                }
                _ => route::<RAW, true, _>(config, out, &spec, &slab, trace)?,
            }
            require(Pool::live(&slab, 16384) == 0, "no users remain")?;
            require(
                slab.try_trim(usize::MAX)
                    .expect("trim idle page")
                    .blocks_released()
                    == 1,
                "retained page was returned",
            )?;
            Pool::close(slab.try_into_parts());
        }
    }
    Ok(())
}

#[repr(align(128))]
struct Table([MaybeUninit<u8>; 16384]);

fn complete(
    config: &BenchConfig,
    out: &mut Output,
    spec: &Workload<'_>,
    mut workload: impl FnMut(usize) -> Datum,
) -> Result<()> {
    let actual = workload(1);
    require(
        actual.digest == spec.expected.digest,
        "dynamic workload digest",
    )?;
    if config.inputs().stage == Stage::Verify {
        out.check(spec, actual)
    } else {
        out.execute(
            config,
            spec,
            |_| Err(Error::other("absolute track has no paired reference")),
            |n| Ok(workload(n)),
        )
    }
}

fn cross(
    config: &BenchConfig,
    out: &mut Output,
    spec: &Workload<'_>,
    endpoint: &dyn Release,
    slots_per_page: usize,
) -> Result<()> {
    let endpoint = black_box(endpoint);
    let goal = Pool::request(24, 8).exact();
    let mut slots: Vec<_> = (0..slots_per_page * spec.items as usize)
        .map(|_| {
            LiveSlot::from_record(
                endpoint
                    .try_allocate(goal)
                    .expect("valid benchmark trajectory"),
            )
        })
        .collect();
    let original: Vec<_> = slots
        .iter()
        .enumerate()
        .map(|(i, slot)| {
            let pointer = slot.pointer().expect("prefilled slot");
            // SAFETY: One marker in each distinct live record.
            unsafe { pointer.write(i as u8) };
            pointer
        })
        .collect();
    let mut targets: Vec<_> = (0..spec.items as usize).collect();
    let mut seed = spec.seed;
    for i in (1..targets.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        targets.swap(i, (seed >> 32) as usize % (i + 1));
    }
    let result = complete(config, out, spec, |iterations| {
        let mut digest = 0;
        for _ in 0..iterations {
            digest = 0;
            for &i in &targets {
                let slot = &mut slots[i * slots_per_page + (i % slots_per_page)];
                retire::<RAW, _>(endpoint, slot);
                // SAFETY: The sole hole is now vacant and the request is exact.
                unsafe { endpoint.try_allocate_into(goal.request(), None, slot) }
                    .expect("valid benchmark trajectory");
                let pointer = slot.pointer().expect("refilled slot");
                // SAFETY: Restore byte zero of the newly issued record.
                unsafe { pointer.write((i * slots_per_page + i % slots_per_page) as u8) };
                digest = Pool::mix(digest, 1);
            }
        }
        Datum {
            units_per_iter: spec.items,
            digest,
        }
    });
    let mut intact = true;
    for (i, mut slot) in slots.into_iter().enumerate() {
        let pointer = slot.pointer().expect("current slot");
        // SAFETY: All live slots have an initialized marker, including the replacements.
        intact &= pointer == original[i] && unsafe { pointer.read() } == i as u8;
        inspect(
            slot.as_record().expect("valid benchmark trajectory"),
            goal.request(),
            24,
        );
        retire::<RAW, _>(endpoint, &mut slot);
    }
    require(intact, "cross-page replacement moved or lost a marker")?;
    result
}

#[inline(never)]
fn renew(endpoint: &dyn Release, slot: &mut LiveSlot, iterations: usize) -> Datum {
    let goals = black_box([Pool::request(17, 8).exact(), Pool::request(24, 8).exact()]);
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 1,
    }];
    for _ in 0..iterations {
        for goal in goals {
            // SAFETY: This slot is live and exclusive, and one initialized
            // byte survives at the same offset without a surviving borrow.
            unsafe {
                endpoint.try_resize(
                    slot.as_record_mut().expect("valid benchmark trajectory"),
                    goal,
                    &ranges,
                )
            }
            .expect("valid benchmark trajectory");
        }
    }
    Datum {
        units_per_iter: 2,
        digest: slot
            .as_record()
            .expect("valid benchmark trajectory")
            .granted_len() as u64,
    }
}

fn additional(config: &BenchConfig, out: &mut Output, seed: u64, pages: usize) -> Result<()> {
    for (id, allocator) in [
        ("slab.dyn-partial.v1", "indexed.partial"),
        ("slab.dyn-cross.v1", "indexed.inline32"),
        ("slab.dyn-sole-hole.v1", "indexed.sole-hole"),
        ("slab.dyn-borrowed.v1", "indexed.borrowed"),
        ("slab.dyn-allocated.v1", "indexed.allocated"),
        ("slab.dyn-window-cross.v1", "window.inline32"),
        ("slab.dyn-cold.v1", "indexed.cold-trim"),
        ("slab.dyn-renew.v1", "indexed.same-slot-renew"),
    ] {
        let multi = matches!(
            allocator,
            "indexed.inline32" | "indexed.borrowed" | "indexed.allocated" | "window.inline32"
        );
        let n = if multi { pages } else { 1 };
        let trace = Trace::new(seed, [24; 4], None);
        let mut spec = workload(id, allocator, &trace);
        if multi || allocator == "indexed.sole-hole" {
            spec.items = n as u64;
            spec.unit = "replacement";
            spec.setup = "full pages; seeded page order; release/refill the only hole";
            spec.expected = Datum {
                units_per_iter: n as u64,
                digest: (0..n).fold(0, |digest, _| Pool::mix(digest, 1)),
            };
        } else if allocator == "indexed.cold-trim" {
            spec.items = 1;
            spec.unit = "cycle";
            spec.setup = "grow a page from empty, issue/retire one slot, then trim the page";
            spec.expected = Datum {
                units_per_iter: 1,
                digest: PAGE as u64,
            };
        } else if allocator == "indexed.same-slot-renew" {
            spec.items = 2;
            spec.unit = "renewal";
            spec.setup = "one live slot; exact 24→17→24 B; preserve one initialized byte in place";
            spec.expected = Datum {
                units_per_iter: 2,
                digest: 24,
            };
        } else {
            spec.setup = "one anchored page remains partial; 128 allocate/touch-last/retire pairs";
        }
        if config.inputs().stage == Stage::Plan {
            out.plan(config, &spec)?;
            continue;
        }
        let pool = Pool::new(PAGE, n);
        let options = Pool::options(32, 8, PAGE);
        let start = pool.start();
        let mut table = Table([MaybeUninit::uninit(); 16384]);
        match allocator {
            "window.inline32" => {
                let slab = WindowSlab::try_in_window(pool, start, options, Inline::<LIMIT>::new())
                    .expect("valid benchmark trajectory");
                cross(config, out, &spec, &slab, slab.slot_capacity_per_page())?;
                Pool::close(slab.try_into_parts());
            }
            "indexed.borrowed" => {
                let slab = Slab::try_indexed_in(pool, options, Borrowed::new(n, &mut table.0))
                    .expect("valid benchmark trajectory");
                cross(config, out, &spec, &slab, slab.slot_capacity_per_page())?;
                require(
                    Pool::close(slab.try_into_parts()).into_buffer().len() == table.0.len(),
                    "borrowed directory returned",
                )?;
            }
            "indexed.allocated" => {
                // SAFETY: HostSystem independently owns the metadata allocation;
                // the page supplier cannot alias it or reenter this endpoint.
                let slab = unsafe {
                    Slab::try_indexed_allocated_in(pool, options, Allocated::new(n, HostSystem))
                }
                .expect("valid benchmark trajectory");
                cross(config, out, &spec, &slab, slab.slot_capacity_per_page())?;
                Pool::close(slab.try_into_parts());
            }
            "indexed.sole-hole" => {
                let slab = Slab::try_indexed_in(pool, options, Inline::<1>::new())
                    .expect("single-page directory");
                cross(config, out, &spec, &slab, slab.slot_capacity_per_page())?;
                Pool::close(slab.try_into_parts());
            }
            "indexed.inline32" => {
                let slab = Slab::try_indexed_in(pool, options, Inline::<LIMIT>::new())
                    .expect("valid benchmark trajectory");
                cross(config, out, &spec, &slab, slab.slot_capacity_per_page())?;
                Pool::close(slab.try_into_parts());
            }
            _ => {
                let mut slab = Slab::try_indexed_in(pool, options, Inline::<1>::new())
                    .expect("valid benchmark trajectory");
                let mut slot = LiveSlot::new();
                let goal = Pool::request(24, 8).exact();
                if allocator == "indexed.cold-trim" {
                    complete(config, out, &spec, |iterations| {
                        let mut digest = 0;
                        for _ in 0..iterations {
                            let endpoint = black_box(&slab as &dyn Release);
                            slot.try_allocate_with(endpoint, goal)
                                .expect("valid benchmark trajectory");
                            retire::<RAW, _>(endpoint, &mut slot);
                            digest = slab
                                .try_trim(1)
                                .expect("valid benchmark trajectory")
                                .bytes_released() as u64;
                        }
                        Datum {
                            units_per_iter: 1,
                            digest,
                        }
                    })?;
                } else {
                    slot.try_allocate_with(&slab, goal)
                        .expect("valid benchmark trajectory");
                    let endpoint = black_box(&slab as &dyn Release);
                    if allocator == "indexed.partial" {
                        route::<RAW, true, _>(config, out, &spec, &slab, &trace)?;
                    } else {
                        let base = slot.pointer().expect("valid benchmark trajectory");
                        // SAFETY: Byte zero is inside this uniquely owned slot.
                        unsafe { base.write(42) };
                        complete(config, out, &spec, |n| renew(endpoint, &mut slot, n))?;
                        require(slot.pointer() == Some(base), "same-slot renewal moved")?;
                        inspect(
                            slot.as_record().expect("valid benchmark trajectory"),
                            goal.request(),
                            24,
                        );
                        // SAFETY: Read byte zero from the new record. The
                        // renewal retained the initialized byte at offset zero.
                        require(
                            unsafe { slot.pointer().expect("renewed slot").read() } == 42,
                            "renewal lost marker",
                        )?;
                    }
                    retire::<RAW, _>(endpoint, &mut slot);
                }
                require(slot.is_empty(), "slot not retired")?;
                Pool::close(slab.try_into_parts());
            }
        }
    }
    Ok(())
}

fn run() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py run -p allocx-slab --variant dyn --out <fresh-path>");
        return Ok(());
    };
    let input = config.inputs();
    if cfg!(any(feature = "diagnostics", feature = "inspect-ext")) {
        return Err(Error::other(
            "use a registered slab_dyn feature combination",
        ));
    }
    if input.stage == Stage::Identity {
        if cfg!(feature = "diagnostic-events") {
            println!("1,allocx-slab,slab_dyn,dyn-events,window-events");
        } else {
            println!("1,allocx-slab,slab_dyn,dyn,window");
        }
        return Ok(());
    }
    if input.threads != 1
        || input.cpus.len() != 1
        || input.part != "all"
        || !input.params.is_empty()
    {
        return Err(Error::other(
            "slab_dyn requires one CPU, part all, no parameters",
        ));
    }
    pin_current_worker(input.cpus[0])?;
    let mut out = Output::open(&config)?;
    for &seed in &input.seeds {
        routes(&config, &mut out, seed)?;
        let pages = match (input.size.as_str(), input.items) {
            ("smoke", None) => 4,
            ("small", None) => LIMIT,
            ("custom", Some(n @ 2..=LIMIT)) => n,
            _ => return Err(Error::other("use smoke, small or 2..=32 pages")),
        };
        additional(&config, &mut out, seed, pages)?;
    }
    out.finish()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}
