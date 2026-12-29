//! One thread, one event, one lookup trace. A separate FD per reading
//! avoids scaling multiplexed or partially scheduled counters.

use std::io::Result;

use allocx_bench::Datum;

#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]
use std::{
    ffi::{c_int, c_long, c_ulong},
    fs::File,
    io::{Error, Read},
    os::fd::{AsRawFd, FromRawFd},
};

pub(super) enum Reading {
    #[cfg(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    ))]
    Count(u64, Datum),
    Unsupported(String),
}

#[derive(Clone, Copy)]
pub(super) enum Event {
    Cycles,
    Instructions,
    L1Misses,
    LlcMisses,
    BranchMisses,
}

impl Event {
    pub(super) const fn all() -> [Self; 5] {
        [
            Self::Cycles,
            Self::Instructions,
            Self::L1Misses,
            Self::LlcMisses,
            Self::BranchMisses,
        ]
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Cycles => "cycles",
            Self::Instructions => "instructions",
            Self::L1Misses => "l1d-load-misses",
            Self::LlcMisses => "llc-load-misses",
            Self::BranchMisses => "branch-misses",
        }
    }

    #[cfg(not(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    )))]
    pub(super) fn measure(self, _run: impl FnOnce() -> Result<Datum>) -> Result<Reading> {
        Ok(Reading::Unsupported(
            "perf_event_open backend requires Linux x86_64 LP64".into(),
        ))
    }
}

#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;

    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]
impl Event {
    fn open(self) -> Result<File> {
        // Linux UAPI perf_event.h: PERF_ATTR_SIZE_VER0, type (low
        // u32) and size (high u32) share the first little-endian word.
        const PERF_EVENT_OPEN: c_long = 298;
        const FD_CLOEXEC: c_ulong = 1 << 3;
        const HARDWARE: u64 = 0;
        const HW_CACHE: u64 = 3;
        const READ_MISS: u64 = 1 << 16;
        const USER_DISABLED: u64 = 1 | (1 << 5) | (1 << 6);
        const TIME_ENABLED_RUNNING: u64 = 1 | 2;

        let (kind, config) = match self {
            Self::Cycles => (HARDWARE, 0),
            Self::Instructions => (HARDWARE, 1),
            Self::L1Misses => (HW_CACHE, READ_MISS),
            Self::LlcMisses => (HW_CACHE, 2 | READ_MISS),
            Self::BranchMisses => (HARDWARE, 5),
        };
        let mut attr = [0_u64; 8];
        attr[0] = kind | (64 << 32);
        attr[1] = config;
        attr[4] = TIME_ENABLED_RUNNING;
        attr[5] = USER_DISABLED;
        // SAFETY: native aligned 64-byte writable attr v0 lives throughout
        // the syscall. pid=0 selects only this thread, cpu=-1, group=-1.
        let fd = unsafe {
            syscall(
                PERF_EVENT_OPEN,
                attr.as_mut_ptr(),
                0_i64,
                -1_i64,
                -1_i64,
                FD_CLOEXEC,
            )
        };
        if fd == -1 {
            return Err(Error::last_os_error());
        }
        // SAFETY: a successful perf_event_open yields a unique owned fd.
        Ok(unsafe { File::from_raw_fd(fd as c_int) })
    }

    pub(super) fn measure(self, run: impl FnOnce() -> Result<Datum>) -> Result<Reading> {
        const ENABLE: c_ulong = 0x2400;
        const DISABLE: c_ulong = 0x2401;

        let mut file = match self.open() {
            Ok(file) => file,
            // Unsupported generic event, denied access, unavailable PMU.
            // Exhausted file handles and other unexpected errors must fail.
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(1 | 2 | 13 | 16 | 19 | 22 | 38 | 95)
                ) =>
            {
                return Ok(Reading::Unsupported(format!("perf_event_open: {error}")));
            }
            Err(error) => return Err(error),
        };
        let fd = file.as_raw_fd();
        // SAFETY: both ioctls operate on a live perf descriptor; flags 0
        // target this one event. There are no pointer arguments.
        if unsafe { ioctl(fd, ENABLE, 0_u64) } != 0 {
            return Err(Error::last_os_error());
        }
        let observed = run();
        // SAFETY: the same file is still owned by this function.
        if unsafe { ioctl(fd, DISABLE, 0_u64) } != 0 {
            return Err(Error::last_os_error());
        }
        let datum = observed?;
        let mut bytes = [0_u8; 24];
        if file.read(&mut bytes)? != bytes.len() {
            return Err(Error::other("short perf_event read"));
        }
        let words = bytes.as_chunks::<8>().0;
        let enabled = u64::from_ne_bytes(words[1]);
        let running = u64::from_ne_bytes(words[2]);
        if enabled == 0 || enabled != running {
            return Ok(Reading::Unsupported(format!(
                "partial PMU coverage: enabled={enabled}, running={running}"
            )));
        }
        Ok(Reading::Count(u64::from_ne_bytes(words[0]), datum))
    }
}
