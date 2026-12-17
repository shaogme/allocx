use core::{
    mem::forget,
    sync::atomic::{AtomicU8, Ordering},
};

use crate::{BuildOnlyReason, InitSource, engine::Profile};

#[cfg(test)]
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(all(test, not(miri)))]
use std::{sync::Barrier, thread};

pub(crate) const SSE2: u32 = (1 << 24) | (1 << 25) | (1 << 26);
// LLVM can fold reductions into POPCNT on the SSE4.2 feature chain.
pub(crate) const PRE_AVX: u32 = 1 | (1 << 9) | (1 << 19) | (1 << 20) | (1 << 23);
pub(crate) const SAVE_AVX: u32 = (1 << 26) | (1 << 27) | (1 << 28);
pub(crate) const AVX512_BASE: u32 = (1 << 12) | (1 << 29);
pub(crate) const AVX2: u32 = 1 << 5;
pub(crate) const F: u32 = 1 << 16;
pub(crate) const BW: u32 = 1 << 30;

const COLD: u8 = 0;
const BUSY: u8 = 1;
const FAILED: u8 = 2;
const NO_PROBE: u8 = 3;
const NO_SCOPE: u8 = 4;
const NO_EVIDENCE: u8 = 5;
const HOST_REJECTED: u8 = 6;
const LOCAL: u8 = 8;
const GLIBC: u8 = 12;
const MUSL: u8 = 16;
const WINDOWS_AVX2: u8 = 20;
const WINDOWS_F: u8 = 21;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Grant {
    pub(crate) profile: Profile,
    pub(crate) source: InitSource,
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

    #[inline]
    pub(crate) fn cold(&self) -> bool {
        self.0.load(Ordering::Acquire) == COLD
    }

    pub(crate) fn state(&self) -> State {
        Self::decode(self.0.load(Ordering::Acquire))
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Self {
        Self(AtomicU8::new(self.0.load(Ordering::Acquire)))
    }

    fn decode(id: u8) -> State {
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
                Sealed::Ready(Grant { profile, source })
            }
            WINDOWS_AVX2 | WINDOWS_F => Sealed::Ready(Grant {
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

    fn encode(sealed: Sealed) -> u8 {
        match sealed {
            Sealed::Failed => FAILED,
            Sealed::BuildOnly(reason) => match reason {
                BuildOnlyReason::NotCompiled => NO_PROBE,
                BuildOnlyReason::NoProcessGuarantee => NO_SCOPE,
                BuildOnlyReason::MissingPlatformEvidence => NO_EVIDENCE,
                BuildOnlyReason::HostProbeRejected => HOST_REJECTED,
            },
            Sealed::Ready(grant) => {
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
                source + level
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
        max_leaf: u32,
        signature: impl FnOnce() -> (u32, u32),
        extended: impl FnOnce() -> u32,
        xcr: impl FnOnce() -> u64,
    ) -> Option<Profile> {
        if max_leaf < 1 {
            return None;
        }
        let (ecx, edx) = signature();
        if edx & SSE2 != SSE2 {
            return None;
        }
        if max_leaf < 7 || ecx & (PRE_AVX | SAVE_AVX) != PRE_AVX | SAVE_AVX {
            return Some(Profile::Sse2);
        }
        let ebx = extended();
        if ebx & AVX2 == 0 {
            return Some(Profile::Sse2);
        }
        let state = xcr();
        if state & 0x06 != 0x06 {
            return Some(Profile::Sse2);
        }
        if state & 0xe6 != 0xe6 || ebx & F == 0 || ecx & AVX512_BASE != AVX512_BASE {
            return Some(Profile::Avx2);
        }
        if ebx & BW == 0 {
            Some(Profile::Avx512F)
        } else {
            Some(Profile::Avx512Bw)
        }
    }
}

#[test]
fn raw_evidence_does_not_evaluate_unauthorized_callbacks() {
    let all = u32::MAX;
    let check = |one, seven, state| Cache::classify(7, || (one, all), || seven, || state);
    assert_eq!(
        Cache::classify(0, || panic!(), || panic!(), || panic!()),
        None
    );
    assert_eq!(
        Cache::classify(6, || (all, all), || panic!(), || panic!()),
        Some(Profile::Sse2)
    );
    for bit in [24, 25, 26] {
        assert_eq!(
            Cache::classify(7, || (all, all ^ (1 << bit)), || panic!(), || panic!()),
            None
        );
    }
    for bit in [0, 9, 19, 20, 23, 26, 27, 28] {
        assert_eq!(
            Cache::classify(7, || (all ^ (1 << bit), all), || panic!(), || panic!()),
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
        Cache::classify(7, || (all, all), || all & !AVX2, || panic!()),
        Some(Profile::Sse2)
    );
    assert_eq!(check(all, all & !F, 0xe6), Some(Profile::Avx2));
    assert_eq!(check(all, all & !BW, 0xe6), Some(Profile::Avx512F));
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
    let count = AtomicU8::new(0);
    let start = Barrier::new(16);
    let grant = Sealed::Ready(Grant {
        profile: Profile::WindowsF,
        source: InitSource::Windows,
    });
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
            let value = Sealed::Ready(Grant { profile, source });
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
fn actual_fork_preserves_only_the_single_published_byte() {
    unsafe extern "C" {
        fn fork() -> i32;
        fn _exit(status: i32) -> !;
        fn waitpid(pid: i32, status: *mut i32, flags: i32) -> i32;
    }
    fn child(check: impl FnOnce() -> bool) {
        // SAFETY: On the child path only lock-free operations on inherited
        // atomic bytes and _exit are used. No Rust unwinding or allocation.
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
    let ready = Sealed::Ready(Grant {
        profile: Profile::Sse2,
        source: InitSource::LocalCpuid,
    });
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
