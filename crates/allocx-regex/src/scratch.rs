use crate::{
    limits::{PrepareError, SearchError, Work},
    program::{Inst, Regex, SearchInput},
};
use allocx_core::Release;
use allocx_vec::{ReservePolicy, Vec};
use core::{
    mem::{size_of, swap},
    ops::Range,
};

/// How much information the caller needs the workspace to retain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// Only existence, with no capture registers.
    Exists,
    /// One start register per thread.
    Span,
    /// Capture registers for all explicit groups and group zero.
    Captures,
}

/// Opaque, checked program geometry for preparing a reusable workspace.
#[derive(Clone, Copy, Debug)]
pub struct ScratchLayout {
    states: usize,
    width: usize,
    bytes: usize,
    mode: Mode,
}

impl ScratchLayout {
    /// Exact payload requested for the complete workspace, not OS residency.
    pub const fn requested_bytes(self) -> usize {
        self.bytes
    }

    pub(crate) fn new(states: usize, groups: usize, mode: Mode) -> Result<Self, PrepareError> {
        let width = match mode {
            Mode::Exists => 0,
            Mode::Span => 1,
            Mode::Captures => groups.checked_mul(2).ok_or(PrepareError::Size)?,
        };
        // Two ordered frontiers, an epsilon stack, sparse/dense visited-set indices;
        // each row matrix adds a pending-seed and a saved winner row.
        let rows = states
            .checked_mul(3)
            .and_then(|n| n.checked_add(3))
            .ok_or(PrepareError::Size)?;
        let words = states
            .checked_mul(5)
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_add(width.checked_mul(rows)?))
            .ok_or(PrepareError::Size)?;
        let bytes = words
            .checked_mul(size_of::<usize>())
            .filter(|&v| v <= isize::MAX as usize)
            .ok_or(PrepareError::Size)?;
        Ok(Self {
            states,
            width,
            bytes,
            mode,
        })
    }
}

pub(crate) enum Goal<'a> {
    Exists,
    Span,
    Captures(&'a mut [Option<Range<usize>>]),
}

impl Goal<'_> {
    fn mode(&self) -> Mode {
        match self {
            Self::Exists => Mode::Exists,
            Self::Span => Mode::Span,
            Self::Captures(_) => Mode::Captures,
        }
    }
}

struct Engine<'a> {
    buf: &'a mut [usize],
    layout: ScratchLayout,
}

/// Prepared, caller-exclusive storage; searches never call the allocator.
pub struct Scratch<'a, A: Release + ?Sized> {
    layout: ScratchLayout,
    words: Vec<usize, &'a A>,
}

impl<'a, A: Release + ?Sized> Scratch<'a, A> {
    /// Prepare every scratch word before searching. Reject an excessive layout before allocating.
    pub fn try_new_in(
        layout: ScratchLayout,
        a: &'a A,
        max_bytes: usize,
    ) -> Result<Self, PrepareError> {
        if layout.bytes > max_bytes {
            return Err(PrepareError::Limit);
        }
        let n = layout.bytes / size_of::<usize>();
        let mut words = Vec::try_with_capacity_with_policy_in(n, a, ReservePolicy::exact())
            .map_err(PrepareError::Storage)?;
        for _ in 0..n {
            words.try_push_reserved(0).map_err(|_| PrepareError::Size)?;
        }
        Ok(Self { layout, words })
    }

    /// Return the geometry and mode prepared at issuance.
    pub const fn layout(&self) -> ScratchLayout {
        self.layout
    }

    pub(crate) fn run<P: Release + ?Sized>(
        &mut self,
        re: &Regex<'_, P>,
        input: SearchInput<'_>,
        work: &mut Work,
        goal: Goal<'_>,
    ) -> Result<Option<Range<usize>>, SearchError> {
        let mode = goal.mode();
        if !input.text().is_char_boundary(input.start()) {
            return Err(SearchError::InvalidStart);
        }
        let need = re
            .scratch_layout(mode)
            .map_err(|_| SearchError::ScratchTooSmall)?;
        if self.layout.mode < mode
            || self.layout.states < need.states
            || self.layout.width < need.width
        {
            return Err(SearchError::ScratchTooSmall);
        }
        if matches!(&goal,Goal::Captures(out) if out.len()<re.capture_count()) {
            return Err(SearchError::OutputTooSmall);
        }
        Engine {
            buf: &mut self.words,
            layout: need,
        }
        .execute(re, input, work, goal)
    }
}

struct Rows<'a> {
    values: &'a mut [usize],
    width: usize,
}

impl Rows<'_> {
    fn get(&mut self, row: usize) -> &mut [usize] {
        let off = row * self.width;
        &mut self.values[off..off + self.width]
    }

    fn copy(&mut self, from: usize, to: usize, w: &mut Work) -> Result<(), SearchError> {
        w.debit(self.width)?;
        let a = from * self.width;
        self.values.copy_within(a..a + self.width, to * self.width);
        Ok(())
    }
}

fn consume<P: Release + ?Sized>(
    op: Inst,
    re: &Regex<'_, P>,
    ch: Option<char>,
    work: &mut Work,
) -> Result<bool, SearchError> {
    let Some(c) = ch else {
        return Ok(false);
    };
    Ok(match op {
        Inst::Any => c != '\n',
        Inst::Char(want) => c == want,
        Inst::Class(lo, hi) => {
            let ranges = re.ranges(lo..hi);
            let mut a = 0;
            let mut b = ranges.len();
            while a < b {
                work.debit(1)?;
                let mid = a + (b - a) / 2;
                if ranges[mid].1 < c as u32 {
                    a = mid + 1;
                } else {
                    b = mid;
                }
            }
            ranges.get(a).is_some_and(|r| r.0 <= c as u32)
        }
        _ => false,
    })
}

impl Engine<'_> {
    fn execute<P: Release + ?Sized>(
        self,
        re: &Regex<'_, P>,
        input: SearchInput<'_>,
        w: &mut Work,
        goal: Goal<'_>,
    ) -> Result<Option<Range<usize>>, SearchError> {
        let Self { buf, layout } = self;
        let text = input.text();
        let from = input.start();
        let n = layout.states;
        let (mut curr, tail) = buf.split_at_mut(n);
        let (mut next, tail) = tail.split_at_mut(n);
        let (stack, tail) = tail.split_at_mut(n + 1);
        let (sparse, tail) = tail.split_at_mut(n);
        let (dense, tail) = tail.split_at_mut(n);
        let mut regs = Rows {
            values: tail,
            width: layout.width,
        };
        let mut curr_base = 0;
        let mut next_base = n;
        let stack_base = 2 * n;
        let winner = 3 * n + 1;
        let seed = winner + 1;
        let mut curr_len = 0;
        let mut best = None;
        let mut pos = from;
        loop {
            w.debit(1)?;
            let ch = text[pos..].chars().next();
            let mut next_len = 0;
            let mut seen = 0;
            let inject = best.is_none();
            let old = curr[..curr_len]
                .iter()
                .copied()
                .enumerate()
                .map(|(i, pc)| Some((pc, curr_base + i)));
            'seeds: for thread in old.chain(inject.then_some(None)) {
                w.debit(1)?;
                let (entry, row) = if let Some(old) = thread {
                    old
                } else {
                    w.debit(layout.width)?;
                    let row = regs.get(seed);
                    row.fill(usize::MAX);
                    if let Some(first) = row.first_mut() {
                        *first = pos;
                    }
                    (0, seed)
                };
                let mut sp = 1;
                stack[0] = entry;
                regs.copy(row, stack_base, w)?;
                while sp != 0 {
                    sp -= 1;
                    let mut pc = stack[sp];
                    let mut row = stack_base + sp;
                    loop {
                        w.debit(1)?;
                        let ix = sparse[pc];
                        if ix < seen && dense[ix] == pc {
                            break;
                        }
                        sparse[pc] = seen;
                        dense[seen] = pc;
                        seen += 1;
                        match re.code()[pc] {
                            Inst::Split(first, other) => {
                                // Preserve the fallback state; do not mark it visited until popped.
                                stack[sp] = other;
                                regs.copy(row, row + 1, w)?;
                                sp += 1;
                                row += 1;
                                pc = first;
                            }
                            Inst::Jump(target) => pc = target,
                            Inst::Save(i) => {
                                if layout.mode == Mode::Captures {
                                    regs.get(row)[i] = pos;
                                }
                                pc += 1;
                            }
                            Inst::Start if pos == 0 => pc += 1,
                            Inst::End if pos == text.len() => pc += 1,
                            Inst::Start | Inst::End => break,
                            Inst::Match => {
                                if layout.mode == Mode::Exists {
                                    return Ok(Some(pos..pos));
                                }
                                best = Some(regs.get(row)[0]..pos);
                                if layout.mode == Mode::Captures {
                                    regs.get(row)[1] = pos;
                                    regs.copy(row, winner, w)?;
                                }
                                break 'seeds;
                            }
                            op => {
                                if consume(op, re, ch, w)? {
                                    next[next_len] = pc + 1;
                                    regs.copy(row, next_base + next_len, w)?;
                                    next_len += 1;
                                }
                                break;
                            }
                        }
                    }
                }
            }
            if ch.is_none() || (best.is_some() && next_len == 0) {
                break;
            }
            pos += ch.map_or(0, char::len_utf8);
            curr_len = next_len;
            swap(&mut curr, &mut next);
            swap(&mut curr_base, &mut next_base);
        }
        if let Goal::Captures(out) = goal {
            let count = re.capture_count();
            w.debit(count)?;
            if best.is_some() {
                for (slot, pair) in out[..count]
                    .iter_mut()
                    .zip(regs.get(winner).as_chunks::<2>().0)
                {
                    *slot =
                        (pair[0] != usize::MAX && pair[1] != usize::MAX).then(|| pair[0]..pair[1]);
                }
            } else {
                out[..count].fill(None);
            }
        }
        Ok(best)
    }
}
