use core::ffi::c_void;

#[cfg(target_os = "windows")]
use crate::win32::LastError;

#[cfg(any(test, target_os = "windows"))]
use core::ptr::NonNull;

#[cfg(test)]
use core::{cell::Cell, ptr::null_mut};

/// Native thread/fiber exit callback. The pointer is the value being retired,
/// which need not be the value of the slot on the calling fiber.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub type TlsDestructor = unsafe extern "C" fn(*mut c_void);

/// Windows FLS callback, including the system calling convention on 32-bit targets.
#[cfg(target_os = "windows")]
pub type TlsDestructor = unsafe extern "system" fn(*mut c_void);

#[cfg(target_os = "linux")]
type PthreadKey = u32;
#[cfg(target_os = "android")]
type PthreadKey = i32;

// musl supplies these symbols in libc, including Rust's self-contained static libc.a.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[link(name = "c")]
#[cfg_attr(
    all(target_os = "linux", not(target_env = "musl")),
    link(name = "pthread")
)]
unsafe extern "C" {
    fn pthread_key_create(key: *mut PthreadKey, destructor: Option<TlsDestructor>) -> i32;
    fn pthread_getspecific(key: PthreadKey) -> *mut c_void;
    fn pthread_setspecific(key: PthreadKey, value: *const c_void) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn FlsAlloc(callback: Option<TlsDestructor>) -> u32;
    fn FlsGetValue(index: u32) -> *mut c_void;
    fn FlsSetValue(index: u32, value: *mut c_void) -> i32;
}

/// An index allocated once for the process lifetime. Copying the index does
/// not duplicate a slot. There is deliberately no delete operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TlsKey(u32);

impl TlsKey {
    /// Creates a pthread key. Failure is the function's return code, not errno.
    ///
    /// # Safety
    /// The callback and its code must remain callable until every possible
    /// exit notification has finished. It must not unwind across the ABI.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub unsafe fn create(callback: TlsDestructor) -> Result<Self, i32> {
        let mut index = 0;
        // SAFETY: Output storage has the native type; the caller keeps the callback valid.
        let status = unsafe { pthread_key_create(&mut index, Some(callback)) };
        if status == 0 {
            #[cfg(target_os = "android")]
            let index = index.cast_unsigned();
            Ok(Self(index))
        } else {
            Err(status)
        }
    }

    /// Creates a fiber-local slot. Failure preserves the complete last-error DWORD.
    ///
    /// # Safety
    /// The callback and its code must remain callable until every possible
    /// exit notification has finished. It must not unwind across the ABI.
    #[cfg(target_os = "windows")]
    pub unsafe fn create(callback: TlsDestructor) -> Result<Self, u32> {
        // SAFETY: The caller keeps this correctly typed callback callable.
        let index = unsafe { FlsAlloc(Some(callback)) };
        if index == u32::MAX {
            // SAFETY: Sample immediately on the documented failure return.
            Err(LastError::get())
        } else {
            Ok(Self(index))
        }
    }

    /// Returns the opaque bit pattern for atomic publication inside this process.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Reconstitutes an already published private key.
    ///
    /// # Safety
    /// The bits must come from a successful creation in this process. Nothing
    /// may free/recycle the native index during its use or pending callbacks.
    #[inline]
    pub const unsafe fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn pthread(self) -> PthreadKey {
        #[cfg(target_os = "android")]
        return self.0.cast_signed();
        #[cfg(target_os = "linux")]
        return self.0;
    }

    /// Returns the native slot contents without interpreting null or granting
    /// access to the object pointed to. A pthread null does not use errno.
    #[inline]
    pub fn get_raw(self) -> *mut c_void {
        // SAFETY: This index is live and no deallocation operation is exposed.
        unsafe {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            return pthread_getspecific(self.pthread());
            #[cfg(target_os = "windows")]
            return FlsGetValue(self.0);
        }
    }

    /// Returns a value or the exact DWORD observed with a second null read,
    /// including zero. Whether that describes an absent binding is the
    /// key owner's decision. A hot non-null read never samples last-error.
    #[cfg(target_os = "windows")]
    #[inline]
    pub fn get_checked(self) -> Result<NonNull<c_void>, u32> {
        Self::checked(
            || self.get_raw(),
            // SAFETY: Clear this thread's stale error before the second read only.
            || LastError::set(0),
            // SAFETY: Called immediately after the second read returns null.
            LastError::get,
        )
    }

    #[cfg(any(test, target_os = "windows"))]
    #[inline]
    fn checked(
        mut get: impl FnMut() -> *mut c_void,
        clear: impl FnOnce(),
        error: impl FnOnce() -> u32,
    ) -> Result<NonNull<c_void>, u32> {
        if let Some(hit) = NonNull::new(get()) {
            return Ok(hit);
        }
        clear();
        NonNull::new(get()).ok_or_else(error)
    }

    /// Replaces the current thread's value; failure is the pthread return code.
    ///
    /// # Safety
    /// A non-null value must meet the callback's lifetime, provenance and other
    /// preconditions when delivered. Replacing a value does not dispose of it.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[inline]
    pub unsafe fn set(self, value: *mut c_void) -> Result<(), i32> {
        // SAFETY: The index remains allocated and the caller owns the value protocol.
        let status = unsafe { pthread_setspecific(self.pthread(), value.cast_const()) };
        if status == 0 { Ok(()) } else { Err(status) }
    }

    /// Replaces the current fiber's value; failure is the unmodified Win32 DWORD.
    ///
    /// # Safety
    /// A non-null value must meet the callback's lifetime, provenance and other
    /// preconditions when delivered. Replacing a value does not dispose of it.
    #[cfg(target_os = "windows")]
    #[inline]
    pub unsafe fn set(self, value: *mut c_void) -> Result<(), u32> {
        // SAFETY: The index remains allocated and the caller owns the value protocol.
        if unsafe { FlsSetValue(self.0, value) } == 0 {
            // SAFETY: No intervening calls since the failed store.
            Err(LastError::get())
        } else {
            Ok(())
        }
    }
}

#[test]
fn checked_fls_read_distinguishes_hits_from_all_null_results() {
    let hit = NonNull::<u8>::dangling().cast::<c_void>();
    let reads = Cell::new(0);
    let stale = Cell::new(1234);
    let direct = TlsKey::checked(
        || {
            reads.set(reads.get() + 1);
            hit.as_ptr()
        },
        || panic!("cleared on hit"),
        || panic!("sampled on hit"),
    );
    assert_eq!(direct, Ok(hit));
    assert_eq!(reads.get(), 1);
    for second in [Some(hit), None] {
        for reported in [0, 87, 0x8000_0001, u32::MAX] {
            reads.set(0);
            stale.set(1234);
            let observed = TlsKey::checked(
                || {
                    reads.set(reads.get() + 1);
                    if reads.get() == 1 {
                        return null_mut();
                    }
                    assert_eq!(stale.get(), 0);
                    stale.set(reported);
                    second.map_or(null_mut(), NonNull::as_ptr)
                },
                || stale.set(0),
                || {
                    assert!(second.is_none());
                    stale.get()
                },
            );
            assert_eq!(reads.get(), 2);
            assert_eq!(observed, second.ok_or(reported));
        }
    }
}

#[cfg(all(not(miri), target_os = "windows"))]
#[test]
fn fls_checked_null_does_not_report_a_previous_win32_error() {
    unsafe extern "system" fn ignore(_: *mut c_void) {}

    // SAFETY: This callback is valid for the process and never dereferences a value.
    let key = unsafe { TlsKey::create(ignore) }.expect("private FLS index");
    let value = NonNull::<u8>::dangling().cast::<c_void>();
    // SAFETY: The slot's only consumer compares the pointer; the callback ignores it.
    unsafe { key.set(value.as_ptr()) }.expect("install");
    assert_eq!(key.get_checked(), Ok(value));
    // SAFETY: A null value detaches this test's non-owning marker.
    unsafe { key.set(null_mut()) }.expect("clear");
    LastError::set(0x8000_dead);
    // This context has FLS storage and a valid index; the null is genuine.
    assert_eq!(key.get_checked(), Err(0));
}
