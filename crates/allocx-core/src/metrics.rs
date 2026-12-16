use crate::InspectNodeIndex;

#[cfg(feature = "diagnostic-events")]
use crate::EventCount;

#[cfg(target_has_atomic = "ptr")]
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// How to interpret a metric's numeric reading.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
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
}

/// Physical or logical unit of an observation, not its coverage axis.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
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
}

/// Meaning of a key in [Diagnostic::index].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Axis {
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
}

/// Interval over which a metric's gauge, counter, or peak is defined.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Period {
    /// Current state at observation, not lifetime accumulation.
    Current,
    /// Since initialization of the observed component.
    SinceInit,
    /// Since the last completed rebuild or clear, or initial state.
    SinceRebuildOrClear,
    /// Over the observations explicitly submitted to a sampler.
    Batch,
}

/// Synchronization boundary of a reading, independent of its accuracy.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Window {
    /// Within a single node's borrow or lock. Does not cover the whole tree.
    Node,
    /// Read individually. Other fields can describe different instants.
    Independent,
    /// Explicit observation batch, not a claim of simultaneous snapshots.
    Batch,
}

/// Explanation for a value which cannot be supplied or interpreted.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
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
impl From<EventCount> for Reading {
    fn from(c: EventCount) -> Self {
        if c.overflowed() {
            Self::Saturated
        } else {
            Self::Exact(c.value())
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
    pub(super) fn valid(self) -> bool {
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

/// Semantic dimensions of a diagnostic metric.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MetricShape {
    kind: Kind,
    unit: Unit,
    axis: Axis,
    period: Period,
}

impl MetricShape {
    /// Defines how a number is measured, indexed, and accumulated.
    pub const fn new(kind: Kind, unit: Unit, axis: Axis, period: Period) -> Self {
        Self {
            kind,
            unit,
            axis,
            period,
        }
    }
}

/// Static schema shared by readers and producers. Use the name and revision,
/// not the descriptor's address, to identify an interpretation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MetricDef {
    name: &'static str,
    revision: u16,
    shape: MetricShape,
}

impl MetricDef {
    /// Describes a static metric. Selection and reservation validate a nonzero
    /// revision and a two-part ASCII name of at most 96 bytes.
    pub const fn new(name: &'static str, revision: u16, shape: MetricShape) -> Self {
        Self {
            name,
            revision,
            shape,
        }
    }

    /// Namespaced identifier in the form "crate::field".
    pub const fn name(self) -> &'static str {
        self.name
    }

    /// Interpretation revision, independent of the address of this descriptor.
    pub const fn revision(self) -> u16 {
        self.revision
    }

    /// Kind of reading.
    pub const fn kind(self) -> Kind {
        self.shape.kind
    }

    /// Unit in which its numbers are expressed.
    pub const fn unit(self) -> Unit {
        self.shape.unit
    }

    /// Meaning of an indexed reading.
    pub const fn axis(self) -> Axis {
        self.shape.axis
    }

    /// Accumulation interval.
    pub const fn period(self) -> Period {
        self.shape.period
    }

    pub(super) fn valid(self) -> bool {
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
            $crate::diagnostics::MetricShape::new(
                $crate::diagnostics::Kind::$kind, $crate::diagnostics::Unit::$unit,
                $crate::diagnostics::Axis::$axis, $crate::diagnostics::Period::$period));
    )+ };
}
/// One published reading, attached to a node already present in this output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    /// Coordinate in this [crate::InspectOutput], not a persistent object identity.
    pub node: InspectNodeIndex,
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

/// Bounded cost event meter. Lost increments demote to lower bounds.
/// Independent observations; compare totals only after quiescence.
#[cfg(target_has_atomic = "ptr")]
pub struct AtomicEvent {
    count: AtomicUsize,
    flags: AtomicUsize,
}

#[cfg(target_has_atomic = "ptr")]
impl AtomicEvent {
    /// Starts an event meter at exact zero, with no sticky loss or overflow.
    pub const fn empty() -> Self {
        Self {
            count: AtomicUsize::new(0),
            flags: AtomicUsize::new(0),
        }
    }

    /// Tries at most four atomic updates. Overflow saturates permanently;
    /// update contention may lose an increment and permanently mark a lower bound.
    pub fn add(&self, n: usize) {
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
