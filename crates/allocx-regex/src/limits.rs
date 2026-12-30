use crate::scratch::Mode;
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
    /// Logical compiler work, including class sorting, range scans and program setup.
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

impl Display for Fault {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EmptyBranch => "an alternative is missing an operand",
            Self::UnclosedGroup => "missing closing parenthesis",
            Self::UnmatchedGroup => "closing parenthesis has no matching opening parenthesis",
            Self::UnclosedClass => "missing closing class bracket",
            Self::InvalidRange => "invalid character-class range",
            Self::EmptyClass => "character class contains no items",
            Self::BadEscape => "incomplete or invalid escape",
            Self::BadRepeat => "invalid repetition or repeat bounds",
            Self::InvalidName => "capture name must be a non-empty ASCII identifier",
            Self::DuplicateName => "duplicate capture name",
            Self::MissingOperand => "repetition has no unquantified operand",
            Self::QuantifiedAssertion => "an assertion cannot be quantified directly",
        })
    }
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
    /// The explicitly required query mode would exceed its per-reader byte ceiling.
    ScratchLimit {
        /// Query mode that the compiled program was required to admit.
        mode: Mode,
        /// Checked payload length that one reader would need.
        requested_bytes: usize,
        /// Inclusive caller ceiling.
        max_bytes: usize,
    },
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
    /// The program's scratch layout for this mode exceeds the addressable range.
    Size,
    /// The prepared mode or array geometry cannot serve this program.
    ScratchTooSmall,
    /// Fewer capture output slots than groups including group zero.
    OutputTooSmall,
    /// The shared logical work counter cannot pay for the next step.
    WorkLimit,
}

impl Display for CompileError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(reason, span) => write!(
                f,
                "regex syntax error ({reason}) at bytes {}..{}",
                span.start, span.end
            ),
            Self::Unsupported(span) => write!(
                f,
                "unsupported regex construct at bytes {}..{}",
                span.start, span.end
            ),
            Self::Limit(resource) => write!(f, "regex compilation exceeded its {resource:?} limit"),
            Self::ScratchLimit {
                mode,
                requested_bytes,
                max_bytes,
            } => write!(
                f,
                "{mode:?} queries require {requested_bytes} scratch bytes; limit is {max_bytes}"
            ),
            Self::Size => {
                f.write_str("regex program or compiler storage exceeds its representable size")
            }
            Self::Storage(stage, source) => write!(f, "cannot reserve {stage:?} storage: {source}"),
        }
    }
}

impl Error for CompileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Storage(_, source) => Some(source),
            _ => None,
        }
    }
}

impl Display for PrepareError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size => f.write_str("regex scratch geometry is not addressable"),
            Self::Limit => f.write_str("regex scratch request exceeds the per-reader byte limit"),
            Self::Storage(source) => write!(f, "cannot reserve regex scratch: {source}"),
        }
    }
}

impl Error for PrepareError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Storage(source) => Some(source),
            _ => None,
        }
    }
}

impl Display for SearchError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidStart => "regex search must start at an in-range UTF-8 boundary",
            Self::Size => "this query requires a scratch layout larger than the address space",
            Self::ScratchTooSmall => "prepared scratch cannot serve this query mode and geometry",
            Self::OutputTooSmall => "capture output has fewer slots than the program's group count",
            Self::WorkLimit => "regex search exhausted its logical work budget",
        })
    }
}

impl Error for SearchError {}

/// Inclusive per-reader working-storage ceiling, independent of allocator availability.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrepareLimits(usize);

impl PrepareLimits {
    /// Permit a checked scratch layout up to this many requested bytes.
    pub const fn with_max_bytes(max_bytes: usize) -> Self {
        Self(max_bytes)
    }

    /// Inclusive checked payload ceiling.
    pub const fn max_bytes(self) -> usize {
        self.0
    }
}

impl Default for PrepareLimits {
    fn default() -> Self {
        Self(64 << 20)
    }
}

impl From<usize> for PrepareLimits {
    fn from(value: usize) -> Self {
        Self::with_max_bytes(value)
    }
}

/// Independent structure and work limits. No limit is inferred from a grant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompileLimits {
    pattern_bytes: usize,
    depth: usize,
    nodes: usize,
    states: usize,
    ranges: usize,
    repeat: usize,
    groups: usize,
    name_bytes: usize,
    temporary_bytes: usize,
    compile_work: usize,
    required_scratch: Option<(Mode, usize)>,
}

impl Default for CompileLimits {
    fn default() -> Self {
        Self {
            pattern_bytes: 65_536,
            depth: 1_024,
            nodes: 65_536,
            states: 131_072,
            ranges: 16_384,
            repeat: 4_096,
            groups: 256,
            name_bytes: 8_192,
            temporary_bytes: 16 << 20,
            compile_work: 8 << 20,
            required_scratch: None,
        }
    }
}

impl CompileLimits {
    /// Return a configuration with just this ceiling replaced.
    pub const fn with(mut self, key: Limit, max: usize) -> Self {
        match key {
            Limit::PatternBytes => self.pattern_bytes = max,
            Limit::Depth => self.depth = max,
            Limit::Nodes => self.nodes = max,
            Limit::States => self.states = max,
            Limit::Ranges => self.ranges = max,
            Limit::Repeat => self.repeat = max,
            Limit::Groups => self.groups = max,
            Limit::NameBytes => self.name_bytes = max,
            Limit::TemporaryBytes => self.temporary_bytes = max,
            Limit::CompileWork => self.compile_work = max,
        }
        self
    }

    /// Return the configured inclusive ceiling.
    pub const fn get(self, key: Limit) -> usize {
        match key {
            Limit::PatternBytes => self.pattern_bytes,
            Limit::Depth => self.depth,
            Limit::Nodes => self.nodes,
            Limit::States => self.states,
            Limit::Ranges => self.ranges,
            Limit::Repeat => self.repeat,
            Limit::Groups => self.groups,
            Limit::NameBytes => self.name_bytes,
            Limit::TemporaryBytes => self.temporary_bytes,
            Limit::CompileWork => self.compile_work,
        }
    }

    /// Only publish programs whose requested scratch for this mode fits the byte ceiling.
    /// This checks geometry, not the availability of a particular query allocation domain.
    pub const fn require_scratch(mut self, mode: Mode, max_bytes: usize) -> Self {
        self.required_scratch = Some((mode, max_bytes));
        self
    }

    pub(crate) const fn required_scratch(self) -> Option<(Mode, usize)> {
        self.required_scratch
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
/// A failed debit does not refund earlier work. Constructing a new budget is explicit.
/// A budget cannot be copied to duplicate its balance:
/// ```compile_fail
/// use allocx_regex::Work;
/// fn copy<T: Copy>(value: T) -> (T,T) { (value,value) }
/// let _ = copy(Work::new(10));
/// ```
#[derive(Debug, Eq, PartialEq)]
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

    /// Add units without wrapping. On overflow the previous balance is unchanged.
    pub fn try_replenish(&mut self, units: usize) -> bool {
        if let Some(balance) = self.0.checked_add(units) {
            self.0 = balance;
            true
        } else {
            false
        }
    }

    pub(crate) fn debit(&mut self, n: usize) -> Result<(), SearchError> {
        self.0 = self.0.checked_sub(n).ok_or(SearchError::WorkLimit)?;
        Ok(())
    }
}
