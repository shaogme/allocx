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
mod mode;
mod storage;

pub use bitmap::{PageLayout, SlabOptions};
pub use mode::BudgetedPages;
pub use storage::{
    Allocated, Borrowed, Budget, BudgetedDirectory, IndexedPlan, InitStage, Inline, StorageKind,
};

#[cfg(feature = "window")]
pub use storage::WindowPlan;

#[cfg(feature = "diagnostics")]
pub use bitmap::Work;

use core::{
    alloc::Layout,
    cell::{RefCell, RefMut},
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    mem::size_of,
    num::NonZeroUsize,
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput,
    LiveBlock, LiveSlot, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport, replace_via_copy, validate_resize_ranges,
};
use allocx_index::Heads;

use mode::{Indexed, Mode, Supply};
use storage::{Factory, Failure, Local, Plan, Separate, Store};

#[cfg(feature = "window")]
use mode::Window;

#[cfg(not(feature = "diagnostics"))]
use bitmap::Work;

const EMPTY: usize = 0;
const PARTIAL: usize = 1;
const FULL: usize = 2;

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

struct Control<I: Mode> {
    #[cfg(feature = "diagnostic-events")]
    requests: Option<usize>,
    index: I::Control,
    queues: Heads<3>,
    limit: usize,
    count: usize,
    live: usize,
    retained: usize,
    work: Work,
}

struct State<I: Mode, T> {
    control: Control<I>,
    storage: T,
}

/// A single-threaded, movable domain. Construct through [Slab] or
/// `WindowSlab`. Only the crate's closed modes and storage policies can bind.
///
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_slab::{Slab, SlabOptions};
/// struct Foreign;
/// fn invalid<A: Release>(a: A, o: SlabOptions) {
///     let _ = Slab::try_indexed_in(a, o, Foreign);
/// }
/// ```
///
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_slab::{Allocated, Slab};
/// fn check<A: Release + Send, R: Release>() {
///     fn send<T: Send>() {}
///     send::<Slab<A, Allocated<R>>>();
/// }
/// ```
///
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_slab::Slab;
/// fn check<A: Release + Send + Sync>() {
///     fn sync<T: Sync>() {}
///     sync::<Slab<A>>();
/// }
/// ```
pub struct Engine<A, I: Supply<A>, M: Factory<I>> {
    upstream: RefCell<Option<A>>,
    state: RefCell<State<I, M::Bound>>,
    page: PageLayout,
    options: SlabOptions,
    request: AllocRequest,
}

/// Fixed-class allocator over ordinary [Release] pages. Defaults to sixteen
/// inline page descriptors; choose another policy at construction.
pub type Slab<A, M = Inline<16>> = Engine<A, Indexed, M>;
/// Fixed window over a source's possible page bases, with no radix storage.
/// A position may be a hole. The source owns the original, possibly longer lease.
#[cfg(feature = "window")]
pub type WindowSlab<S, M = Inline<16>> = Engine<S, Window, M>;

impl<A, M> SlabInitError<A, M> {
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

impl<I: Mode, T: Store<I>> State<I, T> {
    fn new(mut storage: T, limit: usize, first_key: usize) -> Self {
        let control = {
            let mut tables = storage.tables();
            Control {
                index: I::initialize(first_key, &mut tables.radix),
                queues: Heads::initialize(&mut tables.links).expect("checked link dimensions"),
                limit,
                count: 0,
                live: 0,
                #[cfg(feature = "diagnostic-events")]
                requests: Some(0),
                retained: 0,
                work: Work::default(),
            }
        };
        Self { control, storage }
    }

    #[inline]
    fn available(&self) -> Option<usize> {
        self.control
            .queues
            .front(PARTIAL)
            .or_else(|| self.control.queues.front(EMPTY))
    }

    #[inline]
    fn occupy(&mut self, i: usize, page: &PageLayout, _bytes: usize) -> Option<NonNull<u8>> {
        let mut tables = self.storage.tables();
        let owner = tables.pages[i].as_ref()?;
        let c = &mut self.control;
        // SAFETY: Published owner; only page metadata is exclusively borrowed.
        // Plan::checked established that the whole live count fits (C1–C3,C7).
        let (pointer, live) = unsafe { page.allocate(I::base(owner), &mut c.work) }?;
        if live == page.slots() {
            c.queues.push(&mut tables.links, FULL, i);
        } else if live == 1 {
            c.queues.push(&mut tables.links, PARTIAL, i);
        }
        c.live += 1;
        #[cfg(feature = "diagnostic-events")]
        {
            c.requests = c.requests.and_then(|n| n.checked_add(_bytes));
        }
        Some(pointer)
    }

    fn publish(
        &mut self,
        owner: I::Owner,
        page: &PageLayout,
        size: usize,
        _bytes: usize,
    ) -> Result<NonNull<u8>, I::Owner> {
        let c = &mut self.control;
        let base = I::base(&owner);
        let address = base.addr().get();
        let bytes = I::bytes(&owner, size);
        let Some(retained) = c.retained.checked_add(bytes) else {
            return Err(owner);
        };
        if !address.is_multiple_of(size) || bytes < size {
            return Err(owner);
        }
        let mut tables = self.storage.tables();
        let Some(i) = I::insert(
            &mut c.index,
            &mut tables.radix,
            address >> size.trailing_zeros(),
        ) else {
            return Err(owner);
        };
        // The window computes only a numeric position; the Patricia index
        // has already assigned a vacant in-range descriptor on success.
        if !tables.pages.get(i).is_some_and(Option::is_none) {
            I::remove(
                &mut c.index,
                &mut tables.radix,
                address >> size.trailing_zeros(),
            );
            return Err(owner);
        }
        // SAFETY: The source's fresh lease covers the entire checked page.
        // Initializing a known empty page also claims its first slot; no
        // fallible lookup or user callback can follow registration (C1–C4).
        let pointer = unsafe { page.start(base, &mut c.work) };
        tables.pages[i] = Some(owner);
        c.queues.push(
            &mut tables.links,
            if page.slots() == 1 { FULL } else { PARTIAL },
            i,
        );
        c.count += 1;
        c.live += 1;
        #[cfg(feature = "diagnostic-events")]
        {
            c.requests = c.requests.and_then(|n| n.checked_add(_bytes));
        }
        c.retained = retained;
        Ok(pointer)
    }

    fn live_slot(
        &mut self,
        address: usize,
        options: SlabOptions,
        page: &PageLayout,
    ) -> Option<NonNull<u8>> {
        let size = options.slab_size;
        let key = address >> size.trailing_zeros();
        let tables = self.storage.tables();
        let (index, _) = I::lookup(&self.control.index, &tables.radix, key);
        let owner = tables.pages.get(index?)?.as_ref()?;
        let base = I::base(owner);
        let start = base.addr().get();
        let offset = address.checked_sub(start)?;
        let slot = page.slot(offset)?;
        if self.control.live == 0
            || start != address & !(size - 1)
            || I::bytes(owner, size) < size
            || offset.checked_add(options.slot_size)? > size
        {
            return None;
        }
        // SAFETY: Only a published owner with the checked page geometry
        // reaches this point. Its metadata is stable under the state borrow.
        if !unsafe { page.occupied(base, slot) } {
            return None;
        }
        // SAFETY: Derive from this page (not the possibly narrower old
        // pointer) inside the checked slot. C5 supplies the exact owner.
        Some(unsafe { base.add(offset) })
    }

    #[inline]
    fn release(&mut self, address: usize, size: usize, page: &PageLayout, _bytes: usize) {
        let c = &mut self.control;
        let mut tables = self.storage.tables();
        // Integer arithmetic selects a descriptor, never a dereferenceable
        // pointer. Window holes need not even be mapped.
        let key = address >> size.trailing_zeros();
        let (slot, _steps) = I::lookup(&c.index, &tables.radix, key);
        #[cfg(feature = "diagnostics")]
        {
            c.work.probes = c.work.probes.saturating_add(1 + _steps as usize);
        }
        let Some(i) = slot else { return };
        let Some(owner) = tables.pages.get(i).and_then(Option::as_ref) else {
            return;
        };
        let base = I::base(owner);
        let start = base.addr().get();
        if start != address & !(size - 1) {
            return;
        }
        let Some(slot) = page.slot(address - start) else {
            return;
        };
        // SAFETY: A matching owner supplies the original base. The validated
        // offset and C5 identify a live slot with no further accesses (C6,C11).
        let Some(live) = (unsafe { page.release(base, slot, &mut c.work) }) else {
            return;
        };
        c.live -= 1;
        #[cfg(feature = "diagnostic-events")]
        {
            c.requests = c.requests.and_then(|n| n.checked_sub(_bytes));
        }
        if live == 0 {
            c.queues.push(&mut tables.links, EMPTY, i);
        } else if live + 1 == page.slots() {
            c.queues.push(&mut tables.links, PARTIAL, i);
        }
    }

    fn take_empty(&mut self, size: usize) -> Result<Option<I::Owner>, AllocError> {
        let c = &mut self.control;
        let Some(i) = c.queues.front(EMPTY) else {
            return Ok(None);
        };
        let mut tables = self.storage.tables();
        let owner = tables.pages[i]
            .as_ref()
            .ok_or(AllocError::corrupt_state())?;
        let base = I::base(owner);
        // SAFETY: An initialized header precedes the bitmap of every registered page.
        if unsafe { base.cast::<usize>().read() } != 0 {
            return Err(AllocError::corrupt_state());
        }
        if I::remove(
            &mut c.index,
            &mut tables.radix,
            base.addr().get() >> size.trailing_zeros(),
        ) != Some(i)
        {
            return Err(AllocError::corrupt_state());
        }
        c.queues.detach(&mut tables.links, i);
        c.count -= 1;
        c.retained -= I::bytes(owner, size);
        #[cfg(feature = "diagnostics")]
        {
            c.work.returned = c.work.returned.saturating_add(1);
        }
        Ok(tables.pages[i].take())
    }
}

impl<A> Engine<A, Indexed, Inline<16>>
where
    Indexed: Supply<A>,
{
    /// Sixteen inline descriptors with a compressed page index.
    pub fn try_new_in(upstream: A, options: SlabOptions) -> Result<Self, SlabInitError<A>> {
        Self::try_indexed_in(upstream, options, Inline::new())
    }
}

impl<A, M: Factory<Indexed> + Local> Engine<A, Indexed, M>
where
    Indexed: Supply<A>,
{
    /// Uses a bounded Patricia index with inline or exclusively borrowed columns.
    pub fn try_indexed_in(
        upstream: A,
        options: SlabOptions,
        policy: M,
    ) -> Result<Self, SlabInitError<A, M>> {
        Self::bind(upstream, options, policy, None)
    }
}

impl<A, M: Factory<Indexed> + Separate> Engine<A, Indexed, M>
where
    Indexed: Supply<A>,
{
    /// Acquires the directory once, not when pages grow or shrink.
    ///
    /// # Safety
    /// The metadata allocator must supply storage disjoint from all data
    /// pages throughout their lifetimes. Neither domain may invalidate the
    /// other, including through aliases or destruction. Allocation and
    /// release must not recurse into this engine or the same non-reentrant lock.
    pub unsafe fn try_indexed_allocated_in(
        upstream: A,
        options: SlabOptions,
        policy: M,
    ) -> Result<Self, SlabInitError<A, M>> {
        Self::bind(upstream, options, policy, None)
    }
}

#[cfg(feature = "window")]
impl<S, M: Factory<Window> + Local> Engine<S, Window, M>
where
    Window: Supply<S>,
{
    /// Uses a window of possible page bases. `start` is an aligned numeric
    /// bound, not necessarily mapped. Out-of-window leases are returned intact.
    pub fn try_in_window(
        source: S,
        start: usize,
        options: SlabOptions,
        policy: M,
    ) -> Result<Self, SlabInitError<S, M>> {
        Self::bind(source, options, policy, Some(start))
    }
}

#[cfg(feature = "window")]
impl<S, M: Factory<Window> + Separate> Engine<S, Window, M>
where
    Window: Supply<S>,
{
    /// Binds one independent directory block for all positions, including holes.
    ///
    /// # Safety
    /// The complete leases (including tails) and metadata block must remain
    /// disjoint for their entire lifetimes. Neither domain may invalidate the
    /// other, even during destruction, recurse into this allocator, or take
    /// a non-reentrant lock already held on this path.
    pub unsafe fn try_window_allocated_in(
        source: S,
        start: usize,
        options: SlabOptions,
        policy: M,
    ) -> Result<Self, SlabInitError<S, M>> {
        Self::bind(source, options, policy, Some(start))
    }
}

impl<A, I: Supply<A>, const N: usize> Engine<A, I, Inline<N>> {
    /// Layout of the complete inline state, excluding options and upstream.
    pub const fn metadata_layout() -> Layout {
        Layout::new::<State<I, <Inline<N> as Factory<I>>::Bound>>()
    }
}

impl<A, I: Supply<A>, M: Factory<I>> Engine<A, I, M> {
    fn bind(
        upstream: A,
        options: SlabOptions,
        policy: M,
        start: Option<usize>,
    ) -> Result<Self, SlabInitError<A, M>> {
        let limit = policy.limit();
        let plan = match Plan::<I>::checked(options, limit, start) {
            Ok(plan) => plan,
            Err(failure) => {
                return Err(SlabInitError {
                    upstream,
                    policy,
                    failure,
                });
            }
        };
        let page = plan.page_layout();
        let request = plan.request();
        let first_key = start.unwrap_or(0) / options.slab_size;
        let storage = match policy.bind(plan) {
            Ok(storage) => storage,
            Err((policy, failure)) => {
                return Err(SlabInitError {
                    upstream,
                    policy,
                    failure,
                });
            }
        };
        Ok(Self {
            upstream: RefCell::new(Some(upstream)),
            state: RefCell::new(State::new(storage, limit, first_key)),
            page,
            options,
            request,
        })
    }

    fn supports(&self, request: AllocRequest) -> bool {
        request.layout().size() <= self.options.slot_size
            && request.layout().align() <= self.options.slot_align
    }

    #[inline(never)]
    fn return_block(&self, pointer: NonNull<u8>, request: AllocRequest) {
        if self.supports(request) {
            self.state.borrow_mut().release(
                pointer.addr().get(),
                self.options.slab_size,
                &self.page,
                request.layout().size(),
            );
        }
    }

    fn renew(
        &self,
        address: usize,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<NonNull<u8>, AllocError> {
        #[cfg(not(feature = "diagnostic-events"))]
        let _ = (old, new);
        // Match allocation's reentry gate without calling the provider.
        let upstream = self
            .upstream
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        if upstream.is_none() {
            return Err(AllocError::corrupt_state());
        }
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        let slot = state
            .live_slot(address, self.options, &self.page)
            .ok_or(AllocError::corrupt_state())?;
        // No occupancy transition or data movement. Diagnostic loss stays
        // sticky and never causes a validated owner transfer to fail.
        #[cfg(feature = "diagnostic-events")]
        {
            let c = &mut state.control;
            c.requests = c
                .requests
                .and_then(|n| n.checked_sub(old.layout().size()))
                .and_then(|n| n.checked_add(new.layout().size()));
        }
        Ok(slot)
    }

    fn stationary_slot(
        &self,
        address: usize,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<bool, AllocError> {
        if !self.supports(old) {
            return Err(AllocError::corrupt_state());
        }
        if !self.supports(new)
            || !address.is_multiple_of(new.layout().align())
            || ranges
                .iter()
                .any(|r| r.len != 0 && r.source_offset != r.destination_offset)
        {
            return Ok(false);
        }
        Ok(true)
    }

    #[inline(never)]
    fn occupy_slot(&self, bytes: usize) -> Result<NonNull<u8>, AllocError> {
        self.occupy_with(bytes, |p| p)
    }

    #[inline(always)]
    fn occupy_with<T>(
        &self,
        bytes: usize,
        issue: impl FnOnce(NonNull<u8>) -> T,
    ) -> Result<T, AllocError> {
        // A new request is busy during an upstream callback, even if the
        // callback has freed a slot. Resident occupancy itself has no callbacks.
        let gate = self
            .upstream
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        if gate.is_none() {
            return Err(AllocError::corrupt_state());
        }
        let mut state = self.state.borrow_mut();
        if let Some(i) = state.available() {
            drop(gate);
            return state
                .occupy(i, &self.page, bytes)
                .map(issue)
                .ok_or(AllocError::corrupt_state());
        }
        if state.control.count == state.control.limit {
            return Err(AllocError::metadata_exhausted());
        }
        drop(state);
        self.grow_with(gate, bytes, issue)
    }

    #[cold]
    fn grow_with<T>(
        &self,
        mut gate: RefMut<'_, Option<A>>,
        bytes: usize,
        issue: impl FnOnce(NonNull<u8>) -> T,
    ) -> Result<T, AllocError> {
        let upstream = gate.as_mut().ok_or(AllocError::corrupt_state())?;
        self.acquire_page(upstream, bytes).map(issue)
    }

    #[cold]
    fn acquire_page(&self, upstream: &mut A, bytes: usize) -> Result<NonNull<u8>, AllocError> {
        // Upstream code may release an existing slot via a shared alias.
        // Do not borrow the state, or a view into any column, across callbacks.
        let owner = I::acquire(upstream, self.request, self.page.data_offset())?;
        let mut state = self.state.borrow_mut();
        #[cfg(feature = "diagnostics")]
        {
            let work = &mut state.control.work;
            work.acquired = work.acquired.saturating_add(1);
        }
        let (owner, reuse) = if state.available().is_some() {
            (owner, true)
        } else {
            match state.publish(owner, &self.page, self.options.slab_size, bytes) {
                Ok(pointer) => return Ok(pointer),
                Err(owner) => (owner, false),
            }
        };
        #[cfg(feature = "diagnostics")]
        {
            let work = &mut state.control.work;
            work.returned = work.returned.saturating_add(1);
        }
        drop(state);
        // SAFETY: No page owner was published and no slot escaped. The
        // original provider, pointer/lease and request are still paired (C5).
        unsafe { I::release(upstream, owner, self.request, self.page.data_offset()) };
        if !reuse {
            return Err(AllocError::unsupported_layout());
        }
        let mut state = self.state.borrow_mut();
        let i = state.available().ok_or(AllocError::corrupt_state())?;
        state
            .occupy(i, &self.page, bytes)
            .ok_or(AllocError::corrupt_state())
    }

    /// Exact handle, directory and data lease accounting for the chosen mode.
    pub fn metadata_usage(&self) -> MetadataUsage {
        let state = self.state.borrow();
        let c = &state.control;
        let reserved = state.storage.reserved();
        MetadataUsage {
            kind: M::KIND,
            directory: state.storage.layout(),
            reserved_bytes: reserved,
            external_bytes: if M::KIND == StorageKind::Inline {
                0
            } else {
                reserved
            },
            control_bytes: size_of::<Control<I>>(),
            handle_bytes: size_of::<Self>(),
            limit: c.limit,
            pages: c.count,
            retained_bytes: c.retained,
            page: self.page,
        }
    }

    /// Complete slots per page after summary and alignment overhead.
    pub const fn slot_capacity_per_page(&self) -> usize {
        self.page.slots()
    }

    /// Number of currently retained data pages.
    pub fn page_count(&self) -> usize {
        self.state.borrow().control.count
    }

    /// Cumulative release-directory probes and slot search word reads.
    /// The first allocation on a new page directly claims slot zero.
    #[cfg(feature = "diagnostics")]
    pub fn work(&self) -> (usize, usize) {
        let w = self.diagnostics();
        (w.probes, w.leaf_reads.saturating_add(w.summary_reads))
    }

    /// Detailed counters separating search, propagation and initialization.
    #[cfg(feature = "diagnostics")]
    pub fn diagnostics(&self) -> Work {
        self.state.borrow().control.work
    }

    /// Consumes an idle engine, returning its upstream and unbound policy.
    /// Live slots prevent all trimming. Trimming alone keeps the table bound.
    pub fn try_into_parts(mut self) -> CloseOutcome<(A, M), Self> {
        if self.state.get_mut().control.live != 0 {
            return CloseOutcome::Busy(self);
        }
        let progress = match self.try_trim(usize::MAX) {
            Ok(report) => report,
            Err(error) => return CloseOutcome::Failed(self, error),
        };
        let state = self.state.get_mut();
        if state.control.count != 0 || state.storage.tables().pages.iter().any(Option::is_some) {
            return CloseOutcome::Failed(
                self,
                TrimError::new(progress, AllocError::corrupt_state()),
            );
        }
        let policy = state.storage.recover();
        let upstream = self.upstream.get_mut().take().expect("bound source");
        CloseOutcome::Released((upstream, policy))
    }
}

impl<A, I: Supply<A>, M: Factory<I>> Drop for Engine<A, I, M> {
    fn drop(&mut self) {
        if self.upstream.get_mut().is_some() {
            let _ = self.try_trim(usize::MAX);
        }
    }
}

// SAFETY: Modes and binding policies are closed. A table's raw pointers
// represent only stable upstream and policy-owned blocks. Inline links
// are indices, not self-pointers. Both issuing owners must be transferable.
unsafe impl<A: Send, I: Supply<A>, M: Factory<I> + Send> Send for Engine<A, I, M> {}

// SAFETY: Mode and policy constructors establish exclusive pages and a
// disjoint directory. The layout and occupied bits preserve C1–C4,C7,C11.
unsafe impl<A, I: Supply<A>, M: Factory<I>> Allocate for Engine<A, I, M> {
    #[inline(always)]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if !self.supports(request) {
            return Err(AllocError::unsupported_layout());
        }
        let bytes = request.layout().size();
        let pointer = self.occupy_slot(bytes)?;
        let ceiling = goal.ceiling();
        let granted = if ceiling == bytes {
            bytes
        } else {
            ceiling.min(self.options.slot_size)
        };
        // SAFETY: The occupied slot excludes its stride padding, header and neighbors.
        Ok(unsafe { LiveBlock::issue(pointer, goal, granted) })
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        if !self.supports(request) {
            return Err(AllocError::unsupported_layout());
        }
        let bytes = request.layout().size();
        let granted = ceiling.map_or(bytes, |limit| limit.get().min(self.options.slot_size));
        // SAFETY: The caller guarantees an empty slot and validated ceiling.
        // Layout validation and the class guarantee the planned prefix fits.
        let pending = unsafe { slot.prepare(request, granted) };
        // SAFETY: This fresh occupied slot excludes page metadata and neighbors.
        self.occupy_with(bytes, |pointer| unsafe { pending.publish(pointer) })
    }
}

// SAFETY: The original descriptor, not the client's address, supplies the
// page pointer. C5 selects an occupied slot; release never calls upstream.
unsafe impl<A, I: Supply<A>, M: Factory<I>> Release for Engine<A, I, M> {
    #[inline(always)]
    unsafe fn release(&self, current: LiveBlock) {
        self.return_block(current.pointer(), current.request());
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: The caller transfers this domain's sole live owner. Retirement
        // uses the original request and calls the same non-unwinding release.
        unsafe { slot.retire_with(|pointer, request| self.return_block(pointer, request)) };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        let address = current.pointer().addr().get();
        let old = current.request();
        let new = goal.request();
        if !self.stationary_slot(address, old, new, ranges)? {
            // SAFETY: No mutation yet. Transfer the same record and mapping.
            return unsafe { replace_via_copy(self, current, goal, ranges) };
        };
        validate_resize_ranges(current, goal, ranges)?;
        let pointer = self.renew(address, old, new)?;
        // SAFETY: Every preserved byte remains stationary, and renewal
        // derived this fresh base from the full backing allocation.
        *current =
            unsafe { LiveBlock::issue(pointer, goal, goal.ceiling().min(self.options.slot_size)) };
        Ok(())
    }
}

// SAFETY: Unlink only confirmed empty pages, preserving every live page
// and returning the exact complete owner just once (C5,C6,C9).
unsafe impl<A, I: Supply<A>, M: Factory<I>> Trim for Engine<A, I, M> {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        let mut report = TrimReport::default();
        while report.bytes_released() < target {
            let Some(owner) = self
                .state
                .get_mut()
                .take_empty(self.options.slab_size)
                .map_err(|e| TrimError::new(report, e))?
            else {
                break;
            };
            let bytes = I::bytes(&owner, self.options.slab_size);
            report = TrimReport::new(
                report.bytes_released() + bytes,
                report.blocks_released() + 1,
            );
            // SAFETY: take_empty detached this unique upstream owner before this call.
            unsafe {
                I::release(
                    self.upstream.get_mut().as_mut().expect("bound source"),
                    owner,
                    self.request,
                    self.page.data_offset(),
                )
            };
        }
        Ok(report)
    }
}

impl<A, I: Supply<A>, M: Factory<I>> Inspect for Engine<A, I, M> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        #[cfg(feature = "inspect-ext")]
        let state = self.state.try_borrow_mut();
        #[cfg(not(feature = "inspect-ext"))]
        let state = self.state.try_borrow();
        let Ok(state) = state else {
            let _node = output.push_node("allocx-slab::Slab", None, parent, MemoryStats::default());
            #[cfg(feature = "inspect-ext")]
            if let Some(node) = _node {
                use allocx_core::diagnostics::{Reading, Reason, Window};
                use diag::{EMPTY_PAGES, OCCUPANCY, PREFIX, REQUESTED, TAIL, VACANT, WASTE};
                for def in [&WASTE, &VACANT, &PREFIX, &TAIL, &REQUESTED] {
                    output.record(node, def, Reading::Unavailable(Reason::Busy), Window::Node);
                }
                for def in [&OCCUPANCY, &EMPTY_PAGES] {
                    if output.requested(def, true) {
                        output.record(node, def, Reading::Unavailable(Reason::Busy), Window::Node);
                    }
                }
            }
            return;
        };
        let c = &state.control;
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(c.live),
            retained_bytes: Some(c.retained),
            ..MemoryStatsParts::default()
        });
        let Some(node) = output.push_node("allocx-slab::Slab", None, parent, stats) else {
            return;
        };
        output.push_counter(node, "allocx-slab::pages", c.count, false);
        #[cfg(feature = "inspect-ext")]
        if output.diagnostic_report().is_some() {
            let mut state = state;
            state.export(output, node, &self.page, &self.options);
        }
    }
}

#[cfg(all(test, feature = "window"))]
#[test]
fn resize_checks_slot_evidence_before_commit_and_keeps_lost_diagnostics_unknown() {
    use allocx_buffer::BufferSource;
    use core::mem::MaybeUninit;

    #[repr(align(128))]
    struct Memory([MaybeUninit<u8>; 128]);
    let mut memory = Memory([MaybeUninit::uninit(); 128]);
    let base = memory.0.as_ptr().addr();
    let options = SlabOptions {
        slot_size: 25,
        slot_align: 8,
        slab_size: 128,
    };
    let mut slab = WindowSlab::try_in_window(
        BufferSource::new(&mut memory.0),
        base,
        options,
        Inline::<2>::new(),
    )
    .expect("page and hole");
    let old = AllocRequest::try_new(Layout::new::<[u8; 17]>()).expect("old request");
    let new = AllocRequest::try_new(Layout::new::<[u8; 24]>()).expect("new request");
    let mut owner = slab.try_allocate(old.exact()).expect("first slot");
    let a = owner.pointer().addr().get();
    let layout = &slab.page;
    let state = slab.state.get_mut();
    assert_eq!(state.live_slot(a, options, layout), Some(owner.pointer()));
    for bad in [base, a + 1, a + layout.stride(), base + 127, a + 128] {
        assert_eq!(state.live_slot(bad, options, layout), None);
    }
    let invalid = ResizeRange {
        source_offset: 17,
        destination_offset: 25,
        len: 0,
    };
    assert_eq!(
        validate_resize_ranges(&owner, new.exact(), &[invalid]),
        Err(AllocError::corrupt_state())
    );
    let busy = slab.state.borrow_mut();
    // SAFETY: This is the untouched owner. Failed reentry must not commit.
    assert_eq!(
        unsafe { slab.try_resize(&mut owner, new.exact(), &[]) },
        Err(AllocError::would_block())
    );
    #[cfg(feature = "diagnostic-events")]
    assert_eq!(busy.control.requests, Some(17));
    drop(busy);
    #[cfg(feature = "diagnostic-events")]
    {
        slab.state.get_mut().control.requests = Some(16);
    }
    // SAFETY: Only the diagnostic sum is inconsistent; the block and its
    // exact request are still valid and there are no initialized values.
    unsafe {
        slab.try_resize(&mut owner, new.exact(), &[])
            .expect("diagnostic underflow is not a resize failure");
        #[cfg(feature = "diagnostic-events")]
        assert_eq!(slab.state.get_mut().control.requests, None);
        slab.try_resize(&mut owner, old.exact(), &[])
            .expect("unavailable diagnostics stay unavailable");
        slab.release(owner);
    }
    #[cfg(feature = "diagnostic-events")]
    assert_eq!(slab.state.get_mut().control.requests, None);
}

#[cfg(all(test, feature = "window"))]
#[test]
fn close_detects_incomplete_retirement_and_preserves_progress() {
    use allocx_buffer::BufferSource;
    use core::mem::MaybeUninit;

    #[repr(align(128))]
    struct Page([MaybeUninit<u8>; 128]);
    let mut storage = Page([MaybeUninit::uninit(); 128]);
    let start = storage.0.as_ptr().addr();
    let mut slab = WindowSlab::try_in_window(
        BufferSource::new(&mut storage.0),
        start,
        SlabOptions {
            slot_size: 1,
            slot_align: 1,
            slab_size: 128,
        },
        Inline::<2>::new(),
    )
    .expect("one lease plus hole");
    let r = AllocRequest::try_new(Layout::new::<u8>()).expect("byte");
    let p = slab.try_allocate(r.exact()).expect("one occupied slot");
    // SAFETY: Return the sole live slot before injecting a private accounting error.
    unsafe { slab.release(p) };
    slab.state.get_mut().control.count += 1;
    let CloseOutcome::Failed(mut engine, error) = slab.try_into_parts() else {
        panic!("missing registered page")
    };
    assert_eq!(error.cause(), AllocError::corrupt_state());
    assert_eq!(error.completed(), TrimReport::new(128, 1));
    engine.state.get_mut().control.count -= 1;
    let CloseOutcome::Released((source, _)) = engine.try_into_parts() else {
        panic!("the consumed page must not be returned twice")
    };
    assert!(!source.is_leased());
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-slab";
        OCCUPANCY:"occupancy_pages",Bucket,Pages,Bin,Current;
        EMPTY_PAGES:"empty_pages",Gauge,Pages,Scalar,Current;
        WASTE:"live_internal_waste_bytes",Gauge,Bytes,Scalar,Current;
        VACANT:"vacant_slot_bytes",Gauge,Bytes,Scalar,Current;
        PREFIX:"page_prefix_bytes",Gauge,Bytes,Scalar,Current;
        TAIL:"page_tail_bytes",Gauge,Bytes,Scalar,Current;
        REQUESTED:"live_request_bytes",Gauge,Bytes,Scalar,Current;
    }
}

#[cfg(feature = "inspect-ext")]
/// Slab occupancy and fragmentation. The six occupancy bins represent empty,
/// (0,25%], (25%,50%], (50%,75%], (75%,100%), and full pages. Vacant slots are
/// not live-object waste. Without request accounting the live-slot waste
/// reading is bounded, not exact.
pub mod diag {
    pub use super::metric_defs::{EMPTY_PAGES, OCCUPANCY, PREFIX, REQUESTED, TAIL, VACANT, WASTE};
}
#[cfg(feature = "inspect-ext")]
impl<I: Mode, T: Store<I>> State<I, T> {
    fn export(
        &mut self,
        out: &mut InspectOutput<'_>,
        node: InspectNodeIndex,
        page: &PageLayout,
        opts: &SlabOptions,
    ) {
        use allocx_core::diagnostics::{
            Cost, Coverage,
            Reading::{self, Exact},
            Window::Node,
        };
        use core::array::from_fn;
        use diag::{EMPTY_PAGES, OCCUPANCY, PREFIX, REQUESTED, TAIL, VACANT, WASTE};

        #[cfg(not(feature = "diagnostic-events"))]
        use allocx_core::diagnostics::Reason;

        let c = &self.control;
        let pages = c.count;
        let live = c.live;
        let slots = page.slots();
        let stride = page.stride();
        let offset = page.data_offset();
        // PageLayout validates slot arithmetic; registered lengths fit retained bytes.
        out.record(node, &VACANT, Exact((pages * slots - live) * stride), Node);
        out.record(node, &PREFIX, Exact(pages * offset), Node);
        out.record(
            node,
            &TAIL,
            Exact(pages * (opts.slab_size - offset - slots * stride)),
            Node,
        );
        #[cfg(feature = "diagnostic-events")]
        let (waste, requested) = (
            Reading::checked(c.requests.and_then(|r| (live * stride).checked_sub(r))),
            Reading::checked(c.requests),
        );
        #[cfg(not(feature = "diagnostic-events"))]
        let (waste, requested) = (
            Reading::Bounds {
                low: live * (stride - opts.slot_size),
                high: live * (stride - 1),
            },
            Reading::Unavailable(Reason::Disabled),
        );
        out.record(node, &WASTE, waste, Node);
        out.record(node, &REQUESTED, requested, Node);
        if !out.requested(&OCCUPANCY, true) && !out.requested(&EMPTY_PAGES, true) {
            return;
        }
        let tables = self.storage.tables();
        let mut bins = None;
        for (def, n) in [(&OCCUPANCY, 6), (&EMPTY_PAGES, 1)] {
            let Some(batch) = out.prepare(
                node,
                def,
                n,
                Cost::Scan(if bins.is_some() {
                    0
                } else {
                    tables.pages.len()
                }),
            ) else {
                continue;
            };
            let data = bins.get_or_insert_with(|| {
                let mut a = [0usize; 6];
                for owner in tables.pages.iter().flatten() {
                    // SAFETY: The directory borrow pins published owners; each
                    // initialized prefix precedes and is disjoint from all slots.
                    let m = unsafe { I::base(owner).cast::<usize>().read() };
                    let j = if m == 0 {
                        0
                    } else if m == slots {
                        5
                    } else if m <= slots / 4 {
                        1
                    } else if m <= slots / 2 {
                        2
                    } else if m <= slots - slots.div_ceil(4) {
                        3
                    } else {
                        4
                    };
                    a[j] += 1;
                }
                a
            });
            if n == 1 {
                batch.scalar(Exact(data[0]), Node);
            } else {
                let records: [_; 6] = from_fn(|j| (Some(j), Exact(data[j])));
                batch.write(&records, Node, Coverage::Whole);
            }
        }
    }
}
