use std::{
    cell::Cell,
    io::{Error, Result},
    num::NonZeroUsize,
    ptr::from_ref,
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
    clones: usize,
    moved_addresses: usize,
    allocations: usize,
}

struct Rejection {
    requests: usize,
    before: usize,
    after: usize,
}

// This payload only exists in the audit lane; it lets the benchmark distinguish
// actual user Clone calls from logical transfers through the rebuilt tree.
#[derive(Debug)]
struct Counted<'a>(u32, &'a Cell<usize>);

impl Clone for Counted<'_> {
    fn clone(&self) -> Self {
        self.1.set(self.1.get() + 1);
        Self(self.0, self.1)
    }
}

impl PartialEq for Counted<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for Counted<'_> {}

fn peak(seed: u64) -> Result<Peak> {
    let a = TracingAllocator::new(HostSystem, 1024).map_err(Error::other)?;
    let clones = Cell::new(0);
    let mut m = RangeMap::new_in(&a);
    for i in 0..128_u32 {
        m.try_assign(4 * i..4 * i + 2, Counted(i, &clones))
            .expect("host memory");
    }
    let survivors: Vec<_> = m
        .segments()
        .filter(|s| *s.end_exclusive <= 61 || *s.start >= 260)
        .map(|s| (*s.start, from_ref(s.value)))
        .collect();
    let pre = a.try_snapshot().map_err(Error::other)?.events.len();
    let v = (seed % 7) as u32 + 140;
    clones.set(0);
    m.try_assign(61..260, Counted(v, &clones)).expect("rewrite");
    let post = a.try_snapshot().map_err(Error::other)?.events.len();
    let moved_addresses = survivors
        .iter()
        .filter(|(point, address)| m.value_at(point).map(from_ref) != Some(*address))
        .count();
    let count = m.segment_count();
    let removed = 128 + 2 - count;
    if count != 80 || m.value_at(&128).map(|x| x.0) != Some(v) || clones.get() != 1 {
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
    let mut allocations = 0;
    for (i, event) in snap.events.into_iter().enumerate() {
        match event {
            TraceEvent::Allocate {
                request,
                result: Ok(()),
                ..
            } => {
                current += request.layout().size();
                allocations += usize::from(i >= pre && i < post);
            }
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
    if current != 0 || high < before || high < after {
        return Err(Error::other("incomplete peak or outstanding receipts"));
    }
    Ok(Peak {
        before,
        high,
        after,
        removed,
        output: count,
        clones: clones.get(),
        moved_addresses,
        allocations,
    })
}

fn live_blocks(a: &TracingAllocator<HostSystem>) -> Result<usize> {
    let trace = a.try_snapshot().map_err(Error::other)?;
    if trace.overflowed {
        return Err(Error::other("truncated refusal trace"));
    }
    let mut live = 0_usize;
    for event in trace.events {
        match event {
            TraceEvent::Allocate { result: Ok(()), .. } => live += 1,
            TraceEvent::Release { .. } => {
                live = live
                    .checked_sub(1)
                    .ok_or_else(|| Error::other("released a receipt not in the trace"))?
            }
            _ => {}
        }
    }
    Ok(live)
}

fn reject(seed: u64) -> Result<Rejection> {
    let trace = TracingAllocator::new(HostSystem, 16).map_err(Error::other)?;
    let a = FaultInjectingAllocator::new(&trace, NonZeroUsize::new(3));
    let mut m = RangeMap::new_in(&a);
    for k in 0..64 {
        m.try_assign(4 * k..4 * k + 3, seed).expect("fill a leaf");
    }
    if a.requests_seen() != 1 {
        return Err(Error::other("test must start with one full leaf"));
    }
    let before = live_blocks(&trace)?;
    let e = m
        .try_assign(1..2, seed.wrapping_add(1))
        .expect_err("refuse the second structural reservation");
    if e.into_input() != (1..2, seed.wrapping_add(1))
        || m.segment_count() != 64
        || !m.segments().enumerate().all(|(i, s)| {
            *s.start == 4 * i as u32 && *s.end_exclusive == 4 * i as u32 + 3 && *s.value == seed
        })
    {
        return Err(Error::other(
            "rejection did not preserve map and original input",
        ));
    }
    let after = live_blocks(&trace)?;
    drop(m);
    if before != 1 || before != after || live_blocks(&trace)? != 0 {
        return Err(Error::other("reservations were not returned"));
    }
    Ok(Rejection {
        requests: a.requests_seen(),
        before,
        after,
    })
}

fn local() -> Result<usize> {
    // This is a structural tripwire, not an additional timing case. Spread
    // equal-sized replacements across the beginning, middle and end.
    let a = FaultInjectingAllocator::new(HostSystem, None);
    let mut completed = 0;
    for size in [256, 4096_u32] {
        let mut m = RangeMap::new_in(&a);
        for i in 0..size {
            m.try_assign(4 * i..4 * i + 2, i).expect("sparse table");
        }
        let observed = a.requests_seen();
        let anchor = from_ref(m.value_at(&4).expect("existing payload"));
        for point in [16, 2 * size, 4 * size - 20] {
            m.try_assign(point..point + 2, size)
                .expect("local replacement");
            if m.value_at(&point) != Some(&size)
                || m.segment_count() != size as usize
                || a.requests_seen() != observed
                || m.value_at(&4).map(from_ref) != Some(anchor)
            {
                return Err(Error::other(
                    "local replacement moved distant work or allocated",
                ));
            }
            completed += 1;
        }
    }
    Ok(completed)
}

impl Audit {
    pub fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        for &seed in &input.seeds {
            for (lane, id) in [
                (Stage::Space, "rangemap.peak"),
                (Stage::Space, "rangemap.locality"),
                (Stage::Failure, "rangemap.reject"),
            ] {
                let (items, digest) = match id {
                    "rangemap.peak" => (128, 80),
                    "rangemap.locality" => (4096, 6),
                    _ => (64, 3),
                };
                let expected = Datum {
                    units_per_iter: 1,
                    digest,
                };
                let w = Workload {
                    id,
                    lane,
                    seed,
                    items,
                    unit: "edit",
                    setup: "exact receipt trace or checked local success",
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
                            digest: match id {
                                "rangemap.peak" => peak(seed)?.output as u64,
                                "rangemap.locality" => local()? as u64,
                                _ => reject(seed)?.requests as u64,
                            },
                        },
                    )?,
                    Stage::Space if id == "rangemap.peak" => {
                        let p = peak(seed)?;
                        for (key, (value, unit)) in [
                            ("old", (p.before, "byte")),
                            ("overlap_peak", (p.high, "byte")),
                            ("new", (p.after, "byte")),
                            ("retired", (p.removed, "segment")),
                            ("output", (p.output, "segment")),
                            ("survivors", (128 - p.removed, "segment")),
                            (
                                "survivor_value_addresses_changed",
                                (p.moved_addresses, "segment"),
                            ),
                            ("structural_allocations", (p.allocations, "call")),
                            ("value_clone_calls", (p.clones, "call")),
                        ] {
                            output.observation(
                                &w,
                                "candidate",
                                Observation {
                                    stage: "local-edit",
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
                    Stage::Space if id == "rangemap.locality" => {
                        let edits = local()?;
                        output.observation(
                            &w,
                            "candidate",
                            Observation {
                                stage: "head-middle-tail",
                                key: "zero_structural_allocation_edits",
                                index: 0,
                                value: Some(edits as u128),
                                unit: "edit",
                                quality: "exact",
                                reason: "",
                            },
                        )?;
                    }
                    Stage::Failure if lane == Stage::Failure => {
                        let rejected = reject(seed)?;
                        output.failure(
                            &w,
                            Failure {
                                step: rejected.requests as u64,
                                cause: "injected-exhausted",
                                expected: true,
                                completed: 64,
                                returned: 1,
                                live_before: rejected.before as u64,
                                live_after: rejected.after as u64,
                                digest: rejected.requests as u64,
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
