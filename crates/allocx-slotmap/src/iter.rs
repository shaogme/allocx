use core::{
    iter::{Enumerate, FusedIterator},
    marker::PhantomData,
    slice,
};

use crate::{MapKey, Slot, SlotKey};

/// Double-ended iterator over shared live entries.
/// Length counts entries, not remaining physical slots.
pub struct Iter<'a, T, K: MapKey = SlotKey> {
    slots: Enumerate<slice::Iter<'a, Slot<T>>>,
    remaining: usize,
    tag: PhantomData<fn(K) -> K>,
}

impl<'a, T, K: MapKey> Iter<'a, T, K> {
    pub(crate) fn new(slots: &'a [Slot<T>], remaining: usize) -> Self {
        Self {
            slots: slots.iter().enumerate(),
            remaining,
            tag: PhantomData,
        }
    }

    fn entry((index, slot): (usize, &'a Slot<T>)) -> Option<(SlotKey<K::Tag>, &'a T)> {
        match slot {
            Slot::Occupied { generation, value } => {
                Some((SlotKey::new(index as u32, *generation), value))
            }
            _ => None,
        }
    }
}

impl<'a, T, K: MapKey> Iterator for Iter<'a, T, K> {
    type Item = (K, &'a T);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = self.slots.find_map(Self::entry)?;
        self.remaining -= 1;
        Some((K::from_slot(entry.0), entry.1))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }

    fn count(self) -> usize {
        self.remaining
    }

    fn fold<B, F: FnMut(B, Self::Item) -> B>(self, init: B, f: F) -> B {
        if self.remaining == self.slots.len() {
            return self
                .slots
                .filter_map(Self::entry)
                .map(|(k, v)| (K::from_slot(k), v))
                .fold(init, f);
        }
        self.slots
            .filter_map(Self::entry)
            .take(self.remaining)
            .map(|(k, v)| (K::from_slot(k), v))
            .fold(init, f)
    }
}

impl<'a, T, K: MapKey> DoubleEndedIterator for Iter<'a, T, K> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = self.slots.by_ref().rev().find_map(Self::entry)?;
        self.remaining -= 1;
        Some((K::from_slot(entry.0), entry.1))
    }

    fn rfold<B, F: FnMut(B, Self::Item) -> B>(self, init: B, f: F) -> B {
        if self.remaining == self.slots.len() {
            return self
                .slots
                .filter_map(Self::entry)
                .map(|(k, v)| (K::from_slot(k), v))
                .rfold(init, f);
        }
        self.slots
            .rev()
            .filter_map(Self::entry)
            .take(self.remaining)
            .map(|(k, v)| (K::from_slot(k), v))
            .fold(init, f)
    }
}

impl<T, K: MapKey> ExactSizeIterator for Iter<'_, T, K> {}

impl<T, K: MapKey> FusedIterator for Iter<'_, T, K> {}

/// Double-ended iterator over disjoint mutable live entries.
/// Length counts entries, not remaining physical slots.
pub struct IterMut<'a, T, K: MapKey = SlotKey> {
    slots: Enumerate<slice::IterMut<'a, Slot<T>>>,
    remaining: usize,
    tag: PhantomData<fn(K) -> K>,
}

impl<'a, T, K: MapKey> IterMut<'a, T, K> {
    pub(crate) fn new(slots: &'a mut [Slot<T>], remaining: usize) -> Self {
        Self {
            slots: slots.iter_mut().enumerate(),
            remaining,
            tag: PhantomData,
        }
    }

    fn entry((index, slot): (usize, &'a mut Slot<T>)) -> Option<(SlotKey<K::Tag>, &'a mut T)> {
        match slot {
            Slot::Occupied { generation, value } => {
                Some((SlotKey::new(index as u32, *generation), value))
            }
            _ => None,
        }
    }
}

impl<'a, T, K: MapKey> Iterator for IterMut<'a, T, K> {
    type Item = (K, &'a mut T);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = self.slots.find_map(Self::entry)?;
        self.remaining -= 1;
        Some((K::from_slot(entry.0), entry.1))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }

    fn count(self) -> usize {
        self.remaining
    }

    fn fold<B, F: FnMut(B, Self::Item) -> B>(self, init: B, f: F) -> B {
        if self.remaining == self.slots.len() {
            return self
                .slots
                .filter_map(Self::entry)
                .map(|(k, v)| (K::from_slot(k), v))
                .fold(init, f);
        }
        self.slots
            .filter_map(Self::entry)
            .take(self.remaining)
            .map(|(k, v)| (K::from_slot(k), v))
            .fold(init, f)
    }
}

impl<'a, T, K: MapKey> DoubleEndedIterator for IterMut<'a, T, K> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = self.slots.by_ref().rev().find_map(Self::entry)?;
        self.remaining -= 1;
        Some((K::from_slot(entry.0), entry.1))
    }

    fn rfold<B, F: FnMut(B, Self::Item) -> B>(self, init: B, f: F) -> B {
        if self.remaining == self.slots.len() {
            return self
                .slots
                .filter_map(Self::entry)
                .map(|(k, v)| (K::from_slot(k), v))
                .rfold(init, f);
        }
        self.slots
            .rev()
            .filter_map(Self::entry)
            .take(self.remaining)
            .map(|(k, v)| (K::from_slot(k), v))
            .fold(init, f)
    }
}

impl<T, K: MapKey> ExactSizeIterator for IterMut<'_, T, K> {}

impl<T, K: MapKey> FusedIterator for IterMut<'_, T, K> {}

#[test]
fn exhausted_cursors_leave_unvisited_holes_unsampled() {
    use core::num::NonZeroU32;

    let mut slots = [
        Slot::Occupied {
            generation: NonZeroU32::MIN,
            value: (),
        },
        Slot::Retired,
        Slot::Retired,
        Slot::Retired,
        Slot::Retired,
    ];
    let mut iter = Iter::<_, SlotKey>::new(&slots, 1);
    assert!(iter.next().is_some());
    let unvisited = iter.slots.len();
    assert_eq!(unvisited, 4);
    assert!(iter.next_back().is_none());
    assert!(iter.next().is_none());
    assert_eq!(iter.slots.len(), unvisited);
    slots[0] = Slot::Retired;
    let mut iter = IterMut::<_, SlotKey>::new(&mut slots, 0);
    assert!(iter.next().is_none());
    assert!(iter.next_back().is_none());
    assert_eq!(iter.slots.len(), 5);
}
