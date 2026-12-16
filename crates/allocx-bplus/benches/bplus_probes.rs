//! Absolute B+ probes on a dense fixture with verified leaf boundaries.
//! These do not enter tree-v1 or compare a bulk-built tree with std insert.

use std::{
    env,
    hint::black_box,
    io::{Error, Result},
    mem::size_of,
    ptr::{eq, from_ref},
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload, pin_current_worker,
};
use allocx_bplus::BPlusTreeMap;

type Payload = [u32; 8];
type Map = BPlusTreeMap<u32, Payload, HostSystem>;

const CAPACITY: usize = 64;
const WIDTH: u32 = 16;

fn payload(rank: u32) -> Payload {
    [rank + 1; 8]
}

fn fold(state: u64, word: u32) -> u64 {
    state
        .rotate_left(9)
        .wrapping_add(u64::from(word))
        .wrapping_mul(0x9e37_79b9)
}

fn fixture(n: usize) -> Result<Map> {
    let mut slots: Vec<_> = (0..n as u32).map(|i| Some((2 * i, payload(i)))).collect();
    let map = Map::try_from_sorted_slots_in(&mut slots, HostSystem)
        .map_err(|e| Error::other(format!("building dense leaves: {:?}", e.error())))?;
    if slots.iter().any(Option::is_some) || map.len() != n {
        return Err(Error::other("sorted build did not transfer all entries"));
    }
    // The sorted builder packs 64 keys per leaf when N is a multiple of
    // 64. Validate the actual contiguous key runs; no node offsets, raw
    // dereferences or assumptions about payload addresses across leaves.
    let mut previous_end = None;
    let mut visited = 0;
    for (i, (key, value)) in map.iter().enumerate() {
        visited += 1;
        let address = from_ref(key).addr();
        if (previous_end != Some(address)) != i.is_multiple_of(CAPACITY) {
            return Err(Error::other("dense fixture no longer has 64-key leaf runs"));
        }
        previous_end = address.checked_add(size_of::<u32>());
        if *key != 2 * i as u32
            || *value != payload(i as u32)
            || !map.get(key).is_some_and(|found| eq(found, value))
        {
            return Err(Error::other(
                "payload reference does not match ordered slot",
            ));
        }
    }
    if visited != n {
        return Err(Error::other("ordered traversal omitted entries"));
    }
    Ok(map)
}

#[derive(Clone, Copy)]
enum Probe {
    First,
    Before,
    Gap,
    Within,
    Across,
    Reference,
    Read,
}

impl Probe {
    fn id(self) -> &'static str {
        match self {
            Self::First => "bplus.v1.separator.equal",
            Self::Before => "bplus.v1.separator.predecessor",
            Self::Gap => "bplus.v1.separator.gap",
            Self::Within => "bplus.v1.range.within-leaf",
            Self::Across => "bplus.v1.range.cross-leaf",
            Self::Reference => "bplus.v1.payload.reference",
            Self::Read => "bplus.v1.payload.read",
        }
    }

    fn span(self) -> u32 {
        match self {
            Self::Within | Self::Across => WIDTH,
            _ => 1,
        }
    }

    fn keys(self, n: usize, seed: u64) -> Vec<u32> {
        // Every non-leftmost leaf begins at an actual separator. Use
        // matching boundary order for the three point and two range arms.
        let mut keys: Vec<_> = match self {
            Self::Reference | Self::Read => (0..n as u32).map(|rank| 2 * rank).collect(),
            _ => (CAPACITY..n)
                .step_by(CAPACITY)
                .map(|rank| {
                    let boundary = 2 * rank as u32;
                    match self {
                        Self::Before => boundary - 2,
                        Self::Gap => boundary - 1,
                        Self::Within => boundary + WIDTH,
                        Self::Across => boundary - WIDTH,
                        _ => boundary,
                    }
                })
                .collect(),
        };
        let mut state = seed;
        for i in (1..keys.len()).rev() {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            keys.swap(i, (state >> 32) as usize % (i + 1));
        }
        keys
    }

    fn expected(self, keys: &[u32]) -> Datum {
        // Arithmetic oracle; no map queries or iterator traversal.
        let mut digest = 0;
        for &key in keys {
            match self {
                Self::First | Self::Before | Self::Gap => {
                    digest = fold(digest, u32::from(key % 2 == 0))
                }
                Self::Within | Self::Across => {
                    for rank in key / 2..key / 2 + WIDTH {
                        digest = fold(fold(digest, 2 * rank), rank + 1);
                    }
                }
                Self::Reference => digest = fold(digest, 1),
                Self::Read => digest = fold(digest, key / 2 + 1),
            }
        }
        Datum {
            units_per_iter: keys.len() as u64 * u64::from(self.span()),
            digest,
        }
    }

    fn apply(self, map: &Map, keys: &[u32]) -> Datum {
        let mut digest = 0;
        let mut units = keys.len() as u64;
        match self {
            Self::First | Self::Before | Self::Gap => {
                for key in keys {
                    digest = fold(digest, u32::from(map.contains_key(black_box(key))));
                }
            }
            Self::Within | Self::Across => {
                units = 0;
                for &start in keys {
                    let bounds = start..=start + 2 * (WIDTH - 1);
                    let range = map.try_range(black_box(bounds)).expect("ordered keys");
                    for (&key, value) in range {
                        digest = fold(fold(digest, key), value[0]);
                        units += 1;
                    }
                }
            }
            Self::Reference => {
                for key in keys {
                    let reference = black_box(map.get(black_box(key)));
                    digest = fold(digest, u32::from(reference.is_some()));
                }
            }
            Self::Read => {
                for key in keys {
                    digest = fold(digest, map.get(black_box(key)).expect("present key")[0]);
                }
            }
        }
        Datum {
            units_per_iter: units,
            digest,
        }
    }

    fn run(self, config: &BenchConfig, out: &mut Output, map: &Map, seed: u64) -> Result<()> {
        let keys = self.keys(map.len(), seed);
        let trace_digest = keys
            .iter()
            .copied()
            .fold(fold(seed, map.len() as u32), fold);
        let work = Workload {
            id: self.id(),
            lane: Stage::Timing,
            seed,
            items: map.len() as u64,
            unit: if self.span() == 1 { "query" } else { "entry" },
            setup: "sorted slots; dense leaves; build, address verification and drop excluded",
            allocator: "system",
            trace_digest,
            expected: self.expected(&keys),
            comparison: Comparison::Absolute,
        };
        match config.inputs().stage {
            Stage::Plan => out.plan(config, &work),
            Stage::Verify => out.check(&work, self.apply(map, &keys)),
            Stage::Timing => out.execute(
                config,
                &work,
                |_| Err(Error::other("no reference for leaf probes")),
                |rounds| {
                    let mut last = None;
                    for _ in 0..rounds {
                        last = Some(black_box(self.apply(black_box(map), black_box(&keys))));
                    }
                    last.ok_or_else(|| Error::other("no probe iterations"))
                },
            ),
            _ => Err(Error::other("B+ probes require timing")),
        }
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Use scripts/bench.py run -p allocx-bplus --bench bplus_probes --variant probes --part all --out <fresh-directory>"
        );
        return Ok(());
    };
    let input = config.inputs();
    if cfg!(any(feature = "panic-api", feature = "diagnostics")) {
        return Err(Error::other(
            "B+ probes require diagnostics and panic-api off",
        ));
    }
    if input.stage == Stage::Identity {
        println!("1,allocx-bplus,bplus_probes,probes,none");
        return Ok(());
    }
    if input.part != "all"
        || input.threads != 1
        || input.cpus.len() != 1
        || !input.params.is_empty()
    {
        return Err(Error::other("invalid B+ probe parameters"));
    }
    let n = match input.size.as_str() {
        "smoke" => 256,
        "small" => 32_768,
        "custom" => input
            .items
            .ok_or_else(|| Error::other("custom requires --items"))?,
        _ => return Err(Error::other("dense B+ probes do not define full")),
    };
    if !(128..=u32::MAX as usize / 4).contains(&n) || !n.is_multiple_of(CAPACITY) {
        return Err(Error::other(
            "require a fitting multiple of 64 and at least two leaves",
        ));
    }
    let budget = 192 * n as u64 + 4 * 1024 * 1024;
    if input.memory_bytes.is_some_and(|limit| limit < budget) || usize::try_from(budget).is_err() {
        return Err(Error::other(format!(
            "dense probes need a budget of {budget} bytes"
        )));
    }
    pin_current_worker(input.cpus[0])?;
    let map = fixture(n)?;
    let mut out = Output::open(&config)?;
    for &seed in &input.seeds {
        for kind in [
            Probe::First,
            Probe::Before,
            Probe::Gap,
            Probe::Within,
            Probe::Across,
            Probe::Reference,
            Probe::Read,
        ] {
            kind.run(&config, &mut out, &map, seed)?;
        }
    }
    out.finish()
}
