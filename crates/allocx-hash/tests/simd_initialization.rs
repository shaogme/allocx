#![cfg(all(
    feature = "simd",
    target_os = "linux",
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(target_env = "gnu", target_env = "musl"),
    not(miri)
))]

use std::{
    env,
    hash::{BuildHasherDefault, DefaultHasher},
    process::Command,
};

use allocx_hash::{HashMap, HashSet, Swiss};
use allocx_simd::{BuildOnlyReason, Engine, HostProbe, InitError, InitStatus};
use allocx_testkit::{ModelAllocator, ModelConfig};

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained;

type Build = BuildHasherDefault<DefaultHasher>;

const CHILD: &str = "ALLOCX_HASH_SIMD_INIT_CHILD";
const SEALED: InitStatus = InitStatus::BuildOnly(BuildOnlyReason::NoProcessGuarantee);

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 1 << 20,
        max_alignment: 4096,
        max_metadata_records: 12,
    })
    .expect("test domain")
}

fn child(mode: &str) {
    let alloc = domain();
    assert_eq!(Engine::initialization_status(), InitStatus::Cold);
    let _reader = Engine::current();
    assert_eq!(Engine::initialization_status(), InitStatus::Cold);
    #[cfg(feature = "tpht-chained")]
    {
        let mut chain =
            HashMap::<u64, u64, _, _, TphtChained>::with_hasher_in(Build::default(), &alloc);
        assert!(chain.try_insert(1, 2).is_ok());
        assert_eq!(chain.get(&1), Some(&2));
        assert_eq!(Engine::initialization_status(), InitStatus::Cold);
    }
    // Rejected capacity is not the first successful construction.
    let rejected = HashMap::<u64, u64, _, _, Swiss>::try_with_capacity_and_hasher_in(
        usize::MAX,
        Build::default(),
        &alloc,
    );
    assert!(rejected.is_err());
    assert_eq!(Engine::initialization_status(), InitStatus::Cold);
    if mode == "set" {
        let mut first = HashSet::<u32, _, _, Swiss>::with_hasher_in(Build::default(), &alloc);
        assert_eq!(Engine::initialization_status(), SEALED);
        assert!(first.try_insert(7).is_ok());
        assert!(first.contains(&7));
    } else {
        let mut first = HashMap::<u64, u64, _, _, Swiss>::try_with_capacity_and_hasher_in(
            17,
            Build::default(),
            &alloc,
        )
        .ok()
        .expect("capacity");
        assert_eq!(Engine::initialization_status(), SEALED);
        assert!(first.try_insert(3, 4).is_ok());
        assert_eq!(first.get(&3), Some(&4));
    }
    let _other = HashMap::<u32, u16, _, _, Swiss>::with_hasher_in(Build::default(), &alloc);
    assert_eq!(Engine::initialization_status(), SEALED);
    assert!(matches!(
        // SAFETY: The fallback was already sealed; this cannot issue CPUID.
        unsafe { Engine::initialize_on_qualified_host(HostProbe::LocalCpuid) },
        Err(InitError::AlreadySealed(SEALED))
    ));
}

#[test]
fn first_successful_swiss_map_or_set_uses_one_non_generic_cache() {
    if let Ok(mode) = env::var(CHILD) {
        child(&mode);
        return;
    }
    for mode in ["map", "set"] {
        let output = Command::new(env::current_exe().expect("test executable"))
            .env(CHILD, mode)
            .args([
                "--exact",
                "first_successful_swiss_map_or_set_uses_one_non_generic_cache",
            ])
            .output()
            .expect("spawn new process");
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
