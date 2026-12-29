use allocx_core::{BudgetError, ReserveError};

#[cfg(feature = "simd")]
use allocx_simd::Engine;

#[cfg(feature = "tpht-chained")]
use {
    crate::{map::HashMap, set::HashSet},
    allocx_core::Unmetered,
};

const BUCKET: usize = 127;

/// Two requests in a mutable batch resolved to the same live entry.
/// Both fields are zero-based input positions, never storage indices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DuplicateHit {
    /// Position of the original request.
    pub first: usize,
    /// Earliest position repeating a hit.
    pub second: usize,
}

/// A failed explicit capacity operation. Only the table's own rebuild
/// admission exposes a precise budget axis; a refusal by the allocation
/// endpoint remains an ordinary allocation error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RebuildError {
    /// Rebuild-port refusal before asking the allocator for any new block.
    Budget(BudgetError),
    /// Layout, capacity, migration or allocator error.
    Reserve(ReserveError),
}

/// Not re-exported: only this crate may select a representation.
pub trait Sealed<K> {
    /// Inverse slack; zero denotes grouped probing.
    const SLACK: usize;
    /// Number of target keys per head.
    const PER_HEAD: usize;

    /// Optional process initialization at the first successful construction.
    #[cfg(feature = "simd")]
    fn initialize() {}
}

/// Sealed algorithm selection. External implementations cannot change table invariants.
pub trait Backend<K>: Sealed<K> {}

/// Fixed groups of 16 control bytes with triangular group probing.
pub struct Swiss;

/// Experiment geometry: 97.5% rather than 95%, and one head per key rather than four.
#[cfg(feature = "tpht-chained")]
pub struct ChainedConfig<const DENSE: bool, const SHORT: bool>;

/// Experimental full-key tiny-pointer chains for u32/u64.
#[cfg(feature = "tpht-chained")]
pub type TphtChained = ChainedConfig<true, false>;
/// A map with the experimental tiny-pointer chain backend.
#[cfg(feature = "tpht-chained")]
pub type ChainedMap<K, V, A, S, P = Unmetered> = HashMap<K, V, A, S, TphtChained, P>;
/// A set with the experimental tiny-pointer chain backend.
#[cfg(feature = "tpht-chained")]
pub type ChainedSet<K, A, S, P = Unmetered> = HashSet<K, A, S, TphtChained, P>;

/// Structural observations. Byte counts include alignment but not the table object.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Diagnostics {
    /// Physical slots, including empty ones.
    pub slots: usize,
    /// Current backing request (not peak usage).
    pub bytes: usize,
    /// Swiss tombstones.
    pub deleted: usize,
    /// Number of Chained heads.
    pub heads: usize,
    /// Active overflow elements.
    pub spills: usize,
    /// Overflow placements since the last rebuild or clear (saturates).
    pub spill_placements: usize,
    /// Heads that might require a pool scan on miss.
    pub marked_heads: usize,
    /// Longest reachable regular chain.
    pub longest_chain: usize,
}

impl<K> Sealed<K> for Swiss {
    const SLACK: usize = 0;
    const PER_HEAD: usize = 0;

    #[cfg(feature = "simd")]
    #[inline]
    fn initialize() {
        Engine::ensure_auto_initialized();
    }
}

impl<K> Backend<K> for Swiss {}

#[cfg(feature = "tpht-chained")]
impl<const D: bool, const S: bool> Sealed<u32> for ChainedConfig<D, S> {
    const SLACK: usize = if D { 40 } else { 20 };
    const PER_HEAD: usize = if S { 1 } else { 4 };
}

#[cfg(feature = "tpht-chained")]
impl<const D: bool, const S: bool> Sealed<u64> for ChainedConfig<D, S> {
    const SLACK: usize = if D { 40 } else { 20 };
    const PER_HEAD: usize = if S { 1 } else { 4 };
}

#[cfg(feature = "tpht-chained")]
impl<const D: bool, const S: bool> Backend<u32> for ChainedConfig<D, S> {}

#[cfg(feature = "tpht-chained")]
impl<const D: bool, const S: bool> Backend<u64> for ChainedConfig<D, S> {}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(crate) struct Geometry {
    slots: usize,
    heads: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct Hit {
    pub(crate) slot: usize,
    #[cfg(feature = "tpht-chained")]
    pub(crate) edge: usize,
}

// A physical slot is strictly below a usize slot count, even for ZSTs.
// Unlike a narrow migration index, this word can represent absence too.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct BatchSlot(usize);

impl BatchSlot {
    #[inline]
    pub(crate) fn new(hit: Option<Hit>) -> Self {
        Self(hit.map_or(usize::MAX, |h| h.slot))
    }

    #[inline]
    pub(crate) fn index(self) -> Option<usize> {
        (self.0 != usize::MAX).then_some(self.0)
    }

    #[inline]
    pub(crate) fn validate(slots: &[Self], check_live: impl Fn(usize)) -> Result<(), DuplicateHit> {
        let mut seen = 0usize;
        for (second, &slot) in slots.iter().enumerate() {
            if let Some(i) = slot.index() {
                check_live(i);
                // Distinct slots can share a bit. Only an exact comparison
                // may reject a batch; a clear bit rules out a duplicate.
                let bit = 1usize.rotate_left(i as u32);
                if seen & bit != 0
                    && let Some(first) = slots[..second].iter().position(|&prev| prev == slot)
                {
                    return Err(DuplicateHit { first, second });
                }
                seen |= bit;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Search {
    Occupied(Hit),
    // Swiss target slot or Chained tail edge; valid only until a table edit.
    Vacant(usize),
}

#[derive(Default)]
pub(crate) struct Cursor {
    pub(crate) slot: usize,
    #[cfg(feature = "tpht-chained")]
    pub(crate) head: usize,
    #[cfg(feature = "tpht-chained")]
    pub(crate) edge: Option<usize>,
}

impl Geometry {
    #[cfg(feature = "tpht-chained")]
    pub(crate) const fn bucket() -> usize {
        BUCKET
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn swiss_diagnostics(self, bytes: usize, deleted: usize) -> Diagnostics {
        Diagnostics {
            slots: self.slots,
            bytes,
            deleted,
            ..Diagnostics::default()
        }
    }

    pub(crate) fn for_capacity<K, B: Backend<K>>(n: usize) -> Result<Self, ReserveError> {
        let overflow = ReserveError::CapacityOverflow;
        if n == 0 {
            return Ok(Self::default());
        }
        if B::SLACK != 0 {
            let needed = n.checked_add(n.div_ceil(B::SLACK - 1)).ok_or(overflow)?;
            let slots = needed
                .div_ceil(BUCKET)
                .checked_mul(BUCKET)
                .ok_or(overflow)?;
            let limit = slots - slots.div_ceil(B::SLACK);
            let heads = limit
                .div_ceil(B::PER_HEAD)
                .checked_next_power_of_two()
                .ok_or(overflow)?;
            return Ok(Self { slots, heads });
        }
        let groups = n.div_ceil(14).checked_next_power_of_two().ok_or(overflow)?;
        let slots = groups.checked_mul(16).ok_or(overflow)?;
        Ok(Self { slots, heads: 0 })
    }

    pub(crate) fn grouped(self) -> bool {
        self.heads == 0
    }

    pub(crate) fn slots(self) -> usize {
        self.slots
    }

    #[cfg(feature = "tpht-chained")]
    pub(crate) fn heads(self) -> usize {
        self.heads
    }

    pub(crate) fn limit<K, B: Backend<K>>(self, debris: usize) -> usize {
        if self.heads != 0 {
            return self.slots - self.slots.div_ceil(B::SLACK);
        }
        self.slots - self.slots / 8 - debris
    }

    pub(crate) fn meta_len(self) -> Result<usize, ReserveError> {
        if self.heads != 0 {
            return self
                .slots
                .checked_add(self.heads)
                .and_then(|len| len.checked_add(self.slots.div_ceil(8)))
                .and_then(|len| len.checked_add(self.heads.div_ceil(8)))
                .ok_or(ReserveError::CapacityOverflow);
        }
        Ok(self.slots)
    }
}

/// Work observed for one lookup. Counts are logical visits, not cache misses.
#[derive(Default, Debug, Eq, PartialEq)]
pub struct Probe {
    /// Fixed Swiss groups examined.
    pub groups: usize,
    /// Full-key equality checks, including any overflow candidates.
    pub comparisons: usize,
    /// Physical metadata slots visited during a Chained overflow scan.
    pub spill_scan: usize,
}

pub(crate) struct Query<'a, F> {
    matches: F,
    work: Option<&'a mut Probe>,
}

impl<'a, F: FnMut(usize) -> bool> Query<'a, F> {
    pub(crate) fn new(matches: F, work: Option<&'a mut Probe>) -> Self {
        Self { matches, work }
    }

    pub(crate) fn group(&mut self) {
        if let Some(p) = &mut self.work {
            p.groups += 1;
        }
    }

    pub(crate) fn eq(&mut self, i: usize) -> bool {
        if let Some(p) = &mut self.work {
            p.comparisons += 1;
        }
        (self.matches)(i)
    }

    #[cfg(feature = "tpht-chained")]
    pub(crate) fn scan(&mut self) {
        if let Some(p) = &mut self.work {
            p.spill_scan += 1;
        }
    }
}

impl RebuildError {
    /// Maps to the same error as the ordinary capacity operation.
    pub const fn reserve_error(self) -> ReserveError {
        match self {
            Self::Budget(error) => ReserveError::Alloc(error.alloc_error()),
            Self::Reserve(error) => error,
        }
    }
}

impl From<ReserveError> for RebuildError {
    fn from(error: ReserveError) -> Self {
        Self::Reserve(error)
    }
}
