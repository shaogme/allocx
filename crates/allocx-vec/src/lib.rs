//! A fallible contiguous vector backed by an explicitly supplied allocator.
//! The crate is `no_std` and does not select a global or default allocator.
//! `Vec` dereferences to its initialized slice; iterator construction and cloning stay fallible.
//! The optional `serde` feature adds sequence serialization and allocator-aware deserialization.
#![no_std]
#![forbid(unsafe_code)]

mod range;
mod vector;

pub use allocx_core::{
    ExactOnly, InsertError, InsertErrorKind, MapBuildError, PushError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
pub use range::{Drain, ExchangeError, ExchangeSide, IntoIter, RangeError};
pub use vector::{TryFromIterError, TryFromIterParts, Vec};

#[cfg(feature = "serde")]
pub use vector::VecDeserializeSeed;

use allocx_core::{Release, ReserveError};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{PanicReport, Site};

/// The caller has successfully reserved at least one slot for this element.
#[doc(hidden)]
#[inline]
pub fn push_literal<T, A: Release>(output: &mut Vec<T, A>, value: T) {
    assert!(
        output.try_push_reserved(value).is_ok(),
        "reserved vector literal exceeded its length"
    );
}

/// Builds a repeated vector; only clones after a successful reservation.
#[doc(hidden)]
pub fn repeat_literal<T: Clone, A: Release>(
    allocator: A,
    value: T,
    n: usize,
) -> Result<Vec<T, A>, ReserveError> {
    let mut output = Vec::try_with_capacity_in(n, allocator)?;
    if n != 0 {
        for _ in 1..n {
            push_literal(&mut output, value.clone());
        }
        push_literal(&mut output, value);
    }
    Ok(output)
}

/// Builds a vector in the indicated domain, returning a reservation error on failure.
///
/// `try_vec![in a; x, y]` evaluates the allocator once and reserves space for
/// the entire list **before** evaluating any element. Successful elements are
/// then evaluated left to right. `try_vec![in a; value; n]` evaluates those
/// three inputs once, in that order; it clones at most `n - 1` times and moves
/// the original last. At zero, the original is still evaluated and dropped.
/// Omit `in a;` only when the result type identifies a default allocator.
#[macro_export]
macro_rules! try_vec {
    (@unit $ignored:expr) => { () };
    (in $allocator:expr; $value:expr; $count:expr) => {
        $crate::repeat_literal($allocator, $value, $count)
    };
    (in $allocator:expr; $($item:expr),+ $(,)?) => {{
        let n = [$($crate::try_vec!(@unit $item)),+].len();
        match $crate::Vec::try_with_capacity_in(n, $allocator) {
            $crate::__literal::Result::Ok(mut output) => {
                $($crate::push_literal(&mut output, $item);)+
                $crate::__literal::Result::Ok(output)
            }
            $crate::__literal::Result::Err(error) => $crate::__literal::Result::Err(error),
        }
    }};
    (in $allocator:expr;) => { $crate::Vec::try_with_capacity_in(0, $allocator) };
    () => { $crate::try_vec![in $crate::__literal::Default::default();] };
    ($value:expr; $count:expr) => { $crate::try_vec![in $crate::__literal::Default::default(); $value; $count] };
    ($($item:expr),+ $(,)?) => { $crate::try_vec![in $crate::__literal::Default::default(); $($item),+] };
}

/// Completes the allocator-aware literal without imposing bounds on its elements.
#[doc(hidden)]
#[cfg(feature = "panic-api")]
#[track_caller]
pub fn finish_literal<T, A: Release>(result: Result<Vec<T, A>, ReserveError>) -> Vec<T, A> {
    PanicReport::or_raise(result, const { Site::new("vec!") })
}

/// Panic-on-reservation-failure counterpart of [`try_vec!`]; same evaluation order.
#[cfg(feature = "panic-api")]
#[macro_export]
macro_rules! vec {
    ($($items:tt)*) => { $crate::finish_literal($crate::try_vec![$($items)*]) };
}

#[doc(hidden)]
pub mod __literal {
    pub use core::{default::Default, result::Result};
}
