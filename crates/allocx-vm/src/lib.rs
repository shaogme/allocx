//! Virtual memory reservations backed by caller-owned metadata.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod backend;

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod pages;

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod protocol;

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod reservation;

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod vm_source;

#[cfg(test)]
#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod recovery;

#[cfg(test)]
#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod model;

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
pub use crate::{
    pages::{PageLayout, PageLayoutError, PageOffsets, PageState, PageStates, VmMetadata, VmMode},
    protocol::{
        ActivationError, BatchFailure, CommitBounds, MaintenanceError, MaintenanceReport,
        PurgeLimits, PurgePolicy, ReclaimError, ReclaimReport, StepStop, VM_BACKEND_DOMAIN,
        VmError, VmOperation, VmOptions, VmPlacement, VmPlacementError, VmPlacementKind,
        VmPlacementQueryError, VmPlan,
    },
    reservation::{MappingState, VmInitError},
    vm_source::{VmFinish, VmSource},
};

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
#[cfg(feature = "diagnostics")]
pub use crate::{pages::PageIndexStats, protocol::VmActivity};

#[cfg(feature = "inspect-ext")]
/// VM state gauges and, with `diagnostics`, backend-operation counters.
/// Rentable-run lengths are in pages indexed by alignment bytes. They do not
/// predict commit success. Activity counts backend batches, not lease
/// releases; batch-size bins are 1, 2–16, 17–256 and 257+ pages.
pub mod diag {
    pub use crate::metric_defs::{
        BOUNDS, COMMITS, DECOMMITS, FAILURES, ISOLATED, LONGEST, PEAK_FREE, PEAK_Q, REPAIRED,
        REPAIRS, WIDTHS,
    };
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-vm";
        LONGEST:"longest_rentable_pages",Gauge,Pages,AlignmentBytes,Current;
        BOUNDS:"commit_bounds",Gauge,Bytes,Scalar,Current;
        COMMITS:"commit_calls",Counter,Calls,Scalar,SinceInit;
        DECOMMITS:"decommit_calls",Counter,Calls,Scalar,SinceInit;
        REPAIRS:"repair_calls",Counter,Calls,Scalar,SinceInit;
        FAILURES:"batch_failures",Counter,Calls,Scalar,SinceInit;
        ISOLATED:"isolated",Counter,Pages,Scalar,SinceInit;
        REPAIRED:"repaired",Counter,Pages,Scalar,SinceInit;
        WIDTHS:"batch_widths",Bucket,Calls,Bin,SinceInit;
        PEAK_FREE:"peak_committed_free",Peak,Pages,Scalar,SinceInit;
        PEAK_Q:"peak_quarantined",Peak,Pages,Scalar,SinceInit;
    }
}
