//! Virtual memory reservations backed by caller-owned metadata.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(all(
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(
        all(
            target_os = "linux",
            target_vendor = "unknown",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(
            target_os = "android",
            target_env = "",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "gnu", target_env = "msvc")
        )
    )
))]
mod hosted;

#[cfg(all(
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(
        all(
            target_os = "linux",
            target_vendor = "unknown",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(
            target_os = "android",
            target_env = "",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "gnu", target_env = "msvc")
        )
    )
))]
pub use hosted::{
    ActivationError, BatchFailure, CommitBounds, MaintenanceError, MaintenanceReport, MappingState,
    PageLayout, PageLayoutError, PageOffsets, PageState, PageStates, PurgeLimits, PurgePolicy,
    ReclaimError, ReclaimReport, StepStop, VmError, VmFinish, VmInitError, VmMetadata, VmMode,
    VmOperation, VmOptions, VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError,
    VmPlan, VmSource,
};

#[cfg(all(
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(
        all(
            target_os = "linux",
            target_vendor = "unknown",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(
            target_os = "android",
            target_env = "",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "gnu", target_env = "msvc")
        )
    )
))]
#[cfg(feature = "diagnostics")]
pub use hosted::{PageIndexStats, VmActivity};

/// VM state gauges and, with `diagnostics`, backend-operation counters.
/// Rentable-run lengths are in pages indexed by alignment bytes. They do not
/// predict commit success. Activity counts backend batches, not lease
/// releases; batch-size bins are 1, 2–16, 17–256 and 257+ pages.
#[cfg(feature = "inspect-ext")]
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
