//! Single algorithm shared by inline, borrowed and allocated tables.
use core::{mem::size_of, ptr::NonNull};

use allocx_core::AllocError;
use allocx_index::Directory;
use allocx_source::Extent;

use crate::{
    geometry::{BuddyOptions, Links, Location},
    storage::{Store, Tables},
};

#[cfg(test)]
use allocx_core::LiveBlock;

#[cfg(feature = "diagnostic-events")]
use allocx_core::EventCount;

#[cfg(feature = "inspect-ext")]
use allocx_core::{InspectNodeIndex, InspectOutput};

#[derive(Clone, Copy)]
#[repr(C)]
struct Node<C> {
    next: C,
    prev: C,
}

struct Control {
    #[cfg(feature = "diagnostic-events")]
    changes: [EventCount; 2],
    index: Directory,
    nonempty: usize,
    blocks: usize,
    retained: usize,
    #[cfg(feature = "diagnostics")]
    exceeded: u8,
    #[cfg(feature = "diagnostics")]
    checks: usize,
    #[cfg(feature = "diagnostics")]
    branches: usize,
}

pub(crate) struct State<B> {
    control: Control,
    storage: B,
}

pub(crate) struct View<'a, C> {
    control: &'a mut Control,
    tables: Tables<'a, C>,
    options: BuddyOptions,
}

impl<B: Store> State<B> {
    pub(crate) fn new(mut storage: B) -> Self {
        let index = Directory::initialize(&mut storage.tables().index)
            .expect("prevalidated capacity and equal-length columns");
        Self {
            control: Control {
                #[cfg(feature = "diagnostic-events")]
                changes: [EventCount::zero(); 2],
                index,
                nonempty: 0,
                blocks: 0,
                retained: 0,
                #[cfg(feature = "diagnostics")]
                exceeded: 0,
                #[cfg(feature = "diagnostics")]
                checks: 0,
                #[cfg(feature = "diagnostics")]
                branches: 0,
            },
            storage,
        }
    }

    #[inline]
    pub(crate) fn view(&mut self, options: BuddyOptions) -> View<'_, B::Code> {
        View {
            control: &mut self.control,
            tables: self.storage.tables(),
            options,
        }
    }

    pub(crate) fn root_count(&self) -> usize {
        self.control.index.count()
    }

    pub(crate) fn blocks(&self) -> usize {
        self.control.blocks
    }

    pub(crate) fn retained(&self) -> usize {
        self.control.retained
    }

    pub(crate) fn control_bytes(&self) -> usize {
        size_of::<Control>()
    }

    pub(crate) fn reserved(&self) -> usize {
        self.storage.reserved()
    }

    pub(crate) fn recover(&mut self) -> B::Input {
        self.storage.recover()
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn checks(&self) -> usize {
        self.control.checks
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn branches(&self) -> usize {
        self.control.branches
    }
}

impl<C: Links> View<'_, C> {
    #[inline(always)]
    fn lookup(&mut self, key: usize) -> Option<usize> {
        if self.tables.roots.len() == 1 {
            return (self.control.index.count() == 1 && self.tables.index.keys[0] == key)
                .then_some(0);
        }
        let (slot, _steps) = self.control.index.lookup(&self.tables.index, key);
        #[cfg(feature = "diagnostics")]
        {
            let c = &mut *self.control;
            if c.branches.checked_add(_steps as usize).is_none() {
                c.exceeded |= 2;
            }
            c.branches = c.branches.saturating_add(_steps as usize);
        }
        slot
    }

    // The breadth-first bit is set iff this complete block is on its list.
    #[inline]
    fn bit(&self, root: usize, order: u32, offset: usize) -> (usize, u8) {
        Self::bitmap_bit(root * self.tables.stride, self.position(order, offset) - 1)
    }

    #[inline]
    fn position(&self, order: u32, offset: usize) -> usize {
        // The root bit is disjoint from the in-root offset. Shift both
        // together to obtain the one-based tree position.
        ((1usize << self.options.root_order) | offset) >> order
    }

    #[inline]
    fn bitmap_bit(row: usize, bit: usize) -> (usize, u8) {
        (row + bit / 8, 1 << (bit % 8))
    }

    #[inline]
    fn relative(&self, order: u32) -> usize {
        (order - self.options.min_order) as usize
    }

    #[inline]
    fn encode(&self, root: usize, offset: usize, pointer: NonNull<u8>) -> C {
        let min = self.options.min_order;
        let leaf = (root << (self.options.root_order - min)) | (offset >> min);
        C::encode(pointer, leaf)
    }

    // Compact neighbours can belong to other roots. Validate an exact linked
    // block before deriving a pointer from *its own* lease, never the integer.
    #[inline]
    fn decode(&self, leaf: usize, order: u32) -> Option<(usize, NonNull<u8>)> {
        let depth = self.options.root_order - self.options.min_order;
        let root = leaf >> depth;
        let offset = (leaf & ((1 << depth) - 1)) << self.options.min_order;
        let base = self.tables.roots.get(root)?.as_ref()?.base();
        let (byte, mask) = self.bit(root, order, offset);
        if !offset.is_multiple_of(1 << order) || self.tables.maps[byte] & mask == 0 {
            return None;
        }
        // SAFETY: The low depth bits select an in-range leaf of this active
        // lease, and alignment plus the membership bit prove the whole block.
        Some((root, unsafe { base.add(offset) }))
    }

    #[inline]
    fn neighbor(&self, link: C, order: u32) -> Option<NonNull<Node<C>>> {
        match link.location()? {
            Location::Pointer(pointer) => Some(pointer.cast()),
            Location::Leaf(leaf) => self.decode(leaf, order).map(|(_, p)| p.cast()),
        }
    }

    #[inline(always)]
    fn head(&mut self, order: u32) -> Option<(usize, NonNull<u8>)> {
        match self.tables.heads[self.relative(order)].location()? {
            Location::Pointer(pointer) => {
                let root = self.lookup(pointer.addr().get() >> self.options.root_order)?;
                Some((root, pointer))
            }
            Location::Leaf(leaf) => self.decode(leaf, order),
        }
    }

    #[inline(always)]
    fn push(&mut self, root: usize, order: u32, pointer: NonNull<u8>) {
        let offset = pointer.addr().get() & ((1usize << self.options.root_order) - 1);
        let (byte, mask) = self.bit(root, order, offset);
        let j = self.relative(order);
        let link = self.encode(root, offset, pointer);
        let next = self.tables.heads[j];
        // SAFETY: The caller just acquired exclusive free storage of at least
        // two aligned links. The old head, if present, is still linked (C3,C7).
        unsafe {
            pointer.cast::<Node<C>>().write(Node {
                next,
                prev: C::NONE,
            });
            if let Some(old) = self.neighbor(next, order) {
                (*old.as_ptr()).prev = link;
            }
        }
        self.tables.heads[j] = link;
        self.control.nonempty |= 1 << j;
        self.tables.maps[byte] |= mask;
    }

    #[inline(always)]
    fn unlink(&mut self, member: (usize, u8), order: u32, pointer: NonNull<u8>, is_head: bool) {
        let (byte, mask) = member;
        let j = self.relative(order);
        // SAFETY: Only a linked head or a buddy with its exact member bit set
        // reaches here. Its neighbours remain free and independently owned
        // until their links have been updated (C3,C7,C11).
        unsafe {
            let links = pointer.cast::<Node<C>>().read();
            let prev = if is_head { C::NONE } else { links.prev };
            if let Some(before) = self.neighbor(prev, order) {
                (*before.as_ptr()).next = links.next;
            } else {
                self.tables.heads[j] = links.next;
                if links.next == C::NONE {
                    self.control.nonempty &= !(1 << j);
                }
            }
            if let Some(after) = self.neighbor(links.next, order) {
                (*after.as_ptr()).prev = prev;
            }
        }
        self.tables.maps[byte] &= !mask;
    }

    pub(crate) fn publish(&mut self, extent: Extent) -> Result<(), Extent> {
        let order = self.options.root_order;
        let base = extent.base();
        let size = 1usize << order;
        if extent.len() < size || !base.addr().get().is_multiple_of(size) {
            return Err(extent);
        }
        let Some(retained) = self.control.retained.checked_add(extent.len()) else {
            return Err(extent);
        };
        let Some(i) = self
            .control
            .index
            .insert(&mut self.tables.index, base.addr().get() >> order)
        else {
            return Err(extent);
        };
        self.tables.roots[i] = Some(extent);
        self.control.retained = retained;
        self.push(i, order, base);
        Ok(())
    }

    #[inline]
    pub(crate) fn choices(&self, target: u32) -> usize {
        self.control.nonempty >> self.relative(target)
    }

    // Fuse the short-lived column view into its caller so fixed array
    // lengths and stride remain constants rather than a spilled slice bundle.
    #[inline(always)]
    pub(crate) fn allocate(&mut self, target: u32) -> Result<Option<NonNull<u8>>, AllocError> {
        let choices = self.choices(target);
        if choices == 0 {
            return Ok(None);
        }
        let mut order = target + choices.trailing_zeros();
        let (i, block) = self.head(order).ok_or(AllocError::corrupt_state())?;
        let offset = block.addr().get() & ((1usize << self.options.root_order) - 1);
        let row = i * self.tables.stride;
        let mut position = self.position(order, offset);
        self.unlink(Self::bitmap_bit(row, position - 1), order, block, true);
        // Each split publishes exactly one node into a previously empty
        // order. Fill the whole contiguous range of mask bits once.
        if order > target {
            let mut level = self.relative(order);
            let mut half = 1usize << order;
            self.control.nonempty |= (1usize << level) - (1usize << self.relative(target));
            while order > target {
                order -= 1;
                level -= 1;
                half >>= 1;
                position <<= 1;
                // SAFETY: This aligned right half is inside the isolated
                // block. Lowest-bit selection guarantees no old neighbour.
                let right = unsafe { block.add(half) };
                // SAFETY: Geometry fits two aligned links in every block.
                unsafe {
                    right.cast::<Node<C>>().write(Node {
                        next: C::NONE,
                        prev: C::NONE,
                    });
                }
                self.tables.heads[level] = self.encode(i, offset + half, right);
                // The left child has one-based position 2p, so the right
                // child's zero-based bit is also 2p.
                let (byte, mask) = Self::bitmap_bit(row, position);
                self.tables.maps[byte] |= mask;
            }
        }
        // Geometry checked total capacity; each live owner uses >= one byte.
        #[cfg(feature = "diagnostic-events")]
        self.control.changes[0].add(choices.trailing_zeros() as usize);
        self.control.blocks += 1;
        self.tables.live[i] += 1;
        Ok(Some(block))
    }

    // C5, not the membership map, proves exact allocation identity. A set bit
    // would contradict it: this whole block would still be on a free list.
    pub(crate) fn live_block(&mut self, address: usize, order: u32) -> Option<NonNull<u8>> {
        let max = self.options.root_order;
        if !(self.options.min_order..=max).contains(&order) || self.control.blocks == 0 {
            return None;
        }
        let i = self.lookup(address >> max)?;
        let extent = self.tables.roots.get(i)?.as_ref()?;
        let base = extent.base();
        let start = base.addr().get();
        let root = 1usize << max;
        let block = 1usize << order;
        // The root comparison below proves offset == address - start.
        // It is smaller than root and a multiple of block, which divides
        // root, so offset + block <= root without two checked operations.
        let offset = address & (root - 1);
        if self.tables.live[i] == 0
            || start != address & !(root - 1)
            || extent.len() < root
            || !offset.is_multiple_of(block)
        {
            return None;
        }
        let (byte, mask) = self.bit(i, order, offset);
        if self.tables.maps[byte] & mask != 0 {
            return None;
        }
        // SAFETY: The lease covers the entire block, even if the caller
        // supplied a pointer reborrowed for only the old layout (C11).
        Some(unsafe { base.add(offset) })
    }

    // Fuse the short-lived column view into its caller so fixed array
    // lengths and stride remain constants rather than a spilled slice bundle.
    #[inline(always)]
    pub(crate) fn release(&mut self, address: usize, mut order: u32) {
        let max = self.options.root_order;
        let Some(i) = self.lookup(address >> max) else {
            return;
        };
        let Some(extent) = self.tables.roots[i].as_ref() else {
            return;
        };
        let base = extent.base();
        let mut offset = address - base.addr().get();
        let mut width = 1usize << order;
        if self.tables.live[i] == 0 || !offset.is_multiple_of(width) {
            return;
        }
        #[cfg(feature = "diagnostic-events")]
        let initial = order;
        let row = i * self.tables.stride;
        let mut position = self.position(order, offset);
        while order < max {
            // Below the root, paired one-based positions differ in the
            // low bit; their parent is the position shifted right once.
            let (byte, mask) = Self::bitmap_bit(row, (position ^ 1) - 1);
            #[cfg(feature = "diagnostics")]
            {
                self.control.exceeded |= u8::from(self.control.checks == usize::MAX);
                self.control.checks = self.control.checks.saturating_add(1);
            }
            if self.tables.maps[byte] & mask == 0 {
                break;
            }
            if self.control.blocks == 1 {
                // This is the last allocation in the *entire* instance.
                // Eager coalescing leaves every other root fully free;
                // below root order only this block's siblings are linked,
                // exactly one at each level. The bit was checked above.
                // No neighbour can need patching or even inspecting.
                let level = self.relative(order);
                self.tables.heads[level] = C::NONE;
                self.control.nonempty &= !(1usize << level);
                self.tables.maps[byte] &= !mask;
            } else {
                // SAFETY: XOR changes one in-root bit. Membership proves that
                // the other half is linked and its node is initialized (C7,C11).
                let other = unsafe { base.add(offset ^ width) };
                self.unlink((byte, mask), order, other, false);
            }
            offset &= !width;
            position >>= 1;
            width <<= 1;
            order += 1;
        }
        // SAFETY: Each merge retained the lower in-root offset.
        self.push(i, order, unsafe { base.add(offset) });
        self.tables.live[i] -= 1;
        #[cfg(feature = "diagnostic-events")]
        self.control.changes[1].add((order - initial) as usize);
        self.control.blocks -= 1;
    }

    pub(crate) fn take_empty(&mut self) -> Result<Option<Extent>, AllocError> {
        let max = self.options.root_order;
        if self.tables.heads[self.relative(max)] == C::NONE {
            return Ok(None);
        }
        let (i, head) = self.head(max).ok_or(AllocError::corrupt_state())?;
        let extent = self.tables.roots[i]
            .as_ref()
            .ok_or(AllocError::corrupt_state())?;
        if self.tables.live[i] != 0
            || self.tables.maps[i * self.tables.stride] & 1 == 0
            || extent.base() != head
        {
            return Err(AllocError::corrupt_state());
        }
        let key = head.addr().get() >> max;
        if self.control.index.remove(&mut self.tables.index, key) != Some(i) {
            return Err(AllocError::corrupt_state());
        }
        self.control.retained -= extent.len();
        self.unlink(self.bit(i, max, 0), max, head, true);
        Ok(self.tables.roots[i].take())
    }
}

#[cfg(test)]
impl<C: Links> View<'_, C> {
    // Test-only exhaustive audit. Real growth, free and trim never scan roots.
    pub(crate) fn audit(&mut self, owners: &[Option<LiveBlock>]) {
        let max = self.options.root_order;
        let min = self.options.min_order;
        let leaves = 1 << (max - min);
        let n = self.tables.roots.len();
        let mut covered = [false; 128];
        let mut expected = [0u8; 128];
        let mut counts = [0usize; 8];
        let mut mask = 0;
        assert!(leaves * n <= covered.len() && self.tables.maps.len() <= expected.len());
        for owner in owners {
            let block = owner.as_ref().expect("live prefix");
            let pointer = block.pointer();
            let size = block.request().layout().size();
            let address = pointer.addr().get();
            let root = self.lookup(address >> max).expect("indexed live owner");
            let first = root * leaves + ((address & ((1 << max) - 1)) >> min);
            assert!(address.is_multiple_of(size));
            counts[root] += 1;
            for leaf in &mut covered[first..first + (size >> min)] {
                assert!(!*leaf);
                *leaf = true;
            }
        }
        for order in min..=max {
            let j = self.relative(order);
            let mut link = self.tables.heads[j];
            let mut previous = C::NONE;
            while link != C::NONE {
                mask |= 1 << j;
                let p = self.neighbor(link, order).expect("member");
                let address = p.addr().get();
                let root = self.lookup(address >> max).expect("indexed free node");
                let offset = address & ((1 << max) - 1);
                assert!(offset.is_multiple_of(1 << order));
                let first = root * leaves + (offset >> min);
                for leaf in &mut covered[first..first + (1 << (order - min))] {
                    assert!(!*leaf, "overlap or duplicate link");
                    *leaf = true;
                }
                let (byte, bit) = self.bit(root, order, offset);
                expected[byte] |= bit;
                if order < max {
                    let (peer, bit) = self.bit(root, order, offset ^ (1 << order));
                    assert_eq!(self.tables.maps[peer] & bit, 0, "unmerged peers");
                }
                // SAFETY: A linked node in the uniquely borrowed test state
                // is free, initialized and cannot change while inspected.
                let node = unsafe { p.read() };
                assert!(node.prev == previous);
                previous = link;
                link = node.next;
            }
        }
        assert_eq!(mask, self.control.nonempty);
        assert_eq!(self.tables.maps, &expected[..self.tables.maps.len()]);
        assert_eq!(self.tables.live, &counts[..n]);
        assert_eq!(self.control.blocks, owners.len());
        let mut roots = 0;
        let mut retained = 0;
        for i in 0..n {
            let active = self.tables.roots[i].as_ref().map(|e| (e.base(), e.len()));
            assert!(
                covered[i * leaves..(i + 1) * leaves]
                    .iter()
                    .all(|&v| v == active.is_some())
            );
            if let Some((base, len)) = active {
                assert_eq!(self.lookup(base.addr().get() >> max), Some(i));
                retained += len;
                roots += 1;
            }
        }
        assert_eq!(self.control.index.count(), roots);
        assert_eq!(self.control.retained, retained);
    }

    pub(crate) fn spoil_next_empty(&mut self) {
        let max = self.options.root_order;
        let (_, head) = self.head(max).expect("first empty root");
        // SAFETY: A real root head was located while exclusively borrowed.
        let next = unsafe { head.cast::<Node<C>>().read() }.next;
        let peer = self.neighbor(next, max).expect("second empty root");
        let i = self.lookup(peer.addr().get() >> max).expect("second slot");
        self.tables.maps[i * self.tables.stride] &= !1;
    }
}

#[cfg(feature = "inspect-ext")]
impl<C: Links> View<'_, C> {
    pub(crate) fn export(&self, out: &mut InspectOutput<'_>, node: InspectNodeIndex) {
        use crate::diag::{
            BRANCHES, CHECKS, FREE_BLOCKS, FREE_BYTES, LARGEST_BLOCK, MERGES, SPLITS,
        };
        use allocx_core::diagnostics::{Reading, Window};

        #[cfg(not(all(feature = "diagnostic-events", feature = "diagnostics")))]
        use allocx_core::diagnostics::Reason;

        let mask = self.control.nonempty;
        let largest = if mask == 0 {
            0
        } else {
            1usize << (mask.ilog2() + self.options.min_order)
        };
        out.record(node, &LARGEST_BLOCK, Reading::Exact(largest), Window::Node);
        #[cfg(feature = "diagnostic-events")]
        let events = self.control.changes.map(Into::into);
        #[cfg(not(feature = "diagnostic-events"))]
        let events = [Reading::Unavailable(Reason::Disabled); 2];
        #[cfg(feature = "diagnostics")]
        let work = [(self.control.checks, 1), (self.control.branches, 2)].map(|(v, bit)| {
            if self.control.exceeded & bit != 0 {
                Reading::Saturated
            } else {
                Reading::Exact(v)
            }
        });
        #[cfg(not(feature = "diagnostics"))]
        let work = [Reading::Unavailable(Reason::Disabled); 2];
        for (def, value) in [&SPLITS, &MERGES, &CHECKS, &BRANCHES]
            .into_iter()
            .zip(events.into_iter().chain(work))
        {
            out.record(node, def, value, Window::Node);
        }
        if out.requested(&FREE_BLOCKS, true) || out.requested(&FREE_BYTES, true) {
            self.scan(out, node);
        }
    }

    #[inline(never)]
    fn scan(&self, out: &mut InspectOutput<'_>, node: InspectNodeIndex) {
        use crate::diag::{FREE_BLOCKS, FREE_BYTES};
        use allocx_core::diagnostics::{
            Cost, Coverage, Reading::Exact, Window::Node as NodeWindow,
        };
        let min = self.options.min_order;
        let top = self.options.root_order;
        let n = (top - min + 1) as usize;
        let bytes = (min..=top).try_fold(0usize, |sum, j| {
            let width = 1usize << (top - j);
            sum.checked_add((2 * width - 2) / 8 - (width - 1) / 8 + 1)
        });
        let cost = bytes
            .and_then(|b| b.checked_mul(self.control.index.count()))
            .and_then(|b| b.checked_add(self.tables.roots.len()))
            .map_or(Cost::Unbounded, Cost::Scan);
        let mut counts = [0usize; usize::BITS as usize];
        let mut total = None;
        for (def, k) in [(&FREE_BLOCKS, n), (&FREE_BYTES, 1)] {
            let Some(batch) = out.prepare(
                node,
                def,
                k,
                if total.is_some() { Cost::Scan(0) } else { cost },
            ) else {
                continue;
            };
            let bytes = *total.get_or_insert_with(|| {
                let mut sum = 0;
                // Each breadth-first level is a contiguous bit interval.
                for (root, owner) in self.tables.roots.iter().enumerate() {
                    if owner.is_none() {
                        continue;
                    }
                    let start = root * self.tables.stride;
                    for (j, item) in (min..=top).zip(&mut counts) {
                        let width = 1usize << (top - j);
                        let (lo, hi) = (width - 1, 2 * width - 2);
                        let mut hits = 0usize;
                        for b in lo / 8..=hi / 8 {
                            let mut v = self.tables.maps[start + b];
                            if b == lo / 8 {
                                v &= u8::MAX << (lo % 8);
                            }
                            if b == hi / 8 {
                                v &= u8::MAX >> (7 - hi % 8);
                            }
                            hits += v.count_ones() as usize;
                        }
                        *item += hits;
                        // Disjoint free members fit within checked total capacity.
                        sum += hits << j;
                    }
                }
                sum
            });
            if def == &FREE_BLOCKS {
                batch.counts(min as usize, &counts[..n], NodeWindow, Coverage::Whole);
            } else {
                batch.scalar(Exact(bytes), NodeWindow);
            }
        }
    }
}
