//! Feature-gated facade for allocator-aware, `no_std` containers and allocation components.
//! Collection modules are re-exported only when their corresponding Cargo feature is enabled.
#![no_std]
#![forbid(unsafe_code)]

pub use allocx_core::{self as core, ViaClone};

#[cfg(feature = "interop")]
pub use allocx_interop as interop;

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

#[cfg(feature = "sharded-allocator")]
pub use allocx_shard as shard;

#[cfg(feature = "route")]
pub use allocx_route as route;

#[cfg(feature = "stats")]
pub use allocx_stats as stats;

#[cfg(feature = "cache")]
pub use allocx_cache as cache;

#[cfg(feature = "vec")]
pub use allocx_vec::{self as vec, try_vec};

#[cfg(all(feature = "vec", feature = "panic-api"))]
pub use allocx_vec::vec;

#[cfg(feature = "string")]
pub use allocx_string::{self as string, try_format};

#[cfg(all(feature = "string", feature = "panic-api"))]
pub use allocx_string::format;

#[cfg(feature = "bitvec")]
pub use allocx_bitvec as bitvec;

#[cfg(feature = "slotmap")]
pub use allocx_slotmap as slotmap;

#[cfg(feature = "indextree")]
pub use allocx_indextree as indextree;

#[cfg(feature = "thinvec")]
pub use allocx_thinvec as thinvec;

#[cfg(feature = "deque")]
pub use allocx_deque as deque;

#[cfg(feature = "binary-heap")]
pub use allocx_binary_heap as binary_heap;

#[cfg(feature = "box")]
pub use allocx_box as boxed;

#[cfg(feature = "btree")]
pub use allocx_btree as btree;

#[cfg(feature = "regex")]
pub use allocx_regex as regex;

#[cfg(feature = "rangemap")]
pub use allocx_rangemap as rangemap;

#[cfg(feature = "graph")]
pub use allocx_graph as graph;

#[cfg(feature = "hash")]
pub use allocx_hash as hash;

#[cfg(feature = "hasher")]
pub use allocx_hasher as hasher;

#[cfg(feature = "indexmap")]
pub use allocx_indexmap as indexmap;

#[cfg(feature = "cow")]
pub use allocx_cow as cow;

#[cfg(feature = "rc")]
pub use allocx_rc as rc;

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
pub use allocx_arc as arc;

#[cfg(feature = "panic-api")]
use allocx_core::{
    TryClone,
    panic_report::{DescribePanic, PanicReport, Site},
};

#[cfg(all(feature = "arena", feature = "vec"))]
use ::core::marker::PhantomData;
#[cfg(all(feature = "arena", feature = "vec"))]
use allocx_arena::{Arena, Scope, ScopeOutcome, TailPolicy};
#[cfg(all(feature = "arena", feature = "vec"))]
use allocx_core::{AllocError, PushError, ReserveError};
#[cfg(all(feature = "arena", feature = "vec"))]
use allocx_source::ExtentSource;
#[cfg(all(feature = "arena", feature = "vec"))]
use allocx_vec::Vec;

/// Opts a single wrapped value into panic-on-failure cloning.
///
/// Only the facade's `panic-api` feature provides [`Clone`] for this wrapper,
/// when the source's error can project a bounded cause. Custom errors can
/// implement `allocx_core::panic_report::DescribePanic` without implementing
/// `Debug` or `Display`. Fallible cloning requires no such projection.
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
impl<T: TryClone> Clone for PanicClone<T>
where
    T::Error: DescribePanic,
{
    #[track_caller]
    fn clone(&self) -> Self {
        let value = PanicReport::or_raise(
            self.value.try_clone(),
            const { Site::new("PanicClone::clone") },
        );
        Self::new(value)
    }
}

/// Restricted temporary collections. Requires both the `arena` and `vec` features.
#[cfg(all(feature = "arena", feature = "vec"))]
pub mod scratch {
    pub use crate::{ScratchVec, try_with_vec};
}

/// Operations on a temporary vector. Only a short mutable borrow is lent
/// to the callback; neither the frame, allocator nor owner is exposed.
#[cfg(all(feature = "arena", feature = "vec"))]
pub struct ScratchVec<'s, 'a, T, S: ExtentSource, P: TailPolicy, const N: usize> {
    owner: Vec<T, &'s Scope<'a, S, P, N>>,
    brand: PhantomData<fn(&'s ()) -> &'s ()>,
}

#[cfg(all(feature = "arena", feature = "vec"))]
impl<T, S: ExtentSource, P: TailPolicy, const N: usize> ScratchVec<'_, '_, T, S, P, N> {
    /// Returns the number of initialized elements.
    pub const fn len(&self) -> usize {
        self.owner.len()
    }

    /// Returns whether the sequence is empty.
    pub const fn is_empty(&self) -> bool {
        self.owner.is_empty()
    }

    /// Returns the current capacity, independent of length.
    pub const fn capacity(&self) -> usize {
        self.owner.usable_capacity()
    }

    /// Ensures room for at least this many additional elements.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.owner.try_reserve(additional)
    }

    /// Appends an element, recovering it on allocation failure.
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        self.owner.try_push(value)
    }

    /// Reserves scratch space using the current scope and growth policy.
    ///
    /// # Panics
    /// Panics if the requested capacity cannot be reserved.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve(additional),
            const { Site::new("ScratchVec::reserve") },
        );
    }

    /// Appends one value using this scratch vector's allocator.
    ///
    /// # Panics
    /// Panics if the vector cannot grow. Use [`Self::try_push`] to recover the value.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn push(&mut self, value: T) {
        PanicReport::or_raise(
            self.try_push(value),
            const { Site::new("ScratchVec::push") },
        );
    }

    /// Transfers the last element to the caller.
    pub fn pop(&mut self) -> Option<T> {
        self.owner.pop()
    }

    /// Borrows initialized elements for the duration of this borrow.
    pub fn as_slice(&self) -> &[T] {
        self.owner.as_slice()
    }

    /// Borrows initialized elements exclusively.
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        self.owner.as_mut_slice()
    }

    /// Drops the elements, retaining capacity until the owner is dropped.
    pub fn clear(&mut self) {
        self.owner.clear();
    }
}

/// Lends operations on one library-owned temporary vector. Results can
/// include popped elements but cannot borrow the view or its elements.
///
/// The owner drops before the ordinary scope guard checks its live count,
/// even on early return or unwind. Forgetting a borrow does not forget the
/// owner. This is not a guarantee that an arbitrary element runs its
/// destructor: user code can forget popped values and destructors may panic.
/// Raw addresses do not convey permission to access storage after return.
///
/// ```
/// use allocx::{arena::{Arena, ScopeOutcome, TailReclaim}, scratch, source::ExtentSource};
///
/// fn sum<S: ExtentSource>(arena: &mut Arena<S, TailReclaim>) {
///     let result = scratch::try_with_vec(arena, |values| {
///         values.try_push(4_u32)?;
///         values.try_push(9)?;
///         Ok::<_, allocx::core::PushError<u32>>(values.as_slice().iter().sum::<u32>())
///     });
///     assert!(matches!(result, Ok(ScopeOutcome::Rewound(Ok(13)))));
/// }
/// ```
#[cfg(all(feature = "arena", feature = "vec"))]
pub fn try_with_vec<T, R, S: ExtentSource, P: TailPolicy, const N: usize>(
    arena: &mut Arena<S, P, N>,
    f: impl for<'v, 's, 'a> FnOnce(&'v mut ScratchVec<'s, 'a, T, S, P, N>) -> R,
) -> Result<ScopeOutcome<R>, AllocError> {
    arena.try_scope(|scope| {
        let mut view = ScratchVec {
            owner: Vec::new_in(scope),
            brand: PhantomData,
        };
        f(&mut view)
    })
}
