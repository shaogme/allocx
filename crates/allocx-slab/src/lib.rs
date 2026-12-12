//! A fixed-class slot allocator that retains pages for reuse until explicitly trimmed.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    alloc::Layout,
    cell::Cell,
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    mem::{align_of, size_of},
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    MemoryStatsParts, Release, Trim, TrimError, TrimReport,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct PageHeader {
    next: Option<NonNull<PageHeader>>,
    live_slots: usize,
}

struct PageRegion {
    bitmap_bytes: usize,
    data_offset: usize,
}

struct ValidatedOptions {
    stride: usize,
    slots_per_page: usize,
    bitmap_bytes: usize,
    data_offset: usize,
    page_request: AllocRequest,
}

/// The immutable size and alignment class and backing page size for a slab.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlabOptions {
    /// The number of usable bytes in every slot.
    pub slot_size: usize,
    /// The alignment guaranteed for every slot.
    pub slot_align: usize,
    /// The power-of-two size and alignment requested for each page.
    pub slab_size: usize,
}

/// A construction error that returns the original upstream allocator.
pub struct SlabInitError<A> {
    upstream: A,
    error: AllocError,
}

impl<A> SlabInitError<A> {
    /// Returns the fixed-size reason construction failed.
    pub const fn alloc_error(&self) -> AllocError {
        self.error
    }

    /// Returns the upstream allocator so the caller can retry or choose another strategy.
    pub fn into_upstream(self) -> A {
        self.upstream
    }
}

impl<A> Display for SlabInitError<A> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, formatter)
    }
}

impl<A> Debug for SlabInitError<A> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SlabInitError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<A> Error for SlabInitError<A> {}

/// A multi-page allocator for one fixed size and alignment class.
pub struct Slab<A: Release> {
    upstream: A,
    slot_size: usize,
    slot_align: usize,
    slab_size: usize,
    stride: usize,
    slots_per_page: usize,
    bitmap_bytes: usize,
    data_offset: usize,
    page_request: AllocRequest,
    pages: Cell<Option<NonNull<PageHeader>>>,
    page_count: Cell<usize>,
    live_slots: Cell<usize>,
}

impl<A: Release> Slab<A> {
    /// Creates a slab after validating its complete inline page layout.
    pub fn try_new_in(upstream: A, options: SlabOptions) -> Result<Self, SlabInitError<A>> {
        let validated = match validate_options(options) {
            Ok(validated) => validated,
            Err(error) => return Err(SlabInitError { upstream, error }),
        };

        Ok(Self {
            upstream,
            slot_size: options.slot_size,
            slot_align: options.slot_align,
            slab_size: options.slab_size,
            stride: validated.stride,
            slots_per_page: validated.slots_per_page,
            bitmap_bytes: validated.bitmap_bytes,
            data_offset: validated.data_offset,
            page_request: validated.page_request,
            pages: Cell::new(None),
            page_count: Cell::new(0),
            live_slots: Cell::new(0),
        })
    }

    /// Returns the number of slots that fit in one page after header and bitmap metadata.
    pub const fn slot_capacity_per_page(&self) -> usize {
        self.slots_per_page
    }

    /// Returns the number of pages currently retained by this slab.
    pub fn page_count(&self) -> usize {
        self.page_count.get()
    }

    fn slot_pointer(
        &self,
        page: NonNull<PageHeader>,
        slot: usize,
    ) -> Result<NonNull<u8>, AllocError> {
        if slot >= self.slots_per_page {
            return Err(AllocError::corrupt_state());
        }
        let offset = slot
            .checked_mul(self.stride)
            .and_then(|slot_offset| self.data_offset.checked_add(slot_offset))
            .ok_or(AllocError::corrupt_state())?;
        let end = offset
            .checked_add(self.slot_size)
            .ok_or(AllocError::corrupt_state())?;
        if end > self.slab_size {
            return Err(AllocError::corrupt_state());
        }
        // SAFETY: The validated region calculation keeps every complete slot within this page.
        let pointer = unsafe { page.cast::<u8>().as_ptr().add(offset) };
        // SAFETY: Page and slot offsets were checked, and the address is non-null by construction.
        Ok(unsafe { NonNull::new_unchecked(pointer) })
    }

    fn bitmap_location(
        &self,
        page: NonNull<PageHeader>,
        slot: usize,
    ) -> Result<(*mut u8, u8), AllocError> {
        if slot >= self.slots_per_page {
            return Err(AllocError::corrupt_state());
        }
        let byte_offset = size_of::<PageHeader>()
            .checked_add(slot / 8)
            .ok_or(AllocError::corrupt_state())?;
        let bitmap_end = size_of::<PageHeader>()
            .checked_add(self.bitmap_bytes)
            .ok_or(AllocError::corrupt_state())?;
        if byte_offset >= bitmap_end {
            return Err(AllocError::corrupt_state());
        }
        // SAFETY: The bitmap starts immediately after the header and its checked size is in-page.
        let byte = unsafe { page.cast::<u8>().as_ptr().add(byte_offset) };
        Ok((byte, 1_u8 << (slot % 8)))
    }

    fn first_free_slot(&self, page: NonNull<PageHeader>) -> Result<Option<usize>, AllocError> {
        for slot in 0..self.slots_per_page {
            let (byte, mask) = self.bitmap_location(page, slot)?;
            // SAFETY: bitmap_location only returns addresses in the initialized inline bitmap.
            if unsafe { byte.read() } & mask == 0 {
                return Ok(Some(slot));
            }
        }
        Ok(None)
    }

    fn page_containing(&self, pointer: NonNull<u8>) -> Option<NonNull<PageHeader>> {
        let address = pointer.as_ptr() as usize;
        let mut page = self.pages.get();
        while let Some(header) = page {
            let start = header.cast::<u8>().as_ptr() as usize;
            let end = start.checked_add(self.slab_size)?;
            if (start..end).contains(&address) {
                return Some(header);
            }
            // SAFETY: Every linked page header was initialized before it entered the page list.
            page = unsafe { header.as_ptr().read() }.next;
        }
        None
    }

    fn slot_index(&self, page: NonNull<PageHeader>, pointer: NonNull<u8>) -> Option<usize> {
        let page_start = page.cast::<u8>().as_ptr() as usize;
        let data_start = page_start.checked_add(self.data_offset)?;
        let address = pointer.as_ptr() as usize;
        let relative = address.checked_sub(data_start)?;
        if relative % self.stride != 0 {
            return None;
        }
        let slot = relative / self.stride;
        if slot >= self.slots_per_page {
            return None;
        }
        let expected = self.slot_pointer(page, slot).ok()?;
        (expected == pointer).then_some(slot)
    }
}

impl<A: Release> Drop for Slab<A> {
    fn drop(&mut self) {
        let mut page = self.pages.get();
        while let Some(header) = page {
            // SAFETY: The page remains upstream-owned and its header was initialized at linkage.
            let contents = unsafe { header.as_ptr().read() };
            page = contents.next;
            if contents.live_slots == 0 {
                // SAFETY: Empty pages have no derived live block and this is their exact page request.
                unsafe { self.upstream.release(header.cast(), self.page_request) };
            }
        }
    }
}

// SAFETY: Moving A preserves its live allocations under the Core Allocate contract, and the
// exclusively transferred slab handle is the only access path to its page pointers and metadata.
unsafe impl<A: Release + Send> Send for Slab<A> {}

fn page_region(
    slots: usize,
    slot_align: usize,
    stride: usize,
    slab_size: usize,
) -> Option<PageRegion> {
    let bitmap_bytes = slots.div_ceil(8);
    let metadata_end = size_of::<PageHeader>().checked_add(bitmap_bytes)?;
    let data_offset = metadata_end.checked_add(slot_align.checked_sub(1)?)? & !(slot_align - 1);
    let slots_bytes = slots.checked_mul(stride)?;
    let end = data_offset.checked_add(slots_bytes)?;
    (end <= slab_size).then_some(PageRegion {
        bitmap_bytes,
        data_offset,
    })
}

fn validate_options(options: SlabOptions) -> Result<ValidatedOptions, AllocError> {
    if options.slot_size == 0
        || !options.slot_align.is_power_of_two()
        || !options.slab_size.is_power_of_two()
        || options.slot_align > options.slab_size
        || options.slab_size < align_of::<PageHeader>()
    {
        return Err(AllocError::unsupported_layout());
    }
    let slot_layout = Layout::from_size_align(options.slot_size, options.slot_align)
        .map_err(|_| AllocError::unsupported_layout())?;
    let stride = slot_layout
        .size()
        .checked_add(options.slot_align - 1)
        .map(|size| size & !(options.slot_align - 1))
        .ok_or(AllocError::unsupported_layout())?;
    let page_layout = Layout::from_size_align(options.slab_size, options.slab_size)
        .map_err(|_| AllocError::unsupported_layout())?;
    let page_request =
        AllocRequest::try_new(page_layout).map_err(|_| AllocError::unsupported_layout())?;
    let available = options
        .slab_size
        .checked_sub(size_of::<PageHeader>())
        .ok_or(AllocError::unsupported_layout())?;
    let upper_bound = available / stride;
    let mut lower = 0;
    let mut upper = upper_bound
        .checked_add(1)
        .ok_or(AllocError::unsupported_layout())?;
    while upper - lower > 1 {
        let middle = lower + (upper - lower) / 2;
        if page_region(middle, options.slot_align, stride, options.slab_size).is_some() {
            lower = middle;
        } else {
            upper = middle;
        }
    }
    let region = page_region(lower, options.slot_align, stride, options.slab_size)
        .filter(|_| lower > 0)
        .ok_or(AllocError::unsupported_layout())?;
    Ok(ValidatedOptions {
        stride,
        slots_per_page: lower,
        bitmap_bytes: region.bitmap_bytes,
        data_offset: region.data_offset,
        page_request,
    })
}

// SAFETY: Every returned pointer belongs to one upstream page. Checked layout arithmetic and
// bitmap state keep live slots disjoint, aligned, and within their page (C1–C4, C7, C10–C11).
unsafe impl<A: Release> Allocate for Slab<A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if request.layout().size() > self.slot_size || request.layout().align() > self.slot_align {
            return Err(AllocError::unsupported_layout());
        }
        let next_live = self
            .live_slots
            .get()
            .checked_add(1)
            .ok_or(AllocError::metadata_exhausted())?;
        let mut page = self.pages.get();
        while let Some(header) = page {
            // SAFETY: This header was initialized before the page was linked and remains retained.
            let contents = unsafe { header.as_ptr().read() };
            if contents.live_slots > self.slots_per_page {
                return Err(AllocError::corrupt_state());
            }
            if contents.live_slots < self.slots_per_page {
                let slot = self
                    .first_free_slot(header)?
                    .ok_or(AllocError::corrupt_state())?;
                let page_live = contents
                    .live_slots
                    .checked_add(1)
                    .ok_or(AllocError::metadata_exhausted())?;
                let pointer = self.slot_pointer(header, slot)?;
                let (byte, mask) = self.bitmap_location(header, slot)?;
                // SAFETY: The slot was found clear and this page metadata has exclusive access
                // through Slab's single-threaded Cell state (C3, C7, C10).
                unsafe {
                    byte.write(byte.read() | mask);
                    header.as_ptr().write(PageHeader {
                        next: contents.next,
                        live_slots: page_live,
                    });
                }
                self.live_slots.set(next_live);
                return Ok(pointer);
            }
            page = contents.next;
        }

        let next_page_count = self
            .page_count
            .get()
            .checked_add(1)
            .ok_or(AllocError::metadata_exhausted())?;
        next_page_count
            .checked_mul(self.slab_size)
            .ok_or(AllocError::metadata_exhausted())?;
        let page = self.upstream.try_allocate(self.page_request)?;
        if page.as_ptr().align_offset(self.slab_size) != 0 {
            // SAFETY: The returned page is still the unique live block for page_request.
            unsafe { self.upstream.release(page, self.page_request) };
            return Err(AllocError::corrupt_state());
        }
        let page_header = page.cast::<PageHeader>();
        // SAFETY: The validated page layout reserves header-sized metadata at its start.
        let bitmap = unsafe { page.cast::<u8>().as_ptr().add(size_of::<PageHeader>()) };
        // SAFETY: The validated layout places slot zero fully inside the acquired page.
        let first_slot = unsafe { page.as_ptr().add(self.data_offset) };
        // SAFETY: The validated page layout contains the complete bitmap and first slot; no step
        // after this initialization can fail before the page is linked (C1–C4, C7, C11).
        unsafe {
            bitmap.write_bytes(0, self.bitmap_bytes);
            bitmap.write(1);
            page_header.as_ptr().write(PageHeader {
                next: self.pages.get(),
                live_slots: 1,
            });
        }
        self.pages.set(Some(page_header));
        self.page_count.set(next_page_count);
        self.live_slots.set(next_live);
        // SAFETY: first_slot was derived from a non-null page pointer at a validated in-page offset.
        Ok(unsafe { NonNull::new_unchecked(first_slot) })
    }
}

// SAFETY: Core's release preconditions identify a unique live slot in this slab. The bitmap and
// per-page/global counts are updated without allocation or user code (C5–C7, C10–C11).
unsafe impl<A: Release> Release for Slab<A> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        if request.layout().size() > self.slot_size || request.layout().align() > self.slot_align {
            return;
        }
        let Some(page) = self.page_containing(pointer) else {
            return;
        };
        let Some(slot) = self.slot_index(page, pointer) else {
            return;
        };
        let Ok((byte, mask)) = self.bitmap_location(page, slot) else {
            return;
        };
        // SAFETY: page belongs to the linked page list and its header was initialized on linkage.
        let contents = unsafe { page.as_ptr().read() };
        let Some(page_live) = contents.live_slots.checked_sub(1) else {
            return;
        };
        let Some(global_live) = self.live_slots.get().checked_sub(1) else {
            return;
        };
        // SAFETY: This exact slot was proven occupied in a page owned by this slab; clearing its
        // bit and decrementing validated counts preserves every other live slot (C5–C7, C10).
        unsafe {
            let current = byte.read();
            if current & mask == 0 {
                return;
            }
            byte.write(current & !mask);
            page.as_ptr().write(PageHeader {
                next: contents.next,
                live_slots: page_live,
            });
        }
        self.live_slots.set(global_live);
    }
}

// SAFETY: Trim takes exclusive access, removes only pages whose initialized live count is zero,
// and uses the exact request supplied for each page (C5–C6, C9–C11).
unsafe impl<A: Release> Trim for Slab<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        let mut report = TrimReport::default();
        if target_bytes == 0 {
            return Ok(report);
        }
        let mut previous = None;
        let mut current = self.pages.get();
        while report.bytes_released() < target_bytes {
            let Some(page) = current else {
                break;
            };
            // SAFETY: Every linked header is initialized and its page remains upstream-owned.
            let contents = unsafe { page.as_ptr().read() };
            current = contents.next;
            if contents.live_slots != 0 {
                previous = Some(page);
                continue;
            }
            let Some(bytes_released) = report.bytes_released().checked_add(self.slab_size) else {
                return Err(TrimError::new(report, AllocError::corrupt_state()));
            };
            let Some(blocks_released) = report.blocks_released().checked_add(1) else {
                return Err(TrimError::new(report, AllocError::corrupt_state()));
            };
            let Some(page_count) = self.page_count.get().checked_sub(1) else {
                return Err(TrimError::new(report, AllocError::corrupt_state()));
            };
            if let Some(previous) = previous {
                // SAFETY: previous is a retained page in this list with initialized metadata.
                let mut previous_contents = unsafe { previous.as_ptr().read() };
                previous_contents.next = contents.next;
                // SAFETY: previous remains retained and points within this same page list.
                unsafe { previous.as_ptr().write(previous_contents) };
            } else {
                self.pages.set(contents.next);
            }
            self.page_count.set(page_count);
            // SAFETY: This page has no live slots and is returned with its original request.
            unsafe { self.upstream.release(page.cast(), self.page_request) };
            report = TrimReport::new(bytes_released, blocks_released);
        }
        Ok(report)
    }
}

impl<A: Release> Inspect for Slab<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let (retained_bytes, counters_saturated) =
            self.page_count.get().overflowing_mul(self.slab_size);
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(self.live_slots.get()),
            retained_bytes: Some(if counters_saturated {
                usize::MAX
            } else {
                retained_bytes
            }),
            counters_saturated,
            ..MemoryStatsParts::default()
        });
        let Some(node) = output.push_node("allocx-slab::Slab", None, parent, stats) else {
            return;
        };
        output.push_counter(node, "allocx-slab::pages", self.page_count.get(), false);
    }
}
