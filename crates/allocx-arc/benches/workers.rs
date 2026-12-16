//! Pin every worker independently. Time the wall-clock envelope of their loops,
//! never add worker durations and never charge thread startup to a reference pair.

use std::{
    hint::black_box,
    io::{Error, Result},
    sync::{Arc as StdArc, Barrier, mpsc::channel},
    thread::{Builder, scope},
    time::{Duration, Instant},
};

use allocx_arc::Arc;
use allocx_bench::{Datum, HostSystem, Output, pin_current_worker};

use super::{Input, ownership::Owner, require};

// Keep counters of different allocations apart on the 64-byte-line test host.
// Use the same layout for the contended case; no payload cloning in the loop.
#[repr(align(128))]
struct Block(u64);

struct Span {
    start: Instant,
    end: Instant,
    sum: u64,
}

#[derive(Clone, Copy)]
enum Task {
    Strong,
    Upgrade,
}

impl Task {
    fn measure<O: Owner<Block>>(self, owner: &O, weak: &O::Observer, rounds: usize) -> Span {
        let mut sum = 0_u64;
        let start = Instant::now();
        match self {
            Self::Strong => {
                for _ in 0..rounds {
                    sum = sum.wrapping_add(black_box(owner.copy_owner()).0);
                }
            }
            Self::Upgrade => {
                for _ in 0..rounds {
                    sum = sum.wrapping_add(black_box(O::acquire(weak).expect("live observer")).0);
                }
            }
        }
        Span {
            start,
            end: Instant::now(),
            sum,
        }
    }

    fn parallel<O: Owner<Block>>(
        self,
        cpus: &[usize],
        owners: &[O],
        rounds: usize,
    ) -> Result<Vec<Span>> {
        let observers: Vec<_> = owners.iter().map(O::observe).collect();
        let barrier = &Barrier::new(cpus.len());
        scope(|group| {
            let mut starts = Vec::with_capacity(cpus.len());
            let mut joins = Vec::with_capacity(cpus.len());
            for (worker, &cpu) in cpus.iter().enumerate() {
                let owner = &owners[worker];
                let weak = &observers[worker];
                // Do not enter the barrier until every spawn succeeded. On spawn
                // failure dropping senders releases all already started workers.
                let (go, wait) = channel();
                starts.push(go);
                joins.push(Builder::new().spawn_scoped(group, move || {
                    let pinned = pin_current_worker(cpu);
                    wait.recv().map_err(Error::other)?;
                    barrier.wait();
                    pinned?;
                    Ok::<_, Error>(self.measure(owner, weak, rounds))
                })?);
            }
            for go in starts {
                go.send(()).map_err(Error::other)?;
            }
            joins
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .map_err(|_| Error::other("Arc worker panicked"))?
                })
                .collect()
        })
    }

    fn sample<O: Owner<Block>>(
        self,
        input: &Input<'_>,
        shared: bool,
        repetitions: usize,
    ) -> Result<(Datum, Duration)> {
        let cpus = &input.config().inputs().cpus;
        let root = O::new_owner(Block(input.word(0)));
        let owners: Vec<_> = (0..cpus.len())
            .map(|_| {
                if shared {
                    root.copy_owner()
                } else {
                    O::new_owner(Block(input.word(0)))
                }
            })
            .collect();
        drop(root);
        let strong = if shared { cpus.len() } else { 1 };
        require(
            owners.iter().all(|o| o.counts() == (strong, 0)),
            "bad sharing fixture",
        )?;
        let rounds = input
            .items()
            .checked_mul(repetitions)
            .ok_or_else(|| Error::other("worker rounds overflow"))?;
        let spans = self.parallel(cpus, &owners, rounds)?;
        let expected = input.word(0).wrapping_mul(rounds as u64);
        require(
            spans.len() == cpus.len() && spans.iter().all(|span| span.sum == expected),
            "lost worker operations",
        )?;
        require(
            owners.iter().all(|o| o.counts() == (strong, 0)),
            "worker leaked handles",
        )?;
        let start = spans
            .iter()
            .map(|s| s.start)
            .min()
            .ok_or_else(|| Error::other("no start"))?;
        let end = spans
            .iter()
            .map(|s| s.end)
            .max()
            .ok_or_else(|| Error::other("no end"))?;
        let units_per_iter = input.items() as u64 * spans.len() as u64;
        let digest = owners
            .iter()
            .fold(0_u64, |h, owner| h.wrapping_add(owner.0));
        Ok((
            Datum {
                units_per_iter,
                digest,
            },
            end.duration_since(start),
        ))
    }
}

pub(super) struct Workers;

impl Workers {
    pub(super) fn run(input: &Input<'_>, output: &mut Output) -> Result<()> {
        let threads = input.config().inputs().threads;
        let digest = input.word(0).wrapping_mul(threads as u64);
        for shared in [true, false] {
            for task in [Task::Strong, Task::Upgrade] {
                let (id, setup) = match (task, shared) {
                    (Task::Strong, true) => (
                        "arc.shared.strong",
                        "shared block; clone, read, drop; N per worker; wall span",
                    ),
                    (Task::Strong, false) => (
                        "arc.private.strong",
                        "separate blocks; clone, read, drop; N per worker; wall span",
                    ),
                    (Task::Upgrade, true) => (
                        "arc.shared.upgrade",
                        "shared block; upgrade, read, drop; N per worker; wall span",
                    ),
                    (Task::Upgrade, false) => (
                        "arc.private.upgrade",
                        "separate blocks; upgrade, read, drop; N per worker; wall span",
                    ),
                };
                let case = input.case(id, "acquire-read-drop", setup, digest);
                input.measure(
                    output,
                    &case,
                    |r| task.sample::<StdArc<Block>>(input, shared, r),
                    |r| task.sample::<Arc<Block, HostSystem>>(input, shared, r),
                )?;
            }
        }
        Ok(())
    }
}
