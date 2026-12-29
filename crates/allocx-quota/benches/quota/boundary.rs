//! Separate, serial probes. A failed resize must leave the original owner,
//! exact request, initialized byte, and committed balances untouched.

use std::{
    io::{Error, Result},
    thread::scope,
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Observation, Output, Stage, Workload,
    pin_current_worker,
};
use allocx_core::{
    AllocError, Allocate, Endpoint, InspectOutput, InspectReport, LiveBlock, Release, ResizeRange,
};
use allocx_quota::{
    Book, BudgetLimits, BudgetSnapshot, Overlap, Quota, QuotaLimits, ShardedQuota, Watermarks,
};

use super::Suite;

const PRESERVE: [ResizeRange; 1] = Suite::preserve();

pub(super) struct Evidence {
    refusals: Vec<Failure<'static>>,
    settled: BudgetSnapshot,
    full: InspectReport,
    short: InspectReport,
}

fn refused(
    step: u64,
    cause: &'static str,
    initial: usize,
    current: usize,
    marker: u8,
) -> Failure<'static> {
    assert_eq!((current, marker as usize), (initial, initial));
    Failure {
        step,
        cause,
        expected: true,
        completed: 1,
        returned: 0,
        live_before: initial as u64,
        live_after: current as u64,
        digest: u64::from(marker),
    }
}

fn reject_growth<A: Release>(alloc: &A, ptr: &mut LiveBlock, old: usize, new: usize) -> u8 {
    // SAFETY: All callers pass a unique owner from this domain, its
    // original size/alignment, and exactly one initialized byte at offset 0.
    assert_eq!(ptr.request(), Suite::request(old));
    // SAFETY: No aliases remain and the prefix is uniquely owned.
    let result = unsafe { alloc.try_resize(ptr, Suite::request(new).exact(), &PRESERVE) };
    assert_eq!(result, Err(AllocError::quota_exceeded()));
    // SAFETY: A failed resize leaves the original owner and its marker live.
    unsafe { ptr.pointer().read() }
}

fn sharded(old: usize, refusals: &mut Vec<Failure<'static>>) {
    let limits = QuotaLimits::new(old + 8, 1);
    let marks = Watermarks::new(QuotaLimits::new(8, 0), QuotaLimits::new(old, 1));
    let mut root = ShardedQuota::<_, 2>::try_new(HostSystem, limits, marks).expect("two lanes");
    let first = root.lane(0).expect("allocate lane");
    let second = root.lane(1).expect("retirement lane");
    let mut ptr = first
        .try_allocate(Suite::request(old).exact())
        .expect("one block");
    // SAFETY: The unique fresh request contains at least one byte.
    unsafe { ptr.pointer().write(old as u8) };
    let before = root.try_snapshot().expect("live owner");
    assert_eq!(
        (before.live_requested_bytes(), before.live_blocks()),
        (old, 1)
    );
    assert_eq!(
        second
            .try_allocate(Suite::request(1).exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
    );
    let after = root.try_snapshot().expect("block refusal");
    assert_eq!(after.live_blocks(), 1);
    // SAFETY: The refused allocation did not touch the original marker.
    let marker = unsafe { ptr.pointer().read() };
    refusals.push(refused(
        1,
        "sharded.blocks",
        old,
        after.live_requested_bytes(),
        marker,
    ));
    let marker = reject_growth(&second, &mut ptr, old, old + 9);
    let after = root.try_snapshot().expect("byte refusal");
    assert_eq!(after.live_blocks(), 1);
    refusals.push(refused(
        2,
        "sharded.bytes",
        old,
        after.live_requested_bytes(),
        marker,
    ));
    // SAFETY: The same root owns both lanes. Neither refusal consumed ptr.
    unsafe { second.release(ptr) };
    root.reclaim_idle().expect("drain both lanes");
    assert_eq!(root.snapshot_mut().expect("drained").global(), limits);
}

fn probe(old: usize) -> Evidence {
    let mut refusals = Vec::new();
    sharded(old, &mut refusals);
    let new = old + 64;
    let book = Book::<1>::new(
        BudgetLimits::unlimited()
            .with_overlap(old + new, 2)
            .with_transient(new),
    );
    let endpoint = Overlap::new(HostSystem, book.bind::<Endpoint>().expect("one slot"));
    let quota = Quota::new(endpoint, QuotaLimits::new(new + 1, 1));
    let mut ptr = quota
        .try_allocate(Suite::request(old).exact())
        .expect("initial");
    // SAFETY: The newly allocated block is nonempty and uniquely held.
    unsafe { ptr.pointer().write(old as u8) };
    let live = quota.stats();
    assert_eq!((live.live_requested_bytes(), live.live_blocks()), (old, 1));
    let before = book.snapshot();
    assert_eq!(
        quota
            .try_allocate(Suite::request(1).exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
    );
    assert_eq!(quota.stats(), live);
    // SAFETY: The original block remains live and contains its first byte.
    let marker = unsafe { ptr.pointer().read() };
    refusals.push(refused(
        1,
        "logical.blocks",
        old,
        quota.stats().live_requested_bytes(),
        marker,
    ));
    let marker = reject_growth(&quota, &mut ptr, old, new + 2);
    assert_eq!(quota.stats(), live);
    assert_eq!(book.snapshot(), before);
    refusals.push(refused(
        2,
        "logical.bytes",
        old,
        quota.stats().live_requested_bytes(),
        marker,
    ));

    // Logical admission succeeds, but the inner transient cut refuses by one.
    let marker = reject_growth(&quota, &mut ptr, old, new + 1);
    assert_eq!(quota.stats(), live);
    let denied = book.snapshot();
    assert_eq!(denied.transient().rejected, 1);
    assert_eq!(denied.transient().attempted, new + 1);
    assert_eq!(denied.transient().charged, 0);
    assert_eq!(denied.transient().peak_charged, 0);
    assert_eq!(denied.overlap(), before.overlap());
    assert_eq!(denied.blocks(), before.blocks());
    refusals.push(refused(
        3,
        "inner.transient",
        old,
        quota.stats().live_requested_bytes(),
        marker,
    ));

    // SAFETY: All rejections preserved the exact request and the initialized
    // first byte. A successful resize transfers that byte to its replacement.
    unsafe { quota.try_resize(&mut ptr, Suite::request(new).exact(), &PRESERVE) }
        .expect("retry fits both overlap and staging");
    // SAFETY: The copied byte is initialized in the unique replacement.
    assert_eq!(unsafe { ptr.pointer().read() } as usize, old);
    assert_eq!(quota.stats().live_requested_bytes(), new);
    assert_eq!(quota.stats().live_blocks(), 1);
    let settled = book.snapshot();
    assert_eq!(
        (settled.overlap().held, settled.overlap().charged),
        (new, new)
    );
    assert_eq!(settled.overlap().peak_held, old + new);
    assert_eq!((settled.blocks().held, settled.blocks().peak_held), (1, 2));
    assert_eq!(
        (
            settled.transient().peak_charged,
            settled.transient().charged
        ),
        (new, 0)
    );
    let full = InspectOutput::new(&mut [None; 8], &mut [None; 80])
        .expect("full buffers")
        .capture(&book);
    let short = InspectOutput::new(&mut [None; 1], &mut [None; 1])
        .expect("short buffers")
        .capture(&book);
    assert_eq!((full.nodes_written(), full.counters_written()), (8, 68));
    assert!(!full.nodes_truncated() && !full.counters_truncated());
    assert!(short.nodes_truncated() && short.counters_truncated());
    assert_eq!((short.nodes_written(), short.counters_written()), (1, 1));
    assert_eq!(book.snapshot(), settled);
    // SAFETY: Replacement belongs to this endpoint and exact new layout.
    unsafe { quota.release(ptr) };
    assert_eq!(quota.stats(), Default::default());
    book.stop_admission();
    assert!(book.is_drained());
    Evidence {
        refusals,
        settled,
        full,
        short,
    }
}

impl Evidence {
    fn outcome(&self) -> Datum {
        Datum {
            units_per_iter: self.refusals.len() as u64,
            digest: self.refusals.iter().map(|row| row.digest).sum::<u64>()
                + self.settled.overlap().peak_held as u64
                + self.settled.transient().peak_charged as u64,
        }
    }

    fn observe(&self, work: &Workload<'_>, out: &mut Output) -> Result<()> {
        let state = self.settled;
        let mut record = |stage: &str, key: &str, value: usize, unit: &str| {
            out.observation(
                work,
                "Book.local",
                Observation {
                    stage,
                    key,
                    index: 0,
                    value: Some(value as u128),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        record("resized", "held", state.overlap().held, "bytes")?;
        record(
            "resized",
            "peak_overlap",
            state.overlap().peak_held,
            "bytes",
        )?;
        record("resized", "peak_blocks", state.blocks().peak_held, "blocks")?;
        record(
            "resized",
            "peak_transient",
            state.transient().peak_charged,
            "bytes",
        )?;
        record(
            "resized",
            "attempted_transient",
            state.transient().attempted,
            "bytes",
        )?;
        record(
            "resized",
            "transient_denials",
            state.transient().rejected,
            "requests",
        )?;
        for (stage, report) in [("inspect_full", self.full), ("inspect_short", self.short)] {
            record(stage, "nodes", report.nodes_written(), "nodes")?;
            record(stage, "counters", report.counters_written(), "counters")?;
            record(
                stage,
                "nodes_truncated",
                report.nodes_truncated() as usize,
                "flag",
            )?;
            record(
                stage,
                "counters_truncated",
                report.counters_truncated() as usize,
                "flag",
            )?;
        }
        Ok(())
    }

    pub(super) fn run(config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
        let inputs = config.inputs();
        if !matches!(
            inputs.stage,
            Stage::Plan | Stage::Verify | Stage::Metrics | Stage::Failure
        ) {
            return Ok(());
        }
        let old = 16 + (seed % 49) as usize;
        let new = old + 64;
        let setup = format!(
            "serial probes: {old}->{new}; one live owner; byte, block, staging denial; retry, inspect, drain"
        );
        for lane in [Stage::Metrics, Stage::Failure] {
            let work = Workload {
                id: "quota.boundary.v1",
                lane,
                seed,
                items: 5,
                unit: "refusal",
                setup: &setup,
                allocator: "System; two ShardedQuota lanes, then Quota<Overlap> with local Book",
                trace_digest: old as u64,
                expected: Datum {
                    units_per_iter: 5,
                    digest: (5 * old + old + new + new) as u64,
                },
                comparison: Comparison::Absolute,
            };
            match inputs.stage {
                Stage::Plan => out.plan(config, &work)?,
                Stage::Verify | Stage::Metrics | Stage::Failure
                    if inputs.stage == Stage::Verify || inputs.stage == lane =>
                {
                    // Never narrow the coordinator mask: later seeds may spawn
                    // more workers. Even these serial probes run pinned.
                    let evidence = scope(|scope| {
                        scope
                            .spawn(|| {
                                pin_current_worker(inputs.cpus[0])?;
                                Ok::<_, Error>(probe(old))
                            })
                            .join()
                            .expect("serial probe")
                    })?;
                    if inputs.stage == Stage::Verify {
                        out.check(&work, evidence.outcome())?;
                    } else if lane == Stage::Metrics {
                        evidence.observe(&work, out)?;
                    } else {
                        for rejection in evidence.refusals {
                            out.failure(&work, rejection)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
