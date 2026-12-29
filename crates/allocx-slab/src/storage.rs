//! Immutable directory budget and the only conversion of external bytes
//! into typed columns. Modes add their own trailing storage, if any.
use core::{
    alloc::{Layout, LayoutError},
    marker::PhantomData,
    mem::{MaybeUninit, size_of},
    ptr::{NonNull, drop_in_place, slice_from_raw_parts_mut},
    slice::from_raw_parts_mut,
};

use allocx_core::{
    AllocError, AllocRequest, BudgetCharge, BudgetHold, BudgetPort, ExactBase, Metadata, Release,
};
use allocx_index::Links;

use crate::{
    bitmap::{PageLayout, SlabOptions},
    mode::{Indexed, Mode},
};

#[cfg(feature = "window")]
use crate::mode::Window;

/// Where the directory lives.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageKind {
    /// Columns are fields of the movable engine.
    Inline,
    /// Caller-owned, exclusively lent storage.
    Borrowed,
    /// One separate block obtained at construction.
    Allocated,
}

/// Stage at which construction failed. Data pages are acquired lazily.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitStage {
    /// Invalid slot class or page dimensions.
    Page,
    /// Zero capacity, unrepresentable slot numbers or live count.
    Capacity,
    /// Misaligned or overflowing address window.
    Window,
    /// Directory columns do not fit in one allocation.
    Layout,
    /// Borrowed storage is too short.
    Buffer,
    /// Start of a borrowed table is misaligned.
    Alignment,
    /// External directory allocation failed.
    Metadata,
}

/// Budget mismatch in bytes (or positions for capacity).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Budget {
    /// Required length or alignment, or the closest supported capacity.
    pub required: usize,
    /// Actual length, alignment or requested capacity.
    pub supplied: usize,
}

#[derive(Debug)]
pub struct Failure {
    pub(crate) stage: InitStage,
    pub(crate) error: AllocError,
    pub(crate) budget: Option<Budget>,
}

/// Checked directory and page costs for a given mode. No storage is acquired.
pub struct Plan<I: Mode> {
    page: PageLayout,
    request: AllocRequest,
    layout: Layout,
    n: usize,
    next: usize,
    prev: usize,
    class: usize,
    radix: I::Offsets,
}

/// Budget for a general allocator-backed directory.
pub type IndexedPlan = Plan<Indexed>;
/// Budget for a window of possible page base positions.
#[cfg(feature = "window")]
pub type WindowPlan = Plan<Window>;

/// A zero-sized selector. The engine itself stores the columns for N pages.
#[derive(Clone, Copy, Default, Debug)]
pub struct Inline<const N: usize>;

/// A unique, aligned table buffer. No leading padding is silently skipped.
///
/// ```compile_fail,E0515
/// use allocx_slab::Borrowed;
/// use core::mem::MaybeUninit;
/// fn dangling() -> Borrowed<'static> {
///     let mut data = [MaybeUninit::uninit(); 1024];
///     Borrowed::new(16, &mut data)
/// }
/// ```
///
/// ```compile_fail,E0506
/// use allocx_core::Release;
/// use allocx_slab::{Borrowed, Slab, SlabOptions};
/// use core::mem::MaybeUninit;
/// fn alias<A: Release>(a: A, opt: SlabOptions, buf: &mut [MaybeUninit<u8>]) {
///     let slab = Slab::try_indexed_in(a, opt, Borrowed::new(1, buf)).expect("bind");
///     buf[0] = MaybeUninit::new(0);
///     drop(slab);
/// }
/// ```
pub struct Borrowed<'m> {
    limit: usize,
    base: NonNull<MaybeUninit<u8>>,
    len: usize,
    borrow: PhantomData<&'m mut [MaybeUninit<u8>]>,
}

/// One explicit table allocator. Only the unsafe paired-domain constructors
/// accept this policy: the two domains must remain disjoint.
///
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_slab::{Allocated, Slab, SlabOptions};
/// fn bad<A: Release, R: Release>(a: A, opt: SlabOptions, r: R) {
///     let _ = Slab::try_indexed_in(a, opt, Allocated::new(1, r));
/// }
/// ```
pub struct Allocated<R: Release> {
    limit: usize,
    allocator: R,
}

pub struct Tables<'a, I: Mode> {
    pub(crate) pages: &'a mut [Option<I::Owner>],
    pub(crate) links: Links<'a>,
    pub(crate) radix: I::View<'a>,
}

pub trait Store<I: Mode> {
    type Input;

    fn tables(&mut self) -> Tables<'_, I>;

    fn layout(&self) -> Layout;

    fn reserved(&self) -> usize;

    fn recover(&mut self) -> Self::Input;
}

pub trait Factory<I: Mode>: Sized {
    type Bound: Store<I, Input = Self>;

    const KIND: StorageKind;

    fn limit(&self) -> usize;

    fn bind(self, plan: Plan<I>) -> Result<Self::Bound, (Self, Failure)>;
}

// Not re-exported. In particular, Allocated cannot satisfy this bound.
pub trait Local {}

#[repr(C)]
pub struct Fixed<I: Mode, const N: usize> {
    pages: [Option<I::Owner>; N],
    next: [u32; N],
    prev: [u32; N],
    class: [u8; N],
    radix: I::Fixed<N>,
}

/// # Safety
/// Stable exclusive bytes of the requested layout, valid until the matching
/// release, including across moves. Acquisition failure transfers no block.
pub unsafe trait Region {
    type Base;

    fn pointer(owner: &Self::Base) -> NonNull<u8>;

    fn capacity(&self) -> usize;

    const KIND: StorageKind;

    fn validate(&self, _: AllocRequest) -> Result<(), Failure> {
        Ok(())
    }

    fn acquire(&mut self, request: AllocRequest) -> Result<Self::Base, Failure>;

    unsafe fn release(&mut self, base: Self::Base, request: AllocRequest);

    fn reserved(&self, request: AllocRequest) -> usize;
}

pub struct External<I: Mode, R: Region> {
    region: Option<(R, R::Base)>,
    request: AllocRequest,
    n: usize,
    next: usize,
    prev: usize,
    class: usize,
    radix: I::Offsets,
}

/// Directory policy charging its actual table capacity, not just the
/// minimum layout. The embedded metadata in each data page is metered
/// separately by [`crate::BudgetedPages`].
pub struct BudgetedDirectory<M, P> {
    input: M,
    port: P,
}

pub struct Metered<I: Mode, T: Store<I>, P: BudgetPort<Metadata>> {
    table: T,
    port: Option<P>,
    mode: PhantomData<fn() -> I>,
}

// This marker never implements Local. The paired-domain constructor
// remains unsafe when an allocated directory is wrapped in a budget.
pub trait Separate {}

trait TableCost<I: Mode>: Factory<I> {
    fn binding_bytes(&self, plan: &Plan<I>) -> Result<usize, Failure>;
}

fn failure(stage: InitStage) -> Failure {
    Failure {
        error: AllocError::unsupported_layout(),
        stage,
        budget: None,
    }
}

fn mismatch(stage: InitStage, required: usize, supplied: usize) -> Failure {
    Failure {
        stage,
        error: if stage == InitStage::Buffer || supplied == 0 {
            AllocError::metadata_exhausted()
        } else {
            AllocError::unsupported_layout()
        },
        budget: Some(Budget { required, supplied }),
    }
}

impl Plan<Indexed> {
    /// Computes costs for up to `limit` simultaneously registered pages.
    pub fn try_new(options: SlabOptions, limit: usize) -> Result<Self, AllocError> {
        Self::checked(options, limit, None).map_err(|f| f.error)
    }
}

#[cfg(feature = "window")]
impl Plan<Window> {
    /// Computes costs for all positions in the possibly sparse window.
    pub fn try_new(
        start: usize,
        options: SlabOptions,
        positions: usize,
    ) -> Result<Self, AllocError> {
        Self::checked(options, positions, Some(start)).map_err(|f| f.error)
    }
}

impl<I: Mode> Plan<I> {
    pub(crate) fn checked(
        options: SlabOptions,
        n: usize,
        start: Option<usize>,
    ) -> Result<Self, Failure> {
        let page = PageLayout::try_new(options).map_err(|_| failure(InitStage::Page))?;
        let layout = Layout::from_size_align(options.slab_size, options.slab_size)
            .map_err(|_| failure(InitStage::Page))?;
        let request = AllocRequest::try_new(layout).map_err(|_| failure(InitStage::Page))?;
        let maximum = I::LIMIT.min(usize::MAX / page.slots());
        if n == 0 || n > maximum {
            return Err(mismatch(
                InitStage::Capacity,
                if n == 0 { 1 } else { maximum },
                n,
            ));
        }
        if let Some(start) = start {
            let size = options.slab_size;
            if !start.is_multiple_of(size)
                || n.checked_mul(size)
                    .and_then(|len| start.checked_add(len))
                    .is_none()
            {
                return Err(failure(InitStage::Window));
            }
        }
        Self::columns(n, page, request).map_err(|_| failure(InitStage::Layout))
    }

    fn columns(n: usize, page: PageLayout, request: AllocRequest) -> Result<Self, LayoutError> {
        let layout = Layout::array::<Option<I::Owner>>(n)?;
        let (layout, next) = layout.extend(Layout::array::<u32>(n)?)?;
        let (layout, prev) = layout.extend(Layout::array::<u32>(n)?)?;
        let (layout, class) = layout.extend(Layout::array::<u8>(n)?)?;
        let (layout, radix) = I::append(layout, n)?;
        Ok(Self {
            page,
            request,
            layout: layout.pad_to_align(),
            n,
            next,
            prev,
            class,
            radix,
        })
    }

    /// Minimum aligned directory region, including final padding. Excludes
    /// control, upstream, handle and the in-page bitmap.
    pub const fn directory_layout(&self) -> Layout {
        self.layout
    }

    /// Maximum simultaneous pages or addressable window positions.
    pub const fn limit(&self) -> usize {
        self.n
    }

    /// Geometry of each separately acquired page.
    pub const fn page_layout(&self) -> PageLayout {
        self.page
    }

    pub(crate) const fn request(&self) -> AllocRequest {
        self.request
    }
}

impl<const N: usize> Inline<N> {
    /// Selects movable inline storage with an explicit position count.
    pub const fn new() -> Self {
        Self
    }
}

impl<const N: usize> Local for Inline<N> {}

impl<I: Mode, const N: usize> Factory<I> for Inline<N> {
    type Bound = Fixed<I, N>;

    const KIND: StorageKind = StorageKind::Inline;

    fn limit(&self) -> usize {
        N
    }

    fn bind(self, plan: Plan<I>) -> Result<Self::Bound, (Self, Failure)> {
        debug_assert_eq!(size_of::<Self::Bound>(), plan.layout.size());
        Ok(Fixed {
            pages: [const { None }; N],
            next: [0; N],
            prev: [0; N],
            class: [0; N],
            radix: I::fixed(),
        })
    }
}

impl<I: Mode, const N: usize> Store<I> for Fixed<I, N> {
    type Input = Inline<N>;

    #[inline]
    fn tables(&mut self) -> Tables<'_, I> {
        Tables {
            pages: &mut self.pages,
            links: Links {
                next: &mut self.next,
                prev: &mut self.prev,
                class: &mut self.class,
            },
            radix: I::inline(&mut self.radix),
        }
    }

    fn layout(&self) -> Layout {
        Layout::new::<Self>()
    }

    fn reserved(&self) -> usize {
        size_of::<Self>()
    }

    fn recover(&mut self) -> Self::Input {
        Inline
    }
}

impl<'m> Borrowed<'m> {
    /// Selects an explicit page budget, independent of unused trailing bytes.
    pub fn new(limit: usize, bytes: &'m mut [MaybeUninit<u8>]) -> Self {
        Self {
            limit,
            base: NonNull::from(&mut *bytes).cast(),
            len: bytes.len(),
            borrow: PhantomData,
        }
    }

    /// Returns the original complete slice. The initialized prefix is unspecified.
    pub fn into_buffer(self) -> &'m mut [MaybeUninit<u8>] {
        // SAFETY: The unique, non-cloneable token owns the original exclusive
        // borrow. A recovered token has no views into the table (C7,C11).
        unsafe { from_raw_parts_mut(self.base.as_ptr(), self.len) }
    }
}

// SAFETY: The stable exclusive borrow moves with the policy; no other aliases.
unsafe impl Send for Borrowed<'_> {}

impl Local for Borrowed<'_> {}

// SAFETY: Borrowed carries the unique borrow. Binding checks the exact
// length and alignment without adjusting the original pointer (C1,C7).
unsafe impl Region for Borrowed<'_> {
    type Base = NonNull<u8>;

    fn pointer(owner: &Self::Base) -> NonNull<u8> {
        *owner
    }

    const KIND: StorageKind = StorageKind::Borrowed;

    fn capacity(&self) -> usize {
        self.limit
    }

    fn validate(&self, request: AllocRequest) -> Result<(), Failure> {
        let layout = request.layout();
        if self.len < layout.size() {
            return Err(mismatch(InitStage::Buffer, layout.size(), self.len));
        }
        let address = self.base.addr().get();
        if !address.is_multiple_of(layout.align()) {
            return Err(mismatch(
                InitStage::Alignment,
                layout.align(),
                1usize << address.trailing_zeros(),
            ));
        }
        Ok(())
    }

    fn acquire(&mut self, request: AllocRequest) -> Result<Self::Base, Failure> {
        self.validate(request)?;
        Ok(self.base.cast())
    }

    unsafe fn release(&mut self, _: Self::Base, _: AllocRequest) {}

    fn reserved(&self, _: AllocRequest) -> usize {
        self.len
    }
}

impl<R: Release> Allocated<R> {
    /// Selects a separate, explicit Release domain for the directory.
    pub const fn new(limit: usize, allocator: R) -> Self {
        Self { limit, allocator }
    }

    /// Recovers the allocator with no outstanding directory allocation.
    pub fn into_allocator(self) -> R {
        self.allocator
    }
}

// SAFETY: The policy preserves the allocating endpoint and request. The
// constructor separately requires independence from the data domain.
unsafe impl<A: Release> Region for Allocated<A> {
    type Base = ExactBase;

    fn pointer(owner: &Self::Base) -> NonNull<u8> {
        owner.pointer()
    }

    const KIND: StorageKind = StorageKind::Allocated;

    fn capacity(&self) -> usize {
        self.limit
    }

    fn acquire(&mut self, request: AllocRequest) -> Result<Self::Base, Failure> {
        self.allocator
            .try_allocate(request.exact())
            .map(|block| {
                block
                    .try_into_exact()
                    .expect("exact directory")
                    .into_parts()
                    .0
            })
            .map_err(|error| Failure {
                stage: InitStage::Metadata,
                error,
                budget: None,
            })
    }

    unsafe fn release(&mut self, base: Self::Base, request: AllocRequest) {
        // SAFETY: This is the original domain, exact request and block;
        // no directory accesses remain (C5,C6).
        unsafe { self.allocator.release(base.into_live(request)) };
    }

    fn reserved(&self, request: AllocRequest) -> usize {
        request.layout().size()
    }
}

impl<I: Mode, R: Region> Factory<I> for R {
    type Bound = External<I, R>;

    const KIND: StorageKind = R::KIND;

    fn limit(&self) -> usize {
        self.capacity()
    }

    fn bind(mut self, plan: Plan<I>) -> Result<Self::Bound, (Self, Failure)> {
        let request = AllocRequest::try_new(plan.layout).expect("nonempty checked directory");
        let owner = match self.acquire(request) {
            Ok(base) => base,
            Err(error) => return Err((self, error)),
        };
        let n = plan.n;
        let base = R::pointer(&owner);
        let table = External {
            region: Some((self, owner)),
            request,
            n,
            next: plan.next,
            prev: plan.prev,
            class: plan.class,
            radix: plan.radix,
        };
        // SAFETY: The checked plan has exactly these disjoint aligned columns.
        // Non-unwinding initializers write each Option as a typed None; all
        // remaining link bytes are integers, and I handles its own columns.
        // No typed slice is formed until initialization completes (C1,C7,C11).
        unsafe {
            for i in 0..n {
                base.cast::<Option<I::Owner>>().add(i).write(None);
            }
            base.add(plan.next).cast::<u32>().write_bytes(0, n);
            base.add(plan.prev).cast::<u32>().write_bytes(0, n);
            base.add(plan.class).write_bytes(0, n);
            I::prepare(base, plan.radix, n);
        }
        Ok(table)
    }
}

impl<I: Mode, R: Region> External<I, R> {
    fn detach(&mut self) -> Option<R> {
        let (mut region, owner) = self.region.take()?;
        let base = R::pointer(&owner);
        // SAFETY: This is the last action on the initialized table. Only
        // owners can require drop. Dropping a descriptor never asserts the
        // page has been returned. No view survives into the release (C5–C7).
        unsafe {
            let owners = slice_from_raw_parts_mut(base.cast::<Option<I::Owner>>().as_ptr(), self.n);
            drop_in_place(owners);
            region.release(owner, self.request);
        }
        Some(region)
    }
}

impl<I: Mode, R: Region> Store<I> for External<I, R> {
    type Input = R;

    #[inline]
    fn tables(&mut self) -> Tables<'_, I> {
        let pointer = R::pointer(&self.region.as_ref().expect("detached directory").1);
        let base = pointer.as_ptr();
        let n = self.n;
        // SAFETY: The checked plan used at bind supplied these exact offsets,
        // types and lengths. Only this borrow can lend columns, and they
        // cannot survive a callback or a move of the engine (C7,C11).
        unsafe {
            Tables {
                pages: from_raw_parts_mut(base.cast(), n),
                links: Links {
                    next: from_raw_parts_mut(base.add(self.next).cast(), n),
                    prev: from_raw_parts_mut(base.add(self.prev).cast(), n),
                    class: from_raw_parts_mut(base.add(self.class), n),
                },
                radix: I::view(pointer, self.radix, n),
            }
        }
    }

    fn layout(&self) -> Layout {
        *self.request.layout()
    }

    fn reserved(&self) -> usize {
        self.region
            .as_ref()
            .expect("bound directory")
            .0
            .reserved(self.request)
    }

    fn recover(&mut self) -> R {
        self.detach().expect("bound exactly once")
    }
}

impl<I: Mode, R: Region> Drop for External<I, R> {
    fn drop(&mut self) {
        let _ = self.detach();
    }
}

impl<A: Release> Separate for Allocated<A> {}

impl<M: Local, P> Local for BudgetedDirectory<M, P> {}

impl<M: Separate, P> Separate for BudgetedDirectory<M, P> {}

impl<I: Mode, const N: usize> TableCost<I> for Inline<N> {
    fn binding_bytes(&self, _: &Plan<I>) -> Result<usize, Failure> {
        Ok(size_of::<Fixed<I, N>>())
    }
}

impl<I: Mode, R: Region> TableCost<I> for R {
    fn binding_bytes(&self, plan: &Plan<I>) -> Result<usize, Failure> {
        let request = AllocRequest::try_new(plan.layout).expect("nonempty directory");
        self.validate(request)?;
        Ok(self.reserved(request))
    }
}

impl<M, P> BudgetedDirectory<M, P> {
    /// Associates a port without yet binding or allocating storage.
    pub const fn new(input: M, port: P) -> Self {
        Self { input, port }
    }

    /// Recovers the policy and port before binding or after complete unbinding.
    pub fn into_parts(self) -> (M, P) {
        (self.input, self.port)
    }
}

fn bind_metered<I: Mode, M: TableCost<I>, P: BudgetPort<Metadata>>(
    input: M,
    plan: Plan<I>,
    port: &P,
) -> Result<M::Bound, (M, Failure)> {
    let charge = match input.binding_bytes(&plan) {
        Ok(bytes) => BudgetCharge::metadata(bytes),
        Err(failure) => return Err((input, failure)),
    };
    let mut hold = match port.try_hold(charge) {
        Ok(hold) => hold,
        Err(error) => {
            return Err((
                input,
                Failure {
                    stage: InitStage::Metadata,
                    error: error.alloc_error(),
                    budget: None,
                },
            ));
        }
    };
    hold.mark_started();
    match input.bind(plan) {
        Ok(table) => {
            hold.commit(charge);
            Ok(table)
        }
        Err(error) => {
            hold.commit(BudgetCharge::zero());
            Err(error)
        }
    }
}

impl<I: Mode, M: TableCost<I>, P: BudgetPort<Metadata>> Factory<I> for BudgetedDirectory<M, P> {
    type Bound = Metered<I, M::Bound, P>;

    const KIND: StorageKind = M::KIND;

    fn limit(&self) -> usize {
        self.input.limit()
    }

    fn bind(self, plan: Plan<I>) -> Result<Self::Bound, (Self, Failure)> {
        let Self { input, port } = self;
        match bind_metered(input, plan, &port) {
            Ok(table) => Ok(Metered {
                table,
                port: Some(port),
                mode: PhantomData,
            }),
            Err((input, failure)) => Err((Self { input, port }, failure)),
        }
    }
}

impl<I: Mode, T: Store<I>, P: BudgetPort<Metadata>> Store<I> for Metered<I, T, P> {
    type Input = BudgetedDirectory<T::Input, P>;

    #[inline]
    fn tables(&mut self) -> Tables<'_, I> {
        self.table.tables()
    }

    fn layout(&self) -> Layout {
        self.table.layout()
    }

    fn reserved(&self) -> usize {
        self.table.reserved()
    }

    fn recover(&mut self) -> Self::Input {
        let bytes = self.table.reserved();
        let input = self.table.recover();
        let port = self.port.take().expect("bound directory");
        // SAFETY: Once unbound, even the separate allocator has accepted
        // its whole block. The binding's only port leaves the store here.
        unsafe { port.release(BudgetCharge::metadata(bytes)) };
        BudgetedDirectory::new(input, port)
    }
}

impl<I: Mode, T: Store<I>, P: BudgetPort<Metadata>> Drop for Metered<I, T, P> {
    fn drop(&mut self) {
        if self.port.is_some() {
            let _ = self.recover();
        }
    }
}
