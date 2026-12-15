//! No callbacks: both the zero-state and experimental per-class policy
//! are sealed. Events live in the static handle, not in individual TLS slots.
mod sealed {
    pub trait Policy<const C: usize> {
        fn new() -> Self;
        fn event(&self, class: usize, index: usize);
        #[cfg(feature = "inspect-ext")]
        fn read(&self, class: usize, index: usize) -> allocx_core::diagnostics::Reading;
    }
}
/// Sealed policy for optional per-class event meters in ThreadCache.
/// The built-in policies add neither allocation nor a new ownership domain.
pub trait ClassInstrumentation<const C: usize>: sealed::Policy<C> + Send + Sync + 'static {}
/// Default policy. Stores no per-class event counters and reports them disabled.
pub struct NoClassEvents;
impl<const C: usize> ClassInstrumentation<C> for NoClassEvents {}
impl<const C: usize> sealed::Policy<C> for NoClassEvents {
    fn new() -> Self {
        Self
    }
    #[inline(always)]
    fn event(&self, _: usize, _: usize) {}
    #[cfg(feature = "inspect-ext")]
    fn read(&self, _: usize, _: usize) -> Reading {
        Reading::Unavailable(Reason::Disabled)
    }
}

#[cfg(feature = "inspect-ext")]
use allocx_core::diagnostics::{AtomicEvent, Reading, Reason};
#[cfg(feature = "inspect-ext")]
/// Experimental. Seven bounded, non-blocking event meters per class.
/// Counts never determine storage admission or ownership.
pub struct ClassEvents<const C: usize>([[AtomicEvent; 7]; C]);
#[cfg(feature = "inspect-ext")]
impl<const C: usize> ClassInstrumentation<C> for ClassEvents<C> {}
#[cfg(feature = "inspect-ext")]
impl<const C: usize> sealed::Policy<C> for ClassEvents<C> {
    fn new() -> Self {
        Self([const { [const { AtomicEvent::empty() }; 7] }; C])
    }
    fn event(&self, class: usize, index: usize) {
        self.0[class][index].add(1);
    }
    fn read(&self, class: usize, index: usize) -> Reading {
        self.0[class][index].read()
    }
}
#[cfg(feature = "inspect-ext")]
/// Per-class cache events and retention. Independent atomic reads do not
/// form one snapshot. At quiescence, hit rate uses `hits / (hits + misses)`;
/// context bypass is a subset of misses. Return-reason fields are disjoint,
/// and returning bytes are not counted as cached bytes.
pub mod diag {
    allocx_core::diagnostic_metrics! {"allocx-cache";
        HITS:"class_hits",Counter,Calls,Class,SinceInit;
        MISSES:"class_misses",Counter,Calls,Class,SinceInit;
        BYPASS:"class_context_bypass",Counter,Calls,Class,SinceInit;
        NO_CONTEXT:"return_no_context",Counter,Calls,Class,SinceInit;
        ORIGIN_BYPASS:"return_origin_bypass",Counter,Calls,Class,SinceInit;
        OTHER_REGISTRATION:"return_other_registration",Counter,Calls,Class,SinceInit;
        REJECTED:"return_same_rejected",Counter,Calls,Class,SinceInit;
        CACHED:"class_cached_bytes",Gauge,Bytes,Class,Current;
        CHARGED:"class_charged_bytes",Gauge,Bytes,Class,Current;
        CLASS_REJECTED:"class_rejected",Counter,Events,Class,SinceInit;
        RETURNING:"returning_bytes",Gauge,Bytes,Scalar,Current;
    }
}
#[cfg(feature = "inspect-ext")]
pub(super) fn export<const C: usize>(
    events: &impl ClassInstrumentation<C>,
    classes: &[super::ThreadCacheClass; C],
    snap: &super::CacheSnapshot<C>,
    out: &mut allocx_core::InspectOutput<'_>,
    node: allocx_core::InspectNodeIndex,
) {
    use allocx_core::diagnostics::{Cost, Reading::*, Window::Independent};
    use diag::*;
    let fields = [
        &HITS,
        &MISSES,
        &BYPASS,
        &NO_CONTEXT,
        &ORIGIN_BYPASS,
        &OTHER_REGISTRATION,
        &REJECTED,
        &CACHED,
        &CHARGED,
        &CLASS_REJECTED,
    ];
    out.record(node, &RETURNING, Exact(snap.returning_bytes), Independent);
    for (i, class) in classes.iter().enumerate() {
        if !out.class_fits(&fields) {
            break;
        }
        for (j, def) in fields.iter().enumerate() {
            if let Some(batch) = out.prepare(node, def, 1, Cost::Cheap) {
                let value = match j {
                    7 => Reading::checked(
                        snap.cached_blocks[i].checked_mul(class.storage_request().layout().size()),
                    ),
                    8 | 9 if snap.charged_bytes.is_none() => Unavailable(Reason::Disabled),
                    8 => Exact(snap.class_charged[i]),
                    9 if snap.class_rejected[i] == usize::MAX && snap.saturated => {
                        LowerBound(usize::MAX)
                    }
                    9 => Exact(snap.class_rejected[i]),
                    _ => events.read(i, j),
                };
                batch.indexed(i, value, Independent);
            }
        }
    }
}
