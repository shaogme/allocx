use crate::traces::Build;
use allocx_core::{AllocError, Endpoint, Rebuild, ReserveError};
use allocx_hash::{HashMap, HashSet};
use allocx_quota::{Book, BudgetLimits, Overlap};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};
use std::num::NonZeroUsize;

#[cfg(feature = "hash-tpht")]
use allocx_hash::TphtChained as Selected;

#[cfg(not(feature = "hash-tpht"))]
use allocx_hash::Swiss as Selected;

pub(crate) struct Failure;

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

impl Failure {
    pub(crate) fn run() {
        println!("kind,case,prefix,requests,stage,metadata,overlap,peak,after,status");
        let mut limit = Limit {
            port: Peak {
                stage: usize::MAX,
                metadata: usize::MAX,
                overlap: usize::MAX,
            },
            blocks: usize::MAX,
            fail: 0,
        };
        for kind in ["map", "set"] {
            let peak = Self::exercise(kind, "observe", limit);
            limit.port = peak;
            limit.blocks = 3;
            Self::exercise(kind, "exact", limit);
            let mut short = limit;
            short.port.stage -= 1;
            Self::exercise(kind, "S-1", short);
            short = limit;
            short.port.metadata -= 1;
            Self::exercise(kind, "M-1", short);
            short = limit;
            short.port.overlap -= 1;
            Self::exercise(kind, "O-1", short);
            Self::exercise(kind, "two-block", Limit { blocks: 2, ..limit });
            Self::exercise(kind, "fail-new", Limit { fail: 2, ..limit });
            Self::exercise(kind, "fail-scratch", Limit { fail: 3, ..limit });
            limit = Limit {
                port: Peak {
                    stage: usize::MAX,
                    metadata: usize::MAX,
                    overlap: usize::MAX,
                },
                blocks: usize::MAX,
                fail: 0,
            };
        }
    }

    fn exercise(kind: &str, label: &str, limit: Limit) -> Peak {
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
                let result = ($put)(&mut t, n);
                if !ok {
                    assert_eq!(result, Err(ReserveError::Alloc(expected)));
                    assert_eq!(t.capacity(), n as usize);
                    assert_eq!(t.get(&n), None);
                    let current = book.snapshot();
                    assert_eq!(current.metadata.held, original.metadata.held);
                    assert_eq!(current.overlap.held, original.overlap.held);
                } else {
                    result.expect("sufficient");
                }
                assert_eq!(t.len(), n as usize + usize::from(ok));
                for k in 0..t.len() as u64 {
                    assert_eq!(t.get(&k), Some(&($value)(k)));
                }
                let prefix = t.len();
                assert_eq!(book.snapshot().blocks.held, 1);
                assert_eq!(book.snapshot().transient.charged, 0);
                drop(t);
                prefix
            }};
        }
        let prefix = if kind == "map" {
            exercise!(
                HashMap::<u64, u64, _, _, Selected, _>::with_budget_in(Build::from(1), alloc, port),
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
                HashSet::<u64, _, _, Selected, _>::with_budget_in(Build::from(1), alloc, port),
                |t: &mut HashSet<u64, _, _, Selected, _>, k: u64| t.try_insert(k).map_err(|e| {
                    let error = e.error();
                    assert_eq!(e.into_value(), k);
                    error
                }),
                |k| k
            )
        };
        let snapshot = book.snapshot();
        assert!(!snapshot.corrupt);
        assert_eq!(snapshot.transient.charged, 0);
        assert_eq!(snapshot.overlap.charged, 0);
        assert_eq!(snapshot.metadata.charged, 0);
        assert_eq!(snapshot.blocks.charged, 0);
        assert_eq!(model.inspect_stats().live_blocks(), Some(0));
        let peak = Peak {
            stage: snapshot.transient.peak_charged,
            metadata: snapshot.metadata.peak_charged,
            overlap: snapshot.overlap.peak_charged,
        };
        let seen = gate.requests_seen();
        let status = if ok {
            "ok"
        } else if limit.fail == 0 {
            "denied"
        } else {
            "upstream"
        };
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
        println!(
            "{kind},{label},{prefix},{seen},{},{},{},{requested},0,{status}",
            peak.stage, peak.metadata, peak.overlap
        );
        peak
    }
}
