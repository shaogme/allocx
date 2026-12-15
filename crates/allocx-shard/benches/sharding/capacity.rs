use core::{ptr::NonNull, time::Duration};
use std::{collections::BTreeSet, thread};

use allocx_core::{AllocError, AllocRequest};
use allocx_shard::ProbePolicy;

use super::pool::{BACKING, Driver, Engine, Fixture, LayoutInfo, Path};

struct Block {
    p: NonNull<u8>,
    home: usize,
    owner: usize,
}

pub(crate) struct Pressure {
    fixture: Fixture,
    probes: usize,
    balanced: bool,
    request: AllocRequest,
}

impl Pressure {
    fn fill(&self, a: &dyn Driver, info: &LayoutInfo) -> (Vec<Block>, AllocError) {
        let mut v = Vec::new();
        loop {
            let home = if self.balanced {
                v.len() % self.fixture.shards
            } else {
                0
            };
            match a.grab(home, self.request) {
                Ok(p) => {
                    let offset = p.addr().get() - info.base;
                    assert!(offset < BACKING);
                    let owner = offset / (BACKING / self.fixture.shards);
                    assert!(
                        (self.fixture.shards + owner - home) % self.fixture.shards < self.probes
                    );
                    v.push(Block { p, home, owner });
                }
                Err(e) => return (v, e),
            }
        }
    }

    // Reconstruct the same full state from scratch. Do not mutate the
    // measured allocator to search for stranded space.
    fn alternative(&self, expected: usize, reason: AllocError) -> bool {
        let mut spare = false;
        self.fixture.run(|a, info| {
            let (mut live, err) = self.fill(a, &info);
            assert_eq!(expected, live.len());
            assert_eq!(reason, err);
            for lane in 0..self.fixture.shards {
                if let Ok(p) = a.grab(lane, self.request) {
                    spare = true;
                    // SAFETY: This additional successful grab was not recorded
                    // in live and is returned here with its original request.
                    unsafe { a.give(p, self.request) };
                    break;
                }
            }
            self.release(a, &mut live, false);
        });
        spare
    }

    fn release(&self, a: &dyn Driver, live: &mut Vec<Block>, tenth: bool) {
        let mut i = 0usize;
        live.retain(|block| {
            let keep =
                tenth && (i / self.fixture.shards + i % self.fixture.shards).is_multiple_of(10);
            i += 1;
            if !keep {
                // SAFETY: Each removal consumes the only handle to this exact
                // successful allocation from a. Kept blocks stay untouched.
                unsafe { a.give(block.p, self.request) };
            }
            keep
        });
    }

    fn snapshot(&self, a: &dyn Driver, info: &LayoutInfo, live: &[Block], name: &str) {
        let snapshots = a.snapshot();
        assert_eq!(self.fixture.shards, snapshots.len());
        let unit = if self.fixture.engine == Engine::Buddy {
            65_536
        } else {
            4096
        };
        let mut occupied = BTreeSet::new();
        let mut owners = vec![0usize; snapshots.len()];
        let mut attempts = vec![0usize; snapshots.len()];
        for block in live {
            occupied.insert((block.p.addr().get() - info.base) / unit);
            owners[block.owner] += 1;
            attempts[(snapshots.len() + block.owner - block.home) % snapshots.len()] += 1;
        }
        for (s, n) in snapshots.iter().zip(&owners) {
            assert_eq!(s.live, *n);
        }
        let retained: usize = snapshots.iter().map(|s| s.retained).sum();
        let request = self.request.layout().size();
        let charge = if request == 24 { 32 } else { request };
        let csv = |v: &[usize]| v.iter().map(usize::to_string).collect::<Vec<_>>().join(":");
        println!(
            "{:?},{:?},{},{},{},{name},{},{},{},{},{},{},{},{},{}",
            self.fixture.engine,
            self.fixture.path,
            self.probes,
            self.balanced,
            info.metadata,
            live.len(),
            live.len() * request,
            live.len() * charge,
            retained,
            retained / unit - occupied.len(),
            Fixture::leased_bytes(),
            csv(&owners),
            csv(&attempts),
            csv(&snapshots.iter().map(|s| s.retained).collect::<Vec<_>>())
        );
    }

    fn report(&self) {
        let mut result = None;
        self.fixture.run(|a, info| {
            let first = a.grab(0, self.request).expect("first");
            // SAFETY: The warmup grab was never transferred.
            unsafe { a.give(first, self.request) };
            self.snapshot(a, &info, &[], "warm");
            let (mut v, err) = self.fill(a, &info);
            result = Some((v.len(), err));
            self.snapshot(a, &info, &v, "peak");
            self.release(a, &mut v, true);
            self.snapshot(a, &info, &v, "tenth");
            self.release(a, &mut v, false);
            self.snapshot(a, &info, &v, "empty");
            thread::sleep(Duration::from_millis(5));
            self.snapshot(a, &info, &v, "idle");
            let before: usize = a.snapshot().iter().map(|s| s.retained).sum();
            let trimmed = a.trim();
            assert_eq!(trimmed, before);
            self.snapshot(a, &info, &v, "trimmed");
        });
        let (n, err) = result.expect("ran fixture");
        let spare = self.alternative(n, err);
        eprintln!(
            "{:?},{:?},{},{},{},{:?},{},{}",
            self.fixture.engine,
            self.fixture.path,
            self.probes,
            self.balanced,
            n,
            err.kind(),
            err.failure_count(),
            spare
        );
    }

    pub(crate) fn survey() {
        println!(
            "engine,path,k,balanced,metadata,state,live,requested,rounded,retained,empty_units,lease_bytes,owners,attempts,held_per_engine"
        );
        eprintln!("engine,path,k,balanced,successes,kind,error_count,alternative");
        for engine in [Engine::Buddy, Engine::Slab24] {
            let request = engine.requests()[5];
            for (path, probes) in [
                (Path::Global, 1),
                (Path::Windows, 1),
                (Path::Windows, 2),
                (Path::Windows, 8),
                #[cfg(feature = "owner-table")]
                (Path::Collision, 8),
            ] {
                let policy = if probes == 1 {
                    ProbePolicy::OnlyHome
                } else {
                    ProbePolicy::ProbeExhausted { attempts: probes }
                };
                let shards = if path == Path::Global { 1 } else { 8 };
                let fixture = Fixture {
                    engine,
                    shards,
                    path,
                    policy,
                };
                for balanced in [false, true] {
                    if balanced && (path == Path::Global || probes != 1) {
                        continue;
                    }
                    Self {
                        fixture,
                        probes,
                        balanced,
                        request,
                    }
                    .report();
                }
            }
        }
    }
}
