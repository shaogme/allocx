//! Paired, same-domain controls for literal construction and logical codecs.
use std::{
    env,
    hash::{BuildHasherDefault, DefaultHasher},
    hint::black_box,
    io::{Error, Result, Write},
};

use allocx::{
    btree::{BPlus, BTreeMap, BTreeMapDeserializeSeed},
    hash::{HashMap, HashMapDeserializeSeed, Swiss},
    string::String as Text,
    try_format, try_vec,
    vec::Vec as Buffer,
};
use allocx_bench::{
    BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload, pin_current_worker,
};
use serde::{
    Serialize, Serializer,
    de::{
        DeserializeSeed,
        value::{Error as DecodeError, MapDeserializer},
    },
    ser::SerializeMap,
};
use serde_json::Serializer as Json;

type Builder = BuildHasherDefault<DefaultHasher>;
type Ordered = BTreeMap<u32, u32, HostSystem>;
type Hashed = HashMap<u32, u32, HostSystem, Builder>;

#[derive(Clone, Copy)]
enum Case {
    List,
    Repeat,
    Text,
    TreeRead,
    TreeWrite,
    HashRead,
    HashWrite,
}

impl Case {
    fn id(self) -> &'static str {
        match self {
            Self::List => "literal.list",
            Self::Repeat => "literal.repeat",
            Self::Text => "literal.format",
            Self::TreeRead => "serde.tree-decode",
            Self::TreeWrite => "serde.tree-encode",
            Self::HashRead => "serde.hash-decode",
            Self::HashWrite => "serde.hash-encode",
        }
    }
}

struct Digest(u64);

impl Write for Digest {
    fn write(&mut self, bytes: &[u8]) -> Result<usize> {
        for &b in bytes {
            self.0 = self.0.wrapping_mul(31).wrapping_add(u64::from(b));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn encode<'a, M: Serialize, const ADAPT: bool>(
    map: &M,
    entries: impl ExactSizeIterator<Item = (&'a u32, &'a u32)>,
) -> Result<u64> {
    let mut sink = Digest(0);
    let mut format = Json::new(&mut sink);
    if ADAPT {
        map.serialize(&mut format)?;
    } else {
        let mut wire = format.serialize_map(Some(entries.len()))?;
        for (k, v) in entries {
            wire.serialize_entry(k, v)?;
        }
        wire.end()?;
    }
    Ok(sink.0)
}

struct Trace {
    seed: u64,
    pairs: Vec<(u32, u32)>,
    tree: Ordered,
    hash: Hashed,
}

impl Trace {
    fn new(n: usize, seed: u64) -> Self {
        let pairs = (0..n as u32)
            .map(|i| (i ^ seed as u32, i.wrapping_mul(17)))
            .collect::<Vec<_>>();
        let mut tree = Ordered::new_in(HostSystem);
        let mut hash = Hashed::with_hasher_in(Builder::default(), HostSystem);
        for &(k, v) in &pairs {
            tree.try_insert(k, v).expect("fixture");
            hash.try_insert(k, v).expect("fixture");
        }
        Self {
            seed,
            pairs,
            tree,
            hash,
        }
    }

    fn one<const ADAPT: bool>(&self, case: Case) -> Result<u64> {
        let val = black_box(self.seed);
        let n = self.pairs.len();
        match case {
            Case::List => {
                let v = if ADAPT {
                    try_vec![in HostSystem; val, val.wrapping_add(1), val.wrapping_add(2), val.wrapping_add(3)].map_err(Error::other)?
                } else {
                    let mut v =
                        Buffer::try_with_capacity_in(4, HostSystem).map_err(Error::other)?;
                    for item in [
                        val,
                        val.wrapping_add(1),
                        val.wrapping_add(2),
                        val.wrapping_add(3),
                    ] {
                        v.try_push_reserved(item).expect("space");
                    }
                    v
                };
                Ok(black_box(v.as_slice())
                    .iter()
                    .copied()
                    .fold(0, u64::wrapping_add))
            }
            Case::Repeat => {
                let v = if ADAPT {
                    try_vec![in HostSystem; val; n].map_err(Error::other)?
                } else {
                    let mut v =
                        Buffer::try_with_capacity_in(n, HostSystem).map_err(Error::other)?;
                    for _ in 0..n {
                        v.try_push_reserved(val).expect("space");
                    }
                    v
                };
                Ok(black_box(v.as_slice())
                    .iter()
                    .copied()
                    .fold(0, u64::wrapping_add))
            }
            Case::Text => {
                let s = if ADAPT {
                    try_format!(in HostSystem; "key={val:x}/{n}").map_err(Error::other)?
                } else {
                    let mut s = Text::new_in(HostSystem);
                    s.try_write_fmt(format_args!("key={val:x}/{n}"))
                        .map_err(Error::other)?;
                    s
                };
                Ok(black_box(s.as_str()).bytes().map(u64::from).sum())
            }
            Case::TreeRead => {
                let pairs = black_box(self.pairs.as_slice()).iter().copied();
                let m = if ADAPT {
                    BTreeMapDeserializeSeed::<u32, u32, _, BPlus>::new(HostSystem)
                        .deserialize(MapDeserializer::<_, DecodeError>::new(pairs))
                        .map_err(Error::other)?
                } else {
                    let mut m = Ordered::new_in(HostSystem);
                    for (k, v) in pairs {
                        m.try_insert(k, v).expect("fixture");
                    }
                    m
                };
                Ok(
                    black_box(&m).len() as u64
                        ^ u64::from(*m.get(&self.pairs[0].0).expect("first")),
                )
            }
            Case::HashRead => {
                let pairs = black_box(self.pairs.as_slice()).iter().copied();
                let m = if ADAPT {
                    HashMapDeserializeSeed::<u32, u32, _, _, Swiss>::with_hasher_in(
                        Builder::default(),
                        HostSystem,
                    )
                    .deserialize(MapDeserializer::<_, DecodeError>::new(pairs))
                    .map_err(Error::other)?
                } else {
                    let mut m = Hashed::with_hasher_in(Builder::default(), HostSystem);
                    for (k, v) in pairs {
                        m.try_insert(k, v).expect("fixture");
                    }
                    m
                };
                Ok(
                    black_box(&m).len() as u64
                        ^ u64::from(*m.get(&self.pairs[0].0).expect("first")),
                )
            }
            Case::TreeWrite => encode::<_, ADAPT>(&self.tree, self.tree.iter()),
            Case::HashWrite => encode::<_, ADAPT>(&self.hash, self.hash.iter()),
        }
    }

    fn measure<const ADAPT: bool>(
        &self,
        case: Case,
        iterations: usize,
        units: u64,
    ) -> Result<Datum> {
        let mut digest = 0;
        for _ in 0..iterations {
            digest = black_box(self.one::<ADAPT>(case)?);
        }
        Ok(Datum {
            digest,
            units_per_iter: units,
        })
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Use scripts/bench.py run -p allocx --bench collection_adapters --variant stream --part adapters"
        );
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx,collection_adapters,stream,none");
        return Ok(());
    }
    if input.part != "adapters"
        || input.threads != 1
        || input.cpus.len() != 1
        || !input.params.is_empty()
        || input.items.is_some()
    {
        return Err(Error::other("use a single worker, no overrides"));
    }
    let n = match input.size.as_str() {
        "small" => 128,
        "smoke" => 16,
        _ => return Err(Error::other("use small or smoke")),
    };
    pin_current_worker(input.cpus[0])?;
    let mut out = Output::open(&config)?;
    for &seed in &input.seeds {
        let trace = Trace::new(n, seed);
        for case in [
            Case::List,
            Case::Repeat,
            Case::Text,
            Case::TreeRead,
            Case::TreeWrite,
            Case::HashRead,
            Case::HashWrite,
        ] {
            let units = match case {
                Case::List => 4,
                Case::Text => 1,
                _ => n as u64,
            };
            let expected = trace.measure::<false>(case, 1, units)?;
            let work = Workload {
                id: case.id(),
                lane: Stage::Timing,
                seed,
                items: units,
                unit: "logical-item-or-format",
                setup: "prebuilt inputs; full construction, visit and drop vs same-domain primitive path",
                allocator: "HostSystem; equal policy and builder",
                trace_digest: seed ^ units ^ (case as u64).rotate_left(11),
                expected,
                comparison: Comparison::Paired("same-domain-primitives"),
            };
            match input.stage {
                Stage::Plan => out.plan(&config, &work)?,
                Stage::Verify => out.check(&work, trace.measure::<true>(case, 1, units)?)?,
                Stage::Timing => out.execute(
                    &config,
                    &work,
                    |i| trace.measure::<false>(case, i, units),
                    |i| trace.measure::<true>(case, i, units),
                )?,
                _ => return Err(Error::other("not a timing lane")),
            }
        }
    }
    Ok(())
}
