#![deny(unsafe_op_in_unsafe_fn)]

#[path = "collections/allocator_profile.rs"]
mod allocator_profile;
#[path = "collections/box_cow.rs"]
mod box_cow;
#[path = "collections/common.rs"]
mod common;
#[path = "collections/heap_refs.rs"]
mod heap_refs;
#[path = "collections/options.rs"]
mod options;
#[path = "collections/profile.rs"]
mod profile;
#[path = "collections/sequences.rs"]
mod sequences;
#[path = "collections/statistics.rs"]
mod statistics;
#[path = "collections/strings.rs"]
mod strings;
#[path = "collections/tree_profile.rs"]
mod tree_profile;
#[path = "collections/trees.rs"]
mod trees;
#[path = "collections/workset.rs"]
mod workset;

use common::Harness;
use options::{BenchOptions, BenchmarkSuite, TreeImplementation};
use std::{env, process};
use workset::WorkloadPlan;

fn main() {
    let options = match BenchOptions::parse(env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            BenchOptions::print_help();
            process::exit(2);
        }
    };
    if options.show_help() {
        BenchOptions::print_help();
        return;
    }
    let mut harness = Harness::from_options(&options);
    let btree_plan = options
        .suites()
        .contains(&BenchmarkSuite::Btree)
        .then(|| WorkloadPlan::build(&harness, &options, TreeImplementation::Btree))
        .transpose()
        .unwrap_or_else(|error| {
            eprintln!("B-tree workset preflight failed: {error}");
            process::exit(2);
        });
    let bplus_plan = options
        .suites()
        .contains(&BenchmarkSuite::Bplus)
        .then(|| WorkloadPlan::build(&harness, &options, TreeImplementation::Bplus))
        .transpose()
        .unwrap_or_else(|error| {
            eprintln!("B+ workset preflight failed: {error}");
            process::exit(2);
        });
    harness.set_gate_eligible(
        btree_plan
            .iter()
            .chain(bplus_plan.iter())
            .all(|plan| plan.is_gate_eligible(options.part())),
    );
    println!(
        "meta,suites,{}",
        options
            .suites()
            .iter()
            .map(|suite| suite.name())
            .collect::<Vec<_>>()
            .join(";")
    );
    println!(
        "meta,benchmark_diagnostics,{}",
        if cfg!(feature = "benchmark-diagnostics") {
            "enabled"
        } else {
            "disabled"
        }
    );
    harness.print_metadata();
    btree_plan
        .iter()
        .chain(bplus_plan.iter())
        .for_each(|plan| plan.print_metadata(options.part()));
    if options.plan_only() {
        return;
    }
    for suite in options.suites().iter().copied() {
        match suite {
            BenchmarkSuite::Vec => sequences::Suite::run_vec(&harness),
            BenchmarkSuite::String => strings::Suite::run(&harness),
            BenchmarkSuite::Deque => sequences::Suite::run_deque(&harness),
            BenchmarkSuite::LinkedList => sequences::Suite::run_linked_list(&harness),
            BenchmarkSuite::BinaryHeap => heap_refs::Suite::run_binary_heap(&harness),
            BenchmarkSuite::Rc => heap_refs::Suite::run_rc(&harness),
            BenchmarkSuite::Arc => heap_refs::Suite::run_arc(&harness),
            BenchmarkSuite::Btree => {
                let Some(plan) = &btree_plan else {
                    eprintln!("B-tree workload plan was not prepared");
                    process::exit(2);
                };
                trees::Suite::run_btree(&harness, plan, options.part());
            }
            BenchmarkSuite::Bplus => {
                let Some(plan) = &bplus_plan else {
                    eprintln!("B+ workload plan was not prepared");
                    process::exit(2);
                };
                trees::Suite::run_bplus(&harness, plan, options.part());
            }
            BenchmarkSuite::BplusLayoutProfile => trees::Suite::run_bplus_layout_profile(&harness),
            BenchmarkSuite::BplusLayoutCounters => {
                let Some(case) = options.counter_case() else {
                    eprintln!("--counter-case is required for bplus-layout-counters");
                    process::exit(2);
                };
                trees::Suite::run_bplus_layout_counters(&harness, case);
            }
            BenchmarkSuite::Box => box_cow::Suite::run_box(&harness),
            BenchmarkSuite::Cow => box_cow::Suite::run_cow(&harness),
            BenchmarkSuite::Profile => profile::Suite::run(&harness),
        }
    }
}
