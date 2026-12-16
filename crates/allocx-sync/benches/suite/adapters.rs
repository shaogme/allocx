use std::{
    alloc::Layout,
    cell::Cell,
    hint::black_box,
    io::{Error, Result as IoResult},
    ptr::NonNull,
    slice::from_raw_parts,
    time::Duration,
};

use super::{Job, Load, State};
use allocx_bench::{Datum, HostSystem, Output, Stage};
use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    Release, ResizeRange,
};

#[cfg(not(feature = "inspect-ext"))]
use allocx_sync::{AllocMutex, FairAllocMutex, SpinLock};

#[cfg(feature = "inspect-ext")]
use super::profile::Events;
#[cfg(feature = "inspect-ext")]
use allocx_sync::{
    ProfiledAllocMutex as AllocMutex, ProfiledFairAllocMutex as FairAllocMutex,
    ProfiledSpinLock as SpinLock,
};

/// HostSystem with a non-Sync ledger for independent preflight. Timing uses
/// HostSystem itself. Both use the same allocate-copy-release default resize.
#[derive(Default)]
struct Audit {
    acquired: Cell<usize>,
    returned: Cell<usize>,
}

// SAFETY: HostSystem owns each fresh block. Only a successful call changes
// the independent test ledger. The wrapper serializes all ledger accesses.
unsafe impl Allocate for Audit {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let ptr = HostSystem.try_allocate(request)?;
        self.acquired.set(self.acquired.get().saturating_add(1));
        Ok(ptr)
    }
}

// SAFETY: The matching endpoint forwards the exact unique live request;
// recording the return neither allocates nor unwinds.
unsafe impl Release for Audit {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: Audit forwards its own unique HostSystem allocation unchanged.
        unsafe { HostSystem.release(ptr, request) };
        self.returned.set(self.returned.get().saturating_add(1));
    }
}

impl Inspect for Audit {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        if let Some(node) = out.push_node("sync-bench::Audit", None, parent, MemoryStats::default())
        {
            out.push_counter(node, "sync-bench::acquired", self.acquired.get(), false);
            out.push_counter(node, "sync-bench::returned", self.returned.get(), false);
        }
    }
}

fn request(bytes: usize) -> IoResult<AllocRequest> {
    AllocRequest::try_new(Layout::from_size_align(bytes, 8).map_err(Error::other)?)
        .map_err(Error::other)
}

fn replay<A: Release + Sync, const CHECK: bool>(
    job: &Job<'_>,
    endpoint: &A,
    iterations: usize,
) -> IoResult<(Datum, Duration)> {
    let grow = job.load == Load::Grow;
    let bytes = if grow { 4096 } else { 32 };
    let old = request(bytes)?;
    let new = request(8192)?;
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: bytes,
    }];
    let (state, elapsed) = job.parallel(iterations, |_, tag, count| {
        let mut result = State::default();
        for _ in 0..count {
            let original = endpoint.try_allocate(old).map_err(Error::other)?;
            // SAFETY: This worker uniquely owns all bytes of the fresh block.
            unsafe { original.as_ptr().write_bytes(tag, bytes) };
            let (ptr, exact) = if grow {
                // SAFETY: No live references. One fully initialized, in-bounds
                // old prefix is mapped to the same offset in the new block.
                match unsafe { endpoint.try_resize(black_box(original), old, new, &ranges) } {
                    Ok(ptr) => (ptr, new),
                    Err(err) => {
                        // SAFETY: Failed resize preserves the old ownership.
                        unsafe { endpoint.release(original, old) };
                        return Err(Error::other(err));
                    }
                }
            } else {
                (original, old)
            };
            // SAFETY: Both paths preserve the initialized prefix. No slice
            // outlives the block. Budget the full scan only in preflight.
            let data = unsafe { from_raw_parts(black_box(ptr).as_ptr(), bytes) };
            let valid = !CHECK || data.iter().all(|&byte| byte == tag);
            result.sum += u64::from(data[bytes - 1]);
            // SAFETY: Exact final request and original, shared release endpoint.
            unsafe { endpoint.release(ptr, exact) };
            if !valid {
                return Err(Error::other("wrapper corrupted allocation contents"));
            }
            result.done += 1;
        }
        Ok(result)
    })?;
    Ok((job.check(iterations, state)?, elapsed))
}

fn audited(
    job: &Job<'_>,
    endpoint: impl Release + Sync + Inspect,
    _out: Option<&mut Output>,
) -> IoResult<(Datum, Duration)> {
    let result = replay::<_, true>(job, &endpoint, 1)?;
    let mut nodes = [None; 2];
    let mut counters = [None; 2];
    let mut inspect = InspectOutput::new(&mut nodes, &mut counters)
        .map_err(|_| Error::other("cannot inspect allocator ledger"))?;
    let report = inspect.capture(&endpoint);
    let calls = job.work.expected.units_per_iter * if job.load == Load::Grow { 2 } else { 1 };
    if report.nodes_written() != 2
        || report.counters_written() != 2
        || inspect
            .counters()
            .iter()
            .flatten()
            .any(|c| c.saturated() || c.value() as u64 != calls)
    {
        return Err(Error::other("wrong allocation/release balance"));
    }
    #[cfg(feature = "inspect-ext")]
    Events::capture(job, &endpoint, 0, _out)?;
    Ok(result)
}

pub(super) struct Adapters;

impl Adapters {
    pub(super) fn run(
        job: &Job<'_>,
        iterations: usize,
        out: Option<&mut Output>,
    ) -> IoResult<(Datum, Duration)> {
        if job.work.lane == Stage::Timing {
            // Verify the exact native path as well as the independent ledger.
            let row = match job.backend {
                "alloc" => replay::<_, false>(job, &AllocMutex::new(HostSystem), iterations),
                "fair-alloc" => {
                    replay::<_, false>(job, &FairAllocMutex::new(HostSystem), iterations)
                }
                "spin" => replay::<_, false>(job, &SpinLock::new(HostSystem), iterations),
                _ => Err(Error::other("invalid allocator wrapper")),
            }?;
            if job.stage == Stage::Timing {
                return Ok(row);
            }
        }
        match job.backend {
            "alloc" => audited(job, AllocMutex::new(Audit::default()), out),
            "fair-alloc" => audited(job, FairAllocMutex::new(Audit::default()), out),
            "spin" => audited(job, SpinLock::new(Audit::default()), out),
            _ => Err(Error::other("invalid allocator wrapper")),
        }
    }
}
