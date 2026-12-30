//! Observe a tree-v1 trace without duplicating the harness or its case list.

mod counters;

use std::{
    io::{Error, Result},
    time::Duration,
};

use allocx_btree::BPlus;

use allocx_bench::{Datum, Observation, Output, TreeMode, TreeProvider, TreeWord, Workload};

use self::counters::{Event, Reading};
use crate::adapter::{TestMap, TestSet};

fn check(expected: Datum, observed: Datum) -> Result<()> {
    if observed.units_per_iter != expected.units_per_iter || observed.digest != expected.digest {
        return Err(Error::other("PMU rail diverged from lookup oracle"));
    }
    Ok(())
}

pub(super) struct Pmu;

impl TreeProvider for Pmu {
    type Map<K: TreeWord, V: TreeWord> = TestMap<K, V, BPlus>;
    type Set<K: TreeWord> = TestSet<K, BPlus>;

    const MODE: TreeMode = TreeMode::Pmu;

    fn observe(
        mut run: impl FnMut(usize) -> Result<(Datum, Duration)>,
        output: &mut Output,
        spec: &Workload<'_>,
        side: &str,
    ) -> Result<()> {
        // For immutable Op::Lookup the runner owns an already built tree.
        // Warm the keys, then measure one complete trace per event. Keep
        // checking, CSV writing, fixture construction and drop outside.
        check(spec.expected, run(1)?.0)?;
        for event in Event::all() {
            let reading = event.measure(|| run(1).map(|(datum, _)| datum))?;
            let (value, reason) = match reading {
                #[cfg(all(
                    target_os = "linux",
                    not(target_vendor = "unikraft"),
                    not(target_family = "wasm"),
                    target_arch = "x86_64",
                    target_pointer_width = "64",
                    target_endian = "little",
                    target_abi = "",
                    any(target_env = "gnu", target_env = "musl")
                ))]
                Reading::Count(count, observed) => {
                    check(spec.expected, observed)?;
                    (Some(u128::from(count)), String::new())
                }
                Reading::Unsupported(reason) => (None, reason),
            };
            output.observation(
                spec,
                side,
                Observation {
                    stage: "user-lookup",
                    key: event.name(),
                    index: 0,
                    value,
                    unit: "event",
                    quality: "sampled",
                    reason: &reason,
                },
            )?;
        }
        Ok(())
    }
}
