use crate::detect::Probe;

#[cfg(all(
    not(miri),
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
use crate::neon::Neon;

#[cfg(all(not(miri), any(target_arch = "x86", target_arch = "x86_64")))]
use crate::x86::Sse2;

#[cfg(all(not(miri), target_arch = "x86_64"))]
use crate::x86::{Avx2, Avx512};

/// Kernel families. These are not ordered by speed or capability.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Backend {
    /// Portable Rust; the compiler is free to auto-vectorize.
    Scalar,
    /// 128-bit x86 integer operations.
    Sse2,
    /// 256-bit x86 integer operations.
    Avx2,
    /// 512-bit x86 dword operations, no byte/word extension required.
    Avx512F,
    /// 512-bit x86 byte operations, with F and BW.
    Avx512Bw,
    /// Little-endian AArch64 Advanced SIMD.
    Neon,
}

/// Operation to inspect. For two slices, lengths must agree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    /// First byte equal to the needle.
    FindByte,
    /// Count all matching bytes.
    CountByte,
    /// Early-exit byte equality.
    BytesEqual,
    /// First word equal to the needle.
    FindU32,
    /// Exclusive destination XOR.
    XorInto,
}

/// Unit of an operation's length, width and remainder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    /// A byte.
    Byte,
    /// A four-byte integer.
    U32,
}

/// Why a path was selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    /// No explicit hardware implementation available under this policy.
    Portable,
    /// Not even one complete vector fits.
    Short,
    /// Conservative selection without promoting a wider candidate.
    Baseline,
    /// Explicit opt-in to the widest implemented full block for this operation.
    Candidate,
    /// The caller explicitly bound this implementation.
    Bound,
}

/// Selected main loop, not proof of execution or of visiting every element.
/// A remainder is processed portably if the operation reaches it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Selection {
    /// Implementation used for complete groups.
    pub backend: Backend,
    /// Logical element.
    pub unit: Unit,
    /// Number of elements per main-loop group (one for Scalar).
    pub width: usize,
    /// Remaining elements after the complete groups.
    pub tail: usize,
    /// Rule used by the resolver.
    pub reason: Reason,
}

/// An explicit restriction can never add eligibility.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Policy {
    /// Do not select or bind AVX-512 kernels.
    NoAvx512,
    /// Do not select or bind hardware kernels.
    ScalarOnly,
}

/// Explicit process initialization could not produce a new dispatch snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitError {
    /// Detection was not compiled for this platform or feature set.
    Unavailable,
    /// Another caller owns the detector. Readers need not wait.
    Busy,
    /// Detection failed or unwound, permanently disabling this probe.
    Failed,
}

/// The requested implementation is not available to this handle and operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unavailable;

/// The two byte lengths were different. No writes have occurred.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LengthMismatch;

type Search = unsafe fn(&[u8], u8) -> Option<usize>;
type Count = unsafe fn(&[u8], u8) -> usize;
type Compare = unsafe fn(&[u8], &[u8]) -> bool;
type Words = unsafe fn(&[u32], u32) -> Option<usize>;
type Xor = unsafe fn(&mut [u8], &[u8]);

#[derive(Clone, Copy)]
struct Entry<F> {
    backend: Backend,
    width: usize,
    run: F,
}

impl<F: Copy> Entry<F> {
    const fn new(backend: Backend, width: usize, run: F) -> Self {
        Self {
            backend,
            width,
            run,
        }
    }

    fn describe(self, unit: Unit, n: usize, reason: Reason) -> Selection {
        Selection {
            backend: self.backend,
            unit,
            width: self.width,
            tail: n % self.width,
            reason,
        }
    }
}

struct Row<F> {
    portable: Entry<F>,
    base: Option<Entry<F>>,
    medium: Option<Entry<F>>,
    wide: Option<Entry<F>>,
    unit: Unit,
}

impl<F: Copy> Row<F> {
    const fn new(unit: Unit, run: F) -> Self {
        Self {
            portable: Entry::new(Backend::Scalar, 1, run),
            base: None,
            medium: None,
            wide: None,
            unit,
        }
    }

    #[inline]
    fn pick(&self, n: usize, candidates: bool) -> (Entry<F>, Reason) {
        if candidates {
            if let Some(e) = self.wide
                && e.width <= n
            {
                return (e, Reason::Candidate);
            }
            if let Some(e) = self.medium
                && e.width <= n
            {
                return (e, Reason::Candidate);
            }
        }
        match self.base {
            Some(e) if e.width <= n => (e, Reason::Baseline),
            Some(_) => (self.portable, Reason::Short),
            None => (self.portable, Reason::Portable),
        }
    }

    fn describe(&self, n: usize, candidates: bool) -> Selection {
        let (e, why) = self.pick(n, candidates);
        e.describe(self.unit, n, why)
    }

    fn bind(&self, backend: Backend) -> Result<Entry<F>, Unavailable> {
        [Some(self.portable), self.base, self.medium, self.wide]
            .into_iter()
            .flatten()
            .find(|entry| entry.backend == backend)
            .ok_or(Unavailable)
    }
}

fn find<T: PartialEq>(values: &[T], key: T) -> Option<usize> {
    values.iter().position(|v| *v == key)
}

fn count(bytes: &[u8], key: u8) -> usize {
    bytes.iter().filter(|v| **v == key).count()
}

fn equal(a: &[u8], b: &[u8]) -> bool {
    a == b
}

fn xor(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d ^= *s;
    }
}

struct Plan {
    find: Row<Search>,
    count: Row<Count>,
    equal: Row<Compare>,
    words: Row<Words>,
    xor: Row<Xor>,
}

impl Plan {
    const PORTABLE: Self = Self {
        find: Row::new(Unit::Byte, find::<u8> as Search),
        count: Row::new(Unit::Byte, count as Count),
        equal: Row::new(Unit::Byte, equal as Compare),
        words: Row::new(Unit::U32, find::<u32> as Words),
        xor: Row::new(Unit::Byte, xor as Xor),
    };

    #[cfg(all(not(miri), any(target_arch = "x86", target_arch = "x86_64")))]
    const SSE: Self = {
        let mut p = Self::PORTABLE;
        p.find.base = Some(Entry::new(Backend::Sse2, 16, Sse2::find));
        p.count.base = Some(Entry::new(Backend::Sse2, 16, Sse2::count));
        p.equal.base = Some(Entry::new(Backend::Sse2, 16, Sse2::equal));
        p.words.base = Some(Entry::new(Backend::Sse2, 4, Sse2::words));
        p.xor.base = Some(Entry::new(Backend::Sse2, 16, Sse2::xor));
        p
    };
    #[cfg(all(not(miri), target_arch = "x86_64"))]
    const AVX: Self = {
        let mut p = Self::SSE;
        p.find.medium = Some(Entry::new(Backend::Avx2, 32, Avx2::find));
        p.count.medium = Some(Entry::new(Backend::Avx2, 32, Avx2::count));
        p.equal.medium = Some(Entry::new(Backend::Avx2, 32, Avx2::equal));
        p.words.medium = Some(Entry::new(Backend::Avx2, 8, Avx2::words));
        p.xor.medium = Some(Entry::new(Backend::Avx2, 32, Avx2::xor));
        p
    };
    #[cfg(all(not(miri), target_arch = "x86_64"))]
    const F: Self = {
        let mut p = Self::AVX;
        p.words.wide = Some(Entry::new(Backend::Avx512F, 16, Avx512::words));
        p
    };
    #[cfg(all(not(miri), target_arch = "x86_64"))]
    const BW: Self = {
        let mut p = Self::F;
        p.find.wide = Some(Entry::new(Backend::Avx512Bw, 64, Avx512::find));
        p.count.wide = Some(Entry::new(Backend::Avx512Bw, 64, Avx512::count));
        p.equal.wide = Some(Entry::new(Backend::Avx512Bw, 64, Avx512::equal));
        p
    };
    #[cfg(all(
        not(miri),
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    const NEON: Self = {
        let mut p = Self::PORTABLE;
        p.find.base = Some(Entry::new(Backend::Neon, 16, Neon::find));
        p.count.base = Some(Entry::new(Backend::Neon, 16, Neon::count));
        p.equal.base = Some(Entry::new(Backend::Neon, 16, Neon::equal));
        p.words.base = Some(Entry::new(Backend::Neon, 4, Neon::words));
        p.xor.base = Some(Entry::new(Backend::Neon, 16, Neon::xor));
        p
    };
}

/// An immutable snapshot. Only the target or a published, process-wide
/// qualification may supply hardware entries to this handle.
#[derive(Clone, Copy)]
pub struct Engine {
    plan: &'static Plan,
    candidates: bool,
}

impl Engine {
    /// Portable Rust only, independent of global state.
    pub const fn scalar() -> Self {
        Self {
            plan: &Plan::PORTABLE,
            candidates: false,
        }
    }

    // All callers must establish that every instruction in the selected
    // closure is legal throughout the program. Never accept a public ID here.
    unsafe fn qualified(profile: Backend) -> Self {
        let plan = match profile {
            #[cfg(all(not(miri), target_arch = "x86_64"))]
            Backend::Avx512Bw => &Plan::BW,
            #[cfg(all(not(miri), target_arch = "x86_64"))]
            Backend::Avx512F => &Plan::F,
            #[cfg(all(not(miri), target_arch = "x86_64"))]
            Backend::Avx2 => &Plan::AVX,
            #[cfg(all(not(miri), any(target_arch = "x86", target_arch = "x86_64")))]
            Backend::Sse2 => &Plan::SSE,
            #[cfg(all(
                not(miri),
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            ))]
            Backend::Neon => &Plan::NEON,
            _ => &Plan::PORTABLE,
        };
        Self {
            plan,
            candidates: false,
        }
    }

    /// Compile-time feature promises only. No hardware probe.
    pub fn for_build() -> Self {
        let profile = if cfg!(all(target_arch = "x86_64", target_feature = "avx512bw")) {
            Backend::Avx512Bw
        } else if cfg!(all(target_arch = "x86_64", target_feature = "avx512f")) {
            Backend::Avx512F
        } else if cfg!(all(target_arch = "x86_64", target_feature = "avx2")) {
            Backend::Avx2
        } else if cfg!(all(
            any(target_arch = "x86", target_arch = "x86_64"),
            target_feature = "sse2"
        )) {
            Backend::Sse2
        } else if cfg!(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )) {
            Backend::Neon
        } else {
            Backend::Scalar
        };
        // SAFETY: Target features are a deployment prerequisite. Missing
        // leaves (including under Miri) select the portable plan.
        unsafe { Self::qualified(profile) }
    }

    /// Use the published profile or the build baseline. Never probes or waits.
    pub fn current() -> Self {
        match Probe::ready() {
            // SAFETY: Only initialize_for_process can publish to this cache.
            Some(profile) => unsafe { Self::qualified(profile) },
            None => Self::for_build(),
        }
    }

    /// Explicitly qualify process-wide x86 kernels at most once per linked copy.
    /// Requires `runtime-dispatch`, x86-64 Linux (GNU/musl) or Windows (GNU/MSVC),
    /// and byte atomics. Other builds return [InitError::Unavailable].
    /// A competing initializer returns [InitError::Busy]; ordinary operations
    /// keep working. A failed or unwound probe is never retried.
    ///
    /// # Safety
    /// CPUID and, when indicated, XGETBV must be permitted and accurate here.
    /// Every thread/CPU that could use these results, including after affinity,
    /// VM migrations or fork, must continue to support all detected features
    /// and OS register state. If this cannot be guaranteed use [Self::for_build].
    pub unsafe fn initialize_for_process() -> Result<Self, InitError> {
        // SAFETY: These are precisely the deployment promises above.
        let profile = unsafe { Probe::initialize()? };
        // SAFETY: Only the winner of a real hardware probe can publish a profile.
        Ok(unsafe { Self::qualified(profile) })
    }

    /// Enable operation-wise experimental kernels at their first full block.
    /// This is not a recommendation that wider kernels will be faster. It
    /// does not add eligibility or undo any previous restriction.
    pub const fn with_candidates(mut self) -> Self {
        self.candidates = true;
        self
    }

    /// Narrow the capabilities of this copy. Repeated restrictions intersect.
    pub fn restrict(self, policy: Policy) -> Self {
        match policy {
            Policy::ScalarOnly => Self::scalar(),
            Policy::NoAvx512 => {
                #[cfg(all(not(miri), target_arch = "x86_64"))]
                if self.plan.words.wide.is_some() {
                    // The only such profiles are F and BW, both include AVX2.
                    return Self {
                        plan: &Plan::AVX,
                        ..self
                    };
                }
                self
            }
        }
    }

    /// Describe the complete-group path for this operation and element count.
    pub fn explain(self, op: Operation, n: usize) -> Selection {
        match op {
            Operation::FindByte => self.plan.find.describe(n, self.candidates),
            Operation::CountByte => self.plan.count.describe(n, self.candidates),
            Operation::BytesEqual => self.plan.equal.describe(n, self.candidates),
            Operation::FindU32 => self.plan.words.describe(n, self.candidates),
            Operation::XorInto => self.plan.xor.describe(n, self.candidates),
        }
    }

    /// First matching byte index.
    #[inline]
    pub fn find_byte(self, data: &[u8], key: u8) -> Option<usize> {
        let entry = self.plan.find.pick(data.len(), self.candidates).0;
        // SAFETY: The row only contains qualified functions.
        unsafe { (entry.run)(data, key) }
    }

    /// Number of matching bytes.
    #[inline]
    pub fn count_byte(self, data: &[u8], key: u8) -> usize {
        let entry = self.plan.count.pick(data.len(), self.candidates).0;
        // SAFETY: The row only contains qualified functions.
        unsafe { (entry.run)(data, key) }
    }

    /// First matching u32 index, in words, not bytes.
    #[inline]
    pub fn find_u32(self, data: &[u32], key: u32) -> Option<usize> {
        let entry = self.plan.words.pick(data.len(), self.candidates).0;
        // SAFETY: The row only contains qualified functions.
        unsafe { (entry.run)(data, key) }
    }

    /// Compare equal-length slices with early exit; not constant-time.
    #[inline]
    pub fn bytes_equal(self, a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let entry = self.plan.equal.pick(a.len(), self.candidates).0;
        // SAFETY: Qualified functions and matching lengths.
        unsafe { (entry.run)(a, b) }
    }

    /// XOR into the destination. A length mismatch leaves it unchanged.
    #[inline]
    pub fn xor_into(self, dst: &mut [u8], src: &[u8]) -> Result<(), LengthMismatch> {
        if dst.len() != src.len() {
            return Err(LengthMismatch);
        }
        let entry = self.plan.xor.pick(dst.len(), self.candidates).0;
        // SAFETY: Qualified functions; equal lengths and exclusive destination.
        unsafe { (entry.run)(dst, src) }
        Ok(())
    }

    /// Select a checked byte-search binding, independent of automatic cutoffs.
    pub fn bind_find(self, b: Backend) -> Result<FindByte, Unavailable> {
        self.plan.find.bind(b).map(FindByte)
    }

    /// Select a checked byte-count binding.
    pub fn bind_count(self, b: Backend) -> Result<CountByte, Unavailable> {
        self.plan.count.bind(b).map(CountByte)
    }

    /// Select a checked byte-equality binding.
    pub fn bind_equal(self, b: Backend) -> Result<EqualBytes, Unavailable> {
        self.plan.equal.bind(b).map(EqualBytes)
    }

    /// Select a checked word-search binding.
    pub fn bind_find_u32(self, b: Backend) -> Result<FindU32, Unavailable> {
        self.plan.words.bind(b).map(FindU32)
    }

    /// Select a checked XOR binding.
    pub fn bind_xor(self, b: Backend) -> Result<XorInto, Unavailable> {
        self.plan.xor.bind(b).map(XorInto)
    }
}

macro_rules! binding {
    ($name:ident, $signature:ty, $unit:ident) => {
        #[doc = concat!("Checked ",stringify!($name)," binding. Short inputs still run portably.")]
        #[derive(Clone, Copy)]
        pub struct $name(Entry<$signature>);

        impl $name {
            /// Explain the path, counting input elements.
            pub fn explain(self, n: usize) -> Selection {
                if n < self.0.width && self.0.backend != Backend::Scalar {
                    Selection {
                        backend: Backend::Scalar,
                        unit: Unit::$unit,
                        width: 1,
                        tail: 0,
                        reason: Reason::Short,
                    }
                } else {
                    self.0.describe(Unit::$unit, n, Reason::Bound)
                }
            }
        }
    };
}

binding!(FindByte, Search, Byte);
binding!(CountByte, Count, Byte);
binding!(FindU32, Words, U32);
binding!(EqualBytes, Compare, Byte);
binding!(XorInto, Xor, Byte);

impl FindByte {
    /// Find the first matching byte.
    #[inline]
    pub fn run(self, data: &[u8], key: u8) -> Option<usize> {
        if data.len() < self.0.width {
            return find(data, key);
        }
        // SAFETY: The binding was created by a qualified row.
        unsafe { (self.0.run)(data, key) }
    }
}

impl CountByte {
    /// Count matching bytes.
    #[inline]
    pub fn run(self, data: &[u8], key: u8) -> usize {
        if data.len() < self.0.width {
            return count(data, key);
        }
        // SAFETY: The binding was created by a qualified row.
        unsafe { (self.0.run)(data, key) }
    }
}

impl FindU32 {
    /// Find the first matching word.
    #[inline]
    pub fn run(self, data: &[u32], key: u32) -> Option<usize> {
        if data.len() < self.0.width {
            return find(data, key);
        }
        // SAFETY: The binding was created by a qualified row.
        unsafe { (self.0.run)(data, key) }
    }
}

impl EqualBytes {
    /// Early-exit equality, not constant time.
    #[inline]
    pub fn run(self, a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        if a.len() < self.0.width {
            return equal(a, b);
        }
        // SAFETY: Equal lengths and a qualified binding.
        unsafe { (self.0.run)(a, b) }
    }
}

impl XorInto {
    /// XOR or return a length error without writing.
    #[inline]
    pub fn run(self, dst: &mut [u8], src: &[u8]) -> Result<(), LengthMismatch> {
        if dst.len() != src.len() {
            return Err(LengthMismatch);
        }
        if dst.len() < self.0.width {
            xor(dst, src);
        } else {
            // SAFETY: Equal lengths, exclusive destination, qualified binding.
            unsafe { (self.0.run)(dst, src) }
        }
        Ok(())
    }
}
