//! A fixed-class slot allocator that retains pages for reuse until explicitly trimmed.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    alloc::Layout,
    cell::RefCell,
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    mem::{align_of, size_of},
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    MemoryStatsParts, Release, Trim, TrimError, TrimReport,
};

use allocx_index::{Queues, Radix};

#[cfg(feature = "window")]
use allocx_source::{Extent, ExtentSource, SourceError};

#[repr(C)]
#[derive(Clone, Copy)]
struct PageHeader {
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

fn page_region(
    slots: usize,
    slot_align: usize,
    stride: usize,
    slab_size: usize,
) -> Option<PageRegion> {
    let bitmap_bytes = slots
        .div_ceil(usize::BITS as usize)
        .checked_mul(size_of::<usize>())?;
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

const EMPTY: usize = 0;
const PARTIAL: usize = 1;
const FULL: usize = 2;

struct Page {
    base: NonNull<u8>,
    len: usize,
    #[cfg(feature = "window")]
    extent: Option<Extent>,
}

struct Provider<A> {
    acquire: fn(&mut A, AllocRequest) -> Result<Page, AllocError>,
    release: fn(&mut A, Page, AllocRequest),
}

struct State<const N: usize> {
    pages: [Option<Page>; N],
    radix: Radix<N>,
    queues: Queues<N, 3>,
    count: usize,
    live: usize,
    retained: usize,
    #[cfg(feature = "diagnostics")]
    probes: usize,
    #[cfg(feature = "diagnostics")]
    words: usize,
}

impl<const N: usize> State<N> {
    fn empty() -> Self {
        Self {
            pages: [const { None }; N],
            radix: Radix::empty(),
            queues: Queues::empty(),
            count: 0,
            live: 0,
            retained: 0,
            #[cfg(feature = "diagnostics")]
            probes: 0,
            #[cfg(feature = "diagnostics")]
            words: 0,
        }
    }

    fn available(&self) -> Option<usize> {
        self.queues
            .front(PARTIAL)
            .or_else(|| self.queues.front(EMPTY))
    }

    fn publish(&mut self, page: Page, size: usize, window: Option<usize>) -> Result<usize, Page> {
        let base = page.base.addr().get();
        let Some(retained) = self.retained.checked_add(page.len) else {
            return Err(page);
        };
        if !base.is_multiple_of(size) || page.len < size {
            return Err(page);
        }
        let index = match window {
            Some(start) => base
                .checked_sub(start)
                .map(|offset| offset / size)
                .filter(|&i| i < N && self.pages[i].is_none()),
            None => self.radix.insert(base / size),
        };
        let Some(i) = index else { return Err(page) };
        self.pages[i] = Some(page);
        self.count += 1;
        self.retained = retained;
        Ok(i)
    }

    fn locate(&mut self, address: usize, size: usize, window: Option<usize>) -> Option<usize> {
        // Mask only a numeric key. A slot pointer may not have provenance
        // authorizing reads of the page header.
        let base = address & !(size - 1);
        let (slot, _steps) = match window {
            Some(start) => (Some(base.checked_sub(start)? / size), 0),
            None => self.radix.lookup(base / size),
        };
        #[cfg(feature = "diagnostics")]
        {
            self.probes = self.probes.saturating_add(1 + _steps as usize);
        }
        let i = slot?;
        let page = self.pages.get(i)?.as_ref()?;
        (page.base.addr().get() == base).then_some(i)
    }

    fn take_empty(
        &mut self,
        size: usize,
        window: Option<usize>,
    ) -> Result<Option<Page>, AllocError> {
        let Some(i) = self.queues.front(EMPTY) else {
            return Ok(None);
        };
        let page = self.pages[i].as_ref().ok_or(AllocError::corrupt_state())?;
        // SAFETY: A published page has an initialized, aligned header (C7).
        if unsafe { page.base.cast::<PageHeader>().read().live_slots } != 0 {
            return Err(AllocError::corrupt_state());
        }
        if window.is_none() && self.radix.remove(page.base.addr().get() / size) != Some(i) {
            return Err(AllocError::corrupt_state());
        }
        self.queues.detach(i);
        self.count -= 1;
        self.retained -= page.len;
        Ok(self.pages[i].take())
    }
}

impl ValidatedOptions {
    fn word(&self, base: NonNull<u8>, slot: usize) -> NonNull<usize> {
        let index = slot / usize::BITS as usize;
        // SAFETY: All callers use a valid slot, hence the word is in the
        // word-rounded bitmap following a usize-aligned header (C1,C11).
        unsafe { base.add(size_of::<PageHeader>()).cast::<usize>().add(index) }
    }

    fn occupy<const N: usize>(
        &self,
        state: &mut State<N>,
        i: usize,
    ) -> Result<NonNull<u8>, AllocError> {
        let base = state.pages[i]
            .as_ref()
            .ok_or(AllocError::corrupt_state())?
            .base;
        // SAFETY: The published page contains an initialized header and
        // bitmap disjoint from all client bytes (C3,C7).
        let live = unsafe { base.cast::<PageHeader>().read().live_slots };
        if live >= self.slots_per_page {
            return Err(AllocError::corrupt_state());
        }
        for first in (0..self.slots_per_page).step_by(usize::BITS as usize) {
            let word = self.word(base, first);
            #[cfg(feature = "diagnostics")]
            {
                state.words = state.words.saturating_add(1);
            }
            // SAFETY: The word was initialized when the page was published.
            let bits = unsafe { word.read() };
            if bits == usize::MAX {
                continue;
            }
            let bit = bits.trailing_ones();
            let slot = first + bit as usize;
            if slot >= self.slots_per_page {
                return Err(AllocError::corrupt_state());
            }
            // SAFETY: The layout proof covers every complete slot. The
            // selected bit was clear, so this slot has no live owner (C2–C3).
            let pointer = unsafe {
                word.write(bits | (1 << bit));
                base.cast::<PageHeader>().write(PageHeader {
                    live_slots: live + 1,
                });
                base.add(self.data_offset + slot * self.stride)
            };
            if live + 1 == self.slots_per_page {
                state.queues.push(FULL, i);
            } else if live == 0 {
                state.queues.push(PARTIAL, i);
            }
            state.live += 1;
            return Ok(pointer);
        }
        Err(AllocError::corrupt_state())
    }
}

/// One immutable slot class. N is the inline descriptor budget, or the
/// number of addressable page positions for a dense source window.
pub struct Slab<A, const N: usize = 16> {
    upstream: RefCell<A>,
    provider: Provider<A>,
    window: Option<usize>,
    options: SlabOptions,
    layout: ValidatedOptions,
    state: RefCell<State<N>>,
}

impl<A: Release> Slab<A> {
    /// Creates a slab with a sixteen-page inline directory.
    pub fn try_new_in(upstream: A, options: SlabOptions) -> Result<Self, SlabInitError<A>> {
        Self::try_indexed_in(upstream, options)
    }
}

impl<A: Release, const N: usize> Slab<A, N> {
    /// Uses a bounded compressed radix tree with any Core Release upstream.
    pub fn try_indexed_in(upstream: A, options: SlabOptions) -> Result<Self, SlabInitError<A>> {
        let provider = Provider {
            acquire: |a: &mut A, request| {
                let base = a.try_allocate(request)?;
                Ok(Page {
                    base,
                    len: request.layout().size(),
                    #[cfg(feature = "window")]
                    extent: None,
                })
            },
            release: |a: &mut A, page, request| {
                // SAFETY: The engine detached the unique page and forwards
                // its exact original request to the original upstream (C5).
                unsafe { a.release(page.base, request) };
            },
        };
        Self::new(upstream, options, provider, None)
    }
}

#[cfg(feature = "window")]
impl<S: ExtentSource, const N: usize> Slab<S, N> {
    /// Acquires pages from a source constrained to N page positions starting
    /// at `start`. The window is a numeric bound, not a mapped pointer.
    /// Out-of-window leases are returned intact without touching client bytes.
    pub fn try_in_window(
        source: S,
        start: usize,
        options: SlabOptions,
    ) -> Result<Self, SlabInitError<S>> {
        let provider = Provider {
            acquire: |source: &mut S, request| {
                let extent = source
                    .try_acquire(request)
                    .map_err(SourceError::alloc_error)?;
                Ok(Page {
                    base: extent.base(),
                    len: extent.len(),
                    extent: Some(extent),
                })
            },
            release: |source: &mut S, page, _| {
                if let Some(extent) = page.extent {
                    // SAFETY: The page has no derived live slots, and the
                    // exact lease includes any tail not used by this slab.
                    unsafe { source.release_extent(extent) };
                }
            },
        };
        Self::new(source, options, provider, Some(start))
    }
}

impl<A, const N: usize> Slab<A, N> {
    fn new(
        upstream: A,
        options: SlabOptions,
        provider: Provider<A>,
        window: Option<usize>,
    ) -> Result<Self, SlabInitError<A>> {
        let layout = match validate_options(options) {
            Ok(layout) => layout,
            Err(error) => return Err(SlabInitError { upstream, error }),
        };
        if N == 0 {
            return Err(SlabInitError {
                upstream,
                error: AllocError::metadata_exhausted(),
            });
        }
        if let Some(start) = window
            && (!start.is_multiple_of(options.slab_size)
                || N.checked_mul(options.slab_size)
                    .and_then(|len| start.checked_add(len))
                    .is_none())
        {
            return Err(SlabInitError {
                upstream,
                error: AllocError::unsupported_layout(),
            });
        }
        Ok(Self {
            upstream: RefCell::new(upstream),
            provider,
            window,
            options,
            layout,
            state: RefCell::new(State::empty()),
        })
    }

    /// Storage budget for the inline directory, including links and index.
    pub const fn metadata_layout() -> Layout {
        Layout::new::<State<N>>()
    }

    /// Number of aligned slots in one page after header, bitmap and padding.
    pub const fn slot_capacity_per_page(&self) -> usize {
        self.layout.slots_per_page
    }

    /// Number of currently retained pages.
    pub fn page_count(&self) -> usize {
        self.state.borrow().count
    }

    /// Cumulative page-directory probes and bitmap-word reads on slot search.
    #[cfg(feature = "diagnostics")]
    pub fn work(&self) -> (usize, usize) {
        let state = self.state.borrow();
        (state.probes, state.words)
    }

    fn supports(&self, request: AllocRequest) -> bool {
        request.layout().size() <= self.options.slot_size
            && request.layout().align() <= self.options.slot_align
    }
}

impl<A, const N: usize> Drop for Slab<A, N> {
    fn drop(&mut self) {
        let _ = self.try_trim(usize::MAX);
    }
}

// SAFETY: The only constructors store a source or Release domain whose pages
// remain stable on moves. No links point into the movable descriptor table.
unsafe impl<A: Send, const N: usize> Send for Slab<A, N> {}

// SAFETY: Both private providers supply stable, aligned leases. Typed layout
// checks and the occupied bitmap keep slots disjoint (C1–C4,C7,C11).
unsafe impl<A, const N: usize> Allocate for Slab<A, N> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if !self.supports(request) {
            return Err(AllocError::unsupported_layout());
        }
        let mut upstream = self
            .upstream
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        {
            let mut state = self.state.borrow_mut();
            if let Some(i) = state.available() {
                return self.layout.occupy(&mut state, i);
            }
            if state.count == N {
                return Err(AllocError::metadata_exhausted());
            }
        }
        let page = (self.provider.acquire)(&mut upstream, self.layout.page_request)?;
        let mut state = self.state.borrow_mut();
        if state.available().is_some() {
            drop(state);
            (self.provider.release)(&mut upstream, page, self.layout.page_request);
            let mut state = self.state.borrow_mut();
            let i = state.available().ok_or(AllocError::corrupt_state())?;
            return self.layout.occupy(&mut state, i);
        }
        let base = page.base;
        let i = match state.publish(page, self.options.slab_size, self.window) {
            Ok(i) => i,
            Err(page) => {
                drop(state);
                (self.provider.release)(&mut upstream, page, self.layout.page_request);
                return Err(AllocError::unsupported_layout());
            }
        };
        // SAFETY: All layout arithmetic succeeded before acquisition. The page
        // is exclusive and unpublished to clients; mark tail bits unavailable.
        unsafe {
            base.cast::<PageHeader>()
                .write(PageHeader { live_slots: 0 });
            base.add(size_of::<PageHeader>())
                .as_ptr()
                .write_bytes(0, self.layout.bitmap_bytes);
            let valid = self.layout.slots_per_page % usize::BITS as usize;
            if valid != 0 {
                self.layout
                    .word(base, self.layout.slots_per_page - 1)
                    .write(usize::MAX << valid);
            }
        }
        state.queues.push(EMPTY, i);
        self.layout.occupy(&mut state, i)
    }
}

// SAFETY: Same-domain release identifies an exact live slot (C5). Neither
// index mode reads a candidate page until its stored owner is found (C6,C11).
unsafe impl<A, const N: usize> Release for Slab<A, N> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        if !self.supports(request) {
            return;
        }
        let address = pointer.addr().get();
        let mut state = self.state.borrow_mut();
        let Some(i) = state.locate(address, self.options.slab_size, self.window) else {
            return;
        };
        let Some(page) = state.pages[i].as_ref() else {
            return;
        };
        let base = page.base;
        let Some(offset) = address.checked_sub(base.addr().get() + self.layout.data_offset) else {
            return;
        };
        let slot = offset / self.layout.stride;
        if !offset.is_multiple_of(self.layout.stride) || slot >= self.layout.slots_per_page {
            return;
        }
        let word = self.layout.word(base, slot);
        let mask = 1usize << (slot % usize::BITS as usize);
        // SAFETY: The exact page and slot select initialized metadata, not
        // client bytes. The unique slot owner ends before re-publication.
        let live = unsafe {
            let live = base.cast::<PageHeader>().read().live_slots;
            let bits = word.read();
            if live == 0 || bits & mask == 0 {
                return;
            }
            word.write(bits & !mask);
            base.cast::<PageHeader>().write(PageHeader {
                live_slots: live - 1,
            });
            live
        };
        state.live -= 1;
        if live == 1 {
            state.queues.push(EMPTY, i);
        } else if live == self.layout.slots_per_page {
            state.queues.push(PARTIAL, i);
        }
    }
}

// SAFETY: Empty pages are detached from all indexes before the provider
// receives the unique original owner, leaving every live page intact (C9).
unsafe impl<A, const N: usize> Trim for Slab<A, N> {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        let mut report = TrimReport::default();
        while report.bytes_released() < target {
            let Some(page) = self
                .state
                .get_mut()
                .take_empty(self.options.slab_size, self.window)
                .map_err(|e| TrimError::new(report, e))?
            else {
                break;
            };
            report = TrimReport::new(
                report.bytes_released() + page.len,
                report.blocks_released() + 1,
            );
            (self.provider.release)(self.upstream.get_mut(), page, self.layout.page_request);
        }
        Ok(report)
    }
}

impl<A, const N: usize> Inspect for Slab<A, N> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let state = self.state.borrow();
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(state.live),
            retained_bytes: Some(state.retained),
            ..MemoryStatsParts::default()
        });
        let Some(node) = output.push_node("allocx-slab::Slab", None, parent, stats) else {
            return;
        };
        output.push_counter(node, "allocx-slab::pages", state.count, false);
    }
}
