//! Model-domain rebuilds: S, M and O overlap; they are not three additive costs.
use crate::{
    measurements::{Metric, Series},
    traces::Build,
};
use allocx_bench::{BenchConfig, Comparison, Datum, Failure, Output, Stage, Workload};
use allocx_core::{AllocError, Endpoint, Rebuild, ReserveError};
use allocx_hash::{HashMap, HashSet};
use allocx_quota::{Book, BudgetLimits, Overlap};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};
use std::num::NonZeroUsize;

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained as Selected;

#[cfg(not(feature = "tpht-chained"))]
use allocx_hash::Swiss as Selected;

#[derive(Clone, Copy)]
struct Peak {
    stage: usize,
    metadata: usize,
    overlap: usize,
}

#[derive(Clone, Copy)]
struct Limit {
    port: Peak,
    blocks: usize,
    fail: usize,
}

struct Trial {
    label: &'static str,
    peak: Peak,
    requested: usize,
    before: usize,
    after: usize,
    seen: usize,
    prefix: usize,
    digest: u64,
}

pub(crate) struct Failures;

impl Failures {
    pub(crate) fn run(config: &BenchConfig, output: &mut Output, seed: u64) {
        for kind in ["map", "set"] {
            let cases = trials(kind, seed);
            let n = cases[0].prefix;
            let id = format!("budget.{kind}");
            for lane in [Stage::Failure, Stage::Metrics] {
                let selected = if lane == Stage::Failure {
                    &cases[2..]
                } else {
                    &cases
                };
                let expected = selected.iter().fold(seed, |sum, t| {
                    let contents = (0..t.prefix as u64).fold(seed, |a, k| {
                        a.rotate_left(17) ^ if kind == "map" { !k } else { k }
                    });
                    sum.rotate_left(7) ^ contents ^ (t.seen as u64)
                });
                let spec = Workload {
                    id: &id,
                    lane,
                    seed,
                    items: n as u64,
                    unit: "rebuild",
                    setup: "prefill to capacity after reserve(120); one growth insertion per independent trial",
                    allocator: "Book + Overlap + FaultInjectingAllocator + ModelAllocator",
                    trace_digest: seed ^ n as u64,
                    expected: Datum {
                        units_per_iter: selected.len() as u64,
                        digest: expected,
                    },
                    comparison: Comparison::Absolute,
                };
                match config.inputs().stage {
                    Stage::Plan => output.plan(config, &spec).expect("budget plan"),
                    Stage::Verify => {
                        let digest = selected.iter().fold(seed, |sum, t| {
                            sum.rotate_left(7) ^ t.digest ^ (t.seen as u64)
                        });
                        output
                            .check(
                                &spec,
                                Datum {
                                    units_per_iter: selected.len() as u64,
                                    digest,
                                },
                            )
                            .expect("budget replay");
                    }
                    stage if stage == lane => {
                        for t in selected {
                            if lane == Stage::Failure {
                                output
                                    .failure(
                                        &spec,
                                        Failure {
                                            step: t.prefix as u64,
                                            cause: t.label,
                                            expected: true,
                                            completed: t.prefix as u64,
                                            returned: 1,
                                            live_before: t.before as u64,
                                            live_after: t.after as u64,
                                            digest: t.digest,
                                        },
                                    )
                                    .expect("refusal");
                            } else {
                                Series::new(output, &spec, "candidate").emit(
                                    t.label,
                                    &[
                                        Metric::new("stage", t.peak.stage, "byte"),
                                        Metric::new("metadata", t.peak.metadata, "byte"),
                                        Metric::new("overlap", t.peak.overlap, "byte"),
                                        Metric::new("peak_requested", t.requested, "byte"),
                                        Metric::new("prefix", t.prefix, "item"),
                                        Metric::new("requests", t.seen, "call"),
                                        Metric::new("live_before", t.before, "byte"),
                                        Metric::new("live_after", t.after, "byte"),
                                        Metric::new("post_drop", 0, "byte"),
                                    ],
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn trials(kind: &str, seed: u64) -> Vec<Trial> {
    let unlimited = Limit {
        port: Peak {
            stage: usize::MAX,
            metadata: usize::MAX,
            overlap: usize::MAX,
        },
        blocks: usize::MAX,
        fail: 0,
    };
    let observed = exercise(kind, "observe", unlimited, seed);
    let limit = Limit {
        port: observed.peak,
        blocks: 3,
        fail: 0,
    };
    let mut out = vec![observed, exercise(kind, "exact", limit, seed)];
    for label in ["S-1", "M-1", "O-1", "two-block", "fail-new", "fail-scratch"] {
        let mut short = limit;
        match label {
            "S-1" => short.port.stage -= 1,
            "M-1" => short.port.metadata -= 1,
            "O-1" => short.port.overlap -= 1,
            "two-block" => short.blocks = 2,
            "fail-new" => short.fail = 2,
            _ => short.fail = 3,
        }
        let t = exercise(kind, label, short, seed);
        assert_eq!(t.before, t.after);
        assert_eq!(t.prefix + 1, out[0].prefix);
        out.push(t);
    }
    out
}

fn exercise(kind: &str, label: &'static str, limit: Limit, seed: u64) -> Trial {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 1 << 20,
        max_alignment: 4096,
        max_metadata_records: 8,
    })
    .expect("model");
    let gate = FaultInjectingAllocator::new(&model, NonZeroUsize::new(limit.fail));
    let book = Book::<2>::new(
        BudgetLimits::unlimited()
            .with_transient(limit.port.stage)
            .with_metadata(limit.port.metadata)
            .with_overlap(limit.port.overlap, limit.blocks),
    );
    let alloc = Overlap::new(&gate, book.bind::<Endpoint>().expect("endpoint"));
    let port = book.bind::<Rebuild>().expect("table");
    let ok = matches!(label, "observe" | "exact");
    let expected = if limit.fail != 0 {
        AllocError::exhausted()
    } else {
        AllocError::quota_exceeded()
    };
    macro_rules! exercise {
        ($table:expr,$put:expr,$value:expr) => {{
            let mut t = $table;
            t.try_reserve(120).expect("initial block");
            let n = t.capacity() as u64;
            for k in 0..n {
                ($put)(&mut t, k).expect("reserved input");
            }
            let original = book.snapshot();
            let before = model.inspect_stats().live_requested_bytes().expect("live");
            let result = ($put)(&mut t, n);
            if !ok {
                assert_eq!(result, Err(ReserveError::Alloc(expected)));
                assert_eq!(t.capacity(), n as usize);
                assert_eq!(t.get(&n), None);
                let current = book.snapshot();
                assert_eq!(current.metadata().held, original.metadata().held);
                assert_eq!(current.overlap().held, original.overlap().held);
            } else {
                result.expect("sufficient");
            }
            assert_eq!(t.len(), n as usize + usize::from(ok));
            for k in 0..t.len() as u64 {
                assert_eq!(t.get(&k), Some(&($value)(k)));
            }
            let prefix = t.len();
            let after = model.inspect_stats().live_requested_bytes().expect("live");
            let digest = (0..prefix as u64).fold(seed, |a, k| {
                a.rotate_left(17) ^ t.get(&k).copied().expect("live")
            });
            assert_eq!(book.snapshot().blocks().held, 1);
            assert_eq!(book.snapshot().transient().charged, 0);
            drop(t);
            (prefix, before, after, digest)
        }};
    }
    let (prefix, before, after, digest) = if kind == "map" {
        exercise!(
            HashMap::<u64, u64, _, _, Selected, _>::with_budget_in(Build::from(seed), alloc, port),
            |t: &mut HashMap<u64, u64, _, _, Selected, _>, k: u64| t.try_insert(k, !k).map_err(
                |e| {
                    let error = e.error();
                    assert_eq!(e.into_inputs(), (k, !k));
                    error
                }
            ),
            |k: u64| !k
        )
    } else {
        exercise!(
            HashSet::<u64, _, _, Selected, _>::with_budget_in(Build::from(seed), alloc, port),
            |t: &mut HashSet<u64, _, _, Selected, _>, k: u64| t.try_insert(k).map_err(|e| {
                let error = e.error();
                assert_eq!(e.into_value(), k);
                error
            }),
            |k| k
        )
    };
    let snapshot = book.snapshot();
    assert!(!snapshot.corrupt());
    assert_eq!(snapshot.transient().charged, 0);
    assert_eq!(snapshot.overlap().charged, 0);
    assert_eq!(snapshot.metadata().charged, 0);
    assert_eq!(snapshot.blocks().charged, 0);
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
    let peak = Peak {
        stage: snapshot.transient().peak_charged,
        metadata: snapshot.metadata().peak_charged,
        overlap: snapshot.overlap().peak_charged,
    };
    let seen = gate.requests_seen();
    assert_eq!(
        seen,
        match label {
            "S-1" | "M-1" => 1,
            "O-1" | "two-block" | "fail-new" => 2,
            _ => 3,
        }
    );
    let requested = model
        .inspect_stats()
        .peak_live_bytes()
        .expect("peak requested");
    Trial {
        label,
        peak,
        requested,
        before,
        after,
        seen,
        prefix,
        digest,
    }
}
