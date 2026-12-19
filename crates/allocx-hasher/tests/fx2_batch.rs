#![cfg(target_pointer_width = "64")]

use core::hash::BuildHasher;

use allocx_hasher::{BatchError, Fx2Backend, Fx2Batch, Fx2Build};
use rustc_hash::FxSeededState;

#[cfg(feature = "simd")]
use allocx_simd::{Capabilities, KernelClass, Policy};

const SEEDS: [u64; 3] = [0, u64::MAX, 0x57ac_e901_739f_57c4];
const SENTINEL: u64 = 0x53ec_9013_acca_e029;

fn sweep(builder: &Fx2Build, reference: &FxSeededState, batch: Fx2Batch) {
    let big = if cfg!(miri) { 33 } else { 4099 };
    let input: Vec<_> = (0..big + 8)
        .map(|i| (i as u64).wrapping_mul(0x9182_abb3_dd87_6095) ^ u64::MAX)
        .collect();
    let mut out = vec![SENTINEL; big + 16];
    for len in (0..=20).chain([31, 32, 33, big - 1, big]) {
        for offset in 0..4 {
            out.fill(SENTINEL);
            let keys = &input[offset..offset + len];
            let start = 4 - offset;
            let end = start + len;
            batch
                .hash_u64s(keys, &mut out[start..end])
                .expect("equal lengths");
            for (key, hash) in keys.iter().zip(&out[start..end]) {
                assert_eq!(
                    *hash,
                    builder.hash_one(key),
                    "builder: {len} keys, offset {offset}"
                );
                assert_eq!(
                    *hash,
                    reference.hash_one(key),
                    "upstream: {len} keys, offset {offset}"
                );
            }
            assert!(
                out[..start]
                    .iter()
                    .chain(&out[end..])
                    .all(|v| *v == SENTINEL)
            );
        }
    }

    for (keys, slots) in [(0, 8), (8, 0), (32, 33), (33, 32)] {
        out.fill(SENTINEL);
        assert_eq!(
            batch.hash_u64s(&input[..keys], &mut out[..slots]),
            Err(BatchError {
                input: keys,
                output: slots
            }),
        );
        assert!(out.iter().all(|v| *v == SENTINEL));
    }
}

#[test]
fn independent_u64_batch_matches_its_builder_and_pinned_upstream() {
    for seed in SEEDS {
        let b = Fx2Build::with_seed(seed);
        let r = FxSeededState::with_seed(seed as usize);
        let portable = Fx2Batch::new(&b);
        assert_eq!(portable.backend_for(4099), Fx2Backend::Scalar);
        sweep(&b, &r, portable);
        #[cfg(feature = "simd")]
        {
            let caps = Capabilities::initialize_auto();
            for op in [Fx2Backend::Avx2, Fx2Backend::Avx512FAndDq] {
                if let Some(batch) = Fx2Batch::bind_backend(&b, caps, op, 16) {
                    sweep(&b, &r, batch);
                }
            }
        }
    }
}

#[cfg(feature = "simd")]
fn check_binding(
    builder: &Fx2Build,
    caps: Capabilities,
    class: KernelClass,
    backend: Fx2Backend,
    width: usize,
) {
    let restricted = caps.restrict(Policy::ScalarOnly);
    assert!(Fx2Batch::bind_backend(builder, restricted, backend, 0).is_none());
    let min = Fx2Batch::bind_backend(builder, caps, backend, 0);
    assert_eq!(
        min.is_some(),
        cfg!(target_arch = "x86_64") && caps.supports(class)
    );
    if let Some(min) = min {
        assert_eq!(min.backend_for(width - 1), Fx2Backend::Scalar);
        assert_eq!(min.backend_for(width), backend);
        let longer =
            Fx2Batch::bind_backend(builder, caps, backend, 35).expect("same qualification");
        assert_eq!(longer.backend_for(34), Fx2Backend::Scalar);
        assert_eq!(longer.backend_for(35), backend);
    }
}

#[test]
#[cfg(feature = "simd")]
fn safe_binding_requires_exact_class_and_effective_threshold() {
    let b = Fx2Build::with_seed(SEEDS[2]);
    let caps = Capabilities::initialize_auto();
    check_binding(&b, caps, KernelClass::Avx2, Fx2Backend::Avx2, 4);
    check_binding(
        &b,
        caps,
        KernelClass::Avx512FAndDq,
        Fx2Backend::Avx512FAndDq,
        8,
    );
    assert!(
        Fx2Batch::bind_backend(
            &b,
            caps.restrict(Policy::NoAvx512),
            Fx2Backend::Avx512FAndDq,
            0
        )
        .is_none()
    );
}

#[test]
#[cfg(all(
    feature = "simd",
    target_arch = "x86_64",
    target_feature = "avx512f",
    target_feature = "avx2",
    not(miri)
))]
fn a_build_with_foundation_does_not_imply_dq_or_bw() {
    let caps = Capabilities::for_build();
    assert!(caps.supports(KernelClass::Avx512F));
    assert_eq!(
        caps.supports(KernelClass::Avx512FAndBw),
        cfg!(target_feature = "avx512bw")
    );
    let b = Fx2Build::with_seed(SEEDS[2]);
    let dq = Fx2Batch::bind_backend(&b, caps, Fx2Backend::Avx512FAndDq, 0);
    assert_eq!(dq.is_some(), cfg!(target_feature = "avx512dq"));
    if let Some(dq) = dq {
        sweep(&b, &FxSeededState::with_seed(SEEDS[2] as usize), dq);
    }
}
