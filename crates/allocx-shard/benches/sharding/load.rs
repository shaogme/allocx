//! Pinned whole-trajectory timings. No per-operation clocks or counters.

use core::{array::from_fn, hint::black_box, ptr::NonNull};
use std::{
    io::{Error, Result},
    sync::{
        Barrier, OnceLock,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{Builder, scope},
    time::{Duration, Instant},
};

use super::pool::{Driver, Engine, Fixture, Path};
use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};
use allocx_core::{AllocRequest, LiveBlock};
use allocx_shard::ProbePolicy;

const BACKING: usize = Fixture::backing_size();
const BATCH: usize = Fixture::batch_size();

type Packet = [Option<LiveBlock>; BATCH];

struct Transfer(Packet);

// SAFETY: Worker flights move the sole receipts for initialized u8 payloads.
// All participants use the same Sync driver, scoped beyond the entire ring.
unsafe impl Send for Transfer {}

struct Link {
    destination: SyncSender<Transfer>,
    source: Receiver<Transfer>,
}

impl Link {
    fn ring(workers: usize) -> Vec<Self> {
        let (mut destinations, sources): (Vec<_>, Vec<_>) =
            (0..workers).map(|_| sync_channel(1)).unzip();
        destinations.rotate_left(1);
        destinations
            .into_iter()
            .zip(sources)
            .map(|(destination, source)| Self {
                destination,
                source,
            })
            .collect()
    }

    // Only the receiving worker owns and releases the transferred prefix.
    fn trade(&self, blocks: &mut Packet, count: usize) -> Result<()> {
        let mut packet = [const { None }; BATCH];
        packet[..count].swap_with_slice(&mut blocks[..count]);
        self.destination
            .send(Transfer(packet))
            .map_err(|_| Error::other("lost destination"))?;
        let Transfer(mut incoming) = self
            .source
            .recv()
            .map_err(|_| Error::other("lost source"))?;
        blocks[..count].swap_with_slice(&mut incoming[..count]);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Pattern {
    Uniform,
    Hot,
    Skew,
    Rotate,
    Half,
    Ring,
    Concentrated,
    Resize,
}

impl Pattern {
    fn remote(self) -> usize {
        match self {
            Self::Ring | Self::Concentrated => BATCH,
            Self::Half => BATCH / 2,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Trace<'a> {
    cpus: &'a [usize],
    seed: u64,
    cycles: usize,
    shards: usize,
    engine: Engine,
    pattern: Pattern,
}

struct Worker<'a> {
    trace: Trace<'a>,
    driver: &'a dyn Driver,
    base: usize,
    slots: usize,
    id: usize,
    link: Link,
    ready: &'a OnceLock<Option<Barrier>>,
}

struct Span {
    start: Instant,
    end: Instant,
    sum: u64,
}

impl Trace<'_> {
    fn home(self, id: usize, cycle: usize) -> usize {
        let offset = (self.seed as usize) % self.shards;
        let index = match self.pattern {
            Pattern::Hot | Pattern::Concentrated => 0,
            Pattern::Skew if self.shards == 1 || !(cycle + id).is_multiple_of(10) => 0,
            Pattern::Skew => 1 + ((cycle / 10 + id) % (self.shards - 1)),
            Pattern::Rotate => cycle / 8,
            _ => id,
        };
        (offset + index) % self.shards
    }

    fn tag(self, id: usize, pos: usize) -> u8 {
        (1 + (self.seed % 255 + (id * BATCH + pos) as u64) % 255) as u8
    }

    fn expected(self) -> Datum {
        // Every producer's payload must be consumed once, independent of
        // thread order, including transfers to the next worker.
        let mut sum = 0;
        for id in 0..self.cpus.len() {
            for pos in 0..BATCH {
                sum += u64::from(self.tag(id, pos));
            }
        }
        Datum {
            units_per_iter: (self.cycles
                * self.cpus.len()
                * if self.pattern == Pattern::Resize {
                    1
                } else {
                    BATCH
                }) as u64,
            digest: sum * self.cycles as u64,
        }
    }

    fn fingerprint(self) -> u64 {
        let mut hash = self.seed ^ (self.pattern as u64).rotate_left(20) ^ self.shards as u64;
        for req in self.engine.requests() {
            hash = hash.rotate_left(9) ^ (req.layout().size() * 256 + req.layout().align()) as u64;
        }
        for id in 0..self.cpus.len() {
            for cycle in 0..self.cycles {
                hash =
                    hash.wrapping_mul(1099511628211) ^ ((id * 256 + self.home(id, cycle)) as u64);
            }
        }
        hash
    }

    fn warm(self, pool: &dyn Driver) {
        // Prime all eligible banks, including those used only by skew.
        let mut live = Vec::new();
        for lane in 0..self.shards {
            for req in self.engine.requests() {
                live.push(pool.grab(lane, req).expect("warm"));
            }
        }
        for ptr in live {
            // SAFETY: One untouched successful grab of exactly req.
            unsafe { pool.give(ptr) };
        }
    }
}

impl Worker<'_> {
    fn verify_owner(&self, p: NonNull<u8>, request: AllocRequest, worker: usize, cycle: usize) {
        let address = p.addr().get();
        let slot = if self.slots == 1 {
            0
        } else {
            self.trace.home(worker, cycle)
        };
        let width = BACKING / self.slots;
        let first = self.base + slot * width;
        assert!((first..=first + width - request.layout().size()).contains(&address));
        assert!(address.is_multiple_of(request.layout().align()));
    }

    fn run<const VERIFY: bool>(self, repeats: usize) -> Result<Span> {
        let trace = self.trace;
        let id = self.id;
        let status = pin_current_worker(trace.cpus[id]);
        let previous = (id + trace.cpus.len() - 1) % trace.cpus.len();
        let requests = trace.engine.requests();
        let sent = trace.pattern.remote();
        let resize = trace.pattern == Pattern::Resize;
        let tags: [u8; BATCH] = from_fn(|i| trace.tag(id, i));
        self.ready
            .wait()
            .as_ref()
            .ok_or_else(|| Error::other("cancelled start"))?
            .wait();
        status?;
        let mut sum = 0;
        let start = Instant::now();
        for _ in 0..repeats {
            for cycle in 0..trace.cycles {
                let home = trace.home(id, cycle);
                let mut packet: Packet = from_fn(|i| {
                    let ptr = self
                        .driver
                        .grab(home, requests[i])
                        .expect("unexpected rejection");
                    if VERIFY {
                        self.verify_owner(ptr.pointer(), requests[i], id, cycle);
                    }
                    // SAFETY: Each successful nonempty grab is exclusively ours.
                    unsafe { ptr.pointer().as_ptr().write(tags[i]) };
                    Some(ptr)
                });
                if resize {
                    let p = packet[0].as_mut().expect("live");
                    // SAFETY: One initialized byte, this same pool, unique
                    // original request. Resize deliberately targets a new lane.
                    let next = (home + 1) % trace.shards;
                    unsafe { self.driver.grow(next, p, requests[6]) };
                }
                if sent != 0 {
                    self.link.trade(&mut packet, sent)?;
                }
                for (i, slot) in black_box(packet).into_iter().enumerate() {
                    let ptr = slot.expect("live");
                    let grown = resize && i == 0;
                    let request = if grown { requests[6] } else { requests[i] };
                    // SAFETY: Moved slot, exact same request position; the
                    // first byte was written before send or copied by resize.
                    let byte = unsafe { ptr.pointer().as_ptr().read() };
                    if VERIFY {
                        let producer = if i < sent { previous } else { id };
                        if byte != trace.tag(producer, i) {
                            return Err(Error::other("worker payload mismatch"));
                        }
                        if ptr.request() != request || ptr.granted_len() != request.layout().size()
                        {
                            return Err(Error::other("worker block mismatch"));
                        }
                        self.verify_owner(
                            ptr.pointer(),
                            request,
                            producer + usize::from(grown),
                            cycle,
                        );
                    }
                    sum += u64::from(byte);
                    // SAFETY: The original driver consumes the sole handle
                    // with its exact current request, never a guessed shard.
                    unsafe { self.driver.give(ptr) };
                }
            }
        }
        Ok(Span {
            start,
            end: Instant::now(),
            sum,
        })
    }
}

impl Trace<'_> {
    fn run<const VERIFY: bool>(self, path: Path, repeats: usize) -> Result<(Datum, Duration)> {
        let slots = if path == Path::Global { 1 } else { self.shards };
        let fixture = Fixture::new(self.engine, self.shards, path, ProbePolicy::OnlyHome);
        fixture.run(|driver, info| {
            self.warm(driver);
            if info.metadata == 0 {
                return Err(Error::other("missing fixture metadata"));
            }
            let driver_ref: &dyn Driver = driver;
            let gate = OnceLock::new();
            let spans = scope(|scope| {
                let mut tasks = Vec::new();
                for (id, link) in Link::ring(self.cpus.len()).into_iter().enumerate() {
                    let worker = Worker {
                        trace: self,
                        id,
                        link,
                        ready: &gate,
                        driver: driver_ref,
                        slots,
                        base: info.base,
                    };
                    match Builder::new().spawn_scoped(scope, move || worker.run::<VERIFY>(repeats))
                    {
                        Ok(handle) => tasks.push(handle),
                        Err(e) => {
                            let _ = gate.set(None);
                            return Err(e);
                        }
                    }
                }
                let _ = gate.set(Some(Barrier::new(tasks.len())));
                tasks
                    .into_iter()
                    .map(|t| t.join().map_err(|_| Error::other("worker panicked"))?)
                    .collect::<Result<Vec<_>>>()
            })?;
            let snapshots = driver.snapshot();
            if snapshots.len() != slots || snapshots.iter().any(|s| s.live() != 0) {
                return Err(Error::other("incomplete release or inspection"));
            }
            let held: usize = snapshots.iter().map(|s| s.retained()).sum();
            if !(1..=BACKING).contains(&held)
                || driver.trim() != held
                || driver.snapshot().iter().any(|s| s.retained() != 0)
            {
                return Err(Error::other("bad retention or trim"));
            }
            let sum: u64 = spans.iter().map(|s| s.sum).sum();
            let first = spans.iter().map(|s| s.start).min().expect("workers");
            let last = spans.iter().map(|s| s.end).max().expect("workers");
            if sum != self.expected().digest * repeats as u64 {
                return Err(Error::other("payload checksum mismatch"));
            }
            Ok((
                Datum {
                    units_per_iter: self.expected().units_per_iter,
                    digest: sum / repeats as u64,
                },
                last.duration_since(first),
            ))
        })
    }

    fn pair(
        self,
        config: &BenchConfig,
        out: &mut Output,
        reference: Path,
        candidate: Path,
    ) -> Result<()> {
        let suffix = if matches!(candidate, Path::Spin | Path::Fair) {
            candidate
        } else {
            reference
        };
        let id = format!("shard.{:?}.{suffix:?}.{:?}.v1", self.engine, self.pattern)
            .to_ascii_lowercase();
        let comparator = match reference {
            Path::Global => "one-pool-mutex",
            Path::Serial => "split-pools-one-mutex",
            Path::Windows => "mutex-per-window",
            _ => return Err(Error::other("unsupported reference path")),
        };
        let setup = format!(
            "{} pinned workers x {} batches of 8; {} shards, 524288 B total, {candidate:?} vs {reference:?}; {} handed to successor per batch; first start to last finish, contiguous repeats after priming; spawn, trim and checks excluded",
            self.cpus.len(),
            self.cycles,
            self.shards,
            self.pattern.remote()
        );
        let work = Workload {
            id: &id,
            lane: Stage::Timing,
            seed: self.seed,
            items: self.cycles as u64,
            comparison: Comparison::Paired(comparator),
            setup: &setup,
            unit: match self.pattern {
                Pattern::Resize => "eight-pairs-plus-one-grow",
                Pattern::Half => "pair-with-50pct-handoff",
                Pattern::Ring | Pattern::Concentrated => "pair-with-handoff",
                _ => "allocate-touch-release",
            },
            allocator: match self.engine {
                Engine::Buddy => "Buddy 16..256 B",
                Engine::Slab16 => "Slab 16/16",
                Engine::Slab24 => "Slab 24/16",
                Engine::Slab64 => "Slab 64/64",
            },
            expected: self.expected(),
            trace_digest: self.fingerprint(),
        };
        match config.inputs().stage {
            Stage::Plan => out.plan(config, &work),
            Stage::Verify => {
                let a = self.run::<true>(reference, 1)?.0;
                let b = self.run::<true>(candidate, 1)?.0;
                if a.digest != b.digest || a.units_per_iter != b.units_per_iter {
                    return Err(Error::other("reference and candidate disagree"));
                }
                out.check(&work, b)
            }
            Stage::Timing => out.execute_timed(
                config,
                &work,
                |n| self.run::<false>(reference, n),
                |n| self.run::<false>(candidate, n),
            ),
            _ => Err(Error::other("unsupported timing stage")),
        }
    }

    pub(crate) fn survey(config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
        let inputs = config.inputs();
        let shards = match inputs.params.get("shards").map(String::as_str) {
            Some("1") => 1,
            Some("4") => 4,
            Some("8") | None => 8,
            _ => return Err(Error::other("use 1, 4 or 8 shards")),
        };
        if inputs.params.keys().any(|name| name != "shards")
            || !matches!(inputs.part.as_str(), "all" | "local")
            || !(1..=16).contains(&inputs.threads)
            || (inputs.part == "all" && (inputs.threads < 2 || shards == 1))
        {
            return Err(Error::other(
                "use 1..16 workers; all requires >=2 CPUs and >=4 shards, otherwise choose local",
            ));
        }
        let cycles = match (inputs.size.as_str(), inputs.items) {
            ("smoke", None) => 32,
            ("small", None) => 512,
            ("custom", Some(n @ 1..=65536)) => n,
            _ => {
                return Err(Error::other(
                    "expected smoke, small or 1..65536 batches per worker",
                ));
            }
        };
        let initial = Trace {
            cpus: &inputs.cpus,
            seed,
            cycles,
            shards,
            engine: Engine::Buddy,
            pattern: Pattern::Uniform,
        };
        for engine in [Engine::Buddy, Engine::Slab24] {
            let trace = Trace { engine, ..initial };
            let patterns = [
                Pattern::Uniform,
                Pattern::Hot,
                Pattern::Skew,
                Pattern::Rotate,
                Pattern::Half,
                Pattern::Ring,
                Pattern::Concentrated,
            ];
            for pattern in patterns {
                if inputs.part == "local" && pattern.remote() != 0 {
                    continue;
                }
                let run = Trace { pattern, ..trace };
                #[cfg(feature = "owner-table")]
                if matches!(pattern, Pattern::Uniform | Pattern::Ring) {
                    run.pair(config, out, Path::Windows, Path::Directory)?;
                    continue;
                }
                if !cfg!(feature = "owner-table") {
                    for reference in [Path::Global, Path::Serial] {
                        run.pair(config, out, reference, Path::Windows)?;
                    }
                }
            }
            if !cfg!(feature = "owner-table") {
                for candidate in [Path::Spin, Path::Fair] {
                    trace.pair(config, out, Path::Windows, candidate)?;
                }
            }
        }
        if !cfg!(feature = "owner-table") {
            Trace {
                pattern: Pattern::Resize,
                ..initial
            }
            .pair(config, out, Path::Serial, Path::Windows)?;
            for engine in [Engine::Slab16, Engine::Slab64] {
                Trace { engine, ..initial }.pair(config, out, Path::Global, Path::Windows)?;
            }
        }
        Ok(())
    }
}
