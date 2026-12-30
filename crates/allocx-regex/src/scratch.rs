mod engine;

use crate::{
    limits::{PrepareError, PrepareLimits, SearchError, Work},
    program::{Regex, SearchInput},
};
use allocx_core::{
    Release,
    typed::{GrantPolicy, Prefix},
};
use core::{mem::size_of, ops::Range};
use engine::Engine;

/// How much information the caller needs the workspace to retain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// Only existence, with no capture registers.
    Exists,
    /// One start offset per frontier entry.
    Span,
    /// Capture registers for all explicit groups and group zero.
    Captures,
}

/// Checked single-block geometry, expressed in actual requested payload, not RSS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScratchLayout {
    states: usize,
    consumers: usize,
    splits: usize,
    width: usize,
    words: usize,
    mode: Mode,
}

impl ScratchLayout {
    /// Exact payload requested for the complete workspace, not OS residency.
    pub const fn requested_bytes(self) -> usize {
        self.words * size_of::<usize>()
    }

    /// Two ordered frontiers of successor program counters.
    pub const fn frontier_bytes(self) -> usize {
        2 * self.consumers * size_of::<usize>()
    }

    /// Pending fallback program counters. The current instruction is local.
    pub const fn pending_bytes(self) -> usize {
        self.splits * size_of::<usize>()
    }

    /// Sparse and dense visited-set indices.
    pub const fn visited_bytes(self) -> usize {
        2 * self.states * size_of::<usize>()
    }

    /// Capture rows, or just frontier start offsets in Span mode.
    pub const fn register_bytes(self) -> usize {
        self.requested_bytes() - self.frontier_bytes() - self.pending_bytes() - self.visited_bytes()
    }

    pub(crate) fn new(
        states: usize,
        consumers: usize,
        splits: usize,
        captures: usize,
        mode: Mode,
    ) -> Result<Self, PrepareError> {
        let fronts = consumers.checked_mul(2).ok_or(PrepareError::Size)?;
        let ids = states
            .checked_mul(2)
            .and_then(|m| m.checked_add(fronts))
            .and_then(|m| m.checked_add(splits))
            .ok_or(PrepareError::Size)?;
        let (width, registers) = match mode {
            Mode::Exists => (0, 0),
            Mode::Span => (1, fronts),
            Mode::Captures => {
                let width = captures.checked_mul(2).ok_or(PrepareError::Size)?;
                // Both frontiers, a fallback per visited Split, current and saved winner.
                let registers = fronts
                    .checked_add(splits)
                    .and_then(|r| r.checked_add(2))
                    .and_then(|r| r.checked_mul(width))
                    .ok_or(PrepareError::Size)?;
                (width, registers)
            }
        };
        let words = ids
            .checked_add(registers)
            .filter(|&n| n <= isize::MAX as usize / size_of::<usize>())
            .ok_or(PrepareError::Size)?;
        Ok(Self {
            states,
            consumers,
            splits,
            width,
            words,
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
    const fn mode(&self) -> Mode {
        match self {
            Self::Exists => Mode::Exists,
            Self::Span => Mode::Span,
            Self::Captures(_) => Mode::Captures,
        }
    }
}

/// Prepared, caller-exclusive storage. A search never issues or renews a block.
pub struct Scratch<'a, A: Release + ?Sized> {
    layout: ScratchLayout,
    words: Prefix<usize, &'a A>,
}

impl<'a, A: Release + ?Sized> Scratch<'a, A> {
    /// Reject above the prepare ceiling before consulting the allocator. Every
    /// word in the single exact request is initialized; no assumption about OS zero pages.
    pub fn try_new_in(
        layout: ScratchLayout,
        a: &'a A,
        limits: impl Into<PrepareLimits>,
    ) -> Result<Self, PrepareError> {
        if layout.requested_bytes() > limits.into().max_bytes() {
            return Err(PrepareError::Limit);
        }
        let mut words = Prefix::try_with_grant(layout.words, a, GrantPolicy::Exact)
            .map_err(PrepareError::Storage)?;
        let block = [0; 64];
        while words.len() < layout.words {
            let count = (layout.words - words.len()).min(block.len());
            if !words.insert_copy_reserved(words.len(), &block[..count]) {
                return Err(PrepareError::Size);
            }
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
        if !input.text().is_char_boundary(input.start()) {
            return Err(SearchError::InvalidStart);
        }
        let mode = goal.mode();
        let plan = re.search_plan();
        let states = re.code().len();
        let width = match mode {
            Mode::Exists => 0,
            Mode::Span => 1,
            Mode::Captures => re.capture_count().checked_mul(2).ok_or(SearchError::Size)?,
        };
        if self.layout.mode < mode
            || self.layout.states < states
            || self.layout.width < width
            || self.layout.consumers < plan.consumers()
            || self.layout.splits < plan.splits()
        {
            if re.scratch_layout(mode).is_err() {
                return Err(SearchError::Size);
            }
            return Err(SearchError::ScratchTooSmall);
        }
        if matches!(&goal, Goal::Captures(out) if out.len() < re.capture_count()) {
            return Err(SearchError::OutputTooSmall);
        }
        let Some(input) = Engine::prefilter(plan, input, work)? else {
            if let Goal::Captures(out) = goal {
                let count = re.capture_count();
                work.debit(count)?;
                out[..count].fill(None);
            }
            return Ok(None);
        };
        let engine = Engine::new(
            self.words.as_mut_slice(),
            states,
            plan.consumers(),
            plan.splits(),
            width,
        );
        match goal {
            Goal::Exists => engine.execute::<0, _>(re, input, work, None),
            Goal::Span => engine.execute::<1, _>(re, input, work, None),
            Goal::Captures(out) => engine.execute::<2, _>(re, input, work, Some(out)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, ScratchLayout};
    use crate::PrepareError;
    use core::mem::size_of;

    #[test]
    fn geometry_extremes_require_no_allocation() {
        let word = size_of::<usize>();
        let e = ScratchLayout::new(1, 0, 0, 1, Mode::Exists).expect("one Match");
        let s = ScratchLayout::new(1, 0, 0, 1, Mode::Span).expect("one Match");
        let c = ScratchLayout::new(1, 0, 0, 1, Mode::Captures).expect("one Match");
        assert_eq!(e.requested_bytes(), 2 * word);
        assert_eq!(s.requested_bytes(), 2 * word);
        assert_eq!(c.requested_bytes(), 6 * word);
        let cold =
            ScratchLayout::new(131072, 131071, 0, 257, Mode::Captures).expect("geometry only");
        assert_eq!(
            cold.requested_bytes(),
            (262144 + 262142 + 262144 * 514) * word
        );
        assert_eq!(
            ScratchLayout::new(usize::MAX, 0, 0, 0, Mode::Exists),
            Err(PrepareError::Size)
        );
        assert_eq!(
            ScratchLayout::new(1, 0, 0, usize::MAX, Mode::Captures),
            Err(PrepareError::Size)
        );
    }
}
