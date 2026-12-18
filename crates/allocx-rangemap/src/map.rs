use core::{
    cmp::{Ordering, max, min},
    iter::FusedIterator,
    ops::{
        Bound::{Excluded, Included, Unbounded},
        Range,
    },
};

use allocx_btree::{BPlus, BTreeMap, Range as TreeRange, RunEditError};
use allocx_core::{AllocatorAware, NewIn, Release, ReserveError};

struct Segment<K, V> {
    end: K,
    value: V,
}

/// A canonical, single-valued map, ordered by increasing start.
/// Keys and value equivalence must remain stable while stored.
/// A segment is nonempty; gaps remain unmapped, and the end is excluded.
pub struct RangeMap<K, V, A: Release> {
    tree: BTreeMap<K, Segment<K, V>, A>,
}

impl<K, V, A: Release> RangeMap<K, V, A> {
    /// Empty without allocating. No implicit global allocator is used.
    pub fn new_in(allocator: A) -> Self {
        Self {
            tree: BTreeMap::new_in(allocator),
        }
    }

    /// Original allocation domain.
    pub const fn allocator(&self) -> &A {
        self.tree.allocator()
    }

    /// Number of stored intervals, not the number of points they cover.
    pub const fn segment_count(&self) -> usize {
        self.tree.len()
    }

    /// Whether all points are unmapped.
    pub const fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }
}

impl<K, V, A: Release> AllocatorAware for RangeMap<K, V, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K, V, A: Release> NewIn for RangeMap<K, V, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

/// Reversed query; equal query endpoints instead denote an empty interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidBounds;

/// Why an edit could not be committed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum EditCause {
    /// Empty or reversed write interval.
    InvalidBounds,
    /// The caller's comparison/clone semantics did not produce an ordered edit.
    InconsistentOrder,
    /// Insufficient resources; the previous map is intact.
    Reserve(ReserveError),
}

/// Rejected edit, preserving the exact original owned inputs, not clones.
#[derive(Debug)]
pub struct EditError<I> {
    cause: EditCause,
    input: I,
}

impl<I> EditError<I> {
    fn new(cause: EditCause, input: I) -> Self {
        Self { cause, input }
    }

    /// Reason for the failure.
    pub const fn cause(&self) -> EditCause {
        self.cause
    }

    /// Recovers the original inputs.
    pub fn into_input(self) -> I {
        self.input
    }

    pub(crate) fn map_input<J>(self, f: impl FnOnce(I) -> J) -> EditError<J> {
        EditError::new(self.cause, f(self.input))
    }
}

type Pair<K, V> = (K, Segment<K, V>);

struct Plan<K, V> {
    old: Range<usize>,
    left: Option<Pair<K, V>>,
    right: Option<Pair<K, V>>,
    merged_start: Option<K>,
    merged_end: Option<K>,
}

impl From<RunEditError> for EditCause {
    fn from(error: RunEditError) -> Self {
        match error {
            RunEditError::Reserve(e) => Self::Reserve(e),
            _ => Self::InconsistentOrder,
        }
    }
}

impl<K: Ord + Clone, V: Clone, A: Release> RangeMap<K, V, A> {
    // The only cloned old values are residuals that survive a cut. Counts refer
    // to the physical iteration, independent of a user's ordering implementation.
    fn plan(&self, range: &Range<K>, same: impl Fn(&V) -> bool) -> Plan<K, V> {
        let mut plan = Plan {
            old: 0..0,
            left: None,
            right: None,
            merged_start: None,
            merged_end: None,
        };
        let mut first = None;
        let mut last = None;
        for (i, (start, seg)) in self.tree.iter().enumerate() {
            if start > &range.end {
                break;
            }
            if seg.end < range.start {
                continue;
            }
            if (seg.end == range.start || start == &range.end) && !same(&seg.value) {
                continue;
            }
            first.get_or_insert((i, (start, seg)));
            last = Some((i, (start, seg)));
        }
        if let (Some((a, (start, seg))), Some((b, (_, tail)))) = (first, last) {
            plan.old = a..b + 1;
            if start < &range.start {
                if same(&seg.value) {
                    plan.merged_start = Some(start.clone());
                } else {
                    plan.left = Some((
                        start.clone(),
                        Segment {
                            end: range.start.clone(),
                            value: seg.value.clone(),
                        },
                    ));
                }
            }
            if tail.end > range.end {
                if same(&tail.value) {
                    plan.merged_end = Some(tail.end.clone());
                } else {
                    plan.right = Some((
                        range.end.clone(),
                        Segment {
                            end: tail.end.clone(),
                            value: tail.value.clone(),
                        },
                    ));
                }
            }
        }
        plan
    }

    /// Erases a nonempty interval. An allocation failure (including splitting
    /// one segment into two) preserves the map and the original endpoints.
    pub fn try_erase(&mut self, range: Range<K>) -> Result<(), EditError<Range<K>>> {
        if range.start >= range.end {
            return Err(EditError::new(EditCause::InvalidBounds, range));
        }
        let Ok(mut hits) = self.overlapping(&range.start..&range.end) else {
            return Err(EditError::new(EditCause::InconsistentOrder, range));
        };
        let Some(first) = hits.next() else {
            return Ok(());
        };
        if first.start >= &range.start && first.end_exclusive <= &range.end && hits.next().is_none()
        {
            let key = first.start.clone();
            self.tree.remove_entry(&key);
            return Ok(());
        }
        let Plan {
            old, left, right, ..
        } = self.plan(&range, |_| false);
        let mut slots = [left, right];
        if slots[0].is_none() {
            slots.swap(0, 1);
        }
        let n = slots.iter().take_while(|s| s.is_some()).count();
        self.tree
            .try_replace_sorted_run(old, &mut slots[..n])
            .map_err(|e| EditError::new(e.into(), range))
    }
}

impl<K: Ord + Clone, V: Eq + Clone, A: Release> RangeMap<K, V, A> {
    /// Assigns the value throughout a nonempty interval. Equal neighbors
    /// coalesce. Ordinary failure returns the original range and value before
    /// changing the map. User destructors execute after commit, not as errors.
    pub fn try_assign(
        &mut self,
        range: Range<K>,
        value: V,
    ) -> Result<(), EditError<(Range<K>, V)>> {
        if range.start >= range.end {
            return Err(EditError::new(EditCause::InvalidBounds, (range, value)));
        }
        // Avoid a rank walk and a rebuild on disjoint sparse insertions.
        let left = self
            .tree
            .try_range((Unbounded, Included(&range.start)))
            .ok()
            .and_then(|mut it| it.next_back());
        if let Some((_, s)) = left
            && s.end >= range.end
            && s.value == value
        {
            return Ok(());
        }
        let left_joins = left.is_some_and(|(_, s)| {
            s.end > range.start || (s.end == range.start && s.value == value)
        });
        let right = self
            .tree
            .try_range((Excluded(&range.start), Unbounded))
            .ok()
            .and_then(|mut it| it.next());
        let right_joins =
            right.is_some_and(|(k, s)| k < &range.end || (k == &range.end && s.value == value));
        if !left_joins && !right_joins {
            return self
                .tree
                .try_insert(
                    range.start,
                    Segment {
                        end: range.end,
                        value,
                    },
                )
                .map(|_| ())
                .map_err(|e| {
                    let cause = EditCause::Reserve(e.error());
                    let (lo, s) = e.into_inputs();
                    EditError::new(cause, (lo..s.end, s.value))
                });
        }
        let Plan {
            old,
            left,
            right,
            merged_start,
            merged_end,
        } = self.plan(&range, |v| v == &value);
        // Keep merged-away original endpoints; otherwise their only owner is
        // the middle input slot, which the tree returns intact on Err.
        let mut lo = Some(range.start);
        let mut hi = Some(range.end);
        let start = merged_start
            .or_else(|| lo.take())
            .expect("original start retained");
        let end = merged_end
            .or_else(|| hi.take())
            .expect("original end retained");
        let mid = usize::from(left.is_some());
        let count = mid + 1 + usize::from(right.is_some());
        let mut slots = [left, None, right];
        if mid == 0 {
            slots.swap(1, 2);
        }
        slots[mid] = Some((start, Segment { end, value }));
        match self.tree.try_replace_sorted_run(old, &mut slots[..count]) {
            Ok(()) => Ok(()),
            Err(cause) => {
                let (start, seg) = slots[mid].take().expect("failed run preserves each input");
                Err(EditError::new(
                    cause.into(),
                    (lo.unwrap_or(start)..hi.unwrap_or(seg.end), seg.value),
                ))
            }
        }
    }
}

/// Borrowed original full segment. The end does not belong to the segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentRef<'a, K, V> {
    /// Inclusive start.
    pub start: &'a K,
    /// Exclusive end.
    pub end_exclusive: &'a K,
    /// Associated value.
    pub value: &'a V,
}

/// Full segments intersecting a query, in start order.
pub struct Overlapping<'a, K, V> {
    predecessor: Option<SegmentRef<'a, K, V>>,
    starts: Option<TreeRange<'a, K, Segment<K, V>, BPlus>>,
}

/// Maximal uncovered subranges, clipped to the supplied window.
pub struct Gaps<'a, K, V> {
    remaining: Overlapping<'a, K, V>,
    cursor: Option<&'a K>,
    end: &'a K,
}

fn view<'a, K, V>((start, seg): (&'a K, &'a Segment<K, V>)) -> SegmentRef<'a, K, V> {
    SegmentRef {
        start,
        end_exclusive: &seg.end,
        value: &seg.value,
    }
}

impl<K, V, A: Release> RangeMap<K, V, A> {
    /// Visits complete segments with no copied keys.
    pub fn segments(
        &self,
    ) -> impl DoubleEndedIterator<Item = SegmentRef<'_, K, V>> + ExactSizeIterator + FusedIterator
    {
        self.tree.iter().map(view)
    }
}

impl<K: Ord, V, A: Release> RangeMap<K, V, A> {
    /// A predecessor lookup followed by an exclusive-end check.
    pub fn segment_at(&self, point: &K) -> Option<SegmentRef<'_, K, V>> {
        let found = self
            .tree
            .try_range((Unbounded, Included(point)))
            .ok()?
            .next_back()
            .map(view)?;
        (point < found.end_exclusive).then_some(found)
    }

    /// Value at the point, without cloning either endpoint.
    pub fn value_at(&self, point: &K) -> Option<&V> {
        self.segment_at(point).map(|s| s.value)
    }

    /// Returns complete segments, not clipped intersections.
    pub fn overlapping(&self, query: Range<&K>) -> Result<Overlapping<'_, K, V>, InvalidBounds> {
        match query.start.cmp(query.end) {
            Ordering::Greater => Err(InvalidBounds),
            Ordering::Equal => Ok(Overlapping {
                predecessor: None,
                starts: None,
            }),
            Ordering::Less => {
                let predecessor = self
                    .tree
                    .try_range((Unbounded, Excluded(query.start)))
                    .map_err(|_| InvalidBounds)?
                    .next_back()
                    .map(view)
                    .filter(|s| s.end_exclusive > query.start);
                let starts = self
                    .tree
                    .try_range((Included(query.start), Excluded(query.end)))
                    .map_err(|_| InvalidBounds)?;
                Ok(Overlapping {
                    predecessor,
                    starts: Some(starts),
                })
            }
        }
    }

    /// Whether at least one covered point intersects the non-reversed window.
    pub fn intersects(&self, query: Range<&K>) -> Result<bool, InvalidBounds> {
        Ok(self.overlapping(query)?.next().is_some())
    }

    /// Borrow maximal gaps in the bounded window. Empty windows have no gaps.
    /// Both the window endpoints and this map must outlive the resulting borrows.
    ///
    /// ```compile_fail
    /// use allocx_core::Release;
    /// use allocx_rangemap::RangeMap;
    /// use core::ops::Range;
    /// fn escape<A: Release>(map: &RangeMap<i32, (), A>) -> Range<&i32> {
    ///     let (start, end) = (0, 3);
    ///     map.gaps_within(&start..&end).unwrap().next().unwrap()
    /// }
    /// ```
    pub fn gaps_within<'a>(&'a self, query: Range<&'a K>) -> Result<Gaps<'a, K, V>, InvalidBounds> {
        Ok(Gaps {
            remaining: self.overlapping(query.clone())?,
            cursor: Some(query.start),
            end: query.end,
        })
    }
}

impl<'a, K, V> Iterator for Overlapping<'a, K, V> {
    type Item = SegmentRef<'a, K, V>;

    fn next(&mut self) -> Option<Self::Item> {
        self.predecessor
            .take()
            .or_else(|| self.starts.as_mut()?.next().map(view))
    }
}

impl<K, V> FusedIterator for Overlapping<'_, K, V> {}

impl<'a, K: Ord, V> Iterator for Gaps<'a, K, V> {
    type Item = Range<&'a K>;

    fn next(&mut self) -> Option<Self::Item> {
        // A query endpoint can legally use interior mutability. Once no range
        // remains we must never call its comparator again or resurrect the iterator.
        while let Some(lo) = self.cursor.take() {
            if lo >= self.end {
                return None;
            }
            if let Some(s) = self.remaining.next() {
                self.cursor = Some(min(self.end, max(lo, s.end_exclusive)));
                let hi = min(self.end, s.start);
                if lo < hi {
                    return Some(lo..hi);
                }
            } else {
                return Some(lo..self.end);
            }
        }
        None
    }
}

impl<K: Ord, V> FusedIterator for Gaps<'_, K, V> {}
