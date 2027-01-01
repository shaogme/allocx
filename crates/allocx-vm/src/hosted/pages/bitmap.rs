//! Two authoritative planes, plus nonempty-word summaries. Only valid bits
//! are ever written; skipped tail bits in the final word stay zero.
use core::ops::Range;

use crate::hosted::pages::{
    layout::{PageLayout, PageState, VmMode},
    search::{Event, Work},
};

const WIDTH: usize = PageLayout::word_width();

pub(crate) struct Bitmap<'a, W> {
    layout: &'a PageLayout,
    data: W,
}

fn covered(range: &Range<usize>) -> Range<usize> {
    range.start / WIDTH..range.end.div_ceil(WIDTH)
}

fn mask(range: &Range<usize>, word: usize) -> u64 {
    let offset = word * WIDTH;
    let start = range.start.saturating_sub(offset);
    let end = (range.end - offset).min(WIDTH);
    (u64::MAX << start) & (u64::MAX >> (WIDTH - end))
}

// Search the remainder of this summary word, then the nearest nonempty
// sibling selected by its parent. Width shrinks by 64 at every recursion.
fn next_word(
    summary: &[u64],
    count: usize,
    start: usize,
    work: &Work,
    event: Event,
) -> Option<usize> {
    if start >= count {
        return None;
    }
    let position = start / WIDTH;
    let bits = summary[position] & (u64::MAX << (start % WIDTH));
    work.record(event);
    if bits != 0 {
        return Some(position * WIDTH + bits.trailing_zeros() as usize);
    }
    let width = count.div_ceil(WIDTH);
    let sibling = next_word(&summary[width..], width, position + 1, work, event)?;
    work.record(event);
    Some(sibling * WIDTH + summary[sibling].trailing_zeros() as usize)
}

// A uniform write can only increase (or only decrease) each summary's set
// of children. Thus a parent changes emptiness at most once per range write.
fn propagate(
    mut summary: &mut [u64],
    mut count: usize,
    mut child: usize,
    nonempty: bool,
    work: &Work,
) {
    while count > 1 {
        let position = child / WIDTH;
        let bit = 1 << (child % WIDTH);
        let old = summary[position];
        let new = if nonempty { old | bit } else { old & !bit };
        summary[position] = new;
        work.record(Event::RefreshWord);
        if (old == 0) == (new == 0) {
            break;
        }
        child = position;
        count = count.div_ceil(WIDTH);
        summary = &mut summary[count..];
    }
}

impl<'a, W: AsRef<[u64]>> Bitmap<'a, W> {
    pub(crate) fn new(layout: &'a PageLayout, data: W) -> Self {
        Self { layout, data }
    }

    pub(crate) fn free_words(&self) -> &[u64] {
        &self.data.as_ref()[..self.layout.words()]
    }

    fn bits(&self, word: usize, state: PageState) -> u64 {
        let data = self.data.as_ref();
        let free = data[word];
        let dirty = data[self.layout.words() + word];
        match state {
            PageState::ReservedFree => free & !dirty,
            PageState::CommittedFree => free & dirty,
            PageState::Leased => !free & !dirty,
            PageState::Quarantined => !free & dirty,
        }
    }

    pub(crate) fn count_reserved(&self, range: Range<usize>) -> Option<usize> {
        let mut total = 0;
        for word in covered(&range) {
            let requested = mask(&range, word);
            if self.free_words()[word] & requested != requested {
                return None;
            }
            total += (requested & self.bits(word, PageState::ReservedFree)).count_ones() as usize;
        }
        Some(total)
    }

    pub(crate) fn obstacle(&self, range: Range<usize>, work: &Work) -> Option<usize> {
        for word in covered(&range) {
            work.record(Event::Word);
            let blocked = !self.free_words()[word] & mask(&range, word);
            if blocked != 0 {
                return Some(word * WIDTH + blocked.trailing_zeros() as usize);
            }
        }
        None
    }

    pub(crate) fn run_end(&self, range: Range<usize>, state: PageState) -> usize {
        for word in covered(&range) {
            let other = !self.bits(word, state) & mask(&range, word);
            if other != 0 {
                return word * WIDTH + other.trailing_zeros() as usize;
            }
        }
        range.end
    }

    pub(crate) fn next(&self, range: Range<usize>, state: PageState, work: &Work) -> Option<usize> {
        if state == PageState::CommittedFree {
            return self.summarized(range, false, work);
        }
        for word in covered(&range) {
            work.record(Event::Locate);
            let bits = self.bits(word, state) & mask(&range, word);
            if bits != 0 {
                return Some(word * WIDTH + bits.trailing_zeros() as usize);
            }
        }
        None
    }

    pub(crate) fn first_free(&self, work: &Work) -> Option<usize> {
        debug_assert_eq!(self.layout.mode(), VmMode::Bitmap);
        self.summarized(0..self.layout.page_count(), true, work)
    }

    fn summarized(&self, range: Range<usize>, free: bool, work: &Work) -> Option<usize> {
        let start = range.start;
        let words = self.layout.words();
        let index = start / WIDTH;
        let event = if free { Event::Word } else { Event::Locate };
        let bits = |word| {
            work.record(event);
            if free {
                self.free_words()[word]
            } else {
                self.bits(word, PageState::CommittedFree)
            }
        };
        let rest = bits(index) & mask(&range, index);
        if rest != 0 {
            return Some(index * WIDTH + rest.trailing_zeros() as usize);
        }
        if range.end <= (index + 1) * WIDTH {
            return None;
        }
        let offset = 2 * words + if free { self.layout.summary_words() } else { 0 };
        let winner = next_word(&self.data.as_ref()[offset..], words, index + 1, work, event)?;
        if winner * WIDTH >= range.end {
            return None;
        }
        let hit = winner * WIDTH + bits(winner).trailing_zeros() as usize;
        (hit < range.end).then_some(hit)
    }
}

impl<W: AsRef<[u64]> + AsMut<[u64]>> Bitmap<'_, W> {
    /// Returns whether the run tree needs refreshing.
    pub(crate) fn set(&mut self, range: Range<usize>, state: PageState, work: &Work) -> bool {
        let words = self.layout.words();
        let (planes, summaries) = self.data.as_mut().split_at_mut(2 * words);
        let (free, dirty) = planes.split_at_mut(words);
        let (c_summary, f_summary) = summaries.split_at_mut(self.layout.summary_words());
        let rentable = matches!(state, PageState::ReservedFree | PageState::CommittedFree);
        let second = matches!(state, PageState::CommittedFree | PageState::Quarantined);
        let mut changed = false;
        for word in covered(&range) {
            let bits = mask(&range, word);
            let old_f = free[word];
            let old_c = old_f & dirty[word];
            let new_f = if rentable {
                old_f | bits
            } else {
                old_f & !bits
            };
            let new_d = if second {
                dirty[word] | bits
            } else {
                dirty[word] & !bits
            };
            let new_c = new_f & new_d;
            free[word] = new_f;
            dirty[word] = new_d;
            work.record(Event::RefreshWord);
            changed |= old_f != new_f;
            if (old_c == 0) != (new_c == 0) {
                propagate(c_summary, words, word, new_c != 0, work);
            }
            if !f_summary.is_empty() && (old_f == 0) != (new_f == 0) {
                propagate(f_summary, words, word, new_f != 0, work);
            }
        }
        changed
    }
}

impl<'a> Bitmap<'_, &'a [u64]> {
    pub(crate) fn planes(self) -> (&'a [u64], &'a [u64]) {
        let words = self.layout.words();
        self.data[..2 * words].split_at(words)
    }
}

#[cfg(test)]
impl<W: AsRef<[u64]>> Bitmap<'_, W> {
    // Directly reconstruct each word from the model, including all padding.
    pub(crate) fn audit(&self, model: &[PageState]) {
        let words = model.len().div_ceil(WIDTH);
        let data = self.data.as_ref();
        for i in 0..words {
            let mut free = 0;
            let mut dirty = 0;
            for (bit, state) in model[i * WIDTH..].iter().take(WIDTH).enumerate() {
                if matches!(state, PageState::ReservedFree | PageState::CommittedFree) {
                    free |= 1 << bit;
                }
                if matches!(state, PageState::CommittedFree | PageState::Quarantined) {
                    dirty |= 1 << bit;
                }
            }
            assert_eq!(data[i], free);
            assert_eq!(data[words + i], dirty);
        }
        let mut offset = 2 * words;
        for purgeable in [true, false] {
            if !purgeable && self.layout.mode() == VmMode::Runs {
                break;
            }
            let mut width = words;
            let mut span = WIDTH;
            while width > 1 {
                for word in 0..width.div_ceil(WIDTH) {
                    let mut expected = 0;
                    for child in 0..WIDTH {
                        let start = (word * WIDTH + child) * span;
                        if start >= model.len() {
                            break;
                        }
                        if model[start..].iter().take(span).any(|state| {
                            *state == PageState::CommittedFree
                                || (!purgeable && *state == PageState::ReservedFree)
                        }) {
                            expected |= 1 << child;
                        }
                    }
                    assert_eq!(data[offset + word], expected);
                }
                width = width.div_ceil(WIDTH);
                offset += width;
                span *= WIDTH;
            }
        }
        assert_eq!(offset, data.len());
    }
}
