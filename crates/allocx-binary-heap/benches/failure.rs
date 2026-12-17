//! Streaming extension commits a prefix and returns the rejected item.
//! Transactional append instead borrows both buffers and must preserve them
//! intact. In both cases retry on the original heap and verify all owners.

use std::io::{Error, Result};

use allocx_bench::{BenchConfig, Comparison, Datum, Failure, Output, Stage, Workload};
use allocx_binary_heap::{BatchError, BinaryHeap};
use allocx_core::{AllocError, ReserveError};
use allocx_vec::{ExchangeError, ExchangeSide};

use super::{metrics::Meter, trajectory::Fixture};

#[derive(Clone, Copy)]
pub(super) enum Refusal {
    Extend,
    Scratch,
    Grow,
}

fn state(mut committed: Vec<u64>, rest: impl IntoIterator<Item = u64>) -> u64 {
    committed.sort_unstable();
    Fixture::digest(
        [committed.len() as u64]
            .into_iter()
            .chain(committed)
            .chain(rest),
    )
}

fn restored(mut heap: BinaryHeap<u64, &Meter>, data: &[u64]) -> Result<()> {
    let mut sorted = data.to_vec();
    sorted.sort_unstable();
    for key in sorted.into_iter().rev() {
        Fixture::ensure(heap.pop() == Some(key), "recovery lost a key")?;
    }
    Fixture::ensure(heap.is_empty(), "recovery duplicated a key")
}

impl Refusal {
    fn exercise(self, data: &[u64]) -> Result<Failure<'static>> {
        let meter = Meter::default();
        let n = data.len();
        let old = n / 4;
        let cap = if matches!(self, Self::Extend) {
            n / 2
        } else {
            old
        };
        let mut heap = BinaryHeap::from_vec(Fixture::vector(&data[..old], cap, &meter)?);
        let original = heap.iter().as_slice().as_ptr();
        let denied = ReserveError::Alloc(AllocError::exhausted());
        let failure = match self {
            Self::Extend => {
                let mut iter = data[old..].iter().copied();
                let live_before = meter.live();
                meter.deny(true);
                let err = heap.try_extend(&mut iter).expect_err("refused growth");
                let live_after = meter.live();
                let reserve = err.error();
                let rejected = err.into_value();
                Fixture::ensure(
                    reserve == denied
                        && meter.rejected() == 1
                        && rejected == data[cap]
                        && iter.clone().eq(data[cap + 1..].iter().copied()),
                    "incorrect failed item or tail",
                )?;
                Fixture::ensure(
                    heap.len() == cap
                        && heap.usable_capacity() == cap
                        && heap.iter().as_slice().as_ptr() == original,
                    "incorrect committed prefix",
                )?;
                Fixture::ordered(heap.iter().as_slice())?;
                let mut remaining = [rejected].into_iter().chain(iter);
                let digest = state(heap.iter().copied().collect(), remaining.clone());
                meter.deny(false);
                heap.try_extend(&mut remaining)
                    .map_err(|_| Error::other("extension retry failed"))?;
                Failure {
                    step: (cap - old) as u64,
                    cause: "extend-growth-denied",
                    expected: true,
                    completed: (cap - old) as u64,
                    returned: 1,
                    live_before,
                    live_after,
                    digest,
                }
            }
            Self::Scratch | Self::Grow => {
                let before = heap.iter().copied().collect::<Vec<_>>();
                let mut batch = Fixture::vector(&data[old..], n - old, &meter)?;
                let ptr = batch.as_ptr();
                let mut order = vec![usize::MAX; n];
                let live_before = meter.live();
                meter.deny(true);
                let scratch = matches!(self, Self::Scratch);
                let slots = if scratch { n - 1 } else { n };
                let result = heap.try_append_batch(&mut batch, &mut order[..slots]);
                let live_after = meter.live();
                let (cause, error) = if scratch {
                    (
                        "batch-scratch-short",
                        BatchError::ScratchTooSmall { required: n },
                    )
                } else {
                    (
                        "batch-growth-denied",
                        BatchError::Exchange(ExchangeError::Reserve {
                            side: ExchangeSide::Destination,
                            cause: denied,
                        }),
                    )
                };
                Fixture::ensure(
                    result == Err(error) && meter.rejected() == usize::from(!scratch),
                    "wrong batch rejection",
                )?;
                Fixture::ensure(
                    heap.usable_capacity() == old
                        && heap.iter().as_slice().as_ptr() == original
                        && heap.iter().as_slice() == before
                        && batch.as_ptr() == ptr
                        && batch.usable_capacity() == n - old
                        && batch.as_slice() == &data[old..],
                    "transaction changed an owner",
                )?;
                let digest = state(heap.iter().copied().collect(), batch.iter().copied());
                meter.deny(false);
                heap.try_append_batch(&mut batch, &mut order)
                    .map_err(|_| Error::other("batch retry failed"))?;
                Fixture::ensure(
                    batch.is_empty() && batch.usable_capacity() == n - old && batch.as_ptr() == ptr,
                    "batch retry lost storage",
                )?;
                Failure {
                    step: 0,
                    cause,
                    expected: true,
                    completed: 0,
                    returned: 0,
                    live_before,
                    live_after,
                    digest,
                }
            }
        };
        Fixture::ensure(
            failure.live_before == failure.live_after,
            "denial changed retained requests",
        )?;
        restored(heap, data)?;
        meter.released()?;
        Ok(failure)
    }

    pub(super) fn run(cfg: &BenchConfig, out: &mut Output, data: &[u64], seed: u64) -> Result<()> {
        for (op, id) in [
            (Self::Extend, "heap.reject-extend.v1"),
            (Self::Scratch, "heap.reject-batch-scratch.v1"),
            (Self::Grow, "heap.reject-batch-grow.v1"),
        ] {
            let committed = if matches!(op, Self::Extend) {
                data.len() / 2
            } else {
                data.len() / 4
            };
            let expected = Datum {
                units_per_iter: 1,
                digest: state(
                    data[..committed].to_vec(),
                    data[committed..].iter().copied(),
                ),
            };
            let work = Workload {
                id,
                lane: Stage::Failure,
                seed,
                items: data.len() as u64,
                unit: "attempt",
                setup: "Floyd prefix floor(N/4); extend to floor(N/2) then return one item, or batch borrows both buffers unchanged; retry and drain",
                allocator: "System with request rejection; live bytes exclude scratch",
                trace_digest: Fixture::trace(id, data),
                expected,
                comparison: Comparison::Absolute,
            };
            match cfg.inputs().stage {
                Stage::Plan => out.plan(cfg, &work)?,
                stage @ (Stage::Failure | Stage::Verify) => {
                    let row = op.exercise(data)?;
                    Fixture::ensure(
                        row.digest == work.expected.digest,
                        "incorrect failure state",
                    )?;
                    if stage == Stage::Failure {
                        out.failure(&work, row)?;
                    } else {
                        out.check(
                            &work,
                            Datum {
                                units_per_iter: 1,
                                digest: row.digest,
                            },
                        )?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
