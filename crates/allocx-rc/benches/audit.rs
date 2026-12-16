//! Untimed allocx observations only. A borrowed allocator handle is part of
//! each observed control block; these are not the timing arm's ZST allocator
//! layouts, physical memory or allocator-retained storage.

use std::{
    alloc::Layout,
    cell::Cell,
    io::{Error, Result},
    num::NonZeroUsize,
    ptr::{eq, from_ref},
};

use allocx_bench::{BenchConfig, Datum, Failure, HostSystem, Observation, Output, Stage, Workload};
use allocx_core::{AllocError, ReserveError};
use allocx_rc::{MakeMutError, Rc};
use allocx_testkit::{FaultInjectingAllocator, TraceEvent, TracingAllocator};

use super::{Input, Word, digest, require};

struct Snapshot {
    layout: Layout,
    allocated: usize,
    released: usize,
    live: u64,
}

impl Snapshot {
    // Each audited case has one request layout. Count actual events rather
    // than guessing the size or field order of the private control block.
    fn read<A>(
        trace: &TracingAllocator<A>,
        made: usize,
        freed: usize,
        refusals: usize,
    ) -> Result<Self> {
        let log = trace.try_snapshot().map_err(Error::other)?;
        require(!log.overflowed, "trace overflow")?;
        let Some(TraceEvent::Allocate { request, .. }) = log.events.first() else {
            return Err(Error::other("missing Rc allocation"));
        };
        let layout = *request.layout();
        let mut allocated = 0;
        let mut released = 0;
        let mut rejected = 0;
        for event in log.events {
            match event {
                TraceEvent::Allocate {
                    request, result, ..
                } if *request.layout() == layout => {
                    if result.is_ok() {
                        allocated += 1;
                    } else {
                        require(result == Err(AllocError::exhausted()), "wrong refusal")?;
                        rejected += 1;
                    }
                }
                TraceEvent::Release { request, .. } if *request.layout() == layout => {
                    released += 1;
                    require(released <= allocated, "release before allocation")?;
                }
                _ => return Err(Error::other("unexpected operation or Rc request layout")),
            }
        }
        require(
            allocated == made && released == freed && rejected == refusals,
            "wrong Rc control-block lifetime",
        )?;
        let live = (allocated - released) as u64 * layout.size() as u64;
        Ok(Self {
            layout,
            allocated,
            released,
            live,
        })
    }

    fn emit(&self, output: &mut Output, work: &Workload<'_>, stage: &str) -> Result<()> {
        let mut emit = |key, value: u64, unit| {
            output.observation(
                work,
                "candidate",
                Observation {
                    stage,
                    key,
                    index: 0,
                    value: Some(value.into()),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        emit("allocate_calls", self.allocated as u64, "call")?;
        emit("release_calls", self.released as u64, "call")?;
        emit("block_request", self.layout.size() as u64, "byte")?;
        emit("block_alignment", self.layout.align() as u64, "byte")?;
        emit("live_requested", self.live, "byte")
    }
}

trait Payload {
    const ID: &'static str;

    fn build(word: u64) -> Self;

    fn word(&self) -> u64;
}

impl Payload for u64 {
    const ID: &'static str = "rc.layout.u64";

    fn build(word: u64) -> Self {
        word
    }

    fn word(&self) -> u64 {
        *self
    }
}

#[repr(align(64))]
struct Aligned(u64);

impl Payload for Aligned {
    const ID: &'static str = "rc.layout.aligned64";

    fn build(word: u64) -> Self {
        Self(word)
    }

    fn word(&self) -> u64 {
        self.0
    }
}

impl Payload for () {
    const ID: &'static str = "rc.layout.zst";

    fn build(_: u64) -> Self {}

    fn word(&self) -> u64 {
        0
    }
}

fn space<T: Payload>(config: &BenchConfig, output: &mut Output, input: &Input) -> Result<()> {
    let expected = digest(
        input
            .words()
            .iter()
            .map(|&w| if size_of::<T>() == 0 { 0 } else { w }),
    );
    let mut work = input.spec(
        T::ID,
        Stage::Space,
        "one strong and weak per block; retire all strong then weak; cumulative calls",
        expected,
    );
    work.allocator = "borrowed-TracingAllocator-HostSystem";
    match config.inputs().stage {
        Stage::Plan => return output.plan(config, &work),
        Stage::Verify | Stage::Space => {}
        _ => return Ok(()),
    }

    let n = input.words().len();
    let trace = TracingAllocator::new(HostSystem, 2 * n).map_err(Error::other)?;
    let mut owners = Vec::with_capacity(n);
    let mut peers = Vec::with_capacity(n);
    for &word in input.words() {
        let owner =
            Rc::try_new_in(T::build(word), &trace).map_err(|err| Error::other(err.error()))?;
        peers.push(
            owner
                .try_downgrade()
                .map_err(|_| Error::other("unexpected Rc count overflow"))?,
        );
        owners.push(owner);
    }
    let held = Snapshot::read(&trace, n, 0, 0)?;
    let observed = digest(owners.iter().map(|v| v.word()));
    require(
        observed == expected
            && held.layout.size() >= size_of::<T>()
            && held.layout.align() >= align_of::<T>()
            && owners
                .iter()
                .all(|v| from_ref(&**v).is_aligned() && Rc::weak_count(v) == 1),
        "payload alignment, content or count mismatch",
    )?;
    drop(owners);
    for peer in &peers {
        require(
            peer.strong_count() == 0
                && peer.weak_count() == 1
                && peer
                    .try_upgrade()
                    .map_err(|_| Error::other("unexpected Rc count overflow"))?
                    .is_none(),
            "expired weak lifetime mismatch",
        )?;
    }
    let expired = Snapshot::read(&trace, n, 0, 0)?;
    drop(peers);
    let released = Snapshot::read(&trace, n, n, 0)?;
    if config.inputs().stage == Stage::Verify {
        return output.check(
            &work,
            Datum {
                digest: observed,
                units_per_iter: n as u64,
            },
        );
    }
    held.emit(output, &work, "held")?;
    expired.emit(output, &work, "weak-only")?;
    released.emit(output, &work, "released")
}

struct Ticket<'a> {
    value: u64,
    drops: &'a Cell<usize>,
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

fn reject_new(words: &[u64]) -> Result<Failure<'static>> {
    let n = words.len();
    let last = n - 1;
    let drops = Cell::new(0);
    let fault = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(n));
    let trace = TracingAllocator::new(fault, 2 * n + 1).map_err(Error::other)?;
    let ticket = |value| Ticket {
        value,
        drops: &drops,
    };
    let mut prefix = Vec::with_capacity(last);
    for &word in &words[..last] {
        prefix.push(Rc::try_new_in(ticket(word), &trace).map_err(|err| Error::other(err.error()))?);
    }
    // A first-request refusal has no earlier trace from which to read a layout.
    let before = if last == 0 {
        0
    } else {
        Snapshot::read(&trace, last, 0, 0)?.live
    };
    let Err(error) = Rc::try_new_in(ticket(words[last]), &trace) else {
        return Err(Error::other("missing new refusal"));
    };
    let parts = error.into_parts();
    let after = Snapshot::read(&trace, last, 0, 1)?;
    let observed = digest(prefix.iter().map(|owner| owner.value));
    require(
        parts.error == ReserveError::Alloc(AllocError::exhausted())
            && eq(parts.allocator, &trace)
            && parts.value.value == words[last]
            && eq(parts.value.drops, &drops)
            && observed == digest(words[..last].iter().copied())
            && drops.get() == 0
            && before == after.live,
        "constructor failed to return intact inputs and prefix",
    )?;
    let retried =
        Rc::try_new_in(parts.value, parts.allocator).map_err(|err| Error::other(err.error()))?;
    require(
        retried.value == words[last] && drops.get() == 0,
        "bad Rc retry",
    )?;
    drop(retried);
    require(drops.get() == 1, "retry payload was not dropped once")?;
    drop(prefix);
    Snapshot::read(&trace, n, n, 1)?;
    require(drops.get() == n, "payload destruction mismatch")?;
    Ok(Failure {
        step: last as u64,
        cause: "exhausted-new-return-value-and-allocator",
        expected: true,
        completed: last as u64,
        returned: 1,
        live_before: before,
        live_after: after.live,
        digest: observed,
    })
}

fn reject_shared(words: &[u64]) -> Result<Failure<'static>> {
    let n = words.len();
    let last = n - 1;
    let fault = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2 * n));
    let trace = TracingAllocator::new(fault, 4 * n + 1).map_err(Error::other)?;
    let mut owners = Vec::with_capacity(n);
    let mut shared = Vec::with_capacity(n);
    for &word in words {
        let owner =
            Rc::try_new_in(Word::new(word), &trace).map_err(|err| Error::other(err.error()))?;
        shared.push(
            owner
                .try_clone()
                .map_err(|_| Error::other("unexpected Rc count overflow"))?,
        );
        owners.push(owner);
    }
    for owner in &mut owners[..last] {
        let word =
            Rc::try_make_mut(owner).map_err(|_| Error::other("unexpected prefix refusal"))?;
        word.increment();
    }
    let before = Snapshot::read(&trace, n + last, 0, 0)?;
    let Err(MakeMutError::Reserve(ReserveError::Alloc(cause))) =
        Rc::try_make_mut(&mut owners[last])
    else {
        return Err(Error::other("missing shared mutation refusal"));
    };
    let after = Snapshot::read(&trace, n + last, 0, 1)?;
    let observed = digest(owners[..last].iter().map(|v| v.value()));
    require(
        cause == AllocError::exhausted()
            && before.live == after.live
            && observed == digest(words[..last].iter().map(|w| w.wrapping_add(1)))
            && eq(&*owners[last], &*shared[last])
            && Rc::strong_count(&owners[last]) == 2
            && shared.iter().zip(words).all(|(v, &w)| v.value() == w),
        "refused separation changed the original block or committed prefix",
    )?;
    let word = Rc::try_make_mut(&mut owners[last]).map_err(|_| Error::other("retry failed"))?;
    word.increment();
    require(
        owners
            .iter()
            .zip(words)
            .all(|(v, &w)| v.value() == w.wrapping_add(1) && Rc::strong_count(v) == 1)
            && shared
                .iter()
                .zip(words)
                .all(|(v, &w)| v.value() == w && Rc::strong_count(v) == 1),
        "bad separation retry",
    )?;
    drop(owners);
    drop(shared);
    Snapshot::read(&trace, 2 * n, 2 * n, 1)?;
    Ok(Failure {
        step: last as u64,
        cause: "exhausted-make-mut-preserve-sharing",
        expected: true,
        completed: last as u64,
        returned: 0,
        live_before: before.live,
        live_after: after.live,
        digest: observed,
    })
}

pub(super) struct Audit;

impl Audit {
    pub(super) fn run(config: &BenchConfig, output: &mut Output, input: &Input) -> Result<()> {
        space::<u64>(config, output, input)?;
        space::<Aligned>(config, output, input)?;
        space::<()>(config, output, input)?;
        for shared in [false, true] {
            let (id, setup) = if shared {
                (
                    "rc.reject-shared",
                    "refuse final shared separation; preserve both owners; retry",
                )
            } else {
                (
                    "rc.reject-new",
                    "refuse final construction; return payload and allocator; retry",
                )
            };
            let prefix = &input.words()[..input.words().len() - 1];
            let expected = digest(prefix.iter().map(|w| w.wrapping_add(u64::from(shared))));
            let mut work = input.spec(id, Stage::Failure, setup, expected);
            work.allocator = "borrowed-TracingAllocator-FaultInjectingAllocator-HostSystem";
            work.unit = "attempt";
            let attempt = || {
                if shared {
                    reject_shared(input.words())
                } else {
                    reject_new(input.words())
                }
            };
            match config.inputs().stage {
                Stage::Plan => output.plan(config, &work)?,
                Stage::Verify => {
                    let row = attempt()?;
                    output.check(
                        &work,
                        Datum {
                            digest: row.digest,
                            units_per_iter: row.completed + 1,
                        },
                    )?;
                }
                Stage::Failure => output.failure(&work, attempt()?)?,
                _ => {}
            }
        }
        Ok(())
    }
}
