pub use self::{strong::TryDowngrade, weak::TryUpgrade};

use core::{
    borrow::{Borrow, BorrowMut},
    convert::Infallible,
};

use crate::{
    BuildError, BuildInError, InsertError, Inspect, PushError, RecoverBuild, Release, ReserveError,
};

/// A single dynamic interface for an allocator that also supports inspection.
pub trait InspectableRelease: Release + Inspect {}

impl<A: Release + Inspect + ?Sized> InspectableRelease for A {}

/// Acquires another owner of the same type, without requiring standard [`Clone`].
///
/// Copies must preserve equality, ordering and hashing where applicable. They may
/// share storage (e.g. counted handles). On error the source remains usable and no
/// extra owner remains. User callbacks, including element clones, may still panic.
/// These are semantic requirements of a safe trait, not premises for unsafe code.
pub trait TryClone: Sized {
    /// The specific failure of this operation (e.g. capacity or count overflow).
    type Error;

    /// Acquires one more value according to the type's ownership policy.
    fn try_clone(&self) -> Result<Self, Self::Error>;
}

/// An explicit adapter for values whose existing [`Clone`] is the desired policy.
///
/// The lack of an error variant does not rule out a panic in the wrapped clone.
pub struct ViaClone<T> {
    value: T,
}

impl<T> ViaClone<T> {
    /// Selects the wrapped value's standard clone operation.
    pub const fn new(value: T) -> Self {
        Self { value }
    }

    /// Borrows the wrapped value.
    pub const fn get(&self) -> &T {
        &self.value
    }

    /// Recovers the wrapped value.
    pub fn into_inner(self) -> T {
        self.value
    }
}

impl<T: Clone> TryClone for ViaClone<T> {
    type Error = Infallible;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        Ok(Self::new(self.value.clone()))
    }
}

/// An owner that publicly exposes its allocator handle.
pub trait AllocatorAware {
    /// The stored handle, which may itself be a borrow such as `&dyn Release`.
    type Allocator: Release;

    /// Borrows the handle; cloning it need not preserve domain identity.
    fn allocator(&self) -> &Self::Allocator;
}

/// Copies storage into any explicit destination domain, independently of [`TryClone`].
///
/// Failure may consume the destination handle but must clean up the destination
/// and leave the source usable. Elements retain their own clone semantics.
pub trait TryCloneIn: AllocatorAware {
    /// The same owner family rebound to the destination handle, including its lifetime.
    type Cloned<B: Release>: AllocatorAware<Allocator = B>;

    /// Copies into storage owned by `allocator`; the source handle need not implement Clone.
    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError>;
}

/// Constructs an owner of a borrowed view; failure returns the original handle.
pub trait TryFromBorrowedIn<B: ?Sized, A: Release>: Sized + Borrow<B> + BorrowMut<B> {
    /// Builds the owned representation without modifying the borrowed source.
    fn try_from_borrowed_in(value: &B, allocator: A) -> Result<Self, BuildInError<A>>;
}

/// Creates an empty owner without allocating storage.
pub trait NewIn: AllocatorAware + Sized {
    /// Takes ownership of the supplied handle.
    fn new_in(allocator: Self::Allocator) -> Self;
}

/// Creates an empty owner with reserved capacity.
pub trait TryWithCapacityIn: NewIn {
    /// Reserves at least this many elements (bytes for strings). Failure may consume the handle.
    fn try_with_capacity_in(
        capacity: usize,
        allocator: Self::Allocator,
    ) -> Result<Self, ReserveError>;
}

/// A collection that supports explicit capacity growth.
pub trait TryReserve {
    /// Reserves additional elements (bytes for strings), preserving contents and capacity on error.
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError>;
}

/// Accepts one item without implying an insertion order.
pub trait TryPush<T> {
    /// On failure returns the input, leaving the collection unchanged.
    fn try_push(&mut self, value: T) -> Result<(), PushError<T>>;
}

/// Accepts one item at the back of a sequence.
pub trait TryPushBack<T> {
    /// Appends an item or returns it without changing the sequence.
    fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>>;
}

/// Accepts one item at the front of a sequence.
pub trait TryPushFront<T> {
    /// Prepends an item or returns it without changing the sequence.
    fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>>;
}

/// Inserts by element index, not by byte offset or key.
pub trait TryInsertAt<T> {
    /// Inserts at `0..=len`, returning the item unchanged on index or capacity failure.
    fn try_insert_at(&mut self, index: usize, value: T) -> Result<(), InsertError<T>>;
}

/// Extends a collection while borrowing the caller's iterator.
pub trait TryExtend<T> {
    /// Stops on the first `None`. On failure retains the prefix, returns
    /// the rejected item and leaves input just after it. Successful
    /// replacements count as committed items, even if length is unchanged.
    fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>>;
}

/// Builds a collection with a recoverable committed prefix and unconsumed tail.
pub trait TryFromIterIn: AllocatorAware + Sized {
    /// An input item, including both key and value for maps.
    type Item;
    /// The failed item is mandatory unless reservation can fail before the first `next`.
    type Error<I: Iterator<Item = Self::Item>>: RecoverBuild<Partial = Self, Remaining = I, Failed: Into<Option<Self::Item>>>;

    /// Builds in an explicit domain. A failure retains ownership of all pending input.
    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: Self::Allocator,
    ) -> Result<Self, Self::Error<I::IntoIter>>;

    /// Uses the selected handle type's default, not a library-selected global allocator.
    fn try_from_iter<I: IntoIterator<Item = Self::Item>>(
        input: I,
    ) -> Result<Self, Self::Error<I::IntoIter>>
    where
        Self::Allocator: Default,
    {
        Self::try_from_iter_in(input, Self::Allocator::default())
    }
}

/// Constructs a single-value owner without consuming either input on failure.
pub trait TryNewIn<T, A: Release>: Sized {
    /// Returns the original value and allocator if storage could not be obtained.
    fn try_new_in(value: T, allocator: A) -> Result<Self, BuildError<T, A>>;
}

mod strong {
    use super::weak::TryUpgrade;
    use crate::RefCountError;

    /// A strong owner capable of producing a weak owner of the same family.
    pub trait TryDowngrade: Sized {
        /// The matching weak handle.
        type Weak: TryUpgrade<Strong = Self>;

        /// Increments the weak count or returns overflow without acquiring a count.
        fn try_downgrade(&self) -> Result<Self::Weak, RefCountError>;
    }
}

mod weak {
    use super::strong::TryDowngrade;
    use crate::RefCountError;

    /// A weak owner capable of acquiring a live strong owner of the same family.
    pub trait TryUpgrade: Sized {
        /// The matching strong handle.
        type Strong: TryDowngrade<Weak = Self>;

        /// Returns `Ok(None)` after expiration, never for reference count overflow.
        fn try_upgrade(&self) -> Result<Option<Self::Strong>, RefCountError>;
    }
}
