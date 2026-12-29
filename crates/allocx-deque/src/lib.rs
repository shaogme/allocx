//! Double-ended sequences with explicit allocator ownership.
//! The crate provides a ring-buffer deque and a per-node linked list.
//!
//! Both sequences support `for` by shared reference, mutable reference and
//! value. A consuming iterator owns the original allocator and drops any
//! elements left when the iterator is dropped.
//!
//! [`VecDeque::try_from_iter_in`] and [`LinkedList::try_from_iter_in`] build
//! recoverably. To resume after restoring the allocation budget, chain the
//! rejected item in front of the remaining iterator, not the committed prefix.
//! Import [`allocx_core::TryFromIterIn`] for `try_from_iter` with a default
//! handle. Standard `collect` and `extend` require `panic-api`; only the former
//! needs a default allocator.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

#[cfg(feature = "serde")]
mod serde_impl;

mod linked_list;
mod vec_deque;

#[cfg(feature = "serde")]
pub use serde_impl::{LinkedListDeserializeSeed, VecDequeDeserializeSeed};

pub use allocx_core::{InsertError, InsertErrorKind, MapBuildError, PushError};
pub use linked_list::{
    CursorMut, LinkedList, LinkedListIntoIter, LinkedListIter, LinkedListIterMut,
    LinkedListTryFromIterError, TransferError,
};
pub use vec_deque::{IntoIter, Iter, IterMut, VecDeque, VecDequeTryFromIterError};
