use std::{
    fmt::Debug,
    io::{Error, Result},
    mem::{MaybeUninit, align_of, size_of},
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Observation, Output, Stage, Workload,
};
use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::AllocError;
use allocx_indextree::{
    Forest, GrantPolicy, Growth, InsertErrorKind,
    Position::{LastChild, LastRoot},
    ReservePolicy,
};
use allocx_testkit::{GrantFault, GrantRecorder};

pub(super) struct Audit;

#[derive(Clone, Copy)]
enum Case {
    Exact,
    Grant,
    Bound,
    Refuse,
    Zero,
    Wide,
    Aligned,
}

#[repr(align(65536))]
struct Storage([MaybeUninit<u8>; 65536]);

#[derive(Debug, PartialEq, Eq)]
#[repr(align(64))]
struct Aligned(u64);

struct Received {
    request: usize,
    grant: usize,
    slots: usize,
    stride: usize,
    fill: usize,
    renewals: usize,
    align: usize,
    handle: usize,
    digest: u64,
}

const SLOTS: usize = 5;
const CASES: [Case; 7] = [
    Case::Exact,
    Case::Grant,
    Case::Bound,
    Case::Refuse,
    Case::Zero,
    Case::Wide,
    Case::Aligned,
];

impl Case {
    fn id(self) -> &'static str {
        match self {
            Self::Exact => "indextree.exact",
            Self::Grant => "indextree.granted",
            Self::Bound => "indextree.bounded",
            Self::Refuse => "indextree.refuse",
            Self::Zero => "indextree.layout-zst",
            Self::Wide => "indextree.layout-wide",
            Self::Aligned => "indextree.layout-aligned",
        }
    }

    fn lane(self) -> Stage {
        match self {
            Self::Refuse => Stage::Failure,
            _ => Stage::Space,
        }
    }

    fn policy(self, request: usize) -> ReservePolicy {
        match self {
            Self::Exact => ReservePolicy::exact(),
            Self::Bound => ReservePolicy::new(
                Growth::Minimum,
                GrantPolicy::Bounded {
                    max_bytes: request + 1,
                },
            ),
            _ => ReservePolicy::known(),
        }
    }
}

fn observe<T: Debug + Eq>(case: Case, seed: u64, value: impl Fn(u64) -> T) -> Result<Received> {
    let mut exact = Forest::<T, _>::new_in(HostSystem);
    exact
        .try_reserve_nodes_with(1, ReservePolicy::exact())
        .map_err(Error::other)?;
    let stride = exact.requested_bytes();
    let request = SLOTS * stride;
    drop(exact);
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
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    let mut forest = Forest::new_in(&endpoint);
    forest
        .try_reserve_nodes_with(SLOTS, case.policy(request))
        .map_err(Error::other)?;
    let grant = forest.granted_bytes();
    let slots = forest.usable_slot_capacity();
    let grant_ok = match case {
        Case::Exact => grant == request,
        Case::Bound => (request..=request + 1).contains(&grant) && slots == SLOTS,
        Case::Grant | Case::Refuse => slots > SLOTS,
        _ => grant >= request,
    };
    if !grant_ok || slots != grant / stride || forest.requested_bytes() != request {
        return Err(Error::other("invalid complete-slot or request geometry"));
    }

    let root = forest
        .try_insert_at(LastRoot, value(seed))
        .map_err(|err| Error::other(format!("{:?}", err.kind())))?;
    let mut leaves = Vec::with_capacity(slots - 1);
    for i in 1..slots {
        let leaf = forest
            .try_insert_at(LastChild(root), value(seed ^ i as u64))
            .map_err(|err| Error::other(format!("{:?}", err.kind())))?;
        leaves.push(leaf);
    }
    if forest.insertion_headroom() != 0 || endpoint.generation() != 1 || endpoint.resizes() != 0 {
        return Err(Error::other(
            "filling this authorization reissued the block",
        ));
    }
    if matches!(case, Case::Refuse) {
        endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
        let Err(error) = forest.try_insert_at(LastChild(root), value(!seed)) else {
            return Err(Error::other("forced refusal was not observed"));
        };
        if error.kind() != InsertErrorKind::Reserve(AllocError::exhausted().into())
            || error.into_value() != value(!seed)
            || forest.insertion_headroom() != 0
            || forest.requested_bytes() != request
            || forest.granted_bytes() != grant
        {
            return Err(Error::other(
                "slot/receipt/value not restored after refusal",
            ));
        }
    }
    let walks = forest.node(root).expect("live root");
    if walks.value() != &value(seed)
        || walks.children().ne(leaves.iter().copied())
        || forest.len() != slots
        || leaves
            .iter()
            .enumerate()
            .any(|(i, &id)| forest.get(id) != Some(&value(seed ^ (i + 1) as u64)))
    {
        return Err(Error::other("audit lost a value or changed its relation"));
    }
    let renewals_before_edit = endpoint.resizes();
    let last = leaves[leaves.len() - 1];
    forest.make_root_last(last).expect("move a live leaf");
    if forest.roots().ne([root, last])
        || forest.erase_subtree(root) != Ok(slots - 1)
        || forest.roots().ne([last])
        || endpoint.resizes() != renewals_before_edit
    {
        return Err(Error::other(
            "moving and erasing unexpectedly renewed storage or lost a root",
        ));
    }
    drop(forest);
    if endpoint.live() != 0 || endpoint.mismatches() != 0 || buddy.live_blocks() != 0 {
        return Err(Error::other("live request ticket was not returned"));
    }
    Ok(Received {
        request,
        grant,
        slots,
        stride,
        fill: slots,
        renewals: endpoint.resizes(),
        align: align_of::<T>(),
        handle: size_of::<Forest<T, HostSystem>>(),
        digest: seed.wrapping_add(SLOTS as u64),
    })
}

impl Audit {
    pub(super) fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        if input.items.is_some() || !matches!(input.size.as_str(), "small" | "smoke") {
            return Err(Error::other("audit uses one fixed 64 KiB Buddy root"));
        }
        for &seed in &input.seeds {
            for case in CASES {
                let work = Workload {
                    id: case.id(),
                    lane: case.lane(),
                    seed,
                    items: SLOTS as u64,
                    unit: "initial-requested-node-slot",
                    setup: "one 64 KiB Buddy root; fill complete slots and edit links",
                    allocator: "Buddy with recorded exact-return obligations",
                    trace_digest: seed.rotate_left(15).wrapping_add(SLOTS as u64),
                    expected: Datum {
                        units_per_iter: SLOTS as u64,
                        digest: seed.wrapping_add(SLOTS as u64),
                    },
                    comparison: Comparison::Absolute,
                };
                if input.stage == Stage::Plan {
                    output.plan(config, &work)?;
                    continue;
                }
                if input.stage != Stage::Verify && input.stage != case.lane() {
                    continue;
                }
                let data = match case {
                    Case::Zero => observe(case, seed, |_| ())?,
                    Case::Wide => observe(case, seed, |value| [value; 32])?,
                    Case::Aligned => observe(case, seed, Aligned)?,
                    _ => observe(case, seed, |value| value)?,
                };
                match input.stage {
                    Stage::Verify => output.check(
                        &work,
                        Datum {
                            units_per_iter: SLOTS as u64,
                            digest: data.digest,
                        },
                    )?,
                    Stage::Failure => output.failure(
                        &work,
                        Failure {
                            step: data.fill as u64 + 1,
                            cause: "injected-exhausted",
                            expected: true,
                            completed: data.fill as u64,
                            returned: 1,
                            live_before: data.request as u64,
                            live_after: data.request as u64,
                            digest: data.digest,
                        },
                    )?,
                    Stage::Space => {
                        for (key, (value, unit)) in [
                            ("request", (data.request, "byte")),
                            ("grant", (data.grant, "byte")),
                            ("complete", (data.slots, "slot")),
                            ("stride", (data.stride, "byte")),
                            ("value_alignment", (data.align, "byte")),
                            ("host_handle", (data.handle, "byte")),
                            ("renewal_attempts", (data.renewals, "operation")),
                        ] {
                            output.observation(
                                &work,
                                "candidate",
                                Observation {
                                    stage: "filled",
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
                    _ => return Err(Error::other("unsupported audit stage")),
                }
            }
        }
        Ok(())
    }
}
