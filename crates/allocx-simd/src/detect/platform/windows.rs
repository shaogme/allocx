#[cfg(target_os = "windows")]
use allocx_sys::cpu::{ProcessorFeature, Windows as System};

use crate::engine::Profile;

const AMD64: u16 = 0x8664;
const YMM: u64 = 0x06;
const ZMM: u64 = 0xe6;

pub(crate) struct Windows;

impl Windows {
    #[cfg(target_os = "windows")]
    pub(crate) fn profile() -> Option<Profile> {
        System::inspect(|system| {
            if !Self::native(system.machines().ok())
                || !system.feature(ProcessorFeature::Xsave)
                || !system.feature(ProcessorFeature::Avx)
                || !system.feature(ProcessorFeature::Avx2)
            {
                return None;
            }
            let state = system.enabled_xstate().ok()?;
            let all_threads_zmm = state & ZMM == ZMM
                && system.feature(ProcessorFeature::Avx512F)
                && Self::uniform(system.optional_xstate_exports().ok(), || {
                    let version = system.version().ok()?;
                    Some([version.major, version.minor, version.build])
                });
            Self::level(state, all_threads_zmm)
        })
        .ok()
        .flatten()
    }

    fn native(machines: Option<(u16, u16)>) -> bool {
        machines == Some((0, AMD64))
    }

    fn uniform(optional_exports: Option<bool>, version: impl FnOnce() -> Option<[u32; 3]>) -> bool {
        // Before optional XState the global mask applies to every thread.
        // Missing evidence is not evidence of the older OS semantics.
        optional_exports == Some(false) && matches!(version(), Some([10, 0, 19041..=19045]))
    }

    fn level(state: u64, all_threads_zmm: bool) -> Option<Profile> {
        if state & YMM != YMM {
            None
        } else if state & ZMM == ZMM && all_threads_zmm {
            Some(Profile::WindowsF)
        } else {
            Some(Profile::WindowsAvx2)
        }
    }
}

#[test]
fn native_and_state_are_independent_gates() {
    assert!(Windows::native(Some((0, AMD64))));
    assert!(!Windows::native(None));
    assert!(!Windows::native(Some((AMD64, 0xaa64))));
    assert!(!Windows::native(Some((0, 0xaa64))));
    assert_eq!(Windows::level(ZMM, false), Some(Profile::WindowsAvx2));
    assert_eq!(Windows::level(ZMM, true), Some(Profile::WindowsF));
    for bit in [1, 2] {
        assert_eq!(Windows::level(ZMM ^ (1 << bit), true), None);
    }
    for bit in [5, 6, 7] {
        assert_eq!(
            Windows::level(ZMM ^ (1 << bit), true),
            Some(Profile::WindowsAvx2)
        );
    }
}

#[test]
fn optional_xstate_exports_and_missing_or_unreviewed_versions_prevent_wide_grants() {
    for exports in [None, Some(true)] {
        assert!(!Windows::uniform(exports, || panic!(
            "unnecessary version query"
        )));
    }
    for version in [None, Some([10, 1, 19041]), Some([10, 0, 22000])] {
        assert!(!Windows::uniform(Some(false), || version));
    }
    for build in 19041..=19045 {
        assert!(Windows::uniform(Some(false), || Some([10, 0, build])));
    }
}
