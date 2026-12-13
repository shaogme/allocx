mod error;

pub use error::{
    AllocError, AllocErrorKind, AllocRequestError, BackendDomain, BackendError, ErrorCause,
    ErrorFlags, ReserveError,
};

use core::{
    alloc::Layout,
    ptr::{NonNull, copy_nonoverlapping},
};

/// A validated, non-zero byte allocation request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AllocRequest {
    layout: Layout,
}

impl AllocRequest {
    /// Constructs a request from a valid layout, rejecting zero-sized layouts.
    pub fn try_new(layout: Layout) -> Result<Self, AllocRequestError> {
        if layout.size() == 0 {
            return Err(AllocRequestError::ZeroSize);
        }
        Ok(Self { layout })
    }

    /// Returns the exact layout represented by this request.
    pub const fn layout(&self) -> &Layout {
        &self.layout
    }
}

/// # Safety
/// Implementations must uphold allocation postconditions and invariants C1–C4, C7, C10, and C11
/// for every successful and failed operation. See the [shared Core invariants](index.html#stable-invariant-identifiers).
pub unsafe trait Allocate {
    /// Allocates an uninitialized byte range for `request`.
    ///
    /// On success, the pointer is non-null, correctly aligned, has valid provenance, and covers
    /// at least the requested number of writable bytes. It must not overlap another live block in
    /// the same allocation domain. On failure, all prior live blocks remain valid and no new live
    /// block is left without an owner. Neither moving an allocator handle nor
    /// safe operations through shared aliases may invalidate live blocks.
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError>;
}

// SAFETY: A shared reference forwards every request to the same allocator instance and preserves
// its allocation-domain identity (C1–C4, C7, C10, C11).
unsafe impl<A: Allocate + ?Sized> Allocate for &A {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        (**self).try_allocate(request)
    }
}

// SAFETY: A mutable reference forwards to the same allocator instance and preserves its allocation
// domain while exclusively borrowing the handle.
unsafe impl<A: Allocate + ?Sized> Allocate for &mut A {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        (**self).try_allocate(request)
    }
}

/// Provides safe allocation of a zero-initialized byte range.
///
/// Every [`Allocate`] implementation receives this helper automatically. Zeroed bytes do not
/// imply that an arbitrary Rust type has a valid zero bit pattern.
pub trait Zeroed: Allocate {
    /// Allocates the requested byte range and initializes every requested byte to zero.
    ///
    /// Returns the allocation error unchanged if the underlying allocation fails.
    fn try_allocate_zeroed(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let size = request.layout().size();
        let ptr = self.try_allocate(request)?;

        // SAFETY: `Allocate` guarantees this live range is writable and covers the exact request.
        unsafe { ptr.as_ptr().write_bytes(0, size) };

        Ok(ptr)
    }
}

impl<T: Allocate + ?Sized> Zeroed for T {}

/// A byte range to preserve when an allocation is resized.
///
/// Offsets are relative to their respective allocation starts. A zero-length range is permitted
/// and copies no bytes.
pub struct ResizeRange {
    /// Byte offset in the old allocation.
    pub source_offset: usize,
    /// Byte offset in the new allocation.
    pub destination_offset: usize,
    /// Number of bytes to preserve.
    pub len: usize,
}

fn resize_ranges_valid(old: AllocRequest, new: AllocRequest, ranges: &[ResizeRange]) -> bool {
    for (index, range) in ranges.iter().enumerate() {
        let Some(source_end) = range.source_offset.checked_add(range.len) else {
            return false;
        };
        let Some(destination_end) = range.destination_offset.checked_add(range.len) else {
            return false;
        };
        if source_end > old.layout().size() || destination_end > new.layout().size() {
            return false;
        }
        if range.len == 0 {
            continue;
        }
        for other in ranges.iter().take(index) {
            if other.len == 0 {
                continue;
            }
            let Some(other_source_end) = other.source_offset.checked_add(other.len) else {
                return false;
            };
            let Some(other_destination_end) = other.destination_offset.checked_add(other.len)
            else {
                return false;
            };
            let sources_overlap =
                range.source_offset < other_source_end && other.source_offset < source_end;
            let destinations_overlap = range.destination_offset < other_destination_end
                && other.destination_offset < destination_end;
            if sources_overlap || destinations_overlap {
                return false;
            }
        }
    }
    true
}

/// # Safety
/// Implementations must preserve allocation-domain identity and uphold C5–C6 for every block
/// returned by this allocation domain. Safe operations through any shared
/// alias must preserve the complete release and resize endpoint, including
/// routing, accounting and synchronization, for each live block (C5).
/// See the [shared Core invariants](index.html#stable-invariant-identifiers).
pub unsafe trait Release: Allocate {
    /// Ends the caller's logical ownership of a live allocation.
    ///
    /// The operation must not unwind, allocate memory, or invalidate another live block. It may
    /// retain physical storage for reuse; it does not promise to return memory to the operating
    /// system.
    ///
    /// # Safety
    /// `ptr` must be a live allocation returned by this same allocation domain for exactly
    /// `request`. The caller must own it uniquely, and no live reference or concurrent access may
    /// exist to any byte in the allocation (C5–C6; see the [shared Core invariants](index.html#stable-invariant-identifiers)).
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest);

    /// Resizes a uniquely owned allocation while preserving the caller-described byte mappings.
    ///
    /// The default implementation allocates a replacement through this same allocator, copies
    /// each range, and releases the old block. Implementations may override this complete
    /// operation with a faster path. Every successful implementation must preserve every range
    /// as though all sources were read before any destination was written. A failure preserves
    /// the old pointer, request, contents, and ownership, and leaves no new ownerless block.
    ///
    /// # Safety
    /// `ptr` must be the unique live allocation returned by this allocation domain for exactly
    /// `old`, with no live references or concurrent access. Each range must use checked offsets
    /// within `old` and `new`; non-empty source and destination ranges must each be disjoint from
    /// the other ranges. The ranges must describe every initialized value that is to survive, as
    /// complete byte representations, and each destination must satisfy the value's alignment
    /// and validity requirements. Any initialized value not described remains the caller's
    /// responsibility. These conditions include C5, C7, C8, and C11.
    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: This method has the same owner and range preconditions as its helper.
        unsafe { self.try_resize_via_allocate_copy_release(pointer, old, new, ranges) }
    }

    /// Resizes by allocating, copying the supplied ranges, and then releasing the old block.
    ///
    /// This helper always uses `self.try_allocate(new)` and `self.release(pointer, old)`. It does
    /// not call `try_resize` recursively and returns allocation errors unchanged. Invalid range
    /// bounds, arithmetic overflow, or overlapping ranges return `CorruptState` before allocation.
    ///
    /// # Safety
    /// The pointer and request must identify the unique live block from this allocation domain,
    /// with no live references or concurrent access. Every range must represent complete
    /// initialized values that the caller transfers to the replacement, and all destination
    /// addresses must satisfy their type alignment and validity requirements. Values not mapped
    /// remain the caller's responsibility. The helper checks request bounds, checked endpoints,
    /// and source/destination range disjointness; these checks do not validate typed values or
    /// waive the remaining requirements of `try_resize`.
    unsafe fn try_resize_via_allocate_copy_release(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        if !resize_ranges_valid(old, new, ranges) {
            return Err(AllocError::corrupt_state());
        }

        let replacement = self.try_allocate(new)?;
        for range in ranges {
            if range.len == 0 {
                continue;
            }
            // SAFETY: Validation checked both endpoints against their exact requests and
            // allocation success guarantees the replacement is disjoint from the old block.
            unsafe {
                copy_nonoverlapping(
                    pointer.as_ptr().add(range.source_offset),
                    replacement.as_ptr().add(range.destination_offset),
                    range.len,
                );
            }
        }
        // SAFETY: Every mapped byte now belongs to the replacement; the old owner is unique.
        unsafe { self.release(pointer, old) };
        Ok(replacement)
    }
}

// SAFETY: The forwarded allocation handle is the same referenced instance that created the
// block, so the exact request is released in the original domain (C5–C6, C10).
unsafe impl<A: Release + ?Sized> Release for &A {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's release preconditions apply unchanged to the referenced allocator.
        unsafe { (**self).release(ptr, request) };
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: The caller's owner and range preconditions apply unchanged to the inner domain.
        unsafe { (**self).try_resize(pointer, old, new, ranges) }
    }
}

// SAFETY: The exact pointer/request pair is forwarded to the referenced allocation domain.
unsafe impl<A: Release + ?Sized> Release for &mut A {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's release preconditions apply unchanged to the referenced allocator.
        unsafe { (**self).release(ptr, request) };
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: The caller's owner and range preconditions apply unchanged to the inner domain.
        unsafe { (**self).try_resize(pointer, old, new, ranges) }
    }
}

/// # Safety
/// Implementations must uphold C2–C5, C7–C8, C10, and C11 while preserving address and provenance
/// on success. See the [shared Core invariants](index.html#stable-invariant-identifiers).
pub unsafe trait InPlaceResize: Release {
    /// Resizes a live allocation without changing its address or provenance.
    ///
    /// Success preserves the initialized prefix and leaves any enlarged tail uninitialized.
    /// Failure leaves the old allocation and all its contents valid and unchanged.
    ///
    /// # Safety
    /// `ptr` must be uniquely owned, live in this allocation domain, and associated with the exact
    /// original `old` request. No reference or concurrent access may exist to the allocation
    /// (C5, C8, C11; see the [shared Core invariants](index.html#stable-invariant-identifiers)).
    unsafe fn try_resize_in_place(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError>;
}

// SAFETY: The exact owner and request pair is forwarded without changing address guarantees.
unsafe impl<A: InPlaceResize + ?Sized> InPlaceResize for &A {
    unsafe fn try_resize_in_place(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's preconditions apply unchanged to the referenced allocator.
        unsafe { (**self).try_resize_in_place(ptr, old, new) }
    }
}

// SAFETY: The exact owner and request pair is forwarded without changing address guarantees.
unsafe impl<A: InPlaceResize + ?Sized> InPlaceResize for &mut A {
    unsafe fn try_resize_in_place(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's preconditions apply unchanged to the referenced allocator.
        unsafe { (**self).try_resize_in_place(ptr, old, new) }
    }
}

/// The amount of storage actually returned to the next memory source by a trim operation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrimReport {
    bytes_released: usize,
    blocks_released: usize,
}

impl TrimReport {
    /// Creates a report with the exact completed byte and block counts.
    pub const fn new(bytes_released: usize, blocks_released: usize) -> Self {
        Self {
            bytes_released,
            blocks_released,
        }
    }

    /// Returns bytes returned to the next source, not necessarily to the operating system.
    pub const fn bytes_released(self) -> usize {
        self.bytes_released
    }

    /// Returns the number of completed release operations.
    pub const fn blocks_released(self) -> usize {
        self.blocks_released
    }
}

/// A trim failure together with work completed before the failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrimError {
    completed: TrimReport,
    cause: AllocError,
}

impl TrimError {
    /// Creates a partial-progress error without allocating diagnostic storage.
    pub const fn new(completed: TrimReport, cause: AllocError) -> Self {
        Self { completed, cause }
    }

    /// Returns work that completed before the failure.
    pub const fn completed(self) -> TrimReport {
        self.completed
    }

    /// Returns the reason trimming stopped.
    pub const fn cause(self) -> AllocError {
        self.cause
    }
}

/// # Safety
/// Implementations must uphold invariant C9 and preserve all live blocks while reclaiming storage.
/// See the [shared Core invariants](index.html#stable-invariant-identifiers).
pub unsafe trait Trim: Release {
    /// Reclaims storage containing no live allocation.
    ///
    /// A zero target performs no operation. The report measures bytes returned to the next source,
    /// not bytes returned to the operating system. Partial progress on failure is reported in
    /// `TrimError::completed`.
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError>;
}

// SAFETY: Exclusive access to the reference permits forwarding the exact maintenance request.
unsafe impl<A: Trim + ?Sized> Trim for &mut A {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        (**self).try_trim(target_bytes)
    }
}

/// Exact allocator statistics supplied to [`MemoryStats::from_parts`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MemoryStatsParts {
    /// Sum of live requested bytes, excluding backend rounding.
    pub live_requested_bytes: Option<usize>,
    /// Number of currently live allocations.
    pub live_blocks: Option<usize>,
    /// Bytes retained by the allocator, including reusable free blocks when measurable.
    pub retained_bytes: Option<usize>,
    /// Virtual address space reserved from the next source, when applicable.
    pub source_reserved_bytes: Option<usize>,
    /// Source bytes committed or resident, when applicable.
    pub source_committed_bytes: Option<usize>,
    /// Peak observed live requested bytes.
    pub peak_live_bytes: Option<usize>,
    /// Failed allocation requests, when counted.
    pub failed_requests: Option<usize>,
    /// Whether any reported counter saturated at `usize::MAX`.
    pub counters_saturated: bool,
}

/// An exact, non-allocating snapshot of allocator statistics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MemoryStats {
    live_requested_bytes: Option<usize>,
    live_blocks: Option<usize>,
    retained_bytes: Option<usize>,
    source_reserved_bytes: Option<usize>,
    source_committed_bytes: Option<usize>,
    peak_live_bytes: Option<usize>,
    failed_requests: Option<usize>,
    counters_saturated: bool,
}

impl MemoryStats {
    /// Creates a snapshot from exact values; use `None` for unavailable measurements.
    pub const fn from_parts(parts: MemoryStatsParts) -> Self {
        Self {
            live_requested_bytes: parts.live_requested_bytes,
            live_blocks: parts.live_blocks,
            retained_bytes: parts.retained_bytes,
            source_reserved_bytes: parts.source_reserved_bytes,
            source_committed_bytes: parts.source_committed_bytes,
            peak_live_bytes: parts.peak_live_bytes,
            failed_requests: parts.failed_requests,
            counters_saturated: parts.counters_saturated,
        }
    }

    /// Returns the exact total requested size of live blocks, when available.
    pub const fn live_requested_bytes(self) -> Option<usize> {
        self.live_requested_bytes
    }

    /// Returns the exact count of live blocks, when available.
    pub const fn live_blocks(self) -> Option<usize> {
        self.live_blocks
    }

    /// Returns retained allocator storage, when measurable.
    pub const fn retained_bytes(self) -> Option<usize> {
        self.retained_bytes
    }

    /// Returns source-reserved virtual bytes, when applicable.
    pub const fn source_reserved_bytes(self) -> Option<usize> {
        self.source_reserved_bytes
    }

    /// Returns source-committed bytes, when applicable.
    pub const fn source_committed_bytes(self) -> Option<usize> {
        self.source_committed_bytes
    }

    /// Returns the peak exact live requested size, when available.
    pub const fn peak_live_bytes(self) -> Option<usize> {
        self.peak_live_bytes
    }

    /// Returns the number of failed requests, when counted.
    pub const fn failed_requests(self) -> Option<usize> {
        self.failed_requests
    }

    /// Returns whether any reported counter saturated.
    pub const fn counters_saturated(self) -> bool {
        self.counters_saturated
    }
}

/// An output-local index identifying a previously written inspect node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectNodeIndex(usize);

impl InspectNodeIndex {
    /// Returns the numeric index in the caller's node buffer.
    pub const fn as_usize(self) -> usize {
        self.0
    }
}

/// One exact snapshot node in an inspect tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectNode {
    component: &'static str,
    instance_index: Option<usize>,
    parent: Option<InspectNodeIndex>,
    stats: MemoryStats,
}

impl InspectNode {
    /// Returns the static, crate-namespaced component tag.
    pub const fn component(self) -> &'static str {
        self.component
    }

    /// Returns this instance's index relative to its parent, when applicable.
    pub const fn instance_index(self) -> Option<usize> {
        self.instance_index
    }

    /// Returns the output-local parent node, or `None` for a root.
    pub const fn parent(self) -> Option<InspectNodeIndex> {
        self.parent
    }

    /// Returns the exact statistics measured at this component boundary.
    pub const fn stats(self) -> MemoryStats {
        self.stats
    }
}

/// One named integer measurement attached to an inspect node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectCounter {
    node: InspectNodeIndex,
    instance_index: Option<usize>,
    name: &'static str,
    value: usize,
    saturated: bool,
}

impl InspectCounter {
    /// Returns the node that owns this measurement.
    pub const fn node(self) -> InspectNodeIndex {
        self.node
    }

    /// Returns the indexed instance within the node, when the counter is class-specific.
    pub const fn instance_index(self) -> Option<usize> {
        self.instance_index
    }

    /// Returns the static, crate-namespaced counter name.
    pub const fn name(self) -> &'static str {
        self.name
    }

    /// Returns the integer measurement.
    pub const fn value(self) -> usize {
        self.value
    }

    /// Returns whether the value saturated at `usize::MAX`.
    pub const fn saturated(self) -> bool {
        self.saturated
    }
}

/// A counter value and optional class/backend index to append to an inspect node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectCounterSpec {
    instance_index: Option<usize>,
    name: &'static str,
    value: usize,
    saturated: bool,
}

impl InspectCounterSpec {
    /// Creates a fixed-size counter description without allocating.
    pub const fn new(
        instance_index: Option<usize>,
        name: &'static str,
        value: usize,
        saturated: bool,
    ) -> Self {
        Self {
            instance_index,
            name,
            value,
            saturated,
        }
    }
}

/// The current state of an inspect output buffer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InspectReport {
    nodes_written: usize,
    counters_written: usize,
    nodes_truncated: bool,
    counters_truncated: bool,
}

impl InspectReport {
    /// Returns the number of nodes written since the output was created.
    pub const fn nodes_written(self) -> usize {
        self.nodes_written
    }

    /// Returns the number of counters written since the output was created.
    pub const fn counters_written(self) -> usize {
        self.counters_written
    }

    /// Returns whether any node write was omitted because the node buffer was full.
    pub const fn nodes_truncated(self) -> bool {
        self.nodes_truncated
    }

    /// Returns whether any counter write was omitted because the counter buffer was full.
    pub const fn counters_truncated(self) -> bool {
        self.counters_truncated
    }
}

/// Why an inspect output buffer could not be initialized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InspectOutputError {
    /// The node buffer already contains records.
    NodesNotEmpty,
    /// The counter buffer already contains records.
    CountersNotEmpty,
}

/// Safe, append-only storage for inspect tree records and extension counters.
pub struct InspectOutput<'a> {
    nodes: &'a mut [Option<InspectNode>],
    counters: &'a mut [Option<InspectCounter>],
    nodes_written: usize,
    counters_written: usize,
    nodes_truncated: bool,
    counters_truncated: bool,
}

/// Implementations synchronize each node snapshot with their concurrency model. Every reported
/// value is exact, or `None` when it cannot be measured. Implementations append their own node
/// before visiting children and stop their subtree when that node cannot be written.
pub trait Inspect {
    /// Appends this component and its observable children to `output`.
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>);
}

impl<'a> InspectOutput<'a> {
    /// Starts an output over empty, caller-owned buffers.
    pub fn new(
        nodes: &'a mut [Option<InspectNode>],
        counters: &'a mut [Option<InspectCounter>],
    ) -> Result<Self, InspectOutputError> {
        if nodes.iter().any(Option::is_some) {
            return Err(InspectOutputError::NodesNotEmpty);
        }
        if counters.iter().any(Option::is_some) {
            return Err(InspectOutputError::CountersNotEmpty);
        }
        Ok(Self {
            nodes,
            counters,
            nodes_written: 0,
            counters_written: 0,
            nodes_truncated: false,
            counters_truncated: false,
        })
    }

    /// Captures another root into the same buffers without clearing previous records.
    pub fn capture<A: Inspect + ?Sized>(&mut self, allocator: &A) -> InspectReport {
        allocator.inspect(self, None);
        self.report()
    }

    /// Returns the current cumulative output report.
    pub const fn report(&self) -> InspectReport {
        InspectReport {
            nodes_written: self.nodes_written,
            counters_written: self.counters_written,
            nodes_truncated: self.nodes_truncated,
            counters_truncated: self.counters_truncated,
        }
    }

    /// Returns a previously written node by its output-local index.
    pub fn node(&self, index: InspectNodeIndex) -> Option<&InspectNode> {
        self.nodes.get(index.0).and_then(Option::as_ref)
    }

    /// Returns a previously written counter by its buffer index.
    pub fn counter(&self, index: usize) -> Option<&InspectCounter> {
        self.counters.get(index).and_then(Option::as_ref)
    }

    /// Returns the initialized node prefix.
    pub fn nodes(&self) -> &[Option<InspectNode>] {
        self.nodes.get(..self.nodes_written).unwrap_or(&[])
    }

    /// Returns the initialized counter prefix.
    pub fn counters(&self) -> &[Option<InspectCounter>] {
        self.counters.get(..self.counters_written).unwrap_or(&[])
    }

    /// Writes a node and returns its output-local index, or records node truncation.
    pub fn push_node(
        &mut self,
        component: &'static str,
        instance_index: Option<usize>,
        parent: Option<InspectNodeIndex>,
        stats: MemoryStats,
    ) -> Option<InspectNodeIndex> {
        if parent.is_some_and(|index| index.0 >= self.nodes_written) {
            self.nodes_truncated = true;
            return None;
        }
        let Some(slot) = self.nodes.get_mut(self.nodes_written) else {
            self.nodes_truncated = true;
            return None;
        };
        let index = InspectNodeIndex(self.nodes_written);
        *slot = Some(InspectNode {
            component,
            instance_index,
            parent,
            stats,
        });
        self.nodes_written += 1;
        Some(index)
    }

    /// Writes a named counter for an existing node, or records counter truncation.
    pub fn push_counter(
        &mut self,
        node: InspectNodeIndex,
        name: &'static str,
        value: usize,
        saturated: bool,
    ) -> bool {
        self.push_indexed_counter(node, InspectCounterSpec::new(None, name, value, saturated))
    }

    /// Writes a counter associated with one indexed instance of an existing node.
    pub fn push_indexed_counter(
        &mut self,
        node: InspectNodeIndex,
        counter: InspectCounterSpec,
    ) -> bool {
        if node.0 >= self.nodes_written {
            self.counters_truncated = true;
            return false;
        }
        let Some(slot) = self.counters.get_mut(self.counters_written) else {
            self.counters_truncated = true;
            return false;
        };
        *slot = Some(InspectCounter {
            node,
            instance_index: counter.instance_index,
            name: counter.name,
            value: counter.value,
            saturated: counter.saturated,
        });
        self.counters_written += 1;
        true
    }
}

impl<A: Inspect + ?Sized> Inspect for &A {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        (**self).inspect(output, parent);
    }
}

impl<A: Inspect + ?Sized> Inspect for &mut A {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        (**self).inspect(output, parent);
    }
}
