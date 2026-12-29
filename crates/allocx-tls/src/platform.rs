use core::{
    ffi::c_void,
    sync::atomic::{AtomicU8, AtomicU32, Ordering},
};

use allocx_core::{BackendDomain, BackendError};

use crate::TlsError;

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

    pub(super) fn published(&self) -> Result<Option<u32>, TlsError> {
        match self.state.load(Ordering::Acquire) {
            EMPTY => Ok(None),
            INITIALIZING => Err(TlsError::Reentrant),
            READY => Ok(Some(self.index.load(Ordering::Relaxed))),
            _ => Err(TlsError::Poisoned),
        }
    }

    // Do not wait here: a static binding must reject concurrent entry.
    // The creator is a non-unwinding native call, not a user callback.
    pub(super) fn initialize(
        &self,
        create: impl FnOnce() -> Result<u32, BackendError>,
    ) -> Result<u32, TlsError> {
        match self
            .state
            .compare_exchange(EMPTY, INITIALIZING, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {}
            Err(READY) => return Ok(self.index.load(Ordering::Relaxed)),
            Err(INITIALIZING) => return Err(TlsError::Reentrant),
            Err(_) => return Err(TlsError::Poisoned),
        }
        match create() {
            Ok(index) => {
                self.index.store(index, Ordering::Relaxed);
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
    pub(super) fn cleanup_index(&self) -> u32 {
        self.index.load(Ordering::Acquire)
    }
}

#[cfg(target_os = "linux")]
#[link(name = "c")]
#[link(name = "pthread")]
unsafe extern "C" {
    fn pthread_key_create(
        key: *mut u32,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> i32;
    fn pthread_getspecific(key: u32) -> *mut c_void;
    fn pthread_setspecific(key: u32, value: *const c_void) -> i32;
}

// Bionic's pthread_key_t is signed, unlike the Linux libc typedef.
// Store the opaque key's bit pattern in the shared AtomicU32 descriptor.
#[cfg(target_os = "android")]
#[link(name = "c")]
unsafe extern "C" {
    fn pthread_key_create(
        key: *mut i32,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> i32;
    fn pthread_getspecific(key: i32) -> *mut c_void;
    fn pthread_setspecific(key: i32, value: *const c_void) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn FlsAlloc(callback: Option<unsafe extern "system" fn(*mut c_void)>) -> u32;
    fn FlsGetValue(index: u32) -> *mut c_void;
    fn FlsSetValue(index: u32, value: *mut c_void) -> i32;
    fn GetLastError() -> u32;
    fn SetLastError(error: u32);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
type Destructor = unsafe extern "C" fn(*mut c_void);
#[cfg(target_os = "windows")]
type Destructor = unsafe extern "system" fn(*mut c_void);

/// Native slots belong to the current thread (pthread) or fiber (FLS).
/// Callers must retain their index for process life, and only write values
/// accepted by the specific destructor installed at creation.
pub(super) struct Platform;

impl Platform {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(super) fn create_key(callback: Destructor) -> Result<u32, BackendError> {
        let mut native_key = 0;
        // SAFETY: The callback has the POSIX destructor ABI and key output is a valid local slot.
        let result = unsafe { pthread_key_create(&mut native_key, Some(callback)) };
        if result == 0 {
            #[cfg(target_os = "android")]
            let native_key = native_key.cast_unsigned();
            Ok(native_key)
        } else {
            Err(BackendError::new(BackendDomain::posix_errno(), result))
        }
    }

    #[cfg(target_os = "windows")]
    pub(super) fn create_key(callback: Destructor) -> Result<u32, BackendError> {
        // SAFETY: The callback has the Windows FLS ABI and remains monomorphized for process life.
        let native_key = unsafe { FlsAlloc(Some(callback)) };
        if native_key == u32::MAX {
            // SAFETY: GetLastError is valid after a failed Win32 API call.
            let error = unsafe { GetLastError() };
            Err(BackendError::new(
                BackendDomain::windows_last_error(),
                error as i32,
            ))
        } else {
            Ok(native_key)
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(super) unsafe fn get_value(native_key: u32) -> *mut c_void {
        #[cfg(target_os = "android")]
        let native_key = native_key.cast_signed();
        // SAFETY: `native_key` is a key created by pthread_key_create.
        unsafe { pthread_getspecific(native_key) }
    }

    #[cfg(target_os = "windows")]
    pub(super) unsafe fn get_value(native_key: u32) -> *mut c_void {
        // SAFETY: `native_key` is a valid FLS index created by FlsAlloc.
        unsafe { FlsGetValue(native_key) }
    }

    /// A read of a private, permanently allocated static key. Never treat a
    /// missing value as affirmative evidence of a particular detachment.
    pub(super) unsafe fn get_binding(native_key: u32) -> Result<*mut c_void, BackendError> {
        // SAFETY: The caller supplies a live index from this platform.
        let value = unsafe { Self::get_value(native_key) };
        #[cfg(target_os = "windows")]
        if value.is_null() {
            // FlsGetValue also returns null on error. A successful null
            // read need not reset a stale last error. Only the miss path
            // needs a checked retry; leave the hit path at one FLS call.
            // SAFETY: Last error is thread-local; the index is still live.
            let (value, error) = unsafe {
                SetLastError(0);
                let value = Self::get_value(native_key);
                (value, GetLastError())
            };
            // With an allocated index that is never freed, a fresh fiber
            // without any FLS data can report ERROR_INVALID_PARAMETER.
            const ERROR_INVALID_PARAMETER: u32 = 87;
            if value.is_null() && !matches!(error, 0 | ERROR_INVALID_PARAMETER) {
                return Err(BackendError::new(
                    BackendDomain::windows_last_error(),
                    error as i32,
                ));
            }
            return Ok(value);
        }
        Ok(value)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(super) unsafe fn set_value(
        native_key: u32,
        value: *mut c_void,
    ) -> Result<(), BackendError> {
        #[cfg(target_os = "android")]
        let native_key = native_key.cast_signed();
        // SAFETY: `native_key` is valid and the value is either null, sentinel, or this key's state.
        let result = unsafe { pthread_setspecific(native_key, value.cast_const()) };
        if result == 0 {
            Ok(())
        } else {
            Err(BackendError::new(BackendDomain::posix_errno(), result))
        }
    }

    #[cfg(target_os = "windows")]
    pub(super) unsafe fn set_value(
        native_key: u32,
        value: *mut c_void,
    ) -> Result<(), BackendError> {
        // SAFETY: `native_key` is valid and the value is either null, sentinel, or this key's state.
        let result = unsafe { FlsSetValue(native_key, value) };
        if result != 0 {
            Ok(())
        } else {
            // SAFETY: GetLastError is valid after a failed Win32 API call.
            let error = unsafe { GetLastError() };
            Err(BackendError::new(
                BackendDomain::windows_last_error(),
                error as i32,
            ))
        }
    }
}

#[test]
fn poisoning_closes_entry_but_preserves_the_published_cleanup_index() {
    let key = NativeKey::new();
    assert_eq!(key.initialize(|| Ok(13)), Ok(13));
    assert_eq!(key.initialize(|| panic!("cannot register twice")), Ok(13));
    key.poison();
    assert_eq!(key.published(), Err(TlsError::Poisoned));
    assert_eq!(
        key.initialize(|| panic!("poison is final")),
        Err(TlsError::Poisoned)
    );
    assert_eq!(key.cleanup_index(), 13);
}
