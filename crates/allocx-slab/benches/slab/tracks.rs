//! A full page has exactly one transient hole. The hot loop must find that
//! hole, not an arbitrary free slot left behind by a different preparation.

use std::{
    hint::black_box,
    io::{Error, Result},
    mem::size_of,
};

use super::pool::Pool;
use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use allocx_core::{AllocRequest, Inspect, LiveBlock, Release, Trim, TrimReport};
use allocx_slab::{Inline, PageLayout, Slab, SlabOptions, WindowSlab};

#[cfg(feature = "diagnostics")]
use allocx_bench::Observation;
#[cfg(feature = "diagnostics")]
use allocx_slab::Work;

const LIMIT: usize = Pool::limit();
const PAGE: usize = Pool::page_size();
const WORD: usize = usize::BITS as usize;
const REFERENCE: &str = "patricia.inline32";
const CANDIDATE: &str = "window.inline32";

struct Trace {
    id: &'static str,
    shape: SlabOptions,
    req: AllocRequest,
    layout: PageLayout,
    targets: Vec<usize>,
    growth: bool,
}

struct Arm<A> {
    slab: A,
    base: usize,
    slots: Vec<Option<LiveBlock>>,
}

// A descending capacity oracle, independent of PageLayout's binary search.
fn check_layout(shape: SlabOptions, page: PageLayout) {
    let stride = shape.slot_size.next_multiple_of(shape.slot_align);
    for n in (1..=shape.slab_size / stride).rev() {
        let mut child = n.div_ceil(WORD);
        let mut words = child;
        let mut levels = 0;
        if child > 2 {
            while child > 1 {
                child = child.div_ceil(WORD);
                words += child;
                levels += 1;
            }
        }
        let offset = ((1 + words) * size_of::<usize>()).next_multiple_of(shape.slot_align);
        if offset + n * stride <= shape.slab_size {
            assert_eq!(page.slots(), n);
            assert_eq!(page.stride(), stride);
            assert_eq!(page.data_offset(), offset);
            assert_eq!(page.bitmap_words(), words);
            assert_eq!(page.summary_levels(), levels);
            return;
        }
    }
    panic!("page holds no slots")
}

impl Trace {
    fn new(id: &'static str, shape: SlabOptions, pages: usize, seed: u64) -> Self {
        let layout = PageLayout::try_new(shape).expect("valid test class");
        check_layout(shape, layout);
        let growth = layout.slots() == 1;
        let bytes = shape.slot_size - (seed as usize % shape.slot_size.min(7));
        let req = Pool::request(bytes, shape.slot_align);
        let mut state = seed;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 32) as usize
        };
        let mut targets: Vec<_> = (0..pages)
            .map(|i| {
                let within = if pages == 1 {
                    layout.slots() - 1
                } else {
                    next() % layout.slots()
                };
                i * layout.slots() + within
            })
            .collect();
        for i in (1..pages).rev() {
            targets.swap(i, next() % (i + 1));
        }
        Self {
            id,
            shape,
            req,
            layout,
            targets,
            growth,
        }
    }

    fn offset(&self, i: usize) -> usize {
        i / self.layout.slots() * self.shape.slab_size
            + self.layout.data_offset()
            + i % self.layout.slots() * self.layout.stride()
    }

    fn page_bytes(&self) -> usize {
        self.targets.len() * self.shape.slab_size
    }

    fn count(&self) -> usize {
        if self.growth {
            0
        } else {
            self.layout.slots() * self.targets.len()
        }
    }

    fn plan(&self, seed: u64) -> Workload<'static> {
        let pages = self.targets.len();
        let mut trace = [
            self.shape.slab_size,
            self.shape.slot_size,
            self.shape.slot_align,
            self.req.layout().size(),
            pages,
        ]
        .into_iter()
        .fold(0, Pool::mix);
        let mut digest = 0;
        for &i in &self.targets {
            trace = Pool::mix(trace, i);
            digest = Pool::mix(digest, self.offset(i));
        }
        if self.growth {
            digest = Pool::mix(Pool::mix(digest, pages), self.page_bytes());
        }
        let setup = if self.growth {
            "zero leases; grow N one-slot 4K pages, release in seeded order, trim all; pool and table bound"
        } else if pages == 1 && self.targets[0] == 0 {
            "full page prepared; release first slot, allocate it again, mark one byte; trim outside timing"
        } else if pages == 1 {
            "full page prepared; release last slot, allocate it again, mark one byte; trim outside timing"
        } else {
            "N full pages prepared; seeded page order, one release + reallocate + mark per page; trim outside"
        };
        let diagnostics = cfg!(feature = "diagnostics");
        Workload {
            id: self.id,
            lane: if diagnostics {
                Stage::Structure
            } else {
                Stage::Timing
            },
            seed,
            items: pages as u64,
            unit: if self.growth { "cycle" } else { "replacement" },
            setup,
            allocator: if diagnostics {
                "patricia-window.inline32"
            } else {
                CANDIDATE
            },
            trace_digest: trace,
            expected: Datum {
                units_per_iter: if self.growth { 1 } else { pages as u64 },
                digest,
            },
            comparison: if diagnostics {
                Comparison::Absolute
            } else {
                Comparison::Paired(REFERENCE)
            },
        }
    }
}

impl<A: Trim + Release + Inspect> Arm<A> {
    fn new(slab: A, base: usize, trace: &Trace) -> Self {
        let mut slots = Vec::with_capacity(trace.count().max(trace.targets.len()));
        for i in 0..trace.count() {
            let ptr = slab.try_allocate(trace.req.exact()).expect("prefill");
            assert_eq!(ptr.pointer().addr().get(), base + trace.offset(i));
            assert!(
                ptr.pointer()
                    .addr()
                    .get()
                    .is_multiple_of(trace.shape.slot_align)
            );
            // SAFETY: This slot uniquely owns at least one writable byte.
            unsafe { ptr.pointer().write(i as u8) };
            slots.push(Some(ptr));
        }
        Self { slab, base, slots }
    }

    fn replace(&mut self, trace: &Trace, iterations: usize) -> Datum {
        let mut digest = 0;
        for _ in 0..iterations {
            digest = 0;
            for &i in &trace.targets {
                let slot = &mut self.slots[i];
                // SAFETY: Slots hold exactly one owner each, issued by slab
                // for trace.req. We immediately replace the released pointer.
                unsafe { self.slab.release(slot.take().expect("occupied")) };
                let next = black_box(
                    self.slab
                        .try_allocate(trace.req.exact())
                        .expect("fill sole hole"),
                );
                let pointer = next.pointer();
                *slot = Some(next);
                // SAFETY: New nonempty allocation; restore its marker for teardown.
                unsafe { pointer.write(i as u8) };
                digest = Pool::mix(digest, pointer.addr().get() - self.base);
            }
            black_box(digest);
        }
        Datum {
            units_per_iter: trace.targets.len() as u64,
            digest,
        }
    }

    fn grow(&mut self, trace: &Trace, iterations: usize) -> Datum {
        let mut digest = 0;
        for _ in 0..iterations {
            digest = 0;
            for _ in &trace.targets {
                self.slots.push(Some(black_box(
                    self.slab.try_allocate(trace.req.exact()).expect("new page"),
                )));
            }
            for &i in &trace.targets {
                let ptr = self.slots[i].take().expect("occupied");
                digest = Pool::mix(digest, ptr.pointer().addr().get() - self.base);
                // SAFETY: This order permutes all distinct live one-slot pages.
                unsafe { self.slab.release(ptr) };
            }
            self.slots.clear();
            let trim = self.slab.try_trim(usize::MAX).expect("trim N empty pages");
            digest = Pool::mix(digest, trim.blocks_released());
            digest = Pool::mix(digest, black_box(trim).bytes_released());
            black_box(digest);
        }
        Datum {
            units_per_iter: 1,
            digest,
        }
    }

    fn batch(&mut self, trace: &Trace, iterations: usize) -> Datum {
        if trace.growth {
            self.grow(trace, iterations)
        } else {
            self.replace(trace, iterations)
        }
    }

    fn finish(mut self, trace: &Trace) -> A {
        let bytes = if trace.growth { 0 } else { trace.page_bytes() };
        assert_eq!(self.slots.len(), trace.count());
        assert_eq!(Pool::live(&self.slab, bytes), trace.count());
        for (i, ptr) in self.slots.drain(..).enumerate() {
            let ptr = ptr.expect("occupied");
            assert_eq!(ptr.pointer().addr().get(), self.base + trace.offset(i));
            // SAFETY: Every slot is still live with its marker, including
            // replacements. Draining consumes each exactly once.
            unsafe {
                assert_eq!(ptr.pointer().read(), i as u8);
                self.slab.release(ptr);
            }
        }
        assert_eq!(Pool::live(&self.slab, bytes), 0);
        assert_eq!(
            self.slab.try_trim(usize::MAX),
            Ok(TrimReport::new(bytes, bytes / trace.shape.slab_size))
        );
        assert_eq!(Pool::live(&self.slab, 0), 0);
        self.slab
    }
}

#[cfg(feature = "diagnostics")]
fn counters(trace: &Trace, name: &str, before: Work, after: Work) -> Vec<(&'static str, usize)> {
    let p = trace.layout;
    let n = trace.targets.len();
    let levels = p.summary_levels() as usize;
    let leaves = after.leaf_reads - before.leaf_reads;
    let summaries = after.summary_reads - before.summary_reads;
    let probes = after.probes - before.probes;
    let reads = after.update_reads - before.update_reads;
    let writes = after.update_writes - before.update_writes;
    let initialized = after.initialized_words - before.initialized_words;
    let acquisitions = after.acquired - before.acquired;
    let returns = after.returned - before.returned;
    if name == CANDIDATE || n == 1 {
        assert_eq!(probes, n);
    } else {
        assert!(probes > n);
    }
    if trace.growth {
        assert_eq!(before, Work::default());
        assert_eq!((acquisitions, returns), (n, n));
        assert_eq!(initialized, p.bitmap_words() * n);
        assert_eq!((leaves, summaries), (0, 0));
        assert_eq!((reads, writes), (0, 0));
    } else {
        let extra = trace
            .targets
            .iter()
            .filter(|&&i| p.bitmap_words() == 2 && (i % p.slots()) >= WORD)
            .count();
        assert_eq!(before.initialized_words, p.bitmap_words() * n);
        assert_eq!((acquisitions, returns), (0, 0));
        assert_eq!(initialized, 0);
        assert_eq!((leaves, summaries), (n + extra, n * levels));
        // A release on a completely full page propagates to the root,
        // and so does refilling its sole hole.
        assert_eq!((reads, writes), (2 * n * levels, 2 * n * levels));
    }
    vec![
        ("directory_probes", probes),
        ("leaf_reads", leaves),
        ("summary_reads", summaries),
        ("propagate_reads", reads),
        ("propagate_writes", writes),
        ("initialized_words", initialized),
        ("leases_acquired", acquisitions),
        ("leases_returned", returns),
        ("prefill_words", before.initialized_words),
        ("bitmap_words_per_page", p.bitmap_words()),
        ("summary_levels", levels),
        ("slots_per_page", p.slots()),
        ("page_size", trace.shape.slab_size),
        ("stride", p.stride()),
        ("offset", p.data_offset()),
        ("requested", trace.req.layout().size()),
    ]
}

#[cfg(feature = "diagnostics")]
fn observe(
    out: &mut Output,
    spec: &Workload<'_>,
    name: &str,
    values: Vec<(&str, usize)>,
) -> Result<()> {
    for (key, value) in values {
        let unit = match key {
            "page_size" | "stride" | "offset" | "requested" => "byte",
            "slots_per_page" => "slot",
            "leases_acquired" | "leases_returned" => "page",
            "summary_levels" => "level",
            "directory_probes" => "probe",
            _ => "word",
        };
        out.observation(
            spec,
            name,
            Observation {
                stage: "one_trace",
                key,
                index: 0,
                value: Some(value as u128),
                unit,
                quality: "exact",
                reason: "",
            },
        )?;
    }
    Ok(())
}

fn pair(config: &BenchConfig, out: &mut Output, trace: Trace, seed: u64) -> Result<()> {
    let spec = trace.plan(seed);
    let stage = config.inputs().stage;
    if stage == Stage::Plan {
        return out.plan(config, &spec);
    }
    if stage != Stage::Verify && stage != spec.lane {
        return Ok(());
    }
    let indexed = Pool::new(trace.shape.slab_size, trace.targets.len());
    let window = Pool::new(trace.shape.slab_size, trace.targets.len());
    let left = indexed.start();
    let right = window.start();
    let mut a = Arm::new(
        Slab::try_indexed_in(indexed, trace.shape, Inline::<LIMIT>::new()).expect("Patricia table"),
        left,
        &trace,
    );
    let mut b = Arm::new(
        WindowSlab::try_in_window(window, right, trace.shape, Inline::<LIMIT>::new())
            .expect("fixed window"),
        right,
        &trace,
    );

    #[cfg(feature = "diagnostics")]
    let before = (a.slab.diagnostics(), b.slab.diagnostics());
    let reference = a.batch(&trace, 1);
    let candidate = b.batch(&trace, 1);
    if [reference, candidate].iter().any(|result| {
        result.digest != spec.expected.digest
            || result.units_per_iter != spec.expected.units_per_iter
    }) {
        return Err(Error::other(
            "slab placement or operation count differs from plan",
        ));
    }
    #[cfg(feature = "diagnostics")]
    for (name, values) in [
        (
            REFERENCE,
            counters(&trace, REFERENCE, before.0, a.slab.diagnostics()),
        ),
        (
            CANDIDATE,
            counters(&trace, CANDIDATE, before.1, b.slab.diagnostics()),
        ),
    ] {
        if stage == Stage::Structure {
            observe(out, &spec, name, values)?;
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    if stage == Stage::Timing {
        out.execute(
            config,
            &spec,
            |n| Ok(a.batch(&trace, n)),
            |n| Ok(b.batch(&trace, n)),
        )?;
    }
    Pool::close(a.finish(&trace).try_into_parts());
    Pool::close(b.finish(&trace).try_into_parts());
    if stage == Stage::Verify {
        out.check(&spec, candidate)?;
    }
    Ok(())
}

pub(super) struct Tracks;

impl Tracks {
    pub(super) fn run(
        config: &BenchConfig,
        out: &mut Output,
        seed: u64,
        pages: usize,
    ) -> Result<()> {
        // Same geometry and occupancy, opposite end of the bitmap.
        let tall = Pool::options(1, 1, WORD * 1024);
        let mut first = Trace::new("slab.summary2-first.v1", tall, 1, seed);
        first.targets[0] = 0;
        pair(config, out, first, seed)?;
        for (id, (shape, n)) in [
            ("slab.direct1.v1", (Pool::options(PAGE / WORD, 64, PAGE), 1)),
            (
                "slab.direct2.v1",
                (Pool::options(PAGE / (2 * WORD) - 1, 16, PAGE), 1),
            ),
            ("slab.summary1.v1", (Pool::options(16, 16, PAGE), 1)),
            ("slab.summary2.v1", (tall, 1)),
            ("slab.cross.v1", (Pool::options(23, 16, PAGE), pages)),
            ("slab.grow-trim.v1", (Pool::options(2048, 64, PAGE), pages)),
        ] {
            pair(config, out, Trace::new(id, shape, n, seed), seed)?;
        }
        Ok(())
    }
}
