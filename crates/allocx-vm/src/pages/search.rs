//! Search uses page numbers only. The mapping base is used for its congruence,
//! never converted back into a pointer.
use core::ops::Range;

#[cfg(any(test, feature = "diagnostics"))]
use core::cell::Cell;

/// Cumulative page-index work. First-fit counters do not include separate
/// preflight checks, scans of homogeneous runs, page transitions or OS calls.
/// Refresh counters include construction and placement reset.
#[cfg(any(test, feature = "diagnostics"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PageIndexStats {
    /// Calls to first-fit search.
    pub searches: usize,
    /// Aligned candidates in a jump scan or an indexed leaf / crossing.
    pub candidates: usize,
    /// Flat states inspected by a jump scan.
    pub page_checks: usize,
    /// Bitmap words or summary words checked for a search.
    pub word_checks: usize,
    /// Single-state locators (such as finding the next purgeable page):
    /// Flat page or indexed word / summary checks, separate from first fit.
    pub locator_checks: usize,
    /// Run-tree decisions, including root rejections, not column reads.
    pub tree_nodes: usize,
    /// Runs requests falling back to jump search for an unindexed alignment.
    pub unindexed_alignments: usize,
    /// Base word pairs and summary words processed during writes.
    pub refreshed_words: usize,
    /// Run-tree nodes recomputed.
    pub refreshed_nodes: usize,
    /// At least one observation was lost to counter saturation.
    pub saturated: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Event {
    Search,
    Candidate,
    Page,
    Word,
    Node,
    Locate,
    Fallback,
    RefreshWord,
    RefreshNode,
}

#[derive(Debug, Default)]
pub(crate) struct Work {
    #[cfg(any(test, feature = "diagnostics"))]
    totals: Cell<PageIndexStats>,
}

#[derive(Clone, Copy)]
pub(crate) struct Phase {
    base: usize,
    step: usize,
}

impl Work {
    #[cfg(any(test, feature = "diagnostics"))]
    pub(crate) fn stats(&self) -> PageIndexStats {
        self.totals.get()
    }

    #[inline]
    pub(crate) fn record(&self, event: Event) {
        #[cfg(any(test, feature = "diagnostics"))]
        {
            let mut stats = self.totals.get();
            let counter = match event {
                Event::Search => &mut stats.searches,
                Event::Candidate => &mut stats.candidates,
                Event::Page => &mut stats.page_checks,
                Event::Word => &mut stats.word_checks,
                Event::Node => &mut stats.tree_nodes,
                Event::Locate => &mut stats.locator_checks,
                Event::Fallback => &mut stats.unindexed_alignments,
                Event::RefreshWord => &mut stats.refreshed_words,
                Event::RefreshNode => &mut stats.refreshed_nodes,
            };
            stats.saturated |= *counter == usize::MAX;
            *counter = counter.saturating_add(1);
            self.totals.set(stats);
        }
        #[cfg(not(any(test, feature = "diagnostics")))]
        let _ = event;
    }
}

impl Phase {
    pub(crate) fn new(base: usize, step: usize) -> Self {
        debug_assert!(step.is_power_of_two());
        Self { base, step }
    }

    pub(crate) fn first(self, span: Range<usize>) -> Option<usize> {
        // step divides the wrapping modulus. Masking this difference gives
        // the exact nonnegative distance to the next aligned absolute page.
        let delta = self.base.wrapping_neg().wrapping_sub(span.start) & (self.step - 1);
        if delta < span.len() {
            Some(span.start + delta)
        } else {
            None
        }
    }

    pub(crate) fn fit(self, span: Range<usize>) -> usize {
        let end = span.end;
        self.first(span).map_or(0, |start| end - start)
    }

    pub(crate) fn jump(
        self,
        pages: usize,
        count: usize,
        work: &Work,
        mut obstacle: impl FnMut(Range<usize>) -> Option<usize>,
    ) -> Option<usize> {
        let mut cursor = 0;
        while let Some(start) = self.first(cursor..pages) {
            if count > pages - start {
                break;
            }
            work.record(Event::Candidate);
            let Some(blocked) = obstacle(start..start + count) else {
                return Some(start);
            };
            // All candidates between start and blocked would also hit
            // blocked. No page before the new cursor needs to be read again.
            cursor = blocked + 1;
        }
        None
    }
}

#[cfg(test)]
#[test]
fn counters_saturate_without_affecting_other_observations() {
    let work = Work::default();
    work.totals.set(PageIndexStats {
        searches: usize::MAX,
        ..PageIndexStats::default()
    });
    work.record(Event::Search);
    work.record(Event::RefreshWord);
    let stats = work.stats();
    assert!(stats.saturated);
    assert_eq!(stats.searches, usize::MAX);
    assert_eq!(stats.refreshed_words, 1);
}
