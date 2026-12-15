//! Closed-loop accounting cost, deliberately excluding the backing allocator.
//! Compare one owner at the same O(bytes,blocks)+S cut to a small, serialized
//! three-phase reference. The reference does not have book diagnostics.
use std::{
    env,
    hint::black_box,
    sync::{Barrier, Mutex},
    thread,
    time::{Duration, Instant},
};

use allocx::{
    core::{BudgetCharge, BudgetHold, BudgetPort, Endpoint},
    quota::{BudgetLimits, SharedBook},
};

const LATENCY: usize = 512;
const BYTES: usize = 64;
const STAGE: usize = 96;

#[derive(Default)]
struct State {
    bytes: usize,
    blocks: usize,
    pending: usize,
    transient: usize,
}

struct Reference {
    state: Mutex<State>,
    limit: usize,
}

struct Sample {
    iterations: usize,
    ns: f64,
    median: u128,
    tail: u128,
}

impl Reference {
    fn operation(&self) {
        {
            let mut state = self.state.lock().expect("admit");
            assert!(state.bytes + BYTES <= self.limit * BYTES);
            assert!(state.blocks < self.limit);
            assert!(state.transient + STAGE <= self.limit * STAGE);
            state.bytes += BYTES;
            state.blocks += 1;
            state.transient += STAGE;
            state.pending += BYTES;
        }
        {
            let mut state = self.state.lock().expect("settle");
            state.pending -= BYTES;
            state.transient -= STAGE;
        }
        let mut state = self.state.lock().expect("release");
        state.bytes -= BYTES;
        state.blocks -= 1;
    }
}

fn sample(workers: usize, period: Duration, op: &(impl Sync + Fn())) -> Sample {
    let barrier = Barrier::new(workers);
    let mut times = Vec::with_capacity(LATENCY * workers);
    let mut count = 0;
    let mut elapsed = Duration::ZERO;
    thread::scope(|scope| {
        let mut tasks = Vec::with_capacity(workers);
        let barrier = &barrier;
        for _ in 0..workers {
            tasks.push(scope.spawn(move || {
                let mut latency = [0; LATENCY];
                let mut n = 0;
                barrier.wait();
                let start = Instant::now();
                while start.elapsed() < period {
                    for _ in 0..32 {
                        op();
                        n += 1;
                    }
                }
                let time = start.elapsed();
                barrier.wait();
                for value in &mut latency {
                    let start = Instant::now();
                    op();
                    *value = start.elapsed().as_nanos();
                }
                ((n, time), latency)
            }));
        }
        for task in tasks {
            let ((n, time), latency) = task.join().expect("worker");
            count += n;
            elapsed = elapsed.max(time);
            times.extend(latency);
        }
    });
    times.sort_unstable();
    Sample {
        iterations: count,
        ns: elapsed.as_nanos() as f64 / count as f64,
        median: times[times.len() / 2],
        tail: times[times.len() * 99 / 100],
    }
}

fn run(workers: usize, period: Duration) {
    let reference = Reference {
        state: Mutex::new(State::default()),
        limit: workers,
    };
    let book = SharedBook::<1>::new(
        BudgetLimits::unlimited()
            .with_overlap(workers * BYTES, workers)
            .with_transient(workers * STAGE),
    );
    let port = book.bind::<Endpoint>().expect("owner");
    let resource = BudgetCharge::overlap(BYTES, 1);
    let vector = resource
        .checked_add(BudgetCharge::transient(STAGE))
        .expect("small vector");
    let a = || sample(workers, period, &|| reference.operation());
    let b = || {
        sample(workers, period, &|| {
            let issued = port.try_hold(black_box(vector)).expect("all workers fit");
            issued.commit(resource);
            // SAFETY: This synthetic resource is retired by its unique claimant.
            unsafe { port.release(resource) };
        })
    };
    a();
    b();
    for i in 0..72 {
        let order = if i < 12 {
            "AA"
        } else if i % 2 == 0 {
            "AB"
        } else {
            "BA"
        };
        let (left, right) = match order {
            "AA" => (a(), a()),
            "AB" => (a(), b()),
            _ => {
                let first = b();
                (a(), first)
            }
        };
        println!(
            "workers{workers} {order} {} {} {} {} {} {} {} {}",
            left.iterations,
            right.iterations,
            left.ns,
            right.ns,
            left.median,
            right.median,
            left.tail,
            right.tail
        );
    }
    book.stop_admission();
    assert!(book.is_drained());
    let state = book.snapshot();
    let baseline = reference.state.lock().expect("drained");
    assert_eq!(
        baseline.bytes + baseline.blocks + baseline.transient + baseline.pending,
        0
    );
    eprintln!(
        "workers={workers} peak O={}/{} S={} denied={}",
        state.overlap.peak_charged,
        state.blocks.peak_charged,
        state.transient.peak_charged,
        state.overlap.rejected
    );
}

fn main() {
    let ms = env::var("BUDGET_MS")
        .map_or(50, |s| s.parse::<u64>().expect("milliseconds"))
        .max(50);
    for workers in [1, 4, 8, 16] {
        if env::var("BUDGET_WORKERS").is_ok_and(|filter| filter != workers.to_string()) {
            continue;
        }
        run(workers, Duration::from_millis(ms));
    }
}
