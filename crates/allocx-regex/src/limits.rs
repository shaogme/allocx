use allocx_core::ReserveError;
use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    ops::Range,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Limit {
    PatternBytes,
    Depth,
    Nodes,
    States,
    Ranges,
    Repeat,
    Groups,
    NameBytes,
    TemporaryBytes,
    CompileWork,
}

/// Syntax diagnostics never retain or format the source text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    EmptyBranch,
    UnclosedGroup,
    UnmatchedGroup,
    UnclosedClass,
    InvalidRange,
    EmptyClass,
    BadEscape,
    BadRepeat,
    InvalidName,
    DuplicateName,
    MissingOperand,
    QuantifiedAssertion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageStage {
    Temporary,
    Program,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompileError {
    Syntax(Fault, Range<usize>),
    Unsupported(Range<usize>),
    Limit(Limit),
    Size,
    Storage(StorageStage, ReserveError),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PrepareError {
    Size,
    Limit,
    Storage(ReserveError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchError {
    InvalidStart,
    ScratchTooSmall,
    OutputTooSmall,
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
    pub const fn with(mut self, key: Limit, max: usize) -> Self {
        self.0[key as usize] = max;
        self
    }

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
    pub const fn new(units: usize) -> Self {
        Self(units)
    }

    pub const fn remaining(&self) -> usize {
        self.0
    }

    pub(crate) fn debit(&mut self, n: usize) -> Result<(), SearchError> {
        self.0 = self.0.checked_sub(n).ok_or(SearchError::WorkLimit)?;
        Ok(())
    }
}
