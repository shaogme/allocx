//! A fixed-layout owner of one initialized value.

use core::{
    alloc::Layout,
    marker::PhantomData,
    mem::{ManuallyDrop, size_of},
    ptr::{self, NonNull},
};

use crate::{AllocRequest, BuildError, ExactBase, Release, ReserveError};

// The storage owns raw bytes only. It releases them even if initialization
// never completes or the initialized value's destructor unwinds.
struct ValueStorage<T, A: Release> {
    // Present exactly when T is non-zero-sized. Its immutable layout is
    // always Layout::new::<T>(), so no runtime request or capacity is needed.
    base: Option<ExactBase>,
    allocator: A,
    marker: PhantomData<T>,
}

/// Exclusively owns one value and the allocator that issued its storage.
/// Zero-sized values are owned without allocating.
pub struct OwnedValue<T, A: Release> {
    storage: ValueStorage<T, A>,
}

// SAFETY: The value, original endpoint and unique exact token move together.
unsafe impl<T: Send, A: Release + Send> Send for OwnedValue<T, A> {}

// SAFETY: Shared access only borrows the value and original endpoint.
unsafe impl<T: Sync, A: Release + Sync> Sync for OwnedValue<T, A> {}

impl<T, A: Release> OwnedValue<T, A> {
    /// Allocates one slot, or returns both inputs unchanged on refusal.
    #[inline(always)]
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, BuildError<T, A>> {
        match ValueStorage::try_new(allocator) {
            Ok(storage) => Ok(Self::write(storage, value)),
            Err((error, allocator)) => Err(BuildError::new(error, value, allocator)),
        }
    }

    /// Returns the endpoint that owns this storage.
    pub const fn allocator(&self) -> &A {
        &self.storage.allocator
    }

    /// Borrows the initialized value.
    #[inline]
    pub fn get(&self) -> &T {
        // SAFETY: Construction initialized the slot, which remains live for
        // the shared borrow. A ZST uses an aligned, non-null base.
        unsafe { self.storage.pointer().as_ref() }
    }

    /// Exclusively borrows the initialized value.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        // SAFETY: As above; the exclusive owner borrow prevents aliasing.
        unsafe { self.storage.pointer().as_mut() }
    }

    /// Moves the value out and releases its storage without dropping the value.
    #[inline]
    pub fn into_inner(self) -> T {
        let owner = ManuallyDrop::new(self);
        // SAFETY: The slot holds one live value and is no longer borrowed.
        // Suppressing OwnedValue's destructor prevents dropping it twice.
        let value = unsafe { owner.storage.pointer().as_ptr().read() };
        // SAFETY: Transfer the storage once. OwnedValue will not access it
        // again. If dropping the endpoint panics, the local value still drops.
        drop(unsafe { ptr::read(&owner.storage) });
        value
    }

    /// Reserves the destination slot before cloning the value into it.
    #[inline]
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<OwnedValue<T, B>, ReserveError>
    where
        T: Clone,
    {
        let storage = ValueStorage::try_new(allocator).map_err(|(error, _)| error)?;
        let value = self.get().clone();
        Ok(OwnedValue::write(storage, value))
    }

    #[inline(always)]
    fn write(storage: ValueStorage<T, A>, value: T) -> Self {
        // SAFETY: The slot is aligned, writable and uninitialized (including
        // a logical ZST slot). After the write, the returned owner drops T.
        unsafe { storage.pointer().as_ptr().write(value) };
        Self { storage }
    }
}

impl<T, A: Release> Drop for OwnedValue<T, A> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: No live borrows remain. This is the only path that
        // destroys the initialized slot. The storage field drops afterward,
        // including when this destructor unwinds.
        unsafe { self.storage.pointer().as_ptr().drop_in_place() };
    }
}

impl<T, A: Release> ValueStorage<T, A> {
    #[inline(always)]
    fn request() -> Option<AllocRequest> {
        AllocRequest::try_new(Layout::new::<T>()).ok()
    }

    #[inline(always)]
    fn try_new(allocator: A) -> Result<Self, (ReserveError, A)> {
        let base = if let Some(request) = Self::request() {
            let block = match allocator.try_allocate(request.exact()) {
                Ok(block) => block,
                Err(error) => return Err((error.into(), allocator)),
            };
            let (base, witness) = block
                .try_into_exact()
                .expect("an exact goal always issues exact storage")
                .into_parts();
            debug_assert_eq!(witness, request);
            Some(base)
        } else {
            None
        };
        Ok(Self {
            base,
            allocator,
            marker: PhantomData,
        })
    }

    #[inline(always)]
    fn pointer(&self) -> NonNull<T> {
        if size_of::<T>() == 0 {
            NonNull::dangling()
        } else {
            // SAFETY: The sole constructor installs a token for every
            // non-ZST. Only the storage destructor ever takes it.
            unsafe { self.base.as_ref().unwrap_unchecked() }
                .pointer()
                .cast()
        }
    }
}

impl<T, A: Release> Drop for ValueStorage<T, A> {
    #[inline]
    fn drop(&mut self) {
        let Some(request) = Self::request() else {
            return;
        };
        // SAFETY: The non-ZST request implies a token, which is taken once
        // here. No initialized value or outstanding references remain.
        unsafe {
            let base = self.base.take().unwrap_unchecked();
            self.allocator.release(base.into_live(request));
        }
    }
}
