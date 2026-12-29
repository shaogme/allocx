use allocx_core::{
    BudgetAxis, BudgetCut, Inspect, InspectNodeIndex, InspectOutput, MemoryStats, MemoryStatsParts,
};

/// Absolute dimensions at one named book. Arithmetic never wraps even for
/// axes with no policy cap below the address-space maximum.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BudgetLimits {
    limits: [usize; 7],
}

/// One dimension at a single linearization point. Peaks are never sums of
/// per-owner peaks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AxisSnapshot {
    /// Configured maximum.
    pub limit: usize,
    /// Confirmed holdings.
    pub held: usize,
    /// Reserved but not yet settled.
    pub pending: usize,
    /// Possibly materialized and not proven gone.
    pub uncertain: usize,
    /// Sum of the three non-overlapping balances above.
    pub charged: usize,
    /// Maximum confirmed balance.
    pub peak_held: usize,
    /// Maximum admitted balance including pending and uncertain effects.
    pub peak_charged: usize,
    /// Largest attempted total, including refusals.
    pub attempted: usize,
    /// Attempted total exceeded the representable range.
    pub attempted_overflow: bool,
    /// Denials attributed to this dimension (first failing axis).
    pub rejected: usize,
}

/// A slot's contribution to the aggregate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OwnerBalance {
    /// Confirmed resources.
    pub held: usize,
    /// Unsettled precharges.
    pub pending: usize,
    /// Quarantined resources.
    pub uncertain: usize,
}

/// Fixed per-slot diagnostic. A forgotten owner can leave an occupied slot
/// with no reachable handle. It may not be reclaimed on a timer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OwnerSnapshot {
    /// Registration epoch within this particular slot.
    pub generation: usize,
    /// Bound cut, or None for an unused slot.
    pub cut: Option<BudgetCut>,
    /// Per-axis balances in [`BudgetAxis::all()`] order.
    pub balances: [OwnerBalance; 7],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BookStatus {
    pub(crate) stopped: bool,
    pub(crate) corrupt: bool,
    pub(crate) sequence: usize,
    pub(crate) counters_saturated: bool,
    pub(crate) bootstrap_bytes: usize,
}

/// One coherent book state. Never sum different axes as physical footprint.
/// Each accessor reads the same captured state, never the live book.
///
/// ```
/// use allocx_quota::{Book, BudgetLimits};
/// let snap = Book::<1>::new(BudgetLimits::unlimited()).snapshot();
/// assert_eq!(snap.committed().charged, 0);
/// ```
///
/// ```compile_fail
/// use allocx_quota::{Book, BudgetLimits};
/// let mut snap = Book::<1>::new(BudgetLimits::unlimited()).snapshot();
/// snap.committed.held = 1;
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BudgetSnapshot {
    axes: [AxisSnapshot; 7],
    status: BookStatus,
}

impl BudgetSnapshot {
    pub(crate) const fn from_parts(axes: [AxisSnapshot; 7], status: BookStatus) -> Self {
        Self { axes, status }
    }

    /// Reads one of the seven dimensions in [`BudgetAxis::all()`] order.
    pub const fn axis(&self, axis: BudgetAxis) -> AxisSnapshot {
        self.axes[axis as usize]
    }

    /// Simultaneous requests in bytes.
    pub const fn overlap(&self) -> AxisSnapshot {
        self.axis(BudgetAxis::Overlap)
    }

    /// Simultaneous request count.
    pub const fn blocks(&self) -> AxisSnapshot {
        self.axis(BudgetAxis::Blocks)
    }

    /// Operation staging bytes.
    pub const fn transient(&self) -> AxisSnapshot {
        self.axis(BudgetAxis::Transient)
    }

    /// Backing storage at a single cut.
    pub const fn retained(&self) -> AxisSnapshot {
        self.axis(BudgetAxis::Retained)
    }

    /// Explicit metadata (not hidden allocator overhead).
    pub const fn metadata(&self) -> AxisSnapshot {
        self.axis(BudgetAxis::Metadata)
    }

    /// Logical activations, including unknown outcomes.
    pub const fn committed(&self) -> AxisSnapshot {
        self.axis(BudgetAxis::Committed)
    }

    /// Address space.
    pub const fn reservation(&self) -> AxisSnapshot {
        self.axis(BudgetAxis::Reservation)
    }

    /// Whether new admissions are administratively closed.
    pub const fn stopped(&self) -> bool {
        self.status.stopped
    }

    /// The book detected an invalid transition; do not rely on its exact values.
    pub const fn corrupt(&self) -> bool {
        self.status.corrupt
    }

    /// Ordering marker for ledger transitions.
    pub const fn sequence(&self) -> usize {
        self.status.sequence
    }

    /// At least one diagnostic field reached its representable maximum.
    pub const fn counters_saturated(&self) -> bool {
        self.status.counters_saturated
    }

    /// Optional bootstrap charge included in metadata.
    pub const fn bootstrap_bytes(&self) -> usize {
        self.status.bootstrap_bytes
    }
}

impl BudgetLimits {
    /// No policy limit other than representability.
    pub const fn unlimited() -> Self {
        Self {
            limits: [usize::MAX; 7],
        }
    }

    /// Limit request bytes and block count together, including pending ones.
    pub const fn with_overlap(mut self, bytes: usize, blocks: usize) -> Self {
        self.limits[BudgetAxis::Overlap as usize] = bytes;
        self.limits[BudgetAxis::Blocks as usize] = blocks;
        self
    }

    /// Limit outstanding additional transaction workspace.
    pub const fn with_transient(mut self, bytes: usize) -> Self {
        self.limits[BudgetAxis::Transient as usize] = bytes;
        self
    }

    /// Limit backing storage at the selected cut.
    pub const fn with_retained(mut self, bytes: usize) -> Self {
        self.limits[BudgetAxis::Retained as usize] = bytes;
        self
    }

    /// Limit explicitly covered metadata bytes.
    pub const fn with_metadata(mut self, bytes: usize) -> Self {
        self.limits[BudgetAxis::Metadata as usize] = bytes;
        self
    }

    /// Limit logical activation, not RSS or OS commit charge.
    pub const fn with_committed(mut self, bytes: usize) -> Self {
        self.limits[BudgetAxis::Committed as usize] = bytes;
        self
    }

    /// Limit VM reservation lengths in bytes.
    pub const fn with_reservation(mut self, bytes: usize) -> Self {
        self.limits[BudgetAxis::Reservation as usize] = bytes;
        self
    }

    /// Look up the limit for one axis.
    pub const fn limit(self, axis: BudgetAxis) -> usize {
        self.limits[axis as usize]
    }
}

impl Inspect for BudgetSnapshot {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            counters_saturated: self.counters_saturated(),
            ..MemoryStatsParts::default()
        });
        let Some(root) = output.push_node("allocx-quota::Book", None, parent, stats) else {
            return;
        };
        output.push_counter(
            root,
            "snapshot_available",
            usize::from(!self.corrupt()),
            false,
        );
        output.push_counter(root, "corrupt", usize::from(self.corrupt()), false);
        output.push_counter(root, "stopped", usize::from(self.stopped()), false);
        output.push_counter(
            root,
            "sequence",
            self.sequence(),
            self.sequence() == usize::MAX,
        );
        output.push_counter(root, "bootstrap_bytes", self.bootstrap_bytes(), false);
        if self.corrupt() {
            return;
        }
        for (index, (name, row)) in [
            "overlap_bytes",
            "overlap_blocks",
            "transient_bytes",
            "retained_bytes",
            "metadata_bytes",
            "committed_bytes",
            "reservation_bytes",
        ]
        .into_iter()
        .zip(&self.axes)
        .enumerate()
        {
            let Some(node) = output.push_node(name, Some(index), Some(root), stats) else {
                break;
            };
            for (label, amount) in [
                ("limit", row.limit),
                ("held", row.held),
                ("pending", row.pending),
                ("uncertain", row.uncertain),
                ("charged", row.charged),
                ("peak_held", row.peak_held),
                ("peak_charged", row.peak_charged),
            ] {
                output.push_counter(node, label, amount, false);
            }
            output.push_counter(node, "attempted", row.attempted, row.attempted_overflow);
            output.push_counter(node, "rejected", row.rejected, row.rejected == usize::MAX);
        }
    }
}
