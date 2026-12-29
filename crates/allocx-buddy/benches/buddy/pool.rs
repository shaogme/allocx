//! Four exact 4 KiB leases. The caller keeps the physical backing even after trim.

use std::{alloc::Layout, mem::MaybeUninit};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline, Metadata, Native};
use allocx_buffer::BufferSource;
use allocx_core::{AllocRequest, Trim, TrimReport};
use allocx_source::{Extent, ExtentSource, SourceError, SourceOutcome};

const ROOTS: usize = 4;
const PAGE: usize = 4096;
const LEAF: usize = 16;
const LEAVES: usize = PAGE / LEAF;

pub(super) type Table<C = Native> = Inline<ROOTS, 64, 9, C>;

#[repr(C, align(4096))]
pub(super) struct Page([MaybeUninit<u8>; PAGE]);

// Give both arms the same low address bits, hence the same Patricia shape.
#[repr(C, align(16384))]
pub(super) struct Backing([Page; ROOTS]);

pub(super) struct Pool<'a> {
    first: usize,
    sources: [BufferSource<'a>; ROOTS],
}

pub(super) type Engine<'a, M> = Buddy<Pool<'a>, M>;

impl Page {
    pub(super) const fn new() -> Self {
        Self([MaybeUninit::uninit(); PAGE])
    }

    #[cfg(not(feature = "diagnostics"))]
    pub(super) fn prefix(&mut self, len: usize) -> &mut [MaybeUninit<u8>] {
        &mut self.0[..len]
    }
}

impl Backing {
    pub(super) const fn new() -> Self {
        Self([const { Page::new() }; ROOTS])
    }
}

impl<'a> Pool<'a> {
    pub(super) const fn roots() -> usize {
        ROOTS
    }

    pub(super) const fn page_size() -> usize {
        PAGE
    }

    pub(super) const fn leaf_size() -> usize {
        LEAF
    }

    pub(super) const fn leaves_per_page() -> usize {
        LEAVES
    }

    pub(super) fn new(backing: &'a mut Backing) -> Self {
        let pages = &mut backing.0;
        Self {
            first: pages.as_ptr().addr(),
            sources: pages.each_mut().map(|page| BufferSource::new(&mut page.0)),
        }
    }

    pub(super) fn check_returned(&self) {
        assert!(self.sources.iter().all(|source| !source.is_leased()));
    }

    pub(super) fn geometry() -> Geometry {
        Geometry::try_new(
            BuddyOptions {
                root_order: 12,
                min_order: 4,
            },
            ROOTS,
        )
        .expect("four 4 KiB roots with 16-byte leaves")
    }

    #[cfg(not(feature = "diagnostics"))]
    pub(super) fn table_bytes() -> usize {
        Self::geometry()
            .metadata_plan::<Native>()
            .expect("native layout")
            .layout
            .size()
    }

    pub(super) fn request(size: usize) -> AllocRequest {
        AllocRequest::try_new(Layout::from_size_align(size, LEAF).expect("valid size"))
            .expect("nonzero size")
    }

    pub(super) fn close<M: Metadata>(mut buddy: Engine<'_, M>) {
        assert_eq!(buddy.live_blocks(), 0);
        let roots = buddy.root_count();
        assert_eq!(
            buddy.try_trim(usize::MAX),
            Ok(TrimReport::new(roots * PAGE, roots))
        );
        let SourceOutcome::Released((source, _)) = buddy.try_into_parts() else {
            panic!("empty Buddy retained its source")
        };
        source.check_returned();
    }
}

// SAFETY: Each page of the fixed array is exclusively borrowed by a distinct
// BufferSource. Moving Pool cannot move a lease. The address is only a routing
// key; each BufferSource receives back its exact extent with original provenance.
unsafe impl ExtentSource for Pool<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.sources
            .iter_mut()
            .find(|source| !source.is_leased())
            .ok_or(SourceError::Exhausted)?
            .try_acquire(request)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let slot = (extent.base().addr().get() - self.first) / PAGE;
        // SAFETY: By the caller's contract this is a live lease from one of
        // these disjoint PAGE-sized slots, whose clients have all released.
        unsafe { self.sources[slot].release_extent(extent) }
    }
}
