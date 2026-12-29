//! Portable seeded XXH3-64, ported from xxHash v0.8.3 (BSD-2-Clause).

const P1: u64 = 0x9e37_79b1_85eb_ca87;
const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;
const P3: u64 = 0x1656_67b1_9e37_79f9;
const P32: u64 = 0x9e37_79b1;
const INITIAL: [u64; 8] = [
    0xc2b2_ae3d,
    P1,
    P2,
    P3,
    0x85eb_ca77_c2b2_ae63,
    0x85eb_ca77,
    0x27d4_eb2f_1656_67c5,
    P32,
];

#[repr(align(64))]
pub(super) struct Secret([u8; 192]);

const DEFAULT_SECRET: Secret = Secret([
    0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad, 0x1c,
    0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90, 0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3, 0x67, 0x1f,
    0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d, 0xcc, 0xff, 0x72, 0x21,
    0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6, 0x81, 0x3a, 0x26, 0x4c,
    0x3c, 0x28, 0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65, 0x8b, 0x1b, 0x53, 0x2e, 0xa3,
    0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e, 0x38, 0x19, 0xef, 0x46, 0xa9, 0xde, 0xac, 0xd8,
    0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9, 0xdc, 0xbb, 0xc7, 0xc7, 0x0b, 0x4f, 0x1d,
    0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31, 0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73, 0x64,
    0xea, 0xc5, 0xac, 0x83, 0x34, 0xd3, 0xeb, 0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63, 0xeb,
    0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0, 0xda, 0x49, 0xd3, 0x16, 0x55, 0x26, 0x29, 0xd4, 0x68, 0x9e,
    0x2b, 0x16, 0xbe, 0x58, 0x7d, 0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31, 0xce,
    0x45, 0xcb, 0x3a, 0x8f, 0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40, 0x7e,
]);

impl Secret {
    pub(super) const fn embedded() -> &'static Self {
        &DEFAULT_SECRET
    }

    pub(super) fn derive(seed: u64) -> Self {
        let mut bytes = Self::embedded().0;
        for pair in bytes.as_chunks_mut::<16>().0 {
            let (lo, hi) = pair.split_at_mut(8);
            let a = u64::from_le_bytes((&*lo).try_into().expect("eight bytes"));
            let b = u64::from_le_bytes((&*hi).try_into().expect("eight bytes"));
            lo.copy_from_slice(&a.wrapping_add(seed).to_le_bytes());
            hi.copy_from_slice(&b.wrapping_sub(seed).to_le_bytes());
        }
        Self(bytes)
    }

    fn stripe(&self, at: usize) -> &[u8; 64] {
        self.0[at..at + 64].try_into().expect("64-byte stripe")
    }
}

fn u32_at(input: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(input[at..at + 4].try_into().expect("four bytes"))
}

fn u64_at(input: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(input[at..at + 8].try_into().expect("eight bytes"))
}

fn fold(a: u64, b: u64) -> u64 {
    let prod = u128::from(a) * u128::from(b);
    prod as u64 ^ (prod >> 64) as u64
}

fn avalanche(x: u64) -> u64 {
    let x = (x ^ (x >> 37)).wrapping_mul(0x1656_6791_9e37_79f9);
    x ^ (x >> 32)
}

fn avalanche64(x: u64) -> u64 {
    let x = (x ^ (x >> 33)).wrapping_mul(P2);
    let x = (x ^ (x >> 29)).wrapping_mul(P3);
    x ^ (x >> 32)
}

fn mix(input: &[u8], at: usize, key_off: usize, seed: u64) -> u64 {
    let key = &Secret::embedded().0;
    fold(
        u64_at(input, at) ^ u64_at(key, key_off).wrapping_add(seed),
        u64_at(input, at + 8) ^ u64_at(key, key_off + 8).wrapping_sub(seed),
    )
}

pub(super) struct Codec;

impl Codec {
    pub(super) const fn p32() -> u64 {
        P32
    }

    pub(super) const fn initial() -> [u64; 8] {
        INITIAL
    }

    pub(super) fn short(input: &[u8], seed: u64) -> u64 {
        let n = input.len();
        let key = &Secret::embedded().0;
        let pair = |off: usize| u64_at(key, off) ^ u64_at(key, off + 8);
        match n {
            0 => avalanche64(seed ^ pair(56)),
            1..=3 => {
                let w = u32::from_be_bytes([input[n / 2], input[0], n as u8, input[n - 1]]);
                avalanche64(
                    u64::from(w) ^ u64::from(u32_at(key, 0) ^ u32_at(key, 4)).wrapping_add(seed),
                )
            }
            4..=8 => {
                const R: u64 = 0x9fb2_1c65_1e98_df25;
                let extended = seed ^ (u64::from((seed as u32).swap_bytes()) << 32);
                let words = (u64::from(u32_at(input, 0)) << 32) | u64::from(u32_at(input, n - 4));
                let x = words ^ pair(8).wrapping_sub(extended);
                let x = (x ^ x.rotate_left(49) ^ x.rotate_left(24)).wrapping_mul(R);
                let x = (x ^ (x >> 35).wrapping_add(n as u64)).wrapping_mul(R);
                x ^ (x >> 28)
            }
            9..=16 => {
                let a = u64_at(input, 0) ^ pair(24).wrapping_add(seed);
                let b = u64_at(input, n - 8) ^ pair(40).wrapping_sub(seed);
                avalanche(
                    (n as u64)
                        .wrapping_add(a.swap_bytes())
                        .wrapping_add(b)
                        .wrapping_add(fold(a, b)),
                )
            }
            17..=128 => {
                let mut acc = (n as u64).wrapping_mul(P1);
                for i in 0..=(n - 1) / 32 {
                    acc = acc
                        .wrapping_add(mix(input, i * 16, i * 32, seed))
                        .wrapping_add(mix(input, n - (i + 1) * 16, i * 32 + 16, seed));
                }
                avalanche(acc)
            }
            _ => {
                debug_assert!(n <= 240);
                let mut acc = (n as u64).wrapping_mul(P1);
                for i in 0..8 {
                    acc = acc.wrapping_add(mix(input, i * 16, i * 16, seed));
                }
                acc = avalanche(acc);
                for i in 8..n / 16 {
                    acc = acc.wrapping_add(mix(input, i * 16, (i - 8) * 16 + 3, seed));
                }
                avalanche(acc.wrapping_add(mix(input, n - 16, 119, seed)))
            }
        }
    }

    /// Feed full blocks, the final partial block, and one rotated-secret last
    /// stripe. Keep a byte out of the full-block partition as required by XXH3.
    #[inline(always)]
    pub(super) fn traverse<S>(
        input: &[u8],
        key: &Secret,
        acc: &mut S,
        mut stripe: impl FnMut(&mut S, &[u8; 64], &[u8; 64]),
        mut scramble: impl FnMut(&mut S, &[u8; 64]),
    ) {
        let n = input.len();
        debug_assert!(n > 240);
        let (blocks, tail) = input[..n - 1].as_chunks::<1024>();
        for block in blocks {
            for (i, b) in block.as_chunks::<64>().0.iter().enumerate() {
                stripe(acc, b, key.stripe(i * 8));
            }
            scramble(acc, key.stripe(128));
        }
        for (i, b) in tail.as_chunks::<64>().0.iter().enumerate() {
            stripe(acc, b, key.stripe(i * 8));
        }
        stripe(
            acc,
            input[n - 64..].try_into().expect("final stripe"),
            key.stripe(121),
        );
    }

    pub(super) fn merge(acc: &[u64; 8], len: usize, key: &Secret) -> u64 {
        let mut hash = (len as u64).wrapping_mul(P1);
        for (i, pair) in acc.as_chunks::<2>().0.iter().enumerate() {
            hash = hash.wrapping_add(fold(
                pair[0] ^ u64_at(&key.0, 11 + 16 * i),
                pair[1] ^ u64_at(&key.0, 19 + 16 * i),
            ));
        }
        avalanche(hash)
    }

    pub(super) fn long(input: &[u8], key: &Secret) -> u64 {
        let mut acc = Self::initial();
        Self::traverse(
            input,
            key,
            &mut acc,
            |acc, b, s| {
                for i in 0..8 {
                    let x = u64_at(b, i * 8);
                    let mixed = x ^ u64_at(s, i * 8);
                    acc[i ^ 1] = acc[i ^ 1].wrapping_add(x);
                    acc[i] = acc[i].wrapping_add(u64::from(mixed as u32) * (mixed >> 32));
                }
            },
            |acc, s| {
                for (i, word) in acc.iter_mut().enumerate() {
                    *word = (*word ^ (*word >> 47) ^ u64_at(s, i * 8)).wrapping_mul(Self::p32());
                }
            },
        );
        Self::merge(&acc, input.len(), key)
    }
}
