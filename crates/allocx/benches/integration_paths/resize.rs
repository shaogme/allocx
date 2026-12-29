//! Q admits the net increase. O and the staging hold must admit the move;
//! R and C must then admit a second, separately aligned VM lease.

use std::{
    hint::black_box,
    io::{Error, Result},
    mem::{size_of, size_of_val},
    time::{Duration, Instant},
};

use allocx::{
    arena::{Arena, Bump},
    core::{AllocError, Endpoint, Lease, ReserveError, Trim, Vm},
    quota::{Book, BudgetLimits, BudgetSnapshot, Overlap, Quota, QuotaLimits, QuotaStats},
    source::{BudgetedExtents, SourceOutcome},
    vec::{ReservePolicy, Vec as ClientVec},
    vm::{PageState, VmMode, VmOptions, VmPlan, VmSource},
};
use allocx_bench::{BenchConfig, Comparison, Datum, Failure, Observation, Output, Stage, Workload};

const WORD: usize = size_of::<u64>();

#[derive(Clone, Copy, Eq, PartialEq)]
enum Path {
    Grow,
    Transient,
    Overlap,
    Retained,
    Committed,
}

impl Path {
    fn id(self) -> &'static str {
        match self {
            Self::Grow => "integration.resize.v1",
            Self::Transient => "integration.reject-transient.v1",
            Self::Overlap => "integration.reject-overlap.v1",
            Self::Retained => "integration.reject-retained.v1",
            Self::Committed => "integration.reject-committed.v1",
        }
    }

    fn lanes(self) -> [Stage; 2] {
        match self {
            Self::Grow => [Stage::Space, Stage::Timing],
            _ => [Stage::Space, Stage::Failure],
        }
    }
}

pub(super) struct Trace {
    data: Vec<u64>,
    chunk: usize,
    page: usize,
}

fn digest(data: &[u64], capacity: usize) -> u64 {
    data.iter().fold(capacity as u64, |a, value| {
        (a ^ value)
            .rotate_left(13)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
    })
}

impl Trace {
    fn prepare(config: &BenchConfig, seed: u64) -> Result<Self> {
        let input = config.inputs();
        let n = match (input.size.as_str(), input.items) {
            ("smoke", None) => 256,
            ("small", None) => 16_384,
            ("custom", Some(n @ 1..=524_288)) => n,
            _ => {
                return Err(Error::other(
                    "resize supports smoke, small or 1..=524288 input words",
                ));
            }
        };
        let page = VmPlan::try_new(1, VmMode::Flat, VmOptions::default())
            .map_err(Error::other)?
            .page_size();
        let chunk = (2 * n * WORD).next_power_of_two().max(page);
        if input
            .memory_bytes
            .is_some_and(|limit| limit < (4 * chunk) as u64)
        {
            return Err(Error::other(
                "insufficient memory budget for resize fixture",
            ));
        }
        let data = (0..n)
            .map(|i| seed.wrapping_add(i as u64).rotate_left(17))
            .collect();
        Ok(Self { data, chunk, page })
    }

    fn old(&self) -> usize {
        size_of_val(self.data.as_slice())
    }

    fn limits(&self, path: Path) -> BudgetLimits {
        let cap = |bytes: usize, cut| bytes - usize::from(path == cut);
        BudgetLimits::unlimited()
            .with_transient(cap(self.chunk, Path::Transient))
            .with_overlap(cap(self.old() + self.chunk, Path::Overlap), 2)
            .with_retained(cap(2 * self.chunk, Path::Retained))
            .with_committed(cap(2 * self.chunk, Path::Committed))
            .with_reservation(3 * self.chunk)
            .with_metadata(3 * self.chunk / self.page * size_of::<PageState>())
    }

    fn workload(&self, seed: u64, path: Path, lane: Stage) -> Workload<'static> {
        let capacity = if path == Path::Grow {
            self.chunk / WORD
        } else {
            self.data.len()
        };
        Workload {
            id: path.id(),
            lane,
            seed,
            items: self.data.len() as u64,
            unit: "reserve",
            setup: "N live u64; target T=max(page,next_pow2(16N)) bytes. Time only Minimum + Exact reserve into a fresh second chunk; rejection lowers named limit by 1 byte.",
            allocator: "Vec/Quota/Overlap/Arena<Bump,2>/BudgetedExtents/VmSource<Flat>",
            trace_digest: digest(&self.data, self.chunk)
                ^ (self.page as u64).rotate_left(19)
                ^ path as u64,
            expected: Datum {
                units_per_iter: 1,
                digest: digest(&self.data, capacity),
            },
            comparison: Comparison::Absolute,
        }
    }
}

// Balances taken only at quiescent points, not during admission or OS calls.
struct Cut {
    stage: &'static str,
    requested: usize,
    held: usize,
    retained: usize,
    committed: usize,
    reserved: usize,
    metadata: usize,
}

impl Cut {
    fn read(stage: &'static str, book: &Book<3>, q: QuotaStats) -> Self {
        let b = book.snapshot();
        assert!(!b.corrupt() && !b.counters_saturated());
        for axis in [
            b.blocks(),
            b.overlap(),
            b.transient(),
            b.retained(),
            b.committed(),
            b.reservation(),
            b.metadata(),
        ] {
            assert_eq!((axis.pending, axis.uncertain), (0, 0));
            assert_eq!(axis.charged, axis.held);
        }
        assert_eq!(b.transient().charged, 0);
        assert_eq!(b.overlap().held, q.live_requested_bytes());
        assert_eq!(b.blocks().held, q.live_blocks());
        Self {
            stage,
            requested: q.live_requested_bytes(),
            held: b.overlap().held,
            retained: b.retained().held,
            committed: b.committed().held,
            reserved: b.reservation().held,
            metadata: b.metadata().held,
        }
    }
}

struct Evidence {
    elapsed: Duration,
    result: Datum,
    before: Cut,
    after: Cut,
    cleanup: [Cut; 4],
    peaks: BudgetSnapshot,
}

impl Evidence {
    fn record(&self, output: &mut Output, work: &Workload<'_>) -> Result<()> {
        let mut emit = |stage, key, bytes: usize| {
            output.observation(
                work,
                "candidate",
                Observation {
                    stage,
                    key,
                    index: 0,
                    value: Some(bytes as u128),
                    unit: "byte",
                    quality: "exact",
                    reason: "",
                },
            )
        };
        for cut in [&self.before, &self.after].into_iter().chain(&self.cleanup) {
            for (key, value) in [
                ("requested", cut.requested),
                ("overlap", cut.held),
                ("retained", cut.retained),
                ("committed", cut.committed),
                ("reserved", cut.reserved),
                ("vm_metadata", cut.metadata),
            ] {
                emit(cut.stage, key, value)?;
            }
        }
        let b = self.peaks;
        for (key, value) in [
            ("overlap_held", b.overlap().peak_held),
            ("overlap_charged", b.overlap().peak_charged),
            ("transient_charged", b.transient().peak_charged),
            ("retained_charged", b.retained().peak_charged),
            ("committed_charged", b.committed().peak_charged),
        ] {
            emit("peak", key, value)?;
        }
        Ok(())
    }

    fn refusal(&self, path: Path) -> Failure<'static> {
        let cause = match path {
            Path::Transient => "endpoint.transient",
            Path::Overlap => "endpoint.overlap",
            Path::Retained => "lease.retained",
            Path::Committed => "vm.committed",
            Path::Grow => panic!("successful path is not a refusal"),
        };
        Failure {
            step: 1,
            cause,
            expected: true,
            completed: 0,
            returned: 0,
            live_before: self.before.requested as u64,
            live_after: self.after.requested as u64,
            digest: self.result.digest,
        }
    }
}

fn check_peaks(trace: &Trace, path: Path, b: BudgetSnapshot) {
    let old = trace.old();
    let chunk = trace.chunk;
    for (axis, cut) in [
        (b.transient(), Path::Transient),
        (b.overlap(), Path::Overlap),
        (b.retained(), Path::Retained),
        (b.committed(), Path::Committed),
    ] {
        assert_eq!(axis.rejected, usize::from(cut == path));
        if cut == path {
            assert_eq!(axis.attempted, axis.limit + 1);
        }
    }
    // Each rejected admission cancels all outer pending holds. The peaks
    // distinguish them from a refusal that never reached that cut.
    assert_eq!(b.transient().peak_held, 0);
    assert_eq!(b.blocks().rejected, 0);
    let admitted = path == Path::Grow;
    let endpoint = matches!(path, Path::Grow | Path::Retained | Path::Committed);
    assert_eq!(
        b.transient().peak_charged,
        if path == Path::Transient { 0 } else { chunk }
    );
    assert_eq!(
        b.overlap().peak_charged,
        if endpoint { old + chunk } else { old }
    );
    assert_eq!(
        b.overlap().peak_held,
        if admitted { old + chunk } else { old }
    );
    assert_eq!(b.blocks().peak_held, if admitted { 2 } else { 1 });
    let leased = if admitted { 2 * chunk } else { chunk };
    assert_eq!(
        b.retained().peak_charged,
        if path == Path::Committed {
            2 * chunk
        } else {
            leased
        }
    );
    assert_eq!(b.retained().peak_held, leased);
    assert_eq!(b.committed().peak_charged, leased);
}

fn trial(trace: &Trace, path: Path, timed: bool) -> Evidence {
    let chunk = trace.chunk;
    let book = Book::<3>::new(trace.limits(path));
    // Three chunks guarantee two aligned leases even with a misaligned VM base.
    let mut table = vec![PageState::ReservedFree; 3 * chunk / trace.page];
    let metadata = size_of_val(table.as_slice());
    let vm = VmSource::try_new_budgeted(3 * chunk, &mut table, book.bind::<Vm>().expect("VM port"))
        .expect("reserve VM");
    let leases = BudgetedExtents::new(vm, book.bind::<Lease>().expect("lease port"));
    let mut arena = Arena::<_, Bump, 2>::try_chunked_in(leases, chunk.ilog2(), Bump)
        .map_err(|e| e.error())
        .expect("first chunk");
    let endpoint = Overlap::new(&arena, book.bind::<Endpoint>().expect("endpoint port"));
    let q = Quota::new(endpoint, QuotaLimits::new(chunk, 1));
    let mut v = ClientVec::try_with_capacity_in(trace.data.len(), &q).expect("exact prefill");
    for &word in &trace.data {
        v.try_push(word).expect("prefill");
    }
    let original = v.as_ptr();
    let before = Cut::read("prefill", &book, q.stats());
    assert_eq!(before.requested, trace.old());
    assert_eq!((before.retained, before.committed), (chunk, chunk));
    assert_eq!((before.reserved, before.metadata), (3 * chunk, metadata));

    let additional = chunk / WORD - v.len();
    let start = timed.then(Instant::now);
    let status = black_box(&mut v).try_reserve_with(black_box(additional), ReservePolicy::exact());
    let elapsed = start.map_or(Duration::ZERO, |start| start.elapsed());

    let after = Cut::read("resize", &book, q.stats());
    let peaks = book.snapshot();
    check_peaks(trace, path, peaks);
    if path == Path::Grow {
        status.expect("expansion");
        assert_ne!(original, v.as_ptr());
        assert_eq!(v.usable_capacity(), chunk / WORD);
    } else {
        assert_eq!(
            status,
            Err(ReserveError::Alloc(AllocError::quota_exceeded()))
        );
        assert_eq!(original, v.as_ptr());
        assert_eq!(v.usable_capacity(), trace.data.len());
    }
    assert_eq!(v.as_slice(), trace.data);
    assert_eq!(after.requested, v.usable_capacity() * WORD);
    assert_eq!((q.stats().live_blocks(), arena.live_blocks()), (1, 1));
    let result = Datum {
        units_per_iter: 1,
        digest: digest(&v, v.usable_capacity()),
    };
    drop(v);
    let settled = q.stats();
    let dropped = Cut::read("drop", &book, settled);
    assert_eq!(dropped.requested, 0);
    assert_eq!(arena.live_blocks(), 0);
    drop(q);

    let active = chunk * (1 + usize::from(path == Path::Grow));
    for state in [&after, &dropped] {
        assert_eq!((state.retained, state.committed), (active, active));
    }
    assert_eq!(
        arena
            .try_reclaim_free(usize::MAX)
            .expect("still leased")
            .bytes_decommitted(),
        0
    );
    assert_eq!(
        arena
            .try_trim(usize::MAX)
            .expect("return leases")
            .bytes_released(),
        active
    );
    let trimmed = Cut::read("trim", &book, settled);
    assert_eq!((trimmed.retained, trimmed.committed), (0, active));
    assert_eq!(
        arena
            .try_reclaim_free(usize::MAX)
            .expect("decommit")
            .bytes_decommitted(),
        active
    );
    let reclaimed = Cut::read("reclaim", &book, settled);
    assert_eq!((reclaimed.committed, reclaimed.reserved), (0, 3 * chunk));
    assert_eq!(reclaimed.metadata, metadata);
    let SourceOutcome::Released(leases) = arena.try_into_source() else {
        panic!("arena still live");
    };
    let SourceOutcome::Released((mut vm, _)) = leases.try_into_parts() else {
        panic!("leases still held");
    };
    vm.try_close().expect("close VM");
    drop(vm);
    book.stop_admission();
    assert!(book.is_drained());
    let closed = Cut::read("close", &book, settled);
    Evidence {
        elapsed,
        result,
        before,
        after,
        cleanup: [dropped, trimmed, reclaimed, closed],
        peaks,
    }
}

fn execute(
    config: &BenchConfig,
    out: &mut Output,
    trace: &Trace,
    path: Path,
    work: &Workload<'_>,
) -> Result<()> {
    match config.inputs().stage {
        Stage::Plan => out.plan(config, work),
        Stage::Verify => out.check(work, trial(trace, path, false).result),
        stage if stage != work.lane => Ok(()),
        Stage::Timing => out.execute_timed(
            config,
            work,
            |_| Err(Error::other("no equivalent reference")),
            |iterations| {
                let mut elapsed = Duration::ZERO;
                let mut result = None;
                for _ in 0..iterations {
                    let evidence = trial(trace, path, true);
                    elapsed += evidence.elapsed;
                    result = Some(evidence.result);
                }
                Ok((result.ok_or_else(|| Error::other("empty batch"))?, elapsed))
            },
        ),
        Stage::Space => trial(trace, path, false).record(out, work),
        Stage::Failure => out.failure(work, trial(trace, path, false).refusal(path)),
        _ => Err(Error::other("unsupported stage")),
    }
}

impl Trace {
    pub(super) fn run(config: &BenchConfig) -> Result<()> {
        let mut output = Output::open(config)?;
        for &seed in &config.inputs().seeds {
            let trace = Trace::prepare(config, seed)?;
            for path in [
                Path::Grow,
                Path::Transient,
                Path::Overlap,
                Path::Retained,
                Path::Committed,
            ] {
                for lane in path.lanes() {
                    execute(
                        config,
                        &mut output,
                        &trace,
                        path,
                        &trace.workload(seed, path, lane),
                    )?;
                }
            }
        }
        output.finish()
    }
}
