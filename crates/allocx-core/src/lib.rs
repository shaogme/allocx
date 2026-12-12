#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("../../../docs/safety/core-allocation-contracts.md")]

mod contracts;
mod ownership;

pub use contracts::{
    AllocError, AllocErrorKind, AllocRequest, AllocRequestError, Allocate, BackendDomain,
    BackendError, ErrorCause, ErrorFlags, InPlaceResize, Inspect, InspectCounter,
    InspectCounterSpec, InspectNode, InspectNodeIndex, InspectOutput, InspectOutputError,
    InspectReport, MemoryStats, MemoryStatsParts, Release, ReserveError, ResizeRange, Trim,
    TrimError, TrimReport, Zeroed,
};

pub use ownership::{BlockGuard, InitGuard, RawBuffer};
