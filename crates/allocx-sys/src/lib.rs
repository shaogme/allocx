//! Narrow operating-system operations. Features select independent modules;
//! they do not promise OS permission, allocator ownership or CPU eligibility.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(all(
    feature = "cpu",
    not(miri),
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            target_vendor = "unknown",
            any(target_env = "gnu", target_env = "musl")
        ),
        all(
            target_os = "windows",
            target_vendor = "pc",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]
pub mod cpu;

#[cfg(all(
    feature = "numa",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_os = "linux",
    target_vendor = "unknown",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_env = "gnu", target_env = "musl")
))]
pub mod numa;

#[cfg(all(
    feature = "tls",
    target_has_atomic = "8",
    target_has_atomic = "32",
    any(
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
        all(target_os = "android", target_env = ""),
        all(
            target_os = "windows",
            target_vendor = "pc",
            target_abi = "",
            any(target_env = "gnu", target_env = "msvc")
        )
    )
))]
mod tls;

#[cfg(all(
    feature = "vm",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(
        all(
            target_os = "linux",
            target_vendor = "unknown",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(
            target_os = "android",
            target_env = "",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "gnu", target_env = "msvc")
        )
    )
))]
pub mod vm;

#[cfg(all(
    feature = "parking",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(target_os = "android", target_arch = "aarch64", target_env = ""),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]
pub use parking::AddressWait;

#[cfg(all(
    feature = "process",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(target_os = "android", target_arch = "aarch64", target_env = ""),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]
pub use process::ProcessExit;

#[cfg(all(
    feature = "tls",
    target_has_atomic = "8",
    target_has_atomic = "32",
    any(
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
        all(target_os = "android", target_env = ""),
        all(
            target_os = "windows",
            target_vendor = "pc",
            target_abi = "",
            any(target_env = "gnu", target_env = "msvc")
        )
    )
))]
pub use tls::{TlsDestructor, TlsKey};

#[cfg(any(
    all(
        feature = "bench",
        target_os = "linux",
        not(target_vendor = "unikraft"),
        not(target_family = "wasm"),
        any(target_env = "gnu", target_env = "musl")
    ),
    all(
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(
            all(
                any(feature = "vm", feature = "numa"),
                target_os = "linux",
                target_vendor = "unknown",
                any(target_env = "gnu", target_env = "musl")
            ),
            all(feature = "vm", target_os = "android", target_env = "")
        )
    )
))]
mod errno {
    use core::ffi::c_int;

    #[link(name = "c")]
    unsafe extern "C" {
        #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
        #[cfg_attr(target_os = "android", link_name = "__errno")]
        fn thread_errno() -> *mut c_int;
    }

    pub(crate) struct Errno;

    impl Errno {
        #[inline]
        pub(crate) fn last() -> i32 {
            // SAFETY: libc supplies a valid cell for the calling thread.
            unsafe { *thread_errno() }
        }
    }
}

#[cfg(all(
    target_os = "windows",
    any(
        all(
            feature = "vm",
            target_arch = "x86_64",
            target_pointer_width = "64",
            target_endian = "little",
            target_abi = "",
            target_vendor = "pc",
            any(target_env = "gnu", target_env = "msvc")
        ),
        all(
            feature = "tls",
            target_has_atomic = "8",
            target_has_atomic = "32",
            target_vendor = "pc",
            target_abi = "",
            any(target_env = "gnu", target_env = "msvc")
        ),
        all(
            feature = "cpu",
            not(miri),
            target_arch = "x86_64",
            target_pointer_width = "64",
            target_endian = "little",
            target_abi = "",
            target_vendor = "pc",
            target_has_atomic = "32",
            any(target_env = "msvc", target_env = "gnu")
        ),
        all(
            feature = "parking",
            target_arch = "x86_64",
            target_pointer_width = "64",
            target_vendor = "pc",
            target_endian = "little",
            target_abi = "",
            target_has_atomic = "ptr",
            target_has_atomic = "32",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]
mod win32 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "GetLastError"]
        fn get_last_error() -> u32;
        #[cfg(any(
            all(
                feature = "tls",
                target_has_atomic = "8",
                target_has_atomic = "32",
                target_vendor = "pc",
                target_abi = "",
                any(target_env = "gnu", target_env = "msvc")
            ),
            all(
                feature = "cpu",
                not(miri),
                target_arch = "x86_64",
                target_pointer_width = "64",
                target_endian = "little",
                target_abi = "",
                target_vendor = "pc",
                target_has_atomic = "32",
                any(target_env = "msvc", target_env = "gnu")
            )
        ))]
        #[link_name = "SetLastError"]
        fn set_last_error(code: u32);
    }

    pub(crate) struct LastError;

    impl LastError {
        #[inline]
        pub(crate) fn get() -> u32 {
            // SAFETY: this routine reads only the calling thread's error state.
            unsafe { get_last_error() }
        }

        #[cfg(any(
            all(
                feature = "tls",
                target_has_atomic = "8",
                target_has_atomic = "32",
                target_vendor = "pc",
                target_abi = "",
                any(target_env = "gnu", target_env = "msvc")
            ),
            all(
                feature = "cpu",
                not(miri),
                target_arch = "x86_64",
                target_pointer_width = "64",
                target_endian = "little",
                target_abi = "",
                target_vendor = "pc",
                target_has_atomic = "32",
                any(target_env = "msvc", target_env = "gnu")
            )
        ))]
        #[inline]
        pub(crate) fn set(code: u32) {
            // SAFETY: any DWORD is a valid thread-local last-error code.
            unsafe { set_last_error(code) }
        }
    }
}

#[cfg(all(
    feature = "parking",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(target_os = "android", target_arch = "aarch64", target_env = ""),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]
mod parking {
    use core::sync::atomic::AtomicU32;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    use core::arch::asm;

    #[cfg(target_os = "windows")]
    use core::{ffi::c_void, mem::size_of, ptr::from_ref};

    #[cfg(target_os = "windows")]
    use crate::win32::LastError;

    #[cfg(target_os = "windows")]
    #[link(name = "synchronization")]
    unsafe extern "system" {
        fn WaitOnAddress(
            address: *const c_void,
            compare_address: *const c_void,
            address_size: usize,
            milliseconds: u32,
        ) -> i32;
        fn WakeByAddressSingle(address: *const c_void);
    }

    /// Synchronous calls on a process-private, aligned 32-bit word. Nothing
    /// retains its address after return. These methods do not publish data,
    /// transfer ownership, or establish that a woken thread has resumed.
    pub struct AddressWait;

    impl AddressWait {
        /// Compares with one and waits only while the word still matches at
        /// kernel entry. Returns the untouched, full-width futex result.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        #[inline]
        pub fn wait(word: &AtomicU32) -> isize {
            const FUTEX_WAIT_PRIVATE: usize = 128;
            Self::futex(word, FUTEX_WAIT_PRIVATE)
        }

        /// Synchronously invokes wake-one and returns the raw count or error.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        #[inline]
        pub fn wake_one(word: &AtomicU32) -> isize {
            const FUTEX_WAKE_PRIVATE: usize = 129;
            Self::futex(word, FUTEX_WAKE_PRIVATE)
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        #[inline]
        fn futex(word: &AtomicU32, operation: usize) -> isize {
            let result: isize;
            // SAFETY: Both private operations take a live, four-byte aligned word
            // and value 1 (expected value or maximum wake count), no timeout, and
            // no further pointers. Their access ends before this reference expires.
            // No 'nomem' or 'readonly': the kernel can observe concurrent writes.
            unsafe {
                #[cfg(target_arch = "x86_64")]
                asm!(
                    "syscall",
                    inlateout("rax") 202isize => result,
                    in("rdi") word.as_ptr(),
                    in("rsi") operation,
                    in("rdx") 1usize,
                    in("r10") 0usize,
                    in("r8") 0usize,
                    in("r9") 0usize,
                    lateout("rcx") _,
                    lateout("r11") _,
                    options(nostack)
                );
                #[cfg(target_arch = "aarch64")]
                asm!(
                    "svc 0",
                    inlateout("x0") word.as_ptr() => result,
                    in("x1") operation,
                    in("x2") 1usize,
                    in("x3") 0usize,
                    in("x4") 0usize,
                    in("x5") 0usize,
                    in("x8") 98usize,
                    options(nostack)
                );
            }
            result
        }

        /// Waits on an aligned word with expected value one; an ordinary return
        /// requests a recheck. Failure preserves the DWORD from this thread.
        #[cfg(target_os = "windows")]
        #[inline]
        pub fn wait(word: &AtomicU32) -> Result<(), u32> {
            let expected = 1_u32;
            // SAFETY: Both addresses cover a live four-byte value through return.
            let succeeded = unsafe {
                WaitOnAddress(
                    word.as_ptr().cast(),
                    from_ref(&expected).cast(),
                    size_of::<u32>(),
                    u32::MAX,
                )
            };
            // SAFETY: Only FALSE has a diagnostic; no intervening operation
            // calls the OS or touches this thread's error code.
            Self::wait_result(succeeded, LastError::get)
        }

        #[cfg(any(test, target_os = "windows"))]
        #[inline]
        fn wait_result(succeeded: i32, last_error: impl FnOnce() -> u32) -> Result<(), u32> {
            if succeeded != 0 {
                Ok(())
            } else {
                Err(last_error())
            }
        }

        /// Returns only after the VOID wake call. There is no Win32 error or
        /// waiter-count result to read.
        #[cfg(target_os = "windows")]
        #[inline]
        pub fn wake_one(word: &AtomicU32) {
            // SAFETY: The word stays live throughout the synchronous wake.
            unsafe { WakeByAddressSingle(word.as_ptr().cast()) }
        }
    }

    #[test]
    fn wait_error_is_only_sampled_for_windows_false() {
        for ok in [1, -1, i32::MIN] {
            assert_eq!(
                AddressWait::wait_result(ok, || panic!("stale error")),
                Ok(())
            );
        }
        for error in [0, 1460, 0x8000_0000, u32::MAX] {
            assert_eq!(AddressWait::wait_result(0, || error), Err(error));
        }
    }

    #[cfg(all(not(miri), any(target_os = "linux", target_os = "android")))]
    #[test]
    fn futex_mismatch_and_no_waiter_report_real_raw_results() {
        let word = AtomicU32::new(2);
        assert_eq!(AddressWait::wait(&word), -11);
        assert_eq!(AddressWait::wake_one(&word), 0);
    }
}

#[cfg(all(
    feature = "process",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(target_os = "android", target_arch = "aarch64", target_env = ""),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]
mod process {
    use core::arch::asm;

    /// Non-returning termination primitives, with no logging, unwinding,
    /// callback, allocation, or choice of diagnostic policy.
    pub struct ProcessExit;

    impl ProcessExit {
        /// Exits the calling process's whole thread group with the supplied status.
        /// If that system call unexpectedly returns, traps synchronously instead.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        pub fn exit_group(status: u8) -> ! {
            // SAFETY: exit_group needs only a status. The synchronous illegal
            // instruction in the same block is what makes noreturn valid even
            // under a filter that makes the syscall return.
            unsafe {
                #[cfg(target_arch = "x86_64")]
                asm!(
                    "syscall",
                    "ud2",
                    in("rax") 231usize,
                    in("rdi") usize::from(status),
                    options(noreturn, nostack)
                );
                #[cfg(target_arch = "aarch64")]
                asm!(
                    "svc 0",
                    "udf #0",
                    in("x8") 94usize,
                    in("x0") usize::from(status),
                    options(noreturn, nostack)
                );
            }
        }

        /// Fast-fails a Windows x64 process with FAST_FAIL_FATAL_APP_EXIT (7).
        /// If execution unexpectedly continues, traps synchronously instead.
        #[cfg(target_os = "windows")]
        pub fn fast_fail() -> ! {
            // SAFETY: Windows 8+ x64 fast fail takes a reason in ECX and is not
            // a recoverable SEH exception. Both GNU and MSVC use this native ABI.
            unsafe { asm!("int 0x29", "ud2", in("ecx") 7u32, options(noreturn, nostack)) }
        }
    }
}

#[cfg(all(
    feature = "bench",
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl")
))]
pub mod bench {
    //! Linux GNU/musl primitives used only by hosted measurement tools.
    //!
    //! Affinity and page locks use native C scalar and word widths; the clock
    //! requires the stated x86_64/AArch64 little-endian LP64 ABI. Perf additionally
    //! requires x86_64. These are ABI gates, not proof of runtime permission.
    //! Excludes non-native Unikraft and WebAssembly Linux-like targets.
    //! Native validation is on x86_64 GNU and musl; other admitted architectures
    //! are not claimed as natively tested.

    pub use linux::Bench;

    #[cfg(all(
        target_arch = "x86_64",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = ""
    ))]
    pub use linux::PerfEvent;

    mod linux {
        use core::{
            ffi::{c_int, c_void},
            mem::size_of_val,
            num::NonZeroUsize,
            ptr::NonNull,
        };

        use crate::errno::Errno;

        #[cfg(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            target_endian = "little",
            target_abi = ""
        ))]
        use core::ffi::{c_long, c_ulong};

        #[link(name = "c")]
        unsafe extern "C" {
            fn sched_setaffinity(pid: c_int, bytes: usize, mask: *const c_void) -> c_int;

            fn sched_getaffinity(pid: c_int, bytes: usize, mask: *mut c_void) -> c_int;

            fn mlock(addr: *const c_void, len: usize) -> c_int;

            fn munlock(addr: *const c_void, len: usize) -> c_int;
        }

        fn status(rc: c_int) -> Result<(), i32> {
            if rc == 0 { Ok(()) } else { Err(Errno::last()) }
        }

        /// Process-local benchmark operations. None allocate a mask or select a CPU.
        pub struct Bench;

        impl Bench {
            /// Copy the calling thread's current CPU mask into native words.
            pub fn read_affinity(words: &mut [usize]) -> Result<(), i32> {
                // SAFETY: pid 0 is the calling thread; the whole aligned slice is writable.
                status(unsafe {
                    sched_getaffinity(0, size_of_val(words), words.as_mut_ptr().cast())
                })
            }

            /// Request the given CPU mask for the calling thread; read it back to
            /// verify the set actually permitted by the system.
            pub fn set_affinity(words: &[usize]) -> Result<(), i32> {
                // SAFETY: pid 0 is the calling thread; the whole aligned slice is readable.
                status(unsafe { sched_setaffinity(0, size_of_val(words), words.as_ptr().cast()) })
            }

            /// Lock pages in this live mapping for a hosted refusal-injection test.
            ///
            /// # Safety
            /// The complete page-rounded range must belong to the caller's live
            /// mapping. The caller authorizes changing its page lock state.
            pub unsafe fn lock_pages(base: NonNull<u8>, len: NonZeroUsize) -> Result<(), i32> {
                // SAFETY: the caller provides the live mapping and authority.
                status(unsafe { mlock(base.as_ptr().cast(), len.get()) })
            }

            /// Undo a page lock; this is not a VM lease operation.
            ///
            /// # Safety
            /// The complete page-rounded range must still refer to a live mapping
            /// whose lock state the caller has authority to change.
            pub unsafe fn unlock_pages(base: NonNull<u8>, len: NonZeroUsize) -> Result<(), i32> {
                // SAFETY: the caller provides the live mapping and authority.
                status(unsafe { munlock(base.as_ptr().cast(), len.get()) })
            }

            /// Read CLOCK_THREAD_CPUTIME_ID as raw (seconds, nanoseconds), never
            /// elapsed wall time. The LP64 glibc/musl timespec is two signed longs.
            #[cfg(all(
                target_pointer_width = "64",
                target_endian = "little",
                target_abi = "",
                any(target_arch = "x86_64", target_arch = "aarch64"),
                any(target_env = "gnu", target_env = "musl")
            ))]
            pub fn thread_cpu_time() -> Result<(i64, i64), i32> {
                #[repr(C)]
                struct Timespec {
                    seconds: i64,
                    nanos: i64,
                }

                unsafe extern "C" {
                    fn clock_gettime(clock_id: c_int, out: *mut Timespec) -> c_int;
                }

                const CLOCK_THREAD_CPUTIME_ID: c_int = 3;

                let mut time = Timespec {
                    seconds: 0,
                    nanos: 0,
                };
                // SAFETY: the matching libc ABI writes one timespec on success.
                status(unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut time) })?;
                Ok((time.seconds, time.nanos))
            }
        }

        /// Supported perf_event_open configurations: one disabled userspace event
        /// on the calling thread. No grouping, sampling buffers, or inheritance.
        #[cfg(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            target_endian = "little",
            target_abi = ""
        ))]
        #[derive(Clone, Copy)]
        pub enum PerfEvent {
            /// Hardware CPU cycles.
            Cycles,
            /// Retired instructions.
            Instructions,
            /// L1 data-cache read misses.
            L1Misses,
            /// Last-level cache read misses.
            LlcMisses,
            /// Branch prediction misses.
            BranchMisses,
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            target_endian = "little",
            target_abi = ""
        ))]
        impl Bench {
            /// Open exactly one counter with CLOEXEC and return its uniquely owned
            /// file descriptor. On success the caller must take ownership and close
            /// it exactly once; on failure no descriptor was acquired.
            pub fn open_event(event: PerfEvent) -> Result<c_int, i32> {
                unsafe extern "C" {
                    fn syscall(number: c_long, ...) -> c_long;
                }

                const PERF_EVENT_OPEN: c_long = 298;
                const FD_CLOEXEC: c_ulong = 1 << 3;
                const HARDWARE: u64 = 0;
                const HW_CACHE: u64 = 3;
                const READ_MISS: u64 = 1 << 16;
                const USER_DISABLED: u64 = 1 | (1 << 5) | (1 << 6);
                const TIME_ENABLED_RUNNING: u64 = 1 | 2;

                let (kind, config) = match event {
                    PerfEvent::Cycles => (HARDWARE, 0),
                    PerfEvent::Instructions => (HARDWARE, 1),
                    PerfEvent::L1Misses => (HW_CACHE, READ_MISS),
                    PerfEvent::LlcMisses => (HW_CACHE, 2 | READ_MISS),
                    PerfEvent::BranchMisses => (HARDWARE, 5),
                };
                // PERF_ATTR_SIZE_VER0, type/size packed into the first LE u64.
                let mut attr = [0_u64; 8];
                attr[0] = kind | (64 << 32);
                attr[1] = config;
                attr[4] = TIME_ENABLED_RUNNING;
                attr[5] = USER_DISABLED;
                // SAFETY: native aligned, initialized 64-byte attr v0. pid=0,
                // cpu=-1 and group=-1 measure only the calling thread.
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
                    Err(Errno::last())
                } else {
                    // Linux file descriptors are nonnegative C ints.
                    Ok(fd as c_int)
                }
            }

            /// Enable or disable a single counter. No other ioctl requests or flags.
            ///
            /// # Safety
            /// `fd` must be a live perf descriptor the caller controls, not subject
            /// to concurrent close or reuse for the duration of the call.
            pub unsafe fn set_event_enabled(fd: c_int, enabled: bool) -> Result<(), i32> {
                // Linux headers agree on the request values, but libc's parameter
                // is int on musl and unsigned long on glibc.
                #[cfg(target_env = "musl")]
                type Request = c_int;
                #[cfg(not(target_env = "musl"))]
                type Request = c_ulong;

                unsafe extern "C" {
                    fn ioctl(fd: c_int, request: Request, ...) -> c_int;
                }

                const ENABLE: Request = 0x2400;
                const DISABLE: Request = 0x2401;

                // SAFETY: the caller borrows a live perf fd; flags=0 targets only
                // this counter. Neither named ioctl takes a userspace pointer.
                status(unsafe { ioctl(fd, if enabled { ENABLE } else { DISABLE }, 0_u64) })
            }
        }
    }
}
