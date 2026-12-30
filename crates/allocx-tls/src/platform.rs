use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use allocx_core::{BackendDomain, BackendError};

use crate::TlsError;
use allocx_sys::{TlsDestructor, TlsKey};

#[cfg(target_os = "windows")]
use core::{
    ffi::c_void,
    ptr::{self, NonNull},
};

const EMPTY: u8 = 0;
const INITIALIZING: u8 = 1;
const READY: u8 = 2;
const POISONED: u8 = 3;

/// A process-lifetime index. Creation is shared; waiting, callbacks and
/// interpretation of a missing value belong to the two distinct owners.
pub(super) struct NativeKey {
    state: AtomicU8,
    index: AtomicU32,
}

impl NativeKey {
    pub(super) const fn new() -> Self {
        Self {
            state: AtomicU8::new(EMPTY),
            index: AtomicU32::new(0),
        }
    }

    pub(super) fn published(&self) -> Result<Option<TlsKey>, TlsError> {
        match self.state.load(Ordering::Acquire) {
            EMPTY => Ok(None),
            INITIALIZING => Err(TlsError::Reentrant),
            READY => Ok(Some(self.index(Ordering::Relaxed))),
            _ => Err(TlsError::Poisoned),
        }
    }

    // Do not wait here: a static binding must reject concurrent entry.
    // The creator is a non-unwinding native call, not a user callback.
    pub(super) fn initialize(
        &self,
        create: impl FnOnce() -> Result<TlsKey, BackendError>,
    ) -> Result<TlsKey, TlsError> {
        match self
            .state
            .compare_exchange(EMPTY, INITIALIZING, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {}
            Err(READY) => return Ok(self.index(Ordering::Relaxed)),
            Err(INITIALIZING) => return Err(TlsError::Reentrant),
            Err(_) => return Err(TlsError::Poisoned),
        }
        match create() {
            Ok(index) => {
                self.index.store(index.bits(), Ordering::Relaxed);
                self.state.store(READY, Ordering::Release);
                Ok(index)
            }
            Err(error) => {
                self.state.store(EMPTY, Ordering::Release);
                Err(TlsError::KeyCreation(error))
            }
        }
    }

    pub(super) fn poison(&self) {
        self.state.store(POISONED, Ordering::Release);
    }

    pub(super) fn poisoned(&self) -> bool {
        self.state.load(Ordering::Acquire) == POISONED
    }

    // Only an existing state/guard calls this, also after poisoning.
    pub(super) fn cleanup_index(&self) -> TlsKey {
        self.index(Ordering::Acquire)
    }

    fn index(&self, order: Ordering) -> TlsKey {
        // SAFETY: After READY, the index came from the sole successful creator;
        // cleanup is reached only with an existing state/guard. Poison does not free it.
        unsafe { TlsKey::from_bits(self.index.load(order)) }
    }

    pub(super) fn create(callback: TlsDestructor) -> Result<TlsKey, BackendError> {
        // SAFETY: Both owners use a process-lifetime monomorphized callback. Neither
        // frees the key, nor relies on unwinding across the native callback ABI.
        unsafe { TlsKey::create(callback) }.map_err(Self::error)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(super) fn error(code: i32) -> BackendError {
        BackendError::new(BackendDomain::posix_errno(), code)
    }

    #[cfg(target_os = "windows")]
    pub(super) fn error(code: u32) -> BackendError {
        BackendError::new(BackendDomain::windows_last_error(), code.cast_signed())
    }

    #[cfg(target_os = "windows")]
    pub(super) fn fls_binding(
        result: Result<NonNull<c_void>, u32>,
    ) -> Result<*mut c_void, BackendError> {
        // Only a private, permanently allocated key makes 87 evidence of a fresh
        // fiber without FLS storage. A null observation never proves detachment.
        const ERROR_INVALID_PARAMETER: u32 = 87;
        match result {
            Ok(hit) => Ok(hit.as_ptr()),
            Err(0 | ERROR_INVALID_PARAMETER) => Ok(ptr::null_mut()),
            Err(code) => Err(Self::error(code)),
        }
    }
}

#[test]
fn poisoning_closes_entry_but_preserves_the_published_cleanup_index() {
    use core::ffi::c_void;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe extern "C" fn unused(_: *mut c_void) {}
    #[cfg(target_os = "windows")]
    unsafe extern "system" fn unused(_: *mut c_void) {}

    let key = NativeKey::new();
    let created = key
        .initialize(|| NativeKey::create(unused))
        .expect("private live key");
    assert_eq!(
        key.initialize(|| panic!("cannot register twice")),
        Ok(created)
    );
    key.poison();
    assert_eq!(key.published(), Err(TlsError::Poisoned));
    assert_eq!(
        key.initialize(|| panic!("poison is final")),
        Err(TlsError::Poisoned)
    );
    assert_eq!(key.cleanup_index(), created);
}

#[cfg(target_os = "windows")]
#[test]
fn binding_classifies_null_only_for_a_live_private_index() {
    let hit = NonNull::<u8>::dangling().cast();
    assert_eq!(NativeKey::fls_binding(Ok(hit)), Ok(hit.as_ptr()));
    for absent in [0, 87] {
        assert_eq!(NativeKey::fls_binding(Err(absent)), Ok(ptr::null_mut()));
    }
    for fault in [1, 0x8000_0000, u32::MAX] {
        assert_eq!(
            NativeKey::fls_binding(Err(fault)),
            Err(BackendError::new(
                BackendDomain::windows_last_error(),
                fault.cast_signed()
            ))
        );
    }
}
