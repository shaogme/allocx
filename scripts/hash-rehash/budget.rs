//! Matched Swiss workload; built by budget.py against both revisions.
use allocx_hash::{HashMap, Swiss};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};
use std::{
    env,
    hash::{BuildHasherDefault, Hasher},
    hint::black_box,
    time::Instant,
};

#[cfg(feature = "meter")]
use {
    allocx_core::Rebuild,
    allocx_quota::{Book, BudgetLimits, Port},
};

const N: u64 = 3584;
const S: usize = 146432;
const M: usize = 19456;

#[derive(Default)]
struct Mixer(u64);

impl Hasher for Mixer {
    fn write_u64(&mut self, key: u64) {
        let mut x = key ^ 0x59ab229d7bfc4351;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        self.0 = x ^ (x >> 31);
    }

    fn write(&mut self, bytes: &[u8]) {
        self.write_u64(u64::from_ne_bytes(bytes.try_into().expect("u64")));
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type Seed = BuildHasherDefault<Mixer>;

struct Driver<'a> {
    model: &'a ModelAllocator,
    #[cfg(feature = "meter")]
    port: Port<'a, Rebuild, 1>,
}

impl Driver<'_> {
    #[inline(never)]
    fn once(&self) -> u64 {
        #[cfg(not(feature = "meter"))]
        let mut table =
            HashMap::<u64, u64, _, _, Swiss>::with_hasher_in(Seed::default(), self.model);
        #[cfg(feature = "meter")]
        let mut table = HashMap::<u64, u64, _, _, Swiss, _>::with_budget_in(
            Seed::default(),
            self.model,
            &self.port,
        );
        table.try_reserve(N as usize).expect("old allocation");
        for key in 0..N {
            table.try_insert(key, !key).expect("fill");
        }
        assert_eq!(table.capacity(), N as usize);
        let start = Instant::now();
        black_box(table.try_insert(N, !N).expect("automatic growth"));
        let step_ns = start.elapsed().as_nanos() as u64;
        assert_eq!(table.capacity(), 2 * N as usize);
        assert_eq!(table.len(), (N + 1) as usize);
        assert_eq!(table.get(&N), Some(&!N));
        black_box(&table);
        drop(table);
        step_ns
    }
}

fn p(distribution: &[u64], percentile: usize) -> u64 {
    distribution[(distribution.len() * percentile).div_ceil(100) - 1]
}

fn main() {
    let n: usize = env::args()
        .nth(1)
        .expect("repeats")
        .parse()
        .expect("integer");
    let inner = ModelAllocator::new(ModelConfig {
        region_bytes: 1 << 20,
        max_alignment: 4096,
        max_metadata_records: 8,
    })
    .expect("model");
    #[cfg(feature = "meter")]
    let book = Book::<1>::new(BudgetLimits::unlimited().with_transient(S).with_metadata(M));
    let driver = Driver {
        model: &inner,
        #[cfg(feature = "meter")]
        port: book.bind().expect("table budget"),
    };
    for _ in 0..32 {
        black_box(driver.once());
    }
    // Mean single-step time comes from summing the isolated growth windows.
    let mut step = 0;
    let batch = Instant::now();
    for _ in 0..n {
        step += driver.once();
    }
    let full = batch.elapsed().as_nanos() as u64;
    // Tail latency is sampled separately from the throughput batch.
    let mut steps = [0u64; 512];
    let mut totals = [0u64; 512];
    for (s, t) in steps.iter_mut().zip(totals.iter_mut()) {
        let start = Instant::now();
        *s = driver.once();
        *t = start.elapsed().as_nanos() as u64;
    }
    steps.sort_unstable();
    totals.sort_unstable();
    let stats = inner.inspect_stats();
    assert_eq!(stats.live_blocks(), Some(0));
    assert_eq!(stats.peak_live_bytes(), Some(69_632 + S));
    #[cfg(feature = "meter")]
    {
        let stats = book.snapshot();
        assert!(!stats.corrupt);
        assert_eq!(stats.transient.peak_charged, S);
        assert_eq!(stats.metadata.peak_charged, M);
        assert_eq!(stats.transient.charged, 0);
        assert_eq!(stats.metadata.charged, 0);
    }
    println!(
        "{n},{step},{full},{},{},{},{},{M}",
        p(&steps, 50),
        p(&steps, 99),
        p(&totals, 50),
        p(&totals, 99)
    );
}
