use allocx_hasher::{FoldBuild, SeedError, Sip13Build, Sip24Build};
use foldhash::fast::FixedState;
use std::{
    array::from_fn,
    hash::{BuildHasher, Hasher},
};

fn mixed<B: BuildHasher>(b: &B, data: &[u8]) -> u64 {
    let mut h = b.build_hasher();
    h.write_u64(0xd00d);
    h.write_i32(-732);
    h.write(data);
    h.write_usize(413);
    h.write_u128(0xe1ad9aff10ab);
    h.finish()
}

fn stream<B: BuildHasher>(b: &B, data: &[u8], chunk: usize) -> u64 {
    let mut s = b.build_hasher();
    for part in data.chunks(chunk) {
        s.write(part)
    }
    s.finish()
}

#[test]
fn standard_sixty_four_answers_for_each_sip_family() {
    // siphasher 1.0.4/src/tests.rs test_siphash_{1_3,2_4}, decoded little-endian.
    let key = from_fn(|i| i as u8);
    let plain: [u8; 64] = from_fn(|i| i as u8);
    let h13 = Sip13Build::with_key(key);
    let h24 = Sip24Build::with_key(key);
    for line in include_str!("data/sip64-kat.csv").lines() {
        let mut parts = line.split(',');
        let n = parts
            .next()
            .expect("length")
            .parse::<usize>()
            .expect("number");
        let mut want = parts.map(|a| u64::from_str_radix(a, 16).expect("hex digest"));
        assert_eq!(stream(&h13, &plain[..n], 3), want.next().expect("Sip13"));
        assert_eq!(stream(&h24, &plain[..n], 13), want.next().expect("Sip24"));
    }
}

#[test]
fn public_sip_vectors_match_injected_seeds_and_partitioned_writes() {
    // Each row is from the independent C reference; 1,120 rows were checked in research.
    for row in include_str!("data/sip-reference.csv").lines() {
        let mut it = row.split(',');
        let k = it
            .next()
            .expect("valid fixture")
            .parse::<u8>()
            .expect("valid fixture");
        let len = it
            .next()
            .expect("valid fixture")
            .parse::<usize>()
            .expect("valid fixture");
        if cfg!(miri) && len > 65 {
            continue;
        }
        let key = from_fn(|i| i as u8 ^ k);
        let buf: Vec<u8> = (0..len)
            .map(|i| (i.wrapping_mul(47) ^ (i / 11) ^ k as usize) as u8)
            .collect();
        let h1 = Sip13Build::with_key(key);
        let h2 = Sip24Build::with_key(key);
        let expect = [
            u64::from_str_radix(it.next().expect("valid fixture"), 16).expect("valid fixture"),
            u64::from_str_radix(it.next().expect("valid fixture"), 16).expect("valid fixture"),
        ];
        for width in [1, 7, 13, 65, 8192] {
            assert_eq!([stream(&h1, &buf, width), stream(&h2, &buf, width)], expect);
        }
    }
}

#[test]
fn fill_errors_do_not_create_a_builder() {
    let failed = Sip13Build::try_from_source(|_| Err("broken"));
    assert!(matches!(failed, Err(SeedError::Source("broken"))));
    for n in [0, 1, 15, 17] {
        assert!(
            matches!(Sip24Build::try_from_source(|b|{b.fill(11);Ok::<_,()>(n)}),Err(SeedError::Incomplete{supplied}) if supplied==n)
        );
    }
    let good = Sip24Build::try_from_source(|b| {
        b.fill(7);
        Ok::<_, ()>(b.len())
    })
    .expect("valid fixture");
    assert_eq!(
        mixed(&good, b"seed"),
        mixed(&Sip24Build::with_key([7; 16]), b"seed")
    );
}

#[test]
fn foldhash_matches_the_pinned_reference_for_typed_shapes() {
    for seed in [0, 7, u64::MAX] {
        let b = FoldBuild::with_seed(seed);
        let r = FixedState::with_seed(seed);
        for len in 0..=257 {
            let input = vec![len as u8; len];
            assert_eq!(mixed(&b, &input), mixed(&r, &input));
            assert_eq!(
                b.hash_one((1u16, (input.len(), "hello"))),
                r.hash_one((1u16, (input.len(), "hello")))
            );
        }
    }
}

#[cfg(all(
    feature = "os-seed",
    not(miri),
    any(target_os = "linux", target_os = "windows", target_os = "macos")
))]
#[test]
fn local_os_constructor_can_return_a_builder() {
    assert!(Sip13Build::try_from_os().is_ok());
    assert!(Sip24Build::try_from_os().is_ok());
}
