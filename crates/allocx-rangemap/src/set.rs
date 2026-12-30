#[cfg(feature = "serde")]
use crate::map::CanonicalError;
#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use allocx_core::{AllocatorAware, NewIn, Release};
use core::{iter::FusedIterator, ops::Range};

use crate::{EditError, Gaps, InvalidBounds, RangeMap};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{PanicReport, Site};

/// Normalized half-open coverage. Adjacent covered intervals are always joined.
pub struct RangeSet<K, A: Release> {
    map: RangeMap<K, (), A>,
}

impl<K, A: Release> RangeSet<K, A> {
    /// Empty, in an explicit domain.
    pub fn new_in(allocator: A) -> Self {
        Self {
            map: RangeMap::new_in(allocator),
        }
    }

    /// The original allocator.
    pub const fn allocator(&self) -> &A {
        self.map.allocator()
    }

    /// Number of disjoint, non-touching runs.
    pub const fn segment_count(&self) -> usize {
        self.map.segment_count()
    }

    /// Whether the set covers nothing.
    pub const fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Ordered maximal covered intervals.
    pub fn ranges(
        &self,
    ) -> impl DoubleEndedIterator<Item = Range<&K>> + ExactSizeIterator + FusedIterator {
        self.map.segments().map(|s| s.start..s.end_exclusive)
    }
}

impl<K: Ord, A: Release> RangeSet<K, A> {
    /// Point containment; no copying.
    pub fn contains_point(&self, point: &K) -> bool {
        self.map.value_at(point).is_some()
    }

    /// Does the set intersect the query?
    pub fn intersects(&self, query: Range<&K>) -> Result<bool, InvalidBounds> {
        self.map.intersects(query)
    }

    /// Full covered intervals intersecting the window.
    pub fn overlapping(
        &self,
        query: Range<&K>,
    ) -> Result<impl FusedIterator<Item = Range<&K>>, InvalidBounds> {
        Ok(self
            .map
            .overlapping(query)?
            .map(|s| s.start..s.end_exclusive))
    }

    /// Gaps clipped to the window.
    pub fn gaps_within<'a>(
        &'a self,
        query: Range<&'a K>,
    ) -> Result<Gaps<'a, K, ()>, InvalidBounds> {
        self.map.gaps_within(query)
    }
}

impl<K: Ord + Clone, A: Release> RangeSet<K, A> {
    /// Covers all points in the supplied nonempty interval.
    pub fn try_cover(&mut self, range: Range<K>) -> Result<(), EditError<Range<K>>> {
        self.map
            .try_assign(range, ())
            .map_err(|e| e.map_input(|(r, ())| r))
    }

    /// Covers a nonempty half-open interval.
    ///
    /// # Panics
    /// Panics on invalid bounds, inconsistent ordering or reservation failure.
    /// For a recoverable error use [`Self::try_cover`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn cover_or_panic(&mut self, range: Range<K>) {
        PanicReport::or_raise(
            self.try_cover(range),
            const { Site::new("RangeSet::cover_or_panic") },
        )
    }

    /// Removes coverage in the supplied nonempty interval.
    pub fn try_uncover(&mut self, range: Range<K>) -> Result<(), EditError<Range<K>>> {
        self.map.try_erase(range)
    }

    /// Removes coverage in a nonempty half-open interval.
    ///
    /// # Panics
    /// Panics on invalid bounds, inconsistent ordering or reservation failure.
    /// For a recoverable error use [`Self::try_uncover`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn uncover_or_panic(&mut self, range: Range<K>) {
        PanicReport::or_raise(
            self.try_uncover(range),
            const { Site::new("RangeSet::uncover_or_panic") },
        )
    }
}

impl<K, A: Release> AllocatorAware for RangeSet<K, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K, A: Release> NewIn for RangeSet<K, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

#[cfg(feature = "serde")]
impl<K: Ord, A: Release> RangeSet<K, A> {
    pub(super) fn try_append_canonical(&mut self, start: K, end: K) -> Result<(), CanonicalError> {
        self.map.try_append_canonical(start, end, ())
    }
}

#[cfg(feature = "serde")]
impl<K: Serialize, A: Release> Serialize for RangeSet<K, A> {
    fn serialize<Out: Serializer>(&self, s: Out) -> Result<Out::Ok, Out::Error> {
        s.collect_seq(self.ranges().map(|range| (range.start, range.end)))
    }
}
