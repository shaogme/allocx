use core::{
    ffi::c_void,
    mem::{size_of, transmute},
};

use crate::win32::LastError;

type Handle = *mut c_void;
type Symbol = unsafe extern "system" fn() -> isize;
type Wow64 = unsafe extern "system" fn(Handle, *mut u16, *mut u16) -> i32;
type Xstate = unsafe extern "system" fn() -> u64;

#[repr(C)]
struct Version {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service_pack: [u16; 128],
}

type OsVersion = unsafe extern "system" fn(*mut Version) -> i32;

const _: () = assert!(size_of::<Version>() == 276);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn IsProcessorFeaturePresent(feature: u32) -> i32;
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn GetProcAddress(module: Handle, name: *const u8) -> Option<Symbol>;
}

const KERNEL32: [u16; 13] = [107, 101, 114, 110, 101, 108, 51, 50, 46, 100, 108, 108, 0];
const NTDLL: [u16; 10] = [110, 116, 100, 108, 108, 46, 100, 108, 108, 0];
const ERROR_PROC_NOT_FOUND: u32 = 127;

/// Reviewed IsProcessorFeaturePresent identifiers.
#[repr(u32)]
pub enum ProcessorFeature {
    /// PF_XSAVE_ENABLED.
    Xsave = 17,
    /// PF_AVX_INSTRUCTIONS_AVAILABLE.
    Avx = 39,
    /// PF_AVX2_INSTRUCTIONS_AVAILABLE.
    Avx2 = 40,
    /// PF_AVX512F_INSTRUCTIONS_AVAILABLE (not DQ or BW).
    Avx512F = 41,
}

/// RtlGetVersion result fields; not a classification of XState support.
pub struct VersionNumbers {
    /// NT major release.
    pub major: u32,
    /// NT minor release.
    pub minor: u32,
    /// NT build.
    pub build: u32,
}

/// A failed lookup uses Win32 LastError; RtlGetVersion itself returns NTSTATUS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VersionFailure {
    /// Fixed module or symbol was unavailable.
    Win32(u32),
    /// RtlGetVersion returned this nonzero NTSTATUS.
    NtStatus(i32),
}

struct RestoreError(u32);

impl Drop for RestoreError {
    fn drop(&mut self) {
        LastError::set(self.0);
    }
}

/// Fixed, read-only Win32 observations. No symbol or handle is returned.
pub struct Windows {
    kernel: Handle,
}

impl Windows {
    /// Read only the observations needed by the caller, preserving the
    /// entering thread's LastError on every exit, including unwinding.
    pub fn inspect<R>(read: impl FnOnce(&Self) -> R) -> Result<R, u32> {
        let _previous = RestoreError(LastError::get());
        let kernel = Self::module(&KERNEL32)?;
        Ok(read(&Self { kernel }))
    }

    /// Return IsWow64Process2's process and native machine words.
    pub fn machines(&self) -> Result<(u16, u16), u32> {
        let wow = Self::symbol(self.kernel, b"IsWow64Process2\0")?;
        let mut process = 0;
        let mut machine = 0;
        // SAFETY: The fixed export has this documented signature, taking a
        // valid pseudo-handle and two writable WORDs.
        let ok = unsafe {
            transmute::<Symbol, Wow64>(wow)(GetCurrentProcess(), &mut process, &mut machine)
        };
        if ok == 0 {
            Err(LastError::get())
        } else {
            Ok((process, machine))
        }
    }

    /// Read exactly one SDK-defined processor feature. FALSE means absent.
    pub fn feature(&self, feature: ProcessorFeature) -> bool {
        // SAFETY: Stable Win32 API; the enum restricts the set of feature numbers.
        unsafe { IsProcessorFeaturePresent(feature as u32) != 0 }
    }

    /// The process query's raw enabled XState mask, not a thread guarantee.
    pub fn enabled_xstate(&self) -> Result<u64, u32> {
        let xstate = Self::symbol(self.kernel, b"GetEnabledXStateFeatures\0")?;
        // SAFETY: Fixed export with documented no-argument DWORD64 signature.
        Ok(unsafe { transmute::<Symbol, Xstate>(xstate)() })
    }

    /// Whether either optional-XState export is present. Only a named
    /// export's ERROR_PROC_NOT_FOUND counts as evidence of absence.
    pub fn optional_xstate_exports(&self) -> Result<bool, u32> {
        for name in [
            b"GetThreadEnabledXStateFeatures\0".as_slice(),
            b"EnableProcessOptionalXStateFeatures\0".as_slice(),
        ] {
            match Self::symbol(self.kernel, name) {
                Ok(_) => return Ok(true),
                Err(ERROR_PROC_NOT_FOUND) => {}
                Err(code) => return Err(code),
            }
        }
        Ok(false)
    }

    /// OS version facts from the already mapped ntdll; no library is loaded.
    pub fn version(&self) -> Result<VersionNumbers, VersionFailure> {
        let ntdll = Self::module(&NTDLL).map_err(VersionFailure::Win32)?;
        let version = Self::symbol(ntdll, b"RtlGetVersion\0").map_err(VersionFailure::Win32)?;
        let mut info = Version {
            size: size_of::<Version>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            service_pack: [0; 128],
        };
        // SAFETY: Fixed RTL_OSVERSIONINFOW storage and NTSTATUS signature.
        let status = unsafe { transmute::<Symbol, OsVersion>(version)(&mut info) };
        if status == 0 {
            Ok(VersionNumbers {
                major: info.major,
                minor: info.minor,
                build: info.build,
            })
        } else {
            Err(VersionFailure::NtStatus(status))
        }
    }

    fn module(name: &[u16]) -> Result<Handle, u32> {
        // SAFETY: Both call sites pass process-stable NUL-terminated module names.
        let handle = unsafe { GetModuleHandleW(name.as_ptr()) };
        if handle.is_null() {
            Err(LastError::get())
        } else {
            Ok(handle)
        }
    }

    fn symbol(module: Handle, name: &[u8]) -> Result<Symbol, u32> {
        // SAFETY: Only reviewed NUL-terminated export names and permanently
        // mapped system modules reach this private helper.
        unsafe { GetProcAddress(module, name.as_ptr()) }.ok_or_else(LastError::get)
    }
}
