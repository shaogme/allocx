//! Checked geometry and sealed, monomorphized link representations.
use core::{
    alloc::{Layout, LayoutError},
    mem::{align_of, size_of},
    ptr::NonNull,
};

use allocx_core::{AllocError, AllocRequest};
use allocx_index::{Directory, Fork};
use allocx_source::Extent;

/// Size classes shared by all roots of an engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuddyOptions {
    /// Each managed prefix has size and alignment 2^root_order.
    pub root_order: u32,
    /// The smallest class must hold two links of the selected encoding.
    pub min_order: u32,
}

/// Topology validated independently of a particular storage policy.
#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    request: AllocRequest,
    limit: usize,
    options: BuddyOptions,
}

/// Byte offsets from the start of an exactly sized external table.
#[derive(Clone, Copy, Debug)]
pub struct Offsets {
    /// Per-root live block counts. Whole leases start at byte zero.
    pub live: usize,
    /// Full-width leaf keys.
    pub keys: usize,
    /// Patricia branches.
    pub branches: usize,
    /// Free leaf stack.
    pub leaves_free: usize,
    /// Free branch stack.
    pub branches_free: usize,
    /// One free-list head per active order.
    pub heads: usize,
    /// Root-major membership bits.
    pub maps: usize,
}

/// Checked minimum table shape on the current target. The control block and
/// owner are part of the handle, never the external request.
#[derive(Clone, Copy, Debug)]
pub struct MetadataPlan {
    /// Required layout including final padding.
    pub layout: Layout,
    /// Column boundaries in this layout.
    pub offsets: Offsets,
    /// Maximum simultaneous leases.
    pub roots: usize,
    /// Number of active orders.
    pub orders: usize,
    /// Bytes per root, rounded separately for each tree.
    pub bitmap_bytes: usize,
    /// Width of one head or one intrusive link, in bytes.
    pub link_bytes: usize,
}

/// Full pointer links. This is the default encoding for each explicit policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct Native(Option<NonNull<u8>>);

/// Experimental global 16-bit leaf numbers. At most 65,535 leaves in total.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct Index16(u16);

/// Experimental global 32-bit leaf numbers. At most 4,294,967,295 leaves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct Index32(u32);

pub enum Location {
    Pointer(NonNull<u8>),
    Leaf(usize),
}

pub trait Encoding: Copy + Eq {
    const MAX_LEAVES: usize;
    const NONE: Self;

    fn encode(pointer: NonNull<u8>, leaf: usize) -> Self;

    fn location(self) -> Option<Location>;
}

/// Sealed representation for both links and order heads.
pub trait Links: Encoding {}

impl Encoding for Native {
    const MAX_LEAVES: usize = usize::MAX;
    const NONE: Self = Self(None);

    #[inline]
    fn encode(pointer: NonNull<u8>, _: usize) -> Self {
        Self(Some(pointer))
    }

    #[inline]
    fn location(self) -> Option<Location> {
        self.0.map(Location::Pointer)
    }
}

impl Links for Native {}

macro_rules! index {
    ($name:ident, $width:ty) => {
        impl Encoding for $name {
            const MAX_LEAVES: usize = <$width>::MAX as usize;
            const NONE: Self = Self(<$width>::MAX);

            #[inline]
            fn encode(_: NonNull<u8>, leaf: usize) -> Self {
                // The whole population, not just one root, was checked before binding.
                debug_assert!(leaf < Self::MAX_LEAVES);
                Self(leaf as $width)
            }

            #[inline]
            fn location(self) -> Option<Location> {
                (self != Self::NONE).then_some(Location::Leaf(self.0 as usize))
            }
        }

        impl Links for $name {}
    };
}

index!(Index16, u16);
index!(Index32, u32);

impl Geometry {
    /// Checks root size, all orders, the directory tag and total capacity.
    /// Link-specific limits are checked by metadata_plan and construction.
    pub fn try_new(options: BuddyOptions, roots: usize) -> Result<Self, AllocError> {
        let invalid = AllocError::unsupported_layout();
        let root = 1usize.checked_shl(options.root_order).ok_or(invalid)?;
        if options.min_order > options.root_order || roots == 0 || roots > Directory::limit() {
            return Err(invalid);
        }
        root.checked_mul(roots).ok_or(invalid)?;
        let layout = Layout::from_size_align(root, root).map_err(|_| invalid)?;
        let request = AllocRequest::try_new(layout).map_err(|_| invalid)?;
        Ok(Self {
            request,
            limit: roots,
            options,
        })
    }

    /// Maximum simultaneous roots.
    pub const fn root_limit(self) -> usize {
        self.limit
    }

    /// Root and minimum orders.
    pub const fn options(self) -> BuddyOptions {
        self.options
    }

    pub(crate) const fn request(self) -> AllocRequest {
        self.request
    }

    /// Per-root bitmap length without the intermediate 2 * leaves.
    pub const fn bitmap_bytes(self) -> usize {
        let leaves = self.request.layout().size() >> self.options.min_order;
        if leaves < 4 { 1 } else { leaves / 4 }
    }

    /// Checks both the intrusive node layout and representability of every
    /// leaf in every reserved root. Does not acquire any storage.
    pub fn metadata_plan<C: Links>(self) -> Result<MetadataPlan, AllocError> {
        let minimum = 1usize << self.options.min_order;
        let leaves = self.request.layout().size() >> self.options.min_order;
        if minimum < size_of::<[C; 2]>()
            || minimum < align_of::<[C; 2]>()
            || self.limit > C::MAX_LEAVES / leaves
        {
            return Err(AllocError::unsupported_layout());
        }
        self.describe::<C>()
            .map_err(|_| AllocError::unsupported_layout())
    }

    fn describe<C: Links>(self) -> Result<MetadataPlan, LayoutError> {
        let roots = self.limit;
        let orders = (self.options.root_order - self.options.min_order + 1) as usize;
        let bitmap_bytes = self.bitmap_bytes();
        let layout = Layout::array::<Option<Extent>>(roots)?;
        let (layout, live) = layout.extend(Layout::array::<usize>(roots)?)?;
        let (layout, keys) = layout.extend(Layout::array::<usize>(roots)?)?;
        let (layout, branches) = layout.extend(Layout::array::<Fork>(roots)?)?;
        let (layout, leaves_free) = layout.extend(Layout::array::<u32>(roots)?)?;
        let (layout, branches_free) = layout.extend(Layout::array::<u32>(roots)?)?;
        let (layout, heads) = layout.extend(Layout::array::<C>(orders)?)?;
        // bitmap_bytes <= root bytes, and roots * root bytes was checked.
        let (layout, maps) = layout.extend(Layout::array::<u8>(roots * bitmap_bytes)?)?;
        Ok(MetadataPlan {
            layout: layout.pad_to_align(),
            offsets: Offsets {
                live,
                keys,
                branches,
                leaves_free,
                branches_free,
                heads,
                maps,
            },
            roots,
            orders,
            bitmap_bytes,
            link_bytes: size_of::<C>(),
        })
    }
}
