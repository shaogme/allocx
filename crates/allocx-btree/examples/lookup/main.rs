//! Small, paired lookup and range probe. Run with diagnostics to classify
//! physical hits, then feed those keys to an uninstrumented timing build.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(feature = "diagnostics")]
mod classify;
mod input;
#[cfg(not(feature = "diagnostics"))]
mod timing;

use std::env::args;

use self::input::{BATCH, Heap, Map, Rng};

#[cfg(feature = "diagnostics")]
use self::classify::Profile;

#[cfg(not(feature = "diagnostics"))]
use self::timing::Screen;

fn main() {
    let mut arguments = args().skip(1);
    let n: usize = arguments.next().expect("items").parse().expect("integer");
    assert!((BATCH..=262_144).contains(&n));
    let seed: u64 = arguments.next().expect("seed").parse().expect("integer");
    let classes = arguments.next().expect("path to physical classes");
    assert!(arguments.next().is_none());
    println!(
        "meta,items,{n},seed,{seed},diagnostics,{}",
        cfg!(feature = "diagnostics")
    );
    let mut keys: Vec<_> = (0..n as u32).map(|i| i * 2).collect();
    let header = format!("items,{n},seed,{seed}");
    #[cfg(feature = "diagnostics")]
    let mut output = Profile::new(&classes, &header);
    #[cfg(not(feature = "diagnostics"))]
    let screen = Screen::new(&classes, &header);
    for history in ["ascending", "random"] {
        if history == "random" {
            Rng::new(seed ^ 0x719d_41ae_b48f_900b).shuffle(&mut keys);
        }
        let mut map = Map::with_backend_in(Heap::default());
        for &k in &keys {
            map.try_insert(k, k * 17).expect("insert");
        }
        println!("profile,{history},{}", map.allocator().live_bytes());
        let samples = Rng::queries(n, seed);
        #[cfg(feature = "diagnostics")]
        output.record(history, &map, &keys, samples);
        #[cfg(not(feature = "diagnostics"))]
        screen.run(history, &mut map, &keys, samples);
    }
}
