use crate::word::Word;
use core::{
    fmt::{self, Debug, Formatter},
    iter::FusedIterator,
    ops::Range,
    slice,
};

/// By-value, double-ended logical bit traversal, independent of machine byte order.
#[derive(Clone)]
pub struct Iter<'a> {
    words: &'a [usize],
    range: Range<usize>,
}

/// Set indices in increasing order (decreasing from the back); zero words are skipped.
#[derive(Clone)]
pub struct Ones<'a> {
    words: slice::Iter<'a, usize>,
    front: usize,
    front_word: usize,
    back: usize,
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
        self.words[i / Word::width()] & (1 << (i % Word::width())) != 0
    }
}

impl Debug for Iter<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Iter").field("range", &self.range).finish()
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

    fn count(self) -> usize {
        self.range.len()
    }

    fn last(mut self) -> Option<bool> {
        self.next_back()
    }

    fn fold<B, F: FnMut(B, bool) -> B>(self, mut init: B, mut f: F) -> B {
        let mut remaining = self.range.len();
        if remaining == 0 {
            return init;
        }
        let mut offset = self.range.start % Word::width();
        let end = self.range.end.div_ceil(Word::width());
        for &word in &self.words[self.range.start / Word::width()..end] {
            let take = remaining.min(Word::width() - offset);
            let mut word = word >> offset;
            for _ in 0..take {
                init = f(init, word & 1 != 0);
                word >>= 1;
            }
            remaining -= take;
            offset = 0;
        }
        init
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
        let front = words.next().copied().unwrap_or(0);
        Self {
            words,
            front,
            front_word: 0,
            back: 0,
        }
    }

    // Only called for a nonempty pending back word; that word was taken from
    // the slice, so its original index exists even when the middle is empty.
    fn back_word(&self) -> usize {
        self.front_word + 1 + self.words.len()
    }

    fn take_low(mask: &mut usize) -> usize {
        let bit = mask.trailing_zeros() as usize;
        *mask &= *mask - 1;
        bit
    }

    fn take_high(mask: &mut usize) -> usize {
        let bit = Word::width() - 1 - mask.leading_zeros() as usize;
        *mask ^= 1usize << bit;
        bit
    }
    #[inline(never)]
    fn count_long(words: &[usize], front: usize, back: usize) -> usize {
        let mut sum = (front.count_ones() + back.count_ones()) as usize;
        let (chunks, tail) = words.as_chunks::<4>();
        for &[a, b, c, d] in chunks {
            // If removing the lowest bit empties each word, their exact
            // population is the number of nonzero words in this group.
            let higher = (a & a.wrapping_sub(1))
                | (b & b.wrapping_sub(1))
                | (c & c.wrapping_sub(1))
                | (d & d.wrapping_sub(1));
            if higher == 0 {
                sum +=
                    (a != 0) as usize + (b != 0) as usize + (c != 0) as usize + (d != 0) as usize;
            } else {
                sum += (a.count_ones() + b.count_ones() + c.count_ones() + d.count_ones()) as usize;
            }
        }
        tail.iter()
            .fold(sum, |sum, word| sum + word.count_ones() as usize)
    }
}

impl Debug for Ones<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ones")
            .field("front_word", &self.front_word)
            .field("front_mask", &self.front)
            .field("middle_words", &self.words.len())
            .field("back_mask", &self.back)
            .finish()
    }
}

impl Iterator for Ones<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while self.front == 0 {
            match self.words.next() {
                Some(&word) => {
                    self.front = word;
                    self.front_word += 1;
                }
                None if self.back != 0 => {
                    return Some(self.back_word() * Word::width() + Self::take_low(&mut self.back));
                }
                None => return None,
            }
        }
        Some(self.front_word * Word::width() + Self::take_low(&mut self.front))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let ends = (self.front.count_ones() + self.back.count_ones()) as usize;
        let upper = self
            .words
            .len()
            .saturating_mul(Word::width())
            .saturating_add(ends);
        (ends, Some(upper))
    }

    #[inline]
    fn count(self) -> usize {
        if self.words.len() < 8 {
            self.fold(0, |sum, _| sum + 1)
        } else {
            Self::count_long(self.words.as_slice(), self.front, self.back)
        }
    }

    fn last(mut self) -> Option<usize> {
        self.next_back()
    }
}

impl DoubleEndedIterator for Ones<'_> {
    fn next_back(&mut self) -> Option<usize> {
        while self.back == 0 {
            match self.words.next_back() {
                Some(&word) => self.back = word,
                None if self.front != 0 => {
                    return Some(
                        self.front_word * Word::width() + Self::take_high(&mut self.front),
                    );
                }
                None => return None,
            }
        }
        Some(self.back_word() * Word::width() + Self::take_high(&mut self.back))
    }
}

impl FusedIterator for Ones<'_> {}
