//! Repository-only benchmark for the B+ tree. See the shared tree-v1 protocol.

mod adapter;

use std::io::Result;

use allocx_btree::BPlus;

use allocx_bench::{TreeMode, TreeProvider, TreeSuite, TreeWord};

use adapter::{TestMap, TestSet};

#[cfg(feature = "diagnostics")]
use allocx_bench::TreeMeter;

#[cfg(feature = "diagnostics")]
#[global_allocator]
static SYSTEM: TreeMeter = TreeMeter;

struct Candidate;

impl TreeProvider for Candidate {
    type Map<K: TreeWord, V: TreeWord> = TestMap<K, V, BPlus>;
    type Set<K: TreeWord> = TestSet<K, BPlus>;

    const MODE: TreeMode = if cfg!(feature = "diagnostics") {
        TreeMode::Audit
    } else {
        TreeMode::Timing
    };
}

fn main() -> Result<()> {
    TreeSuite::run::<Candidate>(
        env!("CARGO_PKG_NAME"),
        "bplus_ops",
        !cfg!(feature = "panic-api"),
    )
}
