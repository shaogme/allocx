use core::{
    alloc::Layout,
    mem::MaybeUninit,
    slice::{from_raw_parts, from_raw_parts_mut},
};

use allocx_core::{AllocRequest, LiveSlot, Release, ReserveError};
use allocx_hash::ControlGroup16 as Group;

const WIDTH: usize = Group::width();
const EMPTY: u8 = Group::empty_byte();
const DELETED: u8 = Group::deleted_byte();

type Rank = MaybeUninit<usize>;

#[derive(Clone, Copy)]
struct Geometry(usize);

impl Geometry {
    const fn empty() -> Self {
        Self(0)
    }

    fn for_entries(required: usize) -> Result<Self, ReserveError> {
        const { assert!(WIDTH.is_power_of_two() && WIDTH.is_multiple_of(8)) };
        let overflow = ReserveError::CapacityOverflow;
        let groups = required
            .div_ceil(WIDTH - WIDTH / 8)
            .checked_next_power_of_two()
            .ok_or(overflow)?;
        Ok(Self(groups.checked_mul(WIDTH).ok_or(overflow)?))
    }

    const fn limit(self) -> usize {
        self.0 - self.0 / 8
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DirectoryPlan {
    request: AllocRequest,
    geometry: Geometry,
    rank_offset: usize,
}

pub(crate) struct Directory {
    live: LiveSlot,
    geometry: Geometry,
    rank_offset: usize,
    deleted: usize,
}

pub(crate) enum Search {
    Hit { slot: usize, rank: usize },
    Miss(Option<usize>),
}

// SAFETY: The directory owns only byte controls and integer ranks. Its
// only owner pairs it with the issuer and never stores a borrowed view.
unsafe impl Send for Directory {}

// SAFETY: Shared access is read-only. The whole containing owner must be
// exclusively borrowed to access mutable views or return the allocation.
unsafe impl Sync for Directory {}

impl DirectoryPlan {
    pub(crate) fn new(required: usize) -> Result<Self, ReserveError> {
        let overflow = ReserveError::CapacityOverflow;
        let geometry = Geometry::for_entries(required)?;
        let slots = geometry.0;
        let ctrl = Layout::array::<u8>(slots).map_err(|_| overflow)?;
        let ranks = Layout::array::<Rank>(slots).map_err(|_| overflow)?;
        let (layout, rank_offset) = ctrl.extend(ranks).map_err(|_| overflow)?;
        let request = AllocRequest::try_new(layout.pad_to_align()).map_err(|_| overflow)?;
        Ok(Self {
            request,
            geometry,
            rank_offset,
        })
    }

    pub(crate) const fn limit(&self) -> usize {
        self.geometry.limit()
    }
}

impl Directory {
    pub(crate) const fn new() -> Self {
        Self {
            live: LiveSlot::new(),
            geometry: Geometry::empty(),
            rank_offset: 0,
            deleted: 0,
        }
    }

    pub(crate) fn allocate<A: Release>(
        &mut self,
        issuer: &A,
        plan: DirectoryPlan,
    ) -> Result<(), ReserveError> {
        debug_assert!(self.live.is_empty() && self.geometry.0 == 0);
        self.live.try_allocate_with(issuer, plan.request.exact())?;
        self.geometry = plan.geometry;
        self.rank_offset = plan.rank_offset;
        self.reset();
        Ok(())
    }

    /// # Safety
    /// The current exact record (if any) belongs to issuer, with no
    /// accesses extending past this exclusive borrow.
    pub(crate) unsafe fn retire<A: Release>(&mut self, issuer: &A) {
        if !self.live.is_empty() {
            // SAFETY: The caller supplies the issuing domain. Controls
            // and ranks have no destructors, borrows or independent owner.
            unsafe { issuer.release_from(&mut self.live) };
        }
        self.geometry = Geometry::empty();
        self.rank_offset = 0;
        self.deleted = 0;
    }

    pub(crate) const fn slots(&self) -> usize {
        self.geometry.0
    }

    pub(crate) const fn deleted(&self) -> usize {
        self.deleted
    }

    pub(crate) const fn clean_limit(&self) -> usize {
        self.geometry.limit()
    }

    pub(crate) const fn limit(&self) -> usize {
        self.clean_limit() - self.deleted
    }

    pub(crate) fn requested_bytes(&self) -> usize {
        self.live
            .as_record()
            .map_or(0, |ticket| ticket.request().layout().size())
    }

    fn view(&self) -> (&[u8], &[Rank]) {
        let Some(p) = self.live.pointer() else {
            return (&[], &[]);
        };
        let base = p.as_ptr();
        // SAFETY: allocate checked and obtained both aligned, disjoint
        // regions in the exact live request. All controls are initialized.
        // MaybeUninit imposes no requirements on the vacancy ranks.
        unsafe {
            (
                from_raw_parts(base, self.geometry.0),
                from_raw_parts(base.add(self.rank_offset).cast(), self.geometry.0),
            )
        }
    }

    fn ranks_mut(&mut self) -> (&[u8], &mut [Rank]) {
        let Some(p) = self.live.pointer() else {
            return (&[], &mut []);
        };
        let base = p.as_ptr();
        // SAFETY: Same regions as view; the exclusive owner permits mutation
        // of the rank region only. No initialized reference spans both arrays.
        unsafe {
            (
                from_raw_parts(base, self.geometry.0),
                from_raw_parts_mut(base.add(self.rank_offset).cast(), self.geometry.0),
            )
        }
    }

    fn controls_mut(&mut self) -> &mut [u8] {
        let Some(p) = self.live.pointer() else {
            return &mut [];
        };
        // SAFETY: The exact ticket covers slots consecutive control bytes.
        // This method is only used under the unique directory borrow.
        unsafe { from_raw_parts_mut(p.as_ptr(), self.geometry.0) }
    }

    pub(crate) fn reset(&mut self) {
        // The first fill cannot form an initialized reference before
        // publication. Subsequent resets use the same raw write.
        if let Some(p) = self.live.pointer() {
            // SAFETY: The exact live request covers slots control bytes,
            // exclusively borrowed here. The rank region is not touched.
            unsafe { p.as_ptr().write_bytes(EMPTY, self.geometry.0) };
        }
        self.deleted = 0;
    }

    #[inline]
    pub(crate) fn search<const VACANCY: bool>(
        &self,
        hash: u64,
        same: impl FnMut(usize) -> bool,
    ) -> Search {
        // The count is exact and cannot change while this directory is
        // shared. A clean directory needs only tag and EMPTY masks even
        // when the caller wants an insertion slot.
        if VACANCY && self.deleted != 0 {
            self.probe::<VACANCY, true>(hash, same)
        } else {
            self.probe::<VACANCY, false>(hash, same)
        }
    }

    #[inline]
    fn probe<const VACANCY: bool, const REUSE_DELETED: bool>(
        &self,
        hash: u64,
        mut same: impl FnMut(usize) -> bool,
    ) -> Search {
        let (ctrl, ranks) = self.view();
        let mut first_deleted = None;
        for (base, group) in Group::walk(ctrl, hash) {
            let [mut hits, empty, deleted] = if REUSE_DELETED {
                Group::write_masks(group, hash)
            } else {
                let [hits, empty] = Group::read_masks(group, hash);
                [hits, empty, 0]
            };
            while hits != 0 {
                let slot = base + hits.trailing_zeros() as usize;
                // SAFETY: The shared primitive produces exact matches for
                // the seven-bit tag. Only published, initialized ranks have
                // that tag. The callback cannot modify this directory.
                let rank = unsafe { ranks[slot].assume_init() };
                if same(rank) {
                    return Search::Hit { slot, rank };
                }
                hits &= hits - 1;
            }
            if REUSE_DELETED && deleted != 0 && first_deleted.is_none() {
                first_deleted = Some(base + deleted.trailing_zeros() as usize);
            }
            if empty != 0 {
                let slot = VACANCY.then(|| {
                    first_deleted.unwrap_or_else(|| base + empty.trailing_zeros() as usize)
                });
                return Search::Miss(slot);
            }
        }
        Search::Miss(first_deleted)
    }

    pub(crate) fn fresh_vacancy(&self, hash: u64) -> usize {
        let (ctrl, _) = self.view();
        Group::walk(ctrl, hash)
            .find_map(|(base, group)| {
                let bits = Group::empty_mask(group);
                (bits != 0).then_some(base + bits.trailing_zeros() as usize)
            })
            .expect("reserved fresh directory must have an empty slot")
    }

    // Only used to refill a directory which has been reset or freshly issued.
    // Every chosen slot is EMPTY, never DELETED: publish the initialized rank
    // without inspecting or decrementing the global tombstone count.
    pub(crate) fn place_fresh(&mut self, slot: usize, rank: usize, hash: u64) {
        let (ctrl, ranks) = self.ranks_mut();
        debug_assert_eq!(ctrl[slot], EMPTY);
        ranks[slot].write(rank);
        self.controls_mut()[slot] = Group::tag(hash);
    }

    pub(crate) fn place(&mut self, slot: usize, rank: usize, hash: u64) {
        let (ctrl, ranks) = self.ranks_mut();
        let before = ctrl[slot];
        debug_assert!(matches!(before, EMPTY | DELETED));
        ranks[slot].write(rank);
        self.controls_mut()[slot] = Group::tag(hash);
        self.deleted -= usize::from(before == DELETED);
    }

    pub(crate) fn erase(&mut self, slot: usize) {
        let ctrl = self.controls_mut();
        let base = slot / WIDTH * WIDTH;
        debug_assert!(ctrl[slot] < DELETED);
        // With fixed group boundaries a group that already has an EMPTY
        // is never relied on to probe past it. Otherwise leave a tombstone.
        let was_full = !ctrl[base..base + WIDTH].contains(&EMPTY);
        ctrl[slot] = if was_full { DELETED } else { EMPTY };
        self.deleted += usize::from(was_full);
    }

    pub(crate) fn rewrite_rank(&mut self, slot: usize, rank: usize) {
        let (ctrl, ranks) = self.ranks_mut();
        debug_assert!(ctrl[slot] < DELETED);
        ranks[slot].write(rank);
    }

    // All locations are discovered before the first write: an exhausted probe
    // budget returns to the ordinary full scan without double-decrementing ranks.
    #[inline(never)]
    pub(crate) fn patch_suffix(
        &mut self,
        first: usize,
        hashes: impl ExactSizeIterator<Item = u64>,
    ) -> bool {
        let mut slots = [0; 10];
        let n = hashes.len();
        if n > slots.len() {
            return false;
        }
        let mut budget = 16;
        for (i, hash) in hashes.enumerate() {
            let Some(slot) = self.limited_rank(hash, first + i, &mut budget) else {
                return false;
            };
            slots[i] = slot;
        }
        for (i, &slot) in slots[..n].iter().enumerate() {
            self.rewrite_rank(slot, first + i - 1);
        }
        true
    }

    fn limited_rank(&self, hash: u64, wanted: usize, budget: &mut usize) -> Option<usize> {
        let (ctrl, ranks) = self.view();
        for (base, group) in Group::walk(ctrl, hash).take(*budget) {
            *budget -= 1;
            let [mut hits, empty] = Group::read_masks(group, hash);
            while hits != 0 {
                let slot = base + hits.trailing_zeros() as usize;
                // SAFETY: Exact live tag; the initialized rank precedes its publication.
                if unsafe { ranks[slot].assume_init() } == wanted {
                    return Some(slot);
                }
                hits &= hits - 1;
            }
            if empty != 0 {
                break;
            }
        }
        None
    }

    pub(crate) fn decrement_after(&mut self, removed: usize) {
        let (ctrl, ranks) = self.ranks_mut();
        // A clear high bit denotes a live rank. The low-endian load assigns
        // bit 8*i+7 to lane i on every target. No vacant rank is ever read.
        let (bytes, _) = ctrl.as_chunks::<8>();
        let (groups, _) = ranks.as_chunks_mut::<8>();
        for (control, group) in bytes.iter().zip(groups) {
            let mut occupied = !u64::from_le_bytes(*control) & 0x8080_8080_8080_8080;
            if occupied == 0x8080_8080_8080_8080 {
                // SAFETY: All eight controls carry live tags. In particular,
                // this path may load every rank in the group without a branch.
                for rank in group {
                    let old = unsafe { rank.assume_init() };
                    rank.write(old - usize::from(old > removed));
                }
                continue;
            }
            while occupied != 0 {
                let rank = &mut group[(occupied.trailing_zeros() / 8) as usize];
                // SAFETY: Only live bits were enumerated. A rank was initialized
                // before its matching control published the entry.
                let old = unsafe { rank.assume_init() };
                rank.write(old - usize::from(old > removed));
                occupied &= occupied - 1;
            }
        }
    }
}

#[cfg(test)]
#[test]
fn directory_plan_checks_large_layout_without_allocating() {
    assert!(DirectoryPlan::new(usize::MAX).is_err());
    assert!(DirectoryPlan::new((isize::MAX as usize) / 4).is_err());
    assert_eq!(DirectoryPlan::new(14).expect("14").limit(), 14);
    assert_eq!(DirectoryPlan::new(15).expect("15").limit(), 28);
}
