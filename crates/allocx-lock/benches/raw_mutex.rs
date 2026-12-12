use allocx_lock::{FifoRawMutex, RawMutex};
use core::hint::spin_loop;
use std::{
    env,
    process::exit,
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
    vec::Vec,
};

#[cfg(feature = "bench-instrumentation")]
use allocx_lock::BenchmarkCounters;
#[cfg(feature = "bench-instrumentation")]
use std::sync::{atomic::AtomicU64, mpsc};

struct Options {
    threads: usize,
    critical_spins: usize,
    iterations: usize,
}

enum BenchPlan {
    Matrix { iterations: usize },
    Single(Options),
    LateArrival { waiters: usize, iterations: usize },
}

#[cfg(feature = "bench-instrumentation")]
struct WaiterLatency {
    position: usize,
    latency_ns: u64,
}

struct WorkerResult {
    latencies_ns: Vec<u64>,
    cpu_time: Option<Duration>,
}

struct ScenarioMetrics {
    latencies_ns: Vec<u64>,
    wall_time: Duration,
    cpu_time: Option<Duration>,
    peak_active_call_demand: usize,
}

trait BenchLock: Send + Sync + 'static {
    const ALGORITHM: &'static str;

    fn new() -> Self;

    fn lock(&self);

    fn try_lock(&self) -> bool;

    fn unlock(&self);

    #[cfg(feature = "bench-instrumentation")]
    fn reset_benchmark_counters();

    #[cfg(feature = "bench-instrumentation")]
    fn benchmark_counters() -> BenchmarkCounters;
}

impl BenchLock for RawMutex {
    const ALGORITHM: &'static str = "lifo";

    fn new() -> Self {
        RawMutex::new()
    }

    fn lock(&self) {
        // SAFETY: Benchmark workers pair each acquisition with one unlock.
        unsafe { RawMutex::lock(self) };
    }

    fn try_lock(&self) -> bool {
        // SAFETY: Benchmark callers only attempt acquisition while this thread does not own it.
        unsafe { RawMutex::try_lock(self) }
    }

    fn unlock(&self) {
        // SAFETY: The benchmark caller owns the lock acquired through this adapter.
        unsafe { RawMutex::unlock(self) };
    }

    #[cfg(feature = "bench-instrumentation")]
    fn reset_benchmark_counters() {
        RawMutex::reset_benchmark_counters();
    }

    #[cfg(feature = "bench-instrumentation")]
    fn benchmark_counters() -> BenchmarkCounters {
        RawMutex::benchmark_counters()
    }
}

impl BenchLock for FifoRawMutex {
    const ALGORITHM: &'static str = "fifo";

    fn new() -> Self {
        FifoRawMutex::new()
    }

    fn lock(&self) {
        // SAFETY: Benchmark workers pair each acquisition with one unlock.
        unsafe { FifoRawMutex::lock(self) };
    }

    fn try_lock(&self) -> bool {
        // SAFETY: Benchmark callers only attempt acquisition while this thread does not own it.
        unsafe { FifoRawMutex::try_lock(self) }
    }

    fn unlock(&self) {
        // SAFETY: The benchmark caller owns the lock acquired through this adapter.
        unsafe { FifoRawMutex::unlock(self) };
    }

    #[cfg(feature = "bench-instrumentation")]
    fn reset_benchmark_counters() {
        FifoRawMutex::reset_benchmark_counters();
    }

    #[cfg(feature = "bench-instrumentation")]
    fn benchmark_counters() -> BenchmarkCounters {
        FifoRawMutex::benchmark_counters()
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct Timespec {
    seconds: i64,
    nanoseconds: i64,
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn clock_gettime(clock_id: i32, time: *mut Timespec) -> i32;
}

fn main() {
    let options = match parse_options() {
        Ok(BenchPlan::Single(options)) => Vec::from([options]),
        Ok(BenchPlan::Matrix { iterations }) => {
            let mut scenarios = Vec::with_capacity(12);
            for threads in [1, 2, 4, 8] {
                for critical_spins in [0, 32, 256] {
                    scenarios.push(Options {
                        threads,
                        critical_spins,
                        iterations,
                    });
                }
            }
            scenarios
        }
        Ok(BenchPlan::LateArrival {
            waiters,
            iterations,
        }) => {
            #[cfg(feature = "bench-instrumentation")]
            {
                run_late_arrival_scenario::<RawMutex>(waiters, iterations);
                run_late_arrival_scenario::<FifoRawMutex>(waiters, iterations);
                return;
            }
            #[cfg(not(feature = "bench-instrumentation"))]
            {
                let _ = (waiters, iterations);
                eprintln!("late-arrival mode requires --features bench-instrumentation");
                exit(2);
            }
        }
        Err(error) => {
            eprintln!("{error}");
            exit(2);
        }
    };

    for options in options {
        let is_try_lock_case = options.threads == 1 && options.critical_spins == 0;
        let iterations = options.iterations;
        run_lock_scenario::<RawMutex>(&options);
        run_lock_scenario::<FifoRawMutex>(&options);
        if is_try_lock_case {
            run_try_lock_scenario::<RawMutex>(iterations);
            run_try_lock_scenario::<FifoRawMutex>(iterations);
        }
    }
}

fn parse_options() -> Result<BenchPlan, &'static str> {
    let mut threads = None;
    let mut critical_spins = None;
    let mut late_arrival = None;
    let mut iterations = 10_000;

    for argument in env::args().skip(1) {
        if argument == "--bench" {
            continue;
        }
        let Some((key, value)) = argument.split_once('=') else {
            return Err("expected --threads=N, --spins=N, --late-arrival=N, or --iterations=N");
        };
        let parsed = value
            .parse::<usize>()
            .map_err(|_| "invalid numeric option")?;
        match key {
            "--threads" => threads = Some(parsed),
            "--spins" => critical_spins = Some(parsed),
            "--iterations" => iterations = parsed,
            "--late-arrival" => late_arrival = Some(parsed),
            _ => {
                return Err("expected --threads=N, --spins=N, --late-arrival=N, or --iterations=N");
            }
        }
    }

    if let Some(waiters) = late_arrival {
        if threads.is_some() || critical_spins.is_some() {
            return Err("late-arrival cannot be combined with threads or spins");
        }
        if waiters == 0 || iterations == 0 {
            return Err("late-arrival and iterations must be positive");
        }
        return Ok(BenchPlan::LateArrival {
            waiters,
            iterations,
        });
    }

    match (threads, critical_spins) {
        (Some(threads), Some(critical_spins)) if threads > 0 && iterations > 0 => {
            Ok(BenchPlan::Single(Options {
                threads,
                critical_spins,
                iterations,
            }))
        }
        (None, None) if iterations > 0 => Ok(BenchPlan::Matrix { iterations }),
        _ => Err("threads and iterations must be positive; spins may be zero"),
    }
}

fn run_lock_scenario<L: BenchLock>(options: &Options) {
    #[cfg(feature = "bench-instrumentation")]
    L::reset_benchmark_counters();

    let lock = Arc::new(L::new());
    let barrier = Arc::new(Barrier::new(options.threads + 1));
    let active_requests = Arc::new(AtomicUsize::new(0));
    let peak_queue_demand = Arc::new(AtomicUsize::new(0));
    let mut workers = Vec::with_capacity(options.threads);

    for _ in 0..options.threads {
        let worker_lock = Arc::clone(&lock);
        let worker_barrier = Arc::clone(&barrier);
        let worker_active = Arc::clone(&active_requests);
        let worker_peak = Arc::clone(&peak_queue_demand);
        let iterations = options.iterations;
        let critical_spins = options.critical_spins;

        workers.push(thread::spawn(move || {
            let mut latencies_ns = Vec::with_capacity(iterations);
            worker_barrier.wait();
            let cpu_start = thread_cpu_time();

            for _ in 0..iterations {
                let active = worker_active.fetch_add(1, Ordering::Relaxed) + 1;
                worker_peak.fetch_max(active.saturating_sub(1), Ordering::Relaxed);
                let started = Instant::now();
                worker_lock.lock();
                latencies_ns.push(duration_ns(started.elapsed()));
                for _ in 0..critical_spins {
                    spin_loop();
                }
                worker_lock.unlock();
                worker_active.fetch_sub(1, Ordering::Relaxed);
            }

            WorkerResult {
                latencies_ns,
                cpu_time: cpu_start.and_then(|started| {
                    thread_cpu_time().map(|finished| finished.saturating_sub(started))
                }),
            }
        }));
    }

    let wall_start = Instant::now();
    barrier.wait();
    let mut latencies_ns = Vec::with_capacity(options.threads * options.iterations);
    let mut total_cpu_time = Duration::ZERO;
    let mut cpu_time_available = true;

    for (worker_index, worker) in workers.into_iter().enumerate() {
        match worker.join() {
            Ok(mut result) => {
                report_worker_tail_latency(worker_index, &mut result.latencies_ns);
                latencies_ns.extend(result.latencies_ns);
                if let Some(cpu_time) = result.cpu_time {
                    total_cpu_time = total_cpu_time.saturating_add(cpu_time);
                } else {
                    cpu_time_available = false;
                }
            }
            Err(_) => {
                eprintln!("benchmark worker panicked");
                exit(1);
            }
        }
    }

    let wall_time = wall_start.elapsed();
    let mut metrics = ScenarioMetrics {
        latencies_ns,
        wall_time,
        cpu_time: cpu_time_available.then_some(total_cpu_time),
        peak_active_call_demand: peak_queue_demand.load(Ordering::Relaxed),
    };
    report_scenario::<L>("lock_unlock", options, &mut metrics);
}

fn run_try_lock_scenario<L: BenchLock>(iterations: usize) {
    #[cfg(feature = "bench-instrumentation")]
    L::reset_benchmark_counters();

    let lock = L::new();
    let mut latencies_ns = Vec::with_capacity(iterations);
    let cpu_start = thread_cpu_time();
    let wall_start = Instant::now();

    for _ in 0..iterations {
        let started = Instant::now();
        let acquired = lock.try_lock();
        latencies_ns.push(duration_ns(started.elapsed()));
        assert!(acquired);
        lock.unlock();
    }

    let options = Options {
        threads: 1,
        critical_spins: 0,
        iterations,
    };
    report_worker_tail_latency(0, &mut latencies_ns);
    let mut metrics = ScenarioMetrics {
        latencies_ns,
        wall_time: wall_start.elapsed(),
        cpu_time: cpu_start
            .and_then(|started| thread_cpu_time().map(|finished| finished.saturating_sub(started))),
        peak_active_call_demand: 0,
    };
    report_scenario::<L>("try_lock", &options, &mut metrics);
}

#[cfg(feature = "bench-instrumentation")]
fn run_late_arrival_scenario<L: BenchLock>(waiters: usize, iterations: usize) {
    L::reset_benchmark_counters();
    let mut latencies = Vec::with_capacity((waiters + 1) * iterations);
    let mut first_enqueued = Vec::with_capacity(iterations);
    let mut last_initial = Vec::with_capacity(iterations);
    let mut late_arrival = Vec::with_capacity(iterations);
    let started = Instant::now();
    let release_at = Arc::new(AtomicU64::new(0));

    for _ in 0..iterations {
        let lock = Arc::new(L::new());
        // SAFETY: The main thread owns the lock until all waiters have entered its queue.
        lock.lock();
        let mut workers = Vec::with_capacity(waiters + 1);

        for position in 0..waiters {
            let (worker, ready) = spawn_late_arrival_waiter(
                Arc::clone(&lock),
                position,
                started,
                Arc::clone(&release_at),
            );
            workers.push(worker);
            ready
                .recv()
                .expect("waiter starts before queue confirmation");
            wait_for_queue_depth::<L>(position + 1);
        }

        let (worker, ready) = spawn_late_arrival_waiter::<L>(
            Arc::clone(&lock),
            waiters,
            started,
            Arc::clone(&release_at),
        );
        workers.push(worker);
        ready
            .recv()
            .expect("late waiter starts before queue confirmation");
        wait_for_queue_depth::<L>(waiters + 1);

        release_at.store(duration_ns(started.elapsed()), Ordering::Release);
        // SAFETY: The main thread still owns the lock acquired above.
        lock.unlock();
        for worker in workers {
            let result = worker.join().expect("late-arrival worker completes");
            if result.position == 0 {
                first_enqueued.push(result.latency_ns);
            }
            if result.position + 1 == waiters {
                last_initial.push(result.latency_ns);
            }
            if result.position == waiters {
                late_arrival.push(result.latency_ns);
            }
            latencies.push(result.latency_ns);
        }
    }

    latencies.sort_unstable();
    first_enqueued.sort_unstable();
    last_initial.sort_unstable();
    late_arrival.sort_unstable();
    println!(
        "algorithm={} mode=late_arrival waiters={waiters} rounds={iterations} samples={} wall_ms={:.3} all_p50_ns={} all_p99_ns={} all_p99_9_ns={} all_max_ns={}",
        L::ALGORITHM,
        latencies.len(),
        started.elapsed().as_secs_f64() * 1_000.0,
        percentile(&latencies, 500),
        percentile(&latencies, 990),
        percentile(&latencies, 999),
        latencies.last().copied().unwrap_or(0),
    );
    report_latency_distribution("first_enqueued", &first_enqueued);
    report_latency_distribution("last_initial", &last_initial);
    report_latency_distribution("late_arrival", &late_arrival);
    let counters = L::benchmark_counters();
    println!(
        "wait_calls={} wake_calls={} queue_depth_peak={} queue_depth_end={}",
        counters.wait_calls, counters.wake_calls, counters.queue_depth_peak, counters.queue_depth,
    );
}

#[cfg(feature = "bench-instrumentation")]
fn spawn_late_arrival_waiter<L: BenchLock>(
    lock: Arc<L>,
    position: usize,
    benchmark_started: Instant,
    release_at: Arc<AtomicU64>,
) -> (thread::JoinHandle<WaiterLatency>, mpsc::Receiver<()>) {
    let (ready, started) = mpsc::channel();
    let worker = thread::spawn(move || {
        ready
            .send(())
            .expect("main thread waits for queue confirmation");
        lock.lock();
        let acquired_ns = duration_ns(benchmark_started.elapsed());
        let released_ns = release_at.load(Ordering::Acquire);
        let latency_ns = acquired_ns.saturating_sub(released_ns);
        lock.unlock();
        WaiterLatency {
            position,
            latency_ns,
        }
    });
    (worker, started)
}

#[cfg(feature = "bench-instrumentation")]
fn wait_for_queue_depth<L: BenchLock>(expected: usize) {
    while L::benchmark_counters().queue_depth < expected {
        thread::yield_now();
    }
}

#[cfg(feature = "bench-instrumentation")]
fn report_latency_distribution(label: &str, latencies: &[u64]) {
    println!(
        "{label}_p50_ns={} {label}_p99_ns={} {label}_p99_9_ns={} {label}_max_ns={}",
        percentile(latencies, 500),
        percentile(latencies, 990),
        percentile(latencies, 999),
        latencies.last().copied().unwrap_or(0),
    );
}

fn report_worker_tail_latency(worker: usize, latencies_ns: &mut [u64]) {
    latencies_ns.sort_unstable();
    println!(
        "worker={worker} acquire_p99_ns={} acquire_p99_9_ns={} acquire_max_ns={}",
        percentile(latencies_ns, 990),
        percentile(latencies_ns, 999),
        latencies_ns.last().copied().unwrap_or(0),
    );
}

fn report_scenario<L: BenchLock>(mode: &str, options: &Options, metrics: &mut ScenarioMetrics) {
    metrics.latencies_ns.sort_unstable();
    let operations = options.threads * options.iterations;
    let throughput = operations as f64 / metrics.wall_time.as_secs_f64();
    let p50 = percentile(&metrics.latencies_ns, 500);
    let p99 = percentile(&metrics.latencies_ns, 990);
    let p999 = percentile(&metrics.latencies_ns, 999);
    let max = metrics.latencies_ns.last().copied().unwrap_or(0);
    let cpu_ms = metrics
        .cpu_time
        .map(|duration| duration.as_secs_f64() * 1_000.0)
        .map_or_else(|| "unavailable".to_owned(), |value| format!("{value:.3}"));

    println!(
        "algorithm={} mode={mode} threads={} spins={} iterations={} ops_per_sec={throughput:.0} wall_ms={:.3} cpu_ms={cpu_ms} p50_ns={p50} p99_ns={p99} p99_9_ns={p999} max_ns={max} peak_active_call_demand={}",
        L::ALGORITHM,
        options.threads,
        options.critical_spins,
        options.iterations,
        metrics.wall_time.as_secs_f64() * 1_000.0,
        metrics.peak_active_call_demand,
    );

    #[cfg(feature = "bench-instrumentation")]
    report_counts(L::benchmark_counters());
}

#[cfg(feature = "bench-instrumentation")]
fn report_counts(counters: BenchmarkCounters) {
    println!(
        "wait_calls={} wake_calls={} queue_depth_peak={} queue_depth_end={}",
        counters.wait_calls, counters.wake_calls, counters.queue_depth_peak, counters.queue_depth,
    );
}

fn percentile(values: &[u64], percentile: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values[(values.len() - 1) * percentile / 1_000]
}

fn duration_ns(duration: Duration) -> u64 {
    duration.as_nanos().min(u64::MAX as u128) as u64
}

#[cfg(target_os = "linux")]
fn thread_cpu_time() -> Option<Duration> {
    const THREAD_CPU_CLOCK: i32 = 3;
    let mut time = Timespec {
        seconds: 0,
        nanoseconds: 0,
    };
    // SAFETY: `time` points to writable storage of the POSIX timespec layout for this Linux ABI.
    let result = unsafe { clock_gettime(THREAD_CPU_CLOCK, &mut time) };
    (result == 0).then(|| {
        Duration::from_nanos(
            (time.seconds as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(time.nanoseconds as u64),
        )
    })
}

#[cfg(not(target_os = "linux"))]
fn thread_cpu_time() -> Option<Duration> {
    None
}
