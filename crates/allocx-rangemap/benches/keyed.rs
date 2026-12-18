use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_rangemap::RangeMap;
use rangemap::RangeMap as Reference;

// Differ only at the last four bytes. Lexicographic comparison really has to
// touch the shared prefix; construct every query key outside the timed window.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Debug)]
struct Key([u8; 256]);

impl Key {
    fn make(i: u32) -> Self {
        let mut bytes = [0x5a; 256];
        bytes[252..].copy_from_slice(&i.to_be_bytes());
        Self(bytes)
    }
}

trait Fixture: Sized {
    fn fill(n: u32) -> Self;

    fn at(&self, k: &Key) -> u32;
}

struct Local(RangeMap<Key, u32, HostSystem>);

struct Upstream(Reference<Key, u32>);

impl Fixture for Local {
    fn fill(n: u32) -> Self {
        let mut m = RangeMap::new_in(HostSystem);
        for i in 0..n {
            m.try_assign(Key::make(i * 4)..Key::make(i * 4 + 2), i + 1)
                .expect("host memory");
        }
        Self(m)
    }

    fn at(&self, k: &Key) -> u32 {
        self.0.value_at(k).copied().unwrap_or(0)
    }
}

impl Fixture for Upstream {
    fn fill(n: u32) -> Self {
        let mut m = Reference::new();
        for i in 0..n {
            m.insert(Key::make(i * 4)..Key::make(i * 4 + 2), i + 1);
        }
        Self(m)
    }

    fn at(&self, k: &Key) -> u32 {
        self.0.get(k).copied().unwrap_or(0)
    }
}

pub struct Keyed;

impl Keyed {
    fn measure<T: Fixture>(n: u32, keys: &[Key], it: usize) -> Result<(Datum, Duration)> {
        let table = T::fill(n);
        let start = Instant::now();
        let mut digest = 0;
        for _ in 0..it {
            digest = black_box(keys.iter().fold(0_u64, |s, k| {
                s.rotate_left(5) ^ u64::from(black_box(&table).at(black_box(k)))
            }));
        }
        Ok((
            Datum {
                units_per_iter: u64::from(n),
                digest,
            },
            start.elapsed(),
        ))
    }

    pub fn run(config: &BenchConfig, out: &mut Output) -> Result<()> {
        let input = config.inputs();
        let n = match (input.size.as_str(), input.items) {
            ("smoke", None) => 32,
            ("small", None) => 256,
            ("custom", Some(v @ 16..=4096)) if v % 2 == 0 => v as u32,
            _ => return Err(Error::other("unsupported expensive-key size")),
        };
        for &seed in &input.seeds {
            let mut ints: Vec<_> = (0..n).collect();
            let mut x = seed;
            for i in (1..ints.len()).rev() {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                ints.swap(i, x as usize % (i + 1));
            }
            let keys: Vec<_> = ints.iter().map(|i| Key::make(i * 4 + 1)).collect();
            let digest = ints
                .iter()
                .fold(0_u64, |s, i| s.rotate_left(5) ^ u64::from(i + 1));
            let work = Workload {
                id: "rangemap.long-key-hit",
                lane: Stage::Timing,
                seed,
                items: u64::from(n),
                unit: "lookup",
                setup: "identical 256-byte endpoints with 252-byte common prefix; queries prebuilt",
                allocator: "System on both sides",
                trace_digest: seed ^ digest,
                expected: Datum {
                    units_per_iter: u64::from(n),
                    digest,
                },
                comparison: Comparison::Paired("rangemap-1.9.0"),
            };
            match input.stage {
                Stage::Plan => out.plan(config, &work)?,
                Stage::Verify => {
                    if Self::measure::<Upstream>(n, &keys, 1)?.0.digest != digest {
                        return Err(Error::other("upstream long-key lookup differs from oracle"));
                    }
                    out.check(&work, Self::measure::<Local>(n, &keys, 1)?.0)?;
                }
                Stage::Timing => out.execute_timed(
                    config,
                    &work,
                    |it| Self::measure::<Upstream>(n, &keys, it),
                    |it| Self::measure::<Local>(n, &keys, it),
                )?,
                _ => {}
            }
        }
        Ok(())
    }
}
