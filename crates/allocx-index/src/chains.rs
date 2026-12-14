//! Compact, slice-backed queue links for variable-capacity directories.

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
