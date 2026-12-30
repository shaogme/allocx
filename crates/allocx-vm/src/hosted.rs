//! Native VM adapters, transactions and page indexes on supported hosted ABIs.

#[path = "backend.rs"]
mod backend;

#[path = "pages.rs"]
mod pages;

#[path = "protocol.rs"]
mod protocol;

#[path = "reservation.rs"]
mod reservation;

#[path = "vm_source.rs"]
mod vm_source;

#[cfg(test)]
#[path = "recovery.rs"]
mod recovery;

#[cfg(test)]
#[path = "model.rs"]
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
