//! Test-only allocator models, failure injectors, and conformance runners.
//! These helpers use `std` and are not part of production dependency paths.
mod capabilities;
mod conformance;
mod fault;
mod grants;
mod model;
mod trace;

pub use capabilities::{CapabilityConformanceRunner, CapabilityReport};
pub use conformance::{
    AllocatorFactory, CaseFailure, ConformanceOptions, ConformanceReport, ConformanceRunner,
};
pub use fault::FaultInjectingAllocator;
pub use grants::{GrantFault, GrantRecorder};
pub use model::{ModelAllocator, ModelConfig, ModelFactory};
pub use trace::{TraceEvent, TraceSnapshot, TracingAllocator};

use allocx_core::{Inspect, InspectCounter, InspectNode, InspectOutput, MemoryStats};

/// Test helper for reading the local snapshot at the root of an inspect tree.
pub trait InspectStatsExt: Inspect {
    /// Captures the first node's statistics without aggregating child nodes.
    fn inspect_stats(&self) -> MemoryStats {
        let mut nodes: [Option<InspectNode>; 1] = [None];
        let mut counters: [Option<InspectCounter>; 0] = [];
        let Ok(mut output) = InspectOutput::new(&mut nodes, &mut counters) else {
            return MemoryStats::default();
        };
        output.capture(self);
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .map_or_else(MemoryStats::default, |node| node.stats())
    }
}

impl<A: Inspect + ?Sized> InspectStatsExt for A {}
