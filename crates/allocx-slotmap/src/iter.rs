use core::{
    iter::{Enumerate, FusedIterator},
    marker::PhantomData,
    slice,
};

use crate::{MapKey, Slot, SlotKey};

// Scanning all physical slots is cheaper than checking a live counter after each
// item. A live sentinel at the far end proves that this scan cannot pass the
// last live item. Probe only a bounded number of slots, without encoding a key
// or invoking the user's closure out of order. Single-item cursors never peek.
fn fold_live<I, B, K: MapKey, V>(
    mut slots: I,
    remaining: usize,
    init: B,
    mut f: impl FnMut(B, (K, V)) -> B,
    entry: impl Fn(I::Item) -> Option<(SlotKey<K::Tag>, V)> + Copy,
) -> B
where
    I: ExactSizeIterator + DoubleEndedIterator,
{
    if remaining == 0 {
        return init;
    }
    let decode = |(key, value)| (K::from_slot(key), value);
    if remaining == slots.len() {
        return slots.filter_map(entry).map(decode).fold(init, f);
    }
    if remaining > 1 {
        // Lower density makes a short empty suffix more likely. Never spend
        // the larger look-ahead on cursors with just a handful of live items.
        let lookahead = if remaining >= 16 && remaining < slots.len() / 32 {
            128
        } else {
            8
        };
        for _ in 0..lookahead {
            let Some(position) = slots.next_back() else {
                break;
            };
            if let Some(last) = entry(position) {
                let acc = slots.filter_map(entry).map(decode).fold(init, &mut f);
                return f(acc, decode(last));
            }
        }
    }
    slots
        .filter_map(entry)
        .take(remaining)
        .map(decode)
        .fold(init, f)
}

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
        fold_live(self.slots, self.remaining, init, f, Self::entry)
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
        fold_live(self.slots.rev(), self.remaining, init, f, Self::entry)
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
        fold_live(self.slots, self.remaining, init, f, Self::entry)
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
        fold_live(self.slots.rev(), self.remaining, init, f, Self::entry)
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
