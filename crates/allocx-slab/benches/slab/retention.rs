//! Space accounting under an identical sparse-survivor trace. Compare directory
//! capacity, not an imaginary resizing table: this Slab binds its budget once.

use std::{
    io::{Error, Result},
    mem::MaybeUninit,
};

use super::pool::Pool;
use allocx_bench::{
    BenchConfig, Comparison, Datum, HostSystem, Observation, Output, Stage, Workload,
};
use allocx_core::{Inspect, Release, Trim, TrimReport};
use allocx_quota::{Quota, QuotaLimits};
use allocx_slab::{
    Allocated, Borrowed, IndexedPlan, Inline, MetadataUsage, PageLayout, Slab, SlabOptions,
    StorageKind, WindowPlan, WindowSlab,
};

const LIMIT: usize = Pool::limit();
const PAGE: usize = Pool::page_size();
const CLASS: SlabOptions = Pool::options(35, 16, PAGE);
const SLACK: usize = 64;

#[repr(align(64))]
struct Buffer([MaybeUninit<u8>; PAGE]);

struct Cut {
    stage: &'static str,
    usage: MetadataUsage,
    live: usize,
    returned: usize,
}

struct Replay {
    cuts: Vec<Cut>,
    result: Datum,
}

pub(super) struct Retention {
    pages: usize,
    bytes: usize,
    slots: usize,
}

fn trim(slab: &mut impl Trim, count: usize) -> usize {
    let report = slab.try_trim(usize::MAX).expect("return only empty pages");
    assert_eq!(report, TrimReport::new(count * PAGE, count));
    report.bytes_released()
}

impl Retention {
    fn plan(&self, seed: u64) -> Workload<'static> {
        let blocks = self.slots * self.pages;
        let mut digest = 0;
        for i in 0..blocks {
            digest = Pool::mix(digest, i as u8 as usize);
        }
        Workload {
            id: "slab.retention.v1",
            lane: Stage::Space,
            seed,
            items: self.pages as u64,
            setup: "35/16 on 4K; full, one survivor per even page, two trims, regrow, trim; 32-position directory",
            allocator: "patricia-window.inline-borrowed-allocated",
            trace_digest: [
                PAGE,
                CLASS.slot_size,
                CLASS.slot_align,
                self.pages,
                self.bytes,
                self.slots,
            ]
            .into_iter()
            .fold(0, Pool::mix),
            unit: "block",
            expected: Datum {
                units_per_iter: (blocks + 1) as u64,
                digest: Pool::mix(digest, (self.pages + 1) * PAGE),
            },
            comparison: Comparison::Absolute,
        }
    }

    fn replay<A: Trim + Release + Inspect>(
        &self,
        slab: &mut A,
        usage: fn(&A) -> MetadataUsage,
    ) -> Replay {
        let req = Pool::request(self.bytes, CLASS.slot_align);
        let mut cuts = Vec::new();
        let mut capture = |engine: &A, stage, retained: usize, blocks, returned| {
            let u = usage(engine);
            let count = Pool::live(engine, retained * PAGE);
            assert_eq!(u.limit, LIMIT);
            assert_eq!(u.pages, retained);
            assert_eq!(u.retained_bytes, retained * PAGE);
            assert_eq!(u.page.slots(), self.slots);
            assert_eq!(count, blocks);
            let minimum = u.directory.size();
            let supply = minimum
                + if u.kind == StorageKind::Borrowed {
                    SLACK
                } else {
                    0
                };
            assert_eq!(u.reserved_bytes, supply);
            assert_eq!(
                u.external_bytes,
                if u.kind == StorageKind::Inline {
                    0
                } else {
                    supply
                }
            );
            cuts.push(Cut {
                stage,
                usage: u,
                live: count,
                returned,
            });
        };
        capture(slab, "bound", 0, 0, 0);
        let mut slots = Vec::with_capacity(self.pages * self.slots);
        for i in 0..self.pages * self.slots {
            let ptr = slab.try_allocate(req.exact()).expect("fill page");
            // SAFETY: Newly issued exclusive nonempty payload.
            unsafe { ptr.pointer().write(i as u8) };
            slots.push(ptr);
        }
        let units = slots.len() + 1;
        capture(slab, "full", self.pages, slots.len(), 0);
        let mut digest = 0;
        let mut survivors = Vec::new();
        for (i, ptr) in slots.into_iter().enumerate() {
            // SAFETY: Every first byte was initialized above; no slots have
            // been returned twice or admitted since the full cut.
            let marker = unsafe { ptr.pointer().read() };
            assert_eq!(marker, i as u8);
            digest = Pool::mix(digest, marker as usize);
            if i.is_multiple_of(2 * self.slots) {
                survivors.push((ptr, marker));
            } else {
                // SAFETY: This non-survivor is consumed here exactly once.
                unsafe { slab.release(ptr) };
            }
        }
        let remaining = self.pages.div_ceil(2);
        capture(slab, "sparse", self.pages, remaining, 0);
        let mut returned = trim(slab, self.pages - remaining);
        capture(slab, "sparse_trimmed", remaining, remaining, returned);
        for (ptr, marker) in survivors {
            // SAFETY: Trim must not touch these live requests. Check the
            // original initialized bytes before ending ownership.
            unsafe {
                assert_eq!(ptr.pointer().read(), marker);
                slab.release(ptr);
            }
        }
        capture(slab, "idle", remaining, 0, returned);
        returned += trim(slab, remaining);
        capture(slab, "idle_trimmed", 0, 0, returned);
        let ptr = slab
            .try_allocate(req.exact())
            .expect("regrow using retained table");
        capture(slab, "regrown", 1, 1, returned);
        // SAFETY: Sole new request has no remaining access.
        unsafe { slab.release(ptr) };
        returned += trim(slab, 1);
        capture(slab, "final", 0, 0, returned);
        Replay {
            cuts,
            result: Datum {
                digest: Pool::mix(digest, returned),
                units_per_iter: units as u64,
            },
        }
    }

    fn indexed(&self) -> [Replay; 3] {
        let bytes = IndexedPlan::try_new(CLASS, LIMIT)
            .expect("table")
            .directory_layout()
            .size();
        let mut fixed =
            Slab::try_indexed_in(Pool::new(PAGE, self.pages), CLASS, Inline::<LIMIT>::new())
                .expect("fixed");
        let a = self.replay(&mut fixed, |s| s.metadata_usage());
        Pool::close(fixed.try_into_parts());

        let mut storage = Buffer([MaybeUninit::uninit(); PAGE]);
        let lent = Borrowed::new(LIMIT, &mut storage.0[..bytes + SLACK]);
        let mut loan =
            Slab::try_indexed_in(Pool::new(PAGE, self.pages), CLASS, lent).expect("lent");
        let b = self.replay(&mut loan, |s| s.metadata_usage());
        assert_eq!(
            Pool::close(loan.try_into_parts()).into_buffer().len(),
            bytes + SLACK
        );

        let quota = Quota::new(HostSystem, QuotaLimits::new(bytes, 1));
        // SAFETY: The occupied backing is one distinct System allocation.
        // The ledger owns only the table and cannot reenter the page pool.
        let mut external = unsafe {
            Slab::try_indexed_allocated_in(
                Pool::new(PAGE, self.pages),
                CLASS,
                Allocated::new(LIMIT, &quota),
            )
        }
        .expect("separate table");
        let c = self.replay(&mut external, |s| s.metadata_usage());
        assert_eq!(quota.stats().live_requested_bytes(), bytes);
        Pool::close(external.try_into_parts());
        assert_eq!(quota.stats().live_blocks(), 0);
        [a, b, c]
    }

    fn window(&self) -> [Replay; 3] {
        let pool = Pool::new(PAGE, self.pages);
        let start = pool.start();
        let bytes = WindowPlan::try_new(start, CLASS, LIMIT)
            .expect("table")
            .directory_layout()
            .size();
        let mut fixed =
            WindowSlab::try_in_window(pool, start, CLASS, Inline::<LIMIT>::new()).expect("fixed");
        let a = self.replay(&mut fixed, |s| s.metadata_usage());
        Pool::close(fixed.try_into_parts());

        let pool = Pool::new(PAGE, self.pages);
        let start = pool.start();
        let mut storage = Buffer([MaybeUninit::uninit(); PAGE]);
        let lent = Borrowed::new(LIMIT, &mut storage.0[..bytes + SLACK]);
        let mut loan = WindowSlab::try_in_window(pool, start, CLASS, lent).expect("lent");
        let b = self.replay(&mut loan, |s| s.metadata_usage());
        assert_eq!(
            Pool::close(loan.try_into_parts()).into_buffer().len(),
            bytes + SLACK
        );

        let quota = Quota::new(HostSystem, QuotaLimits::new(bytes, 1));
        let pool = Pool::new(PAGE, self.pages);
        let start = pool.start();
        // SAFETY: The table is a fresh distinct System block. Hole addresses
        // are numeric bounds, not leases. Neither domain calls the other.
        let mut external = unsafe {
            WindowSlab::try_window_allocated_in(pool, start, CLASS, Allocated::new(LIMIT, &quota))
        }
        .expect("separate table");
        let c = self.replay(&mut external, |s| s.metadata_usage());
        assert_eq!(quota.stats().live_requested_bytes(), bytes);
        Pool::close(external.try_into_parts());
        assert_eq!(quota.stats().live_blocks(), 0);
        [a, b, c]
    }

    pub(super) fn run(
        config: &BenchConfig,
        out: &mut Output,
        seed: u64,
        pages: usize,
    ) -> Result<()> {
        let trace = Self {
            pages,
            bytes: 9 + seed as usize % 15,
            slots: PageLayout::try_new(CLASS).expect("geometry").slots(),
        };
        let spec = trace.plan(seed);
        let stage = config.inputs().stage;
        if stage == Stage::Plan {
            return out.plan(config, &spec);
        }
        if !matches!(stage, Stage::Verify | Stage::Space) {
            return Ok(());
        }
        let mut result = None;
        for (prefix, replays) in [("patricia", trace.indexed()), ("window", trace.window())] {
            for (policy, replay) in ["inline", "borrowed", "allocated"].into_iter().zip(replays) {
                if replay.result.digest != spec.expected.digest
                    || replay.result.units_per_iter != spec.expected.units_per_iter
                {
                    return Err(Error::other("retention replay diverged"));
                }
                result = Some(replay.result);
                if stage == Stage::Space {
                    let name = format!("{prefix}.{policy}");
                    for cut in replay.cuts {
                        cut.record(out, &spec, &name, &trace)?;
                    }
                }
            }
        }
        if stage == Stage::Verify {
            out.check(&spec, result.expect("six policies"))?;
        }
        Ok(())
    }
}

impl Cut {
    fn record(
        &self,
        out: &mut Output,
        spec: &Workload<'_>,
        name: &str,
        trace: &Retention,
    ) -> Result<()> {
        let u = self.usage;
        let p = u.page;
        let d = p.data_offset();
        let mut metric = |key, value: usize, unit| {
            out.observation(
                spec,
                name,
                Observation {
                    stage: self.stage,
                    key,
                    value: Some(value as u128),
                    index: 0,
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        metric("live", self.live, "block")?;
        metric("leased_pages", u.pages, "page")?;
        metric("directory_limit", u.limit, "position")?;
        metric("slots_per_page", p.slots(), "slot")?;
        for (key, value) in [
            ("requested", self.live * trace.bytes),
            ("class_slack", self.live * (CLASS.slot_size - trace.bytes)),
            ("stride_slack", self.live * (p.stride() - CLASS.slot_size)),
            ("vacant", (u.pages * p.slots() - self.live) * p.stride()),
            ("page_prefix", u.pages * d),
            ("page_tail", u.pages * (PAGE - d - p.slots() * p.stride())),
            ("leased", u.retained_bytes),
            ("returned_total", self.returned),
            ("source_backing", trace.pages * PAGE),
            ("handle", u.handle_bytes),
            ("control_in_handle", u.control_bytes),
            ("table_minimum", u.directory.size()),
            ("table_reserved", u.reserved_bytes),
            ("external_table", u.external_bytes),
        ] {
            metric(key, value, "byte")?;
        }
        Ok(())
    }
}
