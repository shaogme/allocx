use std::{
    io::{Error, Result},
    num::NonZeroUsize,
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Observation, Output, Stage, Workload,
};
use allocx_rangemap::RangeMap;
use allocx_testkit::{FaultInjectingAllocator, TraceEvent, TracingAllocator};

pub struct Audit;

struct Peak {
    before: usize,
    high: usize,
    after: usize,
    removed: usize,
    output: usize,
}

fn peak(seed: u64) -> Result<Peak> {
    let a = TracingAllocator::new(HostSystem, 1024).map_err(Error::other)?;
    let mut m = RangeMap::new_in(&a);
    for i in 0..128_u32 {
        m.try_assign(4 * i..4 * i + 2, i).expect("host memory");
    }
    let pre = a.try_snapshot().map_err(Error::other)?.events.len();
    let v = (seed % 7) as u32 + 140;
    m.try_assign(60..260, v).expect("rewrite");
    let post = a.try_snapshot().map_err(Error::other)?.events.len();
    let count = m.segment_count();
    let removed = 128 + 1 - count;
    if count != 79 || m.value_at(&128) != Some(&v) {
        return Err(Error::other("unexpected interval shape"));
    }
    drop(m);
    let snap = a.try_snapshot().map_err(Error::other)?;
    if snap.overflowed {
        return Err(Error::other("truncated trace"));
    }
    let mut current = 0;
    let mut high = 0;
    let mut before = 0;
    let mut after = 0;
    for (i, event) in snap.events.into_iter().enumerate() {
        match event {
            TraceEvent::Allocate {
                request,
                result: Ok(()),
                ..
            } => current += request.layout().size(),
            TraceEvent::Release { request, .. } => current -= request.layout().size(),
            _ => return Err(Error::other("unexpected allocation trace")),
        }
        if i + 1 == pre {
            before = current;
        }
        if i + 1 == post {
            after = current;
        }
        if i + 1 >= pre && i < post {
            high = high.max(current);
        }
    }
    if current != 0 || high <= before || high <= after {
        return Err(Error::other("incomplete peak or outstanding receipts"));
    }
    Ok(Peak {
        before,
        high,
        after,
        removed,
        output: count,
    })
}

fn reject(seed: u64) -> Result<usize> {
    let a = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let mut m = RangeMap::new_in(&a);
    m.try_assign(0..10, seed).expect("initial allocation");
    let e = m
        .try_assign(3..5, seed.wrapping_add(1))
        .expect_err("inject refusal");
    if e.into_input() != (3..5, seed.wrapping_add(1))
        || m.segment_count() != 1
        || m.value_at(&4) != Some(&seed)
    {
        return Err(Error::other(
            "rejection did not preserve map and original input",
        ));
    }
    Ok(a.requests_seen())
}

impl Audit {
    pub fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        for &seed in &input.seeds {
            for (lane, id) in [
                (Stage::Space, "rangemap.peak"),
                (Stage::Failure, "rangemap.reject"),
            ] {
                let items = if lane == Stage::Space { 128 } else { 1 };
                let expected = Datum {
                    units_per_iter: 1,
                    digest: if lane == Stage::Space { 79 } else { 2 },
                };
                let w = Workload {
                    id,
                    lane,
                    seed,
                    items,
                    unit: "edit",
                    setup: "bounded exact receipt trace; one complex edit",
                    allocator: "HostSystem",
                    trace_digest: seed ^ items,
                    expected,
                    comparison: Comparison::Absolute,
                };
                match input.stage {
                    Stage::Plan => output.plan(config, &w)?,
                    Stage::Verify => output.check(
                        &w,
                        Datum {
                            units_per_iter: 1,
                            digest: if lane == Stage::Space {
                                peak(seed)?.output as u64
                            } else {
                                reject(seed)? as u64
                            },
                        },
                    )?,
                    Stage::Space if lane == Stage::Space => {
                        let p = peak(seed)?;
                        for (key, (value, unit)) in [
                            ("old", (p.before, "byte")),
                            ("overlap_peak", (p.high, "byte")),
                            ("new", (p.after, "byte")),
                            ("retired", (p.removed, "segment")),
                            ("output", (p.output, "segment")),
                        ] {
                            output.observation(
                                &w,
                                "candidate",
                                Observation {
                                    stage: "rebuild",
                                    key,
                                    index: 0,
                                    value: Some(value as u128),
                                    unit,
                                    quality: "exact",
                                    reason: "",
                                },
                            )?;
                        }
                    }
                    Stage::Failure if lane == Stage::Failure => {
                        let attempts = reject(seed)?;
                        output.failure(
                            &w,
                            Failure {
                                step: attempts as u64,
                                cause: "injected-exhausted",
                                expected: true,
                                completed: 1,
                                returned: 1,
                                live_before: 1,
                                live_after: 1,
                                digest: attempts as u64,
                            },
                        )?;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}
