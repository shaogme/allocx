//! Recovery contracts have no equivalent paired std operation. Each failure
//! checks exact returned resources, prefix and drop, not a synthetic latency.

use std::{
    cell::Cell,
    fmt::{self, Display, Formatter},
    io::{Error, Result},
};

use allocx_bench::{Comparison, Datum, Failure, HostSystem, Output, Stage, Workload};
use allocx_core::{AllocError, ReserveError};
use allocx_string::{String as Text, StringEditError, StringIndexError, WriteFmtCause};
use allocx_vec::Vec as Bytes;

use super::{storage::Meter, suite::Run};

const FRAGMENT: &str = "界";

#[derive(Clone, Copy)]
pub(super) enum Reject {
    Boundary,
    Bounds,
    Invalid,
    Formatter,
    Storage,
}

struct Callback {
    refuse_storage: bool,
    calls: Cell<usize>,
    both_rejected: Cell<bool>,
}

impl Display for Callback {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.calls.set(self.calls.get() + 1);
        f.write_str(FRAGMENT)?;
        if !self.refuse_storage {
            return Err(fmt::Error);
        }
        // One byte still fits. Neither swallowing the four-byte failure nor
        // switching to a smaller write may bypass the first storage error.
        let rejected = f.write_str("🦀").is_err();
        let latched = f.write_str("!").is_err();
        self.both_rejected.set(rejected && latched);
        Ok(())
    }
}

type Account = Meter<HostSystem>;

struct Spec {
    id: &'static str,
    cause: &'static str,
    setup: &'static str,
}

impl Reject {
    fn label(self) -> Spec {
        match self {
            Self::Boundary => Spec {
                id: "string.reject.boundary.v1",
                cause: "not-char-boundary",
                setup: "attempt insert inside scalar; also check remove and truncate",
            },
            Self::Bounds => Spec {
                id: "string.reject.bounds.v1",
                cause: "out-of-bounds",
                setup: "attempt insert past end; also check remove at end and truncate past end",
            },
            Self::Invalid => Spec {
                id: "string.reject.invalid-utf8.v1",
                cause: "invalid-utf8",
                setup: "replace middle scalar lead byte with FF; recover original vector",
            },
            Self::Formatter => Spec {
                id: "string.reject.formatter.v1",
                cause: "formatter-error",
                setup: "after one complete 3-byte fragment formatter returns error; roll back",
            },
            Self::Storage => Spec {
                id: "string.reject.storage.v1",
                cause: "format-allocation-refused",
                setup: "after one complete 3-byte fragment refuse growth; swallow, retry 1 byte, roll back",
            },
        }
    }

    fn formatted(self) -> bool {
        matches!(self, Self::Formatter | Self::Storage)
    }

    fn index(self, input: &str) -> usize {
        if matches!(self, Self::Boundary) {
            input
                .char_indices()
                .find(|(_, c)| c.len_utf8() > 1)
                .expect("mixed widths")
                .0
                + 1
        } else {
            input.len() + 1
        }
    }

    fn check_index(self, text: &mut Text<&Account>) -> Result<()> {
        let len = text.len();
        let index = self.index(text.as_str());
        let error = if index > len {
            StringIndexError::OutOfBounds { index, len }
        } else {
            StringIndexError::NotCharBoundary { index }
        };
        Run::ensure(
            text.try_insert_str(index, "x") == Err(StringEditError::Index(error))
                && text.truncate(index) == Err(error)
                && text.remove(index) == Err(error)
                && text.remove(len) == Err(StringIndexError::OutOfBounds { index: len, len }),
            "index rejection classification",
        )
    }

    fn check_format(self, text: &mut Text<&Account>) -> Result<()> {
        let start = text.len();
        let callback = Callback {
            refuse_storage: matches!(self, Self::Storage),
            calls: Cell::new(0),
            both_rejected: Cell::new(false),
        };
        let failure = text
            .try_write_fmt(format_args!("{callback}"))
            .expect_err("partial append");
        let expected = if callback.refuse_storage {
            WriteFmtCause::Reserve(ReserveError::Alloc(AllocError::exhausted()))
        } else {
            WriteFmtCause::Format
        };
        Run::ensure(
            callback.calls.get() == 1
                && callback.both_rejected.get() == callback.refuse_storage
                && failure.cause() == expected
                && failure.original_len() == start
                && failure.appended_bytes() == FRAGMENT.len(),
            "formatted append lost cause, progress or single-pass semantics",
        )
    }

    fn bytes(self, run: &Run<'_>) -> Vec<u8> {
        let mut expected = run.text().as_bytes().to_vec();
        if self.formatted() {
            expected.extend_from_slice(FRAGMENT.as_bytes());
        } else if matches!(self, Self::Invalid) {
            let (at, _) = run
                .text()
                .char_indices()
                .nth(run.items() as usize / 2)
                .expect("middle");
            expected[at] = 0xff;
        }
        expected
    }

    fn exercise(self, run: &Run<'_>, expected: &[u8]) -> Result<Failure<'static>> {
        let capacity = expected.len() + usize::from(self.formatted());
        let meter = Account::new(false, capacity);
        let (before, after, digest);
        if matches!(self, Self::Invalid) {
            let mut raw = Bytes::try_with_capacity_in(capacity, &meter).map_err(Error::other)?;
            raw.try_extend_from_slice(expected).map_err(Error::other)?;
            let ptr = raw.as_slice().as_ptr();
            before = meter.live();
            let failure = Text::try_from_utf8(raw)
                .err()
                .ok_or_else(|| Error::other("invalid UTF-8 accepted"))?;
            let bad = expected
                .iter()
                .position(|&byte| byte == 0xff)
                .expect("invalid byte");
            Run::ensure(
                failure.valid_up_to() == bad && failure.error_len() == Some(1),
                "wrong UTF-8 error",
            )?;
            let recovered = failure.into_bytes();
            after = meter.live();
            Run::ensure(
                recovered.as_slice() == expected
                    && recovered.as_slice().as_ptr() == ptr
                    && recovered.usable_capacity() == capacity,
                "failed UTF-8 conversion lost storage",
            )?;
            digest = run.trace("returned", recovered.as_slice());
        } else {
            let mut text = Text::try_with_capacity_in(capacity, &meter).map_err(Error::other)?;
            text.try_push_str(run.text()).map_err(Error::other)?;
            before = meter.live();
            let ptr = text.as_ptr();
            if self.formatted() {
                self.check_format(&mut text)?;
            } else {
                self.check_index(&mut text)?;
            }
            after = meter.live();
            Run::ensure(
                text.as_bytes() == expected
                    && text.usable_capacity() == capacity
                    && text.as_ptr() == ptr,
                "error changed contents or owner unexpectedly",
            )?;
            digest = run.trace("returned", text.as_bytes());
            text.truncate(run.text().len()).expect("original boundary");
            Run::ensure(
                text.as_str() == run.text() && text.usable_capacity() == capacity,
                "partial rollback",
            )?;
        }
        meter.released(usize::from(matches!(self, Self::Storage)))?;
        Run::ensure(
            before == capacity && after == before,
            "failure changed live bytes",
        )?;
        let completed = u64::from(self.formatted());
        Ok(Failure {
            step: completed,
            cause: self.label().cause,
            expected: true,
            completed,
            returned: u64::from(matches!(self, Self::Invalid)),
            live_before: before as u64,
            live_after: after as u64,
            digest,
        })
    }

    pub(super) fn run(run: &Run<'_>, out: &mut Output) -> Result<()> {
        for reject in [
            Self::Boundary,
            Self::Bounds,
            Self::Invalid,
            Self::Formatter,
            Self::Storage,
        ] {
            let Spec { id, setup, .. } = reject.label();
            let expected = reject.bytes(run);
            let work = Workload {
                id,
                seed: run.seed(),
                lane: Stage::Failure,
                items: run.items(),
                unit: if reject.formatted() {
                    "fragment"
                } else {
                    "attempt"
                },
                expected: Datum {
                    units_per_iter: 1,
                    digest: run.trace("returned", &expected),
                },
                comparison: Comparison::Absolute,
                allocator: "System helper capped at initial byte capacity",
                trace_digest: run.trace(id, &expected),
                setup,
            };
            match run.stage() {
                Stage::Plan => out.plan(run.config(), &work)?,
                Stage::Verify => {
                    let row = reject.exercise(run, &expected)?;
                    out.check(
                        &work,
                        Datum {
                            units_per_iter: 1,
                            digest: row.digest,
                        },
                    )?;
                }
                Stage::Failure => out.failure(&work, reject.exercise(run, &expected)?)?,
                _ => {}
            }
        }
        Ok(())
    }
}
