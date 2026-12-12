//! Single-threaded shared ownership with explicit allocator-backed control blocks.
//! Counter changes are fallible by default, and `Rc` and `Weak` never implement `Send` or `Sync`.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

use core::{
    alloc::Layout,
    cell::Cell,
    marker::PhantomData,
    mem::{ManuallyDrop, MaybeUninit},
    ops::Deref,
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocRequest, Release, ReserveError, TryClone, TryDowngrade, TryNewIn, TryUpgrade,
};
pub use allocx_core::{
    BuildError as SharedAllocError, BuildParts as SharedAllocParts, RefCountError,
};

#[cfg(test)]
use std::assert_eq;

struct ControlBlock<T, A> {
    strong: Cell<usize>,
    weak: Cell<usize>,
    request: AllocRequest,
    allocator: ManuallyDrop<A>,
    payload: MaybeUninit<T>,
}

/// A single-threaded shared owner allocated in an explicit allocator domain.
pub struct Rc<T, A: Release> {
    pointer: NonNull<ControlBlock<T, A>>,
    marker: PhantomData<(*const (), ControlBlock<T, A>)>,
}

/// A non-owning handle that keeps an `Rc` control block alive.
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
    /// Allocates one control block and moves `value` into it.
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, SharedAllocError<T, A>> {
        let request = match AllocRequest::try_new(Layout::new::<ControlBlock<T, A>>()) {
            Ok(request) => request,
            Err(_) => {
                return Err(SharedAllocError::new(
                    ReserveError::CapacityOverflow,
                    value,
                    allocator,
                ));
            }
        };
        let allocation = match allocator.try_allocate(request) {
            Ok(allocation) => allocation,
            Err(error) => {
                return Err(SharedAllocError::new(
                    ReserveError::Alloc(error),
                    value,
                    allocator,
                ));
            }
        };
        let pointer = allocation.cast::<ControlBlock<T, A>>();
        let control = ControlBlock {
            strong: Cell::new(1),
            weak: Cell::new(1),
            request,
            allocator: ManuallyDrop::new(allocator),
            payload: MaybeUninit::new(value),
        };
        // SAFETY: `try_allocate` returned a unique block with this exact layout and alignment;
        // writing the complete control block initializes its allocator, counters, and payload.
        unsafe { pointer.as_ptr().write(control) };
        Ok(Self {
            pointer,
            marker: PhantomData,
        })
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
        let control_pointer = this.pointer.as_ptr();
        // SAFETY: `this` owns a strong count, so the control block is live.
        if unsafe { (*control_pointer).strong.get() } != 1 {
            return Err(this);
        }
        // SAFETY: The consumed `this` is the unique strong owner, so no other Rc can race this set.
        unsafe { (*control_pointer).strong.set(0) };
        let this = ManuallyDrop::new(this);
        // SAFETY: The unique strong count was set to zero, and the payload is still initialized.
        let value = unsafe { ptr::read(ptr::addr_of!((*control_pointer).payload).cast::<T>()) };
        // SAFETY: The sentinel is still one live weak count and this call consumes it exactly once.
        unsafe { release_weak(this.pointer) };
        Ok(value)
    }
}

impl<T, A: Release> Weak<T, A> {
    /// Returns the number of live strong owners, which may be zero.
    pub fn strong_count(&self) -> usize {
        // SAFETY: This `Weak` owns an explicit weak count and keeps the control block allocated.
        unsafe { strong_counter(self.pointer).get() }
    }

    /// Returns the number of explicit weak owners in this control block.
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

    /// Creates a strong owner if the payload has not begun destruction.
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

unsafe fn free_control_block<T, A: Release>(mut pointer: NonNull<ControlBlock<T, A>>) {
    let (request, allocator) = {
        // SAFETY: The caller established that the final weak count was consumed; no aliases remain.
        let control = unsafe { pointer.as_mut() };
        let request = control.request;
        // SAFETY: The allocator is initialized and is taken only on the unique final release path.
        let allocator = unsafe { ManuallyDrop::take(&mut control.allocator) };
        (request, allocator)
    };
    // SAFETY: The allocator and exact request are the pair that created this live control block.
    unsafe { allocator.release(pointer.cast(), request) };
    drop(allocator);
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Clone for Rc<T, A> {
    fn clone(&self) -> Self {
        match <Self as TryClone>::try_clone(self) {
            Ok(clone) => clone,
            Err(_) => panic!("Rc strong count overflow"),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Rc<T, A> {
    /// Creates a weak handle, panicking only if the weak count is exhausted.
    pub fn downgrade(this: &Self) -> Weak<T, A> {
        match <Self as TryDowngrade>::try_downgrade(this) {
            Ok(weak) => weak,
            Err(_) => panic!("Rc weak count overflow"),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Clone for Weak<T, A> {
    fn clone(&self) -> Self {
        match <Self as TryClone>::try_clone(self) {
            Ok(clone) => clone,
            Err(_) => panic!("Rc weak count overflow"),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Weak<T, A> {
    /// Upgrades to a strong owner, panicking only if the strong count is exhausted.
    pub fn upgrade(&self) -> Option<Rc<T, A>> {
        match <Self as TryUpgrade>::try_upgrade(self) {
            Ok(owner) => owner,
            Err(_) => panic!("Rc strong count overflow"),
        }
    }
}
