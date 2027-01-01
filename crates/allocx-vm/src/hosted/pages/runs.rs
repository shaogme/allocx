//! Implicit complete binary tree. Lengths are in pages; the address phase
//! belongs to the mapping, not to the byte layout of the metadata.
use core::ops::Range;

use crate::hosted::pages::{
    layout::PageLayout,
    search::{Event, Phase, Work},
};

const WIDTH: usize = PageLayout::word_width();

#[derive(Default)]
struct Node {
    prefix: usize,
    suffix: usize,
    best: [usize; 3],
}

struct LeafRuns {
    offset: usize,
    free: u64,
}

pub(crate) struct Runs<'a, T> {
    layout: &'a PageLayout,
    base: usize,
    free: &'a [u64],
    fields: T,
}

impl Iterator for LeafRuns {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.free == 0 {
            return None;
        }
        let first = self.free.trailing_zeros() as usize;
        let end = first + (self.free >> first).trailing_ones() as usize;
        self.free = if end == WIDTH {
            0
        } else {
            self.free & (u64::MAX << end)
        };
        Some(self.offset + first..self.offset + end)
    }
}

impl<'a, T: AsRef<[u32]>> Runs<'a, T> {
    pub(crate) fn new(layout: &'a PageLayout, base: usize, free: &'a [u64], fields: T) -> Self {
        Self {
            layout,
            base,
            free,
            fields,
        }
    }

    pub(crate) fn column(&self, step: usize) -> Option<usize> {
        if step == 1 {
            return Some(0);
        }
        self.layout
            .alignment_pages()
            .iter()
            .position(|&a| a == step)
            .map(|i| i + 1)
    }

    fn phase(&self, column: usize) -> Phase {
        let step = if column == 0 {
            1
        } else {
            self.layout.alignment_pages()[column - 1]
        };
        Phase::new(self.base, step)
    }

    fn leaf(&self, word: usize) -> LeafRuns {
        LeafRuns {
            offset: word * WIDTH,
            free: self.free[word],
        }
    }

    // Heap numbering starts at 1, but no dummy column entries are stored.
    fn field(&self, node: usize, col: usize) -> usize {
        self.fields.as_ref()[col * self.layout.nodes() + node - 1] as usize
    }

    pub(crate) fn best(&self, column: usize) -> usize {
        self.field(1, 2 + column)
    }

    pub(crate) fn find(&self, column: usize, count: usize, work: &Work) -> Option<usize> {
        if self.best(column) < count {
            return None;
        }
        let phase = self.phase(column);
        let leaves = self.layout.words().next_power_of_two();
        let mut span = leaves * WIDTH;
        let mut start = 0;
        let mut node = 1;
        while node < leaves {
            node *= 2;
            span /= 2;
            work.record(Event::Node);
            if self.field(node, 2 + column) >= count {
                continue;
            }
            let middle = start + span;
            let left = self.field(node, 1);
            let right = self.field(node + 1, 0);
            work.record(Event::Candidate);
            if let Some(first) = phase.first(middle - left..middle + right)
                && first < middle
                && count <= middle + right - first
            {
                return Some(first);
            }
            // A valid solution exists at the parent, but neither the left
            // child nor a run starting in its suffix could hold it.
            node += 1;
            start = middle;
        }
        work.record(Event::Word);
        for range in self.leaf(node - leaves) {
            work.record(Event::Candidate);
            let end = range.end;
            if let Some(first) = phase.first(range)
                && count <= end - first
            {
                return Some(first);
            }
        }
        None
    }

    fn summarize_leaf(&self, word: usize) -> Node {
        let start = word * WIDTH;
        let end = (start + WIDTH).min(self.layout.page_count());
        let mut node = Node::default();
        for run in self.leaf(word) {
            if run.start == start {
                node.prefix = run.len();
            }
            if run.end == end {
                node.suffix = run.len();
            }
            node.best[0] = node.best[0].max(run.len());
            for (i, &step) in self.layout.alignment_pages().iter().enumerate() {
                let fit = Phase::new(self.base, step).fit(run.clone());
                node.best[i + 1] = node.best[i + 1].max(fit);
            }
        }
        node
    }

    fn join(&self, parent: usize, start: usize, half: usize) -> Node {
        let left = 2 * parent;
        let right = left + 1;
        // Every updated parent overlaps a real leaf. Clip the two child
        // lengths independently so a padded right sibling contributes zero.
        let mid = (start + half).min(self.layout.page_count());
        let end = (start + 2 * half).min(self.layout.page_count());
        let prefix = self.field(left, 0);
        let suffix = self.field(right, 1);
        let crossing = mid - self.field(left, 1)..mid + self.field(right, 0);
        let mut best = [0; 3];
        for (i, score) in best
            .iter_mut()
            .enumerate()
            .take(1 + self.layout.alignment_pages().len())
        {
            *score = self
                .field(left, i + 2)
                .max(self.field(right, i + 2))
                .max(self.phase(i).fit(crossing.clone()));
        }
        Node {
            prefix: if prefix == mid - start {
                prefix + self.field(right, 0)
            } else {
                prefix
            },
            suffix: if suffix == end - mid {
                suffix + self.field(left, 1)
            } else {
                suffix
            },
            best,
        }
    }
}

impl<T: AsRef<[u32]> + AsMut<[u32]>> Runs<'_, T> {
    fn write(&mut self, index: usize, node: Node, work: &Work) {
        let fields = self.fields.as_mut();
        let stride = self.layout.nodes();
        // PageLayout rejects Runs above u32::MAX pages. All scores are
        // lengths of subintervals of that reservation, excluding padding.
        fields[index - 1] = node.prefix as u32;
        fields[stride + index - 1] = node.suffix as u32;
        for i in 0..=self.layout.alignment_pages().len() {
            fields[(i + 2) * stride + index - 1] = node.best[i] as u32;
        }
        work.record(Event::RefreshNode);
    }

    pub(crate) fn refresh(&mut self, range: Range<usize>, work: &Work) {
        let mut width = self.layout.words().next_power_of_two();
        let mut first = range.start / WIDTH;
        let mut last = (range.end - 1) / WIDTH;
        for word in first..=last {
            self.write(width + word, self.summarize_leaf(word), work);
        }
        // Each level sees one contiguous interval, not one climb per page.
        let mut half = WIDTH;
        while width > 1 {
            first /= 2;
            last /= 2;
            width /= 2;
            for position in first..=last {
                let index = width + position;
                self.write(index, self.join(index, position * 2 * half, half), work);
            }
            half *= 2;
        }
    }
}
