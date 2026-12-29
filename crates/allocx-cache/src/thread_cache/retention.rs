//! One context owns these cells exclusively, even while its table is being drained.
//! No mutable table reference survives a call to the upstream.

use core::{cell::Cell, ptr::NonNull, sync::atomic::AtomicUsize};

use allocx_core::{
    AllocError, AllocRequest, BlockGuard, BudgetCharge, BudgetError, BudgetHold, ExactBase,
    Inspect, InspectNodeIndex, InspectOutput, LiveBlock, Release, Unmetered,
};

use super::{
    budget::{CacheBudget, CacheMetadata, CachePolicy, Ledger},
    class::{HeaderState, ThreadCacheClass, ThreadCacheHeader},
    counters::{CacheSnapshot, ClassInstrumentation, Counters},
};

#[cfg(test)]
use super::counters::NoClassEvents;

/// Maximum class visits and actual block releases in a maintenance step.
#[derive(Clone, Copy, Debug)]
pub struct WorkBudget {
    /// Number of class tables that may be visited (one batch of credits per table).
    pub classes: usize,
    /// Number of backing blocks that may be returned.
    pub blocks: usize,
}

/// Completed local work. Bytes include class headers; credits are counted separately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrainReport {
    /// Number of blocks returned to the upstream.
    pub blocks: usize,
    /// Normalized bytes actually returned to the upstream.
    pub bytes: usize,
    /// Previously unused ticket bytes refunded.
    pub credit_bytes: usize,
    /// This registration now holds neither blocks nor empty credits.
    pub complete: bool,
}

pub(super) struct Local<const C: usize, const S: usize> {
    entries: [[Cell<Option<ExactBase>>; S]; C],
    counts: [Cell<usize>; C],
    credits: [Cell<usize>; C],
    blocks: Cell<usize>,
    unused: Cell<usize>,
    cursor: Cell<usize>,
    seen: Cell<usize>,
    poisoned: Cell<bool>,
}

pub(super) struct Retention<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata = Unmetered,
> {
    upstream: &'static A,
    classes: [ThreadCacheClass; C],
    policy: CachePolicy,
    metadata: P,
    ledger: Ledger<C>,
    metrics: Counters<C>,
}

impl<const C: usize, const S: usize> Local<C, S> {
    pub(super) const fn new() -> Self {
        Self {
            entries: [const { [const { Cell::new(None) }; S] }; C],
            counts: [const { Cell::new(0) }; C],
            credits: [const { Cell::new(0) }; C],
            blocks: Cell::new(0),
            unused: Cell::new(0),
            cursor: Cell::new(0),
            seen: Cell::new(0),
            poisoned: Cell::new(false),
        }
    }

    pub(super) fn start(&self, epoch: usize) {
        self.seen.set(epoch);
        self.cursor.set(0);
    }

    pub(super) fn poisoned(&self) -> bool {
        self.poisoned.get()
    }

    pub(super) fn count(&self) -> usize {
        self.blocks.get()
    }

    fn empty(&self) -> bool {
        self.blocks.get() == 0 && self.unused.get() == 0
    }

    fn pop(&self, class: usize) -> Option<ExactBase> {
        let index = self.counts[class].get().checked_sub(1)?;
        let base = self.entries[class][index].take()?;
        self.counts[class].set(index);
        self.blocks.set(self.blocks.get() - 1);
        Some(base)
    }

    // Slot capacity is checked before admission or prefetch. No other actor may
    // modify this class until after the operation releases its exclusive phase.
    fn push(&self, class: usize, base: ExactBase) {
        let index = self.counts[class].get();
        self.entries[class][index].set(Some(base));
        self.counts[class].set(index + 1);
        self.blocks.set(self.blocks.get() + 1);
    }

    fn add_credits(&self, class: usize, count: usize) {
        self.credits[class].set(self.credits[class].get() + count);
        self.unused.set(self.unused.get() + count);
    }

    fn take_credits(&self, class: usize, count: usize) {
        self.credits[class].set(self.credits[class].get() - count);
        self.unused.set(self.unused.get() - count);
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata>
    Retention<A, C, S, P>
{
    pub(super) fn with_metadata(
        upstream: &'static A,
        classes: [ThreadCacheClass; C],
        budget: Option<CacheBudget<C>>,
        policy: CachePolicy,
        metadata: P,
    ) -> Self {
        Self {
            upstream,
            classes,
            policy,
            metadata,
            ledger: Ledger::new(budget, || AtomicUsize::new(0)),
            metrics: Counters::new(),
        }
    }

    unsafe fn release_normalized(&self, base: ExactBase, class: ThreadCacheClass) {
        // SAFETY: The exact normalized block has left the cache or was
        // returned directly by its sole live user.
        unsafe {
            self.upstream
                .release(base.into_live(class.storage_request()))
        };
        // SAFETY: This prefix was admitted before obtaining this backing block.
        unsafe {
            self.metadata
                .release(BudgetCharge::metadata(class.prefix()))
        };
    }

    pub(super) fn snapshot(&self) -> CacheSnapshot<C> {
        self.metrics.snapshot(&self.ledger)
    }

    pub(super) fn inspect(
        &self,
        output: &mut InspectOutput<'_>,
        parent: Option<InspectNodeIndex>,
        _events: &impl ClassInstrumentation<C>,
    ) where
        A: Inspect,
    {
        let snap = self.snapshot();
        if let Some(node) = self.metrics.inspect(&snap, output, parent) {
            #[cfg(feature = "inspect-ext")]
            if output.diagnostic_report().is_some() {
                Counters::<C>::export(_events, &self.classes, &snap, output, node);
            }
            self.upstream.inspect(output, Some(node));
        }
    }

    pub(super) fn counters(&self) -> &Counters<C> {
        &self.metrics
    }

    #[cfg(feature = "managed-retire")]
    pub(super) fn managed(&self) -> bool {
        self.policy.managed()
    }

    pub(super) fn request_reclaim(&self) -> usize {
        self.ledger.request_reclaim()
    }

    pub(super) fn epoch(&self) -> usize {
        self.ledger.epoch()
    }

    fn maintenance_due(&self, local: &Local<C, S>) -> bool {
        let epoch = self.ledger.epoch();
        epoch == usize::MAX || epoch != local.seen.get() || self.ledger.pressure()
    }

    fn maintain(&self, local: &Local<C, S>) {
        if self.maintenance_due(local) {
            self.poll(
                local,
                WorkBudget {
                    classes: self.policy.flush_batch(),
                    blocks: self.policy.flush_batch(),
                },
            );
        }
    }

    pub(super) fn poll(&self, local: &Local<C, S>, budget: WorkBudget) -> DrainReport {
        if self.maintenance_due(local) {
            self.drain(local, budget)
        } else {
            DrainReport {
                complete: local.empty(),
                ..DrainReport::default()
            }
        }
    }

    // A flush spends at most one class sweep and at most 'blocks' synchronous releases.
    // The automatic caller can give up once pressure clears; idle and retire use flush_all.
    pub(super) fn drain(&self, local: &Local<C, S>, budget: WorkBudget) -> DrainReport {
        let mut report = DrainReport::default();
        if budget.blocks != 0 {
            for _ in 0..budget.classes.min(C) {
                if local.empty() || local.poisoned() || report.blocks == budget.blocks {
                    break;
                }
                let i = local.cursor.get();
                local.cursor.set(if i + 1 == C { 0 } else { i + 1 });
                let request = self.classes[i].storage_request();
                let bytes = request.layout().size();
                let count = local.credits[i].get();
                if count != 0 {
                    let refund = count * bytes;
                    local.take_credits(i, count);
                    self.metrics.take_credit(refund);
                    self.ledger.refund(i, refund);
                    report.credit_bytes += refund;
                }
                if local.unused.get() != 0 {
                    continue;
                }
                while report.blocks < budget.blocks {
                    let Some(base) = self.pop_valid(local, i) else {
                        break;
                    };
                    self.metrics.start_return(bytes);
                    // SAFETY: The slot was consumed under Busy/Draining/Claimed. Only this
                    // caller owns the base, whose immutable class gives its exact request.
                    unsafe { self.release_normalized(base, self.classes[i]) };
                    self.metrics.end_return(bytes);
                    self.ledger.refund(i, bytes);
                    report.blocks += 1;
                    report.bytes += bytes;
                }
            }
        }
        report.complete = local.empty() && !local.poisoned();
        if report.complete {
            local.seen.set(self.ledger.epoch());
        }
        report
    }

    pub(super) fn flush_all(&self, local: &Local<C, S>) -> DrainReport {
        let mut total = DrainReport::default();
        loop {
            let batch = self.drain(
                local,
                WorkBudget {
                    classes: C,
                    blocks: self.policy.flush_batch(),
                },
            );
            total.blocks += batch.blocks;
            total.bytes += batch.bytes;
            total.credit_bytes += batch.credit_bytes;
            total.complete = batch.complete;
            if total.complete || local.poisoned() {
                return total;
            }
        }
    }

    fn class_for(&self, request: AllocRequest) -> Option<usize> {
        self.classes.iter().position(|class| {
            request.layout().size() <= class.request().layout().size()
                && request.layout().align() <= class.request().layout().align()
        })
    }

    fn pop_valid(&self, local: &Local<C, S>, index: usize) -> Option<ExactBase> {
        let base = local.pop(index)?;
        // SAFETY: Exclusive custody of the cached backing block; its header was
        // initialized on admission, and contains only integers (all bit patterns valid).
        let header = unsafe { &mut *base.pointer().as_ptr().cast::<ThreadCacheHeader>() };
        if header.checked_tag(index, HeaderState::Cached).is_none() {
            // Keep both the slot and the charge. Never reuse or free the damaged block.
            local.push(index, base);
            local.poisoned.set(true);
            self.metrics.corrupt();
            return None;
        }
        header.set_state(HeaderState::Released);
        self.metrics.remove(index);
        Some(base)
    }

    fn write_header(base: NonNull<u8>, index: usize, tag: usize, state: HeaderState) {
        // SAFETY: Callers own a normalized backing block with room and alignment
        // for the class header. No header reference survives this write.
        unsafe {
            base.cast::<ThreadCacheHeader>()
                .as_ptr()
                .write(ThreadCacheHeader::new(index, tag, state))
        };
    }

    fn payload(
        &self,
        base: ExactBase,
        index: usize,
        tag: usize,
        request: AllocRequest,
    ) -> LiveBlock {
        Self::write_header(base.pointer(), index, tag, HeaderState::Live);
        // SAFETY: This sole token carries the entire normalized allocation.
        // The immutable index selected by the client layout determines its
        // aligned prefix and exact upstream witness, including on bypass.
        unsafe {
            base.offset(self.classes[index].prefix() as isize)
                .into_live(request)
        }
    }

    // Uses empty tickets only on actual release. A speculative fill does not compete
    // with credits already earmarked for returns on this context.
    pub(super) fn prefill(&self, local: &Local<C, S>, index: usize, limit: usize) -> usize {
        let class = self.classes[index];
        let request = class.storage_request();
        let bytes = request.layout().size();
        let remaining = S - local.counts[index].get() - local.credits[index].get();
        let mut filled = 0;
        for _ in 0..limit.min(remaining) {
            if local.poisoned() || self.maintenance_due(local) {
                break;
            }
            let Some(ticket) = self.ledger.reserve(index, bytes) else {
                break;
            };
            let amount = BudgetCharge::metadata(class.prefix());
            let Ok(prefix) = self.metadata.try_hold(amount) else {
                break;
            };
            let Ok(block) = BlockGuard::try_new(self.upstream, request) else {
                break;
            };
            Self::write_header(block.pointer(), index, 0, HeaderState::Cached);
            local.push(
                index,
                block
                    .into_raw_parts()
                    .1
                    .try_into_exact()
                    .expect("exact storage")
                    .into_parts()
                    .0,
            );
            prefix.commit(amount);
            self.metrics.store(index, bytes);
            ticket.commit();
            self.metrics.refilled();
            filled += 1;
        }
        filled
    }

    #[cfg(test)]
    pub(super) fn allocate(
        &self,
        request: AllocRequest,
        current: Option<(&Local<C, S>, usize)>,
    ) -> Result<LiveBlock, AllocError> {
        self.allocate_instrumented(request, current, &NoClassEvents)
    }

    pub(super) fn allocate_instrumented(
        &self,
        request: AllocRequest,
        current: Option<(&Local<C, S>, usize)>,
        events: &impl ClassInstrumentation<C>,
    ) -> Result<LiveBlock, AllocError> {
        if let Some((local, _)) = current {
            self.maintain(local);
        }
        let Some(i) = self.class_for(request) else {
            return self.upstream.try_allocate(request.exact());
        };
        let mut tag = 0;
        let storage = self.classes[i].storage_request();
        let bytes = storage.layout().size();
        if let Some((local, registration)) = current {
            if local.poisoned() {
                return Err(AllocError::corrupt_state());
            }
            tag = registration;
            if let Some(base) = self.pop_valid(local, i) {
                let payload = self.payload(base, i, tag, request);
                // Delivery is now infallible. A ticket can stay local OR be refunded.
                self.metrics.consume(bytes);
                if self.ledger.enabled()
                    && self.policy.credit_batch() > 1
                    && local.credits[i].get() < self.policy.credit_batch()
                    && !self.maintenance_due(local)
                {
                    local.add_credits(i, 1);
                    self.metrics.add_credit(bytes);
                } else {
                    self.ledger.refund(i, bytes);
                }
                self.metrics.hit();
                events.event(i, 0);
                return Ok(payload);
            }
            if local.poisoned() {
                return Err(AllocError::corrupt_state());
            }
        }
        self.metrics.miss(current.is_none());
        events.event(i, 1);
        if current.is_none() {
            events.event(i, 2);
        }
        let amount = BudgetCharge::metadata(self.classes[i].prefix());
        let prefix = self
            .metadata
            .try_hold(amount)
            .map_err(BudgetError::alloc_error)?;
        let main = BlockGuard::try_new(self.upstream, storage)?;
        if self.policy.refill() > 0
            && let Some((local, _)) = current
        {
            self.prefill(local, i, self.policy.refill());
        }
        let base = main
            .into_raw_parts()
            .1
            .try_into_exact()
            .expect("exact storage")
            .into_parts()
            .0;
        let result = self.payload(base, i, tag, request);
        prefix.commit(amount);
        Ok(result)
    }

    fn admit(&self, local: &Local<C, S>, index: usize, base: ExactBase) -> Result<(), ExactBase> {
        let used = local.counts[index].get();
        if used >= S || local.poisoned() || self.maintenance_due(local) {
            return Err(base);
        }
        let bytes = self.classes[index].storage_request().layout().size();
        if local.credits[index].get() != 0 {
            local.take_credits(index, 1);
            self.metrics.take_credit(bytes);
        } else if self.ledger.enabled() {
            let mut count = self.policy.credit_batch().min(S - used);
            let mut ticket = self.ledger.reserve(index, count * bytes);
            if count > 1 && ticket.is_none() {
                count = 1;
                ticket = self.ledger.reserve(index, bytes);
            }
            let Some(ticket) = ticket else {
                return Err(base);
            };
            if count > 1 {
                local.add_credits(index, count - 1);
                self.metrics.add_credit((count - 1) * bytes);
            }
            ticket.commit();
        }
        Self::write_header(base.pointer(), index, 0, HeaderState::Cached);
        local.push(index, base);
        self.metrics.store(index, bytes);
        Ok(())
    }

    #[cfg(test)]
    pub(super) unsafe fn release(&self, block: LiveBlock, current: Option<(&Local<C, S>, usize)>) {
        // SAFETY: The test caller provides the original owner and request.
        unsafe { self.release_instrumented(block, current, &NoClassEvents) }
    }

    pub(super) unsafe fn release_instrumented(
        &self,
        block: LiveBlock,
        current: Option<(&Local<C, S>, usize)>,
        events: &impl ClassInstrumentation<C>,
    ) {
        if let Some((local, _)) = current {
            self.maintain(local);
        }
        let Some(index) = self.class_for(block.request()) else {
            // SAFETY: This exact request was forwarded without translation.
            unsafe { self.upstream.release(block) };
            return;
        };
        let class = self.classes[index];
        // SAFETY: The exact original request selects the unique class. C5 supplies
        // the original allocation pointer, not an address or a narrower reborrow.
        let (payload, _) = block.try_into_exact().expect("exact client").into_parts();
        // SAFETY: Reverse the displacement used by payload before accessing the
        // protected prefix. No narrower payload reborrow supplies this token.
        let mut base = unsafe { payload.offset(-(class.prefix() as isize)) };
        // SAFETY: The checked prefix covers the initialized integer-only header.
        let header = unsafe { &mut *base.pointer().cast::<ThreadCacheHeader>().as_ptr() };
        let Some(tag) = header.checked_tag(index, HeaderState::Live) else {
            self.metrics.corrupt();
            return;
        };
        header.set_state(HeaderState::Released);
        if let Some((local, current_tag)) = current {
            if current_tag == tag {
                base = match self.admit(local, index, base) {
                    Ok(()) => return,
                    Err(owner) => owner,
                };
                events.event(index, 6);
            } else {
                self.metrics.foreign();
                events.event(index, if tag == 0 { 4 } else { 5 });
            }
        } else {
            events.event(index, 3);
        }
        // SAFETY: Only this caller owns the normalized base. Tags grant no
        // authority to choose a different release domain or storage layout.
        unsafe { self.release_normalized(base, class) };
    }
}

#[cfg(test)]
impl<A: Release + Sync + 'static, const C: usize, const S: usize> Retention<A, C, S> {
    pub(super) fn new(
        upstream: &'static A,
        classes: [ThreadCacheClass; C],
        budget: Option<CacheBudget<C>>,
        policy: CachePolicy,
    ) -> Self {
        Self::with_metadata(upstream, classes, budget, policy, Unmetered)
    }
}

#[cfg(test)]
#[test]
fn corrupt_cached_header_is_not_delivered_or_speculatively_refunded() {
    use super::verify::System;
    use core::alloc::Layout;

    let class =
        ThreadCacheClass::try_new(Layout::from_size_align(8, 8).expect("layout")).expect("class");
    let bytes = class.storage_request().layout().size();
    let budget = CacheBudget::new(2 * bytes, [2 * bytes], 0, 2 * bytes);
    let r = Retention::<System, 1, 1>::new(&System, [class], Some(budget), CachePolicy::default());
    let table = Local::new();
    assert_eq!(r.prefill(&table, 0, 1), 1);
    let owner = table.pop(0).expect("local");
    let base = owner.pointer();
    table.push(0, owner);
    // SAFETY: This test has exclusive custody and deliberately changes the state.
    unsafe {
        (*base.cast::<ThreadCacheHeader>().as_ptr()).set_state(HeaderState::Live);
    }
    assert!(r.allocate(class.request(), Some((&table, 1))).is_err());
    assert!(table.poisoned());
    assert_eq!(r.snapshot().quarantined_blocks, 1);
    assert_eq!(r.snapshot().charged_bytes, Some(bytes));
    assert!(!r.flush_all(&table).complete);
    // Only this isolated test owns a separate proof of the original base.
    let owner = table.pop(0).expect("quarantined");
    assert_eq!(owner.pointer(), base);
    // SAFETY: No public pointer escaped; the original allocation is still live.
    unsafe {
        System.release(owner.into_live(class.storage_request()));
    }
}
