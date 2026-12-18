#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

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
    AllocRequest, AllocatorAware, BlockGuard, CollectError, DomainMember, ExactBase, NewIn,
    PushError, Release, ReserveError, SameDomain, TryClone, TryCloneIn, TryExtend, TryFromIterIn,
    TryPushBack, TryPushFront, prove_same_domain,
};

#[cfg(test)]
use {
    allocx_arena::{Arena, Bump},
    allocx_buffer::BufferSource,
    allocx_core::{AllocError, Domain},
    allocx_testkit::{
        FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig, TracingAllocator,
    },
    std::{
        cell::Cell,
        mem::{ManuallyDrop, MaybeUninit},
        num::NonZeroUsize,
        panic::{AssertUnwindSafe, catch_unwind},
        vec,
        vec::Vec,
    },
};

struct Node<T> {
    prev: Option<NonNull<Node<T>>>,
    next: Option<ExactBase>,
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

impl<T> Node<T> {
    fn view(edge: &Option<ExactBase>) -> Link<T> {
        edge.as_ref().map(|owner| owner.pointer().cast())
    }
}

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
    head: &'a mut Option<ExactBase>,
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
    moved_links: usize,
    #[cfg(test)]
    writes: usize,
}

struct NodeReleaseGuard<'a, A: Release> {
    allocator: &'a A,
    edge: Option<ExactBase>,
    request: AllocRequest,
}

/// A doubly linked list whose nodes are individually allocated in one explicit domain.
pub struct LinkedList<T, A: Release> {
    allocator: A,
    request: AllocRequest,
    head: Option<ExactBase>,
    tail: Option<NonNull<Node<T>>>,
    len: usize,
}

/// An exclusive editing position between nodes of a [`LinkedList`].
///
/// The index counts nodes to the left. Neither end wraps. Moving, editing,
/// or splicing a whole source list requires only constant link work once
/// positioned. The cursor never owns nodes, so forgetting it is harmless.
///
/// Peeks borrow the cursor, not the entire lifetime of the list:
///
/// ```compile_fail,E0499
/// use allocx_core::Release;
/// use allocx_deque::LinkedList;
/// fn invalid<A: Release>(list: &mut LinkedList<u8, A>) {
///     let mut cursor = list.cursor_front_mut();
///     let value = cursor.peek_next_mut().expect("a node");
///     cursor.move_next();
///     *value = 1;
/// }
/// ```
pub struct CursorMut<'a, T, A: Release> {
    list: &'a mut LinkedList<T, A>,
    gap: Gap<T>,
    index: usize,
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
                Node::view(&(*node.as_ptr()).next)
            }
        }
    }

    unsafe fn rotate<T, A, B>(&mut self, transfer: &mut Transfer<'_, T, A, B>) {
        #[cfg(test)]
        {
            // Count ownership moves separately from traversal reads. Each
            // participating successor field is moved out and written once.
            let count = 1
                + usize::from(transfer.close.left.is_some())
                + usize::from(transfer.insert.left.is_some());
            self.moved_links = self.moved_links.saturating_add(count);
            self.writes = self.writes.saturating_add(count);
        }
        // SAFETY: The two predecessor slots belong to disjoint lists. The
        // last transferred node is distinct from either predecessor, even
        // for a singleton. No callback or failure can observe a half-move.
        unsafe {
            let src = transfer.src.slot(transfer.close.left);
            let dst = transfer.dst.slot(transfer.insert.left);
            let end = &raw mut (*transfer.last.as_ptr()).next;
            let first = src.replace(end.read());
            let suffix = dst.replace(first);
            end.write(suffix);
        }
    }

    unsafe fn reconnect_back<T>(&mut self, ends: &mut Ends<'_, T>, left: Link<T>, right: Link<T>) {
        if let Some(right) = right {
            #[cfg(test)]
            {
                self.writes = self.writes.saturating_add(1);
            }
            // SAFETY: The live right neighbor belongs to this exclusive chain.
            unsafe { (*right.as_ptr()).prev = left };
        } else {
            *ends.tail = left;
        }
    }
}

impl<T> Ends<'_, T> {
    // The caller holds the chain exclusively and selects a live predecessor,
    // or None for the owning head. Views never become release credentials.
    unsafe fn slot(&mut self, left: Link<T>) -> *mut Option<ExactBase> {
        if let Some(left) = left {
            // SAFETY: Only the successor field of this live node is projected.
            unsafe { &raw mut (*left.as_ptr()).next }
        } else {
            self.head
        }
    }

    fn gap(&self, at: usize, links: &mut LinkAccess) -> Gap<T> {
        if at == 0 {
            return Gap {
                left: None,
                right: Node::view(self.head),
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
            (Node::view(self.head), at)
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
            links.rotate(&mut self);
            links.reconnect_back(&mut self.src, self.close.left, self.close.right);
            links.reconnect_back(&mut self.dst, self.insert.left, Some(self.first));
            links.reconnect_back(&mut self.dst, Some(self.last), self.insert.right);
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
    fn new(allocator: &'a A, edge: ExactBase, request: AllocRequest) -> Self {
        Self {
            allocator,
            edge: Some(edge),
            request,
        }
    }
}

impl<A: Release> Drop for NodeReleaseGuard<'_, A> {
    fn drop(&mut self) {
        if let Some(edge) = self.edge.take() {
            // SAFETY: Only a detached forward edge enters the guard. The list
            // stores the fixed Node<T> request; splices verify it and the domain.
            // The payload has moved or its destructor is unwinding.
            unsafe { self.allocator.release(edge.into_live(self.request)) };
        }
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

    /// Positions a cursor before the first element in constant time.
    pub fn cursor_front_mut(&mut self) -> CursorMut<'_, T, A> {
        CursorMut::at(self, 0)
    }

    /// Positions a cursor after the last element in constant time.
    pub fn cursor_back_mut(&mut self) -> CursorMut<'_, T, A> {
        let len = self.len;
        CursorMut::at(self, len)
    }

    /// Positions a cursor before element `at`, or at the end if `at == len`.
    ///
    /// Returns `None` for `at > len`; otherwise walks from the nearer end.
    pub fn cursor_at_mut(&mut self, at: usize) -> Option<CursorMut<'_, T, A>> {
        if at > self.len {
            return None;
        }
        Some(CursorMut::at(self, at))
    }

    /// Allocates and links a new node at the front, returning the value on failure.
    pub fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>> {
        self.cursor_front_mut().try_insert(value)
    }

    /// Allocates and links a new node at the back, returning the value on failure.
    pub fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>> {
        self.cursor_back_mut().try_insert(value)
    }

    /// Removes and returns the front value, if present.
    pub fn pop_front(&mut self) -> Option<T> {
        self.cursor_front_mut().remove_next()
    }

    /// Removes and returns the back value, if present.
    pub fn pop_back(&mut self) -> Option<T> {
        self.cursor_back_mut().remove_prev()
    }

    /// Returns a shared reference to the front value.
    pub fn front(&self) -> Option<&T> {
        let node = Node::view(&self.head)?;
        // SAFETY: A shared borrow keeps every linked node alive and prevents structural mutation.
        Some(unsafe { &(*node.as_ptr()).value })
    }

    /// Returns an exclusive reference to the front value.
    pub fn front_mut(&mut self) -> Option<&mut T> {
        let node = Node::view(&self.head)?;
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
            front: Node::view(&self.head),
            back: self.tail,
            remaining: self.len,
            marker: PhantomData,
        }
    }

    /// Returns a double-ended iterator over exclusive references to the values.
    pub fn iter_mut(&mut self) -> LinkedListIterMut<'_, T, A> {
        LinkedListIterMut {
            front: Node::view(&self.head),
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
        while let Some(node) = self.cursor_back_mut().detach_prev() {
            self.drop_detached_node(node);
        }
    }

    fn drop_detached_node(&self, edge: ExactBase) {
        let node = edge.pointer().cast::<Node<T>>();
        let guard = NodeReleaseGuard::new(&self.allocator, edge, self.request);
        // SAFETY: The guard releases this detached allocation even if user Drop unwinds. No list
        // link owns the node now, and this is its sole initialized payload (C3, C5–C7, C11).
        unsafe { drop_in_place(&raw mut (*node.as_ptr()).value) };
        drop(guard);
    }
}

impl<'a, T, A: Release> CursorMut<'a, T, A> {
    fn at(list: &'a mut LinkedList<T, A>, index: usize) -> Self {
        let (_, ends) = list.split();
        let gap = ends.gap(index, &mut LinkAccess::default());
        Self { list, gap, index }
    }

    /// Returns the number of elements before the gap.
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Steps over the element to the right, returning false at the end.
    pub fn move_next(&mut self) -> bool {
        let Some(node) = self.gap.right else {
            return false;
        };
        self.gap.left = Some(node);
        // SAFETY: The exclusive list borrow keeps the right neighbor and its
        // initialized links live. No peek borrow can survive this step (C3, C7).
        self.gap.right = unsafe { Node::view(&(*node.as_ptr()).next) };
        self.index += 1;
        true
    }

    /// Steps over the element to the left, returning false at the beginning.
    pub fn move_prev(&mut self) -> bool {
        let Some(node) = self.gap.left else {
            return false;
        };
        self.gap.right = Some(node);
        // SAFETY: The exclusively borrowed left node is still live and linked.
        self.gap.left = unsafe { (*node.as_ptr()).prev };
        self.index -= 1;
        true
    }

    /// Borrows the element after the gap without moving.
    pub fn peek_next(&self) -> Option<&T> {
        let node = self.gap.right?;
        // SAFETY: A cursor reborrow keeps the initialized right neighbor linked.
        Some(unsafe { &(*node.as_ptr()).value })
    }

    /// Borrows the element before the gap without moving.
    pub fn peek_prev(&self) -> Option<&T> {
        let node = self.gap.left?;
        // SAFETY: A cursor reborrow keeps the initialized left neighbor linked.
        Some(unsafe { &(*node.as_ptr()).value })
    }

    /// Mutably borrows the element after the gap without moving.
    pub fn peek_next_mut(&mut self) -> Option<&mut T> {
        let node = self.gap.right?;
        // SAFETY: This reborrow excludes any other access to the cursor or
        // its list while the initialized payload is borrowed (C2, C3, C7).
        Some(unsafe { &mut (*node.as_ptr()).value })
    }

    /// Mutably borrows the element before the gap without moving.
    pub fn peek_prev_mut(&mut self) -> Option<&mut T> {
        let node = self.gap.left?;
        // SAFETY: The exclusive reborrow covers this live payload and prevents
        // movement, unlinking, or another borrow until the reference expires.
        Some(unsafe { &mut (*node.as_ptr()).value })
    }

    /// Inserts a node and leaves the cursor to its right. On failure the value
    /// is returned with the error and the list and position are unchanged.
    pub fn try_insert(&mut self, value: T) -> Result<(), PushError<T>> {
        let Some(new_len) = self.list.len.checked_add(1) else {
            return Err(PushError::new(ReserveError::CapacityOverflow, value));
        };
        let new_index = self.index + 1; // index <= old len
        let allocation = match BlockGuard::try_new(&self.list.allocator, self.list.request) {
            Ok(allocation) => allocation,
            Err(error) => return Err(PushError::new(ReserveError::Alloc(error), value)),
        };
        let (_, block) = allocation.into_raw_parts();
        let (edge, witness) = block
            .try_into_exact()
            .expect("exact node allocation")
            .into_parts();
        debug_assert_eq!(witness, self.list.request);
        let node = edge.pointer().cast::<Node<T>>();
        let prev = self.gap.left;
        let next = self.gap.right;
        let (_, mut ends) = self.list.split();
        // SAFETY: The cursor has exclusive access to a live predecessor or
        // the list head. Move the old successor edge into the new disjoint
        // Node<T> before publishing its token, without calls that may unwind.
        unsafe {
            let slot = ends.slot(prev);
            node.as_ptr().write(Node {
                prev,
                next: slot.read(),
                value,
            });
            slot.write(Some(edge));
        }
        if let Some(right) = next {
            // SAFETY: The distinct right boundary is also exclusively borrowed.
            unsafe { (*right.as_ptr()).prev = Some(node) };
        } else {
            self.list.tail = Some(node);
        }
        self.list.len = new_len;
        self.gap.left = Some(node);
        self.index = new_index;
        Ok(())
    }

    /// Removes the element after the gap. The index stays unchanged.
    pub fn remove_next(&mut self) -> Option<T> {
        let node = self.gap.right?;
        // SAFETY: The gap follows live reciprocal links of an exclusively
        // borrowed list. The removed payload has no outstanding peek borrow.
        self.gap.right = unsafe { Node::view(&(*node.as_ptr()).next) };
        let edge = self.close_gap(node);
        Some(self.take_detached(edge))
    }

    /// Removes the element before the gap and decrements the index on success.
    pub fn remove_prev(&mut self) -> Option<T> {
        let node = self.detach_prev()?;
        Some(self.take_detached(node))
    }

    fn detach_prev(&mut self) -> Option<ExactBase> {
        let node = self.gap.left?;
        // SAFETY: The left node is still initialized and exclusively owned.
        self.gap.left = unsafe { (*node.as_ptr()).prev };
        self.index -= 1;
        Some(self.close_gap(node))
    }

    fn close_gap(&mut self, node: NonNull<Node<T>>) -> ExactBase {
        let (_, mut ends) = self.list.split();
        *ends.len -= 1;
        // SAFETY: The gap spans exactly one removed node; these are its
        // distinct, exclusively owned neighbors, or the matching list ends.
        unsafe {
            let slot = ends.slot(self.gap.left);
            let edge = slot.replace((*node.as_ptr()).next.take());
            LinkAccess::default().reconnect_back(&mut ends, self.gap.left, self.gap.right);
            edge.expect("removed node has one owning predecessor")
        }
    }

    fn take_detached(&self, edge: ExactBase) -> T {
        let node = edge.pointer().cast::<Node<T>>();
        let guard = NodeReleaseGuard::new(&self.list.allocator, edge, self.list.request);
        // SAFETY: The detached node's payload is initialized and no longer
        // reachable. Move it out exactly once before guard releases its
        // allocation using the original domain and request (C3, C5–C7).
        let value = unsafe { read(&raw const (*node.as_ptr()).value) };
        drop(guard);
        value
    }
}

impl<T, A: DomainMember> CursorMut<'_, T, A> {
    /// Transfers all nodes from `src` into this gap and moves the cursor
    /// past them. An empty source always succeeds. Otherwise both handles
    /// must share one allocation domain, as in [`LinkedList::try_append`].
    /// No traversal, allocation, value movement or destruction occurs.
    /// An error leaves both lists and the cursor unchanged.
    ///
    /// ```compile_fail,E0499
    /// use allocx_core::DomainMember;
    /// use allocx_deque::LinkedList;
    /// fn invalid<A: DomainMember>(list: &mut LinkedList<u8, A>) {
    ///     let mut cursor = list.cursor_back_mut();
    ///     cursor.try_splice(list).expect("cannot splice a list into itself");
    /// }
    /// ```
    pub fn try_splice<B: DomainMember>(
        &mut self,
        src: &mut LinkedList<T, B>,
    ) -> Result<(), TransferError> {
        self.splice_counted(src, &mut LinkAccess::default())
    }

    fn splice_counted<B: DomainMember>(
        &mut self,
        src: &mut LinkedList<T, B>,
        links: &mut LinkAccess,
    ) -> Result<(), TransferError> {
        let count = src.len;
        let (dst_header, dst) = self.list.split();
        let (src_header, src) = src.split();
        let Some(checked) = dst_header.check(self.index, src_header, &(0..count))? else {
            return Ok(());
        };
        let new_index = self.index + count; // <= checked.dst_len
        let first = Node::view(src.head).expect("checked nonempty source");
        let last = src.tail.expect("checked nonempty source");
        Transfer {
            checked,
            src,
            dst,
            close: Gap {
                left: None,
                right: None,
            },
            insert: Gap {
                left: self.gap.left,
                right: self.gap.right,
            },
            first,
            last,
        }
        .commit(links);
        self.gap.left = Some(last);
        self.index = new_index;
        Ok(())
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
    let mut cursor = Node::view(&list.head);
    let mut previous = None;
    for _ in 0..list.len {
        let node = cursor.expect("chain shorter than length");
        // SAFETY: All nodes are kept live by the exclusive owning list's
        // shared borrow. Check both links including head.prev and tail.next.
        unsafe {
            assert_eq!((*node.as_ptr()).prev, previous);
            entries.push((node, (*node.as_ptr()).value));
            previous = cursor;
            cursor = Node::view(&(*node.as_ptr()).next);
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
    assert_eq!(links.moved_links, 0);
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
        assert_eq!(into_empty.moved_links, 1);
        src.try_append(&mut empty).expect("restore");
        let mut append = LinkAccess::default();
        dst.splice_counted(len, &mut src, 0..len, &mut append)
            .expect("append");
        assert_eq!((append.reads, append.writes), (0, 3));
        assert_eq!(append.moved_links, 2);
        src.try_splice_range(0, &mut dst, len..2 * len)
            .expect("restore");
        let mut cached = LinkAccess::default();
        let at = len / 2;
        let mut cursor = dst.cursor_at_mut(at).expect("valid gap");
        cursor
            .splice_counted(&mut src, &mut cached)
            .expect("cached gap");
        assert_eq!(cursor.index(), at + len);
        assert_eq!(cached.reads, 0);
        assert_eq!(cached.writes, if len == 1 { 3 } else { 4 });
        src.try_splice_range(0, &mut dst, at..at + len)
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

#[cfg(test)]
#[test]
fn seeded_gap_edits_preserve_neighbors_addresses_and_reciprocal_links() {
    let model = fixture();
    let root = Domain::new(&model);
    let mut list = LinkedList::new_in(root.handle());
    assert!(list.cursor_at_mut(1).is_none());
    let mut cursor = list.cursor_front_mut();
    assert!(!cursor.move_prev());
    assert!(!cursor.move_next());
    assert_eq!(cursor.remove_next(), None);
    assert_eq!(cursor.remove_prev(), None);
    let mut expected = Vec::new();
    let mut at = 0_usize;
    let mut seed = 0x2345_9876_a321_bcef_u64;
    let mut sample = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize
    };
    for id in 0..if cfg!(miri) { 96 } else { 4096 } {
        match sample() % 9 {
            0 => {
                assert_eq!(cursor.move_prev(), at > 0);
                at = at.saturating_sub(1);
            }
            1 => {
                assert_eq!(cursor.move_next(), at < expected.len());
                if at < expected.len() {
                    at += 1;
                }
            }
            2 if expected.len() < 16 => {
                cursor.try_insert(id).expect("insert");
                expected.insert(at, (cursor.gap.left.expect("just inserted"), id));
                at += 1;
            }
            3 => {
                let value = (at < expected.len()).then(|| expected.remove(at).1);
                assert_eq!(cursor.remove_next(), value);
            }
            4 => {
                let value = at.checked_sub(1).map(|i| expected.remove(i).1);
                assert_eq!(cursor.remove_prev(), value);
                at = at.saturating_sub(1);
            }
            5 => {
                if let Some(value) = cursor.peek_next_mut() {
                    *value = id;
                    expected[at].1 = id;
                }
            }
            6 => {
                if let Some(value) = cursor.peek_prev_mut() {
                    *value = id;
                    expected[at - 1].1 = id;
                }
            }
            7 if expected.len() <= 14 => {
                let handle = root.handle();
                let mut src = LinkedList::new_in(&handle);
                let count = sample() % 3;
                for n in 0..count {
                    src.try_push_back(id + n).expect("source");
                }
                expected.splice(at..at, snapshot(&src));
                cursor.try_splice(&mut src).expect("same root");
                assert!(src.is_empty());
                at += count;
            }
            _ => {
                // Suppress destruction, as with mem::forget. No fixup or
                // pending ownership may depend on the old cursor's lifetime.
                let _ = ManuallyDrop::new(cursor);
                at = sample() % (expected.len() + 1);
                cursor = list.cursor_at_mut(at).expect("valid gap");
            }
        }
        assert_eq!(cursor.index(), at);
        assert_eq!(cursor.peek_next(), expected.get(at).map(|e| &e.1));
        assert_eq!(cursor.peek_prev(), expected[..at].last().map(|e| &e.1));
        assert_eq!(snapshot(cursor.list), expected);
        assert!(
            cursor
                .list
                .iter()
                .rev()
                .copied()
                .eq(expected.iter().rev().map(|e| e.1))
        );
    }
    let _ = ManuallyDrop::new(cursor);
    assert!(list.cursor_at_mut(usize::MAX).is_none());
    assert_eq!(list.cursor_back_mut().index(), expected.len());
    drop(list);
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

#[cfg(test)]
#[test]
fn failed_and_empty_transfers_do_not_disturb_a_cached_gap_or_touch_links() {
    let trace = TracingAllocator::new(fixture(), 16).expect("trace");
    let root = Domain::new(&trace);
    let other = Domain::new(&trace);
    let mut dst = LinkedList::new_in(root.handle());
    dst.try_push_back(1).expect("left");
    dst.try_push_back(3).expect("right");
    let mut src = LinkedList::new_in(other.handle());
    let mut links = LinkAccess::default();
    let original = snapshot(&dst);
    let mut cursor = dst.cursor_at_mut(1).expect("middle");
    cursor.splice_counted(&mut src, &mut links).expect("empty");
    src.try_push_back(2).expect("source");
    let source = snapshot(&src);
    let before = trace.try_snapshot().expect("trace");
    assert_eq!(
        cursor.splice_counted(&mut src, &mut links),
        Err(TransferError::DomainUnproven)
    );
    assert_eq!(cursor.index(), 1);
    assert_eq!(cursor.peek_prev(), Some(&1));
    assert_eq!(cursor.peek_next(), Some(&3));
    assert_eq!(snapshot(cursor.list), original);
    assert_eq!(snapshot(&src), source);
    assert_eq!((links.reads, links.writes), (0, 0));
    assert_eq!(links.moved_links, 0);
    assert_eq!(trace.try_snapshot().expect("trace"), before);
    let mut same = LinkedList::new_in(root.handle());
    same.try_push_back(2).expect("same domain");
    cursor.try_splice(&mut same).expect("singleton transfer");
    drop(same);
    assert_eq!(cursor.index(), 2);
    assert_eq!(cursor.remove_prev(), Some(2));
    assert_eq!(cursor.index(), 1);
    assert_eq!(snapshot(cursor.list), original);
}

#[cfg(test)]
#[derive(Debug)]
struct Owned<'a> {
    id: usize,
    dropped: &'a Cell<usize>,
}

#[cfg(test)]
impl Drop for Owned<'_> {
    fn drop(&mut self) {
        self.dropped.set(self.dropped.get() + 1);
        assert_ne!(self.id, 2, "selected destructor");
    }
}

#[cfg(test)]
#[test]
fn nonmember_edits_return_rejected_values_and_detach_before_drop() {
    let model = fixture();
    let allocator = FaultInjectingAllocator::new(&model, NonZeroUsize::new(2));
    let dropped = Cell::new(0);
    let mut list = LinkedList::new_in(&allocator);
    let mut cursor = list.cursor_back_mut();
    let value = |id| Owned {
        id,
        dropped: &dropped,
    };
    cursor.try_insert(value(1)).expect("first");
    let error = cursor.try_insert(value(2)).expect_err("injected");
    assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
    assert_eq!(cursor.index(), 1);
    assert_eq!(cursor.peek_prev().map(|v| v.id), Some(1));
    assert!(cursor.peek_next().is_none());
    let failed = error.into_value();
    assert_eq!(failed.id, 2);
    cursor.try_insert(failed).expect("retry");
    assert!(cursor.move_prev());
    let removed = cursor.remove_next().expect("detach");
    assert_eq!(dropped.get(), 0);
    assert_eq!(model.inspect_stats().live_blocks(), Some(1));
    assert!(catch_unwind(AssertUnwindSafe(|| drop(removed))).is_err());
    assert_eq!(cursor.index(), 1);
    assert_eq!(cursor.remove_prev().map(|v| v.id), Some(1));
    assert_eq!(cursor.index(), 0);
    assert_eq!(dropped.get(), 2);
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
    assert!(list.is_empty());
}

#[cfg(feature = "serde")]
impl<T: Serialize, A: Release> Serialize for LinkedList<T, A> {
    fn serialize<Out: Serializer>(&self, serializer: Out) -> Result<Out::Ok, Out::Error> {
        serializer.collect_seq(self.iter())
    }
}
