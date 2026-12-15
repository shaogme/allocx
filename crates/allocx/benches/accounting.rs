use std::{
    alloc::{GlobalAlloc, Layout, System},
    env,
    fs::read_to_string,
    hint::{black_box, spin_loop},
    mem::{align_of, size_of},
    ptr::NonNull,
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};

use allocx::{
    core::{AllocError, AllocRequest, Allocate, Release},
    quota::{Quota, QuotaLimits, ShardedQuota, Watermarks},
    stats::{AtomicStats, PeakMode, Stats},
    sync::{AllocMutex, SpinLock},
};

#[cfg(all(feature = "thread-cache", not(target_arch = "x86")))]
use allocx::cache::{OwnerRegistry, ThreadCacheClass, ThreadCacheStorage};

const LANES: usize = 8;
const ROUNDS: usize = 7;
const VARIANTS: usize = 11;
const WARMUP: usize = 500;

struct Heap;

type QuotaTable = ShardedQuota<Heap, LANES>;
type StatsTable = AtomicStats<Heap, LANES>;
type Combined = AtomicStats<QuotaTable, LANES>;

struct Trial {
    workers: usize,
    pairs: usize,
    round: usize,
    spec: AllocRequest,
    next: Option<AllocRequest>,
}

struct ProbeRun {
    ok: usize,
    written: usize,
    failed: usize,
    elapsed: u128,
}

struct Measurements {
    samples: Vec<u128>,
    cpu_ns: Option<u64>,
    started: Instant,
    stopped: Instant,
    rejected: usize,
}

// SAFETY: The benchmark passes valid nonempty requests directly to System.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: Layout is valid and nonzero.
        NonNull::new(unsafe { System.alloc(*request.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: Only the original exact owner is passed back to System.
unsafe impl Release for Heap {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: Pointer and layout were acquired from the System domain.
        unsafe { System.dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

impl Trial {
    fn pair(&self, alloc: &impl Release) -> bool {
        let Ok(ptr) = alloc.try_allocate(self.spec) else {
            return false;
        };
        black_box(ptr);
        if let Some(next) = self.next {
            // SAFETY: The block is unique and uninitialized.
            let result = unsafe { alloc.try_resize(ptr, self.spec, next, &[]) };
            if let Ok(new) = result {
                // SAFETY: Resize transferred the owner and changed the layout.
                unsafe { alloc.release(black_box(new), next) };
                return true;
            }
        }
        // SAFETY: A failed resize preserves the old unique owner and request.
        unsafe { alloc.release(ptr, self.spec) };
        self.next.is_none()
    }

    fn measure<A: Release + Send>(&self, label: &str, select: impl Fn(usize) -> A) {
        self.measure_with(label, select, || {});
    }

    fn measure_with<A: Release + Send>(
        &self,
        label: &str,
        select: impl Fn(usize) -> A,
        setup: impl Fn() + Sync,
    ) {
        let cpu = env::var_os("ALLOCX_CPU").is_some();
        let barrier = Barrier::new(self.workers);
        let mut results = thread::scope(|scope| {
            let mut handles = Vec::new();
            for worker in 0..self.workers {
                let lane = select(worker % LANES);
                let start = &barrier;
                let setup = &setup;
                handles.push(scope.spawn(move || {
                    setup();
                    let mut samples = Vec::with_capacity(self.pairs);
                    for _ in 0..WARMUP {
                        black_box(self.pair(&lane));
                    }
                    let mut rejected = 0;
                    start.wait();
                    let before = cpu.then(thread_cpu_ns).flatten();
                    let started = Instant::now();
                    for _ in 0..self.pairs {
                        let tick = Instant::now();
                        if self.pair(&lane) {
                            samples.push(tick.elapsed().as_nanos());
                        } else {
                            rejected += 1;
                        }
                    }
                    let stopped = Instant::now();
                    let cpu_ns = before.and_then(|first| thread_cpu_ns()?.checked_sub(first));
                    Measurements {
                        samples,
                        started,
                        stopped,
                        cpu_ns,
                        rejected,
                    }
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("worker"))
                .collect::<Vec<_>>()
        });
        if cpu {
            for (worker, r) in results.iter().enumerate() {
                eprintln!(
                    "cpu,{label},{},{},{worker},{}",
                    self.round,
                    self.workers,
                    r.cpu_ns
                        .map_or_else(|| String::from("unavailable"), |ns| ns.to_string())
                );
            }
        }
        let started = results.iter().map(|r| r.started).min().expect("worker");
        let stopped = results.iter().map(|r| r.stopped).max().expect("worker");
        let elapsed = stopped.duration_since(started).as_nanos().max(1);
        let rejected: usize = results.iter().map(|r| r.rejected).sum();
        let mut samples: Vec<_> = results.drain(..).flat_map(|r| r.samples).collect();
        samples.sort_unstable();
        let rate = samples.len() as u128 * 1_000_000_000 / elapsed;
        let percentile = |permille: usize| {
            samples
                .get((samples.len() * permille).div_ceil(1000).saturating_sub(1))
                .copied()
                .unwrap_or(0)
        };
        println!(
            "{label},{},{},{},{},{},{},{},{},{},{}",
            self.round,
            self.workers,
            self.spec.layout().size(),
            samples.len(),
            rejected,
            rate,
            percentile(500),
            percentile(990),
            percentile(999),
            percentile(1000)
        );
    }

    fn probe(&self, marks: Watermarks, limits: QuotaLimits) {
        let q = QuotaTable::try_new(Heap, limits, marks).expect("quota");
        let a = Combined::try_new(q, PeakMode::Off).expect("stats");
        let start = Barrier::new(self.workers + 1);
        let done = AtomicBool::new(false);
        let idle = parameter("ALLOCX_IDLE_SPINS", 0);
        let probe = thread::scope(|scope| {
            let mut handles = Vec::new();
            for worker in 0..self.workers {
                let lane = a.quota_lane(worker % LANES).expect("lane");
                let barrier = &start;
                let stop = &done;
                handles.push(scope.spawn(move || {
                    for _ in 0..WARMUP {
                        black_box(self.pair(&lane));
                    }
                    barrier.wait();
                    let mut success = 0_usize;
                    let mut failed = 0_usize;
                    while !stop.load(Ordering::Acquire) {
                        if self.pair(&lane) {
                            success += 1;
                        } else {
                            failed += 1;
                        }
                    }
                    (success, failed)
                }));
            }
            let mut ok = 0_usize;
            start.wait();
            let started = Instant::now();
            for _ in 0..self.pairs {
                for _ in 0..idle {
                    spin_loop();
                }
                if let Ok(snapshot) = black_box(a.try_snapshot()) {
                    ok += 1;
                    let stats = snapshot.stats();
                    let live = stats.live_requested_bytes().expect("bytes");
                    let blocks = stats.live_blocks().expect("blocks");
                    assert!(live <= limits.max_live_bytes() && blocks <= limits.max_live_blocks());
                    if self.next.is_none() {
                        assert_eq!(live, self.spec.layout().size() * blocks);
                    }
                }
            }
            done.store(true, Ordering::Release);
            let elapsed = started.elapsed().as_nanos();
            let (written, failed) = handles
                .into_iter()
                .map(|h| h.join().expect("worker"))
                .fold((0, 0), |(s, f), (x, y)| (s + x, f + y));
            ProbeRun {
                ok,
                written,
                failed,
                elapsed,
            }
        });
        assert_eq!(
            a.try_snapshot().expect("idle").stats().live_blocks(),
            Some(0)
        );
        println!(
            "{},{},{},{},{},{},{},{}",
            self.round,
            self.workers,
            idle,
            self.pairs,
            probe.ok,
            probe.written,
            probe.failed,
            probe.elapsed
        );
    }

    #[cfg(all(feature = "thread-cache", not(target_arch = "x86")))]
    fn cache(&self, index: usize, limits: QuotaLimits, marks: Watermarks) {
        static OWNERS: OwnerRegistry<Heap, 1, 1, 64> = OwnerRegistry::new();
        static STORAGE: ThreadCacheStorage<Heap, 1, 1> = ThreadCacheStorage::new();
        let cache = STORAGE.get().unwrap_or_else(|| {
            let class = ThreadCacheClass::try_new(Layout::from_size_align(64, 16).expect("layout"))
                .expect("class");
            STORAGE
                .try_init_in(&Heap, [class], &OWNERS, None, Default::default())
                .unwrap_or_else(|_| panic!("cache init"))
        });
        let setup = || {
            cache
                .try_register_current_thread()
                .expect("worker registration");
        };
        match index {
            0 => self.measure_with("cache", |_| cache, setup),
            1 => {
                let a = AllocMutex::new(Stats::new(Quota::new(cache, limits)));
                self.measure_with("cache-mutex", |_| &a, setup);
            }
            _ => {
                let q = ShardedQuota::<_, LANES>::try_new(cache, limits, marks).expect("quota");
                let a = AtomicStats::<_, LANES>::try_new(q, PeakMode::Off).expect("stats");
                self.measure_with("cache-combined", |i| a.quota_lane(i).expect("lane"), setup);
                assert_eq!(
                    a.try_snapshot().expect("idle").stats().live_blocks(),
                    Some(0)
                );
            }
        }
    }

    fn run(&self, index: usize, limits: QuotaLimits, marks: Watermarks) {
        match index {
            0 => self.measure("bare", |_| &Heap),
            1 => {
                let a = SpinLock::new(Stats::new(Quota::new(Heap, limits)));
                self.measure("spin", |_| &a);
            }
            2 => {
                let a = AllocMutex::new(Stats::new(Quota::new(Heap, limits)));
                self.measure("mutex", |_| &a);
            }
            3 | 4 => {
                let global = index == 3;
                let a = QuotaTable::try_new(
                    Heap,
                    limits,
                    if global { Watermarks::GLOBAL } else { marks },
                )
                .expect("quota");
                self.measure(if global { "global" } else { "sharded" }, |i| {
                    a.lane(i).expect("lane")
                });
                assert_eq!(a.try_snapshot().expect("idle").live_blocks(), 0);
            }
            5..=7 => {
                let mode = if index == 7 {
                    PeakMode::Exact
                } else {
                    PeakMode::Off
                };
                let a = StatsTable::try_new(Heap, mode).expect("stats");
                let name = match index {
                    5 => "stats-same",
                    6 => "stats",
                    _ => "peak",
                };
                self.measure(name, |i| {
                    a.lane(if index == 5 { 0 } else { i }).expect("lane")
                });
                assert_eq!(
                    a.try_snapshot().expect("idle").stats().live_blocks(),
                    Some(0)
                );
            }
            _ => {
                let q = QuotaTable::try_new(Heap, limits, marks).expect("quota");
                let mode = if index == 10 {
                    PeakMode::Exact
                } else {
                    PeakMode::Off
                };
                let a = Combined::try_new(q, mode).expect("stats");
                let name = match index {
                    8 => "combined",
                    9 => "same",
                    _ => "combined-peak",
                };
                self.measure(name, |i| {
                    a.quota_lane(if index == 9 { 0 } else { i }).expect("lane")
                });
                assert_eq!(
                    a.try_snapshot().expect("idle").stats().live_blocks(),
                    Some(0)
                );
            }
        }
    }
}

// Linux-only optional diagnostics, in a separate run from latency measurements.
fn thread_cpu_ns() -> Option<u64> {
    read_to_string("/proc/thread-self/schedstat")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn parameter(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn request(bytes: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, 16).expect("layout")).expect("nonempty")
}

fn main() {
    let pairs = parameter("ALLOCX_PAIRS", 10000);
    let bytes = parameter("ALLOCX_BYTES", 64);
    let resize = parameter("ALLOCX_RESIZE", 0);
    let limits = QuotaLimits::new(
        parameter("ALLOCX_BUDGET", 1024 * 1024),
        parameter("ALLOCX_BLOCKS", 1024),
    );
    let marks = if limits.max_live_bytes() < 65536 || limits.max_live_blocks() < 128 {
        Watermarks::new(QuotaLimits::new(0, 0), limits)
    } else {
        Watermarks::new(QuotaLimits::new(16384, 32), QuotaLimits::new(65536, 128))
    };
    eprintln!(
        "lanes={LANES} quota={} stats={} combined={} align={} warmup={WARMUP} resize={resize}",
        size_of::<QuotaTable>(),
        size_of::<StatsTable>(),
        size_of::<Combined>(),
        align_of::<Combined>()
    );
    let probe = env::var_os("ALLOCX_PROBE").is_some();
    if probe {
        println!("round,workers,idle_spins,probes,available,pairs,failed,elapsed_ns");
    } else {
        println!("variant,round,workers,bytes,success,failed,pairs_s,p50_ns,p99_ns,p999_ns,max_ns");
    }
    for workers in [1, 2, 4, 8, 12] {
        for round in 0..ROUNDS {
            let trial = Trial {
                workers,
                pairs,
                round,
                spec: request(bytes),
                next: (resize != 0).then(|| request(resize)),
            };
            if probe {
                trial.probe(marks, limits);
                continue;
            }
            #[cfg(all(feature = "thread-cache", not(target_arch = "x86")))]
            if env::var_os("ALLOCX_CACHE").is_some() {
                for j in 0..3 {
                    trial.cache((j + round) % 3, limits, marks);
                }
                continue;
            }
            for j in 0..VARIANTS {
                trial.run((j + round * 5) % VARIANTS, limits, marks);
            }
        }
    }
}
