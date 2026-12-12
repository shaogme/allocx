//! Explicit, allocator-backed TLS keys with target-native exit cleanup.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    alloc::Layout,
    cell::UnsafeCell,
    error::Error as CoreError,
    ffi::c_void,
    fmt::{self, Display, Formatter},
    hint::spin_loop,
    marker::PhantomData,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
};

use allocx_core::{AllocError, AllocRequest, Allocate, BackendDomain, BackendError, Release};

#[cfg(not(all(
    target_has_atomic = "8",
    target_has_atomic = "32",
    any(target_os = "linux", target_os = "android", target_os = "windows")
)))]
compile_error!(
    "allocx-tls requires 8-bit and 32-bit atomics plus Linux, Android, or Windows TLS destructors"
);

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

#[cfg(target_os = "android")]
#[link(name = "c")]
unsafe extern "C" {
    fn pthread_key_create(
        key: *mut u32,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> i32;
    fn pthread_getspecific(key: u32) -> *mut c_void;
    fn pthread_setspecific(key: u32, value: *const c_void) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn FlsAlloc(callback: Option<unsafe extern "system" fn(*mut c_void)>) -> u32;
    fn FlsGetValue(index: u32) -> *mut c_void;
    fn FlsSetValue(index: u32, value: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

const KEY_EMPTY: u8 = 0;
const KEY_INITIALIZING: u8 = 1;
const KEY_READY: u8 = 2;
const KEY_POISONED: u8 = 3;
const TLS_SENTINEL: usize = 1;

/// A fallible operation on a [`LocalKey`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum TlsError {
    /// Native TLS key creation failed. The key can be retried by a later access.
    KeyCreation(BackendError),
    /// A native TLS value could not be read or written safely.
    Backend(BackendError),
    /// The explicit allocator could not reserve the key's state block.
    Allocation(AllocError),
    /// The current TLS context has not initialized this key.
    NotInitialized,
    /// The same key was accessed recursively in the current TLS context.
    Reentrant,
    /// A backend failure made safe reuse of this key impossible.
    Poisoned,
}

impl Display for TlsError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyCreation(error) => write!(formatter, "TLS key creation failed: {error:?}"),
            Self::Backend(error) => write!(formatter, "TLS backend failed: {error:?}"),
            Self::Allocation(error) => write!(formatter, "TLS state allocation failed: {error}"),
            Self::NotInitialized => formatter.write_str("TLS state is not initialized"),
            Self::Reentrant => formatter.write_str("reentrant TLS access"),
            Self::Poisoned => formatter.write_str("TLS key is poisoned"),
        }
    }
}

impl CoreError for TlsError {}

/// A process-lifetime TLS key whose state is allocated and released by `A`.
///
/// `T` may be `!Sync`; access to each native thread or fiber value is exclusive. `T: Send` is
/// required because an FLS value can be used and destroyed on a thread other than its creator.
pub struct LocalKey<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    allocator: &'static A,
    key_state: AtomicU8,
    native_key: AtomicU32,
    marker: PhantomData<T>,
}

/// State stored in one native thread or fiber TLS context.
#[repr(align(2))]
struct TlsState<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    key: &'static LocalKey<T, A>,
    request: AllocRequest,
    in_use: AtomicBool,
    value: UnsafeCell<MaybeUninit<T>>,
}

struct AccessGuard<'a> {
    in_use: &'a AtomicBool,
}

struct SentinelGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    key: &'static LocalKey<T, A>,
    native_key: u32,
    active: bool,
}

struct StateReleaseGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    key: &'static LocalKey<T, A>,
    pointer: NonNull<TlsState<T, A>>,
    request: AllocRequest,
}

struct InitializationGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    key: &'static LocalKey<T, A>,
    pointer: NonNull<TlsState<T, A>>,
    request: AllocRequest,
    initialized: bool,
    publish_attempted: bool,
    committed: bool,
}

// SAFETY: Native keys are immutable after publication. Each TLS context owns a separate state
// block, and its atomic `in_use` flag serializes access to the non-Sync `T` value.
unsafe impl<T, A> Sync for LocalKey<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
}

// SAFETY: The OS may move an FLS state between threads, but only one context execution can hold
// `in_use` at a time. `T: Send` permits that sequential ownership transfer.
unsafe impl<T, A> Sync for TlsState<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
}

impl<T, A> LocalKey<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    /// Creates a static key descriptor using an allocator that outlives all its TLS states.
    pub const fn new(allocator: &'static A) -> Self {
        Self {
            allocator,
            key_state: AtomicU8::new(KEY_EMPTY),
            native_key: AtomicU32::new(0),
            marker: PhantomData,
        }
    }

    /// Accesses the current context's initialized value without creating TLS state.
    ///
    /// The native key is created on demand. If this context has no value, the method returns
    /// [`TlsError::NotInitialized`]. The higher-ranked closure bound prevents its borrow of `T`
    /// from escaping through the return value.
    pub fn try_with<R>(
        &'static self,
        closure: impl for<'a> FnOnce(&'a mut T) -> R,
    ) -> Result<R, TlsError> {
        let native_key = self.ensure_key()?;
        let value = Self::get_value(native_key);
        self.access(value, closure)
    }

    /// Accesses the current context's initialized value without creating a native key or TLS state.
    ///
    /// This is intended for release and cleanup paths that must not initialize TLS as a side
    /// effect. It returns [`TlsError::NotInitialized`] if key creation has not completed or this
    /// context has no published value.
    pub fn try_with_if_initialized<R>(
        &'static self,
        closure: impl for<'a> FnOnce(&'a mut T) -> R,
    ) -> Result<R, TlsError> {
        match self.key_state.load(Ordering::Acquire) {
            KEY_READY => {
                let native_key = self.native_key.load(Ordering::Relaxed);
                let value = Self::get_value(native_key);
                self.access(value, closure)
            }
            KEY_EMPTY | KEY_INITIALIZING => Err(TlsError::NotInitialized),
            KEY_POISONED => Err(TlsError::Poisoned),
            _ => Err(TlsError::Poisoned),
        }
    }

    /// Initializes the current context on demand, then accesses its value.
    ///
    /// State storage comes from this key's allocator. Allocation and backend failures are
    /// returned without publishing a partial value. Recursive access during initialization
    /// returns [`TlsError::Reentrant`]. If `initializer` panics, the panic propagates after the
    /// uncommitted storage and initialization sentinel are cleaned up when the backend permits.
    /// The higher-ranked closure bound prevents its borrow of `T` from escaping through the
    /// return value.
    pub fn try_with_or_init<R>(
        &'static self,
        initializer: impl FnOnce() -> T,
        closure: impl for<'a> FnOnce(&'a mut T) -> R,
    ) -> Result<R, TlsError> {
        let native_key = self.ensure_key()?;
        let current = Self::get_value(native_key);
        if !current.is_null() {
            return self.access(current, closure);
        }

        if let Err(error) = Self::set_value(native_key, TLS_SENTINEL as *mut c_void) {
            return match Self::clear_value(native_key) {
                Ok(()) => Err(TlsError::Backend(error)),
                Err(clear_error) => {
                    self.poison();
                    Err(TlsError::Backend(clear_error))
                }
            };
        }
        let mut sentinel = SentinelGuard {
            key: self,
            native_key,
            active: true,
        };

        let layout = Layout::new::<TlsState<T, A>>();
        let request = match AllocRequest::try_new(layout) {
            Ok(request) => request,
            Err(_) => {
                return match sentinel.clear() {
                    Ok(()) => Err(TlsError::Allocation(AllocError::unsupported_layout())),
                    Err(error) => Err(TlsError::Backend(error)),
                };
            }
        };
        let allocation = match self.allocator.try_allocate(request) {
            Ok(allocation) => allocation,
            Err(error) => {
                return match sentinel.clear() {
                    Ok(()) => Err(TlsError::Allocation(error)),
                    Err(backend_error) => Err(TlsError::Backend(backend_error)),
                };
            }
        };

        let pointer = allocation.cast::<TlsState<T, A>>();
        // SAFETY: `allocation` has the exact non-zero state layout and correct alignment.
        unsafe {
            pointer.as_ptr().write(TlsState {
                key: self,
                request,
                in_use: AtomicBool::new(false),
                value: UnsafeCell::new(MaybeUninit::uninit()),
            });
        }
        let mut initialization = InitializationGuard {
            key: self,
            pointer,
            request,
            initialized: false,
            publish_attempted: false,
            committed: false,
        };
        sentinel.active = false;

        let value = initializer();
        // SAFETY: The state was allocated for this type and has not been published or accessed.
        unsafe {
            (*pointer.as_ptr())
                .value
                .get()
                .write(MaybeUninit::new(value))
        };
        initialization.initialized = true;
        initialization.publish_attempted = true;
        if let Err(error) = Self::set_value(native_key, pointer.as_ptr().cast()) {
            return Err(TlsError::Backend(error));
        }
        initialization.committed = true;
        self.access(pointer.as_ptr().cast(), closure)
    }

    fn ensure_key(&'static self) -> Result<u32, TlsError> {
        loop {
            match self.key_state.load(Ordering::Acquire) {
                KEY_READY => return Ok(self.native_key.load(Ordering::Relaxed)),
                KEY_POISONED => return Err(TlsError::Poisoned),
                KEY_EMPTY => {
                    if self
                        .key_state
                        .compare_exchange(
                            KEY_EMPTY,
                            KEY_INITIALIZING,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_err()
                    {
                        continue;
                    }
                    match Self::create_key() {
                        Ok(native_key) => {
                            self.native_key.store(native_key, Ordering::Relaxed);
                            self.key_state.store(KEY_READY, Ordering::Release);
                            return Ok(native_key);
                        }
                        Err(error) => {
                            self.key_state.store(KEY_EMPTY, Ordering::Release);
                            return Err(TlsError::KeyCreation(error));
                        }
                    }
                }
                KEY_INITIALIZING => spin_loop(),
                _ => return Err(TlsError::Poisoned),
            }
        }
    }

    fn access<R>(
        &'static self,
        value: *mut c_void,
        closure: impl for<'a> FnOnce(&'a mut T) -> R,
    ) -> Result<R, TlsError> {
        if value.is_null() {
            return Err(TlsError::NotInitialized);
        }
        if value as usize == TLS_SENTINEL {
            return Err(TlsError::Reentrant);
        }
        if self.key_state.load(Ordering::Acquire) == KEY_POISONED {
            return Err(TlsError::Poisoned);
        }

        let state_pointer = value.cast::<TlsState<T, A>>();
        // SAFETY: Only this key's successful initialization publishes a state pointer.
        let state = unsafe { &*state_pointer };
        if state
            .in_use
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(TlsError::Reentrant);
        }
        let _guard = AccessGuard {
            in_use: &state.in_use,
        };
        // SAFETY: The successful `in_use` transition grants exclusive access to initialized `T`.
        let value = unsafe { (&mut *state.value.get()).assume_init_mut() };
        Ok(closure(value))
    }

    fn poison(&self) {
        self.key_state.store(KEY_POISONED, Ordering::Release);
    }

    fn native_key(&self) -> u32 {
        self.native_key.load(Ordering::Acquire)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn create_key() -> Result<u32, BackendError> {
        let mut native_key = 0;
        // SAFETY: The callback has the POSIX destructor ABI and key output is a valid local slot.
        let result = unsafe { pthread_key_create(&mut native_key, Some(Self::destroy_state)) };
        if result == 0 {
            Ok(native_key)
        } else {
            Err(BackendError::new(BackendDomain::POSIX_ERRNO, result))
        }
    }

    #[cfg(target_os = "windows")]
    fn create_key() -> Result<u32, BackendError> {
        // SAFETY: The callback has the Windows FLS ABI and remains monomorphized for process life.
        let native_key = unsafe { FlsAlloc(Some(Self::destroy_state)) };
        if native_key == u32::MAX {
            // SAFETY: GetLastError is valid after a failed Win32 API call.
            let error = unsafe { GetLastError() };
            Err(BackendError::new(
                BackendDomain::WINDOWS_LAST_ERROR,
                error as i32,
            ))
        } else {
            Ok(native_key)
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn get_value(native_key: u32) -> *mut c_void {
        // SAFETY: `native_key` is a key created by pthread_key_create.
        unsafe { pthread_getspecific(native_key) }
    }

    #[cfg(target_os = "windows")]
    fn get_value(native_key: u32) -> *mut c_void {
        // SAFETY: `native_key` is a valid FLS index created by FlsAlloc.
        unsafe { FlsGetValue(native_key) }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn set_value(native_key: u32, value: *mut c_void) -> Result<(), BackendError> {
        // SAFETY: `native_key` is valid and the value is either null, sentinel, or this key's state.
        let result = unsafe { pthread_setspecific(native_key, value.cast_const()) };
        if result == 0 {
            Ok(())
        } else {
            Err(BackendError::new(BackendDomain::POSIX_ERRNO, result))
        }
    }

    #[cfg(target_os = "windows")]
    fn set_value(native_key: u32, value: *mut c_void) -> Result<(), BackendError> {
        // SAFETY: `native_key` is valid and the value is either null, sentinel, or this key's state.
        let result = unsafe { FlsSetValue(native_key, value) };
        if result != 0 {
            Ok(())
        } else {
            // SAFETY: GetLastError is valid after a failed Win32 API call.
            let error = unsafe { GetLastError() };
            Err(BackendError::new(
                BackendDomain::WINDOWS_LAST_ERROR,
                error as i32,
            ))
        }
    }

    fn clear_value(native_key: u32) -> Result<(), BackendError> {
        Self::set_value(native_key, ptr::null_mut())
    }

    fn cleanup_state(value: *mut c_void) {
        if value.is_null() || value as usize == TLS_SENTINEL {
            return;
        }

        let Some(pointer) = NonNull::new(value.cast::<TlsState<T, A>>()) else {
            return;
        };
        // SAFETY: The callback is installed only on this key and receives its published state.
        let state = unsafe { pointer.as_ref() };
        let key = state.key;
        let request = state.request;
        if Self::set_value(key.native_key(), ptr::null_mut()).is_err() {
            key.poison();
            return;
        }
        if Self::set_value(key.native_key(), TLS_SENTINEL as *mut c_void).is_err() {
            key.poison();
        }
        if state
            .in_use
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            key.poison();
            return;
        }

        // SAFETY: The callback has exclusive ownership after the OS clears the slot and `in_use` is acquired.
        unsafe { state.value.get().cast::<T>().drop_in_place() };
        if Self::set_value(key.native_key(), ptr::null_mut()).is_err() {
            key.poison();
        }
        // SAFETY: This block came from the key's allocator with the exact stored request.
        unsafe { key.allocator.release(pointer.cast(), request) };
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe extern "C" fn destroy_state(value: *mut c_void) {
        Self::cleanup_state(value);
    }

    #[cfg(target_os = "windows")]
    unsafe extern "system" fn destroy_state(value: *mut c_void) {
        Self::cleanup_state(value);
    }
}

impl Drop for AccessGuard<'_> {
    fn drop(&mut self) {
        self.in_use.store(false, Ordering::Release);
    }
}

impl<T, A> SentinelGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    fn clear(&mut self) -> Result<(), BackendError> {
        let result = LocalKey::<T, A>::clear_value(self.native_key);
        self.active = false;
        if result.is_err() {
            self.key.poison();
        }
        result
    }
}

impl<T, A> Drop for SentinelGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    fn drop(&mut self) {
        if self.active && self.clear().is_err() {
            self.key.poison();
        }
    }
}

impl<T, A> Drop for StateReleaseGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    fn drop(&mut self) {
        if LocalKey::<T, A>::clear_value(self.key.native_key()).is_err() {
            self.key.poison();
        }
        // SAFETY: The slot contains only null or the reentrancy sentinel, never this block.
        unsafe {
            self.key
                .allocator
                .release(self.pointer.cast(), self.request)
        };
    }
}

impl<T, A> Drop for InitializationGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if self.publish_attempted {
            if LocalKey::<T, A>::clear_value(self.key.native_key()).is_err() {
                self.key.poison();
                return;
            }
            if LocalKey::<T, A>::set_value(self.key.native_key(), TLS_SENTINEL as *mut c_void)
                .is_err()
            {
                self.key.poison();
            }
        }

        let release = StateReleaseGuard {
            key: self.key,
            pointer: self.pointer,
            request: self.request,
        };
        if self.initialized {
            self.initialized = false;
            // SAFETY: Publication failed, the TLS slot was cleared, and this guard owns the value.
            unsafe {
                self.pointer
                    .as_ref()
                    .value
                    .get()
                    .cast::<T>()
                    .drop_in_place()
            };
        }
        drop(release);
    }
}
