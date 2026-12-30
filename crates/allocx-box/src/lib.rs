//! An allocator-aware, exclusively owned pointer for sized values.
//! Construction requires an explicit allocator handle and reports allocation failure fallibly.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "serde")]
pub use serde_impl::BoxDeserializeSeed;

pub use allocx_core::{BuildError as BoxAllocError, BuildParts as BoxAllocParts};

#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use core::ops::{Deref, DerefMut};

use allocx_core::{
    AllocatorAware, Release, ReserveError, TryClone, TryCloneIn, TryDefaultIn, TryNewIn,
    typed::OwnedValue,
};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{PanicReport, Site};

/// An exclusively owned value allocated in an explicit allocator domain.
pub struct Box<T, A: Release> {
    owner: OwnedValue<T, A>,
}

impl<T, A: Release> AllocatorAware for Box<T, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T: Clone, A: Release> TryCloneIn for Box<T, A> {
    type Cloned<B: Release> = Box<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<T: Clone, A: Release + Clone> TryClone for Box<T, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<T: Default, A: Release> TryDefaultIn for Box<T, A> {
    type DefaultAllocator = A;
    type Error = BoxAllocError<T, A>;

    fn try_default_in(allocator: A) -> Result<Self, Self::Error> {
        <Self as TryNewIn<T, A>>::try_new_in(T::default(), allocator)
    }
}

impl<T, A: Release> TryNewIn<T, A> for Box<T, A> {
    #[inline(always)]
    fn try_new_in(value: T, allocator: A) -> Result<Self, BoxAllocError<T, A>> {
        Self::try_new_in(value, allocator)
    }
}

impl<T, A: Release> Box<T, A> {
    /// Like [`Self::try_new_in`], but panics if storage cannot be acquired.
    /// To recover the value and allocator on refusal, use the fallible constructor.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn new_in(value: T, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_new_in(value, allocator),
            const { Site::new("Box::new_in") },
        )
    }

    /// Allocates one slot and moves `value` into it, preserving both inputs on failure.
    #[inline(always)]
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, BoxAllocError<T, A>> {
        OwnedValue::try_new_in(value, allocator).map(|owner| Self { owner })
    }

    /// Returns the allocator handle for this box's allocation domain.
    pub const fn allocator(&self) -> &A {
        self.owner.allocator()
    }

    /// Returns a shared reference to the owned value.
    pub fn get(&self) -> &T {
        self.owner.get()
    }

    /// Returns an exclusive reference to the owned value.
    pub fn get_mut(&mut self) -> &mut T {
        self.owner.get_mut()
    }

    /// Moves the value out and releases its storage without running the value's destructor.
    pub fn into_inner(self) -> T {
        self.owner.into_inner()
    }

    /// Clones the value into the supplied allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Box<T, B>, ReserveError>
    where
        T: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(&self, allocator: B) -> Result<Box<T, B>, ReserveError>
    where
        T: Clone,
    {
        self.owner
            .try_clone_in(allocator)
            .map(|owner| Box { owner })
    }

    /// Deep-clones the payload into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        T: Clone,
        A: Clone,
    {
        <Self as TryClone>::try_clone(self)
    }
}

impl<T, A: Release> Deref for Box<T, A> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.get()
    }
}

impl<T, A: Release> DerefMut for Box<T, A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.get_mut()
    }
}

#[cfg(feature = "serde")]
impl<T: Serialize, A: Release> Serialize for Box<T, A> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.get().serialize(serializer)
    }
}

#[cfg(feature = "serde")]
mod serde_impl {
    //! A sized box transmits its value, not the storage or its allocation domain.
    use allocx_core::Release;
    use core::marker::PhantomData;
    use serde::{
        Deserialize, Deserializer,
        de::{DeserializeSeed, Error},
    };

    use crate::Box;

    /// Decodes a sized payload into a fresh owner using only the supplied allocator.
    pub struct BoxDeserializeSeed<T, A> {
        allocator: A,
        marker: PhantomData<fn() -> T>,
    }

    impl<T, A> BoxDeserializeSeed<T, A> {
        /// Selects the box's destination allocation domain.
        pub const fn new(allocator: A) -> Self {
            Self {
                allocator,
                marker: PhantomData,
            }
        }
    }

    impl<'de, T: Deserialize<'de>, A: Release> DeserializeSeed<'de> for BoxDeserializeSeed<T, A> {
        type Value = Box<T, A>;

        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            let value = T::deserialize(d)?;
            Box::try_new_in(value, self.allocator).map_err(|e| D::Error::custom(e.error()))
        }
    }
}
