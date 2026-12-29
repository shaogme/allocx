#![cfg(feature = "ahash")]

#[path = "data/ahash-cases.rs"]
mod cases;

use self::cases::Transcript;
use allocx_bench::HostSystem;
use allocx_hash::{HashMap, HashSet};
use allocx_hasher::AHashPortableBuild;
use allocx_indexmap::IndexMap;
use core::hash::{BuildHasher, Hash, Hasher};

#[cfg(all(
    target_arch = "x86_64",
    any(
        not(target_feature = "aes"),
        miri,
        all(feature = "simd", not(target_feature = "ssse3"))
    )
))]
use ahash::RandomState;

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
use {
    allocx_hasher::AHashAesBuild,
    allocx_simd::{Capabilities, KernelClass, Policy},
};

const PORTABLE: &[u8; 8 * Transcript::answers_per_seed() * Transcript::seeds().len()] =
    include_bytes!("data/ahash-portable.bin");
#[cfg(all(feature = "simd", target_arch = "x86_64"))]
const AES_XMM: &[u8; 8 * Transcript::answers_per_seed() * Transcript::seeds().len()] =
    include_bytes!("data/ahash-aes-xmm.bin");

fn known_answers<B: BuildHasher>(builder: &B, fixture: &[u8], row: usize) {
    let from = 8 * Transcript::answers_per_seed() * row;
    let expected = fixture[from..from + 8 * Transcript::answers_per_seed()]
        .as_chunks::<8>()
        .0;
    let actual = Transcript::answers(builder);
    assert_eq!(actual.len(), expected.len());
    for (i, (got, want)) in actual.into_iter().zip(expected).enumerate() {
        assert_eq!(
            got,
            u64::from_le_bytes(*want),
            "seed row {row}, checkpoint {i}"
        );
    }
}

fn clone_preserves_prefix<B: BuildHasher + Clone>(builder: &B)
where
    B::Hasher: Clone,
{
    let mut h = builder.build_hasher();
    let example = (("left", -678_i32), ([0xf123_u16, 0x4567, 8], "🧪"));
    example.hash(&mut h);
    let prefix = h.finish();
    let duplicate: B = builder.clone();
    assert_eq!(duplicate.hash_one(example), prefix);
    assert_eq!(h.finish(), prefix);
    let mut copy = h.clone();
    copy.write(b"tail");
    h.write(b"tail");
    assert_eq!(copy.finish(), h.finish());
}

fn verify_borrowed_keys<B: BuildHasher + Clone>(builder: B) {
    let mut map = HashMap::<String, usize, _, _>::with_hasher_in(builder.clone(), HostSystem);
    let mut set = HashSet::<String, _, _>::with_hasher_in(builder.clone(), HostSystem);
    let mut index = IndexMap::<String, usize, _, _>::with_hasher_in(builder, HostSystem);
    let keys = ["", "left", "left\0right", "🧪"];
    for (i, key) in keys.into_iter().enumerate() {
        assert!(map.try_insert(key.to_owned(), i).is_ok());
        assert!(set.try_insert(key.to_owned()).is_ok());
        assert!(index.try_insert(key.to_owned(), i).is_ok());
    }
    for (i, key) in keys.into_iter().enumerate() {
        assert_eq!(map.get(key), Some(&i));
        assert!(set.contains(key));
        assert_eq!(index.get(key), Some(&i));
        assert_eq!(index.rank_of(key), Some(i));
    }
    assert!(map.get("not-present").is_none());
    assert!(!set.contains("not-present"));
    assert!(index.get("not-present").is_none());
}

#[cfg(all(
    target_arch = "x86_64",
    any(
        not(target_feature = "aes"),
        miri,
        all(feature = "simd", not(target_feature = "ssse3"))
    )
))]
fn compare_upstream<B: BuildHasher>(builder: &B, seeds: [u64; 4]) {
    let [a, b, c, d] = seeds;
    let upstream = RandomState::with_seeds(a, b, c, d);
    assert_eq!(Transcript::answers(builder), Transcript::answers(&upstream));
    // Contrast identical Hash call streams, not RandomState::hash_one's
    // possible nightly specializations.
    let mut got = builder.build_hasher();
    let mut want = upstream.build_hasher();
    let key = (
        ((23_u64, -9_i32), "café"),
        ([1_usize, 2026, 17], &b"edge\0case"[..]),
    );
    got.write_u32(47);
    want.write_u32(47);
    key.hash(&mut got);
    key.hash(&mut want);
    assert_eq!(got.finish(), want.finish());
    let input: Vec<u8> = (0..1543).map(|i| ((i * 3) ^ (i / 17)) as u8).collect();
    for n in (0..=257).chain([511, 512, 513, 1024, 1536]) {
        if cfg!(miri) && n > 81 {
            continue;
        }
        let off = (7 * n) % 8;
        let mut got = builder.build_hasher();
        let mut want = upstream.build_hasher();
        got.write(&input[off..off + n]);
        want.write(&input[off..off + n]);
        assert_eq!(got.finish(), want.finish(), "length {n}, offset {off}");
    }
}

#[test]
fn portable_matches_the_pinned_reference_and_works_as_a_table_builder() {
    for (row, seeds) in Transcript::seeds().into_iter().enumerate() {
        let b = AHashPortableBuild::with_seeds(seeds);
        known_answers(&b, PORTABLE, row);
        clone_preserves_prefix(&b);
        #[cfg(all(target_arch = "x86_64", any(not(target_feature = "aes"), miri)))]
        compare_upstream(&b, seeds);
    }
    verify_borrowed_keys(AHashPortableBuild::with_seeds(Transcript::seeds()[1]));
}

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
#[test]
fn aes_gates_on_the_exact_class_and_keeps_its_fixed_profile() {
    let caps = Capabilities::initialize_auto();
    let restricted = caps.restrict(Policy::NoAvx512);
    let enabled = caps.supports(KernelClass::AesXmm);
    assert_eq!(restricted.supports(KernelClass::AesXmm), enabled);
    assert!(AHashAesBuild::try_bind(Transcript::seeds()[0], Capabilities::scalar()).is_none());
    if cfg!(all(
        target_feature = "aes",
        target_feature = "sse2",
        not(miri)
    )) {
        assert!(enabled, "compiler-guaranteed AES-XMM was not published");
    }
    for (row, seeds) in Transcript::seeds().into_iter().enumerate() {
        let bound = AHashAesBuild::try_bind(seeds, restricted);
        assert_eq!(bound.is_some(), enabled);
        if let Some(b) = bound {
            known_answers(&b, AES_XMM, row);
            clone_preserves_prefix(&b);
            verify_borrowed_keys(b.clone());
            #[cfg(all(target_feature = "aes", not(target_feature = "ssse3"), not(miri)))]
            compare_upstream(&b, seeds);
        }
    }
}
