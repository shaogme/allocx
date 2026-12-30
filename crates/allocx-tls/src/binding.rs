use core::{ffi::c_void, marker::PhantomData, mem::size_of, ptr, sync::atomic::AtomicU8};

use crate::{TlsError, platform::NativeKey};
use allocx_sys::TlsKey;

#[cfg(test)]
use allocx_core::{BackendDomain, BackendError};

#[cfg(test)]
use core::sync::atomic::Ordering;

#[cfg(test)]
const FAIL_CREATE: u8 = 1;
#[cfg(test)]
const FAIL_STORE: u8 = 2;
#[cfg(test)]
const FAIL_AFTER_STORE: u8 = 3;
#[cfg(test)]
const FAIL_LOAD: u8 = 4;

// Distinct, non-zero-sized static objects. Keep a callback's guard separate
// so even a recursive end_detach cannot clear it.
static DETACHING: AtomicU8 = AtomicU8::new(0);
#[cfg(any(target_os = "linux", target_os = "android"))]
static EXITING: AtomicU8 = AtomicU8::new(0);

/// A native TLS/FLS slot for a reference to existing static storage.
///
/// Only [`bind`](Self::bind) creates a key, which is retained for process life.
/// No per-context wrapper, Rust heap or allocator is used. The OS may use its
/// own resources when creating the key and installing a value. Context means a
/// native thread on pthread platforms and a fiber on Windows. Never use this
/// primitive from a signal handler or terminate a binding operation asynchronously.
pub struct StaticBindingKey<T> {
    native: NativeKey,
    // Publishing and reading T through &self require invariance in T.
    marker: PhantomData<fn(T) -> T>,
    #[cfg(test)]
    fault: AtomicU8,
}

/// A process-lifetime object that can receive native thread or fiber exit notifications.
///
/// Implementations must synchronize their own state. The notification is not an
/// exclusive borrow or proof of ownership: an object may be bound more than once
/// and the methods are callable directly. Keep registration state private and
/// arbitrate cleanup separately. Do not rely on a destructor being run after
/// abnormal termination.
pub trait StaticBinding: Sync + Sized + 'static {
    /// Receives an exit notification for this binding. Must not unwind, perform
    /// unbounded work, or re-enter the key. A panic across the non-unwinding
    /// callback ABI aborts the process.
    ///
    /// On Windows, deleting a different fiber may run this callback in the
    /// deleting context. Use the supplied object, not the calling fiber's FLS.
    fn on_exit(&'static self);

    /// Returns this object's stable key, if it has one. This lookup must itself
    /// be non-reentrant and non-panicking. The key must remain valid after
    /// the notification, independently of any reusable registration state.
    /// On pthread platforms this lets the callback block registration on the
    /// just-cleared key. Failure to install the guard skips the notification.
    /// The default opts out of this guard; only use it if the notification
    /// cannot cause another registration on the same key.
    fn binding_key(&'static self) -> Option<&'static StaticBindingKey<Self>> {
        None
    }
}

impl<T: StaticBinding> Default for StaticBindingKey<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: StaticBinding> StaticBindingKey<T> {
    /// Creates an empty descriptor; this does not touch native TLS.
    pub const fn new() -> Self {
        Self {
            native: NativeKey::new(),
            marker: PhantomData,
            #[cfg(test)]
            fault: AtomicU8::new(0),
        }
    }

    /// Reads the current binding without creating a key, allocating or waiting
    /// for a concurrent initializer. A null read (including a Windows fiber
    /// without FLS storage) means no binding was observed. It does not prove
    /// another registration was safely detached.
    pub fn current(&'static self) -> Result<Option<&'static T>, TlsError> {
        let Some(index) = self.native.published()? else {
            return Ok(None);
        };
        let value = self.load(index)?;
        if Self::is_marker(value) {
            return Err(TlsError::Reentrant);
        }
        // SAFETY: The key is invariant in T. Only null, a marker or a
        // process-lifetime shared T can be installed; markers were excluded.
        Ok(unsafe { value.cast::<T>().as_ref() })
    }

    /// Installs a non-zero-sized object only in an empty context. The same
    /// address cannot serve as proof of a particular generation.
    ///
    /// An occupied slot or concurrent key initializer returns [`TlsError::Reentrant`].
    /// On [`TlsError::Backend`] the read or store failed: do not recycle a
    /// registration merely because the operation reported failure. Other
    /// errors occur before attempting publication.
    pub fn bind(&'static self, value: &'static T) -> Result<(), TlsError> {
        if size_of::<T>() == 0 {
            return Err(TlsError::ZeroSizedBinding);
        }
        let index = match self.native.published()? {
            Some(index) => index,
            None => self.initialize()?,
        };
        if !self.load(index)?.is_null() {
            return Err(TlsError::Reentrant);
        }
        self.store(index, ptr::from_ref(value).cast_mut().cast())
    }

    /// Replaces the matching current binding with a reentrancy marker. After
    /// success this native slot no longer owns an exit notification for that
    /// binding. Failure does not establish detachment; keep the object reserved.
    /// The caller must separately exclude outstanding uses on every other path.
    pub fn begin_detach(&'static self, value: &'static T) -> Result<(), TlsError> {
        let index = self.native.published()?.ok_or(TlsError::NotInitialized)?;
        let current = self.load(index)?;
        if Self::is_marker(current) {
            return Err(TlsError::Reentrant);
        }
        if !ptr::eq(current.cast::<T>(), value) {
            return Err(TlsError::NotInitialized);
        }
        self.store(index, Self::marker(&DETACHING))
    }

    /// Clears the current explicit-detach marker without touching another
    /// binding. A failure may leave this context unable to bind again, but
    /// does not restore the previously detached value.
    pub fn end_detach(&'static self) -> Result<(), TlsError> {
        let index = self.native.published()?.ok_or(TlsError::NotInitialized)?;
        if self.load(index)? != Self::marker(&DETACHING) {
            return Err(TlsError::NotInitialized);
        }
        self.store(index, ptr::null_mut())
    }

    fn initialize(&'static self) -> Result<TlsKey, TlsError> {
        self.native.initialize(|| {
            #[cfg(test)]
            if self
                .fault
                .compare_exchange(FAIL_CREATE, 0, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                return Err(BackendError::new(BackendDomain::posix_errno(), 11));
            }
            NativeKey::create(Self::destroy)
        })
    }

    fn marker(flag: &'static AtomicU8) -> *mut c_void {
        ptr::from_ref(flag).cast_mut().cast()
    }

    fn is_marker(value: *mut c_void) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if value == Self::marker(&EXITING) {
            return true;
        }
        value == Self::marker(&DETACHING)
    }

    fn load(&self, index: TlsKey) -> Result<*mut c_void, TlsError> {
        #[cfg(test)]
        if self
            .fault
            .compare_exchange(FAIL_LOAD, 0, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return Err(TlsError::Backend(BackendError::new(
                BackendDomain::posix_errno(),
                5,
            )));
        }
        #[cfg(target_os = "windows")]
        return NativeKey::fls_binding(index.get_checked()).map_err(TlsError::Backend);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        return Ok(index.get_raw());
    }

    fn store(&self, index: TlsKey, value: *mut c_void) -> Result<(), TlsError> {
        #[cfg(test)]
        let fault = self.fault.swap(0, Ordering::Relaxed);
        #[cfg(test)]
        if fault == FAIL_STORE {
            return Err(TlsError::Backend(BackendError::new(
                BackendDomain::posix_errno(),
                12,
            )));
        }
        // SAFETY: A private, process-lifetime key with a type-specific callback.
        // All stores are null, a static marker or a pointer derived from &'static T.
        unsafe { index.set(value) }.map_err(|code| TlsError::Backend(NativeKey::error(code)))?;
        #[cfg(test)]
        if fault == FAIL_AFTER_STORE {
            return Err(TlsError::Backend(BackendError::new(
                BackendDomain::posix_errno(),
                12,
            )));
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe extern "C" fn destroy(value: *mut c_void) {
        if value.is_null() || Self::is_marker(value) {
            return;
        }
        // SAFETY: pthread passes back the pointer published by this key's bind.
        let binding = unsafe { &*value.cast::<T>() };
        let Some(key) = binding.binding_key() else {
            binding.on_exit();
            return;
        };
        // POSIX already set the slot to null. Never overwrite another binding.
        let Ok(Some(index)) = key.native.published() else {
            return;
        };
        if !matches!(key.load(index), Ok(value) if value.is_null())
            || key.store(index, Self::marker(&EXITING)).is_err()
        {
            return;
        }
        binding.on_exit();
        // This is deliberately the last access to the *key*, not to the
        // retired object. A later destructor round ignores a leftover marker.
        if matches!(key.load(index), Ok(value) if value == Self::marker(&EXITING)) {
            let _ = key.store(index, ptr::null_mut());
        }
    }

    #[cfg(target_os = "windows")]
    unsafe extern "system" fn destroy(value: *mut c_void) {
        if value.is_null() || Self::is_marker(value) {
            return;
        }
        // SAFETY: FLS passes back the registered static object. DeleteFiber
        // may be running on a different fiber: never alter the caller's slot.
        let binding = unsafe { &*value.cast::<T>() };
        binding.on_exit();
    }
}

#[cfg(test)]
struct FaultProbe(AtomicU8);

#[cfg(test)]
impl StaticBinding for FaultProbe {
    fn on_exit(&'static self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn lookups_do_not_initialize_or_wait_and_key_creation_is_retryable() {
    static KEY: StaticBindingKey<FaultProbe> = StaticBindingKey::new();
    static OBJECT: FaultProbe = FaultProbe(AtomicU8::new(0));

    assert!(matches!(KEY.current(), Ok(None)));
    assert_eq!(KEY.begin_detach(&OBJECT), Err(TlsError::NotInitialized));
    assert_eq!(KEY.end_detach(), Err(TlsError::NotInitialized));
    assert_eq!(KEY.native.published(), Ok(None));

    let failed = KEY.native.initialize(|| {
        assert!(matches!(KEY.current(), Err(TlsError::Reentrant)));
        assert_eq!(KEY.bind(&OBJECT), Err(TlsError::Reentrant));
        assert_eq!(KEY.native.published(), Err(TlsError::Reentrant));
        Err(BackendError::new(BackendDomain::posix_errno(), 11))
    });
    assert!(matches!(failed, Err(TlsError::KeyCreation(_))));
    assert_eq!(KEY.native.published(), Ok(None));

    KEY.fault.store(FAIL_CREATE, Ordering::Relaxed);
    assert!(matches!(KEY.bind(&OBJECT), Err(TlsError::KeyCreation(_))));
    assert_eq!(KEY.native.published(), Ok(None));
    assert_eq!(KEY.bind(&OBJECT), Ok(()));
    assert_eq!(KEY.begin_detach(&OBJECT), Ok(()));
    assert_eq!(KEY.end_detach(), Ok(()));
}

#[test]
fn failed_native_stores_are_not_evidence_of_detachment() {
    static KEY: StaticBindingKey<FaultProbe> = StaticBindingKey::new();
    static OBJECT: FaultProbe = FaultProbe(AtomicU8::new(0));

    KEY.fault.store(FAIL_STORE, Ordering::Relaxed);
    assert!(matches!(KEY.bind(&OBJECT), Err(TlsError::Backend(_))));
    assert!(matches!(KEY.current(), Ok(None)));

    KEY.fault.store(FAIL_AFTER_STORE, Ordering::Relaxed);
    assert!(matches!(KEY.bind(&OBJECT), Err(TlsError::Backend(_))));
    assert!(matches!(KEY.current(), Ok(Some(t)) if ptr::eq(t, &OBJECT)));
    assert_eq!(KEY.bind(&OBJECT), Err(TlsError::Reentrant));

    KEY.fault.store(FAIL_LOAD, Ordering::Relaxed);
    assert!(matches!(KEY.current(), Err(TlsError::Backend(_))));
    KEY.fault.store(FAIL_LOAD, Ordering::Relaxed);
    assert!(matches!(KEY.bind(&OBJECT), Err(TlsError::Backend(_))));
    KEY.fault.store(FAIL_LOAD, Ordering::Relaxed);
    assert!(matches!(
        KEY.begin_detach(&OBJECT),
        Err(TlsError::Backend(_))
    ));
    assert!(matches!(KEY.current(), Ok(Some(t)) if ptr::eq(t, &OBJECT)));

    KEY.fault.store(FAIL_STORE, Ordering::Relaxed);
    assert!(matches!(
        KEY.begin_detach(&OBJECT),
        Err(TlsError::Backend(_))
    ));
    assert!(matches!(KEY.current(), Ok(Some(t)) if ptr::eq(t, &OBJECT)));

    KEY.fault.store(FAIL_AFTER_STORE, Ordering::Relaxed);
    assert!(matches!(
        KEY.begin_detach(&OBJECT),
        Err(TlsError::Backend(_))
    ));
    assert!(matches!(KEY.current(), Err(TlsError::Reentrant)));

    KEY.fault.store(FAIL_STORE, Ordering::Relaxed);
    assert!(matches!(KEY.end_detach(), Err(TlsError::Backend(_))));
    assert!(matches!(KEY.current(), Err(TlsError::Reentrant)));
    KEY.fault.store(FAIL_AFTER_STORE, Ordering::Relaxed);
    assert!(matches!(KEY.end_detach(), Err(TlsError::Backend(_))));
    assert!(matches!(KEY.current(), Ok(None)));
    assert_eq!(OBJECT.0.load(Ordering::Relaxed), 0);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn failed_exit_guard_does_not_deliver_an_unguarded_callback() {
    struct Guarded(AtomicU8);

    static KEY: StaticBindingKey<Guarded> = StaticBindingKey::new();
    static OBJECT: Guarded = Guarded(AtomicU8::new(0));

    impl StaticBinding for Guarded {
        fn on_exit(&'static self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn binding_key(&'static self) -> Option<&'static StaticBindingKey<Self>> {
            Some(&KEY)
        }
    }

    assert_eq!(KEY.bind(&OBJECT), Ok(()));
    assert_eq!(KEY.begin_detach(&OBJECT), Ok(()));
    assert_eq!(KEY.end_detach(), Ok(()));
    KEY.fault.store(FAIL_STORE, Ordering::Relaxed);
    // SAFETY: Simulate pthread's call with an installed static object's
    // address and a cleared native slot, after key creation.
    unsafe { StaticBindingKey::<Guarded>::destroy(ptr::from_ref(&OBJECT).cast_mut().cast()) };
    assert_eq!(OBJECT.0.load(Ordering::Relaxed), 0);
    assert!(matches!(KEY.current(), Ok(None)));

    KEY.fault.store(FAIL_AFTER_STORE, Ordering::Relaxed);
    // SAFETY: Same cleared pthread slot, this time with an ambiguous store.
    unsafe { StaticBindingKey::<Guarded>::destroy(ptr::from_ref(&OBJECT).cast_mut().cast()) };
    assert!(matches!(KEY.current(), Err(TlsError::Reentrant)));
    assert_eq!(KEY.end_detach(), Err(TlsError::NotInitialized));
    // SAFETY: pthread can run another destructor round on the leftover marker.
    unsafe { StaticBindingKey::<Guarded>::destroy(StaticBindingKey::<Guarded>::marker(&EXITING)) };
    assert_eq!(OBJECT.0.load(Ordering::Relaxed), 0);
}

#[cfg(target_os = "windows")]
#[test]
fn deleting_fiber_callback_never_clears_the_callers_binding() {
    static KEY: StaticBindingKey<FaultProbe> = StaticBindingKey::new();
    static PARENT: FaultProbe = FaultProbe(AtomicU8::new(0));
    static CHILD: FaultProbe = FaultProbe(AtomicU8::new(0));

    assert_eq!(KEY.bind(&PARENT), Ok(()));
    // SAFETY: Simulate DeleteFiber's callback in an already-bound parent
    // with the address of a second process-lifetime object of the right type.
    unsafe { StaticBindingKey::<FaultProbe>::destroy(ptr::from_ref(&CHILD).cast_mut().cast()) };
    assert_eq!(CHILD.0.load(Ordering::Relaxed), 1);
    assert_eq!(PARENT.0.load(Ordering::Relaxed), 0);
    assert!(matches!(KEY.current(), Ok(Some(t)) if ptr::eq(t, &PARENT)));
    assert_eq!(KEY.begin_detach(&PARENT), Ok(()));
    assert_eq!(KEY.end_detach(), Ok(()));
}
