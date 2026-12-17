//! Explicit TLS keys with target-native exit cleanup.
//!
//! [`LocalKey`] allocates owned state through a supplied allocator. [`StaticBindingKey`]
//! instead binds a shared reference to existing process-lifetime storage.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod binding;
mod platform;

pub use binding::{StaticBinding, StaticBindingKey};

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
    sync::atomic::{AtomicBool, Ordering},
};

use allocx_core::{AllocError, AllocRequest, Allocate, BackendError, ExactBase, Release};

use platform::{NativeKey, Platform};

#[cfg(not(all(
    target_has_atomic = "8",
    target_has_atomic = "32",
    any(target_os = "linux", target_os = "android", target_os = "windows")
)))]
compile_error!(
    "allocx-tls requires 8-bit and 32-bit atomics plus Linux, Android, or Windows TLS destructors"
);

const TLS_SENTINEL: usize = 1;

/// A failed operation on a [`LocalKey`] or a [`StaticBindingKey`].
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
    /// The key is in use, being initialized, or in the middle of detaching.
    Reentrant,
    /// A backend failure made safe reuse of this key impossible.
    Poisoned,
    /// A static binding needs non-zero-sized storage for its address identity.
    ZeroSizedBinding,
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
            Self::ZeroSizedBinding => formatter.write_str("zero-sized TLS binding"),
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
    native: NativeKey,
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
    token: UnsafeCell<Option<ExactBase>>,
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
}

struct InitializationGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    key: &'static LocalKey<T, A>,
    pointer: NonNull<TlsState<T, A>>,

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
            native: NativeKey::new(),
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
        match self.native.published() {
            Ok(Some(index)) => self.access(Self::get_value(index), closure),
            Ok(None) | Err(TlsError::Reentrant) => Err(TlsError::NotInitialized),
            Err(error) => Err(error),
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

        if let Err(error) = Self::set_value(native_key, ptr::without_provenance_mut(TLS_SENTINEL)) {
            return match Self::clear_value(native_key) {
                Ok(()) => Err(TlsError::Backend(error)),
                Err(clear_error) => {
                    self.native.poison();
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
        let allocation = match self.allocator.try_allocate(request.exact()) {
            Ok(allocation) => allocation,
            Err(error) => {
                return match sentinel.clear() {
                    Ok(()) => Err(TlsError::Allocation(error)),
                    Err(backend_error) => Err(TlsError::Backend(backend_error)),
                };
            }
        };

        let pointer = allocation.pointer().cast::<TlsState<T, A>>();
        let (token, _layout) = allocation
            .try_into_exact()
            .expect("exact TLS state")
            .into_parts();
        // SAFETY: `allocation` has the exact non-zero state layout and correct alignment.
        unsafe {
            pointer.as_ptr().write(TlsState {
                key: self,
                token: UnsafeCell::new(Some(token)),
                in_use: AtomicBool::new(false),
                value: UnsafeCell::new(MaybeUninit::uninit()),
            });
        }
        let mut initialization = InitializationGuard {
            key: self,
            pointer,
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
            match self.native.published() {
                Ok(Some(index)) => return Ok(index),
                Ok(None) => match self
                    .native
                    .initialize(|| Platform::create_key(Self::destroy_state))
                {
                    Err(TlsError::Reentrant) => continue,
                    result => return result,
                },
                Err(TlsError::Reentrant) => spin_loop(),
                Err(error) => return Err(error),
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
        if value.addr() == TLS_SENTINEL {
            return Err(TlsError::Reentrant);
        }
        if self.native.poisoned() {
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

    fn get_value(native_key: u32) -> *mut c_void {
        // SAFETY: This key is published once and never deleted.
        unsafe { Platform::get_value(native_key) }
    }

    fn set_value(native_key: u32, value: *mut c_void) -> Result<(), BackendError> {
        // SAFETY: Only this key's initialized state, its sentinel, or null can be stored.
        unsafe { Platform::set_value(native_key, value) }
    }

    fn clear_value(native_key: u32) -> Result<(), BackendError> {
        Self::set_value(native_key, ptr::null_mut())
    }

    fn cleanup_state(value: *mut c_void) {
        if value.is_null() || value.addr() == TLS_SENTINEL {
            return;
        }

        let Some(pointer) = NonNull::new(value.cast::<TlsState<T, A>>()) else {
            return;
        };
        // SAFETY: The callback is installed only on this key and receives its published state.
        let state = unsafe { pointer.as_ref() };
        let key = state.key;
        if Self::set_value(key.native.cleanup_index(), ptr::null_mut()).is_err() {
            key.native.poison();
            return;
        }
        if Self::set_value(
            key.native.cleanup_index(),
            ptr::without_provenance_mut(TLS_SENTINEL),
        )
        .is_err()
        {
            key.native.poison();
        }
        if state
            .in_use
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            key.native.poison();
            return;
        }

        // SAFETY: The callback has exclusive ownership after the OS clears the slot and `in_use` is acquired.
        unsafe { state.value.get().cast::<T>().drop_in_place() };
        if Self::set_value(key.native.cleanup_index(), ptr::null_mut()).is_err() {
            key.native.poison();
        }
        // SAFETY: No further access after consuming the native slot and in_use.
        unsafe { key.retire(pointer) };
    }

    unsafe fn retire(&self, pointer: NonNull<TlsState<T, A>>) {
        // SAFETY: The detached context has exactly one cleanup owner.
        let Some(token) = (unsafe { (*pointer.as_ref().token.get()).take() }) else {
            return;
        };
        let Ok(request) = AllocRequest::try_new(Layout::new::<TlsState<T, A>>()) else {
            return;
        };
        // SAFETY: Only this fixed type is stored in this slot, allocated
        // exactly through the same key, with all accesses now ended.
        unsafe { self.allocator.release(token.into_live(request)) };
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
            self.key.native.poison();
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
            self.key.native.poison();
        }
    }
}

impl<T, A> Drop for StateReleaseGuard<T, A>
where
    T: Send + 'static,
    A: Allocate + Release + Sync + 'static,
{
    fn drop(&mut self) {
        if LocalKey::<T, A>::clear_value(self.key.native.cleanup_index()).is_err() {
            self.key.native.poison();
        }
        // SAFETY: The slot contains only null or the reentrancy sentinel, never this block.
        unsafe { self.key.retire(self.pointer) };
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
            if LocalKey::<T, A>::clear_value(self.key.native.cleanup_index()).is_err() {
                self.key.native.poison();
                return;
            }
            if LocalKey::<T, A>::set_value(
                self.key.native.cleanup_index(),
                ptr::without_provenance_mut(TLS_SENTINEL),
            )
            .is_err()
            {
                self.key.native.poison();
            }
        }

        let release = StateReleaseGuard {
            key: self.key,
            pointer: self.pointer,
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
