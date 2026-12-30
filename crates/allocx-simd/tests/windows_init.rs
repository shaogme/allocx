#![cfg(all(
    feature = "runtime-dispatch",
    not(miri),
    target_os = "windows",
    target_vendor = "pc",
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "32",
    any(target_env = "msvc", target_env = "gnu")
))]

use allocx_simd::{Backend, Engine, InitOutcome, InitSource};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLastError() -> u32;
    fn SetLastError(error: u32);
}

struct Restore(u32);

impl Drop for Restore {
    fn drop(&mut self) {
        // SAFETY: Restore this isolated test thread's prior error.
        unsafe { SetLastError(self.0) };
    }
}

#[test]
fn a_live_windows_attempt_preserves_last_error_and_never_mints_bw() {
    // SAFETY: The test runs on its own thread in a fresh test binary.
    let _restore = Restore(unsafe { GetLastError() });
    unsafe { SetLastError(0xef01_4231) };
    let result = Engine::initialize_auto();
    let error = unsafe { GetLastError() };
    assert_eq!(error, 0xef01_4231);
    let engine = result.engine();
    if let InitOutcome::Ready { source, .. } = result {
        assert_eq!(source, InitSource::Windows);
        assert!(engine.bind_find(Backend::Avx2).is_ok());
    }
    if !cfg!(target_feature = "avx512bw") {
        assert!(engine.bind_find(Backend::Avx512Bw).is_err());
    }
}
