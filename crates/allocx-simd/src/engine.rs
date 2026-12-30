use core::num::NonZeroUsize;

use crate::{BuildOnlyReason, HostProbe, InitError, InitOutcome, InitStatus, detect::Probe};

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

#[cfg(all(
    feature = "runtime-dispatch",
    not(miri),
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "32",
    target_os = "windows",
    target_vendor = "pc",
    any(target_env = "msvc", target_env = "gnu")
))]
use crate::win_kernels::{WinAvx2, WinF};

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
    /// 512-bit x86 dword search and XOR, no byte/word extension required.
    Avx512F,
    /// 512-bit x86 byte operations, with F and BW.
    Avx512Bw,
    /// Little-endian AArch64 Advanced SIMD.
    Neon,
}

// Qualification is a set of target promises, not an operation identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Profile {
    Scalar,
    Sse2,
    Avx2,
    Avx512F,
    Avx512Bw,
    Neon,
    #[cfg(any(
        all(test, target_has_atomic = "32"),
        all(
            feature = "runtime-dispatch",
            not(miri),
            target_arch = "x86_64",
            target_pointer_width = "64",
            target_endian = "little",
            target_abi = "",
            target_has_atomic = "32",
            any(
                all(
                    target_os = "linux",
                    target_vendor = "unknown",
                    any(target_env = "gnu", target_env = "musl")
                ),
                all(
                    target_os = "windows",
                    target_vendor = "pc",
                    any(target_env = "msvc", target_env = "gnu")
                )
            )
        )
    ))]
    WindowsAvx2,
    #[cfg(any(
        all(test, target_has_atomic = "32"),
        all(
            feature = "runtime-dispatch",
            not(miri),
            target_arch = "x86_64",
            target_pointer_width = "64",
            target_endian = "little",
            target_abi = "",
            target_has_atomic = "32",
            any(
                all(
                    target_os = "linux",
                    target_vendor = "unknown",
                    any(target_env = "gnu", target_env = "musl")
                ),
                all(
                    target_os = "windows",
                    target_vendor = "pc",
                    any(target_env = "msvc", target_env = "gnu")
                )
            )
        )
    ))]
    WindowsF,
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

/// How the operation was requested, even when it falls back to portable code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    /// Use the operation's promoted thresholds.
    Automatic,
    /// Try experimental implementations at one complete group.
    Candidates,
    /// Request one specific implementation.
    Bound,
}

/// Why a path was selected or a higher-priority path was skipped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    /// No explicit hardware implementation available under this policy.
    Portable,
    /// Not even one complete vector fits.
    Short,
    /// The operation has no automatic threshold for this implementation.
    Unpromoted,
    /// At least one vector fits, but the automatic threshold is higher.
    BelowThreshold,
    /// The automatic threshold was met.
    Baseline,
    /// Explicit opt-in to the widest implemented full block for this operation.
    Candidate,
    /// The caller explicitly bound this implementation.
    Bound,
}

/// Highest-priority qualified entry bypassed by the resolver.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Skipped {
    /// Skipped implementation.
    pub backend: Backend,
    /// Complete group size, in logical elements.
    pub width: usize,
    /// Automatic minimum length, or no automatic selection.
    pub threshold: Option<usize>,
    /// Why the resolver bypassed this entry.
    pub reason: Reason,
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
    /// Automatic minimum for the selected kernel (portable accepts zero).
    pub threshold: Option<usize>,
    /// Resolution mode, including for short inputs.
    pub mode: Mode,
    /// First bypassed entry if the requested plan had a higher priority choice.
    pub skipped: Option<Skipped>,
    /// Rule used by the resolver.
    pub reason: Reason,
}

/// An explicit restriction can never add eligibility.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Policy {
    /// Do not select or bind F or BW. Does not undo global codegen flags,
    /// previously issued bindings or auto-vectorization.
    NoAvx512,
    /// Select or bind only portable Rust. Does not affect fixed blocks,
    /// unrelated snapshots, or instructions emitted by the optimizer.
    ScalarOnly,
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
    threshold: Option<NonZeroUsize>,
    run: F,
}

impl<F: Copy> Entry<F> {
    const fn new(backend: Backend, width: usize, minimum: Option<usize>, run: F) -> Self {
        assert!(width > 0);
        let threshold = match minimum {
            Some(t) => {
                assert!(t >= width);
                NonZeroUsize::new(t)
            }
            None => None,
        };
        Self {
            backend,
            width,
            threshold,
            run,
        }
    }

    #[inline]
    fn fits(&self, n: usize, candidates: bool) -> bool {
        if candidates {
            self.width <= n
        } else {
            self.threshold.is_some_and(|t| n >= t.get())
        }
    }

    fn skipped(&self, n: usize) -> Skipped {
        Skipped {
            backend: self.backend,
            width: self.width,
            threshold: self.threshold.map(NonZeroUsize::get),
            reason: if n < self.width {
                Reason::Short
            } else if self.threshold.is_none() {
                Reason::Unpromoted
            } else {
                Reason::BelowThreshold
            },
        }
    }

    fn describe(&self, unit: Unit, n: usize, mode: Mode, skipped: Option<Skipped>) -> Selection {
        let portable = self.backend == Backend::Scalar;
        let short = !portable && n < self.width;
        let reason = if short {
            Reason::Short
        } else if mode == Mode::Bound {
            Reason::Bound
        } else if portable {
            skipped.map_or(Reason::Portable, |s| s.reason)
        } else if mode == Mode::Candidates {
            Reason::Candidate
        } else {
            Reason::Baseline
        };
        Selection {
            backend: if short { Backend::Scalar } else { self.backend },
            unit,
            width: if short { 1 } else { self.width },
            tail: if short { 0 } else { n % self.width },
            threshold: if portable || short {
                Some(0)
            } else {
                self.threshold.map(NonZeroUsize::get)
            },
            mode,
            skipped: if short {
                Some(self.skipped(n))
            } else {
                skipped
            },
            reason,
        }
    }
}

// The common automatic case has no wide entries to inspect and every
// baseline minimum equals its group size. Establish this once when the
// immutable plan is bound, not at every invocation of a short operation.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Route {
    Baseline,
    Thresholds,
    Candidates,
}

struct Row<F> {
    portable: Entry<F>,
    // This is the portable entry itself on a scalar plan.
    base: Entry<F>,
    trial: Option<Entry<F>>,
    medium: Option<Entry<F>>,
    wide: Option<Entry<F>>,
    unit: Unit,
}

impl<F: Copy> Row<F> {
    const fn new(unit: Unit, run: F) -> Self {
        Self {
            portable: Entry::new(Backend::Scalar, 1, Some(1), run),
            base: Entry::new(Backend::Scalar, 1, Some(1), run),
            trial: None,
            medium: None,
            wide: None,

            unit,
        }
    }

    #[cfg(all(
        not(miri),
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            all(
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            )
        )
    ))]
    const fn baseline(&mut self, backend: Backend, width: usize, run: F, trial: F) {
        self.base = Entry::new(backend, width, Some(width), run);
        self.trial = Some(Entry::new(backend, width, None, trial));
    }

    #[cfg(any(test, all(not(miri), target_arch = "x86_64")))]
    const fn add(&mut self, entry: Entry<F>) {
        match entry.backend {
            Backend::Avx2 => self.medium = Some(entry),
            Backend::Avx512F | Backend::Avx512Bw => self.wide = Some(entry),
            _ => panic!("expected a wider implementation"),
        }
    }

    #[inline]
    fn base(&self, candidates: bool) -> Option<&Entry<F>> {
        if candidates {
            self.trial.as_ref()
        } else {
            (self.base.backend != Backend::Scalar).then_some(&self.base)
        }
    }

    const fn baseline_only(&self) -> bool {
        if matches!(&self.wide,Some(e) if e.threshold.is_some())
            || matches!(&self.medium,Some(e) if e.threshold.is_some())
        {
            return false;
        }
        matches!(self.base.threshold, Some(t) if t.get() == self.base.width)
    }

    #[inline]
    fn pick(&self, n: usize, route: Route) -> Entry<F> {
        if route == Route::Baseline {
            return if n >= self.base.width {
                self.base
            } else {
                self.portable
            };
        }
        *self.extended(n, route)
    }

    // Keep policy checks out of baseline loops, including loops that do
    // not have enough loop-invariant registers for all experimental rows.
    #[cold]
    #[inline(never)]
    fn extended(&self, n: usize, route: Route) -> &Entry<F> {
        let candidates = route == Route::Candidates;
        if let Some(e) = &self.wide
            && e.fits(n, candidates)
        {
            return e;
        }
        if let Some(e) = &self.medium
            && e.fits(n, candidates)
        {
            return e;
        }
        self.base(candidates)
            .filter(|e| e.fits(n, candidates))
            .unwrap_or(&self.portable)
    }

    fn describe(&self, n: usize, route: Route) -> Selection {
        let candidates = route == Route::Candidates;
        let entry = self.pick(n, route);
        let first = self
            .wide
            .as_ref()
            .or(self.medium.as_ref())
            .or(self.base(candidates));
        let skipped = first
            .filter(|e| e.backend != entry.backend)
            .map(|e| e.skipped(n));
        let mode = if candidates {
            Mode::Candidates
        } else {
            Mode::Automatic
        };
        entry.describe(self.unit, n, mode, skipped)
    }

    fn bind(&self, backend: Backend, candidates: bool) -> Result<&Entry<F>, Unavailable> {
        [
            Some(&self.portable),
            self.base(candidates),
            self.medium.as_ref(),
            self.wide.as_ref(),
        ]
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
    profile: Profile,
    find: Row<Search>,
    count: Row<Count>,
    equal: Row<Compare>,
    words: Row<Words>,
    xor: Row<Xor>,
}

impl Plan {
    const PORTABLE: Self = Self {
        profile: Profile::Scalar,
        find: Row::new(Unit::Byte, find::<u8> as Search),
        count: Row::new(Unit::Byte, count as Count),
        equal: Row::new(Unit::Byte, equal as Compare),
        words: Row::new(Unit::U32, find::<u32> as Words),
        xor: Row::new(Unit::Byte, xor as Xor),
    };

    #[cfg(all(not(miri), any(target_arch = "x86", target_arch = "x86_64")))]
    const SSE: Self = {
        let mut p = Self::PORTABLE;
        p.profile = Profile::Sse2;
        p.find
            .baseline(Backend::Sse2, 16, Sse2::find::<false>, Sse2::find::<true>);
        p.count
            .baseline(Backend::Sse2, 16, Sse2::count::<false>, Sse2::count::<true>);
        p.equal
            .baseline(Backend::Sse2, 16, Sse2::equal::<false>, Sse2::equal::<true>);
        p.words
            .baseline(Backend::Sse2, 4, Sse2::words::<false>, Sse2::words::<true>);
        p.xor
            .baseline(Backend::Sse2, 16, Sse2::xor::<false>, Sse2::xor::<true>);
        p
    };
    #[cfg(all(not(miri), target_arch = "x86_64"))]
    const AVX: Self = {
        let mut p = Self::SSE;
        p.profile = Profile::Avx2;
        p.find
            .add(Entry::new(Backend::Avx2, 32, None, Avx2::find::<true>));
        p.count
            .add(Entry::new(Backend::Avx2, 32, None, Avx2::count::<true>));
        p.equal
            .add(Entry::new(Backend::Avx2, 32, None, Avx2::equal::<true>));
        p.words
            .add(Entry::new(Backend::Avx2, 8, None, Avx2::words::<true>));
        p.xor
            .add(Entry::new(Backend::Avx2, 32, None, Avx2::xor::<true>));
        p
    };
    #[cfg(all(not(miri), target_arch = "x86_64"))]
    const F: Self = {
        let mut p = Self::AVX;
        p.profile = Profile::Avx512F;
        p.words
            .add(Entry::new(Backend::Avx512F, 16, None, Avx512::words));
        p.xor
            .add(Entry::new(Backend::Avx512F, 64, None, Avx512::xor));
        p
    };
    #[cfg(all(not(miri), target_arch = "x86_64"))]
    const BW: Self = {
        let mut p = Self::F;
        p.profile = Profile::Avx512Bw;
        p.find
            .add(Entry::new(Backend::Avx512Bw, 64, None, Avx512::find));
        p.count
            .add(Entry::new(Backend::Avx512Bw, 64, None, Avx512::count));
        p.equal
            .add(Entry::new(Backend::Avx512Bw, 64, None, Avx512::equal));
        p
    };
    #[cfg(all(
        feature = "runtime-dispatch",
        not(miri),
        target_arch = "x86_64",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        target_has_atomic = "32",
        target_os = "windows",
        target_vendor = "pc",
        any(target_env = "msvc", target_env = "gnu")
    ))]
    const WINDOWS_AVX2: Self = {
        let mut p = Self::SSE;
        p.profile = Profile::WindowsAvx2;
        p.find
            .add(Entry::new(Backend::Avx2, 32, None, WinAvx2::find));
        p.count
            .add(Entry::new(Backend::Avx2, 32, None, WinAvx2::count));
        p.equal
            .add(Entry::new(Backend::Avx2, 32, None, WinAvx2::equal));
        p.words
            .add(Entry::new(Backend::Avx2, 8, None, WinAvx2::words));
        p.xor.add(Entry::new(Backend::Avx2, 32, None, WinAvx2::xor));
        p
    };
    #[cfg(all(
        feature = "runtime-dispatch",
        not(miri),
        target_arch = "x86_64",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        target_has_atomic = "32",
        target_os = "windows",
        target_vendor = "pc",
        any(target_env = "msvc", target_env = "gnu")
    ))]
    const WINDOWS_F: Self = {
        let mut p = Self::WINDOWS_AVX2;
        p.profile = Profile::WindowsF;
        p.words
            .add(Entry::new(Backend::Avx512F, 16, None, WinF::words));
        p.xor.add(Entry::new(Backend::Avx512F, 64, None, WinF::xor));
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
        p.profile = Profile::Neon;
        p.find
            .baseline(Backend::Neon, 16, Neon::find::<false>, Neon::find::<true>);
        p.count
            .baseline(Backend::Neon, 16, Neon::count::<false>, Neon::count::<true>);
        p.equal
            .baseline(Backend::Neon, 16, Neon::equal::<false>, Neon::equal::<true>);
        p.words
            .baseline(Backend::Neon, 4, Neon::words::<false>, Neon::words::<true>);
        p.xor
            .baseline(Backend::Neon, 16, Neon::xor::<false>, Neon::xor::<true>);
        p
    };
}

/// An immutable snapshot. Only the target or a published, process-wide
/// qualification may supply hardware entries to this handle.
#[derive(Clone, Copy)]
pub struct Engine {
    plan: &'static Plan,
    route: Route,
}

impl Engine {
    /// Portable Rust only, independent of global state.
    pub const fn scalar() -> Self {
        Self {
            plan: &Plan::PORTABLE,
            route: Route::Baseline,
        }
    }

    // The route only skips redundant threshold checks. It can never
    // manufacture permissions or add kernels to the plan.
    const fn snapshot(plan: &'static Plan) -> Self {
        let route = if plan.find.baseline_only()
            && plan.count.baseline_only()
            && plan.equal.baseline_only()
            && plan.words.baseline_only()
            && plan.xor.baseline_only()
        {
            Route::Baseline
        } else {
            Route::Thresholds
        };
        Self { plan, route }
    }

    // All callers must establish that every instruction in the selected
    // closure is legal throughout the program. Never accept a public ID here.
    unsafe fn qualified(profile: Profile) -> Self {
        match profile {
            #[cfg(all(not(miri), target_arch = "x86_64"))]
            Profile::Avx512Bw => Self::snapshot(&Plan::BW),
            #[cfg(all(not(miri), target_arch = "x86_64"))]
            Profile::Avx512F => Self::snapshot(&Plan::F),
            #[cfg(all(not(miri), target_arch = "x86_64"))]
            Profile::Avx2 => Self::snapshot(&Plan::AVX),
            #[cfg(all(
                feature = "runtime-dispatch",
                not(miri),
                target_arch = "x86_64",
                target_pointer_width = "64",
                target_endian = "little",
                target_abi = "",
                target_has_atomic = "32",
                target_os = "windows",
                target_vendor = "pc",
                any(target_env = "msvc", target_env = "gnu")
            ))]
            Profile::WindowsAvx2 => Self::snapshot(&Plan::WINDOWS_AVX2),
            #[cfg(all(
                feature = "runtime-dispatch",
                not(miri),
                target_arch = "x86_64",
                target_pointer_width = "64",
                target_endian = "little",
                target_abi = "",
                target_has_atomic = "32",
                target_os = "windows",
                target_vendor = "pc",
                any(target_env = "msvc", target_env = "gnu")
            ))]
            Profile::WindowsF => Self::snapshot(&Plan::WINDOWS_F),
            #[cfg(all(not(miri), any(target_arch = "x86", target_arch = "x86_64")))]
            Profile::Sse2 => Self::snapshot(&Plan::SSE),
            #[cfg(all(
                not(miri),
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            ))]
            Profile::Neon => Self::snapshot(&Plan::NEON),
            _ => Self::snapshot(&Plan::PORTABLE),
        }
    }

    /// Compile-time feature promises only. No hardware probe.
    pub fn for_build() -> Self {
        let profile = if cfg!(all(target_arch = "x86_64", target_feature = "avx512bw")) {
            Profile::Avx512Bw
        } else if cfg!(all(target_arch = "x86_64", target_feature = "avx512f")) {
            Profile::Avx512F
        } else if cfg!(all(target_arch = "x86_64", target_feature = "avx2")) {
            Profile::Avx2
        } else if cfg!(all(
            any(target_arch = "x86", target_arch = "x86_64"),
            target_feature = "sse2"
        )) {
            Profile::Sse2
        } else if cfg!(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )) {
            Profile::Neon
        } else {
            Profile::Scalar
        };
        // SAFETY: Target features are a deployment prerequisite. Missing
        // leaves (including under Miri) select the portable plan.
        unsafe { Self::qualified(profile) }
    }

    /// Use the published plan or the build baseline. Never probes or waits.
    pub fn current() -> Self {
        Self::from_published(Probe::observation().1)
    }

    fn from_published(profile: Option<Profile>) -> Self {
        match profile {
            // SAFETY: Only a qualified provider can publish an executable plan.
            Some(profile) => unsafe { Self::qualified(profile) },
            None => Self::for_build(),
        }
    }

    /// Observe the cache without starting a provider.
    pub fn initialization_status() -> InitStatus {
        Probe::observation().0
    }

    /// Try safe platform initialization once in this linked crate instance.
    ///
    /// Unknown platforms use the build baseline. Does not run CPUID/XGETBV,
    /// make a Linux probe syscall, change thread/process XState settings, or
    /// wait for a competing initializer. See the platform support table.
    pub fn initialize_auto() -> InitOutcome {
        let (status, profile) = Probe::initialize_auto();
        match status {
            InitStatus::Ready(source) => InitOutcome::Ready {
                engine: Self::from_published(profile),
                source,
            },
            InitStatus::Cold | InitStatus::BuildOnly(BuildOnlyReason::NotCompiled) => {
                InitOutcome::BuildOnly {
                    engine: Self::for_build(),
                    reason: BuildOnlyReason::NotCompiled,
                }
            }
            InitStatus::BuildOnly(reason) => InitOutcome::BuildOnly {
                engine: Self::for_build(),
                reason,
            },
            InitStatus::Busy => InitOutcome::Busy,
            InitStatus::Failed => InitOutcome::Failed,
        }
    }

    /// Same safe initialization for consumers that only need a side effect.
    /// A warm constructor can skip status decoding and engine creation.
    #[doc(hidden)]
    #[inline]
    pub fn ensure_auto_initialized() {
        if Probe::cold() {
            Probe::initialize_auto();
        }
    }

    /// Publish capabilities from a deliberately qualified host. Use this
    /// before the first safe initialization, including Swiss construction.
    /// A late attempt never upgrades an existing plan.
    ///
    /// # Safety
    /// The selected source must be callable and authentic. For local CPUID,
    /// the host must guarantee the probe instructions may execute correctly;
    /// on musl it must also guarantee the raw `ARCH_GET_CPUID` system call
    /// can return faithfully and that permission cannot be revoked between
    /// that call and CPUID. For the glibc adapter the host must use initialized
    /// dynamic glibc (2.33+) and the authentic symbol in the base runtime;
    /// no custom CRT or interposition supplying untrusted data.
    ///
    /// This evidence can also authorize other safe consumers to bind a Rust
    /// leaf (including independent DQ or AES). All threads and CPUs which
    /// may ever execute any of these published kernels must
    /// have the applicable ISA and OS register state, including after
    /// affinity changes, hotplug, migration and inherited state after fork.
    /// The API grants no permission to call non-async-signal-safe code after
    /// a multithreaded fork. Otherwise use the safe initializer or build plan.
    pub unsafe fn initialize_on_qualified_host(source: HostProbe) -> Result<Self, InitError> {
        // SAFETY: The caller establishes the selected provider's preconditions.
        let profile = unsafe { Probe::initialize_host(source)? };
        // SAFETY: The provider has published under those host guarantees.
        Ok(unsafe { Self::qualified(profile) })
    }

    /// Enable operation-wise experimental kernels at their first full block.
    /// This is not a recommendation that wider kernels will be faster. It
    /// does not add eligibility or undo any previous restriction. On a
    /// baseline ISA it also opts bindings into the experimental loop.
    pub const fn with_candidates(mut self) -> Self {
        self.route = Route::Candidates;
        self
    }

    /// Narrow the capabilities of this copy. Repeated restrictions intersect.
    pub fn restrict(self, policy: Policy) -> Self {
        let profile = match (policy, self.plan.profile) {
            (Policy::ScalarOnly, _) => Profile::Scalar,
            (Policy::NoAvx512, Profile::Avx512F | Profile::Avx512Bw) => Profile::Avx2,
            #[cfg(all(
                feature = "runtime-dispatch",
                not(miri),
                target_arch = "x86_64",
                target_pointer_width = "64",
                target_endian = "little",
                target_abi = "",
                target_has_atomic = "32",
                target_os = "windows",
                target_vendor = "pc",
                any(target_env = "msvc", target_env = "gnu")
            ))]
            (Policy::NoAvx512, Profile::WindowsF) => Profile::WindowsAvx2,
            _ => return self,
        };
        // SAFETY: Both F and BW require the full AVX2 closure. The portable
        // profile has no hardware prerequisites.
        let mut restricted = unsafe { Self::qualified(profile) };
        if self.route == Route::Candidates {
            restricted.route = Route::Candidates;
        }
        restricted
    }

    /// Describe the complete-group path for this operation and element count.
    pub fn explain(self, op: Operation, n: usize) -> Selection {
        match op {
            Operation::FindByte => self.plan.find.describe(n, self.route),
            Operation::CountByte => self.plan.count.describe(n, self.route),
            Operation::BytesEqual => self.plan.equal.describe(n, self.route),
            Operation::FindU32 => self.plan.words.describe(n, self.route),
            Operation::XorInto => self.plan.xor.describe(n, self.route),
        }
    }

    /// First matching byte index.
    #[inline]
    pub fn find_byte(self, data: &[u8], key: u8) -> Option<usize> {
        let entry = self.plan.find.pick(data.len(), self.route);
        // SAFETY: The row only contains qualified functions.
        unsafe { (entry.run)(data, key) }
    }

    /// Number of matching bytes.
    #[inline]
    pub fn count_byte(self, data: &[u8], key: u8) -> usize {
        let entry = self.plan.count.pick(data.len(), self.route);
        // SAFETY: The row only contains qualified functions.
        unsafe { (entry.run)(data, key) }
    }

    /// First matching u32 index, in words, not bytes.
    #[inline]
    pub fn find_u32(self, data: &[u32], key: u32) -> Option<usize> {
        let entry = self.plan.words.pick(data.len(), self.route);
        // SAFETY: The row only contains qualified functions.
        unsafe { (entry.run)(data, key) }
    }

    /// Compare equal-length slices with early exit; not constant-time.
    #[inline]
    pub fn bytes_equal(self, a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let entry = self.plan.equal.pick(a.len(), self.route);
        // SAFETY: Qualified functions and matching lengths.
        unsafe { (entry.run)(a, b) }
    }

    /// XOR into the destination. A length mismatch leaves it unchanged.
    #[inline]
    pub fn xor_into(self, dst: &mut [u8], src: &[u8]) -> Result<(), LengthMismatch> {
        if dst.len() != src.len() {
            return Err(LengthMismatch);
        }
        let entry = self.plan.xor.pick(dst.len(), self.route);
        // SAFETY: Qualified functions; equal lengths and exclusive destination.
        unsafe { (entry.run)(dst, src) }
        Ok(())
    }

    /// Select a checked byte-search binding, independent of automatic cutoffs.
    pub fn bind_find(self, b: Backend) -> Result<FindByte, Unavailable> {
        self.plan
            .find
            .bind(b, self.route == Route::Candidates)
            .map(FindByte)
    }

    /// Select a checked byte-count binding.
    pub fn bind_count(self, b: Backend) -> Result<CountByte, Unavailable> {
        self.plan
            .count
            .bind(b, self.route == Route::Candidates)
            .map(CountByte)
    }

    /// Select a checked byte-equality binding.
    pub fn bind_equal(self, b: Backend) -> Result<EqualBytes, Unavailable> {
        self.plan
            .equal
            .bind(b, self.route == Route::Candidates)
            .map(EqualBytes)
    }

    /// Select a checked word-search binding.
    pub fn bind_find_u32(self, b: Backend) -> Result<FindU32, Unavailable> {
        self.plan
            .words
            .bind(b, self.route == Route::Candidates)
            .map(FindU32)
    }

    /// Select a checked XOR binding.
    pub fn bind_xor(self, b: Backend) -> Result<XorInto, Unavailable> {
        self.plan
            .xor
            .bind(b, self.route == Route::Candidates)
            .map(XorInto)
    }
}

macro_rules! binding {
    ($name:ident, $signature:ty, $unit:ident) => {
        #[doc = concat!("Checked ",stringify!($name)," binding. Short inputs still run portably.")]
        #[derive(Clone, Copy)]
        pub struct $name(&'static Entry<$signature>);

        impl $name {
            /// Explain the path, counting input elements.
            pub fn explain(self, n: usize) -> Selection {
                self.0.describe(Unit::$unit, n, Mode::Bound, None)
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

#[test]
fn automatic_threshold_does_not_change_eligibility_or_group_geometry() {
    fn scalar(_: &[u8], _: u8) -> usize {
        1
    }
    fn trial(_: &[u8], _: u8) -> usize {
        2
    }
    fn unpromoted(_: &[u8], _: u8) -> usize {
        3
    }
    let mut row = Row::new(Unit::Byte, scalar as fn(&[u8], u8) -> usize);
    assert!(row.baseline_only());
    row.add(Entry::new(Backend::Avx2, 32, Some(93), trial));
    assert!(!row.baseline_only());
    for n in [0, 31, 32, 92, 93, 94, usize::MAX] {
        let auto = row.describe(n, Route::Thresholds);
        let expected = if n >= 93 { 2 } else { 1 };
        assert_eq!((row.pick(n, Route::Thresholds).run)(&[], 0), expected);
        assert_eq!(auto.backend == Backend::Avx2, expected == 2);
        if n < 93 {
            let skip = auto.skipped.expect("not selected");
            assert_eq!(skip.threshold, Some(93));
            assert_eq!(
                skip.reason,
                if n < 32 {
                    Reason::Short
                } else {
                    Reason::BelowThreshold
                }
            );
        } else {
            assert_eq!(auto.tail, n % 32);
        }
    }
    row.add(Entry::new(Backend::Avx512Bw, 64, None, unpromoted));
    assert_eq!(
        row.describe(94, Route::Thresholds)
            .skipped
            .expect("unpromoted")
            .reason,
        Reason::Unpromoted
    );
    assert_eq!((row.pick(94, Route::Thresholds).run)(&[], 0), 2);
    assert_eq!((row.pick(94, Route::Candidates).run)(&[], 0), 3);
    assert_eq!(
        row.describe(94, Route::Candidates).backend,
        Backend::Avx512Bw
    );
    assert_eq!(row.describe(94, Route::Candidates).tail, 30);
    assert_eq!(row.describe(94, Route::Candidates).threshold, None);
}
