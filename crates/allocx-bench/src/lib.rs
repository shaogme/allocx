//! Hosted harness for repository benchmarks. Not a production allocation API.

mod config;
mod harness;
#[cfg(feature = "host-allocator")]
mod trees;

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
pub use allocx_sys::bench::PerfEvent;

pub use config::{BenchConfig, RunInputs, Stage};
pub use harness::{Comparison, Datum, Failure, Observation, Output, Records, Workload};

#[cfg(feature = "host-allocator")]
pub use trees::{
    Meter as TreeMeter, Mode as TreeMode, Provider as TreeProvider, Shape as TreeShape,
    Suite as TreeSuite, Tree, Word as TreeWord,
};

use std::{
    io::{Error, ErrorKind, Result as IoResult},
    time::Duration,
};

#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl")
))]
use allocx_sys::bench::Bench;

#[cfg(any(
    all(
        target_os = "linux",
        not(target_vendor = "unikraft"),
        not(target_family = "wasm"),
        any(target_env = "gnu", target_env = "musl")
    ),
    feature = "host-allocator"
))]
use core::{num::NonZeroUsize, ptr::NonNull};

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
use std::{
    fs::File,
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

#[cfg(feature = "host-allocator")]
use std::alloc::{GlobalAlloc, System};

#[cfg(feature = "host-allocator")]
use allocx_core::{AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, LiveSlot, Release};

/// Pin the calling worker and verify a singleton affinity mask. CPU must be
/// one of the controller's allowed CPUs, not a worker number.
pub fn pin_current_worker(cpu: usize) -> IoResult<()> {
    #[cfg(all(
        target_os = "linux",
        not(target_vendor = "unikraft"),
        not(target_family = "wasm"),
        any(target_env = "gnu", target_env = "musl")
    ))]
    {
        pin_linux(cpu)
    }
    #[cfg(not(all(
        target_os = "linux",
        not(target_vendor = "unikraft"),
        not(target_family = "wasm"),
        any(target_env = "gnu", target_env = "musl")
    )))]
    {
        let _ = cpu;
        Err(Error::new(
            ErrorKind::Unsupported,
            "Linux GNU/musl affinity required",
        ))
    }
}

#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl")
))]
fn pin_linux(cpu: usize) -> IoResult<()> {
    let width = usize::BITS as usize;
    let mut words = vec![0usize; 16];
    loop {
        match Bench::read_affinity(&mut words) {
            Ok(()) => break,
            Err(22) if words.len() < 16384 => {}
            Err(code) => return Err(Error::from_raw_os_error(code)),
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
    Bench::set_affinity(&words).map_err(Error::from_raw_os_error)?;
    Bench::read_affinity(&mut words).map_err(Error::from_raw_os_error)?;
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

/// Time spent executing the calling thread; never falls back to wall time.
#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_env = "gnu", target_env = "musl")
))]
pub fn thread_cpu_time() -> IoResult<Duration> {
    let (seconds, nanos) = Bench::thread_cpu_time().map_err(Error::from_raw_os_error)?;
    if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "invalid thread CPU timespec",
        ));
    }
    Ok(Duration::new(seconds as u64, nanos as u32))
}

/// No thread CPU clock provider for this target.
#[cfg(not(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_env = "gnu", target_env = "musl")
)))]
pub fn thread_cpu_time() -> IoResult<Duration> {
    Err(Error::new(
        ErrorKind::Unsupported,
        "no thread CPU clock provider",
    ))
}

/// Lock a page-rounded live VM fixture range.
///
/// # Safety
/// The complete rounded range must be mapped and belong to this fixture.
/// The caller is responsible for the lock's effect beyond this call.
#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl")
))]
pub unsafe fn lock_pages(base: NonNull<u8>, len: NonZeroUsize) -> IoResult<()> {
    // SAFETY: the contract is forwarded to the named system operation.
    unsafe { Bench::lock_pages(base, len) }.map_err(Error::from_raw_os_error)
}

/// Unlock a freshly verified, live VM fixture range.
///
/// # Safety
/// The caller must control the whole page-rounded range, hold the current
/// mapping and be authorized to remove its memory lock.
#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl")
))]
pub unsafe fn unlock_pages(base: NonNull<u8>, len: NonZeroUsize) -> IoResult<()> {
    // SAFETY: the contract is forwarded to the named system operation.
    unsafe { Bench::unlock_pages(base, len) }.map_err(Error::from_raw_os_error)
}

/// A uniquely owned event. Dropping this value closes the fd even if the
/// measured operation fails, unwinds, or disabling the counter fails.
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
pub struct PerfCounter(File);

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
impl PerfCounter {
    /// Create a disabled userspace-only counter for this thread.
    pub fn open(event: PerfEvent) -> IoResult<Self> {
        let fd = Bench::open_event(event).map_err(Error::from_raw_os_error)?;
        // SAFETY: a successful open transfers exactly one owned descriptor.
        let owner = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(Self(File::from(owner)))
    }

    /// Change this one event's state without changing its group or owner.
    pub fn set_enabled(&mut self, enabled: bool) -> IoResult<()> {
        // SAFETY: the file owns a live perf descriptor until self drops.
        unsafe { Bench::set_event_enabled(self.0.as_raw_fd(), enabled) }
            .map_err(Error::from_raw_os_error)
    }

    /// Read exactly one kernel record: raw count, enabled time, running time.
    /// A short read is a protocol error, never a zero or partial sample.
    pub fn read_sample(&mut self) -> IoResult<[u64; 3]> {
        read_sample(&mut self.0)
    }
}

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
fn read_sample(source: &mut impl Read) -> IoResult<[u64; 3]> {
    let mut bytes = [0_u8; 24];
    if source.read(&mut bytes)? != bytes.len() {
        return Err(Error::other("short perf_event read"));
    }
    let words = bytes.as_chunks::<8>().0;
    Ok([
        u64::from_ne_bytes(words[0]),
        u64::from_ne_bytes(words[1]),
        u64::from_ne_bytes(words[2]),
    ])
}

/// Explicit adapter for hosted experiments. It uses Core's default
/// allocate-copy-release resize; it does not benchmark native realloc.
#[cfg(feature = "host-allocator")]
#[derive(Clone, Copy, Debug, Default)]
pub struct HostSystem;

// SAFETY: System allocates disjoint live storage with the requested nonzero layout.
#[cfg(feature = "host-allocator")]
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

// SAFETY: The caller guarantees unique ownership and the original request; System dealloc
// does not invalidate other blocks and does not allocate or unwind on this path.
#[cfg(feature = "host-allocator")]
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

#[cfg(all(
    test,
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl"),
    not(miri)
))]
#[test]
fn worker_pin_checks_allowed_mask_and_only_changes_worker() {
    use std::thread;

    let mut original = vec![0usize; 16384];
    Bench::read_affinity(&mut original).expect("calling thread affinity");
    let selected = original
        .iter()
        .enumerate()
        .find_map(|(i, &word)| {
            (word != 0).then(|| i * usize::BITS as usize + word.trailing_zeros() as usize)
        })
        .expect("at least one allowed CPU");
    thread::spawn(move || {
        assert_eq!(
            pin_current_worker(usize::MAX)
                .expect_err("out-of-mask CPU")
                .kind(),
            ErrorKind::InvalidInput
        );
        pin_current_worker(selected).expect("pin to allowed CPU");
        let mut verified = vec![0usize; 16384];
        Bench::read_affinity(&mut verified).expect("read singleton");
        assert_eq!(verified.iter().map(|w| w.count_ones()).sum::<u32>(), 1);
        assert_ne!(
            verified[selected / usize::BITS as usize] & (1 << (selected % usize::BITS as usize)),
            0
        );
    })
    .join()
    .expect("worker affinity assertions");
    let mut after = vec![0usize; original.len()];
    Bench::read_affinity(&mut after).expect("calling thread affinity after join");
    assert_eq!(after, original);
}

#[cfg(all(
    test,
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(target_env = "gnu", target_env = "musl")
))]
#[test]
fn perf_record_rejects_short_reads_and_preserves_all_three_words() {
    let mut short = [0_u8; 23].as_slice();
    assert_eq!(
        read_sample(&mut short)
            .expect_err("truncated record")
            .to_string(),
        "short perf_event read"
    );
    let words = [91_u64, 47, 23];
    let bytes = words
        .into_iter()
        .flat_map(u64::to_ne_bytes)
        .collect::<Vec<_>>();
    assert_eq!(
        read_sample(&mut bytes.as_slice()).expect("complete record"),
        words
    );
}
