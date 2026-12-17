//! Queue links for fixed and variable-capacity directories.

const NONE: u32 = u32::MAX;

/// The columns of one queue set, kept exclusively paired with its heads.
/// As for [crate::Columns], altering links or reusing columns with another
/// control is a logic error, never authority to access the indexed objects.
pub struct Links<'a> {
    /// Next slot, or u32::MAX.
    pub next: &'a mut [u32],
    /// Previous slot, or u32::MAX.
    pub prev: &'a mut [u32],
    /// Queue number, or the number of queues if detached.
    pub class: &'a mut [u8],
}

/// Disjoint LIFO queues with constant-time removal. Only the heads live
/// in this object; the caller supplies the parallel per-slot columns.
pub struct Heads<const K: usize> {
    head: [u32; K],
}

impl<const K: usize> Heads<K> {
    /// Initializes equally sized columns. Rejects unrepresentable dimensions
    /// without touching the columns.
    pub fn initialize(links: &mut Links<'_>) -> Option<Self> {
        let n = links.class.len();
        if n != links.next.len()
            || n != links.prev.len()
            || n > NONE as usize
            || K > u8::MAX as usize
        {
            return None;
        }
        links.next.fill(NONE);
        links.prev.fill(NONE);
        links.class.fill(K as u8);
        Some(Self { head: [NONE; K] })
    }

    /// Most recently attached slot of one queue.
    #[inline]
    pub fn front(&self, class: usize) -> Option<usize> {
        let slot = *self.head.get(class)?;
        (slot != NONE).then_some(slot as usize)
    }

    /// Whether the slot is currently linked.
    #[inline]
    pub fn contains(&self, links: &Links<'_>, slot: usize) -> bool {
        links.class.get(slot).is_some_and(|&k| (k as usize) < K)
    }

    /// Removes a slot, preserving queue order. An absent slot is a no-op.
    #[inline]
    pub fn detach(&mut self, links: &mut Links<'_>, slot: usize) {
        if !self.contains(links, slot) {
            return;
        }
        let prev = links.prev[slot];
        let next = links.next[slot];
        if prev == NONE {
            self.head[links.class[slot] as usize] = next;
        } else {
            links.next[prev as usize] = next;
        }
        if next != NONE {
            links.prev[next as usize] = prev;
        }
        links.class[slot] = K as u8;
    }

    /// Moves a slot to the front; ignores invalid slots and classes.
    #[inline(always)]
    pub fn push(&mut self, links: &mut Links<'_>, class: usize, slot: usize) {
        if slot >= links.class.len() || class >= K {
            return;
        }
        let old = links.class[slot] as usize;
        if old < K && links.prev[slot] == NONE && self.head[class] == NONE {
            // Moving the source head to an empty destination leaves its
            // predecessor unchanged. A singleton has no neighbors to repair.
            let next = links.next[slot];
            self.head[old] = next;
            if next != NONE {
                links.prev[next as usize] = NONE;
                links.next[slot] = NONE;
            }
            self.head[class] = slot as u32;
            links.class[slot] = class as u8;
            return;
        }
        self.detach(links, slot);
        let next = self.head[class];
        if next != NONE {
            links.prev[next as usize] = slot as u32;
        }
        links.next[slot] = next;
        links.prev[slot] = NONE;
        links.class[slot] = class as u8;
        self.head[class] = slot as u32;
    }
}

/// K disjoint doubly linked queues over N stable slot numbers. No links point
/// into the possibly movable engine or into a client's data.
pub struct Queues<const N: usize, const K: usize> {
    head: [usize; K],
    next: [usize; N],
    prev: [usize; N],
    class: [usize; N],
}

impl<const N: usize, const K: usize> Queues<N, K> {
    /// Builds empty queues with all slots detached.
    pub const fn empty() -> Self {
        Self {
            head: [N; K],
            next: [N; N],
            prev: [N; N],
            class: [K; N],
        }
    }

    /// Returns the most recently attached slot in one queue.
    pub fn front(&self, class: usize) -> Option<usize> {
        self.head.get(class).copied().filter(|&slot| slot < N)
    }

    /// Tests whether this slot is linked.
    pub fn contains(&self, slot: usize) -> bool {
        self.class.get(slot).is_some_and(|&k| k < K)
    }

    /// Detaches a slot, leaving all other links in order.
    pub fn detach(&mut self, slot: usize) {
        if !self.contains(slot) {
            return;
        }
        let prev = self.prev[slot];
        let next = self.next[slot];
        if prev == N {
            self.head[self.class[slot]] = next;
        } else {
            self.next[prev] = next;
        }
        if next != N {
            self.prev[next] = prev;
        }
        self.class[slot] = K;
    }

    /// Moves a slot to the front, ignoring out-of-range indices.
    pub fn push(&mut self, class: usize, slot: usize) {
        if slot >= N || class >= K {
            return;
        }
        self.detach(slot);
        let old = self.head[class];
        if old != N {
            self.prev[old] = slot;
        }
        self.next[slot] = old;
        self.prev[slot] = N;
        self.class[slot] = class;
        self.head[class] = slot;
    }
}

#[test]
fn fixed_and_borrowed_links_preserve_order_and_capacity() {
    let mut fixed = Queues::<3, 2>::empty();
    let mut links = Links {
        next: &mut [0; 3],
        prev: &mut [0; 3],
        class: &mut [0; 3],
    };
    let mut borrowed = Heads::<2>::initialize(&mut links).expect("valid columns");
    for (queue, slot) in [(0, 0), (0, 1), (0, 2), (1, 1), (1, 0), (3, 0), (1, 3)] {
        fixed.push(queue, slot);
        borrowed.push(&mut links, queue, slot);
    }
    assert_eq!(fixed.front(0), Some(2));
    assert_eq!(fixed.front(1), Some(0));
    for slot in [3, 2, 0, 1, 1] {
        fixed.detach(slot);
        borrowed.detach(&mut links, slot);
        assert_eq!(fixed.front(0), borrowed.front(0));
        assert_eq!(fixed.front(1), borrowed.front(1));
        assert!(!fixed.contains(slot));
        assert!(!borrowed.contains(&links, slot));
    }
    assert_eq!(fixed.front(1), None);
    assert_eq!(Queues::<0, 0>::empty().front(0), None);
}
