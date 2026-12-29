//! Run via `scripts/bench.py run -p allocx-arena --size smoke --out <new-dir>`.
//!
//! The unit is one whole trajectory, including Arena setup/drop over preallocated
//! bytes, data writes and boundary reads. A growth item is one eight-byte step
//! per stream (8 smoke, 64 small, 2..=256 custom). Only identical growth traces
//! pair with Bump: they have equal external requests, backing and contents, not
//! necessarily equal addresses, cursors or copy counts. Other cases are fixed
//! boundary probes and never serve as growth comparators.
//!
//! Space replay reports outstanding client requests separately from cursors,
//! managed capacity, retained source grants and cumulative bytes returned by
//! explicit trim. These are not RSS or OS decommit. The forgotten owner is
//! tested once per replay in a disposable domain; it is never timed or revived.

#[path = "arena_ops/memory.rs"]
mod memory;

use std::{
    env,
    hint::black_box,
    io::{Error, Result},
    mem::forget,
};

use allocx_arena::{
    Arena, ArenaResetError, Bump, ScopeOutcome, TailPolicy, TailReclaim, TailResize,
};
use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, Observation, Output, Stage, Workload,
    pin_current_worker,
};
use allocx_core::{InspectOutput, Trim};
use allocx_source::ExtentSource;

use memory::{Backing, Block, Linear};

const CHUNK: usize = Backing::chunk_size();
const COUNT: usize = Backing::count();
const LEASE: usize = Backing::lease_size();
const STEP: usize = Backing::step_size();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Bump,
    Resize,
    Reclaim,
}

#[derive(Clone, Copy)]
enum Path {
    Growth(Policy, bool),
    Scope(bool),
    Chunks,
}

const CASES: [(&str, Path); 7] = [
    ("arena.grow.resize.v1", Path::Growth(Policy::Resize, false)),
    (
        "arena.grow.reclaim.v1",
        Path::Growth(Policy::Reclaim, false),
    ),
    (
        "arena.interleave.resize.v1",
        Path::Growth(Policy::Resize, true),
    ),
    (
        "arena.interleave.reclaim.v1",
        Path::Growth(Policy::Reclaim, true),
    ),
    ("arena.scope.rewind.v1", Path::Scope(false)),
    ("arena.scope.blocked.v1", Path::Scope(true)),
    ("arena.chunk.reuse-trim.v1", Path::Chunks),
];

struct Snapshot {
    stage: &'static str,
    live: usize,
    blocks: usize,
    used: usize,
    capacity: usize,
    retained: usize,
    trimmed: usize,
    chunks: usize,
    blocked: usize,
    moves: Option<usize>,
}

impl Snapshot {
    fn capture<S: ExtentSource, P: TailPolicy, const N: usize>(
        arena: &Arena<S, P, N>,
        stage: &'static str,
        live: usize,
        trimmed: usize,
        moves: Option<usize>,
    ) -> Self {
        let mut nodes = [None];
        let mut out = InspectOutput::new(&mut nodes, &mut []).expect("one node");
        out.capture(arena);
        let stats = nodes[0].expect("arena node").stats();
        let retained = stats.retained_bytes().expect("source lease lengths");
        assert_eq!(stats.live_blocks(), Some(arena.live_blocks()));
        assert_eq!(arena.live_blocks() == 0, live == 0);
        assert!(live <= arena.used() && arena.used() <= arena.capacity());
        assert!(arena.capacity() <= retained);
        Self {
            stage,
            live,
            blocks: arena.live_blocks(),
            used: arena.used(),
            capacity: arena.capacity(),
            retained,
            trimmed,
            chunks: arena.chunk_count(),
            blocked: arena.blocked_scopes(),
            moves,
        }
    }

    fn emit(&self, out: &mut Output, spec: &Workload<'_>, side: &str) -> Result<()> {
        let mut record = |key, value: usize, unit| {
            out.observation(
                spec,
                side,
                Observation {
                    stage: self.stage,
                    key,
                    unit,
                    value: Some(value as u128),
                    index: 0,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        record("client_live_bytes", self.live, "byte")?;
        record("live_blocks", self.blocks, "block")?;
        record("cursor_used_bytes", self.used, "byte")?;
        record("managed_capacity_bytes", self.capacity, "byte")?;
        record("retained_lease_bytes", self.retained, "byte")?;
        record("trim_returned_bytes", self.trimmed, "byte")?;
        record("chunks", self.chunks, "chunk")?;
        record("blocked_scopes", self.blocked, "frame")?;
        if let Some(moves) = self.moves {
            record("relocations", moves, "move")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Trace {
    path: Path,
    steps: usize,
    tag: u8,
}

struct Replay {
    storage: Linear,
    backing: Backing,
    snapshots: Vec<Snapshot>,
    refusal: Option<Failure<'static>>,
}

impl Replay {
    fn new(trace: Trace) -> Self {
        let bytes = match trace.path {
            Path::Growth(_, dual) => {
                STEP * trace.steps * (trace.steps + 1) / 2 * (1 + usize::from(dual))
            }
            Path::Scope(_) => 64,
            Path::Chunks => 0,
        };
        Self {
            storage: Linear::new(bytes),
            backing: Backing::empty(),
            snapshots: Vec::new(),
            refusal: None,
        }
    }

    fn run<const CHECK: bool>(&mut self, trace: Trace) -> u64 {
        match trace.path {
            Path::Growth(mode, dual) => match mode {
                Policy::Bump => self.grow::<_, CHECK>(trace, Bump, dual, mode),
                Policy::Resize => self.grow::<_, CHECK>(trace, TailResize, dual, mode),
                Policy::Reclaim => self.grow::<_, CHECK>(trace, TailReclaim, dual, mode),
            },
            Path::Scope(blocked) => self.scopes::<CHECK>(trace.tag, blocked),
            Path::Chunks => self.chunks::<CHECK>(trace.tag),
        }
    }

    fn grow<P: TailPolicy, const CHECK: bool>(
        &mut self,
        trace: Trace,
        policy: P,
        dual: bool,
        mode: Policy,
    ) -> u64 {
        let extent = self.storage.len();
        let mut arena = self.storage.arena(policy);
        let mut first = Block::new(&arena, STEP, trace.tag);
        let mut second = dual.then(|| Block::new(&arena, STEP, !trace.tag));
        let mut moves = 0;
        for _ in 1..trace.steps {
            moves += usize::from(first.grow());
            if let Some(other) = &mut second {
                moves += usize::from(other.grow());
            }
        }
        let mut digest = first.witness::<CHECK>(true);
        if let Some(other) = &second {
            digest |= other.witness::<CHECK>(true) << 16;
        }
        let streams = 1 + usize::from(dual);
        let final_size = STEP * trace.steps;
        let in_place = !dual && mode != Policy::Bump;
        let cursor = if in_place { final_size } else { extent };
        if CHECK {
            assert_eq!(
                moves,
                if in_place {
                    0
                } else {
                    (trace.steps - 1) * streams
                }
            );
            assert_eq!((arena.live_blocks(), arena.used()), (streams, cursor));
            self.snapshots.push(Snapshot::capture(
                &arena,
                "grown",
                final_size * streams,
                0,
                Some(moves),
            ));
        }
        drop(second);
        drop(first);
        if CHECK {
            // Returning the most recent tail cannot resurrect a previous candidate.
            let rewind = if mode == Policy::Reclaim {
                final_size
            } else {
                0
            };
            assert_eq!(arena.used(), cursor - rewind);
            self.snapshots
                .push(Snapshot::capture(&arena, "released", 0, 0, Some(moves)));
        }
        arena.try_reset().expect("both owners returned");
        if CHECK {
            assert_eq!((arena.used(), arena.capacity()), (0, extent));
            let shot = Snapshot::capture(&arena, "reset", 0, 0, Some(moves));
            assert_eq!(shot.retained, extent);
            self.snapshots.push(shot);
        }
        digest
    }

    fn scopes<const CHECK: bool>(&mut self, tag: u8, blocked: bool) -> u64 {
        let mut arena = self.storage.arena(Bump);
        let result = arena
            .try_scope(|outer| {
                let parent = Block::new(outer, STEP, tag);
                let inner = outer
                    .try_scope(|child| {
                        let owner = Block::new(child, STEP * 2, !tag);
                        let content = owner.witness::<CHECK>(false);
                        if blocked {
                            forget(owner);
                        }
                        content
                    })
                    .expect("child");
                (parent.witness::<CHECK>(false), inner)
            })
            .expect("parent");
        let digest = match (blocked, result) {
            (
                true,
                ScopeOutcome::OutstandingAllocations((a, ScopeOutcome::OutstandingAllocations(b))),
            )
            | (false, ScopeOutcome::Rewound((a, ScopeOutcome::Rewound(b)))) => a | (b << 16),
            _ => panic!("scope outcome or propagation disagrees with ownership"),
        };
        if CHECK {
            let survivor = STEP * 2;
            assert_eq!(arena.blocked_scopes(), 2 * usize::from(blocked));
            assert_eq!(arena.live_blocks(), usize::from(blocked));
            assert_eq!(arena.used(), 3 * STEP * usize::from(blocked));
            let before = arena.live_blocks() * survivor;
            self.snapshots
                .push(Snapshot::capture(&arena, "scope_exit", before, 0, None));
            if blocked {
                assert_eq!(
                    arena.try_reset(),
                    Err(ArenaResetError::OutstandingAllocations)
                );
                let after = arena.live_blocks() * survivor;
                assert_eq!(before, after);
                let trim = arena.try_trim(usize::MAX).expect("safe trim");
                assert_eq!((trim.bytes_released(), arena.used()), (0, 3 * STEP));
                let shot = Snapshot::capture(&arena, "reset_denied", after, 0, None);
                assert_eq!(shot.retained, 64);
                self.snapshots.push(shot);
                self.refusal = Some(Failure {
                    // Two successful allocations precede the attempted reset.
                    step: 3,
                    cause: "outstanding-scoped-allocation",
                    expected: true,
                    completed: 2,
                    returned: 0,
                    live_before: before as u64,
                    live_after: after as u64,
                    digest,
                });
            }
        }
        digest
    }

    fn chunks<const CHECK: bool>(&mut self, tag: u8) -> u64 {
        let mut arena = Arena::<_, _, { COUNT }>::try_chunked_in(
            black_box(&mut self.backing).source(),
            CHUNK.ilog2(),
            Bump,
        )
        .ok()
        .expect("pool");
        let a = Block::new(&arena, CHUNK, tag);
        let b = Block::new(&arena, CHUNK, !tag);
        let c = Block::new(&arena, CHUNK, tag ^ 0x55);
        let previous = b.address();
        let mut digest = b.witness::<CHECK>(false);
        drop(b);
        if CHECK {
            self.snapshots
                .push(Snapshot::capture(&arena, "middle_free", CHUNK * 2, 0, None));
        }
        let d = Block::new(&arena, CHUNK, tag ^ 0xaa);
        if CHECK {
            assert_eq!(previous, d.address());
            assert_eq!(arena.capacity(), COUNT * CHUNK);
            self.snapshots
                .push(Snapshot::capture(&arena, "reused", COUNT * CHUNK, 0, None));
        }
        for owner in [a, c, d] {
            digest = digest << 16 | owner.witness::<CHECK>(false);
        }
        if CHECK {
            self.snapshots
                .push(Snapshot::capture(&arena, "released", 0, 0, None));
        }
        let mut returned = 0;
        for (target, remaining) in [(1, COUNT - 1), (usize::MAX, 0)] {
            let stage = if remaining == 0 {
                "trim_all"
            } else {
                "trim_one"
            };
            let report = arena
                .try_trim(black_box(target))
                .expect("return whole leases");
            returned += report.bytes_released();
            if CHECK {
                assert_eq!(arena.chunk_count(), remaining);
                assert_eq!(report.bytes_released(), report.blocks_released() * LEASE);
                assert_eq!(returned, (COUNT - remaining) * LEASE);
                let shot = Snapshot::capture(&arena, stage, 0, returned, None);
                assert_eq!(
                    (shot.retained, shot.capacity),
                    (remaining * LEASE, remaining * CHUNK)
                );
                self.snapshots.push(shot);
            }
        }
        black_box(returned);
        digest
    }
}

struct Oracle {
    items: usize,
    setup: &'static str,
    allocator: &'static str,
    digest: u64,
    kind: u64,
}

impl Trace {
    fn reference(self) -> Option<Self> {
        match self.path {
            Path::Growth(_, dual) => Some(Self {
                path: Path::Growth(Policy::Bump, dual),
                ..self
            }),
            _ => None,
        }
    }

    fn plan(self, id: &str, seed: u64, lane: Stage) -> Workload<'_> {
        let repeated = |tag: u8| u64::from(tag) * 0x101;
        let growing =
            |tag: u8| u64::from(tag) * 256 + u64::from(tag.wrapping_add((self.steps - 1) as u8));
        let tag = self.tag;
        let Oracle {
            items,
            setup,
            allocator,
            digest,
            kind,
        } = match self.path {
            Path::Growth(policy, dual) => {
                let allocator = if policy == Policy::Resize {
                    "TailResize"
                } else {
                    "TailReclaim"
                };
                let mut digest = growing(tag);
                if dual {
                    digest |= growing(!tag) << 16;
                }
                let setup = if dual {
                    "two streams alternating +8B, preallocated source, init/grow/release/reset/drop"
                } else {
                    "one stream +8B, preallocated source, init/grow/release/reset/drop"
                };
                Oracle {
                    items: self.steps,
                    setup,
                    allocator,
                    digest,
                    kind: 1 + u64::from(dual),
                }
            }
            Path::Scope(blocked) => {
                let setup = if blocked {
                    "8B parent, 16B child forgotten, reject reset and retain lease"
                } else {
                    "preallocated source, init/8B parent/16B child/rewind/drop"
                };
                Oracle {
                    items: 2,
                    setup,
                    allocator: "Bump",
                    digest: repeated(tag) | repeated(!tag) << 16,
                    kind: 3 + u64::from(blocked),
                }
            }
            Path::Chunks => {
                let digest = repeated(!tag) << 48
                    | repeated(tag) << 32
                    | repeated(tag ^ 0x55) << 16
                    | repeated(tag ^ 0xaa);
                Oracle {
                    items: 4,
                    setup: "preallocated 3x128B, init/fill 64B chunks/reuse middle/release/trim one+all/drop",
                    allocator: "Bump",
                    digest,
                    kind: 5,
                }
            }
        };
        Workload {
            id,
            lane,
            seed,
            items: items as u64,
            unit: "trajectory",
            setup,
            allocator,
            trace_digest: seed.rotate_left(23)
                ^ (kind << 48)
                ^ (items as u64) << 16
                ^ u64::from(tag),
            expected: Datum {
                units_per_iter: 1,
                digest,
            },
            comparison: if self.reference().is_some() {
                Comparison::Paired("Bump")
            } else {
                Comparison::Absolute
            },
        }
    }

    fn measure(self, replay: &mut Replay, count: usize) -> Datum {
        let mut digest = 0;
        for _ in 0..count {
            digest = black_box(replay.run::<false>(self));
        }
        Datum {
            units_per_iter: 1,
            digest,
        }
    }

    fn stage(self, config: &BenchConfig, out: &mut Output, spec: &Workload<'_>) -> Result<()> {
        let stage = config.inputs().stage;
        if stage == Stage::Plan {
            return out.plan(config, spec);
        }
        if stage != Stage::Verify && stage != spec.lane {
            return Ok(());
        }
        if stage == Stage::Timing {
            let mut candidate = Replay::new(self);
            let mut baseline = Replay::new(self);
            return out.execute(
                config,
                spec,
                |count| {
                    let trace = self
                        .reference()
                        .ok_or_else(|| Error::other("absolute trajectory"))?;
                    Ok(trace.measure(&mut baseline, count))
                },
                |count| Ok(self.measure(&mut candidate, count)),
            );
        }
        for (side, trace) in [("Bump", self.reference()), ("candidate", Some(self))] {
            let Some(trace) = trace else { continue };
            let mut replay = Replay::new(trace);
            let digest = replay.run::<true>(trace);
            if digest != spec.expected.digest {
                return Err(Error::other("content disagrees with the input oracle"));
            }
            match stage {
                Stage::Verify if side == "candidate" => {
                    out.check(
                        spec,
                        Datum {
                            units_per_iter: 1,
                            digest,
                        },
                    )?;
                }
                Stage::Space => {
                    for snapshot in replay.snapshots {
                        snapshot.emit(out, spec, side)?;
                    }
                }
                Stage::Failure => {
                    let refusal = replay
                        .refusal
                        .ok_or_else(|| Error::other("reset was not refused"))?;
                    out.failure(spec, refusal)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("python3 scripts/bench.py run -p allocx-arena --out <fresh-directory>");
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx-arena,arena_ops,native,none");
        return Ok(());
    }
    if input.part != "all"
        || input.threads != 1
        || input.cpus.len() != 1
        || !input.params.is_empty()
    {
        return Err(Error::other(
            "expected single-worker arena_ops/all without parameters",
        ));
    }
    let steps = match (input.size.as_str(), input.items) {
        ("smoke", None) => 8,
        ("small", None) => 64,
        ("custom", Some(n @ 2..=256)) => n,
        _ => {
            return Err(Error::other(
                "use smoke, small or 2..=256 growth steps; full is undefined",
            ));
        }
    };
    pin_current_worker(input.cpus[0])?;
    let mut out = Output::open(&config)?;
    for &seed in &input.seeds {
        let tag = seed
            .to_le_bytes()
            .into_iter()
            .fold(0x35u8, |a, b| a.rotate_left(1) ^ b);
        for (id, path) in CASES {
            let trace = Trace { path, steps, tag };
            let lanes = match path {
                Path::Scope(true) => [Stage::Space, Stage::Failure],
                _ => [Stage::Timing, Stage::Space],
            };
            for lane in lanes {
                trace.stage(&config, &mut out, &trace.plan(id, seed, lane))?;
            }
        }
    }
    out.finish()
}
