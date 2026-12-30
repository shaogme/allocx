//! Only the authoritative planes (or a flat state) determine page eligibility.
//! Derived indices choose a candidate; they never authorize a lease by themselves.
#[path = "pages/bitmap.rs"]
mod bitmap;
#[path = "pages/layout.rs"]
mod layout;
#[path = "pages/runs.rs"]
mod runs;

pub use crate::hosted::pages::layout::{
    PageLayout, PageLayoutError, PageOffsets, PageState, VmMetadata, VmMode,
};

#[cfg(any(test, feature = "diagnostics"))]
pub use crate::hosted::pages::search::PageIndexStats;

use crate::hosted::pages::{
    bitmap::Bitmap,
    runs::Runs,
    search::{Event, Phase, Work},
};

use core::{
    mem::{MaybeUninit, size_of},
    ops::Range,
    slice::{from_raw_parts, from_raw_parts_mut},
};

const WIDTH: usize = PageLayout::word_width();

#[derive(Clone, Copy, Debug)]
enum StateData<'a> {
    Flat(&'a [PageState]),
    Planes { free: &'a [u64], dirty: &'a [u64] },
}

/// Borrowed logical pages, excluding any extra caller storage and tail bits.
/// Reading a state by value works for every representation without allocating.
#[derive(Clone, Copy, Debug)]
pub struct PageStates<'a> {
    data: StateData<'a>,
    len: usize,
}

#[derive(Debug)]
struct Indexed<'m> {
    storage: &'m mut [MaybeUninit<u8>],
    layout: PageLayout,
}

#[derive(Debug)]
enum Store<'m> {
    Flat(&'m mut [PageState], usize),
    Indexed(Indexed<'m>),
}

#[derive(Debug)]
pub(crate) struct Pages<'m> {
    store: Store<'m>,
    base: usize,
    work: Work,
}

impl<'a> PageStates<'a> {
    /// Page count of the reservation.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether this view contains no pages.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the original typed prefix for Flat, never a fabricated slice.
    pub fn as_slice(&self) -> Option<&'a [PageState]> {
        match self.data {
            StateData::Flat(states) => Some(states),
            StateData::Planes { .. } => None,
        }
    }

    fn read(&self, page: usize) -> PageState {
        match self.data {
            StateData::Flat(states) => states[page],
            StateData::Planes { free, dirty } => {
                let word = page / WIDTH;
                let mask = 1 << (page % WIDTH);
                match (free[word] & mask != 0, dirty[word] & mask != 0) {
                    (true, false) => PageState::ReservedFree,
                    (true, true) => PageState::CommittedFree,
                    (false, false) => PageState::Leased,
                    (false, true) => PageState::Quarantined,
                }
            }
        }
    }

    /// Reads one logical page. Out-of-range indices return `None`.
    pub fn get(&self, page: usize) -> Option<PageState> {
        (page < self.len).then(|| self.read(page))
    }

    /// Visits pages by value in reservation order.
    pub fn iter(self) -> impl DoubleEndedIterator<Item = PageState> + ExactSizeIterator + 'a {
        (0..self.len).map(move |i| self.read(i))
    }

    /// Writes a complete snapshot to the prefix of `output`. A short buffer
    /// is left unchanged; no allocation is attempted.
    pub fn copy_to(self, output: &mut [PageState]) -> Result<(), PageLayoutError> {
        if output.len() < self.len {
            return Err(PageLayoutError::TooSmall {
                required: self.len,
                supplied: output.len(),
            });
        }
        for (dest, state) in output.iter_mut().zip(self.iter()) {
            *dest = state;
        }
        Ok(())
    }
}

impl Indexed<'_> {
    fn columns(&self) -> (Bitmap<'_, &[u64]>, &[u32]) {
        let words = self.layout.bitmap_words();
        let (planes, tree) = self.storage.split_at(words * size_of::<u64>());
        // SAFETY: Pages::new validates the complete aligned layout before
        // initializing its prefix. Plane bytes are a multiple of 8; all
        // u64/u32 bit patterns are valid. No slice includes spare storage.
        unsafe {
            let data = from_raw_parts(planes.as_ptr().cast::<u64>(), words);
            let fields = from_raw_parts(tree.as_ptr().cast::<u32>(), self.layout.fields());
            (Bitmap::new(&self.layout, data), fields)
        }
    }

    fn update(&mut self, range: Range<usize>, state: PageState, base: usize, work: &Work) {
        let words = self.layout.bitmap_words();
        let (planes, tree) = self.storage.split_at_mut(words * size_of::<u64>());
        // SAFETY: Same initialized columns as columns(), exclusively reborrowed
        // from disjoint subslices. Neither view escapes this range update.
        let (data, fields) = unsafe {
            let data = from_raw_parts_mut(planes.as_mut_ptr().cast::<u64>(), words);
            let fields = from_raw_parts_mut(tree.as_mut_ptr().cast::<u32>(), self.layout.fields());
            (data, fields)
        };
        let mut map = Bitmap::new(&self.layout, data);
        if map.set(range.clone(), state, work) && !fields.is_empty() {
            Runs::new(&self.layout, base, map.free_words(), fields).refresh(range, work);
        }
    }

    fn find(&self, count: usize, align: usize, base: usize, work: &Work) -> Option<usize> {
        let (map, fields) = self.columns();
        if !fields.is_empty() {
            work.record(Event::Node);
            let runs = Runs::new(&self.layout, base, map.free_words(), fields);
            if let Some(column) = runs.column(align) {
                return runs.find(column, count, work);
            }
            if runs.best(0) < count {
                return None;
            }
            work.record(Event::Fallback);
        } else if count == 1 && align == 1 {
            return map.first_free(work);
        }
        Phase::new(base, align).jump(self.layout.page_count(), count, work, |range| {
            map.obstacle(range, work)
        })
    }
}

impl<'m> Pages<'m> {
    pub(crate) fn new(input: VmMetadata<'m>, layout: PageLayout, base_page: usize) -> Self {
        // Not a debug assertion: the private typed views rely on this check.
        assert!(layout.validate(&input).is_ok());
        let store = match input {
            VmMetadata::Flat(states) => Store::Flat(states, layout.page_count()),
            VmMetadata::Indexed(storage) => Store::Indexed(Indexed { storage, layout }),
        };
        let mut pages = Self {
            store,
            base: base_page,
            work: Work::default(),
        };
        pages.reset(base_page);
        pages
    }

    pub(crate) fn reset(&mut self, base_page: usize) {
        self.base = base_page;
        if let Store::Indexed(index) = &mut self.store {
            // All-zero planes encode a blocked table, forcing a complete
            // rebuild including new address phases. Dummy leaves stay zero.
            index.storage[..index.layout.layout().size()].fill(MaybeUninit::new(0));
        }
        self.set(0..self.len(), PageState::ReservedFree);
    }

    pub(crate) fn into_metadata(self) -> VmMetadata<'m> {
        match self.store {
            Store::Flat(states, _) => VmMetadata::Flat(states),
            Store::Indexed(index) => VmMetadata::Indexed(index.storage),
        }
    }

    pub(crate) fn len(&self) -> usize {
        match &self.store {
            Store::Flat(_, len) => *len,
            Store::Indexed(index) => index.layout.page_count(),
        }
    }

    pub(crate) fn view(&self) -> PageStates<'_> {
        let data = match &self.store {
            Store::Flat(states, n) => StateData::Flat(&states[..*n]),
            Store::Indexed(index) => {
                let (free, dirty) = index.columns().0.planes();
                StateData::Planes { free, dirty }
            }
        };
        PageStates {
            data,
            len: self.len(),
        }
    }

    pub(crate) fn get(&self, index: usize) -> PageState {
        assert!(index < self.len());
        self.view().read(index)
    }

    pub(crate) fn set(&mut self, range: Range<usize>, state: PageState) {
        debug_assert!(range.end <= self.len());
        if range.is_empty() {
            return;
        }
        match &mut self.store {
            Store::Flat(states, _) => states[range].fill(state),
            Store::Indexed(index) => index.update(range, state, self.base, &self.work),
        }
    }

    pub(crate) fn find(&self, count: usize, align_pages: usize) -> Option<usize> {
        self.work.record(Event::Search);
        if count == 0 || count > self.len() || !align_pages.is_power_of_two() {
            return None;
        }
        match &self.store {
            Store::Flat(states, n) => {
                Phase::new(self.base, align_pages).jump(*n, count, &self.work, |mut range| {
                    range.find(|&i| {
                        self.work.record(Event::Page);
                        matches!(states[i], PageState::Leased | PageState::Quarantined)
                    })
                })
            }
            Store::Indexed(index) => index.find(count, align_pages, self.base, &self.work),
        }
    }

    pub(crate) fn next(&self, start: usize, state: PageState) -> Option<usize> {
        self.next_in(start..self.len(), state)
    }

    pub(crate) fn next_in(&self, mut range: Range<usize>, state: PageState) -> Option<usize> {
        if range.is_empty() || range.end > self.len() {
            return None;
        }
        match &self.store {
            Store::Flat(states, _) => range.find(|&i| {
                self.work.record(Event::Locate);
                states[i] == state
            }),
            Store::Indexed(index) => index.columns().0.next(range, state, &self.work),
        }
    }

    pub(crate) fn run_end(&self, mut range: Range<usize>, state: PageState) -> usize {
        debug_assert!(range.end <= self.len());
        if range.is_empty() {
            return range.end;
        }
        match &self.store {
            Store::Flat(states, _) => range.find(|&i| states[i] != state).unwrap_or(range.end),
            Store::Indexed(index) => index.columns().0.run_end(range, state),
        }
    }

    pub(crate) fn count_reserved(&self, range: Range<usize>) -> Option<usize> {
        if range.start > range.end || range.end > self.len() {
            return None;
        }
        if range.is_empty() {
            return Some(0);
        }
        match &self.store {
            Store::Flat(states, _) => {
                let mut reserved = 0;
                for state in &states[range] {
                    match state {
                        PageState::ReservedFree => reserved += 1,
                        PageState::CommittedFree => {}
                        _ => return None,
                    }
                }
                Some(reserved)
            }
            Store::Indexed(index) => index.columns().0.count_reserved(range),
        }
    }

    #[cfg(any(test, feature = "diagnostics"))]
    pub(super) fn index_stats(&self) -> PageIndexStats {
        self.work.stats()
    }

    #[cfg(any(test, feature = "diagnostics", feature = "inspect-ext"))]
    pub(super) fn indexed_longest(&self, align_pages: usize) -> Option<usize> {
        if let Store::Indexed(index) = &self.store
            && index.layout.mode() == VmMode::Runs
        {
            let (map, fields) = index.columns();
            let runs = Runs::new(&index.layout, self.base, map.free_words(), fields);
            if let Some(column) = runs.column(align_pages) {
                return Some(runs.best(column));
            }
        }
        None
    }

    #[cfg(any(test, feature = "diagnostics", feature = "inspect-ext"))]
    pub(super) fn longest_run(&self, align_pages: usize) -> usize {
        if !align_pages.is_power_of_two() {
            return 0;
        }
        if let Some(v) = self.indexed_longest(align_pages) {
            return v;
        }
        let phase = Phase::new(self.base, align_pages);
        let mut start = 0;
        let mut best = 0;
        for (page, state) in self.view().iter().enumerate() {
            if matches!(state, PageState::Leased | PageState::Quarantined) {
                best = best.max(phase.fit(start..page));
                start = page + 1;
            }
        }
        best.max(phase.fit(start..self.len()))
    }
}

#[cfg(test)]
#[repr(align(8))]
struct Storage<const N: usize>([MaybeUninit<u8>; N]);

#[cfg(test)]
const R: PageState = PageState::ReservedFree;
#[cfg(test)]
const C: PageState = PageState::CommittedFree;
#[cfg(test)]
const L: PageState = PageState::Leased;
#[cfg(test)]
const Q: PageState = PageState::Quarantined;
#[cfg(test)]
const MODES: [VmMode; 3] = [VmMode::Flat, VmMode::Bitmap, VmMode::Runs];

#[cfg(test)]
fn model_layout(n: usize, mode: VmMode) -> PageLayout {
    let columns: &[usize] = if mode == VmMode::Runs {
        &[8192, 32768]
    } else {
        &[]
    };
    PageLayout::try_new(n, 4096, mode, columns).expect("model geometry")
}

#[cfg(test)]
fn model_pages<'a>(
    mode: VmMode,
    n: usize,
    flat: &'a mut [PageState],
    indexed: &'a mut [MaybeUninit<u8>],
    base: usize,
) -> Pages<'a> {
    let metadata = if mode == VmMode::Flat {
        VmMetadata::Flat(flat)
    } else {
        VmMetadata::Indexed(indexed)
    };
    Pages::new(metadata, model_layout(n, mode), base)
}

#[cfg(test)]
fn oracle(model: &[PageState], base: usize, count: usize, step: usize) -> Option<usize> {
    if count == 0 || count > model.len() {
        return None;
    }
    if model.len() > 10 {
        // Keep the long trace affordable without sharing phase jumps,
        // word masks or tree logic with the implementation.
        let mut free = 0;
        for (i, state) in model.iter().enumerate() {
            free = if matches!(*state, R | C) { free + 1 } else { 0 };
            if free >= count && (base + i + 1 - count).is_multiple_of(step) {
                return Some(i + 1 - count);
            }
        }
        return None;
    }
    (0..=model.len() - count).find(|&i| {
        (base + i).is_multiple_of(step) && model[i..i + count].iter().all(|s| matches!(*s, R | C))
    })
}

#[cfg(test)]
fn longest(model: &[PageState], base: usize, step: usize) -> usize {
    let mut available = 0;
    let mut best = 0;
    for i in (0..model.len()).rev() {
        available = if matches!(model[i], R | C) {
            available + 1
        } else {
            0
        };
        if (base + i).is_multiple_of(step) {
            best = best.max(available);
        }
    }
    best
}

#[cfg(test)]
fn audit(pages: &Pages<'_>, model: &[PageState], base: usize) {
    assert!(pages.view().iter().eq(model.iter().copied()));
    let Store::Indexed(index) = &pages.store else {
        return;
    };
    let (map, fields) = index.columns();
    map.audit(model);
    if fields.is_empty() {
        return;
    }
    let leaves = model.len().div_ceil(64).next_power_of_two();
    let stride = 2 * leaves - 1;
    for node in 1..=stride {
        let layer = 1usize << node.ilog2();
        let span = (leaves / layer) * 64;
        let first = (node - layer) * span;
        let interval = &model[first.min(model.len())..(first + span).min(model.len())];
        let left = interval.iter().take_while(|s| matches!(**s, R | C)).count();
        let right = interval
            .iter()
            .rev()
            .take_while(|s| matches!(**s, R | C))
            .count();
        assert_eq!(fields[node - 1] as usize, left);
        assert_eq!(fields[stride + node - 1] as usize, right);
        let columns = index.layout.alignment_pages();
        for i in 0..=columns.len() {
            let step = if i == 0 { 1 } else { columns[i - 1] };
            let score = longest(interval, base + first, step);
            assert_eq!(fields[(i + 2) * stride + node - 1] as usize, score);
        }
    }
}

#[cfg(test)]
#[test]
fn checked_layout_prefix_loan_and_columns() {
    for (n, [bitmap, runs, two]) in [
        (16_384, [4176, 10272, 14360]),
        (262_144, [66576, 164352, 229880]),
        (262_145, [66640, 262696, 393760]),
        (268_435_456, [68174096, 168304768, 235413624]),
    ] {
        assert_eq!(model_layout(n, VmMode::Flat).layout().size(), n);
        assert_eq!(model_layout(n, VmMode::Bitmap).layout().size(), bitmap);
        assert_eq!(
            PageLayout::try_new(n, 4096, VmMode::Runs, &[])
                .expect("runs")
                .layout()
                .size(),
            runs
        );
        let layout = model_layout(n, VmMode::Runs);
        assert_eq!(layout.layout().size(), two);
        let offsets = layout.offsets().expect("indexed");
        let end = offsets.tree.expect("tree") + 5 * offsets.column_stride;
        assert_eq!(end.next_multiple_of(8), two);
    }
    for (n, size) in [
        (0, 4096),
        (1, 0),
        (1, 3000),
        (usize::MAX, 4096),
        (u32::MAX as usize + 1, 4096),
    ] {
        assert_eq!(
            PageLayout::try_new(n, size, VmMode::Runs, &[]),
            Err(PageLayoutError::InvalidGeometry)
        );
    }
    for columns in [
        &[4096][..],
        &[2048],
        &[8192, 8192],
        &[9000],
        &[8192, 16384, 32768],
    ] {
        assert!(PageLayout::try_new(65, 4096, VmMode::Runs, columns).is_err());
    }
    for mode in [VmMode::Flat, VmMode::Bitmap] {
        assert!(PageLayout::try_new(1, 4096, mode, &[8192]).is_err());
    }
    let layout = model_layout(65, VmMode::Runs);
    let required = layout.layout().size();
    let mut bytes = Storage([MaybeUninit::new(0xa7); 256]);
    let mut flat = [L; 67];
    assert_eq!(
        layout.validate(&VmMetadata::Flat(&mut flat)),
        Err(PageLayoutError::WrongStorage)
    );
    assert_eq!(
        layout.validate(&VmMetadata::Indexed(&mut bytes.0[1..])),
        Err(PageLayoutError::Misaligned)
    );
    assert_eq!(
        layout.validate(&VmMetadata::Indexed(&mut bytes.0[..required - 1])),
        Err(PageLayoutError::TooSmall {
            required,
            supplied: required - 1
        })
    );
    for mode in MODES {
        let mut pages = model_pages(mode, 65, &mut flat, &mut bytes.0, 1);
        assert_eq!(pages.view().as_slice().is_some(), mode == VmMode::Flat);
        pages.set(3..65, C);
        assert_eq!(pages.view().get(65), None);
        assert_eq!(pages.get(64), C);
        let mut snapshot = [L; 66];
        assert!(pages.view().copy_to(&mut snapshot[..64]).is_err());
        assert_eq!(snapshot, [L; 66]);
        pages
            .view()
            .copy_to(&mut snapshot)
            .expect("caller snapshot");
        assert_eq!(snapshot[2], R);
        assert_eq!(snapshot[64], C);
        assert_eq!(snapshot[65], L);
        match pages.into_metadata() {
            VmMetadata::Flat(full) => assert_eq!(&full[65..], &[L, L]),
            VmMetadata::Indexed(full) => {
                assert_eq!(full.len(), 256);
                // SAFETY: initialized by the sentinel fill before the loan.
                assert!(
                    full[required..]
                        .iter()
                        .all(|x| unsafe { x.assume_init() } == 0xa7)
                );
            }
        }
    }
}

#[cfg(test)]
#[test]
fn exhaustive_first_fit_all_short_patterns_and_phases() {
    let mut bytes = Storage([MaybeUninit::uninit(); 128]);
    let mut flat = [R; 10];
    let mut model = [R; 10];
    for mode in MODES {
        for n in 1..=if cfg!(miri) { 3 } else { 10 } {
            let mut pages = model_pages(mode, n, &mut flat, &mut bytes.0, 0);
            for base in 0..if cfg!(miri) { 2 } else { 16 } {
                pages.reset(base);
                model.fill(R);
                for code in 0..1usize << n {
                    // A Gray walk changes a single authoritative bit per step.
                    if code != 0 {
                        let i = code.trailing_zeros() as usize;
                        let occupied = ((code ^ (code >> 1)) >> i) & 1 != 0;
                        let state = match (occupied, i % 2) {
                            (true, 0) => L,
                            (true, _) => Q,
                            (false, 0) => R,
                            (false, _) => C,
                        };
                        model[i] = state;
                        pages.set(i..i + 1, state);
                    }
                    for step in [1, 2, 4, 8, 16] {
                        for count in 1..=n + 1 {
                            let expected = oracle(&model[..n], base, count, step);
                            assert_eq!(
                                pages.find(count, step),
                                expected,
                                "{mode:?} n={n} base={base} code={code} k={count} a={step}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn mixed_writes_recompute_planes_summaries_and_every_run_score() {
    let mut storage = Storage([MaybeUninit::uninit(); 16384]);
    let mut flat = [R; 5001];
    let mut oracle_pages = [R; 5001];
    let sizes: &[usize] = if cfg!(miri) {
        &[65, 129]
    } else {
        &[
            1, 63, 64, 65, 127, 128, 129, 191, 255, 257, 4095, 4096, 4097, 5001,
        ]
    };
    for &n in sizes {
        for mode in MODES {
            let mut seed = 0x2f93_fb58_u32 ^ n as u32;
            let mut random = || {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as usize
            };
            let base = random() % 1024;
            let mut pages = model_pages(mode, n, &mut flat, &mut storage.0, base);
            let model = &mut oracle_pages[..n];
            model.fill(R);
            for _ in 0..if cfg!(miri) { 3 } else { 64 } {
                let start = random() % n;
                let end = start + 1 + random() % (n - start);
                let state = [R, C, L, Q][random() % 4];
                pages.set(start..end, state);
                model[start..end].fill(state);
                audit(&pages, model, base);
                let pos = random() % n;
                let stop = pos + random() % (n - pos + 1);
                for wanted in [R, C, L, Q] {
                    assert_eq!(
                        pages.next(pos, wanted),
                        (pos..n).find(|&i| model[i] == wanted)
                    );
                    assert_eq!(
                        pages.next_in(pos..stop, wanted),
                        (pos..stop).find(|&i| model[i] == wanted)
                    );
                    assert_eq!(
                        pages.run_end(pos..stop, wanted),
                        (pos..stop).find(|&i| model[i] != wanted).unwrap_or(stop)
                    );
                }
                let span = &model[pos..stop];
                let expected = span
                    .iter()
                    .all(|s| matches!(*s, R | C))
                    .then(|| span.iter().filter(|s| **s == R).count());
                assert_eq!(pages.count_reserved(pos..stop), expected);
                for step in [1, 2, 4, 8, 256] {
                    let best = longest(model, base, step);
                    assert_eq!(pages.longest_run(step), best);
                    for count in [1, best, best + 1, 1 + random() % n] {
                        assert_eq!(pages.find(count, step), oracle(model, base, count, step));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn periodic_obstacles_jump_or_reject_at_root() {
    const N: usize = 16_384;
    const K: usize = 4_096;
    let mut bytes = Storage([MaybeUninit::uninit(); 16384]);
    let mut flat = [R; N];
    for mode in MODES {
        let mut pages = model_pages(mode, N, &mut flat, &mut bytes.0, 0);
        for end in (K..=N).step_by(K) {
            pages.set(end - 1..end, L);
        }
        assert_eq!(pages.find(K, 1), None);
        let stats = pages.index_stats();
        assert_eq!(stats.searches, 1);
        match mode {
            VmMode::Flat => {
                assert_eq!(stats.candidates, 4);
                assert_eq!(stats.page_checks, N);
            }
            VmMode::Bitmap => assert_eq!(stats.word_checks, N / 64),
            VmMode::Runs => assert_eq!((stats.tree_nodes, stats.word_checks), (1, 0)),
        }
        let before = pages.index_stats();
        pages.set(0..K - 1, C);
        pages.set(0..K - 1, R);
        assert_eq!(pages.index_stats().refreshed_nodes, before.refreshed_nodes);
        pages.set(N - 1..N, C);
        assert_eq!(pages.find(K, 1), Some(N - K));
        assert_eq!(pages.next(0, C), Some(N - 1));
    }
}

#[cfg(test)]
#[test]
fn bitmap_third_level_reaches_only_valid_final_page() {
    const N: usize = 64 * 64 * 64 + 1;
    let layout = model_layout(N, VmMode::Bitmap);
    let mut bytes = Storage([MaybeUninit::uninit(); 66640]);
    let mut pages = Pages::new(VmMetadata::Indexed(&mut bytes.0), layout, 0);
    pages.set(0..N, L);
    assert_eq!(pages.find(1, 1), None);
    pages.set(N - 1..N, C);
    assert_eq!(pages.next(64, C), Some(N - 1));
    assert_eq!(pages.next_in(71..N - 1, C), None);
    assert_eq!(pages.find(1, 1), Some(N - 1));
    pages.set(N - 1..N, Q);
    assert_eq!(pages.next(0, C), None);
    assert_eq!(pages.find(1, 1), None);
}

#[cfg(test)]
#[test]
fn crossing_beats_a_longer_misaligned_run_and_reset_changes_phase() {
    const N: usize = 193;
    let mut bytes = Storage([MaybeUninit::uninit(); 512]);
    for p in [4096, 16384, 65536] {
        let columns = [8 * p, 2 * p];
        for d in 0..=2 {
            let layout = PageLayout::try_new(N, p, VmMode::Runs, &columns[..d]).expect("layout");
            let mut pages = Pages::new(VmMetadata::Indexed(&mut bytes.0), layout, 1);
            assert_eq!(pages.find(N, 1), Some(0));
            assert_eq!(pages.find(N, 8), None);
            assert_eq!(pages.find(N + 1, 1), None);
            assert_eq!(pages.find(1, 1 << (usize::BITS - 1)), None);
            for base in [1, 0] {
                pages.reset(base);
                pages.set(9..127, L);
                pages.set(127..131, C);
                pages.set(135..N, Q);
                let before = pages.index_stats();
                assert_eq!(pages.find(8, 8), Some(if base == 1 { 127 } else { 0 }));
                assert_eq!(
                    pages.index_stats().unindexed_alignments - before.unindexed_alignments,
                    usize::from(d == 0)
                );
                assert_eq!(pages.longest_run(8), if base == 1 { 8 } else { 9 });
                assert_eq!(pages.count_reserved(127..135), Some(4));
                pages.set(0..N - 1, L);
                pages.set(N - 1..N, C);
                assert_eq!(pages.find(1, 1), Some(N - 1));
                assert_eq!(pages.find(2, 1), None);
                assert_eq!(pages.next_in(128..N - 1, C), None);
                assert_eq!(pages.next_in(128..N, C), Some(N - 1));
            }
        }
    }
}

mod search {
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
}
