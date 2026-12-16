//! Leave a single long run behind 7-page holes. Align the logical origin,
//! not the kernel's reservation address, for equivalent reference/candidate probes.

use std::{hint::black_box, io::Result};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use allocx_core::AllocRequest;
use allocx_source::{Extent, ExtentSource, SourceError};
use allocx_vm::{PageState, VmMode, VmOptions, VmPlan, VmSource};

use super::fixture::{Host, Input, Table};

#[cfg(feature = "diagnostics")]
use super::fixture::Metrics;

const GRID: usize = 16;

#[derive(Clone, Copy)]
pub(super) enum Index {
    Flat,
    Bitmap,
    Runs,
    Columns,
}

impl Index {
    fn name(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Bitmap => "bitmap",
            Self::Runs => "runs",
            Self::Columns => "runs-8-16",
        }
    }

    fn plan(self, input: &Input) -> VmPlan {
        let bytes = (input.pages + GRID - 1) * input.page;
        let options = VmOptions::default();
        match self {
            Self::Flat => VmPlan::try_new(bytes, VmMode::Flat, options),
            Self::Bitmap => VmPlan::try_new(bytes, VmMode::Bitmap, options),
            Self::Runs => VmPlan::try_new(bytes, VmMode::Runs, options),
            Self::Columns => {
                VmPlan::try_aligned(bytes, options, &[input.page * 8, input.page * GRID])
            }
        }
        .expect("valid search geometry")
    }
}

struct Probe {
    start: usize,
    width: usize,
    align: usize,
}

impl Probe {
    fn new(input: &Input, kind: &str) -> Self {
        let tail = 32 + (input.seed % 7) as usize;
        Self {
            start: input.pages - tail,
            width: if kind == "reject" { tail + 1 } else { 8 },
            align: if kind == "aligned" { GRID } else { 1 },
        }
    }

    fn expected(&self, input: &Input) -> Datum {
        // The prefix consists of 0..7-page holes each capped by a live page.
        let first = self.start.next_multiple_of(self.align);
        let offset = (first + self.width <= input.pages).then_some(first * input.page);
        datum(offset)
    }
}

fn datum(offset: Option<usize>) -> Datum {
    Datum {
        units_per_iter: 1,
        digest: offset.map_or(0, |bytes| bytes as u64 + 1),
    }
}

struct Field<'m> {
    source: VmSource<'m>,
    origin: usize,
    guards: Vec<Extent>,
    request: AllocRequest,
    states: Vec<PageState>,
}

impl<'m> Field<'m> {
    fn prepare(mut source: VmSource<'m>, input: &Input, probe: &Probe) -> Self {
        let p = input.page;
        let pages = input.pages + GRID - 1;
        let all = source
            .try_acquire(Host::request(pages * p, p))
            .expect("precommit");
        let base = all.base().addr().get();
        Host::release(&mut source, all);
        let origin = base.next_multiple_of(p * GRID);
        let prefix = (origin - base) / p;
        let mut guards = Vec::new();
        let mut holes = Vec::new();
        let mut allocate = |n| {
            source
                .try_acquire(Host::request(n * p, p))
                .expect("tile mapping")
        };
        if prefix != 0 {
            guards.push(allocate(prefix));
        }
        for start in (0..probe.start).step_by(8) {
            let len = (probe.start - start).min(8);
            if len > 1 {
                holes.push(allocate(len - 1));
            }
            guards.push(allocate(1));
        }
        holes.push(allocate(input.pages - probe.start));
        let suffix = GRID - 1 - prefix;
        if suffix != 0 {
            guards.push(allocate(suffix));
        }
        assert_eq!(source.leased_pages(), pages);
        for hole in holes {
            Host::release(&mut source, hole);
        }
        // Independent per-page oracle; no queries to the implementation's first fit.
        let mut states = vec![PageState::Leased; pages];
        for i in 0..input.pages {
            if i >= probe.start || (i % 8 != 7 && i + 1 != probe.start) {
                states[prefix + i] = PageState::CommittedFree;
            }
        }
        assert!(source.page_states().iter().eq(states.iter().copied()));
        Self {
            source,
            origin,
            guards,
            request: Host::request(probe.width * p, probe.align * p),
            states,
        }
    }

    fn exercise(&mut self, count: usize) -> Datum {
        let mut offset = None;
        for _ in 0..count {
            offset = match self.source.try_acquire(black_box(self.request)) {
                Ok(lease) => {
                    let found = lease.base().addr().get() - self.origin;
                    Host::release(&mut self.source, lease);
                    Some(found)
                }
                Err(SourceError::Exhausted) => None,
                Err(error) => panic!("unexpected search error: {error}"),
            };
            black_box(offset);
        }
        datum(offset)
    }

    #[cfg(feature = "diagnostics")]
    fn inspect(&mut self, mut metrics: Metrics<'_>, expected: Datum, index: Index) -> Result<()> {
        let s = self.source.index_stats();
        let activity = self.source.activity();
        let result = self.exercise(1);
        Host::check(result.digest, expected.digest)?;
        let e = self.source.index_stats();
        Host::check(e.saturated, false)?;
        Host::check(self.source.activity().commits, activity.commits)?;
        Host::check(e.searches - s.searches, 1)?;
        let fallback =
            matches!(index, Index::Runs) && self.request.layout().align() > self.source.page_size();
        Host::check(
            e.unindexed_alignments - s.unindexed_alignments,
            usize::from(fallback),
        )?;
        let align = self.request.layout().align();
        let longest = self
            .source
            .longest_run_pages(align)
            .expect("valid alignment");
        Host::check(
            result.digest != 0,
            longest * self.source.page_size() >= self.request.layout().size(),
        )?;
        metrics.write("one-probe", "longest-aligned", longest, "pages")?;
        metrics.write("one-probe", "searches", e.searches - s.searches, "calls")?;
        metrics.write(
            "one-probe",
            "candidates",
            e.candidates - s.candidates,
            "positions",
        )?;
        metrics.write(
            "one-probe",
            "page-checks",
            e.page_checks - s.page_checks,
            "pages",
        )?;
        metrics.write(
            "one-probe",
            "word-checks",
            e.word_checks - s.word_checks,
            "words",
        )?;
        metrics.write(
            "one-probe",
            "tree-nodes",
            e.tree_nodes - s.tree_nodes,
            "nodes",
        )?;
        metrics.write(
            "one-probe",
            "fallback",
            e.unindexed_alignments - s.unindexed_alignments,
            "calls",
        )?;
        metrics.write(
            "one-probe",
            "refreshed-words",
            e.refreshed_words - s.refreshed_words,
            "words",
        )?;
        metrics.write(
            "one-probe",
            "refreshed-nodes",
            e.refreshed_nodes - s.refreshed_nodes,
            "nodes",
        )
    }

    fn finish(mut self) {
        assert!(self.source.page_states().iter().eq(self.states));
        assert_eq!(self.source.active_leases(), self.guards.len());
        for guard in self.guards {
            Host::release(&mut self.source, guard);
        }
        assert_eq!(self.source.active_leases(), 0);
        self.source.try_close().expect("close search field");
    }
}

impl Index {
    pub(super) fn sample(config: &BenchConfig, out: &mut Output, input: &Input) -> Result<()> {
        let lane = if cfg!(feature = "diagnostics") {
            Stage::Structure
        } else {
            Stage::Timing
        };
        let stage = config.inputs().stage;
        for (index, kind) in [
            (Index::Bitmap, "fit"),
            (Index::Bitmap, "aligned"),
            (Index::Bitmap, "reject"),
            (Index::Runs, "fit"),
            (Index::Runs, "aligned"),
            (Index::Runs, "reject"),
            (Index::Columns, "aligned"),
        ] {
            let probe = Probe::new(input, kind);
            let reference = if matches!(index, Index::Columns) {
                Index::Runs
            } else {
                Index::Flat
            };
            let label = if matches!(index, Index::Columns) {
                "columns"
            } else {
                index.name()
            };
            let id = format!("vm.{label}.{kind}.v1");
            let setup = format!(
                "hot committed field; {} pages of 7:1 holes:guards, {}-page tail; seek {} pages at {}-page alignment, return on success; page={} B",
                probe.start,
                input.pages - probe.start,
                probe.width,
                probe.align,
                input.page
            );
            let work = Workload {
                id: &id,
                lane,
                seed: input.seed,
                items: input.pages as u64,
                setup: &setup,
                allocator: index.name(),
                unit: "probe",
                comparison: Comparison::Paired(reference.name()),
                trace_digest: (input.pages as u64) << 48
                    | (probe.start as u64) << 32
                    | (probe.width as u64) << 24
                    | (probe.align as u64) << 17
                    | input.page as u64,
                expected: probe.expected(input),
            };
            if stage == Stage::Plan {
                out.plan(config, &work)?;
            } else if stage == Stage::Verify || stage == lane {
                let mut control = Table::new(reference.plan(input));
                let mut other = Table::new(index.plan(input));
                let mut a = Field::prepare(control.open(), input, &probe);
                let mut x = Field::prepare(other.open(), input, &probe);
                if stage == Stage::Verify {
                    let expected = a.exercise(1);
                    let observed = x.exercise(1);
                    Host::check(observed.digest, expected.digest)?;
                    out.check(&work, observed)?;
                } else {
                    #[cfg(not(feature = "diagnostics"))]
                    out.execute(config, &work, |n| Ok(a.exercise(n)), |n| Ok(x.exercise(n)))?;
                    #[cfg(feature = "diagnostics")]
                    {
                        a.inspect(
                            Metrics::new(out, &work, reference.name()),
                            work.expected,
                            reference,
                        )?;
                        x.inspect(Metrics::new(out, &work, index.name()), work.expected, index)?;
                    }
                }
                a.finish();
                x.finish();
            }
        }
        Ok(())
    }
}
