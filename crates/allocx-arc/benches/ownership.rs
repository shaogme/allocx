//! The bench links the ordinary library, not its cfg(test) Loom substitute.

use std::{
    ops::Deref,
    sync::{Arc as StdArc, Weak as StdWeak},
};

use allocx_arc::{Arc, Weak};
use allocx_bench::HostSystem;

#[cfg(not(feature = "panic-api"))]
use allocx_core::TryClone;

#[cfg(not(feature = "panic-api"))]
use std::convert::Infallible;

pub(super) trait Owner<T>: Deref<Target = T> + Sized + Send + Sync {
    type Observer: Sync;

    fn new_owner(payload: T) -> Self;

    fn counts(&self) -> (usize, usize);

    fn copy_owner(&self) -> Self;

    fn observe(&self) -> Self::Observer;

    fn copy_weak(observer: &Self::Observer) -> Self::Observer;

    fn acquire(observer: &Self::Observer) -> Option<Self>;

    #[cfg(not(feature = "panic-api"))]
    fn edit(&mut self) -> &mut T
    where
        T: TryClone<Error = Infallible> + Clone;
}

impl<T: Send + Sync> Owner<T> for StdArc<T> {
    type Observer = StdWeak<T>;

    fn new_owner(payload: T) -> Self {
        Self::new(payload)
    }

    fn counts(&self) -> (usize, usize) {
        (Self::strong_count(self), Self::weak_count(self))
    }

    fn copy_owner(&self) -> Self {
        Self::clone(self)
    }

    fn observe(&self) -> Self::Observer {
        Self::downgrade(self)
    }

    fn copy_weak(observer: &Self::Observer) -> Self::Observer {
        observer.clone()
    }

    fn acquire(observer: &Self::Observer) -> Option<Self> {
        observer.upgrade()
    }

    #[cfg(not(feature = "panic-api"))]
    fn edit(&mut self) -> &mut T
    where
        T: TryClone<Error = Infallible> + Clone,
    {
        Self::make_mut(self)
    }
}

impl<T: Send + Sync> Owner<T> for Arc<T, HostSystem> {
    type Observer = Weak<T, HostSystem>;

    fn new_owner(payload: T) -> Self {
        Self::try_new_in(payload, HostSystem)
            .unwrap_or_else(|_| panic!("unexpected Arc allocation failure"))
    }

    fn counts(&self) -> (usize, usize) {
        (Self::strong_count(self), Self::weak_count(self))
    }

    fn copy_owner(&self) -> Self {
        #[cfg(feature = "panic-api")]
        {
            Self::clone(self)
        }
        #[cfg(not(feature = "panic-api"))]
        {
            self.try_clone().expect("strong count fits")
        }
    }

    fn observe(&self) -> Self::Observer {
        #[cfg(feature = "panic-api")]
        {
            Self::downgrade(self)
        }
        #[cfg(not(feature = "panic-api"))]
        {
            self.try_downgrade().expect("weak count fits")
        }
    }

    fn copy_weak(observer: &Self::Observer) -> Self::Observer {
        #[cfg(feature = "panic-api")]
        {
            observer.clone()
        }
        #[cfg(not(feature = "panic-api"))]
        {
            observer.try_clone().expect("weak count fits")
        }
    }

    fn acquire(observer: &Self::Observer) -> Option<Self> {
        #[cfg(feature = "panic-api")]
        {
            observer.upgrade()
        }
        #[cfg(not(feature = "panic-api"))]
        {
            observer.try_upgrade().expect("strong count fits")
        }
    }

    #[cfg(not(feature = "panic-api"))]
    fn edit(&mut self) -> &mut T
    where
        T: TryClone<Error = Infallible> + Clone,
    {
        Self::try_make_mut(self).expect("separate Arc")
    }
}
