//! Prepare exact capacity, reject the first growth request, then release both
//! owners. Unlike the timed cases the injected failure has no std counterpart.

use allocx_bench::{Comparison, Datum, Failure, HostSystem, Output, Stage, Workload};
use allocx_core::{AllocError, ReserveError};
use allocx_vec::{ExchangeError, ExchangeSide, Vec as AxVec};
use std::io::{Error, Result};

use super::{meter::Meter, suite::Run};

#[derive(Clone, Copy)]
pub(super) enum Reject {
    Push,
    Destination,
    Exchange,
}

impl Reject {
    fn other(self, data: &[u32]) -> &[u32] {
        match self {
            Self::Push => &[],
            Self::Destination => &data[..32],
            Self::Exchange => &data[..8],
        }
    }

    fn exercise(self, data: &[u32]) -> Result<Failure<'static>> {
        let rhs = self.other(data);
        let meter = Meter::<HostSystem>::new(false);
        let mut source = AxVec::try_with_capacity_in(data.len(), &meter).map_err(Error::other)?;
        let mut exchange = AxVec::try_with_capacity_in(rhs.len(), &meter).map_err(Error::other)?;
        source.try_extend_from_slice(data).map_err(Error::other)?;
        exchange.try_extend_from_slice(rhs).map_err(Error::other)?;
        let live_before = meter.live() as u64;
        let before = (source.as_slice().as_ptr(), exchange.as_slice().as_ptr());
        meter.enable(false);
        let refusal = ReserveError::Alloc(AllocError::exhausted());
        let (cause, returned) = match self {
            Self::Push => {
                let rejected = !data[0];
                let err = source.try_push(rejected).expect_err("push must fail");
                Run::ensure(
                    err.error() == refusal && err.into_value() == rejected,
                    "lost rejected item",
                )?;
                ("push-allocation-refused", 1)
            }
            Self::Destination => {
                Run::ensure(
                    source.try_exchange_range(8..16, &mut exchange)
                        == Err(ExchangeError::Reserve {
                            side: ExchangeSide::Destination,
                            cause: refusal,
                        }),
                    "destination refusal",
                )?;
                ("destination-allocation-refused", 0)
            }
            Self::Exchange => {
                Run::ensure(
                    source.try_exchange_range(8..40, &mut exchange)
                        == Err(ExchangeError::Reserve {
                            side: ExchangeSide::Exchange,
                            cause: refusal,
                        }),
                    "exchange refusal",
                )?;
                ("exchange-allocation-refused", 0)
            }
        };
        let live_after = meter.live() as u64;
        Run::ensure(
            live_before == live_after && meter.rejects() == 1,
            "expected one refusal and unchanged live bytes",
        )?;
        Run::ensure(
            before == (source.as_slice().as_ptr(), exchange.as_slice().as_ptr())
                && source.usable_capacity() == data.len()
                && exchange.usable_capacity() == rhs.len()
                && source.as_slice() == data
                && exchange.as_slice() == rhs,
            "refusal changed a vector",
        )?;
        let digest = combined(source.as_slice(), exchange.as_slice());
        drop((source, exchange));
        meter.released()?;
        Ok(Failure {
            step: 0,
            cause,
            expected: true,
            completed: 0,
            returned,
            live_before,
            live_after,
            digest,
        })
    }
}

fn combined(lhs: &[u32], rhs: &[u32]) -> u64 {
    Run::tag(lhs)
        ^ if rhs.is_empty() {
            0
        } else {
            Run::tag(rhs).rotate_left(21)
        }
}

impl Reject {
    pub(super) fn run(run: &Run<'_>, out: &mut Output) -> Result<()> {
        for (op, id) in [
            (Reject::Push, "vec.reject-push.v1"),
            (Reject::Destination, "vec.reject-splice.v1"),
            (Reject::Exchange, "vec.reject-exchange.v1"),
        ] {
            let expected = Datum {
                units_per_iter: 1,
                digest: combined(run.data(), op.other(run.data())),
            };
            let work = Workload {
                id,
                lane: Stage::Failure,
                seed: run.seed(),
                items: run.data().len() as u64,
                unit: "attempt",
                setup: "exact u32 buffers; refuse allocation at first operation, splice borrows both vectors",
                allocator: "System default helper with request rejection",
                trace_digest: run.trace(id),
                expected,
                comparison: Comparison::Absolute,
            };
            match run.stage() {
                Stage::Plan => out.plan(run.config(), &work)?,
                Stage::Verify => {
                    let result = op.exercise(run.data())?;
                    out.check(
                        &work,
                        Datum {
                            digest: result.digest,
                            units_per_iter: 1,
                        },
                    )?;
                }
                Stage::Failure => out.failure(&work, op.exercise(run.data())?)?,
                _ => {}
            }
        }
        Ok(())
    }
}
