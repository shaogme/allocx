use core::{
    alloc::Layout,
    error::Error,
    fmt::{self, Display, Formatter},
    iter::FusedIterator,
    marker::PhantomData,
    ops::Range,
    ptr::{NonNull, drop_in_place, read},
};

use allocx_core::{
    AllocRequest, AllocatorAware, BlockGuard, CollectError, DomainMember, NewIn, PushError,
    Release, ReserveError, SameDomain, TryClone, TryCloneIn, TryExtend, TryFromIterIn, TryPushBack,
    TryPushFront, prove_same_domain,
};

#[cfg(test)]
use {
    allocx_arena::{Arena, Bump},
    allocx_buffer::BufferSource,
    allocx_core::Domain,
    allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig, TracingAllocator},
    std::{mem::MaybeUninit, vec, vec::Vec},
};

struct Node<T> {
    prev: Option<NonNull<Node<T>>>,
    next: Option<NonNull<Node<T>>>,
    value: T,
}

/// Why a cross-list node transfer was rejected. Both lists remain unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferError {
    /// The insertion gap is beyond the destination length.
    DestinationOutOfBounds,
    /// The source range is reversed or extends beyond the list.
    InvalidSourceRange,
    /// The combined length would not fit in a `usize`.
    CapacityOverflow,
    /// The exact node allocation requests do not match.
    RequestMismatch,
    /// The two allocator handles were not borrowed from the same anchor.
    DomainUnproven,
}

type Link<T> = Option<NonNull<Node<T>>>;

struct Header<'a, A> {
    allocator: &'a A,
    request: AllocRequest,
    len: usize,
}

struct Checked<'a, A, B> {
    _proof: SameDomain<'a, A, B>,
    dst_len: usize,
    src_len: usize,
}

struct Ends<'a, T> {
    head: &'a mut Link<T>,
    tail: &'a mut Link<T>,
    len: &'a mut usize,
}

struct Gap<T> {
    left: Link<T>,
    right: Link<T>,
}

struct Transfer<'a, T, A, B> {
    checked: Checked<'a, A, B>,
    src: Ends<'a, T>,
    dst: Ends<'a, T>,
    close: Gap<T>,
    insert: Gap<T>,
    first: NonNull<Node<T>>,
    last: NonNull<Node<T>>,
}

// The counters are absent in production. All transfer-specific node
// accesses go through this one boundary, including traversal.
#[derive(Default)]
struct LinkAccess {
    #[cfg(test)]
    reads: usize,
    #[cfg(test)]
    writes: usize,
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

impl Display for TransferError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DestinationOutOfBounds => "destination gap out of bounds",
            Self::InvalidSourceRange => "invalid source range",
            Self::CapacityOverflow => "linked list length overflow",
            Self::RequestMismatch => "node allocation requests differ",
            Self::DomainUnproven => "shared allocation domain not proven",
        })
    }
}

impl Error for TransferError {}

impl<'a, A: DomainMember> Header<'a, A> {
    // Deliberately has no node pointers, allocator callbacks or mutable state.
    fn check<B: DomainMember>(
        self,
        at: usize,
        src: Header<'a, B>,
        range: &Range<usize>,
    ) -> Result<Option<Checked<'a, A, B>>, TransferError> {
        if at > self.len {
            return Err(TransferError::DestinationOutOfBounds);
        }
        if range.start > range.end || range.end > src.len {
            return Err(TransferError::InvalidSourceRange);
        }
        let count = range.end - range.start;
        if count == 0 {
            return Ok(None);
        }
        let dst_len = self
            .len
            .checked_add(count)
            .ok_or(TransferError::CapacityOverflow)?;
        let src_len = src.len - count;
        if self.request != src.request {
            return Err(TransferError::RequestMismatch);
        }
        let proof = prove_same_domain(self.allocator, src.allocator)
            .ok_or(TransferError::DomainUnproven)?;
        Ok(Some(Checked {
            _proof: proof,
            dst_len,
            src_len,
        }))
    }
}

impl LinkAccess {
    unsafe fn step<T>(&mut self, node: NonNull<Node<T>>, backwards: bool) -> Link<T> {
        #[cfg(test)]
        {
            self.reads = self.reads.saturating_add(1);
        }
        // SAFETY: The caller traverses only initialized links of a live,
        // exclusively borrowed chain. No reference to a node or T escapes.
        unsafe {
            if backwards {
                (*node.as_ptr()).prev
            } else {
                (*node.as_ptr()).next
            }
        }
    }

    unsafe fn connect<T>(&mut self, ends: &mut Ends<'_, T>, gap: Gap<T>) {
        if let Some(left) = gap.left {
            #[cfg(test)]
            {
                self.writes = self.writes.saturating_add(1);
            }
            // SAFETY: The caller owns both chains and selected the unique
            // successor field on the left boundary before starting the commit.
            unsafe { (*left.as_ptr()).next = gap.right };
        } else {
            *ends.head = gap.right;
        }
        if let Some(right) = gap.right {
            #[cfg(test)]
            {
                self.writes = self.writes.saturating_add(1);
            }
            // SAFETY: As above, now for the distinct predecessor field.
            unsafe { (*right.as_ptr()).prev = gap.left };
        } else {
            *ends.tail = gap.left;
        }
    }
}

impl<T> Ends<'_, T> {
    fn gap(&self, at: usize, links: &mut LinkAccess) -> Gap<T> {
        if at == 0 {
            return Gap {
                left: None,
                right: *self.head,
            };
        }
        if at == *self.len {
            return Gap {
                left: *self.tail,
                right: None,
            };
        }
        let backwards = at > *self.len - at;
        let (mut cursor, steps) = if backwards {
            (*self.tail, *self.len - at)
        } else {
            (*self.head, at)
        };
        let mut previous = None;
        for _ in 0..steps {
            let node = cursor.expect("validated interior gap");
            previous = cursor;
            // SAFETY: Bounds are checked against the length of this still
            // intact list. Both cursors stay within its exclusive borrow.
            cursor = unsafe { links.step(node, backwards) };
        }
        if backwards {
            Gap {
                left: cursor,
                right: previous,
            }
        } else {
            Gap {
                left: previous,
                right: cursor,
            }
        }
    }
}

impl<T, A, B> Transfer<'_, T, A, B> {
    fn commit(mut self, links: &mut LinkAccess) {
        // SAFETY: Both owners remain exclusively borrowed. C3 makes their live
        // nodes disjoint. The proof for their actual allocator fields and the
        // exact requests remain fixed, so the destination can ultimately release
        // the transferred nodes (C5). Reconnect the source, then join the two
        // destination boundaries. For a singleton first == last but the writes
        // are to distinct fields. No user code or fallible work after the cut.
        unsafe {
            links.connect(&mut self.src, self.close);
            links.connect(
                &mut self.dst,
                Gap {
                    left: self.insert.left,
                    right: Some(self.first),
                },
            );
            links.connect(
                &mut self.dst,
                Gap {
                    left: Some(self.last),
                    right: self.insert.right,
                },
            );
        }
        *self.src.len = self.checked.src_len;
        *self.dst.len = self.checked.dst_len;
    }
}

impl<T, A: DomainMember> LinkedList<T, A> {
    /// Moves every source node to the back in O(1), leaving the source reusable.
    ///
    /// Nonempty transfers require handles borrowed from one [`Domain`](allocx_core::Domain).
    /// Never allocates, clones or drops elements. On error both lists are unchanged.
    pub fn try_append<B: DomainMember>(
        &mut self,
        src: &mut LinkedList<T, B>,
    ) -> Result<(), TransferError> {
        self.try_splice(self.len, src)
    }

    /// Moves the entire source before position `at` (the length means append).
    ///
    /// Only gap location requires traversal, from the closer end. The operation
    /// has the same domain, failure and ownership semantics as [`Self::try_append`].
    pub fn try_splice<B: DomainMember>(
        &mut self,
        at: usize,
        src: &mut LinkedList<T, B>,
    ) -> Result<(), TransferError> {
        self.try_splice_range(at, src, 0..src.len)
    }

    /// Moves the source's half-open `range` to the destination gap `at`.
    ///
    /// Validates the destination, then the source. A valid empty range is a
    /// no-op even for different roots. Otherwise checks length overflow, exact
    /// node request and common domain before reading links. Failure preserves
    /// both chains. Each boundary is located from the nearer end; rewiring
    /// uses O(1) time and space without touching payloads or invoking allocators.
    pub fn try_splice_range<B: DomainMember>(
        &mut self,
        at: usize,
        src: &mut LinkedList<T, B>,
        range: Range<usize>,
    ) -> Result<(), TransferError> {
        self.splice_counted(at, src, range, &mut LinkAccess::default())
    }

    fn split(&mut self) -> (Header<'_, A>, Ends<'_, T>) {
        (
            Header {
                allocator: &self.allocator,
                request: self.request,
                len: self.len,
            },
            Ends {
                head: &mut self.head,
                tail: &mut self.tail,
                len: &mut self.len,
            },
        )
    }

    fn splice_counted<B: DomainMember>(
        &mut self,
        at: usize,
        src: &mut LinkedList<T, B>,
        range: Range<usize>,
        links: &mut LinkAccess,
    ) -> Result<(), TransferError> {
        let (dst_header, dst) = self.split();
        let (src_header, src) = src.split();
        let Some(checked) = dst_header.check(at, src_header, &range)? else {
            return Ok(());
        };
        let start = src.gap(range.start, links);
        let end = src.gap(range.end, links);
        let insert = dst.gap(at, links);
        Transfer {
            checked,
            src,
            dst,
            close: Gap {
                left: start.left,
                right: end.right,
            },
            insert,
            first: start.right.expect("validated nonempty source range"),
            last: end.left.expect("validated nonempty source range"),
        }
        .commit(links);
        Ok(())
    }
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

/// A partial LinkedList, the rejected element, and the iterator after that element.
pub type LinkedListTryFromIterError<T, A, I> = CollectError<LinkedList<T, A>, T, I>;

/// Consumes a LinkedList from either end. It keeps the original allocator
/// and drops the remaining elements when iteration ends early.
pub struct LinkedListIntoIter<T, A: Release> {
    inner: LinkedList<T, A>,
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

impl<T, A: Release> TryExtend<T> for LinkedList<T, A> {
    fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        LinkedList::try_extend(self, input)
    }
}

impl<T, A: Release> TryFromIterIn for LinkedList<T, A> {
    type Item = T;
    type Error<I: Iterator<Item = T>> = LinkedListTryFromIterError<T, A, I>;

    fn try_from_iter_in<I: IntoIterator<Item = T>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut partial = Self::new_in(allocator);
        let mut remaining = input.into_iter();
        if let Err(error) = partial.try_extend(&mut remaining) {
            return Err(CollectError::new(
                error.error(),
                partial,
                error.into_value(),
                remaining,
            ));
        }
        Ok(partial)
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release + Default> FromIterator<T> for LinkedList<T, A> {
    fn from_iter<I: IntoIterator<Item = T>>(input: I) -> Self {
        <Self as TryFromIterIn>::try_from_iter(input)
            .unwrap_or_else(|_| panic!("allocx: LinkedList::from_iter failed"))
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Extend<T> for LinkedList<T, A> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, input: I) {
        TryExtend::try_extend(self, &mut input.into_iter())
            .unwrap_or_else(|_| panic!("allocx: LinkedList::extend failed"));
    }
}

impl<T, A: Release> LinkedList<T, A> {
    /// Builds one item at a time, without reserving the iterator's size hint.
    /// Failure returns the committed prefix, rejected item and unconsumed tail.
    pub fn try_from_iter_in<I: IntoIterator<Item = T>>(
        input: I,
        allocator: A,
    ) -> Result<Self, LinkedListTryFromIterError<T, A, I::IntoIter>> {
        <Self as TryFromIterIn>::try_from_iter_in(input, allocator)
    }

    /// Appends each item at the back, stopping at the first failure.
    /// The prefix remains committed; `input` is just past the returned item.
    pub fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        for item in input {
            self.try_push_back(item)?;
        }
        Ok(())
    }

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

impl<'a, T, A: Release> IntoIterator for &'a LinkedList<T, A> {
    type Item = &'a T;
    type IntoIter = LinkedListIter<'a, T, A>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T, A: Release> IntoIterator for &'a mut LinkedList<T, A> {
    type Item = &'a mut T;
    type IntoIter = LinkedListIterMut<'a, T, A>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T, A: Release> IntoIterator for LinkedList<T, A> {
    type Item = T;
    type IntoIter = LinkedListIntoIter<T, A>;

    fn into_iter(self) -> Self::IntoIter {
        LinkedListIntoIter { inner: self }
    }
}

impl<T, A: Release> Iterator for LinkedListIntoIter<T, A> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.inner.pop_front()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.inner.len();
        (len, Some(len))
    }
}

impl<T, A: Release> DoubleEndedIterator for LinkedListIntoIter<T, A> {
    fn next_back(&mut self) -> Option<T> {
        self.inner.pop_back()
    }
}

impl<T, A: Release> ExactSizeIterator for LinkedListIntoIter<T, A> {}

impl<T, A: Release> FusedIterator for LinkedListIntoIter<T, A> {}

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

#[cfg(test)]
fn snapshot<A: Release>(list: &LinkedList<usize, A>) -> Vec<(NonNull<Node<usize>>, usize)> {
    let mut entries = Vec::new();
    let mut cursor = list.head;
    let mut previous = None;
    for _ in 0..list.len {
        let node = cursor.expect("chain shorter than length");
        // SAFETY: All nodes are kept live by the exclusive owning list's
        // shared borrow. Check both links including head.prev and tail.next.
        unsafe {
            assert_eq!((*node.as_ptr()).prev, previous);
            entries.push((node, (*node.as_ptr()).value));
            previous = cursor;
            cursor = (*node.as_ptr()).next;
        }
    }
    assert!(cursor.is_none(), "cycle or overlong chain");
    assert_eq!(previous, list.tail);
    entries
}

#[cfg(test)]
fn fixture() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 2048,
        max_alignment: 16,
        max_metadata_records: 16,
    })
    .expect("test region")
}

#[cfg(test)]
#[test]
fn every_small_pair_gap_and_range_preserves_exact_nodes_and_reciprocal_links() {
    let model = fixture();
    let root = Domain::new(&model);
    let limit = if cfg!(miri) { 2 } else { 6 };
    for n in 0..=limit {
        for m in 0..=limit {
            for at in 0..=n {
                for start in 0..=m {
                    for end in start..=m {
                        let mut dst = LinkedList::new_in(root.handle());
                        let mut src = LinkedList::new_in(root.handle());
                        for i in 0..n {
                            assert!(dst.try_push_back(i).is_ok());
                        }
                        for i in n..n + m {
                            assert!(src.try_push_back(i).is_ok());
                        }
                        let mut expected = snapshot(&dst);
                        let mut remaining = snapshot(&src);
                        expected.splice(at..at, remaining.drain(start..end));
                        dst.try_splice_range(at, &mut src, start..end)
                            .expect("valid transfer");
                        assert_eq!(snapshot(&dst), expected);
                        assert_eq!(snapshot(&src), remaining);
                    }
                }
            }
        }
    }
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

#[cfg(test)]
#[test]
fn rejected_transfers_never_read_or_write_a_link_or_touch_the_endpoint() {
    let trace = TracingAllocator::new(fixture(), 16).expect("trace");
    let root = Domain::new(&trace);
    let other = Domain::new(&trace);
    let mut dst = LinkedList::new_in(root.handle());
    let mut src = LinkedList::new_in(other.handle());
    let mut empty = LinkedList::new_in(root.handle());
    for i in 0..3 {
        assert!(dst.try_push_back(i).is_ok());
        assert!(src.try_push_back(i + 3).is_ok());
    }
    let before = (snapshot(&dst), snapshot(&src));
    let events = trace.try_snapshot().expect("events");
    let mut links = LinkAccess::default();
    for (at, error) in [
        (4, TransferError::DestinationOutOfBounds),
        (1, TransferError::InvalidSourceRange),
    ] {
        let reversed = Range { start: 2, end: 1 };
        assert_eq!(
            dst.splice_counted(at, &mut src, reversed, &mut links),
            Err(error)
        );
    }
    assert_eq!(
        dst.splice_counted(0, &mut src, 3..4, &mut links),
        Err(TransferError::InvalidSourceRange)
    );
    assert_eq!(
        dst.splice_counted(4, &mut src, 0..0, &mut links),
        Err(TransferError::DestinationOutOfBounds)
    );
    assert_eq!(
        dst.splice_counted(0, &mut src, 4..4, &mut links),
        Err(TransferError::InvalidSourceRange)
    );
    assert_eq!(
        dst.splice_counted(1, &mut src, 1..2, &mut links),
        Err(TransferError::DomainUnproven)
    );
    assert_eq!(
        empty.splice_counted(0, &mut src, 0..3, &mut links),
        Err(TransferError::DomainUnproven)
    );
    assert_eq!(dst.splice_counted(2, &mut src, 1..1, &mut links), Ok(()));

    // Only the pure header validator sees synthetic lengths and requests.
    let header = |len, request| Header {
        allocator: dst.allocator(),
        request,
        len,
    };
    let different = AllocRequest::try_new(
        Layout::from_size_align(src.request.layout().size(), 1).expect("byte alignment"),
    )
    .expect("nonempty");
    assert_ne!(src.request, different);
    assert!(matches!(
        header(usize::MAX, dst.request).check(0, header(1, different), &(0..1)),
        Err(TransferError::CapacityOverflow)
    ));
    assert!(matches!(
        header(dst.len, dst.request).check(0, header(src.len, different), &(0..1)),
        Err(TransferError::RequestMismatch)
    ));
    assert_eq!((links.reads, links.writes), (0, 0));
    assert_eq!((snapshot(&dst), snapshot(&src)), before);
    assert!(empty.is_empty());
    assert_eq!(trace.try_snapshot().expect("events"), events);
}

#[cfg(test)]
#[test]
fn whole_list_work_is_constant_and_only_interior_gap_traversal_scales() {
    let word = Layout::new::<usize>();
    let layout = Layout::new::<Node<usize>>();
    assert_eq!(layout.size(), 3 * word.size());
    assert_eq!(layout.align(), word.align());
    let lengths: &[usize] = if cfg!(miri) { &[1, 4] } else { &[1, 64, 4096] };
    for &len in lengths {
        let size = 2 * len * layout.size() + 64;
        let mut storage = vec![MaybeUninit::uninit(); size];
        let request =
            AllocRequest::try_new(Layout::array::<u8>(size).expect("layout")).expect("request");
        let arena = Arena::try_new_in(BufferSource::new(&mut storage), request, Bump)
            .unwrap_or_else(|_| panic!("arena"));
        let trace = TracingAllocator::new(&arena, 4 * len).expect("trace");
        let root = Domain::new(&trace);
        let mut src = LinkedList::new_in(root.handle());
        let mut dst = LinkedList::new_in(root.handle());
        for i in 0..len {
            assert!(src.try_push_back(i).is_ok());
            assert!(dst.try_push_back(i + len).is_ok());
        }
        let initial = trace.try_snapshot().expect("trace");
        let mut empty = LinkedList::new_in(root.handle());
        let mut into_empty = LinkAccess::default();
        empty
            .splice_counted(0, &mut src, 0..len, &mut into_empty)
            .expect("empty");
        assert_eq!((into_empty.reads, into_empty.writes), (0, 2));
        src.try_append(&mut empty).expect("restore");
        let mut append = LinkAccess::default();
        dst.splice_counted(len, &mut src, 0..len, &mut append)
            .expect("append");
        assert_eq!((append.reads, append.writes), (0, 3));
        src.try_splice_range(0, &mut dst, len..2 * len)
            .expect("restore");
        let mut middle = LinkAccess::default();
        dst.splice_counted(len / 2, &mut src, 0..len, &mut middle)
            .expect("middle");
        assert_eq!(middle.reads, len / 2);
        assert_eq!(middle.writes, if len == 1 { 3 } else { 4 });
        assert_eq!(initial, trace.try_snapshot().expect("trace"));
        assert!(!trace.is_overflowed());
        drop(dst);
        drop(src);
        assert_eq!(arena.live_blocks(), 0);
    }
}
