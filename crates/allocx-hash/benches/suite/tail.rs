use crate::{
    adapters::{LocalMap, LocalSet, StdMap, StdSet, Table},
    traces::{Case, Generator, Trace},
};
use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

pub(crate) struct Tail;

impl Tail {
    pub(crate) fn run(config: &BenchConfig, out: &mut Output, n: usize, seed: u64) -> Result<()> {
        if config.inputs().part != "tail" {
            return Err(Error::other("expected tail part"));
        }
        for scale in [750, 875, 950] {
            let tr = Generator::make(n * scale / 1000, seed);
            cases::<LocalMap>(config, out, &tr, scale, "allocx")?;
            cases::<LocalSet>(config, out, &tr, scale, "allocx")?;
            cases::<StdMap>(config, out, &tr, scale, "std")?;
            cases::<StdSet>(config, out, &tr, scale, "std")?;
        }
        Ok(())
    }
}

fn cases<T: Table>(
    config: &BenchConfig,
    out: &mut Output,
    tr: &Trace,
    scale: usize,
    side: &str,
) -> Result<()> {
    if config.inputs().stage == Stage::Verify {
        T::verify(tr, Case::Churn);
    }
    for op in ["clock", "delete", "insert", "hit", "miss", "grow", "drop"] {
        if matches!(op, "grow" | "drop") && !Generator::cases(scale).contains(&Case::Grow) {
            continue;
        }
        let id = format!("tail.{side}.{}.{op}.{scale}", T::KIND);
        let expected = match op {
            "clock" => tr.hits[0],
            "delete" => value::<T>(tr.hits[0]),
            "hit" => value::<T>(tr.fresh[0]),
            "drop" => tr.keys.len() as u64,
            _ => 0,
        };
        let spec = Workload {
            id: &id,
            lane: Stage::Tail,
            seed: tr.seed,
            items: tr.keys.len() as u64,
            unit: "operation",
            setup: match op {
                "grow" => "insert last input after natural-growth prefix; resize not guaranteed",
                "drop" => "drop one separately prefilled table",
                "clock" => "black-box key only",
                _ => "first rotation only; prefill and predecessors outside span",
            },
            allocator: if side == "std" {
                "std System"
            } else {
                "HostSystem"
            },
            trace_digest: tr.signature,
            expected: Datum {
                units_per_iter: 1,
                digest: expected,
            },
            comparison: Comparison::Absolute,
        };
        match config.inputs().stage {
            Stage::Plan => out.plan(config, &spec)?,
            Stage::Verify => out.check(&spec, sample::<T>(tr, op).0)?,
            Stage::Tail => out.execute_timed(
                config,
                &spec,
                |_| Err(Error::other("absolute lane")),
                |n| {
                    if n != 1 {
                        return Err(Error::other("tail arm must contain one operation"));
                    }
                    Ok(sample::<T>(tr, op))
                },
            )?,
            _ => return Err(Error::other("tail-only build")),
        }
    }
    Ok(())
}

fn value<T: Table>(k: u64) -> u64 {
    if T::SET { k } else { Generator::value(k) }
}

fn measure(f: impl FnOnce() -> u64) -> (Datum, Duration) {
    let start = Instant::now();
    let digest = black_box(f());
    let elapsed = start.elapsed();
    (
        Datum {
            units_per_iter: 1,
            digest,
        },
        elapsed,
    )
}

fn sample<T: Table>(tr: &Trace, op: &str) -> (Datum, Duration) {
    let k = tr.hits[0];
    let f = tr.fresh[0];
    if op == "clock" {
        return measure(|| black_box(k));
    }
    if op == "grow" {
        let (&last, prefix) = tr.keys.split_last().expect("non-empty trajectory");
        let mut t = T::empty(tr.builder);
        for &i in prefix {
            assert!(t.put(i, Generator::value(i)).is_none());
        }
        let sample = measure(|| u64::from(t.put(last, Generator::value(last)).is_some()));
        assert_eq!(t.len(), tr.keys.len());
        assert_eq!(t.get(last), Some(value::<T>(last)));
        return sample;
    }
    let mut t = black_box(T::build(tr, true));
    if op == "drop" {
        let size = t.len() as u64;
        return measure(|| {
            drop(t);
            size
        });
    }
    if op == "delete" {
        let sample = measure(|| t.erase(k).expect("old key"));
        assert_eq!(t.get(k), None);
        return sample;
    }
    assert_eq!(t.erase(k), Some(value::<T>(k)));
    if op == "insert" {
        let sample = measure(|| u64::from(t.put(f, Generator::value(f)).is_some()));
        assert_eq!(t.get(f), Some(value::<T>(f)));
        return sample;
    }
    assert!(t.put(f, Generator::value(f)).is_none());
    if op == "hit" {
        return measure(|| t.get(f).expect("fresh key"));
    }
    assert_eq!(t.get(f), Some(value::<T>(f)));
    measure(|| u64::from(t.get(tr.miss[0]).is_some()))
}
