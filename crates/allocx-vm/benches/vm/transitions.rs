//! Only one transition contributes elapsed time. Table setup, writing a
//! preceding lease, checking observations and final disposal are outside it.

use std::{
    io::Result,
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use allocx_source::ExtentSource;
use allocx_vm::{VmMode, VmOptions, VmPlan, VmSource};

use super::fixture::{Host, Input, Table};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Step {
    Reserve,
    Commit,
    First,
    Release,
    Discard,
    Reactivate,
    Retouch,
    Close,
}

fn elapsed<T>(duration: &mut Duration, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = f();
    *duration += start.elapsed();
    result
}

fn datum(units: usize, observed: usize) -> Datum {
    Datum {
        units_per_iter: units as u64,
        digest: observed as u64,
    }
}

impl Step {
    fn details(self) -> (&'static str, &'static str) {
        match self {
            Self::Reserve => ("vm.reserve.v1", "reserve and bind prepared bitmap"),
            Self::Commit => (
                "vm.commit.v1",
                "acquire fresh range; batch 16 vs 1; no touch",
            ),
            Self::First => (
                "vm.first-touch.v1",
                "first volatile store per page after initial acquire",
            ),
            Self::Release => (
                "vm.release.v1",
                "return one whole hot lease; no discard; reacquire excluded",
            ),
            Self::Discard => (
                "vm.decommit.v1",
                "discard N*P-1 bytes rounded up after touching N pages; batch 16 vs 1",
            ),
            Self::Reactivate => (
                "vm.reactivate.v1",
                "acquire after discarding an untouched mapping",
            ),
            Self::Retouch => (
                "vm.retouch.v1",
                "volatile store per reacquired page after dirty + discard",
            ),
            Self::Close => (
                "vm.close.v1",
                "close empty reservation, reset page metadata",
            ),
        }
    }

    fn expected(self, input: &Input) -> Datum {
        match self {
            Self::First | Self::Retouch => datum(input.pages, input.pages),
            Self::Close => datum(1, 0),
            _ => datum(1, input.pages * input.page),
        }
    }

    fn transition(self, vm: &mut VmSource<'_>, input: &Input, clock: &mut Duration) -> Datum {
        let p = input.page;
        let size = p * input.pages;
        let req = Host::request(size, p);
        let mark = input.seed as u8;
        if self == Self::Commit {
            let lease = elapsed(clock, || vm.try_acquire(req)).expect("first commit");
            assert_eq!(vm.committed_bytes(), Some(size));
            let got = lease.len();
            Host::release(vm, lease);
            return datum(1, got);
        }
        let lease = vm.try_acquire(req).expect("prepare lease");
        if self == Self::Release {
            elapsed(clock, || Host::release(vm, lease));
            assert_eq!(vm.active_leases(), 0);
            return datum(1, vm.committed_free_pages() * p);
        }
        if self == Self::First {
            elapsed(clock, || Host::touch(&lease, p, mark));
            let count = Host::check_touch(&lease, p, mark);
            Host::release(vm, lease);
            return datum(count, count);
        }
        if self != Self::Reactivate {
            Host::touch(&lease, p, mark);
        }
        Host::release(vm, lease);
        if self == Self::Discard {
            let report = elapsed(clock, || vm.try_decommit_free(size - 1)).expect("discard");
            assert_eq!(report.committed_bytes_remaining(), Some(0));
            return datum(1, report.bytes_decommitted());
        }
        let report = vm.try_decommit_free(size).expect("discard before reuse");
        assert_eq!(report.bytes_decommitted(), size);
        if self == Self::Reactivate {
            let lease = elapsed(clock, || vm.try_acquire(req)).expect("reactivation");
            let got = lease.len();
            Host::release(vm, lease);
            return datum(1, got);
        }
        let lease = vm.try_acquire(req).expect("after discard");
        elapsed(clock, || Host::touch(&lease, p, !mark));
        let count = Host::check_touch(&lease, p, !mark);
        Host::release(vm, lease);
        datum(count, count)
    }

    fn measure(self, input: &Input, batch: usize, n: usize) -> (Datum, Duration) {
        let options = VmOptions::default().with_max_batch_pages(batch);
        let plan =
            VmPlan::try_new(input.pages * input.page, VmMode::Bitmap, options).expect("plan");
        let mut table = Table::new(plan);
        let mut clock = Duration::ZERO;
        let mut result = datum(0, 0);
        if self == Self::Release {
            let mut vm = table.open();
            let lease = vm
                .try_acquire(Host::request(plan.reserved_len(), input.page))
                .expect("prime");
            Host::release(&mut vm, lease);
            for _ in 0..n {
                result = self.transition(&mut vm, input, &mut clock);
            }
            vm.try_close().expect("release fixture");
        } else {
            for _ in 0..n {
                let mut vm = if self == Self::Reserve {
                    elapsed(&mut clock, || table.open())
                } else {
                    table.open()
                };
                if self == Self::Close {
                    elapsed(&mut clock, || vm.try_close()).expect("measured close");
                    result = datum(1, vm.confirmed_reserved_bytes().expect("closed"));
                } else {
                    result = if self == Self::Reserve {
                        datum(1, vm.confirmed_reserved_bytes().expect("reserved"))
                    } else {
                        self.transition(&mut vm, input, &mut clock)
                    };
                    vm.try_close().expect("dispose reservation");
                }
            }
        }
        (result, clock)
    }
}

impl Step {
    pub(super) fn sample(config: &BenchConfig, out: &mut Output, input: &Input) -> Result<()> {
        for step in [
            Step::Reserve,
            Step::Commit,
            Step::First,
            Step::Release,
            Step::Discard,
            Step::Reactivate,
            Step::Retouch,
            Step::Close,
        ] {
            let (id, description) = step.details();
            let paired = matches!(step, Step::Commit | Step::Discard);
            let setup = format!(
                "{description}; page={} B; one span per transition",
                input.page
            );
            let expected = step.expected(input);
            let work = Workload {
                id,
                lane: Stage::Timing,
                seed: input.seed,
                items: input.pages as u64,
                unit: if expected.units_per_iter == 1 {
                    "transition"
                } else {
                    "page"
                },
                setup: &setup,
                allocator: "bitmap-batch16",
                trace_digest: (step as u64) << 56
                    | (input.pages as u64) << 32
                    | (input.page as u64) << 8
                    | input.seed & 255,
                expected,
                comparison: if paired {
                    Comparison::Paired("bitmap-batch1")
                } else {
                    Comparison::Absolute
                },
            };
            match config.inputs().stage {
                Stage::Plan => out.plan(config, &work)?,
                Stage::Verify => {
                    let (observed, _) = step.measure(input, 16, 1);
                    if paired {
                        let (a, _) = step.measure(input, 1, 1);
                        Host::check(observed.digest, a.digest)?;
                        Host::check(observed.units_per_iter, a.units_per_iter)?;
                    }
                    out.check(&work, observed)?;
                }
                Stage::Timing => out.execute_timed(
                    config,
                    &work,
                    |n| Ok(step.measure(input, 1, n)),
                    |n| Ok(step.measure(input, 16, n)),
                )?,
                _ => {}
            }
        }
        Ok(())
    }
}
