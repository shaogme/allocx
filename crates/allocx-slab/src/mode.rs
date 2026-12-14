//! Static owners and address indexes. The dense mode has neither a spare
//! Patricia control word nor inactive columns, even during construction.
use core::{
    alloc::{Layout, LayoutError},
    ptr::NonNull,
    slice::from_raw_parts_mut,
};

use allocx_core::{AllocError, AllocRequest, Release};
use allocx_index::{Columns, Directory, Fork};

#[cfg(feature = "window")]
use allocx_source::{Extent, ExtentSource, SourceError};

/// Ordinary allocator pages, addressed by their full page number.
pub enum Indexed {}

/// Whole source leases, addressed by ordinal within a (possibly sparse) window.
#[cfg(feature = "window")]
pub enum Window {}

#[repr(C)]
pub struct FixedRadix<const N: usize> {
    keys: [usize; N],
    forks: [Fork; N],
    leaves_free: [u32; N],
    forks_free: [u32; N],
}

#[derive(Clone, Copy)]
pub struct RadixOffsets {
    keys: usize,
    forks: usize,
    leaves_free: usize,
    forks_free: usize,
}

pub trait Mode {
    type Owner;
    type Control;
    type Fixed<const N: usize>;
    type Offsets: Copy;
    type View<'a>;

    const LIMIT: usize;

    fn base(owner: &Self::Owner) -> NonNull<u8>;

    fn bytes(owner: &Self::Owner, page_size: usize) -> usize;

    fn append(layout: Layout, n: usize) -> Result<(Layout, Self::Offsets), LayoutError>;

    fn fixed<const N: usize>() -> Self::Fixed<N>;

    fn inline<const N: usize>(radix: &mut Self::Fixed<N>) -> Self::View<'_>;

    /// # Safety
    /// Exclusive storage from `append` for exactly n entries, with matching
    /// offsets and no active owner. Initializes the mode-specific columns.
    unsafe fn prepare(base: NonNull<u8>, offsets: Self::Offsets, n: usize);

    /// # Safety
    /// The columns prepared above must be initialized, live and exclusively
    /// borrowed for 'a, and remain paired with this index.
    unsafe fn view<'a>(base: NonNull<u8>, offsets: Self::Offsets, n: usize) -> Self::View<'a>;

    fn initialize(start: usize, view: &mut Self::View<'_>) -> Self::Control;

    fn insert(control: &mut Self::Control, view: &mut Self::View<'_>, key: usize) -> Option<usize>;

    fn lookup(control: &Self::Control, view: &Self::View<'_>, key: usize) -> (Option<usize>, u32);

    fn remove(control: &mut Self::Control, view: &mut Self::View<'_>, key: usize) -> Option<usize>;
}

pub trait Supply<U>: Mode {
    fn acquire(source: &mut U, request: AllocRequest) -> Result<Self::Owner, AllocError>;

    /// # Safety
    /// The owner is a unique lease from this source for exactly this
    /// request, with no derived live blocks or outstanding accesses.
    unsafe fn release(source: &mut U, owner: Self::Owner, request: AllocRequest);
}

impl Mode for Indexed {
    type Owner = NonNull<u8>;
    type Control = Directory;
    type Fixed<const N: usize> = FixedRadix<N>;
    type Offsets = RadixOffsets;
    type View<'a> = Columns<'a>;

    const LIMIT: usize = Directory::LIMIT;

    #[inline]
    fn base(owner: &Self::Owner) -> NonNull<u8> {
        *owner
    }

    fn bytes(_: &Self::Owner, page_size: usize) -> usize {
        page_size
    }

    fn append(layout: Layout, n: usize) -> Result<(Layout, Self::Offsets), LayoutError> {
        let (layout, keys) = layout.extend(Layout::array::<usize>(n)?)?;
        let (layout, forks) = layout.extend(Layout::array::<Fork>(n)?)?;
        let (layout, leaves_free) = layout.extend(Layout::array::<u32>(n)?)?;
        let (layout, forks_free) = layout.extend(Layout::array::<u32>(n)?)?;
        Ok((
            layout,
            RadixOffsets {
                keys,
                forks,
                leaves_free,
                forks_free,
            },
        ))
    }

    fn fixed<const N: usize>() -> Self::Fixed<N> {
        FixedRadix {
            keys: [0; N],
            forks: [Fork::default(); N],
            leaves_free: [0; N],
            forks_free: [0; N],
        }
    }

    #[inline]
    fn inline<const N: usize>(radix: &mut Self::Fixed<N>) -> Self::View<'_> {
        Columns {
            keys: &mut radix.keys,
            forks: &mut radix.forks,
            leaves_free: &mut radix.leaves_free,
            forks_free: &mut radix.forks_free,
        }
    }

    unsafe fn prepare(base: NonNull<u8>, p: Self::Offsets, n: usize) {
        // SAFETY: These are exactly the disjoint array layouts in append.
        // Zero is valid for integer columns; initialize Fork as a value (C7).
        unsafe {
            base.add(p.keys).cast::<usize>().write_bytes(0, n);
            base.add(p.leaves_free).cast::<u32>().write_bytes(0, n);
            base.add(p.forks_free).cast::<u32>().write_bytes(0, n);
            let forks = base.add(p.forks).cast::<Fork>();
            for i in 0..n {
                forks.add(i).write(Fork::default());
            }
        }
    }

    #[inline]
    unsafe fn view<'a>(base: NonNull<u8>, p: Self::Offsets, n: usize) -> Self::View<'a> {
        let base = base.as_ptr();
        // SAFETY: prepare initialized exactly these typed columns; the caller
        // lends them exclusively for 'a, separately from owners and links.
        unsafe {
            Columns {
                keys: from_raw_parts_mut(base.add(p.keys).cast(), n),
                forks: from_raw_parts_mut(base.add(p.forks).cast(), n),
                leaves_free: from_raw_parts_mut(base.add(p.leaves_free).cast(), n),
                forks_free: from_raw_parts_mut(base.add(p.forks_free).cast(), n),
            }
        }
    }

    fn initialize(_: usize, view: &mut Self::View<'_>) -> Self::Control {
        Directory::initialize(view).expect("checked equal-length column budget")
    }

    fn insert(control: &mut Self::Control, view: &mut Self::View<'_>, key: usize) -> Option<usize> {
        control.insert(view, key)
    }

    #[inline]
    fn lookup(control: &Self::Control, view: &Self::View<'_>, key: usize) -> (Option<usize>, u32) {
        control.lookup(view, key)
    }

    fn remove(control: &mut Self::Control, view: &mut Self::View<'_>, key: usize) -> Option<usize> {
        control.remove(view, key)
    }
}

impl<A: Release> Supply<A> for Indexed {
    fn acquire(source: &mut A, request: AllocRequest) -> Result<Self::Owner, AllocError> {
        source.try_allocate(request)
    }

    unsafe fn release(source: &mut A, owner: Self::Owner, request: AllocRequest) {
        // SAFETY: The original pointer, source and page request remain paired (C5).
        unsafe { source.release(owner, request) };
    }
}

#[cfg(feature = "window")]
impl Mode for Window {
    type Owner = Extent;
    type Control = usize;
    type Fixed<const N: usize> = ();
    type Offsets = ();
    type View<'a> = ();

    const LIMIT: usize = u32::MAX as usize;

    #[inline]
    fn base(owner: &Self::Owner) -> NonNull<u8> {
        owner.base()
    }

    fn bytes(owner: &Self::Owner, _: usize) -> usize {
        owner.len()
    }

    fn append(layout: Layout, _: usize) -> Result<(Layout, Self::Offsets), LayoutError> {
        Ok((layout, ()))
    }

    fn fixed<const N: usize>() {}

    fn inline<const N: usize>(_: &mut Self::Fixed<N>) {}

    unsafe fn prepare(_: NonNull<u8>, _: (), _: usize) {}

    unsafe fn view<'a>(_: NonNull<u8>, _: (), _: usize) -> Self::View<'a> {}

    fn initialize(start: usize, _: &mut Self::View<'_>) -> usize {
        start
    }

    fn insert(start: &mut usize, _: &mut Self::View<'_>, key: usize) -> Option<usize> {
        key.checked_sub(*start)
    }

    #[inline]
    fn lookup(start: &usize, _: &Self::View<'_>, key: usize) -> (Option<usize>, u32) {
        (key.checked_sub(*start), 0)
    }

    fn remove(start: &mut usize, _: &mut Self::View<'_>, key: usize) -> Option<usize> {
        key.checked_sub(*start)
    }
}

#[cfg(feature = "window")]
impl<S: ExtentSource> Supply<S> for Window {
    fn acquire(source: &mut S, request: AllocRequest) -> Result<Self::Owner, AllocError> {
        source
            .try_acquire(request)
            .map_err(SourceError::alloc_error)
    }

    unsafe fn release(source: &mut S, owner: Self::Owner, _: AllocRequest) {
        // SAFETY: Return the entire original extent, including any unused tail.
        unsafe { source.release_extent(owner) };
    }
}
