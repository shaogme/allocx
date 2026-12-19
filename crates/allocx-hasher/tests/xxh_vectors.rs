use allocx_hasher::{Xxh3Backend, Xxh3Bytes};

#[cfg(feature = "simd")]
use allocx_simd::Capabilities;

const ANSWERS: &[u8; 8322 * 8] = include_bytes!("xxh_fixtures/v083.bin");
const SECOND_SEED: u64 = 0x9e37_79b1_85eb_ca8d;

fn published_input() -> Vec<u8> {
    let mut state: u64 = 2_654_435_761;
    (0..4160)
        .map(|_| {
            let value = (state >> 56) as u8;
            state = state.wrapping_mul(11_400_714_785_074_694_797);
            value
        })
        .collect()
}

fn check_vectors(seed: u64, half: usize, route: Xxh3Backend, h: Xxh3Bytes) {
    let bytes = published_input();
    for n in 0..=bytes.len() {
        // Retain every algorithm boundary in Miri without 8,322 overlapping
        // multi-kilobyte interpreter runs. Native tests always check them all.
        if cfg!(miri)
            && ![
                0, 1, 3, 4, 8, 9, 16, 17, 64, 128, 129, 240, 241, 1024, 1025, 4160,
            ]
            .contains(&n)
        {
            continue;
        }
        let p = (2 * n + half) * 8;
        let expected = u64::from_le_bytes(ANSWERS[p..p + 8].try_into().expect("one known answer"));
        assert_eq!(
            h.hash_bytes(&bytes[..n]),
            expected,
            "{route:?} n={n} seed={seed:x}"
        );
    }
}

#[test]
fn matches_upstream_v083_one_shot_seeded_vectors() {
    for (half, seed) in [0, SECOND_SEED].into_iter().enumerate() {
        check_vectors(seed, half, Xxh3Backend::Portable, Xxh3Bytes::new(seed));
        #[cfg(feature = "simd")]
        for route in [Xxh3Backend::Sse2, Xxh3Backend::Avx2, Xxh3Backend::Avx512F] {
            if let Some(h) = Xxh3Bytes::bind_backend(seed, Capabilities::initialize_auto(), route) {
                assert_eq!(h.backend_for(240), Xxh3Backend::Portable);
                assert_eq!(h.backend_for(241), route);
                check_vectors(seed, half, route, h);
            }
        }
    }
}

#[cfg(feature = "simd")]
#[test]
fn routing_obeys_thresholds_and_never_adds_a_capability() {
    let caps = Capabilities::initialize_auto();
    let seed = 0x1234_5678_9abc_def0;
    assert_eq!(
        Xxh3Bytes::bind_tuned(seed, Capabilities::scalar(), Some(0), Some(0))
            .backend_for(usize::MAX),
        Xxh3Backend::Portable
    );
    assert!(Xxh3Bytes::bind_backend(seed, Capabilities::scalar(), Xxh3Backend::Avx512F).is_none());
    let available = |route| Xxh3Bytes::bind_backend(seed, caps, route).is_some();
    let narrow = if available(Xxh3Backend::Sse2) {
        Xxh3Backend::Sse2
    } else {
        Xxh3Backend::Portable
    };
    assert_eq!(Xxh3Bytes::bind(seed, caps).backend_for(usize::MAX), narrow);
    let tuned = Xxh3Bytes::bind_tuned(seed, caps, Some(2048), Some(16384));
    let medium = if available(Xxh3Backend::Avx2) {
        Xxh3Backend::Avx2
    } else {
        narrow
    };
    let wide = if available(Xxh3Backend::Avx512F) {
        Xxh3Backend::Avx512F
    } else {
        medium
    };
    for (n, expected) in [
        (240, Xxh3Backend::Portable),
        (241, narrow),
        (2047, narrow),
        (2048, medium),
        (16383, medium),
        (16384, wide),
    ] {
        assert_eq!(tuned.backend_for(n), expected);
    }
}

#[cfg(not(miri))]
#[test]
fn seeded_unaligned_and_multiblock_answers() {
    // xorshift64, same byte stream as the standalone v0.8.3 C-oracle generator.
    let mut state: u64 = 0x960a_bc21_84bd_2735;
    let buf: Vec<u8> = (0..(2_097_152 + 64))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    let cases: [(usize, usize, u64, u64); 18] = include!("xxh_fixtures/long_answers.inc");
    for (n, off, seed, expected) in cases {
        let data = &buf[off..off + n];
        assert_eq!(Xxh3Bytes::new(seed).hash_bytes(data), expected);
        #[cfg(feature = "simd")]
        for route in [Xxh3Backend::Sse2, Xxh3Backend::Avx2, Xxh3Backend::Avx512F] {
            if let Some(h) = Xxh3Bytes::bind_backend(seed, Capabilities::initialize_auto(), route) {
                assert_eq!(
                    h.hash_bytes(data),
                    expected,
                    "{route:?}, off={off}, n={n}, seed={seed:x}"
                );
            }
        }
    }
}
