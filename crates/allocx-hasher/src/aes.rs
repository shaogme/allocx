//! Pinned aHash 0.8.12 AES-XMM profile, MIT (see LICENSE-ahash-MIT).
//! Source: upstream `aes_hash.rs` and `operations.rs`.
//! The byte reversal is fixed to the upstream x86_64 AES-without-SSSE3
//! profile, even with globally enabled SSSE3. It is part of this algorithm.
use core::{
    arch::x86_64::{__m128i, _mm_aesdec_si128, _mm_aesenc_si128},
    hash::{BuildHasher, Hasher},
    mem::transmute,
};

use allocx_simd::{Capabilities, KernelClass};

use crate::ah::Profile;

/// Fixed AES-XMM aHash builder for trusted table keys, distinct from the
/// portable algorithm and aHash builds that use the SSSE3 shuffle profile.
/// A builder and all its clones keep their algorithm for their lifetime.
#[derive(Clone)]
pub struct AHashAesBuild {
    first: u128,
    second: u128,
}

impl AHashAesBuild {
    /// Bind to the fixed AES-XMM profile if the sealed snapshot permits it.
    /// Otherwise returns `None`, without probing or executing any AES leaf.
    /// Callers that need a fallback must choose it before populating a table.
    pub fn try_bind(seeds: [u64; 4], caps: Capabilities) -> Option<Self> {
        if !caps.supports(KernelClass::AesXmm) {
            return None;
        }
        let [a, b, c, d] = Profile::keys(seeds);
        Some(Self {
            first: Profile::pair(a, b),
            second: Profile::pair(c, d),
        })
    }
}

/// Streaming state carrying its originating builder's sealed AES eligibility.
/// It has no public constructor, no algorithm switching, and no probe on write.
#[derive(Clone)]
pub struct AHashAes {
    enc: u128,
    sum: u128,
    key: u128,
}

impl BuildHasher for AHashAesBuild {
    type Hasher = AHashAes;

    #[inline]
    fn build_hasher(&self) -> AHashAes {
        AHashAes {
            enc: self.first,
            sum: self.second,
            key: self.first ^ self.second,
        }
    }
}

#[inline]
#[target_feature(enable = "aes,sse2")]
fn enc(a: u128, b: u128) -> u128 {
    // SAFETY: same-size fully initialized integer lanes, whose bit patterns
    // are all valid in both representations. This leaf has AES and SSE2.
    unsafe {
        transmute::<__m128i, u128>(_mm_aesenc_si128(
            transmute::<u128, __m128i>(a),
            transmute::<u128, __m128i>(b),
        ))
    }
}

#[inline]
#[target_feature(enable = "aes,sse2")]
fn dec(a: u128, b: u128) -> u128 {
    // SAFETY: as in enc, the integer-vector casts preserve all 128 bits.
    unsafe {
        transmute::<__m128i, u128>(_mm_aesdec_si128(
            transmute::<u128, __m128i>(a),
            transmute::<u128, __m128i>(b),
        ))
    }
}

#[inline]
fn add_lanes(a: u128, b: u128) -> u128 {
    Profile::pair(
        (a as u64).wrapping_add(b as u64),
        ((a >> 64) as u64).wrapping_add((b >> 64) as u64),
    )
}

#[inline]
fn mix(a: u128, b: u128) -> u128 {
    add_lanes(a.swap_bytes(), b)
}

impl AHashAes {
    #[inline]
    #[target_feature(enable = "aes,sse2")]
    fn absorb(&mut self, w: u128) {
        self.enc = dec(self.enc, w);
        self.sum = mix(self.sum, w);
    }

    #[target_feature(enable = "aes,sse2")]
    fn bytes(&mut self, input: &[u8]) {
        let n = input.len();
        self.enc = add_lanes(self.enc, n as u128);
        if n <= 16 {
            self.absorb(Profile::short(input));
        } else if n <= 32 {
            self.absorb(u128::from_le_bytes(Profile::read(input)));
            self.absorb(u128::from_le_bytes(Profile::read(&input[n - 16..])));
        } else if n <= 64 {
            for at in [0, 16, n - 32, n - 16] {
                self.absorb(u128::from_le_bytes(Profile::read(&input[at..])));
            }
        } else {
            self.long_bytes(input);
        }
    }

    #[target_feature(enable = "aes,sse2")]
    fn long_bytes(&mut self, input: &[u8]) {
        let tail = &input[input.len() - 64..];
        let [a, b, c, d] =
            [0, 16, 32, 48].map(|at| u128::from_le_bytes(Profile::read(&tail[at..])));
        let mut state = [
            enc(self.key, a),
            dec(self.key, b),
            enc(self.key, c),
            dec(self.key, d),
        ];
        let mut sums = [
            mix(add_lanes(self.key, a), c),
            mix(add_lanes(!self.key, b), d),
        ];
        // Use the final 64 bytes as tail. At an exact multiple of 64 the
        // tail is not fed to the loop a second time.
        for block in input[..input.len() - 1].as_chunks::<64>().0 {
            for (j, (st, word)) in state.iter_mut().zip(block.as_chunks::<16>().0).enumerate() {
                let w = u128::from_le_bytes(*word);
                *st = dec(*st, w);
                sums[j % 2] = mix(sums[j % 2], w);
            }
        }
        for w in state.into_iter().chain(sums) {
            self.absorb(w);
        }
    }

    #[target_feature(enable = "aes,sse2")]
    fn digest(&self) -> u64 {
        let both = enc(self.sum, self.enc);
        dec(dec(both, self.key), both) as u64
    }
}

impl Hasher for AHashAes {
    #[inline]
    fn finish(&self) -> u64 {
        // SAFETY: Only a completed AesXmm binding creates this state. A clone
        // inherits that proof; wider vector state or SSSE3 is not required.
        unsafe { self.digest() }
    }

    #[inline]
    fn write_u8(&mut self, x: u8) {
        self.write_u128(u128::from(x));
    }

    #[inline]
    fn write_u16(&mut self, x: u16) {
        self.write_u128(u128::from(x));
    }

    #[inline]
    fn write_u32(&mut self, x: u32) {
        self.write_u128(u128::from(x));
    }

    #[inline]
    fn write_u64(&mut self, x: u64) {
        self.write_u128(u128::from(x));
    }

    #[inline]
    fn write_usize(&mut self, x: usize) {
        self.write_u128(x as u128);
    }

    #[inline]
    fn write_u128(&mut self, x: u128) {
        // SAFETY: The originating builder checked this state against AesXmm.
        unsafe { self.absorb(x) }
    }

    #[inline]
    fn write(&mut self, input: &[u8]) {
        // SAFETY: Same captured eligibility as write_u128.
        unsafe { self.bytes(input) }
    }
}
