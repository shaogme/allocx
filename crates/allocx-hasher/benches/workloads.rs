use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_hash::HashMap;
use allocx_hasher::{FoldBuild, Sip13Build, Xxh3Bytes};
use foldhash::fast::FixedState;
use std::{
    collections::HashMap as StdMap,
    hash::BuildHasher,
    hint::black_box,
    io::{Error, Result},
};

#[cfg(all(feature = "simd", target_pointer_width = "64"))]
use allocx_hasher::{Fx2Backend, Fx2Batch, Fx2Build};

#[cfg(feature = "simd")]
use {allocx_hasher::Xxh3Backend, allocx_simd::Capabilities};

pub(super) struct Track<'a> {
    cfg: &'a BenchConfig,
    out: &'a mut Output,
    seed: u64,
}

impl Track<'_> {
    fn pair(
        &mut self,
        identity: (&str, &'static str),
        unit: (&str, usize),
        mut a: impl FnMut() -> u64,
        mut x: impl FnMut() -> u64,
    ) -> Result<()> {
        let datum = |digest| Datum {
            units_per_iter: unit.1 as u64,
            digest,
        };
        let work = Workload {
            id: identity.0,
            lane: Stage::Timing,
            seed: self.seed,
            items: unit.1 as u64,
            unit: unit.0,
            setup: "prebuilt inputs, builder and table outside measured trajectory",
            allocator: "no timed allocation",
            trace_digest: self.seed.wrapping_mul(13) ^ unit.1 as u64,
            expected: datum(a()),
            comparison: Comparison::Paired(identity.1),
        };
        match self.cfg.inputs().stage {
            Stage::Plan => self.out.plan(self.cfg, &work),
            Stage::Verify => self.out.check(&work, datum(x())),
            Stage::Timing => self.out.execute(
                self.cfg,
                &work,
                |n| Ok(datum(repeat(n, &mut a))),
                |n| Ok(datum(repeat(n, &mut x))),
            ),
            _ => Err(Error::other("unknown lane")),
        }
    }

    fn kernels(&mut self) -> Result<()> {
        let n = if self.cfg.inputs().size == "smoke" {
            32
        } else {
            512
        };
        let keys: Vec<_> = (0..n).map(|i| key(self.seed, i)).collect();
        let r = FixedState::with_seed(self.seed);
        let fold = FoldBuild::with_seed(self.seed);
        self.pair(
            ("fold.integer-independent", "upstream-foldhash"),
            ("keys", n),
            || independent(&r, &keys),
            || independent(&fold, &keys),
        )?;
        self.pair(
            ("fold.integer-chain", "upstream-foldhash"),
            ("keys", n),
            || dependent(&r, &keys),
            || dependent(&fold, &keys),
        )?;
        let pool: Vec<_> = (0..n)
            .map(|i| format!("{:024x}", key(self.seed, i)))
            .collect();
        for (size, name) in [(8, "fold.str8"), (16, "fold.str16"), (24, "fold.str24")] {
            self.pair(
                (name, "upstream-foldhash"),
                ("keys", n),
                || strings(&r, &pool, size),
                || strings(&fold, &pool, size),
            )?;
        }
        self.pair(
            ("fold.compound", "upstream-foldhash"),
            ("keys", n),
            || compound(&r, &pool),
            || compound(&fold, &pool),
        )?;
        let plain = Xxh3Bytes::new(self.seed);
        #[cfg(feature = "simd")]
        let candidate = {
            let caps = Capabilities::initialize_auto();
            let route = match self.cfg.inputs().params.get("bytes").map(String::as_str) {
                Some("portable") => Some(Xxh3Backend::Portable),
                Some("sse2") => Some(Xxh3Backend::Sse2),
                Some("avx2") => Some(Xxh3Backend::Avx2),
                Some("avx512f") => Some(Xxh3Backend::Avx512F),
                _ => None,
            };
            match route {
                Some(op) => Xxh3Bytes::bind_backend(self.seed, caps, op)
                    .ok_or_else(|| Error::other("requested XXH3 backend not qualified"))?,
                None => Xxh3Bytes::bind(self.seed, caps),
            }
        };

        #[cfg(not(feature = "simd"))]
        let candidate = Xxh3Bytes::new(self.seed);
        for (size, name) in [
            (256, "xxh.bytes-256"),
            (4096, "xxh.bytes-4096"),
            (65536, "xxh.bytes-65536"),
        ] {
            let data: Vec<_> = (0..size).map(|i| key(self.seed, i) as u8).collect();
            self.pair(
                (name, "portable-same-seed"),
                ("bytes", size),
                || plain.hash_bytes(black_box(&data)),
                || candidate.hash_bytes(black_box(&data)),
            )?;
        }

        #[cfg(all(feature = "simd", target_pointer_width = "64"))]
        self.batch()?;
        Ok(())
    }

    #[cfg(all(feature = "simd", target_pointer_width = "64"))]
    fn batch(&mut self) -> Result<()> {
        let b = Fx2Build::with_seed(self.seed);
        let caps = Capabilities::initialize_auto();
        let pick = match self.cfg.inputs().params.get("batch").map(String::as_str) {
            Some("scalar") => Some(Fx2Backend::Scalar),
            Some("avx2") => Some(Fx2Backend::Avx2),
            Some("avx512dq") => Some(Fx2Backend::Avx512FAndDq),
            _ => None,
        };
        let plan = if let Some(op) = pick {
            Fx2Batch::bind_backend(&b, caps, op, 0)
                .ok_or_else(|| Error::other("requested Fx2 backend not qualified"))?
        } else {
            Fx2Batch::bind_backend(&b, caps, Fx2Backend::Avx512FAndDq, 8)
                .or_else(|| {
                    Fx2Batch::bind_backend(&b, Capabilities::current(), Fx2Backend::Avx2, 4)
                })
                .unwrap_or_else(|| Fx2Batch::new(&b))
        };
        for (size, name) in [
            (1, "fx.batch1"),
            (4, "fx.batch4"),
            (8, "fx.batch8"),
            (16, "fx.batch16"),
            (32, "fx.batch32"),
            (256, "fx.batch256"),
        ] {
            let keys: Vec<_> = (0..size).map(|i| key(self.seed, i)).collect();
            let mut a = vec![0; size];
            let mut x = a.clone();
            self.pair(
                (name, "independent-fx2"),
                ("keys", size),
                || {
                    for (out, q) in a.iter_mut().zip(black_box(&keys)) {
                        *out = b.hash_one(q);
                    }
                    black_box(&a)[size - 1]
                },
                || {
                    plan.hash_u64s(black_box(&keys), &mut x)
                        .expect("equal batch output and input length");
                    black_box(&x)[size - 1]
                },
            )?;
        }
        Ok(())
    }

    fn tables(&mut self) -> Result<()> {
        let n = if self.cfg.inputs().size == "smoke" {
            128
        } else {
            3580
        };
        let b = FoldBuild::with_seed(self.seed);
        let k = self.seed.to_le_bytes();
        let mut seed = [0u8; 16];
        seed[..8].copy_from_slice(&k);
        seed[8..].copy_from_slice(&k);
        let s = Sip13Build::with_key(seed);
        let mut std = StdMap::with_hasher(b.clone());
        let mut map: HashMap<_, _, _, _> = HashMap::with_hasher_in(b, HostSystem);
        let mut sip: HashMap<_, _, _, _> = HashMap::with_hasher_in(s, HostSystem);
        for i in 0..n {
            let q = key(self.seed, i);
            std.insert(q, i);
            map.try_insert(q, i)
                .map_err(|_| Error::other("table setup allocation rejected"))?;
            sip.try_insert(q, i)
                .map_err(|_| Error::other("table setup allocation rejected"))?;
        }
        for (offset, (vs_std, vs_sip)) in [
            (0, ("table.fold-std-hit", "table.fold-sip-hit")),
            (n, ("table.fold-std-miss", "table.fold-sip-miss")),
        ] {
            let mut keys: Vec<_> = (offset..n + offset).map(|i| key(self.seed, i)).collect();
            keys.rotate_left(n / 3);
            self.pair(
                (vs_std, "std-same-fold"),
                ("queries", n),
                || scan(&keys, |k| std.get(k).copied()),
                || scan(&keys, |k| map.get(k).copied()),
            )?;
            self.pair(
                (vs_sip, "same-swiss-sip13"),
                ("queries", n),
                || scan(&keys, |k| sip.get(k).copied()),
                || scan(&keys, |k| map.get(k).copied()),
            )?;
        }
        Ok(())
    }
}

fn repeat(n: usize, f: &mut impl FnMut() -> u64) -> u64 {
    let mut last = 0;
    for _ in 0..n {
        last = black_box(f())
    }
    last
}

fn key(seed: u64, i: usize) -> u64 {
    (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ seed
}

fn independent<B: BuildHasher>(b: &B, keys: &[u64]) -> u64 {
    black_box(keys)
        .iter()
        .fold(0u64, |s, k| s.wrapping_add(b.hash_one(k)))
}

fn dependent<B: BuildHasher>(b: &B, keys: &[u64]) -> u64 {
    black_box(keys).iter().fold(0u64, |s, k| b.hash_one(s ^ k))
}

fn strings<B: BuildHasher>(b: &B, p: &[String], n: usize) -> u64 {
    black_box(p).iter().fold(0, |x, s| x ^ b.hash_one(&s[..n]))
}

fn compound<B: BuildHasher>(b: &B, p: &[String]) -> u64 {
    black_box(p)
        .iter()
        .enumerate()
        .fold(0, |x, (i, s)| x ^ b.hash_one((i, &s[..16])))
}

fn scan(keys: &[u64], mut get: impl FnMut(&u64) -> Option<usize>) -> u64 {
    black_box(keys).iter().fold(0u64, |s, k| {
        s.wrapping_add(black_box(get(k)).map_or(0, |i| 1 + i as u64))
    })
}

impl<'a> Track<'a> {
    pub(super) fn run(cfg: &'a BenchConfig, out: &'a mut Output, seed: u64) -> Result<()> {
        let mut trace = Self { cfg, out, seed };
        match cfg.inputs().part.as_str() {
            "kernels" => trace.kernels(),
            "tables" => trace.tables(),
            _ => Err(Error::other("unknown part")),
        }
    }
}
