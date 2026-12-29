//! Table owners. Only this module splits external byte storage into columns.
use core::{
    marker::PhantomData,
    mem::{MaybeUninit, size_of},
    ptr::{NonNull, drop_in_place, slice_from_raw_parts_mut},
    slice::from_raw_parts_mut,
};

use allocx_core::{
    AllocError, AllocRequest, BudgetCharge, BudgetHold, BudgetPort, ExactBase,
    Metadata as MetadataCut, Release,
};
use allocx_index::{Columns, Fork};
use allocx_source::Extent;

use crate::geometry::{Encoding, Geometry, Links, MetadataPlan, Native};

/// Where the directory, order heads and bitmaps live.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageKind {
    /// Included in the handle.
    Inline,
    /// Exclusively lent by the caller.
    Borrowed,
    /// One independent allocation.
    Allocated,
}

/// Stage of construction, distinguishing identical backend errors in two domains.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitStage {
    /// Invalid link width, node layout or table layout.
    Layout,
    /// Inline root count differs from the geometry.
    RootCount,
    /// Not enough bitmap bytes per slot.
    Bitmap,
    /// Not enough order heads.
    Heads,
    /// External buffer is too short.
    Buffer,
    /// External buffer does not start on the required boundary.
    Alignment,
    /// Independent metadata allocator failed.
    Metadata,
    /// First lease could not be obtained.
    Source,
    /// The first lease failed validation.
    Publication,
}

/// A size or count mismatch at the indicated construction stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Budget {
    /// Required count, length in bytes or alignment.
    pub required: usize,
    /// Configured count, supplied byte length or actual alignment.
    pub supplied: usize,
}

pub struct Failure {
    pub(crate) error: AllocError,
    pub(crate) stage: InitStage,
    pub(crate) budget: Option<Budget>,
}

fn mismatch(stage: InitStage, required: usize, supplied: usize) -> Failure {
    Failure {
        error: AllocError::metadata_exhausted(),
        stage,
        budget: Some(Budget { required, supplied }),
    }
}

/// No default byte budget. The table is part of the movable engine, but this
/// input is just a zero-sized token, including when recovered after a failure.
pub struct Inline<const N: usize, const MAP: usize, const ORDERS: usize, C: Links = Native>(
    PhantomData<fn() -> C>,
);

/// Exactly fits one 4 KiB root with a 16-byte minimum and native links.
pub type Inline4K = Inline<1, 64, 9>;
/// Exactly fits one 64 KiB root with a 16-byte minimum and native links.
pub type Inline64K = Inline<1, 1024, 13>;

/// Exclusive storage for one engine. No leading bytes are silently skipped.
pub struct Borrowed<'m, C: Links = Native> {
    pointer: NonNull<MaybeUninit<u8>>,
    len: usize,
    borrow: PhantomData<&'m mut [MaybeUninit<u8>]>,
    code: PhantomData<fn() -> C>,
}

/// An explicit allocator for one separate table block. Its routing must not
/// recurse into this engine or the same non-reentrant lock.
pub struct Allocated<A: Release, C: Links = Native> {
    allocator: A,
    code: PhantomData<fn() -> C>,
}

pub struct Tables<'a, C> {
    pub(crate) roots: &'a mut [Option<Extent>],
    pub(crate) live: &'a mut [usize],
    pub(crate) index: Columns<'a>,
    pub(crate) heads: &'a mut [C],
    pub(crate) stride: usize,
    pub(crate) maps: &'a mut [u8],
}

pub trait Store {
    type Code: Links;
    type Input;

    fn tables(&mut self) -> Tables<'_, Self::Code>;

    fn reserved(&self) -> usize;

    fn recover(&mut self) -> Self::Input;
}

pub trait Factory: Sized {
    type Code: Links;
    type Bound: Store<Input = Self, Code = Self::Code>;

    const KIND: StorageKind;

    fn bind(self, geometry: Geometry) -> Result<Self::Bound, (Self, Failure)>;
}

/// Sealed storage policy accepted by Buddy. All columns are reserved before
/// the first data lease. Growth does not consult the metadata allocator.
///
/// ```compile_fail,E0277
/// use allocx_buddy::Metadata;
/// struct Unchecked;
/// impl Metadata for Unchecked {}
/// ```
pub trait Metadata: Factory {}

#[repr(C)]
pub struct Fixed<const N: usize, const MAP: usize, const K: usize, C> {
    roots: [Option<Extent>; N],
    live: [usize; N],
    keys: [usize; N],
    forks: [Fork; N],
    leaves_free: [u32; N],
    forks_free: [u32; N],
    heads: [C; K],
    maps: [[u8; MAP]; N],
}

/// A directory policy bound to the table's actual reserved bytes. This
/// includes oversized inline tables and unused borrowed suffixes, but not
/// engine control fields, the source, or storage for the ledger itself.
/// Bind the source separately to meter data leases.
pub struct BudgetedDirectory<M, P> {
    input: M,
    port: P,
}

pub struct Metered<T: Store, P: BudgetPort<MetadataCut>> {
    table: T,
    port: Option<P>,
}

// Only the original uncharged policies have this capability. Stacking
// directory adapters would otherwise bill the same columns twice.
trait TableCost: Metadata {
    fn binding_bytes(&self, geometry: Geometry) -> Result<usize, Failure>;
}

impl<const N: usize, const MAP: usize, const K: usize, C: Links> Inline<N, MAP, K, C> {
    /// Select inline storage. Overprovisioned heads and map bytes remain charged.
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<const N: usize, const MAP: usize, const K: usize, C: Links> Default for Inline<N, MAP, K, C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize, const MAP: usize, const K: usize, C: Links> Metadata for Inline<N, MAP, K, C> {}

impl<const N: usize, const MAP: usize, const K: usize, C: Links> Factory for Inline<N, MAP, K, C> {
    type Code = C;
    type Bound = Fixed<N, MAP, K, C>;

    const KIND: StorageKind = StorageKind::Inline;

    fn bind(self, geometry: Geometry) -> Result<Self::Bound, (Self, Failure)> {
        if let Err(failure) = self.binding_bytes(geometry) {
            return Err((self, failure));
        }
        Ok(Fixed {
            roots: [const { None }; N],
            live: [0; N],
            keys: [0; N],
            forks: [Fork::default(); N],
            leaves_free: [0; N],
            forks_free: [0; N],
            heads: [C::NONE; K],
            maps: [[0; MAP]; N],
        })
    }
}

impl<const N: usize, const MAP: usize, const K: usize, C: Links> Store for Fixed<N, MAP, K, C> {
    type Code = C;
    type Input = Inline<N, MAP, K, C>;

    #[inline]
    fn tables(&mut self) -> Tables<'_, C> {
        Tables {
            roots: &mut self.roots,
            live: &mut self.live,
            index: Columns {
                keys: &mut self.keys,
                forks: &mut self.forks,
                leaves_free: &mut self.leaves_free,
                forks_free: &mut self.forks_free,
            },
            heads: &mut self.heads,
            stride: MAP,
            maps: self.maps.as_flattened_mut(),
        }
    }

    fn reserved(&self) -> usize {
        size_of::<Self>()
    }

    fn recover(&mut self) -> Self::Input {
        Inline::new()
    }
}

impl<'m, C: Links> Borrowed<'m, C> {
    /// Lends the complete slice. Use the plan's layout to select an aligned range.
    pub fn new(bytes: &'m mut [MaybeUninit<u8>]) -> Self {
        Self {
            pointer: NonNull::from(&mut *bytes).cast(),
            len: bytes.len(),
            borrow: PhantomData,
            code: PhantomData,
        }
    }

    /// Takes back the entire original slice, including unused trailing bytes.
    /// Contents of the table region are unspecified.
    pub fn into_buffer(self) -> &'m mut [MaybeUninit<u8>] {
        // SAFETY: This non-cloneable input owns the original exclusive borrow.
        // No table remains bound when the input is returned (C7,C11).
        unsafe { from_raw_parts_mut(self.pointer.as_ptr(), self.len) }
    }
}

// SAFETY: The unique borrow moves with the raw pointer; there are no aliases.
unsafe impl<C: Links> Send for Borrowed<'_, C> {}

impl<A: Release, C: Links> Allocated<A, C> {
    /// Supplies a separate upstream. A shared reference also works when it
    /// implements Release.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
            code: PhantomData,
        }
    }

    /// Returns the original metadata allocator, with no outstanding table.
    pub fn into_allocator(self) -> A {
        self.allocator
    }
}

/// # Safety
/// A successful acquisition supplies a stable, exclusive, aligned block of
/// the exact requested layout until release, even across owner moves. Send
/// must imply that this ownership may cross threads. Release cannot unwind.
pub unsafe trait Region {
    type Base;

    fn pointer(owner: &Self::Base) -> NonNull<u8>;

    type Code: Links;

    const KIND: StorageKind;

    fn validate(&self, _: AllocRequest) -> Result<(), Failure> {
        Ok(())
    }

    fn acquire(&mut self, request: AllocRequest) -> Result<Self::Base, Failure>;

    unsafe fn release(&mut self, pointer: Self::Base, request: AllocRequest);

    fn reserved(&self, request: AllocRequest) -> usize;
}

// SAFETY: The input owns the exclusive borrow, which remains stable for
// its entire lifetime. Acquisition checks length and alignment.
unsafe impl<C: Links> Region for Borrowed<'_, C> {
    type Base = NonNull<u8>;

    fn pointer(owner: &Self::Base) -> NonNull<u8> {
        *owner
    }

    type Code = C;

    const KIND: StorageKind = StorageKind::Borrowed;

    fn validate(&self, request: AllocRequest) -> Result<(), Failure> {
        let layout = request.layout();
        let align = layout.align();
        if self.len < layout.size() {
            return Err(mismatch(InitStage::Buffer, layout.size(), self.len));
        }
        let address = self.pointer.addr().get();
        if !address.is_multiple_of(align) {
            return Err(Failure {
                error: AllocError::unsupported_layout(),
                ..mismatch(
                    InitStage::Alignment,
                    align,
                    1usize << address.trailing_zeros(),
                )
            });
        }
        Ok(())
    }

    fn acquire(&mut self, request: AllocRequest) -> Result<Self::Base, Failure> {
        self.validate(request)?;
        Ok(self.pointer.cast())
    }

    unsafe fn release(&mut self, _: Self::Base, _: AllocRequest) {}

    fn reserved(&self, _: AllocRequest) -> usize {
        self.len
    }
}

// SAFETY: The explicit allocator guarantees stable ownership, including
// across domain moves. Its Send bound governs movement of the policy.
unsafe impl<A: Release, C: Links> Region for Allocated<A, C> {
    type Base = ExactBase;

    fn pointer(owner: &Self::Base) -> NonNull<u8> {
        owner.pointer()
    }

    type Code = C;

    const KIND: StorageKind = StorageKind::Allocated;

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

    unsafe fn release(&mut self, pointer: Self::Base, request: AllocRequest) {
        // SAFETY: The binding retains the original pointer, domain and exact
        // request. No references or initialized owners remain in it (C5,C6).
        unsafe { self.allocator.release(pointer.into_live(request)) };
    }

    fn reserved(&self, request: AllocRequest) -> usize {
        request.layout().size()
    }
}

pub struct External<R: Region> {
    region: Option<(R, R::Base)>,
    request: AllocRequest,
    plan: MetadataPlan,
}

impl<R: Region> Metadata for R {}

impl<R: Region> Factory for R {
    type Code = R::Code;
    type Bound = External<R>;

    const KIND: StorageKind = R::KIND;

    fn bind(mut self, geometry: Geometry) -> Result<Self::Bound, (Self, Failure)> {
        let plan = match geometry.metadata_plan::<R::Code>() {
            Ok(plan) => plan,
            Err(error) => {
                return Err((
                    self,
                    Failure {
                        stage: InitStage::Layout,
                        error,
                        budget: None,
                    },
                ));
            }
        };
        let request = AllocRequest::try_new(plan.layout).expect("nonempty root directory");
        let owner = match self.acquire(request) {
            Ok(base) => base,
            Err(error) => return Err((self, error)),
        };
        let base = R::pointer(&owner);
        let bound = External {
            region: Some((self, owner)),
            request,
            plan,
        };
        let p = plan.offsets;
        // SAFETY: Layout::extend checked alignment, lengths, non-overlap and
        // offsets of exactly these columns. The region exclusively supplies
        // the plan's whole layout. Only byte/integer columns are zero-filled;
        // all other values are written as their actual types before borrowing.
        // None of these closed initializers can allocate or unwind (C1,C7,C11).
        unsafe {
            for i in 0..plan.roots {
                base.cast::<Option<Extent>>().add(i).write(None);
                base.add(p.branches)
                    .cast::<Fork>()
                    .add(i)
                    .write(Fork::default());
            }
            base.add(p.live).write_bytes(0, p.branches - p.live);
            base.add(p.leaves_free)
                .write_bytes(0, p.heads - p.leaves_free);
            for i in 0..plan.orders {
                base.add(p.heads)
                    .cast::<R::Code>()
                    .add(i)
                    .write(R::Code::NONE);
            }
            base.add(p.maps)
                .write_bytes(0, plan.roots * plan.bitmap_bytes);
        }
        Ok(bound)
    }
}

impl<R: Region> External<R> {
    fn detach(&mut self) -> Option<R> {
        let (mut region, owner) = self.region.take()?;
        let base = R::pointer(&owner);
        // SAFETY: The only non-Copy column is the initialized lease column;
        // no later view can exist. Dropping a live descriptor does not claim
        // its lease was returned. All other columns are trivially droppable.
        unsafe {
            let roots =
                slice_from_raw_parts_mut(base.cast::<Option<Extent>>().as_ptr(), self.plan.roots);
            drop_in_place(roots);
            region.release(owner, self.request);
        }
        Some(region)
    }
}

impl<R: Region> Store for External<R> {
    type Code = R::Code;
    type Input = R;

    #[inline]
    fn tables(&mut self) -> Tables<'_, Self::Code> {
        let pointer = R::pointer(&self.region.as_ref().expect("detached table").1);
        let p = self.plan.offsets;
        let n = self.plan.roots;
        let stride = self.plan.bitmap_bytes;
        let base = pointer.as_ptr();
        // SAFETY: bind initialized every element. Each slice uses the same
        // type, extent and offset as the checked plan, with one exclusive
        // reborrow of the owner and no reference to the whole region (C7,C11).
        unsafe {
            Tables {
                roots: from_raw_parts_mut(base.cast(), n),
                live: from_raw_parts_mut(base.add(p.live).cast(), n),
                index: Columns {
                    keys: from_raw_parts_mut(base.add(p.keys).cast(), n),
                    forks: from_raw_parts_mut(base.add(p.branches).cast(), n),
                    leaves_free: from_raw_parts_mut(base.add(p.leaves_free).cast(), n),
                    forks_free: from_raw_parts_mut(base.add(p.branches_free).cast(), n),
                },
                heads: from_raw_parts_mut(base.add(p.heads).cast(), self.plan.orders),
                stride,
                maps: from_raw_parts_mut(base.add(p.maps), stride * n),
            }
        }
    }

    fn reserved(&self) -> usize {
        self.region
            .as_ref()
            .expect("bound")
            .0
            .reserved(self.request)
    }

    fn recover(&mut self) -> Self::Input {
        self.detach().expect("bound exactly once")
    }
}

impl<R: Region> Drop for External<R> {
    fn drop(&mut self) {
        let _ = self.detach();
    }
}

impl<const N: usize, const MAP: usize, const K: usize, C: Links> TableCost
    for Inline<N, MAP, K, C>
{
    fn binding_bytes(&self, geometry: Geometry) -> Result<usize, Failure> {
        let plan = geometry.metadata_plan::<C>().map_err(|error| Failure {
            stage: InitStage::Layout,
            error,
            budget: None,
        })?;
        if N != plan.roots {
            return Err(mismatch(InitStage::RootCount, plan.roots, N));
        }
        if MAP < plan.bitmap_bytes {
            return Err(mismatch(InitStage::Bitmap, plan.bitmap_bytes, MAP));
        }
        if K < plan.orders {
            return Err(mismatch(InitStage::Heads, plan.orders, K));
        }
        Ok(size_of::<Self::Bound>())
    }
}

impl<R: Region> TableCost for R {
    fn binding_bytes(&self, geometry: Geometry) -> Result<usize, Failure> {
        let plan = geometry
            .metadata_plan::<R::Code>()
            .map_err(|error| Failure {
                stage: InitStage::Layout,
                error,
                budget: None,
            })?;
        let request = AllocRequest::try_new(plan.layout).expect("nonempty root directory");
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

fn bind_metered<M: TableCost, P: BudgetPort<MetadataCut>>(
    input: M,
    geometry: Geometry,
    port: &P,
) -> Result<M::Bound, (M, Failure)> {
    let charge = match input.binding_bytes(geometry) {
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
    match input.bind(geometry) {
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

impl<M: TableCost, P: BudgetPort<MetadataCut>> Metadata for BudgetedDirectory<M, P> {}

impl<M: TableCost, P: BudgetPort<MetadataCut>> Factory for BudgetedDirectory<M, P> {
    type Code = M::Code;
    type Bound = Metered<M::Bound, P>;

    const KIND: StorageKind = M::KIND;

    fn bind(self, geometry: Geometry) -> Result<Self::Bound, (Self, Failure)> {
        let Self { input, port } = self;
        match bind_metered(input, geometry, &port) {
            Ok(table) => Ok(Metered {
                table,
                port: Some(port),
            }),
            Err((input, failure)) => Err((Self { input, port }, failure)),
        }
    }
}

impl<T: Store, P: BudgetPort<MetadataCut>> Store for Metered<T, P> {
    type Code = T::Code;
    type Input = BudgetedDirectory<T::Input, P>;

    #[inline]
    fn tables(&mut self) -> Tables<'_, Self::Code> {
        self.table.tables()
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

impl<T: Store, P: BudgetPort<MetadataCut>> Drop for Metered<T, P> {
    fn drop(&mut self) {
        if self.port.is_some() {
            let _ = self.recover();
        }
    }
}
