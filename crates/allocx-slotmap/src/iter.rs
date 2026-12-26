use core::{
    iter::{Enumerate, FusedIterator},
    marker::PhantomData,
    slice,
};

use crate::{DefaultTag, Slot, SlotKey};

/// Double-ended iterator over shared live entries.
/// Length counts entries, not remaining physical slots.
pub struct Iter<'a, T, Tag = DefaultTag> {
    slots: Enumerate<slice::Iter<'a, Slot<T>>>,
    remaining: usize,
    tag: PhantomData<fn(Tag) -> Tag>,
}

impl<'a, T, Tag> Iter<'a, T, Tag> {
    pub(crate) fn new(slots: &'a [Slot<T>], remaining: usize) -> Self {
        Self {
            slots: slots.iter().enumerate(),
            remaining,
            tag: PhantomData,
        }
    }

    fn entry((index, slot): (usize, &'a Slot<T>)) -> Option<(SlotKey<Tag>, &'a T)> {
        match slot {
            Slot::Occupied { generation, value } => {
                Some((SlotKey::new(index as u32, *generation), value))
            }
            _ => None,
        }
    }
}

impl<'a, T, Tag> Iterator for Iter<'a, T, Tag> {
    type Item = (SlotKey<Tag>, &'a T);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = self.slots.find_map(Self::entry)?;
        self.remaining -= 1;
        Some(entry)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }

    fn count(self) -> usize {
        self.remaining
    }

    fn fold<B, F: FnMut(B, Self::Item) -> B>(self, init: B, f: F) -> B {
        if self.remaining == self.slots.len() {
            return self.slots.filter_map(Self::entry).fold(init, f);
        }
        self.slots
            .filter_map(Self::entry)
            .take(self.remaining)
            .fold(init, f)
    }
}

impl<'a, T, Tag> DoubleEndedIterator for Iter<'a, T, Tag> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = self.slots.by_ref().rev().find_map(Self::entry)?;
        self.remaining -= 1;
        Some(entry)
    }

    fn rfold<B, F: FnMut(B, Self::Item) -> B>(self, init: B, f: F) -> B {
        if self.remaining == self.slots.len() {
            return self.slots.filter_map(Self::entry).rfold(init, f);
        }
        self.slots
            .rev()
            .filter_map(Self::entry)
            .take(self.remaining)
            .fold(init, f)
    }
}

impl<T, Tag> ExactSizeIterator for Iter<'_, T, Tag> {}

impl<T, Tag> FusedIterator for Iter<'_, T, Tag> {}

/// Double-ended iterator over disjoint mutable live entries.
/// Length counts entries, not remaining physical slots.
pub struct IterMut<'a, T, Tag = DefaultTag> {
    slots: Enumerate<slice::IterMut<'a, Slot<T>>>,
    remaining: usize,
    tag: PhantomData<fn(Tag) -> Tag>,
}

impl<'a, T, Tag> IterMut<'a, T, Tag> {
    pub(crate) fn new(slots: &'a mut [Slot<T>], remaining: usize) -> Self {
        Self {
            slots: slots.iter_mut().enumerate(),
            remaining,
            tag: PhantomData,
        }
    }

    fn entry((index, slot): (usize, &'a mut Slot<T>)) -> Option<(SlotKey<Tag>, &'a mut T)> {
        match slot {
            Slot::Occupied { generation, value } => {
                Some((SlotKey::new(index as u32, *generation), value))
            }
            _ => None,
        }
    }
}

impl<'a, T, Tag> Iterator for IterMut<'a, T, Tag> {
    type Item = (SlotKey<Tag>, &'a mut T);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = self.slots.find_map(Self::entry)?;
        self.remaining -= 1;
        Some(entry)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }

    fn count(self) -> usize {
        self.remaining
    }

    fn fold<B, F: FnMut(B, Self::Item) -> B>(self, init: B, f: F) -> B {
        if self.remaining == self.slots.len() {
            return self.slots.filter_map(Self::entry).fold(init, f);
        }
        self.slots
            .filter_map(Self::entry)
            .take(self.remaining)
            .fold(init, f)
    }
}

impl<'a, T, Tag> DoubleEndedIterator for IterMut<'a, T, Tag> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = self.slots.by_ref().rev().find_map(Self::entry)?;
        self.remaining -= 1;
        Some(entry)
    }

    fn rfold<B, F: FnMut(B, Self::Item) -> B>(self, init: B, f: F) -> B {
        if self.remaining == self.slots.len() {
            return self.slots.filter_map(Self::entry).rfold(init, f);
        }
        self.slots
            .rev()
            .filter_map(Self::entry)
            .take(self.remaining)
            .fold(init, f)
    }
}

impl<T, Tag> ExactSizeIterator for IterMut<'_, T, Tag> {}

impl<T, Tag> FusedIterator for IterMut<'_, T, Tag> {}
