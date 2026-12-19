//! Pinned aHash 0.8.12 portable profile, MIT (see LICENSE-ahash-MIT).
//! Source: upstream `fallback_hash.rs` and `operations.rs`.
//! Use the little-endian u64 folded-multiply profile on every Rust target.
use core::hash::{BuildHasher, Hasher};

const PI2: [u64; 4] = [
    0x4528_21e6_38d0_1377,
    0xbe54_66cf_34e9_0c6c,
    0xc0ac_29b7_c97c_50dd,
    0x3f84_d5b5_b547_0917,
];
const MULT: u64 = 6_364_136_223_846_793_005;

pub(super) struct Profile;

impl Profile {
    pub(super) const fn keys(seeds: [u64; 4]) -> [u64; 4] {
        [
            seeds[0] ^ PI2[0],
            seeds[1] ^ PI2[1],
            seeds[2] ^ PI2[2],
            seeds[3] ^ PI2[3],
        ]
    }

    pub(super) const fn pair(lo: u64, hi: u64) -> u128 {
        lo as u128 | ((hi as u128) << 64)
    }

    #[inline]
    pub(super) fn read<const N: usize>(input: &[u8]) -> [u8; N] {
        input[..N].try_into().expect("fixed-width prefix")
    }

    #[inline]
    pub(super) fn short(input: &[u8]) -> u128 {
        let n = input.len();
        match n {
            0 => 0,
            1 => Self::pair(u64::from(input[0]), u64::from(input[0])),
            2..=3 => Self::pair(
                u64::from(u16::from_le_bytes(Self::read(input))),
                u64::from(input[n - 1]),
            ),
            4..=8 => Self::pair(
                u64::from(u32::from_le_bytes(Self::read(input))),
                u64::from(u32::from_le_bytes(Self::read(&input[n - 4..]))),
            ),
            _ => Self::pair(
                u64::from_le_bytes(Self::read(input)),
                u64::from_le_bytes(Self::read(&input[n - 8..])),
            ),
        }
    }
}

#[inline]
fn fold(x: u64, y: u64) -> u64 {
    let product = u128::from(x) * u128::from(y);
    product as u64 ^ (product >> 64) as u64
}

/// Fixed software aHash builder for trusted table keys; does not query the CPU.
///
/// This pins the upstream little-endian folded-multiply profile. Other
/// upstream builds can use a different algorithm. The resulting hash is not
/// a credential, persisted file format, or cryptographic digest.
#[derive(Clone)]
pub struct AHashPortableBuild([u64; 4]);

impl AHashPortableBuild {
    /// Use four explicit seeds with the fixed portable algorithm.
    pub const fn with_seeds(seeds: [u64; 4]) -> Self {
        Self(Profile::keys(seeds))
    }
}

/// Portable streaming state. Created only by its corresponding builder.
#[derive(Clone)]
pub struct AHashPortable {
    buffer: u64,
    pad: u64,
    extra: [u64; 2],
}

impl BuildHasher for AHashPortableBuild {
    type Hasher = AHashPortable;

    #[inline]
    fn build_hasher(&self) -> AHashPortable {
        let [pad, buffer, lo, hi] = self.0;
        AHashPortable {
            buffer,
            pad,
            extra: [lo, hi],
        }
    }
}

impl Hasher for AHashPortable {
    #[inline]
    fn finish(&self) -> u64 {
        fold(self.buffer, self.pad).rotate_left((self.buffer & 63) as u32)
    }

    #[inline]
    fn write_u8(&mut self, x: u8) {
        self.write_u64(u64::from(x));
    }

    #[inline]
    fn write_u16(&mut self, x: u16) {
        self.write_u64(u64::from(x));
    }

    #[inline]
    fn write_u32(&mut self, x: u32) {
        self.write_u64(u64::from(x));
    }

    #[inline]
    fn write_usize(&mut self, x: usize) {
        self.write_u64(x as u64);
    }

    #[inline]
    fn write_u64(&mut self, x: u64) {
        self.buffer = fold(x ^ self.buffer, MULT);
    }

    #[inline]
    fn write_u128(&mut self, x: u128) {
        let lo = x as u64 ^ self.extra[0];
        let hi = (x >> 64) as u64 ^ self.extra[1];
        self.buffer = (self.buffer.wrapping_add(self.pad) ^ fold(lo, hi)).rotate_left(23);
    }

    #[inline]
    fn write(&mut self, input: &[u8]) {
        let n = input.len();
        self.buffer = self.buffer.wrapping_add(n as u64).wrapping_mul(MULT);
        if n <= 16 {
            self.write_u128(Profile::short(input));
        } else {
            self.write_u128(u128::from_le_bytes(Profile::read(&input[n - 16..])));
            // At a multiple of 16 the last word is already covered by the tail.
            for word in input[..n - 1].as_chunks::<16>().0 {
                self.write_u128(u128::from_le_bytes(*word));
            }
        }
    }
}
