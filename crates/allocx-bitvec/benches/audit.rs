use allocx_bench::{BenchConfig, Comparison, Datum, Failure, Observation, Output, Stage, Workload};
use allocx_bitvec::{BitVec, GrantPolicy, Growth, ReservePolicy};
use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::AllocError;
use allocx_quota::{Quota, QuotaLimits};
use allocx_slab::{Inline, Slab, SlabOptions};
use allocx_testkit::GrantRecorder;
use std::{
    io::{Error, Result},
    mem::{MaybeUninit, align_of, size_of},
};

pub struct Audit;

#[repr(align(65536))]
struct Store([MaybeUninit<u8>; 65536]);

struct Record {
    requested: usize,
    granted: usize,
    bits: usize,
    live_words: usize,
    len: usize,
    attempts: usize,
    issued: usize,
    retained_page_bytes: usize,
    sig: u64,
}

const W: usize = usize::BITS as usize;
const S: usize = size_of::<usize>();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Exact,
    Granted,
    Bounded,
    Refused,
}

const CASES: [Case; 4] = [Case::Exact, Case::Granted, Case::Bounded, Case::Refused];

impl Case {
    fn id(self) -> &'static str {
        match self {
            Self::Exact => "bitvec.exact",
            Self::Granted => "bitvec.granted",
            Self::Bounded => "bitvec.bounded",
            Self::Refused => "bitvec.refuse",
        }
    }

    fn lane(self) -> Stage {
        if self == Self::Refused {
            Stage::Failure
        } else {
            Stage::Space
        }
    }

    fn observe(self, seed: u64) -> Result<Record> {
        let mut store = Store([MaybeUninit::new(0xab); 65536]);
        let geom = Geometry::try_new(
            BuddyOptions {
                root_order: 16,
                min_order: 4,
            },
            1,
        )
        .map_err(Error::other)?;
        let buddy = Buddy::try_new_in(BufferSource::new(&mut store.0), geom, Inline64K::new())
            .map_err(|e| Error::other(e.alloc_error()))?;
        let slot_size = 3 * S + S / 2 + 1;
        let slab = Slab::try_indexed_in(
            &buddy,
            SlabOptions {
                slot_size,
                slot_align: align_of::<usize>(),
                slab_size: 256,
            },
            Inline::<1>::new(),
        )
        .map_err(|e| Error::other(e.alloc_error()))?;
        let quota = Quota::with_access_limit(&slab, QuotaLimits::new(usize::MAX, 1), slot_size);
        let rec = GrantRecorder::<_, 1>::new(&quota);
        let (policy, access) = match self {
            Self::Exact => (ReservePolicy::exact(), 2 * S),
            Self::Bounded => (
                ReservePolicy::new(
                    Growth::Minimum,
                    GrantPolicy::Bounded {
                        max_bytes: 2 * S + 1,
                    },
                ),
                2 * S + 1,
            ),
            _ => (ReservePolicy::known(), slot_size),
        };
        let mut bits = BitVec::try_with_capacity_bits_with_policy_in(2 * W, &rec, policy)
            .map_err(Error::other)?;
        let expected_bits = access / S * W;
        if bits.requested_bytes() != 2 * S
            || bits.granted_bytes() != access
            || bits.usable_capacity_bits() != expected_bits
        {
            return Err(Error::other("incorrect request/grant rounding"));
        }
        for i in 0..expected_bits {
            bits.try_push_reserved((i as u64 ^ seed) & 1 == 0)
                .map_err(|_| Error::other("within grant"))?;
        }
        if rec.resizes() != 0 {
            return Err(Error::other("unexpected renewal"));
        }
        if self == Self::Refused {
            let rejected = bits.try_push(true).expect_err("access budget exhausted");
            if rejected.error() != AllocError::quota_exceeded().into() || !rejected.into_value() {
                return Err(Error::other("wrong failure"));
            }
        }
        let sig = bits.count_ones() as u64;
        let r = Record {
            requested: bits.requested_bytes(),
            granted: bits.granted_bytes(),
            bits: bits.usable_capacity_bits(),
            live_words: bits.len().div_ceil(W),
            len: bits.len(),
            attempts: rec.resizes(),
            issued: rec.generation(),
            retained_page_bytes: slab.page_count() * 256,
            sig,
        };
        if quota.stats().live_requested_bytes() != r.requested
            || quota.stats().live_accessible_bytes() != r.granted
            || r.issued != 1
            || r.retained_page_bytes != 256
            || r.requested != 2 * S
            || r.granted != access
            || r.bits != expected_bits
            || r.len != expected_bits
            || r.attempts != usize::from(self == Self::Refused)
            || sig != (expected_bits / 2) as u64
        {
            return Err(Error::other("logical sequence or ticket changed"));
        }
        drop(bits);
        if rec.live() != 0
            || rec.mismatches() != 0
            || quota.stats().live_accessible_bytes() != 0
            || quota.stats().live_requested_bytes() != 0
        {
            return Err(Error::other("receipt mismatch on retirement"));
        }
        Ok(r)
    }
}

impl Audit {
    pub fn run(cfg: &BenchConfig, out: &mut Output) -> Result<()> {
        let input = cfg.inputs();
        if input.size == "full" || input.items.is_some() {
            return Err(Error::other("audit uses fixed geometry"));
        }
        for &seed in &input.seeds {
            for case in CASES {
                let bits = if matches!(case, Case::Granted | Case::Refused) {
                    3 * W
                } else {
                    2 * W
                };
                let expected = Datum {
                    units_per_iter: bits as u64,
                    digest: (bits / 2) as u64,
                };
                let w = Workload {
                    id: case.id(),
                    lane: case.lane(),
                    seed,
                    items: bits as u64,
                    unit: "logical-bit",
                    setup: "two requested words; slab slot of 3 words + partial tail",
                    allocator: "receipt recorder over access-limited Quota over Slab/Buddy",
                    trace_digest: seed.rotate_left(13) ^ bits as u64,
                    expected,
                    comparison: Comparison::Absolute,
                };
                match input.stage {
                    Stage::Plan => out.plan(cfg, &w)?,
                    Stage::Verify => out.check(
                        &w,
                        Datum {
                            units_per_iter: bits as u64,
                            digest: case.observe(seed)?.sig,
                        },
                    )?,
                    Stage::Space if case.lane() == Stage::Space => {
                        let r = case.observe(seed)?;
                        for (key, (val, unit)) in [
                            ("requested", (r.requested, "byte")),
                            ("authorized", (r.granted, "byte")),
                            ("usable", (r.bits, "bit")),
                            ("live_words", (r.live_words, "word")),
                            ("live", (r.len, "bit")),
                            ("renewals", (r.attempts, "operation")),
                            ("issues", (r.issued, "operation")),
                            ("retained_slab_page", (r.retained_page_bytes, "byte")),
                            ("single_live_ticket_peak_requested", (r.requested, "byte")),
                            ("single_live_ticket_peak_authorized", (r.granted, "byte")),
                            (
                                "slot_stride",
                                ((3 * S + S / 2 + 1).next_multiple_of(S), "byte"),
                            ),
                            ("copied_on_renewal", (0, "byte")),
                        ] {
                            out.observation(
                                &w,
                                "candidate",
                                Observation {
                                    stage: "fill",
                                    key,
                                    index: 0,
                                    value: Some(val as u128),
                                    unit,
                                    quality: "exact",
                                    reason: "",
                                },
                            )?;
                        }
                    }
                    Stage::Failure if case.lane() == Stage::Failure => {
                        let r = case.observe(seed)?;
                        out.failure(
                            &w,
                            Failure {
                                step: r.len as u64 + 1,
                                cause: "accessible-byte-quota",
                                expected: true,
                                completed: r.len as u64,
                                returned: 1,
                                live_before: r.requested as u64,
                                live_after: r.requested as u64,
                                digest: r.sig,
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
