use core::ptr::NonNull;

use allocx_core::{AllocError, AllocRequest, LiveBlock};
#[cfg(feature = "inspect-ext")]
use allocx_core::{InspectNodeIndex, InspectOutput};
use allocx_index::{Queues, Radix};
use allocx_source::Extent;

use crate::{
    policy::{Candidate, Frame, Mark, Slot, TailPolicy},
    support::Chunk,
};

pub(super) struct State<P: TailPolicy, const N: usize> {
    tail: P::Storage,
    chunks: [Option<Chunk>; N],
    #[cfg(feature = "diagnostic-events")]
    requests: Option<usize>,
    index: Radix<N>,
    stack: Queues<N, 1>,
    empty: Queues<N, 2>,
    used: usize,
    capacity: usize,
    retained: usize,
    live: usize,
}

impl<P: TailPolicy, const N: usize> State<P, N> {
    pub(super) fn empty() -> Self {
        Self {
            tail: P::Storage::default(),
            chunks: [const { None }; N],
            #[cfg(feature = "diagnostic-events")]
            requests: Some(0),
            index: Radix::empty(),
            stack: Queues::empty(),
            empty: Queues::empty(),
            used: 0,
            capacity: 0,
            retained: 0,
            live: 0,
        }
    }

    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(super) fn used(&self) -> usize {
        self.used
    }

    pub(super) fn live_blocks(&self) -> usize {
        self.live
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.retained
    }

    pub(super) fn chunk_count(&self) -> usize {
        self.index.count()
    }

    pub(super) fn invalidate_candidate(&mut self) {
        self.tail.set(None);
    }

    pub(super) fn publish(&mut self, extent: Extent, shift: Option<u32>) -> Result<(), Extent> {
        let capacity = shift.map_or(extent.len(), |k| 1usize << k);
        let key = shift.map_or(0, |k| extent.base().addr().get() >> k);
        if capacity > extent.len()
            || shift.is_some() && !extent.base().addr().get().is_multiple_of(capacity)
        {
            return Err(extent);
        }
        let Some(retained) = self.retained.checked_add(extent.len()) else {
            return Err(extent);
        };
        let Some(i) = self.index.insert(key) else {
            return Err(extent);
        };
        self.chunks[i] = Some(Chunk::new(extent, capacity));
        self.capacity += capacity;
        self.retained = retained;
        self.empty.push(Chunk::spare_index(), i);
        Ok(())
    }

    pub(super) fn allocate(
        &mut self,
        request: AllocRequest,
        recycle: bool,
        depth: usize,
    ) -> Option<NonNull<u8>> {
        let top = self.stack.front(0).and_then(|i| {
            let chunk = self.chunks[i].as_ref()?;
            chunk.fit(chunk.cursor(), request).map(|fit| (i, fit))
        });
        let (i, (pointer, end)) = if let Some(found) = top {
            found
        } else {
            let i = self.empty.front(Chunk::spare_index()).or_else(|| {
                if recycle {
                    self.empty.front(Chunk::empty_index())
                } else {
                    None
                }
            })?;
            let chunk = self.chunks[i].as_mut()?;
            let fit = chunk.fit(0, request)?;
            self.used -= chunk.cursor();
            chunk.set_cursor(0);
            #[cfg(feature = "diagnostic-events")]
            chunk.set_padding(Some(0));
            self.stack.push(0, i);
            (i, fit)
        };
        let chunk = self.chunks[i].as_mut()?;
        self.empty.detach(i);
        self.tail.set(Some(Candidate {
            slot: i,
            depth,
            before: chunk.cursor(),
            start: end - request.layout().size(),
            request,
        }));
        #[cfg(feature = "diagnostic-events")]
        {
            let n = request.layout().size();
            self.requests = self.requests.and_then(|v| v.checked_add(n));
            chunk.set_padding(
                chunk
                    .padding()
                    .and_then(|v| v.checked_add(end - n - chunk.cursor())),
            );
        }
        self.used += end - chunk.cursor();
        chunk.set_cursor(end);
        chunk.set_live(chunk.live() + 1);
        self.live += 1;
        Some(pointer)
    }

    fn matching_tail(
        &self,
        frame: Frame<'_>,
        address: usize,
        request: AllocRequest,
    ) -> Result<Option<Candidate>, AllocError> {
        let Some(tail) = self.tail.get() else {
            return Ok(None);
        };
        if tail.depth != frame.depth() || tail.request != request {
            return Ok(None);
        }
        let chunk = self.chunks[tail.slot]
            .as_ref()
            .ok_or(AllocError::corrupt_state())?;
        if chunk.extent().base().addr().get().checked_add(tail.start) != Some(address) {
            return Ok(None);
        }
        if self.stack.front(0) != Some(tail.slot)
            || tail.before < frame.floor(tail.slot)
            || tail.before > tail.start
            || tail.start.checked_add(tail.request.layout().size()) != Some(chunk.cursor())
            || chunk.cursor() > chunk.capacity()
            || chunk.live() == 0
            || self.used < chunk.cursor()
        {
            return Err(AllocError::corrupt_state());
        }
        Ok(Some(tail))
    }

    pub(super) fn resize_tail(
        &mut self,
        frame: Frame<'_>,
        block: &LiveBlock,
        new: AllocRequest,
    ) -> Result<Option<NonNull<u8>>, AllocError> {
        let address = block.pointer().addr().get();
        let old = block.request();
        let Some(tail) = self.matching_tail(frame, address, old)? else {
            return Ok(None);
        };
        let chunk = self.chunks[tail.slot]
            .as_mut()
            .ok_or(AllocError::corrupt_state())?;
        let Some(end) = tail.start.checked_add(new.layout().size()) else {
            return Ok(None);
        };
        if end > chunk.capacity() || !address.is_multiple_of(new.layout().align()) {
            return Ok(None);
        }
        let used = self
            .used
            .checked_sub(chunk.cursor())
            .and_then(|rest| rest.checked_add(end))
            .ok_or(AllocError::corrupt_state())?;
        // SAFETY: Derive the whole new allocation from the retained lease,
        // not from a possible reborrow covering only the old range. The
        // same-offset mappings remain in place without reading padding (C8).
        let pointer = unsafe { chunk.extent().base().add(tail.start) };
        self.tail.set(Some(Candidate {
            request: new,
            ..tail
        }));
        #[cfg(feature = "diagnostic-events")]
        {
            self.requests = self
                .requests
                .and_then(|v| v.checked_sub(old.layout().size()))
                .and_then(|v| v.checked_add(new.layout().size()));
        }
        chunk.set_cursor(end);
        self.used = used;
        Ok(Some(pointer))
    }

    pub(super) fn release(
        &mut self,
        address: usize,
        request: AllocRequest,
        shift: Option<u32>,
        frame: Frame<'_>,
    ) {
        let key = shift.map_or(0, |k| address >> k);
        let Some(i) = self.index.find(key) else {
            return;
        };
        if let Ok(Some(tail)) = self.matching_tail(frame, address, request)
            && tail.slot == i
        {
            self.tail.set(None);
            if P::RECLAIM
                && let Some(chunk) = self.chunks[i].as_mut()
            {
                self.used -= chunk.cursor() - tail.before;
                #[cfg(feature = "diagnostic-events")]
                chunk.set_padding(
                    chunk
                        .padding()
                        .and_then(|p| p.checked_sub(tail.start - tail.before)),
                );
                chunk.set_cursor(tail.before);
            }
        }
        let Some(chunk) = self.chunks[i].as_mut() else {
            return;
        };
        if chunk.live() == 0 {
            return;
        }
        #[cfg(feature = "diagnostic-events")]
        {
            self.requests = self
                .requests
                .and_then(|v| v.checked_sub(request.layout().size()));
        }
        chunk.set_live(chunk.live() - 1);
        self.live -= 1;
        if chunk.live() == 0 {
            self.empty.push(Chunk::empty_index(), i);
        }
    }

    pub(super) fn mark(&mut self) -> Mark {
        self.tail.set(None);
        let top = self.stack.front(0);
        let cursor = top
            .and_then(|i| self.chunks[i].as_ref())
            .map_or(0, |c| c.cursor());
        Mark {
            #[cfg(feature = "diagnostic-events")]
            padding: top
                .and_then(|i| self.chunks[i].as_ref())
                .map_or(Some(0), |c| c.padding()),
            top,
            cursor,
            used: self.used,
        }
    }

    pub(super) fn rewind(&mut self, mark: &Mark) {
        self.tail.set(None);
        while let Some(i) = self.stack.front(0) {
            let Some(chunk) = self.chunks[i].as_mut() else {
                return;
            };
            if Some(i) == mark.top {
                chunk.set_cursor(mark.cursor);
                #[cfg(feature = "diagnostic-events")]
                chunk.set_padding(mark.padding);
                break;
            }
            if chunk.live() != 0 {
                return;
            }
            chunk.set_cursor(0);
            #[cfg(feature = "diagnostic-events")]
            chunk.set_padding(Some(0));
            self.stack.detach(i);
            self.empty.push(Chunk::spare_index(), i);
        }
        self.used = mark.used;
    }

    pub(super) fn take_empty(&mut self, shift: Option<u32>) -> Result<Option<Extent>, AllocError> {
        let Some(i) = self
            .empty
            .front(Chunk::spare_index())
            .or_else(|| self.empty.front(Chunk::empty_index()))
        else {
            return Ok(None);
        };
        let chunk = self.chunks[i].as_ref().ok_or(AllocError::corrupt_state())?;
        let key = shift.map_or(0, |k| chunk.extent().base().addr().get() >> k);
        if chunk.live() != 0
            || self.index.find(key) != Some(i)
            || self.tail.get().is_some_and(|tail| tail.slot == i)
        {
            return Err(AllocError::corrupt_state());
        }
        self.used -= chunk.cursor();
        self.capacity -= chunk.capacity();
        self.retained -= chunk.extent().len();
        self.stack.detach(i);
        self.empty.detach(i);
        self.index.remove(key);
        Ok(self.chunks[i].take().map(|chunk| chunk.into_extent()))
    }

    #[cfg(feature = "inspect-ext")]
    pub(super) fn inspect_detail(&self, output: &mut InspectOutput<'_>, node: InspectNodeIndex) {
        use crate::support::diag::{CAPACITY, DEAD, PADDING, REQUESTED, USED};
        use allocx_core::diagnostics::{
            Reading::{self, Exact},
            Window::Node,
        };

        output.record(node, &USED, Exact(self.used), Node);
        output.record(node, &CAPACITY, Exact(self.capacity), Node);
        #[cfg(feature = "diagnostic-events")]
        {
            use allocx_core::diagnostics::Cost;

            output.record(node, &REQUESTED, Reading::checked(self.requests), Node);
            let mut total = None;
            for def in [&PADDING, &DEAD] {
                if let Some(batch) = output.prepare(
                    node,
                    def,
                    1,
                    Cost::Scan(if total.is_some() { 0 } else { N }),
                ) {
                    let padding = *total.get_or_insert_with(|| {
                        self.chunks
                            .iter()
                            .flatten()
                            .try_fold(0usize, |sum, chunk| sum.checked_add(chunk.padding()?))
                    });
                    let result = if def == &PADDING {
                        padding
                    } else {
                        padding.and_then(|value| {
                            self.used.checked_sub(value)?.checked_sub(self.requests?)
                        })
                    };
                    batch.scalar(Reading::checked(result), Node);
                }
            }
        }
        #[cfg(not(feature = "diagnostic-events"))]
        {
            use allocx_core::diagnostics::Reason;
            for def in [&PADDING, &DEAD, &REQUESTED] {
                if output.requested(def, def != &REQUESTED) {
                    output.record(node, def, Reading::Unavailable(Reason::Disabled), Node);
                }
            }
        }
    }
}
