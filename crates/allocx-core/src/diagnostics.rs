//! Optional diagnostics sidecar. Coordinates are local to this capture;
//! measurements are never ownership evidence or budget authority.
//!
//! The same traversal populates all three buffers. Structural work must
//! fit the remaining budget **before** touching a variable-size directory.
//! A single unavailable reading replaces the family if scanning is denied.
//!
//! ```
//! use allocx_core::{Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
//!     diagnostics::{Cost, Coverage, DiagnosticRequest, Reading, Window}};
//! allocx_core::diagnostic_metrics! { "example";
//!     HIST: "occupancy", Bucket, Pages, Bin, Current;
//! }
//! struct Pages;
//! impl Inspect for Pages {
//!     fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
//!         let Some(node) = out.push_node("example::Pages", None, parent, MemoryStats::default()) else { return; };
//!         if let Some(w) = out.prepare(node, &HIST, 2, Cost::Scan(3)) {
//!             // Here the caller's directory has three pages: one empty and two full.
//!             w.counts(0, &[1, 2], Window::Node, Coverage::Whole);
//!         }
//!     }
//! }
//! let mut nodes = [None];
//! let mut detail = [None; 2];
//! let selection = [HIST];
//! let mut out = InspectOutput::with_diagnostics(&mut nodes, &mut [], &mut detail,
//!     DiagnosticRequest::selected(&selection).with_scan_budget(3)).unwrap();
//! assert_eq!(out.capture(&Pages).nodes_written(), 1);
//! assert_eq!(out.diagnostics()[1].unwrap().value, Reading::Exact(2));
//! assert_eq!(out.diagnostic_report().unwrap().scan_used, 3);
//! ```
use crate::{
    InspectCounter, InspectNode, InspectNodeIndex as Node, InspectOutput, InspectOutputError,
};
use core::ops::{Deref, DerefMut};

macro_rules! kinds {
    ($( $(#[$type_docs:meta])* $name:ident {
        $($(#[$variant_docs:meta])* $var:ident),+ $(,)?
    }),+ $(,)?) => { $(
        $(#[$type_docs])*
        #[non_exhaustive]
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $name { $($(#[$variant_docs])* $var),+ }
    )+ };
}
kinds! {
    /// How to interpret a metric's numeric reading.
    Kind {
        /// State measured at the observation window.
        Gauge,
        /// Accumulated events within the metric's period.
        Counter,
        /// Maximum measured amount within the period.
        Peak,
        /// Count of observations or elements in one indexed interval.
        Bucket,
        /// Discrete code defined by the component, not an ordered measurement.
        Category,
    },
    /// Physical or logical unit of an observation, not its coverage axis.
    Unit {
        /// Bytes of storage as defined by the producer.
        Bytes,
        /// Pages in the producer's reservation or index.
        Pages,
        /// Allocator blocks.
        Blocks,
        /// Invocations of an operation or primitive.
        Calls,
        /// Logical lookups, which may use multiple primitives.
        Queries,
        /// Occurrences of an explicitly named event.
        Events,
        /// Capacity or occupancy in the producer's slots.
        Slots,
        /// Entries in a table or index.
        Entries,
        /// Component-defined categorical code.
        Code,
        /// Nodes in an observed topology.
        Nodes,
        /// Number of individual observations, which may repeat a target.
        Observations,
    },
    /// Meaning of a key in [Diagnostic::index].
    Axis {
        /// One value without an index.
        Scalar,
        /// Absolute power-of-two block-size exponent in bytes.
        Order,
        /// Producer-defined allocation class index.
        Class,
        /// Bucket ordinal; boundaries are part of the component's schema.
        Bin,
        /// Requested nonzero power-of-two alignment in bytes.
        AlignmentBytes,
        /// Node identifier in the observed topology, not the Inspect tree.
        NodeId,
    },
    /// Interval over which a metric's gauge, counter, or peak is defined.
    Period {
        /// Current state at observation, not lifetime accumulation.
        Current,
        /// Since initialization of the observed component.
        SinceInit,
        /// Since the last completed rebuild or clear, or initial state.
        SinceRebuildOrClear,
        /// Over the observations explicitly submitted to a sampler.
        Batch,
    },
    /// Synchronization boundary of a reading, independent of its accuracy.
    Window {
        /// Within a single node's borrow or lock. Does not cover the whole tree.
        Node,
        /// Read individually. Other fields can describe different instants.
        Independent,
        /// Explicit observation batch, not a claim of simultaneous snapshots.
        Batch,
    },
    /// Explanation for a value which cannot be supplied or interpreted.
    Reason {
        /// Optional collection or producer is disabled.
        Disabled,
        /// This backend or state does not define the metric.
        NotApplicable,
        /// A nonblocking state read could not acquire its observation window.
        Busy,
        /// Observed state cannot support the claimed value.
        InvalidState,
        /// The structural scan was not permitted by the remaining budget or lock context.
        ScanDenied,
        /// No samples can supply a meaningful value or denominator.
        NoSamples,
        /// The available saturation information does not identify the affected field.
        SaturationUnknown,
        /// The platform or backend does not support this observation.
        Unsupported,
    },
}
/// Quantity, independent of coverage and consistency window. Saturated
/// means the exact sum exceeded MAX, not merely that it reached MAX.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reading {
    /// An exact representable quantity within the declared window and coverage.
    Exact(usize),
    /// Known overflow beyond `usize::MAX`; not just equality with that limit.
    Saturated,
    /// A guaranteed minimum. The actual amount may exceed it.
    LowerBound(usize),
    /// Inclusive bounds without an exact value.
    Bounds {
        /// Guaranteed minimum.
        low: usize,
        /// Guaranteed maximum.
        high: usize,
    },
    /// An approximation without a guaranteed numeric bound.
    Estimate {
        /// Estimated amount in the metric's unit.
        value: usize,
        /// Nonempty component-defined name of the estimation method.
        method: &'static str,
    },
    /// No valid number is available. This is distinct from an exact zero.
    Unavailable(Reason),
}
impl Reading {
    /// Converts a checked calculation to an exact reading or an invalid-state marker.
    pub fn checked(n: Option<usize>) -> Self {
        n.map_or(Self::Unavailable(Reason::InvalidState), Self::Exact)
    }
}
#[cfg(feature = "diagnostic-events")]
impl From<crate::EventCount> for Reading {
    fn from(c: crate::EventCount) -> Self {
        if c.overflow {
            Self::Saturated
        } else {
            Self::Exact(c.value)
        }
    }
}
/// Population described by a reading, separate from its accuracy and window.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Coverage {
    /// All elements within the metric's defined population.
    Whole,
    /// Only observations chosen by a stated sampling rule, not a population total.
    Sample {
        /// Number of observations taken; may include a repeated object.
        taken: usize,
        /// Population size when representable and known; at least `taken`.
        eligible: Option<usize>,
        /// Nonempty name of the sampling method, whose contract defines selection.
        method: &'static str,
    },
}
impl Coverage {
    fn valid(self) -> bool {
        match self {
            Self::Whole => true,
            Self::Sample {
                taken,
                eligible,
                method,
            } => !method.is_empty() && eligible.is_none_or(|n| n >= taken),
        }
    }
}
/// Static schema shared by readers and producers. Use the name and revision,
/// not the descriptor's address, to identify an interpretation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MetricDef {
    /// Namespaced `crate::field`, at most 96 bytes. Both parts are nonempty
    /// ASCII letters, digits, underscores or hyphens.
    pub name: &'static str,
    /// Nonzero revision; change it or the name if the interpretation changes.
    pub revision: u16,
    /// Kind of reading.
    pub kind: Kind,
    /// Unit in which its numbers are expressed.
    pub unit: Unit,
    /// Meaning of an indexed reading.
    pub axis: Axis,
    /// Accumulation interval.
    pub period: Period,
}
impl MetricDef {
    /// Describes a metric in static data. The sink validates names and
    /// revisions during selection or reservation.
    pub const fn new(
        name: &'static str,
        revision: u16,
        kind: Kind,
        unit: Unit,
        axis: Axis,
        period: Period,
    ) -> Self {
        Self {
            name,
            revision,
            kind,
            unit,
            axis,
            period,
        }
    }
    fn valid(self) -> bool {
        self.revision > 0
            && self.name.len() <= 96
            && self.name.split_once("::").is_some_and(|(l, r)| {
                !l.is_empty()
                    && !r.is_empty()
                    && [l, r].iter().all(|s| {
                        s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    })
            })
    }
}
/// Declares statically namespaced v1 metric descriptors.
#[macro_export]
macro_rules! diagnostic_metrics {
    ($ns:literal; $($constant:ident : $name:literal, $kind:ident, $unit:ident, $axis:ident, $period:ident;)+) => { $(
        #[doc=concat!($ns,"::",$name," (revision 1).")]
        pub static $constant:$crate::diagnostics::MetricDef=$crate::diagnostics::MetricDef::new(
            concat!($ns,"::",$name),1,
            $crate::diagnostics::Kind::$kind, $crate::diagnostics::Unit::$unit,
            $crate::diagnostics::Axis::$axis, $crate::diagnostics::Period::$period);
    )+ };
}
/// One published reading, attached to a node already present in this output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    /// Coordinate in this [InspectOutput], not a persistent object identity.
    pub node: Node,
    /// Schema defining the reading's name, unit, meaning, and axis.
    pub def: &'static MetricDef,
    /// Coordinate on the axis, absent for scalars or an unavailable whole family.
    pub index: Option<usize>,
    /// Quantity or unavailability, including accuracy and overflow information.
    pub value: Reading,
    /// Synchronization boundary; it does not imply a tree-wide snapshot.
    pub window: Window,
    /// Complete population or partial sample within the declared window.
    pub coverage: Coverage,
}
/// Cumulative sidecar status, separate from the legacy two-buffer report.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiagnosticReport {
    /// Length of the fully published diagnostic prefix.
    pub written: usize,
    /// A selected batch was full, rejected as malformed, or abandoned.
    /// This remains set after later successful batches.
    pub truncated: bool,
    /// At least one published reading has known overflow.
    pub any_saturated: bool,
    /// Structural work units prepaid by successful reservations, even if
    /// the producer subsequently abandons one.
    pub scan_used: usize,
    /// Number of published [Reason::ScanDenied] records.
    pub scan_denied: usize,
}
/// Error constructing a three-buffer observation sink.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticError {
    /// Invalid legacy node or counter buffers.
    Base(InspectOutputError),
    /// The detail buffer was not initialized entirely to `None`.
    BufferNotEmpty,
    /// More than 32 metric descriptors or more than eight alignment keys.
    TooMany,
    /// Invalid metric descriptor or alignment not permitted by the selection.
    InvalidSelector,
    /// Duplicate metric name and revision, or duplicate alignment key.
    Duplicate,
}
/// One borrowed observation configuration, shared by every successive
/// capture into the same output.
#[derive(Clone, Copy, Debug)]
pub struct DiagnosticRequest<'a> {
    selected: Option<&'a [MetricDef]>,
    budget: usize,
    alignments: &'a [usize],
}
impl<'a> DiagnosticRequest<'a> {
    /// Selects fixed, non-scanning metrics without an explicit list.
    pub const fn cheap() -> Self {
        Self {
            selected: None,
            budget: 0,
            alignments: &[],
        }
    }
    /// Selects up to 32 descriptors by value. An empty list selects nothing,
    /// and selection alone does not authorize any positive scanning cost.
    pub const fn selected(defs: &'a [MetricDef]) -> Self {
        Self {
            selected: Some(defs),
            ..Self::cheap()
        }
    }
    /// Sets total logical work available to selected scans, not a time
    /// guarantee or an authorization to scan under a protected traversal.
    pub const fn with_scan_budget(mut self, units: usize) -> Self {
        self.budget = units;
        self
    }
    /// Supplies up to eight distinct, nonzero power-of-two VM alignments
    /// in bytes for an explicit selection, replacing the default page alignment.
    pub const fn with_alignments(mut self, list: &'a [usize]) -> Self {
        self.alignments = list;
        self
    }
    fn validate(self) -> Result<(), DiagnosticError> {
        let defs = self.selected.unwrap_or_default();
        if defs.len() > 32 || self.alignments.len() > 8 {
            return Err(DiagnosticError::TooMany);
        }
        for (i, d) in defs.iter().enumerate() {
            if !d.valid() {
                return Err(DiagnosticError::InvalidSelector);
            }
            if defs[..i]
                .iter()
                .any(|x| x.name == d.name && x.revision == d.revision)
            {
                return Err(DiagnosticError::Duplicate);
            }
        }
        for (i, a) in self.alignments.iter().enumerate() {
            if !a.is_power_of_two() || self.selected.is_none() {
                return Err(DiagnosticError::InvalidSelector);
            }
            if self.alignments[..i].contains(a) {
                return Err(DiagnosticError::Duplicate);
            }
        }
        Ok(())
    }
}
pub(crate) struct Sink<'a> {
    request: DiagnosticRequest<'a>,
    buf: &'a mut [Option<Diagnostic>],
    report: DiagnosticReport,
    fast: bool,
}
/// Structural work units must be conservatively bounded before observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cost {
    /// Fixed work independent of the number of managed objects.
    Cheap,
    /// Upper bound on the logical units examined. Zero supports publishing
    /// a second family from data already obtained in a selected scan.
    Scan(usize),
    /// No safe bound can be established. A selected family is denied.
    Unbounded,
}
/// An all-or-nothing reservation. Only commit publishes the prefix; an
/// abandoned writer leaves truncation sticky and may spend its work budget.
pub struct Batch<'a, 'b> {
    sink: &'a mut Sink<'b>,
    node: Node,
    def: &'static MetricDef,
    count: usize,
    prior: bool,
}
impl Batch<'_, '_> {
    /// Publishes one whole-population reading without an index. A single
    /// unavailable reading can also describe an entire indexed family.
    pub fn scalar(self, value: Reading, window: Window) -> bool {
        self.write(&[(None, value)], window, Coverage::Whole)
    }
    /// Publishes one whole-population reading at a key on the declared axis.
    pub fn indexed(self, index: usize, value: Reading, window: Window) -> bool {
        self.write(&[(Some(index), value)], window, Coverage::Whole)
    }
    /// Publish a complete dense vector of exact counts without materializing
    /// a second array of wide diagnostic records on a caller's stack.
    /// Returns false without publishing for malformed, non-dense or
    /// wrong-sized input; keeps reserved scan units spent.
    pub fn counts(
        self,
        first: usize,
        counts: &[usize],
        window: Window,
        coverage: Coverage,
    ) -> bool {
        if !matches!(self.def.axis, Axis::Bin | Axis::Order | Axis::Class)
            || self.count != counts.len()
            || first.checked_add(self.count - 1).is_none()
            || !coverage.valid()
        {
            return false;
        }
        let report = &mut self.sink.report;
        for (j, (slot, &value)) in self.sink.buf[report.written..]
            .iter_mut()
            .zip(counts)
            .enumerate()
        {
            *slot = Some(Diagnostic {
                node: self.node,
                def: self.def,
                index: Some(first + j),
                value: Reading::Exact(value),
                window,
                coverage,
            });
        }
        report.written += self.count;
        report.truncated = self.prior;
        true
    }
    /// Validates and publishes the whole reserved batch. Indices must follow
    /// the descriptor's axis and increase strictly; none may be repeated.
    /// Returns false without publishing if the count, indices, bounds, or
    /// coverage are invalid. Any charged scan work remains spent.
    pub fn write(
        self,
        records: &[(Option<usize>, Reading)],
        window: Window,
        coverage: Coverage,
    ) -> bool {
        if records.len() != self.count {
            return false;
        }
        if !coverage.valid() {
            return false;
        }
        let mut last = None;
        for &(index, value) in records {
            let unavailable = records.len() == 1 && matches!(value, Reading::Unavailable(_));
            if (index.is_none() && self.def.axis != Axis::Scalar && !unavailable)
                || (index.is_some() && self.def.axis == Axis::Scalar)
                || (self.def.axis == Axis::AlignmentBytes
                    && index.is_some_and(|i| !i.is_power_of_two()))
                || index.is_some_and(|i| last.is_some_and(|n| n >= i))
                || matches!(value,Reading::Bounds{low,high} if high<low)
                || matches!(value, Reading::Estimate { method: "", .. })
            {
                return false;
            }
            last = index;
        }
        let report = &mut self.sink.report;
        let start = report.written;
        for (slot, &(index, value)) in self.sink.buf[start..].iter_mut().zip(records) {
            *slot = Some(Diagnostic {
                node: self.node,
                def: self.def,
                index,
                value,
                window,
                coverage,
            });
            report.any_saturated |= value == Reading::Saturated;
        }
        report.written += records.len();
        report.truncated = self.prior;
        true
    }
}
impl<'a> InspectOutput<'a> {
    /// Attaches a third caller-owned buffer, initialized entirely to `None`.
    /// Passing capacity zero is valid. Nodes and legacy counters keep their
    /// own capacity and reporting. Descriptor writes require an existing node.
    pub fn with_diagnostics(
        nodes: &'a mut [Option<InspectNode>],
        counters: &'a mut [Option<InspectCounter>],
        detail: &'a mut [Option<Diagnostic>],
        request: DiagnosticRequest<'a>,
    ) -> Result<Self, DiagnosticError> {
        let mut out = Self::new(nodes, counters).map_err(DiagnosticError::Base)?;
        request.validate()?;
        if detail.iter().any(Option::is_some) {
            return Err(DiagnosticError::BufferNotEmpty);
        }
        out.detail = Some(Sink {
            request,
            buf: detail,
            report: DiagnosticReport::default(),
            fast: false,
        });
        Ok(out)
    }
    /// Returns the accumulated status, or `None` if no sidecar was attached.
    pub fn diagnostic_report(&self) -> Option<DiagnosticReport> {
        self.detail.as_ref().map(|s| s.report)
    }
    /// Borrows only the fully published prefix of the sidecar. Every element
    /// in the prefix is `Some`. No sidecar yields an empty slice.
    pub fn diagnostics(&self) -> &[Option<Diagnostic>] {
        self.detail
            .as_ref()
            .map_or(&[], |s| &s.buf[..s.report.written])
    }
    /// Selected alignment list, or empty for the producer's default.
    pub fn alignments(&self) -> &'a [usize] {
        self.detail.as_ref().map_or(&[], |s| s.request.alignments)
    }
    /// Skip fixed work, e.g. reading an independent lock snapshot, when
    /// no selected field can still fit. No structural work is authorised here.
    pub fn wants_any(&mut self, defs: &[&MetricDef]) -> bool {
        let Some(sink) = &mut self.detail else {
            return false;
        };
        if sink
            .request
            .selected
            .is_some_and(|set| !defs.iter().any(|d| set.contains(d)))
        {
            return false;
        }
        if sink.report.written == sink.buf.len() {
            sink.report.truncated = true;
            return false;
        }
        true
    }
    /// Checks the selector, not capacity or budget. A default cheap request
    /// excludes families requiring structural scanning (`deep`).
    pub fn requested(&self, def: &MetricDef, deep: bool) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|s| s.request.selected.map_or(!deep, |defs| defs.contains(def)))
    }
    /// Reserves space for a complete batch on an existing node. Producers
    /// must call it before any variable-size work and conservatively bound
    /// all examined units. A denied scan emits one unavailable record when
    /// there is space; a shortage of space emits no partial batch.
    pub fn prepare(
        &mut self,
        node: Node,
        def: &'static MetricDef,
        count: usize,
        cost: Cost,
    ) -> Option<Batch<'_, 'a>> {
        if !self.requested(def, cost != Cost::Cheap) {
            return None;
        }
        let valid = self.node(node).is_some() && count > 0;
        let sink = self.detail.as_mut()?;
        let pos = sink.report.written;
        if !valid || pos >= sink.buf.len() || !def.valid() {
            sink.report.truncated = true;
            return None;
        }
        if cost != Cost::Cheap {
            let units = match cost {
                Cost::Scan(n) if !sink.fast && n <= sink.request.budget - sink.report.scan_used => {
                    Some(n)
                }
                _ => None,
            };
            let Some(n) = units else {
                sink.buf[pos] = Some(Diagnostic {
                    node,
                    def,
                    index: None,
                    value: Reading::Unavailable(Reason::ScanDenied),
                    window: Window::Node,
                    coverage: Coverage::Whole,
                });
                sink.report.written += 1;
                sink.report.scan_denied += 1;
                return None;
            };
            if count <= sink.buf.len() - pos {
                sink.report.scan_used += n;
            }
        }
        if count > sink.buf.len() - pos {
            sink.report.truncated = true;
            return None;
        }
        let prior = sink.report.truncated;
        sink.report.truncated = true;
        Some(Batch {
            sink,
            node,
            def,
            count,
            prior,
        })
    }
    /// Attempts to publish one cheap scalar without any structural work.
    pub fn record(&mut self, node: Node, def: &'static MetricDef, value: Reading, window: Window) {
        if let Some(b) = self.prepare(node, def, 1, Cost::Cheap) {
            b.scalar(value, window);
        }
    }
    /// Restricts nested observation to fixed work until the returned guard
    /// is dropped, regardless of the remaining scan budget.
    pub fn fast_only(&mut self) -> FastOnly<'_, 'a> {
        let prior = self
            .detail
            .as_mut()
            .is_some_and(|s| core::mem::replace(&mut s.fast, true));
        FastOnly { out: self, prior }
    }
}
/// Use this during lock-protected traversal. Forgetting the guard leaves
/// scanning disabled. A nested guard cannot loosen its parent's restriction.
pub struct FastOnly<'b, 'a> {
    out: &'b mut InspectOutput<'a>,
    prior: bool,
}
impl<'a> Deref for FastOnly<'_, 'a> {
    type Target = InspectOutput<'a>;
    fn deref(&self) -> &Self::Target {
        self.out
    }
}
impl DerefMut for FastOnly<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.out
    }
}
impl Drop for FastOnly<'_, '_> {
    fn drop(&mut self) {
        if let Some(s) = &mut self.out.detail {
            s.fast = self.prior;
        }
    }
}

impl InspectOutput<'_> {
    /// Preflight one record per selected field of a class.
    pub fn class_fits(&mut self, defs: &[&MetricDef]) -> bool {
        let count = defs.iter().filter(|def| self.requested(def, false)).count();
        let Some(sink) = &mut self.detail else {
            return false;
        };
        if count > sink.buf.len() - sink.report.written {
            sink.report.truncated = true;
            return false;
        }
        count != 0
    }
}

/// Bounded cost event meter. Lost increments demote to lower bounds.
/// Independent observations; compare totals only after quiescence.
#[cfg(target_has_atomic = "ptr")]
pub struct AtomicEvent {
    count: core::sync::atomic::AtomicUsize,
    flags: core::sync::atomic::AtomicUsize,
}
#[cfg(target_has_atomic = "ptr")]
impl AtomicEvent {
    /// Starts an event meter at exact zero, with no sticky loss or overflow.
    pub const fn empty() -> Self {
        Self {
            count: core::sync::atomic::AtomicUsize::new(0),
            flags: core::sync::atomic::AtomicUsize::new(0),
        }
    }
    /// Tries at most four atomic updates. Overflow saturates permanently;
    /// update contention may lose an increment and permanently mark a lower bound.
    pub fn add(&self, n: usize) {
        use core::sync::atomic::Ordering::Relaxed;
        let mut old = self.count.load(Relaxed);
        for _ in 0..4 {
            match self
                .count
                .compare_exchange(old, old.saturating_add(n), Relaxed, Relaxed)
            {
                Ok(_) => {
                    if old.checked_add(n).is_none() {
                        self.flags.fetch_or(1, Relaxed);
                    }
                    return;
                }
                Err(v) => old = v,
            }
        }
        self.flags.fetch_or(2, Relaxed);
    }
    /// Independently snapshots this meter. Active writers mean that
    /// multiple such reads need not correspond to the same instant.
    pub fn read(&self) -> Reading {
        use core::sync::atomic::Ordering::Relaxed;
        let v = self.count.load(Relaxed);
        let flags = self.flags.load(Relaxed);
        if flags & 1 != 0 {
            Reading::Saturated
        } else if flags & 2 != 0 {
            Reading::LowerBound(v)
        } else {
            Reading::Exact(v)
        }
    }
}
