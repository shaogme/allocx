use super::{LinkedList, Node};
use allocx_core::Release;
use core::{
    iter::FusedIterator,
    marker::PhantomData,
    ptr::{NonNull, read},
};

/// A double-ended shared iterator over a linked list.
pub struct LinkedListIter<'a, T, A: Release> {
    front: Option<NonNull<Node<T>>>,
    back: Option<NonNull<Node<T>>>,
    remaining: usize,
    marker: PhantomData<&'a LinkedList<T, A>>,
}

/// A double-ended mutable iterator over a linked list.
pub struct LinkedListIterMut<'a, T, A: Release> {
    front: Option<NonNull<Node<T>>>,
    back: Option<NonNull<Node<T>>>,
    remaining: usize,
    marker: PhantomData<&'a mut LinkedList<T, A>>,
}

impl<'a, T, A: Release> LinkedListIter<'a, T, A> {
    pub(super) fn new(list: &'a LinkedList<T, A>) -> Self {
        Self {
            front: Node::view(&list.head),
            back: list.tail,
            remaining: list.len,
            marker: PhantomData,
        }
    }
}

impl<'a, T, A: Release> LinkedListIterMut<'a, T, A> {
    pub(super) fn new(list: &'a mut LinkedList<T, A>) -> Self {
        Self {
            front: Node::view(&list.head),
            back: list.tail,
            remaining: list.len,
            marker: PhantomData,
        }
    }
}

impl<'a, T, A: Release> Iterator for LinkedListIter<'a, T, A> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let Some(node) = self.front else {
            self.remaining = 0;
            return None;
        };
        // SAFETY: The cursor points to a live node covered by the list borrow; advancing it before
        // returning the shared reference preserves the iterator's double-ended ownership bound.
        self.front = unsafe { Node::view(&(*node.as_ptr()).next) };
        self.remaining -= 1;
        // SAFETY: The node remains alive for `'a` because the borrowed list cannot be mutated.
        Some(unsafe { &(*node.as_ptr()).value })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<T, A: Release> DoubleEndedIterator for LinkedListIter<'_, T, A> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let Some(node) = self.back else {
            self.remaining = 0;
            return None;
        };
        // SAFETY: The cursor points to a live node covered by the list borrow; advancing it before
        // returning the shared reference preserves the iterator's double-ended ownership bound.
        self.back = unsafe { read(&raw const (*node.as_ptr()).prev) };
        self.remaining -= 1;
        // SAFETY: The node remains alive for `'a` because the borrowed list cannot be mutated.
        Some(unsafe { &(*node.as_ptr()).value })
    }
}

impl<T, A: Release> ExactSizeIterator for LinkedListIter<'_, T, A> {}

impl<T, A: Release> FusedIterator for LinkedListIter<'_, T, A> {}

impl<'a, T, A: Release> Iterator for LinkedListIterMut<'a, T, A> {
    type Item = &'a mut T;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let Some(node) = self.front else {
            self.remaining = 0;
            return None;
        };
        // SAFETY: The cursor points to a live node exclusively borrowed for `'a`; advancing it
        // before creating a mutable reference prevents this node from being yielded again.
        self.front = unsafe { Node::view(&(*node.as_ptr()).next) };
        self.remaining -= 1;
        // SAFETY: Each call consumes one distinct node from the front/back cursor range, including
        // when both ends are mixed; the marker keeps the list exclusively borrowed for `'a`.
        Some(unsafe { &mut (*node.as_ptr()).value })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<T, A: Release> DoubleEndedIterator for LinkedListIterMut<'_, T, A> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let Some(node) = self.back else {
            self.remaining = 0;
            return None;
        };
        // SAFETY: The cursor points to a live node exclusively borrowed for `'a`; advancing it
        // before creating a mutable reference prevents this node from being yielded again.
        self.back = unsafe { read(&raw const (*node.as_ptr()).prev) };
        self.remaining -= 1;
        // SAFETY: Each call consumes one distinct node from the front/back cursor range, including
        // when both ends are mixed; the marker keeps the list exclusively borrowed for `'a`.
        Some(unsafe { &mut (*node.as_ptr()).value })
    }
}

impl<T, A: Release> ExactSizeIterator for LinkedListIterMut<'_, T, A> {}

impl<T, A: Release> FusedIterator for LinkedListIterMut<'_, T, A> {}

// SAFETY: The iterator only exposes shared references to T, and its lifetime marker borrows the
// list, so moving it across threads requires both T and the allocator handle to be Sync.
unsafe impl<T: Sync, A: Release + Sync> Send for LinkedListIter<'_, T, A> {}

// SAFETY: Shared access to this iterator cannot mutate cursors or payloads; the list borrow and
// shared items require T and the allocator handle to be Sync.
unsafe impl<T: Sync, A: Release + Sync> Sync for LinkedListIter<'_, T, A> {}

// SAFETY: The iterator owns an exclusive borrow of its list for `'a`, so moving it across threads
// requires the payload and allocator handle to be Send.
unsafe impl<T: Send, A: Release + Send> Send for LinkedListIterMut<'_, T, A> {}

// SAFETY: Sharing a reference to the iterator cannot yield or mutate values; T and A: Sync preserve
// the shared-reference guarantee of its exclusive list-borrow marker.
unsafe impl<T: Sync, A: Release + Sync> Sync for LinkedListIterMut<'_, T, A> {}
