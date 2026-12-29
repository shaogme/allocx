//! Independent metadata admission failures, then two refusals against a
//! populated table. The latter must preserve the live payloads and domain.

use std::io::Result;

use super::pool::{Backing, Page, Pool, Table};
use allocx_bench::{BenchConfig, Comparison, Datum, Failure, HostSystem, Output, Stage, Workload};
use allocx_buddy::{
    Allocated, Borrowed, Buddy, BuddyOptions, Budget, Geometry, Index16, Index32, InitStage, Native,
};
use allocx_core::{AllocError, Allocate, Release};
use allocx_quota::{Quota, QuotaLimits};

const PAGE: usize = Pool::page_size();
const ROOTS: usize = Pool::roots();

fn boundaries() -> [Failure<'static>; 3] {
    let mut pages = Backing::new();
    let mut buf = Page::new();
    let required = Pool::table_bytes();
    let supplied = required - 1;
    let borrowed = Borrowed::<Native>::new(buf.prefix(supplied));
    let err = Buddy::try_new_in(Pool::new(&mut pages), Pool::geometry(), borrowed)
        .err()
        .expect("reject short table");
    assert_eq!(err.stage(), InitStage::Buffer);
    assert_eq!(err.alloc_error(), AllocError::metadata_exhausted());
    assert_eq!(err.budget(), Some(Budget { required, supplied }));
    let (source, loan) = err.into_parts();
    source.check_returned();
    let recovered = loan.into_buffer().len();
    assert_eq!(recovered, supplied);

    let quota = Quota::new(HostSystem, QuotaLimits::new(supplied, 1));
    let allocated = Allocated::<_, Native>::new(&quota);
    let err = Buddy::try_new_in(source, Pool::geometry(), allocated)
        .err()
        .expect("reject metadata quota");
    assert_eq!(err.stage(), InitStage::Metadata);
    assert_eq!(err.alloc_error(), AllocError::quota_exceeded());
    let (source, input) = err.into_parts();
    source.check_returned();
    let live = input.into_allocator().stats().live_requested_bytes();
    assert_eq!(live, 0);

    // The encoded leaf number is global; the maximum value is reserved for the empty link.
    let options = BuddyOptions {
        root_order: 4,
        min_order: 4,
    };
    let limit = usize::from(u16::MAX);
    let last = Geometry::try_new(options, limit)
        .expect("representable")
        .metadata_plan::<Index16>()
        .expect("last valid leaf");
    let next = Geometry::try_new(options, limit + 1).expect("valid geometry");
    assert!(next.metadata_plan::<Index32>().is_ok());
    assert_eq!(
        next.metadata_plan::<Index16>()
            .expect_err("too many leaves"),
        AllocError::unsupported_layout()
    );

    [
        rejected("borrowed.short-buffer", 1, recovered),
        rejected("allocated.metadata-quota", 1, live),
        rejected("index16.leaf-overflow", 0, last.roots),
    ]
}

fn rejected(cause: &'static str, returned: u64, digest: usize) -> Failure<'static> {
    Failure {
        step: 0,
        cause,
        expected: true,
        completed: 0,
        returned,
        live_before: 0,
        live_after: 0,
        digest: digest as u64,
    }
}

fn populated(size: usize) -> [Failure<'static>; 2] {
    let mut pages = Backing::new();
    let buddy = Buddy::try_new_in(
        Pool::new(&mut pages),
        Pool::geometry(),
        Table::<Native>::new(),
    )
    .expect("bind");
    let req = Pool::request(size);
    let blocks = [0u8, 1, 2, 3].map(|marker| {
        let ptr = buddy.try_allocate(req.exact()).expect("fill root");
        // SAFETY: Each freshly allocated block owns at least one byte.
        unsafe { ptr.pointer().write(marker) };
        ptr
    });
    let mut step = ROOTS;
    let results = [
        (
            "inline.oversize",
            (Pool::request(PAGE + 1), AllocError::unsupported_layout()),
        ),
        (
            "inline.root-limit",
            (Pool::request(1), AllocError::exhausted()),
        ),
    ]
    .map(|(cause, (operation, error))| {
        let before = buddy.live_blocks();
        assert_eq!(buddy.try_allocate(operation.exact()).err(), Some(error));
        assert_eq!(buddy.root_count(), ROOTS);
        let after = buddy.live_blocks();
        assert_eq!((before, after), (ROOTS, ROOTS));
        let mut digest = size as u64;
        for (i, ptr) in blocks.iter().enumerate() {
            // SAFETY: Failed requests transfer no ownership; all four original
            // requests and their initialized markers remain live.
            let marker = unsafe { ptr.pointer().read() };
            assert_eq!(marker as usize, i);
            digest = (digest << 8) | u64::from(marker);
        }
        let row = Failure {
            step: step as u64,
            cause,
            expected: true,
            completed: ROOTS as u64,
            returned: 0,
            live_before: (before * size) as u64,
            live_after: (after * size) as u64,
            digest,
        };
        step += 1;
        row
    });
    for ptr in blocks {
        // SAFETY: Exactly one release of each successful root-sized class.
        unsafe { buddy.release(ptr) };
    }
    Pool::close(buddy);
    results
}

pub(super) struct Refusals;

impl Refusals {
    pub(super) fn run(config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
        let size = 2049 + seed as usize % 2048;
        let spec = Workload {
            id: "buddy.refusal.v1",
            lane: Stage::Failure,
            seed,
            items: ROOTS as u64,
            unit: "refusal",
            setup: "3 independent metadata refusals; oversize and root-limit on 4 live blocks",
            allocator: "borrowed.allocated-quota.index16.inline",
            trace_digest: ((Pool::table_bytes() as u64) << 32) | size as u64,
            expected: Datum {
                units_per_iter: 5,
                digest: (size as u64) << 32 | 0x0001_0203,
            },
            comparison: Comparison::Absolute,
        };
        match config.inputs().stage {
            Stage::Plan => out.plan(config, &spec),
            Stage::Verify | Stage::Failure => {
                let rows = boundaries().into_iter().chain(populated(size));
                let mut result = Datum {
                    units_per_iter: 0,
                    digest: 0,
                };
                for row in rows {
                    result.units_per_iter += 1;
                    result.digest = row.digest;
                    if config.inputs().stage == Stage::Failure {
                        out.failure(&spec, row)?;
                    }
                }
                if config.inputs().stage == Stage::Verify {
                    out.check(&spec, result)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
