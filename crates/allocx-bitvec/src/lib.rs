//! Packed, growable bits in an explicitly selected allocation domain.
//!
//! The logical bit order is independent of native byte order. Only whole
//! authorized machine words can hold bits; the current exact allocation
//! request is still the sole repayment layout. Spare words are never read.
//!
//! ```
//! use allocx_bitvec::{BitVec, ReserveError, ReservePolicy};
//! use allocx_core::Release;
//!
//! fn nine_bits<A: Release>(allocator: A) -> Result<(), ReserveError> {
//!     let mut bits = BitVec::new_in(allocator);
//!     bits.try_resize_bits(9, false, ReservePolicy::known())?;
//!     bits.replace_bit(8, true).expect("within the logical sequence");
//!     let mut bytes = [0; 2];
//!     bits.write_lsb0_bytes(&mut bytes).expect("exact byte length");
//!     assert_eq!(bytes, [0, 1]);
//!     Ok(())
//! }
//! ```
#![no_std]
#![forbid(unsafe_code)]

mod bytes;
mod mutation;
#[cfg(feature = "serde")]
mod serde_impl;
mod traversal;
mod vector;
mod word;

#[cfg(feature = "serde")]
pub use serde_impl::{
    BitDecodeError, BitVecDeserializeSeed, BitWireFault, BitWireV2, DecodeStep, Finish,
};

pub use bytes::{BitBufferLengthError, BitBytesError};

pub use allocx_core::{
    ExactOnly, PushError, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
pub use mutation::BitRangeError;
pub use traversal::{Iter, Ones};
pub use word::{BitIndexError, BitLengthMismatch};

pub use vector::{BitBuildError, BitVec};
