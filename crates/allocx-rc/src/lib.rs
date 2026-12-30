//! Single-threaded shared ownership with explicit allocator-backed control blocks.
//! Counter changes are fallible by default, and `Rc` and `Weak` never implement `Send` or `Sync`.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

pub use allocx_core::{
    BuildError as SharedAllocError, BuildParts as SharedAllocParts, RefCountError,
};

use core::{
    alloc::Layout,
    cell::Cell,
    fmt,
    marker::PhantomData,
    mem::{self, ManuallyDrop, MaybeUninit},
    ops::Deref,
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocRequest, ExactBase, Release, ReserveError, TryClone, TryDefaultIn, TryDowngrade, TryNewIn,
    TryUpgrade,
};

#[cfg(test)]
use std::assert_eq;

#[cfg(feature = "serde")]
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeSeed, Error as SerdeError},
};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{PanicReport, Site};

/// A weak self-reference could not be constructed.
pub enum CyclicError<F, A, E> {
    /// Allocation failed before invoking the initializer. Both inputs are recoverable.
    Allocate(SharedAllocError<F, A>),
    /// The initializer returned an error. Any escaped weak handles keep the block alive.
    Init(E),
}

// Initializers are normally closures, so do not require them to implement Debug.
impl<F, A, E: fmt::Debug> fmt::Debug for CyclicError<F, A, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allocate(error) => f.debug_tuple("Allocate").field(&error.error()).finish(),
            Self::Init(error) => f.debug_tuple("Init").field(error).finish(),
        }
    }
}

/// Failure before a copy-on-write operation could replace the current owner.
#[derive(Debug, Eq, PartialEq)]
pub enum MakeMutError<E> {
    /// Reserving a new control block failed.
    Reserve(ReserveError),
    /// A shared payload could not be copied.
    Payload(E),
}

struct ControlBlock<T, A> {
    strong: Cell<usize>,
    weak: Cell<usize>,
    storage: ExactBase,
    allocator: ManuallyDrop<A>,
    payload: MaybeUninit<T>,
}

/// A single-threaded shared owner allocated in an explicit allocator domain.
///
/// Even with a thread-safe payload and allocator, this handle cannot cross threads.
///
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_rc::Rc;
/// fn check<A: Release + Send + Sync>() {
///     fn require_send<H: Send>() {}
///     require_send::<Rc<usize, A>>();
/// }
/// ```
///
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_rc::Rc;
/// fn check<A: Release + Send + Sync>() {
///     fn require_sync<H: Sync>() {}
///     require_sync::<Rc<usize, A>>();
/// }
/// ```
pub struct Rc<T, A: Release> {
    pointer: NonNull<ControlBlock<T, A>>,
    marker: PhantomData<(*const (), ControlBlock<T, A>)>,
}

/// A non-owning handle that keeps an `Rc` control block alive.
///
/// Even with a thread-safe payload and allocator, this handle cannot cross threads.
///
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_rc::Weak;
/// fn check<A: Release + Send + Sync>() {
///     fn require_send<H: Send>() {}
///     require_send::<Weak<usize, A>>();
/// }
/// ```
///
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_rc::Weak;
/// fn check<A: Release + Send + Sync>() {
///     fn require_sync<H: Sync>() {}
///     require_sync::<Weak<usize, A>>();
/// }
/// ```
pub struct Weak<T, A: Release> {
    pointer: NonNull<ControlBlock<T, A>>,
    marker: PhantomData<(*const (), ControlBlock<T, A>)>,
}

struct ImplicitWeakGuard<T, A: Release> {
    pointer: NonNull<ControlBlock<T, A>>,
    marker: PhantomData<ControlBlock<T, A>>,
}

/// # Safety
/// The control block must remain allocated for `'a`; the caller must keep access limited to this
/// counter so it cannot alias payload destruction.
unsafe fn strong_counter<'a, T, A>(pointer: NonNull<ControlBlock<T, A>>) -> &'a Cell<usize> {
    // SAFETY: The caller guarantees the allocation is live, and the raw projection references
    // only the strong counter rather than creating a shared reference to the payload.
    unsafe { &*ptr::addr_of!((*pointer.as_ptr()).strong) }
}

/// # Safety
/// The control block must remain allocated for `'a`; the caller must keep access limited to this
/// counter so it cannot alias payload destruction.
unsafe fn weak_counter<'a, T, A>(pointer: NonNull<ControlBlock<T, A>>) -> &'a Cell<usize> {
    // SAFETY: The caller guarantees the allocation is live, and the raw projection references
    // only the weak counter rather than creating a shared reference to the payload.
    unsafe { &*ptr::addr_of!((*pointer.as_ptr()).weak) }
}

// The only token entitled to initialize a payload and publish its first strong count.
// Its ordinary Weak destructor rolls back on either initializer error or unwind.
struct Pending<T, A: Release>(Weak<T, A>);

impl<T, A: Release> Pending<T, A> {
    fn reserve(allocator: A) -> Result<Self, (ReserveError, A)> {
        let Ok(request) = AllocRequest::try_new(Layout::new::<ControlBlock<T, A>>()) else {
            return Err((ReserveError::CapacityOverflow, allocator));
        };
        let allocation = match allocator.try_allocate(request.exact()) {
            Ok(allocation) => allocation,
            Err(error) => return Err((ReserveError::Alloc(error), allocator)),
        };
        let (storage, witness) = allocation
            .try_into_exact()
            .expect("exact control block")
            .into_parts();
        debug_assert_eq!(witness, request);
        let pointer = storage.pointer().cast::<ControlBlock<T, A>>();
        let control = ControlBlock {
            strong: Cell::new(0),
            weak: Cell::new(1),
            storage,
            allocator: ManuallyDrop::new(allocator),
            payload: MaybeUninit::uninit(),
        };
        // SAFETY: The unique block has the exact control layout. No handle has escaped yet.
        unsafe { pointer.as_ptr().write(control) };
        Ok(Self(Weak {
            pointer,
            marker: PhantomData,
        }))
    }

    fn publish(self, value: T) -> Rc<T, A> {
        // Convert the constructor's weak ticket into the implicit one without changing
        // its count. Other weak handles can touch only the counters until publication.
        let pointer = ManuallyDrop::new(self.0).pointer;
        // SAFETY: Pending owns the uninitialized slot exclusively. Only this token can
        // perform 0 -> 1; ordinary upgrades require a nonzero strong count.
        unsafe {
            ptr::addr_of_mut!((*pointer.as_ptr()).payload)
                .cast::<T>()
                .write(value);
            strong_counter(pointer).set(1);
        }
        Rc {
            pointer,
            marker: PhantomData,
        }
    }
}

impl<T: Default, A: Release> TryDefaultIn for Rc<T, A> {
    type DefaultAllocator = A;
    type Error = SharedAllocError<T, A>;

    fn try_default_in(allocator: A) -> Result<Self, Self::Error> {
        <Self as TryNewIn<T, A>>::try_new_in(T::default(), allocator)
    }
}

impl<T, A: Release> TryNewIn<T, A> for Rc<T, A> {
    fn try_new_in(value: T, allocator: A) -> Result<Self, SharedAllocError<T, A>> {
        Self::try_new_in(value, allocator)
    }
}

impl<T, A: Release> TryClone for Rc<T, A> {
    type Error = RefCountError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        self.clone_handle()
    }
}

impl<T, A: Release> TryClone for Weak<T, A> {
    type Error = RefCountError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        self.clone_handle()
    }
}

impl<T, A: Release> TryDowngrade for Rc<T, A> {
    type Weak = Weak<T, A>;

    fn try_downgrade(&self) -> Result<Self::Weak, RefCountError> {
        self.acquire_weak()
    }
}

impl<T, A: Release> TryUpgrade for Weak<T, A> {
    type Strong = Rc<T, A>;

    fn try_upgrade(&self) -> Result<Option<Self::Strong>, RefCountError> {
        self.acquire_strong()
    }
}

impl<T, A: Release> Rc<T, A> {
    /// Like [`Self::try_new_in`], but panics if storage cannot be acquired.
    /// To recover the value and allocator on refusal, use the fallible constructor.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn new_in(value: T, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_new_in(value, allocator),
            const { Site::new("Rc::new_in") },
        )
    }

    /// Allocates one control block and moves `value` into it.
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, SharedAllocError<T, A>> {
        match Pending::reserve(allocator) {
            Ok(pending) => Ok(pending.publish(value)),
            Err((error, allocator)) => Err(SharedAllocError::new(error, value, allocator)),
        }
    }

    /// Builds a payload that may store a weak reference to itself.
    ///
    /// The borrowed construction ticket counts as an explicit weak owner during
    /// `init`. Upgrades return `Ok(None)` until successful initialization converts
    /// it into the implicit ticket. This does not collect cycles of strong owners.
    ///
    /// Allocation failure returns the uncalled initializer and allocator. If `init`
    /// fails or panics, escaped weak handles (even in the error) permanently fail to
    /// upgrade and keep the allocator alive until the last such handle is dropped.
    pub fn try_new_cyclic_in<F, E>(init: F, allocator: A) -> Result<Self, CyclicError<F, A, E>>
    where
        F: FnOnce(&Weak<T, A>) -> Result<T, E>,
    {
        let pending = match Pending::reserve(allocator) {
            Ok(pending) => pending,
            Err((error, allocator)) => {
                return Err(CyclicError::Allocate(SharedAllocError::new(
                    error, init, allocator,
                )));
            }
        };
        let value = init(&pending.0).map_err(CyclicError::Init)?;
        Ok(pending.publish(value))
    }

    /// Makes the payload exclusive, using `allocator` only if separation is needed.
    ///
    /// A unique owner with no weak handles keeps its block. Otherwise this reserves
    /// a fresh block, moving the payload if it can claim the last strong count or
    /// calling [`TryClone::try_clone`] on the payload if still shared. Existing weak
    /// handles (including those inside the payload) always refer to the old block.
    ///
    /// The supplied handle is consumed and dropped if unused or on failure.
    /// Allocation or cloning failure leaves `this` pointing to its original block.
    pub fn try_make_mut_in(this: &mut Self, allocator: A) -> Result<&mut T, MakeMutError<T::Error>>
    where
        T: TryClone,
    {
        Self::make_mut(this, |_| allocator)
    }

    /// Like [`Self::try_make_mut_in`], cloning the stored allocator handle only
    /// if separation is needed.
    pub fn try_make_mut(this: &mut Self) -> Result<&mut T, MakeMutError<T::Error>>
    where
        T: TryClone,
        A: Clone,
    {
        Self::make_mut(this, |owner| {
            // SAFETY: Our strong ticket keeps the allocator field initialized. Only
            // this field is borrowed.
            let allocator = unsafe { &*ptr::addr_of!((*owner.pointer.as_ptr()).allocator) };
            A::clone(allocator)
        })
    }

    fn make_mut(
        this: &mut Self,
        allocator: impl FnOnce(&Self) -> A,
    ) -> Result<&mut T, MakeMutError<T::Error>>
    where
        T: TryClone,
    {
        if Self::is_unique(this) {
            drop(allocator);
        } else {
            let pending = Pending::reserve(allocator(this))
                .map_err(|(error, _)| MakeMutError::Reserve(error))?;
            // SAFETY: Recheck strong ownership *after* all allocator callbacks.
            // On success we immediately retire this handle without running its Drop.
            if let Some(value) = unsafe { this.take_if_last() } {
                let old = ManuallyDrop::new(mem::replace(this, pending.publish(value)));
                // SAFETY: The payload moved. Consume its implicit ticket exactly once,
                // only after installing the new owner in case the old allocator panics.
                unsafe { release_weak(old.pointer) };
            } else {
                let value = T::try_clone(this.get()).map_err(MakeMutError::Payload)?;
                // The old owner can become the last one during the callback.
                drop(mem::replace(this, pending.publish(value)));
            }
        }
        // SAFETY: Either the original block was exclusive, or the new one has
        // never been shared. No weak handle can create another owner. Project
        // only the initialized payload for the exclusive lifetime of this borrow.
        unsafe { Ok(&mut *ptr::addr_of_mut!((*this.pointer.as_ptr()).payload).cast::<T>()) }
    }

    fn is_unique(this: &mut Self) -> bool {
        // No thread or user callback can change the counts between these reads.
        Self::strong_count(this) == 1 && Self::weak_count(this) == 0
    }

    /// Returns a shared reference to the payload.
    pub fn get(&self) -> &T {
        // SAFETY: Every `Rc` is a strong owner, so the payload remains initialized until this
        // handle is dropped; the field projection avoids borrowing the counters or allocator.
        let payload = unsafe { ptr::addr_of!((*self.pointer.as_ptr()).payload).cast::<T>() };
        // SAFETY: The strong owner keeps this initialized payload alive for the returned borrow.
        unsafe { &*payload }
    }

    /// Returns the number of live strong owners in this control block.
    pub fn strong_count(this: &Self) -> usize {
        // SAFETY: A live `Rc` keeps its control block allocated.
        unsafe { strong_counter(this.pointer).get() }
    }

    /// Returns the number of explicit weak owners, excluding the implicit payload sentinel.
    pub fn weak_count(this: &Self) -> usize {
        // SAFETY: A live `Rc` keeps its control block allocated.
        unsafe { weak_counter(this.pointer).get() - 1 }
    }

    /// Increments the strong count without cloning the payload or allocator.
    pub fn try_clone(&self) -> Result<Self, RefCountError> {
        <Self as TryClone>::try_clone(self)
    }

    fn clone_handle(&self) -> Result<Self, RefCountError> {
        // SAFETY: `self` owns a strong count, so the control block is live and strong is nonzero.
        let strong = unsafe { strong_counter(self.pointer) };
        increment(strong, usize::MAX, RefCountError::StrongCountOverflow)?;
        Ok(Self {
            pointer: self.pointer,
            marker: PhantomData,
        })
    }

    /// Creates a weak handle without cloning the payload or allocator.
    pub fn try_downgrade(&self) -> Result<Weak<T, A>, RefCountError> {
        <Self as TryDowngrade>::try_downgrade(self)
    }

    fn acquire_weak(&self) -> Result<Weak<T, A>, RefCountError> {
        // SAFETY: `self` owns a strong count, so the control block is live.
        let weak = unsafe { weak_counter(self.pointer) };
        increment(weak, usize::MAX, RefCountError::WeakCountOverflow)?;
        Ok(Weak {
            pointer: self.pointer,
            marker: PhantomData,
        })
    }

    /// Takes the payload if this is the only strong owner, preserving this handle otherwise.
    pub fn try_unwrap(this: Self) -> Result<T, Self> {
        // SAFETY: This consumes the owner. Success suppresses its ordinary Drop below.
        let Some(value) = (unsafe { this.take_if_last() }) else {
            return Err(this);
        };
        let this = ManuallyDrop::new(this);
        // SAFETY: The sentinel is still one live weak count and this call consumes it exactly once.
        unsafe { release_weak(this.pointer) };
        Ok(value)
    }

    /// # Safety
    /// The caller exclusively owns this handle. On success, it must not access
    /// the payload or drop the handle, and must release the implicit weak once.
    unsafe fn take_if_last(&self) -> Option<T> {
        // SAFETY: Our strong ticket keeps the counter live.
        let strong = unsafe { strong_counter(self.pointer) };
        if strong.get() != 1 {
            return None;
        }
        strong.set(0);
        // SAFETY: No other strong owner remains, and no upgrade can succeed.
        Some(unsafe {
            ptr::addr_of!((*self.pointer.as_ptr()).payload)
                .cast::<T>()
                .read()
        })
    }
}

impl<T, A: Release> Weak<T, A> {
    /// Returns the number of live strong owners, which may be zero.
    pub fn strong_count(&self) -> usize {
        // SAFETY: This `Weak` owns an explicit weak count and keeps the control block allocated.
        unsafe { strong_counter(self.pointer).get() }
    }

    /// Returns a snapshot of the explicit weak count, including the borrowed
    /// constructor ticket during cyclic initialization.
    pub fn weak_count(&self) -> usize {
        // SAFETY: This `Weak` keeps the control block allocated.
        let count = unsafe { weak_counter(self.pointer).get() };
        if unsafe { strong_counter(self.pointer).get() } > 0 {
            count - 1
        } else {
            count
        }
    }

    /// Increments the weak count without cloning the payload or allocator.
    pub fn try_clone(&self) -> Result<Self, RefCountError> {
        <Self as TryClone>::try_clone(self)
    }

    fn clone_handle(&self) -> Result<Self, RefCountError> {
        // SAFETY: This `Weak` owns an explicit count, so the control block is live.
        let weak = unsafe { weak_counter(self.pointer) };
        increment(weak, usize::MAX, RefCountError::WeakCountOverflow)?;
        Ok(Self {
            pointer: self.pointer,
            marker: PhantomData,
        })
    }

    /// Creates a strong owner only after initialization and before destruction.
    pub fn try_upgrade(&self) -> Result<Option<Rc<T, A>>, RefCountError> {
        <Self as TryUpgrade>::try_upgrade(self)
    }

    fn acquire_strong(&self) -> Result<Option<Rc<T, A>>, RefCountError> {
        // SAFETY: This `Weak` owns an explicit count, so the control block is live.
        let strong = unsafe { strong_counter(self.pointer) };
        if strong.get() == 0 {
            return Ok(None);
        }
        increment(strong, usize::MAX, RefCountError::StrongCountOverflow)?;
        Ok(Some(Rc {
            pointer: self.pointer,
            marker: PhantomData,
        }))
    }
}

#[cfg(test)]
#[test]
fn increment_respects_an_injected_small_limit() {
    let full = Cell::new(usize::MAX);
    assert_eq!(
        increment(&full, usize::MAX, RefCountError::WeakCountOverflow),
        Err(RefCountError::WeakCountOverflow)
    );
    assert_eq!(full.get(), usize::MAX);
    let counter = Cell::new(1);
    assert_eq!(
        increment(&counter, 2, RefCountError::StrongCountOverflow),
        Ok(())
    );
    assert_eq!(counter.get(), 2);
    assert_eq!(
        increment(&counter, 2, RefCountError::StrongCountOverflow),
        Err(RefCountError::StrongCountOverflow)
    );
    assert_eq!(counter.get(), 2);
}

impl<T, A: Release> Drop for Rc<T, A> {
    fn drop(&mut self) {
        let control_pointer = self.pointer.as_ptr();
        let remaining = {
            // SAFETY: This handle owns one strong count and therefore keeps the block live.
            let strong = unsafe { &(*control_pointer).strong };
            let remaining = strong.get() - 1;
            strong.set(remaining);
            remaining
        };
        if remaining == 0 {
            let guard = ImplicitWeakGuard {
                pointer: self.pointer,
                marker: PhantomData,
            };
            // SAFETY: The count reached zero, so no strong handle can borrow the initialized
            // payload. Clearing the count prevents any weak upgrade before running user Drop.
            let payload = unsafe { ptr::addr_of_mut!((*control_pointer).payload).cast::<T>() };
            // SAFETY: The last strong owner exclusively owns this initialized payload slot.
            unsafe { ptr::drop_in_place(payload) };
            drop(guard);
        }
    }
}

impl<T, A: Release> Drop for Weak<T, A> {
    fn drop(&mut self) {
        // SAFETY: This handle owns one explicit weak count.
        unsafe { release_weak(self.pointer) };
    }
}

impl<T, A: Release> Drop for ImplicitWeakGuard<T, A> {
    fn drop(&mut self) {
        // SAFETY: The last strong owner created this guard for the one implicit sentinel.
        unsafe { release_weak(self.pointer) };
    }
}

impl<T, A: Release> Deref for Rc<T, A> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.get()
    }
}

fn increment(
    counter: &Cell<usize>,
    limit: usize,
    error: RefCountError,
) -> Result<(), RefCountError> {
    let current = counter.get();
    if current >= limit {
        return Err(error);
    }
    let Some(next) = current.checked_add(1) else {
        return Err(error);
    };
    counter.set(next);
    Ok(())
}

unsafe fn release_weak<T, A: Release>(pointer: NonNull<ControlBlock<T, A>>) {
    let remaining = {
        // SAFETY: The caller owns one weak count, and that count keeps this block allocated.
        let weak = unsafe { weak_counter(pointer) };
        let remaining = weak.get() - 1;
        weak.set(remaining);
        remaining
    };
    if remaining == 0 {
        // SAFETY: Zero weak owners means no other handle can access the block or allocator.
        unsafe { free_control_block(pointer) };
    }
}

unsafe fn free_control_block<T, A: Release>(pointer: NonNull<ControlBlock<T, A>>) {
    let request = AllocRequest::try_new(Layout::new::<ControlBlock<T, A>>())
        .expect("control has nonzero counters");
    // SAFETY: The final weak count owns both fields. Move them directly out of the
    // header without borrowing the possibly uninitialized or already dropped payload.
    let storage = unsafe { ptr::addr_of!((*pointer.as_ptr()).storage).read() };
    let allocator =
        ManuallyDrop::into_inner(unsafe { ptr::addr_of!((*pointer.as_ptr()).allocator).read() });
    // SAFETY: Pending reserved this exact fixed layout. No handle remains; only
    // the header held the token and neither field is accessed after release.
    unsafe { allocator.release(storage.into_live(request)) };
    drop(allocator);
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Clone for Rc<T, A> {
    #[track_caller]
    fn clone(&self) -> Self {
        PanicReport::or_raise(
            <Self as TryClone>::try_clone(self),
            const { Site::new("Rc::clone") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Rc<T, A> {
    /// Creates a weak handle, panicking only if the weak count is exhausted.
    #[track_caller]
    pub fn downgrade(this: &Self) -> Weak<T, A> {
        PanicReport::or_raise(
            <Self as TryDowngrade>::try_downgrade(this),
            const { Site::new("Rc::downgrade") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Clone for Weak<T, A> {
    #[track_caller]
    fn clone(&self) -> Self {
        PanicReport::or_raise(
            <Self as TryClone>::try_clone(self),
            const { Site::new("Rc::Weak::clone") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Weak<T, A> {
    /// Upgrades to a strong owner, panicking only if the strong count is exhausted.
    #[track_caller]
    pub fn upgrade(&self) -> Option<Rc<T, A>> {
        PanicReport::or_raise(
            <Self as TryUpgrade>::try_upgrade(self),
            const { Site::new("Rc::Weak::upgrade") },
        )
    }
}

#[cfg(feature = "serde")]
impl<T: Serialize, A: Release> Rc<T, A> {
    /// Encodes the payload only; repeated references encode repeated values.
    /// Use an application identity table to represent sharing or cycles.
    pub fn as_serde_value(&self) -> &impl Serialize {
        self.get()
    }
}

/// Constructs a **new**, unshared strong owner in the supplied domain for each payload.
#[cfg(feature = "serde")]
pub struct RcValueSeed<T, A> {
    allocator: A,
    value: PhantomData<fn() -> T>,
}

#[cfg(feature = "serde")]
impl<T, A> RcValueSeed<T, A> {
    /// Selects the destination without serializing its allocator.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
            value: PhantomData,
        }
    }
}

#[cfg(feature = "serde")]
impl<'de, T: Deserialize<'de>, A: Release> DeserializeSeed<'de> for RcValueSeed<T, A> {
    type Value = Rc<T, A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        Rc::try_new_in(T::deserialize(d)?, self.allocator).map_err(|e| D::Error::custom(e.error()))
    }
}
