use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Observation, Output, Stage, Workload,
};
use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, Release};
use allocx_indexmap::{IndexMap, ReservePolicy};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder, TraceEvent, TracingAllocator};
use std::{
    io::{Error, Result},
    mem::{MaybeUninit, size_of},
    num::NonZeroUsize,
    ptr::from_ref,
};

use crate::timing::Seed;

const ROWS: usize = 14;

struct Peak {
    before: usize,
    high: usize,
    after: usize,
    count: usize,
}

struct Growth {
    requested: usize,
    access: usize,
    resize_attempts: usize,
    relocated_bytes: usize,
    count: usize,
}

#[repr(align(65536))]
struct Backing([MaybeUninit<u8>; 65536]);

fn bytes<K, V, A: Release, S>(map: &IndexMap<K, V, A, S>) -> usize {
    let stats = map.storage_stats();
    stats.entry_requested_bytes + stats.directory_bytes
}

fn prepared<A: Release>(seed: u64, a: A) -> Result<IndexMap<u64, u64, A, Seed>> {
    let mut m = IndexMap::try_with_capacity_and_hasher_in(ROWS, Seed::new(seed), a)
        .map_err(Error::other)?;
    for i in 0..ROWS as u64 {
        m.try_insert(i, i ^ seed)
            .map_err(|e| Error::other(e.error()))?;
    }
    Ok(m)
}

fn peak(seed: u64) -> Result<Peak> {
    let a = TracingAllocator::new(HostSystem, 32).map_err(Error::other)?;
    let mut map = prepared(seed, &a)?;
    let before = bytes(&map);
    map.try_insert(ROWS as u64, seed)
        .map_err(|e| Error::other(e.error()))?;
    let before_drop = a.try_snapshot().map_err(Error::other)?.events.len();
    let after = bytes(&map);
    let count = map.len();
    if !map
        .iter()
        .take(ROWS)
        .map(|(&k, &v)| (k, v))
        .eq((0..ROWS as u64).map(|i| (i, i ^ seed)))
    {
        return Err(Error::other("old entries changed"));
    }
    drop(map);
    let snapshot = a.try_snapshot().map_err(Error::other)?;
    if snapshot.overflowed {
        return Err(Error::other("event buffer overflow"));
    }
    let mut current = 0;
    let mut high = 0;
    for (i, event) in snapshot.events.into_iter().enumerate() {
        match event {
            TraceEvent::Allocate {
                request,
                result: Ok(()),
                ..
            } => current += request.layout().size(),
            TraceEvent::Release { request, .. } => current -= request.layout().size(),
            TraceEvent::Resize {
                old,
                new,
                result: Ok(()),
                ..
            } => {
                // HostSystem uses Core's replacement implementation. The
                // inner event reports one resize, not its allocate/copy/free.
                current += new.layout().size();
                high = high.max(current);
                current -= old.layout().size();
            }
            _ => return Err(Error::other("unexpected request history")),
        }
        high = high.max(current);
        if i + 1 == before_drop && current != after {
            return Err(Error::other("new request totals disagree"));
        }
    }
    if current != 0 || high <= before || high <= after || count != ROWS + 1 {
        return Err(Error::other("incomplete growth or leaked receipts"));
    }
    Ok(Peak {
        before,
        high,
        after,
        count,
    })
}

fn grant(seed: u64, policy: ReservePolicy) -> Result<Growth> {
    let mut store = Backing([MaybeUninit::uninit(); 65536]);
    let geometry = Geometry::try_new(
        BuddyOptions {
            root_order: 16,
            min_order: 4,
        },
        1,
    )
    .map_err(Error::other)?;
    let buddy = Buddy::try_new_in(BufferSource::new(&mut store.0), geometry, Inline64K::new())
        .map_err(|_| Error::other("cannot initialize Buddy fixture"))?;
    let endpoint = GrantRecorder::<_, 8>::new(&buddy);
    let mut map = IndexMap::with_hasher_in(Seed::new(seed), &endpoint);
    for i in 0..4_u64 {
        map.try_insert_with(i, seed ^ i, policy)
            .map_err(|e| Error::other(e.error()))?;
    }
    let old = from_ref(map.get_at(0).expect("seeded").1);
    map.try_insert_with(4, seed ^ 4, policy)
        .map_err(|e| Error::other(e.error()))?;
    let changed = old != from_ref(map.get_at(0).expect("seeded").1);
    let stats = map.storage_stats();
    let value = Growth {
        requested: stats.entry_requested_bytes + stats.directory_bytes,
        access: stats.entry_granted_bytes + stats.directory_bytes,
        resize_attempts: endpoint.resizes(),
        relocated_bytes: if changed { 4 * 3 * size_of::<u64>() } else { 0 },
        count: map.len(),
    };
    drop(map);
    if endpoint.live() != 0 || endpoint.mismatches() != 0 || buddy.live_blocks() != 0 {
        return Err(Error::other("unretired exact block"));
    }
    Ok(value)
}

fn refuse(seed: u64, offset: usize) -> Result<(usize, usize)> {
    let a = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(offset));
    let mut m = prepared(seed, &a)?;
    let before = bytes(&m);
    let error = m
        .try_insert(ROWS as u64, seed)
        .expect_err("injected refusal");
    if error.error() != AllocError::exhausted().into()
        || error.into_value() != (ROWS as u64, seed)
        || m.len() != ROWS
        || m.insertion_capacity() != ROWS
        || !m
            .iter()
            .map(|(&k, &v)| (k, v))
            .eq((0..ROWS as u64).map(|i| (i, i ^ seed)))
        || bytes(&m) != before
    {
        return Err(Error::other(
            "failure did not leave old receipts and ordered entries intact",
        ));
    }
    Ok((before, a.requests_seen()))
}

fn metric(
    out: &mut Output,
    w: &Workload<'_>,
    implementation: &str,
    key: &str,
    (value, unit): (usize, &str),
) -> Result<()> {
    out.observation(
        w,
        implementation,
        Observation {
            stage: "one-growth-boundary",
            key,
            index: 0,
            value: Some(value as u128),
            unit,
            quality: "exact",
            reason: "",
        },
    )
}

struct Case {
    id: &'static str,
    lane: Stage,
    items: usize,
    expected: usize,
    setup: &'static str,
}

const CASES: [Case; 3] = [
    Case {
        id: "indexmap.peak",
        lane: Stage::Space,
        items: ROWS + 1,
        expected: ROWS + 1,
        setup: "HostSystem exact replacement; reconstruct in-flight client requests",
    },
    Case {
        id: "indexmap.grant",
        lane: Stage::Space,
        items: 5,
        expected: 5,
        setup: "real Buddy, exact versus capped excess, same inputs",
    },
    Case {
        id: "indexmap.refuse",
        lane: Stage::Failure,
        items: ROWS,
        expected: 7,
        setup: "HostSystem; fault immediately before candidate and entry renewal",
    },
];

pub struct Audit;

impl Audit {
    pub fn run(config: &BenchConfig, out: &mut Output) -> Result<()> {
        for &seed in &config.inputs().seeds {
            for Case {
                id,
                lane,
                items,
                expected,
                setup,
            } in CASES
            {
                let w = Workload {
                    id,
                    lane,
                    seed,
                    items: items as u64,
                    unit: "trajectory",
                    setup,
                    allocator: "explicit issuing endpoint",
                    trace_digest: seed ^ items as u64,
                    expected: Datum {
                        units_per_iter: 1,
                        digest: expected as u64,
                    },
                    comparison: Comparison::Absolute,
                };
                match config.inputs().stage {
                    Stage::Plan => out.plan(config, &w)?,
                    Stage::Verify => {
                        let observed = match id {
                            "indexmap.peak" => peak(seed)?.count,
                            "indexmap.grant" => {
                                let exact = grant(seed, ReservePolicy::grow_exact())?;
                                let capped = grant(seed, ReservePolicy::grow())?;
                                if exact.resize_attempts != 1
                                    || capped.resize_attempts != 0
                                    || exact.relocated_bytes == 0
                                    || capped.relocated_bytes != 0
                                    || capped.count != exact.count
                                {
                                    return Err(Error::other(
                                        "the real grant must avoid the fifth-insert resize",
                                    ));
                                }
                                capped.count
                            }
                            _ => refuse(seed, 3)?.1 + refuse(seed, 4)?.1,
                        };
                        out.check(
                            &w,
                            Datum {
                                units_per_iter: 1,
                                digest: observed as u64,
                            },
                        )?;
                    }
                    Stage::Space if id == "indexmap.peak" => {
                        let p = peak(seed)?;
                        metric(out, &w, "candidate", "before", (p.before, "byte"))?;
                        metric(out, &w, "candidate", "peak_open_requests", (p.high, "byte"))?;
                        metric(out, &w, "candidate", "after", (p.after, "byte"))?;
                    }
                    Stage::Space if id == "indexmap.grant" => {
                        for (name, policy) in [
                            ("exact", ReservePolicy::grow_exact()),
                            ("capped", ReservePolicy::grow()),
                        ] {
                            let g = grant(seed, policy)?;
                            metric(out, &w, name, "requested", (g.requested, "byte"))?;
                            metric(out, &w, name, "accessible", (g.access, "byte"))?;
                            metric(
                                out,
                                &w,
                                name,
                                "resize_attempts",
                                (g.resize_attempts, "call"),
                            )?;
                            metric(
                                out,
                                &w,
                                name,
                                "relocated_entries",
                                (g.relocated_bytes, "byte"),
                            )?;
                        }
                    }
                    Stage::Failure if lane == Stage::Failure => {
                        for offset in [3, 4] {
                            let (before, stop) = refuse(seed, offset)?;
                            out.failure(
                                &w,
                                Failure {
                                    step: stop as u64,
                                    cause: "injected-exhausted",
                                    expected: true,
                                    completed: ROWS as u64,
                                    returned: 1,
                                    live_before: before as u64,
                                    live_after: before as u64,
                                    digest: expected as u64,
                                },
                            )?;
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}
