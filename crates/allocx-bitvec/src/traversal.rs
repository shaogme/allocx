use core::{iter::FusedIterator, ops::Range, slice};
const WIDTH: usize = usize::BITS as usize;

/// By-value, double-ended logical bit traversal, independent of machine byte order.
#[derive(Clone)]
pub struct Iter<'a> {
    words: &'a [usize],
    range: Range<usize>,
}

/// Increasing one-bit positions. A zero word costs one skip, not a scan of all its bits.
#[derive(Clone)]
pub struct Ones<'a> {
    words: slice::Iter<'a, usize>,
    pending: usize,
    word_index: usize,
}

impl<'a> Iter<'a> {
    pub(super) fn new(words: &'a [usize], len: usize) -> Self {
        Self {
            words,
            range: 0..len,
        }
    }

    #[inline]
    fn bit(&self, i: usize) -> bool {
        self.words[i / WIDTH] & (1 << (i % WIDTH)) != 0
    }
}

impl Iterator for Iter<'_> {
    type Item = bool;

    fn next(&mut self) -> Option<bool> {
        self.range.next().map(|i| self.bit(i))
    }

    fn nth(&mut self, n: usize) -> Option<bool> {
        self.range.nth(n).map(|i| self.bit(i))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.range.size_hint()
    }
}

impl DoubleEndedIterator for Iter<'_> {
    fn next_back(&mut self) -> Option<bool> {
        self.range.next_back().map(|i| self.bit(i))
    }

    fn nth_back(&mut self, n: usize) -> Option<bool> {
        self.range.nth_back(n).map(|i| self.bit(i))
    }
}

impl ExactSizeIterator for Iter<'_> {}

impl FusedIterator for Iter<'_> {}

impl<'a> Ones<'a> {
    pub(super) fn new(words: &'a [usize]) -> Self {
        let mut words = words.iter();
        let pending = words.next().copied().unwrap_or(0);
        Self {
            words,
            pending,
            word_index: 0,
        }
    }
}

impl Iterator for Ones<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while self.pending == 0 {
            self.pending = *self.words.next()?;
            self.word_index += 1;
        }
        let bit = self.pending.trailing_zeros() as usize;
        self.pending &= self.pending - 1;
        Some(self.word_index * WIDTH + bit)
    }
}

impl FusedIterator for Ones<'_> {}
