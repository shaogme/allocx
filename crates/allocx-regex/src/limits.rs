use allocx_core::ReserveError;
use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    ops::Range,
};

/// An independently configurable inclusive compile-time ceiling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Limit {
    /// UTF-8 bytes in the source pattern.
    PatternBytes,
    /// Simultaneously nested parentheses.
    Depth,
    /// Flat syntax nodes, before expansion.
    Nodes,
    /// Final instructions including the terminal match.
    States,
    /// Raw class items or cumulative normalized ranges.
    Ranges,
    /// Maximum explicit repeat bound, not an implicit upper bound for a star.
    Repeat,
    /// Capturing groups, excluding group zero.
    Groups,
    /// Total bytes copied from capture names.
    NameBytes,
    /// Conservatively charged compile-temporary request payload, including resize overlap.
    TemporaryBytes,
    /// Logical compiler work, including range insertion comparisons and register/program setup.
    CompileWork,
}

/// Syntax diagnostics never retain or format the source text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    /// An alternative would be implicitly empty.
    EmptyBranch,
    /// Missing closing parenthesis.
    UnclosedGroup,
    /// A closing parenthesis has no opening group.
    UnmatchedGroup,
    /// Missing closing class bracket.
    UnclosedClass,
    /// Invalid range endpoints or bounds in a class.
    InvalidRange,
    /// A class has no items.
    EmptyClass,
    /// An escape is incomplete.
    BadEscape,
    /// Invalid or inverted repeat bounds.
    BadRepeat,
    /// An empty or non-ASCII-identifier capture name.
    InvalidName,
    /// A named capture repeats an earlier name.
    DuplicateName,
    /// A quantity has no operand or stacks another quantity.
    MissingOperand,
    /// A direct anchor is quantified.
    QuantifiedAssertion,
}

/// Allocation domain whose request was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageStage {
    /// Temporary compiler storage.
    Temporary,
    /// An array owned by the immutable program.
    Program,
}

/// A pattern cannot be published; the input and its allocation domains remain caller-owned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompileError {
    /// Invalid syntax with an absolute, half-open pattern byte span.
    Syntax(Fault, Range<usize>),
    /// An unsupported construct and its pattern byte span.
    Unsupported(Range<usize>),
    /// The caller-specified inclusive limit was exceeded.
    Limit(Limit),
    /// An integer, program or allocation layout was not representable.
    Size,
    /// The failing stage and the original allocator or reserve error.
    Storage(StorageStage, ReserveError),
}

/// Preparing a caller-exclusive workspace failed before a search began.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PrepareError {
    /// The work matrix does not fit the target address space.
    Size,
    /// The requested payload exceeds the caller's byte ceiling.
    Limit,
    /// The exact scratch request failed.
    Storage(ReserveError),
}

/// No capture output is committed when a search fails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchError {
    /// The starting byte is out of range or splits a Unicode scalar.
    InvalidStart,
    /// The prepared mode or array geometry cannot serve this program.
    ScratchTooSmall,
    /// Fewer capture output slots than groups including group zero.
    OutputTooSmall,
    /// The shared logical work counter cannot pay for the next step.
    WorkLimit,
}

impl Display for CompileError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "regex compilation: {self:?}")
    }
}

impl Error for CompileError {}

impl Display for PrepareError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "regex scratch preparation: {self:?}")
    }
}

impl Error for PrepareError {}

impl Display for SearchError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "regex search: {self:?}")
    }
}

impl Error for SearchError {}

/// Independent structure and work limits. No limit is inferred from a grant.
#[derive(Clone, Copy, Debug)]
pub struct CompileLimits([usize; 10]);

impl Default for CompileLimits {
    fn default() -> Self {
        Self([
            65536,
            1024,
            65536,
            131072,
            16384,
            4096,
            256,
            8192,
            16 << 20,
            8 << 20,
        ])
    }
}

impl CompileLimits {
    /// Return a configuration with just this ceiling replaced.
    pub const fn with(mut self, key: Limit, max: usize) -> Self {
        self.0[key as usize] = max;
        self
    }

    /// Return the configured inclusive ceiling.
    pub const fn get(self, key: Limit) -> usize {
        self.0[key as usize]
    }

    pub(crate) fn check(self, key: Limit, n: usize) -> Result<(), CompileError> {
        if n > self.get(key) {
            Err(CompileError::Limit(key))
        } else {
            Ok(())
        }
    }
}

/// Logical work units shared across retries or successive iterator matches.
#[derive(Clone, Copy, Debug)]
pub struct Work(usize);

impl Work {
    /// Create a fresh logical search budget.
    pub const fn new(units: usize) -> Self {
        Self(units)
    }

    /// Return the units not yet consumed.
    pub const fn remaining(&self) -> usize {
        self.0
    }

    pub(crate) fn debit(&mut self, n: usize) -> Result<(), SearchError> {
        self.0 = self.0.checked_sub(n).ok_or(SearchError::WorkLimit)?;
        Ok(())
    }
}
