//! Double-ended sequences with explicit allocator ownership.
//! The crate provides a ring-buffer deque and a per-node linked list.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod linked_list;
mod vec_deque;

pub use allocx_core::{InsertError, InsertErrorKind, PushError};
pub use linked_list::{LinkedList, LinkedListIter, LinkedListIterMut};
pub use vec_deque::{Iter, IterMut, VecDeque};
