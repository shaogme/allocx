//! Controlled late arrival. The backend counters are process-global, so
//! reset only between joined rounds. No free-running throughput in this build.

use std::{
    io::{Error, Result},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::channel,
    },
    thread::{scope, yield_now},
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};
use allocx_lock::{BenchmarkCounters, FifoRawMutex, RawMutex};

use crate::adapter::{Algorithm, Evidence, Held};

struct Grant {
    worker: usize,
    rank: usize,
    latency: Duration,
}

struct Round {
    grants: Vec<Grant>,
    counters: BenchmarkCounters,
}

impl Round {
    fn wait_for_publication(depth: usize, started: Instant) -> Result<()> {
        // Both lock types use the SAME process-wide backend counter bank.
        // The owner is still holding the lock, so publication can only add
        // to depth, never race a decrement. Require at least one wait call,
        // not merely a contender announcing intent to lock.
        loop {
            let current = RawMutex::benchmark_counters();
            if current.queue_depth == depth && current.wait_calls != 0 {
                return Ok(());
            }
            if started.elapsed() >= RawMutex::timeout() {
                return Err(Error::other("queue publication deadline exceeded"));
            }
            yield_now();
        }
    }

    fn schedule<L: Algorithm>(cpus: &[usize], order: &[usize]) -> Result<Self> {
        RawMutex::reset_benchmark_counters();
        let lock = L::default();
        let next = AtomicUsize::new(0);
        let release_at = OnceLock::new();
        let grants = scope(|scope| -> Result<Vec<Grant>> {
            let (ready, acquired) = channel();
            let (release, request) = channel();
            let mutex = &lock;
            let mark = &release_at;
            let owner = scope.spawn(move || -> Result<()> {
                pin_current_worker(cpus[0])?;
                let owner = Held::lock(mutex);
                ready.send(()).map_err(Error::other)?;
                // Timeout or controller dropout drops the guard normally.
                // Waiters remain in their own calls until notification.
                request.recv_timeout(L::timeout()).map_err(Error::other)?;
                let _ = mark.set(Instant::now());
                drop(owner);
                Ok(())
            });
            acquired.recv_timeout(L::timeout()).map_err(Error::other)?;
            let started = Instant::now();
            let mut waiters = Vec::new();
            for (position, &worker) in order.iter().enumerate() {
                let rank = &next;
                let (pinned, attached) = channel();
                waiters.push(scope.spawn(move || -> Result<Grant> {
                    pin_current_worker(cpus[worker])?;
                    pinned.send(()).map_err(Error::other)?;
                    let guard = Held::lock(mutex);
                    let now = Instant::now();
                    let grant = rank.fetch_add(1, Relaxed);
                    drop(guard);
                    let start = mark
                        .get()
                        .ok_or_else(|| Error::other("unplanned release"))?;
                    let latency = now
                        .checked_duration_since(*start)
                        .ok_or_else(|| Error::other("nonmonotonic grant"))?;
                    Ok(Grant {
                        worker,
                        rank: grant,
                        latency,
                    })
                }));
                attached.recv_timeout(L::timeout()).map_err(Error::other)?;
                Self::wait_for_publication(position + 1, started)?;
            }
            release.send(()).map_err(Error::other)?;
            owner.join().map_err(|_| Error::other("owner panicked"))??;
            let mut grants = Vec::new();
            for task in waiters {
                grants.push(task.join().map_err(|_| Error::other("waiter panicked"))??);
            }
            Ok(grants)
        })?;
        let counters = RawMutex::benchmark_counters();
        if counters.queue_depth != 0
            || counters.queue_depth_peak != order.len()
            || counters.wait_calls == 0
            || counters.wake_calls == 0
            || Held::attempt(&lock).is_none()
        {
            return Err(Error::other(
                "unbalanced queue, missing wait/wake, or held after join",
            ));
        }
        let mut ranks: Vec<_> = grants.iter().map(|g| g.rank).collect();
        if L::NAME == FifoRawMutex::NAME && ranks.iter().copied().ne(0..order.len()) {
            return Err(Error::other(
                "FIFO grant order differed from confirmed publication",
            ));
        }
        // LIFO wake selection is not a general grant-order guarantee.
        ranks.sort_unstable();
        if ranks.into_iter().ne(0..order.len())
            || grants.iter().map(|g| g.worker).ne(order.iter().copied())
        {
            return Err(Error::other("missing or duplicate grant"));
        }
        Ok(Self { grants, counters })
    }

    fn record<L: Algorithm>(
        &self,
        output: &mut Output,
        work: &Workload<'_>,
        round: usize,
    ) -> Result<()> {
        for (key, count) in [
            ("wait_calls", self.counters.wait_calls),
            ("wake_calls", self.counters.wake_calls),
            ("queue_depth_peak", self.counters.queue_depth_peak),
            ("queue_depth_end", self.counters.queue_depth),
        ] {
            output.observation(
                work,
                L::NAME,
                Evidence::observation(key, round, count as u128, "count"),
            )?;
        }
        for (position, grant) in self.grants.iter().enumerate() {
            let index = round * self.grants.len() + position;
            for row in [
                Evidence::observation("worker", index, grant.worker as u128, "worker-id"),
                Evidence::observation("grant_rank", index, grant.rank as u128, "zero-based"),
                Evidence::observation("release_to_grant", index, grant.latency.as_nanos(), "ns"),
            ] {
                output.observation(work, L::NAME, row)?;
            }
        }
        Ok(())
    }
}

pub(super) struct Suite<'a> {
    config: &'a BenchConfig,
    rounds: usize,
}

impl<'a> Suite<'a> {
    pub(super) fn new(config: &'a BenchConfig) -> Result<Self> {
        let input = config.inputs();
        if input.part != "queue"
            || input.threads < 3
            || !matches!(input.stage, Stage::Plan | Stage::Verify | Stage::Metrics)
        {
            return Err(Error::other(
                "queue requires owner, initial waiter and late waiter on separate CPUs",
            ));
        }
        let rounds = match (input.size.as_str(), input.items) {
            ("smoke", None) => 2,
            ("small", None) => 32,
            ("custom", Some(n @ 1..=1024)) => n,
            _ => {
                return Err(Error::other(
                    "queue requires smoke, small or 1..=1024 rounds",
                ));
            }
        };
        Ok(Self { config, rounds })
    }

    pub(super) fn run<L: Algorithm>(&self, output: &mut Output, seed: u64) -> Result<()> {
        let input = self.config.inputs();
        let mut order: Vec<_> = (1..input.threads).collect();
        let n = order.len();
        order.rotate_left(seed.wrapping_sub(1) as usize % n);
        let id = format!("{}.late.v1", L::NAME);
        let setup = format!(
            "cpus={:?}; holder=0; queue={order:?}; late=last; rounds={}; grant index=round*{n}+queue position",
            input.cpus, self.rounds
        );
        let expected = Datum {
            units_per_iter: (n * self.rounds) as u64,
            digest: seed ^ (n * (n + 1) / 2 * self.rounds) as u64,
        };
        let work = Workload {
            id: &id,
            lane: Stage::Metrics,
            seed,
            items: self.rounds as u64,
            unit: "grant",
            setup: &setup,
            allocator: "none",
            trace_digest: Evidence::trace(&id, &setup, seed),
            expected,
            comparison: Comparison::Absolute,
        };
        if input.stage == Stage::Plan {
            return output.plan(self.config, &work);
        }
        let mut total = 0;
        let mut digest = 0;
        for index in 0..self.rounds {
            let result = Round::schedule::<L>(&input.cpus, &order)?;
            total += result.grants.len();
            digest += result.grants.iter().map(|g| g.worker).sum::<usize>();
            if input.stage == Stage::Metrics {
                result.record::<L>(output, &work, index)?;
            }
        }
        let actual = Datum {
            units_per_iter: total as u64,
            digest: seed ^ digest as u64,
        };
        if input.stage == Stage::Verify {
            return output.check(&work, actual);
        }
        if actual.units_per_iter != expected.units_per_iter || actual.digest != expected.digest {
            return Err(Error::other("unexpected grant totals"));
        }
        Evidence::placement::<L>(output, &work, &input.cpus)?;
        Ok(())
    }
}
