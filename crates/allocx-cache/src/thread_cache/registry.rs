//! Static, single-lease registration. No operation needs another context's TLS.

use allocx_core::{Release, Unmetered};
use allocx_tls::{StaticBinding, StaticBindingKey, TlsError};
use core::{
    cell::UnsafeCell,
    error::Error,
    fmt::{self, Display, Formatter},
    mem::MaybeUninit,
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering},
};

use super::{
    budget::CacheMetadata,
    control::{Control, Phase, State},
    retention::{DrainReport, Local, Retention},
};

#[cfg(feature = "managed-retire")]
use super::retention::WorkBudget;

/// A diagnostic identifier, not a capability to access a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registration {
    /// Unique nonzero tag for this registration in this instance.
    pub tag: usize,
    /// False when returning an existing registration.
    pub created: bool,
}

/// Explicit operations never silently fall back to a different context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContextError {
    /// No usable slot is currently available. Allocations still bypass the cache.
    Full,
    /// Reentrant access or a native key is being initialized.
    Busy,
    /// Every slot has permanently exhausted its non-wrapping tag sequence.
    Exhausted,
    /// This context has no binding.
    AlreadyDetached,
    /// This instance did not opt into managed retirement.
    Disabled,
    /// No such class.
    InvalidClass,
    /// Uncertain binding or damaged cached state. This slot cannot be reused.
    Quarantined,
    /// TLS operation failed before detachment could be established.
    Tls(TlsError),
    /// This registration ended, but the native reentrancy marker may remain.
    Detached(TlsError),
}

impl Display for ContextError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("cache registry full"),
            Self::Busy => f.write_str("cache context busy"),
            Self::Exhausted => f.write_str("cache generation space exhausted"),
            Self::AlreadyDetached => f.write_str("cache context not registered"),
            Self::Disabled => f.write_str("managed retirement not enabled"),
            Self::InvalidClass => f.write_str("invalid cache class"),
            Self::Quarantined => f.write_str("cache context quarantined"),
            Self::Tls(err) => Display::fmt(err, f),
            Self::Detached(err) => write!(f, "cache detached but TLS cleanup failed: {err}"),
        }
    }
}

impl Error for ContextError {}

impl From<TlsError> for ContextError {
    fn from(value: TlsError) -> Self {
        match value {
            TlsError::Reentrant => Self::Busy,
            other => Self::Tls(other),
        }
    }
}

// Keep the back-pointer typed without making Slot depend on its controller's layout.
// Only a slot bound to the concrete controller below implements Sync and StaticBinding.
struct Slot<T: 'static, const C: usize, const S: usize> {
    owner: AtomicPtr<T>,
    control: Control<AtomicUsize>,
    local: Local<C, S>,
}

pub(super) struct Controller<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata = Unmetered,
> {
    key: StaticBindingKey<Slot<Self, C, S>>,
    slots: &'static [Slot<Self, C, S>],
    retention: Retention<A, C, S, P>,
    #[cfg(feature = "managed-retire")]
    cursor: AtomicUsize,
}

type BoundSlot<A, const C: usize, const S: usize, P> = Slot<Controller<A, C, S, P>, C, S>;

/// Caller-provided context storage. Each array of N slots can be leased once, to one cache.
/// N bounds metadata even if destructors are skipped. It is not a remote queue capacity.
pub struct OwnerRegistry<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    const N: usize,
    P: CacheMetadata = Unmetered,
> {
    leased: AtomicBool,
    controller: UnsafeCell<MaybeUninit<Controller<A, C, S, P>>>,
    slots: [BoundSlot<A, C, S, P>; N],
}

pub(super) struct Claim<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    const N: usize,
    P: CacheMetadata,
> {
    registry: &'static OwnerRegistry<A, C, S, N, P>,
}

// SAFETY: A successful lease allows a single initialization. The controller is immutable
// after publication, and Slot independently protects each mutable table.
unsafe impl<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    const N: usize,
    P: CacheMetadata,
> Sync for OwnerRegistry<A, C, S, N, P>
{
}

// SAFETY: Slot is private. Only Binding, Busy, Draining or Claimed grants exclusive
// access to Local, acquired by a tagged AcqRel CAS and published with Release. Stored
// raw blocks carry no customer values and can be returned on any context to the same
// Sync upstream. TLS and exit callbacks never lend the table to the public.
unsafe impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata> Sync
    for Slot<Controller<A, C, S, P>, C, S>
{
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const N: usize, P: CacheMetadata>
    Default for OwnerRegistry<A, C, S, N, P>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const N: usize, P: CacheMetadata>
    OwnerRegistry<A, C, S, N, P>
{
    /// Constructs N empty, inactive slots. No key or allocator operation is performed.
    pub const fn new() -> Self {
        Self {
            leased: AtomicBool::new(false),
            controller: UnsafeCell::new(MaybeUninit::uninit()),
            slots: [const {
                Slot {
                    owner: AtomicPtr::new(ptr::null_mut()),
                    control: Control::new(AtomicUsize::new(0)),
                    local: Local::new(),
                }
            }; N],
        }
    }

    pub(super) fn claim(&'static self) -> Option<Claim<A, C, S, N, P>> {
        self.leased
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Claim { registry: self })
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const N: usize, P: CacheMetadata>
    Claim<A, C, S, N, P>
{
    pub(super) fn install(
        self,
        retention: Retention<A, C, S, P>,
    ) -> &'static Controller<A, C, S, P> {
        let controller = Controller {
            key: StaticBindingKey::new(),
            slots: &self.registry.slots,
            retention,
            #[cfg(feature = "managed-retire")]
            cursor: AtomicUsize::new(0),
        };
        // SAFETY: One writer forever, no earlier references, and no reads until publication.
        let shared = unsafe { &*(*self.registry.controller.get()).write(controller) };
        for (index, slot) in self.registry.slots.iter().enumerate() {
            slot.owner
                .store(ptr::from_ref(shared).cast_mut(), Ordering::Release);
            // Distinct residue classes modulo N. Zero is reserved for bypass.
            slot.control.publish(State::free(index + 1));
        }
        shared
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata>
    Slot<Controller<A, C, S, P>, C, S>
{
    fn controller(&'static self) -> Option<&'static Controller<A, C, S, P>> {
        // SAFETY: The only non-null publication points to the immutable static controller.
        unsafe { self.owner.load(Ordering::Acquire).as_ref() }
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata> StaticBinding
    for Slot<Controller<A, C, S, P>, C, S>
{
    fn on_exit(&'static self) {
        if let Some(controller) = self.controller() {
            // The platform consumes this binding. Do not touch the calling fiber's
            // FLS: it could be the parent deleting a child. Never reclaim a Busy slot.
            let _ = controller.close(self, true, false);
        }
    }

    fn binding_key(&'static self) -> Option<&'static StaticBindingKey<Self>> {
        self.controller().map(|controller| &controller.key)
    }
}

pub(super) struct Access<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata = Unmetered,
> {
    slot: &'static BoundSlot<A, C, S, P>,
    owner: &'static Controller<A, C, S, P>,
    local: &'static Local<C, S>,
    state: State,
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata>
    Access<A, C, S, P>
{
    pub(super) fn view(&self) -> (&Local<C, S>, usize) {
        (self.local, self.state.tag())
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata> Drop
    for Access<A, C, S, P>
{
    fn drop(&mut self) {
        if self.local.poisoned() {
            self.owner.isolate(self.slot, self.state);
        } else {
            self.slot.control.publish(self.state.at(Phase::Active));
        }
    }
}

/// Nonblocking scan bound plus the work allowed in one subsequent finish.
#[cfg(feature = "managed-retire")]
#[derive(Clone, Copy, Debug)]
pub struct ReapBudget {
    /// Maximum registry entries examined.
    pub slots: usize,
    /// Maximum class visits, including credit refunds.
    pub classes: usize,
    /// Maximum upstream releases, not a latency guarantee.
    pub blocks: usize,
}

/// Exclusive right to release a bounded part of an explicitly detached table.
/// Drop re-publishes untouched work; forgetting a claim pins that slot and its charges.
#[cfg(feature = "managed-retire")]
#[must_use = "finish a claim at a point where calling the upstream is allowed"]
pub struct RetiredWork<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata = Unmetered,
> {
    owner: &'static Controller<A, C, S, P>,
    slot: &'static BoundSlot<A, C, S, P>,
    state: State,
    work: WorkBudget,
    finished: bool,
}

/// A bounded scan. No scan calls the upstream. Only an explicit detached handoff qualifies.
#[cfg(feature = "managed-retire")]
pub struct ReapScan<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata = Unmetered,
> {
    /// Entries sampled.
    pub inspected: usize,
    /// Entries in use, changing state or lost to another scanner.
    pub busy: usize,
    /// Active registrations; inactivity is not evidence of quiescence.
    pub unproven: usize,
    /// Entries isolated after uncertain detachment or corruption.
    pub quarantined: usize,
    /// Permanently burned generations.
    pub exhausted: usize,
    /// At most one non-cloneable claim.
    pub work: Option<RetiredWork<A, C, S, P>>,
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata>
    Controller<A, C, S, P>
{
    pub(super) fn retention(&self) -> &Retention<A, C, S, P> {
        &self.retention
    }

    fn isolate(&self, slot: &BoundSlot<A, C, S, P>, state: State) {
        self.retention.counters().isolate();
        slot.control.publish(state.at(Phase::Quarantined));
    }

    // Must be the last access by the previous owner, after irrevocable detachment.
    fn recycle(&self, slot: &BoundSlot<A, C, S, P>, state: State) {
        let next = state.next(self.slots.len());
        if next.phase() == Phase::Exhausted {
            self.retention.counters().exhausted();
        }
        slot.control.publish(next);
    }

    pub(super) fn register(&'static self) -> Result<Registration, ContextError> {
        if let Some(slot) = self.key.current()? {
            let state = Self::active(slot)?;
            return Ok(Registration {
                created: false,
                tag: state.tag(),
            });
        }
        let mut exhausted = 0;
        for slot in self.slots {
            let state = slot.control.load();
            if state.phase() == Phase::Exhausted {
                exhausted += 1;
            }
            if state.phase() != Phase::Free || !slot.control.claim(state, Phase::Binding) {
                continue;
            }
            slot.local.start(self.retention.epoch());
            if let Err(error) = self.key.bind(slot) {
                if matches!(error, TlsError::Backend(_)) {
                    // A failed native store is not a certificate of non-publication.
                    self.isolate(slot, state);
                } else {
                    slot.control.publish(state);
                }
                return Err(error.into());
            }
            slot.control.publish(state.at(Phase::Active));
            return Ok(Registration {
                created: true,
                tag: state.tag(),
            });
        }
        Err(if exhausted == self.slots.len() {
            ContextError::Exhausted
        } else {
            ContextError::Full
        })
    }

    fn active(slot: &BoundSlot<A, C, S, P>) -> Result<State, ContextError> {
        let state = slot.control.load();
        match state.phase() {
            Phase::Active => Ok(state),
            Phase::Quarantined => Err(ContextError::Quarantined),
            _ => Err(ContextError::Busy),
        }
    }

    fn current(&'static self) -> Result<&'static BoundSlot<A, C, S, P>, ContextError> {
        self.key.current()?.ok_or(ContextError::AlreadyDetached)
    }

    pub(super) fn enter(&'static self) -> Result<Access<A, C, S, P>, ContextError> {
        let slot = self.current()?;
        let state = Self::active(slot)?;
        if !slot.control.claim(state, Phase::Busy) {
            return Err(ContextError::Busy);
        }
        Ok(Access {
            slot,
            owner: self,
            local: &slot.local,
            state,
        })
    }

    pub(super) fn retire(&'static self) -> Result<DrainReport, ContextError> {
        self.close(self.current()?, false, false)
    }

    // The callback is the unique final notification of the still-bound registration.
    // The explicit path must revoke it before publishing any reusable state. Neither
    // path can use the slot again after recycle or transfer. A tag alone would not
    // protect against an OS callback retained beyond that point.
    fn close(
        &'static self,
        slot: &'static BoundSlot<A, C, S, P>,
        native: bool,
        handoff: bool,
    ) -> Result<DrainReport, ContextError> {
        let state = Self::active(slot)?;
        if !slot.control.claim(state, Phase::Closing) {
            return Err(ContextError::Busy);
        }
        if !native && let Err(error) = self.key.begin_detach(slot) {
            self.isolate(slot, state);
            return Err(error.into());
        }
        let report = if handoff {
            #[cfg(feature = "managed-retire")]
            {
                self.retention.counters().handoff();
                slot.control.publish(state.at(Phase::Ready));
                Ok(DrainReport::default())
            }
            #[cfg(not(feature = "managed-retire"))]
            {
                self.isolate(slot, state);
                Err(ContextError::Disabled)
            }
        } else {
            slot.control.publish(state.at(Phase::Draining));
            let report = self.retention.flush_all(&slot.local);
            if report.complete {
                self.recycle(slot, state);
                Ok(report)
            } else {
                self.isolate(slot, state);
                Err(ContextError::Quarantined)
            }
        };
        if !native {
            self.key.end_detach().map_err(ContextError::Detached)?;
        }
        report
    }

    #[cfg(feature = "managed-retire")]
    pub(super) fn handoff(&'static self) -> Result<(), ContextError> {
        if !self.retention.managed() {
            return Err(ContextError::Disabled);
        }
        self.close(self.current()?, false, true).map(|_| ())
    }

    #[cfg(feature = "managed-retire")]
    pub(super) fn reap(
        &'static self,
        budget: ReapBudget,
    ) -> Result<ReapScan<A, C, S, P>, ContextError> {
        if !self.retention.managed() {
            return Err(ContextError::Disabled);
        }
        let mut scan = ReapScan {
            inspected: 0,
            busy: 0,
            unproven: 0,
            quarantined: 0,
            exhausted: 0,
            work: None,
        };
        if budget.slots == 0 || budget.classes == 0 || budget.blocks == 0 {
            return Ok(scan);
        }
        for _ in 0..budget.slots.min(self.slots.len()) {
            let index = self.cursor.fetch_add(1, Ordering::Relaxed) % self.slots.len();
            let slot = &self.slots[index];
            let state = slot.control.load();
            scan.inspected += 1;
            match state.phase() {
                Phase::Ready if slot.control.claim(state, Phase::Claimed) => {
                    scan.work = Some(RetiredWork {
                        owner: self,
                        slot,
                        state,
                        work: WorkBudget {
                            classes: budget.classes,
                            blocks: budget.blocks,
                        },
                        finished: false,
                    });
                    break;
                }
                Phase::Active => scan.unproven += 1,
                Phase::Quarantined => scan.quarantined += 1,
                Phase::Exhausted => scan.exhausted += 1,
                Phase::Free => (),
                _ => scan.busy += 1,
            }
        }
        Ok(scan)
    }
}

#[cfg(feature = "managed-retire")]
impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata>
    RetiredWork<A, C, S, P>
{
    /// This can block in the upstream. An incomplete, healthy table becomes eligible again.
    pub fn finish(mut self) -> DrainReport {
        let report = self.owner.retention.drain(&self.slot.local, self.work);
        if report.complete {
            self.finished = true;
            self.owner.recycle(self.slot, self.state);
        } else if self.slot.local.poisoned() {
            self.finished = true;
            self.owner.isolate(self.slot, self.state);
        }
        report
    }
}

#[cfg(feature = "managed-retire")]
impl<A: Release + Sync + 'static, const C: usize, const S: usize, P: CacheMetadata> Drop
    for RetiredWork<A, C, S, P>
{
    fn drop(&mut self) {
        if !self.finished {
            self.slot.control.publish(self.state.at(Phase::Ready));
        }
    }
}

#[cfg(test)]
#[test]
fn uncertain_detach_never_releases_the_slot_to_a_new_binding() {
    use super::{CachePolicy, ThreadCacheClass, verify::System};
    use core::alloc::Layout;
    static REGISTRY: OwnerRegistry<System, 1, 1, 1> = OwnerRegistry::new();
    let class =
        ThreadCacheClass::try_new(Layout::from_size_align(8, 8).expect("layout")).expect("class");
    let controller = REGISTRY
        .claim()
        .map(|claim| {
            claim.install(Retention::new(
                &System,
                [class],
                None,
                CachePolicy::default(),
            ))
        })
        .expect("lease");
    controller.register().expect("first");
    let slot = controller.current().expect("bound");

    // Force the same guard failure as an unprovable native detachment: by the
    // time the closer attempts removal the matching value is no longer present.
    controller
        .key
        .begin_detach(slot)
        .expect("inject lost binding");
    assert_eq!(
        controller.close(slot, false, false),
        Err(ContextError::Busy)
    );
    assert_eq!(slot.control.load().phase(), Phase::Quarantined);
    controller.key.end_detach().expect("clear test marker");
    assert_eq!(controller.register(), Err(ContextError::Full));
    assert_eq!(controller.retention.snapshot().quarantined_slots, 1);
    // Even an extra notification cannot manufacture a recycle transition.
    slot.on_exit();
    assert_eq!(controller.register(), Err(ContextError::Full));
}
