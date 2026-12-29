//! Actual admission failures, distinct from a successful trim of zero bytes.

use std::{io::Result, mem::MaybeUninit};

use super::pool::Pool;
use allocx_bench::{BenchConfig, Comparison, Datum, Failure, HostSystem, Output, Stage, Workload};
use allocx_core::{AllocError, Allocate, Release};
use allocx_quota::{Quota, QuotaLimits};
use allocx_slab::{
    Allocated, Borrowed, Budget, IndexedPlan, InitStage, Inline, Slab, SlabOptions, WindowSlab,
};

const PAGE: usize = Pool::page_size();
const CLASS: SlabOptions = Pool::options(2048, 64, PAGE);

#[repr(align(64))]
struct Buffer([MaybeUninit<u8>; PAGE]);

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

fn binding(required: usize) -> [Failure<'static>; 3] {
    let mut storage = Buffer([MaybeUninit::uninit(); PAGE]);
    let supplied = required - 1;
    let short = Borrowed::new(2, &mut storage.0[..supplied]);
    let err = Slab::try_indexed_in(Pool::new(PAGE, 2), CLASS, short)
        .err()
        .expect("directory is one byte short");
    assert_eq!(err.stage(), InitStage::Buffer);
    assert_eq!(err.alloc_error(), AllocError::metadata_exhausted());
    assert_eq!(err.budget(), Some(Budget { required, supplied }));
    let (pool, policy) = err.into_parts();
    let recovered = policy.into_buffer().len();
    assert_eq!(recovered, supplied);

    let quota = Quota::new(HostSystem, QuotaLimits::new(supplied, 1));
    // SAFETY: The table domain is independent of the occupied page pool;
    // the quota wrapper cannot allocate through the slab.
    let err = unsafe { Slab::try_indexed_allocated_in(pool, CLASS, Allocated::new(2, &quota)) }
        .err()
        .expect("directory quota is one byte short");
    assert_eq!(err.stage(), InitStage::Metadata);
    assert_eq!(err.alloc_error(), AllocError::quota_exceeded());
    let (pool, policy) = err.into_parts();
    let bytes = policy.into_allocator().stats().live_requested_bytes();
    assert_eq!(bytes, 0);

    // The first source page is valid, aligned and outside this window.
    let start = pool.start() + PAGE;
    let window =
        WindowSlab::try_in_window(pool, start, CLASS, Inline::<1>::new()).expect("valid bounds");
    assert_eq!(
        window.try_allocate(Pool::request(1, 1).exact()).err(),
        Some(AllocError::unsupported_layout())
    );
    let after = Pool::live(&window, 0);
    assert_eq!(after, 0);
    Pool::close(window.try_into_parts());
    [
        rejected("borrowed.short", 1, recovered),
        rejected("allocated.quota", 1, bytes),
        rejected("window.outside", 0, after),
    ]
}

fn populated<const N: usize>(
    pages: usize,
    size: usize,
    cause: &'static str,
    expected: AllocError,
) -> Failure<'static> {
    let slab = Slab::try_indexed_in(Pool::new(PAGE, pages), CLASS, Inline::<N>::new())
        .expect("small valid table");
    assert_eq!(slab.slot_capacity_per_page(), 1);
    let req = Pool::request(size, CLASS.slot_align);
    let ptr = slab.try_allocate(req.exact()).expect("pin one page");
    // SAFETY: This request has at least two writable, distinct bytes.
    unsafe {
        ptr.pointer().write(0x2a);
        ptr.pointer().add(size - 1).write(0xb3);
    }
    let before = Pool::live(&slab, PAGE);
    let next = if expected == AllocError::unsupported_layout() {
        Pool::request(CLASS.slot_size + 1, 1)
    } else {
        req
    };
    assert_eq!(slab.try_allocate(next.exact()).err(), Some(expected));
    let after = Pool::live(&slab, PAGE);
    assert_eq!((before, after), (1, 1));
    // SAFETY: The failed request preserves ownership and the two initialized bytes.
    let before_addr = ptr.pointer();
    let marker = unsafe {
        let value = u16::from_be_bytes([ptr.pointer().read(), ptr.pointer().add(size - 1).read()]);
        slab.release(ptr);
        value
    };
    assert_eq!(marker, 0x2ab3);
    // Reuse the released slot without a lease or directory admission.
    let again = slab.try_allocate(req.exact()).expect("reuse after refusal");
    assert_eq!(again.pointer(), before_addr);
    // SAFETY: Fresh allocation returned once with its exact request.
    unsafe { slab.release(again) };
    Pool::close(slab.try_into_parts());
    Failure {
        step: 1,
        cause,
        expected: true,
        completed: 1,
        returned: 0,
        live_before: (before * size) as u64,
        live_after: (after * size) as u64,
        digest: u64::from(marker),
    }
}

pub(super) struct Refusals;

impl Refusals {
    pub(super) fn run(config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
        let size = 1025 + seed as usize % 1024;
        let required = IndexedPlan::try_new(CLASS, 2)
            .expect("table")
            .directory_layout()
            .size();
        let expected = [required - 1, 0, 0, 0x2ab3, 0x2ab3, 0x2ab3];
        let spec = Workload {
            id: "slab.refusal.v1",
            seed,
            lane: Stage::Failure,
            items: 1,
            unit: "refusal",
            setup: "short table, quota, outside window; independent one-live oversize, table and source limits",
            allocator: "borrowed.allocated.window.indexed",
            trace_digest: Pool::mix(required as u64, size),
            expected: Datum {
                units_per_iter: expected.len() as u64,
                digest: expected.into_iter().fold(0, Pool::mix),
            },
            comparison: Comparison::Absolute,
        };
        let stage = config.inputs().stage;
        if stage == Stage::Plan {
            return out.plan(config, &spec);
        }
        if !matches!(stage, Stage::Verify | Stage::Failure) {
            return Ok(());
        }
        let mut result = Datum {
            units_per_iter: 0,
            digest: 0,
        };
        for row in binding(required).into_iter().chain([
            populated::<2>(
                2,
                size,
                "indexed.oversize",
                AllocError::unsupported_layout(),
            ),
            populated::<1>(
                2,
                size,
                "indexed.directory",
                AllocError::metadata_exhausted(),
            ),
            populated::<2>(1, size, "indexed.source", AllocError::exhausted()),
        ]) {
            result.units_per_iter += 1;
            result.digest = Pool::mix(result.digest, row.digest as usize);
            if stage == Stage::Failure {
                out.failure(&spec, row)?;
            }
        }
        if stage == Stage::Verify {
            out.check(&spec, result)?;
        }
        Ok(())
    }
}
