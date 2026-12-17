use core::{
    mem::forget,
    sync::atomic::{AtomicU8, Ordering},
};

use crate::engine::{InitError, Profile};

const COLD: u8 = 0;
const PROBING: u8 = 1;
const FAILED: u8 = 2;
const SSE: u8 = 3;
const AVX: u8 = 4;
const F: u8 = 5;
const BW: u8 = 6;

pub(crate) struct Cache(AtomicU8);

struct Pending<'a>(&'a AtomicU8);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.store(FAILED, Ordering::Release);
    }
}

impl Cache {
    pub(crate) const fn new() -> Self {
        Self(AtomicU8::new(COLD))
    }

    // Copy the one byte a child would inherit. Never publish synthetic
    // profiles to the process cache or convert them to executable handles.
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Self {
        Self(AtomicU8::new(self.0.load(Ordering::Acquire)))
    }

    fn decode(id: u8) -> Result<Profile, InitError> {
        match id {
            SSE => Ok(Profile::Sse2),
            AVX => Ok(Profile::Avx2),
            F => Ok(Profile::Avx512F),
            BW => Ok(Profile::Avx512Bw),
            PROBING => Err(InitError::Busy),
            _ => Err(InitError::Failed),
        }
    }

    pub(crate) fn ready(&self) -> Option<Profile> {
        Self::decode(self.0.load(Ordering::Acquire)).ok()
    }

    pub(crate) fn publish(
        &self,
        detect: impl FnOnce() -> Result<Profile, InitError>,
    ) -> Result<Profile, InitError> {
        if let Err(id) = self
            .0
            .compare_exchange(COLD, PROBING, Ordering::AcqRel, Ordering::Acquire)
        {
            return Self::decode(id);
        }
        let pending = Pending(&self.0);
        let backend = detect()?;
        let id = match backend {
            Profile::Sse2 => SSE,
            Profile::Avx2 => AVX,
            Profile::Avx512F => F,
            Profile::Avx512Bw => BW,
            _ => return Err(InitError::Failed),
        };
        forget(pending);
        self.0.store(id, Ordering::Release);
        Ok(backend)
    }

    /// Extract CPUID leaf data lazily. Never evaluate XGETBV for a CPU/OS
    /// that has not explicitly enabled the corresponding instruction.
    pub(crate) fn classify(
        max_leaf: u32,
        signature: impl FnOnce() -> (u32, u32),
        extended: impl FnOnce() -> u32,
        xcr: impl FnOnce() -> u64,
    ) -> Result<Profile, InitError> {
        const SSE2: u32 = (1 << 24) | (1 << 25) | (1 << 26);
        // LLVM may fold count_ones to POPCNT on the SSE4.2 feature chain.
        const PRE_AVX: u32 = 1 | (1 << 9) | (1 << 19) | (1 << 20) | (1 << 23);
        const SAVE_AVX: u32 = (1 << 26) | (1 << 27) | (1 << 28);
        const AVX512_BASE: u32 = (1 << 12) | (1 << 29);
        if max_leaf < 1 {
            return Err(InitError::Failed);
        }
        let (ecx, edx) = signature();
        if edx & SSE2 != SSE2 {
            return Err(InitError::Failed);
        }
        if max_leaf < 7 || ecx & (PRE_AVX | SAVE_AVX) != PRE_AVX | SAVE_AVX {
            return Ok(Profile::Sse2);
        }
        let ebx = extended();
        if ebx & (1 << 5) == 0 {
            return Ok(Profile::Sse2);
        }
        let state = xcr();
        if state & 0x06 != 0x06 {
            return Ok(Profile::Sse2);
        }
        if state & 0xe6 != 0xe6 || ebx & (1 << 16) == 0 || ecx & AVX512_BASE != AVX512_BASE {
            return Ok(Profile::Avx2);
        }
        if ebx & (1 << 30) == 0 {
            Ok(Profile::Avx512F)
        } else {
            Ok(Profile::Avx512Bw)
        }
    }
}
