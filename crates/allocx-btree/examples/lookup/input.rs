use std::{
    alloc::{alloc, dealloc},
    cell::Cell,
    ptr::NonNull,
};

use allocx_btree::{BTreeMap, Classic};
use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release};

const BATCH: usize = 4_096;

#[derive(Default)]
pub struct Heap(Cell<usize>);

pub struct Rng(u64);

pub type Map = BTreeMap<u32, u32, Heap, Classic>;
pub type Queries = Vec<(String, Vec<u32>)>;

impl Heap {
    pub fn live_bytes(&self) -> usize {
        self.0.get()
    }
}

// SAFETY: the non-empty request is forwarded to the process allocator,
// with no headers or transformations to size, alignment or pointer.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        // SAFETY: an AllocRequest contains a valid, non-zero layout.
        let addr =
            NonNull::new(unsafe { alloc(*request.layout()) }).ok_or(AllocError::exhausted())?;
        self.0.set(self.0.get() + request.layout().size());
        // SAFETY: This allocator grants only the fresh allocation's exact layout.
        Ok(unsafe { LiveBlock::issue(addr, goal, request.layout().size()) })
    }
}

// SAFETY: use precisely the same global allocator and the original layout.
unsafe impl Release for Heap {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        // SAFETY: caller hands back a live, unique block with the exact request.
        unsafe { dealloc(block.pointer().as_ptr(), *request.layout()) };
        self.0.set(self.0.get() - request.layout().size());
    }
}

impl Rng {
    pub const fn batch() -> usize {
        BATCH
    }

    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self, limit: usize) -> usize {
        if self.0 == 0 {
            self.0 = 0x9e37_79b9_7f4a_7c15;
        }
        // Rejection keeps each bucket equiprobable even at non-power-of-two sizes.
        let ceiling = u64::MAX - u64::MAX % limit as u64;
        loop {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            if self.0 <= ceiling {
                return ((self.0 - 1) % limit as u64) as usize;
            }
        }
    }

    pub fn shuffle(&mut self, keys: &mut [u32]) {
        for i in (1..keys.len()).rev() {
            keys.swap(i, self.next(i + 1));
        }
    }

    pub fn queries(n: usize, seed: u64) -> Queries {
        let mut rng = Rng(seed);
        let grid = (0..BATCH).map(|i| (i * n / BATCH * 2) as u32).collect();
        let layout = (0..BATCH)
            .map(|i| (i * (n - 1) / (BATCH - 1) * 2) as u32)
            .collect();
        let mut spread = (0..BATCH)
            .map(|i| {
                let start = i * n / BATCH;
                let end = (i + 1) * n / BATCH;
                (2 * (start + rng.next(end - start))) as u32
            })
            .collect::<Vec<_>>();
        let mut sets = vec![
            ("grid".into(), grid),
            ("layout".into(), layout),
            ("stratified".into(), spread.clone()),
        ];
        rng.shuffle(&mut spread);
        sets.push(("shuffled".into(), spread));
        let mut random: Vec<_> = (0..n as u32).map(|k| 2 * k).collect();
        rng.shuffle(&mut random);
        random.truncate(BATCH);
        sets.push(("miss".into(), random.iter().map(|k| k + 1).collect()));
        sets.push(("random".into(), random));
        let hot = (0..BATCH).map(|_| (2 * rng.next(64)) as u32).collect();
        sets.push(("hot".into(), hot));
        sets
    }
}

#[test]
fn strata_cover_each_rank_interval_and_shuffle_preserves_the_sample() {
    for n in [32_768, 33_911] {
        for seed in [0, 1, u64::MAX] {
            let data = Rng::queries(n, seed);
            let group = |label: &str| &data.iter().find(|(s, _)| s == label).unwrap().1;
            let sample = group("stratified");
            assert_eq!(sample.len(), BATCH);
            for (i, &key) in sample.iter().enumerate() {
                assert_eq!(key % 2, 0);
                assert!((i * n / BATCH..(i + 1) * n / BATCH).contains(&(key as usize / 2)));
            }
            let mut shuffled = group("shuffled").clone();
            assert_ne!(&shuffled, sample);
            shuffled.sort_unstable();
            assert_eq!(&shuffled, sample);
            assert!(
                group("random")
                    .iter()
                    .zip(group("miss"))
                    .all(|(k, gap)| *gap == k + 1)
            );
        }
    }
}
