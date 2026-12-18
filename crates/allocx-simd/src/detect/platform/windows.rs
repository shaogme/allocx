use core::{
    ffi::c_void,
    mem::{size_of, transmute},
};

use crate::engine::Profile;

const AMD64: u16 = 0x8664;
const PF_XSAVE: u32 = 17;
const PF_AVX: u32 = 39;
const PF_AVX2: u32 = 40;
const PF_AVX512F: u32 = 41;
const YMM: u64 = 0x06;
const ZMM: u64 = 0xe6;

type Handle = *mut c_void;
type Symbol = unsafe extern "system" fn() -> isize;
type Wow64 = unsafe extern "system" fn(Handle, *mut u16, *mut u16) -> i32;
type Xstate = unsafe extern "system" fn() -> u64;
type OsVersion = unsafe extern "system" fn(*mut Version) -> i32;

#[repr(C)]
struct Version {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service_pack: [u16; 128],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn GetLastError() -> u32;
    fn SetLastError(error: u32);
    fn IsProcessorFeaturePresent(feature: u32) -> i32;
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn GetProcAddress(module: Handle, name: *const u8) -> Option<Symbol>;
}

const KERNEL32: [u16; 13] = [107, 101, 114, 110, 101, 108, 51, 50, 46, 100, 108, 108, 0];
const NTDLL: [u16; 10] = [110, 116, 100, 108, 108, 46, 100, 108, 108, 0];

pub(crate) struct Windows;

struct LastError(u32);

impl Drop for LastError {
    fn drop(&mut self) {
        // SAFETY: Restores this thread's value without changing the process.
        unsafe { SetLastError(self.0) };
    }
}

impl Windows {
    pub(crate) fn profile() -> Option<Profile> {
        // SAFETY: Process-stable kernel modules are already mapped in the
        // supported desktop ABI. This does not request a new module load.
        let _last_error = LastError(unsafe { GetLastError() });
        let kernel = unsafe { GetModuleHandleW(KERNEL32.as_ptr()) };
        if !Self::native(kernel)
            || !Self::feature(PF_XSAVE)
            || !Self::feature(PF_AVX)
            || !Self::feature(PF_AVX2)
        {
            return None;
        }
        let xstate = Self::symbol(kernel, b"GetEnabledXStateFeatures\0")?;
        // SAFETY: This is the documented no-argument Win32 DWORD64 function.
        let state = unsafe { transmute::<Symbol, Xstate>(xstate)() };
        let all_threads_zmm =
            state & ZMM == ZMM && Self::feature(PF_AVX512F) && Self::before_optional_xstate(kernel);
        Self::level(state, all_threads_zmm)
    }

    fn level(state: u64, all_threads_zmm: bool) -> Option<Profile> {
        if state & YMM != YMM {
            None
        } else if state & ZMM == ZMM && all_threads_zmm {
            Some(Profile::WindowsF)
        } else {
            Some(Profile::WindowsAvx2)
        }
    }

    fn native(kernel: Handle) -> bool {
        let Some(wow) = Self::symbol(kernel, b"IsWow64Process2\0") else {
            return false;
        };
        let mut process = 0;
        let mut machine = 0;
        // SAFETY: Documented signature, valid pseudo-handle and two writable WORDs.
        let ok = unsafe {
            transmute::<Symbol, Wow64>(wow)(GetCurrentProcess(), &mut process, &mut machine)
        };
        Self::native_result(ok, process, machine)
    }

    fn native_result(ok: i32, process: u16, machine: u16) -> bool {
        ok != 0 && process == 0 && machine == AMD64
    }

    fn feature(feature: u32) -> bool {
        // SAFETY: Stable Win32 API, feature numbers defined by the SDK.
        unsafe { IsProcessorFeaturePresent(feature) != 0 }
    }

    fn symbol(module: Handle, name: &[u8]) -> Option<Symbol> {
        if module.is_null() || name.last() != Some(&0) {
            return None;
        }
        // SAFETY: Only process-stable system module handles and
        // NUL-terminated Win32 export names reach this helper.
        unsafe { GetProcAddress(module, name.as_ptr()) }
    }

    fn before_optional_xstate(kernel: Handle) -> bool {
        if Self::symbol(kernel, b"GetThreadEnabledXStateFeatures\0").is_some()
            || Self::symbol(kernel, b"EnableProcessOptionalXStateFeatures\0").is_some()
        {
            return false;
        }
        // SAFETY: ntdll is already mapped by the native desktop loader.
        let ntdll = unsafe { GetModuleHandleW(NTDLL.as_ptr()) };
        let Some(version) = Self::symbol(ntdll, b"RtlGetVersion\0") else {
            return false;
        };
        let mut info = Version {
            size: size_of::<Version>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            service_pack: [0; 128],
        };
        // SAFETY: Documented RTL_OSVERSIONINFOW storage and NTSTATUS signature.
        let status = unsafe { transmute::<Symbol, OsVersion>(version)(&mut info) };
        // Before optional XState, the OS mask applies to every thread. Use
        // only the documented PF-capable Windows 10 release range here.
        status == 0 && info.major == 10 && info.minor == 0 && (19041..=19045).contains(&info.build)
    }
}

#[test]
fn native_and_state_are_independent_gates() {
    assert!(Windows::native_result(1, 0, AMD64));
    assert!(!Windows::native_result(0, 0, AMD64));
    assert!(!Windows::native_result(1, AMD64, 0xaa64));
    assert!(!Windows::native_result(1, 0, 0xaa64));
    assert_eq!(Windows::level(ZMM, false), Some(Profile::WindowsAvx2));
    assert_eq!(Windows::level(ZMM, true), Some(Profile::WindowsF));
    for bit in [1, 2] {
        assert_eq!(Windows::level(ZMM ^ (1 << bit), true), None);
    }
    for bit in [5, 6, 7] {
        assert_eq!(
            Windows::level(ZMM ^ (1 << bit), true),
            Some(Profile::WindowsAvx2)
        );
    }
}

#[test]
fn a_live_windows_attempt_preserves_last_error_and_never_mints_bw() {
    use crate::{Backend, Engine, InitOutcome, InitSource};

    // SAFETY: Save and restore this isolated test thread's last error.
    let _restore = LastError(unsafe { GetLastError() });
    unsafe { SetLastError(0x4231) };
    let result = Engine::initialize_auto();
    let error = unsafe { GetLastError() };
    assert_eq!(error, 0x4231);
    let engine = result.engine();
    if let InitOutcome::Ready { source, .. } = result {
        assert_eq!(source, InitSource::Windows);
        assert!(engine.bind_find(Backend::Avx2).is_ok());
    }
    if !cfg!(target_feature = "avx512bw") {
        assert!(engine.bind_find(Backend::Avx512Bw).is_err());
    }
}
