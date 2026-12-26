use std::{
    cell::Cell,
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_slotmap::{SlotKey, SlotMap};
use slotmap::{DefaultKey, Key, SlotMap as Upstream};

pub struct Deletion;

trait Table<V>: Sized {
    type Key: Copy;

    fn index(key: Self::Key) -> u32;

    fn reserve(n: usize) -> Result<Self>;

    fn put(&mut self, value: V) -> Result<Self::Key>;

    fn erase(&mut self, key: Self::Key) -> Option<V>;

    fn clear_all(&mut self);

    fn len(&self) -> usize;
}

type Direct<V> = SlotMap<V, HostSystem>;
type Basic<V> = Upstream<DefaultKey, V>;

impl<V> Table<V> for Direct<V> {
    type Key = SlotKey;

    fn index(key: Self::Key) -> u32 {
        key.slot_index() as u32
    }

    fn reserve(n: usize) -> Result<Self> {
        Self::try_with_capacity_in(n, HostSystem).map_err(Error::other)
    }

    fn put(&mut self, value: V) -> Result<Self::Key> {
        self.try_insert(value).map_err(|e| Error::other(e.error()))
    }

    fn erase(&mut self, key: Self::Key) -> Option<V> {
        self.remove(key)
    }

    fn clear_all(&mut self) {
        self.clear();
    }

    fn len(&self) -> usize {
        self.len()
    }
}

impl<V> Table<V> for Basic<V> {
    type Key = DefaultKey;

    fn index(key: Self::Key) -> u32 {
        // The pinned Basic release encodes its physical index in the low 32 bits.
        key.data().as_ffi() as u32
    }

    fn reserve(n: usize) -> Result<Self> {
        Ok(Self::with_capacity_and_key(n))
    }

    fn put(&mut self, value: V) -> Result<Self::Key> {
        Ok(self.insert(value))
    }

    fn erase(&mut self, key: Self::Key) -> Option<V> {
        self.remove(key)
    }

    fn clear_all(&mut self) {
        self.clear();
    }

    fn len(&self) -> usize {
        self.len()
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Case {
    First,
    Last,
    Hit,
    Stale,
    Drop,
}

const GROUP: usize = 8;

type Check = Result<(Datum, Duration)>;

struct Payload<'a>(&'a Cell<usize>);

impl Drop for Payload<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn destruct<'a, M: Table<Payload<'a>>>(
    drops: &'a Cell<usize>,
    items: usize,
    loops: usize,
) -> Check {
    let mut table = M::reserve(items)?;
    let mut elapsed = Duration::ZERO;
    for _ in 0..loops {
        drops.set(0);
        for _ in 0..items {
            table.put(Payload(drops))?;
        }
        let start = Instant::now();
        black_box(&mut table).clear_all();
        elapsed += start.elapsed();
        if drops.get() != items || table.len() != 0 {
            return Err(Error::other(
                "clear did not drop precisely the live entries",
            ));
        }
    }
    Ok((
        Datum {
            digest: items as u64,
            units_per_iter: items as u64,
        },
        elapsed,
    ))
}

impl Case {
    fn id(self) -> &'static str {
        match self {
            Self::First => "slotmap.clear-before-free-suffix",
            Self::Last => "slotmap.clear-after-free-prefix",
            Self::Hit => "slotmap.remove-live",
            Self::Stale => "slotmap.remove-stale",
            Self::Drop => "slotmap.clear-drop",
        }
    }

    fn grouped<M: Table<u64>>(self, n: usize, seed: u64, loops: usize) -> Check {
        let mut fixtures = Vec::with_capacity(GROUP);
        for j in 0..GROUP {
            let mut tab = M::reserve(n)?;
            let chosen = if self == Self::Last { n - 1 } else { 0 };
            let mut keys = Vec::with_capacity(n);
            for _ in 0..n {
                keys.push(tab.put(seed ^ j as u64)?);
            }
            let key = keys[chosen];
            for (i, k) in keys.into_iter().enumerate() {
                if i != chosen || self == Self::Stale {
                    tab.erase(k).ok_or_else(|| Error::other("setup removal"))?;
                }
            }
            fixtures.push((tab, key));
        }
        let mut elapsed = Duration::ZERO;
        for _ in 0..loops {
            let start = Instant::now();
            for (tab, key) in black_box(&mut fixtures) {
                match self {
                    Self::Hit | Self::Stale => {
                        if black_box(tab.erase(*key)).is_some() != (self == Self::Hit) {
                            return Err(Error::other("unexpected removal outcome"));
                        }
                    }
                    Self::First | Self::Last => tab.clear_all(),
                    Self::Drop => return Err(Error::other("incompatible fixture")),
                }
            }
            elapsed += start.elapsed();
            for (j, (tab, key)) in fixtures.iter_mut().enumerate() {
                if tab.len() != 0 {
                    return Err(Error::other("mutation left a live item"));
                }
                // Reject the run if reinsertion loses the original first/last placement.
                if self != Self::Stale {
                    let old = M::index(*key);
                    *key = tab.put(seed ^ j as u64)?;
                    if M::index(*key) != old {
                        return Err(Error::other("fixture placement changed"));
                    }
                }
            }
        }
        Ok((
            Datum {
                digest: seed,
                units_per_iter: GROUP as u64,
            },
            elapsed,
        ))
    }
}

impl Deletion {
    pub fn run(config: &BenchConfig, out: &mut Output) -> Result<()> {
        let args = config.inputs();
        let n = match (args.size.as_str(), args.items) {
            ("smoke", None) => 128,
            ("small", None) => 4096,
            ("custom", Some(n @ 1..=65536)) => n,
            _ => {
                return Err(Error::other(
                    "use smoke, small or explicit items up to 65536",
                ));
            }
        };
        for &seed in &args.seeds {
            for case in [Case::First, Case::Last, Case::Hit, Case::Stale, Case::Drop] {
                let drop_case = case == Case::Drop;
                let expected = Datum {
                    digest: if drop_case { n as u64 } else { seed },
                    units_per_iter: if drop_case { n as u64 } else { GROUP as u64 },
                };
                let work = Workload {
                    id: case.id(),
                    lane: Stage::Timing,
                    seed,
                    items: n as u64,
                    unit: if drop_case {
                        "dropped-value"
                    } else {
                        "mutation-call"
                    },
                    setup: if drop_case {
                        "n live values with counted destructors; refill outside timed span"
                    } else {
                        "eight independent sparse historical maps; reinsertion and invariant checks outside timed span"
                    },
                    allocator: "System",
                    trace_digest: (n as u64) ^ seed,
                    expected,
                    comparison: Comparison::Paired("slotmap-1.1.1-basic"),
                };
                let reference = |loops| {
                    if drop_case {
                        destruct::<Basic<_>>(&Cell::new(0), n, loops)
                    } else {
                        case.grouped::<Basic<_>>(n, seed, loops)
                    }
                };
                let candidate = |loops| {
                    if drop_case {
                        destruct::<Direct<_>>(&Cell::new(0), n, loops)
                    } else {
                        case.grouped::<Direct<_>>(n, seed, loops)
                    }
                };
                match args.stage {
                    Stage::Plan => out.plan(config, &work)?,
                    Stage::Verify => {
                        let result = reference(1)?.0;
                        if result.digest != expected.digest
                            || result.units_per_iter != expected.units_per_iter
                        {
                            return Err(Error::other("reference disagrees with trace"));
                        }
                        out.check(&work, candidate(1)?.0)?;
                    }
                    Stage::Timing => out.execute_timed(config, &work, reference, candidate)?,
                    _ => return Err(Error::other("unsupported deletion lane")),
                }
            }
        }
        Ok(())
    }
}
