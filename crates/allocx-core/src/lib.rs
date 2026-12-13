#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("../../../docs/safety/core-allocation-contracts.md")]

mod capabilities;
mod contracts;
mod domain;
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

pub use domain::{Domain, DomainMember, DomainRef, SameDomain};

pub use ownership::{BlockGuard, InitGuard, RawBuffer};

pub use recovery::{
    BuildError, BuildInError, BuildParts, CloneBuildError, CollectError, CollectParts, InsertError,
    InsertErrorKind, PushError, RecoverBuild, RefCountError,
};

/// Checks whether two handles borrow the same complete [`Domain`].
///
/// A positive answer proves that either endpoint can release or resize a
/// block from the other, subject to the remaining [`Release`] preconditions
/// (exact current request, liveness, unique ownership and no aliasing).
/// A resize may still fail. `None` means unproven, not necessarily incompatible.
/// The check is constant-time and never queries the underlying allocator.
pub fn prove_same_domain<'a, D: DomainMember + ?Sized, S: DomainMember + ?Sized>(
    destination: &'a D,
    source: &'a S,
) -> Option<SameDomain<'a, D, S>> {
    SameDomain::check(destination, source)
}
