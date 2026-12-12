//! Feature-gated facade for allocator-aware, `no_std` containers and allocation components.
//! Collection modules are re-exported only when their corresponding Cargo feature is enabled.
#![no_std]
#![forbid(unsafe_code)]

pub use allocx_core::{self as core, ViaClone};

#[cfg(feature = "panic-api")]
use allocx_core::TryClone;

#[cfg(feature = "source")]
pub use allocx_source as source;

#[cfg(feature = "vm")]
pub use allocx_vm as vm;

#[cfg(feature = "numa")]
pub use allocx_numa as numa;

#[cfg(feature = "buffer")]
pub use allocx_buffer as buffer;

#[cfg(feature = "arena")]
pub use allocx_arena as arena;

#[cfg(feature = "buddy")]
pub use allocx_buddy as buddy;

#[cfg(feature = "slab")]
pub use allocx_slab as slab;

#[cfg(feature = "classes")]
pub use allocx_classes as classes;

#[cfg(feature = "quota")]
pub use allocx_quota as quota;

#[cfg(feature = "sync")]
pub use allocx_sync as sync;

#[cfg(feature = "tls")]
pub use allocx_tls as tls;

#[cfg(feature = "route")]
pub use allocx_route as route;

#[cfg(feature = "stats")]
pub use allocx_stats as stats;

#[cfg(feature = "cache")]
pub use allocx_cache as cache;

#[cfg(feature = "vec")]
pub use allocx_vec as vec;

#[cfg(feature = "string")]
pub use allocx_string as string;

#[cfg(feature = "deque")]
pub use allocx_deque as deque;

#[cfg(feature = "binary-heap")]
pub use allocx_binary_heap as binary_heap;

#[cfg(feature = "box")]
pub use allocx_box as boxed;

#[cfg(feature = "btree")]
pub use allocx_btree as btree;

#[cfg(feature = "bplus")]
pub use allocx_bplus as bplus;

#[cfg(feature = "hash")]
pub use allocx_hash as hash;

#[cfg(feature = "cow")]
pub use allocx_cow as cow;

#[cfg(feature = "rc")]
pub use allocx_rc as rc;

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
pub use allocx_arc as arc;

/// Opts a single wrapped value into panic-on-failure cloning.
///
/// Only the facade's `panic-api` feature provides [`Clone`] for this wrapper.
/// The underlying type never acquires new implementations or an implicit allocator.
pub struct PanicClone<T> {
    value: T,
}

impl<T> PanicClone<T> {
    /// Wraps the value without copying it.
    pub const fn new(value: T) -> Self {
        Self { value }
    }

    /// Borrows the wrapped value.
    pub const fn get(&self) -> &T {
        &self.value
    }

    /// Removes the adapter without copying the value.
    pub fn into_inner(self) -> T {
        self.value
    }
}

#[cfg(feature = "panic-api")]
impl<T: TryClone> Clone for PanicClone<T> {
    fn clone(&self) -> Self {
        match <T as TryClone>::try_clone(&self.value) {
            Ok(value) => Self::new(value),
            Err(_) => panic!("allocx: fallible clone failed"),
        }
    }
}
