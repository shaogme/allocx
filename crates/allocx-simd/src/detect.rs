//! A finite profile, not a feature bitmask. A cold reader does not
//! initiate probing, and a racing reader never waits for the writer.

#[cfg(all(
    target_has_atomic = "8",
    any(
        test,
        all(
            feature = "runtime-dispatch",
            not(miri),
            target_arch = "x86_64",
            any(
                all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
                all(target_os = "windows", any(target_env = "msvc", target_env = "gnu"))
            )
        )
    )
))]
mod publication;

use crate::engine::{Backend, InitError};

#[cfg(all(
    feature = "runtime-dispatch",
    not(miri),
    target_arch = "x86_64",
    target_has_atomic = "8",
    any(
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
        all(target_os = "windows", any(target_env = "msvc", target_env = "gnu"))
    )
))]
use core::arch::x86_64::{__cpuid_count, _xgetbv};

#[cfg(all(test, not(miri), target_has_atomic = "8"))]
use core::sync::atomic::{AtomicU8, Ordering};
#[cfg(all(test, not(miri), target_has_atomic = "8"))]
use std::{sync::Barrier, thread};

#[cfg(all(test, target_has_atomic = "8"))]
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(all(
    target_has_atomic = "8",
    any(
        test,
        all(
            feature = "runtime-dispatch",
            not(miri),
            target_arch = "x86_64",
            any(
                all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
                all(target_os = "windows", any(target_env = "msvc", target_env = "gnu"))
            )
        )
    )
))]
use publication::Cache;

pub(crate) struct Probe;

#[cfg(all(
    feature = "runtime-dispatch",
    not(miri),
    target_arch = "x86_64",
    target_has_atomic = "8",
    any(
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
        all(target_os = "windows", any(target_env = "msvc", target_env = "gnu"))
    )
))]
static PROCESS: Cache = Cache::new();

#[cfg(all(
    feature = "runtime-dispatch",
    not(miri),
    target_arch = "x86_64",
    target_has_atomic = "8",
    any(
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
        all(target_os = "windows", any(target_env = "msvc", target_env = "gnu"))
    )
))]
impl Probe {
    pub(crate) fn ready() -> Option<Backend> {
        PROCESS.ready()
    }

    pub(crate) unsafe fn initialize() -> Result<Backend, InitError> {
        PROCESS.publish(|| {
            let max = __cpuid_count(0, 0).eax;
            Cache::classify(
                max,
                || {
                    let leaf = __cpuid_count(1, 0);
                    (leaf.ecx, leaf.edx)
                },
                || __cpuid_count(7, 0).ebx,
                || {
                    // SAFETY: classify checked XSAVE, OSXSAVE and AVX. The host
                    // has guaranteed access to the detector on this thread.
                    unsafe { _xgetbv(0) }
                },
            )
        })
    }
}

#[cfg(not(all(
    feature = "runtime-dispatch",
    not(miri),
    target_arch = "x86_64",
    target_has_atomic = "8",
    any(
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
        all(target_os = "windows", any(target_env = "msvc", target_env = "gnu"))
    )
)))]
impl Probe {
    pub(crate) fn ready() -> Option<Backend> {
        None
    }

    pub(crate) unsafe fn initialize() -> Result<Backend, InitError> {
        Err(InitError::Unavailable)
    }
}

#[test]
#[cfg(target_has_atomic = "8")]
fn synthetic_snapshots_do_not_produce_handles() {
    let all = u32::MAX;
    let check = |one, seven, state| Cache::classify(7, || (one, all), || seven, || state);
    assert_eq!(
        Cache::classify(0, || panic!(), || panic!(), || panic!()),
        Err(InitError::Failed)
    );
    assert_eq!(
        Cache::classify(6, || (all, all), || panic!(), || panic!()),
        Ok(Backend::Sse2)
    );
    assert_eq!(
        Cache::classify(7, || (all, 0), || panic!(), || panic!()),
        Err(InitError::Failed)
    );
    for bit in [24, 25, 26] {
        assert_eq!(
            Cache::classify(7, || (all, all ^ (1 << bit)), || panic!(), || panic!()),
            Err(InitError::Failed)
        );
    }
    for bit in [0, 9, 19, 20, 23, 26, 27, 28] {
        assert_eq!(
            Cache::classify(7, || (all ^ (1 << bit), all), || panic!(), || panic!()),
            Ok(Backend::Sse2)
        );
    }
    for bit in [1, 2] {
        assert_eq!(check(all, all, 0xe6 ^ (1 << bit)), Ok(Backend::Sse2));
    }
    for bit in [5, 6, 7] {
        assert_eq!(check(all, all, 0xe6 ^ (1 << bit)), Ok(Backend::Avx2));
    }
    for bit in [12, 29] {
        assert_eq!(check(all ^ (1 << bit), all, 0xe6), Ok(Backend::Avx2));
    }
    assert_eq!(check(all, all ^ (1 << 5), 0xe6), Ok(Backend::Sse2));
    assert_eq!(check(all, all ^ (1 << 16), 0xe6), Ok(Backend::Avx2));
    assert_eq!(check(all, all ^ (1 << 30), 0xe6), Ok(Backend::Avx512F));
    assert_eq!(check(all, all, 0xe6), Ok(Backend::Avx512Bw));
}

#[test]
#[cfg(target_has_atomic = "8")]
fn reentry_and_failure_are_nonblocking() {
    let cache = Cache::new();
    assert!(cache.ready().is_none());
    let result = cache.publish(|| {
        assert!(cache.ready().is_none());
        assert_eq!(cache.publish(|| panic!()), Err(InitError::Busy));
        Err(InitError::Failed)
    });
    assert_eq!(result, Err(InitError::Failed));
    assert_eq!(cache.publish(|| panic!()), Err(InitError::Failed));
    let cache = Cache::new();
    assert!(
        catch_unwind(AssertUnwindSafe(
            || cache.publish(|| panic!("test probe panic"))
        ))
        .is_err()
    );
    assert_eq!(cache.publish(|| panic!()), Err(InitError::Failed));
    let cache = Cache::new();
    assert_eq!(cache.publish(|| Ok(Backend::Avx2)), Ok(Backend::Avx2));
    assert_eq!(cache.publish(|| panic!()), Ok(Backend::Avx2));
    assert_eq!(cache.ready(), Some(Backend::Avx2));
}

#[test]
#[cfg(all(not(miri), target_has_atomic = "8"))]
fn only_one_hardware_reader() {
    let cache = Cache::new();
    let count = AtomicU8::new(0);
    let start = Barrier::new(8);
    thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                start.wait();
                let r = cache.publish(|| {
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(Backend::Sse2)
                });
                assert!(matches!(r, Ok(Backend::Sse2) | Err(InitError::Busy)));
            });
        }
    });
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(cache.ready(), Some(Backend::Sse2));
}
