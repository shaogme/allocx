//! Native virtual-address operations in bytes, without lease or budget policy.
mod native;

pub use native::{ByteSpan, Cause, RawReservation, ReleaseUnknown, ReserveFailure};
