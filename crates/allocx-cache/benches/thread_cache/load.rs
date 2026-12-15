//! Stable workloads. The same module can be copied into the historical checkout.

use core::{
    alloc::{GlobalAlloc, Layout},
    array::from_fn,
    hint::black_box,
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::{
    alloc::System,
    env,
    sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, channel, sync_channel},
    thread,
    time::{Duration, Instant},
};

use allocx_cache::ThreadCacheClass;
use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    Release,
};

const PACKET: usize = 16;
const BURST: usize = 64;
const WARM: usize = 4096;

pub(super) struct Upstream {
    audit: bool,
    allocations: AtomicUsize,
    releases: AtomicUsize,
    live: AtomicUsize,
    peak: AtomicUsize,
}

static COUNTING: Upstream = Upstream::new(true);
static PLAIN: Upstream = Upstream::new(false);

#[derive(Default)]
pub(super) struct Snapshot {
    pub retained: usize,
    pub charged: Option<usize>,
    pub credits: usize,
    pub attempts: usize,
    pub pressure_cycles: usize,
    pub prefetched: usize,
    pub bypassed: usize,
    pub rejected: usize,
}

pub(super) struct Hooks<A: 'static> {
    pub target: &'static A,
    pub capacity: usize,
    pub enter: fn(&'static A) -> bool,
    pub leave: fn(&'static A),
    pub finish: fn(&'static A),
    pub snapshot: fn(&'static A) -> Snapshot,
}

#[derive(PartialEq)]
enum Trace {
    Local,
    Mixed,
    Burst,
    Pipe,
    Idle,
}

pub(super) struct Trial {
    variant: String,
    trace: Trace,
    workers: usize,
    rounds: usize,
    pairs: usize,
    latency: bool,
    audit: bool,
}

struct Block {
    ptr: NonNull<u8>,
    request: AllocRequest,
}

// SAFETY: The producer moves the sole owner through a synchronized channel to a
// consumer using the very same Sync endpoint. No payload references are created.
unsafe impl Send for Block {}

enum Role {
    Local,
    Producer(Vec<SyncSender<[Block; PACKET]>>),
    Consumer(Receiver<[Block; PACKET]>),
}

struct Samples {
    measure: bool,
    alloc: Vec<u128>,
    release: Vec<u128>,
}

struct Span {
    start: Instant,
    end: Instant,
    samples: Samples,
}

impl Upstream {
    const fn new(audit: bool) -> Self {
        Self {
            audit,
            allocations: AtomicUsize::new(0),
            releases: AtomicUsize::new(0),
            live: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }
}

// SAFETY: System receives the exact non-zero request. Census counters don't
// control allocation, and are disabled in both throughput and latency runs.
unsafe impl Allocate for Upstream {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: AllocRequest excludes zero-sized layouts.
        let raw = unsafe { System.alloc(*request.layout()) };
        let ptr = NonNull::new(raw).ok_or_else(AllocError::exhausted)?;
        if self.audit {
            let bytes = request.layout().size();
            self.allocations.fetch_add(1, Ordering::Relaxed);
            let old = self.live.fetch_add(bytes, Ordering::Relaxed);
            self.peak.fetch_max(old + bytes, Ordering::Relaxed);
        }
        Ok(ptr)
    }
}

// SAFETY: Successful allocations all came from System, with the associated layout.
unsafe impl Release for Upstream {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: Callers return a live, unique block using its original request.
        unsafe { System.dealloc(pointer.as_ptr(), *request.layout()) };
        if self.audit {
            self.releases.fetch_add(1, Ordering::Relaxed);
            self.live
                .fetch_sub(request.layout().size(), Ordering::Relaxed);
        }
    }
}

impl Inspect for Upstream {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let _ = output.push_node("bench::System", None, parent, MemoryStats::default());
    }
}

impl Samples {
    fn new(capacity: usize) -> Self {
        Self {
            measure: capacity != 0,
            alloc: Vec::with_capacity(capacity),
            release: Vec::with_capacity(capacity),
        }
    }

    fn take(&mut self, allocator: &impl Release, request: AllocRequest) -> Block {
        let start = self.measure.then(Instant::now);
        let ptr = black_box(
            allocator
                .try_allocate(black_box(request))
                .expect("live request"),
        );
        if let Some(start) = start {
            self.alloc.push(start.elapsed().as_nanos());
        }
        Block { ptr, request }
    }

    fn give(&mut self, allocator: &impl Release, block: Block) {
        let start = self.measure.then(Instant::now);
        // SAFETY: Each Block is moved exactly once and all workers use the same endpoint.
        unsafe { allocator.release(block.ptr, block.request) };
        if let Some(start) = start {
            self.release.push(start.elapsed().as_nanos());
        }
    }

    fn print(&mut self) {
        for (name, values) in [("alloc", &mut self.alloc), ("release", &mut self.release)] {
            if !values.is_empty() {
                values.sort_unstable();
                let q = |n| values[(values.len() - 1) * n / 100];
                print!(" {name}_p50_ns={} {name}_p99_ns={}", q(50usize), q(99usize));
            }
        }
    }
}

impl Trial {
    pub fn read() -> Self {
        let mut trial = Self {
            variant: "budget".into(),
            trace: Trace::Local,
            pairs: 131072,
            workers: 1,
            rounds: 1,
            latency: false,
            audit: false,
        };
        for arg in env::args().skip(1).filter(|s| s != "--bench") {
            let (name, value) = arg.split_once('=').expect("--key=value");
            match name {
                "--variant" => trial.variant = value.into(),
                "--trace" => {
                    trial.trace = match value {
                        "local" => Trace::Local,
                        "mixed" => Trace::Mixed,
                        "burst" => Trace::Burst,
                        "pipe" => Trace::Pipe,
                        "idle" => Trace::Idle,
                        _ => panic!("expected local, mixed, burst, pipe or idle"),
                    }
                }
                "--rounds" => trial.rounds = value.parse().expect("round count"),
                "--workers" => trial.workers = value.parse().expect("worker count"),
                "--pairs" => trial.pairs = value.parse().expect("pair count"),
                "--mode" => {
                    assert!(matches!(value, "time" | "latency" | "audit"));
                    trial.latency = value == "latency";
                    trial.audit = value == "audit";
                }
                _ => panic!("unknown benchmark option: {name}"),
            }
        }
        assert!((1..=64).contains(&trial.workers));
        assert!(trial.rounds > 0 && (!trial.idle() || trial.rounds == 1));
        let unit = if trial.trace == Trace::Burst {
            BURST
        } else {
            PACKET
        };
        assert!(trial.pairs > 0 && trial.pairs.is_multiple_of(trial.workers * unit));
        trial
    }

    pub fn variant(&self) -> &str {
        &self.variant
    }

    pub fn idle(&self) -> bool {
        self.trace == Trace::Idle
    }

    pub fn classes(&self) -> [ThreadCacheClass; 2] {
        [64, 256].map(|size| {
            ThreadCacheClass::try_new(Layout::from_size_align(size, 16).expect("class layout"))
                .expect("cache class")
        })
    }

    pub fn upstream(&self) -> &'static Upstream {
        if self.audit { &COUNTING } else { &PLAIN }
    }

    pub fn system(&self) {
        self.run(Hooks {
            target: self.upstream(),
            capacity: usize::MAX,
            enter: |_| true,
            leave: |_| {},
            finish: |_| {},
            snapshot: |_| Snapshot::default(),
        });
    }

    fn roles(&self) -> Vec<Role> {
        if self.trace != Trace::Pipe {
            return (0..self.workers).map(|_| Role::Local).collect();
        }
        let mut roles = Vec::new();
        let mut senders = Vec::new();
        for _ in 0..self.workers {
            let (tx, rx) = sync_channel(4);
            senders.push(tx);
            roles.push(Role::Consumer(rx));
        }
        roles.insert(0, Role::Producer(senders));
        roles
    }

    fn work(&self, target: &impl Release, role: Role, samples: &mut Samples) {
        let [small, large] = [48, 240].map(|size| {
            AllocRequest::try_new(Layout::from_size_align(size, 16).expect("request layout"))
                .expect("request")
        });
        match role {
            Role::Local if self.trace == Trace::Burst => {
                for _ in 0..self.pairs / self.workers / BURST {
                    let blocks: [Block; BURST] =
                        from_fn(|i| samples.take(target, if i % 4 == 0 { large } else { small }));
                    for block in blocks {
                        samples.give(target, block);
                    }
                }
            }
            Role::Local => {
                for i in 0..self.pairs / self.workers {
                    let request = if self.trace == Trace::Mixed && i % 8 == 0 {
                        large
                    } else {
                        small
                    };
                    let block = samples.take(target, request);
                    samples.give(target, block);
                }
            }
            Role::Producer(senders) => {
                for sender in senders.iter().cycle().take(self.pairs / PACKET) {
                    let packet = from_fn(|_| samples.take(target, small));
                    sender.send(packet).expect("receiver alive");
                }
            }
            Role::Consumer(rx) => {
                for packet in rx {
                    for block in packet {
                        samples.give(target, block);
                    }
                }
            }
        }
    }

    pub fn run<A: Release + Sync>(&self, api: Hooks<A>) {
        assert!(!self.idle());
        for round in 0..self.rounds {
            print!("round={round} ");
            self.sample(&api);
        }
    }

    fn sample<A: Release + Sync>(&self, api: &Hooks<A>) {
        let meter = self.upstream();
        if self.audit {
            meter.allocations.store(0, Ordering::Relaxed);
            meter.releases.store(0, Ordering::Relaxed);
            meter.peak.store(0, Ordering::Relaxed);
        }
        let launch = Instant::now();
        let mut joined = 0;
        let mut samples = Samples::new(0);
        thread::scope(|scope| {
            let mut controls = Vec::new();
            let mut results = Vec::new();
            let mut handles = Vec::new();
            for role in self.roles() {
                let (ready_tx, ready_rx) = channel();
                let (go, phase) = channel();
                let (tx, rx) = channel();
                let hooks = api;
                handles.push(scope.spawn(move || {
                    let target = hooks.target;
                    let entered = (hooks.enter)(target);
                    let small =
                        AllocRequest::try_new(Layout::from_size_align(48, 16).expect("layout"))
                            .expect("request");
                    let mut warm = Samples::new(0);
                    for _ in 0..WARM {
                        let block = warm.take(target, small);
                        warm.give(target, block);
                    }
                    let ops = if matches!(role, Role::Producer(_)) {
                        self.pairs
                    } else {
                        self.pairs / self.workers
                    };
                    let mut local = Samples::new(if self.latency { ops } else { 0 });
                    ready_tx.send(entered).expect("ready signal");
                    phase.recv().expect("start");
                    let start = Instant::now();
                    self.work(target, role, &mut local);
                    let end = Instant::now();
                    tx.send(Span {
                        start,
                        end,
                        samples: local,
                    })
                    .expect("result signal");
                    phase.recv().expect("snapshot complete");
                    if entered {
                        (hooks.leave)(target);
                    }
                }));
                joined += usize::from(ready_rx.recv().expect("worker ready"));
                controls.push(go);
                results.push(rx);
            }
            let setup = launch.elapsed();
            assert_eq!(joined, controls.len().min(api.capacity));
            let before = (api.snapshot)(api.target);
            let initial = meter.allocations.load(Ordering::Relaxed);
            for control in &controls {
                control.send(()).expect("start worker");
            }
            // Monitoring samples are collected only in the untimed audit process.
            let mut retained_peak = before.retained;
            let mut charged_peak = before.charged;
            let mut spans = Vec::new();
            for rx in results {
                if self.audit {
                    loop {
                        match rx.recv_timeout(Duration::from_micros(20)) {
                            Ok(result) => {
                                spans.push(result);
                                break;
                            }
                            Err(RecvTimeoutError::Timeout) => {
                                let now = (api.snapshot)(api.target);
                                retained_peak = retained_peak.max(now.retained);
                                charged_peak = charged_peak.max(now.charged);
                            }
                            Err(RecvTimeoutError::Disconnected) => panic!("worker disconnected"),
                        }
                    }
                } else {
                    spans.push(rx.recv().expect("finished"));
                }
            }
            let start = spans
                .iter()
                .map(|span| span.start)
                .min()
                .expect("start time");
            let end = spans.iter().map(|span| span.end).max().expect("end time");
            let after = (api.snapshot)(api.target);
            if let Some(charged) = after.charged {
                assert_eq!(charged, after.retained + after.credits);
            }
            let calls = meter.allocations.load(Ordering::Relaxed) - initial;
            let shutdown = Instant::now();
            for control in controls {
                control.send(()).expect("stop worker");
            }
            // Await native thread completion, including OS TLS teardown; a scope
            // alone only guarantees the main body of each thread has returned.
            for handle in handles {
                handle.join().expect("worker joined");
            }
            (api.finish)(api.target);
            let shutdown = shutdown.elapsed();
            print!(
                "variant={} pairs={} entered={} setup_ns={} teardown_ns={} elapsed_ns={} retained={} charged={:?} credit={} reserve_attempts={}",
                self.variant,
                self.pairs,
                joined,
                setup.as_nanos(),
                shutdown.as_nanos(),
                (end - start).as_nanos(),
                after.retained,
                after.charged,
                after.credits,
                after.attempts - before.attempts
            );
            if self.audit {
                print!(
                    " pressure_cycles={} prefetched={} bypassed={} rejected={}",
                    after.pressure_cycles - before.pressure_cycles,
                    after.prefetched - before.prefetched,
                    after.bypassed - before.bypassed,
                    after.rejected - before.rejected
                );
                print!(
                    " upstream_calls={calls} upstream_start_calls={initial} peak_request_bytes={} peak_retained_sample={} peak_charged_sample={:?}",
                    meter.peak.load(Ordering::Relaxed),
                    retained_peak.max(after.retained),
                    charged_peak.max(after.charged)
                );
            }
            for span in spans {
                samples.alloc.extend(span.samples.alloc);
                samples.release.extend(span.samples.release);
            }
        });
        samples.print();
        println!();
        let clean = (api.snapshot)(api.target);
        assert_eq!(clean.retained, 0);
        assert_eq!(clean.charged.unwrap_or_default(), 0);
        assert_eq!(clean.credits, 0);
        if self.audit {
            assert_eq!(meter.live.load(Ordering::Relaxed), 0);
            assert_eq!(
                meter.allocations.load(Ordering::Relaxed),
                meter.releases.load(Ordering::Relaxed)
            );
        }
    }
}
