#[cfg(not(feature = "diagnostics"))]
pub(crate) use allocx_bench::HostSystem as Heap;

use allocx_hash::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};

#[cfg(feature = "diagnostics")]
use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release};
#[cfg(feature = "diagnostics")]
use std::{
    alloc::{alloc, dealloc},
    ptr::NonNull,
};

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained as BackendImpl;

#[cfg(not(feature = "tpht-chained"))]
use allocx_hash::Swiss as BackendImpl;

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, Default)]
pub(crate) struct Heap;

// SAFETY: AllocRequest always has a non-zero layout. Both sides reach
// the same process allocator; no adjacent header or hidden size class.
#[cfg(feature = "diagnostics")]
unsafe impl Allocate for Heap {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        // SAFETY: Checked non-zero layout, null is returned as exhaustion.
        let pointer =
            NonNull::new(unsafe { alloc(*request.layout()) }).ok_or_else(AllocError::exhausted)?;
        // SAFETY: This allocator grants only the fresh allocation's exact layout.
        Ok(unsafe { LiveBlock::issue(pointer, goal, request.layout().size()) })
    }
}

// SAFETY: The table returns ownership once, with its original exact request.
#[cfg(feature = "diagnostics")]
unsafe impl Release for Heap {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        // SAFETY: Forward that unchanged layout to the same global domain.
        unsafe { dealloc(block.pointer().as_ptr(), *request.layout()) }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Build(u64);

pub(crate) type XMap<K = u64, V = u64, S = Build> = HashMap<K, V, Heap, S, BackendImpl>;
pub(crate) type XSet<K = u64, S = Build> = HashSet<K, Heap, S, BackendImpl>;

#[cfg(not(feature = "panic-api"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Case {
    Hit,
    Miss,
    Churn,
    Scan,
    Repeat,
    Reserve,
    Grow,
}

pub(crate) struct Trace {
    #[cfg(not(feature = "panic-api"))]
    pub(crate) builder: Build,
    pub(crate) seed: u64,
    pub(crate) keys: Vec<u64>,
    #[cfg(not(feature = "panic-api"))]
    pub(crate) hits: Vec<u64>,
    #[cfg(not(feature = "panic-api"))]
    pub(crate) miss: Vec<u64>,
    #[cfg(not(feature = "panic-api"))]
    pub(crate) fresh: Vec<u64>,
    pub(crate) signature: u64,
}

pub(crate) struct Generator;

impl From<u64> for Build {
    fn from(seed: u64) -> Self {
        Self(seed)
    }
}

impl BuildHasher for Build {
    type Hasher = Build;

    fn build_hasher(&self) -> Build {
        Build(self.0)
    }
}

impl Hasher for Build {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, k: u64) {
        self.0 = Generator::mix(k ^ self.0)
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

impl Generator {
    // Benchmark-only fixed permutation. Not a keyed defense for untrusted inputs.
    pub(crate) fn mix(mut x: u64) -> u64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    #[cfg(not(feature = "panic-api"))]
    pub(crate) fn value(k: u64) -> u64 {
        k.rotate_left(17)
    }

    pub(crate) fn make(n: usize, seed: u64) -> Trace {
        // Three disjoint intervals under a bijection give an exact oracle for
        // every edit without consulting a second hash table.
        let seq = |d: usize| {
            (d * n..(d + 1) * n)
                .map(|i| Self::mix(i as u64 ^ seed))
                .collect::<Vec<_>>()
        };
        let keys = seq(0);
        let mut hits = keys.clone();
        for i in (1..n).rev() {
            hits.swap(
                i,
                Self::mix((i as u64) ^ Self::mix(seed)) as usize % (i + 1),
            );
        }
        let miss = seq(1);
        let fresh = seq(2);
        let signature = keys
            .iter()
            .chain(&hits)
            .chain(&miss)
            .chain(&fresh)
            .fold(Self::mix(seed), |acc, &k| Self::mix(acc ^ k));
        Trace {
            #[cfg(not(feature = "panic-api"))]
            builder: Build(Self::mix(seed)),
            seed,
            keys,
            #[cfg(not(feature = "panic-api"))]
            hits,
            #[cfg(not(feature = "panic-api"))]
            miss,
            #[cfg(not(feature = "panic-api"))]
            fresh,
            signature,
        }
    }

    #[cfg(not(feature = "panic-api"))]
    pub(crate) fn cases(scale: usize) -> &'static [Case] {
        if scale == 875 {
            &[
                Case::Hit,
                Case::Miss,
                Case::Churn,
                Case::Scan,
                Case::Repeat,
                Case::Reserve,
                Case::Grow,
            ]
        } else {
            &[Case::Hit, Case::Miss, Case::Churn]
        }
    }
}
