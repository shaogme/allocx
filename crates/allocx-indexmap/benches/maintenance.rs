use allocx_bench::{
    BenchConfig, Comparison, Datum, HostSystem, Observation, Output, Stage, Workload,
};
use allocx_indexmap::{IndexMap, ReservePolicy, StorageStats};
use allocx_testkit::GrantRecorder;
use std::{
    hash::{BuildHasherDefault, Hasher},
    io::{Error, Result},
};

#[derive(Default)]
struct SameHash;

impl Hasher for SameHash {
    fn finish(&self) -> u64 {
        1
    }

    fn write(&mut self, _: &[u8]) {}
}

struct Shape {
    id: &'static str,
    rows: usize,
    before_deleted: usize,
    required: usize,
    slots: usize,
}

struct Observed {
    before: StorageStats,
    after: StorageStats,
    generations: usize,
    renewals: usize,
}

impl Shape {
    fn cases() -> [Self; 4] {
        [
            Self::new("indexmap.cleanup.48", 49, 48, 9, 64),
            Self::new("indexmap.cleanup.111", 112, 111, 2, 128),
            Self::new("indexmap.cleanup.895", 896, 895, 2, 1024),
            Self::new("indexmap.cleanup.renew", 97, 96, 101, 128),
        ]
    }

    const fn new(
        id: &'static str,
        rows: usize,
        before_deleted: usize,
        required: usize,
        slots: usize,
    ) -> Self {
        Self {
            id,
            rows,
            before_deleted,
            required,
            slots,
        }
    }

    fn sample(&self, seed: u64) -> Result<Observed> {
        // No third receipt can be issued; renewal of an existing receipt
        // is still allowed. These limits apply to this boundary, not RSS.
        let endpoint = GrantRecorder::<_, 2>::new(HostSystem);
        let mut map = IndexMap::try_with_capacity_and_hasher_in(
            self.rows,
            BuildHasherDefault::<SameHash>::default(),
            &endpoint,
        )
        .map_err(Error::other)?;
        let rows = self.rows as u64;
        for k in 0..rows {
            map.try_insert(k, k ^ seed)
                .map_err(|e| Error::other(e.error()))?;
        }
        let survivor = rows - 1;
        for k in 0..survivor {
            if map.swap_remove_key(&k) != Some((k, k ^ seed)) {
                return Err(Error::other("deletion missed its ordered pair"));
            }
        }
        let before = map.storage_stats();
        if before.tombstones != self.before_deleted
            || before.directory_slots != self.slots
            || map.insertion_capacity() >= self.required
        {
            return Err(Error::other("fixture did not exhaust the dirty guarantee"));
        }
        let start = (endpoint.generation(), endpoint.resizes());
        map.try_reserve_with(self.required - 1, ReservePolicy::exact())
            .map_err(Error::other)?;
        let after = map.storage_stats();
        let generations = endpoint.generation() - start.0;
        let renewals = endpoint.resizes() - start.1;
        if after.tombstones != 0
            || after.directory_slots != before.directory_slots
            || after.directory_bytes != before.directory_bytes
            || generations != usize::from(self.required > before.entry_slots)
            || renewals != generations
            || map.insertion_capacity() < self.required
            || map.get(&survivor) != Some(&(survivor ^ seed))
            || map.rank_of(&survivor) != Some(0)
        {
            return Err(Error::other(
                "maintenance violated its two-receipt contract",
            ));
        }
        drop(map);
        if endpoint.live() != 0 || endpoint.mismatches() != 0 {
            return Err(Error::other("original receipts were not retired exactly"));
        }
        Ok(Observed {
            before,
            after,
            generations,
            renewals,
        })
    }
}

impl Observed {
    fn report(&self, out: &mut Output, w: &Workload<'_>) -> Result<()> {
        for (stage, stats) in [("dirty", self.before), ("reserved", self.after)] {
            for (key, measure) in [
                ("directory_slots", (stats.directory_slots, "slot")),
                ("directory_bytes", (stats.directory_bytes, "byte")),
                ("tombstones", (stats.tombstones, "slot")),
                ("entry_slots", (stats.entry_slots, "slot")),
                ("entry_request", (stats.entry_requested_bytes, "byte")),
                ("entry_grant", (stats.entry_granted_bytes, "byte")),
            ] {
                Self::value(out, w, stage, key, measure)?;
            }
        }
        Self::value(
            out,
            w,
            "reserve",
            "issues_or_renewals",
            (self.generations, "call"),
        )?;
        Self::value(out, w, "reserve", "renewals", (self.renewals, "call"))
    }

    fn value(
        out: &mut Output,
        w: &Workload<'_>,
        stage: &str,
        key: &str,
        (value, unit): (usize, &str),
    ) -> Result<()> {
        out.observation(
            w,
            "candidate",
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
    }
}

pub(crate) struct Maintenance;

impl Maintenance {
    pub(crate) fn run(config: &BenchConfig, out: &mut Output) -> Result<()> {
        for shape in Shape::cases() {
            for &seed in &config.inputs().seeds {
                let expected = Datum {
                    units_per_iter: 1,
                    digest: shape.before_deleted as u64,
                };
                let w = Workload {
                    id: shape.id,
                    lane: Stage::Structure,
                    seed,
                    items: shape.rows as u64,
                    unit: "reserve",
                    setup: "fixed geometry; one surviving equal-hash key; issuing endpoint permits only two outstanding receipts",
                    allocator: "bounded GrantRecorder<HostSystem,2>",
                    trace_digest: seed ^ shape.rows as u64,
                    expected,
                    comparison: Comparison::Absolute,
                };
                match config.inputs().stage {
                    Stage::Plan => out.plan(config, &w)?,
                    Stage::Verify => {
                        let observed = shape.sample(seed)?;
                        out.check(
                            &w,
                            Datum {
                                units_per_iter: 1,
                                digest: observed.before.tombstones as u64,
                            },
                        )?;
                    }
                    Stage::Structure => shape.sample(seed)?.report(out, &w)?,
                    _ => {}
                }
            }
        }
        Ok(())
    }
}
