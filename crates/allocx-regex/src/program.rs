use crate::{
    compile::Emitter,
    cursor::{FindCursor, FindIter},
    limits::{CompileError, CompileLimits, Limit, PrepareError, SearchError, Work},
    scratch::{Goal, Mode, Scratch, ScratchLayout},
    search_plan::SearchPlan,
    storage::Meter,
    syntax::Tree,
};
use allocx_core::Release;
use allocx_vec::Vec;
use core::{cmp::Ordering, ops::Range, str::from_utf8};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Inst {
    Char(char),
    Class(u32, u32),
    Any,
    Start,
    End,
    Save(u32),
    Split(u32, u32),
    Branch(u32, u32),
    Jump(u32),
    Match,
}

/// Geometry of the parsed pattern and the published program; payload sizes are exact requests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProgramStats {
    states: usize,
    classes: usize,
    source_classes: usize,
    ranges: usize,
    bytes: usize,
}

impl ProgramStats {
    /// Number of expanded instructions including the terminal match.
    pub const fn states(&self) -> usize {
        self.states
    }

    /// Number of bracket classes and standalone shorthand atoms in the source.
    /// Includes classes inside `{0}`; quantifier expansion and bracket contents
    /// never multiply this count. This is separate from interned, live payloads.
    pub const fn source_classes(&self) -> usize {
        self.source_classes
    }

    /// Number of physical syntax-class entries; repetitions reuse the same ranges.
    pub const fn classes(&self) -> usize {
        self.classes
    }

    /// Number of normalized, stored scalar intervals.
    pub const fn ranges(&self) -> usize {
        self.ranges
    }

    /// Total payload in the issued program requests; excludes allocator metadata.
    pub const fn requested_bytes(&self) -> usize {
        self.bytes
    }
}

/// Immutable program. Each reader supplies separate mutable search scratch.
pub struct Regex<'a, A: Release + ?Sized> {
    code: Vec<Inst, &'a A>,
    ranges: Vec<(u32, u32), &'a A>,
    names: Vec<u8, &'a A>,
    table: Vec<(u32, u32), &'a A>,
    captures: usize,
    stats: ProgramStats,
    search_plan: SearchPlan,
}

impl<'a, A: Release + ?Sized> Regex<'a, A> {
    /// Compile borrowed UTF-8 into the program domain, returning all temporary owners before return.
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
        let (code, search_plan) = Emitter::emit(&tree, root, allocator, temporary, &mut meter)?;
        let captures = tree.groups().checked_add(1).ok_or(CompileError::Size)?;
        if let Some((mode, max_bytes)) = limits.required_scratch() {
            let requested_bytes = ScratchLayout::new(
                code.len(),
                search_plan.consumers(),
                search_plan.splits(),
                captures,
                mode,
            )
            .map_err(|_| CompileError::Size)?
            .requested_bytes();
            if requested_bytes > max_bytes {
                return Err(CompileError::ScratchLimit {
                    mode,
                    requested_bytes,
                    max_bytes,
                });
            }
        }
        meter.tick(tree.ranges().len())?;
        let ranges = Meter::exact_copy(tree.ranges(), allocator)?;
        let (names, table) = tree.publish_names(pattern, allocator, &mut meter)?;
        let bytes = code
            .requested_bytes()
            .checked_add(ranges.requested_bytes())
            .and_then(|n| n.checked_add(names.requested_bytes()))
            .and_then(|n| n.checked_add(table.requested_bytes()))
            .ok_or(CompileError::Size)?;
        let stats = ProgramStats {
            states: code.len(),
            classes: tree.classes(),
            source_classes: tree.source_classes(),
            ranges: ranges.len(),
            bytes,
        };
        Ok(Self {
            code,
            ranges,
            names,
            table,
            captures,
            stats,
            search_plan,
        })
    }

    /// Includes group zero (the entire match).
    pub const fn capture_count(&self) -> usize {
        self.captures
    }

    /// Look up a named group by exact, case-sensitive ASCII bytes.
    pub fn capture_index(&self, name: &str) -> Option<usize> {
        let mut lo = 0;
        let mut hi = self.table.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.name_bytes(mid).cmp(name.as_bytes()) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(self.table[mid].1 as usize),
            }
        }
        None
    }

    fn name_bytes(&self, row: usize) -> &[u8] {
        let start = row.checked_sub(1).map_or(0, |i| self.table[i].0);
        &self.names[start as usize..self.table[row].0 as usize]
    }

    /// Return the name of a group by source-order index, or None for anonymous/out-of-range groups.
    /// This reverse lookup is linear in the number of named groups.
    pub fn group_name(&self, group: usize) -> Option<&str> {
        let row = self
            .table
            .iter()
            .position(|&(_, id)| id as usize == group)?;
        from_utf8(self.name_bytes(row)).ok()
    }

    /// Names in capture group order (group zero is unnamed), without allocating.
    pub fn capture_names(
        &self,
    ) -> impl DoubleEndedIterator<Item = Option<&str>> + ExactSizeIterator {
        (0..self.capture_count()).map(|i| self.group_name(i))
    }

    /// Inspect the geometry of this published program.
    pub const fn stats(&self) -> ProgramStats {
        self.stats
    }

    pub(crate) const fn search_plan(&self) -> SearchPlan {
        self.search_plan
    }

    pub(crate) fn code(&self) -> &[Inst] {
        &self.code
    }

    pub(crate) fn ranges(&self, r: Range<usize>) -> &[(u32, u32)] {
        &self.ranges[r]
    }
}

impl<A: Release + ?Sized> Regex<'_, A> {
    /// Compute checked working storage for one concurrent search.
    pub fn scratch_layout(&self, mode: Mode) -> Result<ScratchLayout, PrepareError> {
        ScratchLayout::new(
            self.code().len(),
            self.search_plan.consumers(),
            self.search_plan.splits(),
            self.capture_count(),
            mode,
        )
    }
}

/// A UTF-8 text and absolute starting byte; checked when the search begins.
#[derive(Clone, Copy, Debug)]
pub struct SearchInput<'a> {
    text: &'a str,
    start: usize,
}

impl<'a> SearchInput<'a> {
    /// Set an absolute byte start without rebasing text anchors; validation happens on search.
    pub const fn at(text: &'a str, start: usize) -> Self {
        Self { text, start }
    }

    /// Return the complete original text.
    pub const fn text(self) -> &'a str {
        self.text
    }

    /// Return the requested byte boundary.
    pub const fn start(self) -> usize {
        self.start
    }
}

impl<'p, P: Release + ?Sized> Regex<'p, P> {
    /// Test existence; a successful predicate need not locate the winning span.
    pub fn try_is_match<S: Release + ?Sized>(
        &self,
        text: &str,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
    ) -> Result<bool, SearchError> {
        self.try_is_match_at(SearchInput::at(text, 0), scratch, work)
    }

    /// Test existence from the specified absolute boundary of the original text.
    pub fn try_is_match_at<S: Release + ?Sized>(
        &self,
        input: SearchInput<'_>,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
    ) -> Result<bool, SearchError> {
        Ok(scratch.run(self, input, work, Goal::Exists)?.is_some())
    }

    /// Find the leftmost-first match in the text.
    pub fn try_find<S: Release + ?Sized>(
        &self,
        text: &str,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
    ) -> Result<Option<Range<usize>>, SearchError> {
        self.try_find_at(SearchInput::at(text, 0), scratch, work)
    }

    /// Find the leftmost-first match at or after an absolute UTF-8 boundary.
    pub fn try_find_at<S: Release + ?Sized>(
        &self,
        input: SearchInput<'_>,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
    ) -> Result<Option<Range<usize>>, SearchError> {
        scratch.run(self, input, work, Goal::Span)
    }

    /// Write captures from the leftmost-first search of the whole text.
    pub fn try_captures<S: Release + ?Sized>(
        &self,
        text: &str,
        scratch: &mut Scratch<'_, S>,
        work: &mut Work,
        out: &mut [Option<Range<usize>>],
    ) -> Result<bool, SearchError> {
        self.try_captures_at(SearchInput::at(text, 0), scratch, work, out)
    }

    /// Commit capture_count slots on success or clear them on a miss; errors leave all slots intact.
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

    /// Start a restartable enumeration, binding the program and the whole input.
    pub fn find_cursor<'q>(
        &'q self,
        input: SearchInput<'q>,
    ) -> Result<FindCursor<'q, 'p, P>, SearchError> {
        FindCursor::new(self, input)
    }

    /// Iterate non-overlapping matches with one shared work budget, including a possible final empty match.
    pub fn try_find_iter<'q, 's, S: Release + ?Sized>(
        &'q self,
        text: &'q str,
        scratch: &'q mut Scratch<'s, S>,
        work: &'q mut Work,
    ) -> FindIter<'q, 'p, 's, P, S> {
        FindIter::new(self, text, scratch, work)
    }
}
