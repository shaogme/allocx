#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("../../../docs/safety/core-allocation-contracts.md")]

mod capabilities;
mod contracts;
mod ownership;
mod recovery;

pub use capabilities::{
    AllocatorAware, InspectableRelease, NewIn, TryClone, TryCloneIn, TryDowngrade, TryExtend,
    TryFromBorrowedIn, TryFromIterIn, TryInsertAt, TryNewIn, TryPush, TryPushBack, TryPushFront,
    TryReserve, TryUpgrade, TryWithCapacityIn, ViaClone,
};

pub use contracts::{
    AllocError, AllocErrorKind, AllocRequest, AllocRequestError, Allocate, BackendDomain,
    BackendError, ErrorCause, ErrorFlags, InPlaceResize, Inspect, InspectCounter,
    InspectCounterSpec, InspectNode, InspectNodeIndex, InspectOutput, InspectOutputError,
    InspectReport, MemoryStats, MemoryStatsParts, Release, ReserveError, ResizeRange, Trim,
    TrimError, TrimReport, Zeroed,
};

pub use ownership::{BlockGuard, InitGuard, RawBuffer};

pub use recovery::{
    BuildError, BuildInError, BuildParts, CloneBuildError, CollectError, CollectParts, InsertError,
    InsertErrorKind, PushError, RecoverBuild, RefCountError,
};
