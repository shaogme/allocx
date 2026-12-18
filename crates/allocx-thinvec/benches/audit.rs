use std::{
    io::{Error, Result},
    mem::{MaybeUninit, align_of, size_of},
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Observation, Output, Stage, Workload,
};
use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K, diag::FREE_BYTES};
use allocx_buffer::BufferSource;
use allocx_core::{
    InspectOutput, Release,
    diagnostics::{DiagnosticRequest, Reading},
};
use allocx_quota::{Quota, QuotaLimits};
use allocx_thinvec::ThinVec;
use allocx_vec::Vec as Fat;

#[repr(align(65536))]
struct Bytes([MaybeUninit<u8>; 65536]);

#[derive(Debug, Default, Copy, Clone)]
#[repr(align(128))]
struct Wide(u8);

struct Host<S> {
    tag: u8,
    owner: S,
}

trait Row<T, A: Release>: Sized {
    fn known(n: usize, a: A) -> Self;

    fn push(&mut self, x: T);

    fn sizes(&self) -> [usize; 2];
    fn len(&self) -> usize;
}
macro_rules! row {
    ($id:ident) => {
        impl<T, A: Release> Row<T, A> for $id<T, A> {
            fn known(n: usize, a: A) -> Self {
                Self::try_with_capacity_in(n, a)
                    .ok()
                    .expect("fixed geometry")
            }
            fn push(&mut self, x: T) {
                self.try_push_reserved(x).ok().expect("prefill");
            }
            fn sizes(&self) -> [usize; 2] {
                [self.requested_bytes(), self.granted_bytes()]
            }
            fn len(&self) -> usize {
                self.len()
            }
        }
    };
}
row!(ThinVec);
row!(Fat);

const CASES: [(&str, [usize; 2]); 6] = [
    ("thinvec.space-tenth", [10, 1]),
    ("thinvec.space-half", [50, 4]),
    ("thinvec.space-dense", [90, 16]),
    ("thinvec.space-byte", [10, 1]),
    ("thinvec.space-24", [10, 4]),
    ("thinvec.space-wide", [10, 1]),
];

struct Metrics {
    stride: usize,
    request: usize,
    grant: usize,
    occupied: usize,
    reservation: usize,
    live: usize,
    payload: usize,
    offset: usize,
    allocations: usize,
    digest: u64,
}

type Engine<'a> = Buddy<BufferSource<'a>, Inline64K>;

fn engine(buf: &mut Bytes) -> Engine<'_> {
    let g = Geometry::try_new(
        BuddyOptions {
            root_order: 16,
            min_order: 4,
        },
        1,
    )
    .expect("geometry");
    Buddy::try_new_in(BufferSource::new(&mut buf.0), g, Inline64K::new()).expect("source")
}

fn free_bytes(b: &Engine<'_>) -> Result<usize> {
    let defs = [FREE_BYTES];
    let mut roots = [None];
    let mut detail = [None; 1];
    let mut out = InspectOutput::with_diagnostics(
        &mut roots,
        &mut [],
        &mut detail,
        DiagnosticRequest::selected(&defs).with_scan_budget(65536),
    )
    .expect("empty");
    out.capture(b);
    match out
        .diagnostics()
        .iter()
        .flatten()
        .find(|r| r.def == &FREE_BYTES)
        .map(|r| r.value)
    {
        Some(Reading::Exact(val)) => Ok(val),
        _ => Err(Error::other("missing physical Buddy metric")),
    }
}

fn rows<'r, 'storage: 'r, T: Default, S: Row<T, &'r Engine<'storage>>>(
    b: &'r Engine<'storage>,
    p: usize,
    n: usize,
    seed: u64,
) -> Result<Metrics> {
    let stride = size_of::<Host<S>>();
    let mut owners = Vec::with_capacity(100);
    let mut q = 0;
    let mut g = 0;
    let mut live = 0;
    let mut checks = 0;
    let mut offset = 0;
    for i in 0..100 {
        let len = if (i * 37 + (seed % 100) as usize) % 100 < p {
            n
        } else {
            0
        };
        let mut v = S::known(len, b);
        for _ in 0..len {
            v.push(T::default());
        }
        let [req, grant] = v.sizes();
        q += req;
        g += grant;
        live += v.len();
        if len != 0 {
            offset = req - len * size_of::<T>();
        }
        owners.push(Host {
            tag: i as u8,
            owner: v,
        });
    }
    for h in &owners {
        checks += u64::from(h.tag) + h.owner.len() as u64;
    }
    let reserved = b.capacity();
    let occupied = reserved - free_bytes(b)?;
    if occupied != g || b.live_blocks() != p {
        return Err(Error::other(
            "unlimited grant must equal occupied Buddy orders",
        ));
    }
    drop(owners);
    if b.live_blocks() != 0 || free_bytes(b)? != reserved {
        return Err(Error::other("incomplete release"));
    }
    Ok(Metrics {
        stride,
        request: q,
        grant: g,
        occupied,
        reservation: reserved,
        live,
        payload: live * size_of::<T>(),
        offset,
        allocations: p,
        digest: checks,
    })
}

fn both<T: Default>(p: usize, n: usize, seed: u64) -> Result<[Metrics; 2]> {
    let mut bytes = Bytes([MaybeUninit::uninit(); 65536]);
    let buddy = engine(&mut bytes);
    let a = rows::<T, ThinVec<T, &Engine<'_>>>(&buddy, p, n, seed)?;
    let r = rows::<T, Fat<T, &Engine<'_>>>(&buddy, p, n, seed)?;
    Ok([a, r])
}

fn refused(seed: u64) -> Result<([usize; 2], u64)> {
    let mut bytes = Bytes([MaybeUninit::uninit(); 65536]);
    let b = engine(&mut bytes);
    let probe = ThinVec::<u64, _>::try_with_capacity_in(1, &b).expect("probe");
    let q = probe.requested_bytes();
    let g = probe.granted_bytes();
    drop(probe);
    let quota = Quota::with_access_limit(&b, QuotaLimits::new(q, 1), g);
    let mut v = ThinVec::try_with_capacity_in(1, &quota).expect("quota");
    let n = v.usable_capacity();
    for _ in 0..n {
        v.try_push(seed).expect("in grant");
    }
    let rejected = v
        .try_push(seed)
        .map_or_else(|e| e.into_value(), |()| seed.wrapping_add(1));
    if rejected != seed
        || v.len() != n
        || v.requested_bytes() != q
        || v.granted_bytes() != g
        || v.iter().any(|e| *e != seed)
    {
        return Err(Error::other("failed quota transaction"));
    }
    drop(v);
    if b.live_blocks() != 0 {
        return Err(Error::other("quota leak"));
    }
    Ok(([q, n], seed))
}

pub struct Audit;

impl Audit {
    pub fn run(cfg: &BenchConfig, out: &mut Output) -> Result<()> {
        let input = cfg.inputs();
        if input.size == "full" || input.items.is_some() {
            return Err(Error::other("fixed audit geometry; use smoke or small"));
        }
        for &seed in &input.seeds {
            for (id, [p, n]) in CASES.into_iter().chain([("thinvec.refuse", [0, 0])]) {
                let failure = p == 0;
                let lane = if failure {
                    Stage::Failure
                } else {
                    Stage::Space
                };
                let expected = Datum {
                    units_per_iter: 100,
                    digest: if failure { seed } else { 4950 + (n * p) as u64 },
                };
                let work = Workload {
                    id,
                    lane,
                    seed,
                    items: 100,
                    unit: "host",
                    setup: "100 tagged, permuted owners, a single 64 KiB Buddy root; quota failure uses one owner",
                    allocator: "Buddy: exact committed order sum separately from reserved root",
                    trace_digest: seed ^ (p as u64).rotate_left(9) ^ n as u64,
                    expected,
                    comparison: Comparison::Absolute,
                };
                if input.stage == Stage::Plan {
                    out.plan(cfg, &work)?;
                    continue;
                }
                if input.stage != Stage::Verify && input.stage != lane {
                    continue;
                }
                if failure {
                    let ([q, done], digest) = refused(seed)?;
                    if input.stage == Stage::Verify {
                        out.check(
                            &work,
                            Datum {
                                units_per_iter: 100,
                                digest,
                            },
                        )?;
                    } else {
                        out.failure(
                            &work,
                            Failure {
                                step: done as u64 + 1,
                                cause: "request-quota",
                                expected: true,
                                completed: done as u64,
                                returned: 1,
                                live_before: q as u64,
                                live_after: q as u64,
                                digest,
                            },
                        )?;
                    }
                } else {
                    let pair = match id {
                        "thinvec.space-byte" => both::<u8>(p, n, seed)?,
                        "thinvec.space-24" => both::<[u64; 3]>(p, n, seed)?,
                        "thinvec.space-wide" => {
                            let _ = Wide::default().0;
                            both::<Wide>(p, n, seed)?
                        }
                        _ => both::<u64>(p, n, seed)?,
                    };
                    if input.stage == Stage::Verify {
                        if pair[0].digest != pair[1].digest {
                            return Err(Error::other("space oracle mismatch"));
                        }
                        out.check(
                            &work,
                            Datum {
                                units_per_iter: 100,
                                digest: pair[0].digest,
                            },
                        )?;
                    } else {
                        for (index, m) in pair.iter().enumerate() {
                            let stage = if index == 0 { "thinvec" } else { "allocx-vec" };
                            for (key, (value, unit)) in [
                                ("host_stride", (m.stride, "bytes")),
                                ("requested", (m.request, "bytes")),
                                ("granted", (m.grant, "bytes")),
                                ("occupied_orders", (m.occupied, "bytes")),
                                ("root_reserved", (m.reservation, "bytes")),
                                (
                                    "hosts_plus_occupied",
                                    (100 * m.stride + m.occupied, "bytes"),
                                ),
                                ("elements", (m.live, "elements")),
                                ("payload", (m.payload, "bytes")),
                                ("data_offset", (m.offset, "bytes")),
                                ("allocations", (m.allocations, "calls")),
                                ("renewals", (0, "calls")),
                                ("releases", (m.allocations, "calls")),
                                ("moved", (0, "bytes")),
                            ] {
                                out.observation(
                                    &work,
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
                                )?;
                            }
                        }
                        for (key, v) in [
                            ("thin_zst", size_of::<ThinVec<u64, HostSystem>>()),
                            ("thin_ref", size_of::<ThinVec<u64, &HostSystem>>()),
                            ("thin_dyn", size_of::<ThinVec<u64, &dyn Release>>()),
                            (
                                "thin_option_zst",
                                size_of::<Option<ThinVec<u64, HostSystem>>>(),
                            ),
                            ("thin_alignment", align_of::<ThinVec<u64, HostSystem>>()),
                            ("fat_zst", size_of::<Fat<u64, HostSystem>>()),
                            ("fat_ref", size_of::<Fat<u64, &HostSystem>>()),
                            ("fat_dyn", size_of::<Fat<u64, &dyn Release>>()),
                            ("fat_option_zst", size_of::<Option<Fat<u64, HostSystem>>>()),
                        ] {
                            out.observation(
                                &work,
                                "candidate",
                                Observation {
                                    stage: "layout",
                                    key,
                                    index: 0,
                                    value: Some(v as u128),
                                    unit: "bytes",
                                    quality: "exact",
                                    reason: "",
                                },
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
