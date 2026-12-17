//! Hosted harness for repository benchmarks. Not a production allocation API.

mod config;
mod harness;
#[cfg(feature = "host-allocator")]
mod trees;

pub use config::{BenchConfig, RunInputs, Stage};
pub use harness::{Comparison, Datum, Failure, Observation, Output, Records, Workload};

#[cfg(feature = "host-allocator")]
pub use trees::{
    Meter as TreeMeter, Mode as TreeMode, Provider as TreeProvider, Shape as TreeShape,
    Suite as TreeSuite, Tree, Word as TreeWord,
};

use std::io::{Error, ErrorKind, Result as IoResult};

#[cfg(target_os = "linux")]
use core::{
    ffi::{c_int, c_void},
    mem::size_of_val,
};

#[cfg(feature = "host-allocator")]
use std::{
    alloc::{GlobalAlloc, System},
    num::NonZeroUsize,
    ptr::NonNull,
};

#[cfg(feature = "host-allocator")]
use allocx_core::{AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, LiveSlot, Release};

/// Pin the calling worker and verify a singleton affinity mask. CPU must be
/// one of the controller's allowed CPUs, not a worker number.
pub fn pin_current_worker(cpu: usize) -> IoResult<()> {
    #[cfg(target_os = "linux")]
    {
        pin_linux(cpu)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cpu;
        Err(Error::new(
            ErrorKind::Unsupported,
            "Linux affinity required",
        ))
    }
}

#[cfg(target_os = "linux")]
fn pin_linux(cpu: usize) -> IoResult<()> {
    unsafe extern "C" {
        fn sched_setaffinity(pid: c_int, bytes: usize, mask: *const c_void) -> c_int;
        fn sched_getaffinity(pid: c_int, bytes: usize, mask: *mut c_void) -> c_int;
    }

    let width = usize::BITS as usize;
    let mut words = vec![0usize; 16];
    loop {
        // SAFETY: pid 0 selects the calling thread; the buffer is writable for exactly bytes.
        let status =
            unsafe { sched_getaffinity(0, size_of_val(&words[..]), words.as_mut_ptr().cast()) };
        if status == 0 {
            break;
        }
        let error = Error::last_os_error();
        if error.raw_os_error() != Some(22) || words.len() == 16384 {
            return Err(error);
        }
        words.resize(words.len() * 2, 0);
    }
    let Some(word) = words.get(cpu / width) else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "CPU outside kernel affinity mask",
        ));
    };
    if word & (1 << (cpu % width)) == 0 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "CPU outside allowed affinity",
        ));
    }
    words.fill(0);
    words[cpu / width] = 1 << (cpu % width);
    // SAFETY: The bit mask is readable for exactly bytes.
    if unsafe { sched_setaffinity(0, size_of_val(&words[..]), words.as_ptr().cast()) } != 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: The bit mask is writable for exactly bytes.
    if unsafe { sched_getaffinity(0, size_of_val(&words[..]), words.as_mut_ptr().cast()) } != 0 {
        return Err(Error::last_os_error());
    }
    if words.into_iter().enumerate().all(|(i, word)| {
        word == if i == cpu / width {
            1 << (cpu % width)
        } else {
            0
        }
    }) {
        Ok(())
    } else {
        Err(Error::other(
            "effective affinity differs from requested CPU",
        ))
    }
}

#[cfg(feature = "host-allocator")]
/// Explicit adapter for hosted experiments. It uses Core's default
/// allocate-copy-release resize; it does not benchmark native realloc.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostSystem;

#[cfg(feature = "host-allocator")]
// SAFETY: System allocates disjoint live storage with the requested nonzero layout.
unsafe impl Allocate for HostSystem {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        // SAFETY: AllocRequest is nonzero and carries a validated Layout.
        let ptr = NonNull::new(unsafe { System.alloc(*request.layout()) })
            .ok_or_else(AllocError::exhausted)?;
        // SAFETY: One fresh allocation with exactly the requested layout.
        Ok(unsafe { LiveBlock::issue(ptr, goal, request.layout().size()) })
    }

    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        _ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        let layout = *request.layout();
        // SAFETY: The supplied slot is vacant; System never grants excess.
        let staged = unsafe { slot.prepare(request, layout.size()) };
        // SAFETY: The staged allocation request is validated and nonzero.
        let pointer =
            NonNull::new(unsafe { System.alloc(layout) }).ok_or_else(AllocError::exhausted)?;
        // SAFETY: The original pointer owns the disjoint allocation and all
        // potentially fallible work is complete. Only this pointer is published.
        unsafe { staged.publish(pointer) };
        Ok(())
    }
}

#[cfg(feature = "host-allocator")]
// SAFETY: The caller guarantees unique ownership and the original request; System dealloc
// does not invalidate other blocks and does not allocate or unwind on this path.
unsafe impl Release for HostSystem {
    unsafe fn release(&self, current: LiveBlock) {
        let ptr = current.pointer();
        let request = current.request();
        // SAFETY: The caller supplied a live block of this exact layout from HostSystem.
        unsafe { System.dealloc(ptr.as_ptr(), *request.layout()) }
    }

    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: Take the live base out of its slot, then release through
        // System with its exact original layout. No full record is moved.
        unsafe {
            slot.retire_with(|pointer, request| {
                System.dealloc(pointer.as_ptr(), *request.layout());
            });
        }
    }
}
