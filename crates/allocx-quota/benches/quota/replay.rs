//! No snapshots or counters on the measured path. Each arm owns a fresh
//! fixture, reused for its batch. Every logical round returns all live debt.

use std::{
    hint::black_box,
    io::{Error, Result},
    sync::{Barrier, mpsc::channel},
    thread::{Builder, scope},
    time::{Duration, Instant},
};

use allocx_bench::{HostSystem, Observation, Output, Workload, pin_current_worker};
use allocx_core::{AllocError, Allocate, BudgetCharge, BudgetPort, Rebuild, Release, ResizeRange};
use allocx_quota::{
    AxisSnapshot, Book, BudgetLimits, Gate, Quota, QuotaLimits, QuotaSnapshot, ShardedQuota,
    SharedBook, Watermarks,
};
use allocx_sync::SpinLock;

use super::{Case, Input, Suite, Trace};

const LANES: usize = Suite::lanes();
const PRESERVE: [ResizeRange; 1] = Suite::preserve();

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Arm {
    Candidate,
    Reference,
}

pub(super) struct Trial {
    pub(super) rounds: u64,
    pub(super) digest: u64,
    pub(super) elapsed: Duration,
    credits: Option<[QuotaSnapshot; 2]>,
    ledger: Option<[AxisSnapshot; 2]>,
}

struct Worker {
    begin: Instant,
    end: Instant,
    rounds: u64,
    digest: u64,
}

fn timed(trace: &Trace<'_>, count: usize, mut step: impl FnMut(Input) -> u64) -> Worker {
    let mut digest = 0;
    let mut rounds = 0;
    let begin = Instant::now();
    for _ in 0..count {
        let mut sum = 0;
        let mut completed = 0;
        for &input in black_box(&trace.operations) {
            sum += step(input);
            completed += 1;
        }
        if rounds != 0 {
            assert_eq!((sum, completed), (digest, rounds));
        }
        digest = sum;
        rounds = completed;
    }
    Worker {
        begin,
        end: Instant::now(),
        rounds,
        digest,
    }
}

fn combine(workers: &[Worker]) -> Trial {
    let first = workers.iter().map(|w| w.begin).min().expect("worker");
    let last = workers.iter().map(|w| w.end).max().expect("worker");
    Trial {
        rounds: workers.iter().map(|w| w.rounds).sum(),
        digest: workers.iter().map(|w| w.digest).sum(),
        elapsed: last.duration_since(first),
        credits: None,
        ledger: None,
    }
}

fn run_workers(cpus: &[usize], run: impl Fn(usize) -> Worker + Sync) -> Result<Trial> {
    if cpus.len() == 1 {
        return Ok(combine(&[run(0)]));
    }
    let start = Barrier::new(cpus.len());
    scope(|scope| {
        let mut handles = Vec::new();
        let mut starts = Vec::new();
        let (ready, waiting) = channel();
        for (lane, &cpu) in cpus.iter().enumerate() {
            let (tx, rx) = channel();
            starts.push(tx);
            let ready = ready.clone();
            let (start, run) = (&start, &run);
            handles.push(
                Builder::new().spawn_scoped(scope, move || -> Result<Worker> {
                    let pin = pin_current_worker(cpu);
                    ready.send(pin).map_err(Error::other)?;
                    // Losing the coordinator during setup must not strand
                    // already-pinned workers on a partially populated barrier.
                    rx.recv().map_err(Error::other)?;
                    start.wait();
                    Ok(run(lane))
                })?,
            );
        }
        drop(ready);
        for _ in cpus {
            waiting.recv().map_err(Error::other)??;
        }
        for tx in starts {
            tx.send(()).map_err(Error::other)?;
        }
        let mut workers = Vec::new();
        for handle in handles {
            workers.push(
                handle
                    .join()
                    .map_err(|_| Error::other("quota worker failed"))??,
            );
        }
        Ok(combine(&workers))
    })
}

fn allocation<A: Release>(trace: &Trace<'_>, case: Case, count: usize, alloc: &A) -> Worker {
    let alloc = black_box(alloc);
    timed(trace, count, |entry| {
        let mut ptr =
            black_box(alloc.try_allocate(entry.small.exact())).expect("admitted small block");
        let size = entry.small.layout().size() as u64;
        let mut value = size;
        if case == Case::Resize {
            // SAFETY: The fresh unique block owns a byte. Each successful
            // resize preserves precisely that initialized byte, and the
            // subsequent call uses its new pointer and exact live layout.
            unsafe {
                ptr.pointer().write(size as u8);
                alloc
                    .try_resize(&mut ptr, entry.large.exact(), &PRESERVE)
                    .expect("grow");
                value += entry.large.layout().size() as u64;
                alloc
                    .try_resize(&mut ptr, entry.small.exact(), &PRESERVE)
                    .expect("shrink");
                let observed = black_box(ptr.pointer()).read();
                assert_eq!(observed, size as u8);
                value += u64::from(observed);
            }
        } else if case == Case::Sweep {
            let error = alloc
                .try_allocate(trace.pressure.exact())
                .expect_err("live owner excludes full cap");
            assert_eq!(error, AllocError::quota_exceeded());
            value += trace.pressure.layout().size() as u64;
        }
        // SAFETY: This owner, including a successful shrink, has the
        // original small layout; no references or other owners remain.
        unsafe { alloc.release(ptr) };
        value
    })
}

fn logical(trace: &Trace<'_>, case: Case, count: usize) -> Result<Trial> {
    let quota = Quota::new(HostSystem, trace.limits);
    if trace.cpus.len() == 1 {
        let worker = allocation(trace, case, count, &quota);
        if quota.stats() != Default::default() {
            return Err(Error::other("logical quota retained a charge"));
        }
        return Ok(combine(&[worker]));
    }
    let locked = SpinLock::new(quota);
    let trial = run_workers(trace.cpus, |_| allocation(trace, case, count, &locked))?;
    // SpinLock deliberately hides the inner Cell. Probe every byte and
    // block of headroom simultaneously after all workers have joined.
    let probe = Suite::request(64);
    let blocks: Vec<_> = (0..trace.limits.max_live_blocks())
        .map(|_| {
            locked
                .try_allocate(probe.exact())
                .expect("both dimensions fully restored")
        })
        .collect();
    for ptr in blocks {
        // SAFETY: Each probe came from this locked domain with layout 64/8.
        unsafe { locked.release(ptr) };
    }
    Ok(trial)
}

fn sharded(trace: &Trace<'_>, case: Case, count: usize, cached: bool) -> Result<Trial> {
    let marks = if cached {
        Watermarks::new(QuotaLimits::new(128, 2), QuotaLimits::new(256, 4))
    } else {
        Watermarks::global()
    };
    let mut quota = ShardedQuota::<_, LANES>::try_new(HostSystem, trace.limits, marks)
        .expect("limits fit the packed pair");
    let mut trial = run_workers(trace.cpus, |index| {
        let lane = quota.lane(index).expect("configured lane");
        allocation(trace, case, count, &lane)
    })?;
    trial.credits = Some(reclaim(trace, case, cached, &mut quota));
    Ok(trial)
}

fn reclaim(
    trace: &Trace<'_>,
    case: Case,
    cached: bool,
    quota: &mut ShardedQuota<HostSystem, LANES>,
) -> [QuotaSnapshot; 2] {
    let before = quota.try_snapshot().expect("quiescent after join");
    assert_eq!(
        (before.live_requested_bytes(), before.live_blocks()),
        (0, 0)
    );
    let local = before.cached();
    let global = before.global();
    assert_eq!(
        local.max_live_bytes() + global.max_live_bytes(),
        trace.limits.max_live_bytes()
    );
    assert_eq!(
        local.max_live_blocks() + global.max_live_blocks(),
        trace.limits.max_live_blocks()
    );
    if !cached {
        assert_eq!(local, QuotaLimits::new(0, 0));
    } else {
        assert!(local.max_live_bytes() <= trace.cpus.len() * 256);
        assert!(local.max_live_blocks() <= trace.cpus.len() * 4);
        if case == Case::Credit {
            assert!(local.max_live_bytes() > 0 && local.max_live_blocks() > 0);
        }
    }
    quota.reclaim_idle().expect("collect idle credits");
    let after = quota.snapshot_mut().expect("exclusive snapshot");
    assert_eq!(after.global(), trace.limits);
    assert_eq!(after.cached(), QuotaLimits::new(0, 0));
    assert_eq!((after.live_requested_bytes(), after.live_blocks()), (0, 0));
    [before, after]
}

fn transaction(trace: &Trace<'_>, count: usize, port: &impl BudgetPort<Rebuild>) -> Worker {
    let port = black_box(port);
    let metadata = BudgetCharge::metadata(8);
    timed(trace, count, |entry| {
        let bytes = entry.small.layout().size();
        let mut reservation = port
            .try_hold(BudgetCharge::rebuild(bytes, 8))
            .expect("admit");
        reservation.mark_started();
        let _ = reservation.settle_parts(metadata, BudgetCharge::zero());
        // SAFETY: Exactly this registration committed the synthetic
        // record. The transient part was returned on settlement.
        unsafe { port.release(metadata) };
        (bytes + 8) as u64
    })
}

fn audit<G: Gate>(book: &Book<LANES, G>, trace: &Trace<'_>, count: usize) -> [AxisSnapshot; 2] {
    book.stop_admission();
    let state = book.snapshot();
    assert!(book.is_drained() && !state.counters_saturated());
    assert_eq!(
        (state.transient().rejected, state.metadata().rejected),
        (0, 0)
    );
    assert_eq!(state.transient().peak_held, 0);
    assert!(
        state.transient().peak_charged
            >= trace
                .operations
                .iter()
                .map(|op| op.small.layout().size())
                .max()
                .expect("input")
    );
    for axis in [state.transient(), state.metadata()] {
        assert!(axis.peak_held <= axis.peak_charged && axis.peak_charged <= axis.limit);
    }
    assert!(state.metadata().peak_held >= 8);
    // One bind and unbind per worker; admit, settle and release per
    // transaction; one final administrative stop. Check the actual book,
    // not just the aggregate checksum produced by the driving loop.
    let workers = trace.cpus.len() as u128;
    let calls = workers * trace.operations.len() as u128 * count as u128;
    assert_eq!(state.sequence() as u128, 2 * workers + 3 * calls + 1);
    [state.transient(), state.metadata()]
}

fn rebuild(trace: &Trace<'_>, arm: Arm, count: usize) -> Result<Trial> {
    let workers = trace.cpus.len();
    let limits = BudgetLimits::unlimited()
        .with_transient(workers * 64)
        .with_metadata(workers * 8);
    if arm == Arm::Reference {
        if workers != 1 {
            return Err(Error::other("local Book is single-worker only"));
        }
        let book = Book::<LANES>::new(limits);
        let port = book.bind::<Rebuild>().expect("one port");
        let worker = transaction(trace, count, &port);
        drop(port);
        let mut trial = combine(&[worker]);
        trial.ledger = Some(audit(&book, trace, count));
        return Ok(trial);
    }
    let book = SharedBook::<LANES>::new(limits);
    let ports: Vec<_> = (0..workers)
        .map(|_| book.bind::<Rebuild>().expect("one port per worker"))
        .collect();
    let mut trial = run_workers(trace.cpus, |index| transaction(trace, count, &ports[index]))?;
    drop(ports);
    trial.ledger = Some(audit(&book, trace, count));
    Ok(trial)
}

impl Arm {
    pub(super) fn measure(self, trace: &Trace<'_>, case: Case, count: usize) -> Result<Trial> {
        match case {
            Case::Rebuild => rebuild(trace, self, count),
            Case::Credit | Case::Sweep => sharded(trace, case, count, self == Arm::Candidate),
            _ if self == Arm::Reference => logical(trace, case, count),
            _ => sharded(trace, case, count, false),
        }
    }

    pub(super) fn observe(self, work: &Workload<'_>, out: &mut Output, trial: Trial) -> Result<()> {
        if let Some([transient, metadata]) = trial.ledger {
            let implementation = match self {
                Arm::Reference => "Book.local",
                Arm::Candidate => "SharedBook",
            };
            for (stage, axis) in [("transient", transient), ("metadata", metadata)] {
                for (key, bytes) in [
                    ("limit", axis.limit),
                    ("peak_held", axis.peak_held),
                    ("peak_charged", axis.peak_charged),
                    ("drained_charge", axis.charged),
                ] {
                    out.observation(
                        work,
                        implementation,
                        Observation {
                            stage,
                            key,
                            index: 0,
                            value: Some(bytes as u128),
                            unit: "bytes",
                            quality: "exact",
                            reason: "",
                        },
                    )?;
                }
            }
            return Ok(());
        }
        let implementation = match self {
            Arm::Reference => "global",
            Arm::Candidate => "cached",
        };
        let [before, after] = trial.credits.expect("credit observation");
        for (stage, state) in [("joined", before), ("reclaimed", after)] {
            let mut record = |key: &str, value: usize, unit: &str| {
                out.observation(
                    work,
                    implementation,
                    Observation {
                        stage,
                        key,
                        index: 0,
                        value: Some(value as u128),
                        unit,
                        quality: "exact",
                        reason: "",
                    },
                )
            };
            record("live", state.live_requested_bytes(), "bytes")?;
            record("live_blocks", state.live_blocks(), "blocks")?;
            record("cached", state.cached().max_live_bytes(), "bytes")?;
            record("cached_blocks", state.cached().max_live_blocks(), "blocks")?;
            record("global", state.global().max_live_bytes(), "bytes")?;
            record("global_blocks", state.global().max_live_blocks(), "blocks")?;
        }
        Ok(())
    }
}
