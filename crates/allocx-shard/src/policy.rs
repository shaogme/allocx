use core::{
    error::Error,
    fmt::{self, Debug, Display, Formatter},
};

use allocx_core::AllocRequest;

#[cfg(feature = "owner-table")]
use allocx_core::BudgetError;

/// A placement preference, never a source of ownership evidence.
///
/// Called once for a new root allocation, before any shard resources are
/// acquired. A dynamic hint is reduced modulo the number of shards. No
/// callback is invoked to release a block. Hints should not allocate,
/// unwind, or re-enter the allocator. A panic propagates to the caller.
pub trait HomeHint {
    /// Returns a worker, CPU or other caller-defined placement hint.
    fn hint(&self, request: AllocRequest) -> usize;

    /// Rejects incompatible configurations at construction. Implementations
    /// need not validate dynamic hints: the allocator always bounds them.
    fn accepts(&self, _count: usize) -> bool {
        true
    }
}

/// A deterministic default. Use explicit lanes to spread calls across shards.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FixedHome(usize);

impl FixedHome {
    /// Selects a fixed index, checked when constructing the allocator.
    pub const fn new(index: usize) -> Self {
        Self(index)
    }
}

impl HomeHint for FixedHome {
    #[inline]
    fn hint(&self, _: AllocRequest) -> usize {
        self.0
    }

    fn accepts(&self, count: usize) -> bool {
        self.0 < count
    }
}

/// Bounds the number of endpoint attempts, not their latency.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ProbePolicy {
    /// Never leave the selected shard.
    #[default]
    OnlyHome,
    /// Probe successive shards in ring order only for pure exhaustion.
    ProbeExhausted {
        /// Total attempts, including the preferred shard. Must be in 1..=N.
        attempts: usize,
    },
}

/// A configuration failure detected before publishing the new domain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ConfigError {
    /// At least one endpoint is required.
    Empty,
    /// The supplied placement hint rejected the shard count.
    InvalidHome,
    /// Probe count was zero or exceeded the number of endpoints.
    InvalidAttempts,
    /// An interval was empty or overflowed the address space.
    InvalidWindow(usize),
    /// An interval was out of order or overlapped its predecessor.
    Overlap(usize),
    /// A bucket or directory has no slots, or capacity overflowed.
    #[cfg(feature = "owner-table")]
    InvalidTable,
    /// A directory cannot be rebound while it holds old records.
    #[cfg(feature = "owner-table")]
    OccupiedBucket(usize),
    /// The full directory binding could not be charged to its metadata port.
    #[cfg(feature = "owner-table")]
    TableBudget(BudgetError),
}

impl ProbePolicy {
    pub(crate) fn attempts(self) -> usize {
        match self {
            Self::OnlyHome => 1,
            Self::ProbeExhausted { attempts } => attempts,
        }
    }

    pub(crate) fn check(self, count: usize, home: &impl HomeHint) -> Result<(), ConfigError> {
        if count == 0 {
            return Err(ConfigError::Empty);
        }
        if !(1..=count).contains(&self.attempts()) {
            return Err(ConfigError::InvalidAttempts);
        }
        if !home.accepts(count) {
            return Err(ConfigError::InvalidHome);
        }
        Ok(())
    }
}

/// Failed setup, including the unmodified endpoints and placement strategy.
pub struct BuildError<A, const N: usize, H> {
    cause: ConfigError,
    shards: [A; N],
    home: H,
}

impl<A, const N: usize, H> BuildError<A, N, H> {
    pub(crate) fn new(cause: ConfigError, shards: [A; N], home: H) -> Self {
        Self {
            cause,
            shards,
            home,
        }
    }

    /// Identifies the invalid configuration.
    pub const fn cause(&self) -> ConfigError {
        self.cause
    }

    /// Recovers all owned inputs. Windows and policy are copyable.
    pub fn into_parts(self) -> ([A; N], H) {
        (self.shards, self.home)
    }
}

impl<A, const N: usize, H> Debug for BuildError<A, N, H> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuildError")
            .field("cause", &self.cause)
            .finish_non_exhaustive()
    }
}

impl<A, const N: usize, H> Display for BuildError<A, N, H> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "invalid shard configuration: {:?}", self.cause)
    }
}

impl<A, const N: usize, H> Error for BuildError<A, N, H> {}
