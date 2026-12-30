#![cfg(all(
    feature = "runtime-dispatch",
    target_os = "linux",
    target_vendor = "unknown",
    target_arch = "x86_64",
    target_has_atomic = "32",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(target_env = "gnu", target_env = "musl"),
    not(miri)
))]

use std::{
    env,
    ffi::c_ulong,
    io::{Error, Result},
    os::unix::process::CommandExt,
    process::Command,
};

use allocx_simd::{
    BuildOnlyReason, Capabilities, Engine, HostProbe, InitError, InitOutcome, InitStatus,
};

#[cfg(all(
    target_env = "gnu",
    not(target_feature = "crt-static"),
    allocx_glibc_2_33
))]
use allocx_simd::{Backend, InitSource, KernelClass};

const CHILD: &str = "ALLOCX_SIMD_PLATFORM_CHILD";

#[repr(C)]
struct Instruction {
    code: u16,
    jt: u8,
    jf: u8,
    word: u32,
}

#[repr(C)]
struct Program {
    count: u16,
    code: *const Instruction,
}

unsafe extern "C" {
    fn prctl(option: i32, ...) -> i32;
}

#[cfg(target_env = "musl")]
unsafe extern "C" {
    fn __errno_location() -> *mut i32;
}

fn filter_get_cpuid(action: u32) -> Result<()> {
    const ALLOW: u32 = 0x7fff0000;
    let instructions = [
        Instruction {
            code: 0x20,
            jt: 0,
            jf: 0,
            word: 0,
        },
        Instruction {
            code: 0x15,
            jt: 0,
            jf: 3,
            word: 158,
        },
        Instruction {
            code: 0x20,
            jt: 0,
            jf: 0,
            word: 16,
        },
        Instruction {
            code: 0x15,
            jt: 0,
            jf: 1,
            word: 0x1011,
        },
        Instruction {
            code: 0x06,
            jt: 0,
            jf: 0,
            word: action,
        },
        Instruction {
            code: 0x06,
            jt: 0,
            jf: 0,
            word: ALLOW,
        },
    ];
    let prog = Program {
        count: instructions.len() as u16,
        code: instructions.as_ptr(),
    };
    // SAFETY: Only the sacrificial subprocess is restricted. The kernel
    // consumes the live filter synchronously; ARCH_SET_FS for CRT/TLS
    // and all other operations remain allowed across exec.
    unsafe {
        if prctl(38, 1 as c_ulong, 0 as c_ulong, 0 as c_ulong, 0 as c_ulong) != 0
            || prctl(
                22,
                2 as c_ulong,
                &raw const prog,
                0 as c_ulong,
                0 as c_ulong,
            ) != 0
        {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

#[test]
fn safe_linux_cache_never_queries_cpuid_permission_and_is_final() {
    if env::var_os(CHILD).is_some() {
        assert_eq!(Engine::initialization_status(), InitStatus::Cold);
        assert_eq!(Capabilities::current(), Capabilities::for_build());
        assert_eq!(Engine::initialization_status(), InitStatus::Cold);
        let InitOutcome::BuildOnly { engine, reason } = Engine::initialize_auto() else {
            panic!("a generic Linux target cannot issue a process-wide grant");
        };
        assert_eq!(reason, BuildOnlyReason::NoProcessGuarantee);
        assert_eq!(Capabilities::initialize_auto(), Capabilities::for_build());
        assert_eq!(engine.find_byte(&[7, 1], 1), Some(1));
        assert!(matches!(
            // SAFETY: No probe can start after the observed terminal state.
            unsafe { Engine::initialize_on_qualified_host(HostProbe::LocalCpuid) },
            Err(InitError::AlreadySealed(InitStatus::BuildOnly(
                BuildOnlyReason::NoProcessGuarantee
            )))
        ));
        return;
    }
    for (mode, action) in [("kill", 0x80000000), ("errno", 0x00050001)] {
        let mut cmd = Command::new(env::current_exe().expect("test executable"));
        cmd.env(CHILD, mode).args([
            "--exact",
            "safe_linux_cache_never_queries_cpuid_permission_and_is_final",
        ]);
        // SAFETY: Only stack data and async-signal-safe system calls before exec;
        // no formatting, stack unwinding, mutation of parent state or allocation.
        unsafe { cmd.pre_exec(move || filter_get_cpuid(action)) };
        let output = cmd.output().expect("spawn seccomp child");
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[test]
#[cfg(target_env = "musl")]
fn rejected_musl_guard_preserves_errno_and_seals_the_result() {
    filter_get_cpuid(0x00050001).expect("install ERRNO filter");
    // SAFETY: Scope is one test thread; the installed filter returns EPERM
    // for ARCH_GET_CPUID. CPUID is unreachable if the guard works.
    unsafe {
        let errno = __errno_location();
        *errno = 173;
        let result = Engine::initialize_on_qualified_host(HostProbe::LocalCpuid);
        assert!(matches!(
            result,
            Err(InitError::BuildOnly(BuildOnlyReason::HostProbeRejected))
        ));
        assert_eq!(*errno, 173);
    }
    assert_eq!(
        Engine::initialization_status(),
        InitStatus::BuildOnly(BuildOnlyReason::HostProbeRejected)
    );
}

#[test]
#[cfg(all(
    target_env = "gnu",
    not(target_feature = "crt-static"),
    allocx_glibc_2_33
))]
fn glibc_active_snapshot_is_respected_in_a_fresh_process() {
    const TUNABLE: &str = "ALLOCX_SIMD_TEST_TUNABLE";
    if let Ok(mode) = env::var(TUNABLE) {
        // SAFETY: This fixture runs on a stable host/VM explicitly selected
        // by the test harness and uses its initialized glibc dynamically.
        let engine = unsafe { Engine::initialize_on_qualified_host(HostProbe::GlibcSnapshot) }
            .expect("glibc active snapshot");
        assert_eq!(
            Engine::initialization_status(),
            InitStatus::Ready(InitSource::GlibcSnapshot)
        );
        let avx2 = engine.bind_find(Backend::Avx2).is_ok();
        let foundation = engine.bind_find_u32(Backend::Avx512F).is_ok();
        let bw = engine.bind_find(Backend::Avx512Bw).is_ok();
        let caps = Capabilities::current();
        let floor = Capabilities::for_build();
        let granted_above_floor = |isa| caps.supports(isa) && !floor.supports(isa);
        assert!(!bw || foundation);
        assert!(!foundation || avx2);
        match mode.as_str() {
            "AVX2" => assert!(!avx2 && !foundation && !bw),
            "AVX512F" => assert!(!foundation && !bw),
            "AVX512BW" => assert!(!bw && !granted_above_floor(KernelClass::Avx512FAndBw)),
            "AVX512DQ" => assert!(!granted_above_floor(KernelClass::Avx512FAndDq)),
            "none" => {
                if let Ok(kernel) = engine.bind_find(Backend::Avx512Bw) {
                    let mut bytes = [0; 129];
                    bytes[117] = 7;
                    assert_eq!(kernel.run(&bytes, 7), Some(117));
                }
            }
            _ => panic!("unknown tunable"),
        }
        return;
    }
    for mode in ["none", "AVX2", "AVX512F", "AVX512BW", "AVX512DQ"] {
        let mut cmd = Command::new(env::current_exe().expect("test executable"));
        cmd.env(TUNABLE, mode).args([
            "--exact",
            "glibc_active_snapshot_is_respected_in_a_fresh_process",
        ]);
        if mode == "none" {
            cmd.env_remove("GLIBC_TUNABLES");
        } else {
            cmd.env("GLIBC_TUNABLES", format!("glibc.cpu.hwcaps=-{mode}"));
        }
        let out = cmd.output().expect("spawn glibc child");
        assert!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
