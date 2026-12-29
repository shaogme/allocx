use core::{
    mem::forget,
    sync::atomic::{AtomicU32, Ordering},
};

use crate::{BuildOnlyReason, Capabilities, InitSource, KernelClass, engine::Profile};

#[cfg(test)]
use crate::Policy;

#[cfg(test)]
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(all(test, not(miri)))]
use std::{sync::Barrier, thread};

const SSE2: u32 = (1 << 24) | (1 << 25) | (1 << 26);
// LLVM can fold reductions into POPCNT on the SSE4.2 feature chain.
const PRE_AVX: u32 = 1 | (1 << 9) | (1 << 19) | (1 << 20) | (1 << 23);
const SAVE_AVX: u32 = (1 << 26) | (1 << 27) | (1 << 28);
const AVX512_BASE: u32 = (1 << 12) | (1 << 29);
const AVX2: u32 = 1 << 5;
const F: u32 = 1 << 16;
const DQ: u32 = 1 << 17;
const AES: u32 = 1 << 25;
const BW: u32 = 1 << 30;

pub(crate) struct FeatureBits;

impl FeatureBits {
    pub(crate) const fn sse2() -> u32 {
        SSE2
    }

    pub(crate) const fn pre_avx() -> u32 {
        PRE_AVX
    }

    pub(crate) const fn save_avx() -> u32 {
        SAVE_AVX
    }

    pub(crate) const fn avx512_base() -> u32 {
        AVX512_BASE
    }

    pub(crate) const fn avx2() -> u32 {
        AVX2
    }

    pub(crate) const fn f() -> u32 {
        F
    }

    pub(crate) const fn dq() -> u32 {
        DQ
    }

    pub(crate) const fn aes() -> u32 {
        AES
    }

    pub(crate) const fn bw() -> u32 {
        BW
    }
}

// Keep the established finite source/profile identities separate from independent
// AES and DQ qualifications. Unknown/reserved combinations always fail closed.
const ID_MASK: u32 = 0xff;
const AES_PROOF: u32 = 1 << 8;
const DQ_PROOF: u32 = 1 << 9;

const COLD: u32 = 0;
const BUSY: u32 = 1;
const FAILED: u32 = 2;
const NO_PROBE: u32 = 3;
const NO_SCOPE: u32 = 4;
const NO_EVIDENCE: u32 = 5;
const HOST_REJECTED: u32 = 6;
const LOCAL: u32 = 8;
const GLIBC: u32 = 12;
const MUSL: u32 = 16;
const WINDOWS_AVX2: u32 = 20;
const WINDOWS_F: u32 = 21;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Grant {
    profile: Profile,
    source: InitSource,
    aes: bool,
    dq: bool,
}

impl Grant {
    pub(crate) const fn base(source: InitSource, profile: Profile) -> Self {
        Self {
            source,
            profile,
            aes: false,
            dq: false,
        }
    }

    pub(crate) const fn profile(self) -> Profile {
        self.profile
    }

    pub(crate) const fn source(self) -> InitSource {
        self.source
    }

    // The caller has already proved profile (including any OS register state)
    // and obtained the two feature words from one authorized observation.
    pub(crate) fn extended(source: InitSource, profile: Profile, ecx: u32, ebx: u32) -> Self {
        Self {
            aes: ecx & FeatureBits::aes() != 0,
            dq: matches!(profile, Profile::Avx512F | Profile::Avx512Bw)
                && ebx & FeatureBits::dq() != 0,
            ..Self::base(source, profile)
        }
    }

    pub(crate) fn capabilities(self) -> Capabilities {
        // The deployment floor is unconditional; add only *complete* classes.
        // In particular a restricted PF-backed Win32 leaf adds no Rust class.
        self.add_to(Capabilities::for_build())
    }

    fn add_to(self, mut caps: Capabilities) -> Capabilities {
        if self.source() == InitSource::Windows {
            return caps;
        }
        if matches!(
            self.profile,
            Profile::Sse2 | Profile::Avx2 | Profile::Avx512F | Profile::Avx512Bw
        ) {
            caps = caps.including(KernelClass::Sse2);
        }
        if matches!(
            self.profile,
            Profile::Avx2 | Profile::Avx512F | Profile::Avx512Bw
        ) {
            caps = caps.including(KernelClass::Avx2);
        }
        if matches!(self.profile, Profile::Avx512F | Profile::Avx512Bw) {
            caps = caps.including(KernelClass::Avx512F);
        }
        if self.profile() == Profile::Avx512Bw {
            caps = caps.including(KernelClass::Avx512FAndBw);
        }
        if self.dq {
            caps = caps.including(KernelClass::Avx512FAndDq);
        }
        if self.aes {
            caps = caps.including(KernelClass::AesXmm);
        }
        caps
    }
}

// Only finite table identities cross the publication boundary. A cache
// copy never depends on another thread completing a write after fork.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Sealed {
    Ready(Grant),
    BuildOnly(BuildOnlyReason),
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Cold,
    Busy,
    Sealed(Sealed),
}

pub(crate) struct Cache(AtomicU32);

struct Pending<'a>(&'a AtomicU32);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.store(FAILED, Ordering::Release);
    }
}

impl Cache {
    pub(crate) const fn new() -> Self {
        Self(AtomicU32::new(COLD))
    }

    #[inline]
    pub(crate) fn cold(&self) -> bool {
        self.0.load(Ordering::Acquire) == COLD
    }

    pub(crate) fn state(&self) -> State {
        Self::decode(self.0.load(Ordering::Acquire))
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Self {
        Self(AtomicU32::new(self.0.load(Ordering::Acquire)))
    }

    fn decode(id: u32) -> State {
        let extra = id & !ID_MASK;
        let id = id & ID_MASK;
        if extra & !(AES_PROOF | DQ_PROOF) != 0
            || (extra != 0 && !(LOCAL..=19).contains(&id))
            || (extra & DQ_PROOF != 0 && (id & 3) < 2)
        {
            return State::Sealed(Sealed::Failed);
        }
        let sealed = match id {
            COLD => return State::Cold,
            BUSY => return State::Busy,
            NO_PROBE => Sealed::BuildOnly(BuildOnlyReason::NotCompiled),
            NO_SCOPE => Sealed::BuildOnly(BuildOnlyReason::NoProcessGuarantee),
            NO_EVIDENCE => Sealed::BuildOnly(BuildOnlyReason::MissingPlatformEvidence),
            HOST_REJECTED => Sealed::BuildOnly(BuildOnlyReason::HostProbeRejected),
            LOCAL..=19 => {
                let source = match id & !3 {
                    LOCAL => InitSource::LocalCpuid,
                    GLIBC => InitSource::GlibcSnapshot,
                    _ => InitSource::MuslCpuid,
                };
                let profile = match id & 3 {
                    0 => Profile::Sse2,
                    1 => Profile::Avx2,
                    2 => Profile::Avx512F,
                    _ => Profile::Avx512Bw,
                };
                Sealed::Ready(Grant {
                    profile,
                    source,
                    aes: extra & AES_PROOF != 0,
                    dq: extra & DQ_PROOF != 0,
                })
            }
            WINDOWS_AVX2 | WINDOWS_F => Sealed::Ready(Grant {
                aes: false,
                dq: false,
                profile: if id == WINDOWS_F {
                    Profile::WindowsF
                } else {
                    Profile::WindowsAvx2
                },
                source: InitSource::Windows,
            }),
            _ => Sealed::Failed,
        };
        State::Sealed(sealed)
    }

    fn encode(sealed: Sealed) -> u32 {
        match sealed {
            Sealed::Failed => FAILED,
            Sealed::BuildOnly(reason) => match reason {
                BuildOnlyReason::NotCompiled => NO_PROBE,
                BuildOnlyReason::NoProcessGuarantee => NO_SCOPE,
                BuildOnlyReason::MissingPlatformEvidence => NO_EVIDENCE,
                BuildOnlyReason::HostProbeRejected => HOST_REJECTED,
            },
            Sealed::Ready(grant) => {
                if (grant.dq && !matches!(grant.profile, Profile::Avx512F | Profile::Avx512Bw))
                    || (grant.source == InitSource::Windows && (grant.aes || grant.dq))
                {
                    return FAILED;
                }
                if grant.source == InitSource::Windows {
                    return match grant.profile {
                        Profile::WindowsAvx2 => WINDOWS_AVX2,
                        Profile::WindowsF => WINDOWS_F,
                        _ => FAILED,
                    };
                }
                let source = match grant.source {
                    InitSource::LocalCpuid => LOCAL,
                    InitSource::GlibcSnapshot => GLIBC,
                    InitSource::MuslCpuid => MUSL,
                    InitSource::Windows => return FAILED,
                };
                let level = match grant.profile {
                    Profile::Sse2 => 0,
                    Profile::Avx2 => 1,
                    Profile::Avx512F => 2,
                    Profile::Avx512Bw => 3,
                    _ => return FAILED,
                };
                (source + level)
                    | if grant.aes { AES_PROOF } else { 0 }
                    | if grant.dq { DQ_PROOF } else { 0 }
            }
        }
    }

    pub(crate) fn publish(&self, detect: impl FnOnce() -> Sealed) -> Result<Sealed, State> {
        if let Err(id) = self
            .0
            .compare_exchange(COLD, BUSY, Ordering::AcqRel, Ordering::Acquire)
        {
            return Err(Self::decode(id));
        }
        let pending = Pending(&self.0);
        let sealed = detect();
        let id = Self::encode(sealed);
        forget(pending);
        self.0.store(id, Ordering::Release);
        // Return exactly the record readers can observe, even if a
        // provider has attempted an unsupported source/table pair.
        match Self::decode(id) {
            State::Sealed(record) => Ok(record),
            state => Err(state),
        }
    }

    // Each callback is evaluated only after authorization to read it.
    pub(crate) fn classify(
        source: InitSource,
        max_leaf: u32,
        signature: impl FnOnce() -> (u32, u32),
        extended: impl FnOnce() -> u32,
        xcr: impl FnOnce() -> u64,
    ) -> Option<Grant> {
        if max_leaf < 1 {
            return None;
        }
        let (ecx, edx) = signature();
        if edx & FeatureBits::sse2() != FeatureBits::sse2() {
            return None;
        }
        let narrow = Grant::extended(source, Profile::Sse2, ecx, 0);
        if max_leaf < 7
            || ecx & (FeatureBits::pre_avx() | FeatureBits::save_avx())
                != FeatureBits::pre_avx() | FeatureBits::save_avx()
        {
            return Some(narrow);
        }
        let ebx = extended();
        if ebx & FeatureBits::avx2() == 0 {
            return Some(narrow);
        }
        let state = xcr();
        if state & 0x06 != 0x06 {
            return Some(narrow);
        }
        let profile = if state & 0xe6 != 0xe6
            || ebx & FeatureBits::f() == 0
            || ecx & FeatureBits::avx512_base() != FeatureBits::avx512_base()
        {
            Profile::Avx2
        } else if ebx & FeatureBits::bw() == 0 {
            Profile::Avx512F
        } else {
            Profile::Avx512Bw
        };
        Some(Grant::extended(source, profile, ecx, ebx))
    }
}

#[test]
fn raw_evidence_does_not_evaluate_unauthorized_callbacks() {
    let all = u32::MAX;
    fn levels(
        max_leaf: u32,
        signature: impl FnOnce() -> (u32, u32),
        extended: impl FnOnce() -> u32,
        xcr: impl FnOnce() -> u64,
    ) -> Option<Profile> {
        Cache::classify(InitSource::LocalCpuid, max_leaf, signature, extended, xcr)
            .map(|g| g.profile)
    }
    let check = |one, seven, state| levels(7, || (one, all), || seven, || state);
    assert_eq!(levels(0, || panic!(), || panic!(), || panic!()), None);
    assert_eq!(
        levels(6, || (all, all), || panic!(), || panic!()),
        Some(Profile::Sse2)
    );
    for bit in [24, 25, 26] {
        assert_eq!(
            levels(7, || (all, all ^ (1 << bit)), || panic!(), || panic!()),
            None
        );
    }
    for bit in [0, 9, 19, 20, 23, 26, 27, 28] {
        assert_eq!(
            levels(7, || (all ^ (1 << bit), all), || panic!(), || panic!()),
            Some(Profile::Sse2)
        );
    }
    for bit in [1, 2] {
        assert_eq!(check(all, all, 0xe6 ^ (1 << bit)), Some(Profile::Sse2));
    }
    for bit in [5, 6, 7] {
        assert_eq!(check(all, all, 0xe6 ^ (1 << bit)), Some(Profile::Avx2));
    }
    for bit in [12, 29] {
        assert_eq!(check(all ^ (1 << bit), all, 0xe6), Some(Profile::Avx2));
    }
    assert_eq!(
        levels(7, || (all, all), || all & !FeatureBits::avx2(), || panic!()),
        Some(Profile::Sse2)
    );
    assert_eq!(
        check(all, all & !FeatureBits::f(), 0xe6),
        Some(Profile::Avx2)
    );
    assert_eq!(
        check(all, all & !FeatureBits::bw(), 0xe6),
        Some(Profile::Avx512F)
    );
    assert_eq!(check(all, all, 0xe6), Some(Profile::Avx512Bw));
}

#[test]
fn reentry_failure_and_inherited_states_are_nonblocking() {
    let cache = Cache::new();
    assert!(cache.cold());
    assert!(cache.snapshot().cold());
    let reason = Sealed::BuildOnly(BuildOnlyReason::NoProcessGuarantee);
    assert_eq!(
        cache.publish(|| {
            assert_eq!(cache.state(), State::Busy);
            assert_eq!(cache.publish(|| panic!("reentry")), Err(State::Busy));
            let orphan = cache.snapshot();
            assert_eq!(orphan.publish(|| panic!("orphaned fork")), Err(State::Busy));
            reason
        }),
        Ok(reason)
    );
    assert_eq!(
        cache.snapshot().publish(|| panic!("sealed build floor")),
        Err(State::Sealed(reason))
    );

    let failed = Cache::new();
    assert!(
        catch_unwind(AssertUnwindSafe(
            || failed.publish(|| panic!("probe unwind"))
        ))
        .is_err()
    );
    assert_eq!(
        failed.snapshot().publish(|| panic!("failed probe retry")),
        Err(State::Sealed(Sealed::Failed))
    );
}

#[test]
#[cfg(not(miri))]
fn exactly_one_initializer_owns_a_shared_cache() {
    let cache = Cache::new();
    let count = AtomicU32::new(0);
    let start = Barrier::new(16);
    let grant = Sealed::Ready(Grant::base(InitSource::Windows, Profile::WindowsF));
    thread::scope(|threads| {
        for _ in 0..16 {
            threads.spawn(|| {
                start.wait();
                let result = cache.publish(|| {
                    count.fetch_add(1, Ordering::Relaxed);
                    grant
                });
                assert!(
                    result == Ok(grant)
                        || result == Err(State::Busy)
                        || result == Err(State::Sealed(grant))
                );
            });
        }
    });
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(cache.snapshot().state(), State::Sealed(grant));
}

#[test]
fn only_closed_source_and_plan_pairs_can_be_published() {
    let sources = [
        InitSource::LocalCpuid,
        InitSource::GlibcSnapshot,
        InitSource::MuslCpuid,
        InitSource::Windows,
    ];
    let plans = [
        Profile::Sse2,
        Profile::Avx2,
        Profile::Avx512F,
        Profile::Avx512Bw,
        Profile::WindowsAvx2,
        Profile::WindowsF,
        Profile::Scalar,
        Profile::Neon,
    ];
    for (i, source) in sources.into_iter().enumerate() {
        for (j, profile) in plans.into_iter().enumerate() {
            let value = Sealed::Ready(Grant::base(source, profile));
            let expected = if (i < 3 && j < 4) || (i == 3 && (4..=5).contains(&j)) {
                value
            } else {
                Sealed::Failed
            };
            let cache = Cache::new();
            assert_eq!(cache.publish(|| value), Ok(expected));
            assert_eq!(cache.state(), State::Sealed(expected));
        }
    }
}

#[test]
#[cfg(all(target_os = "linux", not(miri)))]
fn actual_fork_preserves_only_the_single_published_word() {
    unsafe extern "C" {
        fn fork() -> i32;
        fn _exit(status: i32) -> !;
        fn waitpid(pid: i32, status: *mut i32, flags: i32) -> i32;
    }
    fn child(check: impl FnOnce() -> bool) {
        // SAFETY: On the child path only lock-free operations on inherited
        // atomic words and _exit are used. No Rust unwinding or allocation.
        let pid = unsafe { fork() };
        if pid == 0 {
            unsafe { _exit(if check() { 0 } else { 1 }) };
        }
        assert!(pid > 0);
        let mut status = 0;
        // SAFETY: Valid writable status for this direct child.
        assert_eq!(unsafe { waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0);
    }
    let cold = Cache::new();
    child(|| cold.cold() && cold.publish(|| Sealed::Failed) == Ok(Sealed::Failed));
    assert!(cold.cold());
    let ready = Sealed::Ready(Grant::base(InitSource::LocalCpuid, Profile::Sse2));
    assert_eq!(
        cold.publish(|| {
            child(|| {
                cold.state() == State::Busy && cold.publish(|| Sealed::Failed) == Err(State::Busy)
            });
            ready
        }),
        Ok(ready)
    );
    child(|| cold.state() == State::Sealed(ready));
    let other = Cache::new();
    assert_eq!(other.publish(|| Sealed::Failed), Ok(Sealed::Failed));
    child(|| other.state() == State::Sealed(Sealed::Failed));
}

#[test]
fn extended_proofs_are_independent_and_published_atomically() {
    for aes in [false, true] {
        for dq in [false, true] {
            for bw in [false, true] {
                let one = FeatureBits::pre_avx()
                    | FeatureBits::save_avx()
                    | FeatureBits::avx512_base()
                    | if aes { FeatureBits::aes() } else { 0 };
                let seven = FeatureBits::avx2()
                    | FeatureBits::f()
                    | if dq { FeatureBits::dq() } else { 0 }
                    | if bw { FeatureBits::bw() } else { 0 };
                let prove = |src, ecx, ebx, state| {
                    let grant =
                        Cache::classify(src, 7, || (ecx, FeatureBits::sse2()), || ebx, || state)
                            .expect("valid x86-64 FeatureBits::sse2() evidence");
                    let cache = Cache::new();
                    let sealed = Sealed::Ready(grant);
                    assert_eq!(cache.publish(|| sealed), Ok(sealed));
                    assert_eq!(cache.snapshot().state(), State::Sealed(sealed));
                    assert_eq!(
                        grant.capabilities(),
                        grant.add_to(Capabilities::for_build())
                    );
                    // Use an empty synthetic floor so a native build's features do
                    // not obscure missing evidence. No simulated ISA is executed.
                    grant.add_to(Capabilities::scalar())
                };
                for src in [InitSource::LocalCpuid, InitSource::MuslCpuid] {
                    let c = prove(src, one, seven, 0xe6);
                    assert!(c.supports(KernelClass::Sse2));
                    assert!(c.supports(KernelClass::Avx2));
                    assert!(c.supports(KernelClass::Avx512F));
                    assert_eq!(c.supports(KernelClass::Avx512FAndDq), dq);
                    assert_eq!(c.supports(KernelClass::Avx512FAndBw), bw);
                    assert_eq!(c.supports(KernelClass::AesXmm), aes);
                    let restricted = c.restrict(Policy::NoAvx512);
                    assert!(restricted.supports(KernelClass::Avx2));
                    assert_eq!(restricted.supports(KernelClass::AesXmm), aes);
                    assert!(!restricted.supports(KernelClass::Avx512FAndDq));
                    assert!(!restricted.supports(KernelClass::Avx512FAndBw));
                    assert!(!restricted.supports(KernelClass::Avx512F));
                    assert_eq!(
                        restricted.restrict(Policy::ScalarOnly),
                        Capabilities::scalar()
                    );
                    // DQ is usable only with the entire F closure, *not* merely leaf 7.DQ.
                    for narrow in [
                        prove(src, one, seven & !FeatureBits::f(), 0xe6),
                        prove(src, one, seven, 0x06),
                        prove(src, one & !(1 << 29), seven, 0xe6),
                    ] {
                        assert!(!narrow.supports(KernelClass::Avx512FAndDq));
                        assert!(!narrow.supports(KernelClass::Avx512FAndBw));
                        assert_eq!(narrow.supports(KernelClass::AesXmm), aes);
                    }
                    // No YMM state is needed for AES-XMM on this XMM-qualified host.
                    let xmm = prove(src, one & !FeatureBits::save_avx(), seven, 0);
                    assert_eq!(xmm.supports(KernelClass::AesXmm), aes);
                    assert!(!xmm.supports(KernelClass::Avx2));
                }
            }
        }
    }
}

#[test]
fn unsupported_publication_words_and_restricted_leaves_never_grant_a_rust_isa() {
    for id in [
        COLD | AES_PROOF,
        HOST_REJECTED | DQ_PROOF,
        LOCAL | DQ_PROOF,
        (GLIBC + 1) | DQ_PROOF,
        WINDOWS_F | DQ_PROOF,
        WINDOWS_AVX2 | AES_PROOF,
        (MUSL + 3) | (1 << 31),
        255,
    ] {
        assert_eq!(Cache::decode(id), State::Sealed(Sealed::Failed));
    }
    for profile in [Profile::WindowsF, Profile::WindowsAvx2] {
        let grant = Grant::base(InitSource::Windows, profile);
        assert_eq!(grant.capabilities(), Capabilities::for_build());
        assert_eq!(grant.add_to(Capabilities::scalar()), Capabilities::scalar());
    }
}
