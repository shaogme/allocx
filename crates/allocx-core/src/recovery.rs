#[cfg(feature = "panic-report")]
use crate::panic_report::{DescribePanic, PanicCause, Unit};

use crate::ReserveError;

/// A reference count could not be increased. No new handle was produced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefCountError {
    /// The number of shared owners reached its representable limit.
    StrongCountOverflow,
    /// The number of weak owners reached its representable limit.
    WeakCountOverflow,
}

/// Failure while mapping a sequence with a fallible element operation.
#[derive(Debug, Eq, PartialEq)]
pub enum MapBuildError<E> {
    /// The outer collection could not acquire storage.
    Reserve(ReserveError),
    /// The callback failed; the destination prefix has been cleaned up.
    Element {
        /// Zero-based position of the failing element.
        index: usize,
        /// The original callback error.
        cause: E,
    },
}

/// A failed push that retains the uncommitted input.
#[derive(Debug)]
pub struct PushError<T> {
    error: ReserveError,
    value: T,
}

impl<T> PushError<T> {
    /// Pairs the capacity failure with the item that could not be stored.
    pub const fn new(error: ReserveError, value: T) -> Self {
        Self { error, value }
    }

    /// Returns the capacity or allocation error.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Recovers the uncommitted input.
    pub fn into_value(self) -> T {
        self.value
    }
}

impl PushError<char> {
    /// Recovers the character that could not be appended.
    pub const fn into_character(self) -> char {
        self.value
    }
}

/// Why an indexed insertion failed before committing its input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InsertErrorKind {
    /// The requested index was outside `0..=len`.
    OutOfBounds {
        /// The index supplied by the caller.
        index: usize,
        /// The sequence length when the index was checked.
        len: usize,
    },
    /// Capacity growth failed.
    Reserve(ReserveError),
}

/// A failed indexed insertion that retains the uncommitted input.
#[derive(Debug)]
pub struct InsertError<T> {
    error: InsertErrorKind,
    value: T,
}

impl<T> InsertError<T> {
    /// Pairs the insertion failure with the item that could not be stored.
    pub const fn new(error: InsertErrorKind, value: T) -> Self {
        Self { error, value }
    }

    /// Returns the index or capacity error.
    pub const fn error(&self) -> InsertErrorKind {
        self.error
    }

    /// Recovers the uncommitted input.
    pub fn into_value(self) -> T {
        self.value
    }
}

/// Owned inputs recovered from a failed single-value construction.
#[derive(Debug)]
pub struct BuildParts<T, A> {
    /// The capacity or allocation failure.
    pub error: ReserveError,
    /// The value that could not be stored.
    pub value: T,
    /// The original allocator handle.
    pub allocator: A,
}

/// A failed construction that returns both the input value and allocator.
#[derive(Debug)]
pub struct BuildError<T, A> {
    parts: BuildParts<T, A>,
}

impl<T, A> BuildError<T, A> {
    /// Records both uncommitted inputs and the cause of failure.
    pub const fn new(error: ReserveError, value: T, allocator: A) -> Self {
        Self {
            parts: BuildParts {
                error,
                value,
                allocator,
            },
        }
    }

    /// Returns the capacity or allocation failure.
    pub const fn error(&self) -> ReserveError {
        self.parts.error
    }

    /// Recovers the failure, value and allocator handle.
    pub fn into_parts(self) -> BuildParts<T, A> {
        self.parts
    }
}

/// A failed conversion from a borrowed view that returns the allocator handle.
#[derive(Debug)]
pub struct BuildInError<A> {
    error: ReserveError,
    allocator: A,
}

impl<A> BuildInError<A> {
    /// Records the original handle and the cause of failure.
    pub const fn new(error: ReserveError, allocator: A) -> Self {
        Self { error, allocator }
    }

    /// Returns the capacity or allocation failure.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Borrows the original allocator handle.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Recovers the failure and original handle.
    pub fn into_parts(self) -> (ReserveError, A) {
        (self.error, self.allocator)
    }
}

/// All resources needed to resume a failed collection.
pub struct CollectParts<C, F, I> {
    /// The capacity or allocation failure.
    pub error: ReserveError,
    /// The result of applying the committed prefix (including replacements).
    pub partial: C,
    /// The uncommitted item, optional only for builders that may fail before iteration.
    pub failed: F,
    /// Input following the failed item, or the untouched iterator if none was read.
    pub remaining: I,
}

/// Recovery contract for generic builders. Does not require formatting the payload.
pub trait RecoverBuild {
    /// The collection constructed so far, including its allocator.
    type Partial;
    /// The item rejected by the collection, potentially optional.
    type Failed;
    /// The iterator still owned by this failure.
    type Remaining;

    /// Transfers all recoverable resources to the caller, without replaying the prefix.
    fn into_parts(self) -> CollectParts<Self::Partial, Self::Failed, Self::Remaining>;
}

/// A failed collection with a typed prefix, failed item and unconsumed input.
pub struct CollectError<C, F, I> {
    parts: CollectParts<C, F, I>,
}

impl<C, F, I> CollectError<C, F, I> {
    /// Records the complete state at the point the builder stopped.
    pub const fn new(error: ReserveError, partial: C, failed: F, remaining: I) -> Self {
        Self {
            parts: CollectParts {
                error,
                partial,
                failed,
                remaining,
            },
        }
    }

    /// Returns the capacity or allocation failure.
    pub const fn error(&self) -> ReserveError {
        self.parts.error
    }

    /// Borrows the committed result, including its allocator handle.
    pub const fn partial(&self) -> &C {
        &self.parts.partial
    }

    /// Borrows the uncommitted item or the optional item for pre-reserving builders.
    pub const fn failed(&self) -> &F {
        &self.parts.failed
    }

    /// Borrows the unconsumed iterator.
    pub const fn remaining(&self) -> &I {
        &self.parts.remaining
    }

    /// Recovers the cause, prefix, failed item and remaining iterator.
    pub fn into_parts(self) -> CollectParts<C, F, I> {
        RecoverBuild::into_parts(self)
    }
}

impl<C, F, I> RecoverBuild for CollectError<C, F, I> {
    type Partial = C;
    type Failed = F;
    type Remaining = I;

    fn into_parts(self) -> CollectParts<C, F, I> {
        self.parts
    }
}

#[cfg(feature = "panic-report")]
impl DescribePanic for RefCountError {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::ref_count(*self)
    }
}

#[cfg(feature = "panic-report")]
impl<T> DescribePanic for PushError<T> {
    fn panic_cause(&self) -> PanicCause {
        self.error().panic_cause()
    }
}

#[cfg(feature = "panic-report")]
impl<T> DescribePanic for InsertError<T> {
    fn panic_cause(&self) -> PanicCause {
        match self.error() {
            InsertErrorKind::OutOfBounds { index, len } => {
                PanicCause::bounds(index, len, Unit::Elements)
            }
            InsertErrorKind::Reserve(error) => error.panic_cause(),
        }
    }
}

#[cfg(feature = "panic-report")]
impl<T, A> DescribePanic for BuildError<T, A> {
    fn panic_cause(&self) -> PanicCause {
        self.error().panic_cause()
    }
}

#[cfg(feature = "panic-report")]
impl<A> DescribePanic for BuildInError<A> {
    fn panic_cause(&self) -> PanicCause {
        self.error().panic_cause()
    }
}

#[cfg(feature = "panic-report")]
impl<C, F, I> DescribePanic for CollectError<C, F, I> {
    fn panic_cause(&self) -> PanicCause {
        self.error().panic_cause()
    }
}
