//! Stand-alone drift reference, compiled once with rustc and no allocx dependency.
use std::{collections::BTreeMap, env::args, hint::black_box, time::Instant};

include!("rng.rs");

fn main() {
    let seed: u64 = args().nth(1).unwrap().parse().unwrap();
    let n = 32_768;
    let mut keys: Vec<_> = (0..2 * n as u32).step_by(2).collect();
    let batch = Rng::queries(n, seed)
        .into_iter()
        .find(|p| p.0 == "shuffled")
        .unwrap()
        .1;
    for history in ["ascending", "random", "reverse"] {
        if history == "random" {
            Rng::new(seed ^ 0x719d_41ae_b48f_900b).shuffle(&mut keys);
        }
        if history == "reverse" {
            keys.sort_unstable_by(|a, b| b.cmp(a));
        }
        let mut map = BTreeMap::new();
        for &k in &keys {
            map.insert(k, k);
        }
        for i in 0..11 {
            let t = Instant::now();
            for _ in 0..8 {
                for &k in &batch[..512] {
                    black_box(
                        map.range(black_box(k..k + 16))
                            .map(|(_, v)| u64::from(*v))
                            .sum::<u64>(),
                    );
                }
            }
            let elapsed = t.elapsed().as_nanos();
            let t = Instant::now();
            for &k in &keys {
                black_box(map.insert(k, k));
            }
            println!("std,{history},{i},{elapsed},{}", t.elapsed().as_nanos());
        }
    }
}
