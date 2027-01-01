//! Native VM adapters, transactions and page indexes on supported hosted ABIs.

mod backend;

mod pages;

mod protocol;

mod reservation;

mod vm_source;

#[cfg(test)]
mod recovery;

#[cfg(test)]
mod model;

pub use self::{
    pages::{PageLayout, PageLayoutError, PageOffsets, PageState, PageStates, VmMetadata, VmMode},
    protocol::{
        ActivationError, BatchFailure, CommitBounds, MaintenanceError, MaintenanceReport,
        PurgeLimits, PurgePolicy, ReclaimError, ReclaimReport, StepStop, VmError, VmOperation,
        VmOptions, VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError, VmPlan,
    },
    reservation::{MappingState, VmInitError},
    vm_source::{VmFinish, VmSource},
};

#[cfg(feature = "diagnostics")]
pub use self::{pages::PageIndexStats, protocol::VmActivity};
