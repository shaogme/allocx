//! Timing is the wall envelope of the worker spans. Workers never have
//! simultaneous access to a local table. Only the owner cleans up a live slot.

use std::{
    io::{Error, Result},
    sync::{
        RwLock,
        mpsc::{channel, sync_channel},
    },
    thread::{Builder, scope},
    time::{Duration, Instant},
};

use allocx_bench::{Datum, pin_current_worker};
use allocx_cache::WorkBudget;

use crate::{
    fixture::{Cache, Contract, Instance, Policy, SLOTS, Snapshot},
    load::{BURST, Case, Trace, Worker},
};

#[cfg(feature = "managed-retire")]
use crate::fixture::OWNERS;
#[cfg(feature = "managed-retire")]
use allocx_cache::{CacheSnapshot, ReapBudget};

struct Span {
    first: Instant,
    last: Instant,
    sum: u64,
}

pub(super) struct Sample {
    pub before: Snapshot,
    pub held: Snapshot,
    pub after: Snapshot,
    pub steps: usize,
    pub datum: Datum,
    pub elapsed: Duration,
}

fn finish<const A: bool>(owner: &Worker<A>, cache: &'static Cache<A>, case: Case) -> Result<usize> {
    let mut steps = 0;
    match case {
        Case::Exit | Case::Cold | Case::Late | Case::Bypass => return Ok(0),
        Case::Idle => loop {
            let drain = cache
                .poll_current_thread(WorkBudget {
                    classes: 2,
                    blocks: 2,
                })
                .map_err(Error::other)?;
            steps += 1;
            Contract::require(
                steps <= SLOTS && (1..=2).contains(&drain.blocks),
                "poll made no progress",
            )?;
            if drain.complete {
                break;
            }
        },
        #[cfg(feature = "managed-retire")]
        Case::Handoff => {
            cache.handoff_current_thread().map_err(Error::other)?;
            return Ok(0);
        }
        _ => {}
    }
    owner.retire()?;
    Ok(steps)
}

#[cfg(feature = "managed-retire")]
const SCAN: ReapBudget = ReapBudget {
    slots: OWNERS,
    classes: 2,
    blocks: 2,
};

#[cfg(feature = "managed-retire")]
fn reap<const A: bool, const N: usize>(
    instance: &'static Instance<A, N>,
    held: CacheSnapshot<2>,
) -> Result<usize> {
    let full = instance.snapshot()?.state;
    Contract::require(
        full.retained_bytes == held.retained_bytes && full.cached_blocks == held.cached_blocks,
        "handoff freed storage before the claim",
    )?;
    let mut left = full.cached_blocks.iter().sum::<usize>();
    let mut steps = 0;
    while left > 0 {
        let scan = instance.cache().reap_retired(SCAN).map_err(Error::other)?;
        let claim = scan.work.ok_or_else(|| Error::other("unclaimed handoff"))?;
        let n = claim.finish().blocks;
        Contract::require((1..=2).contains(&n) && n <= left, "invalid claim progress")?;
        left -= n;
        steps += 1;
    }
    Ok(steps)
}

fn paused<const A: bool, const N: usize>(
    instance: &'static Instance<A, N>,
    trace: Trace,
) -> Result<Snapshot> {
    if trace.case().lifecycle() {
        let before = instance.snapshot()?.state;
        Contract::require(
            before.cached_blocks.iter().sum::<usize>() == trace.total(),
            "incomplete idle wave",
        )?;
        instance.cache().request_reclaim();
        #[cfg(feature = "managed-retire")]
        if trace.case() == Case::Handoff {
            let scan = instance.cache().reap_retired(SCAN).map_err(Error::other)?;
            Contract::require(
                scan.work.is_none() && scan.unproven == trace.workers(),
                "idle is not retired",
            )?;
        }
        let held = instance.snapshot()?;
        Contract::require(
            before.retained_bytes == held.state.retained_bytes
                && held.state.epoch == before.epoch + 1,
            "idle owner reclaimed by coordinator",
        )?;
        Ok(held)
    } else {
        instance.snapshot()
    }
}

// Independent predictions for the flushed, uncontended burst. Each class
// gets at most six live customers. Seven extras cover all subsequent hits.
// Returning the last live block buys a fresh eight-ticket batch in both
// batched policies; any unspent tickets must remain visible as credits.
fn check_burst(trace: Trace, sample: &Sample, policy: Policy, reps: usize) -> bool {
    let held = sample.held.state;
    let refilled = held.refilled - sample.before.state.refilled;
    let hits = held.hits - sample.before.state.hits;
    if trace.workers() != 1 {
        // Bounded CAS retries and pressure can reject speculative admissions
        // under contention. A non-refilling burst still has no warm storage.
        return policy == Policy::Refill || (hits == 0 && refilled == 0);
    }
    let n = trace.per_owner();
    let classes = (n / BURST) * 2 + (n % BURST).min(2);
    let last = (n - 1) % BURST + 1;
    let occupied = held.cached_blocks.iter().sum::<usize>();
    let bytes = [96, 288];
    let charge_ok = (0..2).all(|i| {
        let tickets = match (held.cached_blocks[i], policy) {
            (0, _) => 0,
            (k, Policy::Single) => k,
            (_, Policy::Credits) => 8,
            (_, Policy::Refill) => 15,
        };
        held.class_charged[i] == tickets * bytes[i]
    });
    charge_ok
        && match policy {
            Policy::Single | Policy::Credits => hits == 0 && refilled == 0 && occupied == last,
            Policy::Refill => {
                hits == (n - classes) * reps
                    && refilled == 7 * classes * reps
                    && occupied == 8 * last.min(2)
            }
        }
}

fn check<const A: bool>(trace: Trace, sample: &Sample, policy: Policy, reps: usize) -> Result<()> {
    let start = sample.before.state;
    let end = sample.after.state;
    let hits = end.hits - start.hits;
    let misses = end.misses - start.misses;
    let refilled = end.refilled - start.refilled;
    let foreign = end.foreign_returns - start.foreign_returns;
    let bypass = end.tls_fallback - start.tls_fallback;
    let total = trace.total() * reps;
    Contract::require(
        hits + misses == total
            && (!A || sample.after.allocations - sample.before.allocations == misses + refilled)
            && foreign
                == if matches!(trace.case(), Case::Late | Case::Foreign) {
                    total
                } else {
                    0
                }
            && bypass
                == match trace.case() {
                    Case::Bypass => total,
                    Case::RegistryFull => total - trace.per_owner(),
                    _ => 0,
                },
        "request, routing or upstream count mismatch",
    )?;
    let held = sample.held.state;
    let ok = match trace.case() {
        Case::Hit => hits == total && refilled == 2 && held.cached_blocks == [1, 1],
        Case::Credit | Case::Refill => check_burst(trace, sample, policy, reps),
        Case::RegistryFull => {
            let active = trace.per_owner().min(2);
            held.cached_blocks.iter().sum::<usize>() == active && hits == trace.per_owner() - active
        }
        Case::Handoff => end.handoffs - start.handoffs == trace.workers() && sample.steps > 0,
        Case::Idle => sample.steps > 0,
        Case::Exit => hits == 0 && sample.steps == 0,
        _ => misses == total && held.retained_bytes == 0,
    };
    Contract::require(ok, "case did not follow its expected cache path")
}

pub(super) struct Team<'a> {
    cpus: &'a [usize],
    trace: Trace,
}

impl<'a> Team<'a> {
    pub(super) fn new(cpus: &'a [usize], trace: Trace) -> Self {
        Self { cpus, trace }
    }

    pub(super) fn sample<const A: bool, const N: usize>(
        &self,
        instance: &'static Instance<A, N>,
        policy: Policy,
        reps: usize,
    ) -> Result<Sample> {
        let cpus = self.cpus;
        let trace = self.trace;
        let before = instance.empty()?;
        let start = RwLock::new(());
        let finish_gate = RwLock::new(());
        let cache = instance.cache();
        scope(|scope| {
            // Dropping either guard releases its waiters, even on a startup,
            // allocation or affinity failure. Channel disconnect breaks the ring.
            let launch = start.write().expect("new gate");
            let close = finish_gate.write().expect("new gate");
            let (publish, spans) = channel();
            let mut handles = Vec::new();
            let (mut tx, rx): (Vec<_>, Vec<_>) = cpus.iter().map(|_| sync_channel(1)).unzip();
            tx.rotate_left(1);
            for (i, (next, inbox)) in tx.into_iter().zip(rx).enumerate() {
                let worker = Worker::new(trace, i, cache, next, inbox);
                let cpu = cpus[i];
                let (ready, wait) = channel();
                let send = publish.clone();
                let begin = &start;
                let leave = &finish_gate;
                handles.push(Builder::new().spawn_scoped(scope, move || {
                    pin_current_worker(cpu)?;
                    worker.prepare()?;
                    // Serialize lifecycle setup so each owner starts the idle
                    // interval with a known complete fill, not a CAS lottery.
                    let mut sum = if trace.case().lifecycle() {
                        worker.run()?
                    } else {
                        0
                    };
                    ready.send(()).map_err(Error::other)?;
                    drop(begin.read().expect("coordinator gate"));
                    let first = Instant::now();
                    if !trace.case().lifecycle() {
                        for _ in 0..reps {
                            sum = sum.wrapping_add(worker.run()?);
                        }
                    }
                    let last = Instant::now();
                    send.send(Span { first, last, sum }).map_err(Error::other)?;
                    drop(send);
                    drop(leave.read().expect("coordinator gate"));
                    finish(&worker, cache, trace.case())
                })?);
                wait.recv()
                    .map_err(|_| Error::other("worker setup failed"))?;
            }
            drop(publish);
            drop(launch);
            let results: Vec<_> = spans.into_iter().collect();
            Contract::require(results.len() == cpus.len(), "worker did not complete")?;
            let held = paused(instance, trace)?;
            drop(close);
            let mut steps = 0;
            for handle in handles {
                // Explicit native join includes normal pthread key cleanup.
                steps += handle.join().map_err(|_| Error::other("worker panic"))??;
            }
            #[cfg(feature = "managed-retire")]
            if trace.case() == Case::Handoff {
                // Only the completed handoffs are eligible. Reuse an owner CPU
                // after all native joins, without changing the controller mask.
                let state = held.state;
                steps += Builder::new()
                    .spawn_scoped(scope, move || {
                        pin_current_worker(cpus[0])?;
                        reap(instance, state)
                    })?
                    .join()
                    .map_err(|_| Error::other("reaper panic"))??;
            }
            let first = results.iter().map(|s| s.first).min().expect("workers");
            let last = results.iter().map(|s| s.last).max().expect("workers");
            let sum = results.iter().fold(0_u64, |v, s| v.wrapping_add(s.sum));
            let expected = trace.oracle().1;
            Contract::require(
                sum == expected.digest.wrapping_mul(reps as u64),
                "payload checksum",
            )?;
            let sample = Sample {
                before,
                held,
                after: instance.empty()?,
                steps,
                datum: trace.datum(sum / reps as u64),
                elapsed: last - first,
            };
            check::<A>(trace, &sample, policy, reps)?;
            Ok(sample)
        })
    }
}
