use crate::{
    compile::Emitter,
    limits::{CompileError, CompileLimits, Limit, PrepareError, SearchError, Work},
    scratch::{Goal, Mode, Scratch, ScratchLayout},
    storage::Meter,
    syntax::Tree,
};
use allocx_core::Release;
use allocx_vec::Vec;
use core::{iter::FusedIterator, mem::size_of, ops::Range};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Inst {
    Char(char),
    Class(usize, usize),
    Any,
    Start,
    End,
    Save(usize),
    Split(usize, usize),
    Jump(usize),
    Match,
}

/// Counts refer to published instructions and *physical* normalized scalar ranges.
#[derive(Clone, Copy, Debug)]
pub struct ProgramStats {
    states: usize,
    classes: usize,
    ranges: usize,
    bytes: usize,
}

impl ProgramStats {
    pub const fn states(&self) -> usize {
        self.states
    }

    pub const fn classes(&self) -> usize {
        self.classes
    }

    pub const fn ranges(&self) -> usize {
        self.ranges
    }

    pub const fn requested_bytes(&self) -> usize {
        self.bytes
    }
}

/// Immutable program. Each reader supplies separate mutable search scratch.
pub struct Regex<'a, A: Release + ?Sized> {
    code: Vec<Inst, &'a A>,
    ranges: Vec<(u32, u32), &'a A>,
    names: Vec<u8, &'a A>,
    table: Vec<((usize, usize), usize), &'a A>,
    groups: usize,
    classes: usize,
}

impl<'a, A: Release + ?Sized> Regex<'a, A> {
    pub fn try_compile_in<S: Release + ?Sized>(
        pattern: &str,
        allocator: &'a A,
        temporary: &S,
        limits: CompileLimits,
    ) -> Result<Self, CompileError> {
        limits.check(Limit::PatternBytes, pattern.len())?;
        let mut meter = Meter::new(limits);
        meter.tick(pattern.len())?;
        let (tree, root) = Tree::parse(pattern, temporary, &mut meter)?;
        let code = Emitter::emit(&tree, root, allocator, temporary, &mut meter)?;
        meter.tick(tree.ranges().len() + tree.names().len() + tree.table().len())?;
        Ok(Self {
            code,
            ranges: Meter::exact_copy(tree.ranges(), allocator)?,
            names: Meter::exact_copy(tree.names(), allocator)?,
            table: Meter::exact_copy(tree.table(), allocator)?,
            groups: tree.groups(),
            classes: tree.classes(),
        })
    }

    /// Includes group zero (the entire match).
    pub const fn capture_count(&self) -> usize {
        self.groups + 1
    }

    pub fn capture_index(&self, name: &str) -> Option<usize> {
        self.table.iter().find_map(|&((start, end), index)| {
            (&self.names[start..end] == name.as_bytes()).then_some(index)
        })
    }

    pub fn stats(&self) -> ProgramStats {
        ProgramStats {
            states: self.code.len(),
            classes: self.classes,
            ranges: self.ranges.len(),
            bytes: self.code.len() * size_of::<Inst>()
                + self.ranges.len() * size_of::<(u32, u32)>()
                + self.names.len()
                + self.table.len() * size_of::<((usize, usize), usize)>(),
        }
    }

    pub(crate) fn code(&self) -> &[Inst] {
        &self.code
    }

    pub(crate) fn ranges(&self, r: Range<usize>) -> &[(u32, u32)] {
        &self.ranges[r]
    }
}

impl<A: Release + ?Sized> Regex<'_, A> {
    pub fn scratch_layout(&self, mode: Mode) -> Result<ScratchLayout, PrepareError> {
        ScratchLayout::new(self.code().len(), self.capture_count(), mode)
    }
}

/// A UTF-8 text and absolute starting byte; checked when the search begins.
#[derive(Clone, Copy, Debug)]
pub struct SearchInput<'a> {
    text: &'a str,
    start: usize,
}

impl<'a> SearchInput<'a> {
    pub const fn at(text: &'a str, start: usize) -> Self {
        Self { text, start }
    }

    pub const fn text(self) -> &'a str {
        self.text
    }

    pub const fn start(self) -> usize {
        self.start
    }
}

/// Non-overlapping matches. Adjacent trailing empty matches are retained.
pub struct FindIter<'q, 'p, 's, P: Release + ?Sized, S: Release + ?Sized> {
    re: &'q Regex<'p, P>,
    text: &'q str,
    scratch: &'q mut Scratch<'s, S>,
    work: &'q mut Work,
    from: Option<usize>,
}

impl<'p, P: Release + ?Sized> Regex<'p, P> {
    pub fn try_is_match<S: Release + ?Sized>(
        &self,
        text: &str,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
    ) -> Result<bool, SearchError> {
        Ok(scratch
            .run(self, SearchInput::at(text, 0), work, Goal::Exists)?
            .is_some())
    }

    pub fn try_find_at<S: Release + ?Sized>(
        &self,
        text: &str,
        start: usize,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
    ) -> Result<Option<Range<usize>>, SearchError> {
        scratch.run(self, SearchInput::at(text, start), work, Goal::Span)
    }

    pub fn try_captures_at<S: Release + ?Sized>(
        &self,
        input: SearchInput<'_>,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
        out: &mut [Option<Range<usize>>],
    ) -> Result<bool, SearchError> {
        Ok(scratch
            .run(self, input, work, Goal::Captures(out))?
            .is_some())
    }

    pub fn try_find_iter<'q, 's, S: Release + ?Sized>(
        &'q self,
        text: &'q str,
        scratch: &'q mut Scratch<'s, S>,
        work: &'q mut Work,
    ) -> FindIter<'q, 'p, 's, P, S> {
        FindIter {
            re: self,
            text,
            scratch,
            work,
            from: Some(0),
        }
    }
}

impl<P: Release + ?Sized, S: Release + ?Sized> Iterator for FindIter<'_, '_, '_, P, S> {
    type Item = Result<Range<usize>, SearchError>;

    fn next(&mut self) -> Option<Self::Item> {
        let from = self.from.take()?;
        match self
            .re
            .try_find_at(self.text, from, self.scratch, self.work)
        {
            Ok(None) => None,
            Err(e) => Some(Err(e)),
            Ok(Some(r)) => {
                self.from = if r.start != r.end {
                    Some(r.end)
                } else {
                    self.text[r.end..]
                        .chars()
                        .next()
                        .map(|c| r.end + c.len_utf8())
                };
                Some(Ok(r))
            }
        }
    }
}

impl<P: Release + ?Sized, S: Release + ?Sized> FusedIterator for FindIter<'_, '_, '_, P, S> {}
