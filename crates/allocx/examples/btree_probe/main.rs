//! Supplemental, never gate-eligible. Keep the 139-workload collections
//! benchmark and its source fingerprint unchanged. Reuse its System meter,
//! workload options, seed generator and paired timing implementation.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(feature = "btree")]
#[path = "../../benches/collections/common.rs"]
#[allow(dead_code)]
mod common;
#[cfg(feature = "btree")]
#[path = "../../benches/collections/options.rs"]
#[allow(dead_code)]
mod options;
#[cfg(feature = "btree")]
mod probe;
#[cfg(feature = "btree")]
#[path = "../../benches/collections/statistics.rs"]
#[allow(dead_code)]
mod statistics;
#[cfg(feature = "btree")]
#[path = "../../benches/collections/workset/types.rs"]
#[allow(dead_code)]
mod types;

#[cfg(feature = "btree")]
fn main() {
    let options = options::BenchOptions::parse(std::env::args().skip(1))
        .expect("usage: --items N --samples N --seed 0x...");
    let mut harness = common::Harness::from_options(&options);
    harness.set_gate_eligible(false);
    let n = options.items().unwrap_or(32_768);
    assert!((512..=u32::MAX as usize / 4).contains(&n));
    harness.print_metadata();
    println!("meta,gate,not-applicable");
    println!("meta,probe_items,{n}");
    println!(
        "meta,diagnostics,{}",
        cfg!(feature = "benchmark-diagnostics")
    );
    probe::run(&harness, n as u32);
}

#[cfg(not(feature = "btree"))]
fn main() {
    eprintln!("Run cargo run --release -p allocx --features btree --example btree_probe");
}
