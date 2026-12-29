//! Compare completed append traces, never early refusal against success.
//! See benches/README.md for boundaries, controls and metric definitions.
use std::{
    alloc::Layout,
    env, fs,
    hint::black_box,
    io::{Error, Result},
    mem::{MaybeUninit, size_of, size_of_val},
    time::{Duration, Instant},
};

use allocx::{
    buddy::{Buddy, BuddyOptions, Geometry, Inline64K},
    buffer::BufferSource,
    core::{AllocError, AllocRequest, BlockGuard, ExactOnly, Release, ReserveError},
    quota::{Quota, QuotaLimits, QuotaStats},
    shard::{Bucket, FixedHome, FixedPools, ProbePolicy},
    slab::{Inline, Slab, SlabOptions},
    vec::{GrantPolicy, Growth, ReservePolicy, Vec as AxVec},
};
use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, Observation, Output, Stage, Workload,
    pin_current_worker,
};

const STOPS: [usize; 7] = [128, 129, 150, 170, 171, 256, 257];

#[repr(align(65536))]
struct Storage([MaybeUninit<u8>; 65536]);

#[repr(align(64))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Aligned(u8);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Path {
    Direct,
    Stack,
    Slab,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Double,
    Each,
    Grant,
    Capped,
}

#[derive(Clone, Copy)]
struct Trace {
    path: Path,
    initial: usize,
    stop: usize,
    full: bool,
    reference: Policy,
}

#[derive(Default)]
struct Report {
    completed: usize,
    before: usize,
    returned: u64,
    refusal: Option<ReserveError>,
    requested: usize,
    access: usize,
    initialized: usize,
    capacity: usize,
    resized: usize,
    moved: usize,
    copied: usize,
    owner: usize,
    elapsed: Duration,
    digest: u64,
}

impl Policy {
    fn name(self) -> &'static str {
        match self {
            Self::Double => "geometric-exact",
            Self::Each => "exact",
            Self::Grant => "grant",
            Self::Capped => "grant-exact-control",
        }
    }
}

trait Payload: Copy + Eq {
    fn generate(value: u64) -> Self;

    fn fold(&self) -> u64;
}

impl Payload for [u64; 3] {
    fn generate(value: u64) -> Self {
        [value, value.rotate_left(17), !value]
    }

    fn fold(&self) -> u64 {
        self[0] ^ self[1] ^ self[2].rotate_left(5)
    }
}

impl Payload for u8 {
    fn generate(value: u64) -> Self {
        value as u8
    }

    fn fold(&self) -> u64 {
        u64::from(*self)
    }
}

impl Payload for Aligned {
    fn generate(value: u64) -> Self {
        Self(value as u8)
    }

    fn fold(&self) -> u64 {
        u64::from(self.0)
    }
}

fn digest<T: Payload>(data: &[T]) -> u64 {
    data.iter()
        .fold(data.len() as u64, |acc, x| acc.wrapping_mul(37) ^ x.fold())
}

fn trial<'a, T: Payload, A: Release, const AUDIT: bool>(
    a: &'a A,
    trace: Trace,
    policy: Policy,
    values: &[T],
    build: impl FnOnce(usize, usize, &'a A) -> AxVec<T, &'a A>,
) -> Report {
    let mut report = Report::default();
    let limit = if policy == Policy::Capped {
        trace.initial * size_of::<T>()
    } else {
        isize::MAX as usize
    };
    let clock = Instant::now();
    let mut v = build(trace.initial, limit, a);
    for &value in black_box(values) {
        let old = v.as_ptr();
        let full = v.len() == v.usable_capacity();
        let n = v.len();
        if AUDIT && full {
            report.before = v.allocation_request().expect("live").layout().size();
        }
        if matches!(policy, Policy::Each | Policy::Capped)
            && let Err(error) = v.try_reserve_with(1, ReservePolicy::exact())
        {
            report.refusal = Some(error);
            break;
        }
        if let Err(error) = v.try_push(value) {
            report.refusal = Some(error.error());
            assert!(error.into_value() == value);
            report.returned = 1;
            break;
        }
        if AUDIT && full {
            report.resized += 1;
            if v.as_ptr() != old {
                report.moved += 1;
                report.copied += n * size_of::<T>();
            }
        }
    }
    black_box(v.as_slice());
    report.elapsed = clock.elapsed();
    report.completed = v.len();
    assert_eq!(v.len(), trace.expected(policy));
    assert!(v.as_slice() == &values[..v.len()]);
    report.digest = digest(v.as_slice());
    report.requested = v.allocation_request().expect("nonempty").layout().size();
    if trace.full {
        let error = if trace.path == Path::Slab {
            AllocError::unsupported_layout()
        } else {
            AllocError::exhausted()
        };
        assert_eq!(report.refusal, Some(ReserveError::Alloc(error)));
        assert_eq!(report.before, report.requested);
    }
    report.access = v.granted_bytes();
    report.initialized = size_of_val(v.as_slice());
    report.capacity = v.usable_capacity();
    report.owner = size_of_val(&v);
    report
}

impl Trace {
    fn expected(self, p: Policy) -> usize {
        if !self.full {
            return self.stop;
        }
        match (self.path, p) {
            (Path::Slab, Policy::Double) => 17,
            (Path::Slab, _) => 25,
            (_, Policy::Grant) | (Path::Direct, Policy::Each | Policy::Capped) => 170,
            _ => 128,
        }
    }

    fn batch<T: Payload, A: Release, const AUDIT: bool>(
        self,
        a: &A,
        data: &[T],
        p: Policy,
        n: usize,
    ) -> Report {
        let layout = Layout::from_size_align(4096, 8).expect("block");
        let request = AllocRequest::try_new(layout).expect("non-empty");
        let mut pressure = [const { None }; 15];
        if self.full && self.path != Path::Slab {
            for other in &mut pressure {
                *other = Some(BlockGuard::try_new(a, request).expect("pressure"));
            }
        }
        let mut elapsed = Duration::ZERO;
        let mut result = Report::default();
        for _ in 0..n {
            result = match p {
                Policy::Grant | Policy::Capped => {
                    trial::<_, _, AUDIT>(a, self, p, data, |n, c, a| {
                        AxVec::try_with_capacity_with_policy_in(
                            n,
                            a,
                            ReservePolicy::new(
                                Growth::Minimum,
                                GrantPolicy::Bounded { max_bytes: c },
                            ),
                        )
                        .expect("initial block")
                    })
                }
                Policy::Double | Policy::Each => {
                    trial::<_, _, AUDIT>(&ExactOnly::new(a), self, p, data, |n, _, a| {
                        AxVec::try_with_capacity_in(n, a).expect("initial block")
                    })
                }
            };
            elapsed += result.elapsed;
        }
        result.elapsed = elapsed;
        result
    }

    fn execute<T: Payload, const AUDIT: bool>(self, data: &[T], p: Policy, n: usize) -> Report {
        let mut storage = Storage([MaybeUninit::uninit(); 65536]);
        if self.path == Path::Stack {
            let root = FixedPools::<1>::try_buddy(
                &mut storage.0,
                FixedHome::default(),
                ProbePolicy::OnlyHome,
            )
            .expect("pool");
            let q = Quota::with_access_limit(root, QuotaLimits::new(131072, 20), 131072);
            let result = self.batch::<_, _, AUDIT>(&q, data, p, n);
            assert_eq!(q.stats(), QuotaStats::default());
            return result;
        }
        let config = BuddyOptions {
            root_order: 16,
            min_order: 4,
        };
        let geometry = Geometry::try_new(config, 1).expect("one root");
        let a = Buddy::try_new_in(
            BufferSource::new(&mut storage.0),
            geometry,
            Inline64K::new(),
        )
        .expect("engine");
        let result = if self.path == Path::Slab {
            let opts = SlabOptions {
                slot_size: 25,
                slot_align: 8,
                slab_size: 64,
            };
            let slab = Slab::try_indexed_in(&a, opts, Inline::<1>::new()).expect("one slot");
            self.batch::<_, _, AUDIT>(&slab, data, p, n)
        } else {
            self.batch::<_, _, AUDIT>(&a, data, p, n)
        };
        assert_eq!(a.live_blocks(), 0);
        result
    }

    fn measure<T: Payload>(self, data: &[T], p: Policy, n: usize) -> (Datum, Duration) {
        let report = self.execute::<_, false>(data, p, n);
        (
            Datum {
                units_per_iter: 1,
                digest: report.digest,
            },
            report.elapsed,
        )
    }

    fn workload<'a, T: Payload>(
        self,
        data: &[T],
        id: &'a str,
        seed: u64,
        lane: Stage,
    ) -> Workload<'a> {
        Workload {
            id,
            lane,
            seed,
            items: data.len() as u64,
            unit: "build",
            setup: "Fresh vector per trajectory; construction + appends only. Verify prefix and drop outside the clock.",
            allocator: match self.path {
                Path::Direct => "Buddy",
                Path::Stack => "Quota/FixedPools/AllocMutex/Buddy",
                Path::Slab => "Slab/Buddy",
            },
            trace_digest: digest(data) ^ (self.initial as u64).rotate_left(15),
            expected: Datum {
                units_per_iter: 1,
                digest: digest(&data[..self.expected(Policy::Grant)]),
            },
            comparison: if self.full {
                Comparison::Absolute
            } else {
                Comparison::Paired(self.reference.name())
            },
        }
    }

    fn verify<T: Payload>(self, data: &[T]) -> Datum {
        let grant = self.execute::<_, true>(data, Policy::Grant, 1);
        let exact = self.execute::<_, true>(data, Policy::Each, 1);
        let capped = self.execute::<_, true>(data, Policy::Capped, 1);
        let _ordinary = self.execute::<_, true>(data, Policy::Double, 1);
        assert_eq!(exact.digest, capped.digest);
        assert_eq!(exact.requested, capped.requested);
        assert_eq!(exact.moved, capped.moved);
        assert_eq!(exact.copied, capped.copied);
        if self.initial == 128 && grant.completed <= 170 {
            assert_eq!(grant.resized, 0);
        }
        Datum {
            units_per_iter: 1,
            digest: grant.digest,
        }
    }

    fn process<T: Payload>(
        self,
        config: &BenchConfig,
        output: &mut Output,
        id: &str,
        seed: u64,
    ) -> Result<()> {
        let data: Vec<T> = (0..self.stop)
            .map(|i| T::generate(seed.wrapping_add(i as u64)))
            .collect();
        let stage = config.inputs().stage;
        let main = if self.full {
            Stage::Failure
        } else {
            Stage::Timing
        };
        for lane in [main, Stage::Space] {
            let work = self.workload(&data, id, seed, lane);
            match stage {
                Stage::Plan => output.plan(config, &work)?,
                Stage::Verify => output.check(&work, self.verify(&data))?,
                stage if stage != lane => continue,
                Stage::Timing => output.execute_timed(
                    config,
                    &work,
                    |n| Ok(self.measure(&data, self.reference, n)),
                    |n| Ok(self.measure(&data, Policy::Grant, n)),
                )?,
                Stage::Space | Stage::Failure => {
                    for p in [Policy::Double, Policy::Each, Policy::Grant, Policy::Capped] {
                        let report = self.execute::<_, true>(&data, p, 1);
                        report.emit(output, &work, p)?;
                    }
                }
                _ => return Err(Error::other("invalid lane")),
            }
        }
        Ok(())
    }
}

impl Report {
    fn emit(&self, output: &mut Output, work: &Workload<'_>, p: Policy) -> Result<()> {
        if work.lane == Stage::Failure {
            return output.failure(
                work,
                Failure {
                    step: self.completed as u64,
                    cause: &format!("{}:{:?}", p.name(), self.refusal),
                    expected: true,
                    completed: self.completed as u64,
                    returned: self.returned,
                    live_before: self.before as u64,
                    live_after: self.requested as u64,
                    digest: self.digest,
                },
            );
        }
        let binary = fs::metadata(env::current_exe()?)?.len();
        for (metric, (value, unit)) in [
            ("live-request", (self.requested, "byte")),
            ("accessible", (self.access, "byte")),
            ("initialized", (self.initialized, "byte")),
            ("capacity", (self.capacity, "element")),
            ("completed", (self.completed, "element")),
            ("successful-resizes", (self.resized, "operation")),
            ("relocations", (self.moved, "operation")),
            ("copied", (self.copied, "byte")),
            ("root-retained-peak", (65536, "byte")),
            ("owner", (self.owner, "byte")),
            ("single-bucket-type", (size_of::<Bucket<1>>(), "byte")),
            ("suite-binary", (binary as usize, "byte")),
        ] {
            output.observation(
                work,
                p.name(),
                Observation {
                    stage: "before-drop",
                    key: metric,
                    index: 0,
                    value: Some(value as u128),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )?;
        }
        Ok(())
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        return Ok(());
    };
    let inputs = config.inputs();
    if inputs.stage == Stage::Identity {
        println!("1,allocx,live_grants,buddy-slab,controlled-pools");
        return Ok(());
    }
    if inputs.part != "growth"
        || inputs.threads != 1
        || inputs.cpus.len() != 1
        || inputs.items.is_some()
        || !inputs.params.is_empty()
        || inputs.size == "full"
    {
        return Err(Error::other("fixed single-worker trajectories only"));
    }
    pin_current_worker(inputs.cpus[0])?;
    let mut output = Output::open(&config)?;
    for &seed in &inputs.seeds {
        for (path, name) in [(Path::Direct, "direct"), (Path::Stack, "stack")] {
            for reference in [Policy::Double, Policy::Each] {
                for stop in STOPS {
                    let trace = Trace {
                        path,
                        initial: 128,
                        stop,
                        full: false,
                        reference,
                    };
                    let id = format!("{name}.{}.{stop}", reference.name());
                    trace.process::<[u64; 3]>(&config, &mut output, &id, seed)?;
                }
            }
            let tiny = Trace {
                path,
                initial: 3,
                stop: 64,
                full: false,
                reference: Policy::Double,
            };
            tiny.process::<u8>(&config, &mut output, &format!("{name}.small"), seed)?;
            tiny.process::<Aligned>(&config, &mut output, &format!("{name}.aligned"), seed)?;
            let full = Trace {
                path,
                initial: 128,
                stop: 171,
                full: true,
                reference: Policy::Double,
            };
            full.process::<[u64; 3]>(&config, &mut output, &format!("{name}.full"), seed)?;
        }
        let slab = Trace {
            path: Path::Slab,
            initial: 17,
            stop: 26,
            full: true,
            reference: Policy::Double,
        };
        slab.process::<u8>(&config, &mut output, "slab.full", seed)?;
    }
    output.finish()
}
