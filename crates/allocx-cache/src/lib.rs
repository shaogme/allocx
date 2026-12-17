//! Fixed-capacity, fixed-class blocks cached above an explicit allocator.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

#[cfg(all(
    feature = "thread-local",
    target_has_atomic = "ptr",
    any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
mod thread_cache;

#[cfg(all(
    feature = "thread-local",
    target_has_atomic = "ptr",
    any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
pub use thread_cache::{
    CacheBudget, CacheConfig, CacheMetadata, CachePolicy, CacheSnapshot, ClassInstrumentation,
    ContextError, DrainReport, NoClassEvents, OwnerRegistry, Registration, ThreadCache,
    ThreadCacheClass, ThreadCacheClassError, ThreadCacheInitError, ThreadCacheStorage,
    ThreadCacheTableError, WorkBudget,
};

#[cfg(all(
    feature = "thread-local",
    feature = "inspect-ext",
    target_has_atomic = "ptr",
    any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
pub use thread_cache::{ClassEvents, diag};

#[cfg(all(
    feature = "thread-local",
    feature = "managed-retire",
    target_has_atomic = "ptr",
    any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
pub use thread_cache::{ReapBudget, ReapScan, RetiredWork};

use core::{alloc::Layout, cell::Cell};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, ExactBase, InPlaceResize, Inspect,
    InspectCounterSpec, InspectNodeIndex, InspectOutput, LiveBlock, MemoryStats, MemoryStatsParts,
    Release, Trim, TrimError, TrimReport,
};

#[cfg(all(
    feature = "thread-local",
    not(all(
        target_has_atomic = "ptr",
        any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "aarch64"),
            all(target_os = "android", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )
    ))
))]
compile_error!("allocx-cache thread-local is unsupported on this target");

/// Why a cache class cannot be configured.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum CacheClassError {
    /// A class must represent a non-zero allocation layout.
    InvalidLayout,
}

/// Why a cache class table cannot be created.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum CacheTableError {
    /// Classes must be strictly ordered by size and then alignment.
    UnsortedOrDuplicate,
}

/// A cache construction error that returns its upstream allocator.
pub struct CacheInitError<A> {
    upstream: A,
    error: CacheTableError,
}

/// An immutable upstream request used as one cache class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheClass {
    request: AllocRequest,
}

#[derive(Clone, Copy)]
struct CacheCounters<const C: usize> {
    counts: [usize; C],
    hits: usize,
    misses: usize,
    hits_saturated: bool,
    misses_saturated: bool,
    counters_saturated: bool,
}

// The current record is normalized only for the duration of the inner call.
// Drop restores the previous customer layout on error or pre-commit unwind.
struct Rebind<'a> {
    current: &'a mut LiveBlock,
    customer: AllocRequest,
}

impl Drop for Rebind<'_> {
    fn drop(&mut self) {
        // SAFETY: The guard's witness always selects the exact current upstream
        // layout. Its base cannot change during a true in-place transaction.
        unsafe { self.current.rebind_exact(self.customer) };
    }
}

/// A bounded cache with a fixed immutable class table.
pub struct Cache<A: Release, const C: usize, const B: usize> {
    upstream: A,
    classes: [CacheClass; C],
    entries: [[Cell<Option<ExactBase>>; B]; C],
    state: Cell<CacheCounters<C>>,
}

impl CacheClass {
    /// Creates a class from the exact request that cache misses will send upstream.
    pub fn try_new(layout: Layout) -> Result<Self, CacheClassError> {
        let request = AllocRequest::try_new(layout).map_err(|_| CacheClassError::InvalidLayout)?;
        Ok(Self { request })
    }

    /// Returns the normalized upstream request for this class.
    pub const fn request(self) -> AllocRequest {
        self.request
    }
}

impl<A> CacheInitError<A> {
    /// Returns the table configuration error.
    pub const fn error(&self) -> CacheTableError {
        self.error
    }

    /// Returns the upstream allocator so the caller can retry or use another policy.
    pub fn into_upstream(self) -> A {
        self.upstream
    }
}

impl<const C: usize> CacheCounters<C> {
    const fn empty() -> Self {
        Self {
            counts: [0; C],
            hits: 0,
            misses: 0,
            hits_saturated: false,
            misses_saturated: false,
            counters_saturated: false,
        }
    }

    fn record_hit(&mut self) {
        let (value, saturated) = self.hits.overflowing_add(1);
        self.hits = if saturated { usize::MAX } else { value };
        self.hits_saturated |= saturated;
        self.counters_saturated |= saturated;
    }

    fn record_miss(&mut self) {
        let (value, saturated) = self.misses.overflowing_add(1);
        self.misses = if saturated { usize::MAX } else { value };
        self.misses_saturated |= saturated;
        self.counters_saturated |= saturated;
    }
}

impl<A: Release, const C: usize, const B: usize> Cache<A, C, B> {
    /// Validates the class table and creates an empty cache.
    pub fn try_new_in(upstream: A, classes: [CacheClass; C]) -> Result<Self, CacheInitError<A>> {
        let mut previous_key = None;
        for class in &classes {
            let layout = class.request.layout();
            let key = (layout.size(), layout.align());
            if previous_key.is_some_and(|previous| previous >= key) {
                return Err(CacheInitError {
                    upstream,
                    error: CacheTableError::UnsortedOrDuplicate,
                });
            }
            previous_key = Some(key);
        }
        Ok(Self {
            upstream,
            classes,
            entries: [const { [const { Cell::new(None) }; B] }; C],
            state: Cell::new(CacheCounters::empty()),
        })
    }

    /// Returns the wrapped upstream allocator.
    pub const fn upstream(&self) -> &A {
        &self.upstream
    }

    /// Returns the number of blocks retained in cache slots.
    pub fn cached_blocks(&self) -> usize {
        self.state
            .get()
            .counts
            .iter()
            .copied()
            .fold(0, usize::saturating_add)
    }

    fn class_for(&self, request: AllocRequest) -> Option<(usize, AllocRequest)> {
        self.classes.iter().enumerate().find_map(|(index, class)| {
            (request.layout().size() <= class.request.layout().size()
                && request.layout().align() <= class.request.layout().align())
            .then_some((index, class.request))
        })
    }

    fn upstream_request(&self, request: AllocRequest) -> (Option<usize>, AllocRequest) {
        match self.class_for(request) {
            Some((index, class_request)) => (Some(index), class_request),
            None => (None, request),
        }
    }

    fn cached_bytes(&self, state: &CacheCounters<C>) -> (usize, bool) {
        let mut total = 0usize;
        let mut saturated = false;
        for (class, count) in self.classes.iter().zip(state.counts.iter().copied()) {
            let size = class.request.layout().size();
            let (class_bytes, multiply_overflowed) = count.overflowing_mul(size);
            let (next_total, add_overflowed) = total.overflowing_add(class_bytes);
            saturated |= multiply_overflowed || add_overflowed;
            total = if saturated { usize::MAX } else { next_total };
        }
        (total, saturated)
    }
}

// SAFETY: Cached pointers are released blocks owned by the moved upstream allocation domain; no
// payload access occurs while cached, and A: Send permits transferring that domain with the cache.
unsafe impl<A: Release + Send, const C: usize, const B: usize> Send for Cache<A, C, B> {}

// SAFETY: Each miss obtains the normalized class request and every hit returns a cached block with
// capacity and alignment sufficient for the original request.
unsafe impl<A: Release, const C: usize, const B: usize> Allocate for Cache<A, C, B> {
    #[inline(always)]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        let (class, upstream_request) = self.upstream_request(request);
        let Some(index) = class else {
            return self.upstream.try_allocate(request.exact());
        };
        let mut state = self.state.get();
        let base = if let Some(slot) = state.counts[index].checked_sub(1) {
            let base = self.entries[index]
                .get(slot)
                .and_then(Cell::take)
                .ok_or_else(AllocError::corrupt_state)?;
            state.counts[index] = slot;
            state.record_hit();
            self.state.set(state);
            base
        } else {
            state.record_miss();
            self.state.set(state);
            self.upstream
                .try_allocate(upstream_request.exact())?
                .try_into_exact()
                .expect("exact class")
                .into_parts()
                .0
        };
        // SAFETY: Transfer the sole token to the customer at its unchanged base.
        // The immutable class selected by this request is the inverse layout witness.
        Ok(unsafe { base.into_live(request) })
    }
}

// SAFETY: Class selection reconstructs the unique upstream request. No
// cached block is exposed again until the sole token is removed from its slot.
unsafe impl<A: Release, const C: usize, const B: usize> Release for Cache<A, C, B> {
    #[inline(always)]
    unsafe fn release(&self, block: LiveBlock) {
        let (class, upstream_request) = self.upstream_request(block.request());
        let Some(index) = class else {
            // SAFETY: The bypass did not change this record or its endpoint.
            return unsafe { self.upstream.release(block) };
        };
        let (base, _) = block.try_into_exact().expect("exact customer").into_parts();
        let mut state = self.state.get();
        let count = &mut state.counts[index];
        if *count < B {
            self.entries[index][*count].set(Some(base));
            *count += 1;
            self.state.set(state);
            return;
        }
        // SAFETY: The full class sends its unchanged base back with the exact
        // class layout, without retaining a second token.
        unsafe { self.upstream.release(base.into_live(upstream_request)) };
    }
}

// SAFETY: The exact normalized owner requests are reconstructed from the immutable class table;
// the inner capability preserves the pointer on success and the old block on failure.
unsafe impl<A: InPlaceResize, const C: usize, const B: usize> InPlaceResize for Cache<A, C, B> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
    ) -> Result<(), AllocError> {
        let old = current.request();
        let old_request = self.upstream_request(old).1;
        let new_request = self.upstream_request(goal.request()).1;
        let mut guard = Rebind {
            current,
            customer: old,
        };
        // SAFETY: The class table maps each exact client record back to the
        // same upstream base with at least the client size and alignment.
        // Preserving the normalized prefix preserves the customer prefix.
        unsafe {
            guard.current.rebind_exact(old_request);
            self.upstream
                .try_resize_in_place(guard.current, new_request.exact())?;
        }
        guard.customer = goal.request();
        Ok(())
    }
}

impl<A: Release, const C: usize, const B: usize> Drop for Cache<A, C, B> {
    fn drop(&mut self) {
        for index in 0..C {
            while let Some(last) = self.state.get_mut().counts[index].checked_sub(1) {
                self.state.get_mut().counts[index] = last;
                if let Some(base) = self.entries[index][last].take() {
                    // SAFETY: Remove the sole owner before entering the upstream.
                    // This slot's immutable class supplies its original layout.
                    unsafe {
                        self.upstream
                            .release(base.into_live(self.classes[index].request))
                    };
                }
            }
        }
    }
}

// SAFETY: Trim returns only cached blocks that have no live client owner. It does not call inner
// Trim or include deeper-layer reclaiming in this report.
unsafe impl<A: Release, const C: usize, const B: usize> Trim for Cache<A, C, B> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        let mut report = TrimReport::default();
        if target_bytes == 0 {
            return Ok(report);
        }
        for index in 0..C {
            let request = self.classes[index].request;
            while report.bytes_released() < target_bytes {
                let Some(last) = self.state.get_mut().counts[index].checked_sub(1) else {
                    break;
                };
                let Some(bytes_released) =
                    report.bytes_released().checked_add(request.layout().size())
                else {
                    return Err(TrimError::new(report, AllocError::corrupt_state()));
                };
                let Some(blocks_released) = report.blocks_released().checked_add(1) else {
                    return Err(TrimError::new(report, AllocError::corrupt_state()));
                };
                let Some(base) = self.entries[index].get(last).and_then(Cell::take) else {
                    return Err(TrimError::new(report, AllocError::corrupt_state()));
                };
                self.state.get_mut().counts[index] = last;
                // SAFETY: Slot and count are committed together. No table access
                // outlives the transfer to the class's exact upstream owner.
                unsafe { self.upstream.release(base.into_live(request)) };
                report = TrimReport::new(bytes_released, blocks_released);
            }
        }
        Ok(report)
    }
}

impl<A: Inspect + Release, const C: usize, const B: usize> Inspect for Cache<A, C, B> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let state = self.state.get();
        let (retained_bytes, retained_saturated) = self.cached_bytes(&state);
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            retained_bytes: Some(retained_bytes),
            counters_saturated: retained_saturated || state.counters_saturated,
            ..MemoryStatsParts::default()
        });
        let Some(node) = output.push_node("allocx-cache::Cache", None, parent, stats) else {
            return;
        };
        for (index, count) in state.counts.iter().copied().enumerate() {
            output.push_indexed_counter(
                node,
                InspectCounterSpec::new(Some(index), "allocx-cache::cached_blocks", count, false),
            );
        }
        output.push_counter(node, "allocx-cache::hits", state.hits, state.hits_saturated);
        output.push_counter(
            node,
            "allocx-cache::misses",
            state.misses,
            state.misses_saturated,
        );
        self.upstream.inspect(output, Some(node));
    }
}
