//! Paired lock, capacity and remote-release controls. See
//! docs/benchmarks/sharded-allocator.md for the protocol and CSV schema.

#[path = "sharding/capacity.rs"]
mod capacity;
#[path = "sharding/load.rs"]
mod load;
#[path = "sharding/pool.rs"]
mod pool;

use std::env;

use allocx_shard::ProbePolicy;

use capacity::Pressure;
use load::{Pattern, Trace};
use pool::{Engine, Fixture, Path};

const PRIMARY: [Engine; 2] = [Engine::Buddy, Engine::Slab24];

struct Comparison {
    trace: Trace,
    baseline: Path,
    candidate: Path,
}

struct Config {
    rounds: usize,
    calibration: usize,
    cycles: usize,
    pin: bool,
}

impl Comparison {
    fn trial(&self, path: Path, phase: &str, round: usize, arm: &str) {
        let t = self.trace;
        print!(
            "{:?},{},{},{:?},{:?},{:?},{phase},{round},{arm},{path:?}",
            t.engine, t.shards, t.workers, t.pattern, self.baseline, self.candidate
        );
        Fixture {
            engine: t.engine,
            shards: t.shards,
            path,
            policy: ProbePolicy::OnlyHome,
        }
        .run(|driver, info| {
            assert!(info.metadata < 65_536);
            print!(",{}", info.metadata);
            t.run(Some(driver));
        });
    }

    fn pair(&self, round: usize, calibration: bool) {
        let (phase, right) = if calibration {
            ("AA", self.baseline)
        } else {
            ("AB", self.candidate)
        };
        let mut legs = [(self.baseline, "A"), (right, "B")];
        if round % 2 == 1 {
            legs.reverse();
        }
        for (path, arm) in legs {
            self.trial(path, phase, round, arm);
        }
        let t = self.trace;
        if !calibration
            && matches!(
                t.pattern,
                Pattern::Half | Pattern::Ring | Pattern::Concentrated
            )
        {
            print!(
                "{:?},{},{},{:?},{:?},{:?},channel,{round},C,None,0",
                t.engine, t.shards, t.workers, t.pattern, self.baseline, self.candidate
            );
            t.run(None);
        }
    }
}

impl Config {
    fn setting(key: &str, default: usize) -> usize {
        env::var(key).map_or(default, |v| v.parse().expect("invalid count"))
    }

    fn case(&self, engine: Engine, workers: usize, shards: usize, pattern: Pattern) -> Comparison {
        let cycles = match pattern {
            Pattern::Cold | Pattern::Growth => 1,
            _ if workers == 1 => 8 * self.cycles,
            _ => self.cycles,
        };
        let trace = Trace {
            engine,
            workers,
            shards,
            pattern,
            cycles,
            pin: self.pin,
        };
        Comparison {
            trace,
            baseline: Path::Global,
            candidate: Path::Windows,
        }
    }

    fn cases(&self, group: &str) -> Vec<Comparison> {
        let mut cases = Vec::new();
        match group {
            "gate" => {
                for e in PRIMARY {
                    for (workers, shards) in [(1, 1), (1, 8), (8, 8), (16, 8)] {
                        cases.push(self.case(e, workers, shards, Pattern::Uniform));
                    }
                }
            }
            "screen" => {
                for e in [
                    Engine::Buddy,
                    Engine::Slab16,
                    Engine::Slab24,
                    Engine::Slab64,
                ] {
                    for workers in [1, 4, 16] {
                        for n in [1, 4, 8] {
                            if PRIMARY.contains(&e)
                                && ((workers == 1 && n != 4) || (workers == 16 && n == 8))
                            {
                                continue;
                            }
                            cases.push(self.case(e, workers, n, Pattern::Uniform));
                        }
                    }
                    if PRIMARY.contains(&e) {
                        for workers in [2, 32] {
                            cases.push(self.case(e, workers, 8, Pattern::Uniform));
                        }
                    }
                }
            }
            "stress" => {
                for e in PRIMARY {
                    for pattern in [Pattern::Hot, Pattern::Skew, Pattern::Rotate, Pattern::Cold] {
                        cases.push(self.case(e, 8, 8, pattern));
                    }
                }
                cases.push(self.case(Engine::Buddy, 8, 8, Pattern::Resize));
            }
            "remote" => {
                for e in PRIMARY {
                    for pattern in [Pattern::Half, Pattern::Ring, Pattern::Concentrated] {
                        cases.push(self.case(e, 8, 8, pattern));
                    }
                }
            }
            "upstream" => {
                for pattern in [Pattern::Cold, Pattern::Growth, Pattern::Uniform] {
                    cases.push(Comparison {
                        baseline: Path::Independent,
                        candidate: Path::Shared,
                        ..self.case(Engine::Slab24, 8, 8, pattern)
                    });
                }
            }
            "locks" => {
                for e in PRIMARY {
                    for (a, b) in [
                        (Path::Serial, Path::Windows),
                        (Path::Windows, Path::Spin),
                        (Path::Windows, Path::Fair),
                    ] {
                        cases.push(Comparison {
                            baseline: a,
                            candidate: b,
                            ..self.case(e, 8, 8, Pattern::Uniform)
                        });
                    }
                }
            }
            #[cfg(feature = "owner-table")]
            "table" => {
                for e in PRIMARY {
                    for baseline in [Path::Global, Path::Windows] {
                        for workers in [1, 8] {
                            cases.push(Comparison {
                                baseline,
                                candidate: Path::Directory,
                                ..self.case(e, workers, workers, Pattern::Uniform)
                            });
                        }
                        cases.push(Comparison {
                            baseline,
                            candidate: Path::Directory,
                            ..self.case(e, 8, 8, Pattern::Ring)
                        });
                    }
                }
            }
            _ => panic!("unknown SHARD_GROUP or missing required feature"),
        }
        cases
    }

    fn run(&self) {
        let group = env::var("SHARD_GROUP").unwrap_or_else(|_| "gate".into());
        let cases = self.cases(&group);
        println!(
            "engine,n,workers,pattern,baseline,candidate,phase,round,arm,path,metadata,cycles,pairs,ns,slow_ns,alloc50,alloc95,alloc99,release50,release95,release99,resize50,resize95,resize99,remote50,remote95,remote99,packet50,packet95,packet99"
        );
        // All controls precede any comparisons. Rotate the first case in
        // each round so clock/temperature trends don't pick one fixed cell.
        for (calibration, count) in [(true, self.calibration), (false, self.rounds)] {
            for round in 0..count {
                for i in 0..cases.len() {
                    cases[(i + round) % cases.len()].pair(round, calibration);
                }
            }
        }
    }
}

fn main() {
    if env::args().any(|arg| arg == "--capacity") {
        Pressure::survey();
    } else if env::args().any(|arg| arg == "--measure") {
        let config = Config {
            rounds: Config::setting("SHARD_ROUNDS", 30),
            calibration: Config::setting("SHARD_AA", 30),
            cycles: Config::setting("SHARD_CYCLES", 512),
            pin: env::args().any(|arg| arg == "--pin"),
        };
        assert!(config.cycles > 0);
        config.run();
    } else {
        eprintln!("Use --capacity or --measure [--pin]; see docs/benchmarks/sharded-allocator.md");
    }
}
