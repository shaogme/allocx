use core::{
    alloc::Layout,
    iter::FusedIterator,
    marker::PhantomData,
    ptr::{NonNull, drop_in_place, read},
};

use allocx_core::{
    AllocRequest, AllocatorAware, BlockGuard, NewIn, PushError, Release, ReserveError, TryClone,
    TryCloneIn, TryPushBack, TryPushFront,
};

struct Node<T> {
    prev: Option<NonNull<Node<T>>>,
    next: Option<NonNull<Node<T>>>,
    value: T,
}

struct NodeReleaseGuard<'a, A: Release> {
    allocator: &'a A,
    pointer: NonNull<u8>,
    request: AllocRequest,
}

/// A doubly linked list whose nodes are individually allocated in one explicit domain.
pub struct LinkedList<T, A: Release> {
    allocator: A,
    request: AllocRequest,
    head: Option<NonNull<Node<T>>>,
    tail: Option<NonNull<Node<T>>>,
    len: usize,
}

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

impl<'a, A: Release> NodeReleaseGuard<'a, A> {
    fn new<T>(allocator: &'a A, node: NonNull<Node<T>>, request: AllocRequest) -> Self {
        Self {
            allocator,
            pointer: node.cast(),
            request,
        }
    }
}

impl<A: Release> Drop for NodeReleaseGuard<'_, A> {
    fn drop(&mut self) {
        // SAFETY: This guard owns the detached node's exact request. The payload has been moved or
        // its destructor is unwinding, so releasing this block cannot invalidate a live reference.
        unsafe { self.allocator.release(self.pointer, self.request) };
    }
}

impl<T, A: Release> AllocatorAware for LinkedList<T, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T: Clone, A: Release> TryCloneIn for LinkedList<T, A> {
    type Cloned<B: Release> = LinkedList<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<T: Clone, A: Release + Clone> TryClone for LinkedList<T, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<T, A: Release> NewIn for LinkedList<T, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<T, A: Release> TryPushBack<T> for LinkedList<T, A> {
    fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push_back(value)
    }
}

impl<T, A: Release> TryPushFront<T> for LinkedList<T, A> {
    fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push_front(value)
    }
}

impl<T, A: Release> LinkedList<T, A> {
    /// Creates an empty list that owns the allocator handle without allocating a sentinel.
    pub fn new_in(allocator: A) -> Self {
        let request = match AllocRequest::try_new(Layout::new::<Node<T>>()) {
            Ok(request) => request,
            Err(_) => panic!("linked-list node layout must be non-zero"),
        };
        Self {
            allocator,
            request,
            head: None,
            tail: None,
            len: 0,
        }
    }

    /// Returns the number of nodes in the list.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Reports whether the list contains no nodes.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the allocator handle that owns every node in this list.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Allocates and links a new node at the front, returning the value on failure.
    pub fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push(value, true)
    }

    /// Allocates and links a new node at the back, returning the value on failure.
    pub fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push(value, false)
    }

    fn try_push(&mut self, value: T, at_front: bool) -> Result<(), PushError<T>> {
        let Some(new_len) = self.len.checked_add(1) else {
            return Err(PushError::new(ReserveError::CapacityOverflow, value));
        };
        let allocation = match BlockGuard::try_new(&self.allocator, self.request) {
            Ok(allocation) => allocation,
            Err(error) => return Err(PushError::new(ReserveError::Alloc(error), value)),
        };
        let node = allocation.pointer().cast::<Node<T>>();
        let prev = if at_front { None } else { self.tail };
        let next = if at_front { self.head } else { None };
        // SAFETY: BlockGuard owns an aligned block for exactly Node<T>, and this write initializes
        // every field before the allocation is linked into the list (C1–C3, C7, C11).
        unsafe { node.as_ptr().write(Node { prev, next, value }) };
        let _allocation_owner = allocation.into_raw_parts();
        if at_front {
            if let Some(old_head) = self.head {
                // SAFETY: The old head remains uniquely owned by this list and its previous link
                // is updated before the new node becomes the list head (C2–C3, C7).
                unsafe { (*old_head.as_ptr()).prev = Some(node) };
            } else {
                self.tail = Some(node);
            }
            self.head = Some(node);
        } else {
            if let Some(old_tail) = self.tail {
                // SAFETY: The old tail remains uniquely owned by this list and its next link is
                // updated before the new node becomes the list tail (C2–C3, C7).
                unsafe { (*old_tail.as_ptr()).next = Some(node) };
            } else {
                self.head = Some(node);
            }
            self.tail = Some(node);
        }
        self.len = new_len;
        Ok(())
    }

    /// Removes and returns the front value, if present.
    pub fn pop_front(&mut self) -> Option<T> {
        let node = self.detach_front()?;
        let guard = NodeReleaseGuard::new(&self.allocator, node, self.request);
        // SAFETY: The detached node contains one initialized value, and reading it transfers its
        // ownership to the caller before the exact node allocation is released (C2–C3, C7, C11).
        let value = unsafe { read(&raw const (*node.as_ptr()).value) };
        drop(guard);
        Some(value)
    }

    /// Removes and returns the back value, if present.
    pub fn pop_back(&mut self) -> Option<T> {
        let node = self.detach_back()?;
        let guard = NodeReleaseGuard::new(&self.allocator, node, self.request);
        // SAFETY: The detached node contains one initialized value, and reading it transfers its
        // ownership to the caller before the exact node allocation is released (C2–C3, C7, C11).
        let value = unsafe { read(&raw const (*node.as_ptr()).value) };
        drop(guard);
        Some(value)
    }

    /// Returns a shared reference to the front value.
    pub fn front(&self) -> Option<&T> {
        let node = self.head?;
        // SAFETY: A shared borrow keeps every linked node alive and prevents structural mutation.
        Some(unsafe { &(*node.as_ptr()).value })
    }

    /// Returns an exclusive reference to the front value.
    pub fn front_mut(&mut self) -> Option<&mut T> {
        let node = self.head?;
        // SAFETY: The exclusive list borrow prevents all other access to its uniquely owned nodes.
        Some(unsafe { &mut (*node.as_ptr()).value })
    }

    /// Returns a shared reference to the back value.
    pub fn back(&self) -> Option<&T> {
        let node = self.tail?;
        // SAFETY: A shared borrow keeps every linked node alive and prevents structural mutation.
        Some(unsafe { &(*node.as_ptr()).value })
    }

    /// Returns an exclusive reference to the back value.
    pub fn back_mut(&mut self) -> Option<&mut T> {
        let node = self.tail?;
        // SAFETY: The exclusive list borrow prevents all other access to its uniquely owned nodes.
        Some(unsafe { &mut (*node.as_ptr()).value })
    }

    /// Returns a double-ended iterator over shared references to the values.
    pub fn iter(&self) -> LinkedListIter<'_, T, A> {
        LinkedListIter {
            front: self.head,
            back: self.tail,
            remaining: self.len,
            marker: PhantomData,
        }
    }

    /// Returns a double-ended iterator over exclusive references to the values.
    pub fn iter_mut(&mut self) -> LinkedListIterMut<'_, T, A> {
        LinkedListIterMut {
            front: self.head,
            back: self.tail,
            remaining: self.len,
            marker: PhantomData,
        }
    }

    /// Clones values in order into nodes owned by a separate allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<LinkedList<T, B>, ReserveError>
    where
        T: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(&self, allocator: B) -> Result<LinkedList<T, B>, ReserveError>
    where
        T: Clone,
    {
        let mut clone = LinkedList::new_in(allocator);
        for value in self.iter() {
            if let Err(error) = clone.try_push_back(value.clone()) {
                return Err(error.error());
            }
        }
        Ok(clone)
    }

    /// Clones this list into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        T: Clone,
        A: Clone,
    {
        <Self as TryClone>::try_clone(self)
    }

    /// Drops all values while leaving the list empty and reusable.
    pub fn clear(&mut self) {
        while let Some(node) = self.detach_back() {
            self.drop_detached_node(node);
        }
    }

    fn detach_front(&mut self) -> Option<NonNull<Node<T>>> {
        let node = self.head?;
        // SAFETY: The head is a live node exclusively owned through this mutable list borrow.
        let next = unsafe { read(&raw const (*node.as_ptr()).next) };
        self.head = next;
        if let Some(next) = next {
            // SAFETY: `next` remains list-owned and now has no predecessor after detachment.
            unsafe { (*next.as_ptr()).prev = None };
        } else {
            self.tail = None;
        }
        self.len -= 1;
        Some(node)
    }

    fn detach_back(&mut self) -> Option<NonNull<Node<T>>> {
        let node = self.tail?;
        // SAFETY: The tail is a live node exclusively owned through this mutable list borrow.
        let prev = unsafe { read(&raw const (*node.as_ptr()).prev) };
        self.tail = prev;
        if let Some(prev) = prev {
            // SAFETY: `prev` remains list-owned and now has no successor after detachment.
            unsafe { (*prev.as_ptr()).next = None };
        } else {
            self.head = None;
        }
        self.len -= 1;
        Some(node)
    }

    fn drop_detached_node(&self, node: NonNull<Node<T>>) {
        let guard = NodeReleaseGuard::new(&self.allocator, node, self.request);
        // SAFETY: The guard releases this detached allocation even if user Drop unwinds. No list
        // link owns the node now, and this is its sole initialized payload (C3, C5–C7, C11).
        unsafe { drop_in_place(&raw mut (*node.as_ptr()).value) };
        drop(guard);
    }
}

impl<T, A: Release> Drop for LinkedList<T, A> {
    fn drop(&mut self) {
        self.clear();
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
        self.front = unsafe { read(&raw const (*node.as_ptr()).next) };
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
        self.front = unsafe { read(&raw const (*node.as_ptr()).next) };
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

// SAFETY: Moving the list moves its allocator handle and unique node chain together; T can cross
// threads and Release preserves live blocks when its handle moves (C5–C6, C10).
unsafe impl<T: Send, A: Release + Send> Send for LinkedList<T, A> {}

// SAFETY: Shared list access only exposes shared payload references and shared allocator access;
// T and A provide the synchronization guarantees for those operations.
unsafe impl<T: Sync, A: Release + Sync> Sync for LinkedList<T, A> {}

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
