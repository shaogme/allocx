// Supplemental G2: same tree, different lookup implementations. No production
// module depends on this binary, and there is no type or alignment guessing.
use allocx_btree::{BTreeMap, BTreeSet};
use allocx_core::{AllocError, AllocRequest, Allocate, Release};
use std::{
    alloc::{GlobalAlloc, System},
    arch::{
        is_x86_feature_detected,
        x86_64::{
            _mm256_castsi256_pd, _mm256_castsi256_ps, _mm256_cmpgt_epi32, _mm256_cmpgt_epi64,
            _mm256_loadu_si256, _mm256_movemask_pd, _mm256_movemask_ps, _mm256_set1_epi32,
            _mm256_set1_epi64x, _mm256_xor_si256,
        },
    },
    cell::Cell,
    cmp::Ordering,
    env,
    fmt::Debug,
    hint::black_box,
    ptr::NonNull,
    time::Instant,
};

type Position = Result<usize, usize>;

type Search<K> = fn(&[K], &K) -> Position;

struct Heap;

// SAFETY: Every successful request has its complete layout allocated by System.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: Core requests are nonzero.
        NonNull::new(unsafe { System.alloc(*r.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: Heap is stateless and always uses System.
unsafe impl Release for Heap {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        // SAFETY: The caller returns this live allocation with its original request.
        unsafe { System.dealloc(p.as_ptr(), *r.layout()) }
    }
}

fn linear<K: Ord>(keys: &[K], query: &K) -> Position {
    for (i, key) in keys.iter().enumerate() {
        match key.cmp(query) {
            Ordering::Equal => return Ok(i),
            Ordering::Greater => return Err(i),
            Ordering::Less => {}
        }
    }
    Err(keys.len())
}

fn hybrid<K: Ord, const LIMIT: usize>(keys: &[K], query: &K) -> Position {
    if keys.len() <= LIMIT {
        linear(keys, query)
    } else {
        keys.binary_search(query)
    }
}

macro_rules! lanes {
    ($name:ident,$single:ty,$signed:ty,$n:expr,$splat:ident,$cmp:ident,$cast:ident,$mask:ident) => {
        #[target_feature(enable = "avx2")]
        unsafe fn $name(keys: &[$single], query: &$single) -> Position {
            let sign = $splat(<$signed>::MIN);
            let q = $splat((*query as $signed) ^ <$signed>::MIN);
            let mut groups = keys.chunks_exact($n);
            for (g, chunk) in groups.by_ref().enumerate() {
                // SAFETY: Each chunk is exactly 32 initialized bytes and
                // loadu imposes no stronger alignment requirement.
                let word = unsafe { _mm256_loadu_si256(chunk.as_ptr().cast()) };
                let less = $mask($cast($cmp(q, _mm256_xor_si256(word, sign)))) as u32;
                let ge = (!less) & ((1 << $n) - 1);
                if ge != 0 {
                    let i = g * $n + ge.trailing_zeros() as usize;
                    return if keys[i] == *query { Ok(i) } else { Err(i) };
                }
            }
            let tail = groups.remainder();
            let base = keys.len() - tail.len();
            linear(tail, query).map(|i| i + base).map_err(|i| i + base)
        }
    };
}

lanes!(
    lower32,
    u32,
    i32,
    8,
    _mm256_set1_epi32,
    _mm256_cmpgt_epi32,
    _mm256_castsi256_ps,
    _mm256_movemask_ps
);
lanes!(
    lower64,
    u64,
    i64,
    4,
    _mm256_set1_epi64x,
    _mm256_cmpgt_epi64,
    _mm256_castsi256_pd,
    _mm256_movemask_pd
);

fn boundary<K: Ord + Copy>(make: impl Fn(usize) -> K, simd: Search<K>, max: K) {
    let pool: Vec<_> = (0..255).map(|i| make(i * 2)).collect();
    for n in 0..=255 {
        let keys = &pool[..n];
        for q in (0..=510).map(&make).chain([max]) {
            let expected = keys.binary_search(&q);
            assert_eq!(simd(keys, &q), expected);
            assert_eq!(linear(keys, &q), expected);
        }
    }
}

fn shuffle(keys: &mut [usize], mut seed: u64) {
    for i in (1..keys.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        keys.swap(i, (seed % (i as u64 + 1)) as usize);
    }
}

fn bench<K: Ord + Copy, V: Copy + Eq + Debug>(
    args: &[String],
    make: impl Fn(usize) -> K,
    value: impl Fn(usize) -> V,
    simd: Option<Search<K>>,
) {
    let n = args[2].parse::<usize>().unwrap();
    let seed = args[3].parse::<u64>().unwrap();
    let shift = args[4].parse::<usize>().unwrap();
    let make_keys = |first| {
        let mut seq: Vec<_> = (0..n).collect();
        shuffle(&mut seq, first);
        seq
    };
    let input = make_keys(seed);
    let mut tree = BTreeMap::new_in(Heap);
    let mut set = BTreeSet::new_in(Heap);
    for &i in &input {
        assert!(tree.try_insert(make(2 * i + 2), value(i)).is_ok());
        assert!(set.try_insert(make(2 * i + 2)).is_ok());
    }
    let mut queries = make_keys(seed ^ 0x1cc6_8241_2a2e_4597);
    let mut methods: Vec<(&str, Search<K>)> = vec![
        ("binary", hybrid::<K, 0>),
        ("linear", linear::<K>),
        ("L4", hybrid::<K, 4>),
        ("L8", hybrid::<K, 8>),
        ("L12", hybrid::<K, 12>),
        ("L16", hybrid::<K, 16>),
    ];
    if let Some(f) = simd {
        methods.push(("avx2", f));
    }
    let mut depth = [0usize; 2];
    for q in 0..=2 * n + 2 {
        let key = make(q);
        let want = (q % 2 == 0 && q > 0 && q <= 2 * n).then(|| value(q / 2 - 1));
        assert_eq!(tree.get(&key).copied(), want);
        assert_eq!(set.contains(&key), want.is_some());
        let mut reference = None;
        for (_, search) in &methods {
            let visits = Cell::new(0usize);
            let actual = tree.lab_get(&key, |keys, query| {
                visits.set(visits.get() + 1);
                search(keys, query)
            });
            assert_eq!(actual.copied(), want);
            assert_eq!(*reference.get_or_insert(visits.get()), visits.get());
        }
        if (1..=2 * n).contains(&q) {
            depth[q % 2] += reference.unwrap() - 1;
        }
    }
    println!("shape,depth,{},{}", depth[0], depth[1]);
    for pattern in ["hit", "gap", "low", "high", "rotate", "left", "right"] {
        let keys: Vec<_> = queries
            .iter()
            .enumerate()
            .map(|(j, &i)| match pattern {
                "hit" => make(2 * i + 2),
                "gap" => make(2 * i + 1),
                "low" => make(2 * (i % 64) + 2),
                "high" => make(2 * (n - i % 64)),
                "rotate" => make(2 * ((j / 128 * 64 + i % 64) % n) + 2),
                "left" => make(0),
                _ => make(2 * n + 1),
            })
            .collect();
        let mut order: Vec<_> = (0..methods.len() + 2).collect();
        let count = order.len();
        order.rotate_left((shift / 2) % count);
        if shift % 2 != 0 {
            order.reverse();
        }
        let batch = 32768_usize.div_ceil(n);
        for method in order {
            let name = match method {
                0 => "S0",
                1 => "Set",
                i => methods[i - 2].0,
            };
            let scan = || {
                keys.iter()
                    .map(|k| match method {
                        0 => tree.get(black_box(k)).is_some(),
                        1 => set.contains(black_box(k)),
                        i => tree.lab_get(black_box(k), methods[i - 2].1).is_some(),
                    } as usize)
                    .sum::<usize>()
            };
            let expected = if matches!(pattern, "hit" | "low" | "high" | "rotate") {
                n
            } else {
                0
            };
            assert_eq!(scan(), expected);
            let start = Instant::now();
            let mut count = 0;
            for _ in 0..batch {
                count += black_box(scan());
            }
            let elapsed = start.elapsed().as_nanos();
            assert_eq!(count, expected * batch);
            println!("{pattern},{name},{elapsed},{}", n * batch);
        }
        queries.rotate_left(1);
    }
}

// The payloads have a long common prefix. This is not a native integer key
// even though individual words happen to be integers.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Prefixed([u64; 10]);

impl PartialOrd for Prefixed {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Prefixed {
    fn cmp(&self, other: &Self) -> Ordering {
        for (left, right) in self.0.iter().zip(&other.0) {
            let result = left.cmp(right);
            if result != Ordering::Equal {
                return result;
            }
        }
        Ordering::Equal
    }
}

fn main() {
    let args: Vec<_> = env::args().collect();
    assert!(
        is_x86_feature_detected!("avx2"),
        "G2 requires OS+CPU AVX2 support"
    );
    // SAFETY: Both private closures are created and called only in the
    // AVX2-supported branch. Neither is exported to another process.
    let simd32 = |k: &[u32], q: &u32| unsafe { lower32(k, q) };
    let simd64 = |k: &[u64], q: &u64| unsafe { lower64(k, q) };
    match args[1].as_str() {
        "verify" => {
            boundary(|i| 0x7fff_ff00 + i as u32, simd32, u32::MAX);
            boundary(|i| 0x7fff_ffff_ffff_ff00 + i as u64, simd64, u64::MAX);
            boundary(|i| i as u32, simd32, u32::MAX);
            boundary(|i| i as u64, simd64, u64::MAX);
        }
        "u32" => bench(&args, |i| 0x7fff_8000 + i as u32, |_| (), Some(simd32)),
        "u64" => bench(
            &args,
            |i| 0x7fff_ffff_ffff_8000 + i as u64,
            |i| i as u64,
            Some(simd64),
        ),
        "prefix" => bench(
            &args,
            |i| {
                let mut k = [0_u64; 10];
                k[9] = i as u64;
                Prefixed(k)
            },
            |i| i as u64,
            None,
        ),
        _ => panic!("bad key type"),
    }
}
