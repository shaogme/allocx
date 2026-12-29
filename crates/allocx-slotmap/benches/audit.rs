use std::{
    io::{Error, Result},
    mem::MaybeUninit,
};

use allocx_bench::{BenchConfig, Comparison, Datum, Failure, Observation, Output, Stage, Workload};
use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::AllocError;
use allocx_slotmap::{GrantPolicy, Growth, ReservePolicy, SlotMap};
use allocx_testkit::{GrantFault, GrantRecorder};

pub struct Audit;

#[derive(Clone, Copy)]
enum Case {
    Exact,
    Granted,
    Bounded,
    Refused,
}

#[repr(align(65536))]
struct Storage([MaybeUninit<u8>; 65536]);

struct Record {
    request: usize,
    access: usize,
    complete: usize,
    observed_renewals: usize,
    fill: usize,
    digest: u64,
}

const CASES: [Case; 4] = [Case::Exact, Case::Granted, Case::Bounded, Case::Refused];
const REQUESTED_SLOTS: usize = 3;

impl Case {
    fn id(self) -> &'static str {
        match self {
            Self::Exact => "slotmap.exact",
            Self::Granted => "slotmap.granted",
            Self::Bounded => "slotmap.bounded",
            Self::Refused => "slotmap.refuse-growth",
        }
    }

    fn policy(self, exact: usize) -> ReservePolicy {
        match self {
            Self::Exact => ReservePolicy::exact(),
            Self::Granted | Self::Refused => ReservePolicy::known(),
            Self::Bounded => ReservePolicy::new(
                Growth::Minimum,
                GrantPolicy::Bounded {
                    max_bytes: exact + 1,
                },
            ),
        }
    }

    fn lane(self) -> Stage {
        match self {
            Self::Refused => Stage::Failure,
            _ => Stage::Space,
        }
    }
}

impl Audit {
    fn observe(case: Case, seed: u64) -> Result<Record> {
        let mut store = Storage([MaybeUninit::uninit(); 65536]);
        let geometry = Geometry::try_new(
            BuddyOptions {
                root_order: 16,
                min_order: 4,
            },
            1,
        )
        .map_err(Error::other)?;
        let buddy = Buddy::try_new_in(BufferSource::new(&mut store.0), geometry, Inline64K::new())
            .map_err(|err| Error::other(err.alloc_error()))?;
        let recorder = GrantRecorder::<_, 1>::new(&buddy);
        let exact = {
            let mut table = SlotMap::<[u64; 3], _>::new_in(&buddy);
            table
                .try_reserve_with(REQUESTED_SLOTS, ReservePolicy::exact())
                .map_err(Error::other)?;
            table.requested_bytes()
        };
        let mut table = SlotMap::new_in(&recorder);
        table
            .try_reserve_with(REQUESTED_SLOTS, case.policy(exact))
            .map_err(Error::other)?;
        let request = table.requested_bytes();
        let access = table.granted_bytes();
        let complete = table.usable_slot_capacity();
        if request != exact || exact == 0 || complete != access / (exact / REQUESTED_SLOTS) {
            return Err(Error::other("inconsistent exact/granted slot counts"));
        }
        let policy_ok = match case {
            Case::Exact => access == exact,
            Case::Bounded => (exact..=exact + 1).contains(&access) && complete == REQUESTED_SLOTS,
            Case::Granted | Case::Refused => complete > REQUESTED_SLOTS,
        };
        if !policy_ok {
            return Err(Error::other(
                "audit missed its grant policy or full-slot edge",
            ));
        }
        let fill = if matches!(case, Case::Refused) {
            complete
        } else {
            REQUESTED_SLOTS
        };
        let mut keys = Vec::with_capacity(fill);
        for i in 0..fill {
            let value = seed ^ i as u64;
            keys.push(
                table
                    .try_insert([value; 3])
                    .map_err(|e| Error::other(e.error()))?,
            );
        }
        if recorder.generation() != 1 {
            return Err(Error::other("fill inside the grant renewed its record"));
        }
        if matches!(case, Case::Refused) {
            recorder.inject(GrantFault::Refuse(AllocError::exhausted()));
            let Err(rejected) = table.try_insert([seed; 3]) else {
                return Err(Error::other("injected renewal unexpectedly succeeded"));
            };
            if rejected.error() != AllocError::exhausted().into()
                || rejected.into_value() != [seed; 3]
                || table.len() != fill
                || table.requested_bytes() != request
                || table.granted_bytes() != access
                || table.insertion_headroom() != 0
            {
                return Err(Error::other("refused growth changed ownership or capacity"));
            }
        }
        for (i, key) in keys.into_iter().enumerate() {
            if table.get(key) != Some(&[seed ^ i as u64; 3]) {
                return Err(Error::other("audit lost an issued key or value"));
            }
        }
        let record = Record {
            request,
            access,
            complete,
            observed_renewals: recorder.resizes(),
            fill,
            digest: seed ^ REQUESTED_SLOTS as u64,
        };
        drop(table);
        if recorder.live() != 0 || recorder.mismatches() != 0 || buddy.live_blocks() != 0 {
            return Err(Error::other("exact receipt was not retired"));
        }
        Ok(record)
    }

    pub fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        if input.size == "full" || input.items.is_some() {
            return Err(Error::other(
                "audit has a fixed geometry; use smoke or small",
            ));
        }
        for &seed in &input.seeds {
            for case in CASES {
                let work = Workload {
                    id: case.id(),
                    lane: case.lane(),
                    seed,
                    items: REQUESTED_SLOTS as u64,
                    unit: "initial-requested-slot",
                    setup: "one 64 KiB Buddy root; three requested slots of [u64;3]",
                    allocator: "Buddy; slot geometry and returned receipt audited",
                    trace_digest: seed.rotate_left(13) ^ REQUESTED_SLOTS as u64,
                    expected: Datum {
                        units_per_iter: REQUESTED_SLOTS as u64,
                        digest: seed ^ REQUESTED_SLOTS as u64,
                    },
                    comparison: Comparison::Absolute,
                };
                match input.stage {
                    Stage::Plan => output.plan(config, &work)?,
                    Stage::Verify => output.check(
                        &work,
                        Datum {
                            units_per_iter: REQUESTED_SLOTS as u64,
                            digest: Self::observe(case, seed)?.digest,
                        },
                    )?,
                    Stage::Space if case.lane() == Stage::Space => {
                        let r = Self::observe(case, seed)?;
                        for (key, (value, unit)) in [
                            ("requested", (r.request, "byte")),
                            ("authorized", (r.access, "byte")),
                            ("complete", (r.complete, "slot")),
                            ("renewal_attempts", (r.observed_renewals, "operation")),
                            ("filled", (r.fill, "slot")),
                        ] {
                            output.observation(
                                &work,
                                "candidate",
                                Observation {
                                    stage: "prefill",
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
                    Stage::Failure if case.lane() == Stage::Failure => {
                        let r = Self::observe(case, seed)?;
                        output.failure(
                            &work,
                            Failure {
                                step: r.fill as u64 + 1,
                                cause: "injected-exhausted",
                                expected: true,
                                completed: r.fill as u64,
                                returned: 1,
                                live_before: r.request as u64,
                                live_after: r.request as u64,
                                digest: r.digest,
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
