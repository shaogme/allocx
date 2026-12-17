use std::{
    alloc::{Layout, alloc, dealloc},
    ptr::{self, NonNull},
    sync::{Mutex, MutexGuard},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, LiveBlock, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport, validate_resize_ranges,
};

use crate::conformance::AllocatorFactory;

/// Fixed limits for the bounded reference allocator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModelConfig {
    /// Total bytes in the fixed backing region.
    pub region_bytes: usize,
    /// Highest supported power-of-two allocation alignment.
    pub max_alignment: usize,
    /// Number of allocation records reserved when the fixture is created.
    pub max_metadata_records: usize,
}

#[derive(Clone, Copy, Debug)]
struct AllocationRecord {
    offset: usize,
    request: AllocRequest,
}

#[derive(Debug)]
struct ModelState {
    records: Vec<Option<AllocationRecord>>,
    live_bytes: usize,
    live_blocks: usize,
    peak_live_bytes: usize,
    failed_requests: usize,
    counters_saturated: bool,
}

impl ModelState {
    fn record_failure(&mut self, error: AllocError) -> AllocError {
        let (next, overflowed) = self.failed_requests.overflowing_add(1);
        self.failed_requests = if overflowed { usize::MAX } else { next };
        self.counters_saturated |= overflowed;
        error
    }
}

/// A deterministic allocator over one fixed backing region.
pub struct ModelAllocator {
    base: NonNull<u8>,
    backing_layout: Layout,
    config: ModelConfig,
    state: Mutex<ModelState>,
}

impl ModelAllocator {
    /// Creates a model region and reserves all configured allocation metadata up front.
    pub fn new(config: ModelConfig) -> Result<Self, AllocError> {
        if config.region_bytes == 0
            || config.max_alignment == 0
            || !config.max_alignment.is_power_of_two()
        {
            return Err(AllocError::unsupported_layout());
        }
        let backing_layout = Layout::from_size_align(config.region_bytes, config.max_alignment)
            .map_err(|_| AllocError::unsupported_layout())?;
        let mut records = Vec::new();
        records
            .try_reserve_exact(config.max_metadata_records)
            .map_err(|_| AllocError::exhausted())?;
        for _ in 0..config.max_metadata_records {
            records.push(None);
        }
        // SAFETY: `backing_layout` is a valid non-zero C1 layout retained for the matching C6 deallocation.
        let raw_base = unsafe { alloc(backing_layout) };
        let base = NonNull::new(raw_base).ok_or(AllocError::exhausted())?;
        Ok(Self {
            base,
            backing_layout,
            config,
            state: Mutex::new(ModelState {
                records,
                live_bytes: 0,
                live_blocks: 0,
                peak_live_bytes: 0,
                failed_requests: 0,
                counters_saturated: false,
            }),
        })
    }

    /// Returns whether this model supports the layout independent of current free capacity.
    pub fn supports(&self, layout: Layout) -> bool {
        layout.size() > 0
            && layout.size() <= self.config.region_bytes
            && layout.align() <= self.config.max_alignment
    }

    /// Returns the fixed limits used to create this allocator.
    pub const fn config(&self) -> ModelConfig {
        self.config
    }

    fn locked_state(&self) -> Result<MutexGuard<'_, ModelState>, AllocError> {
        self.state.lock().map_err(|_| AllocError::corrupt_state())
    }

    fn find_region(
        base: NonNull<u8>,
        records: &[Option<AllocationRecord>],
        capacity: usize,
        request: AllocRequest,
        excluded_slot: Option<usize>,
    ) -> Option<usize> {
        let size = request.layout().size();
        let align = request.layout().align();
        let base_address = base.as_ptr() as usize;
        let mut candidate = 0usize;
        for _ in 0..=records.len() {
            let candidate_address = base_address.checked_add(candidate)?;
            let aligned_address =
                candidate_address.checked_add(align.checked_sub(1)?)? & !(align.checked_sub(1)?);
            let offset = aligned_address.checked_sub(base_address)?;
            let end = offset.checked_add(size)?;
            if end > capacity {
                return None;
            }
            let mut next_candidate = None;
            for (slot_index, record) in records.iter().enumerate() {
                if Some(slot_index) == excluded_slot {
                    continue;
                }
                if let Some(record) = record {
                    let record_end = record.offset.checked_add(record.request.layout().size())?;
                    let overlaps = offset < record_end && record.offset < end;
                    if overlaps {
                        next_candidate = Some(
                            next_candidate
                                .map_or(record_end, |current: usize| current.max(record_end)),
                        );
                    }
                }
            }
            if let Some(next) = next_candidate {
                if next <= candidate {
                    return None;
                }
                candidate = next;
            } else {
                return Some(offset);
            }
        }
        None
    }

    fn slot_for(
        records: &[Option<AllocationRecord>],
        ptr: NonNull<u8>,
        request: AllocRequest,
        base: NonNull<u8>,
    ) -> Option<usize> {
        let offset = (ptr.as_ptr() as usize).checked_sub(base.as_ptr() as usize)?;
        records.iter().enumerate().find_map(|(index, record)| {
            record
                .filter(|record| record.offset == offset && record.request == request)
                .map(|_| index)
        })
    }

    fn update_live_after_resize(state: &mut ModelState, old: AllocRequest, new: AllocRequest) {
        state.live_bytes = state
            .live_bytes
            .saturating_sub(old.layout().size())
            .saturating_add(new.layout().size());
        state.peak_live_bytes = state.peak_live_bytes.max(state.live_bytes);
    }
}

impl Drop for ModelAllocator {
    fn drop(&mut self) {
        let state = match self.state.get_mut() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.records.iter().any(Option::is_some) {
            return;
        }
        // SAFETY: The record table is empty, so no live allocation can refer to this region (C5, C6).
        // The original pointer and exact layout are retained from the matching allocation (C11).
        unsafe { dealloc(self.base.as_ptr(), self.backing_layout) };
    }
}

// SAFETY: The fixed region, records, and counters are synchronized (C10). Returned pointers meet
// request bounds and alignment, remain disjoint, and retain backing provenance (C1–C4, C7, C11).
unsafe impl Allocate for ModelAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if !self.supports(*request.layout()) {
            return match self.locked_state() {
                Ok(mut state) => Err(state.record_failure(AllocError::unsupported_layout())),
                Err(error) => Err(error),
            };
        }
        let mut state = self.locked_state()?;
        let Some(slot_index) = state.records.iter().position(Option::is_none) else {
            return Err(state.record_failure(AllocError::metadata_exhausted()));
        };
        let Some(offset) = Self::find_region(
            self.base,
            &state.records,
            self.config.region_bytes,
            request,
            None,
        ) else {
            return Err(state.record_failure(AllocError::exhausted()));
        };
        // SAFETY: `find_region` checked the complete non-zero extent and alignment (C1, C2); `add`
        // derives the pointer from the backing allocation, preserving provenance (C11).
        let allocation_ptr = unsafe { self.base.as_ptr().add(offset) };
        let Some(allocation_ptr) = NonNull::new(allocation_ptr) else {
            return Err(state.record_failure(AllocError::corrupt_state()));
        };
        let Some(slot) = state.records.get_mut(slot_index) else {
            return Err(state.record_failure(AllocError::corrupt_state()));
        };
        *slot = Some(AllocationRecord { offset, request });
        state.live_bytes = state.live_bytes.saturating_add(request.layout().size());
        state.live_blocks = state.live_blocks.saturating_add(1);
        state.peak_live_bytes = state.peak_live_bytes.max(state.live_bytes);
        // SAFETY: The disjoint extent was registered with its exact request.
        Ok(unsafe { LiveBlock::issue(allocation_ptr, goal, request.layout().size()) })
    }
}

// SAFETY: Release matches the tracked domain and exact request (C5), retires only one live record,
// and never allocates, unwinds, or invalidates another block (C6, C10).
unsafe impl Release for ModelAllocator {
    unsafe fn release(&self, current: LiveBlock) {
        let ptr = current.pointer();
        let request = current.request();
        let Ok(mut state) = self.locked_state() else {
            return;
        };
        let Some(slot_index) = Self::slot_for(&state.records, ptr, request, self.base) else {
            return;
        };
        let Some(slot) = state.records.get_mut(slot_index) else {
            return;
        };
        *slot = None;
        state.live_bytes = state.live_bytes.saturating_sub(request.layout().size());
        state.live_blocks = state.live_blocks.saturating_sub(1);
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, next, ranges)?;
        let allocation_ptr = current.pointer();
        let old = current.request();
        let new = next.request();
        if !self.supports(*new.layout()) {
            return Err(AllocError::unsupported_layout());
        }
        let mut state = self.locked_state()?;
        let Some(slot_index) = Self::slot_for(&state.records, allocation_ptr, old, self.base)
        else {
            return Err(AllocError::corrupt_state());
        };
        let Some(offset) = Self::find_region(
            self.base,
            &state.records,
            self.config.region_bytes,
            new,
            None,
        ) else {
            return Err(AllocError::exhausted());
        };
        // SAFETY: The replacement extent fits and is aligned for `new` (C1, C2); it is derived from
        // the backing pointer and keeps its provenance (C11).
        let resized_ptr = unsafe { self.base.as_ptr().add(offset) };
        let Some(resized_ptr) = NonNull::new(resized_ptr) else {
            return Err(AllocError::corrupt_state());
        };
        let Some(slot) = state.records.get_mut(slot_index) else {
            return Err(AllocError::corrupt_state());
        };
        // SAFETY: `find_region` selected a destination disjoint from every live block; the unsafe
        // caller supplies in-bounds, non-overlapping ranges for the complete initialized mapping.
        for range in ranges {
            if range.len == 0 {
                continue;
            }
            // SAFETY: The source is the live old allocation and the destination is inside the
            // checked replacement extent; the caller guarantees range bounds and disjointness.
            unsafe {
                ptr::copy_nonoverlapping(
                    allocation_ptr.as_ptr().add(range.source_offset),
                    self.base.as_ptr().add(offset + range.destination_offset),
                    range.len,
                );
            }
        }
        *slot = Some(AllocationRecord {
            offset,
            request: new,
        });
        Self::update_live_after_resize(&mut state, old, new);
        // SAFETY: The new record supersedes the original registration after copying.
        *current = unsafe { LiveBlock::issue(resized_ptr, next, new.layout().size()) };
        Ok(())
    }
}

// SAFETY: This capability synchronizes metadata (C10) and only changes the extent after proving
// bounds, alignment, exclusivity, and disjointness (C2, C5, C7, C8, C11).
unsafe impl InPlaceResize for ModelAllocator {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        let ptr = current.pointer();
        let old = current.request();
        let new = next.request();
        if !self.supports(*new.layout())
            || !(ptr.as_ptr() as usize).is_multiple_of(new.layout().align())
        {
            return Err(AllocError::unsupported_layout());
        }
        let mut state = self.locked_state()?;
        let Some(slot_index) = Self::slot_for(&state.records, ptr, old, self.base) else {
            return Err(AllocError::corrupt_state());
        };
        let Some(record) = state.records.get(slot_index).and_then(|record| *record) else {
            return Err(AllocError::corrupt_state());
        };
        let Some(end) = record.offset.checked_add(new.layout().size()) else {
            return Err(AllocError::exhausted());
        };
        if end > self.config.region_bytes {
            return Err(AllocError::exhausted());
        }
        for (index, other) in state.records.iter().enumerate() {
            if index == slot_index {
                continue;
            }
            if let Some(other) = other {
                let Some(other_end) = other.offset.checked_add(other.request.layout().size())
                else {
                    return Err(AllocError::corrupt_state());
                };
                if record.offset < other_end && other.offset < end {
                    return Err(AllocError::exhausted());
                }
            }
        }
        let Some(slot) = state.records.get_mut(slot_index) else {
            return Err(AllocError::corrupt_state());
        };
        *slot = Some(AllocationRecord {
            offset: record.offset,
            request: new,
        });
        Self::update_live_after_resize(&mut state, old, new);
        // SAFETY: New extent checked and registered above.
        *current = unsafe { LiveBlock::issue(ptr, next, new.layout().size()) };
        Ok(())
    }
}

// SAFETY: The fixed region has no partial backing source to return; zero progress preserves every
// live record and its provenance (C9, C10, C11).
unsafe impl Trim for ModelAllocator {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        if target_bytes == 0 {
            return Ok(TrimReport::default());
        }
        match self.state.get_mut() {
            Ok(_) => Ok(TrimReport::default()),
            Err(_) => Err(TrimError::new(
                TrimReport::default(),
                AllocError::corrupt_state(),
            )),
        }
    }
}

impl Inspect for ModelAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let stats = match self.locked_state() {
            Ok(state) => MemoryStats::from_parts(MemoryStatsParts {
                live_requested_bytes: Some(state.live_bytes),
                live_blocks: Some(state.live_blocks),
                retained_bytes: Some(self.config.region_bytes),
                source_reserved_bytes: Some(self.config.region_bytes),
                source_committed_bytes: Some(self.config.region_bytes),
                peak_live_bytes: Some(state.peak_live_bytes),
                failed_requests: Some(state.failed_requests),
                counters_saturated: state.counters_saturated,
            }),
            Err(_) => MemoryStats::default(),
        };
        output.push_node("allocx-testkit::ModelAllocator", None, parent, stats);
    }
}

/// A reusable fixture that constructs a fresh model allocator for each run.
pub struct ModelFactory {
    config: ModelConfig,
}

impl ModelFactory {
    /// Creates a factory using fixed model limits.
    pub const fn new(config: ModelConfig) -> Self {
        Self { config }
    }
}

impl AllocatorFactory for ModelFactory {
    type Allocator = ModelAllocator;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        ModelAllocator::new(self.config)
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() > 0
            && layout.size() <= self.config.region_bytes
            && layout.align() <= self.config.max_alignment
    }
}

#[cfg(test)]
mod tests {
    use std::alloc::Layout;

    use allocx_core::{
        AllocError, AllocRequest, Allocate, InPlaceResize, Release, ResizeRange, Trim, TrimReport,
    };

    use super::{ModelAllocator, ModelConfig};
    use crate::InspectStatsExt;

    fn request(size: usize, align: usize) -> AllocRequest {
        let layout = match Layout::from_size_align(size, align) {
            Ok(layout) => layout,
            Err(_) => panic!("test layout must be valid"),
        };
        match AllocRequest::try_new(layout) {
            Ok(request) => request,
            Err(_) => panic!("test request must be non-zero"),
        }
    }

    fn model() -> ModelAllocator {
        match ModelAllocator::new(ModelConfig {
            region_bytes: 256,
            max_alignment: 64,
            max_metadata_records: 8,
        }) {
            Ok(model) => model,
            Err(error) => panic!("model fixture creation failed: {error}"),
        }
    }

    #[test]
    fn resize_failure_preserves_old_live_block_and_contents() {
        let allocator = model();
        let old = request(8, 8);
        let blocker_request = request(248, 8);
        let oversized = request(128, 8);
        let mut ptr = match allocator.try_allocate(old.exact()) {
            Ok(ptr) => ptr,
            Err(error) => panic!("allocation failed: {error}"),
        };
        let blocker = match allocator.try_allocate(blocker_request.exact()) {
            Ok(ptr) => ptr,
            Err(error) => panic!("blocker allocation failed: {error}"),
        };
        // SAFETY: The allocator returned the exact writable range and the test owns it uniquely (C2, C5, C7, C11).
        unsafe {
            ptr.pointer()
                .as_ptr()
                .write_bytes(0x5A, old.layout().size())
        };
        // SAFETY: The caller uniquely owns this live block and supplies its exact request (C5, C8).
        let ranges = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: 8,
        }];
        let result = unsafe { allocator.try_resize(&mut ptr, oversized.exact(), &ranges) };
        assert!(result.is_err());
        // SAFETY: A failed resize preserves the old initialized block and owner (C4, C7, C8).
        assert_eq!(unsafe { ptr.pointer().as_ptr().read() }, 0x5A);
        // SAFETY: The old allocation remains uniquely owned and is released exactly once (C5, C6).
        unsafe { allocator.release(ptr) };
        // SAFETY: The blocker remains a separate live allocation with its original request (C5, C6).
        unsafe { allocator.release(blocker) };
        assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
    }

    #[test]
    fn moving_resize_preserves_initialized_prefix() {
        let allocator = model();
        let old = request(8, 8);
        let blocker_request = request(8, 8);
        let new = request(24, 8);
        let mut ptr = match allocator.try_allocate(old.exact()) {
            Ok(ptr) => ptr,
            Err(error) => panic!("allocation failed: {error}"),
        };
        let blocker = match allocator.try_allocate(blocker_request.exact()) {
            Ok(ptr) => ptr,
            Err(error) => panic!("blocker allocation failed: {error}"),
        };
        // SAFETY: The allocation covers eight writable bytes and has unique ownership (C2, C5, C7, C11).
        unsafe {
            ptr.pointer()
                .as_ptr()
                .write_bytes(0x3C, old.layout().size())
        };
        // SAFETY: The caller owns the exact old allocation and no references are live (C5, C8).
        let ranges = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: 8,
        }];
        let previous = ptr.pointer();
        // SAFETY: All values fit the validated transfer and no aliases remain.
        unsafe { allocator.try_resize(&mut ptr, new.exact(), &ranges) }.expect("resize failed");
        assert_ne!(previous, ptr.pointer());
        // SAFETY: Successful resize preserves the initialized prefix of the old request (C7, C8).
        assert_eq!(unsafe { ptr.pointer().as_ptr().read() }, 0x3C);
        // SAFETY: The blocker remains a separate live allocation with its original request (C5, C6).
        unsafe { allocator.release(blocker) };
        // SAFETY: The resized pointer is the unique owner for the new exact request (C5, C6).
        unsafe { allocator.release(ptr) };
    }

    #[test]
    fn in_place_resize_keeps_address_and_trim_keeps_live_bytes() {
        let mut allocator = model();
        let old = request(8, 8);
        let new = request(16, 8);
        let mut ptr = match allocator.try_allocate(old.exact()) {
            Ok(ptr) => ptr,
            Err(error) => panic!("allocation failed: {error}"),
        };
        // SAFETY: The allocation covers eight writable bytes and has unique ownership (C2, C5, C7, C11).
        unsafe {
            ptr.pointer()
                .as_ptr()
                .write_bytes(0xC3, old.layout().size())
        };
        // SAFETY: The caller owns the exact block, and this capability promises address preservation (C5, C8, C11).
        assert!(unsafe { allocator.try_resize_in_place(&mut ptr, new.exact()) }.is_ok());
        // SAFETY: The original initialized prefix remains valid after in-place growth (C7, C8).
        assert_eq!(unsafe { ptr.pointer().as_ptr().read() }, 0xC3);
        let before = allocator.inspect_stats();
        let report = allocator.try_trim(64);
        assert_eq!(report.map(TrimReport::bytes_released), Ok(0));
        assert_eq!(
            allocator.inspect_stats().live_blocks(),
            before.live_blocks()
        );
        // SAFETY: The address is unchanged and now belongs to the new exact request (C5, C6, C11).
        unsafe { allocator.release(ptr) };
    }

    #[test]
    fn metadata_exhaustion_is_reported_without_invalidating_live_block() {
        let allocator = match ModelAllocator::new(ModelConfig {
            region_bytes: 32,
            max_alignment: 8,
            max_metadata_records: 1,
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model fixture creation failed: {error}"),
        };
        let req = request(8, 8);
        let ptr = match allocator.try_allocate(req.exact()) {
            Ok(ptr) => ptr,
            Err(error) => panic!("allocation failed: {error}"),
        };
        assert_eq!(
            allocator
                .try_allocate(req.exact())
                .expect_err("operation must reject this request"),
            AllocError::metadata_exhausted()
        );
        // SAFETY: A failed allocation preserves this live initialized block (C4, C7).
        unsafe { ptr.pointer().as_ptr().write(0xD7) };
        // SAFETY: The live block remains uniquely owned and uses its original request (C5, C6).
        unsafe { allocator.release(ptr) };
    }

    #[test]
    fn fresh_model_stats_and_trim_are_exact() {
        let mut allocator = model();
        let stats = allocator.inspect_stats();
        assert_eq!(stats.live_requested_bytes(), Some(0));
        assert_eq!(stats.retained_bytes(), Some(256));
        assert_eq!(
            allocator.try_trim(0).map(TrimReport::blocks_released),
            Ok(0)
        );
    }
}
