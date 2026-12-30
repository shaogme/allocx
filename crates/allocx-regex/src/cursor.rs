use crate::{
    limits::{SearchError, Work},
    program::{Regex, SearchInput},
    scratch::{Goal, Scratch},
};
use allocx_core::Release;
use core::{iter::FusedIterator, ops::Range};

/// Non-overlapping search enumeration bound to its program and immutable text.
///
/// A failed step retains the last uncommitted start; retry recomputes from it
/// with the supplied scratch and work. It does not refund work or save a VM stack.
pub struct FindCursor<'q, 'p, P: Release + ?Sized> {
    re: &'q Regex<'p, P>,
    text: &'q str,
    from: Option<usize>,
}

impl<'q, 'p, P: Release + ?Sized> FindCursor<'q, 'p, P> {
    pub(crate) fn new(re: &'q Regex<'p, P>, input: SearchInput<'q>) -> Result<Self, SearchError> {
        if !input.text().is_char_boundary(input.start()) {
            return Err(SearchError::InvalidStart);
        }
        Ok(Self {
            re,
            text: input.text(),
            from: Some(input.start()),
        })
    }

    /// The start that a retry will use, or None after reaching the end.
    pub const fn next_start(&self) -> Option<usize> {
        self.from
    }

    fn advance(&mut self, found: Option<&Range<usize>>) {
        self.from = found.and_then(|m| {
            if m.start == m.end {
                self.text[m.end..]
                    .chars()
                    .next()
                    .map(|ch| m.end + ch.len_utf8())
            } else {
                Some(m.end)
            }
        });
    }

    /// Advance once and return the winning span. Errors do not advance this cursor.
    pub fn step<S: Release + ?Sized>(
        &mut self,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
    ) -> Result<Option<Range<usize>>, SearchError> {
        let Some(start) = self.from else {
            return Ok(None);
        };
        let found = self
            .re
            .try_find_at(SearchInput::at(self.text, start), scratch, work)?;
        self.advance(found.as_ref());
        Ok(found)
    }

    /// Advance once, committing the captures of this match into caller storage.
    /// A searched miss clears the required prefix; a call after exhaustion
    /// does not search or write. Errors leave the cursor and output unchanged.
    pub fn next_into<S: Release + ?Sized>(
        &mut self,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
        out: &mut [Option<Range<usize>>],
    ) -> Result<Option<Range<usize>>, SearchError> {
        let Some(start) = self.from else {
            return Ok(None);
        };
        let found = scratch.run(
            self.re,
            SearchInput::at(self.text, start),
            work,
            Goal::Captures(out),
        )?;
        self.advance(found.as_ref());
        Ok(found)
    }
}

/// Non-overlapping matches. Unlike a retriable cursor, this adapter is fused after an error.
pub struct FindIter<'q, 'p, 's, P: Release + ?Sized, S: Release + ?Sized> {
    cursor: FindCursor<'q, 'p, P>,
    scratch: &'q mut Scratch<'s, S>,
    work: &'q mut Work,
}

impl<'q, 'p, 's, P: Release + ?Sized, S: Release + ?Sized> FindIter<'q, 'p, 's, P, S> {
    pub(crate) fn new(
        re: &'q Regex<'p, P>,
        text: &'q str,
        scratch: &'q mut Scratch<'s, S>,
        work: &'q mut Work,
    ) -> Self {
        Self {
            cursor: FindCursor {
                re,
                text,
                from: Some(0),
            },
            scratch,
            work,
        }
    }
}

impl<P: Release + ?Sized, S: Release + ?Sized> Iterator for FindIter<'_, '_, '_, P, S> {
    type Item = Result<Range<usize>, SearchError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.cursor.step(self.scratch, self.work) {
            Ok(found) => found.map(Ok),
            Err(reason) => {
                self.cursor.from = None;
                Some(Err(reason))
            }
        }
    }
}

impl<P: Release + ?Sized, S: Release + ?Sized> FusedIterator for FindIter<'_, '_, '_, P, S> {}
