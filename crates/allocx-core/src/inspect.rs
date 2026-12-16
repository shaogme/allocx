use crate::MemoryStats;

#[cfg(feature = "inspect-ext")]
use crate::metrics::{
    Axis, Coverage, Diagnostic, DiagnosticReport, MetricDef, Reading, Reason, Window,
};
#[cfg(feature = "inspect-ext")]
use core::{
    mem::replace,
    ops::{Deref, DerefMut},
};

/// An output-local index identifying a previously written inspect node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectNodeIndex(usize);

impl InspectNodeIndex {
    /// Returns the numeric index in the caller's node buffer.
    pub const fn as_usize(self) -> usize {
        self.0
    }
}

/// One exact snapshot node in an inspect tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectNode {
    component: &'static str,
    instance_index: Option<usize>,
    parent: Option<InspectNodeIndex>,
    stats: MemoryStats,
}

impl InspectNode {
    /// Returns the static, crate-namespaced component tag.
    pub const fn component(self) -> &'static str {
        self.component
    }

    /// Returns this instance's index relative to its parent, when applicable.
    pub const fn instance_index(self) -> Option<usize> {
        self.instance_index
    }

    /// Returns the output-local parent node, or `None` for a root.
    pub const fn parent(self) -> Option<InspectNodeIndex> {
        self.parent
    }

    /// Returns the exact statistics measured at this component boundary.
    pub const fn stats(self) -> MemoryStats {
        self.stats
    }
}

/// One named integer measurement attached to an inspect node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectCounter {
    node: InspectNodeIndex,
    instance_index: Option<usize>,
    name: &'static str,
    value: usize,
    saturated: bool,
}

impl InspectCounter {
    /// Returns the node that owns this measurement.
    pub const fn node(self) -> InspectNodeIndex {
        self.node
    }

    /// Returns the indexed instance within the node, when the counter is class-specific.
    pub const fn instance_index(self) -> Option<usize> {
        self.instance_index
    }

    /// Returns the static, crate-namespaced counter name.
    pub const fn name(self) -> &'static str {
        self.name
    }

    /// Returns the integer measurement.
    pub const fn value(self) -> usize {
        self.value
    }

    /// Returns whether the value saturated at `usize::MAX`.
    pub const fn saturated(self) -> bool {
        self.saturated
    }
}

/// A counter value and optional class/backend index to append to an inspect node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InspectCounterSpec {
    instance_index: Option<usize>,
    name: &'static str,
    value: usize,
    saturated: bool,
}

impl InspectCounterSpec {
    /// Creates a fixed-size counter description without allocating.
    pub const fn new(
        instance_index: Option<usize>,
        name: &'static str,
        value: usize,
        saturated: bool,
    ) -> Self {
        Self {
            instance_index,
            name,
            value,
            saturated,
        }
    }
}

/// The current state of an inspect output buffer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InspectReport {
    nodes_written: usize,
    counters_written: usize,
    nodes_truncated: bool,
    counters_truncated: bool,
}

impl InspectReport {
    /// Returns the number of nodes written since the output was created.
    pub const fn nodes_written(self) -> usize {
        self.nodes_written
    }

    /// Returns the number of counters written since the output was created.
    pub const fn counters_written(self) -> usize {
        self.counters_written
    }

    /// Returns whether any node write was omitted because the node buffer was full.
    pub const fn nodes_truncated(self) -> bool {
        self.nodes_truncated
    }

    /// Returns whether any counter write was omitted because the counter buffer was full.
    pub const fn counters_truncated(self) -> bool {
        self.counters_truncated
    }
}

/// Why an inspect output buffer could not be initialized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InspectOutputError {
    /// The node buffer already contains records.
    NodesNotEmpty,
    /// The counter buffer already contains records.
    CountersNotEmpty,
}

#[cfg(feature = "inspect-ext")]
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

#[cfg(feature = "inspect-ext")]
/// One borrowed observation configuration, shared by every successive
/// capture into the same output.
#[derive(Clone, Copy, Debug)]
pub struct DiagnosticRequest<'a> {
    selected: Option<&'a [MetricDef]>,
    budget: usize,
    alignments: &'a [usize],
}

#[cfg(feature = "inspect-ext")]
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
                .any(|x| x.name() == d.name() && x.revision() == d.revision())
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

#[cfg(feature = "inspect-ext")]
struct Sink<'a> {
    request: DiagnosticRequest<'a>,
    buf: &'a mut [Option<Diagnostic>],
    report: DiagnosticReport,
    fast: bool,
}

/// Safe, append-only storage for inspect tree records and extension counters.
pub struct InspectOutput<'a> {
    #[cfg(feature = "inspect-ext")]
    detail: Option<Sink<'a>>,
    nodes: &'a mut [Option<InspectNode>],
    counters: &'a mut [Option<InspectCounter>],
    nodes_written: usize,
    counters_written: usize,
    nodes_truncated: bool,
    counters_truncated: bool,
}

/// Implementations synchronize each node snapshot with their concurrency model. Every reported
/// value is exact, or `None` when it cannot be measured. Implementations append their own node
/// before visiting children and stop their subtree when that node cannot be written.
pub trait Inspect {
    /// Appends this component and its observable children to `output`.
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>);
}

#[cfg(feature = "inspect-ext")]
/// Use this during lock-protected traversal. Forgetting the guard leaves
/// scanning disabled. A nested guard cannot loosen its parent's restriction.
pub struct FastOnly<'b, 'a> {
    out: &'b mut InspectOutput<'a>,
    prior: bool,
}

#[cfg(feature = "inspect-ext")]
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

#[cfg(feature = "inspect-ext")]
/// An all-or-nothing reservation. Only commit publishes the prefix; an
/// abandoned writer leaves truncation sticky and may spend its work budget.
pub struct Batch<'a, 'b> {
    sink: &'a mut Sink<'b>,
    node: InspectNodeIndex,
    def: &'static MetricDef,
    count: usize,
    prior: bool,
}

#[cfg(feature = "inspect-ext")]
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
        if !matches!(self.def.axis(), Axis::Bin | Axis::Order | Axis::Class)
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
            if (index.is_none() && self.def.axis() != Axis::Scalar && !unavailable)
                || (index.is_some() && self.def.axis() == Axis::Scalar)
                || (self.def.axis() == Axis::AlignmentBytes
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
    /// Starts an output over empty, caller-owned buffers.
    pub fn new(
        nodes: &'a mut [Option<InspectNode>],
        counters: &'a mut [Option<InspectCounter>],
    ) -> Result<Self, InspectOutputError> {
        if nodes.iter().any(Option::is_some) {
            return Err(InspectOutputError::NodesNotEmpty);
        }
        if counters.iter().any(Option::is_some) {
            return Err(InspectOutputError::CountersNotEmpty);
        }
        Ok(Self {
            nodes,
            counters,
            #[cfg(feature = "inspect-ext")]
            detail: None,
            nodes_written: 0,
            counters_written: 0,
            nodes_truncated: false,
            counters_truncated: false,
        })
    }

    /// Forward while holding a lock. Nested structural scans cannot consume
    /// budget while protected, even under Cargo feature unification.
    #[inline]
    pub fn inspect_protected<A: Inspect + ?Sized>(&mut self, child: &A, node: InspectNodeIndex) {
        #[cfg(feature = "inspect-ext")]
        let mut guard = self.fast_only();
        #[cfg(feature = "inspect-ext")]
        child.inspect(&mut guard, Some(node));
        #[cfg(not(feature = "inspect-ext"))]
        child.inspect(self, Some(node));
    }

    /// Captures another root into the same buffers without clearing previous records.
    pub fn capture<A: Inspect + ?Sized>(&mut self, allocator: &A) -> InspectReport {
        allocator.inspect(self, None);
        self.report()
    }

    /// Returns the current cumulative output report.
    pub const fn report(&self) -> InspectReport {
        InspectReport {
            nodes_written: self.nodes_written,
            counters_written: self.counters_written,
            nodes_truncated: self.nodes_truncated,
            counters_truncated: self.counters_truncated,
        }
    }

    /// Returns a previously written node by its output-local index.
    pub fn node(&self, index: InspectNodeIndex) -> Option<&InspectNode> {
        self.nodes.get(index.0).and_then(Option::as_ref)
    }

    /// Returns a previously written counter by its buffer index.
    pub fn counter(&self, index: usize) -> Option<&InspectCounter> {
        self.counters.get(index).and_then(Option::as_ref)
    }

    /// Returns the initialized node prefix.
    pub fn nodes(&self) -> &[Option<InspectNode>] {
        self.nodes.get(..self.nodes_written).unwrap_or(&[])
    }

    /// Returns the initialized counter prefix.
    pub fn counters(&self) -> &[Option<InspectCounter>] {
        self.counters.get(..self.counters_written).unwrap_or(&[])
    }

    /// Writes a node and returns its output-local index, or records node truncation.
    pub fn push_node(
        &mut self,
        component: &'static str,
        instance_index: Option<usize>,
        parent: Option<InspectNodeIndex>,
        stats: MemoryStats,
    ) -> Option<InspectNodeIndex> {
        if parent.is_some_and(|index| index.0 >= self.nodes_written) {
            self.nodes_truncated = true;
            return None;
        }
        let Some(slot) = self.nodes.get_mut(self.nodes_written) else {
            self.nodes_truncated = true;
            return None;
        };
        let index = InspectNodeIndex(self.nodes_written);
        *slot = Some(InspectNode {
            component,
            instance_index,
            parent,
            stats,
        });
        self.nodes_written += 1;
        Some(index)
    }

    /// Writes a named counter for an existing node, or records counter truncation.
    pub fn push_counter(
        &mut self,
        node: InspectNodeIndex,
        name: &'static str,
        value: usize,
        saturated: bool,
    ) -> bool {
        self.push_indexed_counter(node, InspectCounterSpec::new(None, name, value, saturated))
    }

    /// Writes a counter associated with one indexed instance of an existing node.
    pub fn push_indexed_counter(
        &mut self,
        node: InspectNodeIndex,
        counter: InspectCounterSpec,
    ) -> bool {
        if node.0 >= self.nodes_written {
            self.counters_truncated = true;
            return false;
        }
        let Some(slot) = self.counters.get_mut(self.counters_written) else {
            self.counters_truncated = true;
            return false;
        };
        *slot = Some(InspectCounter {
            node,
            instance_index: counter.instance_index,
            name: counter.name,
            value: counter.value,
            saturated: counter.saturated,
        });
        self.counters_written += 1;
        true
    }
}

impl<A: Inspect + ?Sized> Inspect for &A {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        (**self).inspect(output, parent);
    }
}

impl<A: Inspect + ?Sized> Inspect for &mut A {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        (**self).inspect(output, parent);
    }
}

#[cfg(feature = "inspect-ext")]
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
        node: InspectNodeIndex,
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
    pub fn record(
        &mut self,
        node: InspectNodeIndex,
        def: &'static MetricDef,
        value: Reading,
        window: Window,
    ) {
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
            .is_some_and(|s| replace(&mut s.fast, true));
        FastOnly { out: self, prior }
    }
}

#[cfg(feature = "inspect-ext")]
impl<'a> Deref for FastOnly<'_, 'a> {
    type Target = InspectOutput<'a>;

    fn deref(&self) -> &Self::Target {
        self.out
    }
}

#[cfg(feature = "inspect-ext")]
impl DerefMut for FastOnly<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.out
    }
}

#[cfg(feature = "inspect-ext")]
impl Drop for FastOnly<'_, '_> {
    fn drop(&mut self) {
        if let Some(s) = &mut self.out.detail {
            s.fast = self.prior;
        }
    }
}

#[cfg(feature = "inspect-ext")]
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
