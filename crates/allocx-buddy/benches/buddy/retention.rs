//! Compare logical requests, occupied classes, source leases and table bytes
//! at the same cut. The diagnostics build replays this trace with compact links.

use std::io::Result;

use allocx_bench::{BenchConfig, Comparison, Datum, Observation, Output, Stage, Workload};
use allocx_buddy::{Buddy, Metadata, MetadataUsage, Native, StorageKind};
use allocx_core::{Allocate, Release, Trim, TrimReport};

#[cfg(not(feature = "diagnostics"))]
use super::pool::Page;
#[cfg(not(feature = "diagnostics"))]
use allocx_bench::HostSystem;
#[cfg(not(feature = "diagnostics"))]
use allocx_buddy::{Allocated, Borrowed};

#[cfg(feature = "diagnostics")]
use allocx_buddy::{Index16, Index32};

use super::pool::{Backing, Engine, Pool, Table};

const LEAF: usize = Pool::leaf_size();
const PAGE: usize = Pool::page_size();
const ROOTS: usize = Pool::roots();

pub(super) struct Trace {
    large: usize,
    small: usize,
    order: Vec<usize>,
}

struct Point {
    stage: &'static str,
    usage: MetadataUsage,
    live: usize,
    requested: usize,
    rounded: usize,
    returned: usize,
    #[cfg(feature = "diagnostics")]
    checks: usize,
    #[cfg(feature = "diagnostics")]
    branches: usize,
}

struct Replay {
    points: Vec<Point>,
    result: Datum,
}

fn mix(sum: u64, value: usize) -> u64 {
    sum.rotate_left(11).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ value as u64
}

impl Trace {
    pub(super) fn new(seed: u64, n: usize) -> Self {
        let mut order: Vec<_> = (0..n).collect();
        let mut state = seed;
        for i in (1..n).rev() {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            order.swap(i, ((state >> 32) as usize) % (i + 1));
        }
        Self {
            large: 2049 + seed as usize % 2048,
            small: 9 + seed as usize % 8,
            order,
        }
    }

    #[cfg(not(feature = "diagnostics"))]
    pub(super) fn order(&self) -> &[usize] {
        &self.order
    }

    fn plan(&self, seed: u64) -> Workload<'static> {
        let n = self.order.len();
        let start = mix(self.large as u64, self.small);
        let digest = self.order.iter().copied().fold(start, mix);
        let (id, lane) = if cfg!(feature = "diagnostics") {
            ("buddy.links.v1", Stage::Structure)
        } else {
            ("buddy.retention.v1", Stage::Space)
        };
        let allocator = if cfg!(feature = "diagnostics") {
            "inline.native-index16-index32"
        } else {
            "native.inline-borrowed-allocated"
        };
        Workload {
            id,
            lane,
            seed,
            items: n as u64,
            setup: "3 whole classes + N leaves; shuffled release to one survivor; trim 3 roots then 1",
            unit: "block",
            allocator,
            trace_digest: digest,
            expected: Datum {
                units_per_iter: (ROOTS - 1 + n) as u64,
                digest: mix(digest, ROOTS * PAGE),
            },
            comparison: Comparison::Absolute,
        }
    }

    fn observe<M: Metadata>(
        &self,
        buddy: &Engine<'_, M>,
        stage: &'static str,
        (large, small): (usize, usize),
        (roots, returned): (usize, usize),
    ) -> Point {
        let usage = buddy.metadata_usage();
        let live = buddy.live_blocks();
        assert_eq!(live, large + small);
        assert_eq!(usage.active_roots, roots);
        assert_eq!(usage.retained_bytes, roots * PAGE);
        assert_eq!(usage.plan.bitmap_bytes, 64);
        assert_eq!(usage.plan.orders, 9);
        assert_eq!(usage.reserved_bytes, usage.plan.layout.size());
        let external = if usage.kind == StorageKind::Inline {
            0
        } else {
            usage.reserved_bytes
        };
        assert_eq!(usage.external_bytes, external);
        Point {
            stage,
            usage,
            live,
            requested: self.large * large + self.small * small,
            rounded: large * PAGE + small * LEAF,
            returned,
            #[cfg(feature = "diagnostics")]
            checks: buddy.membership_checks(),
            #[cfg(feature = "diagnostics")]
            branches: buddy.lookup_branches(),
        }
    }

    fn replay<M: Metadata>(&self, table: M) -> Replay {
        let mut pages = Backing::new();
        let mut buddy =
            Buddy::try_new_in(Pool::new(&mut pages), Pool::geometry(), table).expect("bind");
        let mut points = vec![self.observe(&buddy, "bound", (0, 0), (1, 0))];
        let whole = Pool::request(self.large);
        let leaf = Pool::request(self.small);
        let big =
            [(); ROOTS - 1].map(|_| buddy.try_allocate(whole.exact()).expect("large request"));
        let mut blocks = Vec::with_capacity(self.order.len());
        for index in 0..self.order.len() {
            let ptr = buddy.try_allocate(leaf.exact()).expect("leaf request");
            assert_eq!(ptr.pointer().addr().get() % PAGE, index * LEAF);
            // SAFETY: We own this nonempty request until taking it exactly once below.
            unsafe { ptr.pointer().write(index as u8) };
            blocks.push(Some(ptr));
        }
        points.push(self.observe(&buddy, "filled", (big.len(), blocks.len()), (ROOTS, 0)));
        let units = buddy.live_blocks() as u64;
        for ptr in big {
            // SAFETY: This exact root-class request is live in buddy; no alias survives.
            unsafe { buddy.release(ptr) };
        }
        let mut digest = mix(whole.layout().size() as u64, leaf.layout().size());
        let mut returned = 0;
        for (i, &slot) in self.order.iter().enumerate() {
            if i + 1 == self.order.len() {
                points.push(self.observe(&buddy, "pinned", (0, 1), (ROOTS, 0)));
                returned += trim(&mut buddy, ROOTS - 1);
                points.push(self.observe(&buddy, "pinned_trimmed", (0, 1), (1, returned)));
            }
            #[cfg(feature = "diagnostics")]
            let before = buddy.membership_checks();
            let ptr = blocks[slot].take().expect("release permutation");
            // SAFETY: The unique initialized leaf is still live, including after
            // trimming other roots. Release once in the original domain/layout.
            unsafe {
                let byte = ptr.pointer().read() as usize;
                assert_eq!(byte, slot);
                digest = mix(digest, byte);
                buddy.release(ptr);
            }
            #[cfg(feature = "diagnostics")]
            if i + 1 == self.order.len() {
                // No other leaf is live: merge through all eight orders.
                assert_eq!(buddy.membership_checks() - before, 8);
            }
        }
        points.push(self.observe(&buddy, "empty", (0, 0), (1, returned)));
        returned += trim(&mut buddy, 1);
        points.push(self.observe(&buddy, "empty_trimmed", (0, 0), (0, returned)));
        #[cfg(feature = "diagnostics")]
        assert!(buddy.membership_checks() >= self.order.len());
        Pool::close(buddy);
        Replay {
            points,
            result: Datum {
                units_per_iter: units,
                digest: mix(digest, returned),
            },
        }
    }

    pub(super) fn run(&self, config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
        let spec = self.plan(seed);
        let stage = config.inputs().stage;
        if stage == Stage::Plan {
            return out.plan(config, &spec);
        }
        if stage != Stage::Verify && stage != spec.lane {
            return Ok(());
        }
        #[cfg(not(feature = "diagnostics"))]
        let replays = [
            ("inline", self.replay(Table::<Native>::new())),
            (
                "borrowed",
                self.replay(Borrowed::<Native>::new(
                    Page::new().prefix(Pool::table_bytes()),
                )),
            ),
            (
                "allocated",
                self.replay(Allocated::<_, Native>::new(HostSystem)),
            ),
        ];
        #[cfg(feature = "diagnostics")]
        let replays = [
            ("native", self.replay(Table::<Native>::new())),
            ("index16", self.replay(Table::<Index16>::new())),
            ("index32", self.replay(Table::<Index32>::new())),
        ];
        for (label, replay) in &replays {
            check(replay.result, spec.expected);
            if stage == spec.lane {
                for point in &replay.points {
                    point.record(out, &spec, label)?;
                }
            }
        }
        if stage == Stage::Verify {
            out.check(&spec, replays[0].1.result)?;
        }
        Ok(())
    }
}

fn trim<M: Metadata>(buddy: &mut Engine<'_, M>, count: usize) -> usize {
    let report = buddy.try_trim(usize::MAX).expect("whole-lease return");
    assert_eq!(report, TrimReport::new(count * PAGE, count));
    report.bytes_released()
}

impl Point {
    fn record(&self, out: &mut Output, spec: &Workload<'_>, label: &str) -> Result<()> {
        let u = self.usage;
        let mut metric = |key, value: usize, unit| {
            out.observation(
                spec,
                label,
                Observation {
                    stage: self.stage,
                    key,
                    index: 0,
                    value: Some(value as u128),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        metric("live", self.live, "block")?;
        metric("data_leases", u.active_roots, "root")?;
        for (key, bytes) in [
            ("requested", self.requested),
            ("occupied_classes", self.rounded),
            ("rounding", self.rounded - self.requested),
            ("leased", u.retained_bytes),
            ("lease_free", u.retained_bytes - self.rounded),
            ("returned_total", self.returned),
            ("source_backing", ROOTS * PAGE),
            ("handle", u.handle_bytes),
            ("control_in_handle", u.control_bytes),
            ("table_reserved", u.reserved_bytes),
            ("external_table", u.external_bytes),
            ("bitmap_in_table", u.plan.bitmap_bytes * u.plan.roots),
            ("link_width", u.plan.link_bytes),
        ] {
            metric(key, bytes, "byte")?;
        }
        #[cfg(feature = "diagnostics")]
        {
            metric("buddy_checks_total", self.checks, "check")?;
            metric("lookup_branches_total", self.branches, "branch")?;
        }
        Ok(())
    }
}

fn check(actual: Datum, expected: Datum) {
    assert_eq!(actual.units_per_iter, expected.units_per_iter);
    assert_eq!(actual.digest, expected.digest);
}
