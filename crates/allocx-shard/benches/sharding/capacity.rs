//! Replay to the first refusal against an independent fixed-size slot model.
//! Capacity and lock throughput are deliberately never divided by each other.

use std::{
    collections::BTreeSet,
    io::{Error, Result},
};

use super::{
    meter::Ledger,
    pool::{Driver, Engine, Fixture, LayoutInfo, Path},
};
use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, Observation, Output, Stage, Workload,
    pin_current_worker,
};
use allocx_core::{AllocError, AllocRequest, LiveBlock};
use allocx_shard::ProbePolicy;

const BACKING: usize = Fixture::backing_size();
const PAGE: usize = Fixture::page_size();
const ROOT: usize = Fixture::root_size();

struct Block {
    ptr: LiveBlock,
    owner: usize,
    index: usize,
    offset: usize,
}

struct Recorder<'a> {
    out: Option<&'a mut Output>,
    work: &'a Workload<'a>,
    implementation: &'a str,
}

impl Recorder<'_> {
    fn emit(
        &mut self,
        phase: &str,
        key: &str,
        slot: usize,
        (value, unit): (usize, &str),
    ) -> Result<()> {
        if self.work.lane == Stage::Space
            && let Some(out) = &mut self.out
        {
            out.observation(
                self.work,
                self.implementation,
                Observation {
                    stage: phase,
                    key,
                    index: slot as u64,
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

struct Scenario {
    name: &'static str,
    path: Path,
    attempts: usize,
    even: bool,
}

impl Scenario {
    fn new(name: &'static str, path: Path, attempts: usize, even: bool) -> Self {
        Self {
            name,
            path,
            attempts,
            even,
        }
    }
}

pub(crate) struct Pressure {
    engine: Engine,
    path: Path,
    seed: u64,
    attempts: usize,
    even: bool,
}

impl Pressure {
    fn slots(&self) -> usize {
        if self.path == Path::Global { 1 } else { 8 }
    }

    fn home(&self, index: usize) -> usize {
        let stride = if self.even { index } else { 0 };
        (self.seed as usize % self.slots() + stride) % self.slots()
    }

    fn request(&self) -> AllocRequest {
        self.engine.requests()[5]
    }

    fn capacity(&self) -> usize {
        if self.path == Path::Collision {
            return 16;
        }
        // Buddy: nonfragmenting 64 B; Slab24: 32 B stride, first 32 B
        // cover aligned page bitmap; 127 complete payloads per 4 KiB page.
        let per_root = if self.engine == Engine::Buddy {
            ROOT / 64
        } else {
            assert_eq!(self.engine, Engine::Slab24);
            (ROOT / PAGE) * ((PAGE - 32) / 32)
        };
        let roots = if self.even || self.path == Path::Global {
            8
        } else if self.path == Path::Tight {
            1
        } else {
            self.attempts
        };
        per_root * roots
    }

    fn expected_owner(&self, index: usize) -> usize {
        let shift = if self.even
            || self.slots() == 1
            || self.path == Path::Collision
            || self.path == Path::Tight
        {
            0
        } else {
            index / (self.capacity() / self.attempts)
        };
        (self.home(index) + shift) % self.slots()
    }

    fn rejection(&self) -> AllocError {
        if matches!(self.path, Path::Tight | Path::Collision) {
            AllocError::metadata_exhausted()
        } else {
            (1..self.attempts).fold(AllocError::exhausted(), |acc, _| {
                AllocError::exhausted().with_prior(acc)
            })
        }
    }

    fn fixture(&self) -> Fixture {
        let policy = if self.attempts == 1 {
            ProbePolicy::OnlyHome
        } else {
            ProbePolicy::ProbeExhausted {
                attempts: self.attempts,
            }
        };
        Fixture::new(self.engine, self.slots(), self.path, policy)
    }

    fn tag(&self, index: usize) -> u8 {
        (self.seed as u8).wrapping_add((index as u8).wrapping_mul(101))
    }

    fn digest(&self, index: usize, owner: usize, tag: u8) -> u64 {
        ((index + 1) * (owner * 256 + tag as usize + 1)) as u64
    }

    fn fill(&self, driver: &dyn Driver, base: usize) -> Vec<Block> {
        let request = self.request();
        let width = BACKING / self.slots();
        let mut addresses = BTreeSet::new();
        (0..self.capacity())
            .map(|index| {
                let ptr = driver
                    .grab(self.home(index), request)
                    .expect("premature refusal");
                let address = ptr.pointer().addr().get();
                let owner = (address - base) / width;
                assert!(
                    address >= base
                        && address + request.layout().size() <= base + (owner + 1) * width
                );
                assert_eq!(owner, self.expected_owner(index));
                assert!(
                    addresses.insert(address) && address.is_multiple_of(request.layout().align())
                );
                // SAFETY: Successful nonempty allocation, uniquely held.
                unsafe { ptr.pointer().as_ptr().write(self.tag(index)) };
                Block {
                    ptr,
                    owner,
                    index,
                    offset: address - base,
                }
            })
            .collect()
    }

    fn release(&self, driver: &dyn Driver, live: &mut Vec<Block>, tenth: bool) {
        for b in live.extract_if(.., |b| {
            !(tenth && (b.index / self.slots() + b.index % self.slots()).is_multiple_of(10))
        }) {
            // SAFETY: Extraction moves the sole live handle out of the trajectory;
            // fill wrote its first byte and used exactly this request.
            unsafe {
                assert_eq!(b.ptr.pointer().as_ptr().read(), self.tag(b.index));
                driver.give(b.ptr);
            }
        }
    }

    fn snapshot(
        &self,
        driver: &dyn Driver,
        live: &[Block],
        phase: &str,
        log: &mut Recorder<'_>,
    ) -> Result<usize> {
        let unit = if self.engine == Engine::Buddy {
            ROOT
        } else {
            PAGE
        };
        let mut occupied = BTreeSet::new();
        let mut owners = [0; 8];
        for b in live {
            occupied.insert(b.offset / unit);
            owners[b.owner] += 1;
        }
        let states = driver.snapshot();
        if states.len() != self.slots() {
            return Err(Error::other("missing slot snapshot"));
        }
        let mut retained = 0;
        for (id, state) in states.iter().enumerate() {
            let actual = Ledger::read(id);
            if state.live() != owners[id]
                || actual.attempts != actual.rejected + actual.released + owners[id]
                || state.retained() > BACKING / self.slots()
            {
                return Err(Error::other(format!(
                    "{phase}: accounting mismatch for slot {id}"
                )));
            }
            retained += state.retained();
            log.emit(phase, "slot.live", id, (state.live(), "blocks"))?;
            log.emit(phase, "slot.retained", id, (state.retained(), "bytes"))?;
            log.emit(phase, "slot.released", id, (actual.released, "calls"))?;
        }
        if retained > Ledger::leased_bytes()
            || Ledger::leased_bytes() > BACKING
            || retained / unit < occupied.len()
        {
            return Err(Error::other("engine retention and bank leases disagree"));
        }
        let bytes = live.len() * self.request().layout().size();
        log.emit(phase, "live.requested", 0, (bytes, "bytes"))?;
        log.emit(phase, "engine.retained", 0, (retained, "bytes"))?;
        log.emit(
            phase,
            "engine.empty_units",
            0,
            (retained / unit - occupied.len(), "units"),
        )?;
        log.emit(phase, "bank.leased", 0, (Ledger::leased_bytes(), "bytes"))?;
        Ok(retained)
    }

    fn audit(&self, live: &[Block], log: &mut Recorder<'_>) -> Result<Datum> {
        let mut homes = [0; 8];
        let mut attempts = [0; 8];
        let mut checksum = 0;
        for b in live {
            // SAFETY: Every live prefix block is still uniquely held by this
            // vector across the failed grab, and fill initialized its byte.
            let tag = unsafe { b.ptr.pointer().as_ptr().read() };
            if tag != self.tag(b.index) {
                return Err(Error::other("live prefix damaged after refusal"));
            }
            checksum += self.digest(b.index, b.owner, tag);
            let home = self.home(b.index);
            homes[home] += 1;
            for offset in 0..=(self.slots() + b.owner - home) % self.slots() {
                attempts[(home + offset) % self.slots()] += 1;
            }
        }
        let home = self.home(live.len());
        homes[home] += 1;
        for offset in 0..usize::from(self.rejection().failure_count()) {
            attempts[(home + offset) % self.slots()] += 1;
        }
        for id in 0..self.slots() {
            let actual = Ledger::read(id);
            let rollback = usize::from(self.path == Path::Collision && id == home);
            if attempts[id] != actual.attempts || actual.released != rollback {
                return Err(Error::other(format!(
                    "wrong attempts or rollback for slot {id}"
                )));
            }
            log.emit("pressure", "slot.home", id, (homes[id], "requests"))?;
            log.emit("pressure", "slot.attempted", id, (actual.attempts, "calls"))?;
            log.emit(
                "pressure",
                "slot.retried",
                id,
                (actual.attempts - homes[id], "calls"),
            )?;
            log.emit("pressure", "slot.rejected", id, (actual.rejected, "calls"))?;
            log.emit("pressure", "slot.rollback", id, (rollback, "calls"))?;
        }
        log.emit(
            "pressure",
            "client.requests",
            0,
            (live.len() + 1, "requests"),
        )?;
        log.emit("pressure", "client.refused", 0, (1, "requests"))?;
        Ok(Datum {
            units_per_iter: (live.len() + 1) as u64,
            digest: checksum,
        })
    }

    fn attempt(
        &self,
        driver: &mut dyn Driver,
        info: LayoutInfo,
        log: &mut Recorder<'_>,
    ) -> Result<Datum> {
        log.emit("setup", "bank.backing", 0, (BACKING, "bytes"))?;
        log.emit(
            "setup",
            "instrumented.handle_and_directory",
            0,
            (info.metadata, "bytes"),
        )?;
        let mut live = self.fill(driver, info.base);
        let request = self.request();
        let current_bytes = |d: &dyn Driver| {
            let count: usize = d.snapshot().iter().map(|s| s.live()).sum();
            (count * request.layout().size()) as u64
        };
        let before = current_bytes(driver);
        let error = driver
            .grab(self.home(live.len()), request)
            .expect_err("expected refusal");
        let after = current_bytes(driver);
        if before != after || error != self.rejection() {
            return Err(Error::other(format!(
                "wrong refusal or live size: {error:?}"
            )));
        }
        let datum = self.audit(&live, log)?;
        self.snapshot(driver, &live, "pressure", log)?;
        if log.work.lane == Stage::Failure
            && let Some(out) = &mut log.out
        {
            let cause = match self.path {
                Path::Collision => "owner-bucket-full",
                Path::Tight => "slab-directory-full",
                _ => "extent-exhausted",
            };
            out.failure(
                log.work,
                Failure {
                    step: live.len() as u64,
                    completed: live.len() as u64,
                    returned: 0,
                    cause,
                    expected: true,
                    live_before: before,
                    live_after: after,
                    digest: datum.digest,
                },
            )?;
        }
        self.release(driver, &mut live, true);
        self.snapshot(driver, &live, "tenth", log)?;
        self.release(driver, &mut live, false);
        let held = self.snapshot(driver, &live, "empty", log)?;
        if held == 0 || driver.trim() != held || self.snapshot(driver, &live, "trimmed", log)? != 0
        {
            return Err(Error::other("incomplete engine trim"));
        }
        log.emit("trimmed", "engine.released", 0, (held, "bytes"))?;
        Ok(datum)
    }

    // Survey on a separate reconstruction so that one successful cross-shard
    // request cannot add a page to any observed post-refusal state.
    fn spare(&self) -> bool {
        self.fixture().run(|driver, info| {
            let mut live = self.fill(driver, info.base);
            let request = self.request();
            assert_eq!(
                driver.grab(self.home(live.len()), request).err(),
                Some(self.rejection())
            );
            let found = (0..self.slots()).any(|home| {
                if let Ok(ptr) = driver.grab(home, request) {
                    // SAFETY: New, unique successful grab of this exact request.
                    unsafe { driver.give(ptr) };
                    true
                } else {
                    false
                }
            });
            self.release(driver, &mut live, false);
            found
        })
    }

    fn run(&self, config: &BenchConfig, out: &mut Output, name: &str) -> Result<()> {
        let stage = config.inputs().stage;
        let id = format!("shard.{:?}.{name}.v1", self.engine).to_ascii_lowercase();
        let allocator = format!("{:?}/{:?}", self.engine, self.path);
        let setup = format!(
            "524288 B; {} slots; {} B requests; first home={}, even={}, attempts={}; fill to first refusal, thin, empty, trim, drop",
            self.slots(),
            self.request().layout().size(),
            self.home(0),
            self.even,
            self.attempts
        );
        let mut trace = self.seed ^ (self.attempts as u64).rotate_left(19);
        let mut expected = 0;
        for i in 0..self.capacity() {
            trace = trace.rotate_left(7) ^ (i * 256 + self.home(i)) as u64;
            expected += self.digest(i, self.expected_owner(i), self.tag(i));
        }
        for lane in [Stage::Space, Stage::Failure] {
            let work = Workload {
                id: &id,
                lane,
                seed: self.seed,
                items: self.capacity() as u64 + 1,
                setup: &setup,
                allocator: &allocator,
                unit: "client-grab-including-refusal",
                trace_digest: trace,
                comparison: Comparison::Absolute,
                expected: Datum {
                    units_per_iter: self.capacity() as u64 + 1,
                    digest: expected,
                },
            };
            match stage {
                Stage::Plan => out.plan(config, &work)?,
                Stage::Verify | Stage::Space | Stage::Failure
                    if stage == Stage::Verify || stage == lane =>
                {
                    let mut log = Recorder {
                        out: if stage == Stage::Verify {
                            None
                        } else {
                            Some(out)
                        },
                        work: &work,
                        implementation: name,
                    };
                    let result = self
                        .fixture()
                        .run(|driver, info| self.attempt(driver, info, &mut log))?;
                    log.emit(
                        "dropped",
                        "bank.leased",
                        0,
                        (Ledger::leased_bytes(), "bytes"),
                    )?;
                    let spare = self.spare();
                    let expected_spare = self.path != Path::Collision
                        && !self.even
                        && self.slots() > 1
                        && (self.attempts < self.slots() || self.path == Path::Tight);
                    if spare != expected_spare || result.digest != expected {
                        return Err(Error::other(format!(
                            "{id}: unexpected alternate or prefix"
                        )));
                    }
                    log.emit(
                        "pressure",
                        "alternative.accepted",
                        0,
                        (usize::from(spare), "boolean"),
                    )?;
                    if stage == Stage::Verify {
                        out.check(&work, result)?;
                    }
                }
                Stage::Space | Stage::Failure => (),
                _ => return Err(Error::other("unsupported capacity stage")),
            }
        }
        Ok(())
    }

    pub(crate) fn survey(config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
        let inputs = config.inputs();
        if inputs.threads != 1
            || inputs.part != "all"
            || inputs.items.is_some()
            || !inputs.params.is_empty()
            || !matches!(inputs.size.as_str(), "smoke" | "small")
        {
            return Err(Error::other(
                "expected fixed single-worker pressure, no custom dimensions",
            ));
        }
        pin_current_worker(inputs.cpus[0])?;
        for engine in [Engine::Buddy, Engine::Slab24] {
            for Scenario {
                name,
                path,
                attempts,
                even,
            } in [
                Scenario::new("global", Path::Global, 1, false),
                Scenario::new("serial-hot", Path::Serial, 1, false),
                Scenario::new("windows-even", Path::Windows, 1, true),
                Scenario::new("windows-hot", Path::Windows, 1, false),
                Scenario::new("probe2", Path::Windows, 2, false),
                Scenario::new("probe8", Path::Windows, 8, false),
                Scenario::new("collision", Path::Collision, 8, false),
                Scenario::new("tight-directory", Path::Tight, 8, false),
            ] {
                if engine == Engine::Buddy && path == Path::Tight {
                    continue;
                }
                Self {
                    engine,
                    path,
                    seed,
                    attempts,
                    even,
                }
                .run(config, out, name)?;
            }
        }
        Ok(())
    }
}
