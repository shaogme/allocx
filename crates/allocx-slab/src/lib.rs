//! A fixed-class allocator. [Slab] uses a bounded Patricia index;
//! [Inline], [Borrowed] and [Allocated] select where its directory lives.
//! With `window`, `WindowSlab` stores whole source leases at fixed page
//! positions instead, without carrying a spare Patricia directory.
//!
//! Data pages are acquired lazily. Each page has an occupied bitmap and,
//! above two leaf words, a hierarchy of nonempty summaries. Allocation prefers
//! a partial page and its lowest free slot. [Trim] returns only empty pages;
//! trimming to zero keeps the directory so growth requires no new metadata.
//!
//! The previous `Slab<A, N>` is now `Slab<A, Inline<N>>`. To move a larger
//! table outside the handle, budget and lend its columns explicitly:
//!
//! ```
//! use allocx_core::Release;
//! use allocx_slab::{Borrowed, IndexedPlan, Slab, SlabInitError, SlabOptions};
//! use core::mem::MaybeUninit;
//!
//! fn bind<A: Release>(pages: A, memory: &mut [MaybeUninit<u8>])
//!     -> Result<Slab<A, Borrowed<'_>>, SlabInitError<A, Borrowed<'_>>>
//! {
//!     let options = SlabOptions { slot_size: 8, slot_align: 8, slab_size: 4096 };
//!     Slab::try_indexed_in(pages, options, Borrowed::new(256, memory))
//! }
//!
//! let options = SlabOptions { slot_size: 8, slot_align: 8, slab_size: 4096 };
//! let plan = IndexedPlan::try_new(options, 256).unwrap();
//! let table = plan.directory_layout(); // memory must have this size and alignment
//! assert_eq!(plan.limit(), 256);
//! assert!(table.size() > 0);
//! ```
//!
//! With `window`, replace the former `Slab::<_, N>::try_in_window` by
//! `WindowSlab::try_in_window(source, start, options, Inline::<N>::new())`.
//! For a separately allocated table, the paired-domain constructors are
//! unsafe: different types or addresses do not prove domain independence.
//! Close and rebuild to change geometry or capacity. Do not re-interpret
//! headers or directories from an earlier version.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod bitmap;
mod engine;
mod mode;
mod storage;

pub use bitmap::{PageLayout, SlabOptions};
pub use engine::{Engine, Slab};
pub use mode::BudgetedPages;
pub use storage::{
    Allocated, Borrowed, Budget, BudgetedDirectory, IndexedPlan, InitStage, Inline, StorageKind,
};

#[cfg(feature = "window")]
pub use engine::WindowSlab;
#[cfg(feature = "window")]
pub use storage::WindowPlan;

#[cfg(feature = "inspect-ext")]
pub use engine::diag;

#[cfg(feature = "diagnostics")]
pub use bitmap::Work;

use core::{
    alloc::Layout,
    error::Error,
    fmt::{self, Debug, Display, Formatter},
};

use allocx_core::{AllocError, TrimError};
use storage::Failure;

/// Failed construction retains both inputs. No data pages are acquired
/// until the first call to allocate.
pub struct SlabInitError<A, M = Inline<16>> {
    upstream: A,
    policy: M,
    failure: Failure,
}

/// Result of attempting to return the directory and the data domain.
#[must_use]
pub enum CloseOutcome<T, E> {
    /// All leases have been returned and the directory unbound.
    Released(T),
    /// Live slots remain. The original, unchanged engine is returned.
    Busy(E),
    /// Trimming failed. The engine and the completed progress are returned.
    Failed(E, TrimError),
}

/// Distinct accounting scopes. The inline directory is already in the
/// handle; page headers and summaries are already in retained bytes.
#[derive(Clone, Copy, Debug)]
pub struct MetadataUsage {
    /// Selected directory policy.
    pub kind: StorageKind,
    /// Minimum directory layout, including alignment.
    pub directory: Layout,
    /// Actual table capacity in bytes, including the unused borrowed suffix.
    pub reserved_bytes: usize,
    /// Zero for inline; otherwise the lent length or exact external request.
    pub external_bytes: usize,
    /// Queue heads, index control, counters and any diagnostic fields.
    pub control_bytes: usize,
    /// Whole allocator handle, including any inline arrays and upstream handle.
    pub handle_bytes: usize,
    /// Simultaneous registered pages (indexed) or page positions (window).
    pub limit: usize,
    /// Pages currently registered, including empty pages.
    pub pages: usize,
    /// Whole data lease bytes, including any unused tails.
    pub retained_bytes: usize,
    /// In-page bitmap and slot layout.
    pub page: PageLayout,
}

impl<A, M> SlabInitError<A, M> {
    fn new(upstream: A, policy: M, failure: Failure) -> Self {
        Self {
            upstream,
            policy,
            failure,
        }
    }

    /// Original failure without erasing a backend error's namespace.
    pub const fn alloc_error(&self) -> AllocError {
        self.failure.error
    }

    /// Construction step responsible for the error.
    pub const fn stage(&self) -> InitStage {
        self.failure.stage
    }

    /// Required and supplied budget for size, alignment or count mismatches.
    pub const fn budget(&self) -> Option<Budget> {
        self.failure.budget
    }

    /// Recovers both unbound inputs.
    pub fn into_parts(self) -> (A, M) {
        (self.upstream, self.policy)
    }
}

impl<A, const N: usize> SlabInitError<A, Inline<N>> {
    /// Recovers the upstream when the policy was an inline token.
    pub fn into_upstream(self) -> A {
        self.upstream
    }
}

impl<A, M> Display for SlabInitError<A, M> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.failure.error, formatter)
    }
}

impl<A, M> Debug for SlabInitError<A, M> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SlabInitError")
            .field("stage", &self.stage())
            .field("budget", &self.budget())
            .field("error", &self.alloc_error())
            .finish_non_exhaustive()
    }
}

impl<A, M> Error for SlabInitError<A, M> {}
