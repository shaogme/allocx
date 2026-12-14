//! Stand-alone mutation consumer; no range is instantiated in this binary.
mod input;

use std::{collections::BTreeMap, env::args, hint::black_box, time::Instant};

use input::{Heap, Map, Rng};

fn main() {
    let seed: u64 = args().nth(1).unwrap().parse().unwrap();
    let mut keys: Vec<_> = (0..65_536).step_by(2).collect();
    for history in ["ascending", "random", "reverse"] {
        if history == "random" {
            Rng::new(seed ^ 0x719d_41ae_b48f_900b).shuffle(&mut keys);
        }
        if history == "reverse" {
            keys.sort_unstable_by(|a, b| b.cmp(a));
        }
        let mut map = Map::new_in(Heap::default());
        let mut reference = BTreeMap::new();
        for &k in &keys {
            reference.insert(k, k);
            map.try_insert(k, k).expect("populate");
        }
        println!("profile,{history},{}", map.allocator().live_bytes());
        for i in 0..11 {
            let mut s = || {
                let t = Instant::now();
                for &k in &keys {
                    black_box(reference.insert(k, k));
                }
                t.elapsed().as_nanos()
            };
            let mut a = || {
                let t = Instant::now();
                for &k in &keys {
                    black_box(map.try_insert(k, k).expect("replace"));
                }
                t.elapsed().as_nanos()
            };
            let (std, tree) = if i % 2 == 1 {
                (s(), a())
            } else {
                let tree = a();
                (s(), tree)
            };
            if i > 0 {
                println!("sample,{history},{},{std},{tree}", i - 1);
            }
        }
        assert!(map.iter().eq(reference.iter()));
    }
}
