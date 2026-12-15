use std::hash::{BuildHasher, Hasher};

#[derive(Clone, Copy, Default)]
pub(crate) struct Build(u64);

pub(crate) struct Mixer(u64);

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
    pub(crate) builder: Build,
    pub(crate) seed: u64,
    pub(crate) keys: Vec<u64>,
    pub(crate) hits: Vec<u64>,
    pub(crate) miss: Vec<u64>,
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
    type Hasher = Mixer;

    fn build_hasher(&self) -> Mixer {
        Mixer(self.0)
    }
}

impl Hasher for Mixer {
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
            builder: Build(Self::mix(seed)),
            seed,
            keys,
            hits,
            miss,
            fresh,
            signature,
        }
    }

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
