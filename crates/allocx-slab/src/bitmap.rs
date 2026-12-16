//! Only page metadata becomes a slice. Live slot bytes remain completely untouched.
use core::{
    alloc::Layout,
    mem::{align_of, size_of},
    ptr::NonNull,
    slice::from_raw_parts_mut,
};

use allocx_core::AllocError;

const W: usize = usize::BITS as usize;
const B: usize = size_of::<usize>();

/// Immutable size class and power-of-two backing page geometry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlabOptions {
    /// Usable bytes per slot, before rounding the stride.
    pub slot_size: usize,
    /// Minimum alignment of every slot.
    pub slot_align: usize,
    /// Size and alignment requested from the upstream.
    pub slab_size: usize,
}

/// Checked layout of a page. The leading word holds the live count; leaf
/// words mark occupied slots; a set summary bit means a child has room.
#[derive(Clone, Copy, Debug)]
pub struct PageLayout {
    slots: usize,
    stride: usize,
    offset: usize,
    words: usize,
    height: u32,
}

/// Cumulative operation counts (not elapsed time). Only search reads are
/// included in the second component of the engine's `work()`.
#[cfg(feature = "diagnostics")]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Work {
    /// Page directory positions and Patricia branches read by release.
    pub probes: usize,
    /// Occupancy words read to select a slot.
    pub leaf_reads: usize,
    /// Summary words read to select a slot.
    pub summary_reads: usize,
    /// Summary words reread on propagation, not included in search.
    pub update_reads: usize,
    /// Summary words changed by allocation and release.
    pub update_writes: usize,
    /// Longest propagation chain observed during either operation.
    pub max_propagation: usize,
    /// Bitmap words initialized on newly acquired pages.
    pub initialized_words: usize,
    /// Successful page acquisitions, including subsequently rejected leases.
    pub acquired: usize,
    /// Complete leases returned, including unused acquisitions.
    pub returned: usize,
}

#[cfg(not(feature = "diagnostics"))]
#[derive(Default)]
pub struct Work {}

// A complete or partially filled last word. Callers pass a positive bit count.
fn mask(bits: usize) -> usize {
    usize::MAX >> ((W - bits % W) % W)
}

impl PageLayout {
    /// Computes the largest usable slot count, including the cost of all
    /// levels and alignment. One- and two-word leaves need no summary.
    pub fn try_new(options: SlabOptions) -> Result<Self, AllocError> {
        let bad = AllocError::unsupported_layout();
        let p = options.slab_size;
        let a = options.slot_align;
        if options.slot_size == 0 || p < align_of::<usize>() || a > p {
            return Err(bad);
        }
        Layout::from_size_align(p, p).map_err(|_| bad)?;
        let stride = Layout::from_size_align(options.slot_size, a)
            .map_err(|_| bad)?
            .pad_to_align()
            .size();
        let mut lower = 0;
        let mut upper = p.checked_sub(B).ok_or(bad)? / stride + 1;
        // A step from two leaf words to three adds a root, so the total
        // layout stays monotone even where direct search stops.
        while upper - lower > 1 {
            let mid = lower + (upper - lower) / 2;
            if Self::fit(mid, stride, a, p).is_some() {
                lower = mid;
            } else {
                upper = mid;
            }
        }
        Self::fit(lower, stride, a, p).ok_or(bad)
    }

    fn fit(slots: usize, stride: usize, align: usize, page: usize) -> Option<Self> {
        if slots == 0 {
            return None;
        }
        let mut count = slots.div_ceil(W);
        let mut words = count;
        let mut height = 0;
        if count > 2 {
            while count > 1 {
                count = count.div_ceil(W);
                words = words.checked_add(count)?;
                height += 1;
            }
        }
        let prefix = words.checked_add(1)?.checked_mul(B)?;
        let offset = prefix.checked_add(align - 1)? & !(align - 1);
        let end = offset.checked_add(slots.checked_mul(stride)?)?;
        (end <= page).then_some(Self {
            slots,
            stride,
            offset,
            words,
            height,
        })
    }

    /// Number of complete slots after rounding and metadata.
    pub const fn slots(&self) -> usize {
        self.slots
    }

    /// Distance in bytes between consecutive slots.
    pub const fn stride(&self) -> usize {
        self.stride
    }

    /// Offset of the first slot from the original page base.
    pub const fn data_offset(&self) -> usize {
        self.offset
    }

    /// Number of bitmap words, excluding the live count.
    pub const fn bitmap_words(&self) -> usize {
        self.words
    }

    /// Number of summary levels. Zero selects a fixed one- or two-word search.
    pub const fn summary_levels(&self) -> u32 {
        self.height
    }

    /// Word count at one level (zero denotes occupancy), or None above the root.
    pub const fn level_words(&self, level: u32) -> Option<usize> {
        if level > self.height {
            return None;
        }
        Some(self.width(level))
    }

    #[inline]
    const fn width(&self, level: u32) -> usize {
        // For representable pages and levels through the root, W^level
        // is bounded by the number of representable slots. In particular
        // (height * log2 W) is strictly smaller than usize::BITS.
        1 + ((self.slots.div_ceil(W) - 1) >> (level * W.ilog2()))
    }

    #[inline]
    pub(crate) fn slot(&self, offset: usize) -> Option<usize> {
        let relative = offset.checked_sub(self.offset)?;
        let slot = relative / self.stride;
        (slot < self.slots && relative.is_multiple_of(self.stride)).then_some(slot)
    }

    /// # Safety
    /// The original, published page has this layout and its initialized
    /// metadata cannot be mutated during these reads.
    pub(crate) unsafe fn occupied(&self, base: NonNull<u8>, slot: usize) -> bool {
        if slot >= self.slots {
            return false;
        }
        let header = base.cast::<usize>();
        // SAFETY: Slot bounds select one initialized leaf word following
        // the page count. Neither access borrows a client's payload (C7).
        unsafe {
            (1..=self.slots).contains(&header.read())
                && header.add(1 + slot / W).read() & (1 << (slot % W)) != 0
        }
    }

    // Initialize before publication; encode unavailable tail bits oppositely
    // in the two kinds of words so no valid path can end in a padding bit.
    fn initialize_zeroed(&self, map: &mut [usize]) {
        let leaves = self.width(0);

        map[leaves - 1] = !mask(self.slots);
        map[leaves..].fill(usize::MAX);
        let mut end = leaves;
        for level in 1..=self.height {
            end += self.width(level);
            map[end - 1] = mask(self.width(level - 1));
        }
    }

    /// # Safety
    /// The base is an exclusive, unpublished original page of these dimensions.
    pub(crate) unsafe fn start(&self, base: NonNull<u8>, _work: &mut Work) -> NonNull<u8> {
        // SAFETY: The checked prefix has room for a live count and `words`
        // aligned usize values. Initialize before constructing a slice (C1,C7).
        unsafe {
            let header = base.cast::<usize>();
            header.write(1);
            let map = header.add(1).as_ptr();
            map.write_bytes(0, self.words);
            let initialized = from_raw_parts_mut(map, self.words);
            self.initialize_zeroed(initialized);
            // Slot 0 cannot fill a leaf when a summary exists.
            initialized[0] |= 1;
        }
        #[cfg(feature = "diagnostics")]
        {
            _work.initialized_words = _work.initialized_words.saturating_add(self.words);
        }
        // SAFETY: A valid layout has at least one complete aligned slot.
        unsafe { base.add(self.offset) }
    }

    // The lowest one bit of a summary is the lowest child with space.
    // Validate it against the actual width before indexing a lower level.
    #[inline]
    fn child(bits: usize, parent: usize, width: usize, _work: &mut Work) -> Option<usize> {
        #[cfg(feature = "diagnostics")]
        {
            _work.summary_reads = _work.summary_reads.saturating_add(1);
        }
        let i = parent * W + bits.trailing_zeros() as usize;
        (bits != 0 && i < width).then_some(i)
    }

    fn descend(&self, map: &[usize], work: &mut Work) -> Option<usize> {
        let mut index = 0;
        let mut offset = self.words - 1;
        let mut level = self.height;
        while level != 0 {
            level -= 1;
            let below = self.width(level);
            index = Self::child(map[offset + index], index, below, work)?;
            offset -= below;
        }
        Some(index)
    }

    #[inline(always)]
    fn select(&self, map: &[usize], _work: &mut Work) -> Option<(usize, usize)> {
        // Short pages do not enter the variable-height descent. With one
        // summary the root is exactly the word following the leaves.
        let mut index = match self.height {
            0 => 0,
            1 => Self::child(map[self.words - 1], 0, self.words - 1, _work)?,
            _ => self.descend(map, _work)?,
        };
        let mut bits = map[index];
        #[cfg(feature = "diagnostics")]
        {
            _work.leaf_reads = _work.leaf_reads.saturating_add(1);
        }
        if self.words == 2 && bits == usize::MAX {
            index = 1;
            bits = map[1];
            #[cfg(feature = "diagnostics")]
            {
                _work.leaf_reads = _work.leaf_reads.saturating_add(1);
            }
        }
        let slot = index * W + bits.trailing_ones() as usize;
        (bits != usize::MAX && slot < self.slots).then_some((slot, bits))
    }

    #[inline]
    fn propagate<const FREE: bool>(&self, map: &mut [usize], mut child: usize, _work: &mut Work) {
        let mut start = self.width(0);
        for level in 1..=self.height {
            let bit = 1 << (child % W);
            child /= W;
            let word = &mut map[start + child];
            let old = *word;
            *word = if FREE { old | bit } else { old & !bit };
            #[cfg(feature = "diagnostics")]
            {
                _work.update_reads = _work.update_reads.saturating_add(1);
                _work.update_writes = _work.update_writes.saturating_add(1);
                _work.max_propagation = _work.max_propagation.max(level as usize);
            }
            let still_available = if FREE { old != 0 } else { *word != 0 };
            if still_available {
                break;
            }
            start += self.width(level);
        }
    }

    #[inline(always)]
    fn occupy(&self, map: &mut [usize], work: &mut Work) -> Option<usize> {
        let (slot, bits) = self.select(map, work)?;
        let leaf = slot / W;
        let occupied = bits | (1 << (slot % W));
        map[leaf] = occupied;
        if self.height != 0 && occupied == usize::MAX {
            self.propagate::<false>(map, leaf, work);
        }
        Some(slot)
    }

    #[inline]
    fn free(&self, map: &mut [usize], slot: usize, work: &mut Work) -> bool {
        let leaf = slot / W;
        let bit = 1 << (slot % W);
        let bits = map[leaf];
        if bits & bit == 0 {
            return false;
        }
        map[leaf] = bits & !bit;
        if self.height != 0 && bits == usize::MAX {
            self.propagate::<true>(map, leaf, work);
        }
        true
    }

    /// # Safety
    /// Original, published page with exclusive access to the initialized
    /// metadata, not necessarily the live payloads.
    #[inline(always)]
    pub(crate) unsafe fn allocate(
        &self,
        base: NonNull<u8>,
        work: &mut Work,
    ) -> Result<(NonNull<u8>, usize), AllocError> {
        let corrupt = AllocError::corrupt_state();
        let header = base.cast::<usize>();
        // SAFETY: Only the initialized prefix is borrowed. The lowest clear
        // slot selected by occupy is disjoint from every live owner (C2,C3,C7).
        unsafe {
            let live = header.read();
            if live >= self.slots {
                return Err(corrupt);
            }
            let map = from_raw_parts_mut(header.add(1).as_ptr(), self.words);
            let slot = self.occupy(map, work).ok_or(corrupt)?;
            header.write(live + 1);
            Ok((base.add(self.offset + slot * self.stride), live + 1))
        }
    }

    /// # Safety
    /// Exclusive page metadata and an in-range slot with no remaining accesses.
    #[inline]
    pub(crate) unsafe fn release(
        &self,
        base: NonNull<u8>,
        slot: usize,
        work: &mut Work,
    ) -> Option<usize> {
        let header = base.cast::<usize>();
        // SAFETY: Validated slot bounds and the published layout cover all
        // reads and writes, excluding the entire payload area (C1,C6,C7).
        unsafe {
            let live = header.read();
            let map = from_raw_parts_mut(header.add(1).as_ptr(), self.words);
            if live == 0 || !self.free(map, slot, work) {
                return None;
            }
            header.write(live - 1);
            Some(live - 1)
        }
    }
}

#[cfg(test)]
fn audit(page: &PageLayout, map: &[usize]) {
    let mut bits = page.slots();
    let mut start = 0;
    let mut end = bits.div_ceil(W);
    assert_eq!(map[end - 1] | mask(bits), usize::MAX);
    for level in 1..=page.summary_levels() {
        bits = end - start;
        let next_end = end + bits.div_ceil(W);
        assert_eq!(page.level_words(level), Some(next_end - end));
        for (i, &child) in map[start..end].iter().enumerate() {
            let available = if level == 1 {
                child != usize::MAX
            } else {
                child != 0
            };
            assert_eq!(map[end + i / W] & (1 << (i % W)) != 0, available);
        }
        assert_eq!(map[next_end - 1] & !mask(bits), 0);
        start = end;
        end = next_end;
    }
    assert_eq!(end, map.len());
}

#[cfg(test)]
#[test]
fn maximum_geometry_matches_all_positive_candidates() {
    for page in [8, 16, 32, 64, 128, 256, 512] {
        for size in [1, 2, 3, 5, 16, 63, 64, 65, 80, 128, 511] {
            for align in [1, 2, 8, 32, 64, 128, 256, 512] {
                let options = SlabOptions {
                    slab_size: page,
                    slot_size: size,
                    slot_align: align,
                };
                let stride = size.next_multiple_of(align);
                let expected = (1..=page / stride).rev().find(|&n| {
                    let mut count = n.div_ceil(W);
                    let mut bytes = (count + 1) * B;
                    if count > 2 {
                        while count > 1 {
                            count = count.div_ceil(W);
                            bytes += count * B;
                        }
                    }
                    bytes.next_multiple_of(align) + n * stride <= page
                });
                assert_eq!(
                    PageLayout::try_new(options).ok().map(|p| p.slots()),
                    expected
                );
            }
        }
    }
    for size in [0, usize::MAX, isize::MAX as usize] {
        assert!(
            PageLayout::try_new(SlabOptions {
                slab_size: 4096,
                slot_size: size,
                slot_align: 16
            })
            .is_err()
        );
    }
}

#[cfg(test)]
#[test]
fn every_small_occupancy_selects_lowest_free_bit() {
    let mut work = Work::default();
    for n in 1..=8 {
        let p = PageLayout::fit(n, 1, 1, 128).expect("fits");
        for bits in 0..(1usize << n) {
            let mut map = [bits | !mask(n)];
            let before = map;
            let free = (0..n).find(|i| bits & (1 << i) == 0);
            assert_eq!(p.occupy(&mut map, &mut work), free);
            if let Some(slot) = free {
                assert!(p.free(&mut map, slot, &mut work));
                assert!(!p.free(&mut map, slot, &mut work));
            }
            assert_eq!(map, before);
        }
    }
}

#[cfg(test)]
#[test]
fn tails_and_propagation_through_third_summary() {
    let mut storage = [0; W * W + W + 8];
    let mut work = Work::default();
    for n in [
        1,
        W - 1,
        W,
        W + 1,
        2 * W,
        2 * W + 1,
        W * W - 1,
        W * W,
        W * W + 1,
        W * W * W + 1,
    ] {
        let page = PageLayout::fit(n, 1, 1, usize::MAX).expect("geometry");
        let map = &mut storage[..page.bitmap_words()];
        map.fill(0);
        page.initialize_zeroed(map);
        audit(&page, map);
        // Model a full page directly; there can be no available children.
        let leaves = page.width(0);
        map[..leaves].fill(usize::MAX);
        map[leaves..].fill(0);
        assert!(page.occupy(map, &mut work).is_none());
        for slot in [n - 1, n / 2, 0] {
            assert!(page.free(map, slot, &mut work));
            audit(&page, map);
            assert_eq!(page.occupy(map, &mut work), Some(slot));
            audit(&page, map);
        }
    }
    #[cfg(feature = "diagnostics")]
    assert_eq!(work.max_propagation, 3);
}

#[cfg(test)]
#[test]
fn mixed_holes_preserve_all_parent_bits() {
    const N: usize = W * W + W + 1;
    let p = PageLayout::fit(N, 1, 1, usize::MAX).expect("geometry");
    let mut expected = [usize::MAX; W + 2];
    let mut storage = [0; W + 5];
    let map = &mut storage[..p.words];
    map[..expected.len()].fill(usize::MAX);
    let mut seed = 293_u32;
    let mut work = Work::default();
    for _ in 0..if cfg!(miri) { 24 } else { 8192 } {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        if seed & 3 != 0 {
            let slot = seed as usize % N;
            let mask = 1 << (slot % W);
            assert_eq!(p.free(map, slot, &mut work), expected[slot / W] & mask != 0);
            expected[slot / W] &= !mask;
        } else {
            let free = expected
                .iter()
                .position(|&word| word != usize::MAX)
                .map(|word| word * W + expected[word].trailing_ones() as usize);
            assert_eq!(p.occupy(map, &mut work), free);
            if let Some(slot) = free {
                expected[slot / W] |= 1 << (slot % W);
            }
        }
        assert_eq!(&map[..expected.len()], &expected);
        audit(&p, map);
    }
}

#[cfg(test)]
#[test]
fn impossible_paths_do_not_mutate_any_word() {
    let p = PageLayout::fit(3 * W, 1, 1, 4096).expect("geometry");
    let mut work = Work::default();
    for root in [0, 1, 8] {
        let mut map = [usize::MAX, 0, 0, root];
        let before = map;
        assert_eq!(p.occupy(&mut map, &mut work), None);
        assert_eq!(map, before);
    }
}
