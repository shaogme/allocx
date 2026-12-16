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

use core::{alloc::Layout, cell::Cell, ptr::NonNull};

use allocx_core::{
    AllocError, AllocRequest, Allocate, InPlaceResize, Inspect, InspectCounterSpec,
    InspectNodeIndex, InspectOutput, MemoryStats, MemoryStatsParts, Release, Trim, TrimError,
    TrimReport,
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
struct CacheState<const C: usize, const B: usize> {
    entries: [[Option<NonNull<u8>>; B]; C],
    counts: [usize; C],
    hits: usize,
    misses: usize,
    hits_saturated: bool,
    misses_saturated: bool,
    counters_saturated: bool,
}

/// A bounded cache with a fixed immutable class table.
pub struct Cache<A: Release, const C: usize, const B: usize> {
    upstream: A,
    classes: [CacheClass; C],
    state: Cell<CacheState<C, B>>,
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

impl<const C: usize, const B: usize> CacheState<C, B> {
    const fn empty() -> Self {
        Self {
            entries: [[None; B]; C],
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
            state: Cell::new(CacheState::empty()),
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

    fn cached_bytes(&self, state: &CacheState<C, B>) -> (usize, bool) {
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
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let (class, upstream_request) = self.upstream_request(request);
        let Some(index) = class else {
            return self.upstream.try_allocate(upstream_request);
        };
        let mut state = self.state.get();
        let Some(class_count) = state.counts.get_mut(index) else {
            return Err(AllocError::corrupt_state());
        };
        if *class_count > 0 {
            let slot = *class_count - 1;
            let entries = state
                .entries
                .get_mut(index)
                .ok_or(AllocError::corrupt_state())?;
            let pointer_slot = entries.get_mut(slot).ok_or(AllocError::corrupt_state())?;
            let pointer = pointer_slot.take().ok_or(AllocError::corrupt_state())?;
            *class_count = slot;
            state.record_hit();
            self.state.set(state);
            return Ok(pointer);
        }
        state.record_miss();
        self.state.set(state);
        self.upstream.try_allocate(upstream_request)
    }
}

// SAFETY: Class selection from the original request reconstructs the exact upstream request. A
// cached block remains in the same allocation domain and is not exposed after its logical release.
unsafe impl<A: Release, const C: usize, const B: usize> Release for Cache<A, C, B> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        let (class, upstream_request) = self.upstream_request(request);
        if let Some(index) = class {
            let mut state = self.state.get();
            if let (Some(count), Some(entries)) =
                (state.counts.get_mut(index), state.entries.get_mut(index))
                && *count < B
                && let Some(slot) = entries.get_mut(*count)
            {
                *slot = Some(pointer);
                *count += 1;
                self.state.set(state);
                return;
            }
        }
        // SAFETY: The original request deterministically reconstructs the normalized owner request.
        unsafe { self.upstream.release(pointer, upstream_request) };
    }
}

// SAFETY: The exact normalized owner requests are reconstructed from the immutable class table;
// the inner capability preserves the pointer on success and the old block on failure.
unsafe impl<A: InPlaceResize, const C: usize, const B: usize> InPlaceResize for Cache<A, C, B> {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        let old_request = self.upstream_request(old).1;
        let new_request = self.upstream_request(new).1;
        // SAFETY: The caller's pointer is live in this cache's upstream domain and gets exact class requests.
        unsafe {
            self.upstream
                .try_resize_in_place(pointer, old_request, new_request)
        }
    }
}

impl<A: Release, const C: usize, const B: usize> Drop for Cache<A, C, B> {
    fn drop(&mut self) {
        let CacheState {
            entries, counts, ..
        } = self.state.get_mut();
        for ((class, count), slots) in self
            .classes
            .iter()
            .zip(counts.iter_mut())
            .zip(entries.iter_mut())
        {
            for slot in slots.iter_mut().take(*count) {
                if let Some(pointer) = slot.take() {
                    // SAFETY: This slot contains one logically released block with its class request.
                    unsafe { self.upstream.release(pointer, class.request) };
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
        let state = self.state.get_mut();
        for ((class, count), entries) in self
            .classes
            .iter()
            .zip(state.counts.iter_mut())
            .zip(state.entries.iter_mut())
        {
            while *count > 0 && report.bytes_released() < target_bytes {
                let slot_index = *count - 1;
                let Some(slot) = entries.get_mut(slot_index) else {
                    return Err(TrimError::new(report, AllocError::corrupt_state()));
                };
                let size = class.request.layout().size();
                let Some(bytes_released) = report.bytes_released().checked_add(size) else {
                    return Err(TrimError::new(report, AllocError::corrupt_state()));
                };
                let Some(blocks_released) = report.blocks_released().checked_add(1) else {
                    return Err(TrimError::new(report, AllocError::corrupt_state()));
                };
                let Some(pointer) = slot.take() else {
                    return Err(TrimError::new(report, AllocError::corrupt_state()));
                };
                *count = slot_index;
                // SAFETY: The cached block is uniquely owned by this slot and uses its class request.
                unsafe { self.upstream.release(pointer, class.request) };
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
