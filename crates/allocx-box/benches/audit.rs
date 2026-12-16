//! Untimed audits count successful requests at the Box boundary, not allocator
//! overhead, allocator retention, the owner vector, trace buffers or RSS.
//! Metric counters are cumulative; live and peak are in requested bytes.

use std::{
    alloc::Layout,
    cell::Cell,
    io::{Error, Result},
    num::NonZeroUsize,
    ptr::{eq, from_ref},
};

use allocx_bench::{BenchConfig, Datum, Failure, HostSystem, Observation, Output, Stage, Workload};
use allocx_box::Box;
use allocx_core::{AllocError, ReserveError};
use allocx_testkit::{FaultInjectingAllocator, TraceEvent, TracingAllocator};

use super::{Input, Payload, digest, require};

#[derive(Default)]
struct Counts {
    allocations: u64,
    releases: u64,
    rejected: u64,
    live: u64,
    peak: u64,
}

impl Counts {
    fn inspect<T, A>(
        trace: &TracingAllocator<A>,
        made: usize,
        freed: usize,
        rejected: u64,
    ) -> Result<Self> {
        let snapshot = trace.try_snapshot().map_err(Error::other)?;
        require(!snapshot.overflowed, "Box trace overflow")?;
        let layout = Layout::new::<T>();
        let bytes = layout.size() as u64;
        let mut counts = Self::default();
        for event in snapshot.events {
            match event {
                TraceEvent::Allocate {
                    request, result, ..
                } if *request.layout() == layout => {
                    if result.is_ok() {
                        counts.allocations += 1;
                        counts.live += bytes;
                        counts.peak = counts.peak.max(counts.live);
                    } else {
                        require(
                            result == Err(AllocError::exhausted()),
                            "unexpected allocation error",
                        )?;
                        counts.rejected += 1;
                    }
                }
                TraceEvent::Release { request, .. } if *request.layout() == layout => {
                    counts.releases += 1;
                    counts.live = counts
                        .live
                        .checked_sub(bytes)
                        .ok_or_else(|| Error::other("Box release underflow"))?;
                }
                _ => return Err(Error::other("unexpected Box operation or layout")),
            }
        }
        let per_owner = u64::from(bytes != 0);
        require(
            counts.allocations == made as u64 * per_owner
                && counts.releases == freed as u64 * per_owner
                && counts.rejected == rejected
                && counts.live == (made - freed) as u64 * bytes
                && counts.peak == made as u64 * bytes,
            "allocation, rejection or live byte mismatch",
        )?;
        Ok(counts)
    }

    fn emit(
        &self,
        output: &mut Output,
        work: &Workload<'_>,
        stage: &str,
        owners: usize,
    ) -> Result<()> {
        let mut emit = |key: &str, value: u64, unit: &str| {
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
        emit("logical_owners", owners as u64, "owner")?;
        emit("allocate_calls", self.allocations, "call")?;
        emit("release_calls", self.releases, "call")?;
        emit("live_requested", self.live, "byte")?;
        emit("peak_requested", self.peak, "byte")
    }
}

struct Ticket<'a> {
    word: u64,
    drops: &'a Cell<usize>,
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

fn reject(input: &Input) -> Result<Failure<'static>> {
    let n = input.words.len();
    let last = n - 1;
    let drops = Cell::new(0);
    let fault = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(n));
    let trace = TracingAllocator::new(fault, 2 * n + 1).map_err(Error::other)?;
    let ticket = |word| Ticket {
        word,
        drops: &drops,
    };
    let mut prefix = Vec::with_capacity(last);
    for &word in &input.words[..last] {
        prefix
            .push(Box::try_new_in(ticket(word), &trace).map_err(|err| Error::other(err.error()))?);
    }
    let before = Counts::inspect::<Ticket, _>(&trace, last, 0, 0)?;
    let Err(refusal) = Box::try_new_in(ticket(input.words[last]), &trace) else {
        return Err(Error::other("expected refusal did not occur"));
    };
    require(
        refusal.error() == ReserveError::Alloc(AllocError::exhausted()),
        "wrong Box error",
    )?;
    let parts = refusal.into_parts();
    let after = Counts::inspect::<Ticket, _>(&trace, last, 0, 1)?;
    let checksum = digest(prefix.iter().map(|owner| owner.word));
    require(
        eq(parts.allocator, &trace)
            && parts.value.word == input.words[last]
            && eq(parts.value.drops, &drops)
            && drops.get() == 0
            && before.live == after.live
            && checksum == digest(input.words[..last].iter().copied()),
        "refusal lost the input, allocator or live prefix",
    )?;

    // Retry the exact returned inputs. Moving out releases storage, not the payload.
    let retry =
        Box::try_new_in(parts.value, parts.allocator).map_err(|err| Error::other(err.error()))?;
    let recovered = retry.into_inner();
    require(
        drops.get() == 0 && recovered.word == input.words[last],
        "premature payload drop",
    )?;
    Counts::inspect::<Ticket, _>(&trace, n, 1, 1)?;
    drop(recovered);
    require(drops.get() == 1, "missing recovered payload drop")?;
    drop(prefix);
    Counts::inspect::<Ticket, _>(&trace, n, n, 1)?;
    require(drops.get() == n, "payload destruction count mismatch")?;
    Ok(Failure {
        step: last as u64,
        cause: "exhausted-return-value-and-allocator",
        expected: true,
        completed: last as u64,
        returned: 1,
        live_before: before.live,
        live_after: after.live,
        digest: checksum,
    })
}

pub(super) struct Audit;

impl Audit {
    pub(super) fn space<T: Payload>(
        config: &BenchConfig,
        output: &mut Output,
        input: &Input,
        values: &[T],
    ) -> Result<()> {
        let id = format!("box.live.{}", T::NAME);
        let mut spec = input.work(
            &id,
            Stage::Space,
            "hold n; take first ceil(n/2); drop rest; cumulative calls; Box requests only",
            input.expected::<T>(),
        );
        spec.allocator = "TracingAllocator-HostSystem";
        match config.inputs().stage {
            Stage::Plan => return output.plan(config, &spec),
            Stage::Verify | Stage::Space => {}
            _ => return Ok(()),
        }

        let n = values.len();
        let trace = TracingAllocator::new(HostSystem, n * 2).map_err(Error::other)?;
        let mut owners = Vec::with_capacity(n);
        for &value in values {
            let owner = Box::try_new_in(value, &trace).map_err(|err| Error::other(err.error()))?;
            require(from_ref(owner.get()).is_aligned(), "misaligned Box")?;
            owners.push(owner);
        }
        let held = Counts::inspect::<T, _>(&trace, n, 0, 0)?;
        let take = n.div_ceil(2);
        let moved: Vec<_> = owners.drain(..take).map(Box::into_inner).collect();
        let extracted = Counts::inspect::<T, _>(&trace, n, take, 0)?;
        let checksum = digest(
            moved
                .iter()
                .map(T::word)
                .chain(owners.iter().map(|owner| owner.word())),
        );
        require(
            checksum == spec.expected.digest && moved.len() + owners.len() == n,
            "contents changed after into_inner",
        )?;
        let remaining = owners.len();
        drop(owners);
        let dropped = Counts::inspect::<T, _>(&trace, n, n, 0)?;
        if config.inputs().stage == Stage::Verify {
            return output.check(
                &spec,
                Datum {
                    digest: checksum,
                    units_per_iter: n as u64,
                },
            );
        }
        held.emit(output, &spec, "held", n)?;
        extracted.emit(output, &spec, "extracted", remaining)?;
        dropped.emit(output, &spec, "dropped", 0)
    }

    pub(super) fn failure(config: &BenchConfig, output: &mut Output, input: &Input) -> Result<()> {
        let mut spec = input.work(
            "box.reject-new",
            Stage::Failure,
            "refuse final Ticket; retain prefix; retry returned value and allocator; check drops",
            digest(input.words[..input.words.len() - 1].iter().copied()),
        );
        spec.allocator = "TracingAllocator-FaultInjectingAllocator-HostSystem";
        spec.unit = "attempt";
        match config.inputs().stage {
            Stage::Plan => output.plan(config, &spec),
            Stage::Verify => {
                let row = reject(input)?;
                output.check(
                    &spec,
                    Datum {
                        digest: row.digest,
                        units_per_iter: row.completed + 1,
                    },
                )
            }
            Stage::Failure => output.failure(&spec, reject(input)?),
            _ => Ok(()),
        }
    }
}
